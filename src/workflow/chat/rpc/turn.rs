use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::usage::{CostTotals, ReportedCost, UsageTotals};
use crate::workflow::tools::arguments_match;
use crate::{nonempty_text, string};

struct ActiveTool {
    name: String,
    args: Value,
    parent: Option<String>,
    permitted: bool,
}

impl ActiveTool {
    fn context(&self, id: &str, attempts: usize) -> Value {
        json!({"tool":self.name,"tool_args":self.args,"tool_call_id":id,
            "parent_tool_call_id":self.parent,"tool_attempts":attempts})
    }
}

pub(super) struct Gate<'a> {
    pub route: String,
    pub active: Vec<&'a str>,
    pub hooks: Option<super::HookTools<'a>>,
}

pub(super) struct Turn<'a> {
    pub(super) stream: Option<&'a super::super::ChatStream>,
    pub remaining: Option<usize>,
    pub(super) gate: Option<Gate<'a>>,
    file: &'a Path,
    previous: Option<&'a str>,
    expected_model: Option<&'a str>,
    pub(super) expected_thinking: Option<&'a str>,
    route: String,
    context_route: String,
    pub(super) trace: Option<&'a dyn Fn(Value) -> Result<()>>,
    schemas: &'a [Value],
    on_call: &'a mut dyn FnMut(&Value) -> Result<Value>,
    checkpoint: &'a mut dyn FnMut(bool) -> Result<()>,
    session: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
    extension: bool,
    pub(super) sent: bool,
    accepted: bool,
    settled: bool,
    active: HashMap<String, ActiveTool>,
    tools_open: bool,
    requests: HashSet<String>,
    dispatch: Option<(&'static str, String)>,
    tool_failed: bool,
    usage: UsageTotals,
    completed: Vec<Value>,
    text: Option<String>,
    failure: Option<String>,
}

impl<'a> Turn<'a> {
    pub(super) fn new(
        file: &'a Path,
        previous: Option<&'a str>,
        expected_model: Option<&'a str>,
        token: &str,
        schemas: &'a [Value],
        on_call: &'a mut dyn FnMut(&Value) -> Result<Value>,
        checkpoint: &'a mut dyn FnMut(bool) -> Result<()>,
    ) -> Self {
        Self {
            stream: None,
            remaining: None,
            gate: None,
            file,
            previous,
            expected_model,
            expected_thinking: None,
            route: format!("orbita:workflow:{token}"),
            context_route: format!("orbita:context_usage:{token}"),
            trace: None,
            schemas,
            on_call,
            checkpoint,
            session: None,
            model: None,
            thinking: None,
            extension: false,
            sent: false,
            accepted: false,
            settled: false,
            active: HashMap::new(),
            tools_open: false,
            requests: HashSet::new(),
            dispatch: None,
            tool_failed: false,
            usage: UsageTotals::default(),
            completed: Vec::new(),
            text: None,
            failure: None,
        }
    }

    pub(super) fn ready(&self) -> bool {
        self.extension && self.session.is_some()
    }

    pub(super) fn apply_context(&self, reply: &mut Value, frame: &Value) -> Result<()> {
        let data = &frame["data"];
        ensure!(
            frame["id"] == "get_session_stats"
                && frame
                    .get("command")
                    .is_none_or(|cmd| cmd == "get_session_stats")
                && frame["success"] == true
                && data["sessionId"].as_str() == self.session.as_deref()
                && data["sessionFile"].as_str().map(Path::new) == Some(self.file),
            "Pi did not confirm session stats for the requested session."
        );
        // Stats also contain cumulative billing counters. Only copy the current
        // context snapshot. Pi reports null tokens immediately after compaction.
        let context = &data["contextUsage"];
        if let Some(window) = context["contextWindow"].as_u64().filter(|n| *n > 0) {
            reply["usage"]["contextWindow"] = json!(window);
            reply["usage"]["contextTokens"] = json!(context["tokens"].as_u64());
        }
        Ok(())
    }

