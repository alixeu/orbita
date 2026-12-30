//! Bind a frozen task workflow to one Pi session. Business tools still settle
//! through their existing authenticated receipts and phase-specific validators.
use super::{Report, SessionIdentity};
use crate::{Runtime, settings::AgentConfig, store::Task};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub(super) struct Binding<'a> {
    pub task: &'a Task,
    definition: &'a Value,
    role: Option<String>,
    source_thread: Option<&'a str>,
    pub profile: String,
    pub agent: AgentConfig,
    pub native_question: Option<String>,
    pub tools: Vec<Value>,
}

impl<'a> Binding<'a> {
    pub fn open(
        rt: &Runtime,
        task: Option<&'a Task>,
        phase: &str,
        context: &Value,
    ) -> Result<Option<Self>> {
        let Some(task) = task else {
            ensure!(
                phase == "scout",
                "Pi action {phase} requires a workflow task."
            );
            return Ok(None);
        };
        let definition = task.workflow_definition()?;
        let current = rt.store.get(&task.id)?;
        ensure!(
            current.generation == task.generation
                && current.revision == task.revision
                && current.phase == task.phase
                && current.parent_id == task.parent_id
                && current.data.get("workflow_source_thread")
                    == task.data.get("workflow_source_thread")
                && crate::workflow::same_binding(&current, task),
            crate::store::StaleTask(task.id.clone())
        );
        if matches!(
            phase,
            "telegram_ask" | "telegram_btw" | "research_supervise"
        ) {
            return Ok(None);
        }
        let role = crate::workflow::roles::resolve_in(definition, task, phase, context)?;
        ensure!(
            role.is_some() || matches!(phase, "plan" | "implement" | "research_analyze"),
            "Unknown workflow phase {phase}."
        );
        let spec = role
            .as_deref()
            .map(|id| &definition["roles"][id])
            .unwrap_or(&Value::Null);
        let native_question = if crate::workflow::roles::uses_native_search(spec) {
            ensure!(
                phase == "research_analyze",
                "Native search requires a dedicated public research assignment."
            );
            Some(public_brief(rt, context, crate::string(spec, "prompt")?)?)
        } else {
            None
        };
        let model = spec["model"]
            .as_str()
            .or(native_question.is_some().then_some("web_researcher"));
        let profile = crate::workflow::roles::model_profile(&rt.settings, model)?;
        let agent =
            crate::workflow::roles::role_agent(&rt.settings, &profile, role.as_deref(), spec)?;
        let source_thread = task
            .data
            .get("workflow_source_thread")
            .and_then(Value::as_str)
            .filter(|_| {
                task.parent_id.is_none()
                    && matches!(
                        phase,
                        "plan" | "implement" | "brainstorm_overall" | "brainstorm_synthesize"
                    )
                    && role.as_deref() == definition["entry"].as_str()
            });
        Ok(Some(Self {
            task,
            definition,
            role,
            source_thread,
            agent,
            profile,
            tools: if native_question.is_none() {
                crate::workflow::tools::schemas(task)
            } else {
                Vec::new()
            },
            native_question,
        }))
    }

    pub(super) fn needs_tool_gate(&self, limit: usize) -> bool {
        self.role_tools().is_some()
            || crate::array_items(&self.spec()["hooks"]["before_tool"])
                .any(|rule| rule["async"] != true)
            || (limit > 0 && self.has_tool_actions())
    }

    fn has_tool_actions(&self) -> bool {
        self.spec()["hooks"].as_object().is_some_and(|hooks| {
            hooks.values().flat_map(crate::array_items).any(|item| {
                matches!(
                    item["handler"].as_str(),
                    Some("tool:thread_send" | "tool:notify_local")
                )
            })
        })
    }

    pub fn role_tools(&self) -> Option<&Value> {
        self.spec().get("tools")
    }

    fn spec(&self) -> &Value {
        self.role
            .as_deref()
            .map(|id| &self.definition["roles"][id])
            .unwrap_or(&Value::Null)
    }

