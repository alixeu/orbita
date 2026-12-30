//! Thread receipts, development findings and public history. Thread reads never
//! open raw Pi recordings, which can contain hidden instructions and thought blocks.
use super::*;
use rusqlite::{OptionalExtension, params};

pub(super) fn receipt(db: &Db<'_>, task: &Task, kind: &str, key: &str) -> Result<Option<Value>> {
    Ok(db
        .scalar(
            "SELECT data FROM events WHERE task_id=?1 AND revision=?2
         AND kind=?3 AND json_extract(data,'$.key')=?4 LIMIT 1",
            params![task.id, task.revision, kind, key],
        )
        .optional()?)
}

/// A registered asynchronous reviewer can still read its frozen source after
/// the source run was recorded. This path has no access to a writable DB.
pub(super) fn hook_reader(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    context: &Value,
    call: &Value,
) -> Result<WorkNode> {
    let live = live_task(db, task)?;
    let session = string(call, "session_id")?;
    let id = string(context, "orch_node_id")?;
    ensure!(
        live.phase != "cancelled"
            && context["session_id"] == session
            && !db.pending_guidance(&live)?,
        StaleTask(task.id.clone())
    );
    if !live.terminal() {
        db.active_parent(&live)?;
    }
    let registered: bool = db.scalar(
        "SELECT EXISTS(SELECT 1 FROM work_nodes n JOIN events e
        ON e.task_id=n.root_task_id AND e.revision=n.task_revision
        WHERE n.node_id=?1 AND n.active_session_id=?2 AND n.work_state='working' AND n.active_run_id IS ?3
        AND e.kind='workflow_hook_agent_started' AND json_extract(e.data,'$.thread_id')=n.node_id
        AND json_extract(e.data,'$.session_id')=n.active_session_id AND json_extract(e.data,'$.generation')=?4
        AND e.run_id IS ?3 AND ((?3 IS NULL AND ?5) OR EXISTS(SELECT 1 FROM runs r WHERE r.id=?3
            AND r.task_id=n.root_task_id AND r.revision=n.task_revision AND r.status IN ('running','recorded'))))",
        params![id, session, (!run.is_empty()).then_some(run), live.generation, live.terminal()],
    )?;
    ensure!(registered, StaleTask(task.id.clone()));
    caller(db, &live, run, context)
}

fn bounds(args: &Value, default: usize, max: usize) -> Result<(usize, usize)> {
    let offset = usize::try_from(args["offset"].as_u64().unwrap_or_default())?;
    let limit = usize::try_from(args["limit"].as_u64().unwrap_or(default as u64))?;
    ensure!((1..=max).contains(&limit), "Limit must be 1 to {max}.");
    Ok((offset, limit))
}

fn page(out: &mut Value, field: &str, items: Vec<Value>, args: &Value) -> Result<()> {
    let (start, limit) = bounds(args, 50, 100)?;
    let total = items.len();
    ensure!(start <= total, "Offset exceeds {total} items.");
    out["total"] = json!(total);
    out["offset"] = json!(start);
    out["next_offset"] = json!((start + limit < total).then_some(start + limit));
    out[field] = Value::Array(items.into_iter().skip(start).take(limit).collect());
    Ok(())
}

pub(crate) fn analyst<'a>(task: &'a Task, node: &WorkNode) -> Option<&'a Value> {
    let index = node
        .node_key
        .as_deref()?
        .strip_prefix("analyst-")?
        .parse::<usize>()
        .ok()?;
    Some(&task.data.get("research_frame").unwrap_or(&Value::Null)["analysts"][index])
}

