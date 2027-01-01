//! Project launches, decisions and flow from the full, revision-scoped trace.
use super::{Lanes, Node};
use orbita_app::engine::{Event, Run};
use std::collections::HashMap;

pub(super) struct Decision<'a> {
    pub request: &'a Event,
    pub answer: Option<&'a Event>,
    pub owner: Option<usize>,
}

#[derive(Default)]
pub(super) struct Activity {
    pub finish: Option<i64>,
    pub waits: Vec<(i64, i64)>,
}

pub(super) struct History<'a> {
    pub first: i64,
    pub last: i64,
    pub ticking: bool,
    pub stopped: Option<i64>,
    pub activity: Vec<Activity>,
    pub decisions: Vec<Decision<'a>>,
    /// (Child launch, parent launch, return time)
    pub returns: Vec<(usize, usize, i64)>,
}

impl<'a> History<'a> {
    pub fn new(run: &'a Run, lanes: &Lanes, nodes: &[Node], has_pending: bool) -> Self {
        let links = run
            .context
            .links
            .iter()
            .filter_map(|l| Some((l, l.record.as_ref()?)));
        let events = run.events.iter().chain(links.clone().map(|(_, e)| e));
        let first = events
            .clone()
            .map(|e| e.at)
            .chain(nodes.iter().map(|n| n.at))
            .min()
            .unwrap_or(run.created_at);
        let last = events
            .map(|e| e.end.unwrap_or(e.at))
            .chain(links.clone().filter_map(|(link, _)| link.finished))
            .chain(nodes.iter().map(|n| n.end.unwrap_or(n.at)))
            .max()
            .unwrap_or(first);
        let mut activity: Vec<_> = nodes
            .iter()
            .map(|n| Activity {
                finish: n.end.or_else(|| {
                    (!run.terminal
                        && matches!(
                            n.status.as_str(),
                            "running" | "thinking" | "replying" | "tool"
                        ))
                    .then_some(last)
                }),
                waits: Vec::new(),
            })
            .collect();
        let mut stopped = None;
        let mut scope_ends = HashMap::new();
        let mut decisions: Vec<Decision> = Vec::new();
        let mut returns = Vec::new();
        let indices: HashMap<_, _> = lanes
            .rows
            .iter()
            .map(|&i| (nodes[i].id.as_str(), i))
            .collect();
        let mut launches: HashMap<_, Vec<_>> = HashMap::new();
        let mut assignments = HashMap::new();
        let mut waiting: HashMap<_, (usize, i64)> = HashMap::new();
        let mut children = HashMap::new();
        for (link, e) in links.clone() {
            let scope = (link.task.as_str(), e.revision);
            let assignment = (scope, link.node.as_str(), link.generation);
            let root = link.task == run.id;
            // A launch's finish can postdate the last event in its revision.
            let end = e.end.unwrap_or(e.at).max(link.finished.unwrap_or(e.at));
            let until = scope_ends.entry(scope).or_insert(end);
            *until = (*until).max(end);
            match e.kind.as_str() {
                "workflow_stopped" if root && e.revision == run.context.revision => {
                    stopped = Some(e.at)
                }
                "pi_session" => {
                    let Some(&i) = indices.get(format!("{}:{}", link.task, e.id).as_str()) else {
                        continue;
                    };
                    if !e.session.is_empty() {
                        launches
                            .entry((scope, e.session.as_str()))
                            .or_default()
                            .push((e, i, link.finished));
                    }
                    if !link.node.is_empty() {
                        assignments.insert(assignment, i);
                        if let Some((owner, start)) = waiting.remove(&assignment) {
                            activity[owner].waits.push((start, e.at));
                        }
                    }
                    // Acceptance identifies a task, not a particular Pi invocation.
                    // Draw it only when that child has one unambiguous source lane.
                    if !root
                        && link.parent_task == run.id
                        && let Some(parent) = lanes.graph.parents[i]
                        && nodes[parent]
                            .id
                            .rsplit_once(':')
                            .is_some_and(|(task, _)| task == run.id)
                    {
                        children
                            .entry((link.task.as_str(), link.parent_revision))
                            .and_modify(|prior| *prior = None)
                            .or_insert(Some(i));
                    }
                }
                "orch_node_state" if !link.node.is_empty() => {
                    if let Some((owner, start)) = waiting.remove(&assignment) {
                        activity[owner].waits.push((start, e.at));
                    }
                    if link.status == "waiting"
                        && let Some(&i) = assignments.get(&assignment)
                    {
                        waiting.insert(assignment, (i, e.at));
                    }
                }
                "subtask_accepted" if root => {
                    if let Some(&Some(i)) = children.get(&(link.node.as_str(), Some(e.revision)))
                        && let Some(parent) = lanes.graph.parents[i]
                    {
                        returns.push((i, parent, e.at));
                    }
                }
                _ => {}
            }
        }
        // Only live intervals advance with wall time. A closed run, older
        // revision or detached descendant keeps its recorded boundary.
        let current = (run.id.as_str(), run.context.revision);
        let ticking = !run.terminal
            && stopped.is_none()
            && (has_pending
                || waiting.keys().any(|(scope, ..)| *scope == current)
                || launches.iter().any(|(&(scope, _), sessions)| {
                    scope == current
                        && sessions.last().is_some_and(|&(_, i, finished)| {
                            let n = &nodes[i];
                            (n.end.is_none() && super::working(n))
                                || (n.status == "waiting" && finished.is_some())
                        })
                }));
        let last = if ticking {
            last.max(orbita::now())
        } else {
            last
        };
        // Never extend a parked round into a replacement revision or beyond a stop.
        let horizon = |scope| {
            if scope == current {
                stopped.unwrap_or(last)
            } else {
                scope_ends[&scope]
            }
        };
        for ((scope, ..), (owner, start)) in waiting {
            activity[owner].waits.push((start, horizon(scope)));
        }
        for (&(scope, _), sessions) in &launches {
            let until = horizon(scope);
            for (k, &(_, i, finished)) in sessions.iter().enumerate() {
                let a = &mut activity[i];
                if nodes[i].end.is_none() && a.finish.is_some() {
                    a.finish = Some(until);
                }
                if matches!(nodes[i].status.as_str(), "waiting" | "stopped")
                    && let Some(start) = finished.filter(|&t| t <= until)
                {
                    let end = sessions.get(k + 1).map_or(until, |(next, ..)| next.at);
                    if start <= end {
                        a.finish = Some(start);
                        if start < end && a.waits.is_empty() {
                            a.waits.push((start, end));
                        }
                    }
                }
            }
        }
        // Prefer the requesting scheduler round. An unscoped return receipt
        // cannot disambiguate multiple launches of a resumed session.
        let owner = |task: &str, event: &Event| {
            let sessions = launches.get(&((task, event.revision), event.session.as_str()))?;
            let mut matches = sessions.iter().filter(|(launch, ..)| {
                launch.id <= event.id && (event.run_id.is_empty() || launch.run_id == event.run_id)
            });
            let &(_, i, _) = matches.next()?;
            matches.next().is_none().then_some(i)
        };
        let mut requests = HashMap::new();
        for (link, event) in links {
            if event.kind == "workflow_result_returned"
                && let Some(i) = owner(&link.task, event)
                && let Some(parent) = lanes.graph.parents[i]
            {
                returns.push((i, parent, event.at));
            }
            // The journal and decision form belong to the selected task only.
            if link.task != run.id {
                continue;
            }
            let key = (event.revision, event.call.as_str());
            match event.kind.as_str() {
                "decision_requested" => {
                    if !event.call.is_empty() {
                        requests.insert(key, decisions.len());
                    }
                    decisions.push(Decision {
                        request: event,
                        answer: None,
                        owner: owner(&link.task, event),
                    });
                }
                "decision_answered" => {
                    if let Some(i) = requests.remove(&key) {
                        decisions[i].answer = Some(event);
                    } else {
                        // Preserve standalone historical answers without inventing a wait.
                        decisions.push(Decision {
                            request: event,
                            answer: Some(event),
                            owner: None,
                        });
                    }
                }
                _ => {}
            }
        }
        Self {
            first,
            last,
            ticking,
            stopped,
            activity,
            decisions,
            returns,
        }
    }
}
