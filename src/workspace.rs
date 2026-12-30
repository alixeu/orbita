//! Git worktrees, durable checkpoint refs, and project checks.

mod documents;
mod inputs;
mod integrity;
pub(crate) use integrity::verify_visible_index;
mod task_checkout;

pub(crate) use documents::DocumentOrigin;
pub(crate) use task_checkout::{
    MergeProof, current_root_rejection, retention_for_task, root_task_id, task_has_worktree_in,
    task_settlement_in, task_worktree_paths_in,
};

use crate::process::{run, text};
use crate::settings::{clean_path, reserved_git_path, valid_sha};
use crate::store::{Task, private_directory};
use crate::{Runtime, string, tail};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;
use tempfile::{Builder, TempDir};

pub(crate) fn lifecycle_enabled() -> bool {
    !env::var("ORBITA_WORKTREE_LIFECYCLE")
        .is_ok_and(|s| matches!(s.as_str(), "off" | "0" | "false"))
}

const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const GIT_LIMIT: usize = 4_000_000;
const CREDENTIAL_HELPER: &[&str] = &[
    "-c",
    "credential.helper=",
    "-c",
    "credential.helper=!gh auth git-credential",
];

pub(crate) fn git_command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.current_dir(root);
    for (key, _) in env::vars_os() {
        if key.as_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "diff.renames=false",
        ])
        .args(args);
    command
}

fn run_git(command: &mut Command, input: Option<&[u8]>) -> Result<Output> {
    run(command, input, GIT_TIMEOUT, GIT_LIMIT, None)
}

fn git_raw(root: &Path, args: &[&str]) -> Result<Output> {
    run_git(&mut git_command(root, args), None)
}

fn checked(result: Output, action: &str) -> Result<Output> {
    if !result.status.success() {
        let message = crate::process::diagnostic(&result);
        bail!("Git {action} failed: {}", tail(&message, 2000));
    }
    Ok(result)
}

pub(crate) fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    Ok(checked(git_raw(root, args)?, args.first().unwrap_or(&"command"))?.stdout)
}

pub fn git_text(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git_bytes(root, args)?)?
        .trim_end_matches('\n')
        .to_owned())
}

fn git_directory(root: &Path, args: &[&str]) -> Result<PathBuf> {
    let bytes = git_bytes(root, args)?;
    let path = OsStr::from_bytes(bytes.strip_suffix(b"\n").unwrap_or(&bytes));
    Ok(fs::canonicalize(path)?)
}

fn repository_common(root: &Path) -> Result<PathBuf> {
    git_directory(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
}

pub fn locate_root(directory: &Path) -> Result<PathBuf> {
    Ok(main_checkout(directory)?.0)
}

pub(crate) fn main_checkout(directory: &Path) -> Result<(PathBuf, PathBuf)> {
    let root = git_directory(directory, &["rev-parse", "--show-toplevel"])?;
    let git_dir = git_directory(&root, &["rev-parse", "--absolute-git-dir"])?;
    ensure!(
        repository_common(&root)? == git_dir,
        "Run Loop from the main repository checkout."
    );
    Ok((root, git_dir))
}

pub fn head_sha(root: &Path, revision: &str) -> Result<Option<String>> {
    let result = git_raw(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )?;
    let sha = std::str::from_utf8(&result.stdout)?.trim();
    Ok((result.status.success() && valid_sha(sha)).then(|| sha.to_owned()))
}

pub fn is_ancestor(root: &Path, base: &str, head: &str) -> Result<bool> {
    Ok(
        git_raw(root, &["merge-base", "--is-ancestor", "--", base, head])?
            .status
            .success(),
    )
}

/// Prove a squash, a merge commit, or a rebase reproduced the reviewed trees.
pub(crate) fn merge_matches(root: &Path, base: &str, head: &str, merge: &str) -> Result<bool> {
    ensure!(
        [base, head, merge].into_iter().all(valid_sha),
        "Invalid commit in merge evidence."
    );
    let commit = git_text(
        root,
        &["show", "--no-show-signature", "-s", "--format=%T %P", merge],
    )?;
    let mut fields = commit.split_whitespace();
    let tree = fields.next().context("Missing merge tree.")?;
    if tree != git_text(root, &["rev-parse", &format!("{head}^{{tree}}")])?
        || !is_ancestor(root, base, head)?
    {
        return Ok(false);
    }
    let parents: Vec<_> = fields.collect();
    if parents == [base] || parents == [base, head] {
        return Ok(true);
    }
    if parents.len() != 1 {
        return Ok(false);
    }
    let approved = linear_trees(root, base, head, None)?;
    Ok(!approved.is_empty()
        && linear_trees(root, base, merge, Some(approved.len() + 1))? == approved)
}

fn linear_trees(root: &Path, base: &str, tip: &str, limit: Option<usize>) -> Result<Vec<String>> {
    let range = format!("{base}..{tip}");
    let bound = limit.map(|count| format!("--max-count={count}"));
    let mut args = vec![
        "log",
        "--no-show-signature",
        "--first-parent",
        "--format=%T %P",
    ];
    args.extend(bound.as_deref());
    args.push(&range);
    let log = git_text(root, &args)?;
    let mut trees = Vec::new();
    let mut last_parent = "";
    for line in log.lines() {
        let Some((tree, parent)) = line.split_once(' ') else {
            return Ok(Vec::new());
        };
        if !valid_sha(parent) {
            return Ok(Vec::new());
        }
        trees.push(tree.to_owned());
        last_parent = parent;
    }
    Ok(if last_parent == base {
        trees
    } else {
        Vec::new()
    })
}

fn github_origin(url: &str) -> Option<&str> {
    let name = if let Some(path) = url.strip_prefix("git@github.com:") {
        path
    } else {
        let (scheme, rest) = url.split_once("://")?;
        let (host, path) = rest.split_once('/')?;
        if !matches!(host, "github.com" | "git@github.com")
            || !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("ssh"))
        {
            return None;
        }
        path.trim_start_matches('/')
    };
    let name = name.trim_end_matches('/');
    (!name.contains(['?', '#'])).then(|| name.strip_suffix(".git").unwrap_or(name))
}

pub fn verify_origin(root: &Path, repository: &str) -> Result<()> {
    for args in [
        vec!["remote", "get-url", "--all", "origin"],
        vec!["remote", "get-url", "--all", "--push", "origin"],
    ] {
        let urls = git_text(root, &args)?;
        let mut lines = urls.lines();
        ensure!(
            lines
                .next()
                .and_then(github_origin)
                .is_some_and(|s| s.eq_ignore_ascii_case(repository))
                && lines.next().is_none(),
            "Both origin URLs must designate {repository} on GitHub."
        );
    }
    Ok(())
}

fn safe_ref(reference: &str) -> Result<&str> {
    let suffix = reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/pi-loop/"));
    let valid = suffix.is_some_and(|s| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
            && !s.contains("..")
            && !s.ends_with('.')
            && s.split('/')
                .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
    });
    ensure!(valid, "Invalid Loop ref.");
    Ok(reference)
}

fn checkpoint_ref(run: &str) -> Result<String> {
    let reference = format!("refs/pi-loop/checkpoints/{run}");
    safe_ref(&reference)?;
    Ok(reference)
}

