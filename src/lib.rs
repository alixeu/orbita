pub mod brainstorming;
pub mod engine;
pub mod export;
pub mod github;
pub mod github_editor;
mod interaction;
pub mod operations;
pub mod orchestration;
pub mod pi;
pub mod process;
pub mod progress;
mod runtime;
mod scheduling;
pub mod settings;
pub mod state;
pub mod store;
mod task_summary;
mod telegram;
#[cfg(test)]
mod test_support;
pub mod usage;
pub mod workflow;
pub mod workspace;

pub use runtime::{Channel, Runtime};

use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use regex::Regex;
use serde_json::Value;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub(crate) fn lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn valid_id(text: &str) -> bool {
    text.len() == 32 && lower_hex(text)
}

/// Update a JSON object while retaining explicit nulls used by the state database.
pub fn patch(base: &Value, fields: Value) -> Value {
    let mut result = base.as_object().cloned().unwrap_or_default();
    if let Value::Object(fields) = fields {
        result.extend(fields);
    }
    Value::Object(result)
}

pub fn string<'a>(object: &'a Value, key: &str) -> Result<&'a str> {
    object[key]
        .as_str()
        .with_context(|| format!("Expected text in {key}."))
}

/// Optional arrays contribute no entries when the field is absent or not an array.
pub(crate) fn array_items(value: &Value) -> std::slice::Iter<'_, Value> {
    value.as_array().map_or(&[][..], Vec::as_slice).iter()
}

pub(crate) fn nonempty_text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

pub(crate) fn positive_id(value: &Value) -> Option<i64> {
    value.as_i64().filter(|&id| id > 0)
}

pub fn strings(value: &Value) -> Result<Vec<String>> {
    Ok(serde_json::from_value(value.clone())?)
}

pub fn tail(text: &str, limit: usize) -> &str {
    let start = text
        .char_indices()
        .rev()
        .nth(limit)
        .map_or(0, |(i, c)| i + c.len_utf8());
    &text[start..]
}

pub fn redact(text: &str) -> String {
    static AUTH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(authorization:\s*(?:bearer|token)\s+)\S+").unwrap());
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:(?:bot)?[0-9]+:[A-Za-z0-9_-]{25,}|(?:gh[pousr]_|github_pat_|sk-)[A-Za-z0-9_-]{12,})").unwrap()
    });
    TOKENS
        .replace_all(&AUTH.replace_all(text, "${1}[redacted]"), "[redacted]")
        .into_owned()
}
