//! A researcher can dispatch another batch after its direct reports arrive.
//! The lead's frame remains the list of top-level deliverables.
use super::{Runtime, Task, records, string, workflow};
use crate::orchestration::{
    dag, delegation,
    model::{WorkNode, WorkState},
    submissions,
};
use crate::store::{Db, StaleTask};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};

// Backstop runaway recursion. Concurrency is controlled by the scheduler.
const MAX_DEPTH: u8 = 8;

fn eligible(node: &WorkNode) -> bool {
    (1..MAX_DEPTH).contains(&node.depth) && !node.policy.independent
}

fn current_assignment(
    db: &Db<'_>,
    parent: &WorkNode,
    child: &WorkNode,
    epoch: i64,
) -> Result<Option<Value>> {
    if child.generation != parent.generation {
        return Ok(None);
    }
    let saved = dag::assignment(db, child)?;
    Ok((saved["epoch"] == epoch).then_some(saved))
}

pub(super) fn prepare(
    rt: &Runtime,
    task: &Task,
    node: &WorkNode,
    resume: bool,
    input: &mut Value,
) -> Result<()> {
    // Reconstruct the incoming edge on launch and recovery, including retries.
    if let Some(fields) = input.as_object_mut() {
        fields.remove("exhausted_self_call");
    }
    rt.store.read(|db| {
        let parent = dag::get_node(db, node.parent_id.as_deref().context("Missing research parent.")?)?;
        if let Some(target) = crate::workflow::threads::workflow_role(db, task, node)? {
            let remaining = crate::workflow::roles::check_self_call(db, task, Some(&parent), &target)?;
            if remaining == 0 {
                let role = &crate::workflow::task_definition(task)?["roles"][&target];
                input["exhausted_self_call"] = json!({"node":node.node_id,"role":target,"limit":role["self_call_limit"].as_u64().unwrap_or(0)});
            }
        }
        Ok(())
    })?;
    if resume {
        let scope = workflow::State::load(&task.data)?.scope(task)?;
        let reports = rt.store.read(|db| {
            let mut reports = Vec::new();
            for child in dag::research_children(db, &node.node_id)? {
                if child.work_state == WorkState::Cancelled {
                    if current_assignment(db, node, &child, scope.epoch)?.is_some() {
                        reports.push(json!({"title":child.title,"thread_id":child.node_id,"status":"cancelled"}));
                    }
                    continue;
                }
                if let Some(delivery) = super::implementation::report(db, task, &child)? {
                    reports.push(delivery);
                    continue;
                }
                let id = child
                    .result
                    .as_ref()
                    .and_then(|r| r["submission_id"].as_str())
                    .context("Missing child report.")?;
                let record = records::get_in_scope(db, &scope, id)?
                    .context("Missing scoped child report.")?;
                ensure!(
                    child.work_state == WorkState::Completed
                        && record.kind == records::RecordKind::Submission
                        && record.node_id.as_deref() == Some(&child.node_id)
                        && record.generation == Some(child.generation as i64)
                        && record.body["status"] == "deliver",
                    StaleTask(task.id.clone())
                );
                reports.push(json!({
                    "title":child.title,"submission_id":id,"summary":record.body["summary"],
                    "amendments":submissions::amendments_for(db,task,id)?
                }));
            }
            ensure!(!reports.is_empty(), "Missing child reports for synthesis.");
            Ok(reports)
        })?;
        input["untrusted_ideas"] = Value::Array(reports);
        super::result_locators(rt, task, node.display_id(), input)?;
    }
    input["can_delegate"] = json!(eligible(node));
    Ok(())
}

