//! A researcher can request a checked implementation. The DAG node tracks
//! its requester while the existing development scheduler owns the checkout.
use crate::orchestration::{
    dag,
    delegation::{self, configure_workflow, validate_workflow_assignment},
    model::{WorkNode, WorkState},
    workflow,
};
use crate::store::{Db, StaleTask, Task};
use crate::{string, strings};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};

pub(super) fn binding(db: &Db<'_>, task: &Task, node: &WorkNode) -> Result<Value> {
    let scope = workflow::State::load(&task.data)?.scope(task)?;
    let saved = dag::assignment(db, node)?;
    let assignment = &saved["assignment"];
    let caller = dag::get_node(
        db,
        node.parent_id
            .as_deref()
            .context("Missing implementation caller.")?,
    )?;
    ensure!(
        task.mode.is_development()
            && saved["implementation"] == true
            && saved["requester_id"] == caller.node_id
            && dag::ensure_generation(db, &node.node_id, node.generation)? == *node
            && saved["epoch"] == scope.epoch
            && node.root_task_id == task.id
            && node.task_revision == task.revision
            && node.plan_version == scope.version
            && caller.root_task_id == task.id
            && caller.task_revision == task.revision
            && caller.plan_version == scope.version
            && caller.generation == node.generation
            && caller.work_state != WorkState::Cancelled
            && assignment["assignment_generation"] == node.generation,
        StaleTask(task.id.clone())
    );
    // The development task owns the checkout, but the researcher requested
    // this assignment. Reconstruct its identity from the durable DAG.
    let requester = if caller.depth == 1 {
        let Some(crate::interaction::Node::Analyst(index)) =
            crate::interaction::Node::parse(caller.display_id())
        else {
            anyhow::bail!("Invalid implementation requester.");
        };
        task.data
            .get("research_frame")
            .context("Missing research frame.")?["analysts"][index]
            .clone()
    } else {
        let parent = dag::assignment(db, &caller)?;
        ensure!(
            parent["epoch"] == scope.epoch
                && parent["assignment"]["delegation"]["thread_id"] == caller.node_id,
            StaleTask(task.id.clone())
        );
        parent["assignment"].clone()
    };
    ensure!(
        requester["assignment_generation"] == caller.generation && !caller.policy.independent,
        StaleTask(task.id.clone())
    );
    let mut context = json!({"assignment":requester});
    configure_workflow(task, &mut context)?;
    validate_workflow_assignment(&context, assignment)?;
    crate::workflow::roles::check_self_call(db, task, Some(&caller), string(assignment, "role")?)?;
    ensure!(
        assignment["delegation"]["thread_id"] == node.node_id
            && node.node_id.strip_prefix("n_")
                == Some(string(&assignment["delegation"], "task_id")?)
            && !delegation::is_research(&context, string(assignment, "role")?),
        "Expected a checked implementation role."
    );
    Ok(saved)
}

fn request_spec(job: &Value) -> Result<Value> {
    let mut spec = crate::settings::spec_from_text(string(job, "detail")?)?;
    for field in ["title", "role", "workflow_role", "references", "delegation"] {
        if let Some(value) = job.get(field) {
            spec[field] = value.clone();
        }
    }
    Ok(spec)
}

/// Match the verified researcher's pending request against the saved brief.
/// For older assignments without a brief, validate against the frozen role pool.
pub(crate) fn validate_request(
    db: &Db<'_>,
    task: &Task,
    context: &Value,
    thread: &str,
    spec: &Value,
) -> Result<()> {
    let node = dag::get_node(db, thread)?;
    let saved = binding(db, task, &node)?;
    let job = &saved["assignment"];
    ensure!(
        node.work_state == WorkState::WaitingForParent
            && ["role", "delegation", "references"]
                .iter()
                .all(|&key| job[key] == spec[key]),
        "Mismatched research implementation request."
    );
    if job.get("detail").is_some() {
        ensure!(
            request_spec(job)? == *spec,
            "Mismatched implementation specification."
        );
    } else {
        // binding() already checked this exact receipt against the researcher.
        // The checkout owner's wait policy does not govern that request.
        delegation::validate_assignment_fields(context, spec)?;
    }
    Ok(())
}

