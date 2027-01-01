//! Additional Pi tools for an explicitly selected workflow. Delegation and plan
//! updates still require Pi's normal, verified tool receipts.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::{decision, roles, threads};
use crate::{Runtime, orchestration::tools::tool, store::Task};

// Pi emits the original arguments before validating them. The extension sees
// typed values. Match in that direction only, using the registered tool schema.
pub(crate) fn arguments_match(raw: &Value, actual: &Value, schema: &Value) -> bool {
    if raw == actual {
        return true;
    }
    match schema["type"].as_str() {
        Some("object") => {
            let (Some(raw), Some(actual)) = (raw.as_object(), actual.as_object()) else {
                return false;
            };
            actual.keys().all(|key| raw.contains_key(key))
                && raw.iter().all(|(key, value)| {
                    let field = &schema["properties"][key];
                    match actual.get(key) {
                        Some(arg) => arguments_match(value, arg, field),
                        None => {
                            value.is_null()
                                && field.is_object()
                                && !crate::array_items(&schema["required"]).any(|k| k == key)
                        }
                    }
                })
        }
        Some("array") => {
            let raw = raw
                .as_array()
                .map_or(std::slice::from_ref(raw), Vec::as_slice);
            actual.as_array().is_some_and(|args| {
                raw.len() == args.len()
                    && raw
                        .iter()
                        .zip(args)
                        .all(|(v, a)| arguments_match(v, a, &schema["items"]))
            })
        }
        Some("integer") => raw
            .as_str()
            .and_then(|n| n.trim().parse::<i64>().ok())
            .is_some_and(|n| actual == n),
        Some("boolean") => actual.as_bool().is_some_and(|b| {
            raw == i64::from(b)
                || raw == if b { "1" } else { "0" }
                || raw
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(if b { "true" } else { "false" }))
        }),
        Some("string") => match raw {
            Value::Bool(true) => actual == "true",
            Value::Bool(false) => actual == "false",
            Value::Number(n) => actual.as_str().is_some_and(|s| s == n.to_string()),
            _ => false,
        },
        _ => false,
    }
}

pub fn schemas(task: &Task) -> Vec<Value> {
    if super::task_definition(task).is_err() {
        return vec![];
    }
    extra_schemas()
}

pub(super) fn extra_schemas() -> Vec<Value> {
    let text = json!({"type":"string","minLength":1});
    let offset = json!({"type":"integer","minimum":0});
    let limit = json!({"type":"integer","minimum":1,"maximum":100});
    let question = json!({"type":"object","additionalProperties":false,
        "required":["header","question","options"],
        "properties":{"header":text,"question":text,"multiSelect":{"type":"boolean"},
        "options":{"type":"array","minItems":1,"items":{"type":"object","additionalProperties":false,
            "properties":{"label":text,"description":text},"required":["label"]}}}});
    vec![
        tool(
            "orchestrator_capabilities",
            "Discover available roles, models, collaboration tools and delegation.",
            json!({}),
            &[],
        ),
        tool(
            "task_status",
            "Inspect a task, waiting reason, children and result. Use the task_id from delegation.",
            json!({"task_id":text}),
            &["task_id"],
        ),
        tool(
            "task_cancel",
            "Cancel a delegated task and its descendants using the delegated task_id.",
            json!({"task_id":text,"reason":text}),
            &["task_id", "reason"],
        ),
        tool(
            "thread_list",
            "Find threads across this workflow by task, role or keyword. Refresh after startup to get Pi session IDs as thread_id. Keep task_id for queue operations.",
            json!({"task_id":text,"role":text,"query":text,"offset":offset,"limit":limit}),
            &[],
        ),
        tool(
            "thread_read",
            "Read messages, todos or result by thread ID, root or parent. Use next_offset and version to page.",
            json!({"thread_id":text,"view":{"type":"string","enum":["messages","todos","result"]},"message_id":{"type":["integer","string"]},"offset":offset,"limit":limit,"version":{"type":["integer","string"]}}),
            &["thread_id", "view"],
        ),
        tool(
            "thread_send",
            "Send progress, a question or an answer to a thread ID, root or parent. Sending never completes a task.",
            json!({"to":text,"message":{"type":"string","minLength":1,"maxLength":2000},"reply_to":{"type":"integer","minimum":1},"result_ref":text,"references":{"type":"array","items":text,"maxItems":16}}),
            &["to", "message"],
        ),
        tool(
            "request_decision",
            "Ask only about consequential choices left open by the user's goal and confirmed answers. If new evidence or changed inputs reopen a choice, explain what changed in the question. Prior answers do not grant approval.",
            json!({"questions":{"type":"array","minItems":1,"items":question}}),
            &["questions"],
        ),
    ]
}

