//! Local task selection and receipts for GitHub delivery.

use anyhow::{Result, bail, ensure};
use rusqlite::{OptionalExtension, named_params};
use serde_json::{Value, json};

use super::positive_id as positive;
use crate::now;
use crate::settings::{GitHubSettings, commit_sha};
use crate::store::{Db, Store, Task, TaskLock};

type IssueReply = (i64, i64, Task, Option<Value>);

impl Store {
    pub(super) fn runnable_task(&self, id: &str) -> Result<Option<Task>> {
        self.read(|db| db.first_runnable("SELECT * FROM tasks WHERE id=?", [id]))
    }

    pub(super) fn lock_project_task(&self, snapshot: &Task) -> Result<Option<(TaskLock, Task)>> {
        let lock = self.lock(&snapshot.id)?;
        Ok(self
            .runnable_task(&snapshot.id)?
            .filter(|task| task.generation == snapshot.generation)
            .map(|task| (lock, task)))
    }
}

impl Db<'_> {
    pub(crate) fn ensure_github_idle(&self) -> Result<()> {
        if let Some(task) = self.first_runnable(
            "SELECT * FROM tasks WHERE phase NOT IN ('done','cancelled')
             AND (issue IS NOT NULL OR phase IN ('publish','ci')) ORDER BY created_at,rowid",
            [],
        )? {
            bail!("Restore [github] to finish delivery for task {}.", task.id);
        }
        let pending = self.first_runnable(
            "SELECT t.* FROM effects e JOIN tasks t ON t.id=e.task_id
             WHERE e.state='sent' AND t.mode<>'brainstorming'",
            [],
        )?;
        ensure!(
            pending.is_none(),
            "Restore [github] to reconcile pending remote writes."
        );
        Ok(())
    }

    pub(super) fn pending_issue_replies(&self, limit: usize) -> Result<Vec<IssueReply>> {
        let mut query = self.prepare("SELECT e.id AS event_id,e.revision AS event_revision,retry.value,t.* FROM events e JOIN tasks t ON t.id=e.task_id
            LEFT JOIN effects f ON f.key=t.id||':issue-reply:'||e.id
            LEFT JOIN metadata retry ON retry.key='issue_reply_retry:'||e.id
            WHERE e.kind='decision_answered' AND json_extract(e.data,'$.issue_ack')=1
            AND t.issue IS NOT NULL AND f.state IS NOT 'confirmed'
            AND json_type(t.data,'$.agent_workflow')='object'
            AND coalesce(json_extract(retry.value,'$.next_at'),0)<=?1
            ORDER BY e.id")?;
        let mut rows = query.query([now()])?;
        let mut replies = Vec::new();
        while replies.len() < limit
            && let Some(row) = rows.next()?
        {
            if let Some(task) = Task::from_batch_row(row)?
                && self.runnable(&task)?
            {
                replies.push((row.get(0)?, row.get(1)?, task, row.get(2)?));
            }
        }
        Ok(replies)
    }

    pub(super) fn project_tasks(&self, include_children: bool) -> Result<Vec<(Task, Value)>> {
        let mut query = self.prepare(
            "SELECT t.*,m.value AS board_receipt FROM tasks t
             LEFT JOIN metadata m ON m.key='project_board:'||t.id
             WHERE t.issue IS NOT NULL AND (?1 OR t.parent_id IS NULL)
             AND json_type(t.data,'$.agent_workflow')='object'
             ORDER BY coalesce(json_extract(m.value,'$.attempted_at'),0),t.rowid",
        )?;
        let mut rows = query.query([include_children])?;
        let mut tasks = Vec::new();
        while let Some(row) = rows.next()? {
            if let Some(task) = Task::from_batch_row(row)? {
                tasks.push((task, row.get("board_receipt")?));
            }
        }
        Ok(tasks)
    }
}

pub(super) fn successful(ci: &Value) -> bool {
    ci["status"] == "completed" && ci["conclusion"] == "success"
}

pub(super) fn ci_publisher_matches(cfg: &GitHubSettings, ci: &Value) -> bool {
    ci["source"] == cfg.ci_source && ci["status_actor"] == json!(cfg.status_actor)
}

fn ci_scope(task: &Task, cfg: &GitHubSettings) -> Value {
    json!([
        task.data["candidate"],
        cfg.workflow,
        cfg.required_job,
        cfg.ci_source,
        cfg.status_actor
    ])
}

