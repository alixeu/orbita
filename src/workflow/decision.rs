//! Durable `request_decision` for a task. Chat shares only the validators and merger.
//!
//! `request` receives `{call_id,args:{questions}}` plus `session_id` from Pi.
//! `answer` accepts a partial array or `{answers:[...]}`. Both return a receipt
//! with `request_id`, `thread_id`, `questions`, `answers` in display order and
//! `waiting` until every header has an answer. Repeating the questions on the
//! resumed thread returns its receipt. `pending` returns null or the first open
//! receipt. With parallel callers it also includes all open receipts in `requests`.
//!
//! On `waiting:true`, Pi stops the turn with `Waiting`. The engine calls `park`
//! instead of recording a failure or running final checks. This records the run,
//! sets phase `waiting` and saves `data.waiting` with kind `decision`, request_ids
//! and resume phase. The last answer requeues that phase, even if it beat `park`.
//! The scheduler releases its permit when the run exits.
//!
//! `decision_requested`, `decision_partial` and `decision_answered` carry full
//! receipts with kind `workflow` and id == request_id. Only the first and last
//! are milestones for external sync. `decision_parked` and `decision_resumed`
//! record task transitions. Formal approvals are independent.

mod validation;
pub(crate) use validation::merge_answers;
pub use validation::{validate_answers, validate_questions};

use std::fmt;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::orchestration::dag;
use crate::store::{Db, StaleTask, Task};
use crate::{Runtime, id, string};

#[derive(Debug)]
pub struct Waiting;

impl fmt::Display for Waiting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Waiting for a user decision.")
    }
}
impl std::error::Error for Waiting {}

// Channels may still hold a pre-park generation. Always read the current state
// in the same transaction that accepts the answer or finishes the run.
fn same_version(saved: &Task, task: &Task) -> bool {
    !saved.terminal()
        && !matches!(saved.phase.as_str(), "completed" | "failed")
        && saved.revision == task.revision
        && super::same_binding(saved, task)
        && saved.data["work_version"] == task.data["work_version"]
        && saved.data["work_state"]["epoch"] == task.data["work_state"]["epoch"]
}

fn current(db: &Db<'_>, task: &Task) -> Result<Task> {
    let saved = db.get(&task.id)?;
    ensure!(same_version(&saved, task), StaleTask(task.id.clone()));
    saved.require_current_workspace()?;
    db.active_parent(&saved)?;
    if saved.parent_id.is_some() {
        db.root_task(&saved)?.require_current_workspace()?;
    }
    Ok(saved)
}

fn running(db: &Db<'_>, task: &Task, run: &str) -> Result<Task> {
    let saved = current(db, task)?;
    ensure!(
        saved.phase != "waiting" && saved.phase == task.phase && db.run_is_current(task, run)?,
        StaleTask(task.id.clone())
    );
    Ok(saved)
}

fn active(db: &Db<'_>, task: &Task) -> Result<Vec<Value>> {
    let wait = &task.data["waiting"];
    let (generation, phase) = if task.phase == "waiting" {
        if wait["kind"] != "decision" {
            return Ok(vec![]);
        }
        (
            wait["generation"]
                .as_i64()
                .context("Missing decision generation.")?,
            string(wait, "resume")?,
        )
    } else {
        (task.generation, task.phase.as_str())
    };
    let batch = db.decision_receipts(task, Some(generation))?;
    ensure!(
        batch.iter().all(|r| r["phase"] == phase),
        "Invalid decision resume phase."
    );
    if task.phase == "waiting" {
        ensure!(
            !batch.is_empty() && wait["request_ids"] == ids(&batch),
            "Missing or stale waiting decision."
        );
    }
    Ok(batch)
}

fn ids(batch: &[Value]) -> Value {
    Value::Array(batch.iter().map(|r| r["request_id"].clone()).collect())
}

/// At engine startup even a fully answered batch may still need to be applied
/// if the process exited after the last answer but before `park` committed.
/// The channel-facing `pending` deliberately hides already answered requests.
pub fn needs_park(rt: &Runtime, task: &Task) -> Result<bool> {
    rt.store.read(|db| {
        let saved = db.get(&task.id)?;
        Ok(saved.phase != "waiting"
            && same_version(&saved, task)
            && saved.generation == task.generation
            && !active(db, &saved)?.is_empty())
    })
}

pub fn pending(rt: &Runtime, task: &Task) -> Result<Value> {
    rt.store.read(|db| pending_in(db, task))
}

