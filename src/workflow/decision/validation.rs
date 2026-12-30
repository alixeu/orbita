//! Shared question and answer format for chat and task decisions.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Question {
    header: String,
    question: String,
    #[serde(default)]
    multi_select: bool,
    options: Vec<Choice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    label: String,
    #[serde(default, rename = "description")]
    _description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    header: String,
    #[serde(default)]
    selected: Vec<String>,
    other: Option<String>,
}

fn questions_from(value: &Value) -> Result<Vec<Question>> {
    let questions: Vec<Question> = serde_json::from_value(value.clone())
        .context("Expected questions with header, question, multiSelect and options.")?;
    ensure!(!questions.is_empty(), "At least one question is required.");
    let mut headers = BTreeSet::new();
    for question in &questions {
        let header = question.header.trim();
        ensure!(
            !header.is_empty() && headers.insert(header),
            "Empty or duplicate question header {header:?}."
        );
        ensure!(
            !question.question.trim().is_empty(),
            "Missing question for {header}."
        );
        ensure!(
            !question.options.is_empty(),
            "Missing options for {header}."
        );
        let mut labels = BTreeSet::new();
        for choice in &question.options {
            let label = choice.label.trim();
            ensure!(
                !label.is_empty() && labels.insert(label),
                "Empty or duplicate option {label:?} for {header}."
            );
        }
    }
    Ok(questions)
}

/// Validate an ordered array of questions. Headers and option labels identify answers.
pub fn validate_questions(questions: &Value) -> Result<()> {
    questions_from(questions).map(|_| ())
}

// Compare stored and incoming questions without rewriting either receipt.
pub(super) fn same_questions(previous: &Value, incoming: &Value) -> bool {
    fn single_select_default(mut questions: Value) -> Value {
        if let Some(items) = questions.as_array_mut() {
            for item in items {
                if let Some(fields) = item.as_object_mut()
                    && fields.get("multiSelect") == Some(&Value::Bool(false))
                {
                    fields.remove("multiSelect");
                }
            }
        }
        questions
    }
    previous == incoming
        || single_select_default(previous.clone()) == single_select_default(incoming.clone())
}

/// Require a complete answer array and return actual labels in question and option order.
pub fn validate_answers(questions: &Value, answers: &Value) -> Result<Value> {
    let merged = merge_answers(questions, &json!([]), answers)?;
    ensure!(
        merged.as_array().map(Vec::len) == questions.as_array().map(Vec::len),
        "Missing answers."
    );
    Ok(merged)
}

fn normalize(question: &Question, answer: Answer) -> Result<Value> {
    let header = &question.header;
    let mut labels: BTreeSet<_> = answer.selected.iter().collect();
    ensure!(
        labels.len() == answer.selected.len(),
        "Duplicate selection for {header}."
    );
    let selected: Vec<_> = question
        .options
        .iter()
        .filter_map(|opt| labels.remove(&opt.label).then_some(&opt.label))
        .collect();
    ensure!(
        labels.is_empty(),
        "Unknown selection for {header}. Use option labels, not letters or indices."
    );
    let other = answer
        .other
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let count = selected.len() + usize::from(other.is_some());
    ensure!(
        count > 0 && (question.multi_select || count == 1),
        "Invalid selection count for {header}."
    );
    Ok(json!({"header":header, "selected":selected, "other":other}))
}

/// Merge a nonempty batch without allowing a second channel to overwrite an answer.
pub(crate) fn merge_answers(questions: &Value, previous: &Value, answers: &Value) -> Result<Value> {
    let questions = questions_from(questions)?;
    let incoming: Vec<Answer> =
        serde_json::from_value(answers.clone()).context("Expected an answers array.")?;
    ensure!(!incoming.is_empty(), "At least one answer is required.");
    let mut by_header = BTreeMap::new();
    for answer in incoming {
        ensure!(
            by_header.insert(answer.header.clone(), answer).is_none(),
            "Duplicate answer header."
        );
    }
    let mut merged = Vec::new();
    for question in &questions {
        let old = previous
            .as_array()
            .context("Invalid saved decision.")?
            .iter()
            .find(|a| a["header"] == question.header);
        if let Some(answer) = by_header.remove(&question.header) {
            let value = normalize(question, answer)?;
            ensure!(
                old.is_none_or(|prior| prior == &value),
                "Conflicting answer for {}.",
                question.header
            );
            merged.push(value);
        } else if let Some(value) = old {
            merged.push(value.clone());
        }
    }
    ensure!(by_header.is_empty(), "Unknown answer header.");
    Ok(Value::Array(merged))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn questions() -> Value {
        json!([
            {"header":"数据库","question":"使用哪种数据库？","multiSelect":false,"options":[{"label":"MySQL（推荐）","description":"生态成熟"},{"label":"SQLite"}]},
            {"header":"首版范围","question":"覆盖哪些场景？","multiSelect":true,"options":[{"label":"离线"},{"label":"同步"}]}
        ])
    }

    #[test]
    fn normalizes_in_display_order_with_explicit_other() -> Result<()> {
        let answers = json!([
            {"header":"首版范围","selected":["同步","离线"],"other":"  导出  "},
            {"header":"数据库","other":"PostgreSQL"}
        ]);
        let normalized = validate_answers(&questions(), &answers)?;
        assert_eq!(
            normalized,
            json!([
                {"header":"数据库","selected":[],"other":"PostgreSQL"},
                {"header":"首版范围","selected":["离线","同步"],"other":"导出"}
            ])
        );
        assert_eq!(validate_answers(&questions(), &normalized)?, normalized);
        Ok(())
    }

    #[test]
    fn replay_only_defaults_single_selection() {
        let original = questions();
        let mut omitted = original.clone();
        omitted[0].as_object_mut().unwrap().remove("multiSelect");
        for (path, value) in [
            ("/0/question", json!("Different question?")),
            ("/0/options/0/label", json!("Different option")),
            ("/0/options/0/description", json!("Different description")),
            ("/0/multiSelect", json!(true)),
            ("/0/multiSelect", Value::Null),
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(!same_questions(&changed, &omitted));
        }
    }

    #[test]
    fn rejects_ambiguous_questions_and_invalid_answers() {
        let q = questions();
        for invalid in [
            json!([]),
            json!([q[0], q[0]]),
            json!([{"header":"x","question":"?","options":[]}]),
            json!([{"header":"x","question":"?","options":[{"label":"a"},{"label":"a "}]}]),
        ] {
            assert!(validate_questions(&invalid).is_err());
        }
        for answer in [
            json!({"header":"数据库","selected":["A"]}),
            json!({"header":"数据库","selected":["SQLite","MySQL（推荐）"]}),
            json!({"header":"数据库","selected":["SQLite"],"other":"test"}),
            json!({"header":"数据库","other":" "}),
            json!({"header":"首版范围","selected":["同步","同步"]}),
            json!({"header":"其他","other":"x"}),
        ] {
            assert!(merge_answers(&q, &json!([]), &json!([answer])).is_err());
        }
        let one = json!({"header":"数据库","selected":["SQLite"]});
        assert!(validate_answers(&q, &json!([one])).is_err());
        assert!(merge_answers(&q, &json!([]), &json!([one, one])).is_err());
        assert!(merge_answers(&q, &json!([]), &json!([])).is_err());
    }
}
