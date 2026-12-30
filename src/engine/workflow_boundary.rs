//! Workflow boundaries surround native task execution. Only the native engine
//! can advance a candidate through checks, independent review and publication.

use super::{Runtime, Task, TaskRun};
use crate::store::{Db, StaleTask};
use crate::workflow::{lifecycle, same_binding, validate_delivery};
use crate::{redact, tail};
use anyhow::{Result, ensure};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

mod status;

#[cfg(test)]
mod tests;

impl TaskRun<'_> {
    pub(super) fn begin_workflow(&self) -> Result<()> {
        let task = self.task;
        self.rt.validate_workflow(task)?;
        self.ensure_current()?;
        // A crash may leave a batch uncommitted, even after its last answer.
        // Park or apply it before another model turn can advance the generation.
        if crate::workflow::decision::needs_park(self.rt, task)? {
            return Err(crate::workflow::decision::Waiting.into());
        }
        if task.parent_id.is_some() {
            return Ok(());
        }
        // The hook ledger keys this boundary to the workflow, not the scheduler
        // run. A resumed stage can safely finish an interrupted registration.
        lifecycle::workflow(self.rt, task, self.id, "before_workflow")?;
        self.ensure_current()
    }

    fn ensure_current(&self) -> Result<()> {
        self.rt.store.read(|db| {
            let current = db.get(&self.task.id)?;
            ensure!(
                db.run_is_current(self.task, self.id)? && same_binding(&current, self.task),
                StaleTask(self.task.id.clone())
            );
            Ok(())
        })
    }

    /// A valid rejection sends the same author back to work. It neither spends
    /// transport retries nor permits a transition to project checks or review.
    pub(super) fn return_for_revision(
        &self,
        error: &anyhow::Error,
        checkpoint: Option<&str>,
    ) -> Result<Task> {
        let feedback = &error
            .downcast_ref::<lifecycle::RevisionRequired>()
            .expect("workflow revision")
            .0;
        let task = self.task;
        self.update(|db| {
            ensure!(
                db.run_is_current(task, self.id)?,
                StaleTask(task.id.clone())
            );
            // A planner may already have persisted messages and tool receipts.
            let live = db.get(&task.id)?;
            let mut data = live.data.clone();
            let prior = &data["workflow_revision"];
            let count = if prior["revision"] == live.revision && prior["phase"] == live.phase {
                prior["count"].as_i64().unwrap_or(0).saturating_add(1)
            } else {
                1
            };
            let event = json!({"phase":live.phase,"revision":live.revision,"count":count,
                "feedback":tail(&redact(feedback), 2000),"checkpoint":checkpoint});
            data["workflow_revision"] = event.clone();
            data["action_error"] = Value::Null;
            if let Some(sha) = checkpoint {
                data["checkpoint"] = json!(sha);
                for field in ["candidate", "validation", "review"] {
                    data[field] = Value::Null;
                }
            }
            let phase = if count > self.rt.settings.retries {
                data["block"] = json!({"reason":"workflow_revision_limit", "resume":live.phase});
                "blocked"
            } else {
                &live.phase
            };
            db.transition(
                &live,
                phase,
                "workflow_revision_requested",
                data,
                event,
                Some(self.id),
                0,
            )
        })
    }
}

fn block_damaged(db: &Db<'_>, task: &Task, error: anyhow::Error) -> Result<()> {
    ensure!(db.get(&task.id)? == *task, StaleTask(task.id.clone()));
    let block = json!({"reason":"workflow_recovery", "resume":task.phase,
        "message":redact(&format!("{error:#}"))});
    db.patch_task(
        task,
        "blocked",
        "workflow_recovery",
        json!({"block":block, "action_error":null}),
        json!({}),
    )?;
    Ok(())
}

// A wait for input, a retry and a temporary block are not endings. A receipt is
// specific to the committed generation so a later, explicitly resumed task may
// produce another ending. No run is manufactured for an external cancellation.
const PENDING_ENDING: &str = "t.parent_id IS NULL
    AND (t.phase IN ('done','cancelled') OR (t.phase='blocked' AND
        json_extract(t.data,'$.block.reason') IN ('action_limit','repair_limit',
            'repeated_review_error','agent_blocked','provider_policy','workflow_revision_limit')))
    AND json_extract(t.data,'$.workspace_lifecycle')=2
    AND json_extract(t.data,'$.agent_workflow.version')=1
    AND NOT EXISTS (SELECT 1 FROM events e WHERE e.task_id=t.id AND e.revision=t.revision
        AND e.kind='workflow_ended' AND json_extract(e.data,'$.generation')=t.generation)";

