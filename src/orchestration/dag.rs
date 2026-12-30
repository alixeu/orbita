//! SQLite persistence for the research tree.

use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};

use serde_json::{Value, json};

use crate::now;
use crate::store::{Db, StaleTask, Task};

use super::mailbox::supersede_messages;
use super::model::{Domain, NodePolicy, NodeTreeRow, WorkNode, WorkState, serialize_json};

pub fn plan_version(task: &Task) -> i64 {
    if task.mode.is_development() && !task.data["research_frame"].is_object() {
        return task.revision;
    }
    super::workflow::version(task).expect("validated work version")
}

pub fn get_node(db: &Db<'_>, node_id: &str) -> Result<WorkNode> {
    db.query_row(
        "SELECT * FROM work_nodes WHERE node_id=?1",
        [node_id],
        WorkNode::from_row,
    )
    .optional()?
    .with_context(|| format!("Unknown work node {node_id:?}."))
}

pub fn find_root_node(
    db: &Db<'_>,
    root_task_id: &str,
    task_revision: i64,
    plan_ver: i64,
) -> Result<Option<WorkNode>> {
    Ok(db
        .query_row(
            "SELECT * FROM work_nodes
             WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3 AND parent_id IS NULL
             ORDER BY created_at, rowid LIMIT 1",
            params![root_task_id, task_revision, plan_ver],
            WorkNode::from_row,
        )
        .optional()?)
}

const INSERT_NODE: &str = "INSERT INTO work_nodes (
    node_id, root_task_id, task_revision, plan_version, parent_id, depth, generation,
    node_key, domain, title, brief, work_state, policy_json, result_json, active_run_id,
    last_event_id, created_at, updated_at
) VALUES (?1,?2,?3,?4,?5,?17,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?16)
RETURNING *";

#[allow(clippy::too_many_arguments)]
pub fn ensure_root_node(
    db: &Db<'_>,
    task: &Task,
    plan_ver: i64,
    domain: Domain,
    title: &str,
    brief: &str,
    policy: NodePolicy,
    run: Option<&str>,
) -> Result<WorkNode> {
    if let Some(existing) = find_root_node(db, &task.id, task.revision, plan_ver)? {
        return Ok(existing);
    }
    let ts = now();
    let node_id = format!("n_{}", crate::id());
    let node_key = "research_lead";
    let policy_json = serialize_json(&policy)?;
    let event_id = db.event(
        "orch_node_created",
        json!({
            "version": plan_ver,
            "node_id": node_id,
            "parent_id": Value::Null,
            "depth": 0,
            "domain": domain.as_str(),
            "title": title,
            "node_key": node_key,
        }),
        Some(task),
        run,
    )?;
    Ok(db.query_row(
        INSERT_NODE,
        params![
            node_id,
            task.id,
            task.revision,
            plan_ver,
            rusqlite::types::Null,
            0,
            node_key,
            domain.as_str(),
            title.trim(),
            brief.trim(),
            WorkState::Working.as_str(),
            policy_json,
            rusqlite::types::Null,
            run,
            event_id,
            ts,
            0,
        ],
        WorkNode::from_row,
    )?)
}

pub fn resolve_node(
    db: &Db<'_>,
    root_task_id: &str,
    task_revision: i64,
    plan_ver: i64,
    _parent_scope: Option<&str>,
    reference: &str,
) -> Result<Option<WorkNode>> {
    let trimmed = reference.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let internal = crate::settings::agents::internal_role_id(trimmed);
    Ok(db
        .query_row(
            "SELECT * FROM work_nodes
             WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
               AND (node_id=?4 OR (node_key IN (?4, ?5) AND work_state<>'cancelled'))
             ORDER BY node_id=?4 DESC, created_at DESC LIMIT 1",
            params![root_task_id, task_revision, plan_ver, trimmed, internal],
            WorkNode::from_row,
        )
        .optional()?)
}

pub fn ensure_generation(db: &Db<'_>, node_id: &str, expected_gen: u64) -> Result<WorkNode> {
    let node = get_node(db, node_id)?;
    ensure!(
        node.generation == expected_gen,
        "Superseded work node {node_id} (expected generation {expected_gen}, current {}).",
        node.generation
    );
    Ok(node)
}

