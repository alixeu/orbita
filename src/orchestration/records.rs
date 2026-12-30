//! Immutable typed records backing the brainstorming workflow in SQLite.

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::model::WorkNode;
use crate::now;
use crate::store::{Db, StaleTask, Task};

/// Check the scheduler snapshot inside the same transaction as its callback.
pub(crate) fn ensure_current(db: &Db<'_>, task: &Task, run: &str) -> Result<()> {
    let live = db.get(&task.id)?;
    crate::workflow::task_definition(&live)?;
    ensure!(
        live.data.get("agent_workflow") == task.data.get("agent_workflow")
            && live.data.get("agent_workflow_digest") == task.data.get("agent_workflow_digest")
            && live.phase == task.phase
            && live.research_phase()
            && live.revision == task.revision
            && live.data["work_version"] == task.data["work_version"]
            && live.data["work_state"] == task.data["work_state"]
            && db.run_is_current(task, run)?
            && !db.pending_guidance(&live)?,
        StaleTask(task.id.clone())
    );
    Ok(())
}

pub(crate) const DEFAULT_PAGE_LIMIT: usize = 2_000;
pub(crate) const MAX_PAGE_LIMIT: usize = 8_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub task_id: String,
    pub revision: i64,
    pub version: i64,
    pub epoch: i64,
}

impl Scope {
    pub(crate) fn new(task_id: impl Into<String>, revision: i64, version: i64, epoch: i64) -> Self {
        Self {
            task_id: task_id.into(),
            revision,
            version,
            epoch,
        }
    }
}

crate::store::text_enum!(RecordKind, "Unknown brainstorm record kind: {:?}.", {
    Invocation => "invocation",
    Attempt => "attempt",
    Submission => "submission",
    Candidate => "candidate",
    Review => "review",
    Delivery => "delivery",
});

impl RecordKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Invocation => "inv",
            Self::Attempt => "att",
            Self::Submission => "sub",
            Self::Candidate => "cnd",
            Self::Review => "rev",
            Self::Delivery => "dlv",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub scope: Scope,
    pub kind: RecordKind,
    pub operation_key: String,
    pub input_digest: String,
    pub node_id: Option<String>,
    pub generation: Option<i64>,
    pub parent_id: Option<String>,
    pub candidate_id: Option<String>,
    pub session_id: Option<String>,
    pub body: Value,
    pub created_at: i64,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageSlice {
    pub text: String,
    pub total: usize,
    pub offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub digest: String,
    pub complete: bool,
    /// Later corrections or retractions. Empty when the original text is current.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amendments: Vec<Value>,
    /// True when amendments are attached and the page text is still the original.
    #[serde(default, skip_serializing_if = "is_false")]
    pub original_retained: bool,
}

/// Normalize JSON object keys recursively so hashing is independent of map insertion order.
pub(crate) fn canonicalize(value: &Value) -> Value {
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    sorted
}

pub fn canonical_digest(value: &Value) -> String {
    let encoded = serde_json::to_vec(&canonicalize(value)).expect("serializing canonical JSON");
    format!("{:x}", Sha256::digest(encoded))
}

