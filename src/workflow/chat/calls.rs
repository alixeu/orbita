//! Chat tool receipts and their mutations share one SQLite transaction. No lock
//! or transaction is held on behalf of a tool while its assistant runs.
use super::*;
use crate::workflow::tools;

pub(super) struct Dispatch {
    pub value: Value,
    pub start: Option<String>,
}

pub(super) fn status(db: &Db<'_>, caller: &Thread, task_id: &str) -> Result<Value> {
    let task = db.get(task_id)?;
    ensure!(task.id == task_id, "Mismatched chat task.");
    describe(db, caller, &task)
}

fn describe(db: &Db<'_>, caller: &Thread, task: &Task) -> Result<Value> {
    describe_with_states(db, caller, task, |child| child.child_states(db))
}

pub(super) fn describe_with_states(
    db: &Db<'_>,
    caller: &Thread,
    task: &Task,
    states: impl FnOnce(&Thread) -> Result<Vec<(String, bool)>>,
) -> Result<Value> {
    ensure!(task.source == "chat", "Unknown chat task.");
    let child = caller.related(db, string(&task.data, "thread_id")?)?;
    ensure!(
        child.task_id.as_deref() == Some(&task.id),
        "Mismatched chat task."
    );
    let states = states(&child)?;
    let children: Vec<_> = states.iter().map(|(id, _)| id).collect();
    let pending: Vec<_> = states
        .iter()
        .filter_map(|(id, active)| active.then_some(id))
        .collect();
    let reason = match task.phase.as_str() {
        "waiting" if child.decision.is_some() => json!("decision"),
        "waiting" if !pending.is_empty() => json!("children"),
        _ => task.data["reason"].clone(),
    };
    let mut status = json!({"task_id":task.id,"thread_id":child.thread_id,"status":task.phase,
        "source_thread":task.data.get("source_thread"),"parent_id":task.parent_id,"task":task.spec["task"],
        "title":task.spec["title"],"children":children,"decision":child.decision,"result":task.data.get("result"),
        "reason":reason,"waiting_for":pending});
    if let Some(member) = child.member {
        if member.direct {
            status["direct"] = json!(true);
            status["source_message"] = json!(string(&task.data, "call_id")?);
        }
        status["role"] = json!(member.id);
        status["role_name"] = json!(member.name);
    }
    Ok(status)
}

pub(super) fn notify(db: &Db<'_>, task_id: &str, direct: bool) -> Result<Value> {
    let task = db.get(task_id)?;
    let mut parent = Thread::load(db, string(&task.data, "source_thread")?)?;
    let status = describe(db, &parent, &task)?;
    let from = &status["thread_id"];
    let text = status["result"]["text"]
        .as_str()
        .or_else(|| status["reason"].as_str())
        .unwrap_or(&task.phase);
    if status["direct"] == true {
        // The operator receives the report in history. There is no parent Pi call to wake.
        parent.event(
            db,
            "chat_message",
            json!({"message_id":id(),"role":"agent","text":text,"from":from,"task":status}),
        )?;
        return Ok(status);
    }
    // The model may already have sent its final text as a progress message.
    // The inbox drains from the front. Its last match is also the last
    // match in history, even if Pi already consumed earlier copies.
    if task.phase == "completed"
        && let Some(run) = status["result"]["run_id"].as_str()
        && let Some(sent) = parent.inbox.iter_mut().rfind(|m| {
            m["task"].is_null() && &m["from"] == from && m["source_run"] == run && m["text"] == text
        })
    {
        let source = string(&status, "thread_id")?;
        let id = string(sent, "message_id")?;
        db.set_meta(
            &format!("chat_report:{}:{source}:{run}:{id}", parent.thread_id),
            &report_receipt(task_id, &parent.thread_id, source, run),
        )?;
        sent["task"] = status.clone();
    } else {
        parent.message(db, "agent", text, json!({"from":from,"task":status}))?;
    }
    if direct {
        receipt(db, &parent, string(&task.data, "call_id")?, &status)?;
    }
    parent.save(db)?;
    Ok(status)
}

fn update(thread: &mut Thread, args: &Value) -> Result<Value> {
    let items = args["plan"].as_array().context("Expected a plan array.")?;
    let todos: Vec<_> = items
        .iter()
        .map(|item| json!({"text":item["step"],"status":item["status"]}))
        .collect();
    let normalized = crate::store::normalize_todo_list(&json!(todos))
        .context("Invalid plan. Use 1–50 steps and at most one in_progress step.")?;
    let plan: Vec<_> = crate::array_items(&normalized)
        .map(|item| json!({"step":item["text"],"status":item["status"]}))
        .collect();
    if plan != thread.plan {
        thread.plan = plan;
        thread.version += 1;
    }
    Ok(json!({"version":thread.version,"plan":thread.plan}))
}

fn key(thread: &str, generation: Option<i64>, call: &str) -> String {
    match generation {
        Some(generation) => format!("chat_task_call:{thread}:{generation}:{call}"),
        None => format!("chat_call:{thread}:{call}"),
    }
}

