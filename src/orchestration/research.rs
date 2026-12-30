//! Research reports, follow-up questions and validated assignment batches.
use super::delegation::target_role;
use crate::{redact, string};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

pub(crate) fn body<'a>(value: &'a Value, label: &str) -> Result<&'a str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .with_context(|| format!("Expected nonempty text in {label}."))
}
pub(crate) fn is_consult(context: &Value) -> bool {
    context["untrusted_prior_analysis"]["result"]["status"] == "consult"
}
pub(crate) fn probe_key(question: &str) -> String {
    // Preserve case, numbers and internal punctuation in identifiers and expressions.
    question
        .trim_end()
        .trim_end_matches(['?', '？', '。'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

// Historical assignments may predate display titles. Read them without
// changing the saved JSON or its authenticated digest.
pub(crate) fn display_title(job: &Value) -> &str {
    job["title"]
        .as_str()
        .or_else(|| job["role"].as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Researcher")
}

pub(crate) fn assignment_key(job: &Value) -> String {
    let mut key = json!([
        probe_key(job["detail"].as_str().unwrap_or_default()),
        job["role"],
        job["independent"] == true,
        job["reason"]
    ]);
    // Match host reservations without rewriting authenticated assignments.
    if let Some(references) = job.get("references")
        && !matches!(references, Value::Array(items) if items.is_empty())
    {
        key.as_array_mut().unwrap().push(references.clone());
    }
    super::records::canonical_digest(&key)
}

pub(crate) fn probe_targets(context: &Value) -> &[Value] {
    context["available_analysts"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}
#[derive(serde::Deserialize, Serialize)]
pub(crate) struct Contribution {
    pub(crate) role: String,
    pub(crate) result: Value,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub(crate) dialogue: Value,
}
pub(crate) fn clean(value: Value) -> Value {
    match value {
        Value::String(text) => json!(redact(&text).replace("\r\n", "\n").replace('\r', "\n")),
        Value::Array(values) => Value::Array(values.into_iter().map(clean).collect()),
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(key, value)| {
                    // Check receipts must still match the original document bytes.
                    let value = match (key.as_str(), value) {
                        ("quote", Value::String(s)) => json!(redact(&s)),
                        (_, other) => clean(other),
                    };
                    (key, value)
                })
                .collect(),
        ),
        _ => value,
    }
}
pub(crate) fn preview(text: &str) -> &str {
    &text[..text.floor_char_boundary(120)]
}

pub(crate) fn validate(result: &Value, context: &Value) -> Result<()> {
    let status = string(result, "status")?;
    let allowed: &[&str] = match status {
        "probe" => &["status", "summary", "target", "question"],
        "frame" => &["status", "summary", "analysts"],
        _ => anyhow::bail!("Expected a research assignment or follow-up."),
    };
    ensure!(
        result
            .as_object()
            .is_some_and(|obj| obj.keys().all(|k| allowed.contains(&k.as_str()))),
        "Unexpected research result field."
    );
    body(&result["summary"], "summary")?;
    if status == "probe" {
        body(&result["question"], "question")?;
        target_role(context, &result["target"]).context("Missing follow-up assignment role.")?;
        let targets = probe_targets(context);
        ensure!(
            !targets.is_empty(),
            "No research follow-up is available. Summarize the open question instead."
        );
        ensure!(
            targets.contains(&result["target"]),
            "Choose an existing analyst for follow-up."
        );
        return Ok(());
    }
    let entries = result["analysts"].as_array().context("Missing analysts.")?;
    ensure!(!entries.is_empty(), "Expected research assignments.");
    for entry in entries {
        if let Some(reason) = entry.get("reason") {
            body(reason, "reason")?;
        }
        ensure!(
            entry.get("independent").is_none_or(|v| v.is_boolean()),
            "analyst independent must be a boolean."
        );
        ensure!(
            entry.get("review").is_none_or(Value::is_boolean),
            "review must be a boolean."
        );
        ensure!(
            entry.get("assignment_generation").is_none_or(Value::is_u64),
            "Invalid assignment generation."
        );
        string(entry, "role")?;
        ensure!(
            entry
                .get("cancelled")
                .is_none_or(|v| v.is_boolean() && entry["assignment_generation"].is_u64()),
            "A cancellation requires a saved assignment generation."
        );
        super::delegation::validate_workflow_assignment(context, entry)?;
        ensure!(
            entry.as_object().is_some_and(|o| o.keys().all(|k| matches!(
                k.as_str(),
                "workflow_role"
                    | "references"
                    | "cancelled"
                    | "delegation"
                    | "title"
                    | "detail"
                    | "role"
                    | "reason"
                    | "independent"
                    | "review"
                    | "assignment_generation"
            ))),
            "Unexpected research assignment field."
        );
        if let Some(value) = entry.get("title") {
            let title = body(value, "title")?;
            ensure!(
                !title.chars().any(char::is_control),
                "Titles must fit on one line."
            );
        }
        body(&entry["detail"], "detail")?;
    }
    Ok(())
}

#[test]
fn assignment_identity_distinguishes_new_research() {
    let job = json!({"detail":"Check parser?", "role":"reader"});
    let key = assignment_key(&job);
    assert_eq!(
        key,
        assignment_key(&crate::patch(&job, json!({"references":[]})))
    );
    for change in [
        json!({"references":[{"path":"parser.rs"}]}),
        json!({"detail":"Check printer?"}),
        json!({"role":"critic"}),
        json!({"independent":true}),
        json!({"reason":"Recheck after the parser update"}),
    ] {
        assert_ne!(key, assignment_key(&crate::patch(&job, change)));
    }
}
