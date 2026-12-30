//! Read only the operator-visible timeline. Never open a Pi file or use a
//! rendered role, title or shortened session label as a lookup key.
use super::*;
use crate::engine::{Event, timeline, trace};
use anyhow::ensure;
use orbita::pi::sessions::display_text;
use orbita::workflow::semantics::{self, Source, Stage};
use std::collections::HashMap;

pub struct SessionHistory {
    pub session: String,
    pub anchor: i64,
    pub events: Vec<Event>,
    pub incoming: Vec<Incoming>,
    pub hooks: HashMap<i64, Event>,
    pub sent_projections: HashMap<i64, String>,
}

pub struct Incoming {
    pub delivery: i64,
    pub receipt: i64,
    pub sender: Option<String>,
    pub body: String,
    pub projection: Option<String>,
}

// Never search arbitrary message text for JSON. The frozen declaration gives
// the exact end of the author's message, including any marker-like lines in it.
// The mailbox trims the complete body only after the host appends its fields.
fn hook_message(definition: &Value, registration: &Value, body: &str) -> Option<String> {
    let (rules, index) = trace::declaration(definition, registration)?;
    let rule = &rules[index];
    let message = rule["message"].as_str()?.trim_start();
    let suffix = body.strip_prefix(message)?.strip_prefix('\n')?;
    let stage = match registration["event"].as_str()? {
        "before_tool" => Stage::Before,
        "after_tool" => Stage::After,
        _ => return None,
    };
    let tool = semantics::catalog().ok()?.get(rule["tool"].as_str()?)?;
    let mut lines = vec![
        message.to_owned(),
        format!("{} · 随附数据（未核验）", tool.label),
    ];
    let mut add = |source, name: &str, value: &Value| {
        let field = tool.field(stage, source, name)?;
        let value = field.reference(value)?;
        let text = match value {
            Value::Bool(true) => "是".into(),
            Value::Bool(false) => "否".into(),
            Value::String(s) if field.schema["enum"].is_array() => match s.as_str() {
                "succeeded" => "成功",
                "failed" => "失败",
                "cancelled" => "已取消",
                "staged" | "reserved" => "已预留",
                "started" => "已启动",
                "local" => "本机",
                "delivered" => "已送达",
                "timeout" => "超时",
                "before_workflow" => "工作流开始前",
                "after_workflow" => "工作流结束后",
                "before_agent" => "会话开始前",
                "after_agent" => "会话结束后",
                "before_tool" => "工具调用前",
                "after_tool" => "工具调用后",
                "async" => "异步",
                "wait" => "等待",
                "queued" => "已排队",
                "steer" => "当前轮处理",
                "recorded" => "已记录",
                "pending" => "待开始",
                "working" => "进行中",
                "completed" => "已完成",
                "waiting_for_children" => "等待子任务",
                "waiting_for_parent" => "等待父任务",
                "result_available" => "已有结果",
                "messages" => "消息",
                "todos" => "待办清单",
                "result" => "成果",
                _ => s,
            }
            .to_owned(),
            Value::String(s) => s.clone(),
            _ => value.to_string(),
        };
        lines.push(format!("{}  {text}", field.label));
        Some(())
    };
    let mut parts = suffix.split('\n').peekable();
    if let Some(raw) = parts.peek()?.strip_prefix("Tool fields (untrusted): ") {
        let selected = rule["fields"].as_array()?;
        let fields: Value = serde_json::from_str(raw).ok()?;
        for (name, value) in fields.as_object()? {
            if !selected.iter().any(|key| key.as_str() == Some(name)) {
                return None;
            }
            let (source, key) = name.split_once('.')?;
            add(
                serde_json::from_value(Value::String(source.to_owned())).ok()?,
                key,
                value,
            )?;
        }
        parts.next();
    }
    if rule["forward_result"] == true {
        let raw = parts.next()?.strip_prefix("Tool result (untrusted): ")?;
        let result: Value = serde_json::from_str(raw).ok()?;
        for (source, key) in [(Source::Outcome, "outcome"), (Source::Receipt, "receipt")] {
            for (name, value) in result[key].as_object()? {
                add(source, name, value)?;
            }
        }
    }
    (parts.next().is_none() && lines.len() > 2).then(|| display_text(&lines.join("\n")))
}

