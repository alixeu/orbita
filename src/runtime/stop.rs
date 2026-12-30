//! Operator cancellation is committed under the same SQLite writer lock as claims and results.
use super::*;
use crate::store::{StaleTask, Task};
use rusqlite::params;

impl Db<'_> {
    pub(crate) fn workflow_worker_keys(&self, id: &str, revision: i64) -> Result<Vec<String>> {
        self.column(
            "WITH RECURSIVE tree(id) AS (
                SELECT id FROM tasks WHERE id=?1 AND revision=?2
                UNION SELECT t.id FROM tasks t JOIN tree ON t.parent_id=tree.id
             )
             SELECT m.key FROM metadata m JOIN tasks t ON t.id=json_extract(m.value,'$.task_id')
             WHERE m.key GLOB 'workflow:worker:*' AND t.id IN tree
               AND t.revision=json_extract(m.value,'$.revision') ORDER BY m.key",
            (id, revision),
        )
    }
}

impl Runtime {
    /// Stop the selected workflow root, including every unfinished descendant. The
    /// revision comes from the confirmation view. A workflow may advance through
    /// several scheduler generations while that view is open.
    pub fn stop_workflow(&self, id: &str, revision: i64) -> Result<Value> {
        let (mut receipt, mut pending) = self.store.write(|db| {
            let root = db.get(id)?;
            ensure!(root.id == id && root.parent_id.is_none() && root.source != "chat" && !root.terminal()
                && root.revision == revision && root.data["workspace_lifecycle"] == 2,
                "Select a current, unfinished workflow root.");
            root.workflow_definition()?;
            let tasks = db.rows(
                "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION SELECT t.id FROM tasks t JOIN tree ON t.parent_id=tree.id)
                 SELECT * FROM tasks WHERE id IN tree AND phase NOT IN ('done','cancelled')",
                [id], Task::from_row)?;
            let mut jobs = 0;
            let mut roles = 0;
            let mut runs = 0;
            for task in &tasks {
                ensure!(task.source != "chat" && task.data.get("workspace_lifecycle") == Some(&json!(2)),
                    "Invalid workflow descendant.");
                jobs += cancel_pending(db, task)?;
                roles += cancel_roles(db, task)?;
                runs += db.execute("UPDATE runs SET status='cancelled',finished_at=?1 WHERE task_id=?2 AND status='running'",
                    params![now(),task.id])?;
            }
            let guidance = db.execute("UPDATE telegram_work SET state='done',data=json_set(data,'$.cancelled',json('true'))
                WHERE root_id=?1 AND state IN ('queued','running')", [id])?;
            // Registration and the terminal decision serialize on this writer.
            // Retain the exact cohort for reconciliation after a restart.
            let pending = db.workflow_worker_keys(id, revision)?;
            let receipt = json!({"task_id":id,"revision":revision,"status":"cancelled","guidance":guidance,
                "workers":pending,"tasks":tasks.len(),"runs":runs,"roles":roles,"jobs":jobs});
            let ended = db.patch_task(&root, "cancelled", "workflow_stopped", json!({"block":null,"waiting":null,"active_child":null}), receipt.clone())?;
            for task in &tasks {
                ensure!(db.get(&task.id)?.phase == "cancelled", "Incomplete workflow cancellation.");
            }
            // A stop is a terminal boundary. Restart must not launch another
            // after_workflow agent, suggestion, publication or handoff.
            db.event("workflow_ended", json!({"phase":"cancelled","generation":ended.generation,"reason":"operator_stop"}), Some(&ended), None)?;
            Ok((receipt, pending))
        })?;
        crate::orchestration::mailbox::changed();
        // Workers need the writer to acknowledge exit. Never hold a transaction
        // while sleeping, and never turn an uncertain read into a success.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !pending.is_empty() {
            let Ok(active) = self.store.read(|db| {
                db.column::<String>(
                    "SELECT key FROM metadata WHERE key IN (SELECT value FROM json_each(?1)) ORDER BY key",
                    [json!(pending)],
                )
            }) else {
                break;
            };
            pending = active;
            if pending.is_empty() || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        receipt["unconfirmed"] = json!(pending);
        Ok(receipt)
    }

    /// Give long-running calls their own interrupt flag. Observe the durable
    /// cancellation even when another process opened the project to stop it.
    pub(crate) fn with_workflow_worker<T>(
        &self,
        task: &Task,
        work: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        let worker = self.research_runtime();
        let cancelled = |db: &Db<'_>| -> Result<bool> {
            Ok(db.scalar(
                "WITH RECURSIVE lineage(id,revision,parent_id) AS (
                    SELECT id,revision,parent_id FROM tasks WHERE id=?1 AND revision=?2
                    UNION SELECT t.id,t.revision,t.parent_id FROM tasks t JOIN lineage l ON t.id=l.parent_id
                 ) SELECT NOT EXISTS(SELECT 1 FROM lineage) OR EXISTS(
                    SELECT 1 FROM lineage l JOIN events e ON e.task_id=l.id AND e.revision=l.revision
                    WHERE e.kind IN ('workflow_stopped','parent_plan_ended'))",
                params![task.id,task.revision])?)
        };
        let key = self.store.write(|db| {
            ensure!(!cancelled(db)?, StaleTask(task.id.clone()));
            let key: String = db.scalar(
                "SELECT 'workflow:worker:' || lower(hex(randomblob(16)))",
                [],
            )?;
            db.set_meta(&key, &json!({"task_id":task.id,"revision":task.revision}))?;
            Ok(key)
        })?;
        // A round interrupt leaves the claim recoverable. Pass it through to
        // the engine immediately, independently of the durable workflow fence.
        worker.stop.store(self.stopped(), Ordering::Release);
        let (finished, wait) = std::sync::mpsc::channel::<()>();
        let result = thread::scope(|scope| {
            let stop = worker.stop.clone();
            scope.spawn(move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    wait.recv_timeout(Duration::from_millis(100))
                {
                    if self.stopped() || self.store.read(cancelled).unwrap_or(true) {
                        stop.store(true, Ordering::Release);
                        // Hook RPC owns a separate stop flag. Repeat until the
                        // worker exits to cover cancellation before registration.
                        self.interrupt_hook_sessions(task);
                    }
                }
            });
            let _finished = finished;
            work(&worker)
        });
        // The registration survives a crash or a failed acknowledgement.
        // Only the owner removes it, after work and the interrupt thread exit.
        self.store.write(|db| db.delete_meta(&key))?;
        result
    }

    fn interrupt_hook_sessions(&self, task: &Task) {
        let sessions = self.store.read(|db| {
            db.column::<String>(
                "SELECT json_extract(e.data,'$.session_id') FROM events e
                 JOIN work_nodes n ON n.node_id=json_extract(e.data,'$.orch_node_id')
                   AND n.root_task_id=e.task_id AND n.task_revision=e.revision
                   AND n.active_session_id=json_extract(e.data,'$.session_id')
                 WHERE e.task_id=?1 AND e.revision=?2 AND e.kind='workflow_hook_agent_started'
                   AND n.work_state IN ('working','cancelled')",
                params![task.id, task.revision],
            )
        });
        for session in sessions.unwrap_or_default() {
            if session.len() == 32 && crate::lower_hex(&session) {
                let file = self
                    .store
                    .directory
                    .join("sessions")
                    .join(format!("{session}.jsonl"));
                crate::workflow::chat::rpc::cancel(&file);
            }
        }
    }
}

