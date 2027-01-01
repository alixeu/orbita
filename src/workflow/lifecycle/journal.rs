//! Durable workflow hook receipts, their source events and delivery cursors.
//! Keep evidence lookup and replay scoped to the revision that emitted the event.
use super::*;
use hooks::Outcome;

fn boundary_id(event: &Event<'_>) -> String {
    digest(&json!([
        event.source,
        event.version,
        event.role,
        event.event,
        event.tool
    ]))
}

/// Read the current root's local offer, independently of any upstream handoffs.
/// The boundary replay ledger and public journal are committed together.
pub(crate) fn handoff_offered(db: &Db<'_>, task: &Task) -> Result<bool> {
    if task.phase != "done" || task.parent_id.is_some() || task.source == "chat" {
        return Ok(false);
    }
    let Ok(definition) = task.workflow_definition() else {
        return Ok(false);
    };
    if !declares_handoff(definition) {
        return Ok(false);
    }
    let version = ending_version(task, "completed");
    let event = Event {
        role: string(definition, "entry")?,
        event: "after_workflow",
        tool: None,
        source: &task.id,
        version: &version,
        status: "completed",
        chain: &[],
    };
    let Some(data) = db
        .scalar::<Value>(
            "SELECT data FROM events WHERE task_id=? AND revision=? AND kind='workflow_hook'
          AND json_valid(data) AND json_extract(data,'$.receipt.handler')='offer_handoff'
          ORDER BY id DESC LIMIT 1",
            params![task.id, task.revision],
        )
        .optional()?
    else {
        return Ok(false);
    };
    if data["phase"] != event.event
        || data["role"] != event.role
        || !event.confirms(definition, "offer_handoff", &data)?
    {
        return Ok(false);
    }
    let ledger = db
        .scalar::<Value>(
            "SELECT value FROM metadata WHERE key=? AND json_valid(value)",
            [format!("workflow:boundary:{}", boundary_id(&event))],
        )
        .optional()?;
    let key = string(&data, "key")?;
    if ledger.as_ref().and_then(|map| map.get(key)) != Some(&data["receipt"])
        || db.get(&task.id)? != *task
    {
        return Ok(false);
    }
    match crate::workflow::publication::current_delivery(db, task) {
        Ok(()) => Ok(true),
        // A missing delivery event revokes the offer. Surface database failures.
        Err(error) if crate::store::optional_read_failed(&error) => Err(error),
        Err(_) => Ok(false),
    }
}

impl Boundary<'_> {
    pub(super) fn dispatch(&self, definition: &Value) -> Result<()> {
        let event = &self.event;
        let id = boundary_id(event);
        // Serialize duplicate deliveries across processes, without holding the task
        // lock or a SQLite transaction across inference or an independent review.
        let _lock = self.rt.store.lock(&id[..32])?;
        let key = format!("workflow:boundary:{id}");
        let saved = self.rt.store.read(|db| {
            self.current(db)?;
            db.meta(&key)
        })?;
        let mut receipts = if saved.is_null() {
            Default::default()
        } else {
            saved
                .as_object()
                .context("Invalid stored workflow boundary")?
                .clone()
        };
        let target = hooks::delegation_target(event.tool, self.context);
        let fields = json!({"role":event.role,"thread_id":self.context["session_id"],"task_id":self.task.id,"run_id":self.run,
            "cwd":self.cwd.to_str(),"call_id":self.context["tool_call_id"],"parent_call_id":self.context["parent_tool_call_id"]});
        let result = hooks::dispatch_with_context(
            definition,
            event,
            Some((self.context, &fields)),
            &mut receipts,
            |call| self.execute(definition, call, &fields),
        );
        self.rt.store.write(|db| {
            self.current(db)?;
            for (call, receipt) in &receipts {
                if saved.get(call) == Some(receipt) {
                    continue;
                }
                let mut data = json!({
                    "key":call, "event":event.event, "phase":self.phase, "role":event.role,
                    "workflow_role":event.role, "status":event.status, "session_id":self.context["session_id"],
                    "tool":event.tool, "tool_call_id":self.context["tool_call_id"],
                    "source":event.source, "version":event.version, "receipt":receipt
                });
                if event.tool.is_some() && let Some(parent) = self.context["parent_tool_call_id"].as_str() {
                    data["parent_tool_call_id"] = json!(parent);
                }
                if let Some(id) = target.filter(|id| definition["roles"][*id].is_object()) {
                    data["target"] = json!(id);
                }
                crate::pi::redact_value(&mut data);
                db.event("workflow_hook", data, Some(self.task), nonempty(self.run))?;
                if receipt["passed"] == false {
                    notify(
                        db, self.task, self.run, &author(event.role, self.phase, self.context),
                        call, event.source, string(receipt, "feedback")?, None,
                    )?;
                }
            }
            if saved.as_object() != Some(&receipts) {
                db.set_meta(&key, &Value::Object(receipts))?;
            }
            Ok(())
        })?;
        match result? {
            Outcome::Continue | Outcome::Waiting => Ok(()),
            Outcome::Revise { feedback } => Err(RevisionRequired(feedback).into()),
        }
    }
}

