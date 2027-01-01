//! Dispatch the six v1 hooks from the **resolved definition** in the task snapshot.
//!
//! `handlers(definition, role, event, tool)` returns matching declarations in order.
//! `dispatch(definition, &event, &mut receipts, |call| ...)` runs them in that order.
//! `receipts` is a `serde_json::Map<String, Value>` backed by the caller's existing
//! event records. Persist progress even on `Waiting` or `Err`. Use `call.key` as the
//! idempotency key for the real operation (including registration and delegation).
//! Return `Reply::Checked(json!({"passed": true}))` for a verified synchronous
//! result, `Reply::Waiting` for an outstanding synchronous review, or `Reply::Registered`
//! once asynchronous work is durably queued. Never wait for an async result here.
//! `Outcome::Revise { feedback }` stops subsequent checks. An `Err` is an execution
//! fault, never feedback. `Outcome::Continue` does not replace delivery validation.
//!
//! The host owns the event boundary, frozen inputs, live revision/run checks and
//! actual evidence. Use stable `source` and `version` identifiers, not retry counts.
//! - On `Reply::Waiting` persist the wait target with the receipts. On resume,
//!   call `dispatch` again with exactly the same source/version. Earlier results
//!   replay locally. The waiting callback runs again with the same `call.key` to
//!   look up the verified result, never to start a second review.
//! - On `Reply::Registered` the host has durably enqueued the job (keyed by
//!   `call.key`) with its frozen inputs and `call.chain`. Delivery retries belong
//!   to the queue. A callback error means registration itself failed.
//! - Commit receipt changes even on fault. A retry calls the failed handler with
//!   its original key. Guard both callback writes and the final receipt commit
//!   with the current task revision/run generation, including after a wait.
//!   Never replace the current receipt map with a stale worker's copy.
//! - A `sample` must never emit a new boundary. Propagate `call.chain` on all
//!   hook-triggered work, including across queue boundaries.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::orchestration::records::canonical_digest;

#[cfg(test)]
mod action_tests;
pub(super) mod matcher;
#[cfg(test)]
mod tests;

/// The host emits only committed boundaries. `source` identifies the originating
/// task/run, frozen candidate, or tool call. `version` includes the revision and
/// evidence version relevant to that boundary. Root workflow events use the entry
/// role. Start with an empty `chain` for independent work.
#[derive(Debug, Clone, Copy)]
pub struct Event<'a> {
    pub role: &'a str,
    pub event: &'a str,
    pub tool: Option<&'a str>,
    pub source: &'a str,
    pub version: &'a str,
    /// `pending`/`running` before workflow, `running` before agent/tool,
    /// `candidate` after agent, `succeeded` after tool, `completed` after workflow.
    /// Failed tools can also trigger explicit asynchronous failure rules.
    pub status: &'a str,
    pub chain: &'a [String],
}

#[derive(Debug)]
pub struct Call<'a> {
    pub handler: &'a str,
    pub declaration: &'a Value,
    pub index: usize,
    pub asynchronous: bool,
    pub key: String,
    pub chain: Vec<String>,
}

#[derive(Debug)]
pub enum Reply {
    Checked(Value),
    Waiting,
    Registered,
    Queued(Value),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Revise { feedback: String },
    Waiting,
}

/// Process one committed boundary. `receipts` is a per-workflow map owned by the
/// lifecycle layer. Keep it separate from agent-provided data. A successful
/// `Checked` is an assertion by the host that it verified the actual evidence.
/// The host must recheck the current evidence before releasing any delivery.
/// Tool declarations with matchers require the lifecycle host's bound evidence.
pub fn dispatch<'a>(
    definition: &'a Value,
    event: &Event<'_>,
    receipts: &mut Map<String, Value>,
    execute: impl FnMut(Call<'a>) -> Result<Reply>,
) -> Result<Outcome> {
    dispatch_with_context(definition, event, None, receipts, execute)
}

pub(super) fn delegation_target<'a>(tool: Option<&str>, context: &'a Value) -> Option<&'a str> {
    (tool == Some("delegate_task"))
        .then(|| context["tool_args"]["role"].as_str())
        .flatten()
}

