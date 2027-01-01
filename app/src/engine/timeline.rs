//! Present the runtime's public journal. Session files and private tool arguments
//! are outside the timeline.
use std::{collections::HashMap, path::Path};

use anyhow::{Context, Result, ensure};
use orbita::{
    Runtime,
    pi::sessions::display_text,
    settings::valid_sha,
    store::{Db, Task},
    workflow::roles,
};
use serde_json::Value;

use super::{Event, Summary};

mod decisions;

pub const PAGE_SIZE: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryCursor {
    created_at: i64,
    rowid: i64,
}

pub struct HistoryPage {
    pub tasks: Vec<Summary>,
    pub older: Option<HistoryCursor>,
}

pub fn history_page(repo: &Path, before: Option<HistoryCursor>) -> Result<HistoryPage> {
    task_page(repo, before, false)
}

pub fn attention_page(repo: &Path, before: Option<HistoryCursor>) -> Result<HistoryPage> {
    task_page(repo, before, true)
}

fn task_page(
    repo: &Path,
    before: Option<HistoryCursor>,
    attention_only: bool,
) -> Result<HistoryPage> {
    let rt = Runtime::open(repo)?;
    rt.store.read(|db| {
        // Same-second tasks retain insertion order. Carry both keys so new tasks
        // and removal of the anchor cannot shift a later page.
        // A damaged stop receipt needs attention even after all workers
        // have deregistered. Leave receipt validation to the runtime.
        let mut query = db.prepare(
            "SELECT id, coalesce(CASE WHEN json_valid(spec) THEN cast(json_extract(spec, '$.title') AS TEXT) END, id), phase, created_at, rowid,
                    parent_id IS NOT NULL,
                    CASE WHEN json_valid(data) THEN CAST(json_extract(data, '$.agent_workflow_digest') AS TEXT) END,
                    CASE WHEN json_valid(spec) THEN
                        CASE WHEN json_extract(spec, '$.title') GLOB '# Quoted reply · *'
                             THEN CAST(json_extract(spec, '$.objective') AS TEXT) END
                    END
             FROM tasks WHERE source <> 'chat'
               AND (NOT ?4 OR (phase <> 'done' AND (
                   phase <> 'cancelled' OR EXISTS (
                       SELECT 1 FROM events e WHERE e.task_id = tasks.id
                         AND e.revision = tasks.revision AND e.kind = 'workflow_stopped'
                   )
               )))
               AND (?1 IS NULL OR (created_at, rowid) < (?1, ?2))
             ORDER BY created_at DESC, rowid DESC LIMIT ?3",
        )?;
        let mut tasks = Vec::new();
        let mut older = None;
        // Sort once per page. The filtered view streams candidates until the
        // next match, which may be much farther away than PAGE_SIZE rows.
        let limit = if attention_only { -1 } else { PAGE_SIZE as i64 + 1 };
        let mut rows = query.query((
            before.map(|c| c.created_at),
            before.map(|c| c.rowid),
            limit,
            attention_only,
        ))?;
        while let Some(row) = rows.next()? {
            if !attention_only && tasks.len() == PAGE_SIZE {
                return Ok(HistoryPage { tasks, older });
            }
            let id: String = row.get(0)?;
            let status = rt.workflow_status_in(db, &id)?;
            let needs_attention = status["needs_attention"].as_bool().context("Invalid workflow attention flag")?;
            if attention_only && !needs_attention {
                continue;
            }
            // Only a further match proves there is another page. Resume
            // after the last displayed task, never after the lookahead.
            if tasks.len() == PAGE_SIZE {
                return Ok(HistoryPage { tasks, older });
            }
            let created_at = row.get(3)?;
            older = Some(HistoryCursor { created_at, rowid: row.get(4)? });
            let phase: String = row.get(2)?;
            let context = super::ContextInfo::from_status(&status)?;
            let available_at = status["available_at"].as_i64();
            tasks.push(Summary {
                workflow_key: context.workflow_key.clone(),
                is_subtask: row.get(5)?,
                digest: if context.read_only { None } else { row.get(6)? },
                status_label: super::details::status_label(
                    &phase, &context, status["publication_waiting"] == true, &status["pending"],
                    available_at,
                ),
                needs_attention,
                available_at,
                read_only: context.read_only,
                id,
                title: excerpt(super::task_title(
                    row.get_ref(1)?.as_str()?,
                    row.get_ref(7)?.as_str_or_null()?.unwrap_or_default(),
                )),
                phase,
                created_at,
            });
        }
        Ok(HistoryPage { tasks, older: None })
    })
}