pub fn mint_id(prefix: &str, parts: &Value) -> String {
    let digest = canonical_digest(parts);
    format!("{prefix}_{}", &digest[..24])
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<Record> {
    Ok(Record {
        id: row.get("id")?,
        scope: Scope {
            task_id: row.get("task_id")?,
            revision: row.get("revision")?,
            version: row.get("version")?,
            epoch: row.get("epoch")?,
        },
        kind: row.get("kind")?,
        operation_key: row.get("operation_key")?,
        input_digest: row.get("input_digest")?,
        node_id: row.get("node_id")?,
        generation: row.get("generation")?,
        parent_id: row.get("parent_id")?,
        candidate_id: row.get("candidate_id")?,
        session_id: row.get("session_id")?,
        body: row.get("body_json")?,
        created_at: row.get("created_at")?,
    })
}

fn verify_same_scope_ref(
    db: &Db<'_>,
    scope: &Scope,
    ref_id: Option<&str>,
    label: &str,
) -> Result<()> {
    let Some(id) = ref_id else {
        return Ok(());
    };
    let existing = get(db, id)?
        .with_context(|| format!("Referenced {label} record {id:?} does not exist."))?;
    ensure!(
        existing.scope == *scope,
        "Cross-scope {label} reference {id:?} is forbidden."
    );
    Ok(())
}

/// Insert an immutable record idempotently.
///
/// Returns `(record, true)` when newly inserted, or `(existing, false)` when an identical
/// `(scope, kind, operation_key)` already exists with the same `input_digest` and canonical body.
/// Errors with a conflict if the key exists with different input or payload.
#[allow(clippy::too_many_arguments)]
pub fn insert_idempotent(
    db: &Db<'_>,
    scope: &Scope,
    kind: RecordKind,
    operation_key: &str,
    input_digest: &str,
    node_id: Option<&str>,
    generation: Option<i64>,
    parent_id: Option<&str>,
    candidate_id: Option<&str>,
    session_id: Option<&str>,
    body: &Value,
) -> Result<(Record, bool)> {
    ensure!(
        !operation_key.trim().is_empty(),
        "Record operation_key cannot be empty."
    );
    ensure!(
        !input_digest.trim().is_empty(),
        "Record input_digest cannot be empty."
    );
    if matches!(
        kind,
        RecordKind::Submission | RecordKind::Attempt | RecordKind::Invocation
    ) && let Some(node_id) = node_id
    {
        let task = db.get(&scope.task_id)?;
        let node = crate::orchestration::dag::get_node(db, node_id)?;
        ensure!(
            task.research_phase()
                && task.revision == scope.revision
                && super::workflow::version(&task)? == scope.version
                && super::workflow::State::load(&task.data)?.epoch == scope.epoch
                && !db.pending_guidance(&task)?
                && node.root_task_id == scope.task_id
                && node.task_revision == scope.revision
                && node.plan_version == scope.version
                && Some(node.generation as i64) == generation
                && node.work_state != crate::orchestration::model::WorkState::Cancelled,
            StaleTask(task.id)
        );
    }
    if let Some(existing) = by_operation(db, scope, kind, operation_key)? {
        ensure!(
            existing.input_digest == input_digest
                && canonical_digest(&existing.body) == canonical_digest(body)
                && existing.node_id.as_deref() == node_id
                && existing.generation == generation
                && existing.parent_id.as_deref() == parent_id
                && existing.candidate_id.as_deref() == candidate_id,
            "Idempotency conflict for {} record key {operation_key:?}: stored payload differs.",
            kind.as_str()
        );
        return Ok((existing, false));
    }

    verify_same_scope_ref(db, scope, parent_id, "parent")?;
    verify_same_scope_ref(db, scope, candidate_id, "candidate")?;

    let id = mint_id(
        kind.prefix(),
        &json!([
            scope.task_id,
            scope.revision,
            scope.version,
            scope.epoch,
            kind.as_str(),
            operation_key
        ]),
    );
    let record = db.query_row(
        "INSERT INTO work_records (
            id, task_id, revision, version, epoch, kind, operation_key, input_digest,
            node_id, generation, parent_id, candidate_id, session_id, body_json, created_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15) RETURNING *",
        params![
            id,
            scope.task_id,
            scope.revision,
            scope.version,
            scope.epoch,
            kind.as_str(),
            operation_key,
            input_digest,
            node_id,
            generation,
            parent_id,
            candidate_id,
            session_id,
            serde_json::to_string(&canonicalize(body))?,
            now(),
        ],
        from_row,
    )?;
    Ok((record, true))
}

pub(super) fn by_operation(
    db: &Db<'_>,
    scope: &Scope,
    kind: RecordKind,
    key: &str,
) -> Result<Option<Record>> {
    db.query_row(
        "SELECT * FROM work_records
         WHERE task_id=?1 AND revision=?2 AND version=?3 AND epoch=?4 AND kind=?5 AND operation_key=?6",
        params![scope.task_id, scope.revision, scope.version, scope.epoch, kind.as_str(), key],
        from_row,
    ).optional().map_err(Into::into)
}

