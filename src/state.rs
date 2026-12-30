//! Central state for independent Git checkouts.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use tempfile::NamedTempFile;

use crate::settings::Settings;
use crate::store::{Store, private_directory};
use crate::workspace::main_checkout;
use crate::{Runtime, valid_id};

const MARKER: &str = "pi-loop-id";
const ROOT_KEY: &str = "project_root";

pub(crate) fn home() -> Result<PathBuf> {
    let home = std::env::home_dir().context("无法定位用户主目录")?;
    Ok(home.canonicalize()?.join(".loopllm"))
}

pub(crate) struct Project {
    pub repo: PathBuf,
    pub state_dir: PathBuf,
    pub paused: bool,
}

impl Project {
    pub(crate) fn open_in(&self, state_home: PathBuf) -> Result<Runtime> {
        let id = directory_id(&self.state_dir)?.context("缺少项目标识")?;
        ensure!(
            owns_queue(&self.repo, &id)?,
            "项目路径已变更。请从该工作区的新位置重新打开项目。"
        );
        let runtime = Runtime::open_in(&self.repo, state_home)?;
        ensure!(runtime.project_id == id, "该工作区已关联到其他队列");
        Ok(runtime)
    }
}

/// Telegram routes updates only to registered checkouts sharing its bot.
pub(crate) fn projects_in(home: &Path) -> Result<Vec<Project>> {
    let catalog = home.join("projects");
    let Some(entries) = optional_file(fs::read_dir(&catalog))? else {
        return Ok(Vec::new());
    };
    ensure!(
        catalog.canonicalize()? == catalog,
        "项目数据目录不能经过符号链接"
    );
    let lock = File::open(&catalog)?;
    lock.lock_shared()?;
    let mut projects = Vec::new();
    for entry in entries {
        let entry = entry?;
        let dir = entry.path();
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let read = || -> Result<Option<Project>> {
            if directory_id(&dir)?.is_none() {
                return Ok(None);
            }
            Store::at(&dir).read(|db| {
                let root = db.meta(ROOT_KEY)?;
                let repo = PathBuf::from(root.as_str().context("缺少项目路径")?);
                Ok(Some(Project {
                    repo,
                    state_dir: dir.clone(),
                    paused: db.meta("scheduler_paused")? == true,
                }))
            })
        };
        if let Some(project) = read().with_context(|| format!("读取项目数据 {}", dir.display()))?
        {
            projects.push(project);
        }
    }
    projects.sort_by(|a, b| a.repo.cmp(&b.repo).then(a.state_dir.cmp(&b.state_dir)));
    Ok(projects)
}

