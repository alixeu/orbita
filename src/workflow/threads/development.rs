//! Implementation splits are real scheduler tasks (unlike research slots).
//! Follow only the parent's current plan. The existing dev_finding event is the
//! message record for a planner and its separate implementation sessions.
use super::*;
use rusqlite::params;

pub(super) fn family(db: &Db<'_>, task: &Task) -> Result<Vec<Task>> {
    if !task.mode.is_development()
        || (task.parent_id.is_none() && task.data.get("children").is_none())
    {
        return Ok(vec![]);
    }
    let root = db.root_task(task)?;
    let mut family = vec![];
    for entry in db.development_tree(&root)? {
        let member = db.get(string(&entry["node"], "node_id")?)?;
        super::super::task_definition(&member)?;
        ensure!(
            member.data["agent_workflow"] == task.data["agent_workflow"],
            "Mismatched implementation workflow."
        );
        family.push(member);
    }
    ensure!(
        family.iter().any(|t| t.id == task.id),
        StaleTask(task.id.clone())
    );
    Ok(family)
}

// A planner can have both a durable task ID and an already registered
// mailbox root. Resolve the latter only after validating plan membership.
// Never manufacture a work node merely to read a different task.
pub(super) fn registered_root(db: &Db<'_>, member: &Task) -> Result<Option<WorkNode>> {
    let version = if member
        .data
        .get("research_frame")
        .is_some_and(Value::is_object)
    {
        workflow::version(member)?
    } else {
        member.revision
    };
    dag::find_root_node(db, &member.id, member.revision, version)
}

/// An implementation can be owned by one scheduler task and requested by
/// a research thread in that task. Keep the scheduler's checkout tree intact.
pub(super) struct Link {
    pub owner: Task,
    pub requester: WorkNode,
    pub request: WorkNode,
}

pub(super) fn link(db: &Db<'_>, child: &Task) -> Result<Option<Link>> {
    let Some(parent) = &child.parent_id else {
        return Ok(None);
    };
    let owner = db.get(parent)?;
    let Some(requester) =
        crate::orchestration::assignments::implementation::requester(db, &owner, child)?
    else {
        return Ok(None);
    };
    let index = child.data["position"]
        .as_u64()
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| usize::try_from(i).ok())
        .context("Missing implementation position.")?;
    let id = owner.data["research_implementations"][index]
        .as_str()
        .context("Missing request.")?;
    let request = dag::get_node(db, id)?;
    if request.work_state == WorkState::Completed {
        crate::orchestration::assignments::implementation::report(db, &owner, &request)?
            .context("Missing reviewed implementation.")?;
    }
    Ok(Some(Link {
        owner,
        requester,
        request,
    }))
}

pub(super) fn requester(
    db: &Db<'_>,
    task: &Task,
    source: &WorkNode,
    id: &str,
) -> Result<Option<Link>> {
    let id = id.trim();
    if !task.mode.is_development()
        || source.parent_id.is_some()
        || !(id == "parent" || id.starts_with("n_"))
    {
        return Ok(None);
    }
    if let Some(link) = link(db, task)?
        && (id == "parent" || id == link.requester.node_id)
    {
        ensure!(
            family(db, task)?.iter().any(|t| t.id == link.owner.id),
            StaleTask(task.id.clone())
        );
        return Ok(Some(link));
    }
    Ok(None)
}

pub(super) fn member<'a>(db: &Db<'_>, family: &'a [Task], id: &str) -> Result<Option<&'a Task>> {
    if crate::valid_id(id) {
        return Ok(family.iter().find(|member| member.id == id));
    }
    if id.starts_with("n_") {
        for member in family {
            if registered_root(db, member)?
                .is_some_and(|root| root.node_id == id && root.work_state != WorkState::Cancelled)
                || link(db, member)?.is_some_and(|l| l.request.node_id == id)
            {
                return Ok(Some(member));
            }
        }
    }
    Ok(None)
}

pub(super) fn target(
    db: &Db<'_>,
    task: &Task,
    source: &WorkNode,
    id: &str,
) -> Result<Option<Task>> {
    let id = id.trim();
    if !matches!(id, "root" | "parent") && !crate::valid_id(id) && !id.starts_with("n_") {
        return Ok(None);
    }
    let family = family(db, task)?;
    let target = match id {
        "root" => family.first(),
        "parent" if source.parent_id.is_none() => family
            .iter()
            .find(|t| task.parent_id.as_ref() == Some(&t.id)),
        _ => member(db, &family, id)?,
    };
    if let Some(target) = target
        && (target.id != task.id
            || (id == task.id || id.starts_with("n_"))
                && link(db, task)?.is_some_and(|l| id == task.id || l.request.node_id == id))
    {
        return Ok(Some(target.clone()));
    }
    Ok(None)
}