fn remote_ref(root: &Path, remote: &str, reference: &str) -> Result<Option<String>> {
    let output = remote_git(
        root,
        &["ls-remote", "--refs", remote, safe_ref(reference)?],
        30,
    )?;
    if output.is_empty() {
        return Ok(None);
    }
    let (sha, observed) = output
        .split_once('\t')
        .context("Unexpected remote branch response.")?;
    ensure!(
        observed == reference && valid_sha(sha),
        "Unexpected remote branch response."
    );
    Ok(Some(sha.to_owned()))
}

fn remote_git(root: &Path, args: &[&str], seconds: u64) -> Result<String> {
    let mut command = git_command(root, CREDENTIAL_HELPER);
    let result = run(
        command.args(args),
        None,
        Duration::from_secs(seconds),
        GIT_LIMIT,
        None,
    )?;
    Ok(String::from_utf8(checked(result, args[0])?.stdout)?
        .trim()
        .to_owned())
}

pub struct Worktree(WorktreeDir);

enum WorktreeDir {
    Temp(TempDir),
    Persistent { path: PathBuf, _lease: File },
}

impl AsRef<Path> for Worktree {
    fn as_ref(&self) -> &Path {
        match &self.0 {
            WorktreeDir::Temp(dir) => dir.path(),
            WorktreeDir::Persistent { path, .. } => path,
        }
    }
}

fn path_name(bytes: &[u8]) -> Result<String> {
    Ok(clean_path(std::str::from_utf8(bytes).context("Changed paths must be UTF-8.")?)?.to_owned())
}

pub(crate) fn changed_paths(tree: &Path) -> Result<BTreeSet<String>> {
    let bytes = git_bytes(
        tree,
        &[
            "status",
            "--porcelain=v1",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            "--untracked-files=all",
        ],
    )?;
    let changed = bytes
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            ensure!(entry.get(2) == Some(&b' '), "Unexpected Git status entry.");
            path_name(&entry[3..])
        })
        .collect::<Result<BTreeSet<_>>>()?;
    integrity::verify_unreported(tree, &changed)?;
    Ok(changed)
}

pub(crate) fn verify_frozen(tree: &Path, head: &str) -> Result<()> {
    ensure!(
        head_sha(tree, "HEAD")?.as_deref() == Some(head) && changed_paths(tree)?.is_empty(),
        "Workspace changed since submission. Preserve local edits and resubmit before review or publication."
    );
    Ok(())
}

fn diff_paths(root: &Path, selection: &[&str]) -> Result<BTreeSet<String>> {
    let mut args = vec![
        "diff",
        "--raw",
        "--no-renames",
        "--ignore-submodules=none",
        "-z",
    ];
    args.extend_from_slice(selection);
    args.push("--");
    let raw = git_bytes(root, &args)?;
    // Git emits one mode/object/status header and one literal path per change.
    let mut fields = raw.split(|&b| b == 0);
    let mut paths = BTreeSet::new();
    while let Some(header) = fields.next().filter(|s| !s.is_empty()) {
        let name = path_name(fields.next().context("Expected a Git diff path.")?)?;
        let mode = header
            .strip_prefix(b":")
            .and_then(|h| h.split(|&b| b == b' ').nth(1));
        ensure!(
            matches!(mode, Some(b"100644" | b"100755" | b"000000")),
            "Cannot commit a symlink or special file: {name}"
        );
        paths.insert(name);
    }
    Ok(paths)
}

fn authorize(paths: &BTreeSet<String>, allowed: &[String]) -> Result<()> {
    ensure!(
        paths
            .iter()
            .all(|name| !reserved_git_path(name) && (allowed.is_empty() || allowed.contains(name))),
        "Candidate includes files outside the frozen plan."
    );
    Ok(())
}

pub(crate) fn regular_or_deleted(tree: &Path, name: &str) -> Result<()> {
    let mut path = tree.to_owned();
    let mut parts = Path::new(name).components().peekable();
    while let Some(component) = parts.next() {
        path.push(component);
        let Some(metadata) = crate::state::optional_file(fs::symlink_metadata(&path))? else {
            break;
        };
        let ordinary = if parts.peek().is_none() {
            metadata.is_file()
        } else {
            metadata.is_dir()
        };
        ensure!(ordinary, "Cannot commit a symlink or special file: {name}");
    }
    Ok(())
}

impl Runtime {
    fn workspace_directory(&self) -> Result<&Path> {
        let directory = &self.store.directory;
        ensure!(
            directory.canonicalize()? == *directory,
            "The runtime directory cannot traverse a symlink."
        );
        Ok(directory)
    }

    pub fn base(&self) -> Result<Option<String>> {
        let Some(github) = &self.settings.github else {
            return head_sha(&self.root, "HEAD");
        };
        let recorded = self.store.meta("base")?;
        let remote = format!("refs/remotes/origin/{}", github.branch);
        let local = format!("refs/heads/{}", github.branch);
        for revision in [recorded.as_str(), Some(&remote), Some(&local)]
            .into_iter()
            .flatten()
        {
            if let Some(sha) = head_sha(&self.root, revision)? {
                return Ok(Some(sha));
            }
        }
        Ok(None)
    }

    pub fn fetch_base(&self, sha: &str) -> Result<String> {
        ensure!(valid_sha(sha), "GitHub returned an invalid baseline SHA.");
        if head_sha(&self.root, sha)?.as_deref() != Some(sha) {
            let github = self
                .settings
                .github
                .as_ref()
                .context("Configure [github] to fetch the baseline.")?;
            let reference = format!("refs/heads/{}", github.branch);
            let source = format!("+{}:refs/pi-loop/base", safe_ref(&reference)?);
            remote_git(
                &self.root,
                &[
                    "fetch",
                    "--no-tags",
                    "--no-recurse-submodules",
                    "origin",
                    &source,
                ],
                60,
            )?;
            ensure!(
                head_sha(&self.root, sha)?.as_deref() == Some(sha),
                "The GitHub baseline moved during fetch."
            );
        }
        Ok(sha.to_owned())
    }

