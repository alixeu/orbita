//! Use the same thread identities as thread_list/thread_read and the mailbox.
//! The current worker executes the child inline, so it must never be queued as
//! pending for the research scheduler to pick up a second time.
use super::*;
use crate::orchestration::{
    dag,
    model::{Domain, NodePolicy, WorkNode, WorkState},
};

impl Request<'_> {
    pub(super) fn current(&self, db: &Db<'_>) -> Result<()> {
        let live = db.get(&self.task.id)?;
        ensure!(
            live.generation == self.task.generation
                && live.revision == self.task.revision
                && live.phase == self.task.phase
                && crate::workflow::same_binding(&live, self.task)
                && live.data.get("work_version") == self.task.data.get("work_version")
                && live.data.get("work_state") == self.task.data.get("work_state"),
            StaleTask(live.id)
        );
        let ending = self.phase == "after_workflow" && live.terminal();
        let recorded = (ending || self.context["workflow_hook_async"] == true)
            && db.run_recorded(&live, self.run)?;
        if ending {
            ensure!(self.run.is_empty() || recorded, StaleTask(live.id));
        } else {
            ensure!(
                !live.terminal()
                    && !db.pending_guidance(&live)?
                    && (recorded || db.run_is_current(self.task, self.run)?),
                StaleTask(live.id)
            );
            db.active_parent(&live)?;
        }
        Ok(())
    }

    pub(super) fn start_child(&self, db: &Db<'_>, session: &str) -> Result<WorkNode> {
        let task = self.task;
        let run = (!self.run.is_empty()).then_some(self.run);
        let version = dag::plan_version(task);
        let source = self.source_thread();
        let parent = if source == task.id || source == "root" {
            dag::ensure_root_node(
                db,
                task,
                version,
                Domain::Research,
                string(&task.spec, "title")?,
                string(&task.spec, "objective")?,
                NodePolicy::research_root(false),
                run,
            )?
        } else {
            dag::resolve_node(db, &task.id, task.revision, version, None, source)?
                .context("Unknown source thread for agent hook")?
        };
        ensure!(
            parent.work_state != WorkState::Cancelled && parent.depth < u8::MAX,
            "Invalid source thread for agent hook"
        );
        // The hook chain covers other hooks. Walk the persisted assignment
        // ancestry too, so a delegation followed by a hook cannot reset limits.
        let caller = string(self.context, "workflow_role")?;
        if self.phase == PHASE {
            // A before_agent hook runs before its parent records pi_session.
            // The scheduler has already bound the child role and session.
            let owned: bool = db.scalar(
                "SELECT EXISTS(SELECT 1 FROM events WHERE kind='workflow_hook_agent_started'
                 AND task_id=?1 AND revision=?2 AND data->>'orch_node_id'=?3
                 AND data->>'session_id'=?4 AND data->>'role'=?5)",
                (
                    &task.id,
                    task.revision,
                    &parent.node_id,
                    string(self.context, "session_id")?,
                    caller,
                ),
            )?;
            ensure!(owned, "Hook caller does not own the source session");
        } else if parent.parent_id.is_some() {
            ensure!(
                crate::workflow::threads::workflow_role(db, task, &parent)?.as_deref()
                    == Some(caller),
                "Hook source role does not own the parent thread"
            );
        } else {
            let role = match self.phase {
                "before_workflow" | "after_workflow" => {
                    Some(string(task_definition(task)?, "entry")?.to_owned())
                }
                phase => crate::workflow::roles::resolve(task, phase, self.context)?,
            };
            ensure!(
                role.as_deref() == Some(caller),
                "Hook caller does not own the source phase"
            );
        }
        crate::workflow::roles::check_self_call(db, task, Some(&parent), self.role)?;
        let node = dag::upsert_research_node(
            db,
            task,
            run,
            &parent,
            &format!("hook-{session}"),
            self.role,
            self.phase,
            WorkState::Working,
            0,
            &NodePolicy::default(),
            None,
        )?;
        db.execute(
            "UPDATE work_nodes SET active_run_id=?1,active_session_id=?2 WHERE node_id=?3",
            (run, session, &node.node_id),
        )?;
        Ok(node)
    }

    pub(super) fn check_child(&self, db: &Db<'_>, child: &Value) -> Result<()> {
        let active: bool = db.scalar(
            "SELECT EXISTS(SELECT 1 FROM work_nodes WHERE node_id=?1 AND root_task_id=?2
             AND task_revision=?3 AND generation=?4 AND active_session_id=?5 AND work_state='working')",
            (child["thread_id"].as_str(), &self.task.id, self.task.revision,
             child["generation"].as_i64(), child["session_id"].as_str()),
        )?;
        ensure!(active, StaleTask(self.task.id.clone()));
        Ok(())
    }

    pub(super) fn finish_child(
        &self,
        db: &Db<'_>,
        node: &WorkNode,
        result: Option<&Value>,
    ) -> Result<()> {
        let current = dag::get_node(db, &node.node_id)?;
        ensure!(
            current.generation == node.generation && current.work_state == WorkState::Working,
            StaleTask(self.task.id.clone())
        );
        let state = if result.is_some() {
            WorkState::Completed
        } else {
            WorkState::Cancelled
        };
        dag::sync_research_node_result(
            db,
            self.task,
            (!self.run.is_empty()).then_some(self.run),
            &node.node_id,
            state,
            result,
            "workflow_hook_agent",
        )?;
        Ok(())
    }
}
