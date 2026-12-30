//! Project the run's execution records into graph and timeline nodes.
use orbita_app::engine::{Event, Run, TraceLink};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub(crate) id: String,
    pub(crate) parent: Option<String>,
    pub(crate) role: String,
    pub(crate) title: String,
    pub(crate) kind: String,
    pub(crate) status: String,
    pub(crate) at: i64,
    pub(crate) end: Option<i64>,
    pub(crate) detail: String,
    pub(crate) event: Option<usize>,
    pub(crate) attempt: usize,
}

struct Row<'a> {
    e: &'a Event,
    link: &'a TraceLink,
    index: Option<usize>,
    task: &'a str,
}
impl Row<'_> {
    fn node(&self, kind: &str, status: &str) -> Node {
        let e = self.e;
        let title = if !e.title.is_empty() {
            e.title.clone()
        } else if !e.tool.is_empty() {
            e.tool.clone()
        } else if !e.role.is_empty() {
            e.role.clone()
        } else {
            match kind {
                "agent" => "会话",
                "hook" => "Hook",
                _ => "事件",
            }
            .into()
        };
        Node {
            id: if e.id > 0 {
                format!("{}:{}", self.task, e.id)
            } else {
                format!("{}:local:{}", self.task, self.index.unwrap_or_default())
            },
            parent: None,
            role: e.role.clone(),
            title,
            kind: kind.into(),
            status: status.into(),
            at: e.at,
            end: e.end,
            detail: e.detail.clone(),
            event: self.index,
            attempt: self.link.attempt.max(1),
        }
    }
}

// Ambiguous identities are not edges. Session IDs may be reused by a later
// scheduler round; require an exact run first, then a unique prior occurrence.
fn bind<K: std::hash::Hash + Eq>(map: &mut HashMap<K, Option<usize>>, key: K, index: usize) {
    map.entry(key)
        .and_modify(|v| {
            if *v != Some(index) {
                *v = None
            }
        })
        .or_insert(Some(index));
}