    /// Commit snapshot with private index, HEAD and refs. Never registered as a linked worktree.
    pub fn worktree(&self, sha: &str) -> Result<Worktree> {
        ensure!(valid_sha(sha), "Invalid snapshot commit.");
        let directory = self.workspace_directory()?.join("snapshots");
        private_directory(&directory)?;
        let tree = Builder::new().prefix("tree-").tempdir_in(directory)?;
        let path = tree.path();
        let format = git_text(&self.root, &["rev-parse", "--show-object-format"])?;
        git_bytes(
            path,
            &[
                "init",
                "--quiet",
                "--template=",
                &format!("--object-format={format}"),
            ],
        )?;
        let objects = git_directory(
            &self.root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?;
        fs::write(
            path.join(".git/objects/info/alternates"),
            objects.as_os_str().as_bytes(),
        )?;
        for key in ["user.name", "user.email"] {
            if let Ok(value) = git_text(&self.root, &["config", "--get", key]) {
                git_bytes(path, &["config", "--local", key, &value])?;
            }
        }
        git_bytes(path, &["checkout", "--quiet", "--detach", sha])?;
        Ok(Worktree(WorktreeDir::Temp(tree)))
    }

    pub(crate) fn private_view(&self) -> Result<Worktree> {
        let dir = Builder::new()
            .prefix("view-")
            .tempdir_in(self.workspace_directory()?)?;
        Ok(Worktree(WorktreeDir::Temp(dir)))
    }

    pub(crate) fn session_worktree(
        &self,
        task: Option<&Task>,
        base: Option<&str>,
        empty: bool,
    ) -> Result<Worktree> {
        if empty {
            return self.private_view();
        }
        if let Some(task) = task {
            return self.role_workspace(task, base, false);
        }
        match base
            .filter(|b| valid_sha(b))
            .map(str::to_owned)
            .or(self.base()?)
        {
            Some(sha) => self.worktree(&sha),
            None => self.private_view(),
        }
    }

    pub fn checkpoint(
        &self,
        tree: &Path,
        parent: &str,
        allowed: &[String],
        run_id: &str,
    ) -> Result<Option<String>> {
        self.save_checkpoint(tree, parent, allowed, run_id, None)
    }

    fn authorize_changed(
        &self,
        paths: &BTreeSet<String>,
        allowed: &[String],
        autonomous: bool,
    ) -> Result<()> {
        if autonomous {
            let list: Vec<String> = paths.iter().cloned().collect();
            self.settings.authorize_paths(&list, true)
        } else {
            authorize(paths, allowed)
        }
    }

    pub(crate) fn save_checkpoint(
        &self,
        tree: &Path,
        parent: &str,
        allowed: &[String],
        run_id: &str,
        task: Option<&Task>,
    ) -> Result<Option<String>> {
        let reference = checkpoint_ref(run_id)?;
        ensure!(
            head_sha(tree, "HEAD")?.as_deref() == Some(parent),
            "The checkout did not stay on the assigned base."
        );
        let paths = changed_paths(tree)?;
        if paths.is_empty() {
            return Ok(None);
        }
        if let Some(task) = task {
            task.verify_regression_edits(&paths)?;
        }
        self.authorize_changed(&paths, allowed, task.is_some_and(|t| t.source == "scout"))?;
        for name in &paths {
            regular_or_deleted(tree, name)?;
        }
        let mut add = git_command(tree, &["--literal-pathspecs", "add", "--all", "--"]);
        checked(run_git(add.args(&paths), None)?, "add")?;
        let whitespace = git_raw(tree, &["diff", "--cached", "--check"])?;
        ensure!(
            whitespace.status.success(),
            "Candidate diff check failed: {}",
            tail(&text(&whitespace.stdout), 1200)
        );
        ensure!(
            diff_paths(tree, &["--cached"])? == paths,
            "The staged files differ from the authorized changes."
        );
        let index = git_text(tree, &["write-tree"])?;
        // Detached checkpoints from replanning also belong to the scheduler run that created them.
        let owner = match task {
            Some(task) => Some((task.id.clone(), task.revision)),
            None => self.store.read(|db| {
                Ok(db
                    .query_row(
                        "SELECT task_id,revision FROM runs WHERE id=?",
                        [run_id],
                        |row| row.try_into(),
                    )
                    .optional()?)
            })?,
        };
        let mut message = format!("orbita checkpoint {run_id}");
        if let Some((id, revision)) = owner {
            message.push_str(&format!(
                "\n\norbita-Task: {id}\norbita-Revision: {revision}"
            ));
        }
        let head = git_text(tree, &["commit-tree", &index, "-p", parent, "-m", &message])?;
        if task.is_none() {
            // Snapshot objects live in the private repository until explicitly retained.
            let mut fetch = git_command(
                &self.root,
                &[
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--no-recurse-submodules",
                    "--",
                ],
            );
            checked(
                run_git(fetch.arg(tree).arg(&head), None)?,
                "import snapshot checkpoint",
            )?;
        }
        self.verify_diff(parent, &head, allowed)?;
        let checkpoint = format!("create {reference} {head}\n");
        if let Some(task) = task {
            if task_checkout::root_task_id(task) != task.id {
                task_checkout::move_shared_child_tip(
                    &self.store,
                    task,
                    tree,
                    parent,
                    &head,
                    &checkpoint,
                    &paths,
                )?;
            } else {
                task_checkout::move_attached_tip(task, tree, parent, &head, &checkpoint)?;
                self.record_workspace_head(task, &head)?;
            }
        } else {
            ensure!(
                git_raw(tree, &["symbolic-ref", "-q", "HEAD"])?
                    .status
                    .code()
                    == Some(1),
                "Expected a detached scratch checkout."
            );
            task_checkout::write_refs(tree, &format!("update HEAD {head} {parent}\n"))?;
            task_checkout::write_refs(&self.root, &checkpoint)?;
        }
        Ok(Some(head))
    }

    pub fn interrupted_checkpoint(&self, task: &Task, run_id: &str) -> Result<Option<String>> {
        let reference = checkpoint_ref(run_id)?;
        let Some(saved) = head_sha(&self.root, &reference)? else {
            // Distinguish an absent ref (no checkpoint written) from a broken/non-commit ref.
            let lookup = git_raw(&self.root, &["show-ref", "--verify", "--quiet", &reference])?;
            ensure!(
                lookup.status.code() == Some(1),
                "Cannot resolve checkpoint {reference} to a commit."
            );
            return Ok(None);
        };
        let parent = string(&task.data, "checkpoint")?;
        let identity = git_text(
            &self.root,
            &[
                "show",
                "--no-show-signature",
                "-s",
                "--format=%P%n%B",
                &saved,
            ],
        )?;
        let owned = format!(
            "{parent}\norbita checkpoint {run_id}\n\norbita-Task: {}\norbita-Revision: {}",
            task.id, task.revision
        );
        ensure!(
            identity == owned
                || identity
                    == format!(
                        "{parent}\nPi Loop checkpoint {run_id}\n\nPi-Loop-Task: {}\nPi-Loop-Revision: {}",
                        task.id, task.revision
                    ),
            "The interrupted checkpoint has a different parent, run, task or revision."
        );
        let paths = self.checkpoint_paths(parent, &saved)?;
        ensure!(!paths.is_empty(), "Empty interrupted checkpoint.");
        task.verify_regression_edits(&paths)?;
        self.authorize_changed(
            &paths,
            &task.implementation_paths()?,
            task.source == "scout",
        )?;
        Ok(Some(saved))
    }

    pub(crate) fn checkpoint_paths(&self, base: &str, head: &str) -> Result<BTreeSet<String>> {
        ensure!(
            valid_sha(base)
                && valid_sha(head)
                && base != head
                && is_ancestor(&self.root, base, head)?,
            "Candidate must change and descend from the frozen base."
        );
        diff_paths(&self.root, &["--no-ext-diff", base, head])
    }

    pub fn verify_diff(&self, base: &str, head: &str, allowed: &[String]) -> Result<()> {
        let paths = self.checkpoint_paths(base, head)?;
        ensure!(
            !paths.is_empty(),
            "The candidate has no file changes relative to the frozen base."
        );
        self.authorize_changed(&paths, allowed, false)?;
        Ok(())
    }

    // Regression evidence must compare exactly the same tests on the base and candidate.
    pub(crate) fn verify_test_diff(&self, base: &str, head: &str, tests: &[String]) -> Result<()> {
        let paths = self.checkpoint_paths(base, head)?;
        ensure!(
            !paths.is_empty() && paths.iter().all(|p| tests.contains(p)),
            "Regression evidence must contain only the planned tests."
        );
        Ok(())
    }

    // Extract selected files for regression evidence or a scoped replan.
    pub fn retain_checkpoint(
        &self,
        base: &str,
        checkpoint: &str,
        allowed: &[String],
        run: &str,
    ) -> Result<Option<String>> {
        let mut retained = self.checkpoint_paths(base, checkpoint)?;
        let original_count = retained.len();
        retained.retain(|path| allowed.contains(path));
        if retained.is_empty() {
            return Ok(None);
        }
        self.authorize_changed(&retained, allowed, false)?;
        if retained.len() == original_count {
            return Ok(Some(checkpoint.to_owned()));
        }
        let tree = self.worktree(base)?;
        let mut restore = git_command(
            tree.as_ref(),
            &[
                "--literal-pathspecs",
                "restore",
                "--worktree",
                "--source",
                checkpoint,
                "--",
            ],
        );
        checked(
            run_git(restore.args(&retained), None)?,
            "restore retained checkpoint files",
        )?;
        ensure!(
            changed_paths(tree.as_ref())? == retained,
            "Restoring the retained checkpoint files changed an unexpected set of paths."
        );
        self.checkpoint(tree.as_ref(), base, allowed, run)
    }

    pub fn transplant(
        &self,
        previous: &str,
        checkpoint: &str,
        base: &str,
        allowed: &[String],
        run_id: &str,
    ) -> Result<Option<String>> {
        self.verify_diff(previous, checkpoint, allowed)?;
        let patch = git_bytes(
            &self.root,
            &[
                "diff",
                "--binary",
                "--full-index",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                previous,
                checkpoint,
                "--",
            ],
        )?;
        let tree = self.worktree(base)?;
        let mut command = git_command(tree.as_ref(), &["apply", "--3way", "--index", "-"]);
        if !run_git(&mut command, Some(&patch))?.status.success() {
            return Ok(None);
        }
        self.checkpoint(tree.as_ref(), base, allowed, run_id)
    }

    pub fn remote_head(&self, branch: &str) -> Result<Option<String>> {
        remote_ref(&self.root, "origin", &format!("refs/heads/{branch}"))
    }

    pub fn push(&self, branch: &str, head: &str, expected: Option<&str>) -> Result<()> {
        self.push_to("origin", branch, head, expected, None)
    }

    pub(crate) fn push_as_app(
        &self,
        repository: &str,
        branch: &str,
        head: &str,
        expected: Option<&str>,
        token: &str,
    ) -> Result<()> {
        verify_origin(&self.root, repository)?;
        self.push_to(
            &format!("https://github.com/{repository}.git"),
            branch,
            head,
            expected,
            Some(token),
        )
    }

    fn push_to(
        &self,
        remote: &str,
        branch: &str,
        head: &str,
        expected: Option<&str>,
        token: Option<&str>,
    ) -> Result<()> {
        let reference = format!("refs/heads/{branch}");
        safe_ref(&reference)?;
        ensure!(
            valid_sha(head) && expected.is_none_or(valid_sha),
            "Invalid publication SHA."
        );
        let lease = format!(
            "--force-with-lease={reference}:{}",
            expected.unwrap_or_default()
        );
        let mut command = git_command(&self.root, CREDENTIAL_HELPER);
        if let Some(token) = token {
            command
                .args([
                    "-c",
                    "http.extraHeader=",
                    "-c",
                    "http.followRedirects=false",
                ])
                .env("GH_TOKEN", token)
                .env_remove("GH_DEBUG");
        }
        let args = [
            "push",
            "--porcelain",
            "--no-follow-tags",
            &lease,
            remote,
            &format!("{head}:{reference}"),
        ];
        let result = run(
            command.args(args),
            None,
            GIT_TIMEOUT,
            GIT_LIMIT,
            Some(&self.stop),
        )?;
        checked(result, "push")?;
        Ok(())
    }

    pub(crate) fn checks(&self, tree: &Path) -> Result<Value> {
        let mut results = Map::new();
        for check in &self.settings.checks {
            // Each subsequent check starts without artifacts left by its predecessors.
            let fresh = if !results.is_empty() {
                Some(self.worktree(&head_sha(tree, "HEAD")?.context("Missing check HEAD.")?)?)
            } else {
                None
            };
            let receipt =
                self.run_frozen_check(fresh.as_ref().map_or(tree, AsRef::as_ref), check, true)?;
            if !self.settings.compare_baseline_checks && receipt["external_executable"] == false {
                anyhow::bail!("{}", string(&receipt, "output")?);
            }
            results.insert(check.name.clone(), receipt);
        }
        Ok(Value::Object(results))
    }

    pub(crate) fn run_frozen_check(
        &self,
        tree: &Path,
        check: &crate::settings::Check,
        record_unavailable: bool,
    ) -> Result<Value> {
        let head = head_sha(tree, "HEAD")?.context("Missing check HEAD.")?;
        let verify_clean = || -> Result<()> {
            let status = git_bytes(
                tree,
                &[
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=no",
                    "--ignore-submodules=none",
                    "-z",
                ],
            )?;
            ensure!(
                status.is_empty(),
                "检查 {} 的工作区与待验提交不一致，请禁用自动改写源码后在干净副本重试。",
                check.name
            );
            Ok(())
        };
        verify_clean()?;
        let receipt = self.run_registered_check(tree, check, record_unavailable)?;
        ensure!(
            head_sha(tree, "HEAD")?.as_ref() == Some(&head),
            "检查 {} 改变了待验提交。",
            check.name
        );
        verify_clean()?;
        Ok(receipt)
    }

    // Live probes also run on uncommitted implementation work. Only frozen
    // validations above require a clean worktree before and after the command.
    pub(crate) fn run_registered_check(
        &self,
        tree: &Path,
        check: &crate::settings::Check,
        record_unavailable: bool,
    ) -> Result<Value> {
        let mut receipt = self.run_check_with_markers(
            tree,
            &check.argv,
            &check.scan_failure,
            &check.regression_failure,
            record_unavailable,
        )?;
        if check.argv.first().is_some_and(|cmd| cmd == "git")
            && check.argv[1..] == *crate::settings::checks::DIFF_CHECK
        {
            receipt["scope"] = json!("diff_only");
            if receipt["exit"] == 0 {
                receipt["output"] = json!("差异已检查，功能未验证。");
            }
        }
        Ok(receipt)
    }

    pub fn run_check(&self, tree: &Path, argv: &[String], marker: &str) -> Result<Value> {
        self.run_check_with_markers(tree, argv, marker, "", false)
    }

    fn run_check_with_markers(
        &self,
        tree: &Path,
        argv: &[String],
        marker: &str,
        regression: &str,
        record_unavailable: bool,
    ) -> Result<Value> {
        let tree = fs::canonicalize(tree)?;
        let command = argv.first().context("Expected a check executable.")?;
        let search = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
        match check_executable(&tree, command, &search) {
            Ok(_) => {}
            Err(error) if record_unavailable => {
                // No child ran. Keep the host observation separate from a program's exit status.
                let outside_project = |dir: &Path| {
                    if !dir.is_absolute()
                        || dir
                            .components()
                            .any(|c| c == std::path::Component::ParentDir)
                    {
                        return false;
                    }
                    // Resolve symlinks in an installation prefix even if its bin directory is missing.
                    let ancestor = dir.ancestors().find(|p| fs::symlink_metadata(p).is_ok());
                    ancestor
                        .and_then(|p| p.canonicalize().ok())
                        .is_some_and(|p| {
                            !p.starts_with(&self.root)
                                && !p.starts_with(&self.state_home)
                                && !p.starts_with(&tree)
                        })
                };
                let external = if command.contains('/') {
                    Path::new(command).parent().is_some_and(outside_project)
                } else {
                    env::split_paths(&search).all(|dir| outside_project(&dir))
                };
                return Ok(
                    json!({"exit":null,"output":error.to_string(),"unavailable_executable":command,
                    "external_executable":external}),
                );
            }
            Err(error) => return Err(error),
        }
        // Invoke the original name so symlinked toolchains such as rustup dispatch correctly.
        let mut child = Command::new(command);
        child.current_dir(&tree).args(&argv[1..]);
        let timeout = Duration::from_secs(self.settings.check_timeout.try_into()?);
        let result = run(&mut child, None, timeout, 1_000_000, Some(&self.stop))?;
        Ok(check_result(&tree, result, marker, regression))
    }
}

fn check_executable(tree: &Path, command: &str, search: &OsStr) -> Result<PathBuf> {
    let path = Path::new(command);
    let executable = |candidate: PathBuf, in_tree: bool| -> Option<PathBuf> {
        let real = candidate.canonicalize().ok()?;
        let meta = real.metadata().ok()?;
        (meta.is_file()
            && meta.permissions().mode() & 0o111 != 0
            && (!in_tree || real.starts_with(tree)))
        .then_some(real)
    };
    let resolved = if command.contains('/') {
        executable(tree.join(path), path.is_relative())
    } else {
        env::split_paths(search)
            .find_map(|dir| executable(tree.join(&dir).join(path), dir.is_relative()))
    };
    resolved.with_context(|| format!("Check executable is unavailable: {command}"))
}

pub(crate) fn check_output_excerpt(output: &str, limit: usize) -> Cow<'_, str> {
    const MARKER: &str = "\n…[output truncated]…\n";
    if output.char_indices().nth(limit).is_none() {
        return Cow::Borrowed(output);
    }
    let marker_len = MARKER.chars().count();
    if limit <= marker_len {
        return Cow::Borrowed(if limit == 0 { "" } else { "…" });
    }
    let remaining = limit - marker_len;
    let head_len = remaining.div_ceil(2);
    let head_end = output.char_indices().nth(head_len).unwrap().0;
    let end = tail(output, remaining - head_len);
    Cow::Owned(format!("{}{MARKER}{end}", &output[..head_end]))
}

