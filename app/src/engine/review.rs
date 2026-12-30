//! Read-only snapshots for the review inspector. Task reviews compare two
//! pinned commits, even when the selected checkout has uncommitted changes.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use orbita::{process, settings};
use serde_json::{Value, json};

mod task;

const MAX_FILES: usize = 100;
const MAX_DIFF: usize = 256 * 1024;
const MAX_TOTAL: usize = 4 * 1024 * 1024;
const MAX_NAMES: usize = MAX_FILES * 4096;

#[derive(Debug, Clone)]
pub struct Review {
    pub branch: String,
    pub base: String,
    pub files: Vec<Change>,
    pub evidence: String,
    task_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Change {
    pub path: String,
    pub diff: String,
    complete: bool,
}

impl Change {
    fn from_git(path: &str, bytes: Vec<u8>) -> Self {
        let Ok(diff) = String::from_utf8(bytes) else {
            return Self::omitted(path, "Non-UTF-8 diff. Contents omitted.");
        };
        // Git emits summaries for binaries and link targets for symlinks and
        // submodules. Only a regular file patch can seed a repair.
        let unsupported = diff.lines().skip(1).any(|line| {
            line.starts_with("Binary files ")
                || line.starts_with("diff ")
                || (line.starts_with("index ")
                    || line.starts_with("new file mode ")
                    || line.starts_with("deleted file mode "))
                    && matches!(line.split_whitespace().last(), Some("120000" | "160000"))
        });
        Self {
            path: path.to_owned(),
            complete: diff.starts_with("diff --git ") && !diff.contains('\0') && !unsupported,
            diff,
        }
    }

    fn omitted(path: &str, reason: &str) -> Self {
        Self {
            path: path.to_owned(),
            diff: reason.to_owned(),
            complete: false,
        }
    }
}

impl Review {
    /// Hand off exactly the snapshot shown in the inspector. The runtime
    /// compares it with the source again when the user launches the workflow.
    pub fn selection(&self, index: usize) -> Result<Value> {
        let file = self.files.get(index).context("Select a file to repair.")?;
        ensure!(
            settings::valid_sha(&self.base),
            "Review requires a baseline commit."
        );
        settings::clean_path(&file.path)?;
        ensure!(
            file.complete,
            "Select a regular file with a complete text diff."
        );
        Ok(json!({
            "path": file.path,
            "base": self.base,
            "diff": file.diff,
            "task_id": self.task_id,
        }))
    }
}

pub fn inspect(repo: &Path, task_id: Option<&str>) -> Result<Review> {
    inspect_at(repo, task_id, None)
}

pub fn inspect_candidate(repo: &Path, id: &str, revision: i64, head: &str) -> Result<Review> {
    inspect_at(repo, Some(id), Some((revision, head)))
}

fn inspect_at(
    repo: &Path,
    task_id: Option<&str>,
    candidate: Option<(i64, &str)>,
) -> Result<Review> {
    let selected = repo.canonicalize()?;
    // Keep review in the restricted Git environment, including discovery.
    let root = selected
        .ancestors()
        .find(|path| path.join(".git").symlink_metadata().is_ok())
        .context("Choose a Git project or a directory inside it.")?;
    let git = Git::new(root)?;
    match task_id {
        Some(id) => {
            let home = std::env::home_dir().context("Missing home directory.")?;
            task::inspect(
                &git,
                id,
                &home.canonicalize()?.join(".loopllm/projects"),
                candidate,
            )
        }
        None => git.working_tree(),
    }
}

struct Git<'a> {
    root: &'a Path,
    options: Vec<String>,
    started: Instant,
}

impl<'a> Git<'a> {
    fn new(root: &'a Path) -> Result<Self> {
        ensure!(
            !root.join(".git").symlink_metadata()?.is_symlink(),
            "Git metadata cannot be a symbolic link."
        );
        let mut git = Self {
            root,
            options: Vec::new(),
            started: Instant::now(),
        };
        let top = git.text(&["rev-parse", "--show-toplevel"])?;
        ensure!(Path::new(&top) == root, "Select the repository root.");

        // Git may invoke clean filters even for a read-only worktree diff.
        let keys = git.run(&["config", "--null", "--name-only", "--list"], MAX_NAMES)?;
        for key in std::str::from_utf8(&keys)?.split_terminator('\0') {
            if let Some((driver, "clean" | "process")) = key.rsplit_once('.')
                && driver.starts_with("filter.")
            {
                ensure!(!driver.contains('='), "Unsupported Git filter name.");
                for setting in ["clean=", "process=", "required=false"] {
                    git.options.push("-c".into());
                    git.options.push(format!("{driver}.{setting}"));
                }
            }
        }
        Ok(git)
    }

