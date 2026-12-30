//! SQLite `work_messages` mailbox.

#[cfg(test)]
mod rollover;
pub(crate) mod workflow;

use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::settings::digest;
use crate::store::{Db, StaleTask, Task};
use crate::{now, redact};

use super::dag::{ensure_generation, get_node, resolve_node};
use super::model::{
    DeliveryMode, DeliveryState, MessageKind, ResolutionState, WorkMessage, WorkNode, WorkState,
    serialize_json,
};

static MAILBOX_CHANGES: AtomicU64 = AtomicU64::new(0);

pub fn changed() {
    MAILBOX_CHANGES.fetch_add(1, Ordering::Release);
}

pub fn change_counter() -> u64 {
    MAILBOX_CHANGES.load(Ordering::Acquire)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendMessageRequest {
    pub to: String,
    pub kind: MessageKind,
    #[serde(default = "default_delivery")]
    pub delivery: DeliveryMode,
    pub message: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub reply_to: Option<i64>,
    #[serde(default)]
    pub ref_message_ids: Vec<i64>,
    #[serde(default)]
    pub request_id: Option<String>,
}

fn default_delivery() -> DeliveryMode {
    DeliveryMode::Auto
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "route", rename_all = "snake_case")]
pub enum DispatchAction {
    LiveSteer {
        message_id: i64,
        target_node_id: String,
    },
    Queued {
        message_id: i64,
        target_node_id: String,
    },

    WakeCoordinator {
        message_id: i64,
        target_node_id: String,
    },
    BlockingParentWait {
        message_id: i64,
        parent_id: String,
    },
}

