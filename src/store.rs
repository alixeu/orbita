//! Durable task snapshots, run receipts and recoverable remote writes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::fs::{DirBuilder, File};
use std::ops::Deref;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Params, Row, TransactionBehavior, params,
    types::FromSql,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod branches;
mod events;
mod github_editor;
mod publications;
mod queue;
pub(crate) use branches::valid_branch_slug;
pub use github_editor::{
    ACTIVE_JOB_STATUSES, EditorAsset, EditorAttemptNote, EditorJob, EditorJobStatus, EditorTarget,
    MAX_EDITOR_DELEGATION_DEPTH, MAX_EDITOR_SUBTASKS, NewEditorJob,
};
pub use publications::{NewPublication, Publication};
mod subtasks;
pub(crate) use subtasks::{MAX_IMPLEMENTATION_DEPTH, MAX_IMPLEMENTATION_FANOUT};

use crate::settings::task_spec;
use crate::{id, lower_hex, now, patch, string, valid_id};

// Keep the SQL spelling, serde representation and parser in one table.
macro_rules! text_enum {
    ($name:ident, $error:literal, { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant),+
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }

            pub fn parse(value: &str) -> anyhow::Result<Self> {
                match value {
                    $($text => Ok(Self::$variant),)+
                    other => anyhow::bail!($error, other),
                }
            }
        }

        impl rusqlite::types::FromSql for $name {
            fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                Self::parse(value.as_str()?)
                    .map_err(|err| rusqlite::types::FromSqlError::Other(err.into()))
            }
        }
    };
}
pub(crate) use text_enum;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskMode {
    #[default]
    Development,
    Brainstorming,
}

impl TaskMode {
    pub fn spec_from_text(self, description: &str) -> Result<Value> {
        match self {
            Self::Development => crate::settings::spec_from_text(description),
            Self::Brainstorming => crate::brainstorming::spec_from_text(description),
        }
    }

    pub fn from_name(value: &str) -> Option<Self> {
        match value {
            "development" => Some(Self::Development),
            "brainstorming" => Some(Self::Brainstorming),
            _ => None,
        }
    }

    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Brainstorming => "brainstorming",
        }
    }

    fn check_delivery_mode(self, definition: &Value) -> Result<()> {
        ensure!(
            crate::workflow::delivery_mode(definition)? == self,
            "Workflow does not match task delivery mode."
        );
        Ok(())
    }

    pub fn is_brainstorming(self) -> bool {
        matches!(self, Self::Brainstorming)
    }

    pub fn is_development(self) -> bool {
        !self.is_brainstorming()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettlementState {
    Active,
    PendingCleanup,
    Settled,
}

impl SettlementState {
    pub fn is_settled(self) -> bool {
        matches!(self, Self::Settled)
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Active => "未收尾",
            Self::PendingCleanup => "待收尾",
            Self::Settled => "已收尾",
        }
    }
}

// Both queue selection and the INSERT below must use the same admission rule. A
// worker may freeze a plan between another worker's read and its write transaction.
// Paths are held for one running step, so blocked tasks cannot strand a reservation.
const STEP_AVAILABLE: &str = "NOT EXISTS (
    SELECT 1 FROM runs r JOIN tasks busy ON busy.id=r.task_id WHERE r.status='running'
    AND json_extract(busy.data,'$.workspace_lifecycle')=2
    AND json_type(busy.data,'$.agent_workflow')='object' AND (
        (r.task_id=t.id AND (t.mode='brainstorming' OR r.generation=t.generation)) OR
        (t.phase IN ('implement','check','review') AND r.phase IN ('implement','check','review')
         AND EXISTS (SELECT 1 FROM json_each(busy.data,'$.allowed') a
                     JOIN json_each(t.data,'$.allowed') b ON a.value=b.value COLLATE NOCASE))))";

pub(crate) enum GithubWork<'a> {
    Issue(i64, TaskMode),
    Discussion,
    SecurityProposal(&'a str),
}

// Root inputs are frozen at admission and never inherited by implementation children.
const ROOT_WORKFLOW_FIELDS: &[&str] = &[
    "workflow_template_id",
    "workflow_source_thread",
    "workflow_source",
    "review_input",
    "approved_design",
    "require_publication",
    "publication_destination",
];

#[derive(Default)]
struct Admission<'a> {
    source: &'a str,
    issue: Option<i64>,
    issue_digest: Option<&'a str>,
    fingerprint: Option<&'a str>,
    local_followup: bool,
    parent_id: Option<&'a str>,
    branch_slug: Option<&'a str>,
    mode: TaskMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Task {
    pub id: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub mode: TaskMode,
    #[serde(default)]
    pub parent_id: Option<String>,
    pub spec: Value,
    pub source: String,
    pub issue: Option<i64>,
    pub issue_digest: Option<String>,
    pub fingerprint: Option<String>,
    pub revision: i64,
    pub generation: i64,
    pub phase: String,
    pub ready_at: i64,
    pub data: Value,
    pub created_at: i64,
}

impl Task {
    pub(crate) fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        let parent_id: Option<String> = r.get("parent_id")?;
        let data: Value = r.get("data")?;
        let mode = TaskMode::from_name(&r.get::<_, String>("mode")?)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        if mode.is_brainstorming() || data["research_frame"].is_object() {
            let column = r.as_ref().column_index("data")?;
            crate::orchestration::workflow::State::load(&data)
                .and_then(|_| crate::orchestration::workflow::data_version(&data))
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        column,
                        rusqlite::types::Type::Text,
                        error.into(),
                    )
                })?;
        }
        Ok(Self {
            id: r.get("id")?,
            branch: r.get("branch")?,
            mode,
            parent_id,
            spec: r.get("spec")?,
            source: r.get("source")?,
            issue: r.get("issue")?,
            issue_digest: r.get("issue_digest")?,
            fingerprint: r.get("fingerprint")?,
            revision: r.get("revision")?,
            generation: r.get("generation")?,
            phase: r.get("phase")?,
            ready_at: r.get("ready_at")?,
            data,
            created_at: r.get("created_at")?,
        })
    }

    // Batch readers can skip a corrupt task. A direct lookup must still fail.
    pub(crate) fn from_batch_row(row: &Row<'_>) -> Result<Option<Self>> {
        match Self::from_row(row).map_err(anyhow::Error::from) {
            Ok(task) => Ok(Some(task)),
            Err(error) if damaged_row(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Read the frozen definition. Historical tasks without a snapshot are read-only.
    pub fn workflow_definition(&self) -> Result<&Value> {
        let definition = crate::workflow::task_definition(self)?;
        self.mode.check_delivery_mode(definition)?;
        Ok(definition)
    }

    pub fn terminal(&self) -> bool {
        matches!(self.phase.as_str(), "done" | "cancelled")
    }

    /// The development planner is a single role. Splitting is a task
    /// capability, so callers do not need to branch on planner names.
    pub fn can_delegate(&self) -> bool {
        self.mode.is_development()
            && self.phase == "plan"
            && self.source != "scout"
            && self.data["agent_workflow"].is_object()
            && (self.parent_id.is_none()
                || self.data["implementation_depth"]
                    .as_u64()
                    .is_some_and(|d| (1..MAX_IMPLEMENTATION_DEPTH as u64).contains(&d)))
            && self.data["scope_request"].is_null()
            && self.data["delegation_enabled"] == true
    }

    pub(crate) fn can_replan_strategy(&self) -> bool {
        // Break repeated planning without a checkpoint change.
        self.phase == "implement"
            && !self.data["children"].is_array()
            && self.data["unchanged_replans"].as_u64().unwrap_or_default() < 8
    }

    pub fn retryable(&self) -> bool {
        let block = &self.data["block"];
        self.phase == "blocked"
            && self.workflow_definition().is_ok()
            && crate::nonempty_text(&block["resume"]).is_some()
            && !matches!(block["reason"].as_str(), Some("decision" | "issue_revised"))
    }

    /// Local retries that preserve evidence and repair counters.
    pub fn recovery_action(&self) -> Option<&'static str> {
        if !self.retryable() {
            return None;
        }
        let block = &self.data["block"];
        match (block["reason"].as_str()?, block["resume"].as_str()?) {
            ("checkpoint_conflict", "implement")
                if self.data["pending_checkpoint_run"].is_string() =>
            {
                Some("重新核验中断检查点")
            }
            ("check_unstable", "check") => Some("重跑完整检查并独立复查"),
            ("repair_cycle", "check") => Some("保留候选并重新检查交替失败"),
            (
                "check_evidence_invalid"
                | "integration_regression"
                | "check_baseline_failure"
                | "regression_evidence_missing"
                | "check_failure_inconclusive"
                | "check_environment_unavailable",
                "check",
            ) => Some("重新检查同一候选"),
            ("task_budget", "plan" | "implement" | "check" | "review") => Some("按当前额度继续"),
            _ => None,
        }
    }

    pub fn pending_decision(&self) -> Option<&Value> {
        let block = &self.data["block"];
        let decision = &block["decision"];
        (self.phase == "blocked"
            && block["reason"] == "decision"
            && decision["revision"] == self.revision)
            .then_some(decision)
    }

    pub fn decision_context(&self) -> Value {
        let replies: Vec<_> = crate::array_items(&self.data["decisions"])
            .filter(|r| r["revision"] == self.revision)
            .collect();
        let mut context = json!({
            "decision": self.data.get("decision").filter(|d| d["revision"] == self.revision),
            // A later answer does not revoke an earlier constraint in the same revision.
            "decisions": replies,
        });
        if let Some(notes) = replies
            .iter()
            .rev()
            .find(|r| r["kind"] == "scout" && r["choice"] == "text")
            .and_then(|r| crate::nonempty_text(&r["text"]))
        {
            context["scout_notes"] = json!(notes);
        }
        context
    }

    // A fresh data object may omit the binding. A caller cannot introduce,
    // replace or clear it after admission, even with a modified in-memory Task.
    fn preserve_field(&self, next: &mut Value, key: &str) -> Result<()> {
        if let Some(requested) = next.get(key) {
            ensure!(
                self.data.get(key) == Some(requested),
                "Task {} has immutable {key}.",
                self.id
            );
        } else if let Some(stored) = self.data.get(key) {
            next[key] = stored.clone();
        }
        Ok(())
    }

    fn inherit_workflow_snapshot(&self, next: &mut Value) -> Result<()> {
        self.preserve_field(next, "agent_workflow")?;
        self.preserve_field(next, "agent_workflow_digest")
    }

    fn preserve_workflow(&self, next: &mut Value) -> Result<()> {
        self.inherit_workflow_snapshot(next)?;
        for key in ROOT_WORKFLOW_FIELDS {
            self.preserve_field(next, key)?;
        }
        Ok(())
    }

    pub fn replan_data(&self, new_revision: bool) -> Value {
        let mut data = json!({});
        let mut copy_fields = |keys: &[&str]| {
            for &key in keys {
                if let Some(value) = self.data.get(key) {
                    data[key] = value.clone();
                }
            }
        };
        copy_fields(ROOT_WORKFLOW_FIELDS);
        copy_fields(&[
            "agent_workflow",
            "agent_workflow_digest",
            "workflow_role",
            "references",
            "delegation",
            "assigned_base",
            "workspace_root_id",
            "parent_revision",
            "position",
            "plan_group",
            "issue_labels",
            "published",
            "previous_published",
            "pr",
            "pr_author",
            "red",
            "scan_base",
            "scan_alert",
            "scout_paths",
            "scout_evidence",
            "publish_attempt",
            "delegation_enabled",
            "implementation_depth",
            "delegation_risk",
            "delegation_reason",
            "implementation_paths",
            "implementation_role",
        ]);
        if !new_revision || self.data["approved_design"].is_object() {
            copy_fields(&["acceptance_items"]);
        }
        if !new_revision {
            copy_fields(&[
                "decision",
                "decisions",
                "scout_notes",
                "operator_guidance",
                "steps",
                "total_repairs",
            ]);
        }
        if !new_revision && data["total_repairs"].is_null() && !self.data["repairs"].is_null() {
            data["total_repairs"] = self.data["repairs"].clone();
        }
        for (key, previous) in [
            ("base", "previous_base"),
            ("checkpoint", "previous_checkpoint"),
        ] {
            data[previous] = self
                .data
                .get(key)
                .filter(|v| !v.is_null() && v.as_str() != Some(""))
                .unwrap_or(&self.data[previous])
                .clone();
        }
        data
    }
}

pub fn decision_block(
    phase: &str,
    revision: i64,
    question: &str,
    options: Value,
    kind: &str,
) -> Value {
    json!({"reason":"decision", "resume":phase, "channel":"telegram", "decision":{
        "id": &id()[..12], "revision":revision, "kind":kind, "question":question, "options":options,
    }})
}

#[derive(Debug)]
pub struct StaleTask(pub String);

impl fmt::Display for StaleTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Stale task observation for {}", self.0)
    }
}
impl std::error::Error for StaleTask {}

// Database failures must keep the current run recoverable, without charging a retry.
pub(crate) fn is_database_error(error: &anyhow::Error) -> bool {
    error.is::<rusqlite::Error>()
}

// Only for optional offers. A missing receipt revokes the offer. On a required
// write path the same error must propagate as a database failure.
pub(crate) fn optional_read_failed(error: &anyhow::Error) -> bool {
    !matches!(
        error.downcast_ref::<rusqlite::Error>(),
        None | Some(rusqlite::Error::QueryReturnedNoRows)
    )
}

pub(crate) fn damaged_row(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::FromSqlConversionFailure(..) | rusqlite::Error::InvalidQuery)
    )
}

#[derive(Debug, Clone)]
pub struct Store {
    pub directory: PathBuf,
    pub path: PathBuf,
}

#[derive(Clone, Copy)]
pub(crate) enum TaskList {
    All,
    Active,
    Github,
    Decisions,
}

impl TaskList {
    fn select(self, columns: &str) -> String {
        let filter = match self {
            Self::All => "1",
            Self::Active => "phase NOT IN ('done','cancelled')",
            Self::Github => {
                "mode<>'brainstorming' AND parent_id IS NULL AND phase NOT IN ('done','cancelled') AND json_extract(data,'$.workspace_lifecycle')=2 AND json_extract(data,'$.root_rejection.terminates_delivery') IS NOT 1"
            }
            Self::Decisions => {
                "(phase='blocked' AND json_extract(data,'$.block.reason')='decision') OR
                 (phase='waiting' AND json_extract(data,'$.waiting.kind')='decision') OR
                 (mode='brainstorming' AND (phase='brainstorm_wait' OR
                    (phase='done' AND json_type(data,'$.work_state')='object'
                     AND json_extract(data,'$.brainstorm_prompt.kind')='final') OR
                    (phase='brainstorm_deferred' AND json_type(data,'$.brainstorm_deferred_at')='integer')) AND
                  json_extract(data,'$.brainstorm_channel')='local' AND
                  json_extract(data,'$.brainstorm_prompt.version')=json_extract(data,'$.work_version'))"
            }
        };
        let scope = match self {
            Self::All => "1",
            _ => "source<>'chat' AND json_type(data,'$.agent_workflow')='object'",
        };
        format!(
            "SELECT {columns} FROM tasks WHERE {scope} AND ({filter}) ORDER BY created_at,rowid"
        )
    }
}

#[derive(Default)]
pub(crate) struct TodoLists {
    pub by_task: HashMap<String, Value>,
    pub by_role: HashMap<String, HashMap<String, Value>>,
}

pub struct Db<'a> {
    conn: &'a Connection,
    pub(crate) directory: &'a Path,
}

impl Deref for Db<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn
    }
}

impl Db<'_> {
    pub fn task_has_worktree(&self, task: &Task) -> bool {
        crate::workspace::task_has_worktree_in(self.directory, task)
    }

    pub fn task_settlement(&self, task: &Task) -> SettlementState {
        crate::workspace::task_settlement_in(self.directory, task)
    }
}

pub(crate) fn private_directory(path: &Path) -> Result<()> {
    let existing = path
        .ancestors()
        .find(|p| p.exists())
        .context("Missing runtime directory ancestor")?;
    ensure!(
        path.is_absolute()
            && !path.components().any(|part| part == Component::ParentDir)
            && existing.canonicalize()? == existing,
        "The runtime path cannot traverse a symlink."
    );
    DirBuilder::new().mode(0o700).recursive(true).create(path)?;
    ensure!(
        path.canonicalize()? == path,
        "The runtime path cannot traverse a symlink."
    );
    Ok(())
}

thread_local! {
    static HELD: RefCell<HashMap<PathBuf, Weak<File>>> = RefCell::new(HashMap::new());
}

/// The last guard for this thread closes the descriptor and releases the kernel lock.
#[must_use]
pub struct TaskLock {
    path: PathBuf,
    file: Rc<File>,
}

impl Drop for TaskLock {
    fn drop(&mut self) {
        if Rc::strong_count(&self.file) == 1 {
            let _ = HELD.try_with(|held| held.borrow_mut().remove(&self.path));
        }
    }
}

fn transaction<T>(
    conn: &mut Connection,
    directory: &Path,
    mode: TransactionBehavior,
    f: impl FnOnce(&Db<'_>) -> Result<T>,
) -> Result<T> {
    let tx = conn
        .transaction_with_behavior(mode)
        .context("Starting a state transaction")?;
    let value = f(&Db {
        conn: &tx,
        directory,
    })?;
    tx.commit().context("Committing a state transaction")?;
    Ok(value)
}

const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

fn enable_wal(conn: &Connection) -> Result<()> {
    // SQLite can skip its busy handler when a journal mode change upgrades a read lock.
    // Retry this pragma against the usual deadline on the startup connection.
    conn.busy_timeout(Duration::ZERO)?;
    let started = Instant::now();
    loop {
        match conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0)) {
            Err(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && started.elapsed() < BUSY_TIMEOUT =>
            {
                std::thread::sleep(Duration::from_millis(10))
            }
            result => {
                let mode = result.context("Selecting the SQLite WAL journal mode")?;
                ensure!(mode == "wal", "SQLite selected journal mode {mode}.");
                return Ok(());
            }
        }
    }
}

impl Store {
    pub(crate) fn at(directory: &Path) -> Self {
        Self {
            directory: directory.into(),
            path: directory.join("state.sqlite3"),
        }
    }

    pub fn open(directory: &Path) -> Result<Self> {
        Self::open_db(directory, true)
    }

    pub(crate) fn open_inbox(directory: &Path) -> Result<Self> {
        Self::open_db(directory, false)
    }

