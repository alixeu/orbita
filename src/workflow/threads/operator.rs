//! An operator has no sender node. Bind input to one live Pi prompt, never to
//! a scheduler slot which a different invocation could subsequently occupy.
use super::*;
use rusqlite::{OptionalExtension, params};
use std::{
    path::PathBuf,
    sync::{LazyLock, Mutex, mpsc},
};

struct Route {
    path: PathBuf,
    task: Task,
    run: String,
    node: WorkNode,
    session: String,
    token: String,
    policy: String,
    sender: mpsc::Sender<Value>,
}

static LIVE: LazyLock<Mutex<Vec<Route>>> = LazyLock::new(Default::default);

impl Route {
    fn validate(&self, db: &Db<'_>) -> Result<()> {
        let task = current(db, &self.task, &self.run)?;
        ensure!(
            crate::workflow::same_binding(&task, &self.task)
                && task.parent_id == self.task.parent_id
                && task.data.get("workflow_source_thread")
                    == self.task.data.get("workflow_source_thread")
                && task.data.get("workflow_role") == self.task.data.get("workflow_role"),
            "The workflow source or role has changed."
        );
        let node = dag::get_node(db, &self.node.node_id)?;
        let launch: Value = db.scalar(
            "SELECT data FROM events WHERE task_id=?1 AND revision=?2 AND run_id=?3
             AND kind='pi_session' AND data->>'session_id'=?4 ORDER BY id DESC LIMIT 1",
            params![task.id, task.revision, self.run, self.session],
        )?;
        let active: Option<String> = db.scalar(
            "SELECT active_session_id FROM work_nodes WHERE node_id=?",
            [&node.node_id],
        )?;
        let handle = if node.parent_id.is_none() {
            &task.id
        } else {
            &node.node_id
        };
        ensure!(
            node.work_state == WorkState::Working
                && node.generation == self.node.generation
                && node.active_run_id.as_deref() == Some(&self.run)
                && db.scalar::<bool>(
                    "SELECT active_invocation_id IS ?2 FROM work_nodes WHERE node_id=?1",
                    params![node.node_id, launch["invocation_id"].as_str()],
                )?
                && active.as_ref().is_none_or(|id| id == &self.session)
                && sessions::handle(db, &task, &self.session, false)?.as_ref() == Some(handle)
                && launch["orch_node_id"] == node.node_id
                && launch["workflow_role"].as_str() == workflow_role(db, &task, &node)?.as_deref()
                && launch["runtime"]["policy_digest"]
                    .as_str()
                    .is_none_or(|p| p == self.policy),
            "The Pi assignment is no longer active."
        );
        dag::check_assignment(
            db,
            &task,
            &node,
            Some(self.node.generation),
            Some(&self.run),
            launch["invocation_id"].as_str(),
        )
    }
}

pub(crate) struct Inbox {
    token: String,
    receiver: mpsc::Receiver<Value>,
    pending: Vec<String>,
}

impl Inbox {
    pub(crate) fn open(
        rt: &Runtime,
        task: &Task,
        run: &str,
        node: &WorkNode,
        session: &str,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let token = crate::id();
        LIVE.lock().unwrap().push(Route {
            path: rt.store.path.clone(),
            task: task.clone(),
            run: run.into(),
            node: node.clone(),
            session: session.into(),
            token: token.clone(),
            policy: rt.settings.policy.clone(),
            sender,
        });
        Self {
            token,
            receiver,
            pending: vec![],
        }
    }

    pub(crate) fn pull(&mut self, rt: &Runtime) -> Result<Option<String>> {
        let Ok(item) = self.receiver.try_recv() else {
            return Ok(None);
        };
        rt.guard()?;
        let routes = LIVE.lock().unwrap();
        let route = routes
            .iter()
            .find(|r| r.token == self.token)
            .context("Closed Pi input.")?;
        rt.store.read(|db| route.validate(db))?;
        self.pending.push(string(&item, "id")?.to_owned());
        Ok(Some(serde_json::to_string(&[item])?))
    }

