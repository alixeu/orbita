use super::*;
use crate::orchestration::mailbox::{DispatchAction, SendMessageRequest};
use crate::orchestration::model::{DeliveryMode, MessageKind};
use crate::orchestration::records::{Record, RecordKind};
use rusqlite::{OptionalExtension, params};

pub(super) fn send(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    source: &WorkNode,
    session: &str,
    key: &str,
    args: &Value,
) -> Result<Value> {
    let original = string(args, "to")?.trim();
    let handle = sessions::handle(db, task, original, false)?;
    let to = handle.as_deref().unwrap_or(original);
    let mut refs = args
        .get("references")
        .map(crate::strings)
        .transpose()?
        .unwrap_or_default();
    ensure!(
        refs.len() <= 16 && refs.iter().all(|r| !r.trim().is_empty() && redact(r) == *r),
        "Invalid message references."
    );
    if let Some(reference) = args["result_ref"].as_str() {
        ensure!(
            !reference.trim().is_empty() && redact(reference) == reference,
            "Invalid result reference."
        );
        refs.push(format!("result:{reference}"));
    }
    let reply_to = args
        .get("reply_to")
        .map(|r| crate::positive_id(r).context("Invalid reply_to."))
        .transpose()?;
    let mut request = SendMessageRequest {
        to: to.to_owned(),
        kind: if reply_to.is_some() {
            MessageKind::Reply
        } else {
            MessageKind::Finding
        },
        delivery: DeliveryMode::Auto,
        message: string(args, "message")?.to_owned(),
        evidence_refs: refs,
        reply_to,
        ref_message_ids: vec![],
        request_id: Some(format!("workflow:{key}")),
    };
    if let Some(link) = development::requester(db, task, source, to)? {
        let owner = link.owner;
        let recipient = link.requester;
        ensure!(
            owner.data["active_child"] == task.id
                && link.request.work_state == WorkState::WaitingForParent
                && !recipient.work_state.is_terminal()
                && !db.pending_guidance(&owner)?,
            StaleTask(task.id.clone())
        );
        let request = SendMessageRequest {
            to: recipient.node_id.clone(),
            delivery: DeliveryMode::Queue,
            request_id: Some(format!("workflow-progress:{key}")),
            ..request
        };
        let outcome = mailbox::send_message(
            db,
            &owner,
            None,
            &link.request.node_id,
            link.request.generation,
            Some(session),
            &request,
        )?;
        return Ok(
            json!({"message_id":outcome.message_id,"to":sessions::thread(db,&owner,&recipient)?,"delivery":"queued"}),
        );
    }
    let destination;
    let implementation = if let Some(recipient) = development::target(db, task, source, to)? {
        ensure!(
            recipient.id != task.id,
            "A thread cannot send a message to itself."
        );
        let Some(link) = development::link(db, &recipient)?
            .filter(|l| reply_to.is_some() || l.requester.node_id == source.node_id)
        else {
            let mut out =
                history::send_finding(db, task, run, source, &recipient, session, &request)?;
            if let Some(id) = development::session(db, &recipient)? {
                out["to"] = json!(id);
            }
            return Ok(out);
        };
        ensure!(
            link.owner.id == task.id
                && link.requester.node_id == source.node_id
                && link.requester.generation == source.generation
                && !source.work_state.is_terminal(),
            "Only the original requester can reply to this implementation."
        );
        let recorded = link.request.work_state == WorkState::Completed;
        ensure!(
            recorded == (recipient.phase == "done"),
            StaleTask(recipient.id)
        );
        destination = development::session(db, &recipient)?;
        request.to = link.request.node_id;
        request.request_id = Some(format!("workflow-implementation-reply:{key}"));
        if reply_to.is_none() {
            request.kind = MessageKind::Guidance;
        }
        // Approved work keeps its receipt. Only a pending implementation gets new input.
        if recorded {
            Some("recorded")
        } else {
            request.delivery = DeliveryMode::Queue;
            Some("queued")
        }
    } else {
        let node = resolve(db, task, source, to)?;
        destination = sessions::latest(db, task, Some(&node))?;
        request.to = node.node_id;
        None
    };
    let receipt = if implementation.is_some() && reply_to.is_some() {
        mailbox::workflow::reply_to_progress(db, task, run, source, session, &request)?
    } else {
        mailbox::send_message(
            db,
            task,
            Some(run),
            &source.node_id,
            source.generation,
            Some(session),
            &request,
        )?
    };
    let mut out =
        json!({"message_id":receipt.message_id,"to":destination.unwrap_or(receipt.recipient_id)});
    if let Some(delivery) = implementation {
        out["delivery"] = json!(delivery);
    } else {
        out["delivery"] = match receipt.action {
            DispatchAction::LiveSteer { .. } => json!("steer"),
            _ => json!("queued"),
        };
        out["route"] = json!(receipt.action);
    }
    Ok(out)
}