pub(super) struct Batch {
    nodes: Vec<String>,
    specs: Vec<Value>,
}

// Check all branches together, so concurrent dispatches cannot overbook the
// parent's implementation budget or register duplicate implementation scopes.
pub(super) fn pending(db: &Db<'_>, task: &Task) -> Result<Batch> {
    let mut batch = Batch {
        nodes: Vec::new(),
        specs: Vec::new(),
    };
    let nodes = db.rows(
        "SELECT * FROM work_nodes WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
           AND work_state='waiting_for_parent' AND json_extract(context_spec_json,'$.implementation')=1
         ORDER BY rowid",
        params![task.id, task.revision, dag::plan_version(task)], WorkNode::from_row,
    )?;
    for node in nodes {
        let saved = binding(db, task, &node)?;
        let job = &saved["assignment"];
        let spec = request_spec(job)?;
        batch.nodes.push(node.node_id);
        batch.specs.push(spec);
    }
    if !batch.specs.is_empty() {
        let prior = crate::array_items(&task.data["research_implementations"]).count();
        ensure!(
            prior + batch.specs.len() <= crate::store::MAX_IMPLEMENTATION_FANOUT,
            "Implementation batch exceeds the child limit."
        );
        db.validate_split(task, &batch.specs)?;
    }
    Ok(batch)
}

/// Called only after research workers released their permits. Never run a
/// nested engine tick or change the owning task while a sibling uses its run.
pub(super) fn start(db: &Db<'_>, task: &Task, run: &str, policy: &str) -> Result<Option<Task>> {
    crate::workflow::task_definition(task)?;
    if !task.mode.is_development() {
        return Ok(None);
    }
    let batch = pending(db, task)?;
    if batch.specs.is_empty() {
        return Ok(None);
    }
    let mut nodes = Vec::new();
    if let Some(prior) = task.data.get("research_implementations") {
        verify_chain(db, task, policy)?;
        nodes = strings(prior)?;
    }
    nodes.extend(batch.nodes);
    if task.branch.is_empty() {
        db.ensure_task_branch(task, None)?;
    }
    let base = string(&task.data, "research_base")?;
    let fields = json!({"research_implementations":nodes,"base":base,"policy":policy,
        "plan":task.data["research_outline"]["summary"],"action_error":null,"block":null});
    db.split_task(
        task,
        &batch.specs,
        fields,
        json!({"request_nodes":nodes}),
        run,
    )
    .map(Some)
}

