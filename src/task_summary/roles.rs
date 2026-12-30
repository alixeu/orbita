use super::{field, labels, one_line};
use crate::nonempty_text;
use crate::progress::assignment_counts;
use crate::store::Task;
use serde_json::{Value, json};

#[derive(Debug)]
struct RoleRow {
    progress: Option<(usize, usize)>,
    state: &'static str,
    wait: String,
    pending: bool,
    parent: Option<String>,
    id: String,
    label: String,
    summary: String,
}

impl RoleRow {
    fn new(id: impl Into<String>, label: &str, summary: &str) -> Self {
        Self {
            progress: None,
            state: "",
            wait: String::new(),
            pending: false,
            parent: None,
            id: id.into(),
            label: label.to_owned(),
            summary: one_line(summary),
        }
    }
}

fn role_rows(data: &Value) -> Vec<RoleRow> {
    let definition = labels::definition(data);
    let task = labels::task(definition, data);
    if let Some(tree) = data["work_tree"].as_array().filter(|a| !a.is_empty()) {
        let row_id_of = |node: &Value| -> String {
            let lkey = field(node, "node_key");
            if !lkey.is_empty() {
                crate::settings::agents::public_role_id(lkey)
            } else {
                field(node, "node_id").to_owned()
            }
        };
        // Convert depth order to parent-first subtrees for task summaries.
        let mut node_to_row_id = std::collections::HashMap::with_capacity(tree.len());
        let mut children: std::collections::HashMap<_, Vec<_>> = Default::default();
        let mut stack = Vec::new();
        for entry in tree {
            let node = &entry["node"];
            let nid = field(node, "node_id");
            if nid.is_empty() {
                continue;
            }
            match node["parent_id"].as_str() {
                Some(pid) if node_to_row_id.contains_key(pid) => {
                    children.entry(pid).or_default().push(entry);
                }
                _ => stack.push(entry),
            }
            node_to_row_id.insert(nid, row_id_of(node));
        }

        let mut rows = Vec::with_capacity(tree.len());
        stack.reverse();
        while let Some(entry) = stack.pop() {
            let node = &entry["node"];
            let node_id = field(node, "node_id");
            if let Some(kids) = children.remove(node_id) {
                stack.extend(kids.into_iter().rev());
            }
            let parent = node["parent_id"]
                .as_str()
                .and_then(|pid| node_to_row_id.get(pid).cloned());
            let id = row_id_of(node);
            let depth = node["depth"].as_u64().unwrap_or(0);
            let state_str = field(node, "work_state");
            let state = crate::orchestration::model::WorkState::parse(state_str)
                .map(|state| state.display_label(depth == 0 && data["work_tree_blocked"] == true))
                .unwrap_or("待启动");
            let active_kids = entry["active_children"].as_u64().unwrap_or(0) as usize;
            let done_kids = entry["completed_children"].as_u64().unwrap_or(0) as usize;
            let pending_q = entry["pending_questions"].as_u64().unwrap_or(0);
            let pending_d = entry["pending_disputes"].as_u64().unwrap_or(0);
            let title = field(node, "title");
            let label = if depth == 0 {
                task.clone()
            } else {
                let role = labels::role(definition, &entry["workflow_role"]);
                format!("D{depth} · {}", labels::delegate(role, title))
            };
            let mut wait_parts = Vec::new();
            if pending_q > 0 {
                wait_parts.push(format!("请示{pending_q}"));
            }
            if pending_d > 0 {
                wait_parts.push(format!("分歧{pending_d}"));
            }
            let wait = if wait_parts.is_empty() {
                String::new()
            } else {
                format!(" [{}]", wait_parts.join("/"))
            };
            let summary = node["result"]["summary"]
                .as_str()
                .unwrap_or_else(|| field(node, "brief"));
            rows.push(RoleRow {
                progress: (active_kids > 0).then_some((done_kids, active_kids)),
                state,
                wait,
                pending: !matches!(state_str, "completed" | "cancelled" | "failed"),
                parent,
                id,
                label,
                summary: one_line(summary),
            });
        }
        add_live_roles(data, definition, &task, &mut rows);
        return rows;
    }
    let mut rows = Vec::new();
    if let Some(summary) = nonempty_text(&data["research_outline"]["summary"]) {
        rows.push(RoleRow::new(
            "research_lead",
            &format!("{task} · 规划"),
            summary,
        ));
    }
    let (done, total) = assignment_counts(data, "research_frame", "research_ideas");
    if total > 0
        && let Some(lead) = rows.iter_mut().find(|row| row.id == "research_lead")
    {
        lead.progress = Some((done, total));
    }
    for (index, entry) in crate::array_items(&data["research_frame"]["analysts"]).enumerate() {
        let result = &data["research_ideas"][index]["result"];
        let mut row = RoleRow::new(
            format!("researcher-{index}"),
            &labels::delegate(
                labels::assignment_role(definition, entry),
                field(entry, "title"),
            ),
            nonempty_text(&result["summary"]).unwrap_or("已分配，待回报"),
        );
        row.pending = !result.is_object();
        if !row.pending {
            row.state = "已回报";
        }
        rows.push(row);
    }
    let prompt = &data["brainstorm_prompt"];
    let synth_active = data["brainstorm_documents"].is_object()
        || (prompt.is_object()
            && prompt["resume_step"] != "frame"
            && matches!(prompt["kind"].as_str(), Some("direction" | "final")));
    if synth_active
        && (nonempty_text(&data["research_summary"]).is_some()
            || nonempty_text(&prompt["question"]).is_some()
            || prompt["options"]
                .as_object()
                .is_some_and(|items| !items.is_empty()))
    {
        rows.push(RoleRow::new(
            "research_lead",
            &format!("{task} · 汇总"),
            field(data, "research_summary"),
        ));
    }
    let review = &data["brainstorm_review"];
    if review.is_object() || data["work_state"]["step"] == "verify" {
        let state = if data["work_state"]["step"] == "verify" {
            "核验中"
        } else if review["status"] == "revise" {
            "需修订"
        } else {
            "已通过"
        };
        let verifier = crate::array_items(&data["display_events"])
            .rev()
            .find(|event| event["kind"] == "pi_session" && event["phase"] == "brainstorm_verify")
            .and_then(|event| labels::role(definition, &event["workflow_role"]))
            .unwrap_or("复核");
        rows.push(RoleRow::new(
            "verifier",
            &labels::delegate(Some(verifier), state),
            review["summary"].as_str().unwrap_or("核对待交付正文"),
        ));
    }
    if data["work_state"].is_object() && rows.iter().any(|row| row.id == "research_lead") {
        for row in &mut rows {
            if row.parent.is_none() && row.id.starts_with("researcher-") {
                row.parent = Some("research_lead".into());
            }
        }
    }
    add_live_roles(data, definition, &task, &mut rows);
    rows
}

