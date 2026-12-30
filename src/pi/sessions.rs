//! Pi session recordings, usage attribution and sanitized exports.

use anyhow::Result;
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Take};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::LazyLock;

use crate::store::{Store, private_directory};
use crate::task_summary::labels;

pub(crate) fn session_role(data: &Value) -> String {
    let role = if data["role"] == "web_researcher" {
        "web_researcher"
    } else if data["phase"] == "brainstorm_verify" {
        "verifier"
    } else {
        ["session_role", "role_id", "role", "phase"]
            .into_iter()
            .filter_map(|key| data[key].as_str())
            .find(|value| !value.trim().is_empty())
            .unwrap_or("unknown")
    };
    crate::settings::agents::public_role_id(role)
}

pub(crate) fn new_path(store: &Store) -> Result<PathBuf> {
    let dir = store.directory.join("sessions");
    private_directory(&dir)?;
    Ok(dir.join(format!("{}.jsonl", crate::id())))
}

/// Read only the bytes already present when opening an attempt. Pi may still be writing.
pub(crate) fn transcript(store: &Store, data: &Value) -> Result<Option<BufReader<Take<File>>>> {
    let Some(path) = store.pi_session_path(data) else {
        return Ok(None);
    };
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(err) => return Err(err.into()),
    };
    let meta = file.metadata()?;
    Ok(meta
        .is_file()
        .then(|| BufReader::new(file.take(meta.len()))))
}

/// Only session work advances the idle clock. Ignore transport noise, UI
/// notifications, empty deltas and retry timers.
pub(super) fn is_progress(event: &Value) -> bool {
    match event["type"].as_str() {
        Some("message_update") => {
            let update = &event["assistantMessageEvent"];
            matches!(
                update["type"].as_str(),
                Some("text_delta" | "thinking_delta" | "toolcall_delta")
            ) && update["delta"].as_str().is_some_and(|s| !s.is_empty())
        }
        Some("tool_execution_update") => {
            let result = &event["partialResult"];
            result["content"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
                || result["details"]
                    .as_object()
                    .is_some_and(|details| !details.is_empty())
        }
        Some("message_end") => event["message"].is_object(),
        Some("tool_execution_start" | "tool_execution_end") => {
            event["toolName"].as_str().is_some_and(|s| !s.is_empty())
        }
        Some("compaction_end" | "agent_settled") => true,
        _ => false,
    }
}

const CREDENTIAL_NAME: &str = r#"(?i)\b(?:[a-z0-9_-]*[_-])?(?:api[_-]?key|(?:access|refresh|id|auth|session)?token|clientSecret|password|secret|cookie|authorization)["']?\s*"#;
const VALUE_PREFIX: &str = r"[:=]\s*(?:(?:bearer|token|basic)\s+)?";
const BARE_VALUE: &str = r#"[^\s"',;&}]+"#;

// A title may already end inside the quoted value. Consume escapes in pairs
// so an escaped quote cannot expose the rest of the value.
static QUOTED: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(&format!(
        r#"(?s){CREDENTIAL_NAME}{VALUE_PREFIX}(?:"((?:[^"\\]|\\(?:.|\z))*)"?|'((?:[^'\\]|\\(?:.|\z))*)'?)"#
    ))
    .unwrap()
});

pub(crate) fn contains_credential(text: &str) -> bool {
    // A colon alone is ambiguous in prose such as "Check token: report errors".
    static EXPLICIT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(&format!(
            r#"(?i)(?:{CREDENTIAL_NAME}=\s*|\bauthorization\s*:\s*(?:bearer|token|basic)\s+){BARE_VALUE}"#
        )).unwrap()
    });
    EXPLICIT.is_match(text)
        || QUOTED.captures_iter(text).any(|captures| {
            !captures
                .get(1)
                .or_else(|| captures.get(2))
                .unwrap()
                .is_empty()
        })
        || crate::redact(text) != text
}

