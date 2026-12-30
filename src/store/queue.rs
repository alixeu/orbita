//! Workflow queue selection and recovery share the same handling of damaged task rows.
use super::{Db, STEP_AVAILABLE, Task, TaskMode};
use crate::{now, settings::Check};
use anyhow::{Result, ensure};
use rusqlite::{Params, params};

impl Db<'_> {
    pub(crate) fn pending_reviews(&self) -> Result<i64> {
        let mut stmt = self.prepare("SELECT * FROM tasks WHERE json_extract(data,'$.workspace_lifecycle')=2
            AND source<>'chat' AND json_type(data,'$.agent_workflow')='object'
            AND json_extract(data,'$.root_rejection.terminates_delivery') IS NOT 1 AND (
            (phase='blocked' AND json_extract(data,'$.block.reason') IN ('decision','issue_revised'))
            OR phase='brainstorm_wait'
            OR (phase='done' AND mode='brainstorming' AND json_extract(data,'$.brainstorm_prompt.kind')='final'
              AND json_extract(data,'$.brainstorm_export') IS NULL AND NOT (
                json_extract(data,'$.brainstorm_decisions[#-1].action') IS 'defer' AND
                json_extract(data,'$.brainstorm_decisions[#-1].request_id') IS json_extract(data,'$.brainstorm_prompt.id'))))")?;
        let mut count = 0;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if let Some(task) = Task::from_batch_row(row)?
                && self.runnable(&task)?
            {
                count += 1;
            }
        }
        Ok(count)
    }

    pub(crate) fn require_runnable(&self, task: &Task) -> Result<()> {
        ensure!(task.phase != "cancelled", "Workflow task was cancelled.");
        self.require_workflow_workspace(task)
    }

    pub(crate) fn require_workflow_workspace(&self, task: &Task) -> Result<()> {
        ensure!(
            task.source != "chat" && task.data["workspace_lifecycle"] == 2,
            "Task {} has no active workflow workspace.",
            task.id
        );
        task.workflow_definition()?;
        self.active_parent(task)?;
        Ok(())
    }

    // A broken task must not starve later work. Storage errors still stop scheduling.
    pub(crate) fn runnable(&self, task: &Task) -> Result<bool> {
        Self::eligible(self.require_runnable(task))
    }

    fn eligible(check: Result<()>) -> Result<bool> {
        match check {
            Ok(()) => Ok(true),
            Err(error) if super::is_database_error(&error) && !super::damaged_row(&error) => {
                Err(error)
            }
            Err(_) => Ok(false),
        }
    }

    pub(crate) fn first_runnable(&self, sql: &str, args: impl Params) -> Result<Option<Task>> {
        self.first_matching(sql, args, |task| self.require_runnable(task))
    }

    pub(crate) fn issue_log_task(&self, id: &str) -> Result<Option<Task>> {
        self.first_matching(
            "SELECT * FROM tasks WHERE id=? AND parent_id IS NULL",
            [id],
            |task| self.require_workflow_workspace(task),
        )
    }

    fn first_matching(
        &self,
        sql: &str,
        args: impl Params,
        check: impl Fn(&Task) -> Result<()>,
    ) -> Result<Option<Task>> {
        let mut statement = self.prepare(sql)?;
        let mut rows = statement.query(args)?;
        while let Some(row) = rows.next()? {
            if let Some(task) = Task::from_batch_row(row)?
                && Self::eligible(check(&task))?
            {
                return Ok(Some(task));
            }
        }
        Ok(None)
    }

    pub fn next(&self) -> Result<Option<Task>> {
        self.next_ready(None, false, false, false)
    }

    pub(crate) fn next_ready(
        &self,
        mode: Option<TaskMode>,
        publish_documents: bool,
        defer_new: bool,
        delivery_only: bool,
    ) -> Result<Option<Task>> {
        self.ready_task(mode, publish_documents, defer_new, delivery_only, None)
    }

    pub(crate) fn ready_task(
        &self,
        mode: Option<TaskMode>,
        publish_documents: bool,
        defer_new: bool,
        delivery_only: bool,
        selected: Option<&str>,
    ) -> Result<Option<Task>> {
        // Keep the indexed ID lookup available for a selected retry.
        let task_filter = if selected.is_some() {
            "t.id=?5"
        } else {
            "?5 IS NULL"
        };
        let mode_filter = match mode {
            None => "1=1",
            Some(TaskMode::Brainstorming) => "t.mode='brainstorming'",
            Some(TaskMode::Development) => "t.mode<>'brainstorming'",
        };
        self.first_runnable(&format!("SELECT t.* FROM tasks t
            WHERE t.ready_at<=?1 AND t.source<>'chat' AND {task_filter}
            AND json_type(t.data,'$.agent_workflow')='object'
            AND json_extract(t.data,'$.workspace_lifecycle')=2
            AND ({mode_filter})
            AND ((t.mode='brainstorming' AND (t.phase IN ('brainstorm_plan','brainstorm_export')
                   OR (?2 AND t.phase='brainstorm_publish')))
                 OR (t.mode<>'brainstorming' AND
                   (t.phase IN ('plan','implement','check','review') OR (t.branch='' AND t.phase IN ('publish','ci')))))
            AND (NOT ?3 OR t.parent_id IS NOT NULL OR t.phase NOT IN ('brainstorm_plan','plan') OR t.generation>1)
            AND (NOT ?4 OR t.phase IN ('brainstorm_export','brainstorm_publish'))
            AND NOT EXISTS(SELECT 1 FROM telegram_work w JOIN tasks anchor ON anchor.id=w.task_id
                WHERE w.kind='ask' AND w.state<>'done' AND w.root_id=coalesce(t.parent_id,t.id)
                AND (t.parent_id IS NULL OR w.task_id=t.id OR w.task_id=w.root_id)
                AND w.version=CASE anchor.mode WHEN 'development' THEN anchor.revision ELSE json_extract(anchor.data,'$.work_version') END)
            AND {STEP_AVAILABLE}
            AND NOT EXISTS (
                SELECT 1 FROM tasks root
                WHERE root.id=coalesce(json_extract(t.data,'$.workspace_root_id'),t.parent_id,t.id)
                AND json_extract(root.data,'$.root_rejection.action')='reject_root'
                AND json_type(root.data,'$.root_rejection.terminates_delivery')='true'
                AND json_extract(root.data,'$.root_rejection.root_task_id')=root.id
                AND json_extract(root.data,'$.root_rejection.revision')=root.revision
                AND json_type(root.data,'$.root_rejection.actor.user_id')='integer'
                AND (root.mode<>'brainstorming' OR json_extract(root.data,'$.brainstorm_owner') IS NULL
                    OR json_extract(root.data,'$.root_rejection.actor.user_id')=json_extract(root.data,'$.brainstorm_owner'))
                AND coalesce(json_extract(root.data,'$.root_rejection.head'),'') =
                    coalesce(nullif(json_extract(root.data,'$.worktree_retention.head_sha'),''),
                        json_extract(root.data,'$.candidate'),json_extract(root.data,'$.checkpoint'),'')
                AND json_extract(root.data,'$.root_rejection.version')
                    =coalesce(json_extract(root.data,'$.work_version'), root.revision)
                AND coalesce(json_extract(root.data,'$.root_rejection.digest'), '')
                    =coalesce(json_extract(root.data,'$.brainstorm_digest'), '')
                AND coalesce(json_extract(root.data,'$.root_rejection.candidate_id'), '')
                    =coalesce(json_extract(root.data,'$.work_state.candidate_id'), '')
            )
            ORDER BY t.ready_at,t.created_at,t.rowid"),
            params![now(), publish_documents, defer_new, delivery_only, selected])
    }

    pub(crate) fn seen_scout_failure(&self, fingerprint: &str, check: &Check) -> Result<bool> {
        Ok(self.scalar(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE fingerprint=?1 OR
            (source='scout' AND phase NOT IN ('done','cancelled')
             AND json_extract(data,'$.red.check')=?2 AND json_extract(data,'$.red.marker')=?3))",
            params![fingerprint, check.name, check.scan_failure],
        )?)
    }
}