fn add_live_roles(data: &Value, definition: &Value, task: &str, rows: &mut Vec<RoleRow>) {
    let Some(events) = data["display_events"].as_array() else {
        return;
    };
    let mut running = std::collections::HashSet::new();
    let mut web_wait = std::collections::HashSet::new();
    let mut waiting = std::collections::HashSet::new();
    let scheduling = data["research_run"].is_object()
        && !matches!(
            data["research_run"]["status"].as_str(),
            Some("interrupted" | "superseded")
        );
    let mut questions = std::collections::HashMap::new();
    let mut reported = std::collections::HashSet::new();
    let mut sessions = std::collections::HashMap::new();
    let mut finished = std::collections::HashMap::new();
    let mut latest = std::collections::HashMap::new();
    for event in events {
        let request = field(event, "request");
        match field(event, "kind") {
            "web_research_requested" => {
                questions.insert(request, field(event, "question"));
            }
            "web_research_result" => {
                reported.insert(request);
            }
            "pi_session" => {
                if event["phase"] != "web_research" {
                    latest.insert(field(event, "role"), &event["id"]);
                }
                sessions.insert(
                    field(event, "session"),
                    crate::settings::agents::public_role_id(field(event, "role")),
                );
            }
            "agent_reply" | "brainstorm_dispatch" => {
                finished.insert(field(event, "session"), event["id"].as_i64());
            }
            _ => {}
        }
    }
    for event in events.iter().filter(|e| e["kind"] == "pi_session") {
        let id = crate::settings::agents::public_role_id(field(event, "role"));
        let session = field(event, "session");
        let active = event["running"] == 1
            && finished.get(session).copied().flatten().unwrap_or(0)
                < event["id"].as_i64().unwrap_or_default();
        if event["phase"] == "web_research" {
            let request = field(event, "request");
            let parent = sessions.get(field(event, "parent")).unwrap_or(&id);
            let returned = reported.contains(request);
            let live = active && !returned;
            let state = if returned {
                "已回报"
            } else if live {
                web_wait.insert(parent.clone());
                "运行中..."
            } else {
                "异常中断"
            };
            let question = crate::pi::sessions::display_text(
                questions.get(request).copied().unwrap_or_default(),
            );
            let question = question.as_str();
            let summary = if live {
                one_line(question)
            } else {
                format!("{state}　{}", one_line(question))
            };
            let pos = rows.iter().position(|r| r.id == *parent).map(|i| {
                i + rows[i + 1..]
                    .iter()
                    .take_while(|r| {
                        r.id.starts_with("web-session-") && r.parent.as_ref() == Some(parent)
                    })
                    .count()
            });
            let q_preview: String = one_line(question).chars().take(28).collect();
            let name = labels::text(
                labels::role(definition, &event["workflow_role"]).unwrap_or("联网会话"),
            );
            let mut label = format!("{name} #{}", event["id"]);
            if !q_preview.is_empty() {
                label.push_str(&format!(" · {q_preview}"));
            }
            let row = RoleRow {
                progress: None,
                state,
                wait: String::new(),
                pending: false,
                id: format!("web-session-{}", event["id"]),
                label,
                parent: pos.map(|_| parent.clone()),
                summary,
            };
            rows.insert(pos.map_or(rows.len(), |i| i + 1), row);
            continue;
        }
        if latest.get(field(event, "role")).copied() != Some(&event["id"]) {
            continue;
        }
        let state = if active {
            running.insert(id.clone());
            "运行中..."
        } else if finished.get(session).copied().flatten() > event["id"].as_i64() {
            "已回复"
        } else {
            "会话已结束"
        };
        if let Some(row) = rows.iter_mut().find(|row| row.id == id) {
            // A dispatch closes the current session, but its parent still owes
            // a report after the children return and synthesis runs.
            if event["phase"] == "research_analyze" && row.pending && row.progress.is_none() {
                if !active && finished.get(session).copied().flatten() > event["id"].as_i64() {
                    row.pending = false;
                    row.state = "已回报";
                    row.summary = "已回报，待汇总".into();
                } else if !active && !scheduling {
                    row.state = "会话已结束";
                    row.summary = "会话已结束".into();
                }
            }
            if id == "research_lead" && !data["research_outline"].is_object() {
                row.summary = state.into();
            }
        } else {
            let label = match field(event, "phase") {
                "brainstorm_overall" => format!("{task} · 规划"),
                "brainstorm_synthesize" => format!("{task} · 汇总"),
                "research_supervise" if id == "research_lead" => format!("{task} · 答疑与验收"),
                "brainstorm_verify" => labels::text(
                    labels::role(definition, &event["workflow_role"]).unwrap_or("复核"),
                ),
                _ => continue,
            };
            rows.push(RoleRow::new(&id, &label, state));
        }
    }

    let pending: Vec<_> = rows
        .iter()
        .filter(|r| r.pending || r.state == "运行中..." && r.id.starts_with("web-session-"))
        .map(|r| (r.id.clone(), r.parent.clone(), r.label.clone()))
        .collect();
    // The tree is parent-first. Propagate unfinished work to each ancestor.
    for row in rows.iter_mut().rev() {
        let outstanding = scheduling && row.progress.is_some_and(|(done, total)| done < total);
        let state = if web_wait.contains(&row.id)
            || ((outstanding || waiting.contains(&row.id)) && !running.contains(&row.id))
        {
            if web_wait.contains(&row.id) {
                "等联网回报"
            } else {
                "等委派回报"
            }
        } else if running.contains(&row.id) {
            "运行中..."
        } else if scheduling && row.pending {
            "待启动"
        } else {
            continue;
        };
        if let Some(parent) = &row.parent {
            waiting.insert(parent.clone());
        }
        row.state = state;
        if state != "运行中..." {
            let children = pending
                .iter()
                .filter(|(_, parent, _)| parent.as_ref() == Some(&row.id));
            let names = children
                .filter(|(id, _, _)| !web_wait.contains(&row.id) || id.starts_with("web-session-"))
                .map(|(_, _, name)| name.as_str())
                .collect::<Vec<_>>();
            let reason = if !names.is_empty() {
                format!("等回报 · {}", names.join("、"))
            } else if let Some(retry) = data["research_run"]["retry"].as_str() {
                row.state = "等待重试";
                format!("本轮暂停 · {retry}")
            } else {
                "待启动".into()
            };
            if row.state != reason {
                row.wait = format!("  ·  {}", one_line(&reason));
            }
        }
        if matches!(
            row.summary.as_str(),
            "已分配，待回报" | "待定题" | "已分工" | "运行中..." | "已回复" | "会话已结束"
        ) {
            row.summary.clear();
        }
    }
}