#[derive(Clone, Debug)]
pub struct SendOutcome {
    pub message_id: i64,
    pub created: bool,
    pub recipient_id: String,
    pub action: DispatchAction,
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Relation {
    Parent,
    Child,
    Peer,
}

fn classify_relation(sender: &WorkNode, recipient: &WorkNode) -> Relation {
    if sender.parent_id.as_deref() == Some(recipient.node_id.as_str()) {
        Relation::Parent
    } else if recipient.parent_id.as_deref() == Some(sender.node_id.as_str()) {
        Relation::Child
    } else {
        Relation::Peer
    }
}

pub fn get_message(db: &Db<'_>, message_id: i64) -> Result<WorkMessage> {
    db.query_row(
        "SELECT * FROM work_messages WHERE id=?1",
        [message_id],
        WorkMessage::from_row,
    )
    .optional()?
    .with_context(|| format!("Unknown work message #{message_id}."))
}

pub fn list_messages(
    db: &Db<'_>,
    root_task_id: &str,
    task_revision: i64,
    plan_ver: i64,
) -> Result<Vec<WorkMessage>> {
    db.rows(
        "SELECT * FROM work_messages
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
         ORDER BY id ASC",
        params![root_task_id, task_revision, plan_ver],
        WorkMessage::from_row,
    )
}

fn current_reference(db: &Db<'_>, sender: &WorkNode, id: i64) -> Result<WorkMessage> {
    let msg = get_message(db, id)?;
    ensure!(
        msg.root_task_id == sender.root_task_id
            && msg.task_revision == sender.task_revision
            && msg.plan_version == sender.plan_version
            && msg.delivery_state != DeliveryState::Superseded
            && ensure_generation(db, &msg.sender_id, msg.sender_generation)?.work_state
                != WorkState::Cancelled
            && ensure_generation(db, &msg.recipient_id, msg.recipient_generation)?.work_state
                != WorkState::Cancelled,
        "Invalid or superseded message reference #{id}."
    );
    Ok(msg)
}

#[allow(clippy::too_many_arguments)]
pub fn send_message(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    sender_id: &str,
    sender_gen: u64,
    session_id: Option<&str>,
    req: &SendMessageRequest,
) -> Result<SendOutcome> {
    let outcome = publish(
        db,
        task,
        run,
        sender_id,
        sender_gen,
        session_id,
        req,
        Publication::Direct,
    )?;
    if outcome.created
        && let DispatchAction::WakeCoordinator { target_node_id, .. } = &outcome.action
    {
        super::scheduler::wake_coordinator(target_node_id.clone())?;
    }
    Ok(outcome)
}

#[derive(Clone, Copy, PartialEq)]
enum Publication {
    Direct,
    WorkflowReply,
}

#[allow(clippy::too_many_arguments)]
fn publish(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    sender_id: &str,
    sender_gen: u64,
    session_id: Option<&str>,
    req: &SendMessageRequest,
    publication: Publication,
) -> Result<SendOutcome> {
    crate::workflow::task_definition(task)?;
    if let Some(run_id) = run {
        ensure!(db.run_is_current(task, run_id)?, StaleTask(task.id.clone()));
    }
    let sender = ensure_generation(db, sender_id, sender_gen)?;
    ensure!(
        sender.root_task_id == task.id
            && sender.task_revision == task.revision
            && sender.plan_version == super::dag::plan_version(task),
        "Sender does not belong to this task version."
    );
    ensure!(
        sender.work_state != WorkState::Cancelled,
        "Cancelled node {} cannot send messages.",
        sender.node_id
    );
    let body = req.message.trim();
    ensure!(
        !body.is_empty() && body.chars().count() <= 2000,
        "Message body must be between 1 and 2000 characters."
    );
    ensure!(
        redact(body) == body,
        "Remove sensitive tokens or credentials from the message."
    );

    let recipient = match req.to.trim() {
        "parent" => {
            let pid = sender
                .parent_id
                .as_deref()
                .context("Root node has no parent; use request_decision for operator decisions.")?;
            get_node(db, pid)?
        }
        explicit => resolve_node(
            db,
            &sender.root_task_id,
            sender.task_revision,
            sender.plan_version,
            sender.parent_id.as_deref(),
            explicit,
        )?
        .with_context(|| format!("Unknown message recipient {explicit:?}."))?,
    };
    ensure!(
        recipient.node_id != sender.node_id,
        "A node cannot send a message to itself."
    );
    ensure!(
        recipient.work_state != WorkState::Cancelled,
        "Recipient {} is unavailable ({}).",
        recipient.node_id,
        recipient.work_state.as_str()
    );

    let relation = classify_relation(&sender, &recipient);
    match relation {
        Relation::Peer => {
            ensure!(
                req.delivery != DeliveryMode::Wait,
                "Peer nodes are forbidden from synchronous wait (deadlock prevention)."
            );
            ensure!(
                !sender.policy.independent && !recipient.policy.independent,
                "Peer messaging is disabled in independent isolation mode."
            );
            ensure!(
                matches!(
                    req.kind,
                    MessageKind::Finding
                        | MessageKind::Question
                        | MessageKind::Challenge
                        | MessageKind::UpdateRequest
                        | MessageKind::Reply
                ),
                "Peer nodes may only send finding, question, challenge, update_request, or reply."
            );
        }
        Relation::Parent => {
            if req.delivery == DeliveryMode::Wait {
                ensure!(
                    req.kind == MessageKind::Question,
                    "Synchronous delivery=\"wait\" is only permitted for kind=\"question\" to parent."
                );
            }
            ensure!(
                matches!(
                    req.kind,
                    MessageKind::Question
                        | MessageKind::Finding
                        | MessageKind::Escalate
                        | MessageKind::Challenge
                        | MessageKind::Reply
                ),
                "Upward messages support question, finding, escalate, challenge, or reply."
            );
        }
        Relation::Child => {
            ensure!(
                req.delivery != DeliveryMode::Wait,
                "Parents cannot synchronously block on children."
            );
            ensure!(
                matches!(
                    req.kind,
                    MessageKind::Guidance
                        | MessageKind::Followup
                        | MessageKind::Question
                        | MessageKind::Finding
                        | MessageKind::Reply
                ),
                "Downward messages support guidance, followup, question, finding, or reply."
            );
            if req.kind == MessageKind::Followup {
                ensure!(
                    matches!(
                        recipient.work_state,
                        WorkState::ResultAvailable | WorkState::Completed
                    ),
                    "followup targets a result_available or completed node; use guidance/steer for active work."
                );
            }
        }
    }

    let downward = relation == Relation::Child;
    for &id in &req.ref_message_ids {
        let msg = current_reference(db, &sender, id)?;
        let participant =
            |node: &WorkNode| msg.sender_id == node.node_id || msg.recipient_id == node.node_id;
        let allowed = if downward {
            participant(&recipient)
                && matches!(req.kind, MessageKind::Guidance | MessageKind::Reply)
        } else if relation == Relation::Peer {
            participant(&sender) && participant(&recipient)
        } else {
            participant(&sender)
        };
        ensure!(allowed, "Unauthorized message reference #{id}.");
    }

    if let Some(parent_msg_id) = req.reply_to {
        let prev = current_reference(db, &sender, parent_msg_id)?;
        if publication == Publication::WorkflowReply {
            ensure!(
                prev.dedupe_key.contains(":req:workflow-progress:") && prev.sender_id == req.to,
                "Expected a progress message from this implementation."
            );
        }
        ensure!(
            prev.recipient_id == sender.node_id && prev.sender_id == recipient.node_id,
            "reply_to must reverse the original sender and recipient."
        );
    }

    let base_key = if let Some(rid) = req.request_id.as_deref().filter(|s| !s.trim().is_empty()) {
        format!("req:{}", rid.trim())
    } else {
        let norm = crate::orchestration::research::probe_key(body);
        digest(&json!([
            recipient.node_id,
            req.kind.as_str(),
            req.delivery.as_str(),
            norm,
            req.reply_to,
            req.ref_message_ids,
            req.evidence_refs,
        ]))
    };
    let dedupe_key = format!(
        "{}:{}:{}:{}",
        sender.generation, recipient.node_id, recipient.generation, base_key
    );
    if let Some(existing) = db
        .query_row(
            "SELECT * FROM work_messages
             WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
               AND sender_id=?4 AND dedupe_key=?5
               AND sender_generation=?6 AND recipient_id=?7 AND recipient_generation=?8
             LIMIT 1",
            params![
                sender.root_task_id,
                sender.task_revision,
                sender.plan_version,
                sender.node_id,
                dedupe_key,
                sender.generation as i64,
                recipient.node_id,
                recipient.generation as i64,
            ],
            WorkMessage::from_row,
        )
        .optional()?
    {
        ensure!(
            existing.kind == req.kind
                && existing.delivery_mode == req.delivery
                && existing.reply_to_id == req.reply_to
                && existing.ref_message_ids == req.ref_message_ids
                && existing.evidence_refs == req.evidence_refs
                && crate::orchestration::research::probe_key(&existing.body)
                    == crate::orchestration::research::probe_key(body),
            "Message key already used for a different payload."
        );
        let action = route_action(&existing, &recipient, relation);
        return Ok(SendOutcome {
            message_id: existing.id,
            created: false,
            recipient_id: existing.recipient_id,
            action,
            summary: format!(
                "Duplicate message idempotently merged into #{}.",
                existing.id
            ),
        });
    }

    let resolution_state = if req.kind.requires_resolution() {
        ResolutionState::Pending
    } else {
        ResolutionState::None
    };
    let ts = now();
    let event_id = db.event(
        "orch_message_sent",
        json!({
            "version": sender.plan_version,
            "sender_id": sender.node_id,
            "sender_generation": sender.generation,
            "recipient_id": recipient.node_id,
            "recipient_generation": recipient.generation,
            "kind": req.kind.as_str(),
            "delivery": req.delivery.as_str(),
            "reply_to": req.reply_to,
            "ref_message_ids": req.ref_message_ids,
            "evidence_refs": req.evidence_refs,
            "summary": body,
            "session_id": session_id,
        }),
        Some(task),
        run,
    )?;

    db.execute(
        "INSERT INTO work_messages (
            event_id, root_task_id, task_revision, plan_version,
            sender_id, sender_generation, recipient_id, recipient_generation,
            kind, delivery_mode, delivery_state, resolution_state,
            thread_root_id, hop_count, reply_to_id, ref_message_ids_json,
            body, evidence_refs_json, dedupe_key, observed_session_id,
            created_at, updated_at
        ) VALUES (
            ?1,?2,?3,?4,
            ?5,?6,?7,?8,
            ?9,?10,'saved',?11,
            NULL,0,?12,?13,
            ?14,?15,?16,NULL,
            ?17,?17
        )",
        params![
            event_id,
            sender.root_task_id,
            sender.task_revision,
            sender.plan_version,
            sender.node_id,
            sender.generation as i64,
            recipient.node_id,
            recipient.generation as i64,
            req.kind.as_str(),
            req.delivery.as_str(),
            resolution_state.as_str(),
            req.reply_to,
            (!req.ref_message_ids.is_empty())
                .then(|| serialize_json(&req.ref_message_ids))
                .transpose()?,
            body,
            (!req.evidence_refs.is_empty())
                .then(|| serialize_json(&req.evidence_refs))
                .transpose()?,
            dedupe_key,
            ts,
        ],
    )?;
    let msg_id = db.last_insert_rowid();

