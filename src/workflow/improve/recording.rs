//! Recover matcher inputs from the originating Pi recording. Only the host's
//! pinned evidence can confirm arguments and business receipts from a transcript.
use super::*;
use crate::{array_items, pi::sessions, settings::digest, workflow::semantics};
use std::io::BufRead;

pub(super) fn context(
    rt: &Runtime,
    source: &Value,
    role: &str,
    event: &str,
    tool: &str,
    definitions: [&Value; 2],
) -> Result<Value> {
    let data = &source["data"];
    let mut sample = json!({
        "task_id":source["task_id"], "run_id":source["run_id"], "thread_id":data["session_id"],
        "call_id":data["tool_call_id"], "parent_call_id":data["parent_tool_call_id"]
    });
    // Older journals still suffice for scope, target, status and host identifiers.
    let mut fields = definitions
        .into_iter()
        .flat_map(|d| array_items(&d["roles"][role]["hooks"][event]))
        .filter(|rule| {
            rule["tool"] == tool && (rule["target"].is_null() || rule["target"] == data["target"])
        })
        .flat_map(|rule| array_items(&rule["matcher"]["conditions"]))
        .filter_map(|condition| condition["field"].as_str());
    let needs_cwd = fields.clone().any(|field| field == "context.cwd");
    if !needs_cwd
        && !fields.clone().any(|field| match field {
            "input.role" if tool == "delegate_task" && data["target"].is_string() => false,
            _ => field.starts_with("input.") || field.starts_with("receipt."),
        })
    {
        return Ok(sample);
    }

    // Same key as lifecycle::actions::bind. Never substitute a handler's
    // matched flag or the later scheduler outcome for the originating result.
    let id = digest(&json!([data["source"], data["version"], role, event]));
    let pinned = rt.store.meta(&format!("workflow:hook-evidence:{id}"))?;
    ensure!(pinned.is_string(), "Missing recorded tool evidence");
    let context = recorded_call(rt, source, role, event, tool)?;
    let status = string(data, "status")?;
    let mut evidence = hooks::matcher::evidence(tool, event, status, &context)?;
    let trigger = semantics::catalog()?
        .get(tool)
        .context("Unknown recorded tool")?;
    let mut projected = hooks::matcher::fork_fields(trigger, event, &context);
    let cwd = context["cwd"].as_str();
    // Before the read catalog expanded, these calls pinned a narrower receipt.
    // Reconstruct that exact projection only for historical previews. Never
    // evaluate a new condition against a value the original host did not bind.
    let original: &[&str] = match tool {
        "thread_read" => &["version", "next_offset"],
        "thread_list" => &["total", "next_offset"],
        "task_status" => &["task_id", "work_state"],
        _ => &[],
    };
    if event == "after_tool"
        && !original.is_empty()
        && pinned != hooks::matcher::evidence_with_cwd(&evidence, cwd)
        && pinned != evidence
        && let Some(receipt) = projected["receipt"].as_object_mut()
    {
        receipt.retain(|key, _| original.contains(&key.as_str()));
        evidence =
            hooks::matcher::evidence_from_receipt(tool, status, &context, &projected["receipt"]);
        ensure!(
            !fields
                .clone()
                .filter_map(|field| field.strip_prefix("receipt."))
                .any(|key| !original.contains(&key)),
            "Original read evidence did not verify the requested receipt field"
        );
    }
    if pinned == hooks::matcher::evidence_with_cwd(&evidence, cwd) {
        if needs_cwd {
            sample["cwd"] = json!(cwd.context("Missing recorded working directory")?);
        }
    } else {
        ensure!(
            !needs_cwd,
            "Original hook evidence did not verify the working directory"
        );
        if pinned != evidence {
            // The first compact delegation receipts pinned only the reservation
            // IDs, effective mode and staged status. Verify and replay that exact set.
            ensure!(
                tool == "delegate_task"
                    && projected["receipt"]["status"] == "staged"
                    && context["tool_result"]["details"]["dispatch"] == true,
                "Recorded Pi tool evidence conflicts with the original trigger"
            );
            let receipt = projected["receipt"]
                .as_object_mut()
                .context("Missing delegation receipt")?;
            receipt.remove("recorded");
            receipt.remove("should_yield");
            ensure!(
                pinned
                    == hooks::matcher::evidence_from_receipt(
                        tool,
                        status,
                        &context,
                        &projected["receipt"]
                    ),
                "Recorded delegation conflicts with the original trigger"
            );
            ensure!(
                !fields.any(|field| matches!(field, "receipt.recorded" | "receipt.should_yield")),
                "Original delegation evidence did not verify recorded or should_yield"
            );
        }
    }
    sample["tool_args"] = projected["input"].clone();
    if event == "after_tool" {
        sample["tool_result"] = json!({"details":{"operation":{"result":projected["receipt"]}}});
    }
    Ok(sample)
}