/// The planning recording ends at dispatch. Show committed replies from the
/// ledger separately; never append invented user messages to the Pi transcript.
pub(crate) fn dispatch_feedback(task: &Task, session: &Value) -> Option<String> {
    use crate::settings::agents::public_role_id;
    if session["phase"] != "brainstorm_overall" || session["version"] != task.data["work_version"] {
        return None;
    }
    let events = task.data["display_events"].as_array()?;
    let sid = session["session_id"].as_str()?;
    let sender = session["role_id"].as_str()?;
    let (at, dispatch) = events.iter().enumerate().find(|(_, e)| {
        e["kind"] == "brainstorm_dispatch"
            && e["session"] == sid
            && e["role"].as_str().map(public_role_id).as_deref() == Some(sender)
    })?;
    let targets = dispatch["targets"].as_array().filter(|v| !v.is_empty())?;
    let rows = role_rows(&task.data);
    let lead = if sender == "research_lead" {
        labels::task(labels::definition(&task.data), &task.data)
    } else {
        rows.iter()
            .find(|r| r.id == sender)
            .map(|r| r.label.clone())
            .unwrap_or_else(|| "会话".into())
    };
    let mut done = 0;
    let mut lines = Vec::new();
    for target in targets {
        let key = target["recipient"].as_str()?;
        let id = public_role_id(key);
        let row = rows.iter().find(|r| r.id == id);
        let name = row.map_or_else(
            || labels::delegate(None, field(target, "title")),
            |row| row.label.clone(),
        );
        let report = events[at + 1..].iter().rev().find(|e| {
            e["completed"].is_string()
                && e["role"] == key
                && e["recipient"].as_str().map(public_role_id).as_deref() == Some(sender)
        });
        let body = if let Some(e) = report {
            done += 1;
            format!("已回报 #{} · {}", e["id"], one_line(field(e, "completed")))
        } else if let Some(row) = row {
            format!("尚未回报 · {}{}", row.state, row.wait)
        } else {
            "尚无对应回报".into()
        };
        lines.push(format!("{name} → {lead}：{body}"));
    }
    Some(crate::pi::sessions::display_text(&format!(
        "分派后续 · 已回报 {done}/{}\n{}",
        targets.len(),
        lines.join("\n")
    )))
}