fn cancel_pending(db: &Db<'_>, task: &Task) -> Result<usize> {
    let keys: Vec<String> = db.column(
        "SELECT key FROM metadata WHERE key GLOB 'workflow:pending:*'
        AND json_extract(value,'$.task_id')=?1 AND json_extract(value,'$.revision')=?2",
        params![task.id, task.revision],
    )?;
    for key in &keys {
        let job = db.meta(key)?;
        db.event(
            "workflow_hook_result",
            json!({"key":job["key"],"handler":job["handler"],"event":job["event"],
            "phase":job["phase"],"async":true,"state":"cancelled"}),
            Some(task),
            None,
        )?;
        db.delete_meta(key)?;
    }
    Ok(keys.len())
}

fn cancel_roles(db: &Db<'_>, task: &Task) -> Result<usize> {
    let agents = db.column::<Value>(
        "SELECT data FROM events WHERE task_id=?1 AND revision=?2 AND kind='workflow_hook_agent_started'",
        params![task.id, task.revision],
    )?;
    for agent in agents {
        let identity =
            crate::orchestration::records::canonical_digest(&json!([task.id, agent["key"]]));
        let key = format!("workflow:hook_agent:{identity}");
        let mut saved = db.meta(&key)?;
        if saved["state"] == "running" && saved["session_id"] == agent["session_id"] {
            saved["state"] = json!("cancelled");
            db.set_meta(&key, &saved)?;
            db.event("workflow_hook_agent_cancelled", saved, Some(task), None)?;
        }
    }
    let ids: Vec<String> = db.column(
        "SELECT node_id FROM work_nodes WHERE root_task_id=?1 AND task_revision=?2
        AND work_state NOT IN ('completed','cancelled','failed')",
        params![task.id, task.revision],
    )?;
    for id in &ids {
        let event = db.event("orch_node_state", db.scalar::<Value>("SELECT json_object('version',plan_version,'node_id',node_id,
            'generation',generation,'from',work_state,'to','cancelled','reason','operator_stop') FROM work_nodes WHERE node_id=?", [id])?, Some(task), None)?;
        db.execute("UPDATE work_nodes SET work_state='cancelled',active_run_id=NULL,active_invocation_id=NULL,
            last_event_id=?1,updated_at=?2 WHERE node_id=?3", params![event,now(),id])?;
    }
    db.execute("UPDATE work_messages SET delivery_state='superseded',updated_at=?1,
        resolution_state=CASE WHEN resolution_state='pending' THEN 'dismissed' ELSE resolution_state END
        WHERE root_task_id=?2 AND task_revision=?3 AND (delivery_state IN ('saved','queued','deferred') OR resolution_state='pending')",
        params![now(),task.id,task.revision])?;
    Ok(ids.len())
}