pub(super) fn dispatch_with_context<'a>(
    definition: &'a Value,
    event: &Event<'_>,
    evidence: Option<(&Value, &Value)>,
    receipts: &mut Map<String, Value>,
    mut execute: impl FnMut(Call<'a>) -> Result<Reply>,
) -> Result<Outcome> {
    event.validate()?;
    let target = evidence.and_then(|(context, _)| delegation_target(event.tool, context));
    let mut steps = plan(
        definition,
        event.role,
        event.event,
        event.tool,
        target,
        event.status,
    )?;
    // Resolve conditions before recursion checks or side effects. A rule that
    // did not match cannot create an edge in the execution chain.
    for step in &mut steps {
        if step.matched() && step.declaration.get("matcher").is_some() {
            let (context, fields) = evidence.context("Missing host evidence for hook matcher")?;
            step.skip = matcher::miss(step.declaration, event.event, context, fields)?;
        }
    }
    for step in steps {
        let tracked = step.tracked();
        if !step.matched() && (!tracked || step.declaration["tool"].as_str() != event.tool) {
            continue;
        }
        let key = event.key(step.index);
        let mut receipt = step.receipt(event, &key);
        if tracked {
            receipt["rule"] = json!(step.path);
            receipt["matcher"] = step.declaration["matcher"].clone();
            receipt["recipient"] = step.declaration["recipient"].clone();
            receipt["matched"] = json!(step.matched());
            receipt["reason"] = json!(
                step.skip
                    .as_deref()
                    .unwrap_or("Trigger and conditions matched")
            );
            receipt["forward_result"] = json!(step.declaration["forward_result"] == true);
        }
        if let Some(saved) = receipts.get(&key)
            && let Some(outcome) = step.replay(saved, &receipt)?
        {
            if outcome != Outcome::Continue {
                return Ok(outcome);
            }
            continue;
        }
        let result = match &step.skip {
            Some(_) => {
                receipt["state"] = json!("skipped");
                receipts.insert(key, receipt);
                continue;
            }
            None => match step.call(event) {
                Ok(call) => execute(call),
                Err(error) => {
                    receipt["state"] = json!("fault");
                    receipt["error"] = json!(error.to_string());
                    receipts.insert(key, receipt);
                    return Err(error);
                }
            },
        }
        .and_then(|reply| step.record(reply, &mut receipt));
        if let Err(error) = &result {
            receipt["state"] = json!("fault");
            receipt["error"] = json!(error.to_string());
        }
        receipts.insert(key, receipt);
        let outcome =
            result.with_context(|| format!("Hook {} failed at {}", step.handler(), step.path))?;
        if outcome != Outcome::Continue {
            return Ok(outcome);
        }
    }
    Ok(Outcome::Continue)
}

/// One declaration in the scope selected by the event. Preserve original
/// positions even when tools are interleaved, both for display and for replay.
struct Step<'a> {
    index: usize,
    path: String,
    declaration: &'a Value,
    skip: Option<String>,
}

fn location(role: &str, event: &str) -> String {
    match event {
        "before_workflow" | "after_workflow" => format!("hooks.{event}"),
        _ => format!("roles.{role}.hooks.{event}"),
    }
}

fn select<'a>(
    definition: &'a Value,
    role: &str,
    event: &str,
    tool: Option<&str>,
    target: Option<&str>,
) -> Result<Vec<Step<'a>>> {
    let roles = definition["roles"]
        .as_object()
        .context("Missing workflow roles")?;
    let current = roles
        .get(role)
        .filter(|v| v.is_object())
        .with_context(|| format!("Unknown workflow role {role:?}"))?;
    let scope = match event {
        "before_workflow" | "after_workflow" => {
            ensure!(
                definition["entry"] == role,
                "{event} requires the entry role"
            );
            definition
        }
        "before_agent" | "after_agent" | "before_tool" | "after_tool" => current,
        _ => bail!("Unknown workflow event {event:?}"),
    };
    let tool_event = matches!(event, "before_tool" | "after_tool");
    ensure!(
        tool.is_some() == tool_event && tool.is_none_or(|t| !t.trim().is_empty()),
        "{event} has invalid tool {tool:?}"
    );
    ensure!(
        tool != Some("web_search"),
        "Provider-managed web_search does not emit local tool events."
    );
    let Some(hooks) = scope.get("hooks") else {
        return Ok(Vec::new());
    };
    ensure!(hooks.is_object(), "Invalid hooks for {role}");
    let Some(list) = hooks.get(event) else {
        return Ok(Vec::new());
    };
    let location = location(role, event);
    let items = list
        .as_array()
        .with_context(|| format!("{location} must be an array"))?;
    let mut selected = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let path = format!("{location}[{index}]");
        super::config::hook(item, &path, event, roles)?;
        let skip = item["tool"]
            .as_str()
            .zip(tool)
            .filter(|(expected, actual)| expected != actual)
            .map(|(expected, actual)| format!("Requires tool {expected}, got {actual}"))
            .or_else(|| {
                item["target"]
                    .as_str()
                    .filter(|id| Some(*id) != target)
                    .map(|expected| format!("Requires delegate_task role {expected}"))
            });
        selected.push(Step {
            index,
            path,
            declaration: item,
            skip,
        });
    }
    Ok(selected)
}