pub(crate) fn role(
    db: &Db<'_>,
    task: &Task,
    node: &WorkNode,
    nested: Option<&Value>,
) -> Result<Option<String>> {
    ensure!(
        node.root_task_id == task.id && node.task_revision == task.revision,
        "Unrelated workflow thread."
    );
    let definition = super::super::task_definition(task)?;
    if node.parent_id.is_none() {
        let role = task
            .data
            .get("workflow_role")
            .unwrap_or(&definition["entry"]);
        return Ok(role.as_str().map(str::to_owned));
    }
    let stored;
    let assignment = if let Some(analyst) = analyst(task, node) {
        analyst
    } else if let Some(nested) = nested {
        &nested["assignment"]
    } else {
        stored = dag::assignment(db, node)?;
        &stored["assignment"]
    };
    if let Some(binding) = assignment.get("workflow_role") {
        return Ok(binding.as_str().map(str::to_owned));
    }
    if let Some(id) = assignment["role"]
        .as_str()
        .filter(|id| definition["roles"].get(*id).is_some())
    {
        return Ok(Some(id.to_owned()));
    }
    Ok(db.scalar::<Option<String>>(
        "SELECT CASE WHEN json_type(data,'$.workflow_role')='text' THEN json_extract(data,'$.workflow_role') END
         FROM events WHERE task_id=?1 AND revision=?2 AND kind='pi_session' AND json_extract(data,'$.orch_node_id')=?3
           AND json_extract(data,'$.assignment_generation')=?4 ORDER BY id DESC LIMIT 1",
        params![task.id, task.revision, node.node_id, node.generation],
    ).optional()?.flatten())
}

fn describe(db: &Db<'_>, task: &Task, node: &WorkNode, nested: Option<&Value>) -> Result<Value> {
    let status = match node.work_state {
        WorkState::Working => "running",
        WorkState::WaitingForChildren
        | WorkState::WaitingForParent
        | WorkState::ResultAvailable => "waiting",
        other => other.as_str(),
    };
    let id = if node.parent_id.is_none() {
        &task.id
    } else {
        &node.node_id
    };
    Ok(
        json!({"task_id":id,"root_task_id":task.id,"revision":task.revision,"plan_version":node.plan_version,
        "thread_id":sessions::thread(db,task,node)?,"node_id":node.node_id,"parent_id":node.parent_id.as_deref().map(|id|sessions::thread(db,task,&dag::get_node(db,id)?)).transpose()?,"role":role(db,task,node,nested)?,"title":node.title,
        "generation":node.generation,"status":status,"work_state":node.work_state.as_str()}),
    )
}

fn check_source(db: &Db<'_>, task: &Task, source: &WorkNode) -> Result<()> {
    let live = live_task(db, task)?;
    let node = dag::ensure_generation(db, &source.node_id, source.generation)?;
    ensure!(
        node.root_task_id == live.id
            && node.task_revision == live.revision
            && source.parent_id == node.parent_id
            && node.work_state != WorkState::Cancelled,
        StaleTask(task.id.clone())
    );
    let version = if live.mode.is_development() && !live.data["research_frame"].is_object() {
        live.revision
    } else {
        workflow::version(&live)?
    };
    ensure!(
        source.plan_version == version && node.plan_version == version,
        StaleTask(task.id.clone())
    );
    Ok(())
}