pub struct EventPage {
    pub events: Vec<Event>,
    pub older: Option<i64>,
}

pub fn older_events(repo: &Path, id: &str, before: i64) -> Result<EventPage> {
    Runtime::open(repo)?.store.read(|db| {
        let task = db.get(id)?;
        ensure!(task.source != "chat", "Select a workflow task.");
        let mut query = db.prepare(
            "SELECT json_object('id',id,'kind',kind,'revision',revision,'run_id',run_id,
                'created_at',created_at,'data',json(data))
             FROM events WHERE task_id=?1 AND id<?2 ORDER BY id DESC LIMIT ?3",
        )?;
        let rows = query
            .query_map((&task.id, before, PAGE_SIZE + 1), |row| {
                row.get::<_, Value>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        event_page(db, &task, rows)
    })
}

pub(super) fn event_page(db: &Db<'_>, task: &Task, mut rows: Vec<Value>) -> Result<EventPage> {
    // Hidden trace rows count toward the cursor even on an entirely hidden page.
    let older = if rows.len() > PAGE_SIZE {
        rows.truncate(PAGE_SIZE);
        rows.last().and_then(|row| row["id"].as_i64())
    } else {
        None
    };
    Ok(EventPage {
        events: events(db, task, &rows)?,
        older,
    })
}

pub fn excerpt(text: &str) -> String {
    let mut text = display_text(text);
    if let Some((end, _)) = text.char_indices().nth(1200) {
        text.truncate(end);
        text.push('…');
    }
    text
}

fn first<'a>(values: &[&'a Value]) -> Option<&'a str> {
    values
        .iter()
        .filter_map(|v| v.as_str())
        .find(|s| !s.trim().is_empty())
}

/// Host-stamped Pi trace metadata takes precedence over an embedded payload ID.
pub(super) fn session_id<'a>(kind: &str, data: &'a Value) -> Option<&'a str> {
    if kind == "pi_trace" {
        first(&[&data["loop_session_id"], &data["session_id"]])
    } else {
        first(&[&data["session_id"], &data["loop_session_id"]])
    }
}