/// Resolve the logical parent of an implementation without requiring approval.
/// Ordinary development tasks keep their existing parent relationship.
pub(crate) fn requester(db: &Db<'_>, owner: &Task, child: &Task) -> Result<Option<WorkNode>> {
    if owner.data.get("research_implementations").is_none() {
        ensure!(
            !child.data["delegation"]["thread_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("n_")),
            StaleTask(child.id.clone())
        );
        return Ok(None);
    }
    ensure!(
        db.get(&owner.id)? == *owner && db.get(&child.id)? == *child,
        StaleTask(child.id.clone())
    );
    let index = child.data["position"]
        .as_u64()
        .and_then(|p| p.checked_sub(1))
        .and_then(|p| usize::try_from(p).ok())
        .context("Missing implementation position.")?;
    let node = request_node(db, owner, child, index)?;
    ensure!(
        matches!(
            node.work_state,
            WorkState::WaitingForParent | WorkState::Completed
        ),
        StaleTask(child.id.clone())
    );
    dag::get_node(
        db,
        node.parent_id
            .as_deref()
            .context("Missing implementation requester.")?,
    )
    .map(Some)
}

fn request_node(db: &Db<'_>, owner: &Task, child: &Task, index: usize) -> Result<WorkNode> {
    let id = owner.data["research_implementations"][index]
        .as_str()
        .context("Missing implementation thread.")?;
    let node = dag::get_node(db, id)?;
    let saved = binding(db, owner, &node)?;
    let job = &saved["assignment"];
    ensure!(
        owner.data["children"][index] == child.id
            && child.parent_id.as_ref() == Some(&owner.id)
            && child.data["parent_revision"] == owner.revision
            && child.data["position"] == index + 1
            && child.data["agent_workflow"] == owner.data["agent_workflow"]
            && child.data["workflow_role"] == job["role"]
            && child.data["delegation"] == job["delegation"]
            && job["delegation"]["task_id"] == child.id
            && job["delegation"]["thread_id"] == node.node_id
            && child.data["agent_workflow_digest"] == owner.data["agent_workflow_digest"]
            && child.phase != "cancelled",
        StaleTask(child.id.clone())
    );
    Ok(node)
}

fn checked(db: &Db<'_>, owner: &Task, child: &Task, index: usize) -> Result<WorkNode> {
    let node = request_node(db, owner, child, index)?;
    ensure!(
        child.phase == "done"
            && crate::engine::review_matches(child, string(&owner.data, "policy")?),
        "Missing current approval for delegated implementation {}.",
        child.id
    );
    Ok(node)
}

/// The only write of a completed implementation receipt is in the same
/// transaction as finish_review and the parent's checkpoint advance.
pub(crate) fn accept(db: &Db<'_>, owner: &Task, child: &Task, index: usize) -> Result<()> {
    let node = checked(db, owner, child, index)?;
    ensure!(
        node.work_state == WorkState::WaitingForParent,
        StaleTask(child.id.clone())
    );
    let head = string(&child.data, "candidate")?;
    let reference = format!("implementation:{}:{}:{head}", child.id, child.revision);
    let summary = format!(
        "Approved implementation {} at {head}. {}",
        child.id,
        string(&child.data["review"], "summary")?
    );
    let result = json!({"task_id":child.id,"thread_id":node.node_id,"revision":child.revision,"candidate":head,
        "status":"completed","title":child.spec["title"],"summary":crate::redact(&summary),"result_ref":reference});
    let completed = dag::sync_research_node_result(
        db,
        owner,
        None,
        &node.node_id,
        WorkState::Completed,
        Some(&result),
        "implementation_approved",
    )?;
    crate::workflow::threads::return_implementation(db, owner, &completed, &reference, &summary)
}

pub(crate) fn report(db: &Db<'_>, owner: &Task, node: &WorkNode) -> Result<Option<Value>> {
    crate::workflow::task_definition(owner)?;
    if !owner.mode.is_development() {
        return Ok(None);
    }
    let Some(index) = crate::array_items(&owner.data["research_implementations"])
        .position(|id| id == &node.node_id)
    else {
        return Ok(None);
    };
    let result = node
        .result
        .as_ref()
        .context("Missing approved implementation result.")?;
    let child = db.get(string(result, "task_id")?)?;
    ensure!(
        checked(db, owner, &child, index)? == *node
            && node.work_state == WorkState::Completed
            && result["thread_id"] == node.node_id
            && result["revision"] == child.revision
            && result["candidate"] == child.data["candidate"],
        StaleTask(child.id.clone())
    );
    Ok(Some(
        json!({"status":"completed","title":child.spec["title"],"task_id":child.id,"node_id":node.node_id,"thread_id":crate::workflow::threads::task_session(db,&child)?.as_deref().unwrap_or(&node.node_id),"candidate":result["candidate"]}),
    ))
}

pub(crate) fn verify_chain(db: &Db<'_>, task: &Task, policy: &str) -> Result<()> {
    let ids = strings(&task.data["research_implementations"])?;
    ensure!(
        !ids.is_empty()
            && task.data["policy"] == policy
            && task.data["base"] == task.data["research_base"]
            && task.data["completed_children"] == ids.len()
            && task.data["checkpoint"] == task.data["candidate"]
            && ids.len() == crate::array_items(&task.data["children"]).count(),
        "Invalid research implementation checkpoint."
    );
    for id in ids {
        let node = dag::get_node(db, &id)?;
        report(db, task, &node)?.context("Missing reviewed implementation.")?;
    }
    Ok(())
}
