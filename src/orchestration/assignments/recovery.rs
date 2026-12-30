//! Recover research turns from committed Pi replies.
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};

use super::{Contribution, StaleTask, Task, version};
use crate::orchestration::{
    records::{self, Record, RecordKind, Scope},
    workflow,
};
use crate::{
    orchestration::{dag, model::WorkState},
    store::Db,
    string,
};

#[cfg(test)]
mod tests;

fn scope(task: &Task) -> Result<Scope> {
    workflow::State::load(&task.data)?.scope(task)
}

/// Bind each initial, revision or probe RPC to the turn that is actually launched.
pub(super) fn begin_invocation(
    rt: &crate::Runtime,
    task: &Task,
    run: &str,
    input: &Value,
) -> Result<Record> {
    let scope = scope(task)?;
    let node_id = string(input, "orch_node_id")?;
    let body = json!({
        "run":run, "assignment_key": input["assignment_key"], "purpose":input["scheduler_purpose"],
        "independent":input["assignment"]["independent"] == true, "role_id":input["role_id"],
        "model_role":input["role_model"], "policy_digest":input["policy_digest"],
        "parent_submission_id":input["parent_submission_id"],
        "assignment_digest":records::canonical_digest(&input["assignment"]),
    });
    rt.store.write(|db| {
        records::ensure_current(db, task, run)?;
        // insert_idempotent checks the live node, scope and generation in this transaction.
        let generation = input["assignment"]["assignment_generation"]
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| StaleTask(task.id.clone()))?;
        let (record, _) = records::insert_idempotent(
            db,
            &scope,
            RecordKind::Invocation,
            &crate::id(),
            &records::canonical_digest(&body),
            Some(node_id),
            Some(generation),
            None,
            None,
            None,
            &body,
        )?;
        ensure!(
            db.execute(
                "UPDATE work_nodes SET active_invocation_id=?1,active_run_id=?2
                 WHERE node_id=?3 AND generation=?4",
                params![record.id, run, node_id, generation]
            )? == 1,
            StaleTask(task.id.clone())
        );
        Ok(record)
    })
}

fn project(role: &str, record: &Record) -> Result<Contribution> {
    let body = &record.body;
    ensure!(
        body["status"] == "deliver"
            && crate::nonempty_text(&body["invocation_id"]).is_some()
            && record
                .session_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
            && crate::nonempty_text(&body["report"]).is_some(),
        "Missing settled research reply or session."
    );
    let summary = string(body, "summary")?;
    let result = json!({
        "status":"evidence", "submission_id":record.id,
        "summary":crate::orchestration::research::preview(summary.trim()), "full_summary":summary,
        "notes":body["report"],
        "needs_parent_accept":body["needs_parent_accept"]
    });
    Ok(Contribution {
        role: role.to_owned(),
        result,
        dialogue: Value::Null,
    })
}

pub(super) fn lookup(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    input: &Value,
    role: &str,
) -> Result<Option<Contribution>> {
    records::ensure_current(db, task, run)?;
    let node = dag::get_node(db, string(input, "orch_node_id")?)?;
    let generation = input["assignment"]["assignment_generation"]
        .as_u64()
        .context("Missing assignment generation.")?;
    ensure!(
        node.generation == generation
            && node.work_state != WorkState::Cancelled
            && node.root_task_id == task.id
            && node.task_revision == task.revision
            && node.plan_version == version(task)?,
        StaleTask(task.id.clone())
    );
    let key = string(input, "assignment_key")?;
    records::list_for_node(
        db,
        &scope(task)?,
        &node.node_id,
        generation as i64,
        RecordKind::Submission,
    )?
    .iter()
    .find(|r| {
        r.body["assignment_key"] == key
            && r.parent_id
                .as_deref()
                .or_else(|| r.body["parent_submission_id"].as_str())
                == input["parent_submission_id"].as_str()
    })
    .map(|r| project(role, r))
    .transpose()
}

pub(super) fn restore(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    analysts: &[Value],
    ideas: &mut [Value],
) -> Result<Vec<(usize, Contribution)>> {
    records::ensure_current(db, task, run)?;
    let scope = scope(task)?;
    let mut recovered = Vec::new();
    for (index, assignment) in analysts.iter().enumerate() {
        if assignment["cancelled"] == true {
            continue;
        }
        let key = format!("analyst-{index}");
        let node =
            dag::find_research_node(db, task, &key)?.context("Missing scheduled analyst.")?;
        let submissions = records::list_for_node(
            db,
            &scope,
            &node.node_id,
            node.generation as i64,
            RecordKind::Submission,
        )?;
        let latest = submissions
            .iter()
            .rev()
            .find(|r| r.body["submission_kind"] != "supplement");
        if let Some(record) = latest {
            let mut report = project(super::research::display_title(assignment), record)?;
            // Only the lead's committed accept settles a disputed submission. A node
            // completed without one never needed it.
            if record.body["needs_parent_accept"] == true
                && let Some(reply) =
                    super::dialogue::acceptance(db, task, &key, &node.node_id, &record.id)?
            {
                report.dialogue = json!({"lead":reply});
            }
            if report.dialogue["lead"]["status"] == "accept"
                || (node.work_state == WorkState::Completed
                    && record.body["needs_parent_accept"] != true)
            {
                if node.work_state != WorkState::Completed {
                    dag::transition_state(
                        db,
                        task,
                        Some(run),
                        &node.node_id,
                        WorkState::Completed,
                        "lead_accepted",
                    )?;
                }
                crate::workflow::threads::return_submission(db, task, run, &record.id)?;
                ideas[index] = json!(report);
                recovered.push((index, report));
                continue;
            }
        }
        if latest.is_none() && super::branch::restore(db, task, run, &node, scope.epoch)? {
            continue;
        }
        // Resume through Discussion so a committed report is replayed before any new
        // model call. A previous epoch's terminal node cannot satisfy this assignment.
        if node.work_state != WorkState::Pending {
            dag::transition_state(
                db,
                task,
                Some(run),
                &node.node_id,
                WorkState::Pending,
                "resume_research",
            )?;
        }
        if latest.is_none() {
            db.execute(
                "UPDATE work_nodes SET result_json=NULL WHERE node_id=?1",
                [&node.node_id],
            )?;
        }
    }
    Ok(recovered)
}