    fn open_db(directory: &Path, project: bool) -> Result<Self> {
        private_directory(directory)?;
        let store = Self::at(directory);
        let mut conn =
            store.connect(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)?;
        transaction(
            &mut conn,
            &store.directory,
            TransactionBehavior::Immediate,
            |db| {
                db.initialize_schema(project)?;
                if project {
                    // Reverse traversal also orders same-second tasks by descending rowid.
                    db.execute_batch(
                        "CREATE INDEX IF NOT EXISTS tasks_history
                         ON tasks(created_at) WHERE source <> 'chat'",
                    )?;
                } else {
                    // Upgrade existing inboxes in the same transaction as schema validation.
                    db.execute_batch(
                        "CREATE INDEX IF NOT EXISTS chat_interruptions
                         ON events(json_extract(data,'$.thread_id')) WHERE kind='chat_interrupted';
                         CREATE INDEX IF NOT EXISTS chat_finished
                         ON events(json_extract(data,'$.thread_id')) WHERE kind='chat_run_finished';
                         CREATE INDEX IF NOT EXISTS chat_work_by_run
                         ON events(run_id) WHERE kind='chat_work';
                         CREATE INDEX IF NOT EXISTS chat_tasks_by_source
                         ON tasks(json_extract(data,'$.source_thread')) WHERE source='chat';
                         CREATE INDEX IF NOT EXISTS chat_pending_by_owner
                         ON metadata(json_extract(value,'$.owner'))
                         WHERE key GLOB 'chat_thread:*' AND json_extract(value,'$.decision') IS NOT NULL;",
                    )?;
                }
                Ok(())
            },
        )?;
        enable_wal(&conn)?;
        Ok(store)
    }