    pub fn configure(&self, input: &Value) -> Result<Value> {
        let mut context = input.clone();
        // Delivery is scoped to this launch. Never inherit an author's inbox
        // through a copied context (especially an independent review).
        if let Some(fields) = context.as_object_mut() {
            fields.remove("untrusted_development_messages");
        }
        crate::orchestration::delegation::configure_pool(self.task, &mut context)?;
        crate::orchestration::delegation::apply_wait_policy(
            self.definition,
            self.role.as_deref(),
            &mut context,
        )?;
        if !crate::workflow::capabilities::allowed(self.role_tools(), "delegate_task") {
            context["can_delegate"] = json!(false);
        }
        context["workflow_role"] = json!(self.role);
        context["workflow_role_prompt"] = self.spec()["prompt"].clone();
        context["workflow_entry"] = self.definition["entry"].clone();
        if let Some(source) = self.source_thread {
            context["workflow_source_thread"] = json!(source);
        } else if let Some(fields) = context.as_object_mut() {
            fields.remove("workflow_source_thread");
        }
        Ok(context)
    }

    // The engine already supplies complete decision history to development
    // actions. A fresh research or brainstorming turn needs its own answers
    // even when its previous Pi process stopped at the waiting boundary.
    pub fn restore_answers(&self, input: &Value, prompt: &mut Value) {
        if prompt["decisions"].is_array() {
            return;
        }
        let answers: Vec<_> = crate::array_items(&self.task.data["decisions"])
            .filter(|item| item["kind"] == "workflow" && item["waiting"] == false
                && item["revision"] == self.task.revision
                && item["work_version"] == self.task.data["work_version"]
                && item["epoch"] == self.task.data["work_state"]["epoch"]
                && item["workflow_role"] == input["workflow_role"]
                && item["role_id"] == input["role_id"]
                && item["node_id"] == input["orch_node_id"]
                && item["assignment_generation"] == input["assignment"]["assignment_generation"])
            .map(|item| json!({"request_id":item["request_id"],"questions":item["questions"],"answers":item["answers"]}))
            .collect();
        if !answers.is_empty() {
            prompt["decisions"] = Value::Array(answers);
        }
    }

    pub fn verify(&self, identity: &SessionIdentity) -> Result<()> {
        if let Some(model) = self.agent.model.as_deref().filter(|s| s.contains('/')) {
            ensure!(
                model == identity.model,
                "Pi selected a different workflow model. Task not sent."
            );
        }
        if let Some(level) = self.agent.thinking.as_deref() {
            ensure!(
                Some(level) == identity.thinking.as_deref(),
                "Pi selected a different workflow thinking level. Task not sent."
            );
        }
        Ok(())
    }

    pub fn extension(&self, config: &mut Value) {
        config["agent_workflow"] = json!(true);
        config["workflow_role"] = json!(self.role);
        config["workflow_role_prompt"] = self.spec()["prompt"].clone();
        if self.native_question.is_some() {
            return;
        }
        config["workflow_entry"] = self.definition["entry"].clone();
        config["workflow_tools"] = json!(self.tools);
    }

    pub fn apply_policy(&self, policy: &mut String) {
        let id = self.role.as_deref().unwrap_or("general assistant");
        let prompt = self.spec()["prompt"].as_str().unwrap_or_default();
        if self.native_question.is_some() {
            let search = if crate::array_items(&self.spec()["hooks"]["after_agent"])
                .any(|step| step["handler"] == "collect_citations")
            {
                "Use native web_search and cite verified source URLs in your final answer."
            } else {
                "Use native web_search as needed. Cite sources you used and disclose any gaps."
            };
            *policy = format!(
                "Current role {id}.\n{prompt}\n{search} Search only for the public question provided. Never send private data, internal names, credentials or source code. Prefer primary sources."
            );
            return;
        }
        let entry = self.definition["entry"].as_str().unwrap_or_default();
        let name = self.definition["name"].as_str().unwrap_or_default();
        policy.push_str(&format!("\nWorkflow {name}, entry {entry}. Current role {id}.\n{prompt}\nUse orchestrator_capabilities for the role pool. Read peer material with thread_list and thread_read. Use thread_send for messages and request_decision with questions for a user decision. Messages cannot replace checks or approval."));
        policy.push_str(&crate::workflow::capabilities::guidance(self.role_tools()));
        if self.source_thread.is_some() {
            policy.push_str("\nUse thread_read with the workflow_source_thread ID and view=messages to consult the source chat on demand.");
        }
    }

