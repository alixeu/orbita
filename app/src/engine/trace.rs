//! Read alongside the paged journal, in the same SQLite snapshot. Retain only
//! display fields and identifiers. Never send action arguments or sessions to UI.
use super::{
    Event,
    timeline::{audited_tool, event_detail, excerpt},
};
use anyhow::Result;
use orbita::store::{Db, Task};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TraceLink {
    pub event: i64,
    pub parent_session: String,
    pub parent_call: String,
    pub hook: String,
    pub asynchronous: bool,
    pub review_stage: String,
    pub review_result: Option<String>,
    pub status: String,
    pub attempt: usize,
    pub retry: bool,
    pub task: String,
    pub parent_task: String,
    pub parent_revision: Option<i64>,
    pub node: String,
    pub parent_node: String,
    pub generation: Option<i64>,
    pub delegates: Vec<String>,
    pub finished: Option<i64>,
    pub record: Option<Event>,
    /// Live metrics for the current run.
    pub execution: Option<std::sync::Arc<Value>>,
}

pub(super) fn read(db: &Db<'_>, task: &Task) -> Result<Vec<TraceLink>> {
    let mut out = Vec::new();
    append(db, task, false, &mut out)?;
    // parent_id alone survives replacement of a plan. Only traverse the
    // revision-checked development tree, and never enter a different workflow.
    if task.mode.is_development()
        && task.data["children"].is_array()
        && task.workflow_definition().is_ok()
    {
        let Ok(tree) = db.development_tree(task) else {
            return Ok(out);
        };
        let mut included = std::collections::HashSet::from([task.id.clone()]);
        for row in tree.iter().skip(1) {
            let node = &row["node"];
            if !node["parent_id"]
                .as_str()
                .is_some_and(|id| included.contains(id))
            {
                continue;
            }
            let child = db.get(orbita::string(node, "node_id")?)?;
            if child.data["agent_workflow"] == task.data["agent_workflow"]
                && child.data["agent_workflow_digest"] == task.data["agent_workflow_digest"]
            {
                append(db, &child, true, &mut out)?;
                included.insert(child.id);
            }
        }
        out.sort_by_key(|link| link.event);
    }
    Ok(out)
}

// The key is the runtime's JSON tuple, including the declaration index before
// tool filtering. Never match a declaration by a label or handler alone.
pub(super) fn declaration<'a>(definition: &'a Value, d: &Value) -> Option<(&'a [Value], usize)> {
    let key: Value = serde_json::from_str(d["key"].as_str()?).ok()?;
    let role = d["workflow_role"].as_str()?;
    let trigger = d["event"].as_str()?;
    let index = usize::try_from(key[6].as_u64()?).ok()?;
    if key.as_array()?.len() != 7
        || key[0] != "hook"
        || key[1] != d["source"]
        || key[2] != d["version"]
        || key[3] != role
        || key[4] != trigger
        || key[5] != d["tool"]
        || d["role"] != role
    {
        return None;
    }
    let owner = match trigger {
        "before_workflow" | "after_workflow" if definition["entry"] == role => definition,
        "before_agent" | "after_agent" | "before_tool" | "after_tool" => &definition["roles"][role],
        _ => return None,
    };
    let hooks = owner["hooks"][trigger].as_array()?;
    let item = hooks.get(index)?;
    (item["handler"] == d["receipt"]["handler"] && item["tool"] == d["tool"])
        .then_some((hooks, index))
}

#[derive(Clone)]
struct Stage {
    key: String,
    writer: String,
    version: Option<i64>,
}
struct Candidate {
    stage: Stage,
    id: String,
    direction: String,
    attempt: Option<Attempt>,
}
struct Attempt {
    launch: usize,
    run: String,
    session: String,
    decision: Option<bool>,
}
struct Development {
    id: i64,
    key: String,
    run: String,
    digest: String,
    session: Option<String>,
}
struct Direction {
    key: String,
    session: String,
    verdict: String,
    digest: String,
    direction: String,
}
#[derive(Default)]
struct Reviews {
    writers: HashMap<(String, String), Option<i64>>,
    handoffs: HashMap<(String, String), Value>,
    eligible: HashMap<String, Option<Stage>>,
    current: Option<Candidate>,
    dev: Option<Development>,
    directions: HashMap<i64, Direction>,
}
fn field<'a>(d: &'a Value, k: &str) -> Option<&'a str> {
    d[k].as_str().filter(|s| !s.is_empty())
}