pub(crate) fn list(db: &Db<'_>, task: &Task, source: &WorkNode, args: &Value) -> Result<Value> {
    check_source(db, task, source)?;
    let family = development::family(db, task)?;
    let link = if task.mode.is_development() && source.parent_id.is_none() {
        development::link(db, task)?
    } else {
        None
    };
    let requested = args["task_id"].as_str();
    let handle = requested
        .map(|id| sessions::handle(db, task, id, false))
        .transpose()?
        .flatten();
    let requested = handle.as_deref().or(requested);
    let mut threads = vec![];
    let query = args["query"].as_str().unwrap_or_default().to_lowercase();
    let requester_filter = link
        .as_ref()
        .is_some_and(|l| requested.is_some_and(|id| id == "parent" || id == l.requester.node_id));
    if let Some(link) = &link
        && (requested.is_none() || requester_filter)
    {
        let row = describe(db, &link.owner, &link.requester, None)?;
        if args.get("role").is_none_or(|r| *r == row["role"])
            && (query.is_empty()
                || [
                    &link.requester.title,
                    &link.requester.node_id,
                    &link.requester.brief,
                    row["thread_id"].as_str().unwrap_or_default(),
                ]
                .iter()
                .any(|s| s.to_lowercase().contains(&query))
                || row["role"]
                    .as_str()
                    .is_some_and(|s| s.to_lowercase().contains(&query)))
        {
            threads.push(row);
        }
    }
    let filter = match requested {
        Some(id) if link.as_ref().is_some_and(|l| l.request.node_id == id) => {
            Some(source.node_id.as_str())
        }
        _ if requester_filter => None,
        Some("parent") if source.parent_id.is_none() && task.parent_id.is_some() => {
            task.parent_id.as_deref()
        }
        Some(id) if handle.is_some() || id != task.id && id != "root" => Some(id),
        _ => None,
    };
    let development_id = filter
        .map(|id| development::member(db, &family, id))
        .transpose()?
        .flatten()
        .filter(|t| t.id != task.id)
        .map(|t| t.id.as_str());
    let target = filter
        .filter(|_| development_id.is_none())
        .map(|id| resolve(db, task, source, id))
        .transpose()?;
    let mut aliases = std::collections::HashSet::new();
    for member in &family {
        if requester_filter
            || member.id == task.id
            || filter.is_some() && development_id != Some(member.id.as_str())
        {
            continue;
        }
        let mut row = development::describe(member);
        if let Some(root) = development::registered_root(db, member)? {
            row["node_id"] = json!(root.node_id);
            row["thread_id"] = json!(root.node_id);
        }
        development::identity(db, member, &mut row)?;
        if let Some(id) = row["node_id"].as_str() {
            aliases.insert(id.to_owned());
        }
        if args.get("role").is_some_and(|r| *r != row["role"]) {
            continue;
        }
        if query.is_empty()
            || [
                row["thread_id"].as_str(),
                row["title"].as_str(),
                row["role"].as_str(),
                member.spec["objective"].as_str(),
                Some(&member.id),
            ]
            .into_iter()
            .flatten()
            .any(|s| s.to_lowercase().contains(&query))
        {
            threads.push(row);
        }
    }
    if !requester_filter && development_id.is_none() {
        let mut statement = db.prepare(
            "SELECT * FROM work_nodes WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
                AND (?4 IS NULL OR node_id=?4) ORDER BY rowid",
        )?;
        let mut nodes = statement.query((
            &task.id,
            task.revision,
            source.plan_version,
            target.as_ref().map(|t| &t.node_id),
        ))?;
        while let Some(record) = nodes.next()? {
            let node = WorkNode::from_row(record)?;
            if aliases.contains(&node.node_id) {
                continue;
            }
            let nested = if node.parent_id.is_some() && analyst(task, &node).is_none() {
                Some(record.get("context_spec_json")?)
            } else {
                None
            };
            let mut row = describe(db, task, &node, nested.as_ref())?;
            if node.parent_id.is_none() && task.mode.is_development() {
                row["node_id"] = json!(node.node_id);
                row["parent_id"] = json!(task.parent_id);
                development::identity(db, task, &mut row)?;
            }
            if args.get("role").is_some_and(|r| *r != row["role"]) {
                continue;
            }
            if !query.is_empty()
                && ![
                    &node.title,
                    &node.brief,
                    &node.node_id,
                    node.display_id(),
                    row["thread_id"].as_str().unwrap_or_default(),
                    row["role"].as_str().unwrap_or_default(),
                ]
                .iter()
                .any(|v| v.to_lowercase().contains(&query))
            {
                continue;
            }
            threads.push(row);
        }
    }
    if let Some(id) = family
        .first()
        .unwrap_or(task)
        .data
        .get("workflow_source_thread")
        .and_then(Value::as_str)
        && filter.is_none()
        && !requester_filter
        && args.get("role").is_none()
        && (query.is_empty() || id.contains(&query))
    {
        threads
            .push(json!({"thread_id":id,"kind":"chat","source":true,"views":["messages","todos"]}));
    }
    sessions::unique(&threads, "thread_id")?;
    let workflow_root = family.first().unwrap_or(task);
    let mut out = json!({"thread_id":sessions::thread(db,task,source)?,"root_task_id":workflow_root.id,"version":source.plan_version});
    page(&mut out, "threads", threads, args)?;
    Ok(out)
}

