//! Workflow result delivery, queued implementation replies and thread history.
use super::*;
use crate::orchestration::workflow::version;
use serde_json::Value;
use std::collections::HashSet;

// Only explicitly published findings and their supervisor replies travel between
// branches. Never expose agent_reply, failed drafts or private manager history.
pub(in crate::orchestration) fn prompt_messages(
    db: &Db<'_>,
    task: &Task,
    after: i64,
) -> Result<Vec<Value>> {
    let (plan, nodes) = load_nodes(db, task)?;
    let mut rows = db.column::<Value>("SELECT json_object('id',id,'sender',json_extract(data,'$.sender'),
        'recipient',json_extract(data,'$.recipient'),'summary',coalesce(json_extract(data,'$.contribution.result.instruction'),json_extract(data,'$.summary')),
        'intent','inform','delivery',NULL,'in_reply_to',json_extract(data,'$.in_reply_to'))
        FROM events WHERE task_id=?1 AND revision=?2 AND id>?3
        AND kind='research_dialogue' AND json_type(data,'$.in_reply_to')='array'
        AND json_type(data,'$.recipient')='text'
        AND json_extract(data,'$.version')=?4 AND json_extract(data,'$.base')=?5",
        params![task.id,task.revision,after,plan,task.data["research_base"].as_str()])?;
    rows.extend(directed_for_prompt(db, task, after, plan, nodes)?);
    rows.sort_by_key(|m| m["id"].as_i64().unwrap_or(0));
    Ok(rows)
}

pub(in crate::orchestration) fn handled_probes(db: &Db<'_>, task: &Task) -> Result<HashSet<i64>> {
    // Both the opening prompt and observed steering carry a session receipt.
    // A queued RPC or an interrupted session cannot close the request.
    let ids: HashSet<_> = db.column::<i64>(
        "SELECT DISTINCT item.value FROM events d JOIN json_each(d.data,'$.ids') item
         JOIN events c ON c.task_id=d.task_id AND c.revision=d.revision AND c.run_id=d.run_id AND c.id>d.id
         WHERE d.task_id=?1 AND d.revision=?2 AND d.kind='research_delivery'
           AND json_extract(d.data,'$.version')=?3 AND json_extract(d.data,'$.status')='observed'
           AND c.kind='research_contribution' AND json_extract(c.data,'$.action')='research_analyze'
           AND json_extract(c.data,'$.version')=?3 AND json_extract(c.data,'$.base')=?4
           AND json_extract(c.data,'$.role_id')=json_extract(d.data,'$.role_id')
           AND json_extract(c.data,'$.session_id')=json_extract(d.data,'$.session_id')
           AND NOT EXISTS (SELECT 1 FROM events n
              WHERE n.task_id=d.task_id AND n.run_id=d.run_id AND n.kind='pi_session'
                AND n.id>d.id AND n.id<c.id AND json_extract(n.data,'$.phase')='research_analyze'
                AND json_extract(n.data,'$.role_id')=json_extract(d.data,'$.role_id'))",
        params![task.id, task.revision, version(task)?, task.data["research_base"].as_str()])?.into_iter().collect();
    Ok(ids)
}

/// Posting a reply on the implementation thread is not a prompt receipt for
/// the original progress message. Keep the normal reference and scope checks.
pub(crate) fn reply_to_progress(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    sender: &WorkNode,
    session: &str,
    req: &SendMessageRequest,
) -> Result<SendOutcome> {
    ensure!(
        req.kind == MessageKind::Reply && req.ref_message_ids.is_empty() && req.reply_to.is_some(),
        "Expected a progress message from this implementation."
    );
    publish(
        db,
        task,
        Some(run),
        &sender.node_id,
        sender.generation,
        Some(session),
        req,
        Publication::WorkflowReply,
    )
}