impl Db<'_> {
    pub(super) fn ci_in_revision(
        &self,
        task: &Task,
        ci: &Value,
        cfg: &GitHubSettings,
        started: i64,
    ) -> Result<bool> {
        let (Some(run), Some(attempt)) = (positive(&ci["id"]), positive(&ci["run_attempt"])) else {
            return Ok(false);
        };
        Ok(self.scalar(
            "SELECT EXISTS (SELECT 1 FROM events WHERE task_id=:task AND revision=:revision
                AND kind='task_revised' AND created_at<=:started AND NOT EXISTS (
                    SELECT 1 FROM events WHERE task_id=:task AND revision<:revision AND kind='ci_passed'
                        AND json_extract(data,'$.receipt.head_sha')=:head AND json_extract(data,'$.receipt.id')=:run
                        AND json_extract(data,'$.receipt.run_attempt')=:attempt
                        AND (json_extract(data,'$.receipt.source')=:source
                            OR json_extract(data,'$.receipt.source') IS NULL
                            OR json_extract(data,'$.receipt.source') NOT IN ('actions','status'))))",
            named_params! {":task": task.id, ":revision": task.revision, ":started": started,
                           ":head": ci["head_sha"].as_str(), ":run": run, ":attempt": attempt, ":source": cfg.ci_source},
        )?)
    }

    pub(super) fn passing_ci(
        &self,
        task: &Task,
        cfg: &GitHubSettings,
        event_id: Option<i64>,
        receipt: Option<&Value>,
    ) -> Result<Option<i64>> {
        Ok(self.scalar(
            "SELECT id FROM events WHERE task_id=:task AND revision=:revision AND kind='ci_passed'
                AND json_extract(data,'$.workflow')=:workflow AND json_extract(data,'$.job')=:job
                AND json_extract(data,'$.receipt.head_sha')=:head
                AND json_extract(data,'$.receipt.status')='completed' AND json_extract(data,'$.receipt.conclusion')='success'
                AND json_extract(data,'$.receipt.source')=:source
                AND json_extract(data,'$.receipt.status_actor') IS :actor
                AND (:actor IS NULL OR json_type(data,'$.receipt.status_actor')='integer')
                AND json_type(data,'$.receipt.id')='integer' AND json_extract(data,'$.receipt.id')>0
                AND json_type(data,'$.receipt.run_attempt')='integer' AND json_extract(data,'$.receipt.run_attempt')>0
                AND (:event IS NULL OR id=:event)
                AND (:event IS NOT NULL OR id>coalesce((SELECT max(id) FROM events WHERE task_id=:task
                    AND revision=:revision AND kind='ci_superseded'
                    AND (json_type(data,'$.scope') IS NOT 'array' OR json_extract(data,'$.scope')=:scope)),0))
                AND (:run IS NULL OR (json_extract(data,'$.receipt.id')=:run AND json_extract(data,'$.receipt.run_attempt')=:attempt))
             ORDER BY id DESC LIMIT 1",
            named_params! {":task": task.id, ":revision": task.revision, ":workflow": cfg.workflow, ":job": cfg.required_job,
                           ":head": task.data["candidate"].as_str(), ":source": cfg.ci_source, ":actor": cfg.status_actor,
                           ":event": event_id, ":scope": ci_scope(task, cfg), ":run": receipt.and_then(|ci| positive(&ci["id"])),
                           ":attempt": receipt.and_then(|ci| positive(&ci["run_attempt"]))},
        ).optional()?)
    }

    pub(super) fn supersede_ci(&self, task: &Task, cfg: &GitHubSettings, ci: &Value) -> Result<()> {
        if let Some(prior) = self.passing_ci(task, cfg, None, None)? {
            self.event(
                "ci_superseded",
                json!({"ci_event": prior, "scope": ci_scope(task, cfg), "receipt": ci}),
                Some(task),
                None,
            )?;
        }
        Ok(())
    }

    pub(super) fn record_ci(
        &self,
        task: &Task,
        cfg: &GitHubSettings,
        ci: &Value,
        rules: Option<&Value>,
    ) -> Result<i64> {
        ensure!(
            commit_sha(&ci["head_sha"]).is_some()
                && ci["head_sha"] == task.data["candidate"]
                && successful(ci)
                && positive(&ci["id"]).is_some()
                && positive(&ci["run_attempt"]).is_some()
                && ci_publisher_matches(cfg, ci),
            "A successful CI receipt for the current candidate is required."
        );
        if let Some(id) = self.passing_ci(task, cfg, None, Some(ci))? {
            return Ok(id);
        }
        self.event("ci_passed", json!({"receipt": ci, "workflow": cfg.workflow, "job": cfg.required_job, "merge_rules": rules}), Some(task), None)
    }
}