pub(crate) fn project(run: &Run) -> Vec<Node> {
    let empty = TraceLink::default();
    let links = &run.context.links;
    let mut rows = Vec::new();
    if links.iter().any(|link| link.record.is_some()) {
        let indices: HashMap<_, _> = run
            .events
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id, i))
            .collect();
        for link in links.iter() {
            if let Some(e) = &link.record {
                rows.push(Row {
                    e,
                    link,
                    index: indices.get(&e.id).copied(),
                    task: &link.task,
                })
            }
        }
    } else {
        let metadata: HashMap<_, _> = links.iter().map(|l| (l.event, l)).collect();
        for (index, e) in run.events.iter().enumerate() {
            rows.push(Row {
                e,
                index: Some(index),
                link: metadata.get(&e.id).copied().unwrap_or(&empty),
                task: &run.id,
            });
        }
    }
    // A stop covers parked rounds as well as the current Pi invocation.
    // Only use receipts from the same task revision.
    let stops: HashMap<_, _> = rows
        .iter()
        .filter(|r| matches!(r.e.kind.as_str(), "workflow_stopped" | "parent_plan_ended"))
        .map(|r| ((r.task, r.e.revision), r.e))
        .collect();
    let mut nodes: Vec<Node> = Vec::new();
    let mut sessions = HashMap::new();
    let mut sole_session = HashMap::new();
    let mut unique = HashMap::new();
    let mut hooks: HashMap<_, usize> = HashMap::new();
    let mut started = HashMap::new();
    let mut activations = Vec::new();
    let mut delegated = HashMap::new();
    let mut parents = HashMap::new();
    let mut assignments = HashMap::new();
    let mut tasks = HashMap::new();
    let mut pending_children = Vec::new();
    let mut attempts = HashMap::new();
    let mut pending_hooks = Vec::new();
    let mut open_tools = HashMap::new();
    let mut registrations = HashMap::new();
    let mut results = Vec::new();
    // A task, scheduler run, and work node may all describe one session.
    // Only use a scheduler placeholder when no session is recorded yet.
    let active: std::collections::HashSet<_> = rows
        .iter()
        .filter(|r| r.e.kind == "pi_session")
        .map(|r| r.task)
        .collect();
    for row in &rows {
        let Row {
            e, link: l, task, ..
        } = *row;
        let scope = (task, e.revision);
        let round = (scope, e.run_id.as_str());
        let identity = (round, e.session.as_str());
        let hook = (scope, l.hook.as_str());
        let assignment = (scope, l.node.as_str());
        let parent_scope = (
            l.parent_task.as_str(),
            l.parent_revision.unwrap_or(e.revision),
        );
        let delegate = delegated.get(&(parent_scope, task)).copied().flatten();
        let caller = |s: &str| {
            sessions
                .get(&(round, s))
                .copied()
                .or_else(|| unique.get(&(scope, s)).copied().flatten())
        };
        let owner = (!e.session.is_empty())
            .then(|| caller(&e.session))
            .flatten();
        let i = nodes.len();
        let parent = |index: usize| nodes[index].id.clone();
        match e.kind.as_str() {
            "task_created" if !l.parent_task.is_empty() && !active.contains(task) => {
                let n = row.node("event", "queued");
                // A split inserts its children before the planner's receipt.
                pending_children.push((i, (parent_scope, task)));
                tasks.insert(task, i);
                nodes.push(n);
            }
            "subtasks_created" => {
                if let Some(&j) = sessions.get(&identity) {
                    for target in &l.delegates {
                        bind(&mut delegated, (scope, target.as_str()), j);
                    }
                }
            }
            "run_started" if !l.parent_task.is_empty() => {
                if let Some(&j) = tasks.get(task) {
                    let n = &mut nodes[j];
                    n.status = if l.finished.is_some() {
                        "waiting"
                    } else {
                        "running"
                    }
                    .into();
                }
            }
            "workflow_ended" | "subtask_accepted" => {
                let id = if e.kind == "workflow_ended" {
                    task
                } else {
                    l.node.as_str()
                };
                if let Some(&j) = tasks.get(id) {
                    let n = &mut nodes[j];
                    n.status = if l.status == "failed" {
                        "failed"
                    } else {
                        "done"
                    }
                    .into();
                    n.end = Some(e.at);
                }
            }
            "orch_node_created" if !l.node.is_empty() && !l.parent_node.is_empty() => {
                parents.insert(assignment, l.parent_node.as_str());
            }
            "pi_session" | "agent_start" | "work" => {
                if e.kind == "agent_start" && owner.is_some() {
                    continue;
                }
                let mut n = row.node("agent", if e.end.is_some() { "done" } else { "running" });
                let source = (!l.parent_session.is_empty())
                    .then(|| caller(&l.parent_session))
                    .flatten();
                n.parent = source
                    .or_else(|| delegated.get(&(scope, l.node.as_str())).copied().flatten())
                    .or_else(|| {
                        parents
                            .get(&assignment)
                            .and_then(|p| assignments.get(&(scope, *p)))
                            .copied()
                            .flatten()
                    })
                    .or(delegate)
                    .map(parent);
                if !l.node.is_empty() {
                    bind(&mut assignments, assignment, i);
                }
                if !l.hook.is_empty() {
                    if let Some(&j) = hooks.get(&hook) {
                        n.parent = Some(parent(j));
                        if !l.review_stage.is_empty() {
                            nodes[j].status = "running".into();
                            nodes[j].end = None;
                        }
                        n.attempt = n.attempt.max(nodes[j].attempt);
                    } else {
                        // Source provenance alone is not a delegation. Keep the
                        // launch independent until its Hook record is visible.
                        if l.review_stage.is_empty() {
                            n.parent = None;
                        }
                        activations.push((i, hook))
                    }
                }
                if e.kind == "pi_session" && !e.run_id.is_empty() {
                    bind(&mut sole_session, round, i);
                }
                if !e.session.is_empty() {
                    sessions.insert(identity, i);
                    bind(&mut unique, (scope, e.session.as_str()), i);
                }
                // Re-entering an assignment can be an ordinary continuation.
                // Increment only for a retry receipt or a prior failed attempt.
                let previous = if !l.node.is_empty() && l.generation.is_some() {
                    attempts.insert((assignment, l.generation, e.role.as_str()), i)
                } else {
                    owner
                };
                if let Some(j) = previous
                    && (l.retry || nodes[j].status == "failed")
                {
                    n.attempt = n.attempt.max(nodes[j].attempt + 1);
                } else if l.retry {
                    n.attempt = n.attempt.max(2);
                }
                // A completed scheduler round is not a session verdict.
                if n.end.is_none() && l.finished.is_some() {
                    n.status = "waiting".into();
                }
                if n.end.is_none()
                    && let Some(stop) = stops.get(&scope)
                    && e.id <= stop.id
                {
                    let execution = l.execution.as_deref();
                    let state = execution.and_then(|data| data["state"].as_str());
                    let at = execution.and_then(|data| data["state_at"].as_i64());
                    let (status, end) = match (state, at) {
                        (Some(state @ ("done" | "error")), Some(at)) if at <= stop.at => {
                            (state, at)
                        }
                        _ => ("stopped", stop.at),
                    };
                    n.status = status.into();
                    n.end = Some(end.max(n.at));
                }
                nodes.push(n);
            }
            "tool_execution_start" | "tool_execution_end"
                if e.tool == "codemode" || !l.parent_call.is_empty() =>
            {
                let start = e.kind == "tool_execution_start";
                let key = (
                    identity,
                    l.parent_call.as_str(),
                    e.tool.as_str(),
                    e.call.as_str(),
                );
                let identifiable = !e.call.is_empty() && !e.session.is_empty();
                if identifiable
                    && !start
                    && let Some(Some(j)) = open_tools.remove(&key)
                {
                    let n: &mut Node = &mut nodes[j];
                    n.status = l.status.clone();
                    n.end = Some(e.at.max(n.at));
                    n.detail = e.detail.clone();
                    n.event = row.index.or(n.event);
                    continue;
                }
                let mut n = row.node("tool", &l.status);
                n.parent = if l.parent_call.is_empty() {
                    sessions.get(&identity).copied().map(parent)
                } else {
                    open_tools
                        .get(&(identity, "", "codemode", l.parent_call.as_str()))
                        .copied()
                        .flatten()
                        .map(parent)
                };
                if start {
                    // A visible end receipt still takes precedence when encountered later.
                    if let Some(at) = l.finished {
                        n.status = "interrupted".into();
                        n.end = Some(at.max(e.at));
                    }
                    if identifiable {
                        bind(&mut open_tools, key, i);
                    }
                } else {
                    n.end = Some(e.at);
                }
                nodes.push(n);
            }
            "review_update" => {
                if let Some(&j) = hooks.get(&hook) {
                    let n = &mut nodes[j];
                    n.status = l.status.clone();
                    n.end = matches!(n.status.as_str(), "done" | "failed").then_some(e.at);
                    n.detail = match n.status.as_str() {
                        "done" => "独立复核通过",
                        "failed" => "独立复核退回",
                        _ => "等待独立复核",
                    }
                    .into();
                }
            }
            "workflow_hook_agent_started" if !l.hook.is_empty() => {
                // Synchronous handlers write their public receipt *after* the
                // reviewer returns. The durable start already proves activation.
                let mut n = row.node("hook", "running");
                if !l.parent_session.is_empty() {
                    n.parent = caller(&l.parent_session).map(parent);
                }
                if let Some(&j) = hooks.get(&hook) {
                    if nodes[j].status == "queued" {
                        nodes[j].status = "running".into();
                        started.insert(identity, j);
                        continue;
                    }
                    n.attempt = nodes[j].attempt + 1;
                }
                started.insert(identity, i);
                hooks.insert(hook, i);
                nodes.push(n);
            }
            "workflow_hook_agent_settled" | "workflow_hook_agent_fault" => {
                if let Some(&j) = started.get(&identity) {
                    let n = &mut nodes[j];
                    n.status = l.status.clone();
                    n.end = Some(e.at);
                    n.detail = e.detail.clone();
                }
                if let Some(&j) = sessions.get(&identity) {
                    let n = &mut nodes[j];
                    if n.end.is_none() || e.kind == "workflow_hook_agent_fault" {
                        n.status = if e.kind == "workflow_hook_agent_fault" {
                            "failed"
                        } else {
                            "done"
                        }
                        .into();
                        n.end = Some(e.at);
                    }
                }
            }
            "workflow_hook_result" if !l.hook.is_empty() => results.push(row),
            "workflow_hook" | "sync" | "async" => {
                if e.kind == "workflow_hook" && l.status == "queued" && !l.hook.is_empty() {
                    registrations.insert(
                        (hook, e.tool.as_str()),
                        hooks.get(&hook).copied().unwrap_or(i),
                    );
                }
                let mut n = row.node(
                    "hook",
                    if l.status.is_empty() {
                        "done"
                    } else {
                        &l.status
                    },
                );
                if e.end.is_none() && matches!(n.status.as_str(), "done" | "failed") {
                    n.end = Some(e.at)
                }
                n.parent = sessions.get(&identity).copied().map(parent);
                if !l.hook.is_empty()
                    && let Some(&j) = hooks.get(&hook)
                {
                    let receipt = &mut nodes[j];
                    receipt.status = n.status;
                    receipt.title = n.title;
                    receipt.detail = n.detail;
                    receipt.end = n.end;
                    receipt.event = n.event;
                    if receipt.parent.is_none() {
                        receipt.parent = n.parent;
                        if receipt.parent.is_none() && !e.session.is_empty() {
                            pending_hooks.push((j, identity));
                        }
                    }
                    continue;
                }
                if n.parent.is_none() && !e.session.is_empty() {
                    pending_hooks.push((i, identity));
                }
                if !l.hook.is_empty() {
                    hooks.insert(hook, i);
                }
                nodes.push(n);
            }
            "agent_reply" | "brainstorm_dispatch" | "agent_draft" | "action_failed" => {
                let failed = matches!(e.kind.as_str(), "agent_draft" | "action_failed");
                // Provider failures may name only the scheduler run. Never guess
                // between parallel sessions or replace a settled session's receipt.
                let target = if e.kind == "action_failed" && e.session.is_empty() {
                    sole_session
                        .get(&round)
                        .copied()
                        .flatten()
                        .filter(|&j| nodes[j].end.is_none())
                } else {
                    sessions.get(&identity).copied()
                };
                if let Some(j) = target {
                    let n = &mut nodes[j];
                    n.end = Some(e.at);
                    n.status = if failed { "failed" } else { "done" }.into();
                    n.detail = e.detail.clone();
                    for target in &l.delegates {
                        bind(&mut delegated, (scope, target.as_str()), j)
                    }
                }
            }
            _ => {}
        }
    }
    for (i, key) in pending_children {
        if let Some(Some(j)) = delegated.get(&key) {
            nodes[i].parent = Some(nodes[*j].id.clone());
        }
    }
    // Registration may be committed after a fast worker settles. Join only
    // visible records, preserving the registration identity for navigation.
    for row in results {
        let e = row.e;
        let key = ((row.task, e.revision), row.link.hook.as_str());
        if let Some(&j) = registrations.get(&(key, e.tool.as_str())) {
            let n = &mut nodes[j];
            n.status = row.link.status.clone();
            n.at = n.at.min(e.at);
            n.end = Some(e.at);
            n.detail = e.detail.clone();
            n.event = row.index.or(n.event);
        }
    }
    for (i, key) in activations {
        if let Some(j) = hooks.get(&key)
            && nodes[*j].parent.as_ref() != Some(&nodes[i].id)
        {
            nodes[i].parent = Some(nodes[*j].id.clone());
        }
    }
    // A before_agent receipt may precede pi_session in the same run.
    for (i, key) in pending_hooks {
        if let Some(&j) = sessions.get(&key)
            && nodes[j].parent.as_ref() != Some(&nodes[i].id)
        {
            nodes[i].parent = Some(nodes[j].id.clone());
        }
    }
    if nodes.is_empty() {
        for row in rows {
            let mut n = row.node(
                "event",
                match row.e.kind.as_str() {
                    "action_failed" | "agent_draft" => "failed",
                    "workflow_hook_result" | "orch_node_created" | "orch_node_state"
                        if !row.link.status.is_empty() =>
                    {
                        &row.link.status
                    }
                    _ => "done",
                },
            );
            if row.e.end.is_none() && matches!(n.status.as_str(), "done" | "failed" | "stale") {
                n.end = Some(n.at)
            }
            nodes.push(n)
        }
    }
    nodes
}
