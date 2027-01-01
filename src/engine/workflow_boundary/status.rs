//! Project one local scheduler round without claiming a run, recovering work,
//! or invoking any hooks. The scheduler still rechecks admission when clicked.

use super::{Db, Runtime, Task, Value, json, redact};
use crate::store::{damaged_row, is_database_error};
use crate::workflow::{continuation, decision, publication};
use crate::{nonempty_text, now, workspace};
use anyhow::{Context, Result, ensure};

#[derive(Default)]
struct LocalRound {
    ready_at: Option<i64>,
    pending: Value,
    detail: String,
    latest_failure_event_id: Option<i64>,
}

impl Runtime {
    /// Return the selected workflow task's state in one read transaction.
    /// `available_at` is a future Unix timestamp only when time is the last
    /// obstacle. A parent follows its active subtree for scheduling, but never
    /// borrows a child's decision, phase, or completion status.
    pub fn workflow_status(&self, id: &str) -> Result<Value> {
        self.store.read(|db| self.workflow_status_in(db, id))
    }

    /// Project a history row in the caller's existing read transaction.
    pub fn workflow_status_in(&self, db: &Db<'_>, id: &str) -> Result<Value> {
        let paused = db.meta("scheduler_paused")? == true;
        let task = match db.get(id) {
            Ok(task) => task,
            // A damaged work state can prevent even Task::from_row. Show
            // history from the indexed row without guessing a valid task.
            Err(error) if damaged_row(&error) => {
                let row: Value = db.scalar(
                    "SELECT json_object('phase',phase,'created_at',created_at,'revision',revision,
                         'title',CASE WHEN json_valid(spec) THEN json_extract(spec,'$.title') END)
                         FROM tasks WHERE id=? AND source<>'chat'",
                    [id],
                )?;
                let count = if row["phase"] == "cancelled" {
                    db.unconfirmed_worker_count(
                        id,
                        row["revision"]
                            .as_i64()
                            .context("Invalid cancelled workflow revision.")?,
                    )?
                } else {
                    Some(0)
                };
                return Ok(damaged_status(&row, paused, count));
            }
            Err(error) => return Err(error),
        };
        ensure!(task.source != "chat", "Select a workflow task.");
        let unconfirmed_worker_count = if task.phase == "cancelled" {
            let Some(count) = db.unconfirmed_worker_count(&task.id, task.revision)? else {
                let row = json!({"phase":task.phase, "created_at":task.created_at,
                    "revision":task.revision, "title":task.spec["title"]});
                return Ok(damaged_status(&row, paused, None));
            };
            count
        } else {
            0
        };
        let at = now();
        let (round, read_only) = match self.local_status(db, &task, paused, at) {
            Ok(status) => (status, false),
            Err(error) if is_database_error(&error) && !damaged_row(&error) => return Err(error),
            Err(error) => (
                LocalRound {
                    detail: format!("Read-only. {error}"),
                    ..Default::default()
                },
                true,
            ),
        };
        let LocalRound {
            ready_at,
            pending,
            detail,
            latest_failure_event_id,
        } = round;
        let review_waiting =
            task.pending_brainstorm_prompt().is_some() || task.pending_decision().is_some();
        let needs_attention = unconfirmed_worker_count > 0
            || (!task.terminal()
                && (read_only
                    || !pending.is_null()
                    || review_waiting
                    || matches!(task.phase.as_str(), "blocked" | "failed")
                    || latest_failure_event_id.is_some()));
        Ok(json!({
            "unconfirmed_worker_count":unconfirmed_worker_count, "needs_attention":needs_attention,
            "read_only":read_only, "damaged":false,
            "template_id": if task.parent_id.is_none() && task.source == "local" {
                task.data.get("workflow_template_id").and_then(Value::as_str).filter(|key| {
                    uuid::Uuid::parse_str(key).is_ok_and(|id| id.to_string() == *key)
                })
            } else { None },
            "review_waiting":review_waiting,
            "can_advance":ready_at.is_some_and(|time| time <= at),
            "latest_failure_event_id": latest_failure_event_id,
            "available_at":ready_at.filter(|time| *time > at),
            "publication_waiting":publication::waiting(&task) || github_wait(&task),
            "paused":paused, "terminal":task.terminal(), "phase":task.phase,
            "pending":pending, "detail":redact(&detail).chars().take(1200).collect::<String>()
        }))
    }

    fn local_status(&self, db: &Db<'_>, task: &Task, paused: bool, at: i64) -> Result<LocalRound> {
        let waiting = |detail: &str, latest_failure_event_id| {
            Ok(LocalRound {
                latest_failure_event_id,
                detail: detail.to_owned(),
                ..Default::default()
            })
        };
        if workspace::current_root_rejection(task) {
            return waiting("Root delivery has been rejected.", None);
        }
        task.require_current_workspace()
            .context("The workspace or frozen workflow is missing or invalid.")?;
        self.validate_workflow(task)
            .context("The frozen workflow cannot run under the current project settings.")?;
        continuation::require_source(db, task)
            .context("The workflow source has changed or is no longer available.")?;
        if task.terminal() {
            return waiting(
                if task.phase == "cancelled" {
                    "Workflow cancelled."
                } else if task.pending_brainstorm_prompt().is_some() {
                    "Delivery complete. Finalization is optional."
                } else {
                    "Workflow complete."
                },
                None,
            );
        }
        if task.phase == "queued" {
            return waiting("Waiting for an earlier subtask.", None);
        }
        let parents = db
            .development_ancestors(task, true)
            .context("Inactive or invalid subtask ancestry.")?;
        if let Some(root) = parents.last() {
            root.require_current_workspace()
                .context("The root workflow is no longer active.")?;
        }
        let pending =
            decision::pending_in(db, task).context("Missing or invalid decision receipt.")?;
        if !pending.is_null() {
            return Ok(LocalRound {
                pending,
                detail: "Waiting for a user decision.".into(),
                ..Default::default()
            });
        }
        // Scheduling gates can hide the retry action without clearing the
        // selected task's failure. A parent only inherits its child's timing.
        let latest_failure_event_id = if matches!(task.phase.as_str(), "blocked" | "children")
            || task.pending_brainstorm_prompt().is_some()
        {
            None
        } else {
            latest_failure(db, task)?
        };
        let wait = |detail: &str| waiting(detail, latest_failure_event_id);
        if publication::waiting(task) {
            publication::require_destination(self, task)
                .context("Restore the original GitHub Editor destination to verify publication.")?;
            return wait("Waiting for verified publication by GitHub Editor.");
        }
        if github_wait(task) {
            return wait("Waiting for GitHub delivery or checks.");
        }
        let data = &task.data;
        if task.phase == "blocked" {
            let block = &data["block"];
            return wait(
                nonempty_text(&block["message"])
                    .or_else(|| nonempty_text(&block["decision"]["question"]))
                    .or_else(|| nonempty_text(&block["reason"]))
                    .unwrap_or("Workflow blocked."),
            );
        }
        if paused {
            return wait("Project paused.");
        }
        if !workspace::lifecycle_enabled() {
            return wait("Workspace lifecycle is disabled.");
        }
        if self.stopped() {
            return wait("The scheduler is stopping.");
        }
        if self.settings.github.is_none() && parents.last().unwrap_or(task).issue.is_some() {
            return wait("Restore the project's GitHub configuration to resume this issue.");
        }
        if !db.step_available(task)? {
            return wait("A run is already using this task or its files.");
        }
        if task.phase == "children" {
            let id = nonempty_text(&data["active_child"]).context("Missing active subtask.")?;
            let child = db.get(id).context("The active subtask is unavailable.")?;
            ensure!(
                child.id == id
                    && child.source != "chat"
                    && child.parent_id.as_ref() == Some(&task.id),
                "Invalid active subtask."
            );
            // development_ancestors validates the entire chain, including its
            // depth and cycles, before another level can be followed.
            let round = self.local_status(db, &child, paused, at)?;
            return Ok(LocalRound {
                ready_at: round.ready_at,
                detail: format!("Subtask {} · {}", child.id, round.detail),
                ..Default::default()
            });
        }
        let local = if task.mode.is_development() {
            matches!(
                task.phase.as_str(),
                "plan" | "implement" | "check" | "review"
            )
        } else {
            matches!(task.phase.as_str(), "brainstorm_plan" | "brainstorm_export")
        };
        if !local {
            return wait(match task.phase.as_str() {
                "brainstorm_wait" => "Waiting for review.",
                "brainstorm_deferred" => "Review deferred.",
                _ => "This step cannot advance in a local round.",
            });
        }
        if db.pending_guidance(task)? {
            return wait("Waiting for queued guidance to be processed.");
        }
        if task.parent_id.is_none()
            && task.generation <= 1
            && matches!(task.phase.as_str(), "plan" | "brainstorm_plan")
            && db.defer_new(&self.settings)?
        {
            return wait("The project has reached its pending review limit.");
        }
        let detail = if latest_failure_event_id.is_some()
            && let Some(message) = nonempty_text(&data["action_error"]["message"])
        {
            message
        } else if task.ready_at > at {
            "Waiting for the next scheduled attempt."
        } else {
            "Ready for a local round."
        };
        Ok(LocalRound {
            ready_at: Some(task.ready_at),
            latest_failure_event_id,
            detail: detail.into(),
            ..Default::default()
        })
    }
}