pub(super) fn submission(db: &Db<'_>, task: &Task, id: &str) -> Result<(WorkNode, Record)> {
    let scope = workflow::State::load(&task.data)?.scope(task)?;
    let record = records::get_in_scope(db, &scope, id)?.context("Missing workflow submission.")?;
    ensure!(
        record.kind == RecordKind::Submission,
        "Expected a submission."
    );
    let node = dag::get_node(
        db,
        record
            .node_id
            .as_deref()
            .context("Missing submission node.")?,
    )?;
    ensure!(
        node.root_task_id == task.id
            && node.task_revision == task.revision
            && node.plan_version == scope.version
            && record.generation == Some(node.generation as i64)
            && node.work_state != WorkState::Cancelled,
        StaleTask(task.id.clone())
    );
    Ok((node, record))
}

/// Called in the same transaction as acceptance, also safe during recovery.
pub fn return_submission(db: &Db<'_>, task: &Task, run: &str, submission_id: &str) -> Result<()> {
    let task = current(db, task, run)?;
    let (node, record) = submission(db, &task, submission_id)?;
    if record.body["status"] != "deliver" {
        return Ok(());
    }
    if record.body["submission_kind"] != "supplement" {
        ensure!(
            node.result
                .as_ref()
                .is_some_and(|r| r["submission_id"] == submission_id),
            "A superseded submission cannot be returned."
        );
        if node.work_state != WorkState::Completed {
            return Ok(());
        }
    }
    let text = record.body["report"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| record.body["summary"].as_str())
        .context("Missing submission text.")?;
    notify(
        db,
        &task,
        Some(run),
        &node,
        record.session_id.as_deref(),
        submission_id,
        text,
    )
}

#[cfg(test)]
pub(in crate::workflow) fn notify_fixture(
    rt: &Runtime,
    task: &Task,
    run: &str,
    context: &Value,
    session: &str,
    text: &str,
) -> Result<()> {
    rt.store.write(|db| {
        let task = current(db, task, run)?;
        let node = caller(db, &task, run, context)?;
        let reference = context["result_ref"].as_str().unwrap_or("fixture");
        notify(db, &task, Some(run), &node, Some(session), reference, text)
    })
}