/// Configuration lookup without a run status. For actual events use `dispatch`.
pub fn handlers<'a>(
    definition: &'a Value,
    role: &str,
    event: &str,
    tool: Option<&str>,
) -> Result<Vec<&'a Value>> {
    handlers_with_target(definition, role, event, tool, None)
}

pub(super) fn handlers_with_target<'a>(
    definition: &'a Value,
    role: &str,
    event: &str,
    tool: Option<&str>,
    target: Option<&str>,
) -> Result<Vec<&'a Value>> {
    Ok(select(definition, role, event, tool, target)?
        .into_iter()
        .filter(Step::matched)
        .map(|step| step.declaration)
        .collect())
}

fn plan<'a>(
    definition: &'a Value,
    role: &str,
    event: &str,
    tool: Option<&str>,
    target: Option<&str>,
    status: &str,
) -> Result<Vec<Step<'a>>> {
    let mut steps = select(definition, role, event, tool, target)?;
    valid_status(event, status)?;
    // A failed tool in a live run is distinct from a failed or cancelled
    // ending. An action must explicitly opt into failure, never by negation.
    if matches!(status, "failed" | "cancelled") {
        for step in &mut steps {
            if step.matched()
                && step.handler() != "github_sync"
                && !(event == "after_tool" && status == "failed" && step.handles_failure())
            {
                step.skip = Some(format!("{status} permits notifications only"));
            }
        }
    }
    Ok(steps)
}

/// Explain a new event without reading or creating execution state. A step's
/// index is the zero-based declaration position, its order is one-based among
/// matching steps and null when skipped. Do not expose expanded prompts here.
pub fn preview(
    definition: &Value,
    role: &str,
    event: &str,
    tool: Option<&str>,
    status: &str,
) -> Result<Value> {
    preview_with_target(definition, role, event, tool, None, status)
}

pub fn preview_with_target(
    definition: &Value,
    role: &str,
    event: &str,
    tool: Option<&str>,
    target: Option<&str>,
    status: &str,
) -> Result<Value> {
    preview_with_context(definition, role, event, tool, target, status, &Value::Null)
}

/// Simulate matching against explicit editor samples. No side effects or receipts.
pub fn preview_with_context(
    definition: &Value,
    role: &str,
    event: &str,
    tool: Option<&str>,
    target: Option<&str>,
    status: &str,
    context: &Value,
) -> Result<Value> {
    ensure!(
        context.is_null() || context.is_object(),
        "Expected preview context object"
    );
    let mut sample = context.clone();
    sample["role"] = json!(role);
    if event == "after_tool" {
        ensure!(
            sample["tool_result"].is_null() || sample["tool_result"].is_object(),
            "Expected preview result object"
        );
        sample["tool_result"]["isError"] = json!(status == "failed");
        sample["status"] = json!(status);
        if let Some(result) = sample
            .pointer("/tool_result/details/operation/result")
            .cloned()
        {
            ensure!(
                sample["tool_result"]["details"]["operation"]["name"].is_null()
                    && sample["tool_result"]["details"]["operation"]["call_id"].is_null(),
                "Expected anonymous preview samples"
            );
            sample["tool_call_id"] = json!("preview");
            sample["tool_result"]["details"]["operation"] =
                json!({"name":tool,"call_id":"preview","result":result});
        }
    }
    ensure!(
        target.is_none() || tool == Some("delegate_task"),
        "Only delegate_task can have a target"
    );
    // Live dispatch derives the target from the arguments. A preview can
    // supply either representation, but cannot match two different roles.
    let target = if tool == Some("delegate_task") {
        ensure!(
            sample["tool_args"].is_null() || sample["tool_args"].is_object(),
            "Expected preview arguments object"
        );
        if let Some(id) = target {
            ensure!(
                sample["tool_args"]["role"].is_null() || sample["tool_args"]["role"] == id,
                "Conflicting preview delegation target"
            );
            sample["tool_args"]["role"] = json!(id);
        }
        sample["tool_args"]["role"].as_str()
    } else {
        None
    };
    let mut order = 0;
    let mut steps = Vec::new();
    for mut step in plan(definition, role, event, tool, target, status)? {
        if step.matched() {
            step.skip = matcher::miss(step.declaration, event, &sample, &sample)?;
        }
        let matched = step.matched();
        let asynchronous = step.asynchronous();
        let position = matched.then(|| {
            order += 1;
            order
        });
        steps.push(json!({
            "path":step.path, "index":step.index, "handler":step.handler(),
            "matched":matched, "reason":step.skip.as_deref().unwrap_or("Scope, tool and status match"),
            "order":position, "async":asynchronous, "wait":matched && !asynchronous,
        }));
    }
    let reason = if steps.is_empty() {
        "No declarations in this scope. Roles do not inherit hooks"
    } else if order == 0 {
        "No declaration matches this event"
    } else {
        "Run matching declarations in order until a synchronous check blocks or requests revision"
    };
    Ok(json!({
        "role":role, "event":event, "tool":tool, "status":status,
        "path":location(role, event), "matched":order > 0, "reason":reason, "steps":steps
    }))
}