impl Runtime {
    pub(crate) fn validate_workflow(&self, task: &Task) -> Result<()> {
        let def = if task.is_workflow_reply() && !task.terminal() && task.phase != "blocked" {
            crate::workflow::reply::check_task(task)?
        } else {
            task.workflow_definition()?
        };
        validate_delivery(def, task.mode, &self.settings)
    }

    // Run under the project lease, separately from claiming work. A broken
    // binding must neither consume a worker slot nor hide a healthy task.
    pub(crate) fn recover_workflow_bindings(&self) -> Result<bool> {
        let damaged = self.store.read(|db| {
            let mut stmt = db.prepare(
                "SELECT * FROM tasks WHERE source<>'chat' AND ready_at<=?
                 AND phase IN ('plan','implement','check','review','children','publish','ci',
                               'brainstorm_plan','brainstorm_export','brainstorm_publish')
                 AND json_extract(data,'$.workspace_lifecycle')=2
                 AND (json_type(data,'$.agent_workflow') IS NOT NULL
                   OR json_type(data,'$.agent_workflow_digest') IS NOT NULL
                   OR json_type(data,'$.workflow_source_thread') IS NOT NULL)",
            )?;
            let mut damaged = Vec::new();
            let mut rows = stmt.query([crate::now()])?;
            while let Some(row) = rows.next()? {
                if let Some(task) = Task::from_batch_row(row)?
                    && let Err(error) = self.validate_workflow(&task)
                {
                    damaged.push((task, error));
                }
            }
            Ok(damaged)
        })?;
        let mut progressed = false;
        for (task, error) in damaged {
            if self.stopped() {
                break;
            }
            match self
                .store
                .update(&task.id, |db| block_damaged(db, &task, error))
            {
                Ok(()) => progressed = true,
                Err(error) if error.is::<StaleTask>() => (),
                Err(error) => return Err(error),
            }
        }
        Ok(progressed)
    }

    pub(super) fn start_admitted(&self, db: &Db<'_>, task: &Task) -> Result<Option<String>> {
        if let Err(error) = self.validate_workflow(task) {
            block_damaged(db, task, error)?;
            return Ok(None);
        }
        db.start(task).map(Some)
    }

    pub(super) fn end_workflow(&self, task: &Task, run: &str) -> Result<()> {
        if task.parent_id.is_some()
            || (!task.terminal() && task.phase != "blocked")
            || task.source == "chat"
        {
            return Ok(());
        }
        // Dispatch serializes duplicate deliveries by boundary, including a
        // crash before this marker. Never hold a task lock over hook execution.
        let pending = |db: &Db<'_>| -> Result<bool> {
            let current = db
                .query_row(
                    &format!(
                        "SELECT t.* FROM tasks t WHERE t.id=?1 AND t.generation=?2
                          AND t.revision=?3 AND t.phase=?4 AND {PENDING_ENDING}"
                    ),
                    (&task.id, task.generation, task.revision, &task.phase),
                    Task::from_row,
                )
                .optional()?;
            Ok(current.is_some_and(|row| same_binding(&row, task)))
        };
        if !self.store.read(pending)? {
            return Ok(());
        }
        self.validate_workflow(task)?;
        if let Err(error) = lifecycle::workflow(self, task, run, "after_workflow") {
            if error.is::<StaleTask>() && !self.store.read(pending)? {
                return Ok(());
            }
            return Err(error);
        }
        self.store.write(|db| {
            if pending(db)? {
                db.event(
                    "workflow_ended",
                    json!({"phase":task.phase,"generation":task.generation}),
                    Some(task),
                    (!run.is_empty()).then_some(run),
                )?;
            }
            Ok(())
        })
    }

    /// External cancellation, approval and publication can end a task without
    /// passing back through process_admitted. Also repair a crash after commit.
    pub(crate) fn recover_workflow_endings(&self) -> Result<bool> {
        if self.stopped() {
            return Ok(false);
        }
        let pending = self.store.read(|db| {
            let mut stmt = db.prepare(&format!(
            "SELECT t.* FROM tasks t WHERE {PENDING_ENDING} AND t.source <> 'chat' ORDER BY t.rowid"
        ))?;
            let mut batch = Vec::new();
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if let Some(task) = Task::from_batch_row(row)?
                    && self.validate_workflow(&task).is_ok()
                {
                    batch.push(task);
                    if batch.len() == 32 {
                        break;
                    }
                }
            }
            Ok(batch)
        })?;
        for task in &pending {
            if self.stopped() {
                break;
            }
            self.end_workflow(task, "")?;
        }
        Ok(!pending.is_empty())
    }
}
