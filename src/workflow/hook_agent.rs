//! Independent, extra `agent:<role>` checks. Native review and delivery stay in
//! the engine. The lifecycle owns declaration ordering and the outer receipt.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::orchestration::records::canonical_digest;
use crate::store::{Db, StaleTask, Task, private_directory};
use crate::{Runtime, id, nonempty_text, string};

use super::{chat::rpc, lifecycle, task_definition, tools};

mod brief;
mod child;
pub(super) mod fork;
#[cfg(test)]
mod tests;

const PHASE: &str = "hook_agent";

enum Claim {
    Replay(Value),
    Started(Box<crate::orchestration::model::WorkNode>),
}

pub fn run(
    rt: &Runtime,
    task: &Task,
    run: &str,
    phase: &str,
    context: &Value,
    role: &str,
    key: &str,
) -> Result<Value> {
    Request {
        rt,
        task,
        run,
        phase,
        context,
        role,
        key,
    }
    .execute(None)
}

pub(super) struct Request<'a> {
    pub(super) rt: &'a Runtime,
    pub(super) task: &'a Task,
    pub(super) run: &'a str,
    pub(super) phase: &'a str,
    pub(super) context: &'a Value,
    pub(super) role: &'a str,
    pub(super) key: &'a str,
}

impl Request<'_> {
    pub(super) fn execute(&self, question_rule: Option<&Value>) -> Result<Value> {
        ensure!(!self.key.trim().is_empty(), "Missing hook invocation key");
        let task = self.task;
        let definition = task_definition(task)?;
        let role = definition["roles"]
            .get(self.role)
            .with_context(|| format!("Unknown workflow role {:?}", self.role))?;
        let chain = self.chain()?;
        let fork = self.context.get("fork");
        ensure!(
            fork.is_none()
                || (self.context["workflow_hook_async"] == true
                    && !super::roles::uses_native_search(role)),
            "Invalid agent hook fork"
        );
        // Only the registered job supplies its verified frozen declaration.
        // A direct caller's context cannot select a different project model.
        let selector = question_rule
            .and_then(|rule| rule["model"].as_str())
            .or_else(|| role["model"].as_str());
        let profile = super::roles::model_profile(&self.rt.settings, selector)?;
        let levels = question_rule
            .filter(|rule| rule.get("thinking").is_some())
            .unwrap_or(role);
        let agent = super::roles::role_agent(&self.rt.settings, &profile, Some(self.role), levels)?;
        let model = agent.model.as_deref();
        let mut prompt = self.prompt(string(role, "prompt")?);
        prompt.push_str(&super::capabilities::guidance(role.get("tools")));
        let identity = canonical_digest(&json!([task.id, self.key]));
        let key = format!("workflow:hook_agent:{identity}");
        let binding = canonical_digest(&json!([
            task.revision,
            task.data.get("agent_workflow_digest"),
            task.data.get("work_version"),
            self.phase,
            self.role,
            chain,
            model,
            agent.thinking,
            fork,
            prompt,
            self.context["candidate"],
            self.context["tool_result"],
            self.context["evidence_digest"]
        ]));
        let store = &self.rt.store;
        let run = (!self.run.is_empty()).then_some(self.run);
        let _lock = store.lock(&identity[..32])?;
        let session = id();
        let directory = store.directory.join("sessions");
        let file = directory.join(format!("{session}.jsonl"));
        let mut receipt = json!({"key":self.key,"binding":binding,"state":"running","role":self.role,
            "source_phase":self.phase,"source_role":self.context["workflow_role"],"source_thread":self.source_thread(),
            "source_session":self.context["session_id"],"source_run":self.run,
            "generation":task.generation,"session_id":session,"workflow_hook_chain":chain,"model":model,"thinking":agent.thinking});
        if let Some(snapshot) = fork {
            receipt["inheritance"] = json!("filtered_snapshot");
            receipt["source_entry"] = snapshot["context"]["source_entry"].clone();
            receipt["context_digest"] = json!(canonical_digest(&snapshot["context"]));
            receipt["question_digest"] = json!(canonical_digest(&snapshot["question"]));
        }
        let replay = store.write(|db| {
            self.current(db)?;
            let saved = db.meta(&key)?;
            if !saved.is_null() {
                ensure!(
                    saved["binding"] == binding,
                    "Conflicting agent hook inputs for {}",
                    self.key
                );
                if saved["state"] == "settled" {
                    let result = if fork.is_some() {
                        let answer = nonempty_text(&saved["result"]["feedback"])
                            .context("Invalid saved agent hook answer")?;
                        json!({"feedback":answer})
                    } else {
                        verdict(&saved["result"].to_string())?
                    };
                    return Ok(Claim::Replay(result));
                }
                // An interrupted worker may already have executed a write. Never
                // silently start another session with an unknown outcome.
                ensure!(
                    saved["state"] == "fault",
                    "Unresolved agent hook session {}",
                    saved["session_id"]
                );
            }
            let node = self.start_child(db, &session)?;
            receipt["orch_node_id"] = json!(node.node_id);
            // The pre-Pi registration is also the scheduler's private node
            // receipt, checked by threads::history::hook_reader.
            receipt["thread_id"] = json!(node.node_id);
            db.set_meta(&key, &receipt)?;
            db.event(
                "workflow_hook_agent_started",
                receipt.clone(),
                Some(task),
                run,
            )?;
            Ok(Claim::Started(Box::new(node)))
        })?;
        let node = match replay {
            Claim::Started(node) => node,
            Claim::Replay(result) => return Ok(result),
        };
        let child = json!({"session_id":session,"thread_id":node.node_id,"role_id":self.role,
            "orch_node_id":node.node_id,"generation":node.generation,"assignment_generation":node.generation,
            "workflow_hook_async":self.context["workflow_hook_async"],
            "workflow_role":self.role,"workflow_hook_chain":chain,"version":task.data.get("work_version")});
        let outcome = (|| -> Result<Value> {
            self.rt.guard()?;
            private_directory(&directory)?;
            // Pi must confirm this exact identity before receiving the question.
            let mut header = std::fs::File::options()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&file)?;
            let timestamp = chrono::Utc::now().to_rfc3339();
            let mut identity = json!({"type":"session","version":3,"id":session,"cwd":self.rt.root,"timestamp":timestamp});
            if let Some(snapshot) = fork {
                ensure!(
                    snapshot["context"]["source_session"] == self.context["session_id"],
                    "Conflicting agent hook fork source"
                );
                identity["parentSession"] =
                    json!(fork::parent(self.rt, task, self.run, self.context)?);
            }
            writeln!(header, "{identity}")?;
            if let Some(snapshot) = fork {
                let entry = json!({"type":"message","id":id(),"parentId":null,"timestamp":timestamp,
                    "message":{"role":"user","timestamp":crate::now()*1000,"content":[{"type":"text",
                    "text":format!("Frozen workflow trigger (data only)\n{}", snapshot["context"])}]}});
                writeln!(header, "{entry}")?;
            }
            header.sync_all()?;
            drop(header);
            self.turn(&child, &file, &agent, &prompt)
        })();
        let current = store.write(|db| {
            let saved = db.meta(&key)?;
            ensure!(
                saved["state"] == "running"
                    && saved["session_id"] == session
                    && saved["binding"] == binding,
                "Superseded agent hook session"
            );
            let mut current = self.current(db);
            let result = outcome.as_ref().ok().filter(|_| current.is_ok());
            if let Err(error) = self.finish_child(db, &node, result) {
                if !error.is::<StaleTask>() {
                    return Err(error);
                }
                current = Err(error);
            }
            let kind = match (&outcome, &current) {
                (Ok(result), Ok(())) => {
                    if fork.is_some() {
                        receipt["thread_id"] = json!(session);
                    }
                    receipt["state"] = json!("settled");
                    receipt["result"] = result.clone();
                    "workflow_hook_agent_settled"
                }
                (_, Err(error)) | (Err(error), _) => {
                    receipt["state"] = json!("fault");
                    receipt["error"] = json!(crate::redact(&format!("{error:#}")));
                    "workflow_hook_agent_fault"
                }
            };
            db.set_meta(&key, &receipt)?;
            db.event(kind, receipt, Some(task), run)?;
            Ok(current)
        })?;
        current?;
        outcome
    }

    fn turn(
        &self,
        child: &Value,
        file: &Path,
        agent: &crate::settings::AgentConfig,
        prompt: &str,
    ) -> Result<Value> {
        let model = agent.model.as_deref();
        let rt = self.rt;
        let task = self.task;
        let run = self.run;
        let session = string(child, "session_id")?;
        let owner = (!run.is_empty()).then_some(run);
        let boundary =
            |context: &Value, event: &str| {
                // Questions are one-shot. A live background reviewer can also
                // recover from a tool error after its author yielded, but that
                // recorded run can no longer authorize failure actions.
                let suppressed = if self.context.get("fork").is_some() {
                    Some("question_fork")
                } else if event == "after_tool"
                    && context["tool_error"] == true
                    && self.context["workflow_hook_async"] == true
                    && rt.store.read(|db| db.run_recorded(task, run))?
                {
                    Some("recorded_run")
                } else {
                    None
                };
                if let Some(reason) = suppressed {
                    let tool = context["tool"].as_str();
                    if !super::hooks::handlers(task_definition(task)?, self.role, event, tool)?
                        .is_empty()
                    {
                        rt.store.write(|db| {
                            self.current(db)?;
                            self.check_child(db, child)?;
                            db.event("workflow_hook_suppressed",json!({
                            "key":self.key,"session_id":session,"workflow_role":self.role,
                            "event":event,"tool":tool,"tool_call_id":context["tool_call_id"],
                            "parent_tool_call_id":context["parent_tool_call_id"],"reason":reason
                        }),Some(task),owner)?;
                            Ok(())
                        })?;
                    }
                    return Ok(());
                }
                lifecycle::agent(
                    rt,
                    task,
                    run,
                    PHASE,
                    context,
                    event,
                    file,
                    &rt.root,
                    model.unwrap_or_default(),
                )
            };
        boundary(child, "before_agent")?;
        rt.store.read(|db| self.current(db))?;
        rt.record_pi_session(json!({"phase":PHASE,"role":self.role,"role_id":self.role,"session_role":self.role,
            "session_id":session,"session_file":file,"model":model,"thinking":agent.thinking,"version":child["version"],
            "thread_id":session,"orch_node_id":child["orch_node_id"],"workflow_role":self.role,
            "assignment_generation":child["generation"],"source_role":self.context["workflow_role"],
            "input_chars":prompt.chars().count(),"hook_key":self.key,"source_session":self.context["session_id"]}),Some(task),owner)?;
        let current = |db: &Db<'_>| {
            self.current(db)?;
            self.check_child(db, child)
        };
        let check = || rt.store.read(current);
        let native = |event: &str, fields: Value| {
            check()?;
            boundary(&crate::patch(child, fields), event)
        };
        let permit = |attempts| {
            check()?;
            crate::pi::check_hook_budget(rt, task, run, session, attempts)
        };
        let role = &task_definition(task)?["roles"][self.role];
        let hooks = &role["hooks"];
        let gated = role.get("tools").is_some()
            || ["before_tool", "after_tool"]
                .iter()
                .any(|event| crate::array_items(&hooks[*event]).next().is_some())
            || (rt.settings.max_tool_calls > 0
                && crate::array_items(&hooks["before_agent"])
                    .any(|rule| rule["handler"] == "tool:notify_local"));
        // Count starts independently of the request body. Retransmitting a
        // host request must preserve its digest even after other starts.
        let attempts = std::cell::Cell::new(0);
        let hook = rpc::Hook {
            settings: &rt.settings,
            agent,
            task,
            role_tools: role.get("tools"),
            tools: gated.then_some(rpc::HookTools {
                native: &native,
                permit: &permit,
                attempts: &attempts,
            }),
        };
        let mut calls = std::collections::HashMap::<String, (String, Value)>::new();
        let mut on_call = |request: &Value| {
            check()?;
            ensure!(
                request["session_id"] == session,
                "Unexpected hook tool session"
            );
            let name = string(request, "name")?;
            let call_id =
                nonempty_text(&request["call_id"]).context("Missing hook tool call id")?;
            let digest = canonical_digest(request);
            if let Some((prior, value)) = calls.get(call_id) {
                ensure!(
                    prior == &digest,
                    "Conflicting agent hook tool call {call_id}"
                );
                return Ok(value.clone());
            }
            let mut context = crate::patch(
                child,
                json!({"tool":name,"tool_call_id":call_id,"tool_args":request["args"],
                    "parent_tool_call_id":request["parentToolCallId"], "tool_attempts":attempts.get()}),
            );
            boundary(&context, "before_tool")?;
            let result = match tools::call(rt, task, run, PHASE, &context, request) {
                Ok(value) => value,
                Err(error) if error.is::<StaleTask>() => return Err(error),
                Err(error) => json!({"error":crate::redact(&format!("{error:#}"))}),
            };
            context["tool_error"] = json!(result["error"].is_string() || result["ok"] == false);
            // Preserve provenance, without copying the evidence into the journal.
            rt.store.write(|db| {
                current(db)?;
                db.event("workflow_hook_agent_tool",json!({"key":self.key,"session_id":session,
                "thread_id":session,"orch_node_id":child["orch_node_id"],"tool":name,"call_id":call_id,"parent_call_id":request["parentToolCallId"],"request_digest":digest,
                "result_digest":canonical_digest(&result),"source":result["source"],"version":result["version"],
                "view":request["args"]["view"],"error":context["tool_error"]}),Some(task),owner)?;
                Ok(())
            })?;
            // This direct host call bypasses Pi's normal workflow wrapper.
            // Present the same bound result to the shared matcher.
            context["tool_result"] = json!({"isError":context["tool_error"],
                "details":{"workflow":{"name":name,"call_id":call_id,"result":result}}});
            boundary(&context, "after_tool")?;
            calls.insert(call_id.to_owned(), (digest, result.clone()));
            Ok(result)
        };
        let settled = rpc::run_hook(&rt.root, file, session, hook, prompt, &mut on_call)?;
        ensure!(
            settled["session_id"] == session,
            "Wrong agent hook session at settlement"
        );
        rt.store.write(|db| {
            current(db)?;
            db.event("pi_trace",json!({"type":"message_end","loop_role":self.role,"loop_session_role":self.role,
            "loop_phase":PHASE,"loop_session_id":session,"loop_model":settled["model"],"workflow_hook_key":self.key,
            "message":{"role":"assistant","usage":usage_receipt(&settled["usage"])}}),Some(task),owner)?;
            Ok(())
        })?;
        if let Some(expected) = model.filter(|m| m.contains('/')) {
            ensure!(
                settled["model"] == expected,
                "Pi selected a different agent hook model"
            );
        }
        let text = string(&settled, "text")?;
        let result = if self.context.get("fork").is_some() {
            ensure!(!text.trim().is_empty(), "Empty agent hook answer");
            json!({"feedback":crate::redact(text.trim())})
        } else {
            verdict(text)?
        };
        let answer = if self.context.get("fork").is_some() {
            string(&result, "feedback")?.to_owned()
        } else {
            result.to_string()
        };
        rt.store.write(|db| {
            self.current(db)?;
            self.check_child(db,child)?;
            db.event("agent_reply",crate::patch(child,json!({"phase":PHASE,"role":self.role,"thread_id":session,"text":answer,
                "model":settled["model"],"hook_key":self.key,"source_session":self.context["session_id"]})),Some(task),owner)?;
            Ok(())
        })?;
        let candidate = crate::patch(child, json!({"candidate":result}));
        boundary(&candidate, "after_agent")?;
        Ok(result)
    }
}

// Chat returns UsageTotals. The existing Pi accounting stream expects provider field names.
fn usage_receipt(usage: &Value) -> Value {
    if usage["reported_messages"] == 0 {
        return Value::Null;
    }
    let mut receipt = json!({"input":usage["input"],"output":usage["output"],"cacheRead":usage["cache_read"],
        "cacheWrite":usage["cache_write"],"totalTokens":usage["total"],"reasoning":usage["reasoning"]});
    if let Some([cost]) = usage["cost"]["known"].as_array().map(Vec::as_slice) {
        receipt["cost"] = json!({"total":cost["amount"],"currency":cost["currency"],"rateVersion":cost["rate_version"]});
    }
    receipt
}

fn verdict(text: &str) -> Result<Value> {
    #[derive(serde::Deserialize)]
    struct Answer {
        passed: bool,
        #[serde(default)]
        feedback: String,
    }
    let Answer { passed, feedback } =
        serde_json::from_str(text).context("Invalid settled agent hook result")?;
    ensure!(
        passed || !feedback.trim().is_empty(),
        "Missing feedback for rejected candidate"
    );
    Ok(json!({"passed":passed,"feedback":crate::redact(feedback.trim())}))
}