/// Read-only status for Telegram and handoff updates. A cached task handle
/// must never expose another revision's question or revive a cancelled task.
pub(crate) fn pending_in(db: &Db<'_>, task: &Task) -> Result<Value> {
    if task.terminal() {
        return Ok(Value::Null);
    }
    let saved = db.get(&task.id)?;
    if !same_version(&saved, task) || crate::workspace::current_root_rejection(&saved) {
        return Ok(Value::Null);
    }
    let mut open = active(db, &saved)?;
    open.retain(|r| r["waiting"] == true);
    let mut first = open.first().cloned().unwrap_or_default();
    if open.len() > 1 {
        first["requests"] = Value::Array(open);
    }
    Ok(first)
}

// A Pi process may get a new session on restart. A delegated thread, however,
// must remain bound to the same task revision, work node and assignment.
fn check_source(db: &Db<'_>, task: &Task, receipt: &Value, run: Option<&str>) -> Result<()> {
    if let Some(id) = receipt["node_id"].as_str() {
        let node = dag::get_node(db, id)?;
        dag::check_assignment(
            db,
            task,
            &node,
            receipt["assignment_generation"].as_u64(),
            run,
            receipt["invocation_id"].as_str(),
        )?;
    } else {
        ensure!(
            receipt["assignment_generation"].is_null(),
            "Missing decision assignment thread."
        );
    }
    Ok(())
}

fn replay(prior: &Value) -> Result<(Value, bool)> {
    if prior["waiting"] == false {
        validate_answers(&prior["questions"], &prior["answers"])
            .context("Invalid saved decision answers.")?;
    }
    Ok((prior.clone(), false))
}

pub fn request(
    rt: &Runtime,
    task: &Task,
    run: &str,
    context: &Value,
    call: &Value,
) -> Result<Value> {
    let questions = &call["args"]["questions"];
    validate_questions(questions)?;
    let call_id = string(call, "call_id")?;
    let session = call
        .get("session_id")
        .unwrap_or(&context["session_id"])
        .as_str()
        .context("Missing decision session_id.")?;
    ensure!(
        !call_id.trim().is_empty() && !session.trim().is_empty(),
        "Missing decision source."
    );
    let node = &context["orch_node_id"];
    let thread = node
        .as_str()
        .or(context["thread_id"].as_str())
        .or(context["role_id"].as_str())
        .unwrap_or(&task.id);
    let generation = context["assignment"]
        .get("assignment_generation")
        .or_else(|| context.get("assignment_generation"))
        .or_else(|| context.get("generation").filter(|_| node.is_string()));
    let (receipt, created) = rt.store.update(&task.id, |db| {
        let task = running(db, task, run)?;
        ensure!(
            !db.pending_guidance(&task)?
                && context["revision"].as_i64().is_none_or(|v| v == task.revision)
                && context["version"].as_i64().is_none_or(|v| v == dag::plan_version(&task)),
            StaleTask(task.id.clone())
        );
        let request = id();
        let history = db.decision_receipts(&task, None)?;
        let receipt = json!({
            "kind":"workflow", "id":request, "request_id":request, "task_id":task.id,
            "revision":task.revision, "generation":task.generation, "phase":task.phase,
            "work_version":task.data["work_version"], "epoch":task.data["work_state"]["epoch"],
            "thread_id":thread, "node_id":node, "assignment_generation":generation,
            "role_id":context["role_id"], "workflow_role":context["workflow_role"], "invocation_id":context["invocation_id"],
            "session_id":session, "run_id":run, "call_id":call_id, "position":history.len(),
            "questions":questions, "answers":[], "waiting":true
        });
        check_source(db, &task, &receipt, Some(run))?;
        let same_source = |prior: &Value| {
            [
                "thread_id",
                "node_id",
                "assignment_generation",
                "role_id",
                "workflow_role",
                "phase",
            ]
            .iter()
            .all(|field| prior[*field] == receipt[*field])
        };
        if let Some(prior) = history
            .iter()
            .rev()
            .find(|r| r["call_id"] == call_id && (r["session_id"] == session || same_source(r)))
        {
            ensure!(
                same_source(prior) && prior["questions"] == *questions,
                "Conflicting request_decision call_id."
            );
            ensure!(
                prior["waiting"] == false || prior["generation"] == task.generation,
                "Expired decision request."
            );
            return replay(prior);
        }
        if let Some(prior) = history.iter().rev().find(|r| same_source(r)) {
            let current = prior["generation"] == task.generation;
            if (current || prior["waiting"] == false)
                && validation::same_questions(&prior["questions"], questions)
            {
                return replay(prior);
            }
            ensure!(
                !current || prior["waiting"] == false,
                "Another decision is pending for this thread."
            );
        }
        db.event(
            "decision_requested",
            receipt.clone(),
            Some(&task),
            Some(run),
        )?;
        Ok((receipt, true))
    })?;
    if created {
        sync(rt, task);
    }
    Ok(receipt)
}