    fn response(&mut self, frame: &Value) -> Result<()> {
        let id = string(frame, "id")?;
        ensure!(
            frame["success"] == true,
            "Pi RPC {id} failed: {}",
            crate::redact(frame["error"].as_str().unwrap_or_default())
        );
        ensure!(
            frame.get("command").is_none_or(|cmd| cmd == id),
            "Pi RPC response command mismatch."
        );
        let data = &frame["data"];
        match id {
            "get_state" if self.session.is_none() => {
                let session = nonempty_text(&data["sessionId"])
                    .context("Pi did not identify its session.")?;
                ensure!(
                    Path::new(string(data, "sessionFile")?) == self.file
                        && self.previous.is_none_or(|old| old == session),
                    "Pi did not confirm the requested session."
                );
                let provider = nonempty_text(&data["model"]["provider"])
                    .context("Pi did not select a provider.")?;
                let model =
                    nonempty_text(&data["model"]["id"]).context("Pi did not select a model.")?;
                let actual = format!("{provider}/{model}");
                if let Some(expected) = self.expected_model {
                    ensure!(
                        expected == actual || (!expected.contains('/') && expected == model),
                        "Pi selected {actual} instead of {expected}."
                    );
                }
                if let Some(level) = self.expected_thinking {
                    ensure!(
                        data["thinkingLevel"].as_str() == Some(level),
                        "Pi did not confirm thinking level {level} for {actual}. Choose a supported level and retry."
                    );
                }
                self.model = Some(actual);
                self.thinking = data["thinkingLevel"]
                    .as_str()
                    .filter(|level| crate::settings::agents::THINKING.contains(level))
                    .map(str::to_owned);
                self.session = Some(session.to_owned());
            }
            "get_commands" if !self.extension => {
                ensure!(
                    crate::array_items(&data["commands"]).any(|cmd| cmd["name"]
                        == "orbita-protocol"
                        && cmd["source"] == "extension"),
                    "orbita tool extension did not load."
                );
                self.extension = true;
            }
            "prompt" if self.sent && !self.accepted => {
                ensure!(
                    data["disposition"] == "started",
                    "Pi did not start the requested prompt."
                );
                (self.checkpoint)(true)?;
                self.accepted = true;
                self.tools_open = true;
            }
            _ => bail!("Unexpected or duplicate Pi response {id}."),
        }
        Ok(())
    }

