//! One persistent Git worktree per root task.
//!
//! Dropping a checkout releases the lease and leaves the directory registered.
//! Removal happens only through [`cleanup_task_worktree_in`], and only after a
//! merge proof or an explicit root rejection still verifies.

use std::fs::{File, TryLockError};
mod recovery;

use anyhow::Context;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::*;
use crate::store::{SettlementState, Store, TaskMode};

pub(crate) fn root_task_id(task: &Task) -> &str {
    task.data["workspace_root_id"]
        .as_str()
        .or(task.parent_id.as_deref())
        .unwrap_or(task.id.as_str())
}

fn branch_ref(task: &Task) -> Result<String> {
    ensure!(crate::valid_id(&task.id), "Invalid task identity.");
    if task.mode == TaskMode::Brainstorming {
        return Ok(format!("refs/heads/loop-task/{}", task.id));
    }
    ensure!(
        task.branch.split('/').count() == 2
            && task.branch.split('/').all(|part| !part.is_empty()
                && part
                    .split('-')
                    .all(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()))),
        "Invalid task branch identity."
    );
    let reference = format!("refs/heads/{}", task.branch);
    safe_ref(&reference)?;
    Ok(reference)
}

impl Task {
    /// A child has its own checkpoint refs even when it shares the root checkout.
    pub(crate) fn review_refs(&self) -> Result<(String, String)> {
        Ok((branch_ref(self)?, owner_ref(self)))
    }
}

fn owner_ref(task: &Task) -> String {
    format!("refs/pi-loop/task-heads/{}", task.id)
}

fn child_ref(root_id: &str, child_id: &str, kind: &str) -> Result<String> {
    let reference = format!("refs/pi-loop/task-checkpoints/{root_id}/{child_id}/{kind}");
    safe_ref(&reference)?;
    Ok(reference)
}

pub(super) fn write_refs(root: &Path, commands: &str) -> Result<()> {
    checked(
        run_git(
            &mut git_command(root, &["update-ref", "--no-deref", "--stdin"]),
            Some(commands.as_bytes()),
        )?,
        "update task refs",
    )?;
    Ok(())
}

pub(super) fn move_attached_tip(
    task: &Task,
    tree: &Path,
    old: &str,
    new: &str,
    extra: &str,
) -> Result<()> {
    let branch = branch_ref(task)?;
    ensure!(
        git_text(tree, &["symbolic-ref", "HEAD"])? == branch,
        "The worktree left its assigned task branch."
    );
    write_refs(
        tree,
        &format!(
            "update {branch} {new} {old}\nupdate {} {new} {old}\n{extra}",
            owner_ref(task)
        ),
    )
}

/// Commit on the shared root checkout and keep the child branch ref and checkpoint refs.
pub(super) fn move_shared_child_tip(
    store: &Store,
    child: &Task,
    tree: &Path,
    old: &str,
    new: &str,
    extra: &str,
    paths: &BTreeSet<String>,
) -> Result<()> {
    let root_task = store.get(root_task_id(child))?;
    root_task.require_current_workspace()?;
    ensure!(
        root_task_id(child) == root_task.id,
        "A child checkpoint must name its root task."
    );
    let mut commands = String::new();
    let branch = branch_ref(&root_task)?;
    ensure!(
        git_text(tree, &["symbolic-ref", "HEAD"])? == branch,
        "Child checkout left its root branch."
    );
    commands.push_str(&format!(
        "update {branch} {new} {old}\nupdate {} {new} {old}\n",
        owner_ref(&root_task)
    ));
    if !child.branch.is_empty() {
        let child_branch = branch_ref(child)?;
        ensure!(
            !registered_worktrees(tree)?
                .into_iter()
                .any(|entry| { entry.branch.as_deref() == Some(child_branch.as_str()) }),
            "The child branch is checked out in another worktree."
        );
        let child_owner = owner_ref(child);
        let prior = head_sha(tree, &child_branch)?;
        ensure!(
            prior == head_sha(tree, &child_owner)?,
            "The child branch is not owned by this task."
        );
        for reference in [child_branch, child_owner] {
            match &prior {
                Some(prior) => commands.push_str(&format!("update {reference} {new} {prior}\n")),
                None => commands.push_str(&format!("create {reference} {new}\n")),
            }
        }
    }
    for kind in ["input", "output"] {
        let reference = child_ref(&root_task.id, &child.id, kind)?;
        if kind == "input" && head_sha(tree, &reference)?.is_some() {
            continue;
        }
        match head_sha(tree, &reference)? {
            Some(prior) if kind == "output" => {
                commands.push_str(&format!("update {reference} {new} {prior}\n"));
            }
            None => {
                let value = if kind == "input" { old } else { new };
                commands.push_str(&format!("create {reference} {value}\n"));
            }
            Some(_) => {}
        }
    }
    commands.push_str(extra);
    write_refs(tree, &commands)?;
    if let Some(mut record) = load_record(&store.directory, &root_task.id)? {
        let entry = record
            .child_checkpoints
            .entry(child.id.clone())
            .or_insert(ChildCheckpoint {
                input: old.to_owned(),
                output: None,
                paths: Vec::new(),
                requested: None,
            });
        if entry.input.is_empty() {
            entry.input = old.to_owned();
        }
        entry.output = Some(new.to_owned());
        entry.paths.extend(paths.iter().cloned());
        entry.paths.sort();
        entry.paths.dedup();
        record.head = new.to_owned();
        save_record(&store.directory, &record)?;
    }
    Ok(())
}

fn stable_directory(state_dir: &Path, root_id: &str) -> Result<PathBuf> {
    ensure!(crate::valid_id(root_id), "Invalid task identity.");
    Ok(state_dir.join("worktrees").join("tasks").join(root_id))
}

impl Store {
    pub fn task_worktree_directory(&self, task: &Task) -> Result<PathBuf> {
        stable_directory(&self.directory, root_task_id(task))
    }
}

pub(crate) fn task_worktree_paths_in(state_dir: &Path, task: &Task) -> Vec<PathBuf> {
    if state_dir.as_os_str().is_empty() {
        return Vec::new();
    }
    stable_directory(state_dir, root_task_id(task))
        .into_iter()
        .collect()
}

