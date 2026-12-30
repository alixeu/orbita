//! Display names are derived from the frozen task. Never use them as addresses or model IDs.
use crate::pi::sessions::display_text;
use serde_json::Value;

pub(crate) fn definition(data: &Value) -> &Value {
    let snapshot = &data["agent_workflow"];
    if data["agent_workflow_digest"] != snapshot["digest"] || !snapshot["digest"].is_string() {
        return &Value::Null;
    }
    crate::workflow::config::definition(snapshot).unwrap_or(&Value::Null)
}

pub(crate) fn text(value: &str) -> String {
    super::one_line(&display_text(value))
        .chars()
        .take(80)
        .collect()
}

pub(crate) fn role<'a>(definition: &'a Value, id: &Value) -> Option<&'a str> {
    let (id, spec) = definition["roles"]
        .as_object()?
        .get_key_value(id.as_str()?)?;
    Some(spec["name"].as_str().unwrap_or(id))
}

fn task_role<'a>(definition: &'a Value, data: &Value) -> &'a str {
    // A null binding is a deliberate delegation to a general assistant.
    let id = data
        .get("workflow_role")
        .or_else(|| data.get("implementation_role"))
        .unwrap_or(&definition["entry"]);
    role(definition, id).unwrap_or("任务")
}

pub(crate) fn task(definition: &Value, data: &Value) -> String {
    let label = text(task_role(definition, data));
    match definition["name"].as_str().map(text) {
        Some(name) if name != label => format!("{name} · {label}"),
        _ => label,
    }
}

pub(crate) fn assignment_role<'a>(definition: &'a Value, assignment: &Value) -> Option<&'a str> {
    role(
        definition,
        assignment
            .get("workflow_role")
            .unwrap_or(&assignment["role"]),
    )
}

pub(crate) fn delegate(role: Option<&str>, title: &str) -> String {
    let name = text(role.unwrap_or("会话"));
    let title = text(title);
    if title.is_empty() || name == title {
        name
    } else {
        format!("{name} · {title}")
    }
}