    fn tool(&mut self, frame: &Value, output: &mut Vec<u8>) -> Result<Option<Value>> {
        ensure!(
            self.accepted
                && !self.settled
                && frame["method"] == "input"
                && (frame["title"] == self.route
                    || self
                        .gate
                        .as_ref()
                        .is_some_and(|gate| frame["title"] == gate.route)),
            "Unexpected Pi tool request."
        );
        let id = nonempty_text(&frame["id"]).context("Missing Pi request ID.")?;
        ensure!(
            self.requests.insert(id.to_owned()),
            "Duplicate Pi request ID."
        );
        let call: Value = serde_json::from_str(string(frame, "placeholder")?)
            .context("Invalid Pi tool request.")?;
        let name = string(&call, "name")?;
        let call_id = nonempty_text(&call["call_id"]).context("Missing Pi tool call ID.")?;
        let started = self
            .active
            .get_mut(call_id)
            .context("Invalid Pi tool call.")?;
        if let Some(gate) = &self.gate
            && frame["title"] == gate.route
        {
            ensure!(
                started.name == name && !started.permitted,
                "Invalid Pi budget request."
            );
            ensure!(started.args.is_object(), "Invalid Pi tool metadata.");
            if let Some(hooks) = gate.hooks {
                let attempts = hooks.attempts.get();
                (hooks.permit)(attempts)?;
                // Orbita tools are dispatched separately on the schema-checked host request.
                if crate::pi::NATIVE_TOOLS.contains(&name) {
                    (hooks.native)("before_tool", started.context(call_id, attempts))?;
                }
            } else {
                (self.checkpoint)(false)?;
            }
            started.permitted = true;
            super::transport::enqueue(
                output,
                &json!({"type":"extension_ui_response","id":id,"value":"allowed"}),
            )?;
            return Ok(None);
        }
        let schema = self
            .schemas
            .iter()
            .find(|schema| schema["name"] == name)
            .context("Invalid Pi tool call.")?;
        ensure!(
            started.name == name
                && (self.gate.is_none() || started.permitted)
                && call["args"].is_object()
                && started.args.is_object()
                && arguments_match(&started.args, &call["args"], &schema["parameters"]),
            "Invalid Pi tool call."
        );
        // The owning thread persists and deduplicates operations by call_id.
        // An RPC request id is only the return address for this transmission.
        let result = (self.on_call)(&json!({
            "name": name, "args": call["args"], "call_id": call_id,
            "session_id": self.session, "model": self.model, "parentToolCallId": started.parent
        }))?;
        ensure!(result.is_object(), "Expected a JSON tool result.");
        if result["waiting"] == true {
            // A parked turn has already consumed provider requests. Keep the
            // decision payload, but only trust identity/usage from Pi.
            return Ok(Some(self.report(result)));
        }
        // Only a receipt from the owning thread proves a delegation. Pi's
        // execution frames alone cannot authorize a textless settlement.
        // A fresh yield can follow a repaired rejection. A replay cannot
        // authorize it. Still check this receipt and Pi's final outcome below.
        if name == "delegate_task" && call["args"]["mode"] == "yield" {
            self.tool_failed = result["should_yield"] != true;
        }
        self.tool_failed |= !result["error"].is_null() || result["ok"] == false;
        if name == "delegate_task" {
            self.tool_failed |= !matches!(
                result["status"].as_str(),
                Some("pending" | "running" | "waiting" | "completed")
            ) || !["task_id", "thread_id"]
                .iter()
                .all(|key| result[key].as_str().is_some_and(crate::valid_id));
            // Pi settles a nested delegation with the outer script's result.
            self.dispatch = Some(match &started.parent {
                Some(parent) => ("codemode", parent.clone()),
                None => ("delegate_task", call_id.to_owned()),
            });
        }
        super::transport::enqueue(
            output,
            &json!({"type":"extension_ui_response", "id":id, "value":result.to_string()}),
        )?;
        Ok(None)
    }