pub(crate) fn task_has_worktree_in(state_dir: &Path, task: &Task) -> bool {
    task_worktree_paths_in(state_dir, task)
        .into_iter()
        .any(|path| path.symlink_metadata().is_ok())
}

pub(crate) fn task_settlement_in(state_dir: &Path, task: &Task) -> SettlementState {
    if !task.terminal() && !current_root_rejection(task) {
        return SettlementState::Active;
    }
    let pending = load_record(state_dir, root_task_id(task))
        .ok()
        .flatten()
        .is_some_and(|record| {
            record.retention == "pending_removal"
                || record
                    .removal
                    .as_ref()
                    .is_some_and(|removal| !removal.completed)
        });
    if pending && task_has_worktree_in(state_dir, task) {
        SettlementState::PendingCleanup
    } else if task_has_worktree_in(state_dir, task) {
        // Done is not permission to delete. The directory is still the task scene.
        SettlementState::Active
    } else {
        SettlementState::Settled
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeProof {
    pub target_branch: String,
    pub target_tip: String,
    pub base: String,
    pub head: String,
    pub merge: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChildCheckpoint {
    pub input: String,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub requested: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct RemovalIntent {
    kind: String,
    proof: Value,
    completed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct WorkspaceRecord {
    version: u32,
    root_task_id: String,
    path: String,
    branch: String,
    base: String,
    target_branch: String,
    head: String,
    repository_root: String,
    retention: String,
    retention_reason: String,
    #[serde(default, skip_serializing)]
    legacy: bool,
    restored: bool,
    removal: Option<RemovalIntent>,
    child_checkpoints: std::collections::BTreeMap<String, ChildCheckpoint>,
    inputs: Value,
    input_revision: i64,
    cleanup_checked: bool,
    cleanup_block: Option<String>,
    registered: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct WorkspaceStatus {
    pub root_task_id: String,
    pub path: PathBuf,
    pub branch: String,
    pub base: String,
    pub target_branch: String,
    pub head: Option<String>,
    pub exists: bool,
    pub registered: bool,
    pub dirty: bool,
    pub retention: String,
    pub retention_reason: String,
    pub removal_eligible: bool,
}

fn record_file(state_dir: &Path, root_id: &str) -> PathBuf {
    state_dir.join("workspaces").join(format!("{root_id}.json"))
}

fn load_record(state_dir: &Path, root_id: &str) -> Result<Option<WorkspaceRecord>> {
    ensure!(crate::valid_id(root_id), "Invalid task identity.");
    let path = record_file(state_dir, root_id);
    let Some(text) = crate::state::optional_file(fs::read_to_string(&path))? else {
        return Ok(None);
    };
    let record: WorkspaceRecord = serde_json::from_str(&text)
        .with_context(|| format!("Unreadable workspace record {}", path.display()))?;
    ensure!(
        record.version == 2
            && !record.legacy
            && record.root_task_id == root_id
            && Path::new(&record.path) == stable_directory(state_dir, root_id)?,
        "Unsupported or misplaced workspace record {}",
        path.display()
    );
    Ok(Some(record))
}

fn save_record(state_dir: &Path, record: &WorkspaceRecord) -> Result<()> {
    persist_record(state_dir, record)?;
    mirror_retention(state_dir, record)
}

pub(crate) fn retention_for_task(state_dir: &Path, task: &Task) -> Result<Option<Value>> {
    if state_dir.as_os_str().is_empty() || !crate::valid_id(&task.id) {
        return Ok(None);
    }
    Ok(load_record(state_dir, root_task_id(task))?
        .as_ref()
        .map(retention_value))
}

fn persist_record(state_dir: &Path, record: &WorkspaceRecord) -> Result<()> {
    ensure!(
        crate::valid_id(&record.root_task_id),
        "Invalid task identity."
    );
    let dir = state_dir.join("workspaces");
    private_directory(&dir)?;
    let path = record_file(state_dir, &record.root_task_id);
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    tmp.write_all(&serde_json::to_vec_pretty(record)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn retention_value(record: &WorkspaceRecord) -> Value {
    let mut value = json!({
        "path": record.path,
        "available": record.registered && record.retention != "removed",
        "removed": record.retention == "removed",
        "retention_reason": record.retention_reason,
        "registered": record.registered,
        "branch": record.branch,
        "base_sha": record.base,
        "root_task_id": record.root_task_id,
        "restored": record.restored,
        "child_checkpoints": record.child_checkpoints,
        "inputs":record.inputs,
        "head_sha": record.head,
        "target_branch": record.target_branch,
        "cleanup_checked": record.cleanup_checked,
        "cleanup_block": record.cleanup_block,
    });
    if let Some(removal) = &record.removal
        && removal.completed
    {
        value["removal_proof"] = json!({"cause": removal.kind, "proof": removal.proof});
    }
    value
}

fn mirror_retention(state_dir: &Path, record: &WorkspaceRecord) -> Result<()> {
    let store = Store::at(state_dir);
    let value = retention_value(record);
    store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_set(data, '$.worktree_retention', json(?1)) WHERE id=?2
             OR json_extract(data,'$.workspace_root_id')=?2",
            (&value, &record.root_task_id),
        )?;
        db.set_meta(
            &format!("workspace:{}", record.root_task_id),
            &json!(record),
        )
    })
}

struct RegisteredWorktree {
    path: PathBuf,
    head: Option<String>,
    branch: Option<String>,
    locked_reason: Option<String>,
    prunable: bool,
}

fn registered_worktrees(root: &Path) -> Result<Vec<RegisteredWorktree>> {
    let listing = git_bytes(root, &["worktree", "list", "--porcelain", "-z"])?;
    let mut entries = Vec::new();
    for record in String::from_utf8_lossy(&listing).split("\0\0") {
        let mut fields = record.split('\0').filter(|field| !field.is_empty());
        let Some(first) = fields.next() else {
            continue;
        };
        let Some(raw_path) = first.strip_prefix("worktree ") else {
            continue;
        };
        let mut head = None;
        let mut branch = None;
        let mut locked_reason = None;
        let mut prunable = false;
        for field in fields {
            if let Some(sha) = field.strip_prefix("HEAD ") {
                head = Some(sha.to_owned());
            } else if let Some(name) = field.strip_prefix("branch ") {
                branch = Some(name.to_owned());
            } else if let Some(reason) = field.strip_prefix("locked ") {
                locked_reason = Some(reason.to_owned());
            } else if field == "locked" {
                locked_reason = Some(String::new());
            } else if field == "prunable" || field.starts_with("prunable ") {
                prunable = true;
            }
        }
        entries.push(RegisteredWorktree {
            path: PathBuf::from(raw_path),
            head,
            branch,
            locked_reason,
            prunable,
        });
    }
    Ok(entries)
}

fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn managed_path(state_dir: &Path, path: &Path) -> bool {
    let root = state_dir.join("worktrees");
    path.strip_prefix(&root).is_ok_and(|rel| {
        !rel.as_os_str().is_empty()
            && rel
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
    }) && path
        .ancestors()
        .take_while(|p| *p != state_dir)
        .all(|p| match p.symlink_metadata() {
            Ok(meta) => meta.is_dir(),
            Err(err) => err.kind() == std::io::ErrorKind::NotFound,
        })
}

fn try_lease(state_dir: &Path, root_id: &str) -> Result<Option<File>> {
    let dir = state_dir.join("worktree-locks").join(root_id);
    if !dir.exists() {
        private_directory(&dir)?;
    }
    let file = File::open(&dir)?;
    // A concurrently spawned Git process can briefly inherit the descriptor
    // between fork and exec. Never take over a live lease.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(err) => return Err(err.into()),
        }
    }
}

fn marker_for(root_id: &str) -> String {
    format!("pi-loop-retained-v2-{root_id}")
}

fn obstruction(path: &Path) -> Result<Option<String>> {
    let unmerged = git_bytes(path, &["ls-files", "--unmerged", "-z"])?;
    if unmerged.iter().any(|byte| *byte != 0) {
        return Ok(Some("unresolved conflicts".to_owned()));
    }
    if !git_bytes(
        path,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
        ],
    )?
    .is_empty()
    {
        return Ok(Some("ignored files are present".into()));
    }
    let changed = changed_paths(path)?;
    if !changed.is_empty() {
        return Ok(Some(format!(
            "uncommitted or untracked files: {}",
            changed.into_iter().take(8).collect::<Vec<_>>().join(", ")
        )));
    }
    Ok(None)
}

fn validate_scene(
    root: &Path,
    state: &Path,
    record: &WorkspaceRecord,
    allow_unlocked: bool,
) -> Result<()> {
    let path = Path::new(&record.path);
    ensure!(
        managed_path(state, path)
            && path.canonicalize()? == path
            && path == stable_directory(state, &record.root_task_id)?,
        "Untrusted task workspace path."
    );
    ensure!(
        repository_common(root)? == Path::new(&record.repository_root)
            && repository_common(path)? == Path::new(&record.repository_root)
            && git_directory(path, &["rev-parse", "--show-toplevel"])? == path,
        "Workspace repository changed."
    );
    let entry = registered_worktrees(root)?
        .into_iter()
        .find(|e| e.path == path && !e.prunable)
        .context("Workspace registration is missing.")?;
    let branch = format!("refs/heads/{}", record.branch);
    safe_ref(&branch)?;
    let marker = marker_for(&record.root_task_id);
    ensure!(
        entry.locked_reason.as_deref() == Some(&marker)
            || (allow_unlocked && entry.locked_reason.is_none()),
        "Workspace lock identity changed."
    );
    let head = head_sha(path, "HEAD")?;
    ensure!(
        entry.branch.as_deref() == Some(&branch)
            && git_text(path, &["symbolic-ref", "HEAD"])? == branch
            && (head.is_none() || head == entry.head)
            && head
                == head_sha(
                    root,
                    &format!("refs/pi-loop/task-heads/{}", record.root_task_id)
                )?,
        "Workspace branch, owner ref or HEAD changed outside the scheduler."
    );
    Ok(())
}

impl Runtime {
    pub(crate) fn task_worktree(&self, task: &Task, sha: &str) -> Result<Worktree> {
        ensure!(valid_sha(sha), "Invalid task checkout SHA.");
        self.open_checkout(task, Some(sha), false, true)
    }

    pub(crate) fn role_workspace(
        &self,
        task: &Task,
        base: Option<&str>,
        shared: bool,
    ) -> Result<Worktree> {
        let base = base
            .filter(|b| valid_sha(b))
            .map(str::to_owned)
            .or(self.base()?);
        self.open_checkout(task, base.as_deref(), shared, false)
    }

    pub(crate) fn advance_workspace(
        &self,
        task: &Task,
        path: &Path,
        old: &str,
        new: &str,
    ) -> Result<()> {
        ensure!(
            task.parent_id.is_none() && valid_sha(new),
            "Invalid root checkpoint."
        );
        let live = self.store.get(&task.id)?;
        ensure!(
            live.generation == task.generation && !current_root_rejection(&live),
            "Task changed while writing documents."
        );
        move_attached_tip(task, path, old, new, "")?;
        // The caller has an open SQLite write transaction. Db::save mirrors
        // the durable record in that same transaction.
        let mut record =
            load_record(&self.store.directory, &task.id)?.context("Missing workspace identity.")?;
        record.head = new.to_owned();
        persist_record(&self.store.directory, &record)
    }

    pub(super) fn record_workspace_head(&self, task: &Task, new: &str) -> Result<()> {
        let mut record =
            load_record(&self.store.directory, &task.id)?.context("Missing workspace identity.")?;
        record.head = new.to_owned();
        save_record(&self.store.directory, &record)
    }

    /// Restore a registered, current local checkout from its verified checkpoint.
    pub fn continue_workspace(&self, id: &str) -> Result<Task> {
        ensure!(lifecycle_enabled(), "Workspace scheduling is disabled.");
        // A concurrently spawned process can briefly retain the inherited lock
        // until exec. A live writer must still prevent recovery.
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        let _runtime = loop {
            if let Some(lock) = crate::state::try_runtime_lock(&self.store.directory)? {
                break lock;
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "Stop the active runtime before restoring a workspace."
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let id = self.store.get(id)?.id;
        let _guard = self.store.lock(&id)?;
        let task = self.store.get(&id)?;
        task.require_current_workspace()?;
        ensure!(
            task.parent_id.is_none() && task.source == "local",
            "Select a local root task with a current delivery."
        );
        ensure!(
            task.mode != TaskMode::Brainstorming
                || task.data["brainstorm_owner"] == crate::brainstorming::local_actor()?["user_id"],
            "Only the recorded owner may restore the workspace."
        );
        recovery::resume(self, &task)
    }

    pub fn prepare_task_workspace(&self, task: &Task) -> Result<Task> {
        task.require_current_workspace()?;
        if !lifecycle_enabled() {
            return Ok(task.clone());
        }
        ensure!(task.parent_id.is_none(), "Prepare the root task first.");
        let base = self.task_base(task)?;
        if base.is_some() || task.mode == TaskMode::Brainstorming {
            let _checkout = self.open_checkout(task, base.as_deref(), false, false)?;
        }
        self.store.get(&task.id)
    }

    pub fn workspace_status(&self, task: &Task) -> Result<WorkspaceStatus> {
        let root_id = root_task_id(task).to_owned();
        let path = self.store.task_worktree_directory(task)?;
        let record = load_record(&self.store.directory, &root_id)?;
        let exists = path.symlink_metadata().is_ok();
        let registered = exists
            && registered_worktrees(&self.root)?
                .into_iter()
                .any(|entry| same_path(&entry.path, &path) && !entry.prunable);
        let (head, dirty) = if registered {
            (head_sha(&path, "HEAD")?, obstruction(&path)?.is_some())
        } else {
            (None, false)
        };
        let removal_eligible = record.as_ref().is_some_and(|r| {
            r.removal.as_ref().is_some_and(|item| !item.completed) && r.cleanup_block.is_none()
        });
        let (branch, base, target_branch, retention, retention_reason) = match record {
            Some(r) => (
                r.branch,
                r.base,
                r.target_branch,
                r.retention,
                r.retention_reason,
            ),
            None => (
                task.branch.clone(),
                String::new(),
                "unconfirmed".into(),
                if exists { "active" } else { "absent" }.into(),
                String::new(),
            ),
        };
        Ok(WorkspaceStatus {
            root_task_id: root_id,
            path,
            branch,
            base,
            target_branch,
            head,
            exists,
            registered,
            dirty,
            retention,
            retention_reason,
            removal_eligible,
        })
    }

    pub(crate) fn bind_merge_proof(&self, task: &Task, proof: &MergeProof) -> Result<bool> {
        ensure!(
            task.data["merge_commit"] == proof.merge && task.data["candidate"] == proof.head,
            "The merge receipt does not name this delivery."
        );
        self.cleanup_task_worktree(task)
    }

    fn open_checkout(
        &self,
        task: &Task,
        requested: Option<&str>,
        shared: bool,
        align: bool,
    ) -> Result<Worktree> {
        ensure!(lifecycle_enabled(), "Workspace scheduling is disabled.");
        let state = self.workspace_directory()?;
        let root_id = root_task_id(task);
        ensure!(crate::valid_id(root_id), "Invalid root task id.");
        // Serialize initial registration, then allow any number of frozen readers.
        let dir = state.join("worktree-locks").join(root_id);
        private_directory(&dir)?;
        let registration = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("registration"))?;
        registration.lock()?;
        let record = load_record(state, root_id)?;
        let path = stable_directory(state, root_id)?;
        ensure!(
            managed_path(state, &path),
            "Workspace path is outside the managed root."
        );
        let reading = shared
            && path.is_dir()
            && record.as_ref().is_some_and(|r| {
                r.registered
                    && (task.id == root_id || r.child_checkpoints.contains_key(&task.id))
                    && (task.id != root_id || r.input_revision == task.revision)
            });
        let lease = File::open(&dir)?;
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        loop {
            match if reading {
                lease.try_lock_shared()
            } else {
                lease.try_lock()
            } {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(err) => return Err(err).context("The task worktree is in use."),
            }
        }
        let mut root = self.store.get(root_id)?;
        let child = (task.id != root.id)
            .then(|| self.store.get(&task.id))
            .transpose()?;
        let live = child.as_ref().unwrap_or(&root);
        ensure!(
            live.generation == task.generation && root_task_id(live) == root.id,
            "Task changed before checkout."
        );
        root.require_current_workspace()?;
        if let Some(child) = child {
            child.require_current_workspace()?;
        }
        if root.mode == TaskMode::Development && root.branch.is_empty() {
            root.branch = self.store.write(|db| db.ensure_task_branch(&root, None))?;
        }
        let reference = branch_ref(&root)?;
        let branch = reference.trim_start_matches("refs/heads/");
        let common = repository_common(&self.root)?;
        let creating = !path.exists();
        let mut r = if let Some(r) = record {
            ensure!(
                r.branch == branch
                    && Path::new(&r.repository_root) == common
                    && !matches!(r.retention.as_str(), "removed" | "restoring")
                    && r.removal.is_none(),
                "Workspace identity or retention changed."
            );
            r
        } else {
            ensure!(
                creating && !root.terminal() && root.data["worktree_retention"].is_null(),
                "The workspace registration is missing. Preserve the checkout for explicit recovery."
            );
            let target_branch = self.workspace_target(&root)?;
            let base = requested.unwrap_or_default().to_owned();
            let r = WorkspaceRecord {
                version: 2,
                root_task_id: root_id.to_owned(),
                path: path.display().to_string(),
                branch: branch.to_owned(),
                base: base.clone(),
                target_branch,
                head: base,
                repository_root: common.display().to_string(),
                retention: "creating".into(),
                retention_reason: "Workspace registration pending".into(),
                legacy: false,
                restored: false,
                removal: None,
                child_checkpoints: Default::default(),
                inputs: self.freeze_workspace_inputs(&root)?,
                input_revision: root.revision,
                cleanup_checked: false,
                cleanup_block: None,
                registered: false,
            };
            save_record(state, &r)?;
            r
        };
        if r.input_revision != root.revision {
            ensure!(!reading, "Input version changed during a shared read.");
            let old = std::mem::replace(&mut r.inputs, self.freeze_workspace_inputs(&root)?);
            r.input_revision = root.revision;
            if old != r.inputs {
                self.store.event(
                    "workspace_inputs_changed",
                    json!({"previous":old,"inputs":r.inputs,"recheck":"all dependent conclusions"}),
                    Some(&root),
                    None,
                )?;
            }
        }
        if creating {
            let owner = owner_ref(&root);
            let prior = head_sha(&self.root, &reference)?;
            ensure!(
                head_sha(&self.root, &owner)? == prior,
                "Workspace branch ownership changed."
            );
            let recover = r.registered;
            if recover {
                ensure!(
                    prior.as_deref().unwrap_or_default() == r.head,
                    "Missing checkout has no verified checkpoint."
                );
                ensure!(
                    !registered_worktrees(&self.root)?
                        .iter()
                        .any(|e| e.path == path),
                    "Workspace {} is missing but still registered. Runtime::continue_workspace can restore the verified checkpoint. Uncommitted edits may be lost.",
                    root.id
                );
            }
            private_directory(path.parent().context("Missing task directory.")?)?;
            let marker = marker_for(root_id);
            let mut add = git_command(
                &self.root,
                &["worktree", "add", "--lock", "--reason", &marker],
            );
            if !r.head.is_empty() {
                ensure!(valid_sha(&r.head), "Invalid workspace checkpoint.");
                if prior.is_none() {
                    write_refs(
                        &self.root,
                        &format!("create {reference} {0}\ncreate {owner} {0}\n", r.head),
                    )?;
                } else {
                    ensure!(prior.as_deref() == Some(&r.head), "Unexpected task tip.");
                }
                add.arg("--").arg(&path).arg(branch);
            } else {
                ensure!(prior.is_none(), "Unborn branch already exists.");
                add.args(["--orphan", "-b", branch, "--"]).arg(&path);
            }
            let result = run_git(&mut add, None)?;
            if r.head.is_empty()
                && result.status.code() == Some(129)
                && result.stderr.starts_with(b"error: unknown option `orphan'")
            {
                // Older Git needs a commit to register a worktree, even without checkout.
                // Keep the empty commit unreferenced so the first real commit has no parent.
                let mut tree = git_command(&self.root, &["mktree"]);
                let empty = checked(run_git(&mut tree, Some(b""))?, "create empty tree")?;
                let tree = std::str::from_utf8(&empty.stdout)?.trim();
                let seed = git_text(
                    &self.root,
                    &[
                        "-c",
                        "user.name=Orbita",
                        "-c",
                        "user.email=orbita@example.invalid",
                        "commit-tree",
                        tree,
                        "-m",
                        "Initialize detached worktree",
                    ],
                )?;
                let mut detached = git_command(
                    &self.root,
                    &[
                        "worktree",
                        "add",
                        "--lock",
                        "--reason",
                        &marker,
                        "--detach",
                        "--no-checkout",
                        "--",
                    ],
                );
                detached.arg(&path).arg(seed);
                checked(run_git(&mut detached, None)?, "add detached task worktree")?;
                git_bytes(&path, &["symbolic-ref", "HEAD", &reference])?;
            } else {
                checked(result, "add task worktree")?;
            }
            r.restored = recover;
            if recover {
                r.retention = "restoring".into();
                save_record(state, &r)?;
                validate_scene(&self.root, state, &r, false)?;
                recovery::restore_candidate(self, &root, &path)?;
            }
        }
        validate_scene(&self.root, state, &r, false)?;
        // A writable role can materialize drafts before it emits a checkpoint.
        // Verify the actual bytes of every supposedly unchanged tracked file first.
        if reading {
            verify_visible_index(&path)?;
        } else {
            changed_paths(&path)?;
        }
        let mut head = head_sha(&path, "HEAD")?.unwrap_or_default();
        if reading {
            ensure!(
                r.head == head,
                "Workspace changed. Reconcile before reading."
            );
            return Ok(Worktree(WorktreeDir::Persistent {
                path,
                _lease: lease,
            }));
        }
        if task.id != root_id
            && root.mode == TaskMode::Brainstorming
            && !r.child_checkpoints.contains_key(&task.id)
        {
            archive_managed_drafts(state, &path, &root)?;
        }
        if align
            && let Some(sha) = requested
            && sha != head
        {
            ensure!(
                !head.is_empty() && root.mode == TaskMode::Development,
                "The current workspace differs from the requested baseline. Preserving the checkout."
            );
            ensure!(
                obstruction(&path)?.is_none(),
                "Workspace has uncommitted or untracked files. Preserving edits."
            );
            // Only a scheduler-selected plan/checkpoint can move a clean owned branch.
            ensure!(
                task.phase == "plan"
                    || [
                        "checkpoint",
                        "candidate",
                        "assigned_base",
                        "previous_checkpoint"
                    ]
                    .iter()
                    .any(|key| task.data[*key] == sha),
                "Unrecognized workspace checkpoint."
            );
            git_bytes(&path, &["read-tree", "-m", "-u", &head, sha])?;
            move_attached_tip(&root, &path, &head, sha, "")?;
            head = sha.to_owned();
            if task.id == root.id && task.phase == "plan" && self.base()?.as_deref() == Some(sha) {
                r.base = sha.to_owned();
            }
        }
        if task.id != root.id {
            let input = child_ref(root_id, &task.id, "input")?;
            if head_sha(&self.root, &input)?.is_none() {
                write_refs(&self.root, &format!("create {input} {head}\n"))?;
            }
            r.child_checkpoints
                .entry(task.id.clone())
                .or_insert(ChildCheckpoint {
                    input: head.clone(),
                    output: None,
                    paths: vec![],
                    requested: requested.map(str::to_owned),
                });
        }
        r.head = head;
        r.registered = true;
        r.retention = "active".into();
        r.retention_reason = if r.restored {
            "Restored checkpoint. Uncommitted worktree content may be missing.".into()
        } else {
            "Awaiting verified merge or explicit root rejection".into()
        };
        save_record(state, &r)?;
        if creating {
            self.store
                .event("workspace_bound", retention_value(&r), Some(&root), None)?;
            if r.restored {
                bail!(
                    "Restored the verified checkpoint. The missing workspace may have contained uncommitted edits. Recheck the restored candidate before continuing."
                );
            }
        }
        if shared {
            lease.lock_shared()?;
        }
        Ok(Worktree(WorktreeDir::Persistent {
            path,
            _lease: lease,
        }))
    }

    pub(crate) fn task_base(&self, task: &Task) -> Result<Option<String>> {
        let owner = self.store.get(root_task_id(task))?;
        let target = owner.data["worktree_retention"]["target_branch"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or(self.workspace_target(&owner)?);
        if target == "unconfirmed"
            || self
                .settings
                .github
                .as_ref()
                .is_some_and(|g| g.branch == target)
        {
            return self.base();
        }
        let reference = format!("refs/heads/{target}");
        safe_ref(&reference)?;
        let sha = head_sha(&self.root, &reference)?.or(head_sha(
            &self.root,
            &format!("refs/remotes/origin/{target}"),
        )?);
        ensure!(
            sha.is_some() || owner.spec.get("target_branch").is_none(),
            "Target branch has no baseline commit."
        );
        Ok(sha)
    }

    fn workspace_target(&self, task: &Task) -> Result<String> {
        let target = task.spec["target_branch"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| self.settings.github.as_ref().map(|g| g.branch.clone()))
            .or_else(|| {
                git_text(
                    &self.root,
                    &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"],
                )
                .ok()
                .and_then(|name| name.strip_prefix("refs/remotes/origin/").map(str::to_owned))
            })
            .or_else(|| {
                git_text(&self.root, &["symbolic-ref", "--short", "HEAD"])
                    .ok()
                    .filter(|name| matches!(name.as_str(), "main" | "master"))
            })
            .unwrap_or_else(|| "unconfirmed".into());
        safe_ref(&format!("refs/heads/{target}"))?;
        Ok(target)
    }

    pub fn cleanup_task_worktree(&self, task: &Task) -> Result<bool> {
        let removed = cleanup_task_worktree_in(&self.root, &self.store.directory, task)?;
        if removed {
            let _ = self.store.event(
                "workspace_removed",
                json!({"root_task_id": root_task_id(task)}),
                Some(task),
                None,
            );
        }
        Ok(removed)
    }

    pub fn cleanup_ended_worktrees(&self) -> Result<usize> {
        let ended = self.store.read(|db| {
            db.rows(
                "SELECT * FROM tasks WHERE parent_id IS NULL AND json_extract(data,'$.workspace_lifecycle')=2
                 AND json_extract(data,'$.worktree_retention.available')=1
                 AND (phase IN ('done','cancelled') OR json_extract(data,'$.root_rejection.terminates_delivery')=1)
                 ORDER BY created_at,rowid",
                [],
                Task::from_row,
            )
        })?;
        let mut cleaned = 0usize;
        for task in &ended {
            if self.stopped() {
                break;
            }
            if self.cleanup_task_worktree(task)? {
                cleaned += 1;
            }
        }
        Ok(cleaned)
    }
}

/// Only an explicit operator decision for the live delivery terminates a root.
pub(crate) fn current_root_rejection(task: &Task) -> bool {
    let r = &task.data["root_rejection"];
    let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
    let head = task.data["worktree_retention"]["head_sha"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| task.data["candidate"].as_str())
        .or_else(|| task.data["checkpoint"].as_str());
    task.parent_id.is_none()
        && r["action"] == "reject_root"
        && r["terminates_delivery"] == true
        && r["root_task_id"] == task.id
        && r["revision"] == task.revision
        && r["actor"]["user_id"].is_i64()
        && (task.mode != TaskMode::Brainstorming
            || !task.data["brainstorm_owner"].is_number()
            || task.data["brainstorm_owner"] == r["actor"]["user_id"])
        && r["head"].as_str() == head
        && r["version"] == task.data["work_version"].as_i64().unwrap_or(task.revision)
        && text(&r["digest"]) == text(&task.data["brainstorm_digest"])
        && text(&r["candidate_id"]) == text(&task.data["work_state"]["candidate_id"])
}

/// Move only byte-identical, delivered, untracked drafts to the task archive.
/// Verify the entire scene before moving anything. Never discard an unknown file.
pub(super) fn archive_managed_drafts(state: &Path, path: &Path, task: &Task) -> Result<()> {
    if task.mode != TaskMode::Brainstorming {
        return Ok(());
    }
    let raw = git_bytes(
        path,
        &[
            "status",
            "--porcelain=v1",
            "--no-renames",
            "--untracked-files=all",
            "--ignored",
            "-z",
        ],
    )?;
    if raw.is_empty() {
        return Ok(());
    }
    let data = &task.data;
    let docs = &data["brainstorm_documents"];
    let digest = &data["brainstorm_digest"];
    let metadata_error = if docs.is_null() && digest.is_null() && task.phase != "done" {
        Some("No delivered draft is available to verify this file.")
    } else if docs.is_null() || digest.is_null() {
        Some("Missing draft metadata. Cannot verify this file.")
    } else if !crate::brainstorming::document_digest(docs).is_ok_and(|hash| hash == *digest) {
        Some("Invalid draft metadata. Cannot verify this file.")
    } else {
        None
    };
    let mut files = Vec::new();
    let staging = format!(
        "{}/",
        crate::brainstorming::staging_root(crate::brainstorming::staging_revision(task))
    );
    for item in raw.split(|b| *b == 0).filter(|v| !v.is_empty()) {
        let raw = item.get(3..).context("Invalid Git status entry.")?;
        // Cleanup reasons are persisted. Never copy raw Git output or document text.
        let name = path_name(raw);
        let label = match &name {
            Ok(path)
                if path.len() <= 200
                    && path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-/ ".contains(&b)) =>
            {
                crate::redact(path)
            }
            _ => "[path withheld]".to_owned(),
        };
        let kind = if item.starts_with(b"?? ") {
            "Untracked file"
        } else if item.starts_with(b"!! ") {
            "Ignored file"
        } else {
            bail!("Uncommitted tracked file: {label}. Review local changes before cleanup.");
        };
        if let Some(reason) = metadata_error {
            bail!("{kind}: {label}. {reason} Review local changes before cleanup.");
        }
        let name = name.map_err(|_| anyhow::anyhow!("Unsafe draft path. Review local changes."))?;
        let key = name.strip_prefix(&staging).unwrap_or(&name);
        ensure!(
            !key.starts_with(".loopllm/"),
            "Foreign or retired draft at {label}. Keep this worktree for recovery."
        );
        let bytes = docs
            .get(key)
            .and_then(Value::as_str)
            .with_context(|| format!("{kind}: {label}. No matching delivered document."))?;
        regular_or_deleted(path, &name)?;
        let src = path.join(&name);
        ensure!(
            fs::read(&src)? == bytes.as_bytes(),
            "Uncommitted edits in {label}."
        );
        files.push((name, src, bytes));
    }
    // Only untracked/ignored drafts survived the classification above.
    // Refuse to move them if tracked content was hidden by the stat cache.
    integrity::verify_unreported(path, &BTreeSet::new())?;
    let archives = state.join("workspace-artifacts").join(&task.id);
    private_directory(&archives)?;
    let archive = tempfile::Builder::new()
        .prefix("draft-")
        .tempdir_in(&archives)?
        .keep();
    for (name, src, bytes) in files {
        let dest = archive.join(name);
        fs::create_dir_all(dest.parent().context("Missing archive parent.")?)?;
        fs::rename(&src, &dest)?;
        if fs::read(&dest)? != bytes.as_bytes() {
            if !src.exists() {
                fs::rename(&dest, &src)?;
            }
            bail!("Draft changed while archiving. Workspace preserved.");
        }
    }
    Ok(())
}

fn removal_proof(root: &Path, task: &Task, r: &WorkspaceRecord) -> Result<Option<RemovalIntent>> {
    if current_root_rejection(task) {
        let proof = task.data["root_rejection"].clone();
        if proof["head"].as_str().unwrap_or_default() == r.head {
            return Ok(Some(RemovalIntent {
                kind: "root_rejection".into(),
                proof,
                completed: false,
            }));
        }
    }
    let Some(head) = task.data["candidate"]
        .as_str()
        .or_else(|| task.data["files_applied"]["commit"].as_str())
        .or_else(|| task.data["brainstorm_publication"]["commit"].as_str())
    else {
        return Ok(None);
    };
    if task.phase != "done"
        || head != r.head
        || head == r.base
        || !valid_sha(head)
        || !valid_sha(&r.base)
        || task.data["base"].as_str().is_some_and(|b| b != r.base)
        || r.target_branch == "unconfirmed"
        || r.target_branch == r.branch
    {
        return Ok(None);
    }
    let target = format!("refs/heads/{}", r.target_branch);
    safe_ref(&target)?;
    if !is_ancestor(root, &r.base, head)?
        || git_text(root, &["rev-parse", &format!("{}^{{tree}}", r.base)])?
            == git_text(root, &["rev-parse", &format!("{head}^{{tree}}")])?
    {
        return Ok(None);
    }
    let mut proof = if let Some(value) = task.data.get("verified_merge") {
        let p: MergeProof = serde_json::from_value(value.clone())?;
        let observed = &task.data["observed_merge"];
        if p.target_branch != r.target_branch
            || p.head != head
            || p.base != r.base
            || observed["pr"] != task.data["pr"]
            || !observed["pr"].is_number()
            || observed["head"] != head
            || task.data["published"] != head
            || observed["merge"] != p.merge
            || task.data["merge_commit"] != p.merge
            || !valid_sha(&p.target_tip)
            || !valid_sha(&p.merge)
            || !is_ancestor(root, &p.merge, &p.target_tip)?
            || !merge_matches(root, &p.base, head, &p.merge)?
        {
            return Ok(None);
        }
        p
    } else {
        // A local squash/rebase cannot be attributed without the verified PR receipt.
        let Some(tip) = head_sha(root, &target)? else {
            return Ok(None);
        };
        if !is_ancestor(root, head, &tip)? {
            return Ok(None);
        }
        MergeProof {
            target_branch: r.target_branch.clone(),
            target_tip: tip,
            head: head.into(),
            base: r.base.clone(),
            merge: head.into(),
        }
    };
    if let Some(tip) = head_sha(root, &target)?
        && is_ancestor(root, &proof.merge, &tip)?
    {
        proof.target_tip = tip;
    }
    // Refuse a reverted merge or a conflict resolution that dropped a delivered change.
    let paths = diff_paths(root, &[&proof.base, head])?;
    if paths.is_empty() || !paths.is_disjoint(&diff_paths(root, &[head, &proof.target_tip])?) {
        return Ok(None);
    }
    Ok(Some(RemovalIntent {
        kind: "merged".into(),
        proof: json!(proof),
        completed: false,
    }))
}

fn cleanup_task_worktree_in(root: &Path, state: &Path, task: &Task) -> Result<bool> {
    if !lifecycle_enabled()
        || task.data["workspace_lifecycle"] != 2
        || task.parent_id.is_some()
        || !crate::valid_id(&task.id)
        || state.as_os_str().is_empty()
        || !record_file(state, &task.id).is_file()
    {
        return Ok(false);
    }
    let Some(_lease) = try_lease(state, &task.id)? else {
        return Ok(false);
    };
    let store = Store::at(state);
    let _guard = store.lock(&task.id)?;
    let live = store.get(&task.id)?;
    let mut r = load_record(state, &task.id)?.context("Workspace record disappeared.")?;
    if live.historical_workspace()
        || live.generation != task.generation
        || r.root_task_id != live.id
        || r.retention == "removed"
        || !r.registered
        || r.branch != branch_ref(&live)?.trim_start_matches("refs/heads/")
    {
        return Ok(false);
    }
    let handoff = store.read(|db| {
        Ok(db
            .query_row(
                "SELECT * FROM tasks WHERE parent_id IS NULL
             AND json_extract(data,'$.workspace_root_id')=? LIMIT 1",
                [&live.id],
                Task::from_row,
            )
            .optional()?)
    })?;
    let delivery = if current_root_rejection(&live) {
        &live
    } else {
        handoff.as_ref().unwrap_or(&live)
    };
    if delivery.id != live.id && delivery.historical_workspace() {
        return Ok(false);
    }
    let Some(intent) = removal_proof(root, delivery, &r)? else {
        if r.removal.take().is_some() {
            r.retention = "retained".into();
            r.retention_reason = "Removal proof expired".into();
            r.cleanup_block = Some(r.retention_reason.clone());
            save_record(state, &r)?;
        }
        return Ok(false);
    };
    let path = PathBuf::from(&r.path);
    let interrupted = r
        .removal
        .as_ref()
        .is_some_and(|old| !old.completed && old.kind == intent.kind && old.proof == intent.proof);
    let absent = !path.try_exists()? && !registered_worktrees(root)?.iter().any(|e| e.path == path);
    let result = (|| -> Result<()> {
        if absent && interrupted {
            return Ok(());
        }
        validate_scene(root, state, &r, interrupted)?;
        ensure!(
            head_sha(&path, "HEAD")?.unwrap_or_default() == r.head,
            "Workspace HEAD changed after approval."
        );
        verify_visible_index(&path)?;
        archive_managed_drafts(state, &path, &live)?;
        if let Some(reason) = obstruction(&path)? {
            bail!("{reason}");
        }
        r.retention = "pending_removal".into();
        r.cleanup_checked = true;
        r.cleanup_block = None;
        r.removal = Some(intent.clone());
        save_record(state, &r)?;
        if registered_worktrees(root)?
            .iter()
            .any(|e| e.path == path && e.locked_reason.is_some())
        {
            let mut unlock = git_command(root, &["worktree", "unlock", "--"]);
            checked(run_git(unlock.arg(&path), None)?, "unlock task worktree")?;
        }
        ensure!(
            obstruction(&path)?.is_none() && head_sha(&path, "HEAD")?.unwrap_or_default() == r.head,
            "Workspace changed during cleanup. Saved pending removal for inspection."
        );
        let mut remove = git_command(root, &["worktree", "remove", "--"]);
        checked(run_git(remove.arg(&path), None)?, "remove task worktree")?;
        ensure!(
            !path.try_exists()? && !registered_worktrees(root)?.iter().any(|e| e.path == path),
            "Removal has not finished."
        );
        Ok(())
    })();
    r.cleanup_checked = true;
    if let Err(error) = result {
        r.retention = if r.removal.is_some() {
            "pending_removal"
        } else {
            "retained"
        }
        .into();
        r.retention_reason = format!("Workspace preserved: {error:#}");
        r.cleanup_block = Some(r.retention_reason.clone());
        save_record(state, &r)?;
        return Ok(false);
    }
    r.retention = "removed".into();
    r.retention_reason = format!("removed after {}", intent.kind);
    r.registered = false;
    r.cleanup_block = None;
    r.removal = Some(RemovalIntent {
        completed: true,
        ..intent
    });
    save_record(state, &r)?;
    Ok(true)
}

#[cfg(test)]
mod lifecycle_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_rejection_stops_scheduling_and_ordinary_reject_does_not() -> Result<()> {
        let dir = tempfile::tempdir()?;
        crate::test_support::init_repo(dir.path())?;
        fs::write(dir.path().join(".loop.toml"), "[pi]\n")?;
        let rt = Runtime::for_test(dir.path())?;
        let task = rt.store.write(|db| db.add_description("Keep going"))?;
        let next = rt
            .store
            .read(|db| db.next())?
            .context("expected a runnable task")?;
        assert_eq!(next.id, task.id);
        let ordinary = rt.store.write(|db| {
            db.patch_task(
                &task,
                "plan",
                "direction_rejected",
                json!({"brainstorm_decision": {"action": "reject"}}),
                json!({}),
            )
        })?;
        assert!(
            !current_root_rejection(&ordinary),
            "direction reject must not terminate the root"
        );
        assert_eq!(
            rt.store.read(|db| db.next())?.map(|task| task.id),
            Some(ordinary.id.clone())
        );
        git_bytes(&rt.root, &["commit", "--allow-empty", "-qm", "baseline"])?;
        let base = rt.base()?.context("base")?;
        {
            let tree = rt.task_worktree(&ordinary, &base)?;
            fs::write(tree.as_ref().join("note.txt"), "keep\n")?;
            assert!(!rt.cleanup_task_worktree(&ordinary)?);
            assert!(tree.as_ref().join("note.txt").is_file());
        }
        let ordinary = rt.store.get(&ordinary.id)?;
        let rejected = rt.store.write(|db| {
            crate::brainstorming::reject_root(
                db,
                &ordinary,
                "Stop the delivery.",
                crate::brainstorming::local_actor()?,
            )
        })?;
        assert!(current_root_rejection(&rejected));
        assert_eq!(rejected.phase, "plan");
        assert_eq!(rejected.data["brainstorm_decision"]["action"], "reject");
        assert!(rt.store.read(|db| db.next())?.is_none());
        let other = rt.store.write(|db| db.add_description("Still scheduled"))?;
        let scheduled = rt.store.read(|db| db.next())?;
        assert_eq!(
            scheduled.as_ref().map(|task| task.id.as_str()),
            Some(other.id.as_str())
        );
        assert!(!rt.cleanup_task_worktree(&rejected)?, "dirty scene stays");
        let path = rt.store.task_worktree_directory(&rejected)?;
        assert!(path.join("note.txt").is_file());
        fs::remove_file(path.join("note.txt"))?;
        let live = rt.store.get(&rejected.id)?;
        assert!(current_root_rejection(&live), "{:?}", live.data);
        assert_eq!(live.generation, rejected.generation);
        assert_eq!(obstruction(&path)?, None);
        let lease = try_lease(&rt.store.directory, &live.id)?.context("expected free lease")?;
        assert!(!rt.cleanup_task_worktree(&rejected)?);
        assert!(path.exists());
        drop(lease);
        assert!(
            rt.cleanup_task_worktree(&rejected)?,
            "{:?}",
            load_record(&rt.store.directory, &rejected.id)?
        );
        assert!(!path.exists());
        assert_eq!(
            head_sha(&rt.root, &format!("refs/heads/{}", rejected.branch))?.as_deref(),
            Some(base.as_str())
        );
        assert!(!rt.cleanup_task_worktree(&rejected)?);
        Ok(())
    }
}