    fn connect(&self, flags: OpenFlags) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            &self.path,
            flags | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")
            .context("Configuring the state connection")?;
        Ok(conn)
    }

    pub fn read<T>(&self, f: impl FnOnce(&Db<'_>) -> Result<T>) -> Result<T> {
        transaction(
            &mut self.connect(OpenFlags::SQLITE_OPEN_READ_ONLY)?,
            &self.directory,
            TransactionBehavior::Deferred,
            f,
        )
    }

    pub fn write<T>(&self, f: impl FnOnce(&Db<'_>) -> Result<T>) -> Result<T> {
        transaction(
            &mut self.connect(OpenFlags::SQLITE_OPEN_READ_WRITE)?,
            &self.directory,
            TransactionBehavior::Immediate,
            f,
        )
    }

    pub fn get(&self, id: &str) -> Result<Task> {
        self.read(|db| db.get(id))
    }

    pub fn task_has_worktree(&self, task: &Task) -> bool {
        crate::workspace::task_has_worktree_in(&self.directory, task)
    }

    pub fn task_settlement(&self, task: &Task) -> SettlementState {
        crate::workspace::task_settlement_in(&self.directory, task)
    }

    /// Newest attempts first across all revisions. Each event contains run_id and revision,
    /// with session_id, session_file, phase, role and version under data.
    pub fn pi_sessions(&self, task_id: &str) -> Result<Vec<Value>> {
        let mut events = self.read(|db| db.pi_session_events(&db.get(task_id)?.id))?;
        for event in &mut events {
            event["data"]["session_file"] = json!(self.pi_session_path(&event["data"]));
        }
        Ok(events)
    }

    /// Resolve a recorded reference under the current store, including after a move.
    pub fn pi_session_path(&self, data: &Value) -> Option<PathBuf> {
        let path = self.recording_path(data)?;
        (path.canonicalize().ok()? == path && path.is_file()).then_some(path)
    }

    // The first streamed tokens can arrive before Pi creates the JSONL file.
    pub(crate) fn recording_path(&self, data: &Value) -> Option<PathBuf> {
        let recorded = Path::new(data["session_file"].as_str()?);
        let name = recorded.file_name()?;
        if recorded.parent()?.file_name()? != "sessions"
            || recorded.extension()? != "jsonl"
            || !valid_id(recorded.file_stem()?.to_str()?)
        {
            return None;
        }
        let directory = self.directory.join("sessions");
        (directory.canonicalize().ok()? == directory).then(|| directory.join(name))
    }

    pub fn meta(&self, key: &str) -> Result<Value> {
        self.read(|db| db.meta(key))
    }

    pub(crate) fn set_meta(&self, key: &str, value: &Value) -> Result<()> {
        self.write(|db| db.set_meta(key, value))
    }

    pub(crate) fn event(
        &self,
        kind: &str,
        data: Value,
        task: Option<&Task>,
        run: Option<&str>,
    ) -> Result<()> {
        self.write(|db| db.event(kind, data, task, run))?;
        Ok(())
    }

    pub(crate) fn effect(&self, key: &str) -> Result<(Option<String>, Value)> {
        self.read(|db| db.effect(key))
    }

    pub fn lock(&self, task_id: &str) -> Result<TaskLock> {
        ensure!(valid_id(task_id), "Invalid task identity.");
        let directory = self.directory.join("locks");
        let path = directory.join(task_id);
        if let Some(file) = HELD.with(|held| held.borrow().get(&path).and_then(Weak::upgrade)) {
            return Ok(TaskLock { path, file });
        }
        private_directory(&directory)?;
        let file = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        ensure!(
            file.metadata()?.is_file(),
            "Expected a regular task lock file."
        );
        file.lock()?;
        let file = Rc::new(file);
        HELD.with(|held| held.borrow_mut().insert(path.clone(), Rc::downgrade(&file)));
        Ok(TaskLock { path, file })
    }

    pub fn update<T>(&self, task_id: &str, f: impl FnOnce(&Db<'_>) -> Result<T>) -> Result<T> {
        let _guard = self.lock(task_id)?;
        self.write(f)
    }

    pub(crate) fn record_todo_list(
        &self,
        task: &Task,
        run: &str,
        phase: &str,
        role: &str,
        work_version: Option<i64>,
        todos: &Value,
    ) -> Result<bool> {
        self.update(&task.id, |db| {
            let normalized = normalize_todo_list(todos).context("Invalid todo list.")?;
            let role = crate::settings::agents::public_role_id(role);
            db.active_parent(task)?;
            ensure!(db.run_is_current(task, run)?, StaleTask(task.id.clone()));
            let current = db.get(&task.id)?;
            ensure!(
                current.revision == task.revision,
                StaleTask(task.id.clone())
            );
            if let Some(version) = work_version {
                ensure!(
                    current.data["work_version"].as_i64() == Some(version),
                    StaleTask(task.id.clone())
                );
            }
            // A resumed Pi role session can keep the same session ID across
            // launches. Scope duplicate plans to the latest launch event for
            // this node, not to the whole run or the session ID.
            let launch: Option<i64> = db
                .query_row(
                    "SELECT id FROM events
                     WHERE task_id=?1 AND revision=?2 AND run_id=?3 AND kind='pi_session'
                       AND coalesce(json_extract(data,'$.orch_node_id'),task_id)=?4
                     ORDER BY id DESC LIMIT 1",
                    params![task.id, task.revision, run, role],
                    |row| row.get(0),
                )
                .optional()?;
            let latest: Option<(Option<String>, Value)> = db
                .query_row(
                    "SELECT run_id, data FROM events
                     WHERE task_id=?1 AND revision=?2 AND kind='todo_list_updated'
                       AND json_extract(data,'$.work_version') IS ?3
                       AND json_extract(data,'$.role') IS ?4
                       AND (?5 IS NULL OR (run_id=?6 AND id>?5))
                     ORDER BY id DESC LIMIT 1",
                    params![task.id, task.revision, work_version, role, launch, run],
                    |row| row.try_into(),
                )
                .optional()?;
            if let Some((latest_run, latest_data)) = latest
                && latest_run.as_deref() == Some(run)
                && latest_data["todos"] == normalized
            {
                return Ok(false);
            }
            let mut payload = json!({
                "todos": normalized,
                "phase": phase,
                "role": role,
            });
            if let Some(version) = work_version {
                payload["work_version"] = json!(version);
            }
            db.event("todo_list_updated", payload, Some(task), Some(run))?;
            if current.mode == TaskMode::Brainstorming && role == "research_lead" {
                db.save_plan_kickoff(&current)?;
            }
            Ok(true)
        })
    }

    pub fn recover(
        &self,
        checkpoint_for: impl Fn(&Task, &str) -> Result<Option<String>>,
    ) -> Result<()> {
        self.recover_while(|| true, checkpoint_for)
    }

    pub(crate) fn recover_while(
        &self,
        running: impl Fn() -> bool,
        checkpoint_for: impl Fn(&Task, &str) -> Result<Option<String>>,
    ) -> Result<()> {
        self.recover_runs_while(None, running, checkpoint_for)
    }

    // Manual recovery pins one reviewed task/run. Scheduler startup still scans all runs.
    pub(crate) fn recover_runs_while(
        &self,
        selected: Option<(&str, &str)>,
        running: impl Fn() -> bool,
        checkpoint_for: impl Fn(&Task, &str) -> Result<Option<String>>,
    ) -> Result<()> {
        for entry in self.read(|db| db.active_runs())? {
            if !running() {
                break;
            }
            let run = string(&entry, "id")?;
            let task_id = string(&entry, "task_id")?;
            if selected.is_some_and(|key| key != (task_id, run)) {
                continue;
            }
            let _guard = self.lock(task_id)?;
            let task = self.read(|db| {
                db.first_runnable(
                    "SELECT t.* FROM tasks t JOIN runs r ON r.task_id=t.id
                     WHERE r.id=? AND r.status='running'",
                    [run],
                )
            })?;
            let Some(task) = task else { continue };
            let mut details = json!({"phase":entry["phase"], "revision":entry["revision"]});
            let mut inspected = None;
            if task.phase == "implement"
                && entry["phase"] == task.phase
                && entry["revision"] == task.revision
                && entry["generation"] == task.generation
            {
                let result = checkpoint_for(&task, run);
                if !running() {
                    break;
                }
                match result {
                    Ok(Some(checkpoint)) if !checkpoint.is_empty() => {
                        details["checkpoint"] = json!(checkpoint);
                        inspected = Some(Ok(checkpoint));
                    }
                    Ok(_) => (),
                    // Only isolate malformed or inaccessible checkpoint input. Preserve the
                    // running receipt on storage, process or database failures (including EIO).
                    Err(error)
                        if is_database_error(&error)
                            || error.downcast_ref::<std::io::Error>().is_some_and(|io| {
                                use std::io::ErrorKind::*;
                                !matches!(
                                    io.kind(),
                                    InvalidData
                                        | UnexpectedEof
                                        | IsADirectory
                                        | NotADirectory
                                        | NotFound
                                        | PermissionDenied
                                )
                            }) =>
                    {
                        return Err(error);
                    }
                    Err(error) => {
                        details["checkpoint_error"] =
                            json!(crate::tail(&crate::redact(&format!("{error:#}")), 800));
                        inspected = Some(Err(error));
                    }
                }
            }
            let recovered = self.write(|db| {
                let mut current = db.get(task_id)?;
                if !db.runnable(&current)?
                    || (selected.is_some()
                        && (current != task
                            || entry["revision"] != current.revision
                            || entry["generation"] != current.generation
                            || entry["phase"] != current.phase))
                    || !db.finish_run(run, "interrupted")?
                {
                    return Ok(false);
                }
                if let Some(result) = inspected.filter(|_| current.generation == task.generation) {
                    current = db.reconcile_checkpoint(&current, run, result, None)?;
                }
                db.event("run_interrupted", details, Some(&current), Some(run))?;
                Ok(true)
            })?;
            if recovered && selected.is_some() {
                return Ok(());
            }
        }
        ensure!(
            selected.is_none(),
            "Interrupted run changed or is no longer active."
        );
        Ok(())
    }

    pub fn expire_delivery(&self, timeout: i64) -> Result<()> {
        let due = self.read(|db| db.column::<String>("SELECT id FROM tasks WHERE phase IN ('publish','ci') AND json_extract(data,'$.workspace_lifecycle')=2 AND
            NOT EXISTS(SELECT 1 FROM metadata WHERE key='github_paused_since') AND
            (json_type(data,'$.waiting_since') IS NOT 'integer' OR json_extract(data,'$.waiting_since')<=?)",
            [now().saturating_sub(timeout)]))?;
        for task_id in due {
            self.update(&task_id, |db| {
                let task = db.get(&task_id)?;
                if matches!(task.phase.as_str(), "publish" | "ci") && db.runnable(&task)? {
                    db.check_delivery_deadline(&task, timeout)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

impl Db<'_> {
    pub(crate) fn scalar<T: FromSql>(&self, sql: &str, args: impl Params) -> rusqlite::Result<T> {
        self.query_row(sql, args, |row| row.get(0))
    }

    pub(crate) fn rows<T>(
        &self,
        sql: &str,
        args: impl Params,
        f: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        Ok(self
            .prepare(sql)?
            .query_map(args, f)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn column<T: FromSql>(&self, sql: &str, args: impl Params) -> Result<Vec<T>> {
        self.rows(sql, args, |row| row.get(0))
    }

    fn initialize_schema(&self, project: bool) -> Result<()> {
        let tables: i64 = self.scalar(
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
        )?;
        if tables != 0 {
            let valid = if !project {
                tables == 4
                    && self.scalar::<bool>(
                        "SELECT count(*) = 4 FROM sqlite_schema WHERE type='table' AND name IN
                     ('tasks','runs','events','metadata')
                     AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND tbl_name='events'
                          AND name='chat_messages')",
                        [],
                    )?
            } else {
                self.scalar::<bool>(
                    "SELECT count(*) = 13 FROM sqlite_schema WHERE type='table' AND name IN
                     ('tasks','runs','events','effects','metadata','telegram_work',
                      'telegram_work_outbox','work_nodes','work_messages',
                      'work_records','github_editor_jobs','github_publications','github_editor_assets')
                     AND (SELECT count(*) FROM pragma_table_info('github_editor_jobs')
                          WHERE name IN ('role','pass_context')) = 2",
                    [],
                )?
            };
            const INCOMPLETE: &str = "The state database has an unknown or incomplete schema.";
            ensure!(valid, INCOMPLETE);
            // Check the fields needed to recover history before admitting new writes.
            for query in [
                "SELECT id, spec, source, mode, parent_id, branch, issue, issue_digest,
                 fingerprint, revision, generation, phase, ready_at, data, created_at FROM tasks",
                "SELECT id, task_id, revision, generation, phase, status, started_at, finished_at FROM runs",
                "SELECT id, task_id, revision, run_id, kind, data, created_at FROM events",
                "SELECT key, value FROM metadata",
            ] {
                self.prepare(query).context(INCOMPLETE)?;
            }
            if project {
                for query in [
                    "SELECT node_id, root_task_id, task_revision, plan_version, generation,
                     active_run_id, active_session_id, work_state FROM work_nodes",
                    "SELECT id, event_id, root_task_id, task_revision, plan_version, sender_id,
                     sender_generation, recipient_id, recipient_generation, delivery_state,
                     resolution_state, thread_root_id FROM work_messages",
                    "SELECT id, task_id, revision, version, epoch, kind, node_id, generation,
                     session_id, body_json FROM work_records",
                ] {
                    self.prepare(query).context(INCOMPLETE)?;
                }
            }
            return self.check_usage_schema().context(INCOMPLETE);
        }

        self.execute_batch(include_str!("schema.sql"))?;
        self.index_agent_usage()?;
        if project {
            self.execute_batch(include_str!("store/project.sql"))?;
        } else {
            self.execute_batch(
                "CREATE INDEX chat_messages ON events(json_extract(data,'$.thread_id'))
                 WHERE kind='chat_message'",
            )?;
        }
        Ok(())
    }

    pub fn get(&self, task_id: &str) -> Result<Task> {
        if let Some(task) = self
            .query_row("SELECT * FROM tasks WHERE id=?", [task_id], Task::from_row)
            .optional()?
        {
            return Ok(task);
        }
        if (6..32).contains(&task_id.len()) && lower_hex(task_id) {
            let mut matches = self.rows(
                "SELECT * FROM tasks WHERE id GLOB ? LIMIT 2",
                [format!("{task_id}*")],
                Task::from_row,
            )?;
            if matches.len() == 1 {
                return Ok(matches.remove(0));
            }
        }
        Err(anyhow!("Unknown or ambiguous task ID: {task_id}"))
    }

    pub fn all(&self, active: bool) -> Result<Vec<Task>> {
        let list = if active {
            TaskList::Active
        } else {
            TaskList::All
        };
        self.rows(&list.select("*"), [], Task::from_row)
    }

    pub(crate) fn task_ids(&self, list: TaskList) -> Result<Vec<String>> {
        self.column(&list.select("id"), [])
    }

    /// Link checks can inspect an active continuation. Operator actions must
    /// also wait for outstanding remote writes to be reconciled.
    pub(crate) fn workflow_origin_matches(
        &self,
        task: &Task,
        require_settled: bool,
    ) -> Result<bool> {
        Ok(self.scalar(
            "SELECT EXISTS(SELECT 1 FROM events WHERE task_id=?1 AND kind='task_created'
                AND json_extract(data,'$.source')=?2 AND json_extract(data,'$.mode')=?3
                AND json_extract(data,'$.parent_id') IS ?4)
             AND (NOT ?5 OR NOT EXISTS(SELECT 1 FROM effects WHERE task_id=?1 AND state='sent'))",
            params![
                task.id,
                task.source,
                task.mode.canonical_name(),
                task.parent_id,
                require_settled
            ],
        )?)
    }

    /// A repeated request can reuse an open root, including one blocked for review.
    /// Lookup never resumes it or changes its permissions.
    pub(crate) fn matching_local_root_with_options(
        &self,
        spec: &Value,
        mode: TaskMode,
        workflow: &Value,
        source_thread: Option<&str>,
        template_id: Option<&Value>,
        require_publication: bool,
    ) -> Result<Option<Task>> {
        let digest = string(workflow, "digest")?;
        let mut normalized = task_spec(spec)?;
        for key in ["target_branch", "authorized_inputs"] {
            if let Some(value) = spec.get(key) {
                normalized[key] = value.clone();
            }
        }
        let mut rows = self.prepare(
            "SELECT * FROM tasks WHERE parent_id IS NULL AND source='local'
             AND fingerprint IS NULL AND mode=?1 AND spec=?2
             AND json_extract(data,'$.issue_labels') IS NULL
             AND json_extract(data,'$.deliverable_intent') IS NULL
             AND phase NOT IN ('done','cancelled')
             AND json_extract(data,'$.workspace_lifecycle')=2
             ORDER BY phase='blocked', created_at DESC, rowid DESC",
        )?;
        let source_thread = source_thread.map(Value::from);
        for row in rows.query_map(params![mode.canonical_name(), normalized], Task::from_row)? {
            let task = row?;
            let publication = task
                .data
                .get("require_publication")
                .unwrap_or(&Value::Bool(false));
            // A marker without its snapshot is a damaged workflow, never a legacy task.
            if *publication != require_publication
                || task.data.get("workflow_source_thread") != source_thread.as_ref()
                || task.data.get("workflow_template_id") != template_id
                || task.data.get("agent_workflow") != Some(workflow)
                || task.data["agent_workflow_digest"] != digest
            {
                continue;
            }
            if mode.is_brainstorming()
                && (task.data["brainstorm_channel"] != "local"
                    || task.data["brainstorm_owner"]
                        != crate::brainstorming::local_actor()?["user_id"])
            {
                continue;
            }
            task.workflow_definition()?;
            return Ok(Some(task));
        }
        Ok(None)
    }

    pub(crate) fn add_local_mode(&self, spec: &Value, data: Value, mode: TaskMode) -> Result<Task> {
        self.insert(
            spec,
            data,
            Admission {
                source: "local",
                mode,
                ..Default::default()
            },
        )
        .map(|(task, _)| task)
    }

    pub(crate) fn admit_github_command(
        &self,
        spec: &Value,
        work: GithubWork<'_>,
        origin: Value,
        snapshot: &Value,
    ) -> Result<(Task, bool)> {
        let fingerprint = crate::settings::digest(&json!([
            "github-dispatch",
            origin["repository_id"],
            origin["kind"],
            origin["number"]
        ]));
        let (source, mode, issue, mut data) = match work {
            GithubWork::Issue(number, mode) => ("github", mode, Some(number), json!({})),
            GithubWork::Discussion => ("github", TaskMode::Brainstorming, None, json!({})),
            GithubWork::SecurityProposal(path) => (
                "scout",
                TaskMode::Development,
                None,
                json!({"scout_paths":[path],"scan_alert":origin["number"],"scan_base":origin["observation"]["commit"]}),
            ),
        };
        data["agent_workflow"] = snapshot.clone();
        let (task, created) = self.insert(
            spec,
            data,
            Admission {
                source,
                mode,
                issue,
                fingerprint: Some(&fingerprint),
                ..Default::default()
            },
        )?;
        if created {
            self.event("github_dispatch_admitted", origin, Some(&task), None)?;
        }
        Ok((task, created))
    }

    pub(crate) fn add_design_handoff(
        &self,
        spec: &Value,
        mut data: Value,
        mode: TaskMode,
        fingerprint: &str,
    ) -> Result<(Task, bool)> {
        // The first implementation continues this delivery. A separately scoped
        // implementation is independent and must not overwrite that workspace.
        let topic = string(&data["approved_design"], "task_id")?;
        let owner = self.get(topic)?;
        self.require_runnable(&owner)?;
        ensure!(
            !crate::workspace::current_root_rejection(&owner),
            "The root delivery has been rejected."
        );
        if owner.data["worktree_retention"]["available"] == true
            && owner.data["work_version"] == data["approved_design"]["version"]
            && !self.scalar::<bool>("SELECT EXISTS(SELECT 1 FROM tasks WHERE json_extract(data,'$.workspace_root_id')=?)",[topic])? {
            data["workspace_root_id"] = json!(topic);
        }
        self.insert_local_followup(spec, data, mode, fingerprint)
    }

    pub(crate) fn add_workflow_followup(
        &self,
        spec: &Value,
        data: Value,
        mode: TaskMode,
        fingerprint: &str,
    ) -> Result<(Task, bool)> {
        ensure!(
            data.get("workspace_root_id").is_none(),
            "A workflow follow-up requires an independent root."
        );
        self.insert_local_followup(spec, data, mode, fingerprint)
    }

    fn insert_local_followup(
        &self,
        spec: &Value,
        data: Value,
        mode: TaskMode,
        fingerprint: &str,
    ) -> Result<(Task, bool)> {
        let input = data.get("workflow_source").xor(data.get("review_input"));
        ensure!(
            !fingerprint.trim().is_empty()
                && input
                    .and_then(Value::as_object)
                    .is_some_and(|fields| !fields.is_empty())
                && data.get("workflow_source_thread").is_none(),
            "A workflow follow-up requires a fingerprint and one frozen input."
        );
        if let Some(design) = data.get("approved_design") {
            let source = &data["workflow_source"];
            ensure!(
                string(source, "task_id")? == string(design, "task_id")?
                    && source["version"] == design["version"]
                    && source["digest"] == design["digest"],
                "The approved design and workflow must share one source."
            );
        }
        self.insert(
            spec,
            data,
            Admission {
                source: "local",
                mode,
                fingerprint: Some(fingerprint),
                local_followup: true,
                ..Default::default()
            },
        )
    }

    pub(crate) fn add_telegram(
        &self,
        spec: &Value,
        mode: TaskMode,
        fingerprint: &str,
        snapshot: &Value,
    ) -> Result<(Task, bool)> {
        self.insert(
            spec,
            json!({"agent_workflow":snapshot}),
            Admission {
                source: "telegram",
                mode,
                fingerprint: Some(fingerprint),
                ..Default::default()
            },
        )
    }

    pub(crate) fn add(
        &self,
        spec: &Value,
        source: &str,
        issue: Option<i64>,
        issue_digest: Option<&str>,
        fingerprint: Option<&str>,
        data: Value,
    ) -> Result<(Task, bool)> {
        self.insert(
            spec,
            data,
            Admission {
                source,
                issue,
                issue_digest,
                fingerprint,
                ..Default::default()
            },
        )
    }

    fn insert(&self, spec: &Value, data: Value, origin: Admission<'_>) -> Result<(Task, bool)> {
        let Admission {
            source,
            issue,
            issue_digest,
            fingerprint,
            local_followup,
            parent_id,
            branch_slug,
            mode,
        } = origin;
        ensure!(
            local_followup
                || ["workflow_source", "review_input", "approved_design"]
                    .iter()
                    .all(|key| data.get(key).is_none()),
            "Frozen inputs require a local workflow follow-up."
        );
        ensure!(
            data.is_object() || data.is_null(),
            "Expected task data object."
        );
        let mut normalized = task_spec(spec)?;
        if source == "local" && parent_id.is_none() && fingerprint.is_none() {
            for field in ["target_branch", "authorized_inputs"] {
                if let Some(value) = spec.get(field) {
                    ensure!(
                        if field == "target_branch" {
                            value.is_string()
                        } else {
                            value.is_array()
                        },
                        "Invalid local workspace option {field}."
                    );
                    normalized[field] = value.clone();
                }
            }
        }
        let spec = normalized;
        if let Some(required) = data.get("require_publication") {
            ensure!(
                required.is_boolean() && parent_id.is_none(),
                "require_publication applies only to a root workflow."
            );
        }
        if data["require_publication"] == true {
            let destination = &data["publication_destination"];
            ensure!(
                data.get("workspace_root_id").is_none()
                    && destination
                        .as_object()
                        .is_some_and(|fields| fields.len() == 2)
                    && ["repository", "ideas_category_id"].iter().all(|key| {
                        destination[*key].as_str().is_some_and(|s| {
                            !s.is_empty()
                                && !s.contains(char::is_whitespace)
                                && !s.contains(char::is_control)
                        })
                    }),
                "Required publication needs a root publication_destination with repository and ideas_category_id."
            );
        } else {
            ensure!(
                data.get("publication_destination").is_none(),
                "Only a required publication can bind publication_destination."
            );
        }
        let mut data = if mode == TaskMode::Brainstorming {
            let mut initial = crate::brainstorming::initial_data()?;
            // The local owner, channel and decision history come only from initial_data.
            for &key in ["agent_workflow", "agent_workflow_digest"]
                .iter()
                .chain(ROOT_WORKFLOW_FIELDS)
            {
                if let Some(value) = data.get(key) {
                    initial[key] = value.clone();
                }
            }
            if local_followup && let Some(items) = data.get("acceptance_items") {
                initial["acceptance_items"] = items.clone();
            }
            initial
        } else {
            let mut data = data;
            if data["delegation_enabled"].is_null() {
                data["delegation_enabled"] = json!(parent_id.is_none() && source != "scout");
            }
            data
        };
        if let Some(parent) = parent_id {
            let owner = self.get(parent)?;
            ensure!(
                owner.id == parent
                    && owner.mode.is_development()
                    && owner.data["workspace_lifecycle"] == 2,
                "Invalid implementation parent."
            );
            owner.workflow_definition()?;
            self.development_ancestors(&owner, false)?;
            ensure!(
                data.get("workflow_source_thread").is_none(),
                "Only a root workflow can return to a source chat."
            );
            owner.inherit_workflow_snapshot(&mut data)?;
            data["workspace_root_id"] = json!(
                owner.data["workspace_root_id"]
                    .as_str()
                    .unwrap_or(&owner.id)
            );
        } else {
            let snapshot = data
                .get("agent_workflow")
                .context("Missing agent_workflow snapshot.")?;
            mode.check_delivery_mode(crate::workflow::config::definition(snapshot)?)?;
            ensure!(
                data.get("agent_workflow_digest")
                    .is_none_or(|marker| marker == &snapshot["digest"]),
                "agent_workflow_digest does not match the selected workflow."
            );
            if let Some(thread) = data.get("workflow_source_thread") {
                ensure!(
                    source == "local" && crate::nonempty_text(thread).is_some(),
                    "A workflow handoff requires a local source thread."
                );
            }
            data["agent_workflow_digest"] = snapshot["digest"].clone();
        }
        if (issue.is_some() || fingerprint.is_some())
            && let Some(task) = self
                .query_row(
                    "SELECT * FROM tasks WHERE issue=? OR fingerprint=? LIMIT 1",
                    params![issue, fingerprint],
                    Task::from_row,
                )
                .optional()?
        {
            self.require_runnable(&task)?;
            if local_followup {
                ensure!(
                    task.source == source
                        && task.parent_id.is_none()
                        && task.mode == mode
                        && task.spec == spec
                        && data
                            .get("acceptance_items")
                            .is_none_or(|items| task.data.get("acceptance_items") == Some(items))
                        && task.data["agent_workflow"] == data["agent_workflow"]
                        && ROOT_WORKFLOW_FIELDS
                            .iter()
                            .all(|key| task.data.get(key) == data.get(key)),
                    "Workflow fingerprint conflicts with an existing task."
                );
            }
            return Ok((task, false));
        }
        let phase = if mode == TaskMode::Brainstorming {
            "brainstorm_plan"
        } else if parent_id.is_some() {
            "queued"
        } else {
            "plan"
        };
        data["workspace_lifecycle"] = json!(2);
        // Only the validated internal child data carries a host reservation.
        // A root submission or user-controlled spec never chooses a task ID.
        let task_id = if source == "subtask"
            && parent_id.is_some()
            && let Some(receipt) = data.get("delegation")
        {
            let reserved = string(receipt, "task_id")?;
            ensure!(
                crate::valid_id(reserved),
                "Invalid delegated implementation ID."
            );
            reserved.to_owned()
        } else {
            id()
        };
        let branch = if mode == TaskMode::Brainstorming {
            format!("loop-task/{task_id}")
        } else {
            self.new_branch(&spec, parent_id, branch_slug)?
        };
        let task = self.query_row("INSERT INTO tasks(id,spec,source,issue,issue_digest,fingerprint,revision,generation,
            phase,ready_at,data,created_at,parent_id,branch,mode) VALUES(?1,?2,?3,?4,?5,?6,1,1,?7,?8,?9,?8,?10,?11,?12) RETURNING *",
            params![task_id, spec, source, issue, issue_digest, fingerprint, phase, now(), data, parent_id, branch, mode.canonical_name()], Task::from_row)?;
        self.event(
            "task_created",
            json!({"source":source, "issue":issue, "spec":spec, "mode":mode, "parent_id":parent_id}),
            Some(&task),
            None,
        )?;
        Ok((
            if source == "scout" {
                self.request_scout_approval(&task, None)?
            } else {
                task
            },
            true,
        ))
    }

    /// Read-only view of the same run and path reservations checked by `start`.
    pub(crate) fn step_available(&self, task: &Task) -> Result<bool> {
        Ok(self.scalar(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM tasks t WHERE t.id=?1 AND t.generation=?2
                AND json_extract(t.data,'$.workspace_lifecycle')=2 AND {STEP_AVAILABLE})"
            ),
            params![task.id, task.generation],
        )?)
    }

    pub fn start(&self, task: &Task) -> Result<String> {
        ensure!(
            crate::workspace::lifecycle_enabled(),
            "Workspace lifecycle is disabled."
        );
        let current = self.get(&task.id)?;
        ensure!(&current == task, StaleTask(task.id.clone()));
        self.require_runnable(&current)?;
        ensure!(
            !crate::workspace::current_root_rejection(
                &self.get(crate::workspace::root_task_id(task))?
            ),
            StaleTask(task.id.clone())
        );
        ensure!(!self.pending_guidance(task)?, StaleTask(task.id.clone()));
        let run = id();
        let count = self.execute(&format!("INSERT INTO runs(id,task_id,revision,generation,phase,status,started_at)
            SELECT ?1,t.id,t.revision,t.generation,t.phase,'running',?2 FROM tasks t WHERE t.id=?3 AND t.generation=?4
            AND json_extract(t.data,'$.workspace_lifecycle')=2
            AND {STEP_AVAILABLE}"),
            params![run, now(), task.id, task.generation])?;
        if count == 0 {
            return Err(StaleTask(task.id.clone()).into());
        }
        self.event(
            "run_started",
            json!({"phase":task.phase, "checkpoint":task.data["checkpoint"]}),
            Some(task),
            Some(&run),
        )?;
        Ok(run)
    }

    pub(crate) fn run_status(&self, task: &Task, run: &str) -> rusqlite::Result<String> {
        self.scalar(
            "SELECT status FROM runs WHERE id=? AND task_id=? AND revision=?",
            params![run, task.id, task.revision],
        )
    }

    pub(crate) fn run_recorded(&self, task: &Task, run: &str) -> Result<bool> {
        Ok(self.run_status(task, run).optional()?.as_deref() == Some("recorded"))
    }

    pub(crate) fn run_is_current(&self, task: &Task, run: &str) -> Result<bool> {
        Ok(self.scalar(
            "SELECT EXISTS(SELECT 1 FROM runs r JOIN tasks t ON r.task_id=t.id AND r.generation=t.generation
                WHERE t.id=?1 AND t.generation=?2 AND r.id=?3 AND r.status='running'
                AND t.source<>'chat' AND json_extract(t.data,'$.workspace_lifecycle')=2
                AND json_extract(t.data,'$.agent_workflow.digest')=?4
                AND json_extract(t.data,'$.agent_workflow_digest') IS ?5)",
            params![task.id, task.generation, run, task.data["agent_workflow"]["digest"].as_str(), task.data["agent_workflow_digest"].as_str()],
        )?)
    }

    fn finish_run(&self, run: &str, status: &str) -> Result<bool> {
        Ok(self.execute(
            "UPDATE runs SET status=?,finished_at=? WHERE id=? AND status='running'",
            params![status, now(), run],
        )? == 1)
    }

    pub fn abandon(&self, run: &str) -> Result<()> {
        self.finish_run(run, "superseded")?;
        Ok(())
    }

    // Generation and run both participate in the compare-and-swap, including after crash recovery.
    fn save(
        &self,
        task: &Task,
        phase: &str,
        ready_at: i64,
        data: &Value,
        revision: Option<(&Value, Option<&str>)>,
        run: Option<&str>,
    ) -> Result<Task> {
        let persisted = self.get(&task.id)?;
        ensure!(
            persisted.source != "chat"
                && persisted.data["workspace_lifecycle"] == 2
                && (persisted.data.get("agent_workflow").is_some()
                    || persisted.data.get("agent_workflow_digest").is_some()
                    || persisted.data.get("workflow_source_thread").is_some()),
            "Historical task is read-only."
        );
        let mut next = data.clone();
        // A damaged binding may still be recorded as blocked or cancelled.
        // No other transition can bypass a recovery error.
        if !matches!(phase, "blocked" | "cancelled") {
            persisted.workflow_definition()?;
            self.development_ancestors(&persisted, false)?;
        }
        persisted.preserve_workflow(&mut next)?;
        if persisted.data["require_publication"] == true {
            persisted.preserve_field(&mut next, "workspace_root_id")?;
        }
        let phase =
            crate::workflow::publication::delivery_phase(self, &persisted, phase, &mut next)?;
        next["workspace_lifecycle"] = json!(2);
        if let Some(root) = persisted.data["workspace_root_id"].as_str() {
            next["workspace_root_id"] = json!(root);
        }
        if let Some(retention) = crate::workspace::retention_for_task(self.directory, &persisted)? {
            next["worktree_retention"] = retention;
        }
        let updated = self
            .query_row(
                "UPDATE tasks SET spec=coalesce(?1,spec),issue_digest=coalesce(?2,issue_digest),
            revision=revision+(?1 IS NOT NULL),generation=generation+1,phase=?3,ready_at=?4,
            data=?5
            WHERE id=?6 AND generation=?7 AND (?8 IS NULL OR EXISTS(SELECT 1 FROM runs
                WHERE id=?8 AND task_id=?6 AND generation=?7 AND status='running')) RETURNING *",
                params![
                    revision.map(|r| r.0),
                    revision.and_then(|r| r.1),
                    phase,
                    ready_at,
                    next,
                    task.id,
                    task.generation,
                    run,
                ],
                Task::from_row,
            )
            .optional()?
            .ok_or_else(|| StaleTask(task.id.clone()))?;
        if let Some(run) = run {
            ensure!(
                self.finish_run(run, "recorded")?,
                StaleTask(task.id.clone())
            );
        }
        if persisted.data["children"].is_array() && matches!(phase, "cancelled" | "plan") {
            self.retire_children(&persisted)?;
        }
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn transition(
        &self,
        task: &Task,
        phase: &str,
        kind: &str,
        data: Value,
        event: Value,
        run: Option<&str>,
        after: i64,
    ) -> Result<Task> {
        let updated = self.save(
            task,
            phase,
            now().saturating_add(after),
            if data.is_null() { &task.data } else { &data },
            None,
            run,
        )?;
        if let Some(run) = run {
            let receipt = match kind {
                "plan_frozen" | "subtasks_created" => Some(("已形成研发计划", "plan")),
                "work_step"
                    if matches!(phase, "brainstorm_wait" | "done")
                        && updated.data["brainstorm_prompt"]["kind"] == "final" =>
                {
                    Some(("已形成待审草案", "summary"))
                }
                _ => None,
            };
            if let Some((step, field)) = receipt
                && event[field].is_string()
            {
                self.record_guidance_use(&updated, run, step)?;
            }
        }
        self.event(
            kind,
            if event.is_null() { json!({}) } else { event },
            Some(&updated),
            run,
        )?;
        Ok(updated)
    }

    /// Immediately transitions the task while retaining fields outside the patch.
    pub(crate) fn patch_task(
        &self,
        task: &Task,
        phase: &str,
        kind: &str,
        fields: Value,
        event: Value,
    ) -> Result<Task> {
        self.transition(task, phase, kind, patch(&task.data, fields), event, None, 0)
    }

    pub fn revise(&self, task: &Task, spec: &Value, issue_digest: Option<&str>) -> Result<Task> {
        ensure!(!task.terminal(), "Completed tasks require a new Issue.");
        let mut normalized = task_spec(spec)?;
        if let Some(target) = task.spec.get("target_branch") {
            normalized["target_branch"] = target.clone();
        }
        if task.source == "local"
            && task.parent_id.is_none()
            && let Some(entries) = spec.get("authorized_inputs")
        {
            ensure!(
                entries.is_array(),
                "Expected explicit authorized input paths."
            );
            normalized["authorized_inputs"] = entries.clone();
        }
        let spec = normalized;
        let brainstorming = task.mode == TaskMode::Brainstorming;
        ensure!(
            !brainstorming
                || (task.data["brainstorm_channel"] == "local"
                    && task.data["brainstorm_owner"]
                        == crate::brainstorming::local_actor()?["user_id"]),
            "This brainstorming task must be revised by its local owner."
        );
        let mut data = if brainstorming {
            crate::brainstorming::replacement_data(self, task, &spec)?
        } else {
            patch(
                &task.replan_data(true),
                json!({"correction": {"previous_revision":task.revision, "previous_spec":task.spec}}),
            )
        };
        if data["acceptance_items"].is_array() {
            data["acceptance_items"] =
                crate::brainstorming::numbered_acceptance(&spec["acceptance_criteria"])?;
        }
        let mut revised = self.save(
            task,
            if brainstorming {
                "brainstorm_plan"
            } else if task.phase == "queued" {
                "queued"
            } else {
                "plan"
            },
            now(),
            &data,
            Some((&spec, issue_digest)),
            None,
        )?;
        self.event("task_revised", json!({"spec":spec}), Some(&revised), None)?;
        let prior = prior_block(&task.data["block"]);
        if prior["decision"]["kind"] == "scout" || self.scout_needs_approval(&revised)? {
            revised = self.request_scout_approval(&revised, None)?;
        }
        self.clear_github_retry(&task.id)?;
        Ok(revised)
    }

    pub(crate) fn reconcile_checkpoint(
        &self,
        task: &Task,
        interrupted: &str,
        result: Result<String>,
        run: Option<&str>,
    ) -> Result<Task> {
        let mut event = json!({"interrupted_run":interrupted, "generation":task.generation + 1});
        let (phase, kind, fields) = match result {
            Ok(checkpoint) => {
                event["checkpoint"] = json!(checkpoint);
                let steps = task.data["steps"]
                    .as_i64()
                    .unwrap_or_default()
                    .saturating_add(1);
                (
                    "implement",
                    "checkpoint_recovered",
                    json!({
                        "checkpoint":checkpoint, "steps":steps, "pending_checkpoint_run":null,
                        "candidate":null, "validation":null, "review":null, "pr_review":null,
                        "pr_review_draft":null, "action_error":null, "block":null
                    }),
                )
            }
            Err(error) => {
                let detail = crate::redact(&format!("{error:#}"));
                event["checkpoint_error"] = json!(crate::tail(&detail, 800));
                (
                    "blocked",
                    "checkpoint_conflict",
                    json!({
                        "pending_checkpoint_run":interrupted,
                        "block":{"reason":"checkpoint_conflict","resume":"implement","run":interrupted,
                            "message":format!("中断检查点未通过核验，已保留原进度。请核对 refs/pi-loop/checkpoints/{interrupted} 的父提交、任务版本和文件范围。重试会重新核验该引用。详情：{}", crate::tail(&detail, 800))}
                    }),
                )
            }
        };
        self.transition(task, phase, kind, patch(&task.data, fields), event, run, 0)
    }

    pub fn retry(&self, task: &Task) -> Result<Task> {
        let current = self.get(&task.id)?;
        ensure!(&current == task, StaleTask(task.id.clone()));
        self.require_runnable(&current)?;
        ensure!(
            task.retryable(),
            "Retry requires a blocked task without a pending operator decision or Issue revision."
        );
        let resume = string(&task.data["block"], "resume")?;
        let mut fields = json!({"block":null, "action_error":null, "waiting_since":now()});
        if task.data["block"]["reason"] == "repair_cycle" {
            fields["repair_window"] = Value::Null;
        }
        if task.recovery_action().is_none() && task.data["block"]["reason"] != "task_budget" {
            fields = patch(
                &fields,
                json!({"repairs":0, "repair_key":null, "repair_window":null, "total_repairs":0}),
            );
        }
        let task = self.patch_task(task, resume, "operator_retry", fields, json!({}))?;
        self.clear_github_retry(&task.id)?;
        Ok(task)
    }

    pub fn clear_github_retry(&self, task_id: &str) -> Result<()> {
        self.delete_meta(&format!("github_retry:{task_id}"))
    }

    pub(crate) fn issue_task_id(&self, number: i64) -> Result<Option<String>> {
        Ok(self
            .scalar("SELECT id FROM tasks WHERE issue=?", [number])
            .optional()?)
    }

    pub fn attach_issue(&self, task_id: &str, number: i64, digest: &str) -> Result<Task> {
        let task = self.get(task_id)?;
        if task.phase == "cancelled" {
            self.require_workflow_workspace(&task)?;
            let (state, receipt) = self.effect(&format!("{}:issue", task.id))?;
            ensure!(
                task.parent_id.is_none()
                    && state.as_deref() == Some("confirmed")
                    && receipt["number"] == number,
                "Cancelled task requires a confirmed Issue creation receipt."
            );
        } else {
            self.require_runnable(&task)?;
        }
        if let Some(owner) = self.issue_task_id(number)?
            && owner != task_id
        {
            anyhow::bail!(
                "Issue #{number} has a creation receipt for {task_id} and is linked to {owner}."
            );
        }
        let attached = self.execute(
            "UPDATE tasks SET issue=?,issue_digest=? WHERE id=? AND issue IS NULL",
            params![number, digest, task_id],
        )?;
        let task = self.get(task_id)?;
        if task.issue != Some(number) {
            return Err(StaleTask(task_id.into()).into());
        }
        if attached != 0 {
            self.event(
                "issue_linked",
                json!({"issue":number, "digest":digest}),
                Some(&task),
                None,
            )?;
        }
        Ok(task)
    }

    pub fn latest_todo_list(&self, task: &Task) -> Result<Option<Value>> {
        self.todo_list(
            task,
            task.mode.is_brainstorming().then_some("research_lead"),
        )
    }

    pub fn latest_todo_list_for_role(&self, task: &Task, role: &str) -> Result<Option<Value>> {
        self.todo_list(task, Some(&crate::settings::agents::public_role_id(role)))
    }

    const TODO_SELECT: &'static str = "SELECT e.data, EXISTS(
                SELECT 1 FROM runs r
                JOIN tasks t ON r.task_id=t.id AND r.generation=t.generation
                WHERE r.id=e.run_id AND r.task_id=e.task_id AND r.status='running'
             ) AS active, e.task_id, e.revision FROM events e";

    fn todo_list(&self, task: &Task, role: Option<&str>) -> Result<Option<Value>> {
        let version = if task.mode.is_brainstorming() {
            let Some(version) = task.data["work_version"].as_i64() else {
                return Ok(None);
            };
            Some(version)
        } else {
            None
        };
        Ok(self
            .query_row(
                &format!(
                    "{}
                     WHERE e.task_id=?1 AND e.revision=?2 AND e.kind='todo_list_updated'
                       AND (?3 IS NULL OR json_extract(e.data,'$.work_version')=?3)
                       AND (?4 IS NULL OR json_extract(e.data,'$.role')=?4)
                     ORDER BY e.id DESC LIMIT 1",
                    Self::TODO_SELECT
                ),
                params![task.id, task.revision, version, role],
                |row| {
                    let data: Value = row.get("data")?;
                    Ok(project_todo_list(&data["todos"], row.get("active")?))
                },
            )
            .optional()?
            .flatten())
    }

    pub(crate) fn latest_todo_lists(&self, tasks: &[Task]) -> Result<TodoLists> {
        let mut lists = TodoLists::default();
        if tasks.is_empty() {
            return Ok(lists);
        }
        let wanted: HashMap<_, _> = tasks.iter().map(|task| (task.id.as_str(), task)).collect();
        // The newest event overall is also the newest for its role. Read both
        // projections together, keeping revisions and research versions separate.
        let mut stmt = self.prepare(&format!(
            "{}
             JOIN (
                 SELECT MAX(id) AS id FROM events
                 WHERE kind='todo_list_updated' AND task_id IS NOT NULL AND revision IS NOT NULL
                 GROUP BY task_id, revision, json_extract(data,'$.work_version'), json_extract(data,'$.role')
             ) latest ON latest.id = e.id
             ORDER BY e.id DESC",
            Self::TODO_SELECT
        ))?;
        let mut rows = stmt.query([])?;
        let mut seen = std::collections::HashSet::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get("task_id")?;
            let Some(&task) = wanted.get(id.as_str()) else {
                continue;
            };
            if task.revision != row.get::<_, i64>("revision")? {
                continue;
            }
            let data: Value = row.get("data")?;
            let role = data["role"].as_str();
            if task.mode.is_brainstorming() {
                let Some(version) = task.data["work_version"].as_i64() else {
                    continue;
                };
                if data["work_version"].as_i64() != Some(version) {
                    continue;
                }
            }
            let latest = (task.mode.is_development() || role == Some("research_lead"))
                && seen.insert(task.id.as_str());
            let Some(todos) = project_todo_list(&data["todos"], row.get("active")?) else {
                continue;
            };
            if latest {
                lists.by_task.insert(id.clone(), todos.clone());
            }
            if let Some(role) = role {
                lists
                    .by_role
                    .entry(id)
                    .or_default()
                    .entry(crate::settings::agents::public_role_id(role))
                    .or_insert(todos);
            }
        }
        Ok(lists)
    }

    pub fn active_runs(&self) -> Result<Vec<Value>> {
        self.column("SELECT json_object('id',id,'task_id',task_id,'revision',revision,'generation',generation,'phase',phase,
            'started_at',started_at) FROM runs WHERE status='running' ORDER BY started_at,rowid", [])
    }

    // Existing projects can have a trigger guarding the original pause key.
    // Use the operator's separate key only when it is already present.
    fn metadata_key<'a>(&self, key: &'a str) -> Result<&'a str> {
        const OPERATOR_PAUSE: &str = "workspace_v2_paused";
        if key == "scheduler_paused"
            && self.scalar::<bool>(
                "SELECT EXISTS(SELECT 1 FROM metadata WHERE key=?)",
                [OPERATOR_PAUSE],
            )?
        {
            return Ok(OPERATOR_PAUSE);
        }
        Ok(key)
    }

    pub fn meta(&self, key: &str) -> Result<Value> {
        let key = self.metadata_key(key)?;
        Ok(self
            .scalar("SELECT value FROM metadata WHERE key=?", [key])
            .optional()?
            .unwrap_or(Value::Null))
    }

    pub fn set_meta(&self, key: &str, value: &Value) -> Result<()> {
        let key = self.metadata_key(key)?;
        self.execute(
            "INSERT OR REPLACE INTO metadata(key,value) VALUES(?,?)",
            params![key, value.to_string()],
        )?;
        Ok(())
    }

    pub(crate) fn delete_meta(&self, key: &str) -> Result<()> {
        self.execute(
            "DELETE FROM metadata WHERE key=?",
            [self.metadata_key(key)?],
        )?;
        Ok(())
    }

    pub fn verified_telegram_owner(&self) -> Result<Option<i64>> {
        Ok(self.scalar("SELECT json_extract(data,'$.operator_id') FROM events WHERE task_id IS NULL AND
            kind='telegram_owner_bound' AND json_extract(data,'$.chat_type')='private' ORDER BY id DESC LIMIT 1",
            []).optional()?.flatten())
    }

    pub fn effect(&self, key: &str) -> Result<(Option<String>, Value)> {
        Ok(self
            .query_row(
                "SELECT state,receipt FROM effects WHERE key=?",
                [key],
                |row| row.try_into(),
            )
            .optional()?
            .unwrap_or((None, Value::Null)))
    }

    pub fn effect_started(&self, key: &str, task: &Task) -> Result<bool> {
        self.require_runnable(&self.get(&task.id)?)?;
        if key
            .strip_prefix(&task.id)
            .is_some_and(|suffix| suffix.starts_with(":merge:"))
        {
            ensure!(!self.pending_guidance(task)?, StaleTask(task.id.clone()));
        }
        let inserted = self.execute(
            "INSERT OR IGNORE INTO effects VALUES(?,?,'sent',NULL)",
            params![key, task.id],
        )?;
        self.event("github_intent", json!({"key":key}), Some(task), None)?;
        Ok(inserted != 0)
    }

    pub fn effect_confirmed(&self, key: &str, task: &Task, receipt: &Value) -> Result<()> {
        let (state, prior) = self.effect(key)?;
        if state.as_deref() == Some("confirmed") && &prior == receipt {
            return Ok(());
        }
        self.execute(
            "INSERT INTO effects VALUES(?,?,'confirmed',?) ON CONFLICT(key) DO UPDATE SET
            state='confirmed',receipt=excluded.receipt",
            params![key, task.id, receipt.to_string()],
        )?;
        self.event(
            "github_confirmed",
            json!({"key":key, "receipt":receipt}),
            Some(task),
            None,
        )?;
        Ok(())
    }

    pub fn pending_effects(&self) -> Result<Vec<Value>> {
        self.column("SELECT json_object('key',key,'task_id',task_id,'state',state) FROM effects WHERE state='sent' ORDER BY key",
            [])
    }

    pub fn clear_effect(&self, key: &str, task: &Task) -> Result<()> {
        if self.execute(
            "DELETE FROM effects WHERE key=? AND task_id=? AND state='sent'",
            params![key, task.id],
        )? != 0
        {
            self.event(
                "github_intent_cleared",
                json!({"key":key}),
                Some(task),
                None,
            )?;
        }
        Ok(())
    }

    pub fn pending_decisions(&self) -> Result<Vec<Task>> {
        self.rows(&TaskList::Decisions.select("*"), [], Task::from_row)
    }

    pub fn scout_needs_approval(&self, task: &Task) -> Result<bool> {
        if task.source != "scout" {
            return Ok(false);
        }
        Ok(self.scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM events WHERE task_id=?1 AND (kind='plan_frozen' OR
            (kind='decision_answered' AND revision=?2 AND json_extract(data,'$.kind')='scout' AND
                json_extract(data,'$.choice') IN ('A','text'))))",
            params![task.id, task.revision],
        )?)
    }

    pub fn request_scout_approval(&self, task: &Task, run: Option<&str>) -> Result<Task> {
        let outer = &task.data["block"];
        let existing = &prior_block(outer)["decision"];
        if task.phase == "blocked"
            && existing["kind"] == "scout"
            && existing["revision"] == task.revision
        {
            return Ok(task.clone());
        }
        let mut question = match crate::nonempty_text(&task.data["red"]["check"]) {
            Some(check) => format!("巡检连续两次复现了检查 {check} 的失败。"),
            None if task.data["scan_alert"].is_i64() => {
                format!("代码扫描报告了开放告警 #{}。", task.data["scan_alert"])
            }
            None => "巡检发现了可复现的问题。".into(),
        };
        question.push_str(&format!(
            "是否开始处理？\n\n{}",
            string(&task.spec, "objective")?
        ));
        if let Some(evidence) = task.data["scout_evidence"].as_str() {
            question.push_str(&format!("\n\n根因依据：{evidence}"));
        }
        if let Some(paths) = task.data["scout_paths"]
            .as_array()
            .filter(|paths| !paths.is_empty())
        {
            let scope = paths
                .iter()
                .take(4)
                .map(|p| p.as_str().context("Expected a scout path"))
                .collect::<Result<Vec<_>>>()?
                .join("、");
            question.push_str(&format!("\n\n预计涉及 {scope}"));
            if paths.len() > 4 {
                question.push_str(&format!(" 等 {} 个文件", paths.len()));
            }
        }
        let block = decision_block(
            "plan",
            task.revision,
            &question,
            json!({"A":"做", "B":"不做"}),
            "scout",
        );
        let event = block["decision"].clone();
        let waiting = if outer["reason"] == "issue_revised" {
            patch(outer, json!({"previous_block":block}))
        } else {
            block
        };
        self.transition(
            task,
            "blocked",
            "decision_requested",
            patch(&task.data, json!({"block":waiting})),
            event,
            run,
            0,
        )
    }

    pub fn set_delivery_paused(&self, paused: bool) -> Result<()> {
        let timestamp = now();
        if paused {
            self.execute(
                "INSERT OR IGNORE INTO metadata VALUES('github_paused_since',?)",
                [timestamp],
            )?;
        } else {
            let pause = self.meta("github_paused_since")?;
            if pause.is_null() {
                return Ok(());
            }
            let started = pause
                .as_i64()
                .context("Invalid GitHub delivery pause timestamp")?;
            for task in self.rows(
                "SELECT * FROM tasks WHERE phase IN ('publish','ci')",
                [],
                Task::from_row,
            )? {
                if self.runnable(&task)? {
                    self.execute("UPDATE tasks SET generation=generation+1,data=json_set(data,'$.waiting_since',
                        CASE WHEN json_type(data,'$.waiting_since')='integer' THEN ?1-max(0,?2-json_extract(data,'$.waiting_since'))
                            ELSE ?1 END) WHERE id=?3", params![timestamp, started.min(timestamp), task.id])?;
                }
            }
            self.delete_meta("github_paused_since")?;
        }
        Ok(())
    }

    pub fn check_delivery_deadline(&self, task: &Task, timeout: i64) -> Result<Task> {
        if !self.meta("github_paused_since")?.is_null() {
            return Ok(task.clone());
        }
        let timestamp = now();
        let Some(since) = task.data["waiting_since"].as_i64() else {
            return self.patch_task(
                task,
                &task.phase,
                "stall_clock_started",
                json!({"waiting_since":timestamp}),
                json!({"phase":task.phase}),
            );
        };
        let elapsed = timestamp.saturating_sub(since);
        if elapsed < timeout {
            return Ok(task.clone());
        }
        let reason = format!("{}_stalled", task.phase);
        let message = format!("No {} progress for {elapsed} seconds.", task.phase);
        self.patch_task(
            task,
            "blocked",
            &reason,
            json!({"block":{"reason":reason, "resume":task.phase, "message":message}}),
            json!({"message":message}),
        )
    }
}