// State is local to a single task and revision and consumed in journal order.
// Return a hook binding or a time-stamped change. Never backfill a historical
// event with a later decision. No decision arguments enter the display model.
impl Reviews {
    fn observe(
        &mut self,
        e: &Event,
        d: &Value,
        definition: &Value,
        reviewer: &str,
        dev: bool,
        links: &mut [TraceLink],
    ) -> Option<(String, &'static str)> {
        if e.run_id.is_empty() || reviewer.is_empty() {
            return None;
        }
        let run = &e.run_id;
        let phase = if dev { "review" } else { "brainstorm_verify" };
        let target = format!("agent:{reviewer}");
        match e.kind.as_str() {
            "pi_session" if d["workflow_role"] == definition["entry"] && !e.session.is_empty() => {
                self.writers
                    .insert((run.clone(), e.session.clone()), d["version"].as_i64());
                None
            }
            "workflow_engine_handoff" => {
                let key = field(d, "key")?;
                self.handoffs.insert(
                    (run.clone(), key.into()),
                    serde_json::json!({
                        "phase":d["phase"],"source":d["source"],"version":d["version"],
                        "session_id":d["session_id"],"stages":d["stages"]
                    }),
                );
                None
            }
            "workflow_hook"
                if d["event"] == "after_agent"
                    && d["status"] == "candidate"
                    && d["receipt"]["state"] == "waiting"
                    && d["workflow_role"] == definition["entry"] =>
            {
                let key = field(d, "key")?;
                let handoff = self.handoffs.remove(&(run.clone(), key.to_owned()))?;
                let version = *self.writers.get(&(run.clone(), e.session.clone()))?;
                let (hooks, index) = declaration(definition, d)?;
                let stages = handoff["stages"].as_array()?;
                if !["phase", "source", "version", "session_id"]
                    .iter()
                    .all(|k| field(d, k).is_some() && d[*k] == handoff[*k])
                    || stages.last()? != &target
                    || hooks.len() != index + stages.len()
                    || !hooks[index..]
                        .iter()
                        .zip(stages)
                        .all(|(h, s)| h["async"] != true && h["handler"] == *s)
                    || if dev {
                        d["phase"] != "implement" || stages.len() != 2 || stages[0] != "run_checks"
                    } else {
                        !matches!(
                            d["phase"].as_str(),
                            Some("brainstorm_overall" | "brainstorm_synthesize")
                        ) || stages.len() != 1
                            || version.is_none()
                    }
                {
                    return None;
                }
                let stage = Stage {
                    key: key.into(),
                    writer: e.session.clone(),
                    version,
                };
                self.eligible
                    .entry(run.clone())
                    .and_modify(|v| *v = None)
                    .or_insert(Some(stage));
                Some((key.into(), "waiting"))
            }
            "brainstorm_review_pending" if !dev && d["step"] == "verify" => {
                let old = self.current.take();
                let id = field(d, "candidate_id")?;
                let stage = match self.eligible.remove(run) {
                    Some(stage) => stage?,
                    None => old.filter(|c| c.id == id)?.stage,
                };
                if stage.version? != d["version"].as_i64()? {
                    return None;
                }
                let change = (stage.key.clone(), "waiting");
                self.current = Some(Candidate {
                    stage,
                    id: id.into(),
                    direction: field(d, "direction")?.into(),
                    attempt: None,
                });
                Some(change)
            }
            "pi_session" if !dev && d["phase"] == phase => {
                let c = self.current.as_mut()?;
                c.attempt = None;
                if d["workflow_role"] != reviewer
                    || e.session.is_empty()
                    || e.session == c.stage.writer
                    || !matches!(
                        d["event_kind"].as_str(),
                        Some("review.requested" | "review.retry")
                    )
                    || d["version"].as_i64() != c.stage.version
                    || !d["hook_key"].is_null()
                {
                    return None;
                }
                c.attempt = Some(Attempt {
                    // The current launch is appended immediately after observation.
                    launch: links.len(),
                    run: run.clone(),
                    session: e.session.clone(),
                    decision: None,
                });
                Some((c.stage.key.clone(), "running"))
            }
            "review_decision" if !dev && d["effective"] == true && d["phase"] == phase => {
                let c = self.current.as_mut()?;
                let a = c.attempt.as_mut()?;
                if a.run == *run {
                    a.decision = None;
                    if a.session == e.session
                        && d["candidate_id"] == c.id
                        && d["candidate_version"].as_i64() == c.stage.version
                        && d["review_direction"] == c.direction
                        && field(d, "receipt_id").is_some()
                    {
                        a.decision = match d["tool"].as_str()? {
                            "approve_review" => Some(true),
                            "request_changes" => Some(false),
                            _ => None,
                        };
                    }
                }
                None
            }
            "brainstorm_review" if !dev => {
                let c = self.current.as_mut()?;
                let a = c.attempt.take()?;
                if a.run != *run
                    || d["candidate_id"] != c.id
                    || d["direction"] != c.direction
                    || d["version"].as_i64() != c.stage.version
                    || d["independent"] != true
                    || field(d, "verification_id").is_none()
                {
                    return None;
                }
                let status = match (a.decision?, d["status"].as_str()?) {
                    (true, "verified") => "done",
                    (false, "revise") => "failed",
                    _ => return None,
                };
                // Only a matching effective decision and host verification can
                // annotate this launch. A model reply cannot supply this result.
                links[a.launch].review_result = Some(super::timeline::review_result(d));
                Some((c.stage.key.clone(), status))
            }
            "candidate" if dev => {
                self.current = None;
                self.dev = None;
                self.directions.clear();
                let stage = self.eligible.remove(run)??;
                if d["session"] != stage.writer {
                    return None;
                }
                self.current = Some(Candidate {
                    stage,
                    id: field(d, "checkpoint")?.into(),
                    direction: String::new(),
                    attempt: None,
                });
                None
            }
            "development_review_started" if dev => {
                self.dev = None;
                let c = self.current.as_mut()?;
                if d["head"] != c.id || d["independence"] != "fresh_session" {
                    return None;
                }
                c.direction = field(d, "direction")?.into();
                self.dev = Some(Development {
                    id: e.id,
                    key: field(d, "key")?.into(),
                    run: run.clone(),
                    digest: field(d, "evidence_digest")?.into(),
                    session: None,
                });
                Some((c.stage.key.clone(), "waiting"))
            }
            "pi_session" if dev && d["phase"] == phase => {
                let c = self.current.as_ref()?;
                let a = self.dev.as_mut()?;
                if d["workflow_role"] != reviewer
                    || e.session.is_empty()
                    || e.session == c.stage.writer
                    || a.run != *run
                    || !d["hook_key"].is_null()
                {
                    return None;
                }
                a.session = Some(e.session.clone());
                Some((c.stage.key.clone(), "running"))
            }
            "development_review_direction" if dev => {
                let c = self.current.as_ref()?;
                let a = self.dev.take()?;
                let session = a.session?;
                if a.run == *run
                    && d["head"] == c.id
                    && d["attempt_event"] == a.id
                    && d["session"] == session
                    && d["key"] == a.key
                    && d["direction"] == c.direction
                    && d["revision"] == e.revision
                    && d["evidence_digest"] == a.digest
                {
                    self.directions.insert(
                        a.id,
                        Direction {
                            key: a.key,
                            session,
                            verdict: field(d, "verdict")?.into(),
                            digest: a.digest,
                            direction: c.direction.clone(),
                        },
                    );
                }
                None
            }
            "candidate_approved" | "review_rejected" if dev => {
                let c = self.current.as_ref()?;
                let r = &d["review"];
                let evidence = self.directions.get(&r["attempt_event"].as_i64()?)?;
                let approved = e.kind == "candidate_approved";
                if r["key"] != evidence.key
                    || r["session"] != evidence.session
                    || r["verdict"] != evidence.verdict
                    || r["evidence_digest"] != evidence.digest
                    || r["direction"] != evidence.direction
                    || r["head"] != c.id
                    || r["revision"] != e.revision
                    || field(r, "review_digest").is_none()
                    || if approved {
                        evidence.verdict != "approve" || d["validation"]["head"] != c.id
                    } else {
                        evidence.verdict != "reject"
                    }
                {
                    return None;
                }
                Some((
                    c.stage.key.clone(),
                    if approved { "done" } else { "failed" },
                ))
            }
            _ => None,
        }
    }
}