pub fn get(db: &Db<'_>, id: &str) -> Result<Option<Record>> {
    Ok(db
        .query_row("SELECT * FROM work_records WHERE id=?1", [id], from_row)
        .optional()?)
}

pub fn get_in_scope(db: &Db<'_>, scope: &Scope, id: &str) -> Result<Option<Record>> {
    Ok(db
        .query_row(
            "SELECT * FROM work_records
             WHERE id=?1 AND task_id=?2 AND revision=?3 AND version=?4 AND epoch=?5",
            params![
                id,
                scope.task_id,
                scope.revision,
                scope.version,
                scope.epoch
            ],
            from_row,
        )
        .optional()?)
}

/// Match the immutable invocation and its live assignment in the same read.
pub(super) fn active_invocation(
    db: &Db<'_>,
    scope: &Scope,
    node_id: &str,
    run: &str,
    invocation_id: &str,
) -> Result<(WorkNode, Value)> {
    db.query_row(
        "SELECT n.*, r.body_json FROM work_records r
         JOIN work_nodes n ON n.node_id=r.node_id AND n.generation=r.generation AND n.generation>=0
            AND n.root_task_id=r.task_id AND n.task_revision=r.revision AND n.plan_version=r.version
         WHERE r.task_id=?1 AND r.revision=?2 AND r.version=?3 AND r.epoch=?4
           AND r.kind='invocation' AND r.id=?5 AND r.node_id=?6 AND json_extract(r.body_json,'$.run')=?7
           AND n.active_invocation_id=r.id AND n.active_run_id=?7 AND n.work_state!='cancelled'",
        params![scope.task_id, scope.revision, scope.version, scope.epoch, invocation_id, node_id, run],
        |row| Ok((WorkNode::from_row(row)?, row.get("body_json")?)),
    )
    .optional()?
    .context("Request does not match the active research invocation.")
}

pub fn list(db: &Db<'_>, scope: &Scope, kind: RecordKind) -> Result<Vec<Record>> {
    db.rows(
        "SELECT * FROM work_records
         WHERE task_id=?1 AND revision=?2 AND version=?3 AND epoch=?4 AND kind=?5
         ORDER BY created_at ASC, rowid ASC",
        params![
            scope.task_id,
            scope.revision,
            scope.version,
            scope.epoch,
            kind.as_str(),
        ],
        from_row,
    )
}

pub(crate) fn repeats_candidate(db: &Db<'_>, candidate: &Record) -> Result<bool> {
    let scope = &candidate.scope;
    Ok(db.scalar(
        "SELECT EXISTS(SELECT 1 FROM work_records
         WHERE task_id=?1 AND revision=?2 AND version=?3 AND epoch=?4
           AND kind='candidate' AND input_digest=?5 AND id<>?6)",
        params![
            scope.task_id,
            scope.revision,
            scope.version,
            scope.epoch,
            candidate.input_digest,
            candidate.id
        ],
    )?)
}

pub(crate) fn list_version(
    db: &Db<'_>,
    task_id: &str,
    revision: i64,
    version: i64,
    kind: RecordKind,
) -> Result<Vec<Record>> {
    db.rows(
        "SELECT * FROM work_records
         WHERE task_id=?1 AND revision=?2 AND version=?3 AND kind=?4
         ORDER BY created_at ASC, rowid ASC",
        params![task_id, revision, version, kind.as_str()],
        from_row,
    )
}

pub(crate) fn list_for_node(
    db: &Db<'_>,
    scope: &Scope,
    node_id: &str,
    generation: i64,
    kind: RecordKind,
) -> Result<Vec<Record>> {
    db.rows(
        "SELECT * FROM work_records
         WHERE task_id=?1 AND revision=?2 AND version=?3 AND epoch=?4
           AND node_id=?5 AND generation=?6 AND kind=?7
         ORDER BY created_at ASC, rowid ASC",
        params![
            scope.task_id,
            scope.revision,
            scope.version,
            scope.epoch,
            node_id,
            generation,
            kind.as_str(),
        ],
        from_row,
    )
}