fn prior_block(block: &Value) -> &Value {
    if block["reason"] == "issue_revised" {
        &block["previous_block"]
    } else {
        block
    }
}

pub(crate) fn normalize_todo_list(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    if items.is_empty() || items.len() > 50 {
        return None;
    }
    let mut normalized = Vec::with_capacity(items.len());
    let mut in_progress = false;
    for item in items {
        let obj = item.as_object()?;
        let raw_text = obj.get("text")?.as_str()?;
        if raw_text.chars().any(char::is_control) {
            return None;
        }
        let text = raw_text.trim();
        if text.is_empty() || text.chars().count() > 500 {
            return None;
        }
        let status = obj.get("status")?.as_str()?;
        match status {
            "pending" | "completed" => {}
            "in_progress" => {
                if in_progress {
                    return None;
                }
                in_progress = true;
            }
            _ => return None,
        }
        normalized.push(json!({"text": text, "status": status}));
    }
    Some(Value::Array(normalized))
}

fn project_todo_list(raw_todos: &Value, active: bool) -> Option<Value> {
    let mut normalized = normalize_todo_list(raw_todos)?;
    if !active && let Some(items) = normalized.as_array_mut() {
        for item in items {
            if item["status"] == "in_progress" {
                item["status"] = json!("pending");
            }
        }
    }
    Some(normalized)
}