pub fn chat_schemas() -> Vec<Value> {
    chat_schemas_for(&[])
}

pub(crate) fn chat_schemas_for(roles: &[&str]) -> Vec<Value> {
    let mut tools = extra_schemas();
    for schema in &mut tools {
        let field = match schema["name"].as_str() {
            Some("thread_list") => {
                schema["description"] = json!(
                    "Find threads by task, role or keyword within this root chat and its assistants only."
                );
                continue;
            }
            Some("thread_read") => "message_id",
            Some("thread_send") => "reply_to",
            _ => continue,
        };
        schema["parameters"]["properties"][field] = json!({"type":"string","minLength":1});
    }
    tools.push(plan_schema());
    let mut properties = json!({
        "title":{"type":"string","minLength":1,"maxLength":80,
            "pattern":r"^[^\x00-\x1f\x7f-\x9f\u2028\u2029]*[^\s\x00-\x1f\x7f-\x9f][^\x00-\x1f\x7f-\x9f\u2028\u2029]*$",
            "description":"Short single-line display title. Keep the full instructions in task."},
        "task":{"type":"string","minLength":1},
        "mode":{"type":"string","enum":["async","wait","yield"],
            "description":"Use async (default) to continue working. Use wait for an immediate dependency. Use yield on the last delegation when you have no work left. The host ends this turn and resumes with inbox reports. Do not poll."},
        "references":{"type":"array",
            "description":"For a message in this chat supply message_id alone. Include thread_id for another thread in this conversation.",
            "items":{"type":"object","minProperties":1,"additionalProperties":false,
                "properties":{"thread_id":{"type":"string","minLength":1},"message_id":{"type":"string","minLength":1}}}}
    });
    if !roles.is_empty() {
        properties["role"] = json!({
            "type":"string", "enum":roles,
            "description":"Use orchestrator_capabilities to find a team member's role ID. Omit role for a general assistant."
        });
    }
    tools.push(tool(
        "delegate_task",
        "Delegate only work that benefits from a separate assistant. Use the fewest assistants needed. Send independent tasks together in one batch, async first and yield last when idle.",
        properties,
        &["task"],
    ));
    tools
}