pub(super) fn plan_current(db: &Db<'_>, task: &Task, plan: i64) -> Result<bool> {
    Ok(db.scalar(
        "SELECT EXISTS(SELECT 1 FROM events p WHERE p.id=? AND p.kind='todo_list_updated'
        AND p.task_id=? AND p.revision=? AND NOT EXISTS(SELECT 1 FROM events n
        WHERE n.task_id=p.task_id AND n.revision=p.revision AND n.kind=p.kind AND n.id>p.id
        AND json_extract(n.data,'$.role') IS json_extract(p.data,'$.role')
        AND json_extract(n.data,'$.work_version') IS json_extract(p.data,'$.work_version')))",
        params![plan, task.id, task.revision],
    )?)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn notify(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    author: &str,
    key: &str,
    source: &str,
    text: &str,
    plan: Option<i64>,
) -> Result<()> {
    db.event(
        "workflow_hook_feedback",
        json!({"key":key,"author":author,"source":source,"plan":plan,
        "work_version":task.data["work_version"],"feedback":crate::redact(text)}),
        Some(task),
        nonempty(run),
    )?;
    Ok(())
}

pub fn feedback(rt: &Runtime, task: &Task, phase: &str, context: &Value) -> Result<Option<Value>> {
    let definition = task_definition(task)?;
    let Some(role) = roles::resolve_in(definition, task, phase, context)? else {
        return Ok(None);
    };
    // Private author feedback can include evidence and internal locations. It
    // must never become part of a public query or a search follow-up prompt.
    if roles::uses_native_search(&definition["roles"][&role]) {
        return Ok(None);
    }
    let author = author(&role, phase, context);
    rt.store.write(|db| {
        let current = db.get(&task.id)?;
        ensure!(current.revision == task.revision && current.generation == task.generation
            && crate::workflow::same_binding(&current, task), StaleTask(task.id.clone()));
        if current.terminal() { return Ok(None); }
        let cursor = format!("workflow:feedback:{}:{}:{author}", task.id, task.revision);
        let last = db.meta(&cursor)?.as_i64().unwrap_or(0);
        let messages: Vec<(i64, Value)> = db.rows(
            "SELECT id,data FROM events WHERE task_id=? AND revision=? AND kind='workflow_hook_feedback'
             AND json_extract(data,'$.author')=? AND id>? ORDER BY id",
            params![task.id, task.revision, author, last], |row| Ok((row.get(0)?, row.get(1)?))
        )?;
        if let Some((id, _)) = messages.last() {
            db.set_meta(&cursor, &json!(id))?;
        }
        let mut notes = vec![];
        for (_, message) in messages {
            if message["work_version"] != task.data["work_version"] { continue; }
            if let Some(plan) = message["plan"].as_i64() && !plan_current(db, task, plan)? { continue; }
            notes.push(json!({"candidate":message["source"],"feedback":message["feedback"]}));
        }
        Ok((!notes.is_empty()).then(|| json!(notes)))
    })
}