pub(super) fn status(db: &Db<'_>, task: &Task, node: &WorkNode) -> Result<Value> {
    let mut out = describe(db, task, node, None)?;
    let children: Vec<_> = dag::direct_children(db, &node.node_id)?
        .iter()
        .map(|child| {
            if child.work_state != WorkState::Cancelled
                && let Some((member, _)) = development::implementation(db, task, &child.node_id)?
            {
                return development::status(db, &member);
            }
            describe(db, task, child, None)
        })
        .collect::<Result<_>>()?;
    out["children"] = json!(children);
    out["waiting_for"] = match node.work_state {
        WorkState::WaitingForChildren => json!(
            children
                .iter()
                .filter(|c| !matches!(c["status"].as_str(), Some("cancelled" | "completed")))
                .map(|c| &c["task_id"])
                .collect::<Vec<_>>()
        ),
        WorkState::WaitingForParent | WorkState::ResultAvailable => json!(node.parent_id),
        _ => Value::Null,
    };
    if matches!(node.work_state, WorkState::Failed | WorkState::Cancelled) {
        out["reason"] = db.scalar::<Option<String>>("SELECT json_extract(data,'$.reason') FROM events WHERE id=?1 AND task_id=?2 AND revision=?3",
            params![node.last_event_id,task.id,task.revision]).optional()?.flatten().into();
    } else {
        out["result"] = node.result.clone().unwrap_or(Value::Null);
        if out["result"].is_null()
            && let Some(result) = result_event(db, node, None, None)?
        {
            out["result"] = result;
        }
    }
    Ok(out)
}

/// The handoff resolves the original chat in its own project store. Include only
/// the requested view, never the other delegated tasks or outstanding questions.
pub(super) fn source_view(history: &Value, args: &Value) -> Result<Value> {
    let id = string(args, "thread_id")?;
    ensure!(history["thread_id"] == id, "Wrong workflow source thread.");
    let view = string(args, "view")?;
    let mut out = json!({"thread_id":id,"view":view,"source":{"thread_id":id,"kind":"chat"}});
    match view {
        "messages" => {
            let messages = history["messages"]
                .as_array()
                .context("Missing source messages.")?;
            // Chat messages only append. Pin a page to the same high-water mark.
            let version = args
                .get("version")
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|n| *n <= messages.len())
                        .context("Invalid source message version.")
                })
                .transpose()?
                .unwrap_or(messages.len());
            let filtered: Vec<_> = messages[..version]
                .iter()
                .filter(|m| {
                    args.get("message_id")
                        .is_none_or(|id| m["message_id"] == *id)
                })
                .cloned()
                .collect();
            ensure!(
                args.get("message_id").is_none() || !filtered.is_empty(),
                "Unknown source message."
            );
            out["version"] = json!(version);
            page(&mut out, view, filtered, args)?;
        }
        "todos" => {
            ensure!(
                args.get("version").is_none_or(|v| *v == history["version"]),
                "Unknown source todo version."
            );
            out["version"] = history["version"].clone();
            page(
                &mut out,
                view,
                history["plan"]
                    .as_array()
                    .context("Missing source plan.")?
                    .clone(),
                args,
            )?;
        }
        _ => bail!("The source chat supports messages and todos."),
    }
    Ok(out)
}

pub(crate) fn read(db: &Db<'_>, task: &Task, source: &WorkNode, args: &Value) -> Result<Value> {
    read_scoped(db, task, source, args, false)
}