// Chat and workflow collaboration share names but have different ID and delegation schemas.
pub(super) fn names() -> Vec<String> {
    chat_schemas()
        .into_iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

pub(super) fn plan_schema() -> Value {
    tool(
        "update_plan",
        "Replace this thread's todo list, with at most one in-progress step.",
        json!({
            "plan":{"type":"array","minItems":1,"maxItems":50,"items":{"type":"object","additionalProperties":false,
            "properties":{"step":{"type":"string","minLength":1,"maxLength":500},"status":{"type":"string","enum":["pending","in_progress","completed"]}},"required":["step","status"]}}
        }),
        &["plan"],
    )
}

pub fn call(
    rt: &Runtime,
    task: &Task,
    run: &str,
    phase: &str,
    context: &Value,
    call: &Value,
) -> Result<Value> {
    let schemas = extra_schemas();
    let tools = schemas
        .iter()
        .filter_map(|schema| schema["name"].as_str())
        .chain(crate::pi::NATIVE_TOOLS)
        .collect::<Vec<_>>();
    call_with_tools(rt, task, run, phase, context, call, &tools)
}

// Include the launcher's phase operations in the capabilities response.
pub(crate) fn call_with_tools(
    rt: &Runtime,
    task: &Task,
    run: &str,
    phase: &str,
    context: &Value,
    call: &Value,
    tools: &[&str],
) -> Result<Value> {
    let definition = super::task_definition(task)?;
    let name = crate::string(call, "name")?;
    let args = &call["args"];
    let schema = extra_schemas()
        .into_iter()
        .find(|s| s["name"] == name)
        .with_context(|| format!("Unknown workflow tool {name:?}."))?;
    let props = &schema["parameters"]["properties"];
    for (key, value) in args.as_object().context("Expected tool arguments.")? {
        let ty = &props[key]["type"];
        ensure!(!ty.is_null(), "Unknown argument {key:?} for {name}.");
        let valid = match ty.as_str() {
            Some("string") => value.as_str().is_some_and(|v| !v.trim().is_empty()),
            Some("integer") => value.as_u64().is_some(),
            Some("array") => value.is_array(),
            _ => value.is_string() || value.is_u64(),
        };
        ensure!(valid, "Invalid {name}.{key}.");
    }
    for key in crate::array_items(&schema["parameters"]["required"]).filter_map(Value::as_str) {
        ensure!(args.get(key).is_some(), "Missing {name}.{key}.");
    }
    match name {
        "orchestrator_capabilities" => {
            let mut models = BTreeSet::from([rt.settings.model.clone()]);
            for agent in rt
                .settings
                .agents()
                .as_object()
                .into_iter()
                .flat_map(|a| a.values())
            {
                if let Some(model) = agent["model"].as_str() {
                    models.insert(model.to_owned());
                }
            }
            let caller = roles::resolve_in(definition, task, phase, context)?;
            let pool = definition["roles"].as_object().context("Missing roles.")?;
            let policy = caller.as_ref().map_or(&Value::Null, |id| &pool[id]);
            let tools = tools
                .iter()
                .copied()
                .filter(|name| super::capabilities::allowed(policy.get("tools"), name))
                .collect::<Vec<_>>();
            let delegation = tools.contains(&"delegate_task").then(|| json!({
                "tool":"delegate_task","role_required":false,"references":true,
                "guidance":"Preferred roles are suggestions. The runtime checks each request. Omit role for a general assistant."
            }));
            let preferred: std::collections::BTreeMap<_, _> =
                crate::array_items(&policy["delegates"])
                    .filter_map(Value::as_str)
                    .enumerate()
                    .map(|(rank, id)| (id, rank))
                    .collect();
            let mut entries = pool.iter().collect::<Vec<_>>();
            if delegation.is_some() {
                entries.sort_by_key(|(id, _)| {
                    let rank = preferred
                        .get(id.as_str())
                        .copied()
                        .unwrap_or(preferred.len());
                    (rank, *id)
                });
            }
            let roles: Vec<_> = entries
                .into_iter()
                .map(|(id, r)| {
                    let mut role = json!({"id":id,"name":r["name"].as_str().unwrap_or(id)});
                    if let Some(description) = r.get("description") {
                        role["description"] = description.clone();
                    }
                    if delegation.is_some() {
                        role["preferred"] = json!(preferred.contains_key(id.as_str()));
                        role["wait_required"] = json!(
                            crate::array_items(&policy["wait_for"]).any(|target| target == id)
                        );
                        if roles::uses_native_search(r) {
                            role["web_search"] = json!(true);
                            role["public_question_only"] = json!(true);
                            role["references"] = json!(false);
                        }
                    }
                    role
                })
                .collect();
            Ok(
                json!({"roles":roles,"role":caller,"models":models,"tools":tools,"source_thread":task.data.get("workflow_source_thread"),"delegation":delegation}),
            )
        }
        "request_decision" => decision::request(rt, task, run, context, call),
        "task_status" | "task_cancel" | "thread_list" | "thread_read" | "thread_send" => {
            threads::call(rt, task, run, phase, context, call)
        }
        _ => bail!("Unknown workflow tool {name:?}."),
    }
}

#[cfg(test)]
mod chat_schema_tests {
    use super::*;

    #[test]
    fn chat_team_only_adds_an_optional_delegation_role() {
        let mut team = chat_schemas_for(&["writer", "analyst"]);
        let delegate = team
            .iter_mut()
            .find(|s| s["name"] == "delegate_task")
            .unwrap();
        let role = delegate["parameters"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("role")
            .unwrap();
        assert_eq!(role["type"], "string");
        assert_eq!(role["enum"], json!(["writer", "analyst"]));
        assert_eq!(team, chat_schemas());
    }

    #[test]
    fn ordinary_chat_delegation_allows_local_messages_and_a_single_line_title() {
        let delegate = chat_schemas()
            .into_iter()
            .find(|schema| schema["name"] == "delegate_task")
            .unwrap();
        let parameters = &delegate["parameters"];
        assert_eq!(parameters["required"], json!(["task"]));
        let locator = &parameters["properties"]["references"]["items"];
        assert!(locator.get("required").is_none());
        assert_eq!(locator["minProperties"], 1);
        assert_eq!(locator["additionalProperties"], false);
        for id in ["message_id", "thread_id"] {
            assert_eq!(
                locator["properties"][id],
                json!({"type":"string","minLength":1})
            );
        }
        let title = &parameters["properties"]["title"];
        assert_eq!(title["type"], "string");
        assert_eq!(title["minLength"], 1);
        assert_eq!(title["maxLength"], 80);
        let pattern = regex::Regex::new(title["pattern"].as_str().unwrap()).unwrap();
        assert!(pattern.is_match("核对日期 🔍"));
        for invalid in ["  ", "a\nb", "a\tb", "a\u{85}b", "a\u{2028}b", "a\u{2029}b"] {
            assert!(!pattern.is_match(invalid));
        }
    }
}
