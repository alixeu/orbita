//! Only the bundled catalog can select fields. Never evaluate a user-supplied path.
use super::*;
use crate::workflow::semantics::{self, Action, Operator, Source, Stage, Tool};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Matcher {
    mode: Mode,
    conditions: Vec<Condition>,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    All,
    Any,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    field: String,
    op: Operator,
    value: Value,
}

pub(crate) fn trigger(item: &Value, event: &str) -> Result<(&'static Tool, Stage)> {
    let stage = match event {
        "before_tool" => Stage::Before,
        "after_tool" => Stage::After,
        _ => bail!("Expected tool boundary"),
    };
    let catalog = semantics::catalog()?;
    let tool = catalog
        .get(crate::string(item, "tool")?)
        .context("Unregistered hook trigger")?;
    ensure!(tool.triggers.contains(&stage), "Unsupported hook timing");
    if item["handler"] == "tool:thread_send" {
        ensure!(
            catalog.get("thread_send").and_then(|t| t.action) == Some(Action::ThreadSend),
            "Unavailable hook action"
        );
    }
    Ok((tool, stage))
}

pub(crate) fn validate(item: &Value, event: &str) -> Result<()> {
    trigger(item, event)?;
    miss(item, event, &Value::Null, &Value::Null)?;
    Ok(())
}

fn receipt(context: &Value, tool: &Tool) -> Value {
    // A failed request can include attempted values, never a successful
    // business receipt, even when the envelope contains matching IDs.
    if outcome(context)["status"] != "succeeded" {
        return Value::Null;
    }
    let details = &context["tool_result"]["details"];
    let workflow = &details["workflow"];
    let operation = &details["operation"];
    let Some(call) = crate::nonempty_text(&context["tool_call_id"]) else {
        return Value::Null;
    };
    let reservation;
    let raw = if workflow["name"] == tool.id && workflow["call_id"] == call {
        &workflow["result"]
    } else if tool.id == "delegate_task"
        && operation["name"] == tool.id
        && operation["call_id"] == call
        && details["dispatch"] == true
        && operation["args"].is_object()
        && operation["args"] == context["tool_args"]
        && operation["delegation"]["task_id"].is_string()
    {
        // Reservations::accept verified the compact Pi echo. Restore the
        // host's staging flags from the effective (possibly mandatory) mode.
        let staged = &operation["delegation"];
        reservation = crate::patch(
            staged,
            json!({
                "status":"staged", "recorded":false, "should_yield":staged["mode"] == "wait"
            }),
        );
        &reservation
    } else if operation["name"] == tool.id && operation["call_id"] == call {
        &operation["result"]
    } else {
        return Value::Null;
    };
    project(&tool.receipts, raw)
}

pub(crate) fn project(fields: &semantics::Fields, raw: &Value) -> Value {
    let mut result = json!({});
    for (key, field) in fields {
        if let Some(value) = field.reference(&raw[key]) {
            result[key] = value.clone();
        }
    }
    result
}

pub(crate) fn evidence(name: &str, event: &str, status: &str, context: &Value) -> Result<String> {
    let projected = if event == "after_tool" {
        semantics::catalog()?
            .get(name)
            .map_or(Value::Null, |tool| receipt(context, tool))
    } else {
        Value::Null
    };
    Ok(evidence_from_receipt(name, status, context, &projected))
}

pub(crate) fn evidence_from_receipt(
    name: &str,
    status: &str,
    context: &Value,
    projected: &Value,
) -> String {
    let mut args = context["tool_args"].clone();
    if let Some(object) = args.as_object_mut() {
        object.remove("token");
    }
    canonical_digest(&json!([
        name,
        status,
        context["parent_tool_call_id"],
        args,
        projected
    ]))
}

/// Bind the host's matcher-visible directory without persisting its path.
/// The inner digest alone identifies evidence from older hosts.
pub(crate) fn evidence_with_cwd(evidence: &str, cwd: Option<&str>) -> String {
    canonical_digest(&json!([evidence, cwd]))
}

fn outcome(context: &Value) -> Value {
    let failed = context["status"] == "failed"
        || context["tool_error"] == true
        || context["tool_result"]["isError"] == true;
    if !context["tool_result"].is_object() && !failed && context["status"] != "cancelled" {
        return Value::Null;
    }
    json!({"status":if context["status"]=="cancelled" {"cancelled"} else if failed {"failed"} else {"succeeded"}})
}

pub(crate) fn miss(
    item: &Value,
    event: &str,
    context: &Value,
    fields: &Value,
) -> Result<Option<String>> {
    let Some(raw) = item.get("matcher") else {
        return Ok(None);
    };
    let (tool, stage) = trigger(item, event)?;
    let matcher: Matcher = serde_json::from_value(raw.clone())?;
    ensure!(
        (1..=16).contains(&matcher.conditions.len()),
        "Expected 1 to 16 hook conditions"
    );
    let outcome = outcome(context);
    let data = receipt(context, tool);
    let mut hits = 0;
    for (i, condition) in matcher.conditions.iter().enumerate() {
        let (source, key) = condition
            .field
            .split_once('.')
            .context("Expected a catalog field")?;
        let source: Source = serde_json::from_value(json!(source))?;
        let field = tool
            .field(stage, source, key)
            .context("Unknown or unavailable hook field")?;
        let actual = match source {
            Source::Input => &context["tool_args"][key],
            Source::Context => &fields[key],
            Source::Outcome => &outcome[key],
            Source::Receipt => &data[key],
        };
        if field
            .matches(actual, condition.op, &condition.value)
            .with_context(|| format!("Invalid condition {}", i + 1))?
        {
            hits += 1;
        }
    }
    let count = matcher.conditions.len();
    let matched = match matcher.mode {
        Mode::All => hits == count,
        Mode::Any => hits > 0,
    };
    Ok((!matched).then(|| format!("{hits} of {count} conditions matched")))
}

pub(crate) fn forwarded(item: &Value, event: &str, context: &Value) -> Result<Value> {
    let (tool, stage) = trigger(item, event)?;
    ensure!(
        stage == Stage::After && context["tool_result"].is_object(),
        "Missing tool result"
    );
    Ok(result_fields(context, tool))
}

fn result_fields(context: &Value, tool: &Tool) -> Value {
    let mut data = receipt(context, tool);
    if data.is_null() {
        data = json!({});
    }
    json!({"outcome":outcome(context),"receipt":data})
}

/// Keep private tool arguments and result bodies out of the child recording.
pub(crate) fn fork_fields(tool: &Tool, event: &str, context: &Value) -> Value {
    let mut fields = if event == "after_tool" {
        result_fields(context, tool)
    } else {
        json!({})
    };
    fields["input"] = project(&tool.inputs, &context["tool_args"]);
    fields
}