// The caller verifies hook registration before choosing the evidence view.
// Preserve that scope when following a requester into another scheduler task.
pub(super) fn read_scoped(
    db: &Db<'_>,
    task: &Task,
    source: &WorkNode,
    args: &Value,
    hook: bool,
) -> Result<Value> {
    check_source(db, task, source)?;
    let original = string(args, "thread_id")?;
    let handle = sessions::handle(db, task, original, args["view"] == "messages")?;
    let session = handle.as_ref().map(|_| original);
    let id = handle.as_deref().unwrap_or(original);
    if let Some(link) = development::requester(db, task, source, id)? {
        let view = crate::patch(args, json!({"thread_id":link.requester.node_id}));
        return read_local(db, &link.owner, &link.requester, &view, session, hook);
    }
    if let Some(target) = development::target(db, task, source, id)? {
        return development::read(db, &target, args, session, hook);
    }
    read_local(
        db,
        task,
        source,
        &crate::patch(args, json!({"thread_id":id})),
        session,
        hook,
    )
}

pub(super) fn read_local(
    db: &Db<'_>,
    task: &Task,
    source: &WorkNode,
    args: &Value,
    session: Option<&str>,
    hook: bool,
) -> Result<Value> {
    let node = resolve(db, task, source, string(args, "thread_id")?)?;
    let mut out = describe(db, task, &node, None)?;
    // Current session IDs and scheduler handles share the same generation's
    // brief and mailbox. Historical reads and hook evidence pin the exact turn.
    let pinned = session.filter(|id| out["thread_id"] != *id || hook);

    if let Some(id) = session {
        out["thread_id"] = json!(id);
    }
    out["view"] = args["view"].clone();
    let launch = out["thread_id"].as_str().filter(|id| *id != node.node_id);
    out["source"] = json!({"thread_id":out["thread_id"],"node_id":node.node_id,"session_id":launch,"generation":node.generation,"task_id":task.id,"revision":task.revision});
    out["next_offset"] = Value::Null;
    match string(args, "view")? {
        "todos" => todos(
            db,
            task,
            if node.parent_id.is_none() {
                &task.id
            } else {
                &node.node_id
            },
            node.plan_version,
            node.generation,
            args,
            &mut out,
        )?,
        "messages" => messages_page(db, task, Some(&node), pinned, args, &mut out)?,
        "result" => result(db, task, &node, session, args, &mut out)?,
        other => bail!("Unknown thread view {other:?}."),
    }
    Ok(out)
}

pub(super) fn todos(
    db: &Db<'_>,
    task: &Task,
    key: &str,
    plan_version: i64,
    generation: u64,
    args: &Value,
    out: &mut Value,
) -> Result<()> {
    let version = args
        .get("version")
        .map(|v| v.as_u64().context("Invalid todo version."))
        .transpose()?;
    let row: Option<(u64,Value)> = db.query_row("SELECT id,data FROM events e WHERE task_id=?1 AND revision=?2 AND kind='todo_list_updated'
        AND json_extract(data,'$.role')=?3 AND (json_extract(data,'$.work_version') IS NULL OR json_extract(data,'$.work_version')=?4)
        AND (?5 IS NULL OR id=?5) AND (?6=0 OR EXISTS(SELECT 1 FROM events s WHERE s.task_id=e.task_id AND s.revision=e.revision
            AND s.kind='pi_session' AND s.run_id=e.run_id AND s.id<e.id AND json_extract(s.data,'$.orch_node_id')=?3
            AND json_extract(s.data,'$.assignment_generation')=?6)) ORDER BY id DESC LIMIT 1",
        params![task.id,task.revision,key,plan_version,version,generation],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    ensure!(
        version.is_none_or(|v| v == 0) || row.is_some(),
        "Unknown todo version."
    );
    let (v, body) = row.unwrap_or_default();
    out["version"] = json!(v);
    let todos = crate::array_items(&body["todos"])
        .map(|t| json!({"step":t.get("step").unwrap_or(&t["text"]),"status":t["status"]}))
        .collect();
    page(out, "todos", todos, args)
}

pub(super) fn send_finding(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    source: &WorkNode,
    recipient: &Task,
    session: &str,
    request: &mailbox::SendMessageRequest,
) -> Result<Value> {
    ensure!(
        recipient.phase != "cancelled"
            && !request.message.trim().is_empty()
            && request.message.chars().count() <= 2000
            && redact(&request.message) == request.message,
        "Invalid development message or cancelled recipient."
    );
    let sender = if source.parent_id.is_none() {
        &task.id
    } else {
        &source.node_id
    };
    if let Some(reply) = request.reply_to {
        let valid: bool = db.scalar(
            "SELECT EXISTS(SELECT 1 FROM events WHERE id=?1 AND kind='dev_finding' AND task_id=?2 AND revision=?3
            AND json_extract(data,'$.sender')=?2 AND json_extract(data,'$.recipient')=?4
            AND json_extract(data,'$.recipient_revision')=?5)",
            params![reply, recipient.id, recipient.revision, sender, task.revision],
        )?;
        ensure!(valid, "Invalid development reply target.");
    }
    let delivery = if recipient.terminal() {
        "recorded"
    } else {
        "queued"
    };
    let id=db.event("dev_finding",json!({"delivery_state":delivery,"sender":sender,"session_id":session,"sender_generation":source.generation,
        "recipient":recipient.id,"recipient_revision":recipient.revision,
        "parent":task.parent_id,"message":request.message,"reply_to":request.reply_to,"evidence_refs":request.evidence_refs,
        "request_id":request.request_id}),Some(task),Some(run))?;
    Ok(json!({"message_id":id,"to":recipient.id,"delivery":delivery}))
}

