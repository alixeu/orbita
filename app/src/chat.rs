//! Ordinary Pi conversations and the decision forms shared with queued tasks.
use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use orbita::workflow;
use serde::Deserialize;
use serde_json::{Value, json};

mod presentation;
pub use presentation::Usage;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Chat {
    #[serde(rename = "thread_id")]
    pub id: String,
    pub title: Option<String>,
    pub version: i64,
    pub model: Option<String>,
    pub reported_model: Option<String>,
    pub thinking: Option<String>,
    pub team: Option<Value>,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub work: BTreeMap<usize, TurnWork>,
    /// All open receipts, including answers already recorded by another channel.
    #[serde(default, rename = "decisions")]
    pub pending: Value,
    #[serde(default)]
    pub plan: Vec<Value>,
    #[serde(default)]
    pub tasks: Vec<Value>,
    #[serde(default)]
    pub usage: Value,
    pub suggestion: Option<String>,

    #[serde(default)]
    pub related_workflows: Vec<Value>,
    pub workflow_error: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TurnWork {
    pub elapsed_ms: u64,
    pub continued: bool,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub tools: Vec<ToolReceipt>,
    #[serde(default)]
    pub progress: String,
    #[serde(default)]
    pub usage: Value,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ToolReceipt {
    pub name: String,
    pub status: Option<String>,
    pub nested: bool,
    pub accepted: bool,
    pub output_bytes: Option<usize>,
    #[serde(default)]
    pub plan: Vec<Value>,
}

impl ToolReceipt {
    pub fn action(&self) -> &str {
        Self::label(&self.name)
    }

    pub fn label(name: &str) -> &str {
        if name == "codemode" {
            "执行脚本"
        } else {
            workflow::semantics::catalog()
                .ok()
                .and_then(|catalog| catalog.get(name))
                .map_or("工具调用", |tool| tool.label.as_str())
        }
    }

    pub fn outcome(&self) -> &'static str {
        match self.status.as_deref() {
            Some("ok") => "成功",
            Some("error") => "失败",
            Some("cancelled") => "已取消",
            _ => "执行结果未知",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Message {
    #[serde(rename = "role")]
    pub author: String,
    pub text: String,
    pub message_id: Option<String>,
    pub run_id: Option<String>,
    pub request_id: Option<String>,
    /// Presence distinguishes a host-recorded handoff from ordinary user text.
    pub workflow: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    pub recipients: Vec<String>,
    #[serde(default)]
    pub recipient_names: Vec<String>,
    pub shared_workspace_writers: Option<Vec<String>>,
    pub invitation_capacity: Option<usize>,
    #[serde(alias = "source_thread")]
    pub from: Option<String>,
    #[serde(alias = "update")]
    pub task: Option<MessageTask>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MessageTask {
    pub thread_id: Option<String>,
    #[serde(default)]
    pub result: Value,
    pub task_id: String,
    pub source_thread: Option<String>,
    #[serde(default)]
    pub todo: Value,
    pub role: Option<String>,
    pub role_name: Option<String>,
    pub status: Option<String>,
    #[serde(default)]
    pub direct: bool,
}

impl Chat {
    /// The root receives decisions from all descendants, even when a nested
    /// assistant hasn't sent it a message. Keep the answer on the root.
    pub fn decision_sources(&self) -> impl Iterator<Item = (&str, String)> {
        self.pending
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|receipt| {
                let id = receipt["thread_id"].as_str()?;
                if id == self.id {
                    return None;
                }
                let question = open_decision(receipt)?.questions.into_iter().next()?;
                Some((id, question.header))
            })
    }

    /// The task receipt identifies the original plan generation even if the
    /// same step was later removed and reintroduced with identical text.
    pub fn workflow_item(&self, task: &str) -> Option<usize> {
        let item = self
            .messages
            .iter()
            .rev()
            .filter(|msg| msg.author == "workflow")
            .filter_map(|msg| msg.task.as_ref())
            .find(|receipt| {
                receipt.task_id == task
                    && receipt.source_thread.as_deref() == Some(self.id.as_str())
                    && receipt.todo.is_object()
            })?;
        let index = usize::try_from(item.todo["index"].as_u64()?).ok()?;
        let current = self.plan.get(index)?;
        (item.todo["step"] == current["step"]
            && item.todo["boundary"].as_i64()? == current["boundary"].as_i64()?)
        .then_some(index)
    }

    pub fn handoff_brief(&self) -> &str {
        self.messages
            .iter()
            .rev()
            .find(|message| {
                message.author == "user"
                    && message.request_id.is_none()
                    && message.template_request().is_none()
            })
            .map_or("", |message| {
                message
                    .attachment()
                    .map_or(message.text.as_str(), |(body, _)| body)
            })
    }
}

pub(crate) fn append_answers(lines: &mut Vec<String>, answers: &Value) {
    for answer in answers.as_array().into_iter().flatten() {
        if let Some(header) = answer["header"].as_str() {
            let choices = answer["selected"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .chain(answer["other"].as_str())
                .collect::<Vec<_>>();
            lines.push(format!("{header} · {}", choices.join(", ")));
        }
    }
}

impl Message {
    pub fn answer_id(&self) -> Option<&str> {
        if !matches!(self.author.as_str(), "assistant" | "agent")
            || self.text.trim().is_empty()
            || self
                .task
                .as_ref()
                .is_some_and(|t| t.direct && t.status.as_deref() != Some("completed"))
        {
            return None;
        }
        self.message_id.as_deref()
    }

    fn attachment(&self) -> Option<(&str, String)> {
        if self.author != "user" || self.request_id.is_some() {
            return None;
        }
        let (body, json) = self.text.rsplit_once("\n\nUser attachment (JSON data)\n")?;
        let data: Value = serde_json::from_str(json).ok()?;
        if data.as_object()?.len() != 2 || !data["text"].is_string() {
            return None;
        }
        Some((body, data["name"].as_str()?.to_owned()))
    }

    pub fn display_text(&self) -> String {
        if let Some((body, name)) = self.attachment() {
            return format!("{body}\n附件 · {name}");
        }
        if let Some(request) = self.template_request() {
            return format!("模板需求  ·  {request}");
        }
        if self.author == "workflow"
            && let Ok(update) = serde_json::from_str::<Value>(&self.text)
        {
            let summary = presentation::workflow_summary(&update);
            if !summary.is_empty() {
                return summary;
            }
        }
        if self.request_id.is_some()
            && let Ok(receipt) = serde_json::from_str::<Value>(&self.text)
        {
            let mut lines = Vec::new();
            append_answers(&mut lines, &receipt["answers"]);
            if !lines.is_empty() {
                return lines.join("\n");
            }
        }
        self.text.clone()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub header: String,
    pub text: String,
    /// Ordered, exact protocol labels. Only these values can be selected.
    pub options: Vec<String>,
    descriptions: BTreeMap<String, String>,
    pub multiple: bool,
    pub free_text: bool,
}

impl Question {
    pub fn description(&self, label: &str) -> Option<&str> {
        self.descriptions.get(label).map(String::as_str)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub id: String,
    pub questions: Vec<Question>,
}

impl Decision {
    /// The compact task card shows only labels. Never let it omit a choice's meaning.
    pub fn allows_inline(&self) -> bool {
        matches!(self.questions.as_slice(), [q] if !q.multiple
            && (1..=4).contains(&q.options.len()) && q.descriptions.is_empty())
    }
}

/// Chat returns a list. The queue returns the first receipt, with the entire
/// list (including that first receipt) in `requests` for parallel decisions.
pub fn decisions(pending: &Value) -> Vec<Decision> {
    let receipts = pending
        .as_array()
        .or_else(|| pending["requests"].as_array())
        .or_else(|| pending["decisions"].as_array())
        .map_or(std::slice::from_ref(pending), Vec::as_slice);
    receipts.iter().filter_map(open_decision).collect()
}

fn open_decision(receipt: &Value) -> Option<Decision> {
    if receipt["waiting"] == false {
        return None;
    }
    let id = receipt["request_id"].as_str()?;
    let answers = receipt["answers"].as_array().map_or(&[][..], Vec::as_slice);
    let mut questions = Vec::new();
    for item in receipt["questions"].as_array()? {
        if answers.iter().any(|a| a["header"] == item["header"]) {
            continue;
        }
        let mut options = Vec::new();
        let mut descriptions = BTreeMap::new();
        for choice in item["options"].as_array()? {
            let label = choice["label"].as_str()?;
            if let Some(text) = choice["description"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                descriptions.insert(label.to_owned(), text.to_owned());
            }
            options.push(label.to_owned());
        }
        questions.push(Question {
            header: item["header"].as_str()?.to_owned(),
            text: item["question"].as_str()?.to_owned(),
            options,
            descriptions,
            multiple: item["multiSelect"] == true,
            // The shared protocol accepts "other" on every question.
            free_text: true,
        });
    }
    (!questions.is_empty()).then(|| Decision {
        id: id.to_owned(),
        questions,
    })
}

/// Both slices follow the displayed question order. Blank rows stay open.
/// Free text counts as one choice, so only multi-select permits it alongside labels.
pub fn answer(decision: &Decision, selections: &[Vec<String>], notes: &[String]) -> Result<Value> {
    ensure!(
        selections.len().max(notes.len()) <= decision.questions.len(),
        "Too many answers for this decision."
    );
    let mut questions = Vec::new();
    let mut answers = Vec::new();
    for (index, question) in decision.questions.iter().enumerate() {
        let selected = selections.get(index).map_or(&[][..], Vec::as_slice);
        let other = notes.get(index).filter(|text| !text.trim().is_empty());
        if selected.is_empty() && other.is_none() {
            continue;
        }
        ensure!(
            question.free_text || other.is_none(),
            "Choose a listed option for {}.",
            question.header
        );
        let options: Vec<_> = question
            .options
            .iter()
            .map(|label| json!({"label": label}))
            .collect();
        questions.push(json!({
            "header": question.header, "question": question.text,
            "multiSelect": question.multiple, "options": options
        }));
        answers.push(json!({"header": question.header, "selected": selected, "other": other}));
    }
    ensure!(!answers.is_empty(), "Answer at least one question.");
    // Validate just the submitted rows. Both backends merge by header and
    // reject conflicting answers against their current stored receipt.
    let answers =
        workflow::decision::validate_answers(&Value::Array(questions), &Value::Array(answers))?;
    Ok(json!({"request_id": decision.id, "answers": answers}))
}