// Registration records the initial reservation. Resolve only actions tied to
// this project's event log and the same task revision and Hook invocation.
fn tool_receipts(db: &Db<'_>, task: &Task) -> Result<HashMap<(i64, String), (Value, String)>> {
    let mut query = db.prepare_cached(
        "SELECT e.revision,e.data->>'hook_key',e.data->'notification',m.value->>'state'
         FROM events e JOIN metadata m ON m.key='workflow:external:receipt:'||(e.data->>'notification')
         WHERE e.task_id=?1 AND e.kind='workflow_hook_tool_reserved'
           AND e.data->>'handler'='tool:notify_local' AND m.value->>'target'='local'
           AND m.value->>'id'=e.data->>'notification' AND m.value->>'event'=e.data->>'event'
           AND m.value->>'state' IN ('delivered','failed','cancelled','timeout')
         UNION ALL
         SELECT e.revision,e.data->>'hook_key',e.data->'response'->'message_id',m.delivery_state
         FROM events e JOIN work_messages m ON m.id=e.data->'response'->>'message_id'
           AND m.root_task_id=e.task_id AND m.task_revision=e.revision
           AND m.sender_id=e.data->>'node_id' AND m.sender_generation=e.data->>'generation'
         WHERE e.task_id=?1 AND e.kind='workflow_thread_tool' AND e.data->>'name'='thread_send'
           AND e.data->>'hook_key' IS NOT NULL AND m.delivery_state='observed'",
    )?;
    let mut receipts = HashMap::new();
    let mut rows = query.query([&task.id])?;
    while let Some(row) = rows.next()? {
        if let Some(key) = row.get::<_, Option<String>>(1)? {
            receipts.insert((row.get(0)?, key), (row.get(2)?, row.get(3)?));
        }
    }
    Ok(receipts)
}