    if let Some(reply_id) = req.reply_to
        && publication != Publication::WorkflowReply
        && matches!(req.kind, MessageKind::Reply | MessageKind::Guidance)
        && !effective_material(db, &get_message(db, reply_id)?)?
    {
        let new_res = if downward {
            ResolutionState::Adjudicated
        } else {
            ResolutionState::Addressed
        };
        db.execute(
            "UPDATE work_messages SET resolution_state=CASE WHEN resolution_state='pending' THEN ?2 ELSE resolution_state END,
                delivery_state='answered', updated_at=?3 WHERE id=?1",
            params![reply_id, new_res.as_str(), ts],
        )?;
    }
    if downward {
        for &ref_id in &req.ref_message_ids {
            if effective_material(db, &get_message(db, ref_id)?)? {
                continue;
            }
            db.execute(
                "UPDATE work_messages SET resolution_state='adjudicated', updated_at=?2
                 WHERE id=?1 AND resolution_state IN ('pending','addressed')",
                params![ref_id, ts],
            )?;
        }
    }

    let stored = get_message(db, msg_id)?;
    let action = route_action(&stored, &recipient, relation);
    changed();

    Ok(SendOutcome {
        message_id: msg_id,
        created: true,
        recipient_id: recipient.node_id.clone(),
        action,
        summary: format!(
            "Saved message #{} -> {} ({}, {}). Does not mean the recipient has adopted or accepted it.",
            msg_id,
            recipient.display_id(),
            req.kind.as_str(),
            req.delivery.as_str()
        ),
    })
}

fn route_action(msg: &WorkMessage, recipient: &WorkNode, relation: Relation) -> DispatchAction {
    if msg.delivery_mode == DeliveryMode::Wait && relation == Relation::Parent {
        return DispatchAction::BlockingParentWait {
            message_id: msg.id,
            parent_id: recipient.node_id.clone(),
        };
    }
    if msg.delivery_mode == DeliveryMode::Queue {
        return DispatchAction::Queued {
            message_id: msg.id,
            target_node_id: recipient.node_id.clone(),
        };
    }
    if relation == Relation::Parent
        && matches!(
            msg.kind,
            MessageKind::Question | MessageKind::Escalate | MessageKind::Challenge
        )
    {
        return DispatchAction::WakeCoordinator {
            message_id: msg.id,
            target_node_id: recipient.node_id.clone(),
        };
    }
    match recipient.work_state {
        WorkState::Working => DispatchAction::LiveSteer {
            message_id: msg.id,
            target_node_id: recipient.node_id.clone(),
        },

        _ => DispatchAction::Queued {
            message_id: msg.id,
            target_node_id: recipient.node_id.clone(),
        },
    }
}

#[allow(clippy::too_many_arguments)]
pub fn record_delivery(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    recipient_id: &str,
    session_id: &str,
    message_ids: &[i64],
    state: DeliveryState,
    summary: &str,
) -> Result<()> {
    if message_ids.is_empty() {
        return Ok(());
    }
    crate::workflow::task_definition(task)?;
    if let Some(run_id) = run {
        ensure!(db.run_is_current(task, run_id)?, StaleTask(task.id.clone()));
    }
    let ts = now();
    let recipient = get_node(db, recipient_id)?;
    ensure!(
        recipient.root_task_id == task.id
            && recipient.task_revision == task.revision
            && recipient.plan_version == super::dag::plan_version(task)
            && recipient.work_state != WorkState::Cancelled
            && !session_id.trim().is_empty()
            && matches!(
                state,
                DeliveryState::Queued | DeliveryState::Observed | DeliveryState::Deferred
            ),
        "Invalid message delivery receipt."
    );
    let mut accepted = Vec::new();
    for &id in message_ids {
        if db.execute(
            "UPDATE work_messages
             SET delivery_state=?2,
                 observed_session_id=CASE WHEN ?2='observed' THEN ?3 ELSE observed_session_id END,
                 updated_at=?4
             WHERE id=?1 AND recipient_id=?5 AND recipient_generation=?6
               AND delivery_state IN ('saved','queued','deferred')
               AND delivery_state != ?2
               AND sender_generation=(SELECT generation FROM work_nodes WHERE node_id=work_messages.sender_id AND work_state!='cancelled')",
            params![
                id,
                state.as_str(),
                session_id,
                ts,
                recipient_id,
                recipient.generation as i64
            ],
        )? == 1 {
            accepted.push(id);
        }
    }
    if !accepted.is_empty() {
        db.event(
            "orch_message_delivery",
            json!({
                "version": recipient.plan_version,
                "node_id": recipient_id,
                "session_id": session_id,
                "status": state.as_str(),
                "ids": accepted,
                "summary": summary,
            }),
            Some(task),
            run,
        )?;
        changed();
    }
    Ok(())
}