pub(super) fn events(db: &Db<'_>, task: &Task, rows: &[Value]) -> Result<Vec<Event>> {
    let pool = task
        .workflow_definition()
        .ok()
        .map(|def| &def["roles"])
        .unwrap_or(&Value::Null);
    let mut sessions = HashMap::new();
    // A page can start in the middle of an existing session. Only consult
    // earlier bindings from the same task revision, once per session.
    let mut prior_session = db.prepare(
        "SELECT data->>'workflow_role' FROM events
         WHERE task_id=?1 AND revision=?2 AND kind='pi_session'
           AND id<?3 AND data->>'session_id'=?4 AND json_type(data,'$.workflow_role')='text'
         ORDER BY id DESC LIMIT 1",
    )?;
    let mut events = Vec::new();
    // Db::events is newest first. Reverse by journal ID, preserving order
    // within a second, including concurrent agents on the same scheduler run.
    for row in rows.iter().rev() {
        let data = &row["data"];
        let Some(kind) = row["kind"].as_str() else {
            continue;
        };
        let Some(mut title) = event_title(kind, data) else {
            continue;
        };
        if kind == "pi_trace"
            && let Some((name, parent)) = audited_tool(data)
        {
            title = format!(
                "{}{} · {title}",
                if parent.is_some() {
                    "↳ Codemode / "
                } else {
                    ""
                },
                name
            );
        }
        let session = session_id(kind, data);
        let explicit = data["workflow_role"]
            .as_str()
            .filter(|id| !id.is_empty() && (pool.is_null() || pool[*id].is_object()));
        let revision = row["revision"].as_i64();
        if let Some(id) = session {
            let key = (revision, id);
            if let Some(role) = explicit {
                sessions.insert(key, Some(role.to_owned()));
            } else if let std::collections::hash_map::Entry::Vacant(entry) = sessions.entry(key) {
                let role = prior_session
                    .query_map((&task.id, revision, row["id"].as_i64(), id), |row| {
                        row.get::<_, String>(0)
                    })?
                    .next()
                    .transpose()?;
                entry.insert(
                    role.filter(|id| !id.is_empty() && (pool.is_null() || pool[id].is_object())),
                );
            }
        }
        let role = explicit
            .or_else(|| sessions.get(&(revision, session?))?.as_deref())
            .or_else(|| {
                ["role_id", "role", "loop_session_role", "loop_role"]
                    .iter()
                    .filter_map(|key| data[key].as_str())
                    .find(|id| pool[*id].is_object())
            })
            .map(str::to_owned)
            .or_else(|| {
                let phase = match kind {
                    "brainstorm_review" => "brainstorm_verify",
                    "candidate_approved" | "review_rejected" => "review",
                    "plan_frozen" | "subtasks_created" => "plan",
                    "work_step" if data["step"] == "overall" => "brainstorm_overall",
                    "work_step" if data["step"] == "synthesize" => "brainstorm_synthesize",
                    _ => first(&[&data["phase"], &data["loop_phase"]])?,
                };
                roles::resolve(task, phase, data).ok().flatten()
            })
            .unwrap_or_default();
        let Some(at) = row["created_at"].as_i64() else {
            continue;
        };
        let tool = first(&[
            &data["receipt"]["handler"],
            &data["handler"],
            &data["toolName"],
            &data["tool"],
        ])
        .unwrap_or_default();
        let call = first(&[
            &data["toolCallId"],
            &data["tool_call_id"],
            &data["request_id"],
            &data["key"],
        ])
        .unwrap_or_default();
        let head = first(&[
            &data["validation"]["head"],
            &data["head"],
            &data["candidate"],
            &data["checkpoint"],
        ])
        .filter(|sha| valid_sha(sha))
        .map(str::to_owned);
        let revision = revision.unwrap_or_default();
        let version = if task.mode.is_development() && head.is_some() {
            Some(revision)
        } else {
            data["version"].as_i64()
        };
        events.push(Event {
            id: row["id"].as_i64().unwrap_or_default(),
            revision,
            version,
            at,
            head,
            end: None,
            session: display_text(session.unwrap_or_default()),
            call: display_text(call),
            kind: if kind == "pi_trace" {
                data["type"].as_str().unwrap_or(kind)
            } else {
                kind
            }
            .into(),
            tool: display_text(tool),
            run_id: display_text(row["run_id"].as_str().unwrap_or_default()),
            evidence: receipt(db, task, row, kind, tool, session)?,
            role,
            title: excerpt(&title),
            detail: match kind {
                "decision_requested" | "decision_partial" | "decision_answered"
                | "decision_parked" | "decision_resumed" => decisions::detail(db, task, row)?,
                _ => event_detail(kind, data),
            },
        });
    }
    pair_intervals(&mut events);
    Ok(events)
}

/// Preserve every event in journal order. A start may stand alone when its
/// completion has not arrived or the adjacent page is not loaded yet.
pub fn pair_intervals(events: &mut [Event]) {
    let mut starts = HashMap::new();
    for i in 0..events.len() {
        let e = &events[i];
        if e.call.is_empty() {
            continue;
        }
        let (family, start) = match e.kind.as_str() {
            "tool_execution_start" if !e.session.is_empty() => ("tool", true),
            "tool_execution_end" if !e.session.is_empty() => ("tool", false),
            "decision_requested" => ("decision", true),
            "decision_answered" => ("decision", false),
            "web_research_requested" => ("web", true),
            "web_research_result" => ("web", false),
            _ => continue,
        };
        let scope = if family == "tool" {
            (&e.session[..], &e.run_id[..], &e.tool[..])
        } else {
            ("", "", "")
        };
        let key = (
            family,
            e.revision,
            scope.0.to_owned(),
            scope.1.to_owned(),
            scope.2.to_owned(),
            e.call.clone(),
        );
        if start {
            starts.insert(key, i);
        } else if let Some(index) = starts.remove(&key)
            && e.at >= events[index].at
        {
            events[index].end = Some(e.at);
        }
    }
}

pub(crate) fn suggestion_current(
    revision: Option<i64>,
    generation: Option<i64>,
    task_revision: i64,
    task_generation: i64,
    terminal: bool,
) -> Option<bool> {
    let (revision, generation) = (revision?, generation?);
    Some(terminal && revision == task_revision && generation == task_generation)
}

pub fn suggestion_label(current: Option<bool>) -> &'static str {
    match current {
        Some(true) => "当前建议",
        Some(false) => "历史建议 · 已过期",
        None => "历史建议 · 缺少版本信息",
    }
}