pub(super) fn findings(db: &Db<'_>, task: &Task, version: i64) -> Result<Vec<(i64, Value)>> {
    let mut members = json!({});
    for member in development::family(db, task)? {
        if member.phase != "cancelled" {
            members[&member.id] = json!(member.revision);
        }
    }
    if task.phase != "cancelled" {
        members[&task.id] = json!(task.revision);
    }
    db.rows("WITH family(id,revision) AS (SELECT key,value FROM json_each(?4))
        SELECT e.id,e.data,(SELECT json_extract(a.data,'$.session_id') FROM events a
        WHERE a.task_id=json_extract(e.data,'$.recipient') AND a.revision=json_extract(e.data,'$.recipient_revision')
         AND a.kind='workflow_development_observed' AND a.id<=?1 AND json_extract(a.data,'$.message_id')=e.id LIMIT 1),e.task_id
        FROM events e JOIN family t ON t.id=e.task_id AND t.revision=e.revision
        WHERE e.kind='dev_finding' AND e.id<=?1
        AND (json_type(e.data,'$.sender') IS NULL OR json_extract(e.data,'$.sender')=e.task_id OR EXISTS(
          SELECT 1 FROM work_nodes n JOIN tasks owner ON owner.id=n.root_task_id
          WHERE n.root_task_id=e.task_id AND n.task_revision=e.revision AND n.work_state<>'cancelled'
          AND n.node_id=json_extract(e.data,'$.sender') AND n.generation=json_extract(e.data,'$.sender_generation')
          AND n.plan_version=CASE WHEN json_type(owner.data,'$.research_frame')='object'
              THEN json_extract(owner.data,'$.work_version') ELSE owner.revision END))
        AND (json_type(e.data,'$.recipient') IS NULL OR EXISTS(
          SELECT 1 FROM family dest WHERE dest.id=json_extract(e.data,'$.recipient') AND dest.revision=json_extract(e.data,'$.recipient_revision'))) AND
        ((e.task_id=?2 AND e.revision=?3) OR (json_extract(e.data,'$.recipient')=?2 AND json_extract(e.data,'$.recipient_revision')=?3)) ORDER BY e.id",
        params![version,task.id,task.revision,members],|r| {
            let id:i64=r.get(0)?;
            let mut data:Value=r.get(1)?;
            let observed=r.get::<_,Option<String>>(2)?;
            if observed.is_some(){data["delivery_state"]=json!("observed");}
            else if data["delivery_state"].is_null(){data["delivery_state"]=json!("queued");}
            data["observed_session_id"]=json!(observed);
            data["source_task"]=json!(r.get::<_,String>(3)?);
            data["message_id"]=json!(id);
            data["text"]=data["message"].take();
            Ok((id,data))
        })
}