pub(crate) fn valid_assertion_id(id: &str) -> bool {
    (1..=80).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

fn check_assertions(output: &str) -> (Map<String, Value>, Option<String>) {
    let mut assertions = Map::new();
    let mut issue = None;
    for line in output.lines() {
        match line.split_whitespace().next() {
            Some("ORBITA_ASSERTION") => {}
            Some("PI_LOOP_ASSERTION") => {
                issue.get_or_insert_with(|| {
                    "Unsupported assertion prefix. Use ORBITA_ASSERTION.".to_owned()
                });
                continue;
            }
            _ => continue,
        }
        let mut fields = line.trim_start().splitn(4, ' ');
        fields.next();
        let (Some(id), Some(state), Some(observed)) = (fields.next(), fields.next(), fields.next())
        else {
            issue.get_or_insert_with(|| "断言回执缺少编号、状态或观测值".to_owned());
            continue;
        };
        if !valid_assertion_id(id)
            || !matches!(state, "pass" | "fail")
            || observed.trim().is_empty()
        {
            issue.get_or_insert_with(|| "断言回执格式无效".to_owned());
        } else if assertions.contains_key(id) {
            issue.get_or_insert_with(|| format!("断言 {id} 重复上报"));
        } else if assertions.len() == 64 {
            issue.get_or_insert_with(|| "断言数量超过 64 条".to_owned());
        } else {
            assertions.insert(id.to_owned(), json!({"state": state, "observed": check_output_excerpt(&crate::redact(observed), 400)}));
        }
    }
    (assertions, issue)
}

fn check_result(tree: &Path, result: Output, marker: &str, regression: &str) -> Value {
    let output = [text(&result.stdout), text(&result.stderr)]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .replace(tree.to_string_lossy().as_ref(), "<worktree>");
    let mut receipt = json!({"exit": result.status.code().unwrap_or_else(|| -result.status.signal().unwrap_or(1)),
                             "output": check_output_excerpt(&output, 8000), "output_digest": format!("{:x}", Sha256::digest(output.as_bytes()))});
    if !marker.is_empty() {
        receipt["scan_failure_matched"] = Value::Bool(output.contains(marker));
    }
    if !regression.is_empty() {
        receipt["regression_failure_matched"] = Value::Bool(output.contains(regression));
    }
    if let Some(counts) = crate::engine::test_risks::test_counts(&output) {
        receipt["test_counts"] = counts;
    }
    let (assertions, issue) = check_assertions(&output);
    if let Some(issue) = issue {
        receipt["assertion_error"] = json!(issue);
    }
    if !assertions.is_empty() {
        receipt["assertions"] = Value::Object(assertions);
    }
    receipt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_error;
    use std::os::unix::fs::symlink;
    use std::process::ExitStatus;

    fn fixture() -> Result<(TempDir, Runtime, String)> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        crate::test_support::init_repo(root)?;
        fs::write(root.join(".gitignore"), "outputs/\n")?;
        fs::write(
            root.join(".loop.toml"),
            "[project]\nallowed_paths=['src/**']\nreadable_paths=['src/**']\n[checks.script]\nargv=['scripts/check']\n",
        )?;
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/value"), "baseline\n")?;
        fs::create_dir(root.join("scripts"))?;
        let script = root.join("scripts/check");
        fs::write(&script, "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(script, fs::Permissions::from_mode(0o755))?;
        git_bytes(root, &["add", "."])?;
        git_bytes(root, &["commit", "--quiet", "-m", "baseline"])?;
        let rt = Runtime::for_test(root)?;
        let base = rt.base()?.unwrap();
        Ok((dir, rt, base))
    }

    #[test]
    fn private_views_and_snapshots_never_register_linked_worktrees() -> Result<()> {
        let (_dir, rt, base) = fixture()?;
        let before = git_text(&rt.root, &["worktree", "list", "--porcelain"])?;
        fs::write(rt.root.join("src/value"), "operator edits")?;
        {
            let research = rt.session_worktree(None, None, false)?;
            let blind = rt.session_worktree(None, None, true)?;
            assert!(research.as_ref().join(".git").is_dir());
            assert!(!blind.as_ref().join(".git").exists());
            assert_eq!(
                git_text(&rt.root, &["worktree", "list", "--porcelain"])?,
                before
            );
            assert_eq!(head_sha(research.as_ref(), "HEAD")?, Some(base));
            assert_eq!(
                fs::read_to_string(research.as_ref().join("src/value"))?,
                "baseline\n"
            );
            assert!(!blind.as_ref().join("src/value").exists());
            fs::write(research.as_ref().join("src/value"), "worker edits")?;
            assert_eq!(
                fs::read_to_string(rt.root.join("src/value"))?,
                "operator edits"
            );
        }
        assert_eq!(
            git_text(&rt.root, &["worktree", "list", "--porcelain"])?,
            before
        );
        Ok(())
    }

    #[test]
    fn narrower_replan_preserves_only_retained_checkpoint_changes() -> Result<()> {
        let (_dir, rt, base) = fixture()?;
        let tree = rt.worktree(&base)?;
        let original = ["src/new".into(), "src/value".into()];
        fs::write(tree.as_ref().join("src/new"), "keep")?;
        fs::remove_file(tree.as_ref().join("src/value"))?;
        let head = rt
            .checkpoint(tree.as_ref(), &base, &original, "original")?
            .unwrap();
        for (name, retained) in [("new", &original[..1]), ("deletion", &original[1..])] {
            let saved = rt.retain_checkpoint(&base, &head, retained, name)?.unwrap();
            rt.verify_diff(&base, &saved, retained)?;
            assert_eq!(
                diff_paths(&rt.root, &[&base, &saved])?,
                retained.iter().cloned().collect()
            );
            assert!(git_text(&rt.root, &["diff", &saved, &head, "--", &retained[0]])?.is_empty());
        }
        assert_eq!(
            rt.retain_checkpoint(&base, &head, &["unused".into()], "none")?,
            None
        );
        Ok(())
    }

    #[test]
    fn audit_native_test_first_scope_and_recovery() -> Result<()> {
        let (_repo, rt, base) = fixture()?;
        let task = rt.store.write(|db| db.add_local(
            &crate::settings::spec_from_text("test first")?,
            json!({"allowed":[],"checkpoint":base,"regression":{"test_first":true,"test_paths":["src/value"]}}),
        ))?;
        assert_eq!(task.implementation_paths()?, vec!["src/value"]);
        let tree = rt.worktree(&base)?;
        fs::write(tree.as_ref().join("src/value"), "rewritten\n")?;
        let before = rt.store.write(|db| db.start(&task))?;
        rt.checkpoint(tree.as_ref(), &base, &[], &before)?;
        assert!(rt.interrupted_checkpoint(&task, &before)?.is_some());
        let task = rt.store.write(|db| {
            db.abandon(&before)?;
            db.patch_task(
                &task,
                "implement",
                "regression_reproduced",
                json!({"regression_red":{"head":base}}),
                json!({}),
            )
        })?;
        assert!(task.implementation_paths()?.is_empty());
        assert!(rt.interrupted_checkpoint(&task, &before).is_err());
        let tree = rt.worktree(&base)?;
        fs::write(tree.as_ref().join("src/impl"), "fixed\n")?;
        let after = rt.store.write(|db| db.start(&task))?;
        rt.checkpoint(tree.as_ref(), &base, &[], &after)?;
        assert!(rt.interrupted_checkpoint(&task, &after)?.is_some());
        Ok(())
    }

    #[test]
    fn audit_check_cannot_rewrite_input_for_next_check() -> Result<()> {
        let (_repo, mut rt, base) = fixture()?;
        let mut second = rt.settings.checks[0].clone();
        second.name = "verify".into();
        second.argv = vec!["/usr/bin/grep".into(), "fixed".into(), "src/value".into()];
        rt.settings.checks[0].argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo fixed >src/value".into(),
        ];
        rt.settings.checks.push(second);
        let tree = rt.worktree(&base)?;
        let error = rt.checks(tree.as_ref()).unwrap_err();
        assert!(error.to_string().contains("待验提交"));
        let tree = rt.worktree(&base)?;
        rt.settings.checks[0].argv[2] = "mkdir outputs && touch outputs/marker".into();
        rt.settings.checks[1].argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            "test -f outputs/marker".into(),
        ];
        let results = rt.checks(tree.as_ref())?;
        assert_eq!(results["script"]["exit"], 0);
        assert_eq!(results["verify"]["exit"], 1);
        assert!(!crate::engine::check_passed(&results["verify"]));
        // A live implementation probe can still examine an uncommitted fix.
        fs::write(tree.as_ref().join("src/value"), "fixed\n")?;
        rt.settings.checks[1].argv[2] = "grep -q fixed src/value".into();
        let probe = rt.run_registered_check(tree.as_ref(), &rt.settings.checks[1], false)?;
        assert_eq!(probe["exit"], 0);
        Ok(())
    }

    #[test]
    fn audit_diff_only_check_discloses_scope() -> Result<()> {
        let (_repo, mut rt, base) = fixture()?;
        rt.settings.checks[0].name = "git_diff_check".into();
        rt.settings.checks[0].argv = [
            "git",
            "show",
            "--check",
            "--format=",
            "--no-ext-diff",
            "--no-textconv",
            "HEAD",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let tree = rt.worktree(&base)?;
        let receipt = &rt.checks(tree.as_ref())?["git_diff_check"];
        assert_eq!(receipt["exit"], 0);
        assert_eq!(receipt["scope"], "diff_only");
        assert!(receipt["output"].as_str().unwrap().contains("功能未验证"));
        Ok(())
    }

    #[test]
    fn checkpoint_recovers_only_its_own_parent_run_and_files() -> Result<()> {
        let (_repo, rt, base) = fixture()?;
        let allowed = ["src/value".to_owned()];
        let tree = rt.worktree(&base)?;
        let path = tree.as_ref().to_owned();
        assert_eq!(locate_root(&path)?, path);
        assert_ne!(path, rt.root);
        fs::write(path.join(&allowed[0]), "candidate\n")?;
        let head = rt.checkpoint(&path, &base, &allowed, "run-1")?.unwrap();
        drop(tree);
        assert!(!path.exists());
        assert_eq!(
            git_text(&rt.root, &["worktree", "list", "--porcelain"])?
                .lines()
                .filter(|l| l.starts_with("worktree "))
                .count(),
            1
        );
        assert_eq!(rt.base()?.as_deref(), Some(base.as_str()));
        let spec = json!({"title":"Test", "objective":"test", "constraints":"test", "acceptance_criteria":"test"});
        let mut task = rt
            .store
            .write(|db| db.add_local(&spec, json!({"allowed":allowed,"checkpoint":base})))?;
        // A detached checkpoint without a recorded task owner cannot be adopted.
        assert!(rt.interrupted_checkpoint(&task, "run-1").is_err());
        assert_eq!(rt.interrupted_checkpoint(&task, "missing")?, None);
        let run = rt.store.write(|db| db.start(&task))?;
        let tree = rt.worktree(&base)?;
        fs::write(tree.as_ref().join(&allowed[0]), "retained candidate\n")?;
        let retained = rt
            .checkpoint(tree.as_ref(), &base, &allowed, &run)?
            .unwrap();
        let mut wrong_owner = task.clone();
        wrong_owner.revision += 1;
        assert!(rt.interrupted_checkpoint(&wrong_owner, &run).is_err());
        wrong_owner = task.clone();
        wrong_owner.id = crate::id();
        assert!(rt.interrupted_checkpoint(&wrong_owner, &run).is_err());
        let mut frozen = task.clone();
        frozen.data["regression"] = json!({"test_first":true,"test_paths":["src/value"]});
        frozen.data["regression_red"] = json!({"head":base});
        assert!(rt.interrupted_checkpoint(&frozen, &run).is_err());
        frozen.data["regression_red"] = Value::Null;
        frozen.data["regression"]["test_paths"] = json!(["src/tests"]);
        assert!(rt.interrupted_checkpoint(&frozen, &run).is_err());
        assert_eq!(
            rt.interrupted_checkpoint(&task, &run)?,
            Some(retained.clone())
        );
        assert_eq!(
            git_text(
                &rt.root,
                &[
                    "show",
                    "-s",
                    "--format=%(trailers:key=orbita-Task,valueonly)",
                    &retained
                ]
            )?,
            task.id
        );
        git_bytes(
            &rt.root,
            &["update-ref", "refs/pi-loop/checkpoints/other", &head],
        )?;
        assert!(rt.interrupted_checkpoint(&task, "other").is_err());
        task.data["allowed"] = json!(["src/another"]);
        assert!(rt.interrupted_checkpoint(&task, &run).is_err());
        task.data["allowed"] = json!(allowed);
        task.data["checkpoint"] = json!(head);
        assert!(rt.interrupted_checkpoint(&task, &run).is_err());

        let tree = rt.worktree(&base)?;
        fs::write(tree.as_ref().join(&allowed[0]), "another candidate\n")?;
        assert!(
            rt.checkpoint(tree.as_ref(), &base, &allowed, "run-1")
                .is_err()
        );
        assert_eq!(
            head_sha(&rt.root, "refs/pi-loop/checkpoints/run-1")?,
            Some(head)
        );
        Ok(())
    }

    #[test]
    fn authorizes_worktree_and_committed_files_including_type_changes() -> Result<()> {
        let (_repo, rt, base) = fixture()?;
        assert!(
            rt.authorize_changed(&BTreeSet::from(["sub/.GIT/config".into()]), &[], false)
                .is_err()
        );
        assert!(
            authorize(
                &BTreeSet::from([".git/config".to_owned()]),
                &[".git/config".to_owned()],
            )
            .is_err()
        );
        assert!(
            authorize(
                &BTreeSet::from(["sub/.GIT".to_owned()]),
                &["sub/.GIT".to_owned()],
            )
            .is_err()
        );
        let tree = rt.worktree(&base)?;
        let path = tree.as_ref();
        fs::remove_file(path.join("src/value"))?;
        symlink("missing", path.join("src/value"))?;
        let allowed = ["src/value".to_owned()];
        assert!(rt.checkpoint(path, &base, &allowed, "link").is_err());
        git_bytes(path, &["commit", "--quiet", "-am", "type change"])?;
        let link = head_sha(path, "HEAD")?.unwrap();
        assert!(rt.verify_diff(&base, &link, &allowed).is_err());
        git_bytes(path, &["restore", "--source", &base, "--", "src/value"])?;
        let reverted = rt.checkpoint(path, &link, &allowed, "revert")?.unwrap();
        assert_error(
            rt.verify_diff(&base, &reverted, &allowed),
            "no file changes",
        );
        Ok(())
    }

    #[test]
    fn transplants_binary_checkpoint_onto_advanced_base_and_cleans_conflicts() -> Result<()> {
        let (_repo, rt, base) = fixture()?;
        let allowed = ["src/value".to_owned()];
        let tree = rt.worktree(&base)?;
        let contents = b"binary\0\xff\n";
        fs::write(tree.as_ref().join("src/value"), contents)?;
        let previous = rt
            .checkpoint(tree.as_ref(), &base, &allowed, "old")?
            .unwrap();
        drop(tree);
        fs::write(rt.root.join("src/other"), "other\n")?;
        git_bytes(&rt.root, &["add", "src/other"])?;
        git_bytes(&rt.root, &["commit", "-qm", "advance"])?;
        let next = rt.base()?.unwrap();
        let transplanted = rt
            .transplant(&base, &previous, &next, &allowed, "rebased")?
            .unwrap();
        assert_eq!(
            git_text(&rt.root, &["show", "-s", "--format=%P", &transplanted])?,
            next
        );
        assert_eq!(
            git_bytes(&rt.root, &["show", &format!("{transplanted}:src/value")])?,
            contents
        );
        fs::write(rt.root.join("src/value"), b"different\0data\n")?;
        git_bytes(&rt.root, &["commit", "-qam", "conflict"])?;
        assert!(
            rt.transplant(
                &base,
                &previous,
                &rt.base()?.unwrap(),
                &allowed,
                "conflicted"
            )?
            .is_none()
        );
        assert_eq!(
            fs::read_dir(rt.store.directory.join("snapshots"))?.count(),
            0
        );
        Ok(())
    }

    #[test]
    fn github_base_fetches_requested_commit_and_prefers_recorded_baseline() -> Result<()> {
        let (_repo, rt, first) = fixture()?;
        let config = rt.root.join(".loop.toml");
        let github = "\n[github]\nrepository='owner/repo'\nbranch='main'\nworkflow='.github/workflows/ci.yml'\nrequired_job='unit'\n";
        fs::write(&config, fs::read_to_string(&config)? + github)?;
        let rt = Runtime::for_test(&rt.root)?;
        let peer = tempfile::tempdir()?;
        git_bytes(
            peer.path(),
            &[
                "clone",
                "--quiet",
                "--no-local",
                rt.root.to_str().unwrap(),
                ".",
            ],
        )?;
        git_bytes(
            peer.path(),
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=loop@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "upstream",
            ],
        )?;
        let second = head_sha(peer.path(), "HEAD")?.unwrap();
        git_bytes(
            &rt.root,
            &["remote", "add", "origin", peer.path().to_str().unwrap()],
        )?;
        assert_eq!(rt.base()?.as_deref(), Some(first.as_str()));
        assert!(head_sha(&rt.root, &second)?.is_none());
        assert_eq!(rt.fetch_base(&second)?, second);
        assert_eq!(
            head_sha(&rt.root, "refs/pi-loop/base")?,
            Some(second.clone())
        );
        assert_eq!(rt.base()?.as_deref(), Some(second.as_str()));
        rt.store.set_meta("base", &json!(first))?;
        assert_eq!(rt.base()?.as_deref(), Some(first.as_str()));
        assert_error(rt.fetch_base(&"f".repeat(40)), "moved during fetch");
        assert!(rt.fetch_base("refs/heads/main").is_err());
        Ok(())
    }

    #[test]
    fn publication_checks_fetch_and_push_urls_and_leases() -> Result<()> {
        let (_repo, rt, base) = fixture()?;
        let remote = tempfile::tempdir()?;
        git_bytes(remote.path(), &["init", "--bare", "--quiet", "--template="])?;
        git_bytes(
            &rt.root,
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        )?;
        let branch = "pi-loop/task";
        assert_eq!(rt.remote_head(branch)?, None);
        rt.push(branch, &base, None)?;
        git_bytes(&rt.root, &["commit", "--allow-empty", "-qm", "second"])?;
        let next = rt.base()?.unwrap();
        assert!(rt.push(branch, &next, None).is_err());
        assert!(rt.push(branch, &next, Some(&"f".repeat(40))).is_err());
        assert_eq!(rt.remote_head(branch)?.as_deref(), Some(base.as_str()));
        rt.push(branch, &next, Some(&base))?;
        assert_eq!(rt.remote_head(branch)?, Some(next));
        assert!(rt.remote_head("task:other").is_err());
        assert!(rt.remote_head("../main").is_err());
        git_bytes(
            &rt.root,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:Owner/Repo.git",
            ],
        )?;
        git_bytes(
            &rt.root,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://github.com/owner/repo/",
            ],
        )?;
        verify_origin(&rt.root, "owner/repo")?;
        git_bytes(
            &rt.root,
            &[
                "remote",
                "set-url",
                "--add",
                "--push",
                "origin",
                "https://github.com/owner/another",
            ],
        )?;
        assert!(verify_origin(&rt.root, "owner/repo").is_err());
        Ok(())
    }

    #[test]
    fn check_requires_the_configured_executable_name() -> Result<()> {
        let bin = tempfile::tempdir()?;
        let path = bin.path();
        symlink("/bin/sh", path.join("python3"))?;
        check_executable(path, "python3", path.as_os_str())?;
        assert!(check_executable(path, "python", path.as_os_str()).is_err());
        Ok(())
    }

    #[test]
    fn relative_checks_use_candidate_and_resolve_executables() -> Result<()> {
        let (_repo, rt, base) = fixture()?;
        let tree = rt.worktree(&base)?;
        let path = tree.as_ref();
        let script = path.join("scripts/check");
        fs::write(
            &script,
            r#"#!/bin/sh
set -eu
test -z "${ORBITA_TELEGRAM_TOKEN+x}"
echo fixture-marker
exit "$1"
"#,
        )?;
        for (command, exit) in [("./scripts/check", 0), ("scripts/check", 7)] {
            assert_eq!(check_executable(path, command, path.as_os_str())?, script);
            let receipt =
                rt.run_check(path, &[command.into(), exit.to_string()], "fixture-marker")?;
            assert_eq!(receipt["exit"], exit, "{receipt}");
            assert_eq!(receipt["scan_failure_matched"], true);
        }
        fs::remove_file(&script)?;
        assert!(check_executable(path, "scripts/check", path.as_os_str()).is_err());
        symlink(rt.root.join("scripts/check"), &script)?;
        assert!(check_executable(path, "scripts/check", path.as_os_str()).is_err());
        Ok(())
    }

    #[test]
    fn timed_out_check_stops_and_leaves_no_scratch_dir() -> Result<()> {
        let (_repo, mut rt, base) = fixture()?;
        rt.settings.check_timeout = 1;
        let tree = rt.worktree(&base)?;
        let error = rt
            .run_check(
                tree.as_ref(),
                &["/bin/sh".into(), "-ec".into(), "exec /bin/sleep 30".into()],
                "",
            )
            .unwrap_err();
        assert!(format!("{error:#}").starts_with("Process exceeded its 1s deadline"));
        assert!(
            !fs::read_dir(&rt.store.directory)?
                .flatten()
                .any(|e| e.file_name().as_bytes().starts_with(b"check-"))
        );
        Ok(())
    }

    #[test]
    fn zero_exit_does_not_override_bad_assertion_receipts() {
        let receipt = |stdout: &str| {
            check_result(
                Path::new("/tmp/tree"),
                Output {
                    stdout: stdout.as_bytes().to_vec(),
                    stderr: vec![],
                    status: ExitStatus::from_raw(0),
                },
                "",
                "",
            )
        };
        for output in [
            "ORBITA_ASSERTION count fail wrong",
            "PI_LOOP_ASSERTION count fail wrong",
            "PI_LOOP_ASSERTION count pass ok",
            "ORBITA_ASSERTION count pass ok\nORBITA_ASSERTION count fail wrong",
            "ORBITA_ASSERTION count skip ignored",
            "ORBITA_ASSERTION count pass",
        ] {
            assert!(!crate::engine::check_passed(&receipt(output)), "{output}");
        }
        let rows = (0..65)
            .map(|id| format!("ORBITA_ASSERTION id{id} pass ok\n"))
            .collect::<String>();
        assert!(!crate::engine::check_passed(&receipt(&rows)));
        assert!(crate::engine::check_passed(&receipt(
            "ORBITA_ASSERTION count pass 0"
        )));
        assert!(crate::engine::check_passed(&receipt("ordinary output")));
    }

    #[test]
    fn marker_and_digest_cover_complete_normalized_output() {
        let normalized = format!(
            "<worktree>/test: first error\n{}marker{}\nend",
            "雪".repeat(6000),
            "雪".repeat(6000),
        );
        let receipt = check_result(
            Path::new("/tmp/tree"),
            Output {
                stdout: normalized
                    .replace("<worktree>", "/tmp/tree")
                    .trim_end_matches("\nend")
                    .as_bytes()
                    .to_vec(),
                stderr: b"end\n".to_vec(),
                status: ExitStatus::from_raw(4 << 8),
            },
            "marker",
            "first error",
        );
        assert_eq!(receipt["regression_failure_matched"], true);
        assert_eq!(receipt["exit"], 4);
        assert_eq!(receipt["scan_failure_matched"], true);
        let saved = receipt["output"].as_str().unwrap();
        let review = check_output_excerpt(saved, 1000);
        for (excerpt, limit) in [(saved, 8000), (review.as_ref(), 1000)] {
            assert_eq!(excerpt.chars().count(), limit);
            assert!(excerpt.starts_with("<worktree>/test: first error\n"));
            assert!(excerpt.ends_with("\nend"));
            assert_eq!(excerpt.matches("[output truncated]").count(), 1);
            assert!(!excerpt.contains("marker"));
        }
        assert_eq!(
            receipt["output_digest"],
            format!("{:x}", Sha256::digest(normalized.as_bytes()))
        );
    }

    #[test]
    fn ended_development_and_brainstorming_tasks_retain_worktrees_without_proof() -> Result<()> {
        let (temp, rt, base) = fixture()?;
        let (dev, active, brainstorm) = rt.store.write(|db| {
            let spec = crate::brainstorming::spec_from_text("Brainstorm checkout")?;
            Ok((
                db.add_description("Finish checkout")?,
                db.add_description("Keep active sibling")?,
                db.add_fixture(&spec, json!({}), crate::store::TaskMode::Brainstorming)?,
            ))
        })?;
        let active_tree = rt.task_worktree(&active, &base)?;
        let external = temp.path().join("external-user-wt");
        let zombie = rt.store.directory.join("worktrees/tree-zombie");
        for path in [&external, &zombie] {
            git_text(
                &rt.root,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    "--",
                    path.to_str().unwrap(),
                    &base,
                ],
            )?;
        }
        fs::remove_dir_all(zombie)?;
        let mut ended = Vec::new();
        for (task, phase, event) in [
            (dev, "done", "candidate_approved"),
            (brainstorm, "cancelled", "brainstorm_decided"),
        ] {
            let path = rt.task_worktree(&task, &base)?.as_ref().to_owned();
            let task = rt.store.write(|db| {
                db.test_transition(&db.get(&task.id)?, phase, event, Value::Null, Value::Null)
            })?;
            assert!(!rt.cleanup_task_worktree(&task)?);
            ended.push((task, path));
        }
        let listing = || git_text(&rt.root, &["worktree", "list", "--porcelain"]);
        let before = listing()?;
        assert_eq!(rt.cleanup_ended_worktrees()?, 0);
        assert_eq!(listing()?, before);
        assert!(active_tree.as_ref().exists());
        assert!(external.exists());
        for (task, path) in ended {
            assert_eq!(
                rt.store.task_settlement(&task),
                crate::store::SettlementState::Active
            );
            assert!(
                rt.store
                    .directory
                    .join("worktree-locks")
                    .join(&task.id)
                    .exists()
            );
            assert_eq!(
                git_text(&path, &["symbolic-ref", "HEAD"])?,
                task.review_refs()?.0
            );
            assert_eq!(head_sha(&path, "HEAD")?.as_ref(), Some(&base));
        }
        Ok(())
    }
}