fn latest_failure(db: &Db<'_>, task: &Task) -> Result<Option<i64>> {
    // Filtering before LIMIT would revive a historical failure after a later round or revision.
    Ok(db.scalar(
        "SELECT (SELECT CASE WHEN kind='action_failed' AND revision=?2
             AND NOT EXISTS (SELECT 1 FROM runs WHERE task_id=?1 AND status='running')
             THEN id END FROM events WHERE task_id=?1 ORDER BY id DESC LIMIT 1)",
        (&task.id, task.revision),
    )?)
}

fn damaged_status(row: &Value, paused: bool, count: Option<u64>) -> Value {
    let terminal = matches!(row["phase"].as_str(), Some("done" | "cancelled"));
    let detail = if count.is_none() {
        "Read-only. Invalid workflow stop receipt. Worker exit cannot be verified."
    } else {
        "Read-only. Invalid workflow task data."
    };
    json!({
        "unconfirmed_worker_count":count, "needs_attention":count != Some(0) || !terminal,
        "can_advance":false, "available_at":null, "latest_failure_event_id":null, "publication_waiting":false,
        "read_only":true, "damaged":true, "title":row["title"].as_str().map(redact),
        "created_at":row["created_at"], "revision":row["revision"],
        "paused":paused, "terminal":terminal,
        "phase":row["phase"], "pending":null, "detail":detail
    })
}