/// Redacts common credentials in plain text and JSON strings for display.
/// Apply before truncating or serializing the text.
pub fn display_text(text: &str) -> String {
    static SECRET: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(&format!(r#"({CREDENTIAL_NAME}{VALUE_PREFIX}){BARE_VALUE}"#)).unwrap()
    });
    let plain = |part: &str| {
        SECRET
            .replace_all(&crate::redact(part), "${1}[redacted]")
            .into_owned()
    };
    let mut result = String::new();
    let mut start = 0;
    for captures in QUOTED.captures_iter(text) {
        let value = captures.get(1).or_else(|| captures.get(2)).unwrap();
        let matched = captures.get(0).unwrap();
        result.push_str(&plain(&text[start..matched.start()]));
        let opening = value.start() - 1;
        result.push_str(&crate::redact(&text[matched.start()..opening]));
        result.push_str(&text[opening..value.start()]);
        result.push_str("[redacted]");
        result.push_str(&text[value.end()..matched.end()]);
        start = matched.end();
    }
    if start == 0 {
        return plain(text);
    }
    result.push_str(&plain(&text[start..]));
    result
}

// The archive includes database records as well as transcripts. Historical
// pi_trace events can carry the entire assistant message, including signatures.
pub(crate) fn sanitize(value: &mut Value) {
    match value {
        Value::String(text) => *text = display_text(text),
        Value::Object(map) => {
            if map.get("customType").is_some_and(|v| v == "codemode-store") {
                map.remove("data");
            }
            if map.get("name").is_some_and(|v| v == "codemode")
                && map.get("type").is_some_and(|v| v == "toolCall")
            {
                map.retain(|k, _| matches!(k.as_str(), "type" | "name" | "id"));
            }
            if map.get("toolName").is_some_and(|v| v == "codemode")
                || map.contains_key("parentToolCallId")
                || map.contains_key("parent_tool_call_id")
            {
                for key in [
                    "args",
                    "result",
                    "partialResult",
                    "content",
                    "details",
                    "structuredContent",
                ] {
                    map.remove(key);
                }
                if let Some(nested) = map.get_mut("nestedCalls") {
                    let calls = crate::array_items(&nested["calls"])
                        .map(|call| {
                            serde_json::json!({
                                "id":call["id"], "name":call["name"], "status":call["status"]
                            })
                        })
                        .collect::<Vec<_>>();
                    *nested = serde_json::json!({"complete":nested["complete"],"calls":calls});
                }
            }
            if map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.contains("thinking") || kind.contains("reasoning"))
            {
                *value = Value::Null;
                return;
            }
            if map.get("role").and_then(Value::as_str) == Some("assistant")
                && (matches!(
                    map.get("stopReason").and_then(Value::as_str),
                    Some("error" | "aborted" | "refusal" | "content_filter")
                ) || map.get("provider_policy").and_then(Value::as_bool) == Some(true))
            {
                map.remove("content");
            }
            map.retain(|key, item| {
                if key == "thinking"
                    && matches!(
                        item.as_str(),
                        Some("off" | "minimal" | "low" | "medium" | "high" | "xhigh")
                    )
                {
                    return true;
                }
                !matches!(
                    key.to_ascii_lowercase().as_str(),
                    "thinking"
                        | "reasoning"
                        | "reasoning_content"
                        | "reasoning_details"
                        | "reasoningsignature"
                        | "encrypted_content"
                        | "textsignature"
                        | "thinkingsignature"
                        | "signature"
                        | "authorization"
                        | "credentials"
                        | "cookie"
                        | "password"
                        | "api_key"
                        | "apikey"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "secret"
                )
            });
            map.values_mut().for_each(sanitize);
        }
        Value::Array(items) => items.iter_mut().for_each(sanitize),
        _ => (),
    }
}

pub(crate) enum Entry {
    Prompt(String),
    Answer(&'static str, String),
    Thinking(String),
    Final(String),
    Tool(String),
    Output(String),
    Error(String),
}

pub(crate) fn text_parts(content: &Value, separator: &str) -> String {
    if let Some(text) = content.as_str() {
        return display_text(text);
    }
    display_text(
        &crate::array_items(content)
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(separator),
    )
}

fn exchange(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "task_status" => Some(("任务树查询", "查询回执 · task_status")),
        "delegate_task" => Some(("分派任务", "分派回执 · delegate_task")),
        _ => None,
    }
}