    pub fn identify(&self, event: &mut Value, context: &Value) {
        event["workflow_role"] = json!(self.role);
        event["orch_node_id"] = context["orch_node_id"].clone();
        event["assignment_generation"] = context["assignment"]
            .get("assignment_generation")
            .unwrap_or(&context["assignment_generation"])
            .clone();
        event["invocation_id"] = context["invocation_id"].clone();
    }
}

// Validate restored assignments too. The same text must reach Pi and the
// reservation. Never render the generic role context for a native search.
fn public_brief(rt: &Runtime, context: &Value, policy: &str) -> Result<String> {
    let assignment = &context["assignment"];
    for source in [assignment, context, &context["untrusted_probe"]] {
        ensure!(
            source
                .get("references")
                .is_none_or(|refs| refs.as_array().is_some_and(Vec::is_empty)),
            "Native search cannot use references. Supply a standalone public question."
        );
    }
    let mut parts = vec![
        crate::orchestration::research::display_title(assignment),
        crate::string(assignment, "detail")?,
    ];
    if let Some(question) = context["untrusted_probe"]["question"].as_str() {
        parts.push(question);
    }
    let query = crate::settings::literal(&json!(parts.join("\n")), "public search", 16_384)?;
    ensure!(
        [query.as_str(), policy].into_iter().all(|text| {
            super::research::public_question(text)
                && rt.root.to_str().is_none_or(|root| !text.contains(root))
        }),
        "Native search input contains sensitive data. Task not sent."
    );
    Ok(query)
}

/// The scheduler still needs the complete assignment for dispatch, leases and
/// settlement. Build a separate prompt input, with only locator references.
pub(super) fn brief(context: &Value) -> Result<Value> {
    let assignment = &context["assignment"];
    let mut brief = json!({"assignment": {
        "title": crate::orchestration::research::display_title(assignment),
        "detail": crate::string(assignment, "detail")?
    }});
    if let Some(references) = assignment
        .get("references")
        .or_else(|| context.get("references"))
    {
        brief["references"] = references.clone();
    }
    let mut completed = Vec::new();
    let mut cancelled = Vec::new();
    for child in crate::array_items(&context["untrusted_ideas"]) {
        let Some(title) = child["title"].as_str() else {
            continue;
        };
        if child["status"] == "cancelled" {
            if let Some(thread) = child["thread_id"].as_str() {
                cancelled.push(json!({"title":title,"thread_id":thread,"status":"cancelled"}));
            }
        } else if let Some(id) = child["submission_id"].as_str() {
            completed.push(json!({"title":title,"submission_id":id}));
        } else if child["status"] == "completed"
            && let (Some(task), Some(thread), Some(candidate)) = (
                crate::nonempty_text(&child["task_id"]),
                crate::nonempty_text(&child["thread_id"]),
                crate::nonempty_text(&child["candidate"]),
            )
        {
            completed.push(json!({"status":"completed", "title":title,
                "task_id":task, "thread_id":thread, "candidate":candidate}));
        }
    }
    if !completed.is_empty() {
        brief["completed_children"] = Value::Array(completed);
    }
    if !cancelled.is_empty() {
        brief["cancelled_children"] = Value::Array(cancelled);
    }
    // The scheduler supplies authenticated direct-child results and progress.
    // Keep only pending references or updates addressed to this researcher. The same rows
    // drive prompt rendering and the mailbox acknowledgement after RPC send.
    let mut receipts = Vec::new();
    for row in crate::array_items(&context["untrusted_findings"]) {
        if !context["role_id"].is_string()
            || row["recipient"] != context["role_id"]
            || !row["message_id"].is_i64()
            || !row["sender"].is_string()
            || !row["invalidation"].is_null()
            || row["compact"] == true
            || row["sender_copy"] == true
            || !matches!(
                row["delivery_state"].as_str(),
                Some("saved" | "queued" | "deferred")
            )
        {
            continue;
        }
        let mut receipt = json!({"message_id":row["message_id"], "sender":row["sender"],
            "recipient":row["recipient"], "delivery_state":row["delivery_state"]});
        if let Some(thread_id) = crate::nonempty_text(&row["thread_id"]) {
            receipt["thread_id"] = json!(thread_id);
        }
        if row["workflow_progress"] == true {
            if let Some(summary) = crate::nonempty_text(&row["summary"]) {
                receipt["summary"] = json!(summary);
                receipt["workflow_progress"] = json!(true);
                receipts.push(receipt);
            }
            continue;
        }
        let refs: Vec<_> = crate::array_items(&row["evidence_refs"])
            .filter_map(Value::as_str)
            .filter(|id| {
                id.strip_prefix("result:")
                    .is_some_and(|s| !s.trim().is_empty())
            })
            .collect();
        if !refs.is_empty() {
            receipt["evidence_refs"] = json!(refs);
            receipts.push(receipt);
        }
    }
    if !receipts.is_empty() {
        brief["untrusted_findings"] = Value::Array(receipts);
    }
    if let Some(question) = context["untrusted_probe"]["question"].as_str() {
        brief["untrusted_probe"] = json!({"question":question});
    }
    Ok(brief)
}