fn append(db: &Db<'_>, task: &Task, child: bool, out: &mut Vec<TraceLink>) -> Result<()> {
    let deliveries = tool_receipts(db, task)?;
    let mut executions = orbita::workflow::activity::executions(db, task)?;
    let mut query=db.prepare_cached("SELECT e.id,e.revision,e.run_id,e.created_at,e.kind,e.data,r.finished_at
        FROM events e LEFT JOIN runs r ON r.id=e.run_id AND r.task_id=e.task_id AND r.revision=e.revision
        WHERE e.task_id=?1 AND (e.kind IN ('pi_session','agent_reply','brainstorm_dispatch','workflow_hook',
        'workflow_hook_result','workflow_hook_agent_started','workflow_hook_agent_settled','workflow_hook_agent_fault',
        'orch_node_created','orch_node_state','agent_draft','action_failed',
        'workflow_engine_handoff','brainstorm_review_pending','review_decision','brainstorm_review',
        'candidate','development_review_started','development_review_direction','candidate_approved','review_rejected',
        'task_created','run_started','subtasks_created','subtask_accepted','workflow_ended',
        'workflow_stopped','parent_plan_ended','workflow_result_returned')
        OR (?2 AND e.kind IN ('decision_requested','decision_partial','decision_answered','orch_message_delivery'))
        OR (e.kind='pi_trace' AND e.data->>'type' IN ('tool_execution_start','tool_execution_end')
            AND (e.data->>'toolName'='codemode' OR e.data->>'parent_tool_call_id' IS NOT NULL)))
        ORDER BY e.id")?;
    let mut rows = query.query((&task.id, !child))?;
    let definition = task.workflow_definition().unwrap_or(&Value::Null);
    let roles = definition.get("roles");
    let dev = task.mode.is_development();
    let reviewer = orbita::workflow::roles::resolve(
        task,
        if dev { "review" } else { "brainstorm_verify" },
        &Value::Null,
    )
    .ok()
    .flatten()
    .unwrap_or_default();
    let mut reviews = HashMap::<i64, Reviews>::new();
    let mut titles = HashMap::new();
    let stored_title = task.spec["title"].as_str().unwrap_or_default();
    let summary = super::task_title(
        stored_title,
        task.spec["objective"].as_str().unwrap_or_default(),
    );
    let mut titled_launches = HashMap::new();
    let mut untitled_launches = HashMap::<(i64, String), usize>::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get(4)?;
        if !child
            && matches!(
                kind.as_str(),
                "task_created" | "run_started" | "workflow_ended"
            )
        {
            continue;
        }
        let d: Value = row.get(5)?;
        let text = |v: &Value| v.as_str().map(excerpt).unwrap_or_default();
        // Never bind two different IDs through a shared redaction or truncation.
        let identity = |s: &str| {
            if excerpt(s) == s {
                s.to_owned()
            } else {
                String::new()
            }
        };
        let exact = |v: &Value| identity(v.as_str().unwrap_or_default());
        let base = Event {
            id: row.get(0)?,
            revision: row.get::<_, Option<i64>>(1)?.unwrap_or_default(),
            run_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            at: row.get(3)?,
            ..Default::default()
        };
        let revision = base.revision;
        let link = TraceLink {
            event: base.id,
            task: task.id.clone(),
            parent_task: if child {
                task.parent_id.clone().unwrap_or_default()
            } else {
                String::new()
            },
            parent_revision: task.data["parent_revision"].as_i64(),
            finished: row.get(6)?,
            ..Default::default()
        };
        // Timeline anchors outlive the paged journal. Keep only the exact join
        // keys and a short public preview. Full documents load on selection.
        if matches!(
            kind.as_str(),
            "decision_requested"
                | "decision_partial"
                | "decision_answered"
                | "workflow_result_returned"
                | "orch_message_delivery"
        ) {
            out.push(TraceLink {
                record: Some(Event {
                    session: exact(&d["session_id"]),
                    call: exact(&d["request_id"]),
                    detail: text(&d["questions"][0]["question"]),
                    kind,
                    ..base
                }),
                ..link
            });
            continue;
        }
        if kind == "pi_trace" {
            let Some((tool, parent)) = audited_tool(&d) else {
                continue;
            };
            let start = d["type"] == "tool_execution_start";
            let status = match (start, d["isError"].as_bool()) {
                (true, _) => "running",
                (_, Some(true)) => "failed",
                (_, Some(false)) => "done",
                _ => "waiting",
            };
            let event = Event {
                role: text(&d["loop_session_role"]),
                session: super::timeline::session_id("pi_trace", &d)
                    .map(identity)
                    .unwrap_or_default(),
                call: field(&d, "toolCallId").map(identity).unwrap_or_default(),
                tool: excerpt(tool),
                title: excerpt(tool),
                kind: text(&d["type"]),
                detail: event_detail(&kind, &d),
                ..base
            };
            out.push(TraceLink {
                parent_call: parent.map(identity).unwrap_or_default(),
                status: status.into(),
                record: Some(event),
                ..link
            });
            continue;
        }
        let receipt = &d["receipt"];
        let hook_agent = kind.starts_with("workflow_hook_agent_");
        let hook = kind == "workflow_hook";
        let result = kind == "workflow_hook_result";
        let outcome = match d["state"].as_str() {
            Some("completed") => "done",
            Some("fault") => "failed",
            Some("stale") => "stale",
            _ => "",
        };
        if result
            && (d["async"] != true
                || outcome.is_empty()
                || field(&d, "key").is_none()
                || field(&d, "handler").is_none())
        {
            continue;
        }
        let declared = hook.then(|| declaration(definition, &d)).flatten();
        let role = d["workflow_role"]
            .as_str()
            .or_else(|| {
                [&d["role_id"], &d["role"]]
                    .into_iter()
                    .filter_map(Value::as_str)
                    .find(|r| roles.is_some_and(|pool| pool[*r].is_object()))
            })
            .unwrap_or_default();
        if kind == "orch_node_created"
            && let Some(node) = field(&d, "node_id")
        {
            let root = d["depth"] == 0 && d["parent_id"].is_null();
            titles.insert((revision, node.to_owned()), (text(&d["title"]), root));
        }
        let title = match kind.as_str() {
            "pi_session" => {
                let node = field(&d, "orch_node_id");
                let assignment = node.and_then(|id| titles.get(&(revision, id.to_owned())));
                let root = revision == task.revision
                    && d["hook_key"].is_null()
                    && (role.is_empty() || definition["entry"] == role)
                    && (node.is_none()
                        || node == Some(task.id.as_str())
                        || assignment.is_some_and(|(_, root)| *root));
                let title = field(&d, "assignment_title")
                    .or_else(|| assignment.map(|(title, _)| title.as_str()))
                    .filter(|title| !title.trim().is_empty());
                // Only the root's inherited task title can represent the quote
                // envelope. A delegation or review keeps its own exact title.
                if root && title.is_none_or(|title| title == stored_title) {
                    excerpt(summary)
                } else {
                    title.map(excerpt).unwrap_or_default()
                }
            }
            "workflow_hook" => declared
                .and_then(|(list, i)| field(&list[i], "name"))
                .map(excerpt)
                .unwrap_or_else(|| text(&receipt["handler"])),
            "orch_node_created" => text(&d["title"]),
            "task_created" => text(&d["spec"]["title"]),
            "run_started" => text(&d["phase"]),
            _ => String::new(),
        };
        let review_record = matches!(
            kind.as_str(),
            "workflow_engine_handoff"
                | "brainstorm_review_pending"
                | "review_decision"
                | "brainstorm_review"
                | "candidate"
                | "development_review_started"
                | "development_review_direction"
                | "candidate_approved"
                | "review_rejected"
        );
        let mut event = Event {
            role: if hook_agent {
                text(&d["source_role"])
            } else {
                role.into()
            },
            session: exact(if kind == "subtasks_created" {
                &d["session"]
            } else {
                &d["session_id"]
            }),
            call: exact(&d["tool_call_id"]),
            // The later public receipt can replace the node title with a display name.
            tool: match kind.as_str() {
                "workflow_hook_agent_started" => format!("agent:{}", text(&d["role"])),
                "workflow_hook_result" => text(&d["handler"]),
                _ => text(&receipt["handler"]),
            },
            title,
            detail: if review_record || kind == "subtasks_created" {
                String::new()
            } else {
                event_detail(&kind, &d)
            },
            kind: kind.clone(),
            ..base
        };
        let review = reviews.entry(event.revision).or_default();
        let binding = review.observe(&event, &d, definition, &reviewer, dev, out);
        // The verified launch already knows its candidate direction. A later
        // completed mailbox node is a receipt, not a second execution.
        if kind == "pi_session"
            && binding.is_some()
            && event.title.is_empty()
            && let Some(candidate) = &review.current
        {
            event.title = match candidate.direction.as_str() {
                "goal" => "目标复核".into(),
                "evidence" => "证据复核".into(),
                "delivery" => "交付复核".into(),
                "whole" => "整体复核".into(),
                "" => "独立复核".into(),
                direction => format!("复核 · {}", excerpt(direction)),
            };
        }
        if kind == "pi_session" && !event.title.is_empty() && !event.session.is_empty() {
            let count = titled_launches
                .entry((revision, event.session.clone(), event.title.clone()))
                .or_insert(0usize);
            *count += 1;
            if *count > 1 {
                event.title = format!("第 {count} 次 · {}", event.title);
            }
        } else if kind == "pi_session" && event.title.is_empty() && !role.is_empty() {
            let count = untitled_launches
                .entry((revision, role.to_owned()))
                .or_default();
            *count += 1;
            if *count > 1 {
                let name = roles
                    .filter(|_| revision == task.revision)
                    .and_then(|roles| field(&roles[role], "name"))
                    .unwrap_or(role);
                event.title = format!("{} · 第 {} 次", excerpt(name), count);
            }
        }
        if review_record {
            if binding.is_none() {
                continue;
            }
            event.kind = "review_update".into();
        }
        let status = if let Some((_, state)) = &binding {
            *state
        } else if result {
            outcome
        } else if hook_agent {
            match kind.as_str() {
                "workflow_hook_agent_started" => "running",
                "workflow_hook_agent_fault" => "failed",
                _ if d["result"]["passed"] == false => "failed",
                _ => "done",
            }
        } else if kind == "workflow_ended" {
            if d["phase"] == "done" {
                "done"
            } else {
                "failed"
            }
        } else if hook {
            match receipt["state"].as_str() {
                _ if receipt["passed"] == false => "failed",
                Some("checked") => "done",
                Some("fault") => "failed",
                Some("skipped") => "skipped",
                Some("registered") => {
                    let response = &receipt["response"];
                    let key = field(&d, "key").unwrap_or_default().to_owned();
                    match deliveries.get(&(event.revision, key)) {
                        Some((id, state))
                            if receipt["handler"] == "tool:notify_local"
                                && id == &response["id"] =>
                        {
                            if state == "delivered" {
                                let notification = exact(id);
                                if !notification.is_empty() {
                                    event.detail.push_str(&format!(
                                        "\n已写入本地通知记录 · notification-{notification}.txt"
                                    ));
                                }
                                "done"
                            } else {
                                state.as_str()
                            }
                        }
                        Some((id, state))
                            if receipt["handler"] == "tool:thread_send"
                                && id == &response["message_id"]
                                && state == "observed" =>
                        {
                            "done"
                        }
                        _ => "queued",
                    }
                }
                _ => "waiting",
            }
        } else if kind == "orch_node_state" || kind == "orch_node_created" {
            match d["to"].as_str().or(d["state"].as_str()) {
                Some("working") => "running",
                Some("completed" | "result_available") => "done",
                Some("cancelled" | "failed") => "failed",
                Some("waiting_for_children" | "waiting_for_parent") => "waiting",
                _ => "queued",
            }
        } else {
            ""
        };
        let mut delegates = vec![];
        if kind == "subtasks_created" {
            delegates.extend(
                d["children"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        } else if matches!(kind.as_str(), "agent_reply" | "brainstorm_dispatch") {
            for action in d["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["name"] == "delegate_task")
                .chain(d["targets"].as_array().into_iter().flatten())
            {
                for field in ["task_id", "thread_id"] {
                    if let Some(id) = action["delegation"][field]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        && !delegates.iter().any(|s| s == id)
                    {
                        delegates.push(id.into())
                    }
                }
            }
        }
        out.push(TraceLink {
            retry: matches!(
                d["event_kind"].as_str(),
                Some("review.retry" | "research.validation_retry" | "task.retry")
            ),
            execution: executions.remove(&event.id).map(std::sync::Arc::new),
            parent_call: exact(&d["parent_tool_call_id"]),
            parent_session: exact(
                d.get("source_session")
                    .filter(|v| v.is_string())
                    .unwrap_or(&d["parent_session"]),
            ),
            review_stage: if binding.is_some() {
                format!("agent:{reviewer}")
            } else {
                String::new()
            },
            hook: binding.map(|(key, _)| key).unwrap_or_else(|| {
                // The join key must never be redacted or truncated for presentation.
                field(
                    &d,
                    if hook || hook_agent || result {
                        "key"
                    } else {
                        "hook_key"
                    },
                )
                .unwrap_or_default()
                .to_owned()
            }),
            asynchronous: result
                || (hook
                    && (receipt["state"] == "registered"
                        || declared.is_some_and(|(list, i)| list[i]["async"] == true))),
            status: status.into(),
            node: exact(if kind == "subtask_accepted" {
                &d["child_id"]
            } else if kind.starts_with("orch_node_") {
                &d["node_id"]
            } else {
                &d["orch_node_id"]
            }),
            parent_node: exact(&d["parent_id"]),
            generation: d["assignment_generation"]
                .as_i64()
                .or(d["generation"].as_i64()),
            delegates,
            record: Some(event),
            ..link
        });
    }
    Ok(())
}