fn receipt(
    db: &Db<'_>,
    task: &Task,
    row: &Value,
    kind: &str,
    tool: &str,
    session: Option<&str>,
) -> Result<String> {
    let data = &row["data"];
    let mut lines = Vec::new();
    if kind == "workflow_suggestion" {
        let revision = row["revision"].as_i64();
        let generation = data["generation"].as_i64();
        let current = suggestion_current(
            revision,
            generation,
            task.revision,
            task.generation,
            task.terminal(),
        );
        lines.push(suggestion_label(current).into());
        if let Some(generation) = generation {
            lines.push(format!("任务代次  {generation}"));
        }
    } else if kind == "workflow_hook_result" {
        if let Some(elapsed) = data["elapsed_ms"].as_u64() {
            lines.push(format!("执行耗时  {elapsed} ms"));
        }
    } else if kind == "workflow_hook" {
        let receipt = &data["receipt"];
        for (label, value) in [
            ("事件", &data["event"]),
            ("处理器", &receipt["handler"]),
            ("状态", &receipt["state"]),
            ("回执绑定", &receipt["binding"]),
            ("反馈", &receipt["feedback"]),
            ("故障", &receipt["error"]),
        ] {
            if let Some(s) = value.as_str() {
                lines.push(format!("{label}  {s}"))
            }
        }
        if receipt["state"] == "registered" {
            lines.push("已登记 · 外部执行结果另查回执".into());
        }
    }
    let passed = match kind {
        "workflow_hook_result" => data["check"]["passed"].as_bool(),
        "workflow_hook" => data["receipt"]["passed"].as_bool(),
        _ => None,
    };
    if let Some(passed) = passed {
        lines.push(
            if passed {
                "同步核验通过"
            } else {
                "同步核验退回"
            }
            .into(),
        );
    }
    if kind == "web_research_result" {
        sources(&mut lines, data);
    } else if kind == "workflow_hook" && tool == "collect_citations" {
        // A session may be reused. Require the same run/revision and a unique
        // preceding provider report. A visible URL in a reply proves nothing.
        let reports = if let (Some(session), Some(run_id)) = (session, row["run_id"].as_str()) {
            let mut query=db.prepare_cached("SELECT data FROM events WHERE task_id=?1 AND revision=?2 AND run_id=?3 AND id<?4 AND kind='web_research_result' AND data->>'session_id'=?5 ORDER BY id DESC LIMIT 2")?;
            query
                .query_map(
                    (
                        &task.id,
                        row["revision"].as_i64(),
                        run_id,
                        row["id"].as_i64(),
                        session,
                    ),
                    |r| r.get::<_, Value>(0),
                )?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            vec![]
        };
        if let [report] = reports.as_slice() {
            sources(&mut lines, report)
        } else {
            lines.push("无法唯一定位本次检索回执。".into())
        }
    }
    Ok(display_text(&lines.join("\n")))
}