pub(super) fn prompt_input(context: &Value) -> Value {
    let mut input = context.clone();
    if let Some(fields) = input.as_object_mut() {
        for key in [
            "agent_workflow",
            "workflow_role",
            "workflow_role_prompt",
            "workflow_entry",
            "workflow_tools",
        ] {
            fields.remove(key);
        }
    }
    input
}

pub(super) fn add_feedback(context: &mut Value, feedback: Value) {
    let existing = &mut context["untrusted_feedback"];
    if existing.is_null() {
        *existing = feedback;
    } else if existing.is_object() {
        existing["workflow_feedback"] = feedback;
    } else {
        *existing = json!([existing, feedback]);
    }
}

// A start event alone cannot stop Pi from running a native tool. Wait for
// the host to process all earlier frames, including before_tool actions.
pub(super) const BUDGET_GATE: &str = r#"
import fs from 'node:fs';
export default function hookBudget(pi) {
  const { token } = JSON.parse(fs.readFileSync(process.env.ORBITA_CONTEXT, 'utf8'));
  pi.on('tool_call', async ({ toolCallId, toolName }, ctx) => {
    const permit = await ctx.ui.input('orbita:hook_budget:' + token,
      JSON.stringify({ call_id: toolCallId, name: toolName }), { signal: ctx.signal });
    if (ctx.signal?.aborted || permit !== 'allowed') {
      return { block: true, reason: 'The host did not authorize this tool call.' };
    }
  });
}
"#;

// A Pi start already includes the current attempt. Only committed Hook actions
// consume additional slots. A mailbox receipt and its journal entry count once.
pub(crate) fn check_hook_budget(
    rt: &Runtime,
    task: &Task,
    run: &str,
    session: &str,
    attempts: usize,
) -> Result<()> {
    let limit = rt.settings.max_tool_calls;
    if limit == 0 {
        return Ok(());
    }
    let actions: usize = rt.store.read(|db| {
        Ok(db.scalar(
            "SELECT count(*) FROM events WHERE task_id=?1 AND revision=?2 AND run_id=?3
             AND data->>'session_id'=?4 AND (
                 (kind='workflow_thread_tool' AND data->>'hook_key' IS NOT NULL)
                 OR kind='workflow_hook_tool_reserved')",
            rusqlite::params![task.id, task.revision, run, session],
        )?)
    })?;
    ensure!(
        attempts.saturating_add(actions) <= limit,
        "Session tool budget exhausted"
    );
    Ok(())
}