pub(super) fn receipt(db: &Db<'_>, thread: &Thread, call: &str, value: &Value) -> Result<()> {
    // The caller owns the receipt, even when the result describes a child.
    // A waiting caller has already cleared its active generation.
    let generation = match &thread.task_id {
        Some(id) => Some(db.get(id)?.generation),
        None => None,
    };
    let key = key(&thread.thread_id, generation, call);
    let mut saved = db.meta(&key)?;
    let prior = &saved["value"];
    let matches = match saved["name"].as_str() {
        Some("request_decision") => {
            prior["waiting"] == true
                && prior["request_id"].is_string()
                && [
                    "request_id",
                    "run_id",
                    "thread_id",
                    "task_id",
                    "generation",
                    "revision",
                    "questions",
                ]
                .iter()
                .all(|&key| prior[key] == value[key])
        }
        Some("delegate_task") => {
            prior["task_id"].is_string()
                && prior["task_id"] == value["task_id"]
                && prior["thread_id"] == value["thread_id"]
        }
        _ => false,
    };
    ensure!(matches, "Missing or mismatched tool receipt.");
    saved["value"] = value.clone();
    db.set_meta(&key, &saved)
}

// A committed receipt can precede delivery to Pi. Keep the exact report
// recoverable until this caller settles.
pub(super) fn settle_wait(
    db: &Db<'_>,
    thread: &str,
    run: &str,
    call: &Value,
    delegation: &Value,
) -> Result<Value> {
    let mut state = Thread::for_run(db, thread, run)?;
    let value = status(db, &state, string(delegation, "task_id")?)?;
    let child = &delegation["thread_id"];
    if let Some(report) = state
        .inbox
        .iter_mut()
        .rev()
        .find(|m| &m["from"] == child && m["task"] == value)
    {
        report["wait_run"] = json!(run);
        state.save(db)?;
    }
    receipt(db, &state, string(call, "call_id")?, &value)?;
    Ok(value)
}

pub(super) fn dispatch(
    repo: &Path,
    db: &Db<'_>,
    thread_id: &str,
    run: &str,
    call: &Value,
) -> Result<Dispatch> {
    let mut thread = Thread::for_run(db, thread_id, run)?;
    if let Some(model) = crate::nonempty_text(&call["model"]) {
        thread.model = Some(model.into());
    }
    let call_id = text(call, "call_id")?;
    let name = text(call, "name")?;
    let allows = |name: &str| {
        thread
            .member
            .as_ref()
            .is_none_or(|member| member.allows(name))
    };
    ensure!(allows(name), "Tool unavailable for this assistant: {name}.");
    let args = &call["args"];
    ensure!(args.is_object(), "Expected tool arguments.");
    let key = key(thread_id, thread.active_generation, call_id);
    let saved = db.meta(&key)?;
    if !saved.is_null() {
        ensure!(
            saved["name"] == name && saved["args"] == *args && saved["value"].is_object(),
            "Conflicting replay of {call_id}."
        );
        // A team can change between turns. Only this pure discovery call
        // recomputes its result after checking the original arguments.
        if name != "orchestrator_capabilities" {
            return Ok(Dispatch {
                value: saved["value"].clone(),
                start: None,
            });
        }
    }
    let mut start = None;
    let value = match name {
        "orchestrator_capabilities" => {
            let roles = thread.team.as_ref().map(Team::roster).unwrap_or_default();
            let names: Vec<_> = crate::pi::NATIVE_TOOLS
                .into_iter()
                .map(str::to_owned)
                .chain(tools::names())
                .filter(|name| allows(name))
                .collect();
            let mut info = json!({"roles":roles,"thread_id":thread_id,"models":thread.model.iter().collect::<Vec<_>>(),
            "tools":names});
            if allows("delegate_task") {
                info["delegation"] =
                    json!({"tool":"delegate_task","role_required":false,"references":true});
            }
            info
        }
        "delegate_task" => {
            let result = thread.delegate(repo, db, call_id, args)?;
            start = Some(string(&result, "thread_id")?.to_owned());
            result
        }
        "task_status" => status(db, &thread, text(args, "task_id")?)?,
        "task_cancel" => thread.cancel(db, args)?,
        "thread_list" => thread.list(db, args)?,
        "thread_read" => thread.read(db, args)?,
        "thread_send" => thread.send(db, args)?,
        "update_plan" => update(&mut thread, args)?,
        "request_decision" => {
            decision::validate_questions(&args["questions"])?;
            ensure!(thread.decision.is_none(), "A decision is already pending.");
            let request = json!({"waiting":true,"request_id":id(),"thread_id":thread_id,"run_id":run,
                "task_id":thread.task_id,"revision":thread.task_id.as_deref().map(|id|db.get(id)).transpose()?.map(|task|task.revision),
                "generation":thread.active_generation,"call_id":call_id,"questions":args["questions"],"answers":[]});
            thread.decision = Some(request.clone());
            request
        }
        _ => bail!("Unknown chat tool {name}."),
    };
    thread.event(
        db,
        "chat_tool",
        json!({"call_id":call_id,"parent_call_id":call["parentToolCallId"],"session_id":call["session_id"],"name":name,"args":args,"result":value}),
    )?;
    thread.save(db)?;
    db.set_meta(&key, &json!({"name":name,"args":args,"value":value}))?;
    Ok(Dispatch { value, start })
}