#[cfg(test)]
impl Db<'_> {
    pub(crate) fn add_fixture(
        &self,
        spec: &Value,
        mut data: Value,
        mode: TaskMode,
    ) -> Result<Task> {
        if data.get("agent_workflow").is_none() {
            data["agent_workflow"] = crate::workflow::builtin(mode)?;
        }
        self.add_local_mode(spec, data, mode)
    }

    pub(crate) fn add_local(&self, spec: &Value, data: Value) -> Result<Task> {
        self.add_fixture(spec, data, TaskMode::Development)
    }

    pub(crate) fn add_description(&self, description: &str) -> Result<Task> {
        self.add_local(&crate::settings::spec_from_text(description)?, json!({}))
    }

    pub(crate) fn add_topic(&self, description: &str) -> Result<Task> {
        self.add_fixture(
            &crate::brainstorming::spec_from_text(description)?,
            json!({}),
            TaskMode::Brainstorming,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, mpsc};
    use std::thread;
    use tempfile::tempdir;

    fn spec(objective: &str) -> Value {
        json!({"title":"Fix answer", "objective":objective, "constraints":"Keep the API.", "acceptance_criteria":"Checks pass."})
    }

    #[test]
    fn repeated_local_request_finds_only_the_matching_open_root() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let spec = spec("Same request");
            let mode = TaskMode::Brainstorming;
            let root = db.add_fixture(&spec, json!({}), mode)?;
            let lookup = |mode| {
                db.matching_local_root_with_options(
                    &spec,
                    mode,
                    &root.data["agent_workflow"],
                    None,
                    None,
                    false,
                )
            };
            assert_eq!(lookup(mode)?.unwrap().id, root.id);
            assert!(lookup(TaskMode::Development)?.is_none());
            let blocked =
                db.test_transition(&root, "blocked", "blocked", root.data.clone(), json!({}))?;
            assert_eq!(lookup(mode)?.unwrap().id, root.id);
            db.test_transition(&blocked, "done", "done", blocked.data.clone(), json!({}))?;
            assert!(lookup(mode)?.is_none());

            let draft = db.add_fixture(&spec, json!({}), mode)?;
            db.record_deliverable_intent(
                &draft,
                json!({"kind":"draft_only"}),
                crate::brainstorming::local_actor()?,
            )?;
            assert!(lookup(mode)?.is_none());
            let labelled = db.add_fixture(&spec, json!({}), mode)?;
            db.patch_task(
                &labelled,
                &labelled.phase,
                "labelled",
                json!({"issue_labels":["urgent"]}),
                json!({}),
            )?;
            assert!(lookup(mode)?.is_none());
            Ok(())
        })
    }

    #[test]
    fn decision_queue_includes_workflow_questions_but_not_other_waits() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let block = decision_block("plan", 1, "Continue?", json!({"A":"Yes"}), "task");
            let legacy = task_at(db, "blocked", json!({"block":block}))?;
            let waiting = json!({"waiting":{"kind":"decision", "request_id":"question"}});
            let question = task_at(db, "waiting", waiting.clone())?;
            task_at(db, "waiting", json!({"waiting":{"kind":"children"}}))?;
            task_at(db, "plan", waiting)?;
            assert!(legacy.pending_decision().is_some());
            assert!(question.pending_decision().is_none());
            assert_eq!(
                db.task_ids(TaskList::Decisions)?,
                [legacy.id.clone(), question.id.clone()]
            );
            assert_eq!(db.pending_decisions()?, [legacy, question]);
            Ok(())
        })
    }

    fn unbind(db: &Db<'_>, task: &Task) -> Result<Task> {
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.agent_workflow','$.agent_workflow_digest') WHERE id=?",
            [&task.id],
        )?;
        db.get(&task.id)
    }

    fn workflow_snapshot(mode: TaskMode, prompt: &str) -> Value {
        let mut definition = json!({"name":"triage", "entry":"lead", "hooks":{},
            "roles":{"lead":{"prompt":prompt}}});
        if mode.is_development() {
            definition["roles"]["lead"]["hooks"] =
                json!({"after_agent":[{"handler":"run_checks"}]});
        }
        json!({"version":1,"definition":definition,
            "digest":crate::orchestration::records::canonical_digest(&definition)})
    }

    #[test]
    fn delivery_mode_follows_entry_hooks_at_admission_and_after_reload() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let request = spec("Check the review gate");
            for (mode, other) in [
                (TaskMode::Development, TaskMode::Brainstorming),
                (TaskMode::Brainstorming, TaskMode::Development),
            ] {
                let snapshot = workflow_snapshot(mode, "Author");
                let data = json!({"agent_workflow":snapshot});
                assert!(db.add_local_mode(&request, data.clone(), other).is_err());
                let root = db.add_local_mode(&request, data, mode)?;
                let swapped = workflow_snapshot(other, "Author");
                db.execute(
                    "UPDATE tasks SET data=json_set(data,'$.agent_workflow',json(?1),
                     '$.agent_workflow_digest',?2) WHERE id=?3",
                    params![swapped, string(&swapped, "digest")?, root.id],
                )?;
                let changed = db.get(&root.id)?;
                assert_eq!(
                    crate::workflow::task_definition(&changed)?,
                    &swapped["definition"]
                );
                assert!(changed.workflow_definition().is_err());
                assert!(db.start(&changed).is_err());
            }
            assert!(db.next()?.is_none());
            Ok(())
        })
    }

    #[test]
    fn followup_retries_require_the_same_frozen_inputs() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let request = spec("Continue the reviewed work");
            let mode = TaskMode::Development;
            let snapshot = workflow_snapshot(mode, "Author");
            let data = json!({"agent_workflow":snapshot,"review_input":{"digest":"first"}});
            let admit = |input| db.add_workflow_followup(&request, input, mode, "repair:1");
            assert!(db.add_local_mode(&request, data.clone(), mode).is_err());
            assert!(
                db.add_workflow_followup(&request, data.clone(), mode, " ")
                    .is_err()
            );
            assert!(admit(json!({"agent_workflow":snapshot})).is_err());
            assert!(admit(patch(&data, json!({"workflow_source":{"task_id":"other"}}))).is_err());
            let (first, created) = admit(data.clone())?;
            assert!(created);
            assert_eq!(first.fingerprint.as_deref(), Some("repair:1"));
            assert!(
                db.matching_local_root_with_options(&request, mode, &snapshot, None, None, false)?
                    .is_none()
            );
            let updated = db.patch_task(
                &first,
                "implement",
                "planned",
                json!({"plan":"fix"}),
                json!({}),
            )?;
            assert_eq!(admit(data.clone())?, (updated.clone(), false));
            assert!(
                db.add_workflow_followup(&spec("Other scope"), data.clone(), mode, "repair:1")
                    .is_err()
            );
            for change in [
                json!({"review_input":{"digest":"other"}}),
                json!({"require_publication":false}),
                json!({"agent_workflow":workflow_snapshot(mode,"New author")}),
            ] {
                assert!(admit(patch(&data, change)).is_err());
            }
            let revised = db.revise(&updated, &spec("Clarified request"), None)?;
            assert_eq!(revised.data["review_input"], data["review_input"]);
            assert!(
                db.patch_task(
                    &revised,
                    "plan",
                    "rewrite",
                    json!({"review_input":null}),
                    json!({})
                )
                .is_err()
            );
            assert_eq!(db.get(&first.id)?, revised);
            assert_eq!(db.task_events(&first, "task_created", 2)?.len(), 1);
            Ok(())
        })
    }

    #[test]
    fn document_source_survives_followup_admission_and_replanning() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let request = spec("Continue the approved draft");
            let items = crate::brainstorming::numbered_acceptance(&request["acceptance_criteria"])?;
            for mode in [TaskMode::Brainstorming, TaskMode::Development] {
                let input = json!({
                    "agent_workflow":workflow_snapshot(mode, "Author"),
                    "workflow_source":{"task_id":"original","revision":1,"generation":2,"version":1,"digest":"v1","workflow_digest":"workflow"},
                    "approved_design":{"task_id":"original","version":1,"digest":"v1","documents":{"draft":"original"},"acceptance_items":items},
                    "acceptance_items":items,
                });
                let key = mode.canonical_name();
                let mut mismatched = input.clone();
                mismatched["workflow_source"]["digest"] = json!("different");
                assert!(db.add_workflow_followup(&request, mismatched, mode, key).is_err());
                let (root, _) = db.add_workflow_followup(&request, input.clone(), mode, key)?;
                let revised = db.revise(&root, &spec("Clarified draft"), None)?;
                for fields in [&root.data, &root.replan_data(false), &root.replan_data(true), &revised.data] {
                    for key in ["workflow_source", "approved_design", "acceptance_items"] {
                        assert_eq!(fields[key], input[key]);
                    }
                }
                for key in ["workflow_source", "approved_design"] {
                    let mut forged = revised.clone();
                    forged.data[key]["digest"] = json!("replaced");
                    assert!(db.patch_task(&forged, &forged.phase, "forged", json!({}), json!({})).is_err());
                }
                assert_eq!(db.get(&root.id)?, revised);
            }
            Ok(())
        })
    }

    #[test]
    fn unbound_history_and_corrupt_definitions_cannot_run_or_starve_the_queue() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let (legacy, damaged) = store.write(|db| {
            let legacy = unbind(db, &add(db)?)?;
            let damaged = add(db)?;
            db.execute(
                "UPDATE tasks SET data=json_set(data,'$.agent_workflow.version',0) WHERE id=?",
                [&damaged.id],
            )?;
            let damaged = db.get(&damaged.id)?;
            let good = add(db)?;
            assert_eq!(db.next()?, Some(good));
            for task in [&legacy, &damaged] {
                assert!(task.workflow_definition().is_err());
                assert!(db.start(task).is_err());
                assert!(db.revise(task, &spec("Revised"), None).is_err());
                assert!(db.attach_issue(&task.id, 2, "new").is_err());
                assert!(db.effect_started("write", task).is_err());
                assert!(
                    db.insert(
                        &spec("Child"),
                        json!({}),
                        Admission {
                            source: "subtask",
                            parent_id: Some(&task.id),
                            ..Default::default()
                        }
                    )
                    .is_err()
                );
                assert_eq!(db.get(&task.id)?, *task);
            }
            assert!(
                db.test_transition(&legacy, "blocked", "legacy", Value::Null, json!({}))
                    .is_err()
            );
            assert!(db.active_runs()?.is_empty());
            Ok((legacy, damaged))
        })?;
        store.write(|db| {
            db.execute("UPDATE tasks SET phase='children'", [])?;
            let eligible = db.outdated_parent(Some("new"), "policy")?.unwrap();
            assert_ne!(eligible.id, legacy.id);
            assert_ne!(eligible.id, damaged.id);
            for task in [&legacy, &damaged] {
                db.execute("UPDATE tasks SET phase='blocked',data=json_set(data,'$.block',json(?)) WHERE id=?",
                    params![json!({"resume":"plan","reason":"task_budget"}),task.id])?;
                let blocked = db.get(&task.id)?;
                assert!(db.retry(&blocked).is_err());
                assert_eq!(db.get(&task.id)?, blocked);
            }
            Ok(())
        })
    }

    #[test]
    fn recovery_skips_unbound_and_corrupt_receipts_before_inspecting_checkpoints() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let (legacy, damaged, valid) = store.write(|db| {
            let legacy = task_at(db, "implement", json!({}))?;
            let damaged = task_at(db, "implement", json!({}))?;
            let valid = task_at(db, "implement", json!({}))?;
            db.start(&legacy)?;
            let stale_run = db.start(&damaged)?;
            assert!(db.run_is_current(&damaged, &stale_run)?);
            let live_run = db.start(&valid)?;
            assert!(db.run_is_current(&valid, &live_run)?);
            let legacy = unbind(db, &legacy)?;
            db.execute(
                "UPDATE tasks SET data=json_set(data,'$.agent_workflow_digest','bad') WHERE id=?",
                [&damaged.id],
            )?;
            assert!(!db.run_is_current(&damaged, &stale_run)?);
            Ok((legacy, db.get(&damaged.id)?, valid))
        })?;
        store.recover(|task, _| {
            assert_eq!(task.id, valid.id);
            Ok(Some("recovered".into()))
        })?;
        assert_eq!(store.get(&valid.id)?.data["checkpoint"], "recovered");
        for task in [legacy, damaged] {
            assert_eq!(store.get(&task.id)?, task);
            assert!(
                store
                    .read(|db| db.events(Some(&task.id), 1, None, Some("run_interrupted")))?
                    .is_empty()
            );
        }
        Ok(())
    }

    #[test]
    fn shared_definition_keeps_topic_history_in_each_project_after_reopen() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        let mode = TaskMode::Development;
        let original = workflow_snapshot(mode, "Original");
        let revised = workflow_snapshot(mode, "Revised");
        let create = |project: &str, snapshot: &Value| {
            Store::open(&root.join(project))?.write(|db| {
                db.add_local_mode(
                    &spec("Same topic"),
                    json!({"agent_workflow":snapshot}),
                    mode,
                )
            })
        };
        let first = create("a", &original)?;
        let other = create("b", &original)?;
        let later = create("b", &revised)?;
        let a = Store::open(&root.join("a"))?;
        let b = Store::open(&root.join("b"))?;
        assert_eq!(a.get(&first.id)?, first);
        assert!(a.get(&other.id).is_err());
        assert!(b.get(&first.id).is_err());
        assert_eq!(b.get(&other.id)?.data["agent_workflow"], original);
        assert_eq!(b.get(&later.id)?.data["agent_workflow"], revised);
        Ok(())
    }

    #[test]
    fn local_root_reuse_requires_the_same_workflow_snapshot() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let spec = spec("Same request");
            for mode in [TaskMode::Brainstorming, TaskMode::Development] {
                let snapshot = workflow_snapshot(mode, "Original");
                let lookup = |workflow: &Value| {
                    db.matching_local_root_with_options(&spec, mode, workflow, None, None, false)
                };
                assert!(db.add_local_mode(&spec, json!({}), mode).is_err());
                let legacy = unbind(db, &db.add_fixture(&spec, json!({}), mode)?)?;
                assert!(lookup(&snapshot)?.is_none());
                let first = db.add_local_mode(&spec, json!({"agent_workflow":snapshot}), mode)?;
                assert_eq!(first.data["agent_workflow_digest"], snapshot["digest"]);
                let mut changed = snapshot.clone();
                changed["definition"]["roles"]["lead"]["prompt"] = json!("Revised");
                assert!(lookup(&changed)?.is_none());
                assert!(
                    db.add_local_mode(&spec, json!({"agent_workflow":changed}), mode)
                        .is_err()
                );
                let changed = workflow_snapshot(mode, "Revised");
                let second = db.add_local_mode(&spec, json!({"agent_workflow":changed}), mode)?;
                assert_eq!(lookup(&snapshot)?.unwrap().id, first.id);
                assert_eq!(lookup(&changed)?.unwrap().id, second.id);
                assert!(
                    db.matching_local_root_with_options(
                        &spec,
                        mode,
                        &Value::Null,
                        None,
                        None,
                        false
                    )
                    .is_err()
                );
                assert_eq!(db.get(&legacy.id)?, legacy);
            }
            Ok(())
        })
    }

    #[test]
    fn damaged_workflow_is_not_reused_or_admitted_as_a_legacy_request() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let spec = spec("Missing snapshot");
            let mode = TaskMode::Brainstorming;
            let snapshot = workflow_snapshot(mode, "Original");
            let marker_only = json!({"agent_workflow_digest":"original"});
            assert!(db.add_local_mode(&spec, marker_only, mode).is_err());
            let mismatch = json!({"agent_workflow":snapshot,"agent_workflow_digest":"other"});
            assert!(db.add_local_mode(&spec, mismatch, mode).is_err());
            let task = db.add_local_mode(&spec, json!({"agent_workflow":snapshot}), mode)?;
            let run = db.start(&task)?;
            assert!(db.run_is_current(&task, &run)?);
            db.execute(
                "UPDATE tasks SET data=json_remove(data,'$.agent_workflow') WHERE id=?",
                [&task.id],
            )?;
            assert!(!db.run_is_current(&task, &run)?);
            db.abandon(&run)?;
            let damaged = db.get(&task.id)?;
            assert!(damaged.workflow_definition().is_err());
            assert!(db.start(&damaged).is_err());
            assert!(db.next()?.is_none());
            assert!(
                db.test_transition(&damaged, "done", "invalid", Value::Null, json!({}))
                    .is_err()
            );
            let blocked = db.test_transition(
                &damaged,
                "blocked",
                "workflow_recovery",
                Value::Null,
                json!({}),
            )?;
            assert_eq!(blocked.data["agent_workflow_digest"], snapshot["digest"]);
            assert!(blocked.data.get("agent_workflow").is_none());
            assert!(
                db.test_transition(&task, "done", "stale", task.data.clone(), json!({}))
                    .is_err()
            );
            assert!(
                db.matching_local_root_with_options(&spec, mode, &Value::Null, None, None, false)
                    .is_err()
            );
            assert!(
                db.matching_local_root_with_options(&spec, mode, &snapshot, None, None, false)?
                    .is_none()
            );
            Ok(())
        })
    }

    #[test]
    fn brainstorming_admission_keeps_only_the_workflow_from_input() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let input = json!({
                "agent_workflow":workflow_snapshot(TaskMode::Brainstorming, "Original"),
                "workflow_source_thread":"source",
                "brainstorm_channel":"github", "brainstorm_owner":"other",
                "brainstorm_decisions":[{"action":"approve"}], "work_version":9
            });
            let root = db.add_local_mode(&spec("Topic"), input.clone(), TaskMode::Brainstorming)?;
            assert_eq!(root.data["agent_workflow"], input["agent_workflow"]);
            assert_eq!(
                root.data["agent_workflow_digest"],
                input["agent_workflow"]["digest"]
            );
            assert_eq!(root.data["workflow_source_thread"], "source");
            assert_eq!(root.data["brainstorm_channel"], "local");
            assert_eq!(
                root.data["brainstorm_owner"],
                crate::brainstorming::local_actor()?["user_id"]
            );
            assert_eq!(root.data["brainstorm_decisions"], json!([]));
            assert_eq!(root.data["work_version"], 1);
            Ok(())
        })
    }

    #[test]
    fn workflow_binding_survives_replacement_and_cannot_be_injected_or_rewritten() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            for mode in [TaskMode::Development, TaskMode::Brainstorming] {
                let snapshot = workflow_snapshot(mode, "Original");
                let copy = json!(uuid::Uuid::new_v4().to_string());
                let input = json!({"agent_workflow":snapshot, "workflow_source_thread":"source",
                    "workflow_template_id":copy});
                let request = spec("Original");
                let root = db.add_local_mode(&request, input, mode)?;
                let from = |thread| {
                    db.matching_local_root_with_options(
                        &request,
                        mode,
                        &snapshot,
                        thread,
                        Some(&copy),
                        false,
                    )
                };
                assert!(from(None)?.is_none());
                assert_eq!(from(Some("source"))?.unwrap().id, root.id);
                assert!(from(Some("another"))?.is_none());
                let revised = db.revise(&root, &spec("Revised"), None)?;
                let fresh = if mode.is_brainstorming() {
                    crate::brainstorming::initial_data()?
                } else {
                    json!({})
                };
                let saved =
                    db.test_transition(&revised, &revised.phase, "replace", fresh, json!({}))?;
                assert_eq!(saved.data["agent_workflow"], snapshot);
                assert_eq!(saved.data["agent_workflow_digest"], snapshot["digest"]);
                assert_eq!(saved.data["workflow_source_thread"], "source");
                assert_eq!(saved.data["workflow_template_id"], copy);
                for update in [
                    json!({"workflow_template_id":uuid::Uuid::new_v4().to_string()}),
                    json!({"workflow_source_thread":"another"}),
                    json!({"agent_workflow":null}),
                    json!({"agent_workflow_digest":"different"}),
                    json!({"agent_workflow":workflow_snapshot(mode, "Changed")}),
                ] {
                    let mut forged = saved.clone();
                    forged.data = patch(&saved.data, update);
                    assert!(
                        db.test_transition(&forged, "done", "rewrite", Value::Null, json!({}))
                            .is_err()
                    );
                }
                assert_eq!(db.get(&saved.id)?, saved);
                let legacy = unbind(db, &db.add_fixture(&request, json!({}), mode)?)?;
                assert!(
                    db.test_transition(&legacy, "done", "inject", saved.data, json!({}))
                        .is_err()
                );
            }
            Ok(())
        })
    }

    #[test]
    fn publication_destination_is_required_only_for_explicit_publication_roots() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let destination = json!({"repository":"acme/repo","ideas_category_id":"DIC_category"});
            for mode in [TaskMode::Development, TaskMode::Brainstorming] {
                let snapshot = crate::workflow::builtin(mode)?;
                let request = mode.spec_from_text("Publish notes")?;
                let data = json!({"agent_workflow":snapshot});
                let admit = |fields| db.add_local_mode(&request, patch(&data, fields), mode);
                for invalid in [
                    json!({"require_publication":true}),
                    json!({"require_publication":"true","publication_destination":destination}),
                    json!({"publication_destination":destination}),
                    json!({"require_publication":false,"publication_destination":destination}),
                    json!({"publication_destination":null}),
                    json!({"require_publication":true, "workspace_root_id":"other",
                        "publication_destination":destination}),
                ] {
                    assert!(admit(invalid).is_err());
                }
                for invalid in [
                    Value::Null, json!([]), json!({"repository":"acme/repo"}),
                    json!({"ideas_category_id":"DIC_category"}),
                    json!({"repository":" ","ideas_category_id":"DIC_category"}),
                    json!({"repository":"acme/repo","ideas_category_id":""}),
                    json!({"repository":"acme/repo","ideas_category_id":7}),
                    json!({"repository":"acme/repo","ideas_category_id":"DIC_category","extra":true}),
                ] {
                    let fields = json!({"require_publication":true,"publication_destination":invalid});
                    assert!(admit(fields).is_err());
                }
                let ordinary = admit(json!({"require_publication":false}))?;
                assert!(ordinary.data.get("publication_destination").is_none());
                let inject = json!({"publication_destination":destination});
                assert!(db.patch_task(&ordinary, &ordinary.phase, "inject", inject, json!({})).is_err());
                assert_eq!(db.get(&ordinary.id)?, ordinary);
            }
            assert_eq!(db.all(false)?.len(),2);
            Ok(())
        })
    }

    #[test]
    fn required_publication_keeps_its_destination_without_backfilling_history() -> Result<()> {
        let dir = tempdir()?;
        let rt = crate::test_support::local_runtime(
            dir.path(),
            "[project]\nallowed_paths=['src/**']\n[pi]\nbinary='/usr/bin/false'\n[checks.unit]\nargv=['true']\n[github_editor]\nenabled=true\nrepository='acme/repo'\nideas_category_id='DIC_category'\n",
        )?;
        let destination = crate::workflow::publication::destination(&rt.settings);
        for mode in [TaskMode::Development, TaskMode::Brainstorming] {
            let saved = rt.store.write(|db| {
                let root = db.add_local_mode(
                    &mode.spec_from_text("Publish notes")?,
                    json!({"agent_workflow":crate::workflow::builtin(mode)?,
                        "require_publication":true,"publication_destination":destination}),
                    mode,
                )?;
                for data in [
                    &root.data,
                    &root.replan_data(false),
                    &root.replan_data(true),
                ] {
                    assert_eq!(data["require_publication"], true);
                    assert_eq!(data["publication_destination"], destination);
                }
                let fresh = if mode.is_brainstorming() {
                    crate::brainstorming::initial_data()?
                } else {
                    json!({})
                };
                let replaced =
                    db.test_transition(&root, &root.phase, "replace", fresh, json!({}))?;
                assert_eq!(replaced.data["publication_destination"], destination);
                assert_eq!(replaced.data["require_publication"], true);
                db.revise(&replaced, &mode.spec_from_text("Revise notes")?, None)
            })?;
            let reopened = Store::open(&rt.store.directory)?;
            reopened.write(|db| {
                assert_eq!(db.get(&saved.id)?, saved);
                assert_eq!(saved.data["publication_destination"], destination);
                assert_eq!(saved.data["require_publication"], true);
                for update in [
                    json!({"publication_destination":null}),
                    json!({"publication_destination":patch(&destination,json!({"repository":"acme/new"}))}),
                    json!({"publication_destination":patch(&destination,json!({"ideas_category_id":"DIC_other"}))}),
                    json!({"workspace_root_id":"other"}),
                    json!({"require_publication":false}),
                ] {
                    let mut forged = saved.clone();
                    forged.data = patch(&saved.data, update);
                    assert!(db.test_transition(
                        &forged, &saved.phase, "rewrite", Value::Null, json!({})
                    ).is_err());
                }
                assert_eq!(db.get(&saved.id)?, saved);
                db.execute(
                    "UPDATE tasks SET data=json_remove(data,'$.publication_destination') WHERE id=?",
                    [&saved.id],
                )?;
                let legacy = db.get(&saved.id)?;
                let backfill = json!({"publication_destination":destination});
                assert!(db.patch_task(
                    &legacy, &legacy.phase, "backfill", backfill, json!({})
                ).is_err());
                let revised = db.revise(&legacy, &mode.spec_from_text("Legacy revision")?, None)?;
                assert_eq!(revised.data["require_publication"], true);
                assert!(revised.data.get("publication_destination").is_none());
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn workflow_child_keeps_its_binding_and_references_across_replans() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let snapshot = crate::workflow::builtin(TaskMode::Development)?;
            let destination = json!({"repository":"acme/repo","ideas_category_id":"DIC_category"});
            let root = db.add_local_mode(
                &spec("Root"),
                json!({"agent_workflow":snapshot,"workflow_source_thread":"source",
                    "require_publication":true,"publication_destination":destination}),
                TaskMode::Development,
            )?;
            let root = db.test_transition(&root, "plan", "replace", json!({}), json!({}))?;
            assert_eq!(root.data["require_publication"], true);
            assert_eq!(root.data["publication_destination"], destination);
            assert!(
                db.patch_task(
                    &root,
                    "plan",
                    "override",
                    json!({"require_publication":false}),
                    json!({})
                )
                .is_err()
            );
            for fields in [
                json!({"publication_destination":destination}),
                json!({"require_publication":true,"publication_destination":destination}),
            ] {
                assert!(
                    db.insert(
                        &spec("Invalid child"),
                        fields,
                        Admission {
                            source: "subtask",
                            parent_id: Some(&root.id),
                            ..Default::default()
                        }
                    )
                    .is_err()
                );
            }
            let (mut child, _) = db.insert(
                &spec("Child"),
                json!({"implementation_depth":1,
                "delegation_enabled":true, "workflow_role":null,
                "references":[{"thread_id":"th1"}]}),
                Admission {
                    source: "subtask",
                    parent_id: Some(&root.id),
                    ..Default::default()
                },
            )?;
            assert!(child.data.get("workflow_source_thread").is_none());
            assert!(child.data.get("require_publication").is_none());
            assert!(child.data.get("publication_destination").is_none());
            for data in [&root.data, &child.data] {
                assert!(data.get("context_mode").is_none());
                assert!(data.get("preceding_deliveries").is_none());
            }
            child.data["context_mode"] = json!("fresh");
            child.data["preceding_deliveries"] = json!(["private"]);
            child.data["fork_source_session"] = json!("/private.jsonl");
            for new_revision in [true, false] {
                let data = child.replan_data(new_revision);
                assert_eq!(data["agent_workflow"], snapshot);
                assert_eq!(data["agent_workflow_digest"], snapshot["digest"]);
                assert_eq!(data.get("workflow_role"), Some(&Value::Null));
                assert!(data.get("workflow_source_thread").is_none());
                assert!(data.get("require_publication").is_none());
                assert!(data.get("publication_destination").is_none());
                assert!(data.get("context_mode").is_none());
                assert!(data.get("preceding_deliveries").is_none());
                assert!(data.get("fork_source_session").is_none());
                assert_eq!(data["references"][0]["thread_id"], "th1");
            }
            child.phase = "plan".into();
            assert!(child.can_delegate());
            child.data["scope_request"] = json!({"reason":"pending"});
            assert!(!child.can_delegate());
            child.data["scope_request"] = Value::Null;
            child.data["implementation_depth"] = json!(MAX_IMPLEMENTATION_DEPTH);
            assert!(!child.can_delegate());
            Ok(())
        })
    }

    fn add(db: &Db<'_>) -> Result<Task> {
        db.add_local(&spec("Fix the answer."), json!({}))
    }

    fn task_at(db: &Db<'_>, phase: &str, data: Value) -> Result<Task> {
        db.test_transition(&add(db)?, phase, "fixture", data, Value::Null)
    }

    #[test]
    fn persisted_descendants_keep_one_workspace_after_data_replacement() -> Result<()> {
        let dir = tempdir()?;
        crate::test_support::init_repo(dir.path())?;
        let rt =
            crate::test_support::local_runtime(dir.path(), "[project]\nallowed_paths=['**']\n")?;
        std::fs::write(dir.path().join("tracked"), "baseline")?;
        crate::workspace::git_bytes(dir.path(), &["add", "tracked"])?;
        crate::workspace::git_bytes(dir.path(), &["commit", "-qm", "base"])?;
        let base = rt.base()?.unwrap();
        let root = rt.store.write(add)?;
        let path = rt.task_worktree(&root, &base)?.as_ref().to_path_buf();
        let mut parent = root.clone();
        for depth in 1..=3 {
            let child = rt.store.write(|db| {
                let (child, _) = db.insert(
                    &spec(&format!("Depth {depth}")),
                    json!({}),
                    Admission {
                        source: "subtask",
                        parent_id: Some(&parent.id),
                        mode: TaskMode::Development,
                        ..Default::default()
                    },
                )?;
                db.test_transition(&child, "plan", "test", json!({}), Value::Null)
            })?;
            let live = rt.store.get(&child.id)?;
            assert_eq!(crate::workspace::root_task_id(&live), root.id);
            let tree = rt.task_worktree(&live, &base)?;
            assert_eq!(tree.as_ref(), path);
            assert_eq!(
                rt.store.get(&root.id)?.data["worktree_retention"]["child_checkpoints"][&live.id]["input"],
                base
            );
            if depth == 3 {
                std::fs::write(path.join("tracked"), "depth three")?;
                let output = rt
                    .save_checkpoint(&path, &base, &["tracked".into()], &crate::id(), Some(&live))?
                    .unwrap();
                let receipt = rt.store.get(&root.id)?.data["worktree_retention"].clone();
                assert_eq!(receipt["child_checkpoints"][&live.id]["output"], output);
                assert_eq!(receipt["head_sha"], output);
            }
            parent = live;
        }
        Ok(())
    }

    #[test]
    fn task_budget_retry_preserves_work_and_repair_counts() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = task_at(
                db,
                "blocked",
                json!({
                    "block":{"reason":"task_budget","resume":"implement"},
                    "steps":2, "checkpoint":"saved", "total_repairs":2, "repairs":1
                }),
            )?;
            let resumed = db.retry(&task)?;
            assert_eq!(resumed.phase, "implement");
            for key in ["checkpoint", "steps", "total_repairs", "repairs"] {
                assert_eq!(resumed.data[key], task.data[key]);
            }
            Ok(())
        })
    }

    #[test]
    fn strategy_changes_are_local_and_acceptance_follows_the_request() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let mut task = task_at(
                db,
                "implement",
                json!({
                    "acceptance_items":[{"id":1,"text":"Keep order"}],
                    "acceptance_delta":{"head":"old","failed":[1]}
                }),
            )?;
            assert!(task.can_replan_strategy());
            task.data["unchanged_replans"] = json!(7);
            assert!(task.can_replan_strategy());
            task.data["unchanged_replans"] = json!(8);
            assert!(!task.can_replan_strategy());
            task.data["unchanged_replans"] = json!(0);
            task.phase = "plan".into();
            assert!(!task.can_replan_strategy());
            task.phase = "implement".into();
            task.data["children"] = json!(["accepted"]);
            assert!(!task.can_replan_strategy());
            assert_eq!(
                task.replan_data(false)["acceptance_items"],
                task.data["acceptance_items"]
            );
            assert!(task.replan_data(false)["acceptance_delta"].is_null());
            let revised = db.revise(
                &task,
                &crate::settings::spec_from_text("Change output.")?,
                None,
            )?;
            assert!(revised.data["acceptance_items"].is_null());
            Ok(())
        })
    }

    #[test]
    fn concurrent_workers_claim_only_disjoint_paths_and_release_them_on_exit() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let (a, b, independent) = store.write(|db| {
            Ok((
                task_at(
                    db,
                    "implement",
                    json!({"allowed":["src/one.rs","src/also.rs"]}),
                )?,
                task_at(db, "review", json!({"allowed":["src/ALSO.rs"]}))?,
                task_at(db, "check", json!({"allowed":["src/other.rs"]}))?,
            ))
        })?;
        // Both workers saw their task before either INSERT. Only one may claim the overlap.
        let barrier = Barrier::new(2);
        let claims = thread::scope(|scope| {
            let handles = [&a, &b].map(|task| {
                scope.spawn(|| {
                    barrier.wait();
                    store.update(&task.id, |db| db.start(task))
                })
            });
            handles.map(|h| h.join().unwrap())
        });
        let (run, waiting) = match claims {
            [Ok(run), Err(e)] if e.is::<StaleTask>() => (run, b),
            [Err(e), Ok(run)] if e.is::<StaleTask>() => (run, a),
            other => panic!("Unexpected concurrent claims: {other:?}"),
        };
        store.write(|db| {
            assert_eq!(db.next()?.unwrap().id, independent.id);
            assert!(!db.step_available(&waiting)?);
            assert!(db.step_available(&independent)?);
            db.start(&independent)?;
            assert!(!db.step_available(&independent)?);
            assert!(db.next()?.is_none());
            assert_eq!(db.get(&waiting.id)?, waiting);
            db.abandon(&run)?;
            assert!(db.step_available(&waiting)?);
            db.start(&waiting)?;
            Ok(())
        })
    }

    #[test]
    fn decision_context_preserves_early_constraints_only_in_the_active_revision() -> Result<()> {
        let temp = tempdir()?;
        let store = Store::open(&temp.path().canonicalize()?.join("state"))?;
        let mut task = store.write(add)?;
        let mut answers = vec![json!({"revision":task.revision - 1,"text":"superseded"})];
        answers.push(json!({"revision":task.revision,"text":"Never change migrations"}));
        answers.extend((1..=9).map(|n| json!({"revision":task.revision,"text":n.to_string()})));
        task.data["decisions"] = json!(answers);
        assert_eq!(task.decision_context()["decisions"], json!(&answers[1..]));
        Ok(())
    }

    #[test]
    fn researcher_role_ids_open_from_internal_analyst_rows() -> Result<()> {
        let temp = tempdir()?;
        let store = Store::open(&temp.path().canonicalize()?.join("state"))?;
        store.write(|db| {
            let task = task_at(db, "plan", json!({"work_version":1}))?;
            db.event(
                "work_step",
                json!({"step":"overall","results":[{"role":"analyst","result":{"summary":"ok"}}]}),
                Some(&task),
                None,
            )?;
            let history = db.events(Some(&task.id), 1, None, Some("work_step"))?;
            let result = &history[0]["data"]["results"][0];
            assert_eq!(result["role"], "researcher");
            assert_eq!(result["result"]["summary"], "ok");
            db.event(
                "pi_session",
                json!({"role_id":"analyst-2","version":1}),
                Some(&task),
                None,
            )?;
            let event = db.pi_session_events(&task.id)?.pop().unwrap();
            assert_eq!(event["data"]["role_id"], "researcher-2");
            Ok(())
        })
    }

    #[test]
    fn session_lookup_rebases_moved_files_and_rejects_symlinks() -> Result<()> {
        let temp = tempdir()?;
        let store = Store::open(&temp.path().canonicalize()?.join("state"))?;
        let directory = store.directory.join("sessions");
        private_directory(&directory)?;
        let name = format!("{}.jsonl", id());
        let reference = json!({"session_file": Path::new("/old/state/sessions").join(&name)});
        let path = directory.join(&name);
        assert!(store.pi_session_path(&reference).is_none());
        std::fs::write(&path, "{}\n")?;
        assert_eq!(store.pi_session_path(&reference), Some(path.clone()));
        std::fs::remove_file(&path)?;
        std::os::unix::fs::symlink(&store.path, &path)?;
        assert!(store.pi_session_path(&reference).is_none());
        Ok(())
    }

    #[test]
    fn concurrent_writer_can_finish_while_new_database_switches_to_wal() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("existing.sqlite3");
        let mut db = Connection::open(&path)?;
        db.execute_batch("CREATE TABLE original(value INTEGER)")?;
        let writer = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        writer.execute("INSERT INTO original VALUES(1)", [])?;
        let (ready, waiting) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        thread::scope(|scope| -> Result<()> {
            scope.spawn(|| -> Result<()> {
                let second = Connection::open(&path)?;
                ready.send(())?;
                finished.send(enable_wal(&second))?;
                Ok(())
            });
            waiting.recv_timeout(Duration::from_secs(5))?;
            let first = result.recv_timeout(Duration::from_millis(100));
            writer.commit()?;
            assert!(matches!(first, Err(mpsc::RecvTimeoutError::Timeout)));
            result.recv_timeout(Duration::from_secs(5))??;
            Ok(())
        })?;
        let connection = Connection::open(path)?;
        let reopened = Db {
            conn: &connection,
            directory: Path::new(""),
        };
        assert_eq!(reopened.scalar::<i64>("SELECT value FROM original", [])?, 1);
        assert_eq!(reopened.scalar::<String>("PRAGMA journal_mode", [])?, "wal");
        Ok(())
    }

    #[test]
    fn simultaneous_open_and_fingerprinted_admission_create_one_proposal() -> Result<()> {
        let temp = tempdir()?;
        let directory = temp.path().canonicalize()?.join("new-state");
        let barrier = Barrier::new(8);
        let results = thread::scope(|scope| {
            let workers: Vec<_> = (0..8).map(|_| scope.spawn(|| -> Result<(Task, bool)> {
                barrier.wait();
                let store = Store::open(&directory)?;
                store.write(|db| db.add(&spec("Return 42."), "scout", None, None, Some("check:base"),
                    json!({"agent_workflow":crate::workflow::builtin(TaskMode::Development)?,"red":{"check":"unit"}, "scout_paths":["src/a", "src/b", "src/c", "src/d", "src/e"]})))
            })).collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Result<Vec<_>>>()
        })?;
        assert_eq!(results.iter().filter(|(_, created)| *created).count(), 1);
        let proposal = &results[0].0;
        assert!(results.iter().all(|(task, _)| task == proposal));
        assert!(
            proposal.pending_decision().unwrap()["question"]
                .as_str()
                .unwrap()
                .contains("src/a、src/b、src/c、src/d 等 5 个文件")
        );
        Store::open(&directory)?.read(|db| {
            assert_eq!(db.get(&proposal.id[..8])?, *proposal);
            assert_eq!(db.pending_decisions()?, vec![proposal.clone()]);
            assert!(db.next()?.is_none());
            let history = db.event_index(&proposal.id, 1, None)?;
            assert_eq!(history[0]["kind"], "decision_requested");
            let older = db.event_index(&proposal.id, 1, history[0]["id"].as_i64())?;
            assert_eq!(older[0]["kind"], "task_created");
            assert_eq!(
                db.events(
                    Some(&proposal.id),
                    10,
                    older[0]["id"].as_i64(),
                    Some("task_created")
                )?[0]["data"]["spec"],
                proposal.spec
            );
            assert_eq!(db.events(None, 10, None, None)?.len(), 2);
            Ok(())
        })
    }

    #[test]
    fn reentrant_file_lock_serializes_clients_and_rejects_late_run() -> Result<()> {
        let (_temp, store) = crate::test_support::store()?;
        let other = Store::open(&store.directory)?;
        let task = store.write(add)?;
        let first = store.lock(&task.id)?;
        let nested = other.lock(&task.id)?;
        drop(first);
        let run = store.update(&task.id, |db| db.start(&task))?;
        let (ready, waiting) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        thread::scope(|scope| -> Result<()> {
            scope.spawn(|| {
                ready.send(()).unwrap();
                finished
                    .send(other.update(&task.id, |db| {
                        db.revise(&task, &spec("New objective."), Some("new"))
                    }))
                    .unwrap();
            });
            waiting.recv()?;
            assert!(matches!(
                result.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            drop(nested);
            assert_eq!(result.recv_timeout(Duration::from_secs(5))??.revision, 2);
            Ok(())
        })?;
        store.update(&task.id, |db| {
            assert!(
                db.transition(
                    &task,
                    "check",
                    "late",
                    Value::Null,
                    Value::Null,
                    Some(&run),
                    0
                )
                .unwrap_err()
                .is::<StaleTask>()
            );
            let revised = db.get(&task.id)?;
            let aborted = db.start(&revised)?;
            db.abandon(&aborted)?;
            assert!(
                db.transition(
                    &revised,
                    "check",
                    "late",
                    Value::Null,
                    Value::Null,
                    Some(&aborted),
                    0
                )
                .unwrap_err()
                .is::<StaleTask>()
            );
            assert_eq!(db.get(&task.id)?, revised);
            assert!(db.events(None, 10, None, Some("late"))?.is_empty());
            Ok(())
        })
    }

    #[test]
    fn shutdown_during_checkpoint_inspection_leaves_one_recoverable_run() -> Result<()> {
        let (_temp, store) = crate::test_support::store()?;
        let task = store.write(|db| {
            let task = task_at(db, "implement", json!({"checkpoint":"prior"}))?;
            db.start(&task)?;
            Ok(task)
        })?;
        let running = std::cell::Cell::new(true);
        store.recover_while(
            || running.get(),
            |_, _| {
                running.set(false);
                Ok(Some("saved".into()))
            },
        )?;
        assert_eq!(store.get(&task.id)?, task);
        assert_eq!(store.read(|db| db.active_runs())?.len(), 1);
        let restarted = Store::open(&store.directory)?;
        restarted.recover(|_, _| Ok(Some("saved".into())))?;
        restarted.recover(|_, _| panic!("duplicate inspection"))?;
        let done = restarted.get(&task.id)?;
        assert_eq!(done.data["checkpoint"], "saved");
        assert_eq!(done.data["steps"], 1);
        Ok(())
    }

    #[test]
    fn recovery_isolates_unreadable_checkpoint_but_stops_on_shared_io_failure() -> Result<()> {
        let (_temp, store) = crate::test_support::store()?;
        let start = || {
            store.write(|db| {
                let task = task_at(db, "implement", json!({"checkpoint":"prior"}))?;
                let run = db.start(&task)?;
                Ok((task, run))
            })
        };
        let (bad, interrupted) = start()?;
        let (good, _) = start()?;
        store.recover(|task, _| {
            if task.id == bad.id {
                return Err(
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "broken ref").into(),
                );
            }
            Ok(Some("saved".into()))
        })?;
        let blocked = store.get(&bad.id)?;
        assert_eq!(blocked.phase, "blocked");
        assert_eq!(blocked.data["pending_checkpoint_run"], interrupted);
        assert!(
            blocked.data["block"]["message"]
                .as_str()
                .unwrap()
                .contains("broken ref")
        );
        assert_eq!(blocked.data["checkpoint"], "prior");
        assert_eq!(store.get(&good.id)?.data["checkpoint"], "saved");
        let (other, _) = start()?;
        assert!(
            store
                .recover(|_, _| Err(std::io::Error::from_raw_os_error(libc::EIO).into()))
                .is_err()
        );
        assert_eq!(store.get(&other.id)?, other);
        assert_eq!(store.read(|db| db.active_runs())?.len(), 1);
        Ok(())
    }

    #[test]
    fn conflicting_checkpoint_stops_the_task_without_spending_repair_budget() -> Result<()> {
        let (_temp, store) = crate::test_support::store()?;
        let (task, run) = store.write(|db| {
            let task = db.test_transition(
                &add(db)?,
                "implement",
                "plan_frozen",
                json!({"checkpoint":"prior","steps":3,"total_repairs":2}),
                Value::Null,
            )?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        store.recover(|_, _| anyhow::bail!("wrong parent"))?;
        let stopped = store.get(&task.id)?;
        assert_eq!(stopped.phase, "blocked");
        assert_eq!(stopped.data["block"]["reason"], "checkpoint_conflict");
        assert_eq!(stopped.data["checkpoint"], "prior");
        assert_eq!(stopped.data["pending_checkpoint_run"], run);
        let resumed = store.write(|db| db.retry(&stopped))?;
        assert_eq!(resumed.data["steps"], 3);
        assert_eq!(resumed.data["total_repairs"], 2);
        assert_eq!(resumed.data["pending_checkpoint_run"], run);
        Ok(())
    }

    #[test]
    fn interrupted_implementation_recovers_only_its_current_checkpoint_once() -> Result<()> {
        let (_temp, store) = crate::test_support::store()?;
        let (good, bad, stale) = store.write(|db| {
            let start = || -> Result<Task> {
                let data = json!({"checkpoint":"prior", "candidate":"outdated", "validation":true, "review":true});
                let task = db.test_transition(&add(db)?, "implement", "plan_frozen", data, Value::Null)?;
                db.start(&task)?;
                Ok(task)
            };
            let (good, bad, stale) = (start()?, start()?, start()?);
            let stale = db.revise(&stale, &spec("Replacement."), None)?;
            Ok((good, bad, stale))
        })?;
        let restarted = Store::open(&store.directory)?;
        restarted.recover(|task, _run| {
            assert_ne!(task.id, stale.id);
            // A Git inspection can take time. Other writers must still be able to commit.
            restarted.set_meta("visited", &json!(task.id))?;
            if task.id == good.id {
                Ok(Some("saved".into()))
            } else {
                anyhow::bail!("different checkpoint parent")
            }
        })?;
        restarted.recover(|_, _| panic!("duplicate recovery"))?;
        restarted.read(|db| {
            let recovered = db.get(&good.id)?;
            assert_eq!(recovered.phase, "implement");
            assert_eq!(recovered.data["checkpoint"], "saved");
            assert_eq!(recovered.data["steps"], 1);
            for key in [
                "candidate",
                "validation",
                "review",
                "pending_checkpoint_run",
            ] {
                assert!(recovered.data[key].is_null());
            }
            assert_eq!(
                db.get(&bad.id)?.data["block"]["reason"],
                "checkpoint_conflict"
            );
            assert_eq!(db.get(&stale.id)?, stale);
            assert!(db.active_runs()?.is_empty());
            assert_eq!(db.events(None, 10, None, Some("run_interrupted"))?.len(), 3);
            assert_eq!(
                db.task_events(&bad, "run_interrupted", 1)?[0]["data"]["checkpoint_error"],
                "different checkpoint parent"
            );
            assert_eq!(
                db.events(None, 10, None, Some("checkpoint_recovered"))?
                    .len(),
                1
            );
            Ok(())
        })
    }

    #[test]
    fn database_and_task_locks_refuse_symlinked_paths() -> Result<()> {
        use std::os::unix::fs::symlink;
        let (temp, store) = crate::test_support::store()?;
        let root = temp.path().canonicalize()?;
        let other = root.join("elsewhere");
        std::fs::create_dir(&other)?;
        symlink(&other, root.join("alias"))?;
        assert!(Store::open(&root.join("alias/new")).is_err());
        assert!(!other.join("new").exists());
        symlink(&store.path, other.join("state.sqlite3"))?;
        assert!(Store::open(&other).is_err());
        symlink(&other, store.directory.join("locks"))?;
        let task_id = id();
        assert!(store.lock(&task_id).is_err());
        assert!(!other.join(&task_id).exists());
        Ok(())
    }

    #[test]
    fn refuses_incomplete_persisted_work_without_reinitializing() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_fixture(&spec("Work state"), json!({}), TaskMode::Brainstorming)?;
            for key in ["work_version", "work_state"] {
                let mut data = task.data.clone();
                data.as_object_mut().unwrap().remove(key);
                db.execute("UPDATE tasks SET data=? WHERE id=?", params![data, task.id])?;
                assert!(db.get(&task.id).is_err());
                assert_eq!(
                    db.scalar::<Value>("SELECT data FROM tasks WHERE id=?", [&task.id])?,
                    data
                );
            }
            Ok(())
        })
    }

    #[test]
    fn pause_before_first_dispatch_survives_reopen_and_resume() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            db.execute(
                "INSERT INTO metadata(key,value) VALUES('scheduler_paused','true')",
                [],
            )?;
            Ok(())
        })?;
        let reopened = Store::open(&store.directory)?;
        assert_eq!(reopened.meta("scheduler_paused")?, true);
        reopened.set_meta("scheduler_paused", &json!(false))?;
        assert_eq!(
            Store::open(&store.directory)?.meta("scheduler_paused")?,
            false
        );
        Ok(())
    }

    #[test]
    fn projects_and_inboxes_reopen_only_with_their_own_schema() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        let tables = |store: &Store| {
            store.read(|db| {
                db.column::<String>(
                    "SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name",
                    [],
                )
            })
        };
        let inbox = Store::open_inbox(&root.join("chat"))?;
        assert_eq!(tables(&inbox)?, ["events", "metadata", "runs", "tasks"]);
        inbox.set_meta("cursor", &json!(42))?;
        assert_eq!(Store::open_inbox(&inbox.directory)?.meta("cursor")?, 42);
        assert!(Store::open(&inbox.directory).is_err());
        assert_eq!(tables(&inbox)?.len(), 4);

        let full = Store::open(&root.join("project"))?;
        let names = tables(&full)?;
        assert_eq!(names.len(), 13);
        full.write(|db| {
            db.execute_batch(
                "INSERT INTO metadata(key,value) VALUES
                ('scheduler_paused','true'), ('workspace_v2_paused','true');
                CREATE TRIGGER guard_pause BEFORE INSERT ON metadata
                WHEN NEW.key='scheduler_paused' BEGIN SELECT RAISE(ABORT,'guarded'); END;",
            )?;
            Ok(())
        })?;
        assert!(Store::open_inbox(&full.directory).is_err());
        let reopened = Store::open(&full.directory)?;
        assert_eq!(tables(&reopened)?, names);
        assert_eq!(reopened.meta("scheduler_paused")?, true);
        reopened.set_meta("scheduler_paused", &json!(false))?;
        assert_eq!(
            Store::open(&full.directory)?.meta("scheduler_paused")?,
            false
        );
        full.write(|db| Ok(db.execute_batch("DROP TABLE work_messages")?))?;
        assert!(Store::open(&full.directory).is_err());
        assert!(Store::open_inbox(&full.directory).is_err());
        // A partial project with just the shared tables is not a valid inbox.
        inbox.write(|db| Ok(db.execute_batch("DROP INDEX chat_messages")?))?;
        assert!(Store::open_inbox(&inbox.directory).is_err());
        let damaged = Store::open_inbox(&root.join("damaged"))?;
        damaged.write(|db| Ok(db.execute_batch("DROP TABLE runs")?))?;
        assert!(Store::open_inbox(&damaged.directory).is_err());
        Ok(())
    }

    #[test]
    fn reopen_rejects_partial_history_without_overwriting_state() -> Result<()> {
        let temp = tempdir()?;
        for (table, column, project) in [
            ("tasks", "data", false),
            ("metadata", "value", true),
            ("work_nodes", "active_session_id", true),
            ("work_messages", "recipient_generation", true),
            ("work_records", "session_id", true),
        ] {
            let path = temp.path().canonicalize()?.join(table);
            let store = Store::open_db(&path, project)?;
            store.set_meta("cursor", &json!(42))?;
            let rename = |from: &str, to: &str| {
                store.write(|db| {
                    db.execute_batch(&format!("ALTER TABLE {table} RENAME COLUMN {from} TO {to}"))?;
                    Ok(())
                })
            };
            rename(column, "missing")?;
            assert!(Store::open_db(&path, project).is_err(), "{table}.{column}");
            rename("missing", column)?;
            assert_eq!(Store::open_db(&path, project)?.meta("cursor")?, 42);
        }
        Ok(())
    }

    #[test]
    fn reopen_requires_the_queries_used_for_token_admission() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        for (name, damage) in [
            (
                "missing_status",
                "ALTER TABLE runs RENAME COLUMN status TO missing",
            ),
            ("missing_index", "DROP INDEX pi_agent_usage"),
            (
                "wrong_index",
                "DROP INDEX pi_agent_usage;
                CREATE INDEX pi_agent_usage ON events(task_id) WHERE kind='unrelated'",
            ),
        ] {
            for project in [false, true] {
                let path = root.join(format!("{name}-{project}"));
                let store = Store::open_db(&path, project)?;
                store.write(|db| Ok(db.execute_batch(damage)?))?;
                let err = Store::open_db(&path, project).unwrap_err();
                assert!(
                    err.to_string().contains("unknown or incomplete schema"),
                    "{err:#}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn internal_event_reads_preserve_revision_and_order_across_interleaved_tasks() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let mut task = add(db)?;
            let other = db.add_description("Other task")?;
            let first = task.revision;
            for n in 1..=3 {
                if n == 3 {
                    task.revision += 1;
                }
                db.event("example", json!({"key":"a", "n":n}), Some(&task), None)?;
                db.event("example", json!({"key":"a", "n":0}), Some(&other), None)?;
                db.event("unrelated", json!({"key":"a"}), Some(&task), None)?;
            }
            assert_eq!(
                db.event_bodies(&task.id, Some(first), "example", -1)?,
                [json!({"key":"a","n":1}), json!({"key":"a","n":2})]
            );
            assert_eq!(
                db.event_bodies(&task.id, None, "example", 2)?,
                [json!({"key":"a","n":2}), json!({"key":"a","n":3})]
            );
            assert_eq!(
                db.latest_keyed_event(&task.id, "example", "a")?,
                Some(json!({"key":"a","n":3}))
            );
            assert_eq!(db.latest_keyed_event(&task.id, "example", "b")?, None);
            Ok(())
        })
    }

    #[test]
    fn run_receipts_belong_to_one_task_revision() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let mut task = add(db)?;
            let other = db.add_description("Another task")?;
            let run = db.start(&task)?;
            assert!(!db.run_recorded(&task, &run)?);
            assert!(db.finish_run(&run, "recorded")?);
            assert!(db.run_recorded(&task, &run)?);
            assert!(!db.run_recorded(&other, &run)?);
            task.revision += 1;
            assert!(!db.run_recorded(&task, &run)?);
            assert!(matches!(
                db.run_status(&task, &run),
                Err(rusqlite::Error::QueryReturnedNoRows)
            ));
            Ok(())
        })
    }

    #[test]
    fn workflow_links_and_action_offers_treat_sent_effects_differently() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let mut task = add(db)?;
            let other = db.add_description("Other origin")?;
            assert!(db.workflow_origin_matches(&task, true)?);
            assert!(db.effect_started("deferred", &task)?);
            assert!(db.workflow_origin_matches(&task, false)?);
            assert!(!db.workflow_origin_matches(&task, true)?);
            assert!(db.workflow_origin_matches(&other, true)?);
            db.effect_confirmed("deferred", &task, &json!({}))?;
            assert!(db.workflow_origin_matches(&task, true)?);
            task.parent_id = Some(other.id);
            assert!(!db.workflow_origin_matches(&task, false)?);
            Ok(())
        })
    }

    #[test]
    fn optional_reads_distinguish_missing_receipts_from_storage_failure() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = add(db)?;
            let missing = db
                .authorization_receipt::<Value>(&task, "apply_authorized")
                .context("Missing grant")
                .unwrap_err();
            assert!(is_database_error(&missing));
            assert!(!optional_read_failed(&missing));
            assert_eq!(db.session_receipt(&task, "run", "plan")?, json!({}));
            let broken = db
                .scalar::<i64>("SELECT missing FROM events", [])
                .context("Missing column")
                .unwrap_err();
            assert!(is_database_error(&broken) && optional_read_failed(&broken));
            Ok(())
        })
    }

    #[test]
    fn rejects_unrecognized_databases_without_changing_schema_or_journal() -> Result<()> {
        for incomplete in [false, true] {
            let temp = tempdir()?;
            let directory = temp.path().canonicalize()?;
            let connection = Connection::open(directory.join("state.sqlite3"))?;
            let db = Db {
                conn: &connection,
                directory: &directory,
            };
            db.execute_batch(
                "CREATE TABLE original(payload TEXT); INSERT INTO original VALUES('kept');",
            )?;
            if incomplete {
                db.execute_batch(
                    "CREATE TABLE tasks(id TEXT); CREATE TABLE work_records(id TEXT);",
                )?;
            }
            let error = Store::open(&directory).unwrap_err();
            assert!(error.to_string().contains("unknown or incomplete schema"));
            assert_eq!(db.scalar::<String>("PRAGMA journal_mode", [])?, "delete");
            assert_eq!(
                db.scalar::<i64>("SELECT count(*) FROM sqlite_master WHERE type='table'", [])?,
                if incomplete { 3 } else { 1 }
            );
            assert_eq!(
                db.scalar::<String>("SELECT payload FROM original", [])?,
                "kept"
            );
        }
        Ok(())
    }

    #[test]
    fn fresh_state_uses_only_canonical_task_modes() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let development = db.add_fixture(
                &spec("Canonical development mode"),
                json!({}),
                TaskMode::Development,
            )?;
            let brainstorming = db.add_topic("Canonical brainstorming mode")?;
            assert_eq!(development.mode, TaskMode::Development);
            assert_eq!(brainstorming.mode, TaskMode::Brainstorming);
            let invalid = db.execute(
                "UPDATE tasks SET mode='big-plan' WHERE id=?1",
                [&development.id],
            );
            assert!(invalid.is_err());
            Ok(())
        })
    }

    #[test]
    fn admission_rollback_and_receipts_survive_replay() -> Result<()> {
        let (_temp, store) = crate::test_support::store()?;
        let task = store.write(add)?;
        let key = format!("{}:issue", task.id);
        store.write(|db| db.effect_started(&key, &task))?;
        let admit = |db: &Db<'_>| -> Result<()> {
            db.set_meta("admission", &json!(91))?;
            let linked = db.attach_issue(&task.id, 7, "v1")?;
            db.effect_confirmed(&key, &linked, &json!({"number":7}))?;
            db.revise(&linked, &spec("Approved correction."), Some("v2"))?;
            Ok(())
        };
        let failed: Result<()> = store.update(&task.id, |db| {
            admit(db)?;
            anyhow::bail!("interrupted")
        });
        assert!(failed.is_err());
        store.read(|db| {
            assert_eq!(db.meta("admission")?, Value::Null);
            assert_eq!(db.get(&task.id)?, task);
            assert_eq!(db.effect(&key)?, (Some("sent".into()), Value::Null));
            assert_eq!(db.events(None, 10, None, None)?.len(), 2);
            Ok(())
        })?;
        store.update(&task.id, admit)?;
        store.update(&task.id, |db| {
            assert_eq!(db.meta("admission")?, 91);
            db.execute(
                r#"UPDATE effects SET receipt='{"number": 7}' WHERE key=?"#,
                [&key],
            )?;
            db.effect_confirmed(&key, &task, &json!({"number":7}))?;
            assert_eq!(
                db.events(None, 10, None, Some("github_confirmed"))?.len(),
                1
            );
            assert!(db.pending_effects()?.is_empty());
            let linked = db.get(&task.id)?;
            assert_eq!((linked.issue, linked.revision), (Some(7), 2));
            assert_eq!(linked.issue_digest.as_deref(), Some("v2"));
            Ok(())
        })
    }

    #[test]
    fn normalize_todo_list_validates_items_limits_and_controls() {
        let valid = json!([
            {"text": "  排查日志  ", "status": "completed", "extra": 123},
            {"text": "定位根因", "status": "in_progress"},
            {"text": "补充测试", "status": "pending"}
        ]);
        assert_eq!(
            normalize_todo_list(&valid),
            Some(json!([
                {"text": "排查日志", "status": "completed"},
                {"text": "定位根因", "status": "in_progress"},
                {"text": "补充测试", "status": "pending"}
            ]))
        );

        let pending = |text: &str| json!({"text":text,"status":"pending"});
        let list = |count| Value::Array(vec![pending(&"中".repeat(500)); count]);
        assert!(normalize_todo_list(&list(50)).is_some());
        assert!(normalize_todo_list(&list(51)).is_none());
        assert!(normalize_todo_list(&list(0)).is_none());
        for text in ["   ", "a\nb", "a\u{0000}b", &"中".repeat(501)] {
            assert!(normalize_todo_list(&json!([pending(text)])).is_none());
        }

        assert!(
            normalize_todo_list(&json!([
                {"text": "one", "status": "in_progress"},
                {"text": "two", "status": "in_progress"}
            ]))
            .is_none()
        );
        assert!(normalize_todo_list(&json!([{"text": "x", "status": "done"}])).is_none());
        assert!(normalize_todo_list(&json!([{"text": "x"}])).is_none());
        assert!(normalize_todo_list(&json!("not-array")).is_none());
    }

    #[test]
    fn todo_list_dedup_is_scoped_to_each_pi_session_launch() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let (task, run, node, other_node) = store.write(|db| {
            let task = task_at(db, "implement", json!({}))?;
            let run = db.start(&task)?;
            let node = "n_todo_restart";
            let other_node = "n_other_role";
            db.event(
                "pi_session",
                json!({"session_id":"reused-session","orch_node_id":node,"workflow_role":"worker"}),
                Some(&task),
                Some(&run),
            )?;
            Ok((task, run, node.to_owned(), other_node.to_owned()))
        })?;
        let snapshot = json!([
            {"text":"Inspect the implementation", "status":"completed"},
            {"text":"Update the store", "status":"in_progress"}
        ]);

        assert!(store.record_todo_list(&task, &run, "implement", &node, None, &snapshot)?);
        assert!(!store.record_todo_list(&task, &run, "implement", &node, None, &snapshot)?);

        // An interleaved role launch and plan update must not make a repeated
        // update in the first node's execution look like a new execution.
        let other_snapshot = json!([
            {"text":"Review the result", "status":"in_progress"}
        ]);
        store.write(|db| {
            db.event(
                "pi_session",
                json!({"session_id":"other-session","orch_node_id":other_node,"workflow_role":"reviewer"}),
                Some(&task),
                Some(&run),
            )?;
            Ok(())
        })?;
        assert!(store.record_todo_list(
            &task,
            &run,
            "implement",
            &other_node,
            None,
            &other_snapshot,
        )?);
        assert!(!store.record_todo_list(&task, &run, "implement", &node, None, &snapshot,)?);

        // A resumed role session can keep its Pi session ID while starting a
        // second execution. The second launch must get its own first snapshot.
        store.write(|db| {
            db.event(
                "pi_session",
                json!({"session_id":"reused-session","orch_node_id":node,"workflow_role":"worker"}),
                Some(&task),
                Some(&run),
            )?;
            Ok(())
        })?;
        assert!(store.record_todo_list(&task, &run, "implement", &node, None, &snapshot)?);
        assert!(!store.record_todo_list(&task, &run, "implement", &node, None, &snapshot)?);

        store.read(|db| {
            let launches = db.events(Some(&task.id), 10, None, Some("pi_session"))?;
            assert_eq!(launches.len(), 3);
            let todos = db.events(Some(&task.id), 10, None, Some("todo_list_updated"))?;
            assert_eq!(todos.len(), 3);
            assert_eq!(
                todos
                    .iter()
                    .filter(|event| event["data"]["role"] == node)
                    .count(),
                2
            );
            assert_eq!(
                todos
                    .iter()
                    .filter(|event| event["data"]["role"] == other_node)
                    .count(),
                1
            );
            assert_eq!(
                todos
                    .iter()
                    .find(|event| event["data"]["role"] == other_node)
                    .unwrap()["data"]["todos"],
                other_snapshot
            );
            assert!(
                todos
                    .iter()
                    .filter(|event| event["data"]["role"] == node)
                    .all(|event| event["data"]["todos"] == snapshot)
            );
            Ok(())
        })
    }

    #[test]
    fn todo_list_survives_transition_and_normalizes_when_run_ends() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let (task, run1) = store.write(|db| {
            let task = task_at(db, "implement", json!({}))?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        let snapshot = json!([
            {"text": "读取代码", "status": "completed"},
            {"text": "修改存储层", "status": "in_progress"}
        ]);
        assert!(store.record_todo_list(&task, &run1, "implement", "coder", None, &snapshot)?);
        // Same run + same snapshot deduplicates without inserting another event.
        assert!(!store.record_todo_list(&task, &run1, "implement", "coder", None, &snapshot)?);

        // Transition with stale task.data (no todo_list) increments generation and finishes run1.
        let moved = store.write(|db| {
            let moved = db.transition(
                &task,
                "check",
                "implement_done",
                task.data.clone(),
                json!({}),
                Some(&run1),
                0,
            )?;
            db.execute(
                "UPDATE runs SET status='done', finished_at=? WHERE id=?",
                params![now(), run1],
            )?;
            Ok(moved)
        })?;
        assert!(moved.data.get("todo_list").is_none());
        assert_eq!(moved.generation, task.generation + 1);

        // Original event remains untouched; read downgrades in_progress -> pending.
        store.read(|db| {
            let expected_pending = json!([
                {"text": "读取代码", "status": "completed"},
                {"text": "修改存储层", "status": "pending"}
            ]);
            assert_eq!(db.latest_todo_list(&moved)?, Some(expected_pending.clone()));
            assert_eq!(
                db.latest_todo_lists(std::slice::from_ref(&moved))?
                    .by_task
                    .get(&moved.id),
                Some(&expected_pending)
            );
            let events = db.events(Some(&moved.id), 10, None, Some("todo_list_updated"))?;
            assert_eq!(events.len(), 1);
            assert_eq!(events[0]["data"]["todos"], snapshot);
            Ok(())
        })?;

        // New run taking over the exact same snapshot with in_progress records a new event
        // and restores in_progress while the new run is active.
        let run2 = store.write(|db| db.start(&moved))?;
        assert!(store.record_todo_list(&moved, &run2, "check", "checker", None, &snapshot)?);
        store.read(|db| {
            assert_eq!(db.latest_todo_list(&moved)?, Some(snapshot.clone()));
            assert_eq!(
                db.latest_todo_lists(std::slice::from_ref(&moved))?
                    .by_task
                    .get(&moved.id),
                Some(&snapshot)
            );
            let events = db.events(Some(&moved.id), 10, None, Some("todo_list_updated"))?;
            assert_eq!(events.len(), 2);
            assert_eq!(events[0]["run_id"], json!(run2));
            Ok(())
        })
    }

    #[test]
    fn corrupt_todo_event_is_not_an_absent_list() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = task_at(db, "implement", json!({}))?;
            // SQLite accepts this number, but it is outside serde_json's range.
            db.execute(
                "INSERT INTO events(task_id,revision,kind,data,created_at)
                 VALUES(?,?,'todo_list_updated','{\"todos\":1e999}',?)",
                params![task.id, task.revision, now()],
            )?;
            assert!(db.latest_todo_lists(std::slice::from_ref(&task)).is_err());
            assert!(db.latest_todo_list(&task).is_err());
            Ok(())
        })
    }

    #[test]
    fn record_todo_list_rejects_stale_generation_and_finished_run() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let (task, run1) = store.write(|db| {
            let task = task_at(db, "implement", json!({}))?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        let todos = json!([{"text": "step 1", "status": "in_progress"}]);

        // Finished run is rejected.
        store.write(|db| db.abandon(&run1))?;
        let err = store
            .record_todo_list(&task, &run1, "implement", "coder", None, &todos)
            .unwrap_err();
        assert!(err.downcast_ref::<StaleTask>().is_some());

        // Old generation task handle is rejected even if a new run is active.
        let (_current, run2) = store.write(|db| {
            let current = db.transition(
                &task,
                "check",
                "step",
                task.data.clone(),
                json!({}),
                None,
                0,
            )?;
            let run2 = db.start(&current)?;
            Ok((current, run2))
        })?;
        let err = store
            .record_todo_list(&task, &run2, "check", "coder", None, &todos)
            .unwrap_err();
        assert!(err.downcast_ref::<StaleTask>().is_some());

        // Also ensure generation and tasks.data are untouched by a valid write.
        let current = store.read(|db| db.get(&task.id))?;
        assert!(store.record_todo_list(&current, &run2, "check", "coder", None, &todos)?);
        let after = store.read(|db| db.get(&task.id))?;
        assert_eq!(after.generation, current.generation);
        assert_eq!(after.data, current.data);
        Ok(())
    }

    #[test]
    fn todo_list_is_isolated_by_revision_and_work_version() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        // Revision isolation for development task.
        let (dev_v1, dev_run1) = store.write(|db| {
            let task = task_at(db, "implement", json!({}))?;
            let run = db.start(&task)?;
            Ok((task, run))
        })?;
        let dev_todos = json!([{"text": "rev1 todo", "status": "in_progress"}]);
        assert!(store.record_todo_list(
            &dev_v1,
            &dev_run1,
            "implement",
            "coder",
            None,
            &dev_todos
        )?);
        let dev_v2 = store.write(|db| {
            db.abandon(&dev_run1)?;
            db.revise(&dev_v1, &spec("Updated objective."), None)
        })?;
        assert_eq!(dev_v2.revision, dev_v1.revision + 1);
        store.read(|db| {
            assert_eq!(db.latest_todo_list(&dev_v2)?, None);
            assert!(
                !db.latest_todo_lists(std::slice::from_ref(&dev_v2))?
                    .by_task
                    .contains_key(&dev_v2.id)
            );
            Ok(())
        })?;

        // Brainstorm version isolation (and missing work_version returns None).
        let (topic_v1, run_v1) = store.write(|db| {
            let topic = db.add_topic("Explore design.")?;
            let run = db.start(&topic)?;
            Ok((topic, run))
        })?;
        let v1 = topic_v1.data["work_version"].as_i64().unwrap();
        let bs_todos = json!([{"text": "v1 research", "status": "in_progress"}]);
        assert!(store.record_todo_list(
            &topic_v1,
            &run_v1,
            "brainstorm_plan",
            "research_lead",
            Some(v1),
            &bs_todos,
        )?);
        let worker0_todos = json!([{"text": "worker 0 step", "status": "completed"}]);
        let worker1_todos = json!([{"text": "worker 1 step", "status": "in_progress"}]);
        assert!(store.record_todo_list(
            &topic_v1,
            &run_v1,
            "research_analyze",
            "analyst-0",
            Some(v1),
            &worker0_todos,
        )?);
        assert!(store.record_todo_list(
            &topic_v1,
            &run_v1,
            "research_analyze",
            "researcher-1",
            Some(v1),
            &worker1_todos,
        )?);
        // Mismatched work_version write is rejected.
        let err = store
            .record_todo_list(
                &topic_v1,
                &run_v1,
                "brainstorm_plan",
                "research_lead",
                Some(v1 + 1),
                &bs_todos,
            )
            .unwrap_err();
        assert!(err.downcast_ref::<StaleTask>().is_some());

        let mut topic_v2 = topic_v1.clone();
        topic_v2.data["work_version"] = json!(v1 + 1);
        let mut topic_no_ver = topic_v1.clone();
        topic_no_ver
            .data
            .as_object_mut()
            .unwrap()
            .remove("work_version");

        store.read(|db| {
            // Task-level todo remains research_lead's list, unaffected by researchers.
            assert_eq!(db.latest_todo_list(&topic_v1)?, Some(bs_todos.clone()));
            assert_eq!(
                db.latest_todo_list_for_role(&topic_v1, "researcher-0")?,
                Some(worker0_todos.clone())
            );
            assert_eq!(
                db.latest_todo_list_for_role(&topic_v1, "researcher-1")?,
                Some(worker1_todos.clone())
            );
            assert_eq!(db.latest_todo_list_for_role(&topic_v1, "verifier")?, None);
            let lists = db.latest_todo_lists(std::slice::from_ref(&topic_v1))?;
            assert_eq!(lists.by_task.get(&topic_v1.id), Some(&bs_todos));
            let by_role = lists.by_role;
            assert_eq!(by_role[&topic_v1.id].get("research_lead"), Some(&bs_todos));
            assert_eq!(
                by_role[&topic_v1.id].get("researcher-0"),
                Some(&worker0_todos)
            );
            assert_eq!(
                by_role[&topic_v1.id].get("researcher-1"),
                Some(&worker1_todos)
            );
            assert_eq!(db.latest_todo_list(&topic_v2)?, None);
            assert_eq!(db.latest_todo_list(&topic_no_ver)?, None);
            assert!(
                !db.latest_todo_lists(std::slice::from_ref(&topic_v2))?
                    .by_task
                    .contains_key(&topic_v2.id)
            );
            assert!(
                !db.latest_todo_lists(std::slice::from_ref(&topic_no_ver))?
                    .by_task
                    .contains_key(&topic_no_ver.id)
            );
            Ok(())
        })?;
        Ok(())
    }
}