pub(super) fn describe(task: &Task) -> Value {
    let data = &task.data;
    let status = match task.phase.as_str() {
        "children" | "waiting" | "blocked" => "waiting",
        "done" => "completed",
        "queued" => "pending",
        "cancelled" | "failed" => &task.phase,
        _ => "running",
    };
    let role = data
        .get("workflow_role")
        .unwrap_or(&data["agent_workflow"]["definition"]["entry"]);
    json!({"thread_id":task.id,"task_id":task.id,"parent_id":task.parent_id,"revision":task.revision,"generation":task.generation,
        "role":role,"title":task.spec["title"],"phase":task.phase,"status":status})
}

pub(super) fn implementation(db: &Db<'_>, owner: &Task, id: &str) -> Result<Option<(Task, Link)>> {
    let Some(index) = owner
        .data
        .get("research_implementations")
        .and_then(Value::as_array)
        .and_then(|ids| ids.iter().position(|v| v == id))
    else {
        return Ok(None);
    };
    let child = db.get(
        owner
            .data
            .get("children")
            .and_then(|ids| ids[index].as_str())
            .context("Missing implementation.")?,
    )?;
    if child.phase == "cancelled" {
        return Ok(None);
    }
    let link = link(db, &child)?.context("Missing implementation request.")?;
    ensure!(
        link.owner.id == owner.id && link.request.node_id == id,
        "Stale implementation request."
    );
    Ok(Some((child, link)))
}

pub(crate) fn session(db: &Db<'_>, task: &Task) -> Result<Option<String>> {
    sessions::latest(db, task, registered_root(db, task)?.as_ref())
}

pub(super) fn identity(db: &Db<'_>, task: &Task, out: &mut Value) -> Result<()> {
    if let Some(link) = link(db, task)? {
        out["parent_id"] = json!(sessions::thread(db, &link.owner, &link.requester)?);
        out["thread_id"] = json!(link.request.node_id);
        out["node_id"] = json!(link.request.node_id);
        out["task_id"] = json!(task.id);
        out["title"] = task.spec["title"].clone();
        out["role"] = task
            .data
            .get("workflow_role")
            .cloned()
            .unwrap_or(Value::Null);
    } else if let Some(parent) = &task.parent_id
        && let Some(id) = session(db, &db.get(parent)?)?
    {
        out["parent_id"] = json!(id);
    }
    if let Some(id) = session(db, task)? {
        out["thread_id"] = json!(id);
    }
    Ok(())
}

pub(super) fn status(db: &Db<'_>, task: &Task) -> Result<Value> {
    let data = &task.data;
    let mut out = describe(task);
    out["children"] = data.get("children").cloned().unwrap_or_else(|| json!([]));
    out["waiting_for"] = data.get("waiting").unwrap_or(&data["active_child"]).clone();
    out["reason"] = data["block"]["reason"].clone();
    if task.phase == "done" {
        out["result"] = json!({"summary":data["review"].get("summary").unwrap_or(&data["summary"]),"candidate":data["candidate"],"branch":task.branch,"version":task.revision});
    }
    identity(db, task, &mut out)?;
    Ok(out)
}