fn message_version(db: &Db<'_>, args: &Value) -> Result<i64> {
    let max = db.event_cursor()?;
    let version = args
        .get("version")
        .map(|v| {
            v.as_i64()
                .filter(|id| (0..=max).contains(id))
                .context("Invalid message version.")
        })
        .transpose()?
        .unwrap_or(max);
    Ok(version)
}

// A queued development task can receive messages before its first Pi launch.
// Read the same history in both cases without creating a mailbox root.
pub(super) fn messages_page(
    db: &Db<'_>,
    task: &Task,
    node: Option<&WorkNode>,
    session: Option<&str>,
    args: &Value,
    out: &mut Value,
) -> Result<()> {
    let version = message_version(db, args)?;
    let root = node.is_none_or(|n| n.parent_id.is_none());
    let mut items = vec![];
    if root && task.mode.is_development() {
        items.extend(findings(db, task, version)?.into_iter().filter(|(_, row)| {
            session.is_none_or(|id| row["observed_session_id"] == id || row["session_id"] == id)
        }));
        if let Some(link) = development::link(db, task)? {
            items.extend(mailbox::workflow::history(
                db,
                &link.owner,
                &link.request,
                session,
                version,
            )?);
        }
    }
    if let Some(node) = node {
        items.extend(mailbox::workflow::history(
            db, task, node, session, version,
        )?);
        if session.is_none() && !node.brief.is_empty() {
            items.push((0,json!({"message_id":format!("brief:{}:{}",node.node_id,node.generation),"role":if root{"user"}else{"task"},"text":redact(&node.brief)})));
        }
    } else if session.is_none() {
        items.push((0,json!({"role":"task","message_id":format!("brief:{}:{}",task.id,task.revision),"text":task.spec["objective"]})));
    }
    let events = db.rows("SELECT id,data FROM events WHERE task_id=?1 AND revision=?2 AND id<=?3
        AND kind IN ('agent_reply','brainstorm_dispatch') AND (json_extract(data,'$.version') IS NULL OR json_extract(data,'$.version')=?4)
        AND (?5 IS NULL OR json_extract(data,'$.session_id')=?5 OR (?9 AND json_extract(data,'$.session_id') IS NULL)) AND (
        (json_extract(data,'$.orch_node_id')=?6 AND json_extract(data,'$.assignment_generation')=?7)
        OR (?8 AND json_extract(data,'$.orch_node_id') IS NULL AND (?5 IS NOT NULL OR json_extract(data,'$.phase') IN ('plan','implement','brainstorm_overall','brainstorm_synthesize'))))
        AND length(json_extract(data,'$.text'))>0 ORDER BY id",
        params![task.id,task.revision,version,dag::plan_version(task),out["source"]["session_id"].as_str().or(session),node.map(|n| &n.node_id),node.map(|n| n.generation),root,session.is_none()],
        |row| Ok((row.get::<_,i64>(0)?,row.get::<_,Value>(1)?)))?;
    for (id, data) in events {
        items.push((id,json!({"message_id":format!("event:{id}"),"event_id":id,"role":"assistant","session_id":data["session_id"],"text":data["text"]})));
    }
    messages_view(items, version, args, out)?;
    // Translate only the returned, generation-checked mailbox rows. Event and
    // delivery IDs remain scheduler receipts.
    if session.is_none() {
        for message in out["messages"]
            .as_array_mut()
            .context("Missing messages.")?
        {
            if !message["id"].is_i64() || !message["event_id"].is_i64() {
                continue;
            }
            for field in ["sender", "recipient"] {
                let id = string(message, field)?;
                let endpoint = dag::get_node(db, id)?;
                let owner = if endpoint.root_task_id == task.id {
                    task
                } else {
                    &db.get(&endpoint.root_task_id)?
                };
                let session = if let Some((child, _)) = development::implementation(db, owner, id)?
                {
                    development::session(db, &child)?
                } else {
                    sessions::latest(db, owner, Some(&endpoint))?
                };
                if field == "sender" {
                    // `sender` remains the live reply route. Evidence must stay on
                    // the launch that actually sent this message, even after retry.
                    let source = sessions::sent_by(
                        db,
                        owner,
                        &endpoint,
                        message["event_id"].as_i64().unwrap(),
                    )?;
                    message["source_session_id"] = json!(source);
                }
                if let Some(session) = session {
                    message[field] = json!(session);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn messages_view(
    mut items: Vec<(i64, Value)>,
    version: i64,
    args: &Value,
    out: &mut Value,
) -> Result<()> {
    if let Some(id) = args.get("message_id") {
        items.retain(|(_, m)| {
            m["message_id"] == *id
                || id
                    .as_str()
                    .and_then(|s| s.parse::<u64>().ok())
                    .is_some_and(|n| m["message_id"] == n)
        });
        ensure!(!items.is_empty(), "Unknown message in this thread version.");
        ensure!(
            items.len() == 1,
            "Ambiguous message ID in this thread version."
        );
    }
    items.sort_by_key(|(id, _)| *id);
    out["version"] = json!(version);
    page(
        out,
        "messages",
        items.into_iter().map(|(_, m)| m).collect(),
        args,
    )
}

pub(crate) fn result_event(
    db: &Db<'_>,
    node: &WorkNode,
    version: Option<&str>,
    session: Option<&str>,
) -> Result<Option<Value>> {
    Ok(db.scalar("SELECT json_object('summary',json_extract(data,'$.text'),'version',json_extract(data,'$.result_ref'))
        FROM events WHERE task_id=?1 AND revision=?2 AND kind='workflow_result_returned' AND json_extract(data,'$.node_id')=?3
        AND json_extract(data,'$.generation')=?4 AND json_extract(data,'$.version')=?5 AND json_type(data,'$.text')='text'
        AND (?6 IS NULL OR json_extract(data,'$.result_ref')=?6) AND (?7 IS NULL OR data->>'session_id'=?7) ORDER BY id DESC LIMIT 1",
        params![node.root_task_id,node.task_revision,node.node_id,node.generation,node.plan_version,version,session]).optional()?)
}

fn result(
    db: &Db<'_>,
    task: &Task,
    node: &WorkNode,
    session: Option<&str>,
    args: &Value,
    out: &mut Value,
) -> Result<()> {
    ensure!(
        node.work_state != WorkState::Cancelled,
        "This thread was cancelled."
    );
    let requested = args.get("version");
    let mut result = node.result.clone().unwrap_or(Value::Null);
    let submission_id = requested
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("sub_"))
        .or_else(|| result["submission_id"].as_str());
    if let Some(id) = submission_id {
        let (owner, record) = messages::submission(db, task, id)?;
        ensure!(
            owner.node_id == node.node_id
                && session.is_none_or(|s| record.session_id.as_deref() == Some(s)),
            "Result belongs to another thread."
        );
        result = json!({"version":id,"submission_id":id,"summary":record.body["summary"],"report":record.body["report"],
            "status":record.body["status"],"amendments":crate::orchestration::submissions::amendments_for(db,task,id)?});
    } else if result.is_null() {
        result = result_event(db, node, requested.and_then(Value::as_str), session)?
            .unwrap_or(Value::Null);
    }
    let version = result
        .get("version")
        .cloned()
        .unwrap_or_else(|| json!(node.last_event_id));
    ensure!(
        requested.is_none_or(|v| *v == version),
        "Unknown result version."
    );
    out["version"] = version;
    if let Some(text) = result["report"]
        .as_str()
        .or_else(|| result["summary"].as_str())
    {
        let (offset, limit) = bounds(args, records::DEFAULT_PAGE_LIMIT, records::MAX_PAGE_LIMIT)?;
        let slice = records::slice_scalars(text, offset, limit)?;
        out["next_offset"] = json!(slice.next_offset);
        out["offset"] = json!(offset);
        out["total"] = json!(slice.total);
        if result["report"].is_string() {
            result["report"] = json!(slice.text);
        } else {
            result["summary"] = json!(slice.text);
        }
    }
    out["result"] = result;
    Ok(())
}