pub(crate) fn brainstorming_roles(data: &Value) -> Vec<Value> {
    role_rows(data)
        .into_iter()
        .map(|row| {
            json!({
                "parent":row.parent,
                "id": row.id,
                "role": row.label,
                "progress": Value::Null,
                "wait": row.wait,
                "state": row.state,
                "summary": row.summary,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_root_overrides_live_state_only_until_retry() {
        let mut data = json!({"work_tree_blocked":true,"work_tree":[
            {"node":{"node_id":"root","depth":0,"work_state":"working","node_key":"research_lead"}},
            {"node":{"node_id":"child","depth":1,"parent_id":"root","work_state":"completed"}}
        ]});
        let rows = role_rows(&data);
        assert_eq!(rows[0].state, "已阻塞");
        assert_eq!(rows[1].state, "已完成");
        data["work_tree_blocked"] = json!(false);
        assert_eq!(role_rows(&data)[0].state, "运行中");
    }

    #[test]
    fn web_worker_state_tracks_delivery_independently_of_citations() {
        let mut data = json!({"display_events":[
            {"kind":"pi_session","id":10,"role":"web_researcher","phase":"web_research",
             "request":"w","session":"s","running":0}
        ]});
        let state = |data: &Value| role_rows(data)[0].state;
        assert_eq!(state(&data), "异常中断");
        data["display_events"][0]["running"] = json!(1);
        assert_eq!(state(&data), "运行中...");
        data["display_events"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"web_research_result","request":"w"}));
        for status in ["researched", "partial", "unavailable"] {
            data["display_events"][1]["status"] = json!(status);
            assert_eq!(state(&data), "已回报");
        }
    }

    #[test]
    fn nested_research_keeps_siblings_and_live_sessions_under_their_parent() {
        use crate::store::TaskMode;
        use crate::task_summary::{RowId, Tree};

        let node = |id: &str, parent: Option<&str>, depth: usize, key: &str, children: usize| {
            let state = if children > 0 {
                "waiting_for_children"
            } else {
                "pending"
            };
            json!({"node":{"node_id":id,"parent_id":parent,"depth":depth,
                "node_key":key,"title":id,"work_state":state,"policy":{"perspective":if id=="Y" {Some("critic")} else {None}}},"active_children":children})
        };
        // The store orders each depth by creation time, even across branches.
        let data = json!({
            "research_run":{"status":"running"},
            "work_tree":[
                node("root", None, 0, "research_lead", 2),
                node("A", Some("root"), 1, "analyst-0", 2),
                node("B", Some("root"), 1, "analyst-1", 1),
                node("B1", Some("B"), 2, "analyst-1.0", 0),
                node("A1", Some("A"), 2, "analyst-0.0", 2),
                node("A2", Some("A"), 2, "analyst-0.1", 0),
                node("X", Some("A1"), 3, "analyst-0.0.0", 0),
                node("Y", Some("A1"), 3, "analyst-0.0.1", 0)
            ],
            "display_events":[
                {"id":1,"kind":"pi_session","role":"analyst-0.0","phase":"research_analyze","session":"manager","running":1},
                {"id":2,"kind":"brainstorm_dispatch","session":"manager"},
                {"id":3,"kind":"pi_session","role":"analyst-0.0.0","phase":"research_analyze","session":"sx","running":1},
                {"id":4,"kind":"pi_session","role":"analyst-0.0.1","phase":"research_analyze","session":"sy","running":1},
                {"id":5,"kind":"web_research_requested","request":"w","question":"API limits"},
                {"id":6,"kind":"pi_session","role":"web_researcher","phase":"web_research","session":"web","parent":"sx","request":"w","running":1}
            ]
        });
        let tasks = [
            json!({"id":"task","mode":"brainstorming","brainstorm_roles":brainstorming_roles(&data)}),
        ];
        let tree = Tree::expanded(&tasks, TaskMode::Brainstorming);
        let roles = tree.rows[1..]
            .iter()
            .map(|row| {
                let RowId::Role { role_id, .. } = &row.id else {
                    panic!("expected a role")
                };
                (row.depth, role_id.as_str(), row.title())
            })
            .collect::<Vec<_>>();
        assert_eq!(
            roles,
            [
                (1, "research_lead", "任务"),
                (2, "researcher-0", "D1 · 会话 · A"),
                (3, "researcher-0.0", "D2 · 会话 · A1"),
                (4, "researcher-0.0.0", "D3 · 会话 · X"),
                (5, "web-session-6", "联网会话 #6 · API limits"),
                (4, "researcher-0.0.1", "D3 · 会话 · Y"),
                (3, "researcher-0.1", "D2 · 会话 · A2"),
                (2, "researcher-1", "D1 · 会话 · B"),
                (3, "researcher-1.0", "D2 · 会话 · B1"),
            ]
        );
        let entries = &tasks[0]["brainstorm_roles"];
        assert!(
            entries[1]["wait"]
                .as_str()
                .unwrap()
                .contains("D2 · 会话 · A1")
        );
        assert_eq!(entries[2]["state"], "等委派回报");
        assert_eq!(entries[3]["state"], "等联网回报");
        assert_eq!(entries[5]["state"], "运行中...");
    }
}