pub fn pull_live_steer(
    db: &Db<'_>,
    node_id: &str,
    expected_gen: u64,
    after_id: i64,
) -> Result<Vec<WorkMessage>> {
    let node = ensure_generation(db, node_id, expected_gen)?;
    ensure!(
        node.work_state != WorkState::Cancelled,
        "Cancelled recipient."
    );
    db.rows(
        "SELECT * FROM work_messages
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
           AND recipient_id=?4 AND recipient_generation=?5
           AND id>?6
           AND delivery_mode IN ('auto','steer')
           AND delivery_state IN ('saved','deferred')
           AND sender_generation=(SELECT generation FROM work_nodes WHERE node_id=work_messages.sender_id AND work_state!='cancelled')
         ORDER BY id ASC",
        params![
            node.root_task_id,
            node.task_revision,
            node.plan_version,
            node.node_id,
            node.generation as i64,
            after_id,
        ],
        WorkMessage::from_row,
    )
}

pub(super) fn record_supervisor_reply(
    db: &Db<'_>,
    task: &Task,
    (sender_key, recipient_key): (&str, &str),
    body: &str,
    session_id: &str,
    event: i64,
    kind: MessageKind,
) -> Result<()> {
    let Some(sender) = super::dag::find_research_node(db, task, sender_key)? else {
        return Ok(());
    };
    let Some(recipient) = super::dag::find_research_node(db, task, recipient_key)? else {
        return Ok(());
    };
    let trimmed = body.trim();
    if trimmed.is_empty() || sender.work_state == WorkState::Cancelled {
        return Ok(());
    }
    let clean_body: String = redact(trimmed).chars().take(2000).collect();
    if clean_body.is_empty() {
        return Ok(());
    }
    send_message(
        db,
        task,
        None,
        &sender.node_id,
        sender.generation,
        Some(session_id),
        &SendMessageRequest {
            to: recipient.node_id,
            kind,
            delivery: DeliveryMode::Queue,
            message: clean_body,
            evidence_refs: Vec::new(),
            reply_to: None,
            ref_message_ids: Vec::new(),
            request_id: Some(format!("bd-{event}")),
        },
    )?;
    Ok(())
}

// --- A09 directed delivery, adjudication, and approval cursor ---

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EvidenceCursor {
    pub message_seq: i64,
    pub amendment_seq: i64,
    #[serde(skip_serializing_if = "zero")]
    pub adjudication_seq: i64,
    pub submission_digest: String,
}

#[derive(Clone, Debug)]
pub struct ApprovalGate {
    pub allowed: bool,
    pub reasons: Vec<String>,
    pub pending_material: Vec<serde_json::Value>,
    pub unread: Vec<serde_json::Value>,
    pub cursor: EvidenceCursor,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdjudicationRequest {
    pub message_ids: Vec<i64>,
    pub disposition: String,
    pub rationale: String,
    #[serde(default)]
    pub affected_goals: Vec<String>,
    #[serde(default)]
    pub material: Option<bool>,
    #[serde(default)]
    pub revises: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AdjudicationReceipt {
    pub receipt_id: i64,
    pub created: bool,
    pub disposition: String,
    pub message_ids: Vec<i64>,
    pub material: bool,
    pub summary: String,
}

pub fn adjudicate_dispute_schema() -> serde_json::Value {
    json!({
        "name": "adjudicate_dispute",
        "description": "Record one decision for directed dispute message ids. Cite the rationale and the affected goals. adopted and rejected close the dispute. needs_evidence and user_decision keep a material dispute open. Replay of the same decision returns the existing receipt. A different decision requires revises set to that receipt id.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["message_ids", "disposition", "rationale"],
            "properties": {
                "message_ids": {"type": "array", "minItems": 1, "maxItems": 12, "items": {"type": "integer", "minimum": 1}},
                "disposition": {"type": "string", "enum": ["adopted", "rejected", "needs_evidence", "user_decision"]},
                "rationale": {"type": "string", "minLength": 1, "maxLength": 2000},
                "affected_goals": {"type": "array", "maxItems": 8, "items": {"type": "string", "minLength": 1, "maxLength": 200}},
                "material": {"type": "boolean"},
                "revises": {"type": "integer", "minimum": 1}
            }
        }
    })
}

fn zero(seq: &i64) -> bool {
    *seq == 0
}

fn effective_material(db: &Db<'_>, msg: &WorkMessage) -> Result<bool> {
    if material_message(msg) {
        return Ok(true);
    }
    Ok(db.scalar(
        "SELECT EXISTS(SELECT 1 FROM events e JOIN json_each(e.data,'$.message_ids') item
        WHERE e.task_id=?1 AND e.revision=?2 AND e.kind='orch_adjudication'
        AND item.value=?3 AND json_extract(e.data,'$.material')=1)",
        params![msg.root_task_id, msg.task_revision, msg.id],
    )?)
}

fn has_material_reference(msg: &WorkMessage) -> bool {
    msg.evidence_refs
        .iter()
        .any(|r| r.starts_with("submission:") || r.starts_with("kind:"))
}

fn material_message(msg: &WorkMessage) -> bool {
    match msg.kind {
        MessageKind::Challenge | MessageKind::Escalate => true,
        MessageKind::Finding => has_material_reference(msg),
        _ => false,
    }
}