pub fn direct_children(db: &Db<'_>, parent_id: &str) -> Result<Vec<WorkNode>> {
    db.rows(
        "SELECT * FROM work_nodes WHERE parent_id=?1 ORDER BY created_at, rowid",
        [parent_id],
        WorkNode::from_row,
    )
}

/// Hook threads settle through their own receipts. They are visible in the
/// complete tree, but never count as delegated research assignments.
pub(crate) fn research_children(db: &Db<'_>, parent_id: &str) -> Result<Vec<WorkNode>> {
    db.rows(
        "SELECT * FROM work_nodes WHERE parent_id=?1
         AND coalesce(node_key,'') NOT GLOB 'hook-*' ORDER BY created_at, rowid",
        [parent_id],
        WorkNode::from_row,
    )
}

pub(super) fn nodes_by_depth(
    db: &Db<'_>,
    root_task_id: &str,
    task_revision: i64,
    plan_ver: i64,
) -> Result<Vec<WorkNode>> {
    db.rows(
        "SELECT * FROM work_nodes
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
         ORDER BY depth ASC, rowid ASC",
        params![root_task_id, task_revision, plan_ver],
        WorkNode::from_row,
    )
}

pub fn list_tree_rows(
    db: &Db<'_>,
    root_task_id: &str,
    task_revision: i64,
    plan_ver: i64,
) -> Result<Vec<NodeTreeRow>> {
    let nodes = nodes_by_depth(db, root_task_id, task_revision, plan_ver)?;
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let mut children_map: HashMap<String, Vec<&WorkNode>> = HashMap::new();
    for node in &nodes {
        if let Some(pid) = &node.parent_id {
            children_map.entry(pid.clone()).or_default().push(node);
        }
    }
    let msg_stats: Vec<(String, i64, i64, i64)> = db.rows(
        "SELECT recipient_id,
            SUM(CASE WHEN kind='question' AND resolution_state='pending' THEN 1 ELSE 0 END),
            SUM(CASE WHEN (kind IN ('challenge','escalate','finding') OR dedupe_key LIKE 'transfer:%') AND resolution_state='pending' THEN 1 ELSE 0 END),
            SUM(CASE WHEN delivery_state IN ('saved','queued','deferred') THEN 1 ELSE 0 END)
         FROM work_messages
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
           AND delivery_state<>'superseded'
         GROUP BY recipient_id",
        params![root_task_id, task_revision, plan_ver],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let stats_by_node: HashMap<String, (usize, usize, usize)> = msg_stats
        .into_iter()
        .map(|(id, q, d, u)| {
            (
                id,
                (q.max(0) as usize, d.max(0) as usize, u.max(0) as usize),
            )
        })
        .collect();

    let mut rows = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let kids = children_map
            .get(&node.node_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let active_children = kids
            .iter()
            .filter(|c| c.work_state != WorkState::Cancelled)
            .count();
        let completed_children = kids
            .iter()
            .filter(|c| c.work_state == WorkState::Completed)
            .count();
        let (pending_questions, pending_disputes, unread_messages) = stats_by_node
            .get(&node.node_id)
            .copied()
            .unwrap_or((0, 0, 0));
        rows.push(NodeTreeRow {
            node: node.clone(),
            completed_children,
            active_children,
            pending_questions,
            pending_disputes,
            unread_messages,
            depends_on: Vec::new(),
        });
    }
    Ok(rows)
}

pub fn has_work_tree(db: &Db<'_>, task: &Task) -> Result<bool> {
    let ver = plan_version(task);
    Ok(db.scalar::<bool>(
        "SELECT EXISTS(SELECT 1 FROM work_nodes
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3)",
        params![task.id, task.revision, ver],
    )?)
}