fn sources(lines: &mut Vec<String>, data: &Value) {
    let report = &data["report"];
    for (label, value) in [
        ("公开问题", &data["question"]),
        ("检索请求", &data["request_id"]),
        ("检索状态", &report["status"]),
        ("缺失原因", &report["gap"]),
    ] {
        if let Some(value) = value.as_str() {
            lines.push(format!("{label}  {value}"))
        }
    }
    for search in report["searches"].as_array().into_iter().flatten() {
        if let Some(error) = search["error"].as_str() {
            lines.push(format!("检索错误  {error}"));
        }
    }
    let mut urls = report["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| s.starts_with("https://"))
        .peekable();
    lines.push(
        if urls.peek().is_some() {
            "本次返回的 HTTPS 来源"
        } else {
            "没有记录可查证的 HTTPS 来源"
        }
        .into(),
    );
    lines.extend(urls.map(str::to_owned));
    lines.push("来源核验和内容复核分别记录。".into());
}

pub(super) fn audited_tool(data: &Value) -> Option<(&str, Option<&str>)> {
    if !matches!(
        data["type"].as_str(),
        Some("tool_execution_start" | "tool_execution_end")
    ) {
        return None;
    }
    let name = first(&[&data["toolName"]])?;
    let parent = first(&[&data["parent_tool_call_id"]]);
    (name == "codemode" || parent.is_some()).then_some((name, parent))
}

fn event_title(kind: &str, data: &Value) -> Option<String> {
    if [kind, data["type"].as_str().unwrap_or_default()]
        .iter()
        .any(|label| {
            label.contains("thinking") || label.contains("reasoning") || label.contains("prompt")
        })
    {
        return None;
    }
    let title = match kind {
        "task_created" => "任务已入队",
        "workflow_handoff" => "会话交接",
        "run_started" => "本轮开始",
        "workflow_reply" => "主题回复",
        "workflow_hook" => "Hook 触发记录",
        "workflow_hook_result" => "Hook 执行结果",
        "workflow_hook_agent_started" => "Hook 角色已启动",
        "workflow_hook_agent_settled" => "Hook 角色执行结束",
        "workflow_hook_agent_fault" => "Hook 角色执行故障",
        "workflow_hook_feedback" => "Hook 反馈",
        "workflow_suggestion" => "工作流建议",
        "agent_reply" => "角色回复",
        "brainstorm_dispatch" => "已委派调研",
        "brainstorm_review_pending" => "草稿等待复核",
        "brainstorm_review" => "草稿复核记录",
        "review_decision" => "复核决定",
        "review_receipt" => "复核操作已记录",
        "review_validated" => "复核材料已校验",
        "workspace_bound" => "工作区已关联",
        "brainstorm_candidate_staged" => "已暂存文档候选",
        "brainstorm_candidate_validation" => "文档候选检查",
        "workflow_engine_handoff" => "已交给宿主复核",
        "workflow_ended" => "工作流已结束",
        "workflow_stopped" => "工作流已停止",
        "orch_node_created" => "已建立执行记录",
        "orch_node_state" => "执行状态已更新",
        "candidate_approved" => "候选已获批准",
        "review_rejected" => "复核退回",
        "action_failed" => "执行失败",
        "work_step" if data["delivered"] == true => "草稿已交付",
        "work_step" => "调研进展",
        "pi_session" => "角色会话已启动",
        "pi_trace" => match data["type"].as_str()? {
            "agent_start" => "角色开始执行",
            "tool_execution_start" => "工具开始执行",
            "tool_execution_end" if data["isError"] == true => "工具执行失败",
            "tool_execution_end" => "工具执行完成",
            "message_end" if data["message"]["stopReason"] == "error" => "角色执行出错",
            _ => return None,
        },
        "todo_list_updated" => "计划已更新",
        "decision_requested" => "请求答复",
        "decision_answered" => "已记录答复",
        "decision_partial" => "已记录部分答复",
        "decision_parked" => "等待答复",
        "decision_resumed" => "工作流已恢复",
        "orch_message_sent" => "消息已发送",
        "workflow_result_returned" => "成果已回传",
        _ => {
            let mut label = kind.replace('_', " ");
            if let Some(initial) = label.get_mut(..1) {
                initial.make_ascii_uppercase();
            }
            return Some(label);
        }
    };
    Some(title.to_owned())
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten().take(12)
}

/// Display only public feedback, never the complete hook input or model output.
pub fn workflow_evidence(kind: &str, data: &Value) -> String {
    let record = match kind {
        "workflow_suggestion" => return excerpt(data["text"].as_str().unwrap_or_default()),
        "workflow_hook_feedback" => return excerpt(data["feedback"].as_str().unwrap_or_default()),
        "workflow_hook_result" => data,
        "workflow_hook" => &data["receipt"],
        _ => return String::new(),
    };
    let summary = [&record["handler"], &record["state"]]
        .into_iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" · ");
    let feedback = first(&[
        &record["error"],
        &record["feedback"],
        &record["check"]["feedback"],
    ]);
    excerpt(
        &[Some(summary.as_str()), feedback]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub(super) fn review_result(data: &Value) -> String {
    let direction = match data["direction"].as_str() {
        Some("goal") => "目标复核",
        Some("evidence") => "证据复核",
        Some("delivery") => "交付物复核",
        _ => "文档复核",
    };
    let verdict = if data["status"] == "verified" {
        "通过"
    } else {
        "退修"
    };
    let mut lines = vec![format!("{direction} · {verdict}")];
    for check in items(&data["checks"]) {
        if let Some(path) = check["path"].as_str() {
            lines.push(format!("检查文档　{path}"));
        }
        if let Some(quote) = check["quote"].as_str() {
            lines.push(format!("核对原文　{quote}"));
        }
    }
    for goal in items(&data["coverage"]) {
        if let (Some(id), Some(evidence)) = (goal["goal_id"].as_str(), goal["evidence"].as_str()) {
            lines.push(format!("复核员引用证据 · {id}　{evidence}"));
        }
    }
    excerpt(&lines.join("\n"))
}

pub(super) fn event_detail(kind: &str, data: &Value) -> String {
    if kind == "agent_reply"
        && data["phase"] == "brainstorm_verify"
        && let Some(text) = data["text"].as_str()
        && let Ok(reply) = serde_json::from_str::<Value>(text)
        && let (Some(passed), Some(feedback)) =
            (reply["passed"].as_bool(), reply["feedback"].as_str())
    {
        let verdict = if passed {
            "建议通过"
        } else {
            "建议退修"
        };
        return excerpt(&format!("复核员{verdict}\n{feedback}"));
    }
    if kind == "workflow_reply" {
        return data["text"].as_str().unwrap_or_default().to_owned();
    }
    if kind == "pi_trace"
        && let Some((name, parent)) = audited_tool(data)
    {
        let status = match (data["type"].as_str(), data["isError"].as_bool()) {
            (Some("tool_execution_start"), _) => "开始",
            (_, Some(true)) => "失败",
            (_, Some(false)) => "完成",
            _ => "结束 · 结果未知",
        };
        let mut lines = vec![format!("{name} · {status}")];
        if let Some(parent) = parent {
            lines.push(format!("Codemode 调用  {parent}"));
        }
        if let Some(call) = data["toolCallId"].as_str() {
            lines.push(format!("工具调用  {call}"));
        }
        return excerpt(&lines.join("\n"));
    }
    if matches!(
        kind,
        "workflow_suggestion" | "workflow_hook_result" | "workflow_hook_feedback"
    ) {
        return workflow_evidence(kind, data);
    }
    let mut lines = Vec::new();
    let receipt = &data["receipt"];
    let context = [
        first(&[&data["toolName"], &data["tool"]]),
        first(&[&receipt["handler"], &data["handler"]]),
        first(&[&receipt["state"], &data["state"], &data["status"]]),
        first(&[&data["step"], &data["phase"], &data["loop_phase"]])
            .map(super::details::phase_name),
        first(&[&data["model"], &data["loop_model"]]),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if !context.is_empty() {
        lines.push(context.join(" · "));
    }
    // Read only fields intended for the operator. Historical trace messages
    // can also include complete prompts, credentials, or reasoning blocks.
    if matches!(kind, "pi_trace" | "pi_session" | "workflow_thread_tool") {
        return excerpt(&lines.join("\n"));
    }
    if let Some(text) = first(&[
        &data["spec"]["original_request"],
        &data["spec"]["objective"],
        if matches!(
            kind,
            "agent_reply" | "workflow_result_returned" | "brainstorm_dispatch"
        ) {
            &data["text"]
        } else {
            &Value::Null
        },
        &data["summary"],
        &data["message"],
        &data["error"],
        &receipt["error"],
        &data["report"]["gap"],
        &data["feedback"],
        &receipt["feedback"],
        &data["check"]["feedback"],
        &data["review"]["summary"],
        &data["failure"]["summary"],
        &data["plan"],
        &data["question"],
        &data["assignment_title"],
        &data["reason"],
        &data["branch"],
    ]) {
        lines.push(text.to_owned());
    }
    for todo in items(&data["todos"]) {
        if let (Some(status), Some(text)) = (todo["status"].as_str(), todo["text"].as_str()) {
            let state = match status {
                "completed" => "已完成",
                "in_progress" => "进行中",
                "pending" => "待办",
                other => other,
            };
            lines.push(format!("{state} · {text}"));
        }
    }
    evidence(data, &mut lines);
    excerpt(&lines.join("\n"))
}

fn evidence(data: &Value, lines: &mut Vec<String>) {
    let validation = &data["validation"];
    if let Some(head) = first(&[
        &validation["head"],
        &data["head"],
        &data["candidate"],
        &data["checkpoint"],
    ])
    .filter(|head| valid_sha(head))
    {
        lines.push(format!("Commit {head}"));
    }
    if let Some(checks) = validation["checks"].as_object() {
        for (name, check) in checks.iter().take(12) {
            if let Some(exit) = check["exit"].as_i64() {
                lines.push(format!("{name} · exit {exit}"));
            }
        }
    }
    if let Some(docs) = data["documents"].as_object() {
        lines.extend(docs.keys().take(12).cloned());
    }
    if let Some(evidence) = first(&[&data["evidence"], &data["review"]["evidence"]]) {
        lines.push(evidence.to_owned());
    }
    for reference in items(&data["evidence_refs"]).filter_map(Value::as_str) {
        lines.push(reference.to_owned());
    }
    if let Some(reference) = first(&[
        &data["verification_id"],
        &data["result_ref"],
        &data["receipt_id"],
    ]) {
        lines.push(reference.to_owned());
    }
}