/// A resumed researcher is already Working, so the synthesis inbox no longer
/// includes its non-material findings. Only project authenticated receipts
/// for direct reports. Observing them still requires Pi's loop_prompt_sent.
pub(crate) fn result_locators(db: &Db<'_>, task: &Task, recipient: &str) -> Result<Vec<Value>> {
    let task = live_task(db, task)?;
    let (results, progress) = mailbox::workflow::pending_reports(db, &task, recipient)?;
    let mut rows = Vec::new();
    for mut row in results.into_iter().chain(progress) {
        let message = mailbox::get_message(
            db,
            row["message_id"]
                .as_i64()
                .context("Missing result message.")?,
        )?;
        let sender = dag::get_node(db, &message.sender_id)?;
        let session =
            if let Some((child, link)) = development::implementation(db, &task, &sender.node_id)? {
                if link.requester.display_id() != recipient {
                    continue;
                }
                development::session(db, &child)?
            } else if row["workflow_progress"] == true {
                continue;
            } else {
                sessions::latest(db, &task, Some(&sender))?
            };
        if let Some(id) = session {
            row["thread_id"] = json!(id);
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Called by accept_child in the transaction advancing the owner's checkpoint.
/// The child's reviewed commit and completed node provide the authority. There
/// is no active owner run while the implementation scheduler holds the checkout.
pub fn return_implementation(
    db: &Db<'_>,
    owner: &Task,
    node: &WorkNode,
    reference: &str,
    summary: &str,
) -> Result<()> {
    let live = live_task(db, owner)?;
    ensure!(
        live == *owner
            && live.mode.is_development()
            && live.phase == "children"
            && !db.pending_guidance(&live)?
            && node.work_state == WorkState::Completed
            && node.parent_id.is_some()
            && dag::ensure_generation(db, &node.node_id, node.generation)? == *node,
        StaleTask(owner.id.clone())
    );
    db.active_parent(&live)?;
    let result = node
        .result
        .as_ref()
        .context("Missing implementation result.")?;
    let child = db.get(string(result, "task_id")?)?;
    super::super::task_definition(&child)?;
    let candidate = string(&child.data, "candidate")?;
    let report = crate::orchestration::assignments::implementation::report(db, &live, node)?
        .context("Missing current implementation approval.")?;
    ensure!(
        report["task_id"] == child.id
            && report["candidate"] == candidate
            && live.data["active_child"] == child.id
            && live.data["checkpoint"] == child.data["base"]
            && child.data["agent_workflow"] == live.data["agent_workflow"]
            && result["status"] == "completed"
            && result["thread_id"] == node.node_id
            && report["node_id"] == node.node_id
            && result["revision"] == child.revision
            && result["candidate"] == candidate
            && result["result_ref"] == reference
            && reference == format!("implementation:{}:{}:{candidate}", child.id, child.revision)
            && result["summary"] == redact(summary),
        "Mismatched implementation approval or result reference."
    );
    notify(db, &live, None, node, None, reference, summary)
}

fn notify(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    node: &WorkNode,
    session: Option<&str>,
    reference: &str,
    text: &str,
) -> Result<()> {
    let Some(parent_id) = &node.parent_id else {
        return Ok(());
    };
    let parent = dag::get_node(db, parent_id)?;
    ensure!(
        parent.root_task_id == task.id
            && parent.task_revision == task.revision
            && parent.plan_version == node.plan_version
            && parent.work_state != WorkState::Cancelled,
        StaleTask(task.id.clone())
    );
    let key = records::canonical_digest(&json!([
        task.id,
        task.revision,
        node.plan_version,
        node.node_id,
        node.generation,
        parent_id,
        parent.generation,
        reference
    ]));
    let text = redact(text.trim());
    let digest = records::canonical_digest(&json!(text));
    if let Some(prior) = history::receipt(db, task, "workflow_result_returned", &key)? {
        ensure!(
            prior["digest"] == digest,
            "Result reference reused for different content."
        );
        return Ok(());
    }
    let result_ref = format!("result:{reference}");
    // Reuse an explicit result without changing its delivery state. Progress
    // and messages with another result reference cannot stand in for it.
    let prior: Option<i64> = db
        .scalar(
            "SELECT id FROM work_messages m
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
           AND sender_id=?4 AND sender_generation=?5 AND recipient_id=?6 AND recipient_generation=?7
           AND delivery_state<>'superseded' AND dedupe_key NOT LIKE '%:req:workflow-progress:%'
           AND (EXISTS(SELECT 1 FROM json_each(m.evidence_refs_json) WHERE value=?9)
             OR (body=?8 AND dedupe_key LIKE '%:req:workflow:%' AND NOT EXISTS(
                SELECT 1 FROM json_each(m.evidence_refs_json) WHERE value LIKE 'result:%')))
         ORDER BY id DESC LIMIT 1",
            params![
                task.id,
                task.revision,
                node.plan_version,
                node.node_id,
                node.generation,
                parent_id,
                parent.generation,
                text,
                result_ref
            ],
        )
        .optional()?;
    let message_id = if let Some(id) = prior {
        id
    } else {
        let request = SendMessageRequest {
            to: parent_id.clone(),
            kind: MessageKind::Finding,
            delivery: DeliveryMode::Auto,
            message: text.chars().take(2000).collect(),
            evidence_refs: vec![result_ref],
            reply_to: None,
            ref_message_ids: vec![],
            request_id: Some(format!("workflow-result:{key}")),
        };
        mailbox::send_message(
            db,
            task,
            run,
            &node.node_id,
            node.generation,
            session,
            &request,
        )?
        .message_id
    };
    let mut receipt = json!({"node_id":node.node_id,"generation":node.generation,"version":node.plan_version,
        "parent_id":parent_id,"message_id":message_id,"key":key,"digest":digest,"session_id":session,"result_ref":reference});
    if !reference.starts_with("sub_") {
        receipt["text"] = json!(text);
    }
    if let Some(child) = node.result.as_ref().and_then(|r| r.get("task_id")) {
        receipt["task_id"] = child.clone();
    }
    db.event("workflow_result_returned", receipt, Some(task), run)?;
    Ok(())
}