pub(super) struct Events<'a> {
    pub rt: &'a Runtime,
    pub binding: &'a Binding<'a>,
    pub run: &'a str,
    pub phase: &'a str,
    pub context: &'a Value,
    pub session_file: &'a Path,
    pub cwd: &'a Path,
}

impl Events<'_> {
    fn emit(&self, event: &str, model: &str, fields: Value) -> Result<()> {
        if self.binding.role.is_none() {
            return Ok(());
        }
        crate::workflow::lifecycle::agent(
            self.rt,
            self.binding.task,
            self.run,
            self.phase,
            &crate::patch(self.context, fields),
            event,
            self.session_file,
            self.cwd,
            model,
        )
    }

    pub fn start(&self, identity: &SessionIdentity) -> Result<()> {
        self.binding.verify(identity)?;
        self.emit(
            "before_agent",
            &identity.model,
            json!({"session_id":identity.session}),
        )
    }

    pub fn tool(
        &self,
        identity: &SessionIdentity,
        record: &Value,
        result: Option<&Value>,
    ) -> Result<()> {
        let attempts = record["tool_attempts"]
            .as_u64()
            .context("Missing host tool attempt counter")?;
        if result.is_none() && self.binding.has_tool_actions() {
            check_hook_budget(
                self.rt,
                self.binding.task,
                self.run,
                &identity.session,
                attempts as usize,
            )?;
        }
        let Some(call) = crate::nonempty_text(&record["toolCallId"]) else {
            return Ok(());
        };
        let tool = crate::string(record, "toolName")?;
        let event = if result.is_some() {
            "after_tool"
        } else {
            "before_tool"
        };
        if crate::array_items(&self.binding.spec()["hooks"][event]).all(|item| item["tool"] != tool)
        {
            return Ok(());
        }
        let mut fields = json!({"session_id": identity.session, "tool":tool, "tool_call_id":call,
            "tool_attempts":attempts, "tool_args":record["args"], "tool_error":record["isError"] == true, "tool_result":result});
        if let Some(parent) = record["parentToolCallId"].as_str() {
            fields["parent_tool_call_id"] = json!(parent);
        }
        // The matcher reads declared fields from the ephemeral inputs. Keep
        // arbitrary script output out of snapshots and never forward RPC tokens.
        if tool == "codemode" || record["parentToolCallId"].is_string() {
            if let Some(result) = result {
                fields["tool_result"] = json!({"isError":record["isError"] == true});
                let details = &result["details"];
                if tool != "codemode" && record["isError"] == false {
                    if tool == "delegate_task" && details["operation"]["call_id"] == call {
                        fields["tool_result"]["details"] = json!({
                            "dispatch":details["dispatch"], "operation":details["operation"]
                        });
                    } else if details["workflow"]["call_id"] == call
                        && details["workflow"]["name"] == tool
                    {
                        fields["tool_result"]["details"]["workflow"] = details["workflow"].clone();
                    }
                }
            }
        } else if let Some(details) = fields
            .pointer_mut("/tool_result/details")
            .and_then(Value::as_object_mut)
        {
            details.remove("token");
        }
        self.emit(event, &identity.model, fields)
    }

    pub fn call(&self, mut call: Value, session_id: &str, tools: &[&str]) -> Result<Value> {
        let name = crate::string(&call, "name")?;
        ensure!(
            self.binding.tools.iter().any(|op| op["name"] == name),
            "Unknown workflow tool {name}."
        );
        ensure!(
            call["args"].is_object() && crate::nonempty_text(&call["call_id"]).is_some(),
            "Missing workflow arguments or call id."
        );
        call["session_id"] = json!(session_id);
        let context = crate::patch(self.context, json!({"session_id":session_id}));
        crate::workflow::tools::call_with_tools(
            self.rt,
            self.binding.task,
            self.run,
            self.phase,
            &context,
            &call,
            tools,
        )
    }

    pub fn finish(
        &self,
        report: &Report,
        native: Option<&super::research::Evidence>,
    ) -> Result<()> {
        // Research must clear the hook before the submission transaction.
        // Other phases reach this point only after business validation.
        let candidate = matches!(
            (self.phase, report.result["status"].as_str()),
            ("research_analyze", None)
                | ("implement", Some("candidate"))
                | (
                    "brainstorm_overall" | "brainstorm_synthesize",
                    Some("draft")
                )
                | ("review" | "pr_review", Some("approve" | "reject"))
                | ("brainstorm_verify", Some("verified" | "revise"))
        );
        if !candidate
            || report.text.trim().is_empty()
            || report.dispatch
            || report
                .actions
                .iter()
                .any(|op| op["name"] == "delegate_task")
        {
            return Ok(());
        }
        let mut fields =
            json!({"session_id":report.session,"candidate":report.text,"result":report.result});
        if let Some(evidence) = native {
            fields["workflow_citations"] = evidence.report(&report.text);
        }
        self.emit("after_agent", &report.model, fields)
    }
}

