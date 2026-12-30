//! Workflow threads are the existing work nodes. The mailbox owns delivery and
//! wake-up state, and the event log owns immutable tool and result receipts.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::orchestration::{
    dag, mailbox,
    model::{Domain, NodePolicy, WorkNode, WorkState},
    records, workflow,
};
use crate::store::{Db, StaleTask, Task};
use crate::{Runtime, redact, string};

mod development;
pub(crate) mod history;
mod messages;
pub(crate) mod operator;
pub(crate) mod sessions;
#[cfg(test)]
mod tests;

pub(crate) use development::{development_inbox, observe_development, session as task_session};
#[cfg(test)]
pub(super) use messages::notify_fixture;
pub(crate) use messages::result_locators;
pub(crate) use messages::{return_implementation, return_submission};

/// A slot key identifies a scheduler participant, not its workflow role.
pub(crate) fn workflow_role(db: &Db<'_>, task: &Task, node: &WorkNode) -> Result<Option<String>> {
    history::role(db, task, node, None)
}

fn live_task(db: &Db<'_>, task: &Task) -> Result<Task> {
    let live = db.get(&task.id)?;
    super::task_definition(&live)?;
    ensure!(
        live.generation == task.generation
            && live.revision == task.revision
            && live.phase == task.phase
            && live.data.get("agent_workflow") == task.data.get("agent_workflow")
            && live.data.get("agent_workflow_digest") == task.data.get("agent_workflow_digest")
            && live.data.get("work_version") == task.data.get("work_version")
            && live.data.get("work_state") == task.data.get("work_state"),
        StaleTask(task.id.clone())
    );
    Ok(live)
}

fn current(db: &Db<'_>, task: &Task, run: &str) -> Result<Task> {
    let live = live_task(db, task)?;
    ensure!(
        db.run_is_current(task, run)? && !live.terminal() && !db.pending_guidance(&live)?,
        StaleTask(task.id.clone())
    );
    db.active_parent(&live)?;
    if live.mode.is_brainstorming() || live.data["research_frame"].is_object() {
        workflow::version(&live)?;
    }
    Ok(live)
}

fn root(db: &Db<'_>, task: &Task, run: &str) -> Result<WorkNode> {
    dag::ensure_root_node(
        db,
        task,
        dag::plan_version(task),
        Domain::Research,
        task.spec["title"].as_str().unwrap_or("Workflow"),
        task.spec["objective"].as_str().unwrap_or_default(),
        NodePolicy::research_root(false),
        Some(run),
    )
}

fn caller(db: &Db<'_>, task: &Task, run: &str, context: &Value) -> Result<WorkNode> {
    let node = if let Some(id) = context.get("orch_node_id").filter(|id| !id.is_null()) {
        dag::get_node(db, id.as_str().context("Invalid orch_node_id.")?)?
    } else {
        ensure!(
            context["assignment"]["assignment_generation"].is_null()
                && context["assignment_generation"].is_null(),
            "Missing assignment thread."
        );
        root(db, task, run)?
    };
    let generation = context["assignment"]
        .get("assignment_generation")
        .or_else(|| context.get("assignment_generation"))
        .or_else(|| context.get("generation"))
        .and_then(Value::as_u64);
    dag::check_assignment(
        db,
        task,
        &node,
        generation,
        Some(run),
        context["invocation_id"].as_str(),
    )?;
    Ok(node)
}

fn resolve(db: &Db<'_>, task: &Task, source: &WorkNode, id: &str) -> Result<WorkNode> {
    let node = match id.trim() {
        "parent" => dag::get_node(
            db,
            source
                .parent_id
                .as_deref()
                .context("Root thread has no parent.")?,
        )?,
        id if id == "root" || id == task.id => {
            dag::find_root_node(db, &task.id, task.revision, source.plan_version)?
                .context("Missing root thread.")?
        }
        id => dag::resolve_node(db, &task.id, task.revision, source.plan_version, None, id)?
            .with_context(|| format!("Unknown workflow thread {id:?}."))?,
    };
    ensure!(
        node.root_task_id == task.id
            && node.task_revision == task.revision
            && node.plan_version == source.plan_version,
        "Thread is outside this task version."
    );
    Ok(node)
}