pub(crate) fn optional_file<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn open_nofollow(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

fn marker_id(file: &File) -> Result<String> {
    ensure!(file.metadata()?.is_file(), "Git 项目标识必须是普通文件");
    let id = io::read_to_string(file.take(33))?;
    ensure!(valid_id(&id), "Git 项目标识无效");
    Ok(id)
}

// Publishing a complete marker also gives concurrent callers the same inode to lock.
fn checkout_marker(git_dir: &Path) -> Result<File> {
    let path = git_dir.join(MARKER);
    if let Some(file) = optional_file(open_nofollow(&path))? {
        return Ok(file);
    }
    let mut tmp = NamedTempFile::new_in(git_dir)?;
    tmp.write_all(crate::id().as_bytes())?;
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(&path) {
        Err(e) if e.error.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => (),
    }
    Ok(open_nofollow(&path)?)
}

// A moved checkout retains its marker. A copied .git directory must not claim the original queue.
fn owns_queue(root: &Path, id: &str) -> Result<bool> {
    if !root.join(".git").try_exists()? {
        return Ok(false);
    }
    let (actual, git_dir) = main_checkout(root)?;
    let Some(file) = optional_file(open_nofollow(&git_dir.join(MARKER)))? else {
        return Ok(false);
    };
    Ok(actual == root && marker_id(&file)? == id)
}

pub(crate) fn runtime_lock(directory: &Path) -> Result<File> {
    try_runtime_lock(directory)?
        .context("Could not lock this repository. Another Loop may be running.")
}

pub(crate) fn try_runtime_lock(directory: &Path) -> Result<Option<File>> {
    let lock = File::options()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join("runtime.lock"))?;
    ensure!(lock.metadata()?.is_file(), "运行锁必须是普通文件");
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn directory_id(directory: &Path) -> Result<Option<String>> {
    let Some(file) = optional_file(open_nofollow(&directory.join(MARKER)))? else {
        return Ok(None);
    };
    Ok(Some(marker_id(&file)?))
}

fn available_name(catalog: &Path, root: &Path, id: &str) -> Result<PathBuf> {
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .context("缺少项目名称")?;
    let preferred = catalog.join(name);
    if optional_file(fs::symlink_metadata(&preferred))?.is_none() {
        return Ok(preferred);
    }
    for length in [8, 16, 32] {
        let mut stem = name;
        while stem.len() + 1 + length > 255 {
            stem = &stem[..stem.char_indices().next_back().unwrap().0];
        }
        let candidate = catalog.join(format!("{stem}-{}", &id[..length]));
        if optional_file(fs::symlink_metadata(&candidate))?.is_none() {
            return Ok(candidate);
        }
    }
    anyhow::bail!("无法分配独立项目目录 {name}")
}

fn initialize(root: &Path, target: &Path, id: &str) -> Result<()> {
    let catalog = target.parent().context("缺少项目数据目录")?;
    let temp = tempfile::Builder::new()
        .prefix(".import-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(catalog)?;
    Settings::load(root, temp.path())?;
    Store::open(temp.path())?.set_meta(ROOT_KEY, &json!(root))?;
    fs::write(temp.path().join(MARKER), id)?;
    // The directory appears in the catalog only after SQLite, local settings and logs are complete.
    fs::rename(temp.path(), target)?;
    Ok(())
}

pub(crate) fn open_project(root: &Path, git_dir: &Path, home: &Path) -> Result<(Settings, Store)> {
    ensure!(root.to_str().is_some(), "项目路径需要使用 UTF-8");
    let config = root.join(".loop.toml");
    ensure!(
        fs::symlink_metadata(&config)
            .with_context(|| format!("Open {}", config.display()))?
            .is_file(),
        "The operator configuration must be a regular file."
    );
    let marker = checkout_marker(git_dir)?;
    let id = marker_id(&marker)?;
    marker.lock()?;
    // Serialize name allocation across different clones, including case-insensitive volumes.
    let catalog = home.join("projects");
    private_directory(&catalog)?;
    let lock = File::open(&catalog)?;
    lock.lock()?;
    let mut existing = None;
    for entry in fs::read_dir(&catalog)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && directory_id(&entry.path())?.as_deref() == Some(&id) {
            ensure!(existing.is_none(), "项目标识重复 {id}");
            existing = Some(entry.path());
        }
    }
    let directory = if let Some(path) = existing {
        path
    } else {
        let path = available_name(&catalog, root, &id)?;
        initialize(root, &path, &id)?;
        path
    };
    ensure!(
        directory.canonicalize()? == directory && directory.join("state.sqlite3").is_file(),
        "项目数据目录无效 {}",
        directory.display()
    );
    drop(lock);
    let settings = Settings::load(root, &directory)?;
    let store = Store::open(&directory)?;
    store.write(|db| {
        let previous = db.meta(ROOT_KEY)?;
        let previous = Path::new(previous.as_str().context("缺少项目路径")?);
        if previous != root {
            ensure!(
                !owns_queue(previous, &id)?,
                "该队列仍属于 {}。为复制的工作区使用独立的 Git 克隆。",
                previous.display()
            );
            db.set_meta(ROOT_KEY, &json!(root))?;
        }
        Ok(())
    })?;
    Ok((settings, store))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn concurrent_first_use_registers_one_queue() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let home = root.join("home/.loopllm");
        let git = root.join(".git");
        fs::create_dir(&git)?;
        fs::write(
            root.join(".loop.toml"),
            "[project]\nallowed_paths=['src/**']\n[checks.test]\nargv=['true']\n",
        )?;
        let barrier = Barrier::new(8);
        thread::scope(|scope| -> Result<()> {
            let mut clients = Vec::new();
            for _ in 0..8 {
                clients.push(scope.spawn(|| -> Result<()> {
                    barrier.wait();
                    let (_, store) = open_project(&root, &git, &home)?;
                    let spec = crate::settings::spec_from_text("并发派单")?;
                    store.write(|db| db.add_local(&spec, json!({})))?;
                    Ok(())
                }));
            }
            for client in clients {
                client.join().unwrap()?;
            }
            Ok(())
        })?;
        let projects = projects_in(&home)?;
        assert_eq!(projects.len(), 1);
        let tasks: i64 = Store::at(&projects[0].state_dir)
            .read(|db| Ok(db.scalar("SELECT count(*) FROM tasks", [])?))?;
        assert_eq!(tasks, 8);
        assert_eq!(
            fs::metadata(&projects[0].state_dir)?.permissions().mode() & 0o077,
            0
        );
        Ok(())
    }
}
