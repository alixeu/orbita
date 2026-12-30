//! Bounded display projection. Journal IDs identify launches, even when Pi resumes a session.
use super::*;
use crate::usage::UsageTotals;
use std::collections::HashMap;

const WINDOW: usize = 8192;

#[derive(Default)]
struct Launch {
    info: Value,
    usage: UsageTotals,
}

/// Same snapshot for scheduler rows and desktop trace links. Missing launches
/// outside the window deliberately have no metrics rather than partial totals.
pub fn executions(db: &Db<'_>, task: &Task) -> Result<HashMap<i64, Value>> {
    // Sort IDs only. A trace may include multi-megabyte tool output or message
    // content, neither of which belongs in the display projection.
    let mut stmt = db.prepare_cached("SELECT id,run_id,kind,
        CASE WHEN kind='pi_trace' THEN json_remove(data,'$.message.content','$.args',
        '$.partialResult','$.result.content','$.result.details','$.assistantMessageEvent.partial')
        ELSE data END,created_at FROM events WHERE id IN (
        SELECT id FROM events
        WHERE task_id=?1 AND revision=?2 AND kind IN ('pi_session','pi_trace','todo_list_updated',
        'workflow_hook','workflow_hook_result','workflow_hook_agent_started','workflow_hook_agent_settled','workflow_hook_agent_fault')
        ORDER BY id DESC LIMIT ?3) ORDER BY id")?;
    let mut rows = stmt.query(params![task.id, task.revision, WINDOW])?;
    let mut launches = HashMap::<i64, Launch>::new();
    let mut sessions = HashMap::new();
    let mut owners = HashMap::new();
    let mut hooks = HashMap::new();
    let mut related = Vec::new();
    let mut before_launch = HashMap::<_, Vec<String>>::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let run = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let kind: String = row.get(2)?;
        let d: Value = row.get(3)?;
        let at: i64 = row.get(4)?;
        let session = d["loop_session_id"]
            .as_str()
            .or_else(|| d["session_id"].as_str())
            .unwrap_or_default();
        let key = (run, session.to_owned());
        if kind == "pi_session" && !session.is_empty() {
            let node = d["orch_node_id"].as_str().unwrap_or(&task.id);
            owners.insert((key.0.clone(), node.to_owned()), id);
            if let Some(keys) = before_launch.remove(&key) {
                related.extend(keys.into_iter().map(|k| (id, k)));
            }
            sessions.insert(key, id);
            let mut info = json!({"event_id":id,"session_id":session,"started_at":at,"node_id":node,
                "generation":d["assignment_generation"].as_u64(),"version":d["version"].as_i64(),
                "model":d["model"].as_str().map(|v|preview(v,160)),"thinking":d["thinking"].as_str().map(|v|preview(v,40)),
                "source_session":d["source_session"].as_str().filter(|v|display_text(v)==*v),
                "hooks":[],"hook_only":d["hook_key"].as_str().is_some_and(|s|!s.is_empty())});
            if let Some(k) = d["hook_key"].as_str() {
                related.push((id, k.to_owned()));
            }
            info["title"] = json!(d["assignment_title"].as_str().map(|s| preview(s, 160)));
            launches.insert(
                id,
                Launch {
                    info,
                    ..Default::default()
                },
            );
            continue;
        }
        if kind == "todo_list_updated" {
            if let Some(role) = d["role"].as_str()
                && let Some(owner) = owners.get(&(key.0, role.to_owned()))
                && let Some(mut todos) = crate::store::normalize_todo_list(&d["todos"])
            {
                for item in todos.as_array_mut().unwrap() {
                    item["text"] = json!(preview(item["text"].as_str().unwrap_or_default(), 500));
                }
                launches.get_mut(owner).unwrap().info["todos"] = todos;
            }
            continue;
        }
        if kind.starts_with("workflow_hook") {
            if let Some(k) = d["key"].as_str().filter(|s| !s.is_empty()) {
                let hook = hooks.entry(k.to_owned()).or_insert_with(|| json!({}));
                // The trigger owns the visible ID. A child can start before the
                // trigger transaction commits and a receipt can arrive much later.
                if kind == "workflow_hook" && hook["id"].is_null() {
                    hook["id"] = json!(id);
                    hook["at"] = json!(at);
                    hook["event"] = json!(d["event"].as_str().map(|v| preview(v, 80)));
                    hook["handler"] =
                        json!(d["receipt"]["handler"].as_str().map(|v| preview(v, 120)));
                    hook["source_call"] =
                        json!(d["tool_call_id"].as_str().filter(|v| display_text(v) == *v));
                }
                if let Some(passed) = d["receipt"]["passed"]
                    .as_bool()
                    .or_else(|| d["passed"].as_bool())
                {
                    hook["passed"] = json!(passed);
                }
                hook["latest_event_id"] = json!(id);
                hook["kind"] = json!(kind);
                if let Some(owner) = sessions.get(&key) {
                    related.push((*owner, k.to_owned()));
                } else if kind == "workflow_hook" && !session.is_empty() && !key.0.is_empty() {
                    before_launch.entry(key).or_default().push(k.to_owned());
                }
            }
            continue;
        }
        let Some(launch) = sessions.get(&key).and_then(|id| launches.get_mut(id)) else {
            continue;
        };
        let info = &mut launch.info;
        let msg = &d["message"];
        let ty = d["type"].as_str().unwrap_or_default();
        let state = match ty {
            "tool_execution_start" => "tool",
            "tool_execution_end" if d["isError"] == true => "error",
            "tool_execution_end" => "running",
            "message_update"
                if d["assistantMessageEvent"]["type"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("thinking")) =>
            {
                "thinking"
            }
            "message_update"
                if d["assistantMessageEvent"]["type"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("text")) =>
            {
                "replying"
            }
            "agent_end" => "done",
            _ => "",
        };
        if !state.is_empty() {
            info["state"] = json!(state);
            info["state_at"] = json!(at);
        }
        if ty == "compaction_end" {
            info["last_request_tokens"] = Value::Null;
            info["context_tokens"] = Value::Null;
        }
        let context = &d["contextUsage"];
        if let Some(window) = context["contextWindow"]
            .as_u64()
            .or_else(|| d["contextWindow"].as_u64())
            .filter(|n| *n > 0)
        {
            info["context_window"] = json!(window);
        }
        if let Some(tokens) = context["tokens"]
            .as_u64()
            .or_else(|| d["contextTokens"].as_u64())
        {
            info["context_tokens"] = json!(tokens);
        }
        let assistant = ty == "message_end" && msg["role"] == "assistant";
        let u = if ty == "compaction_end" {
            &d["result"]["usage"]
        } else if assistant
            || (ty == "message_end" && msg["role"] == "toolResult" && msg["usage"].is_object())
        {
            &msg["usage"]
        } else {
            continue;
        };
        let receipt = UsageTotals::from_receipt(
            ["input", "output", "cacheRead", "cacheWrite", "totalTokens"].map(|k| u[k].clone()),
        );
        if assistant {
            if let Some(model) = msg["responseModel"]
                .as_str()
                .or_else(|| msg["model"].as_str())
                .or_else(|| d["loop_model"].as_str())
            {
                info["model"] = json!(preview(model, 160));
            }
            if let Some(level) = msg["thinkingLevel"]
                .as_str()
                .or_else(|| d["loop_thinking"].as_str())
            {
                info["thinking"] = json!(preview(level, 40));
            }
            if receipt.reported_messages > 0 {
                info["last_request_tokens"] = json!(receipt.total);
            }
        }
        launch.usage.merge(&receipt);
    }
    related.sort_unstable();
    related.dedup();
    for (id, key) in related {
        if let Some(hook) = hooks.get(&key).filter(|h| h["id"].is_i64()) {
            launches.get_mut(&id).unwrap().info["hooks"]
                .as_array_mut()
                .unwrap()
                .push(hook.clone());
        }
    }
    Ok(launches
        .into_iter()
        .map(|(id, mut launch)| {
            let info = &mut launch.info;
            info["hooks"]
                .as_array_mut()
                .unwrap()
                .sort_by_key(|h| h["id"].as_i64());
            let u = launch.usage;
            if u.reported_messages > 0 {
                info["tokens"] = json!(u.total);
                info["partial"] = json!(u.partial_messages > 0 || u.unreported_messages > 0);
                if info["partial"] == false {
                    info["cache_hit_rate"] = json!(u.cache_hit_rate());
                }
                info["cache_read"] = json!(u.cache_read);
                info["cache_write"] = json!(u.cache_write);
                info["input"] = json!(u.input);
                info["output"] = json!(u.output);
            }
            (id, launch.info)
        })
        .collect())
}