    pub(super) fn record(&mut self, frame: &Value, output: &mut Vec<u8>) -> Result<Option<Value>> {
        let kind = string(frame, "type")?;
        match kind {
            "response" => self.response(frame)?,
            "extension_ui_request"
                if self.trace.is_some()
                    && frame["method"] == "input"
                    && frame["title"] == self.context_route =>
            {
                ensure!(
                    self.accepted && !self.settled && self.active.is_empty(),
                    "Context snapshot outside a completed workflow turn."
                );
                let id = nonempty_text(&frame["id"]).context("Missing Pi request ID.")?;
                ensure!(
                    self.requests.insert(id.to_owned()),
                    "Duplicate Pi request ID."
                );
                let context_usage =
                    crate::pi::context_usage_snapshot(string(frame, "placeholder")?)?;
                self.trace(json!({
                    "type":"context_usage",
                    "contextUsage":context_usage
                }))?;
                super::transport::enqueue(
                    output,
                    &json!({"type":"extension_ui_response","id":id,"value":"recorded"}),
                )?;
            }
            "extension_ui_request"
                if frame["method"] == "input"
                    && frame["title"].as_str().is_some_and(|title| {
                        title.starts_with("orbita:workflow:")
                            || (self.gate.is_some() && title.starts_with("orbita:hook_budget:"))
                    }) =>
            {
                return self.tool(frame, output);
            }
            "extension_ui_request"
                if matches!(
                    frame["method"].as_str(),
                    Some("input" | "select" | "confirm" | "editor")
                ) =>
            {
                // RPC has no terminal UI for third-party dialogs. Never invent
                // consent or leave an extension blocked waiting for an answer.
                super::transport::enqueue(
                    output,
                    &json!({"type":"extension_ui_response","id":string(frame,"id")?,"cancelled":true}),
                )?;
            }
            _ if !self.sent => return Ok(None),
            "agent_start" | "auto_retry_start" | "message_start" | "turn_start" => {
                if kind != "message_start" {
                    ensure!(self.active.is_empty(), "Invalid Pi tool call.");
                    self.tools_open = kind != "auto_retry_start";
                }
                if matches!(kind, "agent_start" | "auto_retry_start") {
                    self.dispatch = None;
                }
                self.text = None;
                self.settled = false;
            }
            "agent_end" | "turn_end" => {
                ensure!(self.active.is_empty(), "Invalid Pi tool call.");
                self.tools_open = false;
                if frame["willRetry"] == true || !frame["error"].is_null() {
                    self.dispatch = None;
                    self.text = None;
                }
            }
            "message_end" => {
                let msg = &frame["message"];
                if msg["role"] == "assistant" {
                    self.trace_usage_message(msg)?;
                    self.usage.merge(&receipt(&msg["usage"]));
                    self.assistant(msg);
                } else if msg["role"] == "toolResult" {
                    self.tool_failed |= msg["isError"] == true;
                    // Some Pi transports only include Code Mode children in the final message.
                    if msg["toolName"] == "codemode"
                        && let Some(parent) = msg["toolCallId"].as_str()
                    {
                        for child in crate::array_items(&msg["nestedCalls"]["calls"]) {
                            let (Some(id), Some(name)) =
                                (child["id"].as_str(), child["name"].as_str())
                            else {
                                continue;
                            };
                            if self
                                .completed
                                .iter()
                                .any(|entry| entry["id"] == id && entry["parent"] == parent)
                            {
                                continue;
                            }
                            let status = match child["status"].as_str() {
                                Some("ok") => "ok",
                                Some("error") => "error",
                                Some("cancelled" | "aborted") => "cancelled",
                                _ => "unknown",
                            };
                            self.completed
                                .push(json!({"id":id,"parent":parent,"name":name,"status":status}));
                        }
                    }
                    self.text = self.dispatch_reply(msg);
                    if msg["usage"].as_object().is_some_and(|u| !u.is_empty()) {
                        self.trace_usage_message(msg)?;
                        self.usage.merge(&receipt(&msg["usage"]));
                    }
                }
            }
            "compaction_end" => {
                if self.trace.is_some() {
                    self.trace(json!({
                        "type":"compaction_end",
                        "reason":frame["reason"],
                        "aborted":frame["aborted"],
                        "result":{"usage":frame["result"]["usage"]}
                    }))?;
                }
                self.usage.merge(&receipt(&frame["result"]["usage"]));
            }
            "tool_execution_start" => {
                self.dispatch = None;
                self.text = None;
                ensure!(
                    self.accepted && self.tools_open && !self.settled,
                    "Invalid Pi tool call."
                );
                let id = nonempty_text(&frame["toolCallId"]).context("Missing Pi tool call ID.")?;
                let name = nonempty_text(&frame["toolName"]).context("Missing Pi tool name.")?;
                let parent = frame.get("parentToolCallId");
                if let Some(remaining) = &mut self.remaining {
                    *remaining = remaining
                        .checked_sub(1)
                        .context("Session tool call limit reached.")?;
                }
                if let Some(parent) = parent {
                    ensure!(
                        parent
                            .as_str()
                            .and_then(|id| self.active.get(id))
                            .is_some_and(|tool| tool.name == "codemode"
                                && (self.gate.is_none() || tool.permitted)),
                        "Invalid nested Pi tool call."
                    );
                }
                let tool = ActiveTool {
                    name: name.into(),
                    args: frame["args"].clone(),
                    parent: parent.and_then(Value::as_str).map(str::to_owned),
                    permitted: false,
                };
                ensure!(
                    !self.active.contains_key(id)
                        && ((self.gate.is_none() && self.trace.is_none())
                            || !self.completed.iter().any(|entry| entry["id"] == id)),
                    "Duplicate Pi tool call ID."
                );
                if let Some(gate) = &self.gate {
                    ensure!(
                        gate.active.contains(&name),
                        "Tool {name} is unavailable in this session."
                    );
                    if let Some(hooks) = gate.hooks {
                        hooks.attempts.set(hooks.attempts.get() + 1);
                    }
                }
                self.active.insert(id.into(), tool);
            }
            "tool_execution_end" => {
                let id = string(frame, "toolCallId")?;
                let tool = self
                    .active
                    .remove(id)
                    .context("Unmatched Pi tool result.")?;
                ensure!(
                    frame["toolName"] == tool.name
                        && frame["parentToolCallId"].as_str() == tool.parent.as_deref()
                        && (self.gate.is_none() || tool.permitted || frame["isError"] == true),
                    "Unmatched Pi tool result."
                );
                if tool.name == "codemode" {
                    ensure!(
                        !self
                            .active
                            .values()
                            .any(|t| t.parent.as_deref() == Some(id)),
                        "Pi script ended with active nested calls."
                    );
                }
                // Keep only the paired native end identity, before after_tool hooks can emit context.
                if self.trace.is_some() && crate::pi::NATIVE_TOOLS.contains(&tool.name.as_str()) {
                    let is_error = frame["isError"]
                        .as_bool()
                        .context("Missing native tool outcome")?;
                    self.trace(json!({
                        "type":"tool_execution_end",
                        "toolName":tool.name,
                        "toolCallId":id,
                        "parentToolCallId":tool.parent,
                        "isError":is_error
                    }))?;
                }
                if let Some(hooks) = self.gate.as_ref().and_then(|gate| gate.hooks)
                    && crate::pi::NATIVE_TOOLS.contains(&tool.name.as_str())
                {
                    let failed = frame["isError"]
                        .as_bool()
                        .context("Missing native tool outcome")?;
                    let mut context = tool.context(id, hooks.attempts.get());
                    context["tool_error"] = json!(failed);
                    // Nested output and the script body are never evidence for a child call.
                    context["tool_result"] = if tool.parent.is_some() || tool.name == "codemode" {
                        json!({"isError":failed})
                    } else {
                        ensure!(frame["result"].is_object(), "Missing native tool result");
                        let mut result = frame["result"].clone();
                        if let Some(details) = result["details"].as_object_mut() {
                            details.remove("token");
                        }
                        result
                    };
                    (hooks.native)("after_tool", context)?;
                }
                let status = match frame["isError"].as_bool() {
                    Some(false) => "ok",
                    Some(true) => "error",
                    None => "unknown",
                };
                self.completed
                    .push(json!({"id":id,"parent":tool.parent,"name":tool.name,"status":status}));
                self.tool_failed |= frame["isError"] != false;
                self.text = self.dispatch_reply(frame);
            }
            "agent_settled" => {
                ensure!(
                    frame["aborted"] == false
                        && frame["error"].is_null()
                        && self.active.is_empty()
                        && output.is_empty(),
                    "Pi did not confirm a clean settlement."
                );
                self.settled = true;
            }
            _ => {}
        }
        if self.accepted
            && !self.settled
            && let Some(stream) = self.stream
        {
            stream.record(kind, frame);
        }
        if self.accepted && self.settled {
            if let Some(reason) = &self.failure {
                bail!("Pi provider failed: {reason}");
            }
            let text = self
                .text
                .take()
                .context("Pi settled without a complete final assistant reply.")?;
            return Ok(Some(self.report(json!({"text":text}))));
        }
        Ok(None)
    }