/// Resolve the frozen role and enqueue against the same live assignment in one transaction.
pub(super) fn hook_send(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    context: &Value,
    role: &str,
    call: &super::hooks::Call<'_>,
    message: &str,
) -> Result<Value> {
    use crate::orchestration::{
        mailbox::SendMessageRequest,
        model::{DeliveryMode, MessageKind},
    };
    let task = current(db, task, run)?;
    let source = caller(db, &task, run, context)?;
    let session =
        crate::nonempty_text(&context["session_id"]).context("Missing hook source session")?;
    let active: Option<String> = db.scalar(
        "SELECT active_session_id FROM work_nodes WHERE node_id=?",
        [&source.node_id],
    )?;
    let handle = sessions::handle(db, &task, session, false)?;
    let expected = if source.parent_id.is_none() {
        &task.id
    } else {
        &source.node_id
    };
    let launched: bool = db.scalar(
        "SELECT EXISTS(SELECT 1 FROM events WHERE task_id=?1 AND revision=?2 AND run_id=?3
         AND kind='pi_session' AND data->>'session_id'=?4 AND data->>'workflow_role'=?5)",
        rusqlite::params![task.id, task.revision, run, session, role],
    )?;
    ensure!(
        launched
            && handle.as_ref() == Some(expected)
            && active.as_deref().is_none_or(|id| id == session)
            && !source.work_state.is_terminal()
            && workflow_role(db, &task, &source)?.as_deref() == Some(role),
        "Stale hook source assignment"
    );
    let recipient = string(call.declaration, "recipient")?;
    let key = records::canonical_digest(&json!(["hook", call.key]));
    let digest = records::canonical_digest(&json!([
        source.node_id,
        source.generation,
        session,
        recipient,
        message
    ]));
    if let Some(prior) = history::receipt(db, &task, "workflow_thread_tool", &key)? {
        ensure!(prior["digest"] == digest, "Conflicting hook delivery");
        return Ok(prior["response"].clone());
    }
    let rows = history::list(db, &task, &source, &json!({"role":recipient,"limit":100}))?;
    ensure!(rows["next_offset"].is_null(), "Ambiguous hook recipient");
    let mut candidates = crate::array_items(&rows["threads"]).filter(|row| {
        row["root_task_id"] == task.id
            && row["role"] == recipient
            && row["node_id"] != source.node_id
            && !matches!(
                row["work_state"].as_str(),
                Some("completed" | "failed" | "cancelled")
            )
    });
    let row = candidates
        .next()
        .context("No active thread for hook recipient")?;
    ensure!(candidates.next().is_none(), "Ambiguous hook recipient");
    let target = dag::get_node(db, string(row, "node_id")?)?;
    ensure!(
        !target.work_state.is_terminal()
            && target.plan_version == source.plan_version
            && target.root_task_id == task.id
            && target.task_revision == task.revision
            && workflow_role(db, &task, &target)?.as_deref() == Some(recipient),
        "Stale hook recipient"
    );
    if let Some(id) = sessions::latest(db, &task, Some(&target))? {
        let expected = if target.parent_id.is_none() {
            &task.id
        } else {
            &target.node_id
        };
        ensure!(
            sessions::handle(db, &task, &id, false)?.as_ref() == Some(expected),
            "Ambiguous hook destination session"
        );
    }
    let request = SendMessageRequest {
        to: target.node_id.clone(),
        kind: MessageKind::Finding,
        delivery: DeliveryMode::Queue,
        message: message.to_owned(),
        evidence_refs: vec![],
        reply_to: None,
        ref_message_ids: vec![],
        request_id: Some(format!("workflow:{key}")),
    };
    let sent = mailbox::send_message(
        db,
        &task,
        Some(run),
        &source.node_id,
        source.generation,
        Some(session),
        &request,
    )?;
    ensure!(
        sent.recipient_id == target.node_id,
        "Hook recipient changed"
    );
    let response = json!({"to":row["thread_id"],"message_id":sent.message_id,"delivery":"queued","generation":target.generation});
    db.event("workflow_thread_tool",json!({"key":key,"digest":digest,"name":"thread_send","node_id":source.node_id,"generation":source.generation,"session_id":session,"response":response,"hook_key":call.key}),Some(&task),Some(run))?;
    Ok(response)
}

