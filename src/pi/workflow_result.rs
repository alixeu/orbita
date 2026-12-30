//! Consume only the final, non-dispatch reply returned by Pi's RPC state machine.
//! A chat message or a model-supplied JSON object carries no submission authority.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::orchestration::{
    records::{self, RecordKind},
    research,
    submissions::{self, SubmissionLease},
    workflow::State,
};
use crate::store::{Db, Task};
use crate::{Runtime, string};

/// The same session may be reopened for revisions or follow-ups in one run.
/// Require the latest reply to follow its own authenticated launch.
fn lease(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    context: &Value,
    session_id: &str,
    text: &str,
) -> Result<SubmissionLease> {
    let scope = State::load(&task.data)?.scope(task)?;
    let role = string(context, "role_id")?;
    let invocation = string(context, "invocation_id")?;
    let node = string(context, "orch_node_id")?;
    let generation = context["assignment"]["assignment_generation"]
        .as_i64()
        .filter(|n| *n >= 0)
        .context("Missing research assignment generation.")?;
    let events: Vec<(String, Value)> = db.rows(
        "SELECT kind, data FROM events WHERE task_id=?1 AND revision=?2 AND run_id=?3
         AND kind IN ('pi_session','agent_reply') AND json_extract(data,'$.phase')='research_analyze'
         AND json_extract(data,'$.role_id')=?4 AND json_extract(data,'$.session_id')=?5
         ORDER BY id DESC LIMIT 2",
        (&task.id, task.revision, run, role, session_id),
        |row| row.try_into(),
    )?;
    let [(end, reply), (start, session)] = events.as_slice() else {
        bail!("Missing Pi research session or final reply.");
    };
    ensure!(
        !session_id.trim().is_empty()
            && start == "pi_session"
            && end == "agent_reply"
            && [session, reply].iter().all(|event| {
                event["invocation_id"] == invocation
                    && event["orch_node_id"] == node
                    && event["assignment_generation"] == generation
                    && event["version"] == scope.version
            })
            && context["version"] == scope.version
            && reply["text"] == crate::redact(text),
        "Research reply does not match its Pi invocation."
    );
    let issued =
        records::get_in_scope(db, &scope, invocation)?.context("Missing research invocation.")?;
    ensure!(
        issued.body["role_id"] == role && issued.body["model_role"] == context["role_model"],
        "Research reply does not match the assigned role."
    );
    let purpose = string(context, "scheduler_purpose")?;
    let probe_question = if purpose == "research.followup" {
        let question = research::body(
            &context["untrusted_probe"]["question"],
            "follow-up question",
        )?;
        ensure!(
            task.data
                .pointer("/research_probe/question")
                .and_then(Value::as_str)
                == Some(question),
            "Stale follow-up question."
        );
        Some(question.to_owned())
    } else {
        None
    };
    Ok(SubmissionLease {
        scope,
        node_id: node.to_owned(),
        generation,
        invocation_id: invocation.to_owned(),
        purpose: purpose.to_owned(),
        assignment_key: string(context, "assignment_key")?.to_owned(),
        input_digest: records::canonical_digest(&context["assignment"]),
        independent: context["assignment"]["independent"] == true,
        parent_submission_id: context["parent_submission_id"].as_str().map(str::to_owned),
        probe_question,
        model_identity: Some(
            json!({"canonical":string(session, "model")?, "thinking":session["thinking"]}),
        ),
        policy_digest: string(context, "policy_digest")?.to_owned(),
        session_id: Some(session_id.to_owned()),
    })
}

pub(super) fn settle(
    rt: &Runtime,
    task: &Task,
    run: &str,
    context: &Value,
    session_id: &str,
    text: &str,
) -> Result<Value> {
    let result = rt.store.write(|db| {
        rt.ensure_running()?;
        let lease = lease(db, task, run, context, session_id, text)?;
        let outcome = submissions::submit_settled_tx(db, task, run, &lease, text)?;
        // Rejected attempts must commit their sanitized diagnostic before returning an error.
        if let Some(error) = outcome.error {
            return Ok(Err(error));
        }
        let id = outcome
            .submission_id
            .context("Missing research submission receipt.")?;
        let record = records::get_in_scope(db, &lease.scope, &id)?
            .context("Missing stored research report.")?;
        ensure!(
            outcome.ok
                && record.kind == RecordKind::Submission
                && record.node_id.as_deref() == Some(&lease.node_id)
                && record.generation == Some(lease.generation)
                && record.session_id == lease.session_id
                && record.body["invocation_id"] == lease.invocation_id
                && record.body["status"] == "deliver"
                && record.body["report"] == text,
            "Invalid workflow research receipt."
        );
        let summary = string(&record.body, "summary")?;
        let result = json!({
            "status":"evidence", "submission_id":id, "notes":record.body["report"],
            "full_summary":summary, "summary":research::preview(summary.trim())
        });
        crate::brainstorming::validate("research_analyze", &result, true, context)?;
        // Keep the parent notification atomic with the report. Supervised reports
        // are returned by the scheduler only after the lead accepts them.
        if !outcome.needs_parent_accept {
            crate::workflow::threads::return_submission(db, task, run, &id)?;
        }
        Ok(Ok(result))
    })?;
    result.map_err(|error| {
        anyhow::anyhow!(
            "Research answer rejected ({}): {}",
            error.code,
            error.message
        )
    })
}

#[cfg(test)]
mod tests;