fn recorded_call(
    rt: &Runtime,
    source: &Value,
    role: &str,
    event: &str,
    tool: &str,
) -> Result<Value> {
    let data = &source["data"];
    let launch = rt.store.read(|db| {
        db.scalar::<Value>(
            "SELECT data FROM events WHERE task_id=? AND revision=? AND run_id=? AND id<?
             AND kind='pi_session' AND data->>'session_id'=? AND data->>'workflow_role'=?
             AND data->>'phase'=? ORDER BY id DESC LIMIT 1",
            params![
                source["task_id"].as_str(),
                source["revision"],
                source["run_id"].as_str(),
                source["id"],
                data["session_id"].as_str(),
                role,
                data["phase"].as_str()
            ],
        )
        .optional()?
        .context("Missing originating Pi session")
    })?;
    let mut lines = sessions::transcript(&rt.store, &launch)?
        .context("Originating Pi recording unavailable")?
        .lines();
    let header: Value = serde_json::from_str(&lines.next().context("Missing Pi session header")??)?;
    ensure!(
        header["type"] == "session" && header["id"] == data["session_id"],
        "Wrong Pi session identity"
    );

    let call = string(data, "tool_call_id")?;
    let mut context = json!({"tool_call_id":call, "parent_tool_call_id":data["parent_tool_call_id"],
        "status":data["status"], "cwd":header["cwd"]});
    for line in lines {
        let entry: Value = serde_json::from_str(&line?)?;
        if entry["type"] != "message" {
            continue;
        }
        let message = &entry["message"];
        if let Some(parent) = data["parent_tool_call_id"].as_str() {
            if message["role"] == "toolResult"
                && message["toolName"] == "codemode"
                && message["toolCallId"] == parent
                && let Some(child) = array_items(&message["nestedCalls"]["calls"])
                    .find(|child| child["id"] == call && child["name"] == tool)
            {
                // Pi saves nested arguments but no child business result. A
                // missing receipt cannot satisfy a pin that included one.
                context["tool_args"] = child["arguments"].clone();
                break;
            }
        } else if message["role"] == "assistant" {
            if let Some(item) = array_items(&message["content"]).find(|item| {
                item["type"] == "toolCall" && item["id"] == call && item["name"] == tool
            }) {
                context["tool_args"] = item["arguments"].clone();
                if event == "before_tool" {
                    break;
                }
            }
        } else if message["role"] == "toolResult"
            && message["toolCallId"] == call
            && message["toolName"] == tool
        {
            ensure!(
                message["isError"] == (data["status"] == "failed"),
                "Conflicting Pi tool outcome"
            );
            let details = &message["details"];
            if tool == "delegate_task" && details["dispatch"] == true {
                // Pi saves the compact reservation before Rust attaches the call ID.
                let mut operation = details["operation"].clone();
                ensure!(
                    operation.is_object() && operation.get("call_id").is_none(),
                    "Invalid Pi reservation"
                );
                operation["call_id"] = json!(call);
                context["tool_result"] = json!({"details":{"dispatch":true,"operation":operation}});
            } else {
                context["tool_result"] = json!({"details":{"workflow":details["workflow"]}});
            }
            break;
        }
    }
    ensure!(
        context["tool_args"].is_object(),
        "Missing recorded Pi tool call"
    );
    Ok(context)
}