pub(super) fn call(
    rt: &Runtime,
    task: &Task,
    run: &str,
    phase: &str,
    context: &Value,
    call: &Value,
) -> Result<Value> {
    let args = &call["args"];
    let name = string(call, "name")?;
    let read = |db: &Db<'_>, source: &WorkNode| match name {
        "thread_list" => history::list(db, task, source, args),
        "thread_read" => {
            let id = string(args, "thread_id")?;
            if crate::valid_id(id)
                && db
                    .root_task(task)?
                    .data
                    .get("workflow_source_thread")
                    .is_some_and(|v| v == id)
            {
                let history = super::handoff::source(rt, task, id)?;
                history::source_view(&history, args)
            } else {
                history::read_scoped(db, task, source, args, phase == "hook_agent")
            }
        }
        "task_status" => {
            let id = string(args, "task_id")?;
            let handle = sessions::handle(db, task, id, false)?;
            let id = handle.as_deref().unwrap_or(id);
            if let Some(link) = development::requester(db, task, source, id)? {
                history::status(db, &link.owner, &link.requester)
            } else if let Some(target) = development::target(db, task, source, id)? {
                development::status(db, &target)
            } else {
                history::status(db, task, &resolve(db, task, source, id)?)
            }
        }
        _ => bail!("Unknown read operation {name:?}."),
    };
    if phase == "hook_agent" && matches!(name, "thread_read" | "thread_list" | "task_status") {
        return rt
            .store
            .read(|db| read(db, &history::hook_reader(db, task, run, context, call)?));
    }
    rt.store.write(|db| {
        let task = current(db, task, run)?;
        let source = if phase == "hook_agent" {
            history::hook_reader(db, &task, run, context, call)?
        } else {
            caller(db, &task, run, context)?
        };
        match name {
            "thread_list" | "thread_read" | "task_status" => read(db, &source),
            "thread_send" | "task_cancel" => {
                let request = string(call, "call_id")?.trim();
                let session = string(call, "session_id")?.trim();
                ensure!(
                    !request.is_empty() && !session.is_empty(),
                    "Missing workflow call or session ID."
                );
                let key = records::canonical_digest(&json!([
                    source.plan_version,
                    source.node_id,
                    source.generation,
                    session,
                    request
                ]));
                let digest = records::canonical_digest(&json!([name, args]));
                if let Some(prior) = history::receipt(db, &task, "workflow_thread_tool", &key)? {
                    ensure!(prior["digest"] == digest, "Conflicting workflow call ID.");
                    return Ok(prior["response"].clone());
                }
                let response = if name == "thread_send" {
                    messages::send(db, &task, run, &source, session, &key, args)?
                } else {
                    let id = string(args, "task_id")?;
                    let handle = sessions::handle(db, &task, id, false)?;
                    let target = resolve(db, &task, &source, handle.as_deref().unwrap_or(id))?;
                    cancel(db, &task, run, &source, &target, string(args, "reason")?)?
                };
                db.event(
                    "workflow_thread_tool",
                    json!({"key":key,"digest":digest,"name":name,"node_id":source.node_id,
                    "generation":source.generation,"session_id":session,"response":response}),
                    Some(&task),
                    Some(run),
                )?;
                Ok(response)
            }
            _ => bail!("Unknown thread operation {name:?}."),
        }
    })
}

fn cancel(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    source: &WorkNode,
    target: &WorkNode,
    reason: &str,
) -> Result<Value> {
    ensure!(
        redact(reason) == reason && !reason.trim().is_empty(),
        "Provide a reason without sensitive tokens."
    );
    let mut seen = std::collections::HashSet::new();
    let mut parent = target.parent_id.clone();
    while parent.as_deref() != Some(&source.node_id) {
        let id = parent.context("Only a delegated descendant can be cancelled.")?;
        ensure!(seen.insert(id.clone()), "Cycle in workflow ancestry.");
        parent = dag::get_node(db, &id)?.parent_id;
    }
    let mut cancelled = Vec::new();
    seen.clear();
    let mut stack = vec![target.clone()];
    while let Some(node) = stack.pop() {
        ensure!(
            node.root_task_id == task.id
                && node.task_revision == task.revision
                && node.plan_version == source.plan_version,
            "Inconsistent descendant ownership."
        );
        ensure!(
            seen.insert(node.node_id.clone()),
            "Cycle in workflow subtree."
        );
        stack.extend(dag::direct_children(db, &node.node_id)?);
        if node.work_state.is_terminal() {
            continue;
        }
        dag::cancel_workflow_node(db, task, run, &node, reason)?;
        cancelled.push(node.node_id);
    }
    Ok(
        json!({"task_id":target.node_id,"status":dag::get_node(db,&target.node_id)?.work_state.as_str(),"cancelled":cancelled,"reason":reason}),
    )
}