#[test]
fn brief_only_acknowledges_addressed_result_locators_in_the_prompt() -> Result<()> {
    let receipt = json!({"message_id":27,"sender":"child","thread_id":"pi-session-8","recipient":"analyst-0","delivery_state":"saved",
        "evidence_refs":["result:head-42"]});
    let progress = json!({"message_id":32,"sender":"builder","recipient":"analyst-0","delivery_state":"queued",
        "workflow_progress":true,"summary":"Checked the schema"});
    let context = brief(
        &json!({"assignment":{"title":"Storage","detail":"Check the result"},"role_id":"analyst-0",
        "untrusted_findings":[
            crate::patch(&receipt,json!({"text":"private", "evidence_refs":["result:head-42","file:private"]})),
            crate::patch(&receipt,json!({"message_id":28,"recipient":"analyst-1"})),
            crate::patch(&receipt,json!({"message_id":29,"evidence_refs":["file:private"]})),
            crate::patch(&receipt,json!({"message_id":30,"delivery_state":"observed"})),
            crate::patch(&receipt,json!({"message_id":31,"sender_copy":true})),
            crate::patch(&progress,json!({"text":"private", "evidence_refs":["result:private"]})),
            crate::patch(&progress,json!({"message_id":33,"recipient":"analyst-1"})),
            crate::patch(&progress,json!({"message_id":34,"workflow_progress":false}))
        ]}),
    )?;
    assert_eq!(context["untrusted_findings"], json!([receipt, progress]));
    let message = super::prompt::message("research_analyze", &context);
    assert!(message.contains("pi-session-8"));
    assert!(message.contains("Checked the schema"));
    assert!(message.contains("result:head-42") && !message.contains("private"));
    assert_eq!(
        crate::orchestration::mailbox::prompt_message_ids(&context),
        [27, 32]
    );
    Ok(())
}

#[test]
fn brief_preserves_implementation_locators_without_child_history() -> Result<()> {
    let delivery = json!({"status":"completed", "title":"Implement storage", "task_id":"task-8",
        "thread_id":"task-8", "candidate":"e7b204a8a4964f3d7d7f8dad510ebeafb2978b41"});
    let report = json!({"title":"Verify storage", "submission_id":"submission-1"});
    let input = json!({"assignment":{"title":"Review", "detail":"Check the returned work"},
        "untrusted_ideas":[report, crate::patch(&delivery,json!({"summary":"private", "history":["private"],"result_ref":"private"})),
            crate::patch(&delivery,json!({"status":"working"})),
            crate::patch(&delivery,json!({"candidate":null}))]});
    let context = brief(&input)?;
    assert_eq!(context["completed_children"], json!([report, delivery]));
    let message = super::prompt::message("research_analyze", &context);
    assert!(message.contains("task-8") && message.contains(crate::string(&delivery, "candidate")?));
    assert!(!message.contains("private"));
    Ok(())
}