/// Keep authenticated results separate from progress until the caller has
/// checked the live implementation link. Preserve mailbox order within each.
pub(crate) fn pending_reports(
    db: &Db<'_>,
    task: &Task,
    recipient: &str,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let scope = params![task.id, task.revision, version(task)?, recipient];
    let results = db.column(
        "SELECT json_object('message_id',m.id,'sender',coalesce(s.node_key,s.node_id),
            'recipient',coalesce(r.node_key,r.node_id),'delivery_state',m.delivery_state,
            'evidence_refs',json_array('result:' || json_extract(e.data,'$.result_ref')))
         FROM events e
         JOIN work_messages m ON m.id=json_extract(e.data,'$.message_id')
         JOIN work_nodes s ON s.node_id=m.sender_id AND s.generation=m.sender_generation
         JOIN work_nodes r ON r.node_id=m.recipient_id AND r.generation=m.recipient_generation
         WHERE e.kind='workflow_result_returned' AND e.task_id=?1 AND e.revision=?2
           AND m.root_task_id=?1 AND m.task_revision=?2 AND m.plan_version=?3
           AND s.parent_id=r.node_id AND coalesce(r.node_key,r.node_id)=?4
           AND s.work_state<>'cancelled' AND r.work_state<>'cancelled'
           AND json_extract(e.data,'$.version')=?3 AND json_extract(e.data,'$.node_id')=s.node_id
           AND json_extract(e.data,'$.generation')=s.generation AND json_extract(e.data,'$.parent_id')=r.node_id
           AND m.delivery_state IN ('saved','queued','deferred') AND m.resolution_state='none'
           AND m.observed_session_id IS NULL ORDER BY m.id",
        scope,
    )?;
    // Only the verified implementation relay can set this request prefix.
    // A progress message is untrusted input and never a result or approval.
    let progress = db.column("SELECT json_object('message_id',m.id,'sender',s.node_id,
        'recipient',coalesce(r.node_key,r.node_id),'delivery_state',m.delivery_state,
        'workflow_progress',json('true'),'summary',m.body)
        FROM work_messages m
        JOIN work_nodes s ON s.node_id=m.sender_id AND s.generation=m.sender_generation
        JOIN work_nodes r ON r.node_id=m.recipient_id AND r.generation=m.recipient_generation
        WHERE m.root_task_id=?1 AND m.task_revision=?2 AND m.plan_version=?3
          AND s.parent_id=r.node_id AND coalesce(r.node_key,r.node_id)=?4
          AND s.work_state<>'cancelled' AND r.work_state<>'cancelled'
          AND m.delivery_state IN ('saved','queued','deferred') AND m.resolution_state='none'
          AND m.dedupe_key LIKE '%:req:workflow-progress:%' AND m.observed_session_id IS NULL ORDER BY m.id",
        scope)?;
    Ok((results, progress))
}

pub(crate) fn history(
    db: &Db<'_>,
    task: &Task,
    node: &WorkNode,
    session: Option<&str>,
    version: i64,
) -> Result<Vec<(i64, Value)>> {
    db.rows(
        "SELECT m.* FROM work_messages m
        JOIN work_nodes s ON s.node_id=m.sender_id AND s.generation=m.sender_generation
        JOIN work_nodes r ON r.node_id=m.recipient_id AND r.generation=m.recipient_generation
        WHERE m.root_task_id=?1 AND m.task_revision=?2 AND m.plan_version=?3 AND m.event_id<=?4
        AND m.delivery_state<>'superseded'
        AND ((m.sender_id=?5 AND m.sender_generation=?6) OR (m.recipient_id=?5 AND m.recipient_generation=?6))
        AND (?7 IS NULL OR observed_session_id=?7 OR event_id IN (SELECT id FROM events
            WHERE task_id=?1 AND revision=?2 AND kind='orch_message_sent' AND json_extract(data,'$.session_id')=?7))",
        params![task.id, task.revision, node.plan_version, version, node.node_id, node.generation, session],
        |row| {
            let msg = WorkMessage::from_row(row)?;
            let mut item = msg.to_wire_json();
            item["message_id"] = json!(msg.id);
            item["event_id"] = json!(msg.event_id);
            item["text"] = Value::String(msg.body);
            Ok((msg.event_id, item))
        },
    )
}
