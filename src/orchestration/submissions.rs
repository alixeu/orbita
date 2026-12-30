//! Persist one settled Pi reply and its node transition atomically.
//! Rejections retain only a diagnostic, never the unsafe answer.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::orchestration::mailbox::{self, SendMessageRequest};
use crate::orchestration::model::{DeliveryMode, MessageKind, WorkNode, WorkState};
use crate::orchestration::records::{self, PageSlice, Record, RecordKind, Scope};
use crate::store::{Db, Task};
use crate::{now, redact};

pub(crate) const MAX_SUMMARY_SCALARS: usize = 4_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmissionLease {
    pub scope: Scope,
    pub node_id: String,
    pub generation: i64,
    pub invocation_id: String,
    /// e.g. "research.assigned" | "research.followup" | "research.revision"
    pub purpose: String,
    pub assignment_key: String,
    pub input_digest: String,
    /// An isolated researcher must submit the full report based on the brief.
    pub independent: bool,
    /// Present for follow-up probes: links to the accepted original submission without overwriting it.
    pub parent_submission_id: Option<String>,
    /// Present for follow-up probes: exact non-blank question issued by the coordinator.
    pub probe_question: Option<String>,
    pub model_identity: Option<Value>,
    pub policy_digest: String,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidationError {
    pub code: String,
    pub field: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmitOutcome {
    pub ok: bool,
    pub recorded: bool,
    pub duplicate: bool,
    pub submission_id: Option<String>,
    pub needs_parent_accept: bool,
    pub error: Option<ValidationError>,
}

pub fn amend_submission_schema() -> Value {
    json!({
        "name": "amend_submission",
        "description": "Record a correction or retraction of an accepted report. The original text stays unchanged and read_submission attaches the latest amendment and its scope.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["submission_id", "kind", "scope", "statement"],
            "properties": {
                "submission_id": {"type": "string", "minLength": 1},
                "kind": {"type": "string", "enum": ["correction", "retraction"]},
                "scope": {"type": "string", "minLength": 1, "maxLength": 500},
                "statement": {"type": "string", "minLength": 1, "maxLength": 2000},
                "supersedes": {"type": "string", "minLength": 1, "maxLength": 500}
            }
        }
    })
}

pub fn read_submission_schema() -> Value {
    json!({
        "name": "read_submission",
        "description": "Read an accepted submission's exact stored summary or report in Unicode-scalar pages without truncation. The original text is unchanged. Later corrections and retractions are attached and limit the claims that text can support.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["submission_id", "field"],
            "properties": {
                "submission_id": {"type": "string", "minLength": 1},
                "field": {"type": "string", "enum": ["summary", "report"]},
                "offset": {"type": "integer", "minimum": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": records::MAX_PAGE_LIMIT}
            }
        }
    })
}

fn validate_reply(text: &str) -> Result<(), ValidationError> {
    if text.trim().is_empty() || text.contains('\0') {
        return Err(ValidationError {
            code: "empty_report".into(),
            field: "report".into(),
            message: "Expected a nonempty text reply.".into(),
        });
    }
    if redact(text) != text {
        return Err(ValidationError {
            code: "secret_detected".into(),
            field: "report".into(),
            message: "Remove credential-like tokens from the report.".into(),
        });
    }
    Ok(())
}

/// A retained idea authorizes only its own original report. A later revision
/// still refers to the original from the same assignment and epoch.
pub(super) fn original_report(
    db: &Db<'_>,
    task: &Task,
    scope: &Scope,
    node: &WorkNode,
) -> Result<Record> {
    let Some(crate::interaction::Node::Analyst(index)) = node
        .node_key
        .as_deref()
        .and_then(crate::interaction::Node::parse)
    else {
        bail!("Missing research assignment.");
    };
    ensure!(
        node.root_task_id == scope.task_id
            && node.task_revision == scope.revision
            && node.plan_version == scope.version
            && node.work_state != WorkState::Cancelled,
        "Stale research assignment."
    );
    let mut source = scope.clone();
    if let Some(id) = task.data["research_ideas"][index]["result"]["submission_id"].as_str() {
        let idea = records::get(db, id)?.context("Missing retained research report.")?;
        source.epoch = idea.scope.epoch;
        ensure!(
            idea.scope == source
                && source.epoch <= scope.epoch
                && idea.kind == RecordKind::Submission
                && idea.node_id.as_deref() == Some(&node.node_id)
                && idea.generation == Some(node.generation as i64)
                && matches!(
                    idea.body["submission_kind"].as_str(),
                    Some("original" | "revision")
                ),
            "Invalid retained research report."
        );
        if idea.body["submission_kind"] == "original" {
            return Ok(idea);
        }
    }
    records::list_for_node(
        db,
        &source,
        &node.node_id,
        node.generation as i64,
        RecordKind::Submission,
    )?
    .into_iter()
    .find(|r| r.body["submission_kind"] == "original")
    .context("Follow-up requires a committed original report.")
}

/// A workflow answer is opaque text, even if it looks like a tool payload.
/// Only the short summary is bounded. The report remains byte-for-byte intact.
pub(crate) fn submit_settled_tx(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    lease: &SubmissionLease,
    text: &str,
) -> Result<SubmitOutcome> {
    records::ensure_current(db, task, run)?;
    ensure!(
        lease
            .session_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
            && lease
                .model_identity
                .as_ref()
                .and_then(|model| model["canonical"].as_str())
                .is_some_and(|model| !model.trim().is_empty()),
        "Missing Pi session or model identity."
    );
    ensure!(
        lease.scope == crate::orchestration::workflow::State::load(&task.data)?.scope(task)?,
        "Stale research submission scope."
    );
    let (node, active) =
        records::active_invocation(db, &lease.scope, &lease.node_id, run, &lease.invocation_id)?;
    ensure!(
        matches!(
            lease.purpose.as_str(),
            "research.assigned" | "research.revision" | "research.followup"
        ) && !lease.policy_digest.trim().is_empty()
            && node.generation as i64 == lease.generation
            && active["independent"] == lease.independent
            && active["assignment_key"] == lease.assignment_key
            && active["purpose"] == lease.purpose
            && active["assignment_digest"] == lease.input_digest
            && active["policy_digest"] == lease.policy_digest
            && active["parent_submission_id"].as_str() == lease.parent_submission_id.as_deref(),
        "Submission does not match the active research invocation."
    );
    // Record foreign keys stay within an epoch. The immutable body carries
    // the explicit original ID when guidance moved the probe to a new epoch.
    let mut parent = lease.parent_submission_id.as_deref();
    if lease.purpose == "research.followup" {
        ensure!(
            lease
                .probe_question
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            "Missing follow-up question."
        );
        let original = original_report(db, task, &lease.scope, &node)?;
        ensure!(
            parent == Some(&original.id),
            "Unauthorized follow-up report."
        );
        if original.scope != lease.scope {
            parent = None;
        }
    }
    let summary: String = text.trim().chars().take(MAX_SUMMARY_SCALARS).collect();
    let canonical_payload = records::canonical_digest(&json!([
        {"status":"deliver", "summary":summary, "report":text},
        lease.assignment_key,
        lease.parent_submission_id,
    ]));

    // Check idempotency BEFORE checking state advancement caused by this very commit!
    let submission_key = format!(
        "{}:{}:{}",
        lease.node_id, lease.generation, lease.assignment_key
    );
    if let Some(existing) =
        records::by_operation(db, &lease.scope, RecordKind::Submission, &submission_key)?
    {
        let body = existing.body;
        ensure!(
            body["invocation_id"] == lease.invocation_id
                && existing.session_id == lease.session_id
                && body.get("model_identity") == lease.model_identity.as_ref()
                && body["probe_question"].as_str() == lease.probe_question.as_deref(),
            "A different research invocation already submitted this assignment."
        );
        if existing.input_digest == canonical_payload {
            return Ok(SubmitOutcome {
                ok: true,
                recorded: false,
                duplicate: true,
                submission_id: Some(existing.id),
                needs_parent_accept: body["needs_parent_accept"].as_bool().unwrap_or(false),
                error: None,
            });
        }
        bail!(
            "Idempotency conflict for submission key {submission_key:?}: payload differs from committed receipt {}.",
            existing.id
        );
    }

    // Check active lease for initial submissions (probes and lead-requested revisions execute on an already-completed node).
    let is_probe = lease.purpose == "research.followup";
    let is_revision = lease.purpose == "research.revision";
    if !is_probe && !is_revision {
        ensure!(
            !node.work_state.is_terminal(),
            "Node {} is already in terminal state {}.",
            node.node_id,
            node.work_state.as_str()
        );
    }

    if let Err(val_err) = validate_reply(text) {
        let attempt_key = format!("{}:agent_settled", lease.invocation_id);
        let attempt_body = json!({
            "invocation_id": lease.invocation_id,
            "error": val_err,
            "failed_field": val_err.field,
            "assignment_key": lease.assignment_key,
            "purpose": lease.purpose,
        });
        let (attempt, inserted) = records::insert_idempotent(
            db,
            &lease.scope,
            RecordKind::Attempt,
            &attempt_key,
            &canonical_payload,
            Some(&lease.node_id),
            Some(lease.generation),
            None,
            None,
            lease.session_id.as_deref(),
            &attempt_body,
        )?;
        if inserted {
            db.event(
                "research_submission_rejected",
                json!({
                    "version": lease.scope.version,
                    "epoch": lease.scope.epoch,
                    "node_id": lease.node_id,
                    "attempt_id": attempt.id,
                    "code": val_err.code,
                    "field": val_err.field,
                    "message": val_err.message,
                }),
                Some(task),
                Some(run),
            )?;
        }
        return Ok(SubmitOutcome {
            ok: false,
            recorded: false,
            duplicate: false,
            submission_id: None,
            needs_parent_accept: false,
            error: Some(val_err),
        });
    }

    let handled_event_seq = mailbox::message_cursor(db, task, lease.scope.version)?;
    // A supervised report stays pending until the lead accepts it.
    let needs_parent_accept = !is_probe
        && matches!(node.node_key.as_deref().and_then(crate::interaction::Node::parse),
            Some(crate::interaction::Node::Analyst(index)) if task.data["research_frame"]["analysts"][index]["review"] == true);

    let submission_kind = if is_revision {
        "revision"
    } else if is_probe {
        "supplement"
    } else {
        "original"
    };
    let effective_body = json!({
        "submission_kind": submission_kind,
        "parent_submission_id": lease.parent_submission_id,
        "invocation_id": lease.invocation_id,
        "status": "deliver",
        "summary": summary,
        "report": text,
        "independent": lease.independent,
        "assignment_key": lease.assignment_key,
        "probe_question": lease.probe_question,
        "model_identity": lease.model_identity,
        "policy_digest": lease.policy_digest,
        "needs_parent_accept": needs_parent_accept,
        "handled_event_seq": handled_event_seq,
        "report_digest": records::canonical_digest(&json!([summary, text])),
    });
    let (record, _) = records::insert_idempotent(
        db,
        &lease.scope,
        RecordKind::Submission,
        &submission_key,
        &canonical_payload,
        Some(&lease.node_id),
        Some(lease.generation),
        parent,
        None,
        lease.session_id.as_deref(),
        &effective_body,
    )?;

    // Emit a compact projection for usage and session history in the same transaction.
    // Readers page the full report from the immutable submission.
    let role = node.display_id();
    let manager = role
        .rsplit_once('.')
        .map_or("research_lead", |(parent, _)| parent);
    let preview = crate::orchestration::research::preview(&summary);
    db.event(
        "research_contribution",
        json!({
            "action":"research_analyze", "version":lease.scope.version, "epoch":lease.scope.epoch,
            "base":task.data["research_base"],
            "role_id":role, "sender":role, "manager":manager,"recipient":manager,
            "session_id":lease.session_id, "submission_id":record.id,
            "summary":preview, "contribution":{"role":node.title,"result":{
                "status":"evidence", "submission_id":record.id, "summary":preview
            }}
        }),
        Some(task),
        Some(run),
    )?;

    // Supplements never replace the node's original result.
    if !is_probe {
        let next_state = if needs_parent_accept {
            WorkState::ResultAvailable
        } else {
            WorkState::Completed
        };
        let node_ref = json!({
            "status": "delivered",
            "submission_id": record.id,
            "summary_preview": summary.chars().take(120).collect::<String>(),
            "summary_chars": summary.chars().count(),
            "has_report": true,
            "report_chars": text.chars().count(),
            "needs_parent_accept": needs_parent_accept,
            "handled_event_seq": handled_event_seq,
        });
        let ev = db.event(
            "orch_node_state",
            json!({
                "version": record.scope.version,
                "epoch": record.scope.epoch,
                "node_id": node.node_id,
                "generation": node.generation,
                "from": node.work_state.as_str(),
                "to": next_state.as_str(),
                "reason": "result_submitted",
                "submission_id": record.id,
                "needs_parent_accept": needs_parent_accept,
                "handled_event_seq": handled_event_seq,
            }),
            Some(task),
            Some(run),
        )?;
        db.execute(
            "UPDATE work_nodes
             SET work_state=?2, result_json=?3, last_event_id=?4, updated_at=?5
             WHERE node_id=?1",
            params![node.node_id, next_state.as_str(), node_ref, ev, now()],
        )?;
    } else {
        db.event(
            "research_supplement_recorded",
            json!({
                "version": lease.scope.version,
                "epoch": lease.scope.epoch,
                "node_id": lease.node_id,
                "submission_id": record.id,
                "parent_submission_id": lease.parent_submission_id,
                "needs_parent_accept": needs_parent_accept,
            }),
            Some(task),
            Some(run),
        )?;
    }

    Ok(SubmitOutcome {
        ok: true,
        recorded: true,
        duplicate: false,
        submission_id: Some(record.id),
        needs_parent_accept,
        error: None,
    })
}

fn submission(db: &Db<'_>, id: &str) -> Result<Record> {
    let record = records::get(db, id)?.context("Missing submission.")?;
    ensure!(
        record.kind == RecordKind::Submission,
        "Expected a submission."
    );
    Ok(record)
}

fn submission_node(db: &Db<'_>, record: &Record) -> Result<WorkNode> {
    let id = record
        .node_id
        .as_deref()
        .context("Missing submission node.")?;
    crate::orchestration::dag::get_node(db, id)
}

/// Paginate an accepted submission's exact stored `summary` or `report`.
#[allow(clippy::too_many_arguments)]
pub fn read_submission_tx(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    context: &Value,
    submission_id: &str,
    field: &str,
    offset: usize,
    limit: usize,
) -> Result<PageSlice> {
    records::ensure_current(db, task, run)?;
    let scope = crate::orchestration::workflow::State::load(&task.data)?.scope(task)?;
    ensure!(
        crate::orchestration::access::can_read_submission(context)
            && context.get("allowed_record_ids").is_none_or(|ids| {
                ids.as_array()
                    .is_some_and(|a| a.iter().any(|id| id == submission_id))
            }),
        "Submission is not authorized for this caller."
    );
    let parent = context.get("orch_node_id").is_none()
        && context["purpose"] != "independent"
        && (context["role_id"] == "research_lead"
            || (context["role_id"] == "verifier" && context["allowed_record_ids"].is_array())
            || (task.can_delegate() && context["role_id"] == "task_planner"));
    if let Some(node_id) = context["orch_node_id"].as_str() {
        let invocation_id = crate::string(context, "invocation_id")?;
        let (node, active) = records::active_invocation(db, &scope, node_id, run, invocation_id)?;
        if active["independent"] == true
            || context["purpose"] == "independent"
            || context["assignment"]["independent"] == true
            || active["purpose"] == "research.followup"
        {
            ensure!(
                active["purpose"] == "research.followup"
                    && active["parent_submission_id"] == submission_id
                    && context["allowed_record_ids"] == json!([submission_id]),
                "Only the assigned original report is authorized."
            );
            let original = original_report(db, task, &scope, &node)?;
            ensure!(
                original.id == submission_id,
                "Unauthorized original report."
            );
            return submission_page(db, task, &original, field, offset, limit);
        }
    } else {
        ensure!(
            parent,
            "Only the research lead may read without a research invocation."
        );
    }
    let record = submission(db, submission_id)?;
    // Assignment slots can be reused. The lead's directory includes every
    // committed report in this epoch, even after its slot has been reassigned.
    if parent && record.scope == scope {
        return submission_page(db, task, &record, field, offset, limit);
    }
    let node = submission_node(db, &record)?;
    ensure!(
        (parent
            || (record.body["independent"] != true && !node.policy.independent)
            || (node.parent_id.is_some()
                && node.parent_id.as_deref() == context["orch_node_id"].as_str()))
            && record.generation == Some(node.generation as i64)
            && node.work_state != WorkState::Cancelled
            && (record.scope == scope
                || (parent && original_report(db, task, &scope, &node)?.id == submission_id)),
        "Submission is outside the authorized scope."
    );
    submission_page(db, task, &record, field, offset, limit)
}

fn submission_page(
    db: &Db<'_>,
    task: &Task,
    record: &Record,
    field: &str,
    offset: usize,
    limit: usize,
) -> Result<PageSlice> {
    let text = match field {
        "summary" => record.body["summary"].as_str().unwrap_or_default(),
        "report" => record.body["report"]
            .as_str()
            .or_else(|| record.body["summary"].as_str())
            .unwrap_or_default(),
        other => {
            bail!("Invalid submission field {other:?}. Expected summary or report.")
        }
    };
    let mut page = records::slice_scalars(text, offset, limit)?;
    let amendments = amendments_for(db, task, &record.id)?;
    if !amendments.is_empty() {
        page.original_retained = true;
        page.amendments = amendments;
    }
    Ok(page)
}

// A submission keeps its immutable ID across revisions.
pub(crate) fn amendments_for(db: &Db<'_>, task: &Task, submission_id: &str) -> Result<Vec<Value>> {
    db.column(
        "SELECT json_object('id',id,'kind',json_extract(data,'$.kind'),
             'scope',json_extract(data,'$.scope'),'statement',json_extract(data,'$.statement'),
             'generation',json_extract(data,'$.generation'),'supersedes',json_extract(data,'$.supersedes'))
         FROM events WHERE task_id=?1 AND kind='research_report_amendment'
           AND json_extract(data,'$.submission_id')=?2 ORDER BY id",
        params![task.id, submission_id],
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Keep the trusted transaction and caller context separate from the five amendment tool fields."
)]
pub fn amend_submission_tx(
    db: &Db<'_>,
    task: &Task,
    run_id: Option<&str>,
    context: &Value,
    submission_id: &str,
    kind: &str,
    scope_text: &str,
    statement: &str,
    supersedes: Option<&str>,
) -> Result<Value> {
    if let Some(run) = run_id {
        records::ensure_current(db, task, run)?;
    }
    ensure!(
        matches!(kind, "correction" | "retraction"),
        "Amendment kind must be correction or retraction."
    );
    let scope_text = scope_text.trim();
    let statement = statement.trim();
    ensure!(
        !scope_text.is_empty() && scope_text.chars().count() <= 500,
        "Amendment scope must be between 1 and 500 characters."
    );
    ensure!(
        !statement.is_empty() && statement.chars().count() <= 2000,
        "Amendment statement must be between 1 and 2000 characters."
    );
    ensure!(
        redact(scope_text) == scope_text && redact(statement) == statement,
        "Remove sensitive tokens from the amendment."
    );
    if let Some(excerpt) = supersedes {
        ensure!(
            !excerpt.trim().is_empty() && excerpt.chars().count() <= 500,
            "Superseded excerpt must be between 1 and 500 characters."
        );
        ensure!(
            redact(excerpt) == excerpt,
            "Remove sensitive tokens from the superseded excerpt."
        );
    }
    let record = submission(db, submission_id)?;
    ensure!(
        record.scope.task_id == task.id && record.scope.revision == task.revision,
        "Submission is outside this task."
    );
    let node = submission_node(db, &record)?;
    ensure!(
        node.work_state != WorkState::Cancelled
            && record.generation == Some(node.generation as i64),
        "Stale generation cannot amend this report."
    );
    let lead = context.get("orch_node_id").is_none()
        && context["purpose"] != "independent"
        && context["role_id"] == "research_lead";
    let author = context["role_id"] == node.display_id()
        && context["orch_node_id"]
            .as_str()
            .is_none_or(|id| id == node.node_id);
    ensure!(
        lead || author,
        "Only the author or the research lead may amend this report."
    );
    ensure!(
        record.scope.version == super::workflow::version(task)?,
        "A prior version's report cannot be amended as a current submission."
    );
    if let Some(excerpt) = supersedes {
        ensure!(
            ["summary", "report"].iter().any(|key| record.body[key]
                .as_str()
                .is_some_and(|text| text.contains(excerpt))),
            "The superseded excerpt must be present in the original report."
        );
    }
    let existing = amendments_for(db, task, submission_id)?;
    if let Some(prior) = existing.iter().find(|item| {
        item["kind"] == kind && item["scope"] == scope_text && item["statement"] == statement
    }) {
        return Ok(json!({
            "ok": true,
            "duplicate": true,
            "amendment_id": prior["id"],
            "submission_id": submission_id,
            "summary": format!("Duplicate amendment merged into #{}.", prior["id"]),
        }));
    }
    let event_id = db.event(
        "research_report_amendment",
        json!({
            "submission_id": submission_id,
            "node_id": node.node_id,
            "generation": node.generation,
            "kind": kind,
            "scope": scope_text,
            "statement": statement,
            "supersedes": supersedes,
            "version":record.scope.version,
            "revision_number":existing.len()+1,
            "previous_amendment_id":existing.last().map(|item| &item["id"]),
            "session_id": context["session_id"],
        }),
        Some(task),
        run_id,
    )?;
    // Publish the evidence with its message, including in the immutable send event.
    let message_id = if node.parent_id.is_some() {
        let request = SendMessageRequest {
            to: "parent".into(),
            kind: MessageKind::Finding,
            delivery: DeliveryMode::Auto,
            message: statement.to_owned(),
            evidence_refs: vec![
                format!("submission:{submission_id}"),
                format!("amendment:{event_id}"),
                format!("kind:{kind}"),
            ],
            reply_to: None,
            ref_message_ids: vec![],
            request_id: Some(format!("amend-{event_id}")),
        };
        let sent = mailbox::send_message(
            db,
            task,
            None,
            &node.node_id,
            node.generation,
            context["session_id"].as_str(),
            &request,
        )?;
        Some(sent.message_id)
    } else {
        None
    };
    let stored = records::get(db, submission_id)?.context("Missing submission.")?;
    ensure!(
        stored.body == record.body,
        "Amendment must not change the original report."
    );
    Ok(json!({
        "ok": true,
        "duplicate": false,
        "amendment_id": event_id,
        "message_id": message_id,
        "submission_id": submission_id,
        "kind": kind,
        "summary": format!(
            "Recorded {kind} #{event_id} on {submission_id}. The original report is unchanged."
        ),
    }))
}

/// Directory view listing original and supplementary submissions by stable ID.
pub(crate) fn status_view(db: &Db<'_>, scope: &Scope) -> Result<String> {
    let subs = records::list(db, scope, RecordKind::Submission)?;
    if subs.is_empty() {
        return Ok("No accepted submissions recorded in this scope.".to_owned());
    }
    let mut directory = String::from(
        "JSON rows: submission_id,kind,node,independent,summary_chars,report_chars,risk,preview",
    );
    for rec in subs {
        let summary = rec.body["summary"].as_str().unwrap_or_default();
        let row = (
            rec.id,
            rec.body["submission_kind"].as_str().unwrap_or("original"),
            rec.node_id.as_deref().unwrap_or("-"),
            rec.body["independent"].as_bool().unwrap_or(false),
            summary.chars().count(),
            rec.body["report"].as_str().map_or(0, |s| s.chars().count()),
            (rec.body["risk"] == "unknown").then_some("unknown"),
            summary.chars().take(120).collect::<String>(),
        );
        directory.push('\n');
        directory.push_str(&serde_json::to_string(&row)?);
    }
    Ok(directory)
}