/// A routing change must not retire an unanswered material issue. The original
/// send event retains attribution. Rebind the live inbox row to the lead's
/// private queue so neither replacement endpoint inherits the old message.
/// Keep the message ID for adjudication chains and grouped decisions.
pub(super) fn supersede_messages(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    retiring: &str,
    ts: i64,
) -> Result<()> {
    let plan = super::workflow::version(task)?;
    let affected = db.rows(
        "SELECT * FROM work_messages WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
         AND (sender_id=?4 OR recipient_id=?4) AND delivery_state<>'superseded'
         AND resolution_state IN ('none','pending') ORDER BY id",
        params![task.id, task.revision, plan, retiring],
        WorkMessage::from_row,
    )?;
    for msg in affected {
        if !effective_material(db, &msg)? {
            continue;
        }
        let root = super::dag::find_root_node(db, &task.id, task.revision, plan)?
            .context("A material dispute needs an active lead before reassignment.")?;
        ensure!(
            root.node_id != retiring && root.work_state != WorkState::Cancelled,
            "A material dispute cannot be retired without its owner."
        );
        let event=db.event("orch_dispute_transfer",json!({
            "version":plan,"message_ids":[msg.id],"original_event_id":msg.event_id,
            "original_sender":msg.sender_id,"sender_generation":msg.sender_generation,
            "original_recipient":msg.recipient_id,"recipient_generation":msg.recipient_generation,
            "delivery_state":msg.delivery_state.as_str(),"observed_session_id":msg.observed_session_id,
            "owner_node_id":root.node_id,"owner_generation":root.generation,
            "reason":"assignment_replaced"
        }),Some(task),run)?;
        db.execute(
            "UPDATE work_messages SET event_id=?2,sender_id=?3,sender_generation=?4,
            recipient_id=?3,recipient_generation=?4,dedupe_key=?5,delivery_state='saved',
            resolution_state='pending',observed_session_id=NULL,updated_at=?6 WHERE id=?1",
            params![
                msg.id,
                event,
                root.node_id,
                root.generation,
                format!("transfer:{}", msg.id),
                ts
            ],
        )?;
        changed();
    }
    db.execute(
        "UPDATE work_messages SET delivery_state='superseded', updated_at=?2
         WHERE (sender_id=?1 OR recipient_id=?1)
           AND (delivery_state IN ('saved','queued','deferred') OR resolution_state='pending')",
        params![retiring, ts],
    )?;
    Ok(())
}

fn transferred(msg: &WorkMessage) -> bool {
    msg.sender_id == msg.recipient_id && msg.dedupe_key.starts_with("transfer:")
}

fn surfaced(kind: MessageKind) -> bool {
    matches!(
        kind,
        MessageKind::Finding
            | MessageKind::Challenge
            | MessageKind::Question
            | MessageKind::UpdateRequest
            | MessageKind::Escalate
    )
}

fn intent_of(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Challenge => "request_review",
        MessageKind::UpdateRequest => "request_update",
        MessageKind::Question => "question",
        MessageKind::Escalate => "critical_evidence",
        _ => "inform",
    }
}

struct Nodes {
    by_id: std::collections::HashMap<String, WorkNode>,
}

fn load_nodes(db: &Db<'_>, task: &Task) -> Result<(i64, Nodes)> {
    let plan = super::workflow::version(task)?;
    let by_id = super::dag::nodes_by_depth(db, &task.id, task.revision, plan)?
        .into_iter()
        .map(|node| (node.node_id.clone(), node))
        .collect();
    Ok((plan, Nodes { by_id }))
}