pub fn session_history(
    repo: &Path,
    task_id: &str,
    revision: i64,
    anchor: i64,
) -> Result<SessionHistory> {
    let rt = Runtime::open(repo)?;
    rt.store.read(|db| {
        let task = db.get(task_id)?;
        ensure!(task.id == task_id && task.source != "chat", "任务记录不可用。");
        let session: String = db.query_row(
            "SELECT coalesce(e.data->>'session_id',e.data->>'loop_session_id') FROM events e
             WHERE e.task_id=?1 AND e.revision=?2 AND e.id=?3 AND EXISTS (
               SELECT 1 FROM events s WHERE s.task_id=e.task_id AND s.revision=e.revision
               AND s.kind='pi_session' AND s.id<=e.id AND json_type(s.data,'$.session_id')='text'
               AND s.data->>'session_id'=coalesce(e.data->>'session_id',e.data->>'loop_session_id'))",
            (task_id, revision, anchor), |r| r.get(0),
        ).context("来源会话不存在或启动记录已失效。")?;
        ensure!(!session.trim().is_empty(), "缺少会话编号。");
        let bindings: i64 = db.query_row(
            "SELECT count(*) FROM (SELECT DISTINCT data->>'orch_node_id',data->>'assignment_generation',data->>'version'
             FROM events WHERE task_id=?1 AND revision=?2 AND kind='pi_session' AND data->>'session_id'=?3)",
            (task_id, revision, &session), |r| r.get(0),
        )?;
        ensure!(bindings == 1, "会话启动记录存在冲突，无法确定来源。");
        let mut query = db.prepare(
            "SELECT json_object('id',id,'kind',kind,'revision',revision,'run_id',run_id,
                'created_at',created_at,'data',json(data)) FROM events
             WHERE task_id=?1 AND revision=?2 AND coalesce(data->>'session_id',data->>'loop_session_id')=?3
             ORDER BY id DESC",
        )?;
        let rows = query.query_map((task_id, revision, &session), |r| r.get::<_, Value>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut events = timeline::events(db, &task, &rows)?;
        ensure!(events.iter().any(|e| e.id == anchor), "来源事件不可用。");
        // A queued message is not evidence that the recipient actually saw it.
        // Join both receipts, including generation and plan, before linking.
        let mut query = db.prepare(
            "SELECT d.id,s.id,s.data->>'session_id',m.body
             FROM events d JOIN json_each(d.data,'$.ids') i
             JOIN work_messages m ON m.id=i.value AND m.root_task_id=d.task_id AND m.task_revision=d.revision
             JOIN events s ON s.id=m.event_id AND s.task_id=d.task_id AND s.revision=d.revision
             WHERE d.task_id=?1 AND d.revision=?2 AND d.kind='orch_message_delivery'
             AND d.data->>'status'='observed' AND d.data->>'session_id'=?3 AND m.observed_session_id=?3
             AND s.kind='orch_message_sent' AND s.id<d.id AND s.data->>'version'=m.plan_version
             AND s.data->>'summary'=m.body AND m.delivery_state<>'superseded'
             AND s.data->>'sender_id'=m.sender_id AND s.data->>'sender_generation'=m.sender_generation
             AND s.data->>'recipient_id'=m.recipient_id AND s.data->>'recipient_generation'=m.recipient_generation
             ORDER BY d.id,m.id",
        )?;
        let mut incoming = query.query_map((task_id, revision, &session), |r| Ok(Incoming {
            delivery: r.get(0)?, receipt: r.get(1)?,
            sender: r.get::<_, Option<String>>(2)?.filter(|s| !s.trim().is_empty()).map(|s| display_text(&s)),
            body: display_text(&r.get::<_, String>(3)?), projection: None,
        }))?.collect::<Result<Vec<_>, _>>()?;
        // Hook completion may precede registration. Only a unique host key
        // within this revision identifies the original historical trigger.
        let mut hooks = HashMap::new();
        let mut trigger = db.prepare(
            "SELECT json_object('id',id,'kind',kind,'revision',revision,'run_id',run_id,
             'created_at',created_at,'data',json(data)) FROM events
             WHERE task_id=?1 AND revision=?2 AND kind='workflow_hook' AND data->>'key'=?3 LIMIT 2",
        )?;
        // A public registration belongs to the last start already journaled
        // at registration, or the first later start of a queued worker.
        let mut attempt = db.prepare(
            "SELECT coalesce(max(id) FILTER (WHERE id<?4),min(id)) FROM events
             WHERE task_id=?1 AND revision=?2 AND kind='workflow_hook_agent_started' AND data->>'key'=?3",
        )?;
        for row in &rows {
            let agent = match row["kind"].as_str() {
                Some("workflow_hook_agent_started" | "workflow_hook_agent_settled" | "workflow_hook_agent_fault") => true,
                Some("workflow_hook_result" | "workflow_hook_feedback" | "workflow_suggestion") => false,
                _ => continue,
            };
            let Some(key) = row["data"]["key"].as_str().filter(|key| !key.is_empty()) else { continue; };
            let records = trigger.query_map((task_id, revision, key), |r| r.get::<_, Value>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let [record] = records.as_slice() else { continue };
            let id = row["id"].as_i64().context("缺少事件编号。")?;
            if agent {
                let receipt = &record["data"];
                let d = &row["data"];
                let Some(role) = d["role"].as_str() else { continue };
                let registration = record["id"].as_i64().context("缺少触发编号。")?;
                let start: Option<i64> = attempt.query_row((task_id, revision, key, registration), |r| r.get(0))?;
                let Some(start) = start else { continue };
                if start > id || (start > registration && receipt["receipt"]["state"] != "registered")
                    || receipt["receipt"]["handler"] != format!("agent:{role}")
                    || receipt["session_id"] != d["source_session"]
                    || record["run_id"] != row["run_id"]
                    || !rows.iter().any(|r| r["id"] == start && r["run_id"] == row["run_id"]
                        && r["data"]["session_id"] == session && r["data"]["role"] == role
                        && r["data"]["orch_node_id"] == d["orch_node_id"]
                        && r["data"]["source_session"] == d["source_session"])
                { continue; }
            }
            if let Some(event) = timeline::events(db, &task, &records)?.pop() {
                hooks.insert(id, event);
            }
        }
        // A thread_send hook records the message ID on its registration, not
        // on a later hook result. Bind that host receipt to the original send
        // event. Never resolve it through the current (possibly edited) rule.
        let mut sent_hooks = db.prepare(
            "SELECT s.id, h.id, h.data, m.body, EXISTS (
               SELECT 1 FROM events t WHERE t.task_id=h.task_id AND t.revision=h.revision
               AND t.kind='workflow_thread_tool' AND t.id>s.id AND t.id<h.id
               AND t.data->>'name'='thread_send' AND t.data->>'hook_key'=h.data->>'key'
               AND t.data->>'session_id'=s.data->>'session_id' AND t.data->>'$.response.message_id'=m.id
               AND t.data->>'node_id'=m.sender_id AND t.data->>'generation'=m.sender_generation
             ) FROM events h
             JOIN work_messages m ON m.id=h.data->>'$.receipt.response.message_id'
                AND m.root_task_id=h.task_id AND m.task_revision=h.revision
             JOIN events s ON s.id=m.event_id AND s.task_id=h.task_id AND s.revision=h.revision
             WHERE h.task_id=?1 AND h.revision=?2 AND h.kind='workflow_hook'
             AND h.data->>'$.receipt.handler'='tool:thread_send'
             AND s.kind='orch_message_sent' AND s.data->>'session_id'=h.data->>'session_id'
             AND (s.data->>'session_id'=?3 OR m.observed_session_id=?3)
             AND s.data->>'version'=m.plan_version AND s.data->>'summary'=m.body
             AND s.data->>'sender_id'=m.sender_id AND s.data->>'sender_generation'=m.sender_generation
             AND s.data->>'recipient_id'=m.recipient_id AND s.data->>'recipient_generation'=m.recipient_generation
             GROUP BY s.id HAVING count(*)=1",
        )?;
        let mut sent_projections = HashMap::new();
        // Older records without a verified snapshot remain readable as plain text.
        let definition = task.workflow_definition().ok();
        let mut rows = sent_hooks.query((task_id, revision, &session))?;
        while let Some(row) = rows.next()? {
            let sent: i64 = row.get(0)?;
            let trigger_id: i64 = row.get(1)?;
            let registration: Value = row.get(2)?;
            let body: String = row.get(3)?;
            let verified_send: bool = row.get(4)?;
            let projection = definition
                .filter(|_| verified_send && registration["receipt"]["state"] == "registered")
                .and_then(|d| hook_message(d, &registration, &body));
            if let Some(event) = events.iter().find(|event| event.id == trigger_id) {
                hooks.insert(sent, event.clone());
                if let Some(text) = &projection
                    && let Some(message) = events.iter_mut().find(|event| event.id == sent) {
                    // A timeline excerpt can be shorter than the sent body.
                    message.detail = display_text(&body);
                    sent_projections.insert(sent, text.clone());
                }
            }
            for item in incoming.iter_mut().filter(|item| item.receipt == sent) {
                item.projection = projection.clone();
            }
        }
        Ok(SessionHistory { session: display_text(&session), anchor, events, incoming, hooks, sent_projections })
    })
}