fn tool_label(name: &str, args: &Value) -> String {
    let target = [
        "question",
        "report",
        "task",
        "query",
        "url",
        "path",
        "command",
        "message",
        "summary",
        "instruction",
        "node_id",
        "target",
        "title",
        "claim",
        "quote",
        "id",
    ]
    .iter()
    .find_map(|key| args[*key].as_str())
    .unwrap_or("");
    let mut label = format!("{name}  {target}");
    if let (Some(first), Some(last)) = (args["first_line"].as_u64(), args["last_line"].as_u64()) {
        label.push_str(&format!(":{first}-{last}"));
    }
    if let Some(claim) = args["claim"].as_str().filter(|claim| *claim != target) {
        label.push_str(&format!(" · {claim}"));
    }
    display_text(label.trim())
}

pub(crate) fn system_text(message: &Value) -> Option<String> {
    let mut parts = vec![text_parts(&message["content"], "\n")];
    if let Some(sections) = message["sections"].as_object() {
        parts.extend(
            sections
                .values()
                .filter_map(Value::as_str)
                .map(display_text),
        );
    }
    parts.retain(|s| !s.trim().is_empty());
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

#[test]
fn only_explicit_public_summaries_are_visible() {
    let mut part = serde_json::json!({"type":"thinking","thinking":"private"});
    assert_eq!(visible_thinking(&part), None);
    part["summary"] = serde_json::json!([{"type":"summary_text","text":"Public"}]);
    assert_eq!(visible_thinking(&part).as_deref(), Some("Public"));
    part["redacted"] = Value::Bool(true);
    assert_eq!(visible_thinking(&part), None);
}

fn visible_thinking(part: &Value) -> Option<String> {
    if part["redacted"] == true {
        return None;
    }
    let text = match part["type"].as_str()? {
        "thinking" | "reasoning" => {
            let summary = &part["summary"];
            if let Some(items) = summary.as_array() {
                items
                    .iter()
                    .filter(|item| item["type"] == "summary_text")
                    .filter_map(|item| item["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                summary.as_str()?.to_owned()
            }
        }
        "reasoning_summary" | "thinking_summary" => part["text"].as_str()?.to_owned(),
        _ => return None,
    };
    (!text.trim().is_empty()).then(|| display_text(&text))
}

/// Resolve names from the recording first. An older version must not inherit
/// the title or parent of a different assignment at the same index.
pub(crate) struct Speaker<'a> {
    data: &'a Value,
    definition: &'a Value,
    task: &'a crate::store::Task,
}

impl<'a> Speaker<'a> {
    pub(crate) fn new(task: &'a crate::store::Task, data: &'a Value) -> Self {
        Self {
            data,
            task,
            definition: task.workflow_definition().unwrap_or(&Value::Null),
        }
    }

    pub(crate) fn session_label(&self) -> String {
        let id = session_role(self.data);
        if self.data["role"] == "web_researcher" {
            let name = labels::text(
                labels::role(self.definition, &self.data["workflow_role"]).unwrap_or("联网会话"),
            );
            let owner = self.data["role_id"]
                .as_str()
                .map(labels::text)
                .unwrap_or_else(|| "任务".into());
            return format!("{name} · 委派人 {owner}");
        }
        if id == "research_lead" {
            return labels::task(self.definition, &self.task.data);
        }

        if let Some(name) = labels::role(self.definition, &self.data["workflow_role"]) {
            labels::delegate(Some(name), &id)
        } else {
            labels::text(&id)
        }
    }

    fn actor(&self, role: &str) -> String {
        use crate::interaction::Node;
        use crate::settings::agents::{internal_role_id, public_role_id};
        let own = self.data["role_id"] == role;
        if role == "research_lead" {
            return labels::task(self.definition, &self.task.data);
        }
        let id = public_role_id(role);
        let assignment = match Node::parse(&internal_role_id(role)) {
            Some(Node::Analyst(index))
                if self.data["version"].is_i64()
                    && self.data["version"] == self.task.data["work_version"] =>
            {
                let job = &self.task.data["research_frame"]["analysts"][index];
                if own && job["assignment_generation"] == self.data["assignment_generation"] {
                    job
                } else {
                    &Value::Null
                }
            }
            _ => &Value::Null,
        };
        let recorded = if own { self.data } else { &Value::Null };
        let binding = if recorded.get("workflow_role").is_some() {
            labels::role(self.definition, &recorded["workflow_role"])
        } else {
            labels::assignment_role(self.definition, assignment)
        };
        let title = recorded["assignment_title"]
            .as_str()
            .or_else(|| assignment["title"].as_str());
        if binding.is_some() || title.is_some() || id.starts_with("researcher-") {
            labels::delegate(binding, title.unwrap_or(&id))
        } else {
            labels::text(&id)
        }
    }

    fn route(&self, name: &str, args: &Value, reply: bool, text: &str) -> String {
        let Some(role) = self.data["role_id"].as_str() else {
            return text.to_owned();
        };
        let me = if self.data["role"] == "web_researcher" {
            labels::text(
                labels::role(self.definition, &self.data["workflow_role"]).unwrap_or("联网会话"),
            )
        } else {
            self.actor(role)
        };
        let other = match name {
            "task_status" if reply => "调度器".into(),
            "task_status" => "任务树".into(),

            "delegate_task" if reply => "调度器".into(),
            "delegate_task" => labels::delegate(
                labels::role(self.definition, &args["role"]),
                args["title"].as_str().unwrap_or_default(),
            ),
            "steer" => self.actor(args["sender"].as_str().unwrap_or("父会话")),
            _ => return display_text(&format!("{me}：{text}")),
        };
        let (from, to) = if reply { (other, me) } else { (me, other) };
        display_text(&format!("{from} → {to}：{text}"))
    }
}

/// An interrupted tool call can contain a submission that was never sent.
pub(crate) fn message_entries(message: &Value, entries: &mut Vec<Entry>, speaker: &Speaker<'_>) {
    let content = &message["content"];
    match message["role"].as_str() {
        Some("user") => {
            let text = text_parts(content, "\n");
            if let Some((_, batch)) = text
                .strip_prefix("[loop-finding-")
                .and_then(|s| s.split_once("\n> "))
                && let Ok(messages) = serde_json::from_str::<Vec<Value>>(batch)
                && !messages.is_empty()
                && messages
                    .iter()
                    .all(|m| m["sender"].is_string() && m["summary"].is_string())
            {
                for m in messages {
                    entries.push(Entry::Answer(
                        "会话引导",
                        speaker.route(
                            "steer",
                            &m,
                            true,
                            &format!("#{} {}", m["id"], m["summary"].as_str().unwrap()),
                        ),
                    ));
                }
            } else if !text.trim().is_empty() {
                entries.push(Entry::Prompt(text));
            }
        }
        Some("assistant") => {
            let reason = message["stopReason"].as_str();
            let error = message["errorMessage"].as_str().unwrap_or_default();
            if super::policy_refusal(message)
                || message["provider_policy"] == true
                || matches!(reason, Some("refusal" | "content_filter"))
            {
                entries.push(Entry::Error("服务商拒绝了请求".into()));
                return;
            }
            if matches!(reason, Some("error" | "aborted")) || !error.is_empty() {
                let label = if reason == Some("aborted") {
                    "已中止"
                } else {
                    "执行错误"
                };
                entries.push(Entry::Error(display_text(
                    format!("{label}  {error}").trim(),
                )));
                return;
            }
            for part in crate::array_items(content) {
                if let Some(summary) = visible_thinking(part) {
                    entries.push(Entry::Thinking(summary));
                }
            }
            let text = text_parts(content, "");
            if reason == Some("length") {
                entries.push(Entry::Error(format!("回复被截断（未完成）\n{text}")));
                return;
            }
            let tools = crate::array_items(content).filter(|p| p["type"] == "toolCall");
            if !text.trim().is_empty() {
                entries.push(
                    if tools.clone().next().is_some() || reason == Some("toolUse") {
                        Entry::Answer("Pi · 中间消息", speaker.route("",&Value::Null,false,&text))
                    } else if reason == Some("stop") && text.trim() == super::MISSING_TOOL_REPLY {
                        Entry::Error("上游报告模型请求了当前会话未提供的工具。响应中没有工具名或参数，Pi 未执行该次调用。".into())
                    } else if reason == Some("stop") {
                        Entry::Final(text)
                    } else {
                        Entry::Answer("Pi", text)
                    },
                );
            }
            for part in tools {
                let name = part["name"].as_str().unwrap_or("tool");
                if name == "codemode" {
                    entries.push(Entry::Tool(format!(
                        "codemode · {}",
                        display_text(part["id"].as_str().unwrap_or_default())
                    )));
                    continue;
                }
                let args = &part["arguments"];
                if let Some((label, _)) = exchange(name) {
                    let body = tool_label(name, args);
                    entries.push(Entry::Answer(
                        label,
                        speaker.route(
                            name,
                            args,
                            false,
                            body.strip_prefix(name).unwrap_or(&body).trim_start(),
                        ),
                    ));
                } else {
                    entries.push(Entry::Tool(tool_label(name, args)));
                }
            }
        }
        Some("toolResult") => {
            let name = message["toolName"].as_str().unwrap_or("tool");
            if name == "codemode" {
                let parent = display_text(message["toolCallId"].as_str().unwrap_or_default());
                for call in crate::array_items(&message["nestedCalls"]["calls"]) {
                    let status = call["status"].as_str().unwrap_or("unfinished");
                    let label = display_text(&format!(
                        "{parent} → {} · {} · {status}",
                        call["id"].as_str().unwrap_or_default(),
                        call["name"].as_str().unwrap_or("tool")
                    ));
                    entries.push(if status == "ok" {
                        Entry::Tool(label)
                    } else {
                        Entry::Error(label)
                    });
                }
                entries.push(if message["isError"] == true {
                    Entry::Error(format!("codemode · {parent} · error"))
                } else {
                    Entry::Output(format!("codemode · {parent} · ok"))
                });
                return;
            }
            let mut text = text_parts(content, "\n");
            if matches!(text.trim_start().chars().next(), Some('{' | '['))
                && let Ok(mut value) = serde_json::from_str::<Value>(&text)
            {
                sanitize(&mut value);
                text = value.to_string();
            }

            if message["isError"] == true {
                entries.push(Entry::Error(format!(
                    "工具失败 · {}  {}",
                    display_text(name),
                    text
                )));
            } else if let Some((_, label)) = exchange(name) {
                entries.push(Entry::Answer(
                    label,
                    speaker.route(name, &Value::Null, true, &text),
                ));
            } else {
                if let Some(url) = message["details"]["web_source"]["url"].as_str() {
                    entries.push(Entry::Answer("已读取来源", display_text(url)));
                }
                if !text.trim().is_empty() {
                    entries.push(Entry::Output(text));
                }
            }
        }
        _ => (),
    }
}

fn source_label(url: &str, detail: Option<&Value>) -> String {
    let mut line = if detail.is_some_and(|d| d["kind"] == "provider_citation") {
        format!("模型联网引用 · {url}")
    } else {
        format!("来源 · {url}")
    };
    if let Some(detail) = detail {
        for key in ["title", "date", "version"] {
            if let Some(value) = detail[key].as_str() {
                line.push_str(&format!(" · {value}"));
            }
        }
        if let (Some(first), Some(last)) =
            (detail["first_page"].as_u64(), detail["last_page"].as_u64())
        {
            line.push_str(&format!(" · PDF 第 {first}–{last} 页"));
        }
        match detail["coverage"].as_str() {
            Some("abstract") => line.push_str(" · 摘要页"),
            Some("partial") => line.push_str(" · 部分正文"),
            Some("complete") => line.push_str(" · 已返回全部提取正文"),
            _ if detail["truncated"] == true => line.push_str(" · 原文已截断"),
            _ => {}
        }
    }
    line
}

/// Same event captions and body in the terminal and the standalone archive.
pub(crate) fn dialogue_text(turn: &Value, task: &str) -> (String, String) {
    let actor = |id| match id {
        "research_lead" => task,
        other => other,
    };
    let role = actor(turn["researcher"].as_str().unwrap_or("Pi"));
    let status = turn["status"].as_str().unwrap_or_default();
    let route = if turn["kind"] == "research_delivery" {
        format!("{role} · 投递回执")
    } else if turn["kind"] == "brainstorm_dispatch" {
        let recipients = crate::array_items(&turn["targets"])
            .filter_map(|target| target["recipient"].as_str())
            .collect::<Vec<_>>()
            .join("、");
        if recipients.is_empty() {
            format!("{role} · 分工回执")
        } else {
            format!("{role} → {recipients} · 分工回执")
        }
    } else if turn["kind"] == "agent_reply" {
        if turn["role"] == "web_researcher" {
            format!("联网会话 → {role} · 最终回复")
        } else {
            format!("{role} · Pi 最终回复")
        }
    } else if turn["mode"].is_string() {
        let stage = match status {
            "tool" => "工具调用",
            "tool_error" => "工具失败",
            "provider_policy" => "服务商拒绝了请求",
            "requested" => "发起查询",
            "reused" => "复用已有结果",
            "budget_reached" => "联网额度已用完",
            _ => "已回报",
        };
        if turn["mode"] == "direct" {
            format!("{role} · 直接联网 · {stage}")
        } else if turn["kind"] == "web_research_tool" {
            format!("联网会话 · {stage}")
        } else if turn["kind"] == "web_research_result" {
            format!("联网会话 → {role} · {stage}")
        } else {
            format!("{role} → 联网会话 · {stage}")
        }
    } else {
        let manager = turn["manager"].as_str().map(actor).unwrap_or(task);
        let worker = "子会话";
        match status {
            "guide" => format!("{manager} → {worker} · {role} · 引导"),
            "accept" => format!("{manager} → {worker} · {role} · 验收"),
            "consult" => format!("{worker} → {manager} · {role} · 请示"),
            "provider_policy" => format!("{role} · 服务商拒绝了请求"),
            _ => format!("{worker} → {manager} · {role} · 回报"),
        }
    };
    let mut lines = Vec::new();
    if let Some(name) = turn["tool"].as_str() {
        lines.push(tool_label(name, turn));
    }
    for key in ["text", "summary", "message", "error"] {
        if let Some(text) = crate::nonempty_text(&turn[key]) {
            lines.push(text.to_owned());
        }
    }
    for action in crate::array_items(&turn["actions"]) {
        if let Some(name) = action["name"].as_str() {
            lines.push(format!("动作 · {}", tool_label(name, &action["args"])));
        }
    }
    for url in crate::array_items(&turn["sources"]).filter_map(Value::as_str) {
        let detail =
            crate::array_items(&turn["source_details"]).find(|detail| detail["url"] == url);
        lines.push(source_label(url, detail));
    }
    for url in crate::array_items(&turn["opened_urls"]) {
        if let Some(url) = url.as_str()
            && !turn["sources"]
                .as_array()
                .is_some_and(|s| s.iter().any(|u| u == url))
        {
            lines.push(format!("已读取 · {url}"));
        }
    }
    if let Some(url) = turn["source"]["url"].as_str() {
        lines.push(source_label(url, Some(&turn["source"])));
    }
    if let Some(gap) = turn["gap"].as_str() {
        lines.push(format!("资料缺口 · {gap}"));
    }
    if turn["gap"] == true {
        lines.push("纠错请求被拒绝，部分内容尚未核实。".into());
    }
    (route, lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credentials_preserve_adjacent_fields() {
        for (input, expected) in [
            (
                r#"{"accessToken":"private tail","refreshToken":"two"}"#,
                r#"{"accessToken":"[redacted]","refreshToken":"[redacted]"}"#,
            ),
            (
                "clientSecret=fixture; wordToken=public",
                "clientSecret=[redacted]; wordToken=public",
            ),
            (
                "Authorization: Basic fixture==, next",
                "Authorization: Basic [redacted], next",
            ),
            (
                r#"{"secret":"phrase with private tail","ok":1}"#,
                r#"{"secret":"[redacted]","ok":1}"#,
            ),
            (
                r#"api_key='a\'b, ;&} x' token=plain"#,
                r#"api_key='[redacted]' token=[redacted]"#,
            ),
            (
                r#"Authorization: Bearer "a \"quote\" \\",ok"#,
                r#"Authorization: Bearer "[redacted]",ok"#,
            ),
            (
                r#"authorization="Bearer private \"quote\" tail" keep this"#,
                r#"authorization="[redacted]" keep this"#,
            ),
            (r#"cookie="" next"#, r#"cookie="[redacted]" next"#),
            ("password='truncated private tail", "password='[redacted]"),
        ] {
            assert_eq!(display_text(input), expected);
            assert_eq!(display_text(expected), expected);
        }
    }

    #[test]
    fn codemode_recordings_show_only_call_metadata() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = store.write(|db| db.add_topic("Audit"))?;
        let speaker = Speaker::new(&task, &Value::Null);
        let mut log = json!([
            {"role":"assistant","content":[{"type":"toolCall","name":"codemode","id":"c","arguments":{"code":"private","path":"private"}}]},
            {"role":"toolResult","toolCallId":"c","toolName":"codemode","isError":true,"content":[{"type":"text","text":"private"}],"details":{"calls":"private"},"nestedCalls":{"complete":true,"calls":[{"id":"c/1","name":"read","status":"error","arguments":{"path":"private"},"error":"private"}]}},
            {"type":"custom","customType":"codemode-store","data":"private"}
        ]);
        let mut entries = Vec::new();
        for item in crate::array_items(&log) {
            message_entries(item, &mut entries, &speaker);
        }
        assert!(
            matches!(&entries[..], [Entry::Tool(a), Entry::Error(b), Entry::Error(c)] if a == "codemode · c" && b == "c → c/1 · read · error" && c == "codemode · c · error")
        );
        sanitize(&mut log);
        assert!(!log.to_string().contains("private"));
        assert_eq!(log[1]["nestedCalls"]["calls"][0]["id"], "c/1");
        Ok(())
    }

    #[test]
    fn historical_speakers_keep_recorded_identity_and_ignore_reassigned_slots() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut task = store.write(|db| db.add_topic("核对版本"))?;
        task.data["research_frame"] = json!({"analysts":[
            {"workflow_role":"tech","assignment_generation":2,"title":"新范围"}
        ]});
        let mut data = json!({"role_id":"analyst-0","workflow_role":"product",
            "version":0,"assignment_generation":1,"assignment_title":"旧范围"});
        let speaker = Speaker::new(&task, &data);
        assert_eq!(speaker.actor("analyst-0"), "产品组长 · 旧范围");
        assert_eq!(speaker.session_label(), "产品组长 · researcher-0");
        assert_eq!(session_role(&data), "researcher-0");
        data.as_object_mut().unwrap().remove("assignment_title");
        data.as_object_mut().unwrap().remove("workflow_role");
        let actor = |record: &Value| Speaker::new(&task, record).actor("analyst-0");
        assert_eq!(actor(&data), "会话 · researcher-0");
        data["version"] = task.data["work_version"].clone();
        assert_eq!(actor(&data), "会话 · researcher-0");
        data["assignment_generation"] = json!(2);
        assert_eq!(actor(&data), "技术组长 · 新范围");
        data["workflow_role"] = Value::Null;
        assert_eq!(actor(&data), "会话 · 新范围");
        Ok(())
    }

    #[test]
    fn web_results_share_a_caption_and_keep_evidence_gaps() {
        for status in ["researched", "partial", "unavailable"] {
            let mut turn = json!({"kind":"web_research_result", "mode":"delegate",
                "researcher":"lead", "status":status});
            if status != "researched" {
                turn["gap"] = json!("Missing citations");
            }
            let (caption, body) = dialogue_text(&turn, "任务");
            assert_eq!(caption, "联网会话 → lead · 已回报");
            assert_eq!(body.contains("Missing citations"), status != "researched");
        }
    }
}