// A resumed decision still belongs to the same assignment, even when its
// original Pi run and invocation have ended.
pub(crate) fn check_assignment(
    db: &Db<'_>,
    task: &Task,
    node: &WorkNode,
    generation: Option<u64>,
    run: Option<&str>,
    invocation: Option<&str>,
) -> Result<()> {
    ensure!(
        node.root_task_id == task.id
            && node.task_revision == task.revision
            && node.plan_version == plan_version(task)
            && node.work_state != WorkState::Cancelled,
        StaleTask(task.id.clone())
    );
    if node.parent_id.is_some() {
        ensure!(
            generation == Some(node.generation)
                && run.is_none_or(|r| node
                    .active_run_id
                    .as_deref()
                    .is_none_or(|active| active == r)),
            StaleTask(task.id.clone())
        );
        if run.is_some()
            && let Some(invocation) = invocation
        {
            ensure!(
                db.scalar::<bool>(
                    "SELECT active_invocation_id IS ?2 FROM work_nodes WHERE node_id=?1",
                    params![node.node_id, invocation]
                )?,
                StaleTask(task.id.clone())
            );
        }
    }
    Ok(())
}

/// Retire one explicitly selected workflow node. The caller owns traversal and
/// verifies ancestry inside this same transaction. Keep material disputes alive.
pub(crate) fn cancel_workflow_node(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    node: &WorkNode,
    reason: &str,
) -> Result<()> {
    crate::workflow::task_definition(task)?;
    ensure!(
        db.run_is_current(task, run)?
            && node.root_task_id == task.id
            && node.task_revision == task.revision
            && node.plan_version == plan_version(task)
            && node.parent_id.is_some(),
        StaleTask(task.id.clone())
    );
    ensure_generation(db, &node.node_id, node.generation)?;
    let ts = now();
    supersede_messages(db, task, Some(run), &node.node_id, ts)?;
    transition_state(
        db,
        task,
        Some(run),
        &node.node_id,
        WorkState::Cancelled,
        reason,
    )?;
    db.execute(
        "UPDATE work_nodes SET active_invocation_id=NULL,active_run_id=NULL WHERE node_id=?1",
        [&node.node_id],
    )?;
    super::mailbox::changed();
    if let Some(index) = node
        .node_key
        .as_deref()
        .and_then(|k| k.strip_prefix("analyst-"))
        .and_then(|i| i.parse::<usize>().ok())
    {
        let assignment =
            &task.data.get("research_frame").unwrap_or(&Value::Null)["analysts"][index];
        if assignment.is_object() {
            ensure!(
                assignment["assignment_generation"] == node.generation,
                StaleTask(task.id.clone())
            );
            db.execute(
                "UPDATE tasks SET data=json_set(data,?2,json('true')) WHERE id=?1",
                params![
                    task.id,
                    format!("$.research_frame.analysts[{index}].cancelled")
                ],
            )?;
        }
    }
    Ok(())
}

pub fn transition_state(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    node_id: &str,
    to: WorkState,
    reason: &str,
) -> Result<WorkNode> {
    let current = get_node(db, node_id)?;
    if current.work_state == to {
        return Ok(current);
    }
    let ts = now();
    let ev = db.event(
        "orch_node_state",
        json!({
            "version": current.plan_version,
            "node_id": node_id,
            "generation": current.generation,
            "from": current.work_state.as_str(),
            "to": to.as_str(),
            "reason": reason,
        }),
        Some(task),
        run,
    )?;
    Ok(db.query_row(
        "UPDATE work_nodes
         SET work_state=?2, active_run_id=CASE WHEN ?2='working' THEN ?3 ELSE active_run_id END,
             last_event_id=?4, updated_at=?5
         WHERE node_id=?1 RETURNING *",
        params![node_id, to.as_str(), run, ev, ts],
        WorkNode::from_row,
    )?)
}

pub fn ready_nodes(
    db: &Db<'_>,
    root_task_id: &str,
    task_revision: i64,
    plan_ver: i64,
) -> Result<Vec<WorkNode>> {
    db.rows(
        "SELECT * FROM work_nodes
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
           AND work_state='pending'
         ORDER BY depth ASC, created_at ASC, rowid ASC",
        params![root_task_id, task_revision, plan_ver],
        WorkNode::from_row,
    )
}