    fn trace(&self, mut event: Value) -> Result<()> {
        if let Some(on_trace) = self.trace {
            event["loop_model"] = json!(self.model);
            event["loop_thinking"] = json!(self.thinking);
            on_trace(event)?;
        }
        Ok(())
    }

    fn trace_usage_message(&self, message: &Value) -> Result<()> {
        if self.trace.is_some() {
            self.trace(json!({
                "type":"message_end",
                "message":{"role":message["role"],"usage":message["usage"]}
            }))?;
        }
        Ok(())
    }

    fn dispatch_reply(&self, frame: &Value) -> Option<String> {
        let (name, id) = self.dispatch.as_ref()?;
        (!self.tool_failed && frame["toolName"] == *name && frame["toolCallId"] == id.as_str())
            .then(String::new)
    }

    fn report(&self, mut result: Value) -> Value {
        result["usage"] = usage_report(&self.usage);
        if !self.completed.is_empty() {
            result["completed_tools"] = json!(self.completed);
        }
        result["session_id"] = json!(self.session);
        result["model"] = json!(self.model);
        result["thinking"] = json!(self.thinking);
        result
    }

    fn assistant(&mut self, msg: &Value) {
        self.text = None;
        self.failure = None;
        let dispatch = self.dispatch.take();
        match msg["stopReason"].as_str() {
            Some("stop")
                if !crate::array_items(&msg["content"]).any(|b| b["type"] == "toolCall") =>
            {
                let text = crate::array_items(&msg["content"])
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<String>();
                self.text = match text.trim() {
                    "" if dispatch.is_some()
                        && !self.tool_failed
                        && msg["errorMessage"].is_null() =>
                    {
                        Some(String::new())
                    }
                    "" | "(The model asked for a tool this session doesn't have.)" => None,
                    _ => Some(text),
                };
            }
            Some("error") => {
                self.failure = Some(crate::redact(
                    nonempty_text(&msg["errorMessage"]).unwrap_or("provider error"),
                ))
            }
            Some("length" | "aborted") => {
                self.failure = Some("incomplete assistant message".into())
            }
            _ => {}
        }
    }
}

