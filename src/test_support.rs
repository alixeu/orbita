use std::fmt::Debug;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::Result;
use serde_json::Value;
use tempfile::{TempDir, tempdir};

use crate::{
    Runtime,
    settings::Settings,
    store::{Db, Store, Task},
    workspace::git_text,
};

#[track_caller]
pub fn assert_error<T: Debug>(result: Result<T>, expected: &str) {
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains(expected),
        "expected {expected:?} in {error:#}"
    );
}

impl Db<'_> {
    pub(crate) fn test_transition(
        &self,
        task: &Task,
        phase: &str,
        kind: &str,
        data: Value,
        event: Value,
    ) -> Result<Task> {
        self.transition(task, phase, kind, data, event, None, 0)
    }

    pub fn task_events(&self, task: &Task, kind: &str, limit: i64) -> Result<Vec<Value>> {
        self.events(Some(&task.id), limit, None, Some(kind))
    }
}

impl Store {
    pub fn task_events(&self, task: &Task, kind: &str, limit: i64) -> Result<Vec<Value>> {
        self.read(|db| db.task_events(task, kind, limit))
    }
}

pub fn write_script(path: &Path, script: impl AsRef<[u8]>, mode: u32) -> Result<()> {
    fs::write(path, script)?;
    Ok(fs::set_permissions(path, fs::Permissions::from_mode(mode))?)
}

pub fn store() -> Result<(TempDir, Store)> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().canonicalize()?.join("state"))?;
    Ok((dir, store))
}

pub fn local_runtime(root: &Path, config: &str) -> Result<Runtime> {
    let root = root.canonicalize()?;
    fs::write(root.join(".loop.toml"), config)?;
    let state_home = root.join("state");
    Ok(Runtime {
        settings: Settings::load(&root, &state_home)?,
        // This fixture has no checkout marker. Reopening it must retain Telegram routing.
        project_id: crate::settings::digest(&serde_json::json!(root))[..32].to_owned(),
        store: Store::open(&state_home)?,
        root,
        state_home,
        app_tokens: Default::default(),
        telegram_bot: Default::default(),
        stop: Default::default(),
    })
}

pub fn init_repo(root: &Path) -> Result<()> {
    git_text(root, &["init", "-qb", "main", "--template="])?;
    git_text(root, &["config", "user.name", "Fixture"])?;
    git_text(root, &["config", "user.email", "fixture@example.invalid"])?;
    Ok(())
}

// Keep fake executables local to a child test while the rest of the suite runs in parallel.
pub fn with_tools(
    test: &str,
    scripts: &[(&str, &str)],
    inherit_path: bool,
    exercise: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    use anyhow::ensure;
    use std::{env, path::PathBuf, process::Command};
    const ROOT: &str = "ORBITA_TEST_TOOLS_ROOT";
    if let Some(root) = env::var_os(ROOT) {
        let root = PathBuf::from(root);
        let bin = root.join("bin");
        let path = env::var_os("PATH").unwrap_or_default();
        ensure!(
            env::split_paths(&path).next().as_ref() == Some(&bin),
            "Missing test tools on PATH."
        );
        for (name, script) in scripts {
            ensure!(
                fs::read_to_string(bin.join(name))? == *script,
                "Missing fake {name}."
            );
        }
        exercise(&root)?;
        fs::write(root.join("passed"), "ok")?;
        return Ok(());
    }

    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    let bin = root.join("bin");
    fs::create_dir(&bin)?;
    for (name, script) in scripts {
        write_script(&bin.join(name), script, 0o700)?;
    }
    let mut command = Command::new(env::current_exe()?);
    let mut paths = vec![bin];
    if inherit_path {
        paths.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    } else {
        command.env_clear().env("HOME", &root);
    }
    let result = command
        .args(["--exact", test, "--nocapture"])
        .env(ROOT, &root)
        .env("PATH", env::join_paths(paths)?)
        .output()?;
    ensure!(
        result.status.success() && root.join("passed").is_file(),
        "{test}: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}
