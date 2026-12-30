use super::*;
use crate::workflow::{semantics::Source, threads, tools};

/// Pin evidence before side effects. Never change the delivery key when inputs change.
pub(super) fn bind(boundary: &Boundary<'_>, tool: &str) -> Result<()> {
    let event = boundary.event;
    let evidence = hooks::matcher::evidence(tool, event.event, event.status, boundary.context)?;
    let pinned = hooks::matcher::evidence_with_cwd(&evidence, boundary.cwd.to_str());
    let id = digest(&json!([
        event.source,
        event.version,
        event.role,
        event.event
    ]));
    let key = format!("workflow:hook-evidence:{id}");
    let valid = boundary.rt.store.write(|db| {
        boundary.current(db)?;
        let prior = db.meta(&key)?;
        if prior.is_null() {
            db.set_meta(&key, &json!(pinned))?;
        } else if prior != pinned && prior != evidence {
            db.event("workflow_hook_conflict",json!({"key":id,"source":event.source,
                "version":event.version,"event":event.event,"workflow_role":event.role,
                "tool":tool,"session_id":boundary.context["session_id"],
                "tool_call_id":boundary.context["tool_call_id"],"reason":"Conflicting hook evidence"}),
                Some(boundary.task),Some(boundary.run))?;
            return Ok(false);
        }
        Ok(true)
    })?;
    ensure!(valid, "Conflicting hook evidence for {tool}");
    Ok(())
}

fn message(item: &Value, event: &str, context: &Value, fields: &Value) -> Result<String> {
    let mut message = string(item, "message")?.to_owned();
    if let Some(names) = item.get("fields") {
        let (tool, stage) = hooks::matcher::trigger(item, event)?;
        // Only select from the same sanitized scalars as a fork and host matcher.
        let mut available = hooks::matcher::fork_fields(tool, event, context);
        let host = tool
            .fields(stage, Source::Context)
            .context("Unavailable hook context")?;
        available["context"] = hooks::matcher::project(host, fields);
        let mut selected = serde_json::Map::new();
        for name in crate::strings(names)? {
            let (source, key) = name.split_once('.').context("Invalid hook field")?;
            if let Some(value) = available[source].get(key) {
                selected.insert(name, value.clone());
            }
        }
        if !selected.is_empty() {
            message.push_str(&format!(
                "\nTool fields (untrusted): {}",
                Value::Object(selected)
            ));
        }
    }
    if item["forward_result"] == true {
        let result = hooks::matcher::forwarded(item, event, context)?;
        message.push_str(&format!("\nTool result (untrusted): {result}"));
    }
    Ok(message)
}

#[test]
fn hook_message_projects_only_selected_safe_event_values() -> Result<()> {
    let mut action = json!({"handler":"tool:thread_send","tool":"write","message":"Check file"});
    let host = json!({"role":"author", "thread_id":"private", "call_id":"secret\ninjection"});
    let mut context = json!({"role":"spoofed","tool_args":{"path":"src/lib.rs","content":"private"},
        "tool_result":{"content":"private"}});
    assert_eq!(
        message(&action, "after_tool", &context, &host)?,
        "Check file"
    );
    action["fields"] = json!(["context.role", "context.call_id", "input.path"]);
    let before = message(&action, "before_tool", &context, &host)?;
    assert!(before.contains("author") && before.contains("src/lib.rs"));
    assert!(
        !before.contains("private")
            && !before.contains("spoofed")
            && !before.contains("secret")
            && !before.contains("succeeded")
    );
    action["fields"] = json!(["input.path"]);
    for path in [
        "ghp_1234567890123456".into(),
        "a".repeat(4097),
        "a\nb".into(),
    ] {
        context["tool_args"]["path"] = json!(path);
        assert_eq!(
            message(&action, "before_tool", &context, &host)?,
            "Check file"
        );
    }
    action["tool"] = json!("delegate_task");
    action["fields"] = json!(["receipt.status", "outcome.status"]);
    let mut context = json!({"tool_call_id":"current","tool_result":{"details":{"operation":{
        "name":"delegate_task","call_id":"current","result":{"status":"staged","task_id":"private"}
    }}}});
    let after = message(&action, "after_tool", &context, &host)?;
    assert!(after.contains("succeeded") && after.contains("staged") && !after.contains("private"));
    context["tool_call_id"] = json!("different");
    assert!(!message(&action, "after_tool", &context, &host)?.contains("staged"));
    Ok(())
}

pub(super) fn send(
    boundary: &Boundary<'_>,
    definition: &Value,
    call: &Call<'_>,
    fields: &Value,
) -> Result<Reply> {
    let event = boundary.event;
    let role = &definition["roles"][event.role];
    ensure!(
        call.asynchronous
            && !roles::uses_native_search(role)
            && tools::schemas(boundary.task)
                .iter()
                .any(|s| s["name"] == "thread_send")
            && event.tool == call.declaration["tool"].as_str()
            && role["hooks"][event.event].get(call.index) == Some(call.declaration),
        "Hook action unavailable for this assignment"
    );
    let message = message(call.declaration, event.event, boundary.context, fields)?;
    boundary.rt.store.write(|db| {
        boundary.current(db)?;
        let limit = boundary.rt.settings.max_tool_calls as u64;
        if limit > 0 {
            // Pi counts all starts including nested calls and failures. Add only
            // actions outside Pi, excluding this occurrence on replay.
            let attempts = boundary.context["tool_attempts"].as_u64().filter(|n| *n > 0)
                .context("Missing host tool attempt counter")?;
            let sends: u64 = db.scalar(
                "SELECT count(*) FROM events WHERE task_id=?1 AND revision=?2 AND run_id=?3
                 AND kind IN ('workflow_thread_tool','workflow_hook_tool_reserved')
                 AND data->>'hook_key' IS NOT NULL AND data->>'hook_key'<>?5 AND data->>'session_id'=?4",
                params![boundary.task.id, boundary.task.revision, boundary.run,
                    string(boundary.context, "session_id")?, call.key],
            )?;
            ensure!(attempts.saturating_add(sends) < limit, "Session tool budget exhausted");
        }
        threads::hook_send(db, boundary.task, boundary.run, boundary.context, event.role, call, &message)
            .map(Reply::Queued)
    })
}