/// Only a fully settled Pi batch can publish children. Revoke the old invocation
/// in the same transaction so a late submission cannot bypass synthesis.
pub(crate) fn dispatch(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    input: &Value,
    frame: &Value,
) -> Result<Vec<Value>> {
    records::ensure_current(db, task, run)?;
    let scope = workflow::State::load(&task.data)?.scope(task)?;
    let id = string(input, "orch_node_id")?;
    let (parent, active) =
        records::active_invocation(db, &scope, id, run, string(input, "invocation_id")?)?;
    ensure!(
        eligible(&parent)
            && parent.work_state == WorkState::Working
            && active["purpose"] == "research.assigned"
            && active["assignment_key"] == "initial"
            && active["assignment_digest"] == records::canonical_digest(&input["assignment"])
            && active["independent"] != true,
        "Only an active shared research assignment may dispatch before submitting."
    );
    let mut qualified = frame.clone();
    let jobs = qualified["analysts"]
        .as_array_mut()
        .context("Missing research assignments.")?;
    ensure!(!jobs.is_empty(), "Missing research assignments.");
    // The active invocation authenticates the assignment digest above.
    let mut context = json!({"assignment":input["assignment"]});
    delegation::configure_workflow(task, &mut context)?;
    super::research::validate(frame, &context)?;
    for job in jobs.iter_mut() {
        delegation::qualify_messages(db, task, Some(&parent), job)?;
    }
    let children = dag::research_children(db, id)?;
    let mut seen = std::collections::HashSet::new();
    for child in children
        .iter()
        .filter(|child| child.work_state != WorkState::Cancelled)
    {
        let saved = if child.work_state == WorkState::Completed {
            current_assignment(db, &parent, child, scope.epoch)?
        } else {
            None
        }
        .context("Wait for all current child reports before dispatching more research.")?;
        seen.insert(super::research::assignment_key(&saved["assignment"]));
    }
    // Reject cycles before registering any children. A different perspective,
    // evidence source or stated reason can justify an independent repeat.
    let mut ancestors = std::collections::HashSet::new();
    let mut cursor = Some(parent.clone());
    while let Some(node) = cursor {
        ancestors.insert(super::research::probe_key(&node.brief));
        cursor = node
            .parent_id
            .as_deref()
            .map(|id| dag::get_node(db, id))
            .transpose()?;
    }
    let mut reserved = std::collections::HashSet::new();
    let mut batch = Vec::with_capacity(jobs.len());
    for job in jobs.iter() {
        let implementation =
            task.mode.is_development() && !delegation::is_research(&context, string(job, "role")?);
        let receipt = &job["delegation"];
        let thread_id = string(receipt, "thread_id")?;
        let task_id = string(receipt, "task_id")?;
        ensure!(
            if implementation {
                crate::valid_id(task_id) && thread_id.strip_prefix("n_") == Some(task_id)
            } else {
                task_id == thread_id && thread_id.strip_prefix("n_").is_some_and(crate::valid_id)
            },
            "Reservation does not match the requested role."
        );
        ensure!(reserved.insert(thread_id), "Duplicate staged thread.");
        batch.push((job, implementation, thread_id));
        ensure!(
            !ancestors.contains(&super::research::probe_key(string(job, "detail")?)),
            "Cyclic assignment. Ask a narrower question than any ancestor."
        );
        ensure!(
            seen.insert(super::research::assignment_key(job)),
            "This question already has an assignment or report. Reuse it or specify the new evidence, reason or perspective."
        );
    }
    // Retired nodes still own their keys.
    let offset = children.len();
    let mut targets = Vec::new();
    for (index, (job, implementation, thread_id)) in batch.into_iter().enumerate() {
        let key = format!("{}.{}", parent.display_id(), offset + index);
        let mut assignment = job.clone();
        assignment["assignment_generation"] = json!(parent.generation);
        let mut policy = parent.policy.clone();
        policy.independent = job["independent"] == true;
        let mut saved = json!({"epoch":scope.epoch,"assignment":assignment});
        if implementation {
            saved["implementation"] = json!(true);
            saved["requester_id"] = json!(parent.node_id);
        }
        let child = dag::upsert_assignment(
            db,
            task,
            Some(run),
            &parent,
            dag::Assignment {
                node_key: &key,
                title: super::research::display_title(job),
                brief: string(job, "detail")?,
                state: if implementation {
                    WorkState::WaitingForParent
                } else {
                    WorkState::Pending
                },
                generation: parent.generation,
                policy: &policy,
                result: None,
                thread_id: Some(thread_id),
            },
        )?;
        db.execute(
            "UPDATE work_nodes SET context_spec_json=?2, result_json=NULL,
            active_invocation_id=NULL, active_run_id=NULL WHERE node_id=?1",
            params![child.node_id, saved],
        )?;
        targets.push(json!({"recipient":key,"title":child.title,"delegation":job["delegation"]}));
    }
    if task.mode.is_development() {
        super::implementation::pending(db, task)?;
    }
    db.execute(
        "UPDATE work_nodes SET active_invocation_id=NULL WHERE node_id=?1",
        [id],
    )?;
    dag::transition_state(
        db,
        task,
        Some(run),
        id,
        WorkState::WaitingForChildren,
        "research_dispatched",
    )?;
    Ok(targets)
}

/// Rebuild only the unfinished part of the branch. Completed children keep
/// their receipts even if their parent was interrupted during synthesis.
pub(super) fn restore(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    node: &WorkNode,
    epoch: i64,
) -> Result<bool> {
    let mut waiting = false;
    for child in dag::research_children(db, &node.node_id)? {
        let saved = current_assignment(db, node, &child, epoch)?;
        if child.work_state == WorkState::Cancelled {
            waiting |= saved.is_some();
            continue;
        }
        let Some(saved) = saved.filter(|_| eligible(node)) else {
            dag::retire_descendants(db, task, Some(run), &node.node_id)?;
            return Ok(false);
        };
        waiting = true;
        if task.mode.is_development() && saved["implementation"] == true {
            ensure!(
                matches!(
                    child.work_state,
                    WorkState::WaitingForParent | WorkState::Completed
                ),
                StaleTask(task.id.clone())
            );
            continue;
        }
        if child.work_state != WorkState::Completed && !restore(db, task, run, &child, epoch)? {
            dag::transition_state(
                db,
                task,
                Some(run),
                &child.node_id,
                WorkState::Pending,
                "resume_research",
            )?;
        }
    }
    if waiting {
        dag::transition_state(
            db,
            task,
            Some(run),
            &node.node_id,
            WorkState::WaitingForChildren,
            "resume_research_branch",
        )?;
    }
    Ok(waiting)
}