fn valid_status(event: &str, status: &str) -> Result<()> {
    ensure!(
        matches!(
            (event, status),
            ("before_workflow", "pending" | "running")
                | ("before_agent" | "before_tool", "running")
                | ("after_agent", "candidate" | "failed" | "cancelled")
                | ("after_tool", "succeeded" | "failed" | "cancelled")
                | ("after_workflow", "completed" | "failed" | "cancelled")
        ),
        "Invalid status {status:?} for {event}"
    );
    Ok(())
}

impl Event<'_> {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.source.trim().is_empty() && !self.version.trim().is_empty(),
            "Missing hook source or version for {}",
            self.event
        );
        ensure!(
            !self.chain.iter().any(|link| link == "sample"),
            "A sample cannot trigger hooks"
        );
        Ok(())
    }

    fn key(&self, index: usize) -> String {
        // JSON tuples preserve arbitrary identifiers without delimiter collisions.
        json!([
            "hook",
            self.source,
            self.version,
            self.role,
            self.event,
            self.tool,
            index
        ])
        .to_string()
    }

    /// Verify a journalled check without executing any of the workflow's handlers.
    pub(super) fn confirms(&self, definition: &Value, handler: &str, data: &Value) -> Result<bool> {
        if data["event"] != self.event
            || data["status"] != self.status
            || data["workflow_role"] != self.role
            || data["source"] != self.source
            || data["version"] != self.version
            || data.get("tool") != Some(&json!(self.tool))
        {
            return Ok(false);
        }
        for step in plan(
            definition,
            self.role,
            self.event,
            self.tool,
            None,
            self.status,
        )? {
            if !step.matched() || step.asynchronous() || step.handler() != handler {
                continue;
            }
            let key = self.key(step.index);
            if data["key"] == key {
                let mut expected = step.receipt(self, &key);
                expected["state"] = json!("checked");
                expected["passed"] = json!(true);
                return Ok(data["receipt"] == expected);
            }
        }
        Ok(false)
    }

    /// Accept optional sample text only at the originating, still-current boundary.
    /// A completed workflow suggestion belongs to the UI, never to the author inbox.
    pub fn suggestion(&self, key: &str, index: usize, output: Result<Value>) -> Option<String> {
        self.validate().ok()?;
        valid_status(self.event, self.status).ok()?;
        if self.key(index) != key || matches!(self.status, "failed" | "cancelled") {
            return None;
        }
        let value = output.ok()?;
        let text = value.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }
}

impl<'a> Step<'a> {
    fn matched(&self) -> bool {
        self.skip.is_none()
    }