// The hook caller also stores this as a Pi message_end. Include Pi's wire
// counter names so its existing usage index includes cache and actual totals.
fn usage_report(totals: &UsageTotals) -> Value {
    let mut value = json!(totals);
    value["cacheRead"] = json!(totals.cache_read);
    value["cacheWrite"] = json!(totals.cache_write);
    value["totalTokens"] = json!(totals.total);
    if let [cost] = totals.cost.known.as_slice() {
        value["cost"]["total"] = json!(cost.amount);
        value["cost"]["currency"] = json!(cost.currency);
        value["cost"]["rateVersion"] = json!(cost.rate_version);
    }
    value
}

fn receipt(usage: &Value) -> UsageTotals {
    let mut totals = UsageTotals::from_receipt(
        ["input", "output", "cacheRead", "cacheWrite", "totalTokens"].map(|k| usage[k].clone()),
    );
    totals.reasoning = usage["reasoning"]
        .as_u64()
        .or_else(|| usage["reasoningTokens"].as_u64());
    let cost = &usage["cost"];
    if let Some(amount) = cost["total"]
        .as_f64()
        .filter(|n| *n > 0. || (*n == 0. && totals.reported_messages > 0))
    {
        totals.cost = CostTotals {
            reported_messages: 1,
            unreported_messages: 0,
            known: vec![ReportedCost {
                currency: nonempty_text(&cost["currency"]).map(str::to_owned),
                rate_version: nonempty_text(&cost["rateVersion"]).map(str::to_owned),
                amount: serde_json::Number::from_f64(amount),
            }],
        };
    }
    totals
}
