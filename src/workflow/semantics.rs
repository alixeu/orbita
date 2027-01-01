//! Shared Hook vocabulary. Descriptions never authorize dispatch or identify a principal.
use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod load;
#[cfg(test)]
mod tests;

pub type Catalog = BTreeMap<String, Tool>;
pub type Fields = BTreeMap<String, Field>;

/// Metadata for the built-in local notification adapter, eligible only as an action.
#[derive(Debug, Serialize)]
pub struct Notification {
    pub id: &'static str,
    pub label: &'static str,
    pub target: Value,
    pub host_events: &'static [&'static str],
    pub receipt_states: &'static [&'static str],
    pub script_sha256: String,
}

pub fn local_notification() -> &'static Notification {
    use sha2::{Digest, Sha256};
    static ADAPTER: LazyLock<Notification> = LazyLock::new(|| Notification {
        id: "notify_local",
        label: "写入本地通知记录",
        target: json!({"type":"string","enum":["local"]}),
        host_events: &[
            "before_workflow",
            "after_workflow",
            "before_agent",
            "after_agent",
            "before_tool",
            "after_tool",
        ],
        receipt_states: &["reserved", "delivered", "failed", "timeout", "cancelled"],
        script_sha256: format!(
            "{:x}",
            Sha256::digest(super::lifecycle::external::SCRIPT.as_bytes())
        ),
    });
    &ADAPTER
}

/// Uses only the bundled catalog. Offline editors and live runtimes see the same contract.
pub fn catalog() -> Result<&'static Catalog> {
    static DATA: LazyLock<Result<Catalog>> =
        LazyLock::new(|| load::parse(include_str!("../../assets/tool-semantics.yaml")));
    DATA.as_ref()
        .map_err(|e| anyhow::anyhow!("Invalid tool catalog: {e:#}"))
}

impl crate::Runtime {
    pub fn tool_semantics(&self) -> Result<&'static Catalog> {
        catalog()
    }
}

macro_rules! vocabulary {
    ($($name:ident { $($item:ident),+ $(,)? })+) => {$(
        #[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($item),+ }
    )+};
}

vocabulary! {
    Provider { Pi, Orbita }
    Effect { FilesystemRead, FilesystemWrite, LocalProcess, ReserveTask, WorkflowRead, CancelSubtree, MailboxWrite, DecisionRequest, ReplacePlan, LocalNotification }
    Stage { Before, After }
    Source { Context, Input, Outcome, Receipt }
    Action { ThreadSend, NotifyLocal }
    Editor { Path, Number, Toggle, List, Text, Role, Session, Task, Identifier, Message, Choice, ReadOnly }
    Operator { Equals, NotEquals, Contains, StartsWith, EndsWith, LessThan, GreaterThan }
}

#[derive(Debug, Serialize)]
pub struct Tool {
    pub id: String,
    pub source: Provider,
    pub label: String,
    pub description: String,
    pub effect: Effect,
    pub triggers: Vec<Stage>,
    /// Candidate adapter only. The host must still authorize every invocation.
    pub action: Option<Action>,
    pub parameters: Value,
    pub inputs: Fields,
    pub receipts: Fields,
}

#[derive(Debug, Serialize)]
pub struct Field {
    pub label: String,
    pub source: Source,
    pub editor: Editor,
    pub required: bool,
    pub schema: Value,
    pub sensitive: bool,
}

impl Tool {
    /// No event field can resolve through another tool's future action result.
    pub fn fields(&self, stage: Stage, source: Source) -> Option<&Fields> {
        if !self.triggers.contains(&stage) {
            return None;
        }
        match (stage, source) {
            (_, Source::Context) => Some(&load::CONTEXT),
            (_, Source::Input) => Some(&self.inputs),
            (Stage::After, Source::Outcome) => Some(&load::OUTCOME),
            (Stage::After, Source::Receipt) => Some(&self.receipts),
            _ => None,
        }
    }

    pub fn field(&self, stage: Stage, source: Source, key: &str) -> Option<&Field> {
        self.fields(stage, source)?.get(key)
    }
}

impl Field {
    /// Only mixed identifiers need an explicit choice between text and a number.
    pub fn has_integer_alternative(&self) -> bool {
        self.schema["type"].as_array().is_some_and(|types| {
            types.iter().any(|t| t == "integer") && types.iter().any(|t| t == "string")
        })
    }

    pub fn integer_alternative(&self, text: &str) -> Option<Value> {
        if !self.has_integer_alternative() {
            return None;
        }
        let value = Value::Number(text.parse().ok()?);
        self.accepts(&value).then_some(value)
    }

    pub fn operators(&self) -> &'static [Operator] {
        use Operator::*;
        if self.sensitive {
            return &[];
        }
        match self.schema["type"].as_str() {
            Some("integer" | "number") if self.editor == Editor::Number => {
                &[Equals, NotEquals, LessThan, GreaterThan]
            }
            Some("string") if self.editor == Editor::Path => {
                &[Equals, NotEquals, Contains, StartsWith, EndsWith]
            }
            _ => &[Equals, NotEquals],
        }
    }

    /// Reject unknown states and missing/invalid values even for negative comparisons.
    fn accepts(&self, value: &Value) -> bool {
        if self.sensitive
            || self.schema["enum"]
                .as_array()
                .is_some_and(|a| !a.contains(value))
        {
            return false;
        }
        let ty = &self.schema["type"];
        let allows =
            |name: &str| ty == name || ty.as_array().is_some_and(|a| a.iter().any(|t| t == name));
        match value {
            Value::String(s) => {
                allows("string")
                    && !s.trim().is_empty()
                    && s.len() <= 4096
                    && !s.chars().any(char::is_control)
                    && crate::redact(s) == *s
                    && s.chars().count() as u64 <= self.schema["maxLength"].as_u64().unwrap_or(4096)
                    && s.chars().count() as u64 >= self.schema["minLength"].as_u64().unwrap_or(1)
            }
            Value::Bool(_) => allows("boolean"),
            Value::Number(n) => {
                (allows("number") || (allows("integer") && (n.is_i64() || n.is_u64())))
                    && n.as_f64().is_some_and(|v| {
                        v >= self.schema["minimum"].as_f64().unwrap_or(f64::NEG_INFINITY)
                            && v <= self.schema["maximum"].as_f64().unwrap_or(f64::INFINITY)
                    })
            }
            _ => false,
        }
    }

    pub fn reference<'a>(&self, value: &'a Value) -> Option<&'a Value> {
        self.accepts(value).then_some(value)
    }

    pub fn matches(&self, actual: &Value, op: Operator, expected: &Value) -> Result<bool> {
        ensure!(
            self.operators().contains(&op) && self.accepts(expected),
            "Invalid comparison for this field."
        );
        if !self.accepts(actual)
            || std::mem::discriminant(actual) != std::mem::discriminant(expected)
        {
            return Ok(false);
        }
        let a = actual.as_str().unwrap_or_default();
        let b = expected.as_str().unwrap_or_default();
        Ok(match op {
            Operator::Equals => actual == expected,
            Operator::NotEquals => actual != expected,
            Operator::Contains => a.contains(b),
            Operator::StartsWith => a.starts_with(b),
            Operator::EndsWith => a.ends_with(b),
            Operator::LessThan => actual.as_f64() < expected.as_f64(),
            Operator::GreaterThan => actual.as_f64() > expected.as_f64(),
        })
    }
}