impl Db<'_> {
    /// None means the persisted cohort cannot be verified. A cancellation
    /// without an operator stop event has no cohort to reconcile.
    pub(crate) fn unconfirmed_worker_count(&self, id: &str, revision: i64) -> Result<Option<u64>> {
        #[derive(serde::Deserialize)]
        struct StopReceipt {
            task_id: String,
            revision: i64,
            status: String,
            workers: Vec<String>,
        }
        // Decode the original bytes so even duplicate fields or invalid UTF-8
        // invalidate only this receipt. SQLite failures still propagate.
        let rows = self.column::<Vec<u8>>(
            "SELECT CAST(data AS BLOB) FROM events
             WHERE task_id=?1 AND revision=?2 AND kind='workflow_stopped' LIMIT 2",
            (id, revision),
        )?;
        let body = match rows.as_slice() {
            [] => return Ok(Some(0)),
            [body] => body,
            _ => return Ok(None),
        };
        let Ok(receipt) = serde_json::from_slice::<StopReceipt>(body) else {
            return Ok(None);
        };
        // Registration keys are unique and stop_workflow stores them in key order.
        if receipt.task_id != id
            || receipt.revision != revision
            || receipt.status != "cancelled"
            || receipt.workers.windows(2).any(|pair| pair[0] >= pair[1])
            || !receipt.workers.iter().all(|key| {
                key.strip_prefix("workflow:worker:")
                    .is_some_and(crate::valid_id)
            })
        {
            return Ok(None);
        }
        // Avoid walking every cancelled tree when there are no registrations.
        if !self.scalar::<bool>(
            "SELECT EXISTS(SELECT 1 FROM metadata WHERE key GLOB 'workflow:worker:*')",
            [],
        )? {
            return Ok(Some(0));
        }
        // A live registration missing from the frozen cohort contradicts the
        // receipt. Membership in the current tree cannot prove a listed key exited.
        if self
            .workflow_worker_keys(id, revision)?
            .iter()
            .any(|key| receipt.workers.binary_search(key).is_err())
        {
            return Ok(None);
        }
        Ok(Some(self.scalar(
            "SELECT count(*) FROM metadata WHERE key IN (SELECT value FROM json_each(?1))",
            [json!(receipt.workers)],
        )?))
    }
}

fn github_wait(task: &Task) -> bool {
    matches!(task.phase.as_str(), "publish" | "ci" | "brainstorm_publish")
}