    fn handler(&self) -> &'a str {
        self.declaration["handler"]
            .as_str()
            .expect("validated handler")
    }

    fn queued_action(&self) -> bool {
        matches!(self.handler(), "tool:thread_send" | "tool:notify_local")
    }

    fn handles_failure(&self) -> bool {
        self.asynchronous()
            && (self.queued_action()
                || (self.handler().starts_with("agent:") && self.declaration["prompt"].is_string()))
            && crate::array_items(&self.declaration["matcher"]["conditions"]).any(|condition| {
                condition["field"] == "outcome.status"
                    && condition["op"] == "equals"
                    && condition["value"] == "failed"
            })
    }

    fn tracked(&self) -> bool {
        self.declaration.get("matcher").is_some() || self.queued_action()
    }

    fn asynchronous(&self) -> bool {
        self.declaration["async"] == true
    }

    fn call(&self, event: &Event<'_>) -> Result<Call<'a>> {
        let handler = self.handler();
        let mut chain = event.chain.to_vec();
        // Include the initiating role so A -> B -> A is caught before the
        // second A starts. Siblings start with the unchanged parent chain.
        if handler.starts_with("agent:") {
            let origin = format!("agent:{}", event.role);
            if !chain.contains(&origin) {
                chain.push(origin);
            }
        }
        ensure!(
            !chain.iter().any(|link| link == handler),
            "Recursive hook {handler} at {}",
            self.path
        );
        ensure!(chain.len() < 8, "Hook chain depth limit reached");
        chain.push(handler.to_owned());
        Ok(Call {
            handler,
            declaration: self.declaration,
            index: self.index,
            asynchronous: self.asynchronous(),
            key: event.key(self.index),
            chain,
        })
    }

    fn receipt(&self, event: &Event<'_>, key: &str) -> Value {
        // A replay may observe a root that has already advanced to running.
        // Bind the result to this exact declaration and boundary without
        // persisting the sample prompt or the model response in the journal.
        let status = if event.event == "before_workflow" {
            "start"
        } else {
            event.status
        };
        let binding = canonical_digest(&json!([key, status, event.chain, self.declaration]));
        json!({"handler":self.handler(), "binding":binding})
    }

    /// None means consult the host again, under the same idempotency key.
    fn replay(&self, saved: &Value, expected: &Value) -> Result<Option<Outcome>> {
        ensure!(
            saved["binding"] == expected["binding"]
                && saved["handler"] == expected["handler"]
                && saved["matched"] == expected["matched"],
            "Conflicting hook receipt at {}",
            self.path
        );
        match (self.asynchronous(), saved["state"].as_str()) {
            (_, Some("skipped")) if self.tracked() && !self.matched() => {
                Ok(Some(Outcome::Continue))
            }
            (true, Some("registered")) => Ok(Some(Outcome::Continue)),
            (false, Some("checked")) => Ok(Some(verdict(saved)?)),
            (false, Some("waiting")) | (_, Some("fault")) => Ok(None),
            _ => bail!("Invalid hook receipt at {}", self.path),
        }
    }

    fn record(&self, reply: Reply, receipt: &mut Value) -> Result<Outcome> {
        match (self.asynchronous(), reply) {
            (true, Reply::Queued(response)) if self.queued_action() => {
                receipt["state"] = json!("registered");
                receipt["response"] = response;
                Ok(Outcome::Continue)
            }
            (_, Reply::Queued(_)) => bail!("Unexpected hook reply"),
            (true, Reply::Registered) => {
                receipt["state"] = json!("registered");
                Ok(Outcome::Continue)
            }
            (true, _) => bail!("Expected durable asynchronous registration"),
            (false, Reply::Registered) => bail!("Missing synchronous check result"),
            (false, Reply::Waiting) => {
                receipt["state"] = json!("waiting");
                Ok(Outcome::Waiting)
            }
            (false, Reply::Checked(value)) => {
                let outcome = verdict(&value)?;
                receipt["state"] = json!("checked");
                receipt["passed"] = value["passed"].clone();
                if let Outcome::Revise { feedback } = &outcome {
                    receipt["feedback"] = json!(feedback);
                }
                Ok(outcome)
            }
        }
    }
}

fn verdict(value: &Value) -> Result<Outcome> {
    ensure!(
        value.get("feedback").is_none_or(Value::is_string),
        "Invalid check feedback"
    );
    if value["passed"]
        .as_bool()
        .context("Expected boolean passed")?
    {
        return Ok(Outcome::Continue);
    }
    let feedback = value["feedback"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Missing feedback for failed check")?;
    Ok(Outcome::Revise {
        feedback: feedback.to_owned(),
    })
}