// Wake an already active editor. A question cannot activate a github_sync
// hook. The scheduler can retry this wake from the committed decision event.
pub(crate) fn sync(rt: &Runtime, task: &Task) {
    if let Err(error) = crate::github_editor::wake_editor(rt, task) {
        let _ = rt.store.event(
            "decision_sync_error",
            json!({"error":crate::redact(&format!("{error:#}"))}),
            Some(task),
            None,
        );
    }
}

/// Called for `Waiting` after Pi has stopped. A crash before park may leave
/// requests from an interrupted run of this same task generation.
pub fn park(rt: &Runtime, task: &Task, run: &str) -> Result<Task> {
    rt.store.update(&task.id, |db| {
        let task = running(db, task, run)?;
        let batch = active(db, &task)?;
        ensure!(!batch.is_empty(), "No decision to park.");
        for receipt in &batch {
            if receipt["run_id"] != run {
                let status = db.run_status(&task, string(receipt, "run_id")?)?;
                ensure!(status == "interrupted", "No decision from this execution.");
            }
            check_source(db, &task, receipt, None)?;
        }
        if batch.iter().all(|r| r["waiting"] == false) {
            return resume(db, &task, &batch, Some(run));
        }
        let mut data = task.data.clone();
        data["waiting"] = json!({"kind":"decision", "request_ids":ids(&batch), "resume":task.phase, "generation":task.generation});
        let event = data["waiting"].clone();
        db.transition(&task, "waiting", "decision_parked", data, event, Some(run), 0)
    })
}

fn resume(db: &Db<'_>, task: &Task, batch: &[Value], run: Option<&str>) -> Result<Task> {
    let phase = string(batch.first().context("Missing decision.")?, "phase")?;
    let mut data = task.data.clone();
    data.as_object_mut()
        .context("Invalid task data.")?
        .remove("waiting");
    // Reuse the decision_context path, including review evidence. No approval
    // is inferred from free text or an option label.
    if data["decisions"].is_null() {
        data["decisions"] = json!([]);
    }
    data["decisions"]
        .as_array_mut()
        .context("Invalid task decision history.")?
        .extend_from_slice(batch);
    db.transition(
        task,
        phase,
        "decision_resumed",
        data,
        json!({"request_ids":ids(batch), "phase":phase}),
        run,
        0,
    )
}

pub fn answer(rt: &Runtime, task: &Task, request: &str, answers: &Value) -> Result<Value> {
    let (receipt, completed) = rt
        .store
        .update(&task.id, |db| answer_in(db, task, request, answers))?;
    if completed {
        sync(rt, task);
    }
    Ok(receipt)
}

/// Accept an answer in a channel's write transaction alongside its delivery
/// cursor. Only a newly completed receipt returns `true`. Call `sync` after commit.
pub(crate) fn answer_in(
    db: &Db<'_>,
    task: &Task,
    request: &str,
    answers: &Value,
) -> Result<(Value, bool)> {
    ensure!(
        answers.get("request_id").is_none_or(|id| id == request),
        "Mismatched decision request_id."
    );
    let answers = answers.get("answers").unwrap_or(answers);
    let task = current(db, task)?;
    let mut batch = active(db, &task)?;
    let Some(receipt) = batch.iter_mut().find(|r| r["request_id"] == request) else {
        let prior = db
            .decision_receipts(&task, None)?
            .into_iter()
            .find(|r| r["request_id"] == request && r["waiting"] == false)
            .context("Unknown or expired decision request.")?;
        merge_answers(&prior["questions"], &prior["answers"], answers)?;
        return Ok((prior, false));
    };
    check_source(db, &task, receipt, None)?;
    let merged = merge_answers(&receipt["questions"], &receipt["answers"], answers)?;
    if merged == receipt["answers"] {
        return Ok((receipt.clone(), false));
    }
    let complete = merged.as_array().map(Vec::len) == receipt["questions"].as_array().map(Vec::len);
    receipt["answers"] = merged;
    receipt["waiting"] = json!(!complete);
    let kind = if complete {
        "decision_answered"
    } else {
        "decision_partial"
    };
    db.event(
        kind,
        receipt.clone(),
        Some(&task),
        Some(string(receipt, "run_id")?),
    )?;
    let result = receipt.clone();
    if task.phase == "waiting" && batch.iter().all(|r| r["waiting"] == false) {
        resume(db, &task, &batch, None)?;
    }
    Ok((result, complete))
}

#[cfg(test)]
mod tests;