enum Class {
    Skip,
    Invalid { reason: &'static str },
    Open { material: bool },
}

fn classify(msg: &WorkMessage, nodes: &Nodes, material: bool) -> Class {
    if !surfaced(msg.kind) && !material {
        return Class::Skip;
    }
    let Some(sender) = nodes.by_id.get(&msg.sender_id) else {
        return Class::Invalid {
            reason: "missing_node",
        };
    };
    let Some(recipient) = nodes.by_id.get(&msg.recipient_id) else {
        return Class::Invalid {
            reason: "missing_node",
        };
    };
    if msg.delivery_state == DeliveryState::Superseded
        || (msg.delivery_state == DeliveryState::Answered
            && !(material && msg.resolution_state == ResolutionState::Pending))
        || matches!(
            msg.resolution_state,
            ResolutionState::Adjudicated | ResolutionState::Dismissed | ResolutionState::Addressed
        )
    {
        return Class::Skip;
    }
    if sender.work_state == WorkState::Cancelled || recipient.work_state == WorkState::Cancelled {
        return Class::Invalid {
            reason: "cancelled_node",
        };
    }
    if msg.sender_generation != sender.generation
        || msg.recipient_generation != recipient.generation
    {
        return Class::Invalid {
            reason: "stale_generation",
        };
    }
    let to_lead = recipient.parent_id.is_none();
    let offline = !matches!(
        recipient.work_state,
        WorkState::Working | WorkState::Cancelled
    );
    if recipient.policy.independent && !to_lead {
        return Class::Invalid {
            reason: "isolated_recipient",
        };
    }
    if !(to_lead || offline || material) {
        return Class::Skip;
    }
    if msg.observed_session_id.is_some()
        && !material
        && msg.resolution_state == ResolutionState::None
    {
        return Class::Skip;
    }
    Class::Open { material }
}

fn public_node(node: &WorkNode) -> String {
    node.node_key
        .clone()
        .unwrap_or_else(|| node.node_id.clone())
}

fn row_for(msg: &WorkMessage, nodes: &Nodes, class: &Class) -> serde_json::Value {
    let sender = nodes.by_id.get(&msg.sender_id);
    let recipient = nodes.by_id.get(&msg.recipient_id);
    let (summary, receipt, invalidation, material) = match class {
        Class::Invalid { reason } => (
            format!("Message #{} was not delivered ({reason}).", msg.id),
            format!("not delivered: {reason}"),
            Some(*reason),
            false,
        ),
        Class::Open { material } => {
            let receipt = match &msg.observed_session_id {
                Some(session) => format!("entered session {session}; still unresolved"),
                None => format!(
                    "Message #{} is {}; not entered a recipient session",
                    msg.id,
                    msg.delivery_state.as_str()
                ),
            };
            (
                msg.body.clone(),
                receipt,
                None,
                *material || has_material_reference(msg),
            )
        }
        Class::Skip => unreachable!("skipped messages are not rendered"),
    };
    let mut row = json!({
        "id": msg.event_id,
        "message_id": msg.id,
        "sender": sender.map(public_node).unwrap_or_else(|| msg.sender_id.clone()),
        "sender_generation": msg.sender_generation,
        "recipient": recipient.map(public_node).unwrap_or_else(|| msg.recipient_id.clone()),
        "recipient_generation": msg.recipient_generation,
        "summary": summary,
        "delivery": msg.delivery_mode.as_str(),
        "intent": intent_of(msg.kind),
        "delivery_state": msg.delivery_state.as_str(),
        "resolution_state": msg.resolution_state.as_str(),
        "observed_session_id": msg.observed_session_id,
        "receipt": receipt,
        "material": material,
        "evidence_refs": if invalidation.is_some() { Vec::<String>::new() } else { msg.evidence_refs.clone() },
    });
    if transferred(msg) {
        row["sender"] = json!("retired_assignment");
        row["owner_node_id"] = json!(msg.recipient_id);
        row["transfer_event_id"] = json!(msg.event_id);
        row["intent"] = json!("critical_evidence");
        row["summary"] = json!(format!(
            "Unresolved dispute #{} from a replaced assignment. Recheck against current evidence before ruling. Historical message: {}",
            msg.id, msg.body
        ));
    }
    if let Some(reason) = invalidation {
        row["invalidation"] = json!(reason);
    } else if let Some(session) = &msg.observed_session_id {
        row["summary"] = json!(format!(
            "Message #{} already entered session {session} and is still unresolved.",
            msg.id
        ));
        row["compact"] = json!(true);
    }
    row
}

/// Directed findings, supplements, retractions, and disputes for the next
/// synthesis or review prompt. Stale generations carry an invalidation and no body.
fn directed_for_prompt(
    db: &Db<'_>,
    task: &Task,
    after_event: i64,
    plan: i64,
    nodes: Nodes,
) -> Result<Vec<serde_json::Value>> {
    let messages = list_messages(db, &task.id, task.revision, plan)?;
    let mut rows = Vec::new();
    for msg in messages {
        if msg.event_id <= after_event {
            continue;
        }
        let class = classify(&msg, &nodes, effective_material(db, &msg)?);
        if matches!(class, Class::Skip) {
            continue;
        }
        let mut row = row_for(&msg, &nodes, &class);
        if matches!(class, Class::Open { material: true })
            && (msg.observed_session_id.is_some() || transferred(&msg))
        {
            // A retry needs the last decision receipt to revise a pending disposition.
            let prior:Option<serde_json::Value>=db.scalar(
                "SELECT json_set(data,'$.receipt_id',id) FROM events WHERE task_id=?1 AND revision=?2 AND kind='orch_adjudication'
                 AND EXISTS(SELECT 1 FROM json_each(events.data,'$.message_ids') WHERE value=?3) ORDER BY id DESC LIMIT 1",
                params![task.id,task.revision,msg.id]).optional()?;
            if let Some(prior) = prior {
                row["prior_adjudication"] = prior;
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

pub(super) fn message_cursor(db: &Db<'_>, task: &Task, plan: i64) -> Result<i64> {
    Ok(db.scalar(
        "SELECT coalesce(max(id), 0) FROM work_messages
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3",
        params![task.id, task.revision, plan],
    )?)
}

pub fn evidence_cursor(db: &Db<'_>, task: &Task) -> Result<EvidenceCursor> {
    cursor_except_run(db, task, None)
}

pub(crate) fn cursor_except_run(
    db: &Db<'_>,
    task: &Task,
    exclude_rulings_from: Option<&str>,
) -> Result<EvidenceCursor> {
    let plan = super::workflow::version(task)?;
    let message_seq = message_cursor(db, task, plan)?;
    let amendment_seq: i64 = db.scalar(
        "SELECT coalesce(max(id), 0) FROM events
         WHERE task_id=?1 AND revision=?2 AND kind='research_report_amendment'
         AND coalesce(json_extract(data,'$.version'),?3)=?3",
        params![task.id, task.revision, plan],
    )?;
    let scope = super::workflow::State::load(&task.data)?.scope(task)?;
    let submission_digest = super::records::submission_ids_digest(db, &scope)?;
    let adjudication_seq: i64 = db.scalar(
        "SELECT coalesce(max(e.id),0) FROM events e JOIN json_each(e.data,'$.message_ids') ids
         JOIN work_messages m ON m.id=ids.value
         WHERE e.task_id=?1 AND e.revision=?2 AND e.kind IN ('orch_adjudication','orch_dispute_transfer')
          AND m.root_task_id=?1 AND m.task_revision=?2 AND m.plan_version=?3
          AND (e.kind='orch_dispute_transfer' OR ?4 IS NULL OR e.run_id IS NOT ?4)",
        params![task.id, task.revision, plan, exclude_rulings_from],
    )?;
    Ok(EvidenceCursor {
        adjudication_seq,
        message_seq,
        amendment_seq,
        submission_digest,
    })
}

fn ref_only(msg: &WorkMessage) -> serde_json::Value {
    json!({
        "message_id": msg.id,
        "kind": msg.kind.as_str(),
        "delivery_state": msg.delivery_state.as_str(),
        "resolution_state": msg.resolution_state.as_str(),
    })
}

pub fn approval_gate(db: &Db<'_>, task: &Task) -> Result<ApprovalGate> {
    let cursor = evidence_cursor(db, task)?;
    let (plan, nodes) = load_nodes(db, task)?;
    let messages = list_messages(db, &task.id, task.revision, plan)?;
    let mut reasons = Vec::new();
    let mut pending_material = Vec::new();
    let mut unread = Vec::new();
    for msg in &messages {
        match classify(msg, &nodes, effective_material(db, msg)?) {
            Class::Skip | Class::Invalid { .. } => {}
            Class::Open { material } => {
                let fresh = matches!(
                    msg.delivery_state,
                    DeliveryState::Saved | DeliveryState::Queued | DeliveryState::Deferred
                );
                if fresh {
                    reasons.push(format!(
                        "Directed message #{} is {} and has not entered a recipient session.",
                        msg.id,
                        msg.delivery_state.as_str()
                    ));
                    unread.push(ref_only(msg));
                } else if material
                    && matches!(
                        msg.resolution_state,
                        ResolutionState::None | ResolutionState::Pending
                    )
                {
                    reasons.push(format!(
                        "Material dispute #{} is unresolved. Adjudicate it with a rationale and affected goals before overall approval.",
                        msg.id
                    ));
                    pending_material.push(ref_only(msg));
                }
            }
        }
    }
    Ok(ApprovalGate {
        allowed: reasons.is_empty(),
        reasons,
        pending_material,
        unread,
        cursor,
    })
}

pub fn ensure_can_approve(db: &Db<'_>, task: &Task) -> Result<()> {
    let gate = approval_gate(db, task)?;
    ensure!(
        gate.allowed,
        "{}",
        if gate.reasons.is_empty() {
            "Overall approval is blocked.".to_owned()
        } else {
            gate.reasons.join(" ")
        }
    );
    Ok(())
}

/// A stored approval is not current delivery when the gate is closed or a later
/// message or amendment arrived. Reviews without a cursor keep their old meaning
/// unless the gate itself is closed.
pub fn review_needs_rerun(
    db: &Db<'_>,
    task: &Task,
    review_body: &serde_json::Value,
) -> Result<bool> {
    let gate = approval_gate(db, task)?;
    if !gate.allowed {
        return Ok(true);
    }
    let Some(seq) = review_body["message_seq"].as_i64() else {
        return Ok(false);
    };
    let amend = review_body["amendment_seq"].as_i64().unwrap_or(0);
    Ok(gate.cursor.message_seq > seq
        || gate.cursor.amendment_seq > amend
        || gate.cursor.adjudication_seq
            > review_body["adjudication_seq"].as_i64().unwrap_or_default())
}

/// Record that these ids were placed in a recipient prompt. `saved` stays until
/// this runs. Stale generations are left untouched.
/// A previous recipient's delayed RPC must not acknowledge a new transfer.
pub(crate) fn record_context_entry(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    session: &str,
    context: &serde_json::Value,
    ids: &[i64],
) -> Result<Vec<i64>> {
    let mut current = Vec::new();
    for &id in ids {
        let message = get_message(db, id)?;
        if !transferred(&message)
            || ["untrusted_findings", "untrusted_disputes"]
                .iter()
                .any(|key| {
                    crate::array_items(&context[*key]).any(|r| {
                        r["message_id"] == id && r["transfer_event_id"] == message.event_id
                    })
                })
        {
            current.push(id);
        }
    }
    record_prompt_entry(db, task, Some(run), session, &current)
}

pub fn record_prompt_entry(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    session: &str,
    message_ids: &[i64],
) -> Result<Vec<i64>> {
    if message_ids.is_empty() || session.trim().is_empty() {
        return Ok(Vec::new());
    }
    if let Some(run_id) = run {
        ensure!(db.run_is_current(task, run_id)?, StaleTask(task.id.clone()));
    }
    let ts = now();
    let mut updated = Vec::new();
    for &id in message_ids {
        let changed = db.execute(
            "UPDATE work_messages SET delivery_state='observed', observed_session_id=?2, updated_at=?3
             WHERE id=?1 AND root_task_id=?4 AND task_revision=?5 AND plan_version=?6
               AND delivery_state IN ('saved','queued','deferred')
               AND sender_generation=(SELECT generation FROM work_nodes WHERE node_id=work_messages.sender_id)
               AND recipient_generation=(SELECT generation FROM work_nodes WHERE node_id=work_messages.recipient_id)",
            params![id, session, ts, task.id,task.revision,super::workflow::version(task)?],
        )?;
        if changed > 0 {
            updated.push(id);
        }
    }
    if !updated.is_empty() {
        db.event(
            "orch_message_delivery",
            json!({
                "status": "observed",
                "ids": updated,
                "session_id": session,
                "summary": "directed message entered the recipient prompt",
            }),
            Some(task),
            run,
        )?;
        changed();
    }
    Ok(updated)
}

pub fn prompt_message_ids(context: &serde_json::Value) -> Vec<i64> {
    let mut ids = Vec::new();
    for key in ["untrusted_findings", "untrusted_disputes"] {
        for item in crate::array_items(&context[key]) {
            if item["invalidation"].is_string()
                || item["compact"] == true
                || item["sender_copy"] == true
            {
                continue;
            }
            let state = item["delivery_state"].as_str().unwrap_or("");
            if matches!(state, "saved" | "queued" | "deferred")
                && let Some(id) = item["message_id"].as_i64()
            {
                ids.push(id);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn ancestor(nodes: &Nodes, root: &WorkNode, node: &WorkNode) -> bool {
    let mut current = Some(node);
    let mut guard = 0;
    while let Some(node) = current {
        if node.node_id == root.node_id {
            return true;
        }
        current = node.parent_id.as_ref().and_then(|id| nodes.by_id.get(id));
        guard += 1;
        if guard > 16 {
            break;
        }
    }
    false
}

fn normalize_goals(goals: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for goal in goals {
        let goal = goal.trim();
        if goal.is_empty() {
            continue;
        }
        ensure!(
            goal.chars().count() <= 200,
            "Each affected goal must be at most 200 characters."
        );
        ensure!(
            redact(goal) == goal,
            "Remove sensitive tokens from affected goals."
        );
        out.push(goal.to_owned());
    }
    ensure!(out.len() <= 8, "At most 8 affected goals.");
    Ok(out)
}

fn adjudication_payload(
    ids: &[i64],
    disposition: &str,
    rationale: &str,
    goals: &[String],
    material: bool,
) -> serde_json::Value {
    json!({
        "message_ids": ids,
        "disposition": disposition,
        "rationale": rationale,
        "affected_goals": goals,
        "material": material,
    })
}

fn latest_adjudication(
    db: &Db<'_>,
    task: &Task,
    ids: &[i64],
) -> Result<Option<(i64, serde_json::Value)>> {
    let rows: Vec<(i64, String)> = db.rows(
        "SELECT id, data FROM events
         WHERE task_id=?1 AND kind='orch_adjudication' ORDER BY id",
        params![task.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut found = None;
    for (id, data) in rows {
        let value: serde_json::Value =
            serde_json::from_str(&data).unwrap_or(serde_json::Value::Null);
        let stored = value["message_ids"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_i64)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if stored.iter().any(|id| ids.contains(id)) {
            ensure!(
                stored == ids,
                "An earlier adjudication covers an overlapping message set. Revise that receipt explicitly."
            );
            found = Some((id, value));
        }
    }
    Ok(found)
}

pub fn adjudicate(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    caller_id: &str,
    caller_gen: u64,
    session: Option<&str>,
    req: &AdjudicationRequest,
) -> Result<AdjudicationReceipt> {
    if let Some(run_id) = run {
        ensure!(db.run_is_current(task, run_id)?, StaleTask(task.id.clone()));
    }
    let caller = ensure_generation(db, caller_id, caller_gen)?;
    ensure!(
        caller.root_task_id == task.id && caller.work_state != WorkState::Cancelled,
        "Caller cannot adjudicate this task."
    );
    let disposition = req.disposition.trim();
    ensure!(
        matches!(
            disposition,
            "adopted" | "rejected" | "needs_evidence" | "user_decision"
        ),
        "Disposition must be adopted, rejected, needs_evidence, or user_decision."
    );
    let rationale = req.rationale.trim();
    ensure!(
        !rationale.is_empty() && rationale.chars().count() <= 2000,
        "Adjudication rationale must be between 1 and 2000 characters."
    );
    ensure!(
        redact(rationale) == rationale,
        "Remove sensitive tokens from the adjudication rationale."
    );
    let mut ids = req.message_ids.clone();
    ids.sort_unstable();
    ids.dedup();
    ensure!(
        !ids.is_empty(),
        "Adjudication needs at least one message id."
    );
    let (_plan, nodes) = load_nodes(db, task)?;
    let mut messages = Vec::new();
    for id in &ids {
        let msg = get_message(db, *id)?;
        ensure!(
            msg.root_task_id == task.id
                && msg.task_revision == caller.task_revision
                && msg.plan_version == caller.plan_version
                && msg.delivery_state != DeliveryState::Superseded,
            "Message #{id} is not an open message in this task version."
        );
        let recipient = nodes
            .by_id
            .get(&msg.recipient_id)
            .with_context(|| format!("Message #{id} has no recipient."))?;
        let sender = nodes
            .by_id
            .get(&msg.sender_id)
            .with_context(|| format!("Message #{id} has no sender."))?;
        ensure!(
            msg.sender_generation == sender.generation
                && msg.recipient_generation == recipient.generation
                && sender.work_state != WorkState::Cancelled
                && recipient.work_state != WorkState::Cancelled,
            "Message #{id} is stale for the current generation."
        );
        ensure!(
            msg.observed_session_id.is_some(),
            "Message #{id} has not entered a recipient session."
        );
        let allowed = caller.node_id == recipient.node_id
            || (caller.parent_id.is_none() && !recipient.policy.independent)
            || ancestor(&nodes, &caller, recipient);
        ensure!(
            allowed && !caller.policy.independent,
            "Caller cannot adjudicate message #{id}."
        );
        messages.push(msg);
    }
    let mut inferred = false;
    for message in &messages {
        inferred |= effective_material(db, message)?;
    }
    let material = inferred || req.material == Some(true);
    let goals = normalize_goals(&req.affected_goals)?;
    if material {
        ensure!(
            !goals.is_empty(),
            "A material adjudication must name at least one affected goal."
        );
    }
    let payload = adjudication_payload(&ids, disposition, rationale, &goals, material);
    let prior = latest_adjudication(db, task, &ids)?;
    ensure!(
        req.revises.is_none() || prior.is_some(),
        "Unknown preceding adjudication."
    );
    if let Some((receipt_id, prior)) = prior {
        let same = prior["disposition"] == payload["disposition"]
            && prior["rationale"] == payload["rationale"]
            && prior["affected_goals"] == payload["affected_goals"]
            && prior["material"] == payload["material"];
        if same {
            return Ok(AdjudicationReceipt {
                receipt_id,
                created: false,
                disposition: disposition.to_owned(),
                message_ids: ids,
                material,
                summary: format!("Duplicate adjudication merged into receipt #{receipt_id}."),
            });
        }
        ensure!(
            req.revises == Some(receipt_id),
            "A different adjudication is already recorded as receipt #{receipt_id}. Pass revises={receipt_id} to record a revision. The original was kept."
        );
    }
    let resolution = if !material && matches!(disposition, "needs_evidence" | "user_decision") {
        ResolutionState::Addressed
    } else {
        match disposition {
            "adopted" => ResolutionState::Adjudicated,
            "rejected" => ResolutionState::Dismissed,
            "needs_evidence" | "user_decision" => ResolutionState::Pending,
            _ => unreachable!("disposition checked"),
        }
    };
    let ts = now();
    let mut record = payload;
    record["owner_node_id"] = json!(caller.node_id);
    record["owner_generation"] = json!(caller.generation);
    record["session_id"] = json!(session);
    record["revises"] = json!(req.revises);
    let receipt_id = db.event("orch_adjudication", record, Some(task), run)?;
    for msg in &messages {
        db.execute(
            "UPDATE work_messages SET resolution_state=?2, updated_at=?3,
             delivery_state=CASE WHEN delivery_state='answered' AND ?2='pending' THEN 'observed' ELSE delivery_state END WHERE id=?1",
            params![msg.id, resolution.as_str(), ts],
        )?;
    }
    changed();
    Ok(AdjudicationReceipt {
        receipt_id,
        created: true,
        disposition: disposition.to_owned(),
        message_ids: ids,
        material,
        summary: format!(
            "Adjudication #{receipt_id} recorded as {disposition}. Saved or observed delivery is unchanged."
        ),
    })
}