/// Paginate a string by zero-based Unicode scalar offset (never splits UTF-8 or combining chars
/// beyond scalar boundaries; exactly-at-end returns an empty final page).
pub(crate) fn slice_scalars(text: &str, offset: usize, limit: usize) -> Result<PageSlice> {
    ensure!(
        limit > 0 && limit <= MAX_PAGE_LIMIT,
        "Page limit must be between 1 and {MAX_PAGE_LIMIT}."
    );
    let scalars: Vec<char> = text.chars().collect();
    let total = scalars.len();
    ensure!(
        offset <= total,
        "Page offset {offset} is out of range for total length {total}."
    );
    let end = offset.saturating_add(limit).min(total);
    let slice: String = scalars[offset..end].iter().collect();
    let next_offset = (end < total).then_some(end);
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    Ok(PageSlice {
        text: slice,
        total,
        offset,
        next_offset,
        digest,
        complete: next_offset.is_none(),
        amendments: Vec::new(),
        original_retained: false,
    })
}

/// Digest of committed submission ids. Do not fold amendments or messages into
/// this value: stored reviews compare it exactly.
pub fn submission_ids_digest(db: &Db<'_>, scope: &Scope) -> Result<String> {
    let ids: Vec<String> = db.column(
        "SELECT id FROM work_records
         WHERE task_id=?1 AND revision=?2 AND version=?3 AND epoch=?4
           AND kind='submission' ORDER BY id",
        params![scope.task_id, scope.revision, scope.version, scope.epoch],
    )?;
    Ok(canonical_digest(&json!(ids)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use tempfile::tempdir;

    fn open_task() -> Result<(tempfile::TempDir, Store, Scope)> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        let store = Store::open(&root)?;
        let task = store.write(|db| db.add_topic("Rebuild test"))?;
        let scope = Scope::new(task.id, task.revision, 1, 1);
        Ok((dir, store, scope))
    }

    #[test]
    fn idempotent_insert_returns_receipt_and_rejects_conflicting_payload() -> Result<()> {
        let (_dir, store, scope) = open_task()?;
        store.write(|db| {
            let task = db.get(&scope.task_id)?;
            let analysts = [json!({"assignment_generation":0,"title":"Reviewer"})];
            crate::orchestration::dag::sync_research_plan(db, &task, None, &analysts, &[], false)?;
            let node =
                crate::orchestration::dag::find_research_node(db, &task, "analyst-0")?.unwrap();
            let insert = |body: Value| {
                insert_idempotent(
                    db,
                    &scope,
                    RecordKind::Submission,
                    "k1",
                    "dig1",
                    Some(&node.node_id),
                    Some(0),
                    None,
                    None,
                    Some("s1"),
                    &body,
                )
            };
            let (first, created) = insert(json!({"b": 2, "a": 1}))?;
            assert!(created);
            let (dup, created_dup) = insert(json!({"a": 1, "b": 2}))?;
            assert!(!created_dup);
            assert_eq!(first.id, dup.id);
            let err = insert(json!({"a": 9})).unwrap_err();
            assert!(err.to_string().contains("conflict"));
            Ok(())
        })
    }

    #[test]
    fn record_references_cannot_cross_epochs() -> Result<()> {
        let (_dir, store, scope) = open_task()?;
        let next = Scope::new(&scope.task_id, scope.revision, scope.version, 2);
        store.write(|db| {
            let (prior, _) = insert_idempotent(
                db,
                &scope,
                RecordKind::Candidate,
                "draft",
                "c1",
                None,
                None,
                None,
                None,
                None,
                &json!({}),
            )?;
            for label in ["candidate", "parent"] {
                assert!(verify_same_scope_ref(db, &next, Some(&prior.id), label).is_err());
            }
            Ok(())
        })
    }
}