/// A whole delegated batch can be cancelled. Only the current workflow
/// generation counts as a batch, never old retired slots or unrelated hooks.
pub fn parents_ready_to_resume(
    db: &Db<'_>,
    root_task_id: &str,
    task_revision: i64,
    plan_ver: i64,
) -> Result<Vec<WorkNode>> {
    db.rows(
        "SELECT p.* FROM work_nodes p
         WHERE p.root_task_id=?1 AND p.task_revision=?2 AND p.plan_version=?3
           AND p.work_state='waiting_for_children'
           AND EXISTS (
               SELECT 1 FROM work_nodes c
               WHERE c.parent_id=p.node_id AND coalesce(c.node_key,'') NOT GLOB 'hook-*' AND (
                   c.work_state<>'cancelled'
                   OR EXISTS (
                       SELECT 1 FROM tasks t
                       WHERE t.id=p.root_task_id AND t.revision=p.task_revision
                         AND json_type(t.data,'$.agent_workflow')='object'
                         AND json_extract(t.data,'$.work_version')=p.plan_version
                         AND (
                             (p.parent_id IS NULL AND EXISTS (
                                 SELECT 1 FROM json_each(t.data,'$.research_frame.analysts') a
                                 WHERE c.node_key='analyst-' || a.key
                                   AND c.generation=json_extract(a.value,'$.assignment_generation')
                             ))
                             OR (p.parent_id IS NOT NULL AND c.generation=p.generation
                                 AND json_type(c.context_spec_json,'$.assignment')='object'
                                 AND json_extract(c.context_spec_json,'$.epoch')=json_extract(t.data,'$.work_state.epoch'))
                         )
                   )
               )
           )
           AND NOT EXISTS (
               SELECT 1 FROM work_nodes c
               WHERE c.parent_id=p.node_id AND coalesce(c.node_key,'') NOT GLOB 'hook-*'
                   AND c.work_state NOT IN ('completed','cancelled')
           )
         ORDER BY p.created_at ASC",
        params![root_task_id, task_revision, plan_ver],
        WorkNode::from_row,
    )
}

pub fn children_awaiting_review(
    db: &Db<'_>,
    root_task_id: &str,
    task_revision: i64,
    plan_ver: i64,
) -> Result<Vec<WorkNode>> {
    db.rows(
        "SELECT * FROM work_nodes
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
           AND work_state='result_available' AND parent_id IS NOT NULL
         ORDER BY updated_at ASC",
        params![root_task_id, task_revision, plan_ver],
        WorkNode::from_row,
    )
}

pub(crate) fn assignment(db: &Db<'_>, node: &WorkNode) -> Result<Value> {
    Ok(db.scalar(
        "SELECT context_spec_json FROM work_nodes WHERE node_id=?1",
        [&node.node_id],
    )?)
}

/// Deepest supplemental investigation hung under a root review. D3 is depth 3.
pub const MAX_REVIEW_DEPTH: u8 = 3;

/// Open one independent follow-up under `parent_id` (the root when absent).
/// The same key reuses the existing node. A question already on the ancestor
/// chain, or a depth past D3, is refused and must stay an open gap.
pub fn open_independent_follow_up(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    parent_id: Option<&str>,
    node_key: &str,
    title: &str,
    brief: &str,
) -> Result<WorkNode> {
    let ver = plan_version(task);
    let root = ensure_root_node(
        db,
        task,
        ver,
        Domain::Research,
        task.spec["title"].as_str().unwrap_or("Research topic"),
        task.spec["objective"].as_str().unwrap_or("Follow-up"),
        NodePolicy::research_root(true),
        run,
    )?;
    let parent = match parent_id {
        Some(id) => get_node(db, id)?,
        None => root,
    };
    ensure!(
        parent.root_task_id == task.id
            && parent.task_revision == task.revision
            && parent.plan_version == ver
            && parent.work_state != WorkState::Cancelled,
        "Follow-up parent is not in this task."
    );
    let depth = parent.depth.saturating_add(1);
    ensure!(
        depth <= MAX_REVIEW_DEPTH,
        "Supplement depth {depth} exceeds D{MAX_REVIEW_DEPTH}. The gap stays open."
    );
    let question = brief.trim();
    let mut cursor = Some(parent.clone());
    while let Some(node) = cursor {
        ensure!(
            node.brief.trim() != question,
            "Cyclic supplement: this question is already on the ancestor chain."
        );
        cursor = match node.parent_id.as_deref() {
            Some(id) => Some(get_node(db, id)?),
            None => None,
        };
    }
    if let Some(existing) = find_research_node(db, task, node_key)? {
        return Ok(existing);
    }
    let policy = NodePolicy {
        independent: true,
        perspective: Some("supplement".into()),
    };
    upsert_research_node(
        db,
        task,
        run,
        &parent,
        node_key,
        title,
        question,
        WorkState::Pending,
        1,
        &policy,
        None,
    )
}