    fn run(&self, args: &[&str], limit: usize) -> Result<Vec<u8>> {
        let mut cmd = Command::new("/usr/bin/git");
        cmd.current_dir(self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .args([
                "--no-pager",
                "--literal-pathspecs",
                "--no-replace-objects",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.bigFileThreshold=2m",
                "-c",
                "diff.autoRefreshIndex=false",
                "-c",
                "submodule.recurse=false",
            ])
            .args(&self.options)
            .args(args);
        let timeout = Duration::from_secs(15).saturating_sub(self.started.elapsed());
        let output = process::run(&mut cmd, None, timeout, limit, None)?;
        ensure!(
            output.status.success(),
            "Git {} failed. {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(output.stdout)
    }

    fn text(&self, args: &[&str]) -> Result<String> {
        let bytes = self.run(args, 8192)?;
        Ok(std::str::from_utf8(&bytes)?
            .trim_end_matches('\n')
            .to_owned())
    }

    fn paths(&self, args: &[&str], previous: usize) -> Result<String> {
        let names = String::from_utf8(self.run(args, MAX_NAMES)?)?;
        ensure!(
            previous + names.split_terminator('\0').count() <= MAX_FILES,
            "Review exceeds {MAX_FILES} files."
        );
        Ok(names)
    }

    fn working_tree(&self) -> Result<Review> {
        let branch = self.text(&["branch", "--show-current"])?;
        let head = self.text(&["rev-parse", "--revs-only", "HEAD"])?;
        let mut review = Review {
            task_id: None,
            branch: if branch.is_empty() {
                "Detached HEAD".into()
            } else {
                branch
            },
            base: if head.is_empty() {
                "Empty tree".into()
            } else {
                head.clone()
            },
            files: Vec::new(),
            evidence: String::new(),
        };
        let mut list = vec!["ls-files", "-z", "--others", "--exclude-standard"];
        if head.is_empty() {
            list.push("--cached");
        } else {
            ensure!(settings::valid_sha(&head), "Invalid HEAD.");
            review.files = self.diff(&[&head])?;
        }
        list.push("--");
        let names = self.paths(&list, review.files.len())?;
        for path in names.split_terminator('\0') {
            push(&mut review.files, self.addition(path)?)?;
        }
        Ok(review)
    }

    fn diff(&self, commits: &[&str]) -> Result<Vec<Change>> {
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "--ignore-submodules=dirty",
            "--submodule=short",
            "--no-relative",
        ];
        args.extend_from_slice(commits);
        let mut list = args.clone();
        list.extend(["--name-only", "-z", "--"]);
        let names = self.paths(&list, 0)?;
        args.extend(["--patch", "--"]);
        let mut files = Vec::new();
        for path in names.split_terminator('\0') {
            validate_path(path)?;
            let mut command = args.clone();
            command.push(path);
            let bytes = self
                .run(&command, MAX_DIFF)
                .with_context(|| format!("Reading diff for {path:?}"))?;
            push(&mut files, Change::from_git(path, bytes))?;
        }
        Ok(files)
    }

    // Untracked files have no index entry. Read regular files directly so a
    // symlink or nested repository never becomes a second diff root.
    fn addition(&self, path: &str) -> Result<Change> {
        if path.ends_with('/') {
            return Ok(Change::omitted(
                path,
                "Nested repository. Contents omitted.",
            ));
        }
        validate_path(path)?;
        let source = self.root.join(path);
        if !source.symlink_metadata()?.is_file() {
            return Ok(Change::omitted(
                path,
                "Symbolic link or special file. Contents omitted.",
            ));
        }
        let bytes = read_regular(&source, MAX_DIFF)?;
        let Some(text) = std::str::from_utf8(&bytes)
            .ok()
            .filter(|s| !s.contains('\0'))
        else {
            return Ok(Change::omitted(
                path,
                "New binary or non-UTF-8 file. Contents omitted.",
            ));
        };
        Ok(Change {
            path: path.to_owned(),
            diff: addition_diff(path, text),
            complete: true,
        })
    }
}

fn addition_diff(path: &str, text: &str) -> String {
    if text.is_empty() {
        return "New empty file.".into();
    }
    let mut diff = format!(
        "--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        text.lines().count()
    );
    for line in text.split_inclusive('\n') {
        diff.push('+');
        diff.push_str(line);
    }
    if !text.ends_with('\n') {
        diff.push_str("\n\\ No newline at end of file\n");
    }
    diff
}

fn push(files: &mut Vec<Change>, change: Change) -> Result<()> {
    let total: usize = files.iter().map(|change| change.diff.len()).sum();
    ensure!(
        change.diff.len() <= MAX_DIFF && total + change.diff.len() <= MAX_TOTAL,
        "Review exceeds the diff size limit."
    );
    files.push(change);
    Ok(())
}

fn validate_path(path: &str) -> Result<()> {
    ensure!(
        !settings::reserved_git_path(path)
            && path.split('/').all(|part| !matches!(part, "" | "." | "..")),
        "Invalid Git path."
    );
    Ok(())
}

fn read_regular(path: &Path, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        path.canonicalize()? == path && path.symlink_metadata()?.is_file(),
        "Expected a regular file without symlinks."
    );
    let mut options = File::options();
    options.read(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Darwin O_NOFOLLOW_ANY | O_NONBLOCK also guards against a concurrent swap.
        options.custom_flags(0x20000000 | 0x0004);
    }
    let file = options.open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular file.");
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "File exceeds {limit} bytes.");
    Ok(bytes)
}