    pub(crate) fn confirm(&mut self, rt: &Runtime, event: &Value) -> Result<()> {
        let id = event["ids"][0]
            .as_str()
            .context("Missing operator receipt.")?;
        let index = self
            .pending
            .iter()
            .position(|p| p == id)
            .context("Unknown operator input.")?;
        let status = string(event, "status")?;
        ensure!(
            matches!(status, "queued" | "observed" | "deferred"),
            "Invalid Pi delivery status."
        );
        let routes = LIVE.lock().unwrap();
        let route = routes
            .iter()
            .find(|r| r.token == self.token)
            .context("Closed Pi input.")?;
        rt.store.write(|db| {
            route.validate(db)?;
            db.event(
                "operator_delivery",
                json!({"message_id":id,"session_id":route.session,"delivery":status}),
                Some(&route.task),
                Some(&route.run),
            )?;
            Ok(())
        })?;
        if status != "queued" {
            self.pending.swap_remove(index);
        }
        Ok(())
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        LIVE.lock().unwrap().retain(|r| r.token != self.token);
    }
}

impl Runtime {
    /// Save a follow-up for a running Pi invocation. Only an observed receipt
    /// proves entry into Pi input. This never starts or resumes work.
    pub fn send_session_message(
        &self,
        root_id: &str,
        task_id: &str,
        revision: i64,
        session_id: &str,
        text: &str,
        request_id: &str,
    ) -> Result<Value> {
        self.guard()?;
        ensure!(
            !text.trim().is_empty()
                && text.len() <= 16384
                && redact(text) == text
                && !request_id.trim().is_empty()
                && request_id.len() <= 256
                && redact(request_id) == request_id,
            "Invalid operator message or request ID."
        );
        let routes = LIVE.lock().unwrap();
        let mut matches = routes
            .iter()
            .filter(|r| r.path == self.store.path && r.session == session_id);
        let route = matches
            .next()
            .context("This Pi session has no live input.")?;
        ensure!(
            matches.next().is_none()
                && route.task.id == task_id
                && route.task.revision == revision
                && route.policy == self.settings.policy,
            "Invalid Pi session owner or revision."
        );
        let task = &route.task;
        let (receipt, fresh) = self.store.write(|db| {
            ensure!(db.root_task(task)?.id == root_id, "Invalid workflow root.");
            route.validate(db)?;
            let prior: Option<Value> = db.scalar(
                "SELECT data FROM events WHERE task_id=?1 AND revision=?2
                 AND kind='operator_message' AND data->>'request_id'=?3 LIMIT 1",
                params![task_id, revision, request_id],
            ).optional()?;
            if let Some(mut prior) = prior {
                ensure!(prior["session_id"] == session_id && prior["message"] == text,
                    "Conflicting operator request.");
                let message_id = string(&prior, "message_id")?;
                if let Some(status) = db.scalar::<String>(
                    "SELECT data->>'delivery' FROM events WHERE task_id=?1 AND revision=?2
                     AND kind='operator_delivery' AND data->>'message_id'=?3 ORDER BY id DESC LIMIT 1",
                    params![task_id, revision, message_id],
                ).optional()? {
                    prior["delivery"] = status.into();
                }
                return Ok((prior, false));
            }
            let receipt = json!({
                "root_id":root_id, "task_id":task_id, "revision":revision,
                "session_id":session_id, "thread_id":session_id, "request_id":request_id,
                "message_id":format!("operator-{}",crate::id()), "message":text, "delivery":"saved",
                "orch_node_id":route.node.node_id, "assignment_generation":route.node.generation
            });
            db.event("operator_message", receipt.clone(), Some(task), Some(&route.run))?;
            Ok((receipt, true))
        })?;
        if fresh {
            route
                .sender
                .send(json!({"id":receipt["message_id"],"sender":"operator","message":text}))?;
        }
        Ok(receipt)
    }
}
