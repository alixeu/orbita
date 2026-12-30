//! Durable queue and asset ledger for the GitHub Editor worker.

use std::fmt;
use std::str::FromStr;

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::Db;
use crate::{id, now};

pub const ACTIVE_JOB_STATUSES: &[EditorJobStatus] = &[
    EditorJobStatus::Collecting,
    EditorJobStatus::Editing,
    EditorJobStatus::Delegating,
    EditorJobStatus::Visualizing,
    EditorJobStatus::Publishing,
    EditorJobStatus::Verifying,
];

pub const MAX_EDITOR_DELEGATION_DEPTH: i64 = 1;
pub const MAX_EDITOR_SUBTASKS: usize = 8;

macro_rules! editor_enum {
    ($name:ident, $error:literal, { $($variant:ident => $text:literal),+ $(,)? }) => {
        crate::store::text_enum!($name, $error, { $($variant => $text),+ });

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant),+];
        }

        impl FromStr for $name {
            type Err = anyhow::Error;

            fn from_str(s: &str) -> Result<Self> {
                Self::parse(s)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

editor_enum!(EditorJobStatus, "Unknown GitHub editor job status: {}", {
    Pending => "pending",
    Collecting => "collecting",
    Editing => "editing",
    Delegating => "delegating",
    Visualizing => "visualizing",
    Publishing => "publishing",
    Verifying => "verifying",
    Published => "published",
    Notified => "notified",
    RetryWait => "retry_wait",
    Failed => "failed",
    Superseded => "superseded",
});

editor_enum!(EditorTarget, "Unknown GitHub editor target type: {}", {
    Discussion => "discussion",
    Issue => "issue",
    Asset => "asset",
    Subtask => "subtask",
});

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorJob {
    pub id: String,
    pub task_id: String,
    pub parent_id: Option<String>,
    pub depth: i64,
    pub event_type: String,
    pub target_type: EditorTarget,
    pub source_version: i64,
    pub source_digest: Option<String>,
    pub generation: i64,
    pub status: EditorJobStatus,
    pub priority: i64,
    pub session_id: Option<String>,
    pub brief: Option<String>,
    pub role: String,

    pub result_json: Option<String>,
    pub remote_url: Option<String>,
    pub attempts: i64,
    pub next_retry_at: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl EditorJob {
    pub(crate) fn diagnostic(&self) -> Result<Value> {
        Ok(diagnostic_root(self.result_json.as_deref())?[EDITOR_DIAGNOSTIC].take())
    }
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            task_id: row.get("task_id")?,
            parent_id: row.get("parent_id")?,
            depth: row.get("depth")?,
            event_type: row.get("event_type")?,
            target_type: row.get("target_type")?,
            source_version: row.get("source_version")?,
            source_digest: row.get("source_digest")?,
            generation: row.get("generation")?,
            status: row.get("status")?,
            priority: row.get("priority")?,
            session_id: row.get("session_id")?,
            brief: row.get("brief")?,
            role: row.get("role")?,

            result_json: row.get("result_json")?,
            remote_url: row.get("remote_url")?,
            attempts: row.get("attempts")?,
            next_retry_at: row.get("next_retry_at")?,
            last_error: row.get("last_error")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewEditorJob {
    pub task_id: String,
    pub parent_id: Option<String>,
    pub depth: i64,
    pub event_type: String,
    pub target_type: EditorTarget,
    pub source_version: i64,
    pub source_digest: Option<String>,
    pub generation: i64,
    pub priority: i64,
    pub brief: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorAsset {
    pub id: String,
    pub task_id: String,
    pub version: i64,
    pub asset_id: String,
    pub digest: String,
    pub remote_url: Option<String>,
    pub release_id: Option<i64>,
    pub asset_name: Option<String>,
    pub status: String,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl EditorAsset {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            task_id: row.get("task_id")?,
            version: row.get("version")?,
            asset_id: row.get("asset_id")?,
            digest: row.get("digest")?,
            remote_url: row.get("remote_url")?,
            release_id: row.get("release_id")?,
            asset_name: row.get("asset_name")?,
            status: row.get("status")?,
            last_error: row.get("last_error")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }
}

fn valid_asset_status(status: &str) -> bool {
    matches!(status, "rendered" | "uploaded" | "failed")
}

const EDITOR_DIAGNOSTIC: &str = "editor_diagnostic";

#[derive(Clone, Copy, Debug)]
pub struct EditorAttemptNote<'a> {
    pub n: i64,
    pub role: &'a str,
    pub termination: &'a str,
    pub validation: &'a str,
    pub tool_sequence: &'a [String],
    pub remote_action: &'a str,
    pub observed: Option<&'a str>,
}

fn allowed_code<'a>(value: &'a str, allowed: &[&str], fallback: &'a str) -> &'a str {
    if allowed.contains(&value) {
        value
    } else {
        fallback
    }
}

fn diagnostic_root(existing: Option<&str>) -> Result<Value> {
    let mut root: Value = existing
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    ensure!(root.is_object(), "Invalid editor result.");
    if root.get(EDITOR_DIAGNOSTIC).is_none() {
        root[EDITOR_DIAGNOSTIC] = json!({"schema": 1, "attempts": []});
    }
    let diagnostic = &root[EDITOR_DIAGNOSTIC];
    ensure!(
        diagnostic["schema"] == 1
            && diagnostic["attempts"]
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_object))
            && (diagnostic["supersession"].is_null() || diagnostic["supersession"].is_object()),
        "Invalid editor diagnostic."
    );
    Ok(root)
}

fn tool_names(tools: &[String]) -> Vec<String> {
    tools
        .iter()
        .map(|name| {
            let redacted = crate::redact(name);
            if redacted.len() <= 64
                && redacted
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                redacted
            } else {
                "invalid_tool".to_owned()
            }
        })
        .collect()
}

fn append_attempt(existing: Option<&str>, note: &EditorAttemptNote<'_>) -> Result<String> {
    let mut root = diagnostic_root(existing)?;
    let progress = root[EDITOR_DIAGNOSTIC]["in_progress"].take();
    let recorded = if note.tool_sequence.is_empty() && progress["n"] == note.n {
        crate::array_items(&progress["tool_sequence"])
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    } else {
        tool_names(note.tool_sequence)
    };
    let attempts = root[EDITOR_DIAGNOSTIC]["attempts"]
        .as_array_mut()
        .expect("attempts array");
    if attempts
        .iter()
        .any(|attempt| attempt["n"].as_i64() == Some(note.n))
    {
        return Ok(root.to_string());
    }
    attempts.push(json!({
        "n": note.n,
        "role": crate::redact(note.role),
        "termination": allowed_code(
            note.termination,
            &[
                "missing_submit_publication",
                "submitted",
                "validation_failed",
                "remote_uncertain",
                "reconciled",
                "worker_missing_result",
                "unknown",
            ],
            "unknown",
        ),
        "cause": "unknown",
        "validation": allowed_code(
            note.validation,
            &["not_run", "not_recorded", "passed", "failed"],
            "not_recorded",
        ),
        "tool_sequence": recorded,
        "remote_action": allowed_code(
            note.remote_action,
            &["none", "uncertain", "confirmed", "not_recorded"],
            "not_recorded",
        ),
        "observed": note.observed.and_then(|observed| {
            matches!(
                observed,
                "missing_submit_publication"
                    | "process_restart"
                    | "validation_error"
                    | "read_back"
                    | "remote_lookup_incomplete"
                    | "remote_rejected"
                    | "submitted"
                    | "worker_missing_result"
            )
            .then_some(observed)
        }),
    }));
    Ok(root.to_string())
}

fn note_supersession(existing: Option<&str>, version: i64, digest: Option<&str>) -> Result<String> {
    let mut root = diagnostic_root(existing)?;
    root[EDITOR_DIAGNOSTIC]["supersession"] = json!({
        "state": "superseded",
        "by_version": version,
        "by_digest": digest.map(crate::redact),
        "successor_job_id": Value::Null,
        "cause": "unknown",
    });
    Ok(root.to_string())
}

fn note_successor(existing: Option<&str>, successor_id: &str) -> Result<String> {
    let mut root = diagnostic_root(existing)?;
    if !root[EDITOR_DIAGNOSTIC]["supersession"].is_object() {
        root[EDITOR_DIAGNOSTIC]["supersession"] = json!({
            "state": "superseded",
            "cause": "unknown",
        });
    }
    root[EDITOR_DIAGNOSTIC]["supersession"]["successor_job_id"] = json!(successor_id);
    root[EDITOR_DIAGNOSTIC]["supersession"]["cause"] = json!("unknown");
    Ok(root.to_string())
}

// A workflow may name a role after the publisher. Only a current assignment or
// a recorded hook launch can prove that identity. Editor jobs have no work node.
const EDITOR_SCOPE: &str = "
    WITH family(id,revision) AS (SELECT key,value FROM json_each(?1)),
    editor_role_nodes AS (
        SELECT n.* FROM family f
        JOIN tasks t ON t.id=f.id AND t.revision=f.revision
        JOIN work_nodes n ON n.root_task_id=f.id AND n.task_revision=f.revision
        WHERE n.work_state<>'cancelled'
          AND n.plan_version=CASE WHEN t.mode='development' AND json_type(t.data,'$.research_frame') IS NOT 'object'
              THEN t.revision ELSE json_extract(t.data,'$.work_version') END
          AND json_type(t.data,'$.agent_workflow.definition.roles.github_editor')='object'
          AND CASE
            WHEN n.parent_id IS NULL THEN
              CASE WHEN json_type(t.data,'$.workflow_role') IS NULL
                THEN json_extract(t.data,'$.agent_workflow.definition.entry')
                ELSE json_extract(t.data,'$.workflow_role') END='github_editor'
            WHEN n.node_key GLOB 'hook-*' THEN n.node_key='hook-' || n.active_session_id AND EXISTS (
                SELECT 1 FROM events s WHERE s.task_id=f.id AND s.revision=f.revision AND s.kind='pi_session'
                  AND json_extract(s.data,'$.phase')='hook_agent'
                  AND json_extract(s.data,'$.session_id')=n.active_session_id
                  AND json_extract(s.data,'$.orch_node_id')=n.node_id
                  AND json_extract(s.data,'$.assignment_generation')=n.generation
                  AND json_extract(s.data,'$.workflow_role')='github_editor')
            WHEN n.depth=1 AND n.node_key GLOB 'analyst-*' THEN EXISTS (
                SELECT 1 FROM json_each(t.data,'$.research_frame.analysts') a
                WHERE n.node_key='analyst-' || a.key AND n.generation=json_extract(a.value,'$.assignment_generation')
                  AND json_extract(a.value,'$.workflow_role')='github_editor')
            ELSE json_extract(n.context_spec_json,'$.assignment.workflow_role')='github_editor'
              AND json_extract(n.context_spec_json,'$.assignment.assignment_generation')=n.generation
              AND json_extract(n.context_spec_json,'$.epoch')=json_extract(t.data,'$.work_state.epoch')
          END
    )";

// Keep the cursor and the material page on exactly the same event stream.
// The task_events index also covers the scan past unrelated Pi traces.
const EDITOR_EVENTS: &str = "
    SELECT e.id, e.kind, e.task_id, e.data FROM family f
    JOIN events e ON e.task_id=f.id AND e.revision=f.revision
    JOIN tasks t ON t.id=f.id AND t.revision=f.revision
    WHERE e.id > ?2 AND (
        e.kind IN ('todo_list_updated','plan_frozen','research_plan_synced',
          'research_contribution','research_dialogue','research_supplement_recorded',
          'research_report_amendment','web_research_result','orch_adjudication',
          'review','brainstorm_review','pr_review_recorded','decision_requested','decision_answered',
          'research_draft_frozen','workflow_result_returned','dev_finding','workflow_hook_agent_settled')
        OR (e.kind='orch_message_sent' AND json_extract(e.data,'$.kind') IN ('challenge','finding','reply'))
    )
    AND (e.kind <> 'dev_finding' OR json_type(e.data,'$.sender') IS NULL
        OR json_extract(e.data,'$.sender')=e.task_id OR EXISTS (
            SELECT 1 FROM work_nodes n WHERE n.node_id=json_extract(e.data,'$.sender')
            AND n.root_task_id=e.task_id AND n.task_revision=e.revision AND n.work_state<>'cancelled'
            AND n.generation=json_extract(e.data,'$.sender_generation')
            AND n.plan_version=CASE WHEN json_type(t.data,'$.research_frame')='object'
                THEN json_extract(t.data,'$.work_version') ELSE t.revision END
        ))
    AND (e.kind <> 'dev_finding' OR json_type(e.data,'$.recipient') IS NULL OR EXISTS (
        SELECT 1 FROM family recipient WHERE recipient.id=json_extract(e.data,'$.recipient')
        AND recipient.revision=json_extract(e.data,'$.recipient_revision')
    ))
    AND (e.kind NOT IN ('workflow_result_returned','orch_message_sent','research_contribution','research_dialogue')
        OR json_extract(e.data,'$.version') IS NULL OR json_extract(e.data,'$.version')=
        CASE WHEN t.mode='development' AND json_type(t.data,'$.research_frame') IS NOT 'object'
             THEN t.revision ELSE json_extract(t.data,'$.work_version') END)
    AND (e.kind <> 'workflow_result_returned' OR EXISTS (
        SELECT 1 FROM work_nodes n WHERE n.node_id=json_extract(e.data,'$.node_id')
        AND n.root_task_id=e.task_id AND n.task_revision=e.revision
        AND n.plan_version=json_extract(e.data,'$.version')
        AND n.generation=json_extract(e.data,'$.generation') AND n.work_state<>'cancelled'
        AND (json_extract(e.data,'$.task_id') IS NULL
             OR json_extract(e.data,'$.task_id') IN (SELECT id FROM family))
    ))
    AND (e.kind <> 'orch_message_sent' OR EXISTS (
        SELECT 1 FROM work_nodes s JOIN work_nodes r ON r.root_task_id=s.root_task_id
            AND r.task_revision=s.task_revision AND r.plan_version=s.plan_version
        WHERE s.node_id=json_extract(e.data,'$.sender_id') AND s.generation=json_extract(e.data,'$.sender_generation')
        AND r.node_id=json_extract(e.data,'$.recipient_id') AND r.generation=json_extract(e.data,'$.recipient_generation')
        AND s.root_task_id=e.task_id AND s.task_revision=e.revision AND s.plan_version=json_extract(e.data,'$.version')
        AND s.work_state<>'cancelled' AND r.work_state<>'cancelled'
    ))
    AND 'github_editor' NOT IN (
        coalesce(json_extract(e.data,'$.loop_role'),''), coalesce(json_extract(e.data,'$.sender'),''),
        coalesce(json_extract(e.data,'$.sender_id'),''), coalesce(json_extract(e.data,'$.actor'),''),
        coalesce(json_extract(e.data,'$.source.workflow_role'),'')
    )
    AND ('github_editor' NOT IN (
        coalesce(json_extract(e.data,'$.role'),''), coalesce(json_extract(e.data,'$.role_id'),''),
        coalesce(json_extract(e.data,'$.workflow_role'),'')
    ) OR EXISTS (
        SELECT 1 FROM editor_role_nodes n WHERE n.root_task_id=e.task_id AND n.task_revision=e.revision
          AND n.node_id=json_extract(e.data,'$.thread_id') AND (
            (e.kind IN ('decision_requested','decision_answered')
             AND json_extract(e.data,'$.kind')='workflow' AND json_extract(e.data,'$.workflow_role')='github_editor'
             AND json_type(e.data,'$.role') IS NULL AND json_extract(e.data,'$.node_id')=n.node_id
             AND json_extract(e.data,'$.assignment_generation')=n.generation
             AND json_extract(e.data,'$.task_id')=e.task_id AND json_extract(e.data,'$.revision')=e.revision
             AND json_extract(e.data,'$.work_version') IS json_extract(t.data,'$.work_version')
             AND json_extract(e.data,'$.run_id')=e.run_id AND EXISTS (
                 SELECT 1 FROM runs r WHERE r.id=e.run_id AND r.task_id=e.task_id AND r.revision=e.revision
                   AND r.generation=json_extract(e.data,'$.generation')))
            OR (e.kind='workflow_hook_agent_settled' AND json_extract(e.data,'$.role')='github_editor'
             AND json_type(e.data,'$.role_id') IS NULL AND json_type(e.data,'$.workflow_role') IS NULL
             AND json_extract(e.data,'$.state')='settled' AND n.work_state='completed'
             AND n.node_key='hook-' || json_extract(e.data,'$.session_id')
             AND json_extract(e.data,'$.result')=json(n.result_json))
          )
    ))";

impl Db<'_> {
    pub(crate) fn editor_role_threads(&self, task: &super::Task) -> Result<Vec<String>> {
        self.column(
            &format!("{EDITOR_SCOPE} SELECT node_id FROM editor_role_nodes"),
            [self.editor_event_family(task)?],
        )
    }

    // development_tree validates the ordered children, parent revisions and
    // positions. Its preorder lets us prune a cancelled branch, even if a
    // completed grandchild was retained for audit. Historical parent_id links
    // alone never grant access to a task's material.
    pub(crate) fn editor_event_family(&self, task: &super::Task) -> Result<Value> {
        let root = self.get(&task.id)?;
        ensure!(
            root.revision == task.revision
                && root.data.get("agent_workflow") == task.data.get("agent_workflow"),
            super::StaleTask(task.id.clone())
        );
        let mut members = Map::new();
        members.insert(root.id.clone(), json!(root.revision));
        if root.mode.is_development()
            && root.phase != "cancelled"
            && root.data.get("children").is_some()
        {
            for row in self.development_tree(&root)?.into_iter().skip(1) {
                let node = &row["node"];
                if node["phase"] != "cancelled"
                    && members.contains_key(crate::string(node, "parent_id")?)
                {
                    members.insert(
                        crate::string(node, "node_id")?.to_owned(),
                        node["task_revision"].clone(),
                    );
                }
            }
        }
        Ok(Value::Object(members))
    }

    pub(crate) fn editor_event_position(
        &self,
        family: &Value,
        through: i64,
    ) -> Result<(i64, String)> {
        Ok(self.query_row(
            &format!(
                "SELECT coalesce(max(id),0),json_group_array(id ORDER BY id)
                FROM ({EDITOR_SCOPE} {EDITOR_EVENTS}) WHERE id<=?3"
            ),
            params![family, 0, through],
            |row| row.try_into(),
        )?)
    }

    pub(crate) fn editor_events_since(&self, task: &super::Task, after: i64) -> Result<Vec<Value>> {
        self.column(
            &format!(
                "SELECT json_object('id',id,'task_id',task_id,'kind',kind,'data',json(data))
            FROM ({EDITOR_SCOPE} {EDITOR_EVENTS}) ORDER BY id"
            ),
            params![self.editor_event_family(task)?, after],
        )
    }

    // Mailbox IDs and event IDs are separate sequences. A development finding
    // uses the event ID directly, while a mailbox message carries both.
    pub(crate) fn editor_message_events(
        &self,
        task: &super::Task,
        messages: &Value,
    ) -> Result<Vec<i64>> {
        let ids: Vec<_> = crate::array_items(messages)
            .filter_map(crate::github_editor::context::message_event)
            .collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.column(
            &format!("SELECT id FROM ({EDITOR_SCOPE} {EDITOR_EVENTS}) WHERE kind IN ('dev_finding','orch_message_sent') AND id IN (SELECT value FROM json_each(?3))"),
            params![self.editor_event_family(task)?, 0, json!(ids)],
        )
    }

    pub(crate) fn latest_editor_root(&self, task_id: &str) -> Result<Option<EditorJob>> {
        Ok(self
            .query_row(
                "SELECT * FROM github_editor_jobs WHERE task_id=? AND parent_id IS NULL
             ORDER BY created_at DESC, rowid DESC LIMIT 1",
                [task_id],
                EditorJob::from_row,
            )
            .optional()?)
    }

    pub fn enqueue_editor_job(&self, job: &NewEditorJob) -> Result<EditorJob> {
        crate::github_editor::require_root(&self.get(&job.task_id)?)?;
        ensure!(
            !job.event_type.trim().is_empty(),
            "GitHub editor job event_type must not be empty."
        );
        ensure!(
            job.parent_id.is_none() && job.depth == 0 && job.target_type != EditorTarget::Subtask,
            "Delegated editors require a workflow assignment."
        );
        let existing = self
            .query_row(
                "SELECT * FROM github_editor_jobs
                     WHERE task_id = ?
                       AND parent_id IS NULL
                       AND target_type = ?
                       AND event_type = ?
                       AND source_version = ?
                       AND source_digest IS ?
                       AND status IN (
                           'pending','collecting','editing','delegating','visualizing',
                           'publishing','verifying','published','notified','retry_wait'
                       )
                     ORDER BY created_at DESC, rowid DESC
                     LIMIT 1",
                params![
                    job.task_id,
                    job.target_type.as_str(),
                    job.event_type,
                    job.source_version,
                    job.source_digest
                ],
                EditorJob::from_row,
            )
            .optional()?;
        if let Some(found) = existing {
            return Ok(found);
        }

        let superseded = self.supersede_older_editor_jobs(
            &job.task_id,
            job.target_type,
            job.source_version,
            job.source_digest.as_deref(),
        )?;
        let created = self.insert_editor_job(job, "github_editor")?;
        for old in superseded {
            self.note_editor_successor(&old, &created.id)?;
        }
        Ok(created)
    }

    fn insert_editor_job(&self, job: &NewEditorJob, role: &str) -> Result<EditorJob> {
        let ts = now();
        Ok(self.query_row(
            "INSERT INTO github_editor_jobs (
                id, task_id, parent_id, depth, event_type, target_type,
                source_version, source_digest, generation, status, priority,
                brief, role, pass_context, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?, 0, ?, ?)
             RETURNING *",
            params![
                id(),
                job.task_id,
                job.parent_id,
                job.depth,
                job.event_type,
                job.target_type.as_str(),
                job.source_version,
                job.source_digest,
                job.generation,
                job.priority,
                job.brief,
                role,
                ts,
                ts
            ],
            EditorJob::from_row,
        )?)
    }

    pub(crate) fn enqueue_editor_subtask(
        &self,
        parent_id: &str,
        brief: &str,
        role: &str,
    ) -> Result<EditorJob> {
        let parent = self.get_editor_job(parent_id)?;
        let task = self.get(&parent.task_id)?;
        crate::github_editor::require_root(&task)?;
        let definition = task.workflow_definition()?;
        ensure!(
            parent.parent_id.is_none()
                && parent.depth < MAX_EDITOR_DELEGATION_DEPTH
                && ACTIVE_JOB_STATUSES.contains(&parent.status)
                && !brief.trim().is_empty()
                && (role.is_empty() || definition["roles"].get(role).is_some()),
            "Invalid workflow editor assignment."
        );
        let source = crate::github_editor::context::source(self, &task)?;
        ensure!(
            parent.source_version == crate::github_editor::context::current_source_version(&task)
                && parent.source_digest.as_ref() == Some(&source.digest),
            "Editor source changed before delegation."
        );
        let child_count = self
            .list_editor_subtasks(parent_id)?
            .into_iter()
            .filter(|job| job.status != EditorJobStatus::Superseded)
            .count();
        ensure!(
            child_count < MAX_EDITOR_SUBTASKS,
            "GitHub editor subtask limit ({MAX_EDITOR_SUBTASKS}) reached for job {}.",
            parent.id
        );

        self.insert_editor_job(
            &NewEditorJob {
                task_id: parent.task_id,
                parent_id: Some(parent.id),
                depth: parent.depth + 1,
                event_type: "workflow_delegated_edit".into(),
                target_type: EditorTarget::Subtask,
                source_version: parent.source_version,
                source_digest: parent.source_digest,
                generation: parent.generation,
                priority: parent.priority + 1,
                brief: Some(brief.to_owned()),
            },
            role,
        )
    }

    pub(crate) fn claim_editor_job(&self, id: &str) -> Result<EditorJob> {
        let job = self.get_editor_job(id)?;
        ensure!(
            job.parent_id.is_none(),
            "Delegated Editor jobs belong to their parent."
        );
        crate::github_editor::require_root(&self.get(&job.task_id)?)?;
        self.query_row(
            "UPDATE github_editor_jobs SET status='collecting', attempts=attempts+1, updated_at=?1
             WHERE id=?2 AND status IN ('pending','retry_wait') RETURNING *",
            params![now(), id],
            EditorJob::from_row,
        )
        .optional()?
        .context("This Editor job is already claimed or complete.")
    }

    #[cfg(test)]
    pub(crate) fn claim_next_editor_job(&self, now_ts: i64) -> Result<Option<EditorJob>> {
        self.claim_next_editor_job_if(now_ts, crate::github_editor::eligible_root)
    }

    pub(crate) fn claim_next_editor_job_if(
        &self,
        now_ts: i64,
        allow: impl Fn(&super::Task) -> bool,
    ) -> Result<Option<EditorJob>> {
        if !crate::workspace::lifecycle_enabled() {
            return Ok(None);
        }
        // Leave historical jobs untouched and continue down the priority queue.
        let due = self.rows(
            "SELECT id, task_id FROM github_editor_jobs
             WHERE parent_id IS NULL AND status IN ('pending','retry_wait') AND next_retry_at <= ?
             ORDER BY priority DESC, created_at ASC, rowid ASC",
            [now_ts],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        for (id, task_id) in due {
            if allow(&self.get(&task_id)?) {
                return self.claim_editor_job(&id).map(Some);
            }
        }
        Ok(None)
    }

    pub fn get_editor_job(&self, id: &str) -> Result<EditorJob> {
        self.query_row(
            "SELECT * FROM github_editor_jobs WHERE id = ?",
            [id],
            EditorJob::from_row,
        )
        .with_context(|| format!("GitHub editor job not found: {id}"))
    }

    pub fn list_editor_jobs(&self, task_id: Option<&str>, limit: usize) -> Result<Vec<EditorJob>> {
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        match task_id {
            Some(tid) => self.rows(
                "SELECT * FROM github_editor_jobs
                 WHERE task_id = ?
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?",
                params![tid, limit_i64],
                EditorJob::from_row,
            ),
            None => self.rows(
                "SELECT * FROM github_editor_jobs
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?",
                [limit_i64],
                EditorJob::from_row,
            ),
        }
    }

    pub fn list_editor_subtasks(&self, parent_id: &str) -> Result<Vec<EditorJob>> {
        self.rows(
            "SELECT child.* FROM github_editor_jobs child
             JOIN github_editor_jobs parent ON child.parent_id=parent.id
             WHERE parent.id=? AND parent.parent_id IS NULL
               AND child.event_type='workflow_delegated_edit' AND child.target_type='subtask'
               AND child.task_id=parent.task_id AND child.generation=parent.generation
               AND child.source_version=parent.source_version AND child.source_digest=parent.source_digest
             ORDER BY child.created_at ASC, child.rowid ASC",
            [parent_id],
            EditorJob::from_row,
        )
    }

    pub fn set_editor_job_status(
        &self,
        id: &str,
        status: EditorJobStatus,
        session_id: Option<&str>,
        result_json: Option<&str>,
        remote_url: Option<&str>,
        last_error: Option<&str>,
    ) -> Result<EditorJob> {
        self.query_row(
            "UPDATE github_editor_jobs
             SET status = ?,
                 session_id = COALESCE(?, session_id),
                 result_json = COALESCE(?, result_json),
                 remote_url = COALESCE(?, remote_url),
                 last_error = ?,
                 updated_at = ?
             WHERE id = ? AND status <> 'superseded' RETURNING *",
            params![
                status.as_str(),
                session_id,
                result_json,
                remote_url,
                last_error,
                now(),
                id
            ],
            EditorJob::from_row,
        )
        .optional()?
        .with_context(|| format!("GitHub editor job not found: {id}"))
    }

    pub fn retry_editor_job(
        &self,
        id: &str,
        next_retry_at: i64,
        last_error: &str,
    ) -> Result<EditorJob> {
        let job = self.get_editor_job(id)?;
        crate::github_editor::require_root(&self.get(&job.task_id)?)?;
        self.query_row(
            "UPDATE github_editor_jobs
             SET status = 'retry_wait',
                 next_retry_at = ?,
                 last_error = ?,
                 updated_at = ?
             WHERE id = ? AND status <> 'superseded' RETURNING *",
            params![next_retry_at, last_error, now(), id],
            EditorJob::from_row,
        )
        .optional()?
        .with_context(|| format!("GitHub editor job not found: {id}"))
    }

    pub fn mark_editor_jobs_notified(
        &self,
        task_id: &str,
        source_version: i64,
        source_digest: &str,
    ) -> Result<usize> {
        Ok(self.execute(
            "UPDATE github_editor_jobs
             SET status = 'notified',
                 updated_at = ?
             WHERE task_id = ?
               AND source_version = ?
               AND source_digest = ?
               AND status = 'published'",
            params![now(), task_id, source_version, source_digest],
        )?)
    }

    pub fn supersede_older_editor_jobs(
        &self,
        task_id: &str,
        target_type: EditorTarget,
        current_version: i64,
        current_digest: Option<&str>,
    ) -> Result<Vec<String>> {
        let rows = self.rows(
            "SELECT id, result_json FROM github_editor_jobs
             WHERE task_id = ?
               AND parent_id IS NULL
               AND target_type = ?
               AND status IN (
                   'pending','retry_wait','collecting','editing',
                   'delegating','visualizing','publishing','verifying'
               )
               AND (
                   source_version < ?
                   OR (source_version = ? AND source_digest IS NOT ?)
               )",
            params![
                task_id,
                target_type.as_str(),
                current_version,
                current_version,
                current_digest
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?;
        let mut superseded = Vec::new();
        for (id, existing) in rows {
            let result_json =
                note_supersession(existing.as_deref(), current_version, current_digest)?;
            let changed = self.execute(
                "UPDATE github_editor_jobs
                 SET status = 'superseded',
                     result_json = ?,
                     updated_at = ?
                 WHERE id = ?
                   AND status IN (
                       'pending','retry_wait','collecting','editing',
                       'delegating','visualizing','publishing','verifying'
                   )",
                params![result_json, now(), id],
            )?;
            if changed != 0 {
                superseded.push(id);
            }
        }
        Ok(superseded)
    }

    pub fn recover_stale_editor_jobs(&self, now_ts: i64) -> Result<usize> {
        let rows = self.rows(
            "SELECT id, status, attempts, last_error, result_json, role
             FROM github_editor_jobs
             WHERE (parent_id IS NULL OR event_type='workflow_delegated_edit') AND status IN (
                 'collecting','editing','delegating','visualizing','publishing','verifying'
             )",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )?;
        let mut recovered = 0usize;
        for (id, status, attempts, last_error, existing, role) in rows {
            let job = self.get_editor_job(&id)?;
            if !crate::github_editor::eligible_root(&self.get(&job.task_id)?) {
                continue;
            }
            let remote_action = if matches!(status.as_str(), "publishing" | "verifying") {
                "uncertain"
            } else {
                "not_recorded"
            };
            let result_json = append_attempt(
                existing.as_deref(),
                &EditorAttemptNote {
                    n: attempts.max(1),
                    role: &role,
                    termination: "unknown",
                    validation: "not_recorded",
                    tool_sequence: &[],
                    remote_action,
                    observed: Some("process_restart"),
                },
            )?;
            let error = match last_error.as_deref() {
                None | Some("") => "Recovered after process restart.".to_owned(),
                Some(previous) => format!(
                    "{} (recovered after process restart)",
                    crate::redact(previous)
                ),
            };
            recovered += self.execute(
                "UPDATE github_editor_jobs
                 SET status = 'retry_wait',
                     next_retry_at = ?,
                     last_error = ?,
                     result_json = ?,
                     updated_at = ?
                 WHERE id = ?
                   AND status = ?",
                params![now_ts, error, result_json, now_ts, id, status],
            )?;
        }
        Ok(recovered)
    }

    /// Checkpoint tool names before executing them so recovery can distinguish
    /// a missing submission from an interrupted remote operation.
    pub(crate) fn checkpoint_editor_tools(&self, job: &EditorJob, tools: &[String]) -> Result<()> {
        let current = self.get_editor_job(&job.id)?;
        ensure!(
            current.attempts == job.attempts && current.status != EditorJobStatus::Superseded,
            "Stale Editor job."
        );
        let mut value = diagnostic_root(current.result_json.as_deref())?;
        value[EDITOR_DIAGNOSTIC]["in_progress"] =
            json!({"n":job.attempts.max(1),"tool_sequence":tool_names(tools)});
        self.save_editor_result(&job.id, value.to_string())
            .map(drop)
    }

    pub fn append_editor_attempt(
        &self,
        id: &str,
        note: &EditorAttemptNote<'_>,
    ) -> Result<EditorJob> {
        let job = self.get_editor_job(id)?;
        self.save_editor_result(id, append_attempt(job.result_json.as_deref(), note)?)
    }

    fn save_editor_result(&self, id: &str, result_json: String) -> Result<EditorJob> {
        self.query_row(
            "UPDATE github_editor_jobs
             SET result_json = ?, updated_at = ?
             WHERE id = ? RETURNING *",
            params![result_json, now(), id],
            EditorJob::from_row,
        )
        .optional()?
        .with_context(|| format!("GitHub editor job not found: {id}"))
    }

    pub fn editor_attempt_recorded(&self, id: &str, n: i64) -> Result<bool> {
        let job = self.get_editor_job(id)?;
        let diagnostic = job.diagnostic()?;
        Ok(crate::array_items(&diagnostic["attempts"]).any(|attempt| attempt["n"] == n))
    }

    pub fn note_editor_successor(&self, id: &str, successor_id: &str) -> Result<()> {
        let job = self.get_editor_job(id)?;
        self.save_editor_result(
            id,
            note_successor(job.result_json.as_deref(), successor_id)?,
        )
        .map(drop)
    }

    pub fn editor_queue_summary(&self) -> Result<Value> {
        let mut counts = Map::new();
        for status in EditorJobStatus::ALL {
            counts.insert(status.as_str().to_owned(), json!(0));
        }
        let rows = self.rows(
            "SELECT status, COUNT(*) FROM github_editor_jobs GROUP BY status",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )?;
        let mut total = 0i64;
        for (status, count) in rows {
            total += count;
            counts.insert(status, json!(count));
        }
        counts.insert("total".to_owned(), json!(total));
        Ok(Value::Object(counts))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_editor_asset(
        &self,
        task_id: &str,
        version: i64,
        asset_id: &str,
        digest: &str,
        status: &str,
        release_id: Option<i64>,
        asset_name: Option<&str>,
        remote_url: Option<&str>,
        last_error: Option<&str>,
    ) -> Result<EditorAsset> {
        ensure!(
            valid_asset_status(status),
            "Invalid GitHub editor asset status: {status}. Expected rendered, uploaded, or failed."
        );
        let row_id = id();
        let ts = now();
        self.query_row(
            "INSERT INTO github_editor_assets (
                id, task_id, version, asset_id, digest, remote_url,
                release_id, asset_name, status, last_error, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(task_id, version, digest) DO UPDATE SET
                asset_id = excluded.asset_id,
                status = excluded.status,
                release_id = COALESCE(excluded.release_id, github_editor_assets.release_id),
                asset_name = COALESCE(excluded.asset_name, github_editor_assets.asset_name),
                remote_url = COALESCE(excluded.remote_url, github_editor_assets.remote_url),
                last_error = excluded.last_error,
                updated_at = excluded.updated_at RETURNING *",
            params![
                row_id, task_id, version, asset_id, digest, remote_url, release_id, asset_name,
                status, last_error, ts, ts
            ],
            EditorAsset::from_row,
        )
        .optional()?
        .context("Upserted GitHub editor asset could not be loaded.")
    }

    pub fn find_editor_asset(
        &self,
        task_id: &str,
        version: i64,
        digest: &str,
    ) -> Result<Option<EditorAsset>> {
        self.query_row(
            "SELECT * FROM github_editor_assets
             WHERE task_id = ? AND version = ? AND digest = ?
             LIMIT 1",
            params![task_id, version, digest],
            EditorAsset::from_row,
        )
        .optional()
        .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Task;

    fn root_job(
        task_id: &str,
        target_type: EditorTarget,
        source_version: i64,
        source_digest: Option<&str>,
        priority: i64,
    ) -> NewEditorJob {
        NewEditorJob {
            task_id: task_id.to_owned(),
            parent_id: None,
            depth: 0,
            event_type: "round_finished".to_owned(),
            target_type,
            source_version,
            source_digest: source_digest.map(str::to_owned),
            generation: source_version,
            priority,
            brief: Some("Sync latest summary.".to_owned()),
        }
    }

    #[test]
    fn enqueue_dedupes_and_supersedes_older_versions() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_description("Editor test task")?;

            let v1 = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Discussion,
                1,
                Some("digest-v1"),
                0,
            ))?;
            let v1_dup = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Discussion,
                1,
                Some("digest-v1"),
                5,
            ))?;
            assert_eq!(v1.id, v1_dup.id);

            // Different target_type is not superseded.
            let issue_v1 = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Issue,
                1,
                Some("digest-v1"),
                0,
            ))?;

            // Same version with new digest supersedes v1.
            let v1_revised = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Discussion,
                1,
                Some("digest-v1b"),
                0,
            ))?;
            assert_ne!(v1.id, v1_revised.id);
            assert_eq!(
                db.get_editor_job(&v1.id)?.status,
                EditorJobStatus::Superseded
            );

            // Newer version supersedes v1_revised while leaving issue job untouched.
            let v2 = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Discussion,
                2,
                Some("digest-v2"),
                0,
            ))?;
            assert_eq!(
                db.get_editor_job(&v1_revised.id)?.status,
                EditorJobStatus::Superseded
            );
            assert_eq!(
                db.get_editor_job(&issue_v1.id)?.status,
                EditorJobStatus::Pending
            );

            // Mark published -> notified works only for matching version & digest.
            db.set_editor_job_status(
                &v2.id,
                EditorJobStatus::Published,
                Some("sess-2"),
                Some("{\"ok\":true}"),
                Some("https://github.com/org/repo/discussions/1"),
                None,
            )?;
            assert_eq!(db.mark_editor_jobs_notified(&task.id, 2, "wrong")?, 0);
            assert_eq!(db.mark_editor_jobs_notified(&task.id, 2, "digest-v2")?, 1);
            assert_eq!(db.get_editor_job(&v2.id)?.status, EditorJobStatus::Notified);

            // Dedupe still catches notified job for the exact same key.
            let v2_dup = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Discussion,
                2,
                Some("digest-v2"),
                0,
            ))?;
            assert_eq!(v2.id, v2_dup.id);
            Ok(())
        })
    }

    fn editor_parent(db: &Db<'_>, task: &Task) -> Result<EditorJob> {
        let source = crate::github_editor::context::source(db, task)?;
        let job = db.enqueue_editor_job(&root_job(
            &task.id,
            EditorTarget::Issue,
            crate::github_editor::context::current_source_version(task),
            Some(&source.digest),
            2,
        ))?;
        db.claim_editor_job(&job.id)
    }

    #[test]
    fn only_current_workflow_assignments_can_be_collected() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_description("Editor test task")?;
            let root = editor_parent(db, &task)?;
            assert_eq!(root.role, "github_editor");
            assert!(db.enqueue_editor_subtask(&root.id, "Review", "copy_editor").is_err());
            for change in ["event_type='delegated_edit'", "generation=generation+1", "source_digest='old'"] {
                let job = db.enqueue_editor_subtask(&root.id, "Review", "implementer")?;
                assert_eq!(db.get_editor_job(&job.id)?.role, "implementer");
                db.execute(&format!("UPDATE github_editor_jobs SET {change},status='published',result_json='{{}}' WHERE id=?"), [&job.id])?;
            }
            assert!(db.list_editor_subtasks(&root.id)?.is_empty());
            db.event("decision_answered", json!({"answer":"New evidence"}), Some(&task), None)?;
            assert!(db.enqueue_editor_subtask(&root.id, "Review", "implementer").is_err());
            Ok(())
        })
    }

    #[test]
    fn subtasks_enforce_depth_and_count_limits() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_description("Editor test task")?;
            let root = editor_parent(db, &task)?;
            let child = db.enqueue_editor_subtask(&root.id, "Draft summary", "github_editor")?;
            assert_eq!(child.depth, 1);
            assert_eq!(child.parent_id.as_deref(), Some(root.id.as_str()));
            assert_eq!(child.target_type, EditorTarget::Subtask);
            assert_eq!(child.event_type, "workflow_delegated_edit");
            assert_eq!(child.priority, 3);
            assert_eq!(child.depth, MAX_EDITOR_DELEGATION_DEPTH);
            db.set_editor_job_status(&child.id, EditorJobStatus::Editing, None, None, None, None)?;
            assert!(
                db.enqueue_editor_subtask(&child.id, "Too deep", "github_editor")
                    .is_err()
            );
            for i in 1..MAX_EDITOR_SUBTASKS {
                db.enqueue_editor_subtask(&root.id, &format!("Subtask {i}"), "github_editor")?;
            }
            assert_eq!(
                db.list_editor_subtasks(&root.id)?.len(),
                MAX_EDITOR_SUBTASKS
            );
            assert!(
                db.enqueue_editor_subtask(&root.id, "Overflow", "github_editor")
                    .is_err()
            );

            // Superseded child frees a slot.
            db.set_editor_job_status(
                &child.id,
                EditorJobStatus::Superseded,
                None,
                None,
                None,
                None,
            )?;
            let replacement =
                db.enqueue_editor_subtask(&root.id, "Replacement", "github_editor")?;
            assert_eq!(replacement.parent_id.as_deref(), Some(root.id.as_str()));
            Ok(())
        })
    }

    #[test]
    fn claim_orders_by_priority_and_recovers_stale_active_jobs() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_description("Editor test task")?;
            let low =
                db.enqueue_editor_job(&root_job(&task.id, EditorTarget::Issue, 1, Some("d1"), 1))?;
            let high = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Discussion,
                1,
                Some("d1"),
                10,
            ))?;

            let first = db.claim_next_editor_job(100)?.expect("high priority job");
            assert_eq!(first.id, high.id);
            assert_eq!(first.status, EditorJobStatus::Collecting);
            assert_eq!(first.attempts, 1);

            let second = db.claim_next_editor_job(101)?.expect("low priority job");
            assert_eq!(second.id, low.id);
            assert_eq!(second.attempts, 1);
            assert!(db.claim_next_editor_job(102)?.is_none());

            // Schedule a future retry for low; active high should be recovered.
            db.retry_editor_job(&low.id, 500, "rate limit")?;
            assert!(db.claim_next_editor_job(200)?.is_none());

            db.set_editor_job_status(
                &high.id,
                EditorJobStatus::Editing,
                Some("sess-high"),
                None,
                None,
                Some("transient note"),
            )?;
            assert!(db.claim_editor_job(&high.id).is_err());
            db.checkpoint_editor_tools(
                &first,
                &[
                    "read_task_context".to_owned(),
                    "prepare_discussion".to_owned(),
                ],
            )?;
            let saved = db.get_editor_job(&high.id)?.result_json;
            for invalid in [
                "{",
                "[]",
                r#"{"editor_diagnostic":{"schema":1,"attempts":{}}}"#,
                r#"{"editor_diagnostic":{"schema":1,"attempts":[42]}}"#,
                r#"{"editor_diagnostic":{"schema":1,"attempts":[],"supersession":"bad"}}"#,
            ] {
                db.execute(
                    "UPDATE github_editor_jobs SET result_json=? WHERE id=?",
                    params![invalid, high.id],
                )?;
                assert!(db.recover_stale_editor_jobs(300).is_err());
                let unchanged = db.get_editor_job(&high.id)?;
                assert_eq!(unchanged.status, EditorJobStatus::Editing);
                assert_eq!(unchanged.result_json.as_deref(), Some(invalid));
            }
            db.execute(
                "UPDATE github_editor_jobs SET result_json=? WHERE id=?",
                params![saved, high.id],
            )?;
            assert_eq!(db.recover_stale_editor_jobs(300)?, 1);
            let recovered = db.get_editor_job(&high.id)?;
            assert_eq!(recovered.status, EditorJobStatus::RetryWait);
            assert_eq!(recovered.next_retry_at, 300);
            assert_eq!(recovered.attempts, 1);
            let history: Value = serde_json::from_str(recovered.result_json.as_deref().unwrap())?;
            let attempt = &history["editor_diagnostic"]["attempts"][0];
            assert_eq!(
                attempt["tool_sequence"],
                json!(["read_task_context", "prepare_discussion"])
            );
            assert_eq!(attempt["observed"], "process_restart");
            assert_eq!(attempt["cause"], "unknown");
            assert!(
                recovered
                    .last_error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("recovered after process restart")
            );

            let reclaimed = db.claim_next_editor_job(300)?.expect("recovered job");
            assert_eq!(reclaimed.id, high.id);
            assert_eq!(reclaimed.attempts, 2);
            assert!(db.checkpoint_editor_tools(&first, &[]).is_err());

            let summary = db.editor_queue_summary()?;
            assert_eq!(summary["collecting"], json!(1));
            assert_eq!(summary["retry_wait"], json!(1));
            assert_eq!(summary["total"], json!(2));
            Ok(())
        })
    }

    #[test]
    fn asset_upsert_and_lookup() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_description("Editor test task")?;
            assert!(db.find_editor_asset(&task.id, 1, "sha-a")?.is_none());

            let rendered = db.upsert_editor_asset(
                &task.id,
                1,
                "arch-diagram",
                "sha-a",
                "rendered",
                None,
                Some("arch-v1.png"),
                None,
                None,
            )?;
            assert_eq!(rendered.status, "rendered");
            assert_eq!(rendered.remote_url, None);

            let uploaded = db.upsert_editor_asset(
                &task.id,
                1,
                "arch-diagram",
                "sha-a",
                "uploaded",
                Some(42),
                None,
                Some("https://github.com/org/repo/releases/download/v1/arch-v1.png"),
                None,
            )?;
            assert_eq!(uploaded.id, rendered.id);
            assert_eq!(uploaded.status, "uploaded");
            assert_eq!(uploaded.release_id, Some(42));
            assert_eq!(uploaded.asset_name.as_deref(), Some("arch-v1.png"));
            assert!(uploaded.remote_url.is_some());

            let failed = db.upsert_editor_asset(
                &task.id,
                1,
                "seq-diagram",
                "sha-b",
                "failed",
                None,
                None,
                None,
                Some("render failed"),
            )?;
            assert_eq!(failed.status, "failed");

            assert_eq!(
                db.scalar::<i64>(
                    "SELECT count(*) FROM github_editor_assets WHERE task_id = ? AND version = 1",
                    [&task.id],
                )?,
                2
            );
            assert!(
                db.upsert_editor_asset(
                    &task.id, 1, "bad", "sha-c", "bogus", None, None, None, None
                )
                .is_err()
            );
            Ok(())
        })
    }

    #[test]
    fn supersession_keeps_the_prior_error_and_does_not_explain_the_exit() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_description("Editor test task")?;
            let old = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Discussion,
                1,
                Some("digest-a"),
                1,
            ))?;
            db.set_editor_job_status(
                &old.id,
                EditorJobStatus::Editing,
                None,
                None,
                None,
                Some("GitHub Editor session ended without calling submit_publication."),
            )?;
            db.append_editor_attempt(
                &old.id,
                &EditorAttemptNote {
                    n: 1,
                    role: "github_editor",
                    termination: "missing_submit_publication",
                    validation: "not_run",
                    tool_sequence: &[
                        "read_task_context".into(),
                        "Authorization: Bearer secret".into(),
                    ],
                    remote_action: "none",
                    observed: Some("missing_submit_publication"),
                },
            )?;
            let newer = db.enqueue_editor_job(&root_job(
                &task.id,
                EditorTarget::Discussion,
                2,
                Some("digest-b"),
                1,
            ))?;
            let replaced = db.get_editor_job(&old.id)?;
            assert_eq!(replaced.status, EditorJobStatus::Superseded);
            assert_eq!(
                replaced.last_error.as_deref(),
                Some("GitHub Editor session ended without calling submit_publication.")
            );
            let diagnostic: Value = serde_json::from_str(replaced.result_json.as_deref().unwrap())?;
            assert_eq!(
                diagnostic["editor_diagnostic"]["attempts"][0]["cause"],
                "unknown"
            );
            assert_eq!(
                diagnostic["editor_diagnostic"]["attempts"][0]["termination"],
                "missing_submit_publication"
            );
            assert_eq!(
                diagnostic["editor_diagnostic"]["attempts"][0]["tool_sequence"],
                json!(["read_task_context", "invalid_tool"])
            );
            assert_eq!(
                diagnostic["editor_diagnostic"]["supersession"]["by_version"],
                2
            );
            assert_eq!(
                diagnostic["editor_diagnostic"]["supersession"]["successor_job_id"],
                newer.id
            );
            assert_eq!(
                diagnostic["editor_diagnostic"]["supersession"]["cause"],
                "unknown"
            );
            assert!(!diagnostic.to_string().contains("secret"));

            db.set_editor_job_status(
                &newer.id,
                EditorJobStatus::Publishing,
                None,
                None,
                None,
                None,
            )?;
            assert_eq!(db.recover_stale_editor_jobs(50)?, 1);
            let recovered = db.get_editor_job(&newer.id)?;
            let again: Value = serde_json::from_str(recovered.result_json.as_deref().unwrap())?;
            let attempt = &again["editor_diagnostic"]["attempts"][0];
            assert_eq!(attempt["termination"], "unknown");
            assert_eq!(attempt["cause"], "unknown");
            assert_eq!(attempt["observed"], "process_restart");
            assert_eq!(attempt["remote_action"], "uncertain");
            assert!(attempt.get("why").is_none());
            Ok(())
        })
    }
}