pub fn find_research_node(db: &Db<'_>, task: &Task, node_key: &str) -> Result<Option<WorkNode>> {
    let ver = plan_version(task);
    let trimmed = node_key.trim();
    let internal = crate::settings::agents::internal_role_id(trimmed);
    Ok(db
        .query_row(
            "SELECT * FROM work_nodes
             WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
               AND (node_key=?4 OR node_key=?5)
             ORDER BY rowid DESC LIMIT 1",
            params![task.id, task.revision, ver, trimmed, internal],
            WorkNode::from_row,
        )
        .optional()?)
}

pub(super) fn retire_descendants(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    parent: &str,
) -> Result<()> {
    for child in direct_children(db, parent)? {
        if child.work_state != WorkState::Cancelled {
            retire_descendants(db, task, run, &child.node_id)?;
            transition_state(
                db,
                task,
                run,
                &child.node_id,
                WorkState::Cancelled,
                "assignment_replaced",
            )?;
            supersede_messages(db, task, run, &child.node_id, now())?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn completed_review(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    candidate_id: &str,
    direction: &str,
    body: &Value,
) -> Result<WorkNode> {
    let root = ensure_root_node(
        db,
        task,
        plan_version(task),
        Domain::Research,
        task.spec["title"].as_str().unwrap_or("Research topic"),
        task.spec["objective"].as_str().unwrap_or("Review"),
        NodePolicy::research_root(false),
        Some(run),
    )?;
    let key = format!("review-{}-{}", direction, body["ordinal"]);
    upsert_research_node(
        db,
        task,
        Some(run),
        &root,
        &key,
        &format!("Independent {direction} review"),
        candidate_id,
        WorkState::Completed,
        1,
        &NodePolicy {
            independent: true,
            perspective: Some(direction.into()),
        },
        Some(body),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Research, review and hook callers supply independent node fields before a WorkNode exists"
)]
pub(crate) fn upsert_research_node(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    parent: &WorkNode,
    node_key: &str,
    title: &str,
    brief: &str,
    state: WorkState,
    generation: u64,
    policy: &NodePolicy,
    result: Option<&Value>,
) -> Result<WorkNode> {
    upsert_assignment(
        db,
        task,
        run,
        parent,
        Assignment {
            node_key,
            title,
            brief,
            state,
            generation,
            policy,
            result,
            thread_id: None,
        },
    )
}

pub(crate) struct Assignment<'a> {
    pub node_key: &'a str,
    pub title: &'a str,
    pub brief: &'a str,
    pub state: WorkState,
    pub generation: u64,
    pub policy: &'a NodePolicy,
    pub result: Option<&'a Value>,
    pub thread_id: Option<&'a str>,
}

pub(crate) fn upsert_assignment(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    parent: &WorkNode,
    request: Assignment<'_>,
) -> Result<WorkNode> {
    let Assignment {
        node_key,
        title,
        brief,
        state,
        generation,
        policy,
        result,
        thread_id,
    } = request;
    let ver = plan_version(task);
    let ts = now();
    let parent_id = &parent.node_id;
    let depth = parent.depth + 1;
    let title = title.trim();
    let title = if title.is_empty() { node_key } else { title };
    let brief = brief.trim();
    let brief = if brief.is_empty() { title } else { brief };
    let policy_json = serialize_json(policy)?;
    let result_json = result.map(serialize_json).transpose()?;

    // A write targets the exact slot. Display names and legacy role aliases
    // are accepted only on the read path.
    let mut existing = db
        .query_row(
            "SELECT * FROM work_nodes
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3 AND node_key=?4
         ORDER BY rowid DESC LIMIT 1",
            params![task.id, task.revision, ver, node_key],
            WorkNode::from_row,
        )
        .optional()?;
    if let Some(id) = thread_id {
        ensure!(
            id.strip_prefix("n_").is_some_and(crate::valid_id),
            "Invalid workflow thread ID."
        );
        // A slot may be reused by a later batch. Leave all prior receipts
        // addressable under the original ID and retire its active subtree.
        if let Some(prior) = &existing
            && prior.node_id != id
        {
            ensure!(
                generation > prior.generation && prior.parent_id.as_ref() == Some(parent_id),
                "Cannot replace a current workflow thread."
            );
            transition_state(
                db,
                task,
                run,
                &prior.node_id,
                WorkState::Cancelled,
                "assignment_replaced",
            )?;
            supersede_messages(db, task, run, &prior.node_id, ts)?;
            retire_descendants(db, task, run, &prior.node_id)?;
            existing = None;
        }
        if let Some(prior) = &existing {
            ensure!(
                prior.parent_id.as_ref() == Some(parent_id)
                    && generation == prior.generation
                    && prior.brief == brief
                    && prior.title == title,
                "Workflow thread binding changed."
            );
        }
    }
    if let Some(existing) = existing {
        let next_state = if generation == existing.generation
            && matches!(
                existing.work_state,
                WorkState::Completed | WorkState::ResultAvailable
            )
            && state == WorkState::Pending
        {
            existing.work_state
        } else {
            state
        };
        db.execute(
            "UPDATE work_nodes
             SET parent_id=?2, depth=?10, generation=?3, title=?4, brief=?5,
                 work_state=?6, policy_json=?7, result_json=CASE WHEN generation=?3 THEN COALESCE(?8, result_json) ELSE ?8 END, updated_at=?9
             WHERE node_id=?1",
            params![
                existing.node_id,
                parent_id,
                generation as i64,
                title,
                brief,
                next_state.as_str(),
                policy_json,
                result_json,
                ts,
                depth,
            ],
        )?;
        if state == WorkState::Cancelled || generation != existing.generation {
            supersede_messages(db, task, run, &existing.node_id, ts)?;
            retire_descendants(db, task, run, &existing.node_id)?;
        }
        return get_node(db, &existing.node_id);
    }

    let node_id = thread_id
        .map(str::to_owned)
        .unwrap_or_else(|| format!("n_{}", crate::id()));
    let ev = db.event(
        "orch_node_created",
        json!({
            "version": ver,
            "node_id": node_id,
            "parent_id": parent_id,
            "depth": depth,
            "domain": "research",
            "title": title,
            "node_key": node_key,
            "state": state.as_str(),
            "independent": policy.independent,
        }),
        Some(task),
        run,
    )?;
    Ok(db.query_row(
        INSERT_NODE,
        params![
            node_id,
            task.id,
            task.revision,
            ver,
            parent_id,
            generation as i64,
            node_key,
            Domain::Research.as_str(),
            title,
            brief,
            state.as_str(),
            policy_json,
            result_json,
            rusqlite::types::Null,
            ev,
            ts,
            depth,
        ],
        WorkNode::from_row,
    )?)
}

/// Synchronize the lead's direct assignments. Descendants are owned by their dispatching node.
pub fn sync_research_plan(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    analysts: &[Value],
    ideas: &[Value],
    isolated: bool,
) -> Result<WorkNode> {
    crate::workflow::task_definition(task)?;
    let ver = plan_version(task);
    let root_title = task.spec["title"].as_str().unwrap_or("Research topic");
    let root_brief = task.spec["objective"].as_str().unwrap_or(root_title);
    let policy = NodePolicy::research_root(isolated);
    let root = ensure_root_node(
        db,
        task,
        ver,
        Domain::Research,
        root_title,
        root_brief,
        policy.clone(),
        run,
    )?;

    // A later batch may have fewer researchers. Retire omitted slots while
    // keeping their committed reports and generation counters for the lead.
    for child in direct_children(db, &root.node_id)? {
        if child
            .node_key
            .as_deref()
            .and_then(|key| key.strip_prefix("analyst-"))
            .and_then(|n| n.parse::<usize>().ok())
            .is_some_and(|index| index >= analysts.len())
            && child.work_state != WorkState::Cancelled
        {
            transition_state(
                db,
                task,
                run,
                &child.node_id,
                WorkState::Cancelled,
                "assignment_replaced",
            )?;
            supersede_messages(db, task, run, &child.node_id, now())?;
            retire_descendants(db, task, run, &child.node_id)?;
        }
    }
    let mut has_unfinished = false;
    for (index, analyst) in analysts.iter().enumerate() {
        let key = format!("analyst-{index}");
        let cancelled = analyst["cancelled"] == true;
        let generation = analyst["assignment_generation"]
            .as_u64()
            .context("Missing assignment generation.")?;
        let title = analyst["title"].as_str().unwrap_or(&key);
        let brief = analyst["detail"].as_str().unwrap_or(title);
        let idea = ideas.get(index).filter(|v| v.is_object());
        let state = if cancelled {
            WorkState::Cancelled
        } else if idea.is_some() {
            WorkState::Completed
        } else {
            has_unfinished = true;
            WorkState::Pending
        };
        let mut child_policy = policy.clone();
        child_policy.independent |= analyst["independent"] == true;

        let thread_id = analyst
            .get("delegation")
            .map(|receipt| {
                let id = crate::string(receipt, "thread_id")?;
                ensure!(receipt["task_id"] == id, "Invalid research reservation.");
                Ok::<_, anyhow::Error>(id)
            })
            .transpose()?;
        upsert_assignment(
            db,
            task,
            run,
            &root,
            Assignment {
                node_key: &key,
                title,
                brief,
                state,
                generation,
                policy: &child_policy,
                result: idea.map(|v| &v["result"]),
                thread_id,
            },
        )?;
    }

    let root_state = if has_unfinished {
        WorkState::WaitingForChildren
    } else {
        WorkState::Working
    };
    transition_state(
        db,
        task,
        run,
        &root.node_id,
        root_state,
        "research_plan_synced",
    )
}

pub fn sync_research_node_result(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    node_id: &str,
    state: WorkState,
    result: Option<&Value>,
    reason: &str,
) -> Result<WorkNode> {
    let current = get_node(db, node_id)?;
    let ts = now();
    let result_json = result.map(serialize_json).transpose()?;
    let ev = db.event(
        "orch_node_state",
        json!({
            "version": current.plan_version,
            "node_id": node_id,
            "generation": current.generation,
            "from": current.work_state.as_str(),
            "to": state.as_str(),
            "reason": reason,
            "summary": result.and_then(|r| r["summary"].as_str()),
        }),
        Some(task),
        run,
    )?;
    Ok(db.query_row(
        "UPDATE work_nodes
         SET work_state=?2, result_json=COALESCE(?3, result_json), last_event_id=?4, updated_at=?5
         WHERE node_id=?1 RETURNING *",
        params![node_id, state.as_str(), result_json, ev, ts],
        WorkNode::from_row,
    )?)
}

pub fn sync_research_complete(
    db: &Db<'_>,
    task: &Task,
    run: Option<&str>,
    summary: &str,
) -> Result<()> {
    let ver = plan_version(task);
    let Some(root) = find_root_node(db, &task.id, task.revision, ver)? else {
        return Ok(());
    };
    if root.work_state.is_terminal() {
        return Ok(());
    }
    let result = json!({"status": "delivered", "summary": summary});
    let _ = sync_research_node_result(
        db,
        task,
        run,
        &root.node_id,
        WorkState::Completed,
        Some(&result),
        "research_draft_frozen",
    )?;
    Ok(())
}