/// Serial implementation tasks do not share a mailbox DAG. The existing
/// dev_finding remains queued until it actually enters the owner's prompt.
pub(crate) fn development_inbox(db: &Db<'_>, task: &Task) -> Result<Vec<Value>> {
    if !task.mode.is_development() || !matches!(task.phase.as_str(), "plan" | "implement") {
        return Ok(vec![]);
    }
    let live = live_task(db, task)?;
    let mut inbox = history::findings(db, &live, i64::MAX)?
        .into_iter()
        .filter(|(_, row)| {
            row["recipient"] == live.id
                && row["delivery_state"] == "queued"
                && row["request_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("workflow:"))
        })
        .map(|(id, row)| {
            json!({"message_id":id,"sender":row["sender"],"recipient":live.id,
            "message":row["text"],"delivery_state":"queued","source_task":row["source_task"]})
        })
        .collect::<Vec<_>>();
    if let Some(Link {
        owner,
        requester,
        request,
    }) = link(db, &live)?
        && request.work_state == WorkState::WaitingForParent
    {
        inbox.extend(db.column::<Value>(
            "SELECT json_object('message_id',id,'sender',sender_id,'recipient',recipient_id,'message',body,
                'reply_to',reply_to_id,'delivery_state','queued','source_task',root_task_id,'mailbox',json('true'))
            FROM work_messages WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
              AND sender_id=?4 AND sender_generation=?5 AND recipient_id=?6 AND recipient_generation=?7
              AND delivery_state IN ('saved','queued','deferred') AND observed_session_id IS NULL
              AND kind IN ('reply','guidance') AND delivery_mode='queue' AND dedupe_key LIKE '%:req:workflow-implementation-reply:%'
            ORDER BY id",
            params![owner.id, owner.revision, request.plan_version, requester.node_id,
                requester.generation, request.node_id, request.generation],
        )?);
    }
    Ok(inbox)
}

pub(crate) fn observe_development(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    session: &str,
    context: &Value,
) -> Result<()> {
    let Some(rows) = context
        .get("untrusted_development_messages")
        .and_then(Value::as_array)
    else {
        return Ok(());
    };
    ensure!(
        !session.trim().is_empty()
            && db.run_is_current(task, run)?
            && context["orch_node_id"].is_null(),
        StaleTask(task.id.clone())
    );
    let mut mailbox_ids = vec![];
    for item in development_inbox(db, task)? {
        if !rows.contains(&item) {
            continue;
        }
        if item["mailbox"] == true {
            mailbox_ids.push(item["message_id"].as_i64().context("Invalid reply ID.")?);
        } else {
            db.event(
                "workflow_development_observed",
                json!({"message_id":item["message_id"],"session_id":session}),
                Some(task),
                Some(run),
            )?;
        }
    }
    if !mailbox_ids.is_empty() {
        let owner = db
            .active_parent(task)?
            .context("Missing active implementation owner.")?;
        // The implementation's run was verified above. Its owner is suspended.
        mailbox::record_prompt_entry(db, &owner, None, session, &mailbox_ids)?;
    }
    Ok(())
}

pub(super) fn read(
    db: &Db<'_>,
    task: &Task,
    args: &Value,
    session: Option<&str>,
    hook: bool,
) -> Result<Value> {
    if args["view"] == "result"
        && let Some(link) = link(db, task)?
    {
        let view = crate::patch(args, json!({"thread_id":link.request.node_id}));
        let mut out = history::read_local(db, &link.owner, &link.requester, &view, None, hook)?;
        identity(db, task, &mut out)?;
        out["source"]["thread_id"] = out["thread_id"].clone();
        out["source"]["session_id"] = json!(session);
        if out["result"]["thread_id"].is_string() {
            out["result"]["thread_id"] = out["thread_id"].clone();
        }
        return Ok(out);
    }
    if let Some(root) = registered_root(db, task)?
        && (args["view"] != "result" || root.result.is_some())
    {
        let view = crate::patch(args, json!({"thread_id":root.node_id}));
        let mut out = history::read_local(db, task, &root, &view, session, hook)?;
        out["node_id"] = json!(root.node_id);
        out["parent_id"] = json!(task.parent_id);
        identity(db, task, &mut out)?;
        if let Some(id) = session {
            out["thread_id"] = json!(id);
        }
        return Ok(out);
    }
    let mut out = status(db, task)?;
    let pinned = session.filter(|id| hook || out["thread_id"] != *id);
    out["view"] = args["view"].clone();
    if let Some(id) = session {
        out["thread_id"] = json!(id);
    }
    out["source"] = json!({"thread_id":out["thread_id"],"session_id":session,"task_id":task.id,"revision":task.revision});
    out["next_offset"] = Value::Null;
    match string(args, "view")? {
        "todos" => history::todos(
            db,
            task,
            &task.id,
            task.data
                .get("work_version")
                .and_then(Value::as_i64)
                .unwrap_or(task.revision),
            0,
            args,
            &mut out,
        )?,
        "messages" => history::messages_page(db, task, None, pinned, args, &mut out)?,
        "result" => {
            ensure!(
                args.get("version").is_none_or(|v| *v == task.revision),
                "Unknown development result version."
            );
            out["version"] = json!(task.revision);
        }
        _ => bail!("Invalid thread view."),
    }
    Ok(out)
}
