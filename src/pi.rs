//! Isolated Pi RPC sessions scoped to one scheduler attempt.

mod candidates;
mod direct;
pub(crate) use candidates::{CandidateUse, managed_candidate_hashes, staged_documents};
mod continuation;
mod contract;
mod development;
pub(crate) use development::tools as development_tools;
mod prompt;
pub(crate) mod research;
pub(crate) mod review_receipt;
pub(crate) mod role_session;
pub mod sessions;
mod steering;
use crate::orchestration::assignments::coordination as findings;
pub(crate) mod watchdog;
mod workflow;
pub(crate) use workflow::check_hook_budget;
mod workflow_result;

use std::env;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use crate::process::Deadline;
use crate::settings::Settings;
use crate::store::Task;
use crate::{Runtime, process, redact, tail};

const EXTENSION: &str = include_str!("../assets/pi-tools.ts");

pub(crate) fn write_tool_extension(directory: &Path, gated: bool) -> Result<std::path::PathBuf> {
    let extension = directory.join("pi-tools.ts");
    if gated {
        // Pi must not advertise our protocol command if the gate fails to load.
        fs::write(directory.join("tools.ts"), EXTENSION)?;
        fs::write(directory.join("hook-budget.ts"), workflow::BUDGET_GATE)?;
        fs::write(
            &extension,
            r#"import gate from './hook-budget.ts';
import tools from './tools.ts';
export default function (pi) { gate(pi); tools(pi); }
"#,
        )?;
    } else {
        fs::write(&extension, EXTENSION)?;
    }
    Ok(extension)
}

const OUTPUT_LIMIT: usize = 24_000_000;

pub(crate) fn context_usage_snapshot(encoded: &str) -> Result<Value> {
    let usage: Value = serde_json::from_str(encoded).context("Invalid Pi context snapshot.")?;
    ensure!(
        usage.is_object()
            && usage
                .get("tokens")
                .is_some_and(|tokens| { tokens.is_null() || tokens.as_u64().is_some() }),
        "Pi supplied an invalid context token count."
    );
    let context_window = usage["contextWindow"]
        .as_u64()
        .filter(|window| *window > 0)
        .context("Pi supplied an invalid context window.")?;
    Ok(json!({"tokens":usage["tokens"],"contextWindow":context_window}))
}

pub(crate) const RPC_ARGS: &[&str] = &[
    "--mode",
    "rpc",
    "--no-approve",
    "--no-extensions",
    "--no-mcp",
    "--no-skills",
    "--no-prompt-templates",
    "--no-context-files",
    "--offline",
];
pub(crate) const NATIVE_TOOLS: [&str; 8] = [
    "read", "write", "edit", "bash", "grep", "find", "ls", "codemode",
];

#[derive(Debug)]
pub(crate) struct Report {
    pub text: String,
    pub actions: Vec<Value>,
    dispatch: bool,
    failed_tools: std::collections::BTreeSet<String>,
    decision_conflict: bool,
    decision_receipt: Option<String>,
    pub result: Value,
    pub model: String,
    pub thinking: Option<String>,
    pub session: String,
    pub tools: usize,
}

impl Report {
    pub fn receipt(&self) -> Value {
        json!({
            "model": self.model,
            "thinking": self.thinking,
            "session": self.session,
            "tool_calls": self.tools,
        })
    }
}

#[derive(Serialize)]
struct ToolContext<'a> {
    token: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    role_event: Option<Value>,
    web_research: bool,
    web_request_limit: usize,
    #[serde(skip)]
    steering: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    live_probe_check: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    disable_evidence_tools: bool,
    max_tool_calls: usize,
    operations: Vec<Value>,
    #[serde(skip)]
    system_policy: String,
    root: &'a Path,
    #[serde(skip)]
    candidate_checkout: Option<candidates::checkout::Checkout<'a>>,
    #[serde(skip)]
    direct_baseline: Option<Value>,
    evidence: &'a [Value],
    evidence_db: Option<&'a Path>,
    task_id: Option<&'a str>,
    todo_list_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    todo_list: Option<Value>,
}

pub(crate) fn pi_command(
    settings: Option<&Settings>,
    cwd: &Path,
    context: &Path,
) -> Result<Command> {
    let mut cmd = Command::new(settings.map_or("pi", |cfg| cfg.pi_bin.as_str()));
    cmd.current_dir(cwd);
    cmd.env_clear();
    let common = [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "PI_CODING_AGENT_DIR",
    ];
    let provider_env = settings.into_iter().flat_map(|cfg| &cfg.provider_env);
    for name in common.into_iter().chain(provider_env.map(String::as_str)) {
        if !matches!(name, "ORBITA_TELEGRAM_TOKEN" | "PI_LOOP_TELEGRAM_TOKEN")
            && let Some(value) = env::var_os(name)
        {
            cmd.env(name, value);
        }
    }
    if let Some(profile) = settings
        .map(|cfg| &cfg.pi_profile)
        .filter(|path| !path.is_empty())
    {
        let path = Path::new(profile);
        let expanded = match path.strip_prefix("~") {
            Ok(relative) => env::home_dir()
                .context("Cannot resolve the Pi profile home directory.")?
                .join(relative),
            Err(_) => path.to_owned(),
        };
        cmd.env("PI_CODING_AGENT_DIR", std::path::absolute(expanded)?);
    }
    cmd.env("ORBITA_CONTEXT", context);
    Ok(cmd)
}

fn select_model(cmd: &mut Command, agent: &crate::settings::AgentConfig) {
    if let Some(model) = &agent.model {
        cmd.arg("--model").arg(model);
    }
    if let Some(thinking) = &agent.thinking {
        cmd.arg("--thinking").arg(thinking);
    }
}

impl Runtime {
    pub(crate) fn pi_version(&self) -> Result<String> {
        let view = self.private_view()?;
        let mut cmd = pi_command(Some(&self.settings), view.as_ref(), Path::new("/dev/null"))?;
        let output = process::run(
            cmd.arg("--version"),
            None,
            Duration::from_secs(10),
            2_000_000,
            Some(&self.stop),
        )?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let version = stdout.trim();
        ensure!(
            output.status.success(),
            "Pi --version failed ({}): {}",
            output.status,
            diagnostic(&String::from_utf8_lossy(&output.stderr))
        );
        ensure!(!version.is_empty(), "Pi --version returned empty output.");
        Ok(version.to_owned())
    }
    /// Run an isolated GitHub Editor Pi RPC turn with native and editor tools.
    /// The caller handles `orbita:editor:<token>` requests and returns JSON payloads
    /// matching `{text?, image_base64?, mime_type?, terminate?, error?}`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_editor_turn(
        &self,
        agent: &crate::settings::AgentConfig,
        instructions: &str,
        prompt: &str,
        operations: &[Value],
        role_tools: Option<&Value>,
        session_file: Option<&Path>,
        timeout: Duration,
        mut on_tool: impl FnMut(&str, &Value) -> Result<Value>,
    ) -> Result<(String, String)> {
        let scratch = tempfile::Builder::new()
            .prefix("orbita-editor-")
            .tempdir()?;
        // Editors receive tools and authorized task context, not a second Git worktree.
        let root = scratch.path();
        let token = crate::id();
        let system = root.join("editor-system.md");
        let extension = write_tool_extension(root, role_tools.is_some())?;
        let context_path = root.join("context.json");
        fs::write(
            &system,
            format!(
                "{instructions}{}",
                crate::workflow::capabilities::guidance(role_tools)
            ),
        )?;
        let mut context_json = json!({
            "token": token,
            "root": root,
            "operations": operations,
            "evidence": [],
            "web_request_limit": 0,
            "github_editor": true,
            "disable_evidence_tools": true,
            "max_tool_calls": self.settings.max_tool_calls,
        });
        let mut active = NATIVE_TOOLS.to_vec();
        active.retain(|name| crate::workflow::capabilities::allowed(role_tools, name));
        for op in operations {
            active.push(crate::string(op, "name")?);
        }
        if role_tools.is_some() {
            context_json["role_active_tools"] = json!(active);
        }
        fs::write(&context_path, serde_json::to_vec(&context_json)?)?;
        let mut cmd = pi_command(Some(&self.settings), root, &context_path)?;
        cmd.args(RPC_ARGS)
            .arg("--tools")
            .arg(active.join(","))
            .env("TMPDIR", root);
        if let Some(path) = session_file {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            cmd.arg("--session").arg(path);
        } else {
            cmd.arg("--no-session");
        }
        cmd.arg("--extension").arg(&extension);
        cmd.arg("--append-system-prompt").arg(&system);
        select_model(&mut cmd, agent);
        let deadline = Deadline::new(timeout, Some(&self.stop), "github_editor");
        let idle = Duration::from_secs(self.settings.pi_idle_timeout.clamp(30, 1800) as u64);
        let mut contract = RpcContract::new(&token, OUTPUT_LIMIT);
        contract.active_tools = &active;
        contract.operations = operations;
        contract.role_tools = role_tools;
        let report =
            exchange_with_limits(cmd, contract, prompt, &deadline, idle, |_id, record| {
                if record["loop_request"] == "hook_budget" && role_tools.is_some() {
                    return Ok(Some("allowed".into()));
                }
                if record["loop_request"] == "editor" {
                    let raw = record["placeholder"].as_str().unwrap_or("{}");
                    let req: Value = serde_json::from_str(raw)
                        .unwrap_or_else(|_| json!({"name": "", "args": {}}));
                    let name = req["name"].as_str().unwrap_or_default();
                    let args = req.get("args").unwrap_or(&Value::Null);
                    ensure!(
                        operations.iter().any(|op| op["name"] == name),
                        "Unauthorized editor operation {name}."
                    );
                    let reply = match on_tool(name, args) {
                        Ok(value) => value,
                        Err(err) => json!({"error": redact(&format!("{err:#}"))}),
                    };
                    return Ok(Some(reply.to_string()));
                }
                Ok(None)
            })?;
        Ok((report.session, report.text))
    }

    pub(crate) fn ask(
        &self,
        phase: &str,
        tree: &Path,
        run: &str,
        context: &Value,
        task: Option<&Task>,
    ) -> Result<Report> {
        self.ask_scoped(
            phase,
            tree,
            run,
            context,
            task,
            Duration::from_secs(self.settings.timeout.try_into()?),
        )
        .map_err(|error| {
            if phase == "brainstorm_verify" {
                error.context(ReviewFailure {
                    role_id: context["role_id"].as_str().unwrap_or("verifier").to_owned(),
                    direction: context["review_direction"]
                        .as_str()
                        .unwrap_or("whole")
                        .to_owned(),
                })
            } else {
                error
            }
        })
    }

    pub(crate) fn ask_with_deadline(
        &self,
        phase: &str,
        tree: &Path,
        run: &str,
        context: &Value,
        task: &Task,
        timeout: Duration,
    ) -> Result<Report> {
        self.ask_scoped(phase, tree, run, context, Some(task), timeout)
    }

    fn ask_scoped(
        &self,
        phase: &str,
        tree: &Path,
        run: &str,
        context: &Value,
        task: Option<&Task>,
        timeout: Duration,
    ) -> Result<Report> {
        let deadline = Deadline::new(timeout, Some(&self.stop), "Pi action");
        let workflow = workflow::Binding::open(self, task, phase, context)?;
        let mut configured = workflow
            .as_ref()
            .map(|w| w.configure(context))
            .transpose()?;
        // A copied author context must not route or acknowledge research mail
        // in an independent development review.
        let reviewing = matches!(phase, "review" | "pr_review");
        if reviewing && let Some(Value::Object(fields)) = &mut configured {
            fields.remove("untrusted_findings");
            fields.remove("untrusted_disputes");
        }
        let context = configured.as_ref().unwrap_or(context);
        let workflow_research = phase == "research_analyze";
        let native_search = workflow
            .as_ref()
            .is_some_and(|w| w.native_question.is_some());
        let brainstorming = phase.starts_with("brainstorm_")
            || matches!(phase, "research_analyze" | "research_supervise");
        let delivery = task.is_some_and(|task| {
            task.brainstorming_delivery() || (brainstorming && task.research_phase())
        });
        let draft_phase =
            delivery && matches!(phase, "brainstorm_overall" | "brainstorm_synthesize");
        let conversation = matches!(phase, "telegram_ask" | "telegram_btw");
        let side = phase == "telegram_btw";
        if task.is_some_and(|task| task.mode == crate::store::TaskMode::Brainstorming) {
            ensure!(
                brainstorming || conversation,
                "Brainstorming projects accept research and conversation actions."
            );
        }
        let checklist_review = phase == "review" && contract::review::uses_checklist(context);
        let tree = tree.canonicalize()?;
        let authoring = matches!(phase, "brainstorm_overall" | "brainstorm_synthesize");
        let candidate_phase =
            (task.is_some() && authoring) || (delivery && phase == "brainstorm_verify");
        let writer = phase == "implement" || authoring;
        let checkout = if !native_search && tree == self.root {
            Some(match task {
                Some(owner) => self.role_workspace(
                    owner,
                    context["base"].as_str(),
                    !writer && !candidate_phase,
                )?,
                None => self.session_worktree(None, context["base"].as_str(), false)?,
            })
        } else {
            None
        };
        let private = native_search.then(|| self.private_view()).transpose()?;
        let tree = match private.as_ref().or(checkout.as_ref()) {
            Some(view) => view.as_ref().canonicalize()?,
            None => tree,
        };
        let request_token = crate::id();
        let mut scope = ToolContext {
            token: &request_token,
            role_event: None,
            steering: false,
            live_probe_check: false,
            disable_evidence_tools: false,
            web_request_limit: self.settings.web_request_limit,
            max_tool_calls: self.settings.max_tool_calls,
            web_research: native_search,
            operations: vec![],
            system_policy: String::new(),
            root: &tree,
            direct_baseline: None,
            candidate_checkout: None,
            evidence: &[],
            evidence_db: task
                .filter(|_| !brainstorming && !conversation && !reviewing)
                .map(|_| self.store.path.as_path()),
            task_id: task.filter(|_| !conversation).map(|t| t.id.as_str()),
            todo_list_enabled: false,
            todo_list: None,
        };
        let role = if workflow_research {
            crate::orchestration::research::display_title(&context["assignment"])
        } else if brainstorming {
            crate::brainstorming::role_name(phase)
        } else {
            phase
        };
        let session_role = if brainstorming && delivery {
            role_session::identity(phase, context)
        } else {
            context["role_id"].as_str().unwrap_or(role)
        };
        let trace = |identity: &SessionIdentity, mut event: Value| {
            let script_call =
                event["toolName"] == "codemode" || event["parentToolCallId"].is_string();
            if matches!(
                event["type"].as_str(),
                Some("tool_execution_start" | "tool_execution_end")
            ) && (script_call || (!brainstorming && !conversation))
            {
                let parent = event["parentToolCallId"].take();
                event = json!({"type":event["type"],"toolName":event["toolName"],"toolCallId":event["toolCallId"],"isError":event["isError"]});
                if parent.is_string() {
                    event["parent_tool_call_id"] = parent;
                }
            }
            if (brainstorming || conversation) && !script_call {
                match event["type"].as_str() {
                    Some("message_end") => {
                        let message = &event["message"];
                        event = json!({"type":"message_end","message":{
                            "role":message["role"],"usage":message["usage"],"provider":message["provider"],
                            "stopReason":message["stopReason"],"provider_policy":policy_refusal(message),
                            "model":message["model"],"responseModel":message["responseModel"],
                            "thinkingLevel":message["thinkingLevel"],"providerThinkingLevel":message["providerThinkingLevel"]}});
                    }
                    Some("agent_start" | "loop_prompt_sent") => {
                        event = json!({"type":event["type"]});
                    }
                    Some("tool_execution_end") if brainstorming => {
                        let details = &event["result"]["details"];
                        if phase == "brainstorm_verify"
                            && let Some(owner_task) = task
                        {
                            review_receipt::observe_tool(
                                &self.store,
                                owner_task,
                                run,
                                &review_scope(phase, role, context, owner_task, &identity.session),
                                &request_token,
                                &event,
                            )?;
                        }
                        let mut receipt = json!({"phase":phase,"role":role,"role_id":context["role_id"],"outer_phase":task.map(|t| &t.phase),"type":"tool_execution_end","toolName":event["toolName"],"toolCallId":event["toolCallId"],"isError":event["isError"]});
                        if let (
                            Some(accepted),
                            Some(
                                status @ ("pending" | "duplicate" | "recorded" | "conflict"
                                | "revised"),
                            ),
                        ) = (
                            details["accepted"].as_bool(),
                            details["business_status"].as_str(),
                        ) {
                            receipt["accepted"] = json!(accepted && event["isError"] == false);
                            receipt["attempted_receipt_id"] =
                                details["attempted_receipt_id"].clone();
                            receipt["business_status"] = json!(status);
                            if let Some(id) = details["receipt_id"].as_str() {
                                receipt["receipt_id"] = json!(id);
                            }
                            if let Some(id) = details["preceding_receipt_id"].as_str() {
                                receipt["preceding_receipt_id"] = json!(id);
                            }
                        }
                        event = receipt;
                    }
                    Some("compaction_end") => (),
                    Some("context_usage") => {
                        event =
                            json!({"type":"context_usage","contextUsage":event["contextUsage"]});
                    }
                    _ => return Ok(()),
                }
            }
            if event["type"] == "compaction_end" {
                // Pi can route the summary to a different model. The result reports its usage only.
                event = json!({"type":"compaction_end", "loop_role":role, "reason":event["reason"],
                        "aborted":event["aborted"], "result":{"usage":event["result"]["usage"]}});
            } else if matches!(
                event["type"].as_str(),
                Some(
                    "loop_prompt_sent"
                        | "agent_start"
                        | "message_end"
                        | "context_usage"
                        | "tool_execution_start"
                        | "tool_execution_end"
                )
            ) {
                event["loop_role"] = role.into();
                event["loop_model"] = identity.model.as_str().into();
                event["loop_thinking"] = identity.thinking.as_deref().into();
            }
            if event["loop_role"].is_string() {
                event["loop_session_role"] = json!(session_role);
                event["loop_session_id"] = json!(identity.session);
                event["loop_phase"] = json!(phase);
            }
            if phase == "implement" && event["type"] == "loop_prompt_sent" {
                event["repair_history"] = json!(self.settings.repair_history);
                event["repair_hints"] = json!(
                    context["untrusted_repair_history"]
                        .as_array()
                        .map_or(0, Vec::len)
                );
            }
            if conversation {
                event["interaction_id"] = context["request_id"].clone();
            }
            redact_value(&mut event);
            self.store
                .event("pi_trace", event, task.filter(|_| !side), Some(run))
        };
        let research_request = task.filter(|_| native_search).map(|task| {
            research::NativeSearch::new(task, run, context["role_id"].as_str().unwrap_or(role))
        });
        let full_context = context;
        let mut context = if native_search {
            json!({})
        } else if workflow_research {
            workflow::brief(full_context)?
        } else {
            full_context.clone()
        };
        let lead = task
            .filter(|_| !native_search)
            .and_then(|t| continuation::Thread::open(t, phase, full_context));
        if let Some(thread) = &lead {
            thread.restore(self, &mut context)?;
        }
        let mut mailbox = match task {
            Some(owner) if brainstorming && !workflow_research => {
                findings::Mailbox::open(self, owner, run, phase, full_context, &mut context)?
            }
            _ => None,
        };
        let candidate = if draft_phase {
            Some(candidates::Writer::open(
                candidates::Workspace::new(&tree, full_context),
                &self.store,
                task.context("Missing brainstorming task.")?,
                run,
                phase,
                full_context["role_id"].as_str().unwrap_or(role),
                &mut context,
            )?)
        } else {
            None
        };
        if let Some(tree) = checkout.as_ref().filter(|_| candidate_phase) {
            let docs = if authoring {
                candidate.as_ref().map_or(&[][..], |w| w.restored())
            } else {
                full_context["untrusted_candidate_documents"]
                    .as_array()
                    .map_or(&[][..], Vec::as_slice)
            };
            let owner = task.context("Missing candidate owner.")?;
            let intent = &owner.data["deliverable_intent"];
            let mut checkout_context = full_context.clone();
            checkout_context["deliverable_intent"] = intent.clone();
            if intent["kind"] == "direct_paths" {
                ensure!(
                    intent["scope"] == "task_worktree"
                        && intent["paths"]
                            .as_array()
                            .is_some_and(|paths| !paths.is_empty()
                                && docs.iter().all(|doc| paths.contains(&doc["path"]))),
                    "Missing or mismatched direct write grant."
                );
                let guard = direct::prepare(self, owner, tree.as_ref(), docs)?;
                checkout_context["direct_archive"] = guard["archive"].clone();
                scope.direct_baseline = Some(guard);
                checkout_context["delivery_intent"] = json!("direct_paths");
            } else {
                checkout_context["delivery_intent"] = json!("staged");
            }
            scope.candidate_checkout = Some(candidates::checkout::Checkout::open(
                tree.as_ref(),
                crate::brainstorming::staging_revision(owner),
                authoring,
                docs,
                &checkout_context,
            )?);
        }
        let attachments = if workflow_research {
            // Result locators must enter the actual prompt before delivery is
            // recorded. Paging them into a separate evidence store cannot do that.
            Vec::new()
        } else if brainstorming {
            crate::brainstorming::evidence::prepare(&mut context, Vec::new())
        } else if reviewing {
            // Let the reviewer page through the current check receipts without exposing agent traces.
            task.and_then(|task| task.data["validation"]["checks"].as_object())
                .into_iter().flatten().enumerate()
                .map(|(i, (name, result))| json!({"id":i+1,"kind":"check_receipt","name":name,"result":result}))
                .collect()
        } else {
            Vec::new()
        };
        scope.evidence = &attachments;
        // Brainstorming has no event database access. Empty attachment indexes
        // cannot answer queries, so keep their tools off the opening turn.
        scope.disable_evidence_tools = brainstorming && attachments.is_empty();
        if matches!(phase, "plan" | "review" | "pr_review") {
            let mut commands = json!({});
            for check in &self.settings.checks {
                commands[&check.name] = json!({"untrusted_argv":check.argv.iter().map(|arg| redact(arg)).collect::<Vec<_>>()});
            }
            context["registered_checks"] = commands;
        }
        let orch_node = if let Some(id) = full_context.get("orch_node_id").filter(|v| !v.is_null())
        {
            let owner = task.context("Missing workflow task for the assignment thread.")?;
            let node = self.store.read(|db| {
                crate::orchestration::dag::get_node(
                    db,
                    id.as_str().context("Invalid assignment thread.")?,
                )
            })?;
            let generation = full_context["assignment"]
                .get("assignment_generation")
                .or_else(|| full_context.get("assignment_generation"))
                .or_else(|| full_context.get("generation"));
            ensure!(
                node.root_task_id == owner.id
                    && node.task_revision == owner.revision
                    && node.plan_version == crate::orchestration::dag::plan_version(owner)
                    && node.work_state != crate::orchestration::model::WorkState::Cancelled
                    && (node.parent_id.is_none()
                        || generation.and_then(Value::as_u64) == Some(node.generation)),
                crate::store::StaleTask(owner.id.clone())
            );
            Some(node)
        } else {
            None
        };
        scope.steering = !native_search && orch_node.is_some();
        scope.operations = if conversation {
            crate::interaction::tools(side, &context)
        } else if brainstorming {
            crate::brainstorming::tools(phase, delivery, full_context)
        } else {
            development::tools(phase, &context)
        };
        if phase == "implement"
            && task.is_some()
            && !self.settings.checks.is_empty()
            && full_context["base"].is_string()
        {
            let checks: Vec<_> = self
                .settings
                .checks
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            scope.live_probe_check = true;
            scope.operations.push(json!({
                "name": "probe_check",
                "description": "Run a registered check read-only on base or candidate. Compare exit status, assertions and output to test a premise.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["check", "target"],
                    "properties": {
                        "check": {"type": "string", "enum": checks},
                        "target": {"type": "string", "enum": ["base", "candidate"]},
                        "premise": {"type": "string", "minLength": 1},
                        "observation": {"type": "string", "minLength": 1}
                    }
                }
            }));
        }
        if let Some(writer) = &candidate {
            writer.add_tools(&mut scope.operations);
        } else if phase == "brainstorm_verify" && full_context["untrusted_inspection"].is_object() {
            scope.operations.push(candidates::preflight::tool());
        }
        if let Some(thread) = &lead {
            scope.operations.push(thread.tool());
        }
        if native_search {
            // No repository, saved plans, thread tools or steering in a public search.
            scope.operations.clear();
            scope.disable_evidence_tools = true;
            scope.task_id = None;
        } else if let Some(w) = &workflow {
            scope.operations.retain(|operation| {
                crate::workflow::capabilities::allowed(
                    w.role_tools(),
                    operation["name"].as_str().unwrap(),
                )
            });
            w.restore_answers(full_context, &mut context);
            if let Some(feedback) =
                crate::workflow::lifecycle::feedback(self, w.task, phase, full_context)?
            {
                workflow::add_feedback(&mut context, feedback);
            }
        }
        let session_cwd = scope
            .candidate_checkout
            .as_ref()
            .map_or(tree.as_path(), |c| c.session_dir.as_path());
        let github = self.settings.github.is_some() && task.is_none_or(|t| t.parent_id.is_none());
        scope.system_policy = if workflow_research {
            "Investigate the assigned brief. For completed child reports use thread_list to locate the children and thread_read with view=result to check their findings. For cancelled children respect the cancellation and do not reassign their work. Return a complete final reply with evidence, applicability, counterexamples and remaining gaps. The runtime records the settled reply.".into()
        } else if brainstorming {
            format!(
                "{}\n{}",
                crate::brainstorming::SYSTEM_POLICY,
                crate::brainstorming::instruction(phase, &context, &scope.operations)
            )
        } else if conversation {
            crate::interaction::instructions(side, &context)
        } else {
            contract::instructions(
                phase,
                github,
                &context,
                self.settings.planning_focus,
                &scope.operations,
            )?
        };
        if !brainstorming {
            scope.system_policy.push_str(contract::SYSTEM);
            if lead.is_some() {
                scope.system_policy.push_str("\nUse remember_decision for significant design constraints or diagnostic evidence. Independent reviewers do not.");
            }
        }
        review_receipt::allow_revision(&mut scope.operations);
        if context.get("untrusted_findings").is_some() {
            scope.system_policy.push_str("\nResolve conflicts between messages and reports against primary evidence. Preserve counterexamples that could change the conclusion. A saved message is not delivered until this prompt lists its receipt. Material disputes stay unresolved until an adjudication cites the message id, rationale, and affected goals. A retraction stays on the original report and is attached when that report is read.");
        }
        if !scope.evidence.is_empty() && !scope.disable_evidence_tools {
            scope.system_policy.push_str(if reviewing {
                "\nUse search_evidence and read_evidence for current check receipts by name. Trace each relevant assertion to the behavior it exercises."
            } else {
                "\nUse search_evidence to locate material and read_evidence with current IDs and next_offset to inspect it. Index excerpts are only leads."
            });
        }
        if !native_search {
            if phase == "research_analyze"
                && task.is_some_and(|t| t.data["action_error"]["kind"] == "rpc_idle")
            {
                scope.system_policy.push_str("\nA previous research run timed out. Keep this pass bounded. Use existing reports and measurements first, inspect only missing evidence, and submit findings with explicit limits instead of repeating a full scan.");
            }
            if brainstorming && scope.task_id.is_some() {
                scope.system_policy.push_str("\nFor document inventories use list_files(measure=true) per directory. Sum the returned counts using one consistent unit. Read targeted passages for content and avoid loading whole trees or probing invalid offsets.");
            }
            scope
                .system_policy
                .push_str("\nUse registered checks for workflow verification and report any gaps.");
            if let Some(co) = &scope.candidate_checkout {
                scope.system_policy.push_str(if co.authoring {
                    " Write deliverables here and use relative paths for inspect_candidate and request_review."
                } else {
                    " Review the submitted files here without editing them."
                });
            }
        }
        if let Some(fields) = context.as_object_mut() {
            fields.remove("manager_contract");
            fields.remove("manager_session_file");
        }
        if matches!(
            phase,
            "brainstorm_verify" | "brainstorm_overall" | "brainstorm_synthesize"
        ) && let Some(owner_task) = task
        {
            let mut findings = review_receipt::visible_findings(
                &self.store,
                owner_task,
                context["base"]
                    .as_str()
                    .or_else(|| full_context["base"].as_str()),
                context["version"]
                    .as_i64()
                    .or_else(|| full_context["version"].as_i64()),
            )?;
            if phase == "brainstorm_verify"
                && let Some(items) = findings["items"].as_array_mut()
            {
                let review = review_scope(phase, role, full_context, owner_task, "");
                items.retain(|row| review_receipt::same_scope(row, &review));
            }
            if findings["items"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
            {
                if phase == "brainstorm_verify"
                    && crate::array_items(&findings["items"])
                        .any(|row| row["business_status"] == "conflict")
                {
                    context["review_conflict_retry"] = json!(true);
                    scope.system_policy.push_str("\nClarify only the conflicting decisions on this frozen candidate. Check each preserved finding against its evidence, resolve the disagreement, and submit one explicit decision. Returning for changes requires no repetition of prior checks. Approval still requires a fresh check of every candidate document.");
                }
                context["untrusted_review_findings"] = findings;
                scope.system_policy.push_str(if phase == "brainstorm_verify" {
                    "\nUnsettled review findings in the prompt are clues, not a formal approval or return. Keep every item. Repeat the recorded decision to settle it, or set revises to its receipt id. A conflicting call must not replace the preceding receipt."
                } else {
                    "\nPreserved review findings stay visible, including ones that conflicted. They are not an extra approval. Address each item."
                });
            }
        }
        if let Some(w) = &workflow {
            w.apply_policy(&mut scope.system_policy);
        }
        let agent = if let Some(w) = &workflow {
            w.profile.as_str()
        } else if conversation {
            crate::string(&context, "role_model")?
        } else if phase == "research_supervise" && task.is_some_and(Task::can_delegate) {
            "plan"
        } else if brainstorming {
            crate::brainstorming::model_role(phase)
        } else {
            role
        };
        let selected = workflow
            .as_ref()
            .map(|w| w.agent.clone())
            .unwrap_or_else(|| self.settings.agent(agent));

        let dev_turn = matches!(phase, "plan" | "implement") && orch_node.is_none();
        let mut turn = if brainstorming && delivery && !native_search {
            let owner = task.context("Missing session owner")?;
            let isolated = crate::orchestration::assignments::coordination::isolated(owner);
            let requester = (phase == "research_supervise" && isolated)
                .then(|| full_context["researcher"].as_str())
                .flatten();
            let mut partition = json!([full_context["base"], full_context["version"], requester]);
            if authoring
                && owner.data["action_error"]["message"]
                    .as_str()
                    .is_some_and(|s| s.contains("Draft recovery required"))
            {
                partition
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"recovery":run}));
            }
            if let Some(epoch) = owner.data["work_state"]["epoch"]
                .as_i64()
                .filter(|n| *n > 1)
            {
                partition
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"epoch":epoch}));
            }
            if phase == "research_analyze"
                && let Some(generation) =
                    full_context["assignment"]["assignment_generation"].as_u64()
            {
                partition
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"assignment_generation":generation}));
            }
            if phase == "brainstorm_verify" {
                partition
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"review_run":run}));
            }
            Some(role_session::Turn::open(
                self,
                owner,
                session_role,
                &partition,
                &selected,
                session_cwd,
                &context,
            )?)
        } else if dev_turn {
            let owner = task.context("Missing dev session owner")?;
            let dev_role = "dev_worker";
            let partition_base = context["base"]
                .as_str()
                .or_else(|| owner.data["base"].as_str())
                .unwrap_or_default();
            let partition = json!(["dev", partition_base]);
            Some(role_session::Turn::open(
                self, owner, dev_role, &partition, &selected, &tree, &context,
            )?)
        } else {
            None
        };
        // Only this task's authoring turn can receive its development inbox.
        // Keep it out of shared hook, tool and reviewer contexts.
        let mut prompt_input = workflow.as_ref().map(|_| workflow::prompt_input(&context));
        if dev_turn && let (Some(binding), Some(input)) = (&workflow, &mut prompt_input) {
            let messages = self
                .store
                .read(|db| crate::workflow::threads::development_inbox(db, binding.task))?;
            if !messages.is_empty() {
                input["untrusted_development_messages"] = Value::Array(messages);
            }
        }
        let prompt_input = prompt_input.as_ref().unwrap_or(&context);
        let (session_file, prompt) = if let Some(question) =
            workflow.as_ref().and_then(|w| w.native_question.as_ref())
        {
            // Always use a new recording, even for a retry of the same assignment.
            (sessions::new_path(&self.store)?, question.clone())
        } else if let Some(turn) = &mut turn {
            if dev_turn {
                scope.system_policy = format!("Loop action: {phase}\n{}", scope.system_policy);
                (turn.path.clone(), turn.prompt(phase, prompt_input))
            } else {
                turn.index_pages(&context, scope.evidence);
                scope.role_event = Some(turn.event(phase, full_context));
                scope.system_policy = format!("Loop role: {}\n{}", turn.role, scope.system_policy);
                (turn.path.clone(), turn.prompt(phase, prompt_input))
            }
        } else {
            scope.system_policy = format!("Loop action: {phase}\n{}", scope.system_policy);
            (
                sessions::new_path(&self.store)?,
                prompt::message(phase, prompt_input),
            )
        };

        let events = workflow.as_ref().map(|binding| workflow::Events {
            rt: self,
            binding,
            run,
            phase,
            context: full_context,
            session_file: &session_file,
            cwd: session_cwd,
        });
        let mut direct_receipt: Option<Value> = None;
        let mut native_evidence = native_search.then(research::Evidence::default);
        let mut dispatching_children = false;
        let mut reservations = crate::orchestration::delegation::Reservations::default();
        let mut rejected_batch = None;
        let owner = task.filter(|_| !side);
        let todo_role = full_context["orch_node_id"]
            .as_str()
            .or_else(|| owner.map(|task| task.id.as_str()))
            .unwrap_or_default();
        let todo_list_enabled = !native_search && workflow.is_some();
        scope.todo_list_enabled = todo_list_enabled;
        if todo_list_enabled && let Some(owner_task) = owner {
            scope.todo_list = self
                .store
                .read(|db| db.latest_todo_list_for_role(owner_task, todo_role))?;
        }
        let mut failed_calls = Vec::new();
        let mut review_reads = Vec::new();
        let mut review_commands = crate::brainstorming::review::ReviewCommands::default();
        let mut started_todo_calls = std::collections::HashSet::<String>::new();
        let mut orch_cursor: i64 = 0;
        let mut orch_changes: u64 = 0;
        let live_steer_node = orch_node.as_ref().filter(|_| !native_search);
        let mut draft_session = None;
        let mut operator_inbox = None;
        let observe = |identity: &SessionIdentity,
                       mut event: Value,
                       tools: &[&str]|
         -> Result<Option<String>> {
            if let Some(node) = live_steer_node {
                if event["type"] == "message_end" && event["message"]["role"] == "assistant" {
                    // Pi can terminate on the first successful dispatch receipt. Validate
                    // all sibling briefs together before acknowledging any of them.
                    let proposals: Vec<_> = crate::array_items(&event["message"]["content"])
                        .filter(|b| b["type"] == "toolCall" && b["name"] == "delegate_task")
                        .map(|b| json!({"name":"delegate_task","args":b["arguments"]}))
                        .collect();
                    rejected_batch = if proposals.is_empty() {
                        None
                    } else {
                        crate::brainstorming::dispatch_plan(phase, full_context, &proposals)
                            .and_then(|frame| {
                                crate::orchestration::research::validate(&frame, full_context)
                            })
                            .err()
                            .map(|err| crate::redact(&err.to_string()))
                    };
                }
                if event["type"] == "loop_prompt_sent"
                    && let Some(owner) = task
                {
                    operator_inbox = Some(crate::workflow::threads::operator::Inbox::open(
                        self,
                        owner,
                        run,
                        node,
                        &identity.session,
                    ));
                }
                if event["type"] == "loop_delivery"
                    && event["ids"][0].is_string()
                    && let Some(inbox) = operator_inbox.as_mut()
                {
                    inbox.confirm(self, &event)?;
                    return Ok(None);
                }
                if event["type"] == "loop_inbox" {
                    if let Some(inbox) = operator_inbox.as_mut()
                        && let Some(batch) = inbox.pull(self)?
                    {
                        return Ok(Some(batch));
                    }
                    let current = crate::orchestration::mailbox::change_counter();
                    if current == orch_changes && orch_cursor > 0 {
                        return Ok(None);
                    }
                    let msgs = self.store.read(|db| {
                        crate::orchestration::mailbox::pull_live_steer(
                            db,
                            &node.node_id,
                            node.generation,
                            orch_cursor,
                        )
                    })?;
                    orch_changes = current;
                    if let Some(last) = msgs.last() {
                        orch_cursor = last.id;
                    }
                    if msgs.is_empty() {
                        return Ok(None);
                    }
                    let wire: Vec<Value> = msgs.iter().map(|m| m.to_wire_json()).collect();
                    return Ok(Some(serde_json::to_string(&wire)?));
                }
                if event["type"] == "loop_delivery"
                    && let Some(owner_task) = task
                {
                    let ids: Vec<i64> = crate::array_items(&event["ids"])
                        .filter_map(Value::as_i64)
                        .collect();
                    if let Some(state) = event["status"]
                        .as_str()
                        .and_then(|s| crate::orchestration::model::DeliveryState::parse(s).ok())
                    {
                        self.store.write(|db| {
                            crate::orchestration::mailbox::record_delivery(
                                db,
                                owner_task,
                                Some(run),
                                &node.node_id,
                                &identity.session,
                                &ids,
                                state,
                                event["summary"].as_str().unwrap_or(""),
                            )
                        })?;
                    }
                    return Ok(None);
                }
            }
            if event["type"] == "loop_prompt_sent"
                && let Some(owner_task) = task
            {
                if dev_turn && prompt_input["untrusted_development_messages"].is_array() {
                    self.store.write(|db| {
                        crate::workflow::threads::observe_development(
                            db,
                            owner_task,
                            run,
                            &identity.session,
                            prompt_input,
                        )
                    })?;
                }
                let ids = crate::orchestration::mailbox::prompt_message_ids(prompt_input);
                if !ids.is_empty() {
                    self.store.write(|db| {
                        crate::orchestration::mailbox::record_context_entry(
                            db,
                            owner_task,
                            run,
                            &identity.session,
                            prompt_input,
                            &ids,
                        )?;
                        Ok(())
                    })?;
                }
            }
            if let Some(mail) = mailbox.as_mut() {
                if event["type"] == "loop_prompt_sent" {
                    mail.observe_initial(&identity.session)?;
                }
                if event["type"] == "loop_inbox" {
                    return if mail.researcher {
                        mail.steer()
                    } else {
                        Ok(None)
                    };
                }
                if event["type"] == "loop_delivery" {
                    mail.receipt(&identity.session, &event)?;
                    return Ok(None);
                }
            }
            if event["type"] == "extension_ui_request" {
                let input = &event["placeholder"];
                let request = event["loop_request"].as_str();
                ensure!(
                    !native_search || matches!(request, Some("citations" | "hook_budget")),
                    "Only citations and local tool permits are allowed during native search."
                );
                match request {
                    Some("hook_budget") => {
                        let hooks = events.as_ref().context("Missing workflow tool scope")?;
                        ensure!(
                            hooks.binding.needs_tool_gate(scope.max_tool_calls),
                            "Unexpected tool permit request"
                        );
                        workflow::check_hook_budget(
                            self,
                            hooks.binding.task,
                            run,
                            &identity.session,
                            event["tool_attempts"]
                                .as_u64()
                                .context("Missing tool count")?
                                as usize,
                        )?;
                        return Ok(Some("allowed".into()));
                    }
                    Some("workflow") => {
                        let hooks = events
                            .as_ref()
                            .context("No workflow bound to this session.")?;
                        let payload =
                            match hooks.call(event["placeholder"].take(), &identity.session, tools)
                            {
                                Ok(value) if value["waiting"] == true => {
                                    return Err(crate::workflow::decision::Waiting.into());
                                }
                                Ok(value) => value,
                                Err(error) if error.is::<crate::store::StaleTask>() => {
                                    return Err(error);
                                }
                                Err(error) => json!({"error":crate::redact(&format!("{error:#}"))}),
                            };
                        return Ok(Some(payload.to_string()));
                    }
                    Some("orch") => {
                        let binding = workflow
                            .as_ref()
                            .context("Delegation requires a workflow.")?;
                        ensure!(
                            input["name"] == "delegate_task"
                                && scope
                                    .operations
                                    .iter()
                                    .any(|op| op["name"] == "delegate_task"),
                            "Delegation is not authorized in this session."
                        );
                        if let Some(reason) = &rejected_batch {
                            return Ok(Some(json!({"error":reason,"recorded":false}).to_string()));
                        }
                        let result = reservations.stage(
                            &request_token,
                            input,
                            full_context,
                            binding.task.mode.is_development(),
                            orch_node.is_some(),
                        );
                        let payload = match result {
                            Ok(value) => {
                                dispatching_children = true;
                                value
                            }
                            Err(err) => {
                                json!({"error":crate::redact(&err.to_string()),"recorded":false})
                            }
                        };
                        return Ok(Some(payload.to_string()));
                    }
                    Some("probe_check") if scope.live_probe_check => {
                        let owner_task = task.context("Missing task for probe_check.")?;
                        let payload = (|| -> Result<Value> {
                            let args: Value = serde_json::from_str(
                                input.as_str().context("Missing probe_check arguments.")?,
                            )?;
                            let check_name = crate::string(&args, "check")?;
                            let target = crate::string(&args, "target")?;
                            ensure!(
                                matches!(target, "base" | "candidate"),
                                "probe_check target must be 'base' or 'candidate'."
                            );
                            let check = self
                                .settings
                                .checks
                                .iter()
                                .find(|c| c.name == check_name)
                                .with_context(|| format!("Unknown registered check {check_name:?}."))?;
                            let base = crate::string(full_context, "base")?;
                            let (head, result) = if target == "base" {
                                let probe_tree = self.worktree(base)?;
                                (
                                    base.to_owned(),
                                    self.run_registered_check(probe_tree.as_ref(), check, false)?,
                                )
                            } else {
                                (
                                    owner_task
                                        .data["candidate"]
                                        .as_str()
                                        .or_else(|| owner_task.data["checkpoint"].as_str())
                                        .unwrap_or(base)
                                        .to_owned(),
                                    self.run_registered_check(&tree, check, false)?,
                                )
                            };
                            let excerpt = crate::workspace::check_output_excerpt(
                                result["output"].as_str().unwrap_or_default(),
                                2000,
                            );
                            let record = json!({
                                "check": check.name,
                                "target": target,
                                "head": head,
                                "premise": args["premise"].as_str().map(redact),
                                "disconfirming_observation": args["observation"].as_str().map(redact),
                                "result": {
                                    "exit": result["exit"],
                                    "assertions": result["assertions"],
                                    "assertion_error": result["assertion_error"],
                                    "output_excerpt": excerpt,
                                },
                                "live": true,
                            });
                            self.store.event(
                                "repair_premise_checked",
                                record,
                                Some(owner_task),
                                Some(run),
                            )?;
                            let text = format!(
                                "Check {} ({} @ {}) exit code: {}\nAssertions: {}\nOutput excerpt:\n{}",
                                check.name,
                                target,
                                head,
                                result["exit"],
                                result["assertions"],
                                excerpt,
                            );
                            Ok(json!({"ok": true, "text": text}))
                        })()
                        .unwrap_or_else(|err| json!({"error": redact(&format!("{err:#}"))}));
                        return Ok(Some(payload.to_string()));
                    }
                    Some("candidate") if draft_phase || phase == "brainstorm_verify" => {
                        let op: Value = serde_json::from_str(
                            input.as_str().context("Missing candidate request.")?,
                        )?;
                        let actions = event["prior_actions"]
                            .as_array()
                            .context("Missing candidate operations.")?;
                        let checked = if let Some(writer) = &candidate {
                            let checkout = scope
                                .candidate_checkout
                                .as_ref()
                                .context("Candidate preview requires an authoring checkout.")?;
                            writer.preview(actions.clone(), op, checkout)
                        } else if matches!(
                            op["name"].as_str(),
                            Some("approve_review" | "request_changes")
                        ) {
                            let gaps = crate::brainstorming::evidence::decision_gaps(
                                full_context,
                                actions,
                                op["name"] == "approve_review",
                            );
                            if !gaps.is_empty() {
                                Ok(json!({"pending": gaps}))
                            } else if let Some(owner_task) = task {
                                let mut admission = self.store.write(|db| {
                                    review_receipt::admit(
                                        db,
                                        owner_task,
                                        run,
                                        &review_scope(
                                            phase,
                                            role,
                                            full_context,
                                            owner_task,
                                            &identity.session,
                                        ),
                                        op["call_id"].as_str().unwrap_or_default(),
                                        op["name"].as_str().unwrap_or_default(),
                                        &op["args"],
                                    )
                                })?;
                                admission["pending"] = json!([]);
                                Ok(admission)
                            } else {
                                Ok(json!({"pending": gaps}))
                            }
                        } else {
                            candidates::preflight::reviewed(full_context, &op, &tree)
                        };
                        let answer = match checked {
                            Ok(report) => report,
                            Err(error) => json!({"error":format!("{error:#}")}),
                        };
                        return Ok(Some(answer.to_string()));
                    }
                    Some("submission")
                        if brainstorming
                            || (phase == "plan" && task.is_some_and(Task::research_phase)) =>
                    {
                        let owner_task = task.context("Missing task for read_submission.")?;
                        let payload: Value = (|| -> Result<Value> {
                            let call: Value = serde_json::from_str(
                                input.as_str().context("Missing read_submission payload.")?,
                            )?;
                            let name = crate::string(&call,"name")?;
                            ensure!(scope.operations.iter().any(|op| op["name"] == name),
                                "Operation {name} is not authorized for {phase}.");
                            let args = &call["args"];
                            match name {
                                "amend_submission" => self.store.write(|db| {
                                    crate::orchestration::submissions::amend_submission_tx(
                                        db,
                                        owner_task,
                                        Some(run),
                                        &crate::patch(full_context,json!({"session_id":identity.session})),
                                        crate::string(args, "submission_id")?,
                                        crate::string(args, "kind")?,
                                        crate::string(args, "scope")?,
                                        crate::string(args, "statement")?,
                                        args["supersedes"].as_str(),
                                    )
                                }),
                                "adjudicate_dispute" => {
                                    let req: crate::orchestration::mailbox::AdjudicationRequest =
                                        serde_json::from_value(args.clone())
                                            .context("Invalid adjudicate_dispute arguments.")?;
                                    self.store.write(|db| {
                                        let (caller_id, caller_gen) = if let Some(id) =
                                            full_context["orch_node_id"].as_str()
                                        {
                                            let node = crate::orchestration::dag::get_node(db, id)?;
                                            (node.node_id, node.generation)
                                        } else {
                                            let plan = crate::orchestration::workflow::version(owner_task)?;
                                            let root = crate::orchestration::dag::find_root_node(
                                                db,
                                                &owner_task.id,
                                                owner_task.revision,
                                                plan,
                                            )?
                                            .context("Missing research lead.")?;
                                            (root.node_id, root.generation)
                                        };
                                        let receipt = crate::orchestration::mailbox::adjudicate(
                                            db,
                                            owner_task,
                                            Some(run),
                                            &caller_id,
                                            caller_gen,
                                            Some(&identity.session),
                                            &req,
                                        )?;
                                        Ok(serde_json::to_value(receipt)?)
                                    })
                                }
                                "read_submission" => {
                                    let sub_id = crate::string(args, "submission_id")?;
                                    let field = crate::string(args, "field")?;
                                    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
                                    let limit = args["limit"].as_u64().unwrap_or(crate::orchestration::records::DEFAULT_PAGE_LIMIT as u64) as usize;
                                    let page = self.store.read(|db| {
                                        crate::orchestration::submissions::read_submission_tx(
                                            db, owner_task, run, full_context, sub_id, field, offset, limit,
                                        )
                                    })?;
                                    Ok(serde_json::to_value(page)?)
                                }
                                _ => bail!("Unknown submission operation."),
                            }
                        })()
                        .unwrap_or_else(|e| json!({"ok": false, "recorded": false, "code": "submission_read_denied", "message": redact(&format!("{e:#}")), "allowed_next": ["task_status", "read_submission"]}));
                        return Ok(Some(payload.to_string()));
                    }
                    Some("memory") if lead.is_some() => {
                        return lead
                            .as_ref()
                            .context("No lead.")?
                            .record(
                                self,
                                run,
                                full_context,
                                &identity.session,
                                input.as_str().context("Missing memory.")?,
                            )
                            .map(Some);
                    }
                    Some("citations") if native_search => {
                        if let (Some(handoff), Some(receipt)) = (&research_request, &direct_receipt)
                        {
                            ensure!(
                                receipt["session_id"] == identity.session,
                                "Mismatched native search session."
                            );
                            handoff.direct_citations(self, receipt, role, input)?;
                            if let Some(evidence) = &mut native_evidence {
                                evidence.observe(input)?;
                            }
                            return Ok(Some("ok".into()));
                        }
                        return Ok(None);
                    }
                    _ => return Ok(None),
                }
            }
            // The RPC boundary verifies child scope and parentage before forwarding a read.
            if checklist_review
                && event["type"] == "tool_execution_end"
                && event["toolName"] == "read"
                && event["isError"] == false
                && let Some(receipt) = event["result"]["details"].get("source_read")
            {
                review_reads.push(receipt.clone());
            }
            if phase == "brainstorm_verify" {
                review_commands.observe(&event);
                if event["type"] == "tool_execution_end"
                    && (event["isError"] == true
                        || event["result"]["details"]["business_status"] == "conflict")
                {
                    failed_calls.push(json!({"call_id":event["toolCallId"], "tool":event["toolName"], "business_status":event["result"]["details"]["business_status"],"is_error":event["isError"]}));
                }
            }
            if phase == "review"
                && event["type"] == "tool_execution_end"
                && let Some(owner) = task
                && full_context["evidence_digest"].is_string()
            {
                crate::engine::review::observe(
                    self,
                    owner,
                    run,
                    full_context,
                    &identity.session,
                    &request_token,
                    &event,
                )?;
            }
            if workflow.is_some()
                && event["type"] == "tool_execution_end"
                && event["toolName"] == "delegate_task"
            {
                reservations.accept(&event)?;
                if event["isError"] == false {
                    // Bind only the already verified reservation, leaving the
                    // original receipt unchanged for settlement.
                    let id = event["toolCallId"].clone();
                    event["result"]["details"]["operation"]["call_id"] = id;
                }
            }
            if let Some(hooks) = &events {
                match event["type"].as_str() {
                    Some("tool_execution_start") => hooks.tool(identity, &event, None)?,
                    Some("tool_execution_end") if event["toolName"] != "update_plan" => {
                        hooks.tool(identity, &event, Some(&event["result"]))?;
                    }
                    _ => {}
                }
            }
            if event["toolName"] == "update_plan" {
                match event["type"].as_str() {
                    Some("tool_execution_start") => {
                        if let Some(call_id) =
                            event["toolCallId"].as_str().filter(|id| !id.is_empty())
                        {
                            started_todo_calls.insert(call_id.to_owned());
                        }
                    }
                    Some("tool_execution_end") => {
                        let details = &event["result"]["details"];
                        let call_id = event["toolCallId"].as_str().filter(|id| !id.is_empty());
                        let was_started = call_id.is_some_and(|id| started_todo_calls.remove(id));
                        if todo_list_enabled
                            && was_started
                            && event["isError"] == true
                            && let Some(hooks) = &events
                        {
                            // A failed call has no authorized plan receipt. Only
                            // its outcome and the matched start identify the event.
                            hooks.tool(identity, &event, Some(&json!({"isError":true})))?;
                        } else if todo_list_enabled
                            && let Some(owner) = owner
                            && event["isError"] == false
                            && details["error"].is_null()
                            && details["token"] == request_token
                            && was_started
                            && let Some(todos) =
                                crate::store::normalize_todo_list(&details["todos"])
                        {
                            let work_version = (owner.mode
                                == crate::store::TaskMode::Brainstorming)
                                .then(|| owner.data["work_version"].as_i64())
                                .flatten();
                            let saved = self.store.record_todo_list(
                                owner,
                                run,
                                phase,
                                todo_role,
                                work_version,
                                &todos,
                            )?;
                            if saved && let Some(hooks) = &events {
                                hooks.tool(identity, &event, Some(&json!({"todos":todos})))?;
                            }
                        }
                        if let Some(result_details) = event
                            .pointer_mut("/result/details")
                            .and_then(Value::as_object_mut)
                        {
                            result_details.remove("token");
                        }
                    }
                    _ => {}
                }
            }
            if event["type"] == "loop_session_start" {
                if authoring {
                    draft_session = Some(identity.session.clone());
                }
                if let Some(turn) = &turn {
                    turn.verify(&identity.session)?;
                }
                if let Some(hooks) = &events {
                    hooks.start(identity)?;
                    if native_search {
                        let handoff = research_request
                            .as_ref()
                            .context("Native search is unavailable.")?;
                        direct_receipt = Some(handoff.begin_direct(self, &json!(prompt), &identity.session)?
                            .context("No native search budget or the assigned brief contains sensitive data. Task not sent.")?);
                    }
                }
                let mut receipt = json!({
                    "assignment_title":full_context["assignment"]["title"].as_str().or(full_context["topic"]["title"].as_str()),
                    "manager_contract":full_context["manager_contract"],"logical_thread":lead.as_ref().map(|l|&l.id),"requester":context["researcher"],"guided":context["lead_guidance"].is_object(),
                    "session_id":identity.session,"session_file":event["session_file"],
                    "role_model":crate::settings::agents::public_role(agent),
                    "session_role":session_role,"continuation":turn.as_ref().map(|t|t.state),
                    "event_kind":scope.role_event.as_ref().map(|v| &v["kind"]),
                    "input_role":if role_session::event_id(scope.role_event.as_ref(), false).is_none() { "user" } else { "custom" },
                    "input_event_id":scope.role_event.as_ref().map(|v| &v["id"]),
                    "input_chars":prompt.chars().count(),
                    "policy_digest":crate::settings::digest(&json!(scope.system_policy)),
                    "phase":phase,"role":role,"role_id":full_context["role_id"].as_str().unwrap_or(role),
                    "version":full_context["version"],"interaction_id":context["request_id"],
                    "guidance":context["operator_guidance"].as_array().map(|items| items.iter().filter_map(|item| item["id"].as_str()).collect::<Vec<_>>()),
                    "model":identity.model,"thinking":identity.thinking
                });
                if let Some(w) = &workflow {
                    w.identify(&mut receipt, full_context);
                }
                self.record_pi_session(receipt, owner, Some(run))?;
                return Ok(None);
            }
            if event["message"]["role"] == "toolResult" {
                return Ok(None);
            }
            // Keep private thinking and raw arguments in Pi's local recording only.
            if event["message"]["role"] == "assistant" && !brainstorming && !conversation {
                let mut event = event;
                if let Some(message) = event["message"].as_object_mut() {
                    message.remove("content");
                }
                trace(identity, event)?;
                return Ok(None);
            }
            if phase == "telegram_ask" && event["type"] == "loop_prompt_sent" {
                self.store
                    .write(|db| db.telegram_guidance_dispatched(&context, task, run))?;
            }
            trace(identity, event)?;
            Ok(None)
        };
        let response = self.pi_session(
            &selected,
            &scope,
            &prompt,
            &session_file,
            deadline.remaining()?,
            observe,
            workflow.as_ref(),
        );
        drop(operator_inbox);
        let mut report = match response {
            Ok(report) => report,
            Err(error) => {
                if let (Some(writer), Some(files), Some(session)) =
                    (&candidate, &scope.candidate_checkout, draft_session)
                    && files.authoring
                    && !error.is::<PolicyRefusal>()
                {
                    let message = format!("{error:#}");
                    let lower = message.to_ascii_lowercase();
                    if error.is::<IdleTimeout>()
                        || lower.contains("timed out")
                        || lower.contains("timeout")
                        || lower.contains("provider loop")
                        || lower.contains("no-progress tool batches")
                        || lower.contains("loop detected")
                    {
                        let reason = crate::redact(&message);
                        if let Err(save) = files
                            .collect_docs(None)
                            .and_then(|docs| writer.save_interrupted(&session, &reason, &docs))
                        {
                            return Err(error.context(format!(
                                "Interrupted draft could not be saved: {save:#}"
                            )));
                        }
                        if task.is_some_and(|t| {
                            t.data["action_error"]["message"]
                                .as_str()
                                .is_some_and(|s| s.contains("Draft recovery required"))
                        }) {
                            return Err(AgentBlocked(format!(
                                "Draft recovery exhausted. {reason}"
                            ))
                            .into());
                        }
                        anyhow::bail!(
                            "Draft recovery required. Inspect the saved work in a fresh session. {reason}"
                        );
                    }
                }
                if error.is::<PolicyRefusal>() && brainstorming {
                    self.store.event("research_policy",json!({"version":full_context["version"],"phase":phase,"role_id":full_context["role_id"],
                        "requester":context["researcher"],"summary":"The provider rejected the request. Check the task scope and materials before retrying."}),task,Some(run))?;
                }
                return Err(error);
            }
        };
        reservations.finish()?;
        // Pi may append a final reply after a mixed native-write and delegation
        // batch. Both settlement forms must stage the same files before dispatch.
        let delegating = (report.dispatch && phase != "plan")
            || ((workflow_research
                || (delivery && matches!(phase, "brainstorm_overall" | "brainstorm_synthesize")))
                && report
                    .actions
                    .iter()
                    .any(|op| op["name"] == "delegate_task"));
        if let Some(turn) = &turn
            && !delegating
        {
            turn.checkpoint(self, &report)?;
        }
        for op in &report.actions {
            ensure!(
                scope
                    .operations
                    .iter()
                    .any(|tool| tool["name"] == op["name"]),
                "Unauthorized operation for {phase}."
            );
        }
        let mut event = json!({"phase":phase,"role":role,"role_id":full_context["role_id"].as_str().unwrap_or(role),
            "version":full_context["version"],"session_id":report.session,"interaction_id":context["request_id"],
            "base":full_context["base"],"text":report.text,"actions":report.actions});
        if let Some(w) = &workflow {
            w.identify(&mut event, full_context);
        }
        redact_value(&mut event);
        if !delegating && let Some(files) = &scope.candidate_checkout {
            if files.authoring {
                files.collect(&mut report.actions)?;
            } else {
                files.verify_unmodified().context(InvalidReview)?;
            }
        }
        // Preserve a settled draft before rejecting a failed business action.
        // An invalid action must never become an approval or a dispatch.
        let returning = phase == "brainstorm_verify"
            && report
                .actions
                .iter()
                .any(|op| op["name"] == "request_changes")
            && !report
                .actions
                .iter()
                .any(|op| op["name"] == "approve_review");
        let outer_phase = task.map(|item| item.phase.as_str()).unwrap_or(phase);
        let role_id = full_context["role_id"].as_str().unwrap_or(role);
        if !failed_calls.is_empty() {
            event["failed_calls"] = json!(failed_calls);
        }
        if report.decision_conflict {
            event["outer_phase"] = json!(outer_phase);
            event["unsettled"] = json!(true);
            event["decision_conflict"] = json!(true);
            event["receipt_id"] = json!(report.decision_receipt);
            event["failed_operations"] = json!([]);
            self.store.event("agent_draft", event, owner, Some(run))?;
            if let Some(writer) = &candidate {
                writer.save_incomplete(&report)?;
            }
            anyhow::bail!(
                "Review decision unsettled before the final reply. phase={phase} role={role} role_id={role_id} outer_phase={outer_phase}. A conflicting decision did not replace receipt {}. Repeat that decision exactly or submit one revision with revises set to that receipt id.",
                report.decision_receipt.as_deref().unwrap_or("none")
            );
        }
        if let Some(failed) = report.failed_tools.iter().find(|name| {
            if returning && name.as_str() == "check_document" {
                return false;
            }
            scope
                .operations
                .iter()
                .chain(workflow.iter().flat_map(|binding| binding.tools.iter()))
                .any(|op| op["name"] == name.as_str())
        }) {
            event["outer_phase"] = json!(outer_phase);
            event["failed_operations"] = json!(report.failed_tools);
            self.store.event("agent_draft", event, owner, Some(run))?;
            if let Some(writer) = &candidate {
                writer.save_incomplete(&report)?;
            }
            anyhow::bail!(
                "Required operation {failed} failed before the final reply. phase={phase} role={role} role_id={role_id} outer_phase={outer_phase}."
            );
        }
        if delegating && workflow_research {
            ensure!(
                dispatching_children
                    && (report.dispatch
                        || report.actions.iter().all(|op| op["name"] == "delegate_task"
                            && op["delegation"]["mode"] == "async")),
                "Missing research dispatch receipt."
            );
            let task = task.context("Missing research owner.")?;
            let frame = crate::brainstorming::dispatch_plan(phase, full_context, &report.actions)?;
            crate::orchestration::research::validate(&frame, full_context)?;
            self.store.write(|db| {
                let targets = crate::orchestration::assignments::dispatch_children(
                    db,
                    task,
                    run,
                    full_context,
                    &frame,
                )?;
                event["sender"] = full_context["role_id"].clone();
                event["targets"] = json!(targets);
                redact_value(&mut event);
                db.event("brainstorm_dispatch", event, Some(task), Some(run))
            })?;
            report.result = json!({"status":"delegated"});
            if let Some(turn) = &turn {
                turn.checkpoint(self, &report)?;
            }
            return Ok(report);
        }
        if delegating {
            ensure!(
                delivery && matches!(phase, "brainstorm_overall" | "brainstorm_synthesize"),
                "Unexpected research dispatch for {phase}."
            );
            report.result =
                crate::brainstorming::dispatch_plan(phase, full_context, &report.actions)?;
            if !report.text.trim().is_empty() {
                report.result["summary"] = json!(report.text);
            }
            crate::brainstorming::validate(phase, &report.result, delivery, full_context)?;
            if let (Some(writer), Some(files)) = (&candidate, &scope.candidate_checkout)
                && files.authoring
            {
                writer.save_dispatch(&report, &files.dispatch_docs()?)?;
            }
            if let Some(turn) = &turn {
                turn.checkpoint(self, &report)?;
            }
            let sender = context["role_id"].as_str().unwrap_or(role);
            event["sender"] = json!(sender);
            event["targets"] = json!(crate::orchestration::assignments::dispatch_targets(
                &report.result
            ));
            redact_value(&mut event);
            // Only a terminal tool receipt hands the scheduler slot to researchers.
            let kind = if report.dispatch {
                "brainstorm_dispatch"
            } else {
                "agent_reply"
            };
            self.store.event(kind, event, owner, Some(run))?;
            return Ok(report);
        }
        self.store.event("agent_reply", event, owner, Some(run))?;
        if let Some(writer) = candidate {
            writer
                .settle(&mut report, full_context)
                .context(InvalidSubmission)?;
            if let Some(hooks) = &events {
                hooks.finish(&report, None)?;
            }
            return Ok(report);
        }
        if workflow_research {
            events
                .as_ref()
                .context("Missing workflow events.")?
                .finish(&report, native_evidence.as_ref())?;
            report.result = workflow_result::settle(
                self,
                task.context("Missing research owner.")?,
                run,
                full_context,
                &report.session,
                &report.text,
            )?;
            return Ok(report);
        }
        report.result = if conversation {
            crate::interaction::complete(side, &report.text, &report.actions)?
        } else if brainstorming {
            let result = crate::brainstorming::complete(
                phase,
                delivery,
                full_context,
                &report.text,
                &report.actions,
            );
            if phase == "brainstorm_verify" {
                result.context(InvalidReview)?
            } else {
                result?
            }
        } else {
            let text = if report.dispatch && report.text.trim().is_empty() {
                "Delegate planned tasks."
            } else {
                &report.text
            };
            development::complete(phase, &context, text, &report.actions)?
        };
        let autonomous = phase == "scout" || task.is_some_and(|t| t.source == "scout");
        let checked = if conversation {
            crate::interaction::validate_response(side, &report.result, &context)
        } else if brainstorming {
            crate::brainstorming::validate(phase, &report.result, delivery, full_context)
        } else if phase == "plan"
            && matches!(report.result["status"].as_str(), Some("frame" | "probe"))
        {
            crate::orchestration::research::validate(&report.result, &context)
        } else if phase == "pr_review" {
            contract::validate_pr_review(&report.result, &context)
        } else if checklist_review {
            contract::review::validate(&report.result, &context, &review_reads)
        } else if phase == "review"
            && report.result["status"] == "approve"
            && contract::review::requires_test_risk_reviews(&context)
        {
            crate::engine::test_risks::validate(
                &context["test_risks"],
                &report.result["test_risk_reviews"],
            )?;
            let mut core = report.result.clone();
            if let Some(obj) = core.as_object_mut() {
                obj.remove("test_risk_reviews");
            }
            contract::validate(
                phase,
                &core,
                &self.settings,
                &tree,
                full_context,
                autonomous,
            )
        } else if phase == "plan" {
            let mut core = report.result.clone();
            if let Some(obj) = core.as_object_mut() {
                if let Some(slug) = obj.remove("branch_slug") {
                    ensure!(
                        slug.as_str().is_some_and(crate::store::valid_branch_slug),
                        "Expected a short English branch slug."
                    );
                }
                if let Some(regression) = obj.remove("regression") {
                    ensure!(
                        regression.as_object().is_some_and(|r| r.len() == 3),
                        "Unexpected regression field."
                    );
                    let check = crate::string(&regression, "check")?;
                    ensure!(
                        context["regression_checks"]
                            .as_array()
                            .is_some_and(|checks| checks.iter().any(|allowed| allowed == check)),
                        "Regression requires a check with a configured failure marker."
                    );
                    let paths = crate::strings(&regression["test_paths"])?;
                    ensure!(
                        !paths.is_empty(),
                        "Regression test paths must be non-empty."
                    );
                    self.settings.authorize_paths(&paths, autonomous)?;
                    ensure!(
                        regression["test_first"].is_boolean(),
                        "Specify whether a test-first checkpoint is required."
                    );
                }
            }
            contract::validate(
                phase,
                &core,
                &self.settings,
                &tree,
                full_context,
                autonomous,
            )
        } else {
            contract::validate(
                phase,
                &report.result,
                &self.settings,
                &tree,
                full_context,
                autonomous,
            )
        };

        if phase == "brainstorm_verify" {
            checked.context(InvalidReview)?;
            review_commands.attach(&mut report.result);
            if report.result["status"] == "revise"
                && report
                    .actions
                    .iter()
                    .any(|op| op["name"] == "approve_review")
            {
                let mut draft = json!({
                    "phase":phase,"role":role,"role_id":role_id,"outer_phase":outer_phase,
                    "session_id":report.session,"version":full_context["version"],
                    "candidate_id":full_context["untrusted_candidate"]["candidate_id"],
                    "unsettled":true,"effective":false,"status":"revise","summary":report.result["summary"],
                    "host_commands":report.result["host_commands"],"failed_calls":failed_calls,
                    "actions":report.actions
                });
                redact_value(&mut draft);
                self.store.event("agent_draft", draft, owner, Some(run))?;
                return Err(anyhow::anyhow!(
                    "Review approval contradicted by failed verification. Resolve the recorded tool failure."
                ).context(InvalidReview));
            }
            if let Some(owner_task) = task {
                self.store
                    .write(|db| {
                        review_receipt::stage_validated(
                            db,
                            owner_task,
                            run,
                            &review_scope(phase, role, full_context, owner_task, &report.session),
                            &report.actions,
                        )
                    })
                    .context(InvalidReview)?;
            }
        } else {
            checked.context(InvalidSubmission)?;
        }
        if let Some(hooks) = &events {
            hooks.finish(&report, None)?;
        }
        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    fn pi_session(
        &self,
        agent: &crate::settings::AgentConfig,
        scope: &ToolContext<'_>,
        prompt: &str,
        recording: &Path,
        timeout: Duration,
        mut trace: impl FnMut(&SessionIdentity, Value, &[&str]) -> Result<Option<String>>,
        workflow: Option<&workflow::Binding<'_>>,
    ) -> Result<Report> {
        let deadline = Deadline::new(timeout, Some(&self.stop), "Pi");
        let temp = tempfile::Builder::new()
            .prefix("pi-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.store.directory)?;
        let directory = temp.path().canonicalize()?;
        let contract = directory.join("context.json");
        let system = directory.join("system.txt");
        let mut config = serde_json::to_value(scope)?;
        if let Some(w) = workflow {
            w.extension(&mut config);
        }
        let owner = scope.task_id.map(|id| self.store.get(id)).transpose()?;
        if let Some(task) = &owner {
            let inputs = self.workspace_inputs(task)?;
            if !inputs.is_empty() {
                config["inputs"] = json!(inputs);
            }
        }
        if let Some(checkout) = &scope.candidate_checkout {
            let destination = if scope.direct_baseline.is_some() {
                scope.root.to_owned()
            } else {
                let revision = crate::brainstorming::staging_revision(
                    owner.as_ref().context("Missing candidate task.")?,
                );
                if let Some(number) = revision {
                    config["staging_revision"] = json!(number.to_string());
                }
                scope
                    .root
                    .join(crate::brainstorming::staging_root(revision))
            };
            ensure!(
                checkout.session_dir == destination,
                "Candidate checkout does not match the delivery intent."
            );
            config["candidate_checkout"] = json!({"cwd":checkout.session_dir});
        }
        let mut instructions = format!("{}\n{}", scope.system_policy, contract::SHARED_SAFETY);
        if scope.todo_list_enabled
            && let Some(items) = scope.todo_list.as_ref().and_then(Value::as_array)
            && !items.is_empty()
        {
            instructions.push_str(
                "\n\nCurrent saved plan (reference only for continuity; does not override user requirements or acceptance criteria):",
            );
            for (index, item) in items.iter().enumerate() {
                let status = item["status"].as_str().unwrap_or("pending");
                let text = item["text"].as_str().unwrap_or_default();
                instructions.push_str(&format!(
                    "\n{}. [{}] {}",
                    index + 1,
                    status,
                    prompt::quote(text)
                ));
            }
        }
        if scope.max_tool_calls > 0 {
            instructions.push_str(&format!(
                "\nThis session allows {} tool calls. When the budget runs out, explain any remaining gaps in your reply.",
                scope.max_tool_calls
            ));
        }
        fs::write(&system, instructions)?;
        // Pi's explicit extension loader resolves `typebox` to the selected Pi installation's own copy.
        let extension = write_tool_extension(
            &directory,
            workflow.is_some_and(|w| w.needs_tool_gate(scope.max_tool_calls)),
        )?;
        let role_tools = workflow.and_then(workflow::Binding::role_tools);
        let mut active = std::collections::BTreeSet::from(NATIVE_TOOLS);
        active.retain(|name| crate::workflow::capabilities::allowed(role_tools, name));
        if scope.task_id.is_some() {
            active.insert("list_files");
        }
        if config["inputs"].is_array() {
            active.insert("read_input");
        }
        if !scope.disable_evidence_tools {
            active.extend(["search_evidence", "read_evidence"]);
        }
        if scope.todo_list_enabled {
            active.insert("update_plan");
        }
        let mut allowed_next = Vec::new();
        for op in scope
            .operations
            .iter()
            .chain(workflow.into_iter().flat_map(|binding| &binding.tools))
        {
            let name = crate::string(op, "name")?;
            ensure!(active.insert(name), "Duplicate Pi tool {name}.");
            allowed_next.push(name);
        }
        let mut cmd = pi_command(
            Some(&self.settings),
            scope
                .candidate_checkout
                .as_ref()
                .map_or(scope.root, |c| c.session_dir.as_path()),
            &contract,
        )?;
        cmd.args(RPC_ARGS).arg("--session").arg(recording);
        cmd.arg("--extension").arg(extension);
        // Keep Pi's image and truncation spill files inside this private run.
        cmd.env("TMPDIR", &directory);
        // Replace the saved Pi tool selection on every launch, including resume.
        let active = active.into_iter().collect::<Vec<_>>();
        if role_tools.is_some() {
            config["role_active_tools"] = json!(active);
        }
        fs::write(&contract, serde_json::to_vec(&config)?)?;
        cmd.arg("--tools").arg(active.join(","));
        if workflow.is_some_and(|w| w.native_question.is_some()) {
            cmd.arg("--system-prompt").arg(system);
        } else {
            cmd.arg("--append-system-prompt").arg(system);
        }
        select_model(&mut cmd, agent);
        let mut contract = RpcContract::new(scope.token, OUTPUT_LIMIT);
        contract.active_tools = &active;
        contract.operations = &scope.operations;
        contract.role_tools = role_tools;
        contract.workflow_tools = workflow.map(|binding| binding.tools.as_slice());
        contract.role_event = scope.role_event.as_ref();
        contract.allowed_next = allowed_next;
        contract.steering = scope.steering;
        if scope
            .operations
            .iter()
            .any(|op| op["name"] == "accept_contribution")
        {
            contract.decision_reminder = Some(
                "Missing acceptance decision. Current submission requires an accept_contribution or guide_researcher receipt.",
            );
        } else if scope
            .candidate_checkout
            .as_ref()
            .is_some_and(|c| c.authoring)
        {
            contract.candidate_cwd = scope
                .candidate_checkout
                .as_ref()
                .map(|c| (c.session_dir.as_path(), scope.direct_baseline.is_none()));
            contract.decision_reminder = Some(
                "No submission receipt received. Save deliverable files in the current worktree with native tools, and call request_review (with optional paths) when review is required. Plain replies are summary only.",
            );
        }
        if let Some(baseline) = &scope.direct_baseline {
            direct::verify_launch(self, scope.root, baseline)?;
        }
        let report = exchange_with_limits(
            cmd,
            contract,
            prompt,
            &deadline,
            Duration::from_secs(self.settings.pi_idle_timeout.try_into()?),
            |identity, event| trace(identity, event, &active),
        )?;
        if let Some(baseline) = &scope.direct_baseline {
            direct::verify_settlement(self, scope.root, baseline)?;
        }
        Ok(report)
    }
}

pub(crate) fn redact_value(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact(text),
        Value::Array(items) => items.iter_mut().for_each(redact_value),
        Value::Object(items) => items.values_mut().for_each(redact_value),
        _ => {}
    }
}

fn diagnostic(raw: &str) -> String {
    redact(raw).chars().take(1800).collect()
}

// A policy refusal is terminal for the prompt, even if Pi never settles.
// Never use partial tool calls from the rejected assistant message.
#[derive(Debug)]
pub(crate) struct PolicyRefusal;

#[derive(Debug)]
pub(crate) struct ReviewFailure {
    pub role_id: String,
    pub direction: String,
}

impl std::fmt::Display for ReviewFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "brainstorm_verify failed for {} ({})",
            self.role_id, self.direction
        )
    }
}

/// Only deterministic validation failures after a verifier has replied.
/// Provider failures and interrupted sessions retain the normal retry budget.
#[derive(Debug)]
pub(crate) struct InvalidReview;

#[derive(Debug)]
pub(crate) struct InvalidSubmission;
impl std::fmt::Display for InvalidSubmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Submission failed validation")
    }
}

#[derive(Debug)]
pub(crate) struct IdleTimeout(String);
impl std::fmt::Display for IdleTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for IdleTimeout {}

impl std::fmt::Display for InvalidReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Review submission failed validation and was not sent to the author. Fix this round's checks and decision per the error message")
    }
}

#[derive(Debug)]
pub(crate) struct AgentBlocked(pub(crate) String);

impl std::fmt::Display for AgentBlocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for AgentBlocked {}

impl std::fmt::Display for PolicyRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "The provider rejected this request under its usage policy. Check the task scope and materials before retrying.",
        )
    }
}

impl std::error::Error for PolicyRefusal {}

fn policy_refusal(message: &Value) -> bool {
    if message["role"] != "assistant" || message["stopReason"] != "error" {
        return false;
    }
    policy_error(message["errorMessage"].as_str().unwrap_or_default())
}

fn policy_error(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    reason.contains("flagged as potentially violating our usage policy")
        || reason.contains("content_policy_violation")
}

struct SessionIdentity {
    model: String,
    thinking: Option<String>,
    session: String,
}

const MISSING_TOOL_REPLY: &str = "(The model asked for a tool this session doesn't have.)";
const MISSING_TOOL_ERROR: &str = "model requested an unavailable tool";

fn review_scope<'a>(
    phase: &'a str,
    role: &'a str,
    context: &'a Value,
    task: &'a Task,
    session_id: &'a str,
) -> review_receipt::ReviewScope<'a> {
    review_receipt::ReviewScope {
        phase,
        role,
        role_id: context["role_id"].as_str().unwrap_or(role),
        outer_phase: task.phase.as_str(),
        session_id,
        base: context["base"].as_str(),
        version: context["version"].as_i64(),
        candidate_id: context["candidate_id"]
            .as_str()
            .or_else(|| context["untrusted_candidate"]["candidate_id"].as_str())
            .or_else(|| task.data["work_state"]["candidate_id"].as_str()),
        direction: context["review_direction"].as_str().unwrap_or("whole"),
        evidence_digest: context["evidence_digest"].as_str(),
    }
}

fn review_decision(name: &str) -> bool {
    matches!(name, "approve_review" | "request_changes")
}

struct ToolStart {
    sequence: usize,
    name: Option<String>,
}

struct DispatchCall {
    args: Value,
    parent: Option<String>,
    asynchronous: bool,
}

#[derive(Default)]
struct Session {
    expected_file: Option<std::path::PathBuf>,
    identity: Option<SessionIdentity>,
    extension_loaded: bool,
    prompt_sent: bool,
    expected_event: Option<String>,
    event_seen: bool,
    accepted: bool,
    settled: bool,
    text: Option<String>,
    actions: Vec<(usize, Value)>,
    received: std::collections::HashSet<String>,
    dispatch_calls: std::collections::HashMap<String, DispatchCall>,
    native_calls: std::collections::HashMap<String, String>,
    dispatch: bool,
    after_async: bool,
    started: std::collections::HashMap<String, ToolStart>,
    failed_tools: std::collections::BTreeSet<String>,
    decision_conflict: bool,
    decision_receipt: Option<String>,
    tools: usize,
    last_error: Option<String>,
}

impl Session {
    fn response(&mut self, message: &Value) -> Result<()> {
        let Some(request @ ("get_state" | "get_commands" | "prompt")) = message["id"].as_str()
        else {
            return Ok(());
        };
        if request == "prompt"
            && message["success"] == false
            && policy_error(message["error"].as_str().unwrap_or_default())
        {
            return Err(PolicyRefusal.into());
        }
        ensure!(
            message["success"] == true,
            "Pi RPC {request} failed: {}",
            diagnostic(message["error"].as_str().unwrap_or(""))
        );
        let data = &message["data"];
        match request {
            "get_state" => {
                let provider = data["model"]["provider"].as_str().unwrap_or_default();
                let name = data["model"]["id"].as_str().unwrap_or_default();
                let session = data["sessionId"].as_str().unwrap_or_default();
                ensure!(
                    !provider.is_empty() && !name.is_empty() && !session.is_empty(),
                    "Pi must select a model and identify its session."
                );
                ensure!(
                    data["sessionFile"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(Path::new)
                        == self.expected_file.as_deref(),
                    "Pi did not confirm the requested persisted or ephemeral session."
                );
                self.identity = Some(SessionIdentity {
                    model: format!("{provider}/{name}"),
                    thinking: data["thinkingLevel"]
                        .as_str()
                        .filter(|level| !level.trim().is_empty())
                        .map(str::to_owned),
                    session: session.to_owned(),
                });
            }
            "get_commands" => {
                self.extension_loaded = data["commands"].as_array().is_some_and(|commands| {
                    commands
                        .iter()
                        .any(|cmd| cmd["name"] == "orbita-protocol" && cmd["source"] == "extension")
                });
                ensure!(
                    self.extension_loaded,
                    "orbita's explicit tool extension did not load."
                );
            }
            _ => {
                ensure!(
                    self.prompt_sent
                        && data["disposition"]
                            == if self.expected_event.is_some() {
                                "handled"
                            } else {
                                "started"
                            },
                    "Pi did not start the requested action."
                );
                self.accepted = true;
            }
        }
        Ok(())
    }

    fn record(&mut self, message: &Value, token: &str) -> Result<()> {
        let kind = message["type"].as_str().unwrap_or_default();
        if kind == "response" {
            return self.response(message);
        }
        if !self.prompt_sent {
            return Ok(());
        }
        let after_async = self.after_async;
        if matches!(
            kind,
            "agent_start"
                | "message_start"
                | "message_end"
                | "turn_start"
                | "auto_retry_start"
                | "tool_execution_start"
                | "tool_execution_end"
        ) {
            self.dispatch = false;
            // Pi continues after an async batch. Only the next assistant reply
            // may be empty, and starting it alone is not a completed reply.
            self.after_async &= kind == "turn_start"
                || (kind == "message_start" && message["message"]["role"] == "assistant");
        }
        match kind {
            // Only the last completed assistant message of a settled run is a
            // candidate. Earlier prose may have preceded a retry or a tool call.
            "agent_start" | "message_start" | "auto_retry_start" | "turn_start" => {
                if kind != "message_start" {
                    self.native_calls.clear();
                    ensure!(
                        self.dispatch_calls.is_empty(),
                        "Missing research batch boundary."
                    );
                }
                self.text = None;
                self.settled = false;
            }
            "agent_end" if message["willRetry"] == true => {
                self.dispatch = false;
                self.after_async = false;
                self.text = None;
            }
            "message_end" if message["message"]["customType"] == "pi-loop.event" => {
                let event = &message["message"];
                ensure!(
                    event["role"] == "custom"
                        && !self.event_seen
                        && self
                            .expected_event
                            .as_deref()
                            .is_some_and(|id| event["details"]["id"] == id),
                    "Unexpected or duplicate role event."
                );
                self.event_seen = true;
            }
            "message_end" if message["message"]["role"] == "assistant" => {
                let item = &message["message"];
                self.text = None;
                if policy_refusal(item) {
                    return Err(PolicyRefusal.into());
                }
                self.last_error = None;
                match item["stopReason"].as_str() {
                    Some("stop") => {
                        if let Some(blocks) = item["content"].as_array()
                            && !blocks.iter().any(|block| block["type"] == "toolCall")
                        {
                            let text = blocks
                                .iter()
                                .filter(|block| block["type"] == "text")
                                .filter_map(|block| block["text"].as_str())
                                .collect::<String>();
                            if text.trim() == MISSING_TOOL_REPLY {
                                self.last_error = Some(MISSING_TOOL_ERROR.into());
                            } else if !text.trim().is_empty() {
                                self.text = Some(text);
                            } else if after_async {
                                self.dispatch = true;
                            }
                        }
                    }
                    Some("error") => {
                        self.last_error = Some(diagnostic(
                            crate::nonempty_text(&item["errorMessage"]).unwrap_or("provider error"),
                        ))
                    }
                    Some("length") => {
                        self.last_error =
                            Some("token limit reached before the reply completed".into())
                    }
                    Some("aborted") => {
                        self.last_error = Some("interrupted assistant message".into())
                    }
                    _ => (),
                }
            }
            "tool_execution_start" => {
                self.tools += 1;
                self.text = None;
                if let Some(id) = message["toolCallId"].as_str() {
                    let start = ToolStart {
                        sequence: self.tools,
                        name: message["toolName"].as_str().map(str::to_owned),
                    };
                    ensure!(
                        !id.is_empty() && self.started.insert(id.to_owned(), start).is_none(),
                        "Duplicate tool start."
                    );
                }
            }
            "tool_execution_end" => {
                self.text = None;
                let name = message["toolName"].as_str().unwrap_or_default();
                let details = &message["result"]["details"];
                let id = message["toolCallId"].as_str().unwrap_or_default();
                let start = self.started.get(id);
                let started_name = start.and_then(|call| call.name.as_deref());
                if let Some(expected) = started_name {
                    ensure!(expected == name, "Tool name does not match the call id.");
                }
                if name == "codemode" {
                    if message["isError"] == false && started_name.is_some() {
                        self.native_calls.insert(id.to_owned(), name.to_owned());
                    }
                    return Ok(());
                }
                if message["isError"] == true && name == "delegate_task" {
                    ensure!(
                        !id.is_empty() && self.received.insert(id.to_owned()),
                        "Duplicate or missing failed receipt."
                    );
                }
                let preserved = review_decision(name)
                    && matches!(
                        details["business_status"].as_str(),
                        Some("conflict" | "duplicate" | "pending")
                    );
                if message["isError"] == true {
                    if preserved && details["business_status"] == "conflict" {
                        self.note_review_conflict(details);
                    }
                    if name != "update_plan" && !preserved {
                        self.failed_tools.insert(name.to_owned());
                    }
                } else if let Some(action) = details.get("operation") {
                    ensure!(
                        message["isError"] == false
                            && details["token"] == token
                            && action["name"] == name
                            && action["args"].is_object(),
                        "Stale or malformed operation receipt."
                    );
                    let call = crate::string(message, "toolCallId")?;
                    let sequence = start.map_or(usize::MAX, |call| call.sequence);
                    let was_started = start.is_some();
                    ensure!(
                        !call.is_empty() && self.received.insert(call.to_owned()),
                        "Duplicate operation receipt."
                    );
                    ensure!(
                        name != "delegate_task" || details["dispatch"] == true,
                        "Missing research dispatch receipt."
                    );
                    if review_decision(name) {
                        self.accept_review(sequence, action, details);
                    } else if details["dispatch"] == true {
                        ensure!(
                            name == "delegate_task" && was_started,
                            "Invalid research dispatch receipt."
                        );
                        // Explicit workflow receipts bind the staged arguments to the
                        // complete assistant batch, including mixed async/wait calls.
                        self.dispatch_calls.insert(
                            call.to_owned(),
                            DispatchCall {
                                args: action["args"].clone(),
                                parent: message["parentToolCallId"].as_str().map(str::to_owned),
                                asynchronous: action["delegation"]["mode"] == "async",
                            },
                        );
                    }
                    // A development split can carry acceptance receipts in its dispatch batch.
                    let submission = matches!(
                        name,
                        "read_submission" | "amend_submission" | "adjudicate_dispute"
                    );
                    if submission || (name == "add_acceptance" && was_started) {
                        self.native_calls.insert(call.to_owned(), name.to_owned());
                    }
                    // A report read supplies evidence. Only actions are replayed at settlement.
                    if !submission && !review_decision(name) {
                        self.actions.push((sequence, action.clone()));
                    }
                    self.failed_tools.remove(name);
                } else if let Some(workflow) = details.get("workflow") {
                    ensure!(
                        message["isError"] == false
                            && !id.is_empty()
                            && workflow["call_id"] == id
                            && workflow["name"] == name
                            && workflow["result"].is_object()
                            && workflow["result"]["error"].is_null()
                            && started_name == Some(name)
                            && self.received.insert(id.to_owned()),
                        "Stale or malformed workflow tool receipt."
                    );
                    self.native_calls.insert(id.to_owned(), name.to_owned());
                    self.failed_tools.remove(name);
                } else if review_decision(name) && details["token"] == token {
                    let call = message["toolCallId"].as_str().unwrap_or_default();
                    if !call.is_empty() {
                        ensure!(
                            self.received.insert(call.to_owned()),
                            "Duplicate operation receipt."
                        );
                    }
                    if details["business_status"] == "conflict" {
                        self.note_review_conflict(details);
                    }
                } else if NATIVE_TOOLS.contains(&name)
                    && message["isError"] == false
                    && let Some(id) = message["toolCallId"].as_str()
                    && start.is_some()
                {
                    self.native_calls.insert(id.to_owned(), name.to_owned());
                }
            }
            "turn_end" if !self.dispatch_calls.is_empty() => {
                // Require the entire ordered set of calls, not just the first
                // completed sibling. A failed or partial batch cannot publish.
                let mut pending = std::mem::take(&mut self.dispatch_calls);
                let all_async = pending.values().all(|call| call.asynchronous);
                let assistant = &message["message"];
                let mut batch_ids = std::collections::HashSet::new();
                self.dispatch = assistant["role"] == "assistant"
                    && assistant["stopReason"] == "toolUse"
                    && assistant["content"].as_array().is_some_and(|blocks| {
                        blocks
                            .iter()
                            .filter(|b| b["type"] == "toolCall")
                            .all(|call| {
                                call["id"].as_str().is_some_and(|id| {
                                    if id.is_empty() || !batch_ids.insert(id) {
                                        return false;
                                    }
                                    if call["name"] == "update_plan" {
                                        return true;
                                    }
                                    if let Some(op) = pending.remove(id) {
                                        return call["name"] == "delegate_task"
                                            && op.args == call["arguments"];
                                    }
                                    if let Some(got) = self.native_calls.remove(id) {
                                        if got == "codemode" {
                                            // Only the parent appears in the assistant message.
                                            pending.retain(|_, child| {
                                                child.parent.as_deref() != Some(id)
                                            });
                                        }
                                        return got == call["name"];
                                    }
                                    false
                                })
                            })
                    })
                    && pending.is_empty();
                ensure!(self.dispatch, "Incomplete research dispatch batch.");
                self.after_async = all_async;
            }
            "agent_settled" => {
                ensure!(
                    self.dispatch_calls.is_empty(),
                    "Missing research batch boundary."
                );
                ensure!(
                    message["aborted"] == false,
                    "Pi aborted or did not confirm a clean settlement."
                );
                self.settled = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn note_review_conflict(&mut self, details: &Value) {
        self.decision_conflict = true;
        if let Some(id) = details["receipt_id"].as_str().filter(|id| !id.is_empty()) {
            self.decision_receipt = Some(id.to_owned());
        }
    }

    fn accept_review(&mut self, sequence: usize, action: &Value, details: &Value) {
        let status = details["business_status"].as_str().unwrap_or("recorded");
        let receipt = details["receipt_id"].as_str().unwrap_or_default();
        if matches!(status, "conflict" | "duplicate" | "pending") {
            if status == "conflict" {
                self.note_review_conflict(details);
            }
            return;
        }
        let preceding = details["preceding_receipt_id"]
            .as_str()
            .filter(|id| !id.is_empty());
        if let Some(current) = self.decision_receipt.as_deref() {
            if receipt == current
                && preceding.is_none()
                && self
                    .actions
                    .iter()
                    .any(|(_, op)| review_decision(op["name"].as_str().unwrap_or_default()))
            {
                self.decision_conflict = false;
                return;
            }
            if receipt != current && preceding != Some(current) {
                self.decision_conflict = true;
                return;
            }
            self.actions
                .retain(|(_, op)| !review_decision(op["name"].as_str().unwrap_or_default()));
            self.decision_conflict = false;
        }
        if !receipt.is_empty() {
            self.decision_receipt = Some(receipt.to_owned());
        }
        self.actions.push((sequence, action.clone()));
    }

    fn report(&mut self) -> Result<Report> {
        if let Some(error) = &self.last_error {
            bail!("Pi provider failed: {error}")
        }
        ensure!(self.settled && self.accepted, "Unsettled Pi reply.");
        let text = if self.dispatch {
            String::new()
        } else {
            self.text
                .take()
                .context("Pi settled without a complete final assistant reply.")?
        };
        let identity = self
            .identity
            .take()
            .context("Missing Pi session identity.")?;
        // A parallel execution may finish in a different order from dispatch.
        // Positional dependencies always refer to the original assignment order.
        let mut actions = std::mem::take(&mut self.actions);
        actions.sort_by_key(|(order, _)| *order);
        Ok(Report {
            text,
            dispatch: self.dispatch,
            actions: actions.into_iter().map(|(_, op)| op).collect(),
            failed_tools: std::mem::take(&mut self.failed_tools),
            decision_conflict: self.decision_conflict,
            decision_receipt: self.decision_receipt.clone(),
            result: json!({}),
            model: identity.model,
            thinking: identity.thinking,
            session: identity.session,
            tools: self.tools,
        })
    }
}

fn shutdown(child: &mut Child, deadline: &Deadline<'_>) -> Result<()> {
    let grace = Instant::now() + deadline.remaining()?.min(Duration::from_secs(2));
    // Dropping RPC stdin normally lets the process exit. Observe a peer that
    // failed immediately after writing its final frame before sending a signal.
    for _ in 0..4 {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "Pi exited abnormally after settlement: {status}"
            );
            return Ok(());
        }
        std::thread::sleep(deadline.remaining()?.min(Duration::from_millis(3)));
    }
    // SIGTERM also wakes a peer waiting on active work.
    // SAFETY: process_group(0) gave this child its own group with its PID as the group ID.
    unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGTERM) };
    while child.try_wait()?.is_none() && Instant::now() < grace {
        deadline.check_stop()?;
        std::thread::sleep(
            grace
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(10)),
        );
    }
    Ok(())
}

#[cfg(test)]
fn exchange(
    cmd: Command,
    token: &str,
    prompt: &str,
    frame_limit: usize,
    timeout: Duration,
    stop: &AtomicBool,
    trace: impl FnMut(&SessionIdentity, Value) -> Result<Option<String>>,
) -> Result<Report> {
    exchange_with_limits(
        cmd,
        RpcContract::new(token, frame_limit),
        prompt,
        &Deadline::new(timeout, Some(stop), "Pi"),
        Duration::from_secs(900),
        trace,
    )
}

struct RpcContract<'a> {
    token: &'a str,
    frame_limit: usize,
    role_event: Option<&'a Value>,
    decision_reminder: Option<&'static str>,
    candidate_cwd: Option<(&'a Path, bool)>,
    steering: bool,
    workflow_tools: Option<&'a [Value]>,
    role_tools: Option<&'a Value>,
    active_tools: &'a [&'a str],
    operations: &'a [Value],
    allowed_next: Vec<&'a str>,
}

impl<'a> RpcContract<'a> {
    fn new(token: &'a str, frame_limit: usize) -> Self {
        Self {
            token,
            frame_limit,
            role_event: None,
            decision_reminder: None,
            candidate_cwd: None,
            steering: false,
            workflow_tools: None,
            role_tools: None,
            active_tools: &[],
            operations: &[],
            allowed_next: Vec::new(),
        }
    }
}

fn exchange_with_limits(
    mut cmd: Command,
    contract: RpcContract<'_>,
    prompt: &str,
    deadline: &Deadline<'_>,
    idle_timeout: Duration,
    trace: impl FnMut(&SessionIdentity, Value) -> Result<Option<String>>,
) -> Result<Report> {
    deadline.remaining()?;
    let frame_limit = contract.frame_limit;
    ensure!(
        prompt.len() <= frame_limit,
        "Pi prompt exceeded the action context limit."
    );
    let message = role_session::wire_message(contract.role_event, prompt, false);
    let mut frame =
        serde_json::to_vec(&json!({"id": "prompt", "type": "prompt", "message": message}))?;
    frame.push(b'\n');
    ensure!(
        frame.len() <= frame_limit,
        "Pi prompt exceeded the action context limit."
    );
    deadline.remaining()?;
    let expected_file = cmd
        .get_args()
        .skip_while(|arg| *arg != "--session")
        .nth(1)
        .map(std::path::PathBuf::from);
    let mut child = process::ChildGroup::spawn(&mut cmd, Stdio::piped())
        .with_context(|| format!("Could not start {}", cmd.get_program().to_string_lossy()))?;
    let mut stderr = Vec::new();
    let child = child.child();
    let registration = process::monitor::register(child);
    let result = pump(
        child,
        Watchdog::new(deadline, idle_timeout),
        &mut stderr,
        contract,
        &frame,
        expected_file,
        trace,
    );
    drop(registration);
    let result = result.and_then(|report| {
        shutdown(child, deadline)?;
        deadline.check_stop()?;
        Ok(report)
    });
    result.map_err(|error| {
        let detail = process::text(&stderr);
        if detail.is_empty()
            || error.is::<AgentBlocked>()
            || error.is::<crate::store::StaleTask>()
            || error.is::<PolicyRefusal>()
            || error.is::<crate::usage::TaskBudgetReached>()
        {
            error
        } else {
            let hint = tail(&detail, 700);
            let message = format!("{error} ({hint})");
            error.context(message)
        }
    })
}

struct Watchdog<'a> {
    deadline: &'a Deadline<'a>,
    idle_timeout: Duration,
    last_progress: Instant,
    dispatched: Option<Instant>,
    first_response: Option<Duration>,
    last_event: &'static str,
    tools_running: usize,
    last_delta: Option<u64>,
    repeats: u32,
}

impl<'a> Watchdog<'a> {
    fn new(deadline: &'a Deadline<'a>, idle_timeout: Duration) -> Self {
        Self {
            deadline,
            idle_timeout,
            last_progress: Instant::now(),
            dispatched: None,
            first_response: None,
            last_event: "handshake",
            tools_running: 0,
            last_delta: None,
            repeats: 0,
        }
    }

    fn progress(&mut self) {
        process::monitor::progress();
        self.last_progress = Instant::now();
    }

    fn observe(&mut self, record: &Value) {
        use std::hash::{Hash, Hasher};
        if self.first_response.is_none() {
            self.first_response = self.dispatched.map(|sent| sent.elapsed());
        }
        self.last_event = match record["type"].as_str() {
            Some("tool_execution_start") => {
                self.tools_running += 1;
                "tool_started"
            }
            Some("tool_execution_end") => {
                self.tools_running = self.tools_running.saturating_sub(1);
                "tool_finished"
            }
            Some("tool_execution_update") => "tool_update",
            Some("compaction_end") => "compaction_end",
            Some("agent_settled") => "agent_settled",
            Some("message_update") => "model_delta",
            _ => "message_end",
        };
        // Do not let an identical keepalive mask a stalled stream. Repeated
        // tool receipts still count as activity, even if their text matches.
        let payload = match self.last_event {
            "model_delta" => Some(&record["assistantMessageEvent"]["delta"]),
            "tool_update" => Some(&record["partialResult"]),
            _ => None,
        };
        let signature = payload.map(|value| {
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            record["toolCallId"].hash(&mut hash);
            value.hash(&mut hash);
            hash.finish()
        });
        self.repeats = if signature.is_some() && signature == self.last_delta {
            self.repeats.saturating_add(1)
        } else {
            0
        };
        self.last_delta = signature;
        if self.repeats < 3 {
            self.progress();
        }
    }

    fn remaining(&self) -> Result<Duration> {
        let budget = self.deadline.remaining()?;
        let idle = self
            .idle_timeout
            .saturating_sub(self.last_progress.elapsed());
        if idle.is_zero() {
            return Err(IdleTimeout(format!(
                "Pi made no RPC progress for {}s (idle timeout). last_event={} dispatched_ms_ago={:?} first_response_ms={:?} tools_running={} repeated_updates={} cause=unknown",
                self.idle_timeout.as_secs_f64(),self.last_event,
                self.dispatched.map(|s|s.elapsed().as_millis()), self.first_response.map(|d|d.as_millis()),
                self.tools_running,self.repeats
            )).into());
        }
        Ok(budget.min(idle))
    }
}

fn records_progress(tool: &str) -> bool {
    matches!(
        tool,
        "read"
            | "read_input"
            | "read_submission"
            | "read_evidence"
            | "thread_read"
            | "write"
            | "edit"
            | "check_document"
            | "approve_review"
            | "request_changes"
            | "request_review"
            | "add_acceptance"
    )
}

const HANDSHAKE: &[u8] = b"{\"id\":\"get_state\",\"type\":\"get_state\"}\n{\"id\":\"get_commands\",\"type\":\"get_commands\"}\n";

fn pump(
    child: &mut Child,
    mut watchdog: Watchdog<'_>,
    stderr_tail: &mut Vec<u8>,
    contract: RpcContract<'_>,
    prompt_frame: &[u8],
    expected_file: Option<std::path::PathBuf>,
    mut trace: impl FnMut(&SessionIdentity, Value) -> Result<Option<String>>,
) -> Result<Report> {
    let mut stdin = child.stdin.take().context("Missing Pi RPC stdin.")?;
    let stdout = child.stdout.take().context("Missing Pi RPC stdout.")?;
    let stderr = child.stderr.take().context("Missing Pi RPC stderr.")?;
    process::nonblocking(&stdin)?;
    process::nonblocking(&stdout)?;
    process::nonblocking(&stderr)?;
    let (mut stdout, mut stderr) = (Some(stdout), Some(stderr));
    let mut handshake = HANDSHAKE;
    let mut prompt = prompt_frame;
    let mut reply = Vec::new();
    let mut requests = std::collections::HashSet::new();
    let token = contract.token;
    let mut steering = steering::Steering::default();
    let mut update = Vec::new();
    let routes = [
        "hook_budget",
        "workflow",
        "context_usage",
        "orch",
        "editor",
        "probe_check",
        "citations",
        "memory",
        "candidate",
        "submission",
    ]
    .map(|route| (format!("orbita:{route}:{token}"), route));
    let mut partial = Vec::new();
    // RPC events are consumed incrementally. Limit each outstanding record,
    // not all progress since the session began. Stderr has a separate noise budget.
    let mut capture = process::Capture::new(usize::MAX, "Pi");
    let mut diagnostic_capture = process::Capture::new(OUTPUT_LIMIT, "Pi");
    let mut session = Session {
        expected_event: role_session::event_id(contract.role_event, false),
        expected_file,
        ..Session::default()
    };
    let mut reprompted = false;

    let mut progress_wd = watchdog::ProgressWatchdog::default();
    let mut batch_fps: Vec<String> = Vec::new();
    let mut batch_progress: Vec<String> = Vec::new();
    let mut turn_ended = false;
    let mut pending_call_args: std::collections::HashMap<String, (String, Value, Option<String>)> =
        std::collections::HashMap::new();
    loop {
        let remaining = watchdog.remaining()?;
        ensure!(
            stderr.is_some() || stdout.is_some(),
            "Pi exited without completing the RPC action."
        );
        if contract.steering
            && session.accepted
            && !session.settled
            && reply.is_empty()
            && update.is_empty()
            && let Some(identity) = &session.identity
            && let Some(batch) = trace(identity, json!({"type":"loop_inbox"}))?
        {
            update = steering.frame(&batch, contract.frame_limit)?;
        }
        // A peer may answer early. Finish writing the handshake before starting the prompt.
        let write_prompt =
            handshake.is_empty() && session.identity.is_some() && session.extension_loaded;
        let frame = if write_prompt {
            &mut prompt
        } else {
            &mut handshake
        };
        let mut fds = [
            process::poll_fd(stderr.as_ref(), libc::POLLIN),
            process::poll_fd(stdout.as_ref(), libc::POLLIN),
            process::poll_fd(
                (!frame.is_empty() || !reply.is_empty() || !update.is_empty()).then_some(&stdin),
                libc::POLLOUT,
            ),
        ];
        process::poll(&mut fds, remaining.min(Duration::from_millis(100)))?;
        stderr_tail.extend_from_slice(diagnostic_capture.read(&mut stderr, fds[0])?);
        stderr_tail.drain(..stderr_tail.len().saturating_sub(8000));
        for fragment in capture
            .read(&mut stdout, fds[1])?
            .split_inclusive(|b| *b == b'\n')
        {
            ensure!(
                partial.len() + fragment.len() <= OUTPUT_LIMIT,
                "Pi RPC record exceeded its capture limit."
            );
            partial.extend_from_slice(fragment);
            if !fragment.ends_with(b"\n") {
                continue;
            }
            if partial.iter().all(u8::is_ascii_whitespace) {
                partial.clear();
                continue;
            }
            let mut record: Value =
                serde_json::from_slice(&partial).context("Pi emitted an invalid RPC record.")?;
            ensure!(record.is_object(), "Pi emitted a non-object RPC record.");
            partial.clear();
            watchdog.remaining()?;
            if session.prompt_sent && sessions::is_progress(&record) {
                watchdog.observe(&record);
            }
            let new_session = record["type"] == "response"
                && record["id"] == "get_state"
                && session.identity.is_none();
            let active = session.accepted
                && !session.settled
                && !turn_ended
                && (session.expected_event.is_none() || session.event_seen);
            // The extension waits for this matching RPC response before returning
            // a tool result. No second prompt or human confirmation is involved.
            if session.prompt_sent
                && record["type"] == "extension_ui_request"
                && record["method"] == "input"
                && let Some((_, route)) = routes
                    .iter()
                    .find(|(title, _)| record["title"] == title.as_str())
                && let Some(identity) = &session.identity
            {
                let id = crate::settings::literal(&record["id"], "delegation id", 128)?;
                ensure!(requests.insert(id.clone()), "Duplicate Pi request id.");
                ensure!(
                    reply.len() < OUTPUT_LIMIT,
                    "Excessive pending Pi RPC replies."
                );
                record["loop_request"] = json!(route);
                if *route == "hook_budget" {
                    let call: Value = serde_json::from_str(crate::string(&record, "placeholder")?)?;
                    let cid = crate::string(&call, "call_id")?;
                    ensure!(
                        active
                            && (contract.workflow_tools.is_some() || contract.role_tools.is_some())
                            && pending_call_args.get(cid).is_some_and(|(name, _, _)| {
                                !cid.trim().is_empty()
                                    && call["name"] == name.as_str()
                                    && contract.active_tools.contains(&name.as_str())
                            }),
                        "Budget request does not match a running tool call."
                    );
                    record["tool_attempts"] = json!(session.tools);
                }
                if pending_call_args
                    .values()
                    .any(|(name, _, _)| name == "codemode")
                    && !matches!(*route, "workflow" | "orch" | "hook_budget")
                {
                    // Bind the bridge to a running child or a parallel direct call.
                    let input = record["placeholder"]
                        .as_str()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                    ensure!(
                        input.as_ref().is_some_and(|call| {
                            let probe = *route == "probe_check";
                            let (expected, args) = if probe {
                                ("probe_check", call)
                            } else {
                                (call["name"].as_str().unwrap_or_default(), &call["args"])
                            };
                            *route != "citations"
                                && args.is_object()
                                && pending_call_args.iter().any(|(id, (name, raw, _))| {
                                    (probe || call["call_id"] == id.as_str())
                                        && name == expected
                                        && contract.operations.iter().any(|op| {
                                            op["name"] == name.as_str()
                                                && crate::workflow::tools::arguments_match(
                                                    raw,
                                                    args,
                                                    &op["parameters"],
                                                )
                                        })
                                })
                        }),
                        "Unexpected Pi host request during codemode."
                    );
                }
                if matches!(*route, "workflow" | "orch") {
                    let tools = contract
                        .workflow_tools
                        .context("No workflow bound to Pi.")?;
                    let call: Value = serde_json::from_str(crate::string(&record, "placeholder")?)
                        .context("Invalid workflow tool request.")?;
                    let name = crate::string(&call, "name")?;
                    let cid = crate::string(&call, "call_id")?;
                    // A retry may have a new UI request id. Only the matching execution
                    // remains authorized, and only until Pi ends that tool call.
                    let args = &call["args"];
                    let matches = pending_call_args.get(cid).is_some_and(|(started, raw, _)| {
                        started == name
                            && if *route == "orch" {
                                name == "delegate_task" && raw == args
                            } else {
                                tools.iter().any(|tool| {
                                    tool["name"] == name
                                        && crate::workflow::tools::arguments_match(
                                            raw,
                                            args,
                                            &tool["parameters"],
                                        )
                                })
                            }
                    });
                    ensure!(
                        active && !cid.trim().is_empty() && args.is_object() && matches,
                        "Pi workflow request does not match a running tool call."
                    );
                    // Forward exactly the payload checked against the live call.
                    record["placeholder"] = call;
                }
                if *route == "candidate" {
                    // Use authenticated receipts in invocation order. Never trust a client-supplied draft.
                    let mut staged = session.actions.iter().collect::<Vec<_>>();
                    staged.sort_by_key(|(sequence, _)| *sequence);
                    record["prior_actions"] =
                        Value::Array(staged.into_iter().map(|(_, op)| op.clone()).collect());
                }
                let answer = if *route == "context_usage" {
                    ensure!(
                        active && contract.workflow_tools.is_some() && pending_call_args.is_empty(),
                        "Context snapshot outside a completed workflow turn."
                    );
                    let context_usage =
                        context_usage_snapshot(crate::string(&record, "placeholder")?)?;
                    trace(
                        identity,
                        json!({"type":"context_usage","contextUsage":context_usage}),
                    )?;
                    Some("recorded".into())
                } else {
                    // The parent cannot emit progress while the synchronous tool
                    // waits. Nested Pi sessions own their own idle watchdog.
                    trace(identity, record)?
                };
                watchdog.deadline.remaining()?;
                watchdog.progress();
                let response = match answer {
                    Some(value) => {
                        json!({"type":"extension_ui_response","id":id,"value":value})
                    }
                    None => json!({"type":"extension_ui_response","id":id,"cancelled":true}),
                };
                serde_json::to_writer(&mut reply, &response)?;
                reply.push(b'\n');
                continue;
            }
            let handshake_progress = new_session
                || (record["type"] == "response"
                    && match record["id"].as_str() {
                        Some("get_commands") => !session.extension_loaded,
                        Some("prompt") => !session.accepted,
                        _ => false,
                    });
            if let Some(receipt) = steering.observe(&record)
                && let Some(identity) = &session.identity
            {
                trace(identity, receipt)?;
            }
            if matches!(
                record["type"].as_str(),
                Some(
                    "agent_start"
                        | "turn_start"
                        | "turn_end"
                        | "agent_end"
                        | "auto_retry_start"
                        | "agent_settled"
                )
            ) {
                ensure!(
                    pending_call_args.is_empty(),
                    "Pi crossed a turn boundary with incomplete workflow tool calls."
                );
                turn_ended = !matches!(record["type"].as_str(), Some("agent_start" | "turn_start"));
            }
            let tool_frame = matches!(
                record["type"].as_str(),
                Some("tool_execution_start" | "tool_execution_end")
            );
            let script_frame =
                record["toolName"] == "codemode" || record.get("parentToolCallId").is_some();
            if tool_frame && script_frame {
                ensure!(
                    active
                        && crate::nonempty_text(&record["toolCallId"]).is_some()
                        && crate::nonempty_text(&record["toolName"]).is_some()
                        && record
                            .get("parentToolCallId")
                            .is_none_or(|parent| crate::nonempty_text(parent).is_some()),
                    "Malformed or inactive codemode call."
                );
            }
            if record["type"] == "tool_execution_start"
                && let (Some(cid), Some(name)) =
                    (record["toolCallId"].as_str(), record["toolName"].as_str())
            {
                ensure!(active, "Pi tool started outside an active workflow turn.");
                let parent = record["parentToolCallId"].as_str().map(str::to_owned);
                if let Some(id) = &parent {
                    ensure!(
                        pending_call_args
                            .get(id)
                            .is_some_and(|(name, _, outer)| name == "codemode" && outer.is_none()),
                        "Missing active codemode parent."
                    );
                }
                pending_call_args.insert(
                    cid.to_owned(),
                    (name.to_owned(), record["args"].clone(), parent),
                );
            }
            if record["type"] == "tool_execution_end" {
                let cid = record["toolCallId"].as_str().unwrap_or_default();
                let pending = pending_call_args.remove(cid);
                ensure!(
                    !script_frame || pending.is_some(),
                    "Missing active codemode call."
                );
                if record["toolName"] == "read"
                    && record["result"]["details"].get("source_read").is_some()
                {
                    ensure!(pending.is_some(), "Missing active source read.");
                }
                ensure!(
                    pending.is_some()
                        || session
                            .started
                            .get(cid)
                            .is_none_or(|start| start.name.is_none()),
                    "Duplicate tool completion."
                );
                let (tname, targs, parent) = pending.unwrap_or_else(|| {
                    (
                        record["toolName"].as_str().unwrap_or_default().to_owned(),
                        json!({}),
                        None,
                    )
                });
                ensure!(
                    parent.as_deref() == record["parentToolCallId"].as_str(),
                    "Mismatched codemode parent."
                );
                if parent.is_some() {
                    ensure!(
                        record["isError"] == true
                            || (record["isError"] == false
                                && tname != "codemode"
                                && contract.active_tools.contains(&tname.as_str())),
                        "Unauthorized nested tool completion."
                    );
                    if record["isError"] == false && tname == "delegate_task" {
                        ensure!(
                            record["result"]["details"]["operation"]["args"] == targs,
                            "Nested delegation does not match the running call."
                        );
                    }
                } else if tname == "codemode" {
                    ensure!(
                        !pending_call_args
                            .values()
                            .any(|(_, _, owner)| owner.as_deref() == Some(cid)),
                        "Codemode completed with unfinished nested calls."
                    );
                }
                let is_err = record["isError"] == true;
                let result_class = if is_err {
                    "error"
                } else if tname == "bash"
                    && matches!(
                        targs["command"].as_str().map(str::trim),
                        Some("echo ." | "true" | ":")
                    )
                {
                    "trivial"
                } else {
                    "ok"
                };
                let fingerprint = watchdog::tool_fingerprint(&tname, &targs, is_err, result_class);
                if !is_err && records_progress(&tname) {
                    batch_progress.push(fingerprint.clone());
                }
                batch_fps.push(fingerprint);
                // Pi completion events omit inputs. Match by call ID before exposing
                // the original arguments alongside the actual result to hooks.
                record["args"] = targs;
            }
            if record["type"] == "turn_end" && !batch_fps.is_empty() {
                let summary = format!("{} tool call(s)", batch_fps.len());
                let action = progress_wd.observe_batch(&batch_fps, &batch_progress, summary);
                batch_fps.clear();
                batch_progress.clear();
                match action {
                    watchdog::StallAction::Continue => (),
                    watchdog::StallAction::InjectRecovery => {
                        let msg = watchdog::ProgressWatchdog::recovery_message(
                            &contract.allowed_next,
                            "repeated equivalent or mixed no-progress tool calls",
                        );
                        if update.len() < contract.frame_limit {
                            serde_json::to_writer(
                                &mut update,
                                &json!({"id":"stall-recovery","type":"steer","message":msg}),
                            )?;
                            update.push(b'\n');
                        }
                    }
                    watchdog::StallAction::FreshResume | watchdog::StallAction::Block => {
                        let msg = format!(
                            "Stopped after repeated no-progress tool batches. Allowed next actions: {}. Recent trace: {}",
                            contract.allowed_next.join(", "),
                            progress_wd.last_trace.join(" -> ")
                        );
                        return Err(AgentBlocked(msg).into());
                    }
                }
            }
            if record["type"] == "message_end"
                && record["message"]["stopReason"] == "error"
                && let Some(error) = record["message"]["errorMessage"].as_str()
                && error.to_ascii_lowercase().contains("loop")
            {
                let action = progress_wd.observe_provider_loop(error);
                if matches!(
                    action,
                    watchdog::StallAction::FreshResume | watchdog::StallAction::Block
                ) {
                    return Err(AgentBlocked(
                        "Provider loop stop triggered recovery limit.".into(),
                    )
                    .into());
                }
            }
            let outcome = session.record(&record, token);
            if tool_frame {
                // A malformed tool frame must not trigger a workflow hook.
                outcome
                    .as_ref()
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
                // Overwrite any counter supplied by the child. Session::record
                // counts every start, including nested and unsuccessful calls.
                record["tool_attempts"] = json!(session.tools);
                if contract.role_tools.is_some()
                    && let Some(name) = record["toolName"].as_str()
                    && !contract.active_tools.contains(&name)
                {
                    // Count attempts at inactive tools without firing hooks or
                    // accepting results from a stale Pi loadout.
                    ensure!(
                        record["type"] == "tool_execution_start" || record["isError"] == true,
                        "Unauthorized role tool {name}."
                    );
                    continue;
                }
            }
            if handshake_progress {
                watchdog.progress();
            }
            if record["toolName"] == "raise_objection" && record["type"] == "tool_execution_end" {
                ensure!(
                    record["isError"] != false
                        || record["result"]["details"]["operation"].is_object(),
                    "Missing tool operation receipt."
                );
            }
            if session.prompt_sent
                && let Some(identity) = &session.identity
                && matches!(
                    record["type"].as_str(),
                    Some(
                        "agent_start"
                            | "message_end"
                            | "compaction_end"
                            | "tool_execution_start"
                            | "tool_execution_end"
                            | "agent_settled"
                    )
                )
            {
                trace(identity, record)?;
            }
            outcome?;
            if new_session
                && let (Some(path), Some(identity)) = (&session.expected_file, &session.identity)
            {
                trace(
                    identity,
                    json!({"type":"loop_session_start","session_file":path}),
                )?;
            }
            if session.accepted && session.settled {
                ensure!(
                    reply.is_empty(),
                    "Pi ended while awaiting an outstanding tool response."
                );
                ensure!(
                    session.expected_event.is_none() || session.event_seen,
                    "Pi settled without the requested role event."
                );
                let reminder = match session.last_error.as_deref() {
                    Some(MISSING_TOOL_ERROR) => Some(
                        "Continue the original task from existing results. The last tool was unavailable. Use only the exact tool names exposed in this session. Do not repeat completed operations. If blocked, explain what is missing.",
                    ),
                    None if session.text.is_some()
                        && session.actions.is_empty()
                        && session.failed_tools.is_empty()
                        && !contract
                            .candidate_cwd
                            .is_some_and(candidates::checkout::has_deliverable) =>
                    {
                        contract.decision_reminder
                    }
                    _ => None,
                };
                if !reprompted && let Some(message) = reminder {
                    reprompted = true;
                    turn_ended = false;
                    session.expected_event = role_session::event_id(contract.role_event, true);
                    session.event_seen = false;
                    let message = role_session::wire_message(contract.role_event, message, true);
                    session.text = None;
                    session.accepted = false;
                    session.settled = false;
                    serde_json::to_writer(
                        &mut reply,
                        &json!({
                            "id":"prompt", "type":"prompt",
                            "message":message
                        }),
                    )?;
                    reply.push(b'\n');
                    ensure!(
                        reply.len() <= contract.frame_limit,
                        "Pi prompt exceeded the action context limit."
                    );
                    continue;
                }
                // Closing input tells Pi to dispose its runtime. Keep the read
                // ends open while Pi flushes stdout and runs shutdown handlers.
                child.stdout = stdout.take();
                child.stderr = stderr.take();
                return session.report();
            }
        }
        if fds[2].revents != 0 && (!reply.is_empty() || !update.is_empty()) {
            // Never interleave two partially written NDJSON frames.
            let output = if update.is_empty() {
                &mut reply
            } else {
                &mut update
            };
            match stdin.write(&output[..output.len().min(process::PIPE_CHUNK)]) {
                Ok(0) => bail!("Pi closed RPC stdin during delegation."),
                Ok(count) => {
                    watchdog.progress();
                    output.drain(..count);
                }
                Err(error) if process::retry_io(&error) => {}
                Err(error) => {
                    return Err(error).context("Could not return the tool response to Pi.");
                }
            }
        } else if fds[2].revents != 0 {
            match stdin.write(&frame[..frame.len().min(process::PIPE_CHUNK)]) {
                Ok(0) => bail!("Pi closed RPC stdin."),
                Ok(count) => {
                    watchdog.progress();
                    *frame = &frame[count..];
                    if write_prompt && frame.is_empty() {
                        // A run starts when the entire prompt reaches stdin.
                        session.prompt_sent = true;
                        watchdog.dispatched = Some(Instant::now());
                        watchdog.first_response = None;
                        watchdog.last_event = "prompt_sent";
                        let identity = session
                            .identity
                            .as_ref()
                            .expect("prompt requires a handshake");
                        trace(identity, json!({"type": "loop_prompt_sent"}))?;
                    }
                }
                Err(error) if process::retry_io(&error) => {}
                Err(error) => return Err(error).context("Could not write to Pi RPC stdin."),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{assert_error, write_script};
    use crate::workspace::git_bytes;
    use std::sync::atomic::Ordering;
    use std::thread;

    const CHECK_REQUESTS: &str = r#"set -eu
for request in get_state get_commands; do
    IFS= read -r line
    test "$line" = "{\"id\":\"$request\",\"type\":\"$request\"}"
done
printf '%s\n' '{"type":"response","id":"get_commands","success":true,"data":{"commands":[{"name":"orbita-protocol","source":"extension"}]}}'"#;
    #[test]
    fn context_usage_snapshot_validates_numeric_fields_and_allows_compaction_clear() -> Result<()> {
        assert_eq!(
            context_usage_snapshot(r#"{"tokens":null,"contextWindow":4096}"#)?,
            json!({"tokens":null,"contextWindow":4096})
        );
        assert_eq!(
            context_usage_snapshot(r#"{"tokens":0,"contextWindow":4096}"#)?,
            json!({"tokens":0,"contextWindow":4096})
        );
        for encoded in [
            "not JSON",
            r#"{"contextWindow":4096}"#,
            r#"{"tokens":"123","contextWindow":4096}"#,
            r#"{"tokens":-1,"contextWindow":4096}"#,
            r#"{"tokens":1.5,"contextWindow":4096}"#,
            r#"{"tokens":1,"contextWindow":0}"#,
            r#"{"tokens":1}"#,
        ] {
            assert!(
                context_usage_snapshot(encoded).is_err(),
                "accepted {encoded}"
            );
        }
        Ok(())
    }

    const COMPLETE: &str = r#"disposition=started
case "${line:-}" in
    *orbita-protocol\ *)
        event_id=$(printf '%s' "$line" | sed -n 's/.*orbita-protocol \([^ ]*\) .*/\1/p')
        printf '{"type":"message_end","message":{"role":"custom","customType":"pi-loop.event","details":{"id":"%s"}}}\n' "$event_id"
        disposition=handled ;;
esac
printf '%s\n' '{"type":"tool_execution_start","toolName":"list_files"}'
printf '%s\n' '{"type":"tool_execution_end","toolName":"list_files","isError":false}'
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'
printf '{"type":"response","id":"prompt","success":true,"data":{"disposition":"%s"}}\n' "$disposition"
"#;

    fn with_operation(name: &str, args: Value) -> String {
        let token = "RECEIPT_TOKEN";
        let event = json!({"type":"tool_execution_end","toolCallId":"op1","toolName":name,"isError":false,
            "result":{"details":{"token":token,"operation":{"name":name,"args":args}}}});
        format!(
            r#"token=$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' "$ORBITA_CONTEXT")
echo '{event}'
{COMPLETE}"#
        )
        .replace("RECEIPT_TOKEN", r#"'"$token"'"#)
    }

    fn handshake(model: &str, thinking: Option<&str>) -> String {
        let mut state =
            json!({"model": {"provider": "test", "id": model}, "sessionId": "one-action"});
        if let Some(level) = thinking {
            state["thinkingLevel"] = level.into();
        }
        let response = json!({"type":"response", "id":"get_state", "success":true, "data":state});
        let response = response.to_string().replace(
            r#""sessionId""#,
            r#""sessionFile":"'$session_file'","sessionId""#,
        );
        format!(
            r#"{CHECK_REQUESTS}
session_file=
prev=
for arg do
    if [ "$prev" = --session ]; then session_file=$arg; touch "$arg"; fi
    prev=$arg
done
printf '%s\n' '{response}'"#
        )
    }

    fn peer(root: &Path, body: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir(root)
            .arg("-c")
            .arg(format!("{}\n{body}", handshake("model", None)));
        cmd
    }

    fn prompt_exchange(
        cmd: Command,
        timeout: Duration,
        mut trace: impl FnMut(&SessionIdentity, Value) -> Result<()>,
    ) -> Result<Report> {
        exchange(
            cmd,
            "action",
            "go",
            90_000,
            timeout,
            &AtomicBool::new(false),
            |id, event| trace(id, event).map(|_| None),
        )
    }

    #[test]
    fn role_events_require_the_exact_custom_receipt_and_command_ack() -> Result<()> {
        let root = tempfile::tempdir()?;
        let event =
            json!({"kind":"research.completed","phase":"brainstorm_synthesize","id":"expected"});
        let receipt = r#"echo '{"type":"message_end","message":{"role":"custom","customType":"pi-loop.event","details":{"id":"expected"}}}'"#;
        for (messages, disposition, expected) in [
            (receipt.to_string(), "handled", None),
            (
                receipt.replace("expected", "unrelated"),
                "handled",
                Some("Unexpected or duplicate"),
            ),
            (
                format!("{receipt}\n{receipt}"),
                "handled",
                Some("Unexpected or duplicate"),
            ),
            (
                String::new(),
                "handled",
                Some("without the requested role event"),
            ),
            (receipt.to_string(), "started", Some("did not start")),
        ] {
            let script = format!(
                r#"IFS= read -r line
{messages}
echo '{{"type":"response","id":"prompt","success":true,"data":{{"disposition":"{disposition}"}}}}'
echo '{{"type":"message_end","message":{{"role":"assistant","stopReason":"stop","content":[{{"type":"text","text":"ok"}}]}}}}'
echo '{{"type":"agent_settled","aborted":false}}'"#
            );
            let mut contract = RpcContract::new("action", 90_000);
            contract.role_event = Some(&event);
            let result = exchange_with_limits(
                peer(root.path(), &script),
                contract,
                "new report",
                &Deadline::new(Duration::from_secs(3), None, "test"),
                Duration::from_secs(3),
                |_, _| Ok(None),
            );
            if let Some(reason) = expected {
                let error = result.expect_err("invalid event accepted");
                assert!(error.to_string().contains(reason), "{error}");
            } else {
                assert_eq!(result?.text, "ok");
            }
        }
        Ok(())
    }

    #[test]
    fn unavailable_tool_retries_once_in_same_session() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let failure = r#"IFS= read -r line
printf '%s\n' '{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}' '{"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"(The model asked for a tool this session doesn\u0027t have.)"}]}}' '{"type":"agent_settled","aborted":false}'"#;
        let cmd = peer(
            temp.path(),
            &format!("{failure}\nIFS= read -r line\n{COMPLETE}"),
        );
        let report = prompt_exchange(cmd, Duration::from_secs(3), |_, _| Ok(()))?;
        assert_eq!(report.text, "ok");
        let cmd = peer(temp.path(), &format!("{failure}\n{failure}"));
        let error = prompt_exchange(cmd, Duration::from_secs(3), |_, _| Ok(()))
            .err()
            .unwrap();
        assert!(error.to_string().contains("unavailable tool"), "{error}");
        Ok(())
    }

    #[test]
    fn review_repairs_a_missing_decision_once_without_inventing_acceptance() -> Result<()> {
        let root = tempfile::tempdir()?;
        let receipt = r#"echo '{"type":"tool_execution_end","toolCallId":"one","toolName":"accept_contribution","isError":false,"result":{"details":{"token":"action","operation":{"name":"accept_contribution","args":{"adopted":"只适用于算例"}}}}}'"#;
        for (first, second) in [("", receipt), ("", ""), (receipt, "")] {
            let cmd = peer(
                root.path(),
                &format!(
                    r#"IFS= read -r _
{first}
{COMPLETE}
if IFS= read -r reminder; then
    case "$reminder" in *review_again*) ;; *) exit 4 ;; esac
    echo retry >> retries
    {second}
    {COMPLETE}
fi"#
                ),
            );
            let mut contract = RpcContract::new("action", 90_000);
            contract.decision_reminder = Some("review_again");
            let report = exchange_with_limits(
                cmd,
                contract,
                "review",
                &Deadline::new(Duration::from_secs(3), None, "test"),
                Duration::from_secs(3),
                |_, _| Ok(None),
            )?;
            let result = crate::brainstorming::complete(
                "research_supervise",
                true,
                &Value::Null,
                &report.text,
                &report.actions,
            );
            if first.is_empty() && second.is_empty() {
                assert!(result.is_err());
            } else {
                assert_eq!(result?["adopted"], "只适用于算例");
            }
        }
        assert_eq!(
            fs::read_to_string(root.path().join("retries"))?,
            "retry\nretry\n"
        );
        Ok(())
    }

    #[test]
    fn multiplexes_large_frames_and_accepts_late_prompt_acknowledgement() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let prompt = "abc\n雪\u{2028}".repeat(90_000);
        let mut expected =
            serde_json::to_vec(&json!({"id":"prompt","type":"prompt","message":prompt}))?;
        expected.push(b'\n');
        let mut cmd = peer(
            temp.path(),
            &format!(
                r#"
dd if=/dev/zero bs=32768 count=32 >&2 2>/dev/null
printf '{{"type":"padding","text":"'
head -c 250000 /dev/zero | tr '\000' 'x'
printf '"}}\r\n'
head -c "$FRAME_SIZE" > received
{COMPLETE}"#
            ),
        );
        cmd.env("FRAME_SIZE", expected.len().to_string());
        let mut trace = Vec::new();
        let report = exchange(
            cmd,
            "action",
            &prompt,
            2_000_000,
            Duration::from_secs(5),
            &AtomicBool::new(false),
            |_, record| {
                trace.push(record["type"].as_str().unwrap().to_owned());
                Ok(None)
            },
        )?;
        assert_eq!(fs::read(temp.path().join("received"))?, expected);
        assert_eq!(report.text, "ok");
        assert_eq!(
            report.receipt(),
            json!({"model":"test/model","thinking":null,"session":"one-action","tool_calls":1})
        );
        assert_eq!(
            trace,
            [
                "loop_prompt_sent",
                "tool_execution_start",
                "tool_execution_end",
                "message_end",
                "agent_settled"
            ]
        );
        Ok(())
    }

    #[test]
    fn bounds_prompt_before_spawn_and_requires_verified_ephemeral_session() -> Result<()> {
        let stop = AtomicBool::new(false);
        let timeout = Duration::from_secs(3);
        let error = exchange(
            Command::new("/no-such-pi"),
            "action",
            "雪",
            12,
            timeout,
            &stop,
            |_, _| panic!("oversized prompt was traced"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("action context limit"));
        let mut session = Session::default();
        let state = json!({"id":"get_state", "success":true, "data":{"model":{"provider":"p","id":"m"}, "sessionId":"s", "sessionFile":"saved.jsonl"}});
        assert_error(session.response(&state), "ephemeral");
        let commands = json!({"id":"get_commands","success":true,"data":{"commands":[{"name":"orbita-protocol","source":"prompt"}]}});
        assert_error(session.response(&commands), "extension");

        Ok(())
    }

    #[test]
    fn records_a_dispatched_prompt_when_pi_exits_before_metering() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut trace = Vec::new();
        let error = prompt_exchange(
            peer(temp.path(), "IFS= read -r line"),
            Duration::from_secs(3),
            |identity, record| {
                assert_eq!(identity.model, "test/model");
                trace.push(record);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("exited without completing"));
        assert_eq!(trace, [json!({"type":"loop_prompt_sent"})]);
        Ok(())
    }

    #[test]
    fn rejects_stale_duplicate_invalid_and_missing_results() -> Result<()> {
        let receipt = |token: &str, args: Value| {
            json!({"type":"tool_execution_end","toolName":"approve_review","toolCallId":"decision","isError":false,
            "result":{"details":{"token":token,"operation":{"name":"approve_review","args":args}}}})
        };
        let mut session = Session {
            prompt_sent: true,
            accepted: true,
            ..Default::default()
        };
        assert!(
            session
                .record(&receipt("old", json!({})), "current")
                .is_err()
        );
        assert!(
            session
                .record(&receipt("current", json!([])), "current")
                .is_err()
        );
        let result = receipt("current", json!({}));
        session.record(&result, "current")?;
        assert_error(session.record(&result, "current"), "Duplicate");
        assert!(
            session
                .record(&json!({"type":"agent_settled","aborted":true}), "current")
                .is_err()
        );
        session.record(&json!({"type":"agent_settled","aborted":false}), "current")?;
        assert_error(session.report(), "without a complete");
        Ok(())
    }

    #[test]
    fn terminal_tool_receipt_cannot_replace_the_final_reply() -> Result<()> {
        for (submitted, failed) in [(true, false), (false, false), (true, true)] {
            let mut session = Session {
                prompt_sent: true,
                accepted: true,
                identity: Some(SessionIdentity {
                    model: "model".into(),
                    thinking: None,
                    session: "worker".into(),
                }),
                ..Default::default()
            };
            session.record(&json!({"type":"tool_execution_start","toolName":"submit_result","toolCallId":"submit"}),"token")?;
            session.record(&json!({"type":"tool_execution_end","toolName":"submit_result","toolCallId":"submit","isError":failed,
                "result":{"details":{"token":"token","submitted":submitted,"operation":{"name":"submit_result","args":{"status":"deliver","report":"完整正文","summary":"结论"}}}}}),"token")?;
            session.record(
                &json!({"type":"message_start","message":{"role":"toolResult"}}),
                "token",
            )?;
            assert!(session.report().is_err());
            session.record(&json!({"type":"agent_settled","aborted":false}), "token")?;
            assert_error(session.report(), "without a complete");
        }
        Ok(())
    }

    #[test]
    fn dispatch_requires_a_complete_successful_batch_and_clean_settlement() -> Result<()> {
        let batch = |receipts: &[&str]| -> Result<Session> {
            let mut s = Session {
                prompt_sent: true,
                accepted: true,
                identity: Some(SessionIdentity {
                    model: "model".into(),
                    thinking: None,
                    session: "lead".into(),
                }),
                ..Session::default()
            };
            let message = json!({"role":"assistant","stopReason":"toolUse","content":[
                {"type":"text","text":"工具前说明不能当成果"},
                {"type":"toolCall","id":"first","name":"delegate_task","arguments":{"task":"first"}},
                {"type":"toolCall","id":"second","name":"delegate_task","arguments":{"task":"second"}},
                {"type":"toolCall","id":"ac","name":"add_acceptance"}]});
            s.record(&json!({"type":"message_end","message":message}), "token")?;
            for id in ["first", "second"] {
                s.record(&json!({"type":"tool_execution_start","toolCallId":id,"toolName":"delegate_task"}), "token")?;
            }
            for id in receipts {
                s.record(
                    &json!({"type":"tool_execution_end","toolCallId":id,"toolName":"delegate_task",
                    "isError":false, "result":{"details":{"token":"token","dispatch":true,
                    "operation":{"name":"delegate_task","args":{"task":id},
                        "delegation":{"mode":"async","task_id":id,"thread_id":id}}}}}),
                    "token",
                )?;
            }
            s.record(&json!({"type":"tool_execution_start","toolCallId":"ac","toolName":"add_acceptance"}), "token")?;
            s.record(&json!({"type":"tool_execution_end","toolCallId":"ac","toolName":"add_acceptance",
                "isError":false,"result":{"details":{"token":"token","operation":{"name":"add_acceptance","args":{"text":"Keep order"}}}}}),"token")?;
            s.record(&json!({"type":"turn_end","message":message}), "token")?;
            Ok(s)
        };
        assert!(batch(&["first"]).is_err());
        assert!(batch(&["second", "second"]).is_err());
        let mut interrupted = batch(&["first", "second"])?;
        assert!(interrupted.report().is_err());
        assert!(
            interrupted
                .record(&json!({"type":"agent_settled","aborted":true}), "token")
                .is_err()
        );
        let empty = json!({"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[]}});
        for event in [
            json!({"type":"auto_retry_start"}),
            json!({"type":"agent_end","willRetry":true}),
            json!({"type":"agent_start"}),
            json!({"type":"tool_execution_end","toolName":"read","isError":true}),
            empty.clone(),
        ] {
            let mut stale = batch(&["first", "second"])?;
            stale.record(&event, "token")?;
            stale.record(&empty, "token")?;
            stale.record(&json!({"type":"agent_settled","aborted":false}), "token")?;
            assert_error(stale.report(), "without a complete");
        }
        for reason in ["length", "aborted", "error", "toolUse"] {
            let mut incomplete = batch(&["first", "second"])?;
            let mut last = empty.clone();
            last["message"]["stopReason"] = json!(reason);
            incomplete.record(&last, "token")?;
            incomplete.record(&json!({"type":"agent_settled","aborted":false}), "token")?;
            assert!(incomplete.report().is_err(), "{reason}");
        }
        let mut s = batch(&["second", "first"])?;
        s.record(&json!({"type":"agent_settled","aborted":false}), "token")?;
        let report = s.report()?;
        assert!(report.dispatch && report.text.is_empty());
        assert_eq!(report.actions[0]["args"]["task"], "first");
        assert_eq!(report.actions[1]["args"]["task"], "second");
        assert_eq!(report.actions[2]["args"]["text"], "Keep order");
        Ok(())
    }

    fn end(id: &str, name: &str, details: Value) -> Value {
        json!({"type":"tool_execution_end","toolCallId":id,"toolName":name,"isError":false,
            "result":{"details":details}})
    }

    #[test]
    fn dispatch_rejects_failed_sibling_and_wrong_or_missing_delegate_authentication() -> Result<()>
    {
        let start = |id: &str, name: &str| json!({"type":"tool_execution_start","toolName":name,"toolCallId":id});
        for mode in [
            "failed_sibling",
            "missing_dispatch",
            "wrong_name",
            "stale_token",
        ] {
            let mut session = Session {
                prompt_sent: true,
                ..Session::default()
            };
            let event = json!({"type":"turn_end","message":{"role":"assistant","stopReason":"toolUse","content":[
                {"type":"toolCall","id":"read","name":"read"},
                {"type":"toolCall","id":"delegate","name":"delegate_task","arguments":{"task":"check"}}]}});
            let result = (|| -> Result<()> {
                session.record(&start("read", "read"), "token")?;
                let mut read = end("read", "read", json!({}));
                read["isError"] = json!(mode == "failed_sibling");
                session.record(&read, "token")?;
                session.record(
                    &start(
                        "delegate",
                        if mode == "wrong_name" {
                            "read"
                        } else {
                            "delegate_task"
                        },
                    ),
                    "token",
                )?;
                let details = json!({"token":if mode=="stale_token" {"old"} else {"token"},
                    "dispatch":mode!="missing_dispatch","operation":{"name":"delegate_task","args":{"task":"check"}}});
                session.record(&end("delegate", "delegate_task", details), "token")?;
                session.record(&event, "token")
            })();
            assert!(result.is_err(), "{mode}");
            assert!(!session.dispatch);
            assert!(session.report().is_err());
        }
        Ok(())
    }

    #[test]
    fn conflicting_review_receipt_does_not_replace_or_approve() -> Result<()> {
        let mut session = Session {
            prompt_sent: true,
            accepted: true,
            identity: Some(SessionIdentity {
                model: "model".into(),
                thinking: None,
                session: "verifier".into(),
            }),
            ..Session::default()
        };
        let message = json!({"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"Kept both."}]});
        session.record(&json!({"type":"message_end","message":message}), "token")?;
        for (id, name) in [
            ("check", "check_document"),
            ("a", "request_changes"),
            ("b", "request_changes"),
        ] {
            session.record(
                &json!({"type":"tool_execution_start","toolCallId":id,"toolName":name}),
                "token",
            )?;
        }
        session.record(&end("check", "check_document", json!({"token":"token","accepted":true,"business_status":"recorded",
            "operation":{"name":"check_document","args":{"path":"proposal.md","quote":"Draft","assessment":"both"}}})), "token")?;
        session.record(&end("a", "request_changes", json!({"token":"token","accepted":true,"business_status":"recorded","receipt_id":"a".repeat(64),
            "operation":{"name":"request_changes","args":{"reason":"Missing close."}}})), "token")?;
        session.record(&end("b", "request_changes", json!({"token":"token","accepted":false,"business_status":"conflict","receipt_id":"a".repeat(64),
            "attempted_receipt_id":"b".repeat(64)})), "token")?;
        session.record(&json!({"type":"turn_end","message":message}), "token")?;
        session.record(&json!({"type":"message_end","message":message}), "token")?;
        session.record(&json!({"type":"agent_settled","aborted":false}), "token")?;
        let report = session.report()?;
        assert!(report.decision_conflict);
        assert!(report.failed_tools.is_empty());
        assert_eq!(
            report
                .actions
                .iter()
                .filter(|op| op["name"] == "request_changes")
                .count(),
            1
        );
        assert_eq!(
            report
                .actions
                .iter()
                .find(|op| op["name"] == "request_changes")
                .unwrap()["args"]["reason"],
            "Missing close."
        );
        assert!(
            report
                .actions
                .iter()
                .all(|op| op["args"]["reason"] != "Unknown order.")
        );
        Ok(())
    }

    #[test]
    fn only_a_final_clean_assistant_turn_survives_retry() -> Result<()> {
        let message = |reason: &str, text: &str| {
            json!({"type":"message_end","message":{"role":"assistant","stopReason":reason,
            "content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":text}] }})
        };
        let settled = json!({"type":"agent_settled","aborted":false});
        for last in [
            message("toolUse", "prelude"),
            message("error", "partial"),
            message("length", "cut"),
            message("aborted", "broken"),
            message("stop", "   "),
            message(
                "stop",
                "(The model asked for a tool this session doesn't have.)",
            ),
            json!({"type":"auto_retry_start"}),
            json!({"type":"turn_start"}),
        ] {
            let mut session = Session {
                prompt_sent: true,
                accepted: true,
                ..Default::default()
            };
            session.record(&message("stop", "stale"), "current")?;
            session.record(&last, "current")?;
            session.record(&settled, "current")?;
            assert!(session.text.is_none(), "{last}");
            assert!(session.report().is_err());
            session.record(&json!({"type":"agent_start"}), "current")?;
            session.record(&message("stop", "## 完整\n\n正文"), "current")?;
            assert!(!session.settled);
            session.record(&settled, "current")?;
            assert_eq!(session.text.as_deref(), Some("## 完整\n\n正文"));
            assert!(session.last_error.is_none());
        }
        Ok(())
    }

    #[test]
    fn deadline_and_cancellation_interrupt_blocked_writes() -> Result<()> {
        for cancel in [false, true] {
            let temp = tempfile::tempdir()?;
            let began = temp.path().join("began");
            let stop = AtomicBool::new(false);
            let timeout = if cancel {
                Duration::from_secs(5)
            } else {
                Duration::from_millis(500)
            };
            let cmd = peer(
                temp.path(),
                "dd bs=1 count=1 of=began 2>/dev/null; exec sleep 5",
            );
            let error = thread::scope(|scope| {
                if cancel {
                    scope.spawn(|| {
                        let end = Instant::now() + Duration::from_secs(3);
                        while !began.exists() && Instant::now() < end {
                            thread::sleep(Duration::from_millis(10));
                        }
                        stop.store(true, Ordering::Relaxed);
                    });
                }
                exchange(
                    cmd,
                    "action",
                    &"x".repeat(800_000),
                    1_000_000,
                    timeout,
                    &stop,
                    |_, _| panic!("partially written prompt was traced"),
                )
                .unwrap_err()
            });
            assert_eq!(fs::read(began)?, b"{");
            assert!(
                error
                    .to_string()
                    .contains(if cancel { "interrupted" } else { "deadline" }),
                "{error:#}"
            );
        }
        Ok(())
    }

    #[test]
    fn action_budget_is_opt_in_and_independent_of_idle_time() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let load = |run: &str| {
            Settings::from_text(
                &format!(
                    "[project]\nallowed_paths=['*']\n[checks.unit]\nargv=['true']\n[run]\n{run}"
                ),
                temp.path(),
            )
        };
        let settings = load("")?;
        assert_eq!((settings.timeout, settings.pi_idle_timeout), (0, 900));
        let settings = load("step_timeout=31\npi_idle_timeout=8")?;
        assert_eq!((settings.timeout, settings.pi_idle_timeout), (31, 8));
        assert!(load("step_timeout=0").is_err());
        assert!(load("pi_idle_timeout=0").is_err());
        Ok(())
    }

    #[test]
    fn watchdog_distinguishes_streaming_work_from_noise() -> Result<()> {
        for kind in ["text_delta", "thinking_delta", "toolcall_delta"] {
            assert!(sessions::is_progress(&json!({"type":"message_update",
                "assistantMessageEvent":{"type":kind,"delta":"x"}})));
        }
        assert!(sessions::is_progress(
            &json!({"type":"tool_execution_update",
            "partialResult":{"content":[{"type":"text","text":"result"}]}})
        ));
        for event in [
            json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":""}}),
            json!({"type":"tool_execution_update","partialResult":{"content":[]}}),
            json!({"type":"extension_ui_request","method":"notify"}),
            json!({"type":"auto_retry_start"}),
        ] {
            assert!(!sessions::is_progress(&event));
        }
        let temp = tempfile::tempdir()?;
        for (event, expected) in [
            (
                r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"x"}}"#,
                true,
            ),
            (r#"{"type":"heartbeat"}"#, false),
        ] {
            let cmd = peer(
                temp.path(),
                &format!(
                    r#"IFS= read -r _
for i in 1 2 3 4 5 6; do
  sleep 0.08
  echo noise >&2
  echo '{event}'
done
{COMPLETE}"#
                ),
            );
            let result = exchange_with_limits(
                cmd,
                RpcContract::new("action", 90_000),
                "go",
                &Deadline::new(Duration::ZERO, None, "test"),
                Duration::from_millis(300),
                |_, _| Ok(None),
            );
            if expected {
                assert_eq!(result?.text, "ok");
            } else {
                assert!(result.unwrap_err().to_string().contains("idle timeout"));
            }
        }
        Ok(())
    }

    #[test]
    fn watchdog_counts_new_evidence_pages_but_not_rewriting_todos() {
        use watchdog::{MIXED_STALL_LIMIT, ProgressWatchdog, StallAction, tool_fingerprint};
        for tool in ["thread_read", "read_evidence", "update_plan"] {
            let mut watchdog = ProgressWatchdog::default();
            for i in 0..MIXED_STALL_LIMIT {
                let args = match tool {
                    "thread_read" => json!({"thread_id":"parent","view":"messages","offset":i}),
                    "read_evidence" => json!({"id":1,"offset":i}),
                    _ => json!({"plan":[{"step":format!("step {i}"),"status":"pending"}]}),
                };
                let batch = [tool_fingerprint(tool, &args, false, "ok")];
                let keys = if records_progress(tool) {
                    &batch[..]
                } else {
                    &[]
                };
                let stalled = tool == "update_plan" && i + 1 == MIXED_STALL_LIMIT;
                assert_eq!(
                    watchdog.observe_batch(&batch, keys, tool.into()),
                    if stalled {
                        StallAction::InjectRecovery
                    } else {
                        StallAction::Continue
                    }
                );
            }
        }
    }

    #[test]
    fn repeated_updates_report_the_last_observed_step_without_diagnosing_the_provider() {
        let deadline = Deadline::new(Duration::ZERO, None, "test");
        let mut watcher = Watchdog::new(&deadline, Duration::from_millis(500));
        watcher.dispatched = Some(Instant::now());
        watcher.observe(&json!({"type":"tool_execution_start","toolName":"read"}));
        let event = json!({"type":"tool_execution_update","toolCallId":"t","partialResult":{"details":{"stage":"waiting"}}});
        for _ in 0..4 {
            watcher.observe(&event);
        }
        watcher.last_progress = Instant::now() - Duration::from_secs(1);
        watcher.observe(&event);
        let error = watcher.remaining().unwrap_err();
        assert!(error.is::<IdleTimeout>());
        for detail in [
            "last_event=tool_update",
            "tools_running=1",
            "repeated_updates=4",
            "cause=unknown",
        ] {
            assert!(error.to_string().contains(detail));
        }
        watcher.observe(&json!({"type":"tool_execution_end","toolName":"read"}));
        assert!(watcher.remaining().is_ok());
        assert_eq!(watcher.tools_running, 0);
    }

    const STARTED: &str =
        r#"{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}"#;

    fn workflow_frames(id: &str, call: &Value) -> (Value, Value) {
        let start = json!({"type":"tool_execution_start","toolName":call["name"],
            "toolCallId":call["call_id"],"args":call["args"]});
        let request = json!({"type":"extension_ui_request","id":id,"method":"input",
            "title":"orbita:workflow:RPC_TOKEN", "placeholder":call.to_string()});
        (start, request)
    }

    #[test]
    fn nested_receipts_settle_as_children_and_ignore_script_output() -> Result<()> {
        let mut session = Session {
            prompt_sent: true,
            ..Session::default()
        };
        let start = |name: &str, id: &str| json!({"type":"tool_execution_start","toolName":name,"toolCallId":id});
        session.record(&start("codemode", "script"), "token")?;
        for name in ["check_document", "approve_review", "read", "write", "bash"] {
            let parent = json!({"parentToolCallId":"script"});
            session.record(&crate::patch(&start(name, name), parent.clone()), "token")?;
            let details = if matches!(name, "check_document" | "approve_review") {
                json!({"token":"token", "operation":{"name":name,"args":{}}, "receipt_id":"test"})
            } else {
                json!({})
            };
            session.record(&crate::patch(&end(name, name, details), parent), "token")?;
        }
        session.record(
            &end(
                "script",
                "codemode",
                json!({"token":"token","operation":{"name":"approve_review","args":{}}}),
            ),
            "token",
        )?;
        assert_eq!(session.tools, 6);
        assert_eq!(session.actions.len(), 2);
        assert_eq!(session.actions[0].1["name"], "check_document");
        assert_eq!(session.decision_receipt.as_deref(), Some("test"));
        assert!(session.native_calls.contains_key("write"));
        assert!(session.native_calls.contains_key("bash"));
        Ok(())
    }

    #[test]
    fn nested_delegation_requires_its_completed_parent_in_the_batch() -> Result<()> {
        for parent in ["script", "other"] {
            let mut s = Session {
                prompt_sent: true,
                ..Session::default()
            };
            s.record(
                &json!({"type":"tool_execution_start","toolName":"codemode","toolCallId":"script"}),
                "token",
            )?;
            s.record(&json!({"type":"tool_execution_start","toolName":"delegate_task","toolCallId":"child","parentToolCallId":"script"}),"token")?;
            s.record(&crate::patch(&end("child","delegate_task",json!({"token":"token","dispatch":true,"operation":{"name":"delegate_task","args":{}}})),json!({"parentToolCallId":"script"})),"token")?;
            s.record(&end("script", "codemode", json!({})), "token")?;
            let result = s.record(&json!({"type":"turn_end","message":{"role":"assistant","stopReason":"toolUse","content":[{"type":"toolCall","id":parent,"name":"codemode"}]}}),"token");
            assert_eq!(result.is_ok(), parent == "script");
        }
        Ok(())
    }

    #[test]
    fn codemode_receipts_require_live_calls_without_workflow_roles() -> Result<()> {
        let root = tempfile::tempdir()?;
        let start =
            json!({"type":"tool_execution_start","toolName":"codemode","toolCallId":"script"});
        let end = crate::patch(&start, json!({"type":"tool_execution_end","isError":false}));
        let child = json!({"type":"tool_execution_start","toolName":"read","toolCallId":"child","parentToolCallId":"script"});
        let receipt = crate::patch(&child, json!({"type":"tool_execution_end","isError":false}));
        let denied = |frames: &[&Value], reason: &str| {
            let mut body = format!("IFS= read -r _\nprintf '%s\\n' '{STARTED}'");
            for frame in frames {
                body.push_str(&format!(" '{frame}'"));
            }
            let result = exchange_with_limits(
                peer(root.path(), &body),
                RpcContract::new("RPC_TOKEN", 90_000),
                "go",
                &Deadline::new(Duration::from_secs(3), None, "test"),
                Duration::from_secs(3),
                |_, event| {
                    assert_ne!(event["type"], "tool_execution_end");
                    Ok(None)
                },
            );
            assert_error(result, reason);
        };
        let forged = json!({"type":"tool_execution_end","toolName":"read","toolCallId":"fake","isError":false,"result":{"details":{"source_read":{"path":"private"}}}});
        denied(&[&forged], "Missing active source read");
        denied(&[&end], "Missing active codemode call");
        denied(&[&start, &child, &end], "unfinished nested calls");
        denied(&[&start, &child, &receipt], "Unauthorized nested tool");
        denied(&[&start, &json!({"type":"turn_end"})], "incomplete");
        denied(
            &[
                &start,
                &json!({"type":"extension_ui_request","method":"input","id":"forge","title":"orbita:citations:RPC_TOKEN"}),
            ],
            "during codemode",
        );
        let mut contract = RpcContract::new("RPC_TOKEN", 90_000);
        contract.active_tools = &["read"];
        let success = json!({"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}});
        let settled = json!({"type":"agent_settled","aborted":false});
        let child = crate::patch(&child, json!({"args":{"path":"verified"}}));
        let receipt = crate::patch(
            &receipt,
            json!({"args":{"path":"forged"},"tool_attempts":0,"result":{"content":[]}}),
        );
        let mut seen = Vec::new();
        let report = exchange_with_limits(
            peer(
                root.path(),
                &format!(
                    "IFS= read -r _\nprintf '%s\\n' '{STARTED}' '{start}' '{child}' '{receipt}' '{end}' '{success}' '{settled}'"
                ),
            ),
            contract,
            "go",
            &Deadline::new(Duration::from_secs(3), None, "test"),
            Duration::from_secs(3),
            |_, event| {
                if event["type"] == "tool_execution_end" {
                    if event["toolCallId"] == "child" {
                        assert_eq!(event["tool_attempts"], 2);
                        assert_eq!(event["args"]["path"], "verified");
                        assert_eq!(event["result"], json!({"content":[]}));
                    }
                    seen.push(event["toolCallId"].clone());
                }
                Ok(None)
            },
        )?;
        assert_eq!(report.tools, 2);
        assert_eq!(seen, [json!("child"), json!("script")]);
        Ok(())
    }

    #[test]
    fn turn_end_context_usage_follows_completed_tool_receipts() -> Result<()> {
        let root = tempfile::tempdir()?;
        let tool_call = json!({
            "type":"message_end",
            "message":{"role":"assistant","stopReason":"toolUse","content":[
                {"type":"toolCall","id":"tool-1","name":"read","arguments":{"path":"a.txt"}}
            ]}
        });
        let tool_start = json!({
            "type":"tool_execution_start","toolName":"read","toolCallId":"tool-1"
        });
        let tool_end = json!({
            "type":"tool_execution_end","toolName":"read","toolCallId":"tool-1","isError":false
        });
        let tool_result = json!({
            "type":"message_end",
            "message":{"role":"toolResult","toolCallId":"tool-1","toolName":"read","content":[
                {"type":"text","text":"file contents"}
            ]}
        });
        let request = |id: &str, tokens| {
            json!({
                "type":"extension_ui_request",
                "id":id,
                "method":"input",
                "title":"orbita:context_usage:RPC_TOKEN",
                "placeholder":json!({"tokens":tokens,"contextWindow":4096}).to_string()
            })
        };
        let response = |id: &str| {
            json!({
                "type":"extension_ui_response","id":id,"value":"recorded"
            })
        };
        let first_turn_end = json!({
            "type":"turn_end",
            "turnIndex":0,
            "timestamp":1,
            "message":{"role":"assistant","stopReason":"toolUse","content":[
                {"type":"toolCall","id":"tool-1","name":"read","arguments":{"path":"a.txt"}}
            ]},
            "toolResults":[{"role":"toolResult","toolCallId":"tool-1","toolName":"read","content":[
                {"type":"text","text":"file contents"}
            ]}],
            "messageEntryId":"assistant-1",
            "toolResultEntryIds":["tool-result-1"]
        });
        let second_turn_start = json!({"type":"turn_start","turnIndex":1,"timestamp":2});
        let final_message = json!({
            "type":"message_end",
            "message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}
        });
        let second_turn_end = json!({
            "type":"turn_end",
            "turnIndex":1,
            "timestamp":3,
            "message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]},
            "toolResults":[],
            "messageEntryId":"assistant-2",
            "toolResultEntryIds":[]
        });
        let settled = json!({"type":"agent_settled","aborted":false});
        let body = format!(
            r#"IFS= read -r _
printf '%s\n' '{STARTED}' '{tool_call}' '{tool_start}' '{tool_end}' '{tool_result}' '{first_request}'
IFS= read -r response
test "$response" = '{first_response}'
printf '%s\n' '{first_turn_end}' '{second_turn_start}' '{final_message}' '{second_request}'
IFS= read -r response
test "$response" = '{second_response}'
printf '%s\n' '{second_turn_end}' '{settled}'"#,
            first_request = request("context-1", 123),
            first_response = response("context-1"),
            second_request = request("context-2", 456),
            second_response = response("context-2"),
        );
        let tools = crate::workflow::tools::chat_schemas();
        let mut contract = RpcContract::new("RPC_TOKEN", 90_000);
        contract.workflow_tools = Some(&tools);
        let mut traced = Vec::new();
        let report = exchange_with_limits(
            peer(root.path(), &body),
            contract,
            "go",
            &Deadline::new(Duration::from_secs(2), None, "test"),
            Duration::from_secs(2),
            |identity, event| {
                if matches!(
                    event["type"].as_str(),
                    Some("message_end" | "tool_execution_end" | "context_usage")
                ) {
                    traced.push((identity.session.clone(), event));
                }
                Ok(None)
            },
        )?;
        assert_eq!(report.text, "ok");
        let receipt = traced
            .iter()
            .position(|(_, event)| event["type"] == "tool_execution_end")
            .context("missing completed tool receipt")?;
        let snapshots = traced
            .iter()
            .enumerate()
            .filter_map(|(index, (_, event))| (event["type"] == "context_usage").then_some(index))
            .collect::<Vec<_>>();
        assert_eq!(
            snapshots.len(),
            2,
            "expected one snapshot per turn: {traced:?}"
        );
        let final_message = traced
            .iter()
            .position(|(_, event)| {
                event["type"] == "message_end" && event["message"]["content"][0]["text"] == "ok"
            })
            .context("missing second-turn assistant message")?;
        assert!(
            receipt < snapshots[0],
            "first snapshot preceded tool receipt: {traced:?}"
        );
        assert!(
            snapshots[0] < final_message && final_message < snapshots[1],
            "turn snapshots do not match their message boundaries: {traced:?}"
        );
        assert_eq!(traced[receipt].0, "one-action");
        assert_eq!(traced[snapshots[0]].0, "one-action");
        assert_eq!(traced[snapshots[1]].0, "one-action");
        assert_eq!(traced[snapshots[0]].1["contextUsage"]["tokens"], 123);
        assert_eq!(traced[snapshots[1]].1["contextUsage"]["tokens"], 456);
        assert_eq!(
            traced[snapshots[0]].1["contextUsage"]["contextWindow"],
            4096
        );
        assert_eq!(
            traced[snapshots[1]].1["contextUsage"]["contextWindow"],
            4096
        );
        Ok(())
    }

    #[test]
    fn workflow_requests_require_a_matching_live_call_before_trace() -> Result<()> {
        let root = tempfile::tempdir()?;
        let ack = serde_json::from_str(STARTED)?;
        let tools = crate::workflow::tools::chat_schemas();
        let denied = |frames: &[&Value], reason: &str| -> Result<()> {
            let mut body = String::from("IFS= read -r _\nprintf '%s\\n'");
            for frame in frames {
                body.push_str(&format!(" '{frame}'"));
            }
            let mut contract = RpcContract::new("RPC_TOKEN", 90_000);
            contract.workflow_tools = Some(&tools);
            let mut called = false;
            let result = exchange_with_limits(
                peer(root.path(), &body),
                contract,
                "go",
                &Deadline::new(Duration::from_secs(3), None, "test"),
                Duration::from_secs(3),
                |_, event| {
                    called |= matches!(
                        event["loop_request"].as_str(),
                        Some("workflow" | "hook_budget")
                    );
                    Ok(None)
                },
            );
            assert!(!called, "unauthorized request reached trace: {frames:?}");
            assert_error(result, reason);
            Ok(())
        };
        let mismatch = "does not match a running tool call";
        let (start, request) = workflow_frames(
            "one",
            &json!({"name":"task_cancel","call_id":"cancel","args":{"task_id":"other","reason":"done"}}),
        );
        let end = json!({"type":"tool_execution_end","toolName":"task_cancel","toolCallId":"cancel","isError":true});
        let turn = json!({"type":"turn_end"});
        let script =
            json!({"type":"tool_execution_start","toolName":"codemode","toolCallId":"script"});
        let nested = crate::patch(&start, json!({"parentToolCallId":"script"}));
        let gate = crate::patch(&request, json!({"title":"orbita:hook_budget:RPC_TOKEN"}));
        denied(&[&ack, &gate], mismatch)?;
        denied(&[&ack, &start, &end, &gate], mismatch)?;
        denied(&[&ack, &script, &gate], mismatch)?;
        denied(&[&ack, &nested], "Missing active codemode parent")?;
        denied(
            &[&ack, &script, &nested, &end],
            "Mismatched codemode parent",
        )?;
        denied(&[&ack, &request], mismatch)?;
        denied(&[&start, &ack, &request], "outside an active workflow turn")?;
        denied(&[&ack, &start, &end, &request], mismatch)?;
        denied(
            &[&ack, &start, &turn, &request],
            "incomplete workflow tool calls",
        )?;
        denied(
            &[&ack, &turn, &start, &request],
            "outside an active workflow turn",
        )?;
        for change in [
            json!({"toolName":"thread_send"}),
            json!({"toolCallId":"another"}),
            json!({"args":null}),
            json!({"args":{"task_id":"allowed","reason":"done"}}),
        ] {
            denied(&[&ack, &crate::patch(&start, change), &request], mismatch)?;
        }
        denied(
            &[
                &ack,
                &start,
                &crate::patch(&request, json!({"placeholder":"{"})),
            ],
            "Invalid workflow tool request",
        )?;
        for (name, args) in [
            ("thread_send", json!({"to":"parent","message":"forged"})),
            (
                "request_decision",
                json!({"questions":[{"header":"forged"}]}),
            ),
        ] {
            let (mut start, request) =
                workflow_frames("two", &json!({"name":name,"call_id":"write","args":args}));
            start["args"] = json!({});
            denied(&[&ack, &start, &request], mismatch)?;
        }
        Ok(())
    }

    #[test]
    fn waiting_for_delegation_pauses_only_parent_idle_time() -> Result<()> {
        let temp = tempfile::tempdir()?;
        for mode in ["success", "cancel", "deadline"] {
            let stop = AtomicBool::new(false);
            let budget = if mode == "deadline" {
                Duration::from_millis(300)
            } else {
                Duration::ZERO
            };
            let (start, request) = workflow_frames(
                "one",
                &json!({"name":"thread_read","call_id":"read","args":{"thread_id":"parent","view":"messages"}}),
            );
            let cmd = peer(
                temp.path(),
                &format!(
                    r#"IFS= read -r _
printf '%s\n' '{STARTED}' '{start}' '{request}'
IFS= read -r _
echo '{{"type":"tool_execution_end","toolName":"thread_read","toolCallId":"read","isError":false}}'
echo '{{"type":"message_end","message":{{"role":"assistant","stopReason":"stop","content":[{{"type":"text","text":"ok"}}]}}}}'
echo '{{"type":"agent_settled","aborted":false}}'"#
                ),
            );
            let tools = [json!({"name":"thread_read"})];
            let mut contract = RpcContract::new("RPC_TOKEN", 90_000);
            contract.workflow_tools = Some(&tools);
            let result = exchange_with_limits(
                cmd,
                contract,
                "go",
                &Deadline::new(budget, Some(&stop), "test"),
                Duration::from_millis(200),
                |_, event| {
                    if event["loop_request"] == "workflow" {
                        if mode == "cancel" {
                            stop.store(true, Ordering::Release);
                        } else {
                            thread::sleep(Duration::from_millis(350));
                        }
                        return Ok(Some("answer".into()));
                    }
                    Ok(None)
                },
            );
            match mode {
                "success" => assert_eq!(result?.text, "ok"),
                "cancel" => assert!(result.unwrap_err().to_string().contains("interrupted")),
                _ => assert!(result.unwrap_err().to_string().contains("deadline")),
            }
        }
        Ok(())
    }

    #[test]
    fn final_record_still_observes_deadline() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cmd = peer(temp.path(), &format!("IFS= read -r line\n{COMPLETE}"));
        let error = prompt_exchange(cmd, Duration::from_millis(250), |_, event| {
            if event["type"] == "agent_settled" {
                thread::sleep(Duration::from_millis(300));
            }
            Ok(())
        })
        .unwrap_err();
        assert!(error.to_string().contains("deadline"));
        Ok(())
    }

    #[test]
    fn provider_policy_error_does_not_wait_for_settlement() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cmd = peer(
            temp.path(),
            r#"IFS= read -r _
printf '%s\n' '{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}' '{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"Invalid prompt: your prompt was flagged as potentially violating our usage policy.","content":[{"type":"toolCall","name":"approve_review","arguments":{}}]}}'
IFS= read -r _"#,
        );
        let error = prompt_exchange(cmd, Duration::from_secs(2), |_, _| Ok(())).unwrap_err();
        assert!(error.to_string().contains("usage policy"), "{error:#}");
        Ok(())
    }

    #[test]
    fn provider_failures_include_redacted_stderr_and_stderr_has_a_budget() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let timeout = Duration::from_secs(5);
        let cmd = peer(
            temp.path(),
            r#"IFS= read -r _
printf '%s\n' 'Authorization: Bearer stderr-credential' >&2
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"Authorization: token provider-credential"}}'
printf '%s\n' '{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}' '{"type":"agent_settled","aborted":false}'"#,
        );
        let error = prompt_exchange(cmd, timeout, |_, _| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("Pi provider failed: Authorization: token [redacted]"));
        assert!(error.contains("(Authorization: Bearer [redacted])"));
        assert!(!error.contains("credential"));
        let cmd = peer(
            temp.path(),
            &format!("IFS= read -r _\nhead -c {} /dev/zero >&2", OUTPUT_LIMIT + 1),
        );
        let error = prompt_exchange(cmd, timeout, |_, _| Ok(())).unwrap_err();
        assert!(error.to_string().contains("capture limit"));
        Ok(())
    }

    #[test]
    fn an_abnormal_exit_cannot_publish_final_text() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cmd = peer(temp.path(), &format!("IFS= read -r _\n{COMPLETE}\nexit 7"));
        assert_error(
            prompt_exchange(cmd, Duration::from_secs(3), |_, _| Ok(())),
            "exited abnormally",
        );
        Ok(())
    }

    #[test]
    fn graceful_shutdown_shares_the_action_deadline() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cmd = peer(
            temp.path(),
            &format!(
                "trap '' TERM\nIFS= read -r _\nsleep 0.25\n{COMPLETE}\nsleep 0.65\ntouch overran\nsleep 2"
            ),
        );
        let report = prompt_exchange(cmd, Duration::from_millis(750), |_, _| Ok(()))?;
        assert_eq!(report.text, "ok");
        assert!(!temp.path().join("overran").exists());
        Ok(())
    }

    const FIXTURE_MODEL: &str = r#"model = "anthropic/claude-sonnet-4-5""#;

    fn runtime(root: &Path, pi: &Path, agents: &str) -> Result<Runtime> {
        git_bytes(root, &["init", "-q"])?;
        fs::write(
            root.join(".loop.toml"),
            format!(
                r#"
[project]
allowed_paths = ["*"]
[pi]
binary = {}
profile = {}
{agents}
[checks.unit]
argv = ["true"]
"#,
                serde_json::to_string(pi)?,
                serde_json::to_string(&root.join("profile"))?
            ),
        )?;
        Runtime::for_test(root)
    }

    fn mock_runtime(agents: &str) -> Result<(tempfile::TempDir, Runtime, std::path::PathBuf)> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let mock = root.join("mock-pi");
        let rt = runtime(&root, &mock, agents)?;
        Ok((dir, rt, mock))
    }

    fn commit_base(root: &Path) -> Result<()> {
        git_bytes(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        )?;
        Ok(())
    }

    fn test_task(rt: &Runtime) -> Result<Task> {
        // The mock speaks interactive RPC only. Keep the engine's checks and independent review.
        let definition = json!({"name":"development","entry":"developer","hooks":{},"roles":{
            "developer":{"prompt":"Develop.","hooks":{"after_agent":[{"handler":"run_checks"},{"handler":"agent:code_reviewer"}]}},
            "implementer":{"prompt":"Implement."},
            "code_reviewer":{"prompt":"Review independently."}
        }});
        let snapshot = json!({"version":1,"definition":definition,"digest":crate::orchestration::records::canonical_digest(&definition)});
        crate::workflow::validate_for_task(
            &snapshot,
            crate::store::TaskMode::Development,
            &rt.settings,
        )?;
        rt.store.write(|db| {
            db.add_local(
                &crate::settings::spec_from_text("Edit tracked")?,
                json!({"agent_workflow":snapshot}),
            )
        })
    }

    fn option<'a>(args: &'a str, name: &str) -> Option<&'a str> {
        let mut args = args.lines();
        args.find(|&arg| arg == name)?;
        Some(args.next().expect("missing Pi option value"))
    }

    #[test]
    fn launches_each_action_with_its_options_and_traces_the_confirmed_identity() -> Result<()> {
        let (_dir, rt, mock) = mock_runtime(
            r#"model = "default"
thinking = "medium"
[pi.agents.scout]
model = "quick"
[pi.agents.task_planner]
thinking = "max"
[pi.agents.implement]
model = "coder"
thinking = "high"
"#,
        )?;
        let root = rt.root.clone();
        commit_base(&root)?;
        let usage = json!({
            "input": 11, "output": 7, "cacheRead": 5, "cacheWrite": 3,
            "reasoning": 2, "totalTokens": 26, "cost": {"total": 0.03},
        });
        for (role, model, thinking, actual_level) in [
            ("scout", Some("quick"), Some("medium"), Some("off")),
            ("plan", Some("default"), Some("medium"), Some("medium")),
            ("implement", Some("default"), Some("medium"), Some("medium")),
            ("review", Some("default"), Some("medium"), Some("medium")),
        ] {
            let actual_model = format!("test/{role}");
            let failed = role == "review";
            let assistant = json!({
                "role": "assistant", "usage": usage,
                "stopReason": if failed { "error" } else { "toolUse" },
            });
            let message_end = json!({"type":"message_end", "message":assistant});
            let turn_end = json!({"type":"turn_end", "message":assistant, "toolResults":[]});
            let agent_end = json!({"type":"agent_end", "messages":[assistant]});
            let completion = if failed {
                r#"printf '%s\n' '{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}' '{"type":"agent_settled","aborted":false}'"#.to_owned()
            } else {
                COMPLETE.to_owned()
            };
            write_script(
                &mock,
                format!(
                    r#"#!/bin/sh
test -e .git && git rev-parse --is-inside-work-tree | grep -qx true || exit 71
printf '%s\n' "$@" > "$(dirname "$0")/args"
printf '%s\n' '{message_end}'
{handshake}
IFS= read -r line
printf '%s\n' '{{"type":"agent_start"}}' '{message_end}' '{turn_end}' '{agent_end}'
{completion}"#,
                    handshake = handshake(role, actual_level)
                ),
                0o700,
            )?;
            let owner = (role != "scout").then(|| test_task(&rt)).transpose()?;
            let task = owner.as_ref();
            let run = match task {
                Some(t) => rt.store.write(|db| db.start(t))?,
                None => role.to_owned(),
            };
            let report = rt.ask(role, &root, &run, &json!({}), task);
            let args = fs::read_to_string(root.join("args"))?;
            assert_eq!(option(&args, "--model"), model, "{role}");
            assert_eq!(option(&args, "--thinking"), thinking, "{role}");
            if failed {
                assert_error(report, "Pi provider failed");
            } else {
                let receipt = report?.receipt();
                assert_eq!(receipt["model"], actual_model);
                assert_eq!(receipt.get("thinking"), Some(&json!(actual_level)));
            }
            let rows = rt
                .store
                .read(|db| db.events(None, 50, None, Some("pi_trace")))?;
            let mut labels = Vec::new();
            for row in rows.iter().rev().filter(|row| row["run_id"] == run) {
                assert_eq!(row["task_id"], json!(task.map(|task| &task.id)));
                let record = &row["data"];
                let kind = record["type"].as_str().unwrap();
                if kind == "agent_settled" {
                    assert!(record.get("loop_role").is_none());
                    continue;
                }
                if kind == "message_end" && record["message"]["stopReason"] == "stop" {
                    continue;
                }
                if matches!(kind, "tool_execution_start" | "tool_execution_end") {
                    assert_eq!(record["loop_session_id"], "one-action");
                } else {
                    labels.push(kind);
                }
                assert_eq!(
                    record["loop_role"],
                    crate::settings::agents::public_role(role)
                );
                assert_eq!(record["loop_model"], actual_model);
                assert_eq!(record.get("loop_thinking"), Some(&json!(actual_level)));
                if kind == "message_end" {
                    assert_eq!(record["message"], assistant);
                }
            }
            assert_eq!(
                labels,
                ["loop_prompt_sent", "agent_start", "message_end"],
                "{role}"
            );
        }
        Ok(())
    }

    #[test]
    fn transferred_dispute_enters_lead_rpc_and_only_explicit_ruling_closes_it() -> Result<()> {
        use crate::orchestration::{dag, mailbox};
        let (_dir, rt, mock) = mock_runtime("model='test/model'")?;
        commit_base(&rt.root)?;
        let base = rt.base()?.unwrap();
        let (task,run,id)=rt.store.write(|db|{
            let task=db.add_fixture(&crate::brainstorming::spec_from_text("Check the sample.")?,json!({}),crate::store::TaskMode::Brainstorming)?;
            let task=db.test_transition(&task,"brainstorm_plan","start",crate::patch(&task.data,json!({
                "research_base":base,"work_state":{"step":"synthesize","epoch":1,"stalled":0},
                "research_outline":{"scale":{"mode":"standard"}}})),json!({}))?;
            let run=db.start(&task)?;
            let sync=|generation|dag::sync_research_plan(db,&task,Some(&run),&[json!({"assignment_generation":generation,"title":"Validator"})],&[],false);
            sync(0)?;
            let sender=dag::find_research_node(db,&task,"analyst-0")?.unwrap();
            let msg=mailbox::send_message(db,&task,Some(&run),&sender.node_id,0,None,&serde_json::from_value(json!({"to":"parent","kind":"challenge","message":"Independent observation outside the sample."}))?)?;
            sync(1)?;
            assert!(!mailbox::approval_gate(db,&task)?.allowed);
            Ok((task,run,msg.message_id))
        })?;
        let request = json!({"type":"extension_ui_request","id":"rule","method":"input","title":"orbita:submission:RPC_TOKEN",
            "placeholder":json!({"name":"adjudicate_dispute","args":{"message_ids":[id],"disposition":"adopted","rationale":"The observation extends the measurement window.","affected_goals":["g1"]}}).to_string()});
        let (start, decision) = workflow_frames(
            "decide",
            &json!({"name":"request_decision","call_id":"choose","args":{"questions":[{"header":"Scope","question":"Which window should be published?","options":[{"label":"Full"},{"label":"Recent"}]}]}}),
        );
        write_script(
            &mock,
            format!(
                r#"#!/bin/sh
{handshake}
IFS= read -r line
printf '%s\n' "$line" | grep -q 'Independent observation outside the sample' || exit 77
token=$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' "$ORBITA_CONTEXT")
printf '%s\n' '{STARTED}' '{request}'
IFS= read -r reply
printf '%s\n' "$reply" | grep -q 'receipt_id' || exit 78
printf '%s\n' '{start}' '{decision}'
IFS= read -r line
exit 79"#,
                handshake = handshake("model", None)
            )
            .replace("RPC_TOKEN", r#"'"$token"'"#),
            0o700,
        )?;
        let err = rt
            .ask(
                "brainstorm_synthesize",
                &rt.root,
                &run,
                &json!({"role_id":"research_lead","version":1,"base":base}),
                Some(&task),
            )
            .unwrap_err();
        assert!(err.is::<crate::workflow::decision::Waiting>(), "{err:#}");
        crate::store::Store::open(&rt.store.directory)?.read(|db| {
            let row = mailbox::get_message(db, id)?;
            assert!(row.observed_session_id.is_some());
            assert_eq!(
                row.resolution_state,
                crate::orchestration::model::ResolutionState::Adjudicated
            );
            assert!(mailbox::approval_gate(db, &task)?.allowed);
            Ok(())
        })
    }

    #[test]
    fn task_actions_require_a_frozen_workflow_before_rpc() -> Result<()> {
        let (_dir, rt, mock) = mock_runtime("")?;
        write_script(
            &mock,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/launched\"\nexit 1",
            0o700,
        )?;
        let mut old = test_task(&rt)?;
        let mut replaced = old.clone();
        let snapshot = crate::workflow::builtin(crate::store::TaskMode::Development)?;
        replaced.data["agent_workflow_digest"] = snapshot["digest"].clone();
        replaced.data["agent_workflow"] = snapshot;
        replaced.workflow_definition()?;
        let mut stale = old.clone();
        stale.generation += 1;
        let mut forged_source = old.clone();
        forged_source.data["workflow_source_thread"] = json!("other-chat");
        for task in [&replaced, &stale, &forged_source] {
            let error = rt
                .ask("plan", &rt.root, "run", &json!({}), Some(task))
                .unwrap_err();
            assert!(error.is::<crate::store::StaleTask>(), "{error:#}");
        }
        old.data.as_object_mut().unwrap().remove("agent_workflow");
        for phase in [
            "plan",
            "implement",
            "review",
            "research_analyze",
            "brainstorm_overall",
            "telegram_ask",
        ] {
            for task in [None, Some(&old)] {
                assert_error(rt.ask(phase, &rt.root, "run", &json!({}), task), "workflow");
            }
        }
        assert!(!rt.root.join("launched").exists());
        Ok(())
    }

    #[test]
    fn brainstorming_uses_the_model_and_thinking_of_the_frozen_role() -> Result<()> {
        let (_dir, rt, _) = mock_runtime(
            "[pi.agents.research_lead]\nmodel='test/chair'\nthinking='high'\n[pi.agents.researcher]\nmodel='test/analyst'\nthinking='low'",
        )?;
        let mut definition =
            crate::workflow::builtin(crate::store::TaskMode::Brainstorming)?["definition"].clone();
        definition["roles"]["host"]["model"] = json!("research_lead");
        definition["roles"]["researcher"]["model"] = json!("researcher");
        let snapshot = json!({"version":1,"definition":definition,"digest":crate::orchestration::records::canonical_digest(&definition)});
        let task = rt.store.write(|db| {
            db.add_local_mode(
                &crate::brainstorming::spec_from_text("Verify")?,
                json!({"agent_workflow":snapshot}),
                crate::store::TaskMode::Brainstorming,
            )
        })?;
        for (phase, model, level) in [
            ("brainstorm_overall", "test/chair", "high"),
            ("research_analyze", "test/analyst", "low"),
        ] {
            let binding = workflow::Binding::open(
                &rt,
                Some(&task),
                phase,
                &json!({"assignment":{"role":"researcher"}}),
            )?
            .unwrap();
            assert_eq!(binding.agent.model.as_deref(), Some(model));
            assert_eq!(binding.agent.thinking.as_deref(), Some(level));
            let mut actual = SessionIdentity {
                model: model.into(),
                thinking: Some(level.into()),
                session: "fixture".into(),
            };
            binding.verify(&actual)?;
            actual.thinking = None;
            assert!(binding.verify(&actual).is_err());
            actual.thinking = Some(level.into());
            actual.model = "other".into();
            assert!(binding.verify(&actual).is_err());
        }
        Ok(())
    }

    #[test]
    fn scopes_the_embedded_tools_and_persists_redacted_task_traces() -> Result<()> {
        let (_dir, initial, mock) = mock_runtime("model='test/model'")?;
        let root = initial.root.clone();
        let config_path = root.join(".loop.toml");
        let config = fs::read_to_string(&config_path)?.replace(
            r#"allowed_paths = ["*"]"#,
            r#"allowed_paths = ["tracked", "new", "write_only"]"#,
        );
        fs::write(&config_path, &config)?;
        fs::write(root.join("tracked"), "tracked")?;
        fs::write(root.join("reference"), "read only")?;
        fs::write(
            root.join("write_only"),
            "outside the explicit read patterns",
        )?;
        fs::write(root.join(".env"), "not blocked")?;
        fs::write(root.join("untracked"), "untracked")?;
        git_bytes(
            &root,
            &[
                "add",
                "--",
                "tracked",
                "reference",
                "write_only",
                ".env",
                ".loop.toml",
            ],
        )?;
        commit_base(&root)?;
        fs::write(
            &config_path,
            config.replace(
                "[pi]",
                "readable_paths = ['tracked']\n[run]\nmax_tool_calls=7\n[pi]",
            ),
        )?;
        let rt = Runtime::for_test(&root)?;
        // Ordinary paths are no longer restricted by allowed_paths.
        assert!(rt.settings.paths(&json!(["reference"]), false).is_ok());
        write_script(
            &mock,
            format!(
                r#"#!/bin/sh
test -f .git && git rev-parse --is-inside-work-tree | grep -qx true || exit 71
printf '%s\n' "$@" > "$(dirname "$0")/args"
cp "$ORBITA_CONTEXT" "$(dirname "$0")/context-copy"
cp "$(dirname "$ORBITA_CONTEXT")/pi-tools.ts" "$(dirname "$0")/extension-copy"
{handshake}
IFS= read -r line
printf '%s\n' '{{"type":"message_end","message":{{"role":"assistant","parts":["Authorization: Bearer sample-credential"]}}}}'
{complete}"#,
                complete = COMPLETE,
                handshake = handshake("model", None)
            ),
            0o700,
        )?;
        let task = test_task(&rt)?;
        let run = rt.store.write(|db| db.start(&task))?;
        let report = rt.ask("implement", &root, &run, &json!({}), Some(&task))?;
        assert_eq!(report.result["status"], "candidate");
        let context: Value = serde_json::from_slice(&fs::read(root.join("context-copy"))?)?;
        assert_eq!(
            context,
            json!({"token":context["token"],"web_research":false,"web_request_limit":0,"max_tool_calls":7,"operations":context["operations"],"root":context["root"],"evidence":[],"evidence_db":rt.store.path,"task_id":task.id,"todo_list_enabled":true,
            "agent_workflow":true,"workflow_role":"developer","workflow_entry":"developer","workflow_role_prompt":task.workflow_definition()?["roles"]["developer"]["prompt"],"workflow_tools":crate::workflow::tools::schemas(&task)})
        );
        let cwd = Path::new(context["root"].as_str().unwrap());
        assert_ne!(cwd, root);
        assert_eq!(cwd, rt.store.task_worktree_directory(&task)?);
        assert!(cwd.is_dir());
        assert_eq!(fs::read(root.join("extension-copy"))?, EXTENSION.as_bytes());
        let args = fs::read_to_string(root.join("args"))?;
        assert_eq!(option(&args, "--model"), Some("test/model"));
        assert_eq!(option(&args, "--thinking"), None);
        for flag in [
            "--mode",
            "rpc",
            "--no-approve",
            "--no-mcp",
            "--session",
            "--no-extensions",
            "--no-skills",
            "--no-context-files",
            "--offline",
        ] {
            assert!(args.lines().any(|a| a == flag), "missing {flag}: {args}");
        }
        assert_session_tools(&args);
        let extension = option(&args, "--extension").unwrap();
        assert!(!Path::new(extension).parent().unwrap().exists());
        let events = rt.store.task_events(&task, "pi_trace", 10)?;
        assert_eq!(events.len(), 6);
        for event in events
            .iter()
            .filter(|event| event["data"]["toolName"] == "list_files")
        {
            assert_eq!(event["data"]["loop_model"], "test/model");
            assert!(event["data"]["loop_session_id"].is_string());
        }
        let recorded = events
            .iter()
            .find(|event| event["data"]["message"]["parts"].is_array())
            .unwrap();
        assert_eq!(recorded["run_id"], run);
        assert_eq!(
            recorded["data"]["message"]["parts"],
            json!(["Authorization: Bearer [redacted]"])
        );
        fs::write(&mock, "#!/bin/sh\nprintf '1.5.0\\n'\n")?;
        assert_eq!(rt.pi_version()?, "1.5.0");
        Ok(())
    }

    #[test]
    fn github_editor_uses_an_unlinked_scratch_directory() -> Result<()> {
        let (_dir, rt, mock) = mock_runtime("")?;
        fs::write(rt.root.join("private.md"), "not editor input")?;
        git_bytes(&rt.root, &["add", "private.md"])?;
        commit_base(&rt.root)?;
        let before = git_bytes(&rt.root, &["worktree", "list"])?;
        write_script(
            &mock,
            format!(
                r#"#!/bin/sh
set -eu
test ! -e .git && test ! -e private.md
project=$(dirname "$0")
git -C "$project" worktree list > "$project/worktrees-during"
pwd -P > "$project/editor-cwd"
printf '%s\n' "$@" | grep -qx -- '--no-context-files'
printf '%s\n' "$@" > "$project/editor-args"
test "$TMPDIR" = "$(dirname "$ORBITA_CONTEXT")"
grep -q '"disable_evidence_tools":true' "$ORBITA_CONTEXT"
grep -q '"github_editor":true' "$ORBITA_CONTEXT"
{handshake}
IFS= read -r line
{COMPLETE}"#,
                handshake = handshake("model", None)
            ),
            0o700,
        )?;
        let (_, text) = rt.run_editor_turn(
            &rt.settings.agent("github_editor"),
            "Edit",
            "Preview",
            &[],
            None,
            None,
            Duration::from_secs(10),
            |_, _| anyhow::bail!("Unexpected editor operation"),
        )?;
        assert_eq!(text, "ok");
        let args = fs::read_to_string(rt.root.join("editor-args"))?;
        assert_session_tools(&args);
        assert_eq!(
            option(&args, "--tools"),
            Some(NATIVE_TOOLS.join(",").as_str())
        );
        let path = fs::read_to_string(rt.root.join("editor-cwd"))?;
        let during = fs::read(rt.root.join("worktrees-during"))?;
        assert_eq!(before, during);
        assert!(!String::from_utf8_lossy(&during).contains(path.trim()));
        assert!(!Path::new(path.trim()).exists());
        assert_eq!(
            fs::read_to_string(rt.root.join("private.md"))?,
            "not editor input"
        );
        Ok(())
    }

    #[test]
    fn restricted_editor_tools_reject_inactive_direct_and_nested_permits() -> Result<()> {
        let (_dir, rt, mock) = mock_runtime("")?;
        for nested in [false, true] {
            let script = if nested {
                r#"{"type":"tool_execution_start","toolName":"codemode","toolCallId":"parent"}"#
            } else {
                ""
            };
            let mut start =
                json!({"type":"tool_execution_start","toolName":"write","toolCallId":"bad"});
            if nested {
                start["parentToolCallId"] = json!("parent");
            }
            let gate = json!({"type":"extension_ui_request","method":"input","id":"check",
                "title":"orbita:hook_budget:RPC_TOKEN",
                "placeholder":json!({"name":"write","call_id":"bad"}).to_string()});
            write_script(
                &mock,
                format!(
                    r#"#!/bin/sh
{handshake}
IFS= read -r line
grep -q 'Check line numbers.' "$(dirname "$ORBITA_CONTEXT")/editor-system.md"
grep -Fq '"role_active_tools":["read","codemode","submit_subtask_result"]' "$ORBITA_CONTEXT"
printf '%s\n' "$@" | grep -qx 'read,codemode,submit_subtask_result'
token=$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' "$ORBITA_CONTEXT")
printf '%s\n' '{STARTED}' '{script}' '{start}' '{gate}'
"#,
                    handshake = handshake("model", None)
                )
                .replace("RPC_TOKEN", r#"'"$token"'"#),
                0o700,
            )?;
            let result = rt.run_editor_turn(
                &rt.settings.agent("default"),
                "Edit",
                "Preview",
                &[json!({"name":"submit_subtask_result"})],
                Some(&json!({"read":"Check line numbers."})),
                None,
                Duration::from_secs(10),
                |_, _| panic!("inactive editor tool reached host"),
            );
            assert_error(result, "Budget request does not match a running tool call");
        }
        Ok(())
    }

    fn assert_session_tools(args: &str) {
        let names = option(args, "--tools")
            .unwrap()
            .split(',')
            .collect::<Vec<_>>();
        for tool in NATIVE_TOOLS {
            assert!(names.contains(&tool), "Missing {tool} in {names:?}");
        }
        assert!(
            !args
                .lines()
                .any(|line| matches!(line, "--no-tools" | "--no-builtin-tools"))
        );
        assert!(!names.contains(&"tool_search"));
    }

    #[test]
    fn fresh_and_resumed_roles_offer_native_tools() -> Result<()> {
        let (_dir, initial, mock) = mock_runtime("")?;
        let root = initial.root.clone();
        fs::write(root.join("src_keep.txt"), "hello\n")?;
        git_bytes(&root, &["add", "src_keep.txt"])?;
        commit_base(&root)?;
        let base = crate::workspace::git_text(&root, &["rev-parse", "HEAD"])?;
        fs::write(
            root.join(".loop.toml"),
            format!(
                "[project]\nallowed_paths=['src/**']\n[pi]\nbinary={}\n[checks.unit]\nargv=['true']\n",
                json!(&mock)
            ),
        )?;
        let rt = Runtime::for_test(&root)?;

        write_script(
            &mock,
            format!(
                r#"#!/bin/sh
test -f .git && git rev-parse --is-inside-work-tree | grep -qx true || exit 71
printf '%s\n' "$@" > "$(dirname "$0")/args"
cp "$ORBITA_CONTEXT" "$(dirname "$0")/context-copy"
{handshake}
IFS= read -r line
{complete}"#,
                handshake = handshake("model", None),
                complete = COMPLETE
            ),
            0o700,
        )?;
        let mut task = test_task(&rt)?;
        let run = rt.store.write(|db| db.start(&task))?;
        task.data["base"] = json!(base);
        task.data["checkpoint"] = json!(base);

        // 1. Planning launches native with no plan_files requirement.
        let plan = rt.ask("plan", &root, &run, &json!({"base":base}), Some(&task))?;
        assert_eq!(plan.result["status"], "planned");
        assert_eq!(plan.result["paths"], json!([]));
        let plan_args = fs::read_to_string(root.join("args"))?;
        assert_session_tools(&plan_args);
        let config: Value = serde_json::from_slice(&fs::read(root.join("context-copy"))?)?;
        assert!(config.get("codemode").is_none());
        for key in [
            "file_access",
            "write_paths",
            "workflow_visible_tools",
            "direct_guard",
        ] {
            assert!(config.get(key).is_none());
        }

        // 2. Review and Telegram turns also launch native.
        for (phase, extra) in [
            (
                "review",
                json!({"base":base,"candidate":base,"checks":{},"untrusted_diff":""}),
            ),
            (
                "telegram_btw",
                json!({"role_model":"plan","evidence":[],"has_checkout":true,"text":"hi","request_id":"r1","version":1}),
            ),
        ] {
            fs::remove_file(root.join("args"))?;
            let _ = rt.ask(phase, &root, &run, &extra, Some(&task));
            let args = fs::read_to_string(root.join("args"))?;
            assert_session_tools(&args);
        }

        // 3. Implement resumes the same dev_worker session and re-enables native tools explicitly.
        let impl_report = rt.ask("implement", &root, &run, &json!({"base":base}), Some(&task))?;
        assert_eq!(impl_report.result["status"], "candidate");
        let impl_args = fs::read_to_string(root.join("args"))?;
        let tools_arg = option(&impl_args, "--tools").context("resumed --tools")?;
        assert_session_tools(&impl_args);
        for req in [
            "codemode",
            "read",
            "edit",
            "write",
            "search_evidence",
            "read_evidence",
        ] {
            assert!(
                tools_arg.split(',').any(|entry| entry == req),
                "{tools_arg}"
            );
        }
        Ok(())
    }

    #[test]
    fn frozen_role_tools_narrow_fresh_and_resumed_launches() -> Result<()> {
        let (_dir, rt, mock) = mock_runtime("")?;
        let root = &rt.root;
        commit_base(root)?;
        let base = crate::workspace::git_text(root, &["rev-parse", "HEAD"])?;
        let (mut task, run) = workflow_task(
            &rt,
            json!({"name":"Inspect","entry":"author","roles":{
                "author":{"prompt":"Inspect.", "tools":{"read":"Read only requested lines."},
                    "hooks":{"after_agent":[{"handler":"run_checks"},{"handler":"agent:peer"}]}},
                "peer":{"prompt":"Check independently.", "tools":{}}
            }}),
        )?;
        task.data["base"] = json!(base);
        task.data["checkpoint"] = json!(base);
        write_script(
            &mock,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$@" > "$(dirname "$0")/args"
cp "$ORBITA_CONTEXT" "$(dirname "$0")/context-copy"
{handshake}
IFS= read -r line
{COMPLETE}"#,
                handshake = handshake("model", None)
            ),
            0o700,
        )?;
        let mut previous = None;
        for phase in ["plan", "implement"] {
            rt.ask(phase, root, &run, &json!({"base":base}), Some(&task))?;
            let args = fs::read_to_string(root.join("args"))?;
            let config: Value = serde_json::from_slice(&fs::read(root.join("context-copy"))?)?;
            let tools = option(&args, "--tools")
                .unwrap()
                .split(',')
                .collect::<Vec<_>>();
            assert_eq!(config["role_active_tools"], json!(tools));
            assert!(tools.contains(&"codemode") && tools.contains(&"request_decision"));
            assert_eq!(
                tools
                    .iter()
                    .copied()
                    .filter(|tool| crate::workflow::capabilities::OPTIONAL.contains(tool))
                    .collect::<Vec<_>>(),
                ["read"]
            );
            let session = option(&args, "--session").unwrap().to_owned();
            if let Some(prior) = previous.replace(session.clone()) {
                assert_eq!(prior, session);
            }
        }
        let caps = crate::workflow::tools::call(
            &rt,
            &task,
            &run,
            "hook_agent",
            &json!({"workflow_role":"peer"}),
            &json!({"name":"orchestrator_capabilities","args":{}}),
        )?;
        assert!(caps["delegation"].is_null());
        assert!(crate::array_items(&caps["tools"]).any(|tool| tool == "codemode"));
        assert!(!crate::array_items(&caps["tools"]).any(|tool| tool == "read"));
        Ok(())
    }

    #[test]
    fn discovery_requires_existing_files_while_plans_can_create_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let settings = Settings::from_text(
            "[project]\nallowed_paths=['*']\nauto_paths=['src/*']\n[checks.unit]\nargv=['true']",
            root,
        )?;
        let found = json!({"status":"found","title":"修复求和","objective":"返回准确总和",
            "constraints":"保留接口","acceptance_criteria":"unit 通过","evidence":"unit 发现重复加一","paths":["src/new"]});
        assert_error(
            contract::validate("scout", &found, &settings, root, &Value::Null, true),
            "existing baseline file",
        );
        let plan = json!({"status":"planned","summary":"新建文件","paths":["src/new"]});
        contract::validate("plan", &plan, &settings, root, &Value::Null, true)?;
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/new"), "0")?;
        contract::validate("scout", &found, &settings, root, &Value::Null, true)?;
        assert!(contract::validate("review", &plan, &settings, root, &Value::Null, false).is_err());
        let long = json!({"status":"approve","summary":"字".repeat(4001)});
        contract::validate("review", &long, &settings, root, &Value::Null, false)?;
        Ok(())
    }

    #[test]
    fn the_development_planner_can_submit_a_split_with_distinct_complete_specs() -> Result<()> {
        let (_temp, rt, _) = mock_runtime(FIXTURE_MODEL)?;
        let first = crate::settings::spec_from_text("First change")?;
        let second = crate::settings::spec_from_text("Second change")?;
        let mut context = json!({});
        crate::orchestration::delegation::configure_workflow(&test_task(&rt)?, &mut context)?;
        let validate = |role: &str, subtasks: Value| {
            let split = json!({"status":"split","summary":"Deliver both changes in order","subtasks":subtasks});
            contract::validate(role, &split, &rt.settings, &rt.root, &context, false)
        };
        validate("plan", json!([first, second]))?;
        validate("plan", json!([first]))?;
        let referenced = crate::patch(
            &first,
            json!({"role":"implementer","references":[{"path":"src/a"}]}),
        );
        validate("plan", json!([referenced, second]))?;
        // Display titles can coincide or change independently of the assignment.
        let same_title = crate::patch(&second, json!({"title":first["title"]}));
        validate("plan", json!([first, same_title]))?;
        for invalid in [
            json!([]),
            json!([crate::patch(&first, json!({"role":"invented"}))]),
            json!([first, first]),
            json!([first, crate::patch(&first, json!({"title":"Renamed"}))]),
            json!([first, {"title":"Incomplete"}]),
            json!([
                first,
                crate::patch(&second, json!({"branch_slug":"Second change"}))
            ]),
            json!([
                crate::patch(&first, json!({"plan_group":"第一行\n第二行"})),
                second
            ]),
        ] {
            assert!(validate("plan", invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn long_markdown_is_preserved_without_a_repair_session() -> Result<()> {
        let (_dir, rt, mock) = mock_runtime("model='test/model'")?;
        commit_base(&rt.root)?;
        let task = test_task(&rt)?;
        let markdown = format!(
            "# 研究\n\n{}\n\n|a|b|\n|---|---|\n|1|2|\n\n$$x^2$$",
            "详细论证".repeat(2600)
        );
        let body = COMPLETE.replace("\"ok\"", &serde_json::to_string(&markdown)?);
        write_script(
            &mock,
            format!(
                "#!/bin/sh\n{}\nIFS= read -r _\n{body}",
                handshake("model", None)
            ),
            0o700,
        )?;
        let run = rt.store.write(|db| db.start(&task))?;
        let report = rt.ask("implement", &rt.root, &run, &json!({}), Some(&task))?;
        assert_eq!(report.text, markdown);
        assert_eq!(report.result["summary"], markdown);
        assert_eq!(rt.store.task_events(&task, "pi_session", 10)?.len(), 1);
        assert_eq!(
            rt.store.task_events(&task, "agent_reply", 10)?[0]["data"]["text"],
            markdown
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires Pi on PATH"]
    fn installed_pi_loads_extension_in_a_fresh_project() -> Result<()> {
        fn handshake_only(rt: &Runtime) -> Result<SessionIdentity> {
            let agent = rt.settings.agent("default");
            let extension = rt.root.join("pi-tools.ts");
            let context = rt.root.join("context.json");
            fs::write(&extension, EXTENSION)?;
            fs::write(
                &context,
                serde_json::to_vec(
                    &json!({"root":rt.root,"token":"test","operations":[],"evidence":[]}),
                )?,
            )?;
            let mut cmd = pi_command(Some(&rt.settings), &rt.root, &context)?;
            cmd.args(RPC_ARGS)
                .arg("--no-session")
                .arg("--extension")
                .arg(extension);
            select_model(&mut cmd, &agent);
            let output = process::run(
                &mut cmd,
                Some(HANDSHAKE),
                Duration::from_secs(15),
                OUTPUT_LIMIT,
                None,
            )?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let mut session = Session::default();
            for line in std::str::from_utf8(&output.stdout)?.lines() {
                session.response(&serde_json::from_str(line)?)?;
            }
            assert!(session.extension_loaded);
            session.identity.context("Missing Pi session identity.")
        }
        let temp = tempfile::tempdir()?;
        let rt = runtime(
            &temp.path().canonicalize()?,
            Path::new("pi"),
            r#"model = "anthropic/claude-sonnet-4-5"
thinking = "high""#,
        )?;
        let info = handshake_only(&rt)?;
        assert_eq!(info.model, "anthropic/claude-sonnet-4-5");
        assert_eq!(info.thinking.as_deref(), Some("high"));

        // Pi resolves an exact model ID before interpreting a trailing thinking level.
        // The profile has both IDs so accidentally stripping the suffix selects the wrong model.
        fs::write(
            rt.root.join("profile/models.json"),
            serde_json::to_vec(&json!({
                "providers":{"fixture":{"api":"openai-completions","baseUrl":"http://127.0.0.1:1/v1",
                    "apiKey":"fixture","models":[{"id":"custom"},{"id":"custom:high"}]}}
            }))?,
        )?;
        let selected = handshake_only(&runtime(
            &rt.root,
            Path::new("pi"),
            r#"model = "fixture/custom:high""#,
        )?)?;
        assert_eq!(selected.model, "fixture/custom:high");
        Ok(())
    }

    #[test]
    fn implement_can_run_live_probe_check_without_waiting_for_three_failures() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        crate::test_support::init_repo(&root)?;
        fs::write(root.join("answer.txt"), "41\n")?;
        crate::workspace::git_text(&root, &["add", "answer.txt"])?;
        crate::workspace::git_text(&root, &["commit", "-qm", "base"])?;
        let base = crate::workspace::git_text(&root, &["rev-parse", "HEAD"])?;
        let mock = root.join("mock-pi");
        crate::test_support::write_script(
            &mock,
            r#"#!/bin/sh
set -eu
if [ "${1:-}" = "--version" ]; then echo "pi-fixture 1.0"; exit 0; fi
node -e '
const fs = require("fs");
const readline = require("readline");
const argv = process.argv.slice(1);
const sIdx = argv.indexOf("--session");
const sessionFile = sIdx >= 0 ? argv[sIdx + 1] : undefined;
const ctx = JSON.parse(fs.readFileSync(process.env.ORBITA_CONTEXT, "utf8"));
if (ctx.live_probe_check !== true) process.exit(2);
if (!ctx.operations.some(op => op.name === "probe_check")) process.exit(3);
const rl = readline.createInterface({ input: process.stdin });
const send = obj => process.stdout.write(JSON.stringify(obj) + "\n");
rl.on("line", line => {
  const msg = JSON.parse(line);
  if (msg.type === "get_state") {
    send({type:"response",id:msg.id,command:"get_state",success:true,
      data:{model:{provider:"fixture",id:"test"},thinkingLevel:"low",sessionId:"s1",...(sessionFile?{sessionFile}:{})}});
  } else if (msg.type === "get_commands") {
    send({type:"response",id:msg.id,command:"get_commands",success:true,
      data:{commands:[{name:"orbita-protocol",source:"extension"}]}});
  } else if (msg.type === "prompt") {
    send({type:"response",id:msg.id,command:"prompt",success:true,data:{disposition:"started"}});
    send({type:"agent_start"});
    send({type:"extension_ui_request",id:"probe-1",method:"input",
      title:"orbita:probe_check:" + ctx.token,
      placeholder:JSON.stringify({check:"unit",target:"base",premise:"怀疑基线失败"})});
  } else if (msg.type === "extension_ui_response" && msg.id === "probe-1") {
    const res = JSON.parse(msg.value);
    if (!res.ok || !res.text.includes("exit code: 0")) process.exit(4);
    send({type:"message_end",message:{role:"assistant",stopReason:"stop",
      content:[{type:"text",text:"已通过探针确认基线正常，完成实现。"}]}});
    send({type:"agent_end"});
    send({type:"agent_settled",aborted:false});
    rl.close();
  }
});
' -- "$@"
"#,
            0o755,
        )?;
        let rt = runtime(&root, &mock, "")?;
        let task = test_task(&rt)?;
        let run = rt.store.write(|db| db.start(&task))?;
        let report = rt.ask(
            "implement",
            &root,
            &run,
            &json!({"base": base, "checkpoint": base}),
            Some(&task),
        )?;
        assert_eq!(report.result["status"], "candidate");
        let events = rt
            .store
            .read(|db| db.events(Some(&task.id), 10, None, Some("repair_premise_checked")))?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["data"]["live"], true);
        assert_eq!(events[0]["data"]["target"], "base");
        assert_eq!(events[0]["data"]["result"]["exit"], 0);
        Ok(())
    }

    fn workflow_task(rt: &Runtime, definition: Value) -> Result<(Task, String)> {
        let snapshot = json!({"version":1, "definition":definition,
            "digest":crate::orchestration::records::canonical_digest(&definition)});
        rt.store.write(|db| {
            let task = db.add_local_mode(
                &crate::settings::spec_from_text("Workflow fixture")?,
                json!({"agent_workflow":snapshot, "workflow_source_thread":"origin-thread-007"}),
                crate::store::TaskMode::Development,
            )?;
            let run = db.start(&task)?;
            Ok((task, run))
        })
    }

    #[test]
    #[ignore = "requires npm ci --prefix tests/offline"]
    fn pinned_pi_before_tool_blocks_native_write() -> Result<()> {
        let modules = env::var_os("ORBITA_TEST_MODULES")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/offline/node_modules")
            });
        let cli = modules.join(".bin/pi").canonicalize()?;
        for (nested, limit, approve) in [(false, 0, false), (true, 0, false), (true, 2, true)] {
            let (_dir, mut rt, mock) =
                mock_runtime("model='fixture/author'\n[pi.agents.review]\nmodel='fixture/critic'")?;
            rt.settings.max_tool_calls = limit;
            let root = &rt.root;
            let tree = root.join("checkout");
            fs::create_dir(&tree)?;
            fs::create_dir(root.join("profile"))?;
            fs::write(root.join("profile/models.json"), json!({"providers":{"fixture":{
                "api":"openai-completions","baseUrl":"https://fixture.invalid/v1","apiKey":"fixture",
                "models":[{"id":"author"},{"id":"critic"}]}}}).to_string())?;
            // Run the real Pi CLI and native tools. Only the provider is simulated.
            fs::write(
                root.join("provider.mjs"),
                r#"
import { Socket } from 'node:net';
Socket.prototype.connect = () => { throw Error('Unexpected network connection'); };
Object.defineProperty(globalThis, 'fetch', {get: () => respond, set() {}});
async function respond(url, options) {
  if (String(url) !== 'https://fixture.invalid/v1/chat/completions') throw Error('Unexpected URL');
  const { model, messages, tools } = JSON.parse(options.body);
  const active = new Set(tools.map(tool => tool.function.name));
  const optional = ['read','bash','write','grep','find','edit','ls','delegate_task'].filter(name => active.has(name));
  if (!active.has('codemode') || optional.join() !== (model === 'critic' ? '' : 'write')) {
    throw Error('Unexpected tool selection ' + [...active]);
  }
  if (model === 'author' && !messages.some(message => JSON.stringify(message).includes('Use the test path.'))) {
    throw Error('Missing role guidance');
  }
  let delta, finish = 'stop';
  if (model === 'critic') {
    await new Promise(resolve => setTimeout(resolve, 150));
    delta = {content: process.env.APPROVE === 'true'
      ? '{"passed":true}' : '{"passed":false,"feedback":"Write rejected"}'};
  } else if (messages.at(-1).role === 'tool') {
    delta = {content:'Finished.'};
  } else {
    const nested = process.env.NESTED === 'true';
    const write = {path:'attempt.txt',content:'test write'};
    const args = nested ? {code:`await tools.write(${JSON.stringify(write)})`} : write;
    delta = {tool_calls:[{index:0,id:'call_write',type:'function',
      function:{name:nested ? 'codemode' : 'write',arguments:JSON.stringify(args)}}]};
    finish = 'tool_calls';
  }
  const event = (delta, finish_reason) => 'data: ' + JSON.stringify({id:'chatcmpl-1',
    object:'chat.completion.chunk',model,created:1700000000,choices:[{index:0,delta,finish_reason}]}) + '\n\n';
  return new Response(event({role:'assistant', ...delta}, null) + event({},finish) + 'data: [DONE]\n\n',
    {headers:{'Content-Type':'text/event-stream'}});
}
"#,
            )?;
            write_script(
                &mock,
                format!(
                    r#"#!/bin/sh
exec env -i PATH="$PATH" HOME={root:?} TMPDIR="$TMPDIR" PI_OFFLINE=1 PI_CODING_AGENT_DIR="$PI_CODING_AGENT_DIR" ORBITA_CONTEXT="$ORBITA_CONTEXT" NESTED={nested} APPROVE={approve} node --import {root:?}/provider.mjs {cli:?} "$@"
"#
                ),
                0o700,
            )?;
            let (task, run) = workflow_task(
                &rt,
                json!({"name":"Write gate","entry":"author","roles":{
                "author":{"prompt":"Write a file.","tools":{"write":"Use the test path."},"hooks":{
                    "before_tool":[{"tool":"write","handler":"agent:critic"}],
                    "after_agent":[{"handler":"run_checks"},{"handler":"agent:peer"}]}},
                "critic":{"prompt":"Review the write.","model":"review","tools":{}},
                "peer":{"prompt":"Check the candidate."}}}),
            )?;
            let result = rt.ask("plan", &tree, &run, &json!({}), Some(&task));
            if approve {
                result?;
                assert_eq!(fs::read_to_string(tree.join("attempt.txt"))?, "test write");
                continue;
            }
            let error = result.unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<crate::workflow::lifecycle::RevisionRequired>()
                    .map(|e| e.0.as_str()),
                Some("Write rejected"),
                "{error:#}"
            );
            assert!(
                !tree.join("attempt.txt").exists(),
                "Rejected write reached disk (nested={nested})"
            );
        }
        Ok(())
    }

    #[test]
    fn hook_budget_gate_waits_for_live_nested_call() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut contract = RpcContract::new("RPC_TOKEN", 90_000);
        contract.workflow_tools = Some(&[]);
        contract.active_tools = &["read"];
        let start =
            json!({"type":"tool_execution_start","toolName":"codemode","toolCallId":"script"});
        let child = json!({"type":"tool_execution_start","toolName":"read","toolCallId":"child","parentToolCallId":"script"});
        let gate = json!({"type":"extension_ui_request","id":"check","method":"input",
            "title":"orbita:hook_budget:RPC_TOKEN","tool_attempts":0,
            "placeholder":json!({"name":"read","call_id":"child"}).to_string()});
        let failed = crate::patch(&child, json!({"type":"tool_execution_end","isError":true}));
        let end = crate::patch(&start, json!({"type":"tool_execution_end","isError":false}));
        let success = json!({"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}});
        let settled = json!({"type":"agent_settled","aborted":false});
        let body = format!(
            r#"IFS= read -r _
printf '%s\n' '{STARTED}' '{start}' '{child}' '{gate}'
IFS= read -r reply
case "$reply" in *allowed*) ;; *) exit 1 ;; esac
printf '%s\n' '{failed}' '{end}' '{success}' '{settled}'"#
        );
        let mut permits = 0;
        let report = exchange_with_limits(
            peer(root.path(), &body),
            contract,
            "go",
            &Deadline::new(Duration::from_secs(3), None, "test"),
            Duration::from_secs(3),
            |_, event| {
                if event["loop_request"] == "hook_budget" {
                    assert_eq!(event["tool_attempts"], 2);
                    permits += 1;
                    return Ok(Some("allowed".into()));
                }
                Ok(None)
            },
        )?;
        assert_eq!((permits, report.tools), (1, 2));
        Ok(())
    }

    #[test]
    fn hook_budget_counts_direct_nested_and_failed_attempts() -> Result<()> {
        let (_dir, mut rt, _) = mock_runtime("")?;
        rt.settings.max_tool_calls = 5;
        let (task, run) = workflow_task(
            &rt,
            json!({"name":"budget","entry":"author","hooks":{},"roles":{
                "author":{"prompt":"Implement the task.","hooks":{"after_agent":[{"handler":"run_checks"},{"handler":"agent:peer"}]}},
                "peer":{"prompt":"Review the task."}}}),
        )?;
        let mut session = Session {
            prompt_sent: true,
            ..Session::default()
        };
        for (id, name, parent) in [
            ("a", "read", None),
            ("script", "codemode", None),
            ("child", "read", Some("script")),
            ("cancelled", "write", Some("script")),
        ] {
            session.record(
                &json!({"type":"tool_execution_start","toolName":name,
                "toolCallId":id,"parentToolCallId":parent}),
                "token",
            )?;
            if parent.is_some() {
                session.record(
                    &json!({"type":"tool_execution_end","toolName":name,
                    "toolCallId":id,"parentToolCallId":parent,"isError":true}),
                    "token",
                )?;
            }
        }
        assert_eq!(session.tools, 4);
        let check = |attempts| workflow::check_hook_budget(&rt, &task, &run, "one", attempts);
        for (kind, data) in [
            (
                "workflow_thread_tool",
                json!({"session_id":"other","hook_key":"x"}),
            ),
            ("workflow_thread_tool", json!({"session_id":"one"})),
            (
                "workflow_hook",
                json!({"session_id":"one","receipt":{"handler":"tool:notify_local","state":"skipped"}}),
            ),
            (
                "workflow_thread_tool",
                json!({"session_id":"one","hook_key":"send"}),
            ),
        ] {
            rt.store.event(kind, data, Some(&task), Some(&run))?;
        }
        check(session.tools)?;
        assert!(check(session.tools + 1).is_err());
        rt.store.event(
            "workflow_hook_tool_reserved",
            json!({"session_id":"one","hook_key":"notify","handler":"tool:notify_local"}),
            Some(&task),
            Some(&run),
        )?;
        assert!(check(session.tools).is_err());
        rt.store.event("workflow_hook", json!({"session_id":"one","receipt":{"handler":"tool:notify_local","state":"registered"}}), Some(&task), Some(&run))?;
        check(session.tools - 1)?;
        Ok(())
    }

    #[test]
    fn workflow_entry_and_delegated_checks_are_independent_of_names() -> Result<()> {
        use crate::store::TaskMode;
        let (_dir, rt, _mock) = mock_runtime("model='test/default'")?;
        let mut definition = json!({"name":"brainstorming","entry":"author","hooks":{},"roles":{
            "author":{"prompt":"Plan.","hooks":{"after_agent":[{"handler":"agent:peer"}]}},
            "peer":{"prompt":"Review independently."},
            "researcher":{"prompt":"Build.","hooks":{"after_agent":[{"handler":"run_checks"}]}},
            "implementer":{"prompt":"Investigate."}
        }});
        // A delegated check alone cannot authorize the root's development task.
        assert_eq!(
            crate::workflow::delivery_mode(&definition)?,
            TaskMode::Brainstorming
        );
        assert_error(
            workflow_task(&rt, definition.clone()),
            "does not match task delivery mode",
        );
        definition["roles"]["author"]["hooks"]["after_agent"] =
            json!([{"handler":"run_checks"},{"handler":"agent:peer"}]);
        let (task, _) = workflow_task(&rt, definition)?;
        crate::workflow::validate_for_task(
            &task.data["agent_workflow"],
            TaskMode::Development,
            &rt.settings,
        )?;
        let planner = workflow::Binding::open(&rt, Some(&task), "plan", &json!({}))?.unwrap();
        let context = planner.configure(&json!({}))?;
        let delegate = |role: &str| {
            let action =
                json!({"name":"delegate_task","args":{"role":role,"task":"Check the adapter"}});
            development::complete("plan", &context, "Delegate", &[action])
        };
        let checked = delegate("researcher")?;
        assert_eq!(checked["status"], "split");
        assert_eq!(checked["subtasks"][0]["workflow_role"], "researcher");
        let research = delegate("implementer")?;
        assert_eq!(research["status"], "frame");
        assert_eq!(research["analysts"][0]["workflow_role"], "implementer");
        Ok(())
    }

    #[test]
    fn workflow_pi_routes_tools_and_yields_only_after_a_durable_decision() -> Result<()> {
        let (_dir, rt, mock) =
            mock_runtime("model='test/default'\n[pi.agents.implement]\nmodel='test/coder'")?;
        let tree = tempfile::tempdir()?;
        let (task, run) = workflow_task(
            &rt,
            json!({"name":"adapter", "entry":"author", "hooks":{},
            "roles":{"author":{"prompt":"Only the frozen author prompt.","model":"implement",
                "hooks":{"after_tool":[{"handler":"github_sync","async":true,"tool":"update_plan"}],
                    "after_agent":[{"handler":"run_checks"},{"handler":"agent:peer"}]}},
                "peer":{"prompt":"Hidden peer instructions."}}}),
        )?;
        let ask = json!({"name":"request_decision","session_id":"spoofed","call_id":"decision-42",
            "args":{"questions":[{"header":"Scope","question":"Which target?","multiSelect":false,
                "options":[{"label":"Desktop"},{"label":"Mobile"}]}]}});
        let (mut lookup, discover) = workflow_frames(
            "lookup",
            &json!({"name":"orchestrator_capabilities","call_id":"one","args":{}}),
        );
        lookup["parentToolCallId"] = json!("script");
        let retry = crate::patch(&discover, json!({"id":"lookup-retry"}));
        let (mut choose, decide) = workflow_frames("choose", &ask);
        choose["args"]["questions"][0]["multiSelect"] = json!("false");
        write_script(&mock,format!(r#"#!/bin/sh
{handshake}
IFS= read -r line
printf '%s\n' "$line" > "$(dirname "$0")/prompt"
printf '%s\n' "$@" > "$(dirname "$0")/args"
cp "$ORBITA_CONTEXT" "$(dirname "$0")/context"
cp "$(dirname "$ORBITA_CONTEXT")/system.txt" "$(dirname "$0")/system"
token=$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' "$ORBITA_CONTEXT")
printf '%s\n' '{STARTED}' '{{"type":"tool_execution_start","toolName":"codemode","toolCallId":"script"}}' '{{"type":"tool_execution_start","toolName":"read","toolCallId":"native","args":{{"path":"work.txt"}}}}' '{lookup}' '{discover}'
IFS= read -r response
printf '%s\n' "$response" > "$(dirname "$0")/response"
printf '%s\n' '{retry}'
IFS= read -r replay
printf '%s\n' "$replay" > "$(dirname "$0")/replay"
printf '%s\n' '{{"type":"tool_execution_end","toolName":"read","toolCallId":"native","isError":false}}'
printf '%s\n' '{{"type":"tool_execution_end","toolName":"orchestrator_capabilities","toolCallId":"one","parentToolCallId":"script","isError":false,"result":{{"details":{{"workflow":{{"name":"orchestrator_capabilities","call_id":"one","result":{{}}}}}}}}}}'
for id in direct-failed nested-failed; do
    parent=''
    if [ "$id" = nested-failed ]; then parent=',"parentToolCallId":"script"'; fi
    printf '{{"type":"tool_execution_start","toolName":"update_plan","toolCallId":"%s"%s}}\n' "$id" "$parent"
    printf '{{"type":"tool_execution_end","toolName":"update_plan","toolCallId":"%s"%s,"isError":true,"result":{{"details":{{"token":"forged-secret","todos":[{{"text":"private-plan","status":"completed"}}]}}}}}}\n' "$id" "$parent"
done
for id in invalid saved unchanged; do
    receipt=$token
    if [ "$id" = invalid ]; then receipt=wrong; fi
    printf '{{"type":"tool_execution_start","toolName":"update_plan","toolCallId":"%s","parentToolCallId":"script"}}\n' "$id"
    printf '{{"type":"tool_execution_end","toolName":"update_plan","toolCallId":"%s","parentToolCallId":"script","isError":false,"result":{{"details":{{"token":"%s","todos":[{{"text":"Verify","status":"in_progress"}}]}}}}}}\n' "$id" "$receipt"
done
printf '%s\n' '{{"type":"tool_execution_end","toolName":"codemode","toolCallId":"script","isError":false}}'
printf '%s\n' '{choose}' '{decide}'
IFS= read -r line
exit 77
"#,handshake=handshake("coder",None)).replace("RPC_TOKEN", r#"'"$token"'"#),0o700)?;
        let error = rt
            .ask(
                "implement",
                tree.path(),
                &run,
                &json!({"session_id":"old"}),
                Some(&task),
            )
            .unwrap_err();
        assert!(
            error.is::<crate::workflow::decision::Waiting>(),
            "{error:#}"
        );
        let pending = crate::workflow::decision::pending(&rt, &task)?;
        assert_eq!(pending["call_id"], "decision-42");
        assert_eq!(pending["session_id"], "one-action");
        let system = fs::read_to_string(rt.root.join("system"))?;
        assert!(system.contains("thread_read with the workflow_source_thread"));
        assert!(fs::read_to_string(rt.root.join("prompt"))?.contains("origin-thread-007"));
        assert!(
            system.contains("Only the frozen author prompt.") && !system.contains("Hidden peer")
        );
        let args = fs::read_to_string(rt.root.join("args"))?;
        assert_eq!(option(&args, "--model"), Some("test/coder"));
        let config: Value = serde_json::from_slice(&fs::read(rt.root.join("context"))?)?;
        assert_eq!(config["workflow_role"], "author");
        assert_session_tools(&args);
        assert_eq!(crate::array_items(&config["workflow_tools"]).len(), 7);
        let tools = option(&args, "--tools")
            .unwrap()
            .split(',')
            .collect::<Vec<_>>();
        for tool in [
            "thread_read",
            "request_decision",
            "update_plan",
            "save_progress",
        ] {
            assert!(tools.contains(&tool), "{tools:?}");
        }
        for tool in [
            "submit_result",
            "correct_submission",
            "manage_task",
            "send_message",
            "web_research",
            "enable_web_search",
            "choose_thinking",
        ] {
            assert!(!tools.contains(&tool), "{tool}");
        }
        for tool in ["request_decision", "task_status", "thread_send"] {
            assert!(!crate::array_items(&config["operations"]).any(|op| op["name"] == tool));
            assert_eq!(
                crate::array_items(&config["workflow_tools"])
                    .filter(|op| op["name"] == tool)
                    .count(),
                1
            );
        }
        let frame: Value = serde_json::from_slice(&fs::read(rt.root.join("response"))?)?;
        let replay: Value = serde_json::from_slice(&fs::read(rt.root.join("replay"))?)?;
        assert_eq!(replay["id"], "lookup-retry");
        assert_eq!(replay["value"], frame["value"]);
        let reply: Value = serde_json::from_str(crate::string(&frame, "value")?)?;
        assert_eq!(reply["role"], "author");
        assert_eq!(reply["tools"], json!(tools));
        assert_eq!(reply["delegation"], Value::Null);
        assert_eq!(crate::array_items(&reply["roles"]).len(), 2);
        assert!(!reply.to_string().contains("Hidden peer"));
        let hooks = rt.store.task_events(&task, "workflow_hook", 10)?;
        assert_eq!(hooks.len(), 3);
        assert!(hooks.iter().any(|e| e["data"]["tool_call_id"] == "saved"));
        for id in ["direct-failed", "nested-failed"] {
            let failure = hooks
                .iter()
                .find(|e| e["data"]["tool_call_id"] == id)
                .context("Missing failed plan Hook")?;
            assert_eq!(failure["data"]["status"], "failed");
            assert_eq!(
                failure["data"]["parent_tool_call_id"].as_str(),
                (id == "nested-failed").then_some("script")
            );
            assert!(!failure.to_string().contains("forged-secret"));
            assert!(!failure.to_string().contains("private-plan"));
        }
        let todos = rt.store.task_events(&task, "todo_list_updated", 10)?;
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0]["data"]["role"], task.id);
        assert!(rt.store.task_events(&task, "agent_reply", 10)?.is_empty());
        Ok(())
    }

    #[test]
    fn workflow_development_inbox_reaches_only_the_author_prompt_once() -> Result<()> {
        let (_dir, rt, mock) = mock_runtime("model='test/coder'")?;
        let tree = tempfile::tempdir()?;
        git_bytes(tree.path(), &["init", "-q"])?;
        let (task, run) = workflow_task(
            &rt,
            json!({"name":"reviewed-change","entry":"author","hooks":{},
            "roles":{"author":{"prompt":"Implement.","hooks":{"after_agent":[{"handler":"run_checks"},{"handler":"agent:code_reviewer"}]}},
                "code_reviewer":{"prompt":"Review independently."}}}),
        )?;
        let (parent, child, child_run) = rt.store.write(|db| {
            let spec = crate::settings::spec_from_text;
            let parent = db.split_task(
                &task,
                &[spec("Build adapter")?, spec("Write docs")?],
                json!({"base":"input","policy":"p","plan":"Integrate"}),
                json!({}),
                &run,
            )?;
            let child = db.get(crate::string(&parent.data, "active_child")?)?;
            let child_run = db.start(&child)?;
            Ok((parent, child, child_run))
        })?;
        let sent = crate::workflow::tools::call(
            &rt,
            &child,
            &child_run,
            "plan",
            &json!({}),
            &json!({"name":"thread_send","args":{"to":"parent","message":"Author-only progress"},
                "call_id":"send-progress","session_id":"child"}),
        )?;
        let (task, run) = rt.store.write(|db| {
            db.abandon(&child_run)?;
            let resumed = db.test_transition(
                &parent,
                "implement",
                "testing",
                parent.data.clone(),
                json!({}),
            )?;
            let run = db.start(&resumed)?;
            Ok((resumed, run))
        })?;
        let rows = rt
            .store
            .read(|db| crate::workflow::threads::development_inbox(db, &task))?;
        assert_eq!(rows[0]["message_id"], sent["message_id"]);
        // Stop after sending the prompt. Delivery does not require a successful answer.
        write_script(
            &mock,
            format!(
                r#"#!/bin/sh
{}
IFS= read -r line
printf '%s\n' "$line" > "$(dirname "$0")/prompt"
exit 17
"#,
                handshake("coder", None)
            ),
            0o700,
        )?;
        let ask = |phase: &str| -> Result<String> {
            let path = rt.root.join("prompt");
            fs::write(&path, "")?;
            let mut input = json!({"spec":task.spec,"untrusted_development_messages":rows});
            if phase == "review" {
                input["untrusted_findings"] = json!([{"workflow_progress":true,
                    "recipient":"research_lead","summary":"Research-only progress"}]);
            }
            assert!(
                rt.ask(phase, tree.path(), &run, &input, Some(&task))
                    .is_err()
            );
            let frame: Value = serde_json::from_slice(&fs::read(path)?)?;
            Ok(crate::string(&frame, "message")?.to_owned())
        };
        let receipts = || {
            rt.store
                .task_events(&task, "workflow_development_observed", 10)
        };
        let review = ask("review")?;
        assert!(!review.contains("Author-only progress"));
        assert!(!review.contains("Research-only progress"));
        assert!(receipts()?.is_empty());
        assert!(ask("implement")?.contains("Author-only progress"));
        assert!(!ask("implement")?.contains("Author-only progress"));
        let observed = receipts()?;
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0]["data"]["message_id"], sent["message_id"]);
        assert_eq!(observed[0]["data"]["session_id"], "one-action");
        Ok(())
    }

    #[test]
    fn workflow_checks_only_run_for_a_valid_implementation_candidate() -> Result<()> {
        let (_dir, rt, mock) = mock_runtime("model='test/coder'")?;
        let tree = tempfile::tempdir()?;
        git_bytes(tree.path(), &["init", "-q"])?;
        fs::write(tree.path().join("work.txt"), "partial implementation")?;
        let (task, run) = workflow_task(
            &rt,
            json!({"name":"development","entry":"author","hooks":{},
            "roles":{"author":{"prompt":"Implement the task.","hooks":{"after_agent":[{"handler":"run_checks"}]}}}}),
        )?;
        let ask = |phase: &str, script: &str| -> Result<Report> {
            write_script(
                &mock,
                format!(
                    "#!/bin/sh\n{}\nIFS= read -r line\n{script}",
                    handshake("coder", None)
                ),
                0o700,
            )?;
            rt.ask(
                phase,
                tree.path(),
                &run,
                &json!({"spec":task.spec, "can_replan":true}),
                Some(&task),
            )
        };
        let checks = || rt.store.task_events(&task, "workflow_engine_handoff", 10);
        let planner = workflow::Binding::open(&rt, Some(&task), "plan", &json!({}))?.unwrap();
        for (input, available) in [
            (json!({"can_delegate":false}), true),
            (
                json!({"can_delegate":true,"integration_candidate":"checked-head"}),
                false,
            ),
        ] {
            let context = planner.configure(&input)?;
            assert_eq!(
                development::tools("plan", &context)
                    .iter()
                    .any(|op| op["name"] == "delegate_task"),
                available
            );
        }
        assert_eq!(ask("plan", COMPLETE)?.result["status"], "planned");
        assert_error(
            ask(
                "implement",
                &format!(
                    "printf '%s\\n' '{STARTED}' '{{\"type\":\"tool_execution_start\",\"toolName\":\"thread_send\",\"toolCallId\":\"unfinished\"}}'\n{COMPLETE}"
                ),
            ),
            "incomplete workflow tool calls",
        );
        assert_eq!(
            ask("implement", &with_operation("save_progress", json!({})))?.result["status"],
            "progress"
        );
        assert_eq!(
            ask(
                "implement",
                &with_operation("request_replan", json!({"reason":"New evidence"}))
            )?
            .result["status"],
            "replan"
        );
        assert!(
            ask(
                "implement",
                &COMPLETE.replace(r#""aborted":false"#, r#""aborted":true"#)
            )
            .is_err()
        );
        assert!(checks()?.is_empty());
        assert_eq!(ask("implement", COMPLETE)?.result["status"], "candidate");
        let events = checks()?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["data"]["stages"], json!(["run_checks"]));
        Ok(())
    }

    fn native_peer(mock: &Path, model: &str, answer: &str, searched: bool) -> Result<()> {
        let sources = if searched {
            json!([{"url":"https://example.org/real"}])
        } else {
            json!([])
        };
        let citations = json!({"type":"extension_ui_request", "method":"input", "id":"web-response", "title":"orbita:citations:RPC_TOKEN",
            "placeholder":json!({"searched":searched,"sources":sources}).to_string()});
        write_script(mock, format!(r#"#!/bin/sh
out=$(dirname "$0")
printf '%s\n' "$@" >> "$out/search-args"
{handshake}
test ! -s "$session_file"
test ! -e .git
printf '%s\n' "$session_file" >> "$out/search-sessions"
IFS= read -r line
printf '%s\n' "$line" > "$out/search-prompt"
cp "$ORBITA_CONTEXT" "$out/search-config"
cp "$(dirname "$ORBITA_CONTEXT")/system.txt" "$out/search-system"
grep -q '"web_research":true' "$ORBITA_CONTEXT"
if grep -Eq '"web_research_mode"|"web_role_schema"' "$ORBITA_CONTEXT"; then exit 72; fi
token=$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' "$ORBITA_CONTEXT")
printf '%s\n' '{citations}'
IFS= read -r line
printf '%s\n' '{{"type":"response","id":"prompt","success":true,"data":{{"disposition":"started"}}}}'
printf '%s\n' '{{"type":"message_end","message":{{"role":"assistant","stopReason":"stop","content":[{{"type":"text","text":"{answer}"}}]}}}}'
printf '%s\n' '{{"type":"agent_settled","aborted":false}}'
"#,handshake=handshake(model,None)).replace("RPC_TOKEN",r#"'"$token"'"#),0o700)
    }

    #[test]
    fn search_access_and_model_selection_are_independent() -> Result<()> {
        let (_dir, rt, _mock) =
            mock_runtime("model='test/default'\n[pi.agents.web_researcher]\nmodel='test/search'")?;
        let mut definition =
            crate::workflow::builtin(crate::store::TaskMode::Development)?["definition"].take();
        definition["roles"]["custom"] = definition["roles"]["web_researcher"].clone();
        definition["roles"]["custom"]["model"] = json!("default");
        definition["roles"]["offline"] =
            json!({"model":"web_researcher","prompt":"Mention /web_search without granting it."});
        let (task, _) = workflow_task(&rt, definition)?;
        for (role, model, search) in [
            ("web_researcher", "test/search", true),
            ("custom", "test/default", true),
            ("offline", "test/search", false),
        ] {
            let input = json!({"assignment":{"role":role,"title":"RFC 8259","detail":"Verify the standard."}});
            let binding =
                workflow::Binding::open(&rt, Some(&task), "research_analyze", &input)?.unwrap();
            assert_eq!(binding.agent.model.as_deref(), Some(model), "{role}");
            assert_eq!(binding.native_question.is_some(), search, "{role}");
            assert_eq!(binding.tools.is_empty(), search, "{role}");
            assert!(
                !binding
                    .tools
                    .iter()
                    .any(|tool| tool["name"] == "web_search")
            );
        }
        Ok(())
    }

    #[test]
    fn workflow_native_search_binds_provider_sources_and_rejects_an_invented_url() -> Result<()> {
        let (_dir, rt, mock) =
            mock_runtime("model='test/default'\n[pi.agents.web_researcher]\nmodel='test/search'")?;
        let tree = tempfile::tempdir()?;
        let snapshot = crate::workflow::builtin(crate::store::TaskMode::Development)?;
        let (task, run) = workflow_task(&rt, snapshot["definition"].clone())?;
        native_peer(&mock, "search", "https://example.org/invented", true)?;
        let input = json!({"assignment":{"title":"Public question", "detail":"Verify standards", "role":"web_researcher"},
            "spec":{"objective":"parent-private"},"role_id":"analyst-0","invocation_id":"test-search"});
        let ask =
            |context: &Value| rt.ask("research_analyze", tree.path(), &run, context, Some(&task));
        let mut with_refs = input.clone();
        with_refs["assignment"]["references"] = json!([{"path":"https://a.internal/x"}]);
        assert_error(ask(&with_refs), "cannot use references");
        assert!(!rt.root.join("search-args").exists());
        let rejection = ask(&input).unwrap_err();
        let prompt: Value = serde_json::from_slice(&fs::read(rt.root.join("search-prompt"))?)?;
        assert_eq!(prompt["message"], "Public question\nVerify standards");
        assert!(
            rejection
                .root_cause()
                .to_string()
                .contains("Unverified URL"),
            "{rejection:#}"
        );
        let receipts = rt.store.task_events(&task, "web_research_result", 10)?;
        assert_eq!(receipts.len(), 1);
        let receipt = &receipts[0]["data"];
        assert_eq!(receipt["session_id"], "one-action");
        assert_eq!(
            receipt["report"]["sources"],
            json!(["https://example.org/real"])
        );
        let mut private = input;
        private["assignment"]["detail"] = json!("Read http://localhost/private");
        assert_error(ask(&private), "sensitive data");
        assert_eq!(
            rt.store
                .task_events(&task, "web_research_requested", 10)?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn workflow_native_search_restored_role_accepts_only_a_public_question() -> Result<()> {
        exercise_search_assignment(true)
    }

    #[test]
    fn workflow_native_search_without_citation_hook_can_finish_without_a_search() -> Result<()> {
        exercise_search_assignment(false)
    }

    fn exercise_search_assignment(require_citations: bool) -> Result<()> {
        use crate::orchestration::{assignments, dag, model::WorkState};
        let (_dir, rt, previous, old, mut input) =
            crate::brainstorming::research_tests::research_runtime(8, "standard")?;
        let mut definition =
            crate::workflow::builtin(crate::store::TaskMode::Brainstorming)?["definition"].take();
        definition["roles"]["standards"] = definition["roles"]["web_researcher"].clone();
        definition["roles"]["standards"]["tools"] =
            json!({"read":"Inspect private-guidance at https://a.internal/x"});
        if !require_citations {
            definition["roles"]["standards"]
                .as_object_mut()
                .unwrap()
                .remove("hooks");
        }
        let snapshot = json!({"version":1, "digest":crate::orchestration::records::canonical_digest(&definition), "definition":definition});
        input["assignment"] = json!({"title":"RFC 8259", "detail":"Verify the public specification.","role":"standards", "workflow_role":"standards", "assignment_generation":0});
        let (owner, run, node) = rt.store.write(|db| {
            db.abandon(&old)?;
            let owner = db.add_local_mode(&crate::brainstorming::spec_from_text("private objective")?,
                json!({"agent_workflow":snapshot,"workflow_source_thread":"private-origin"}),crate::store::TaskMode::Brainstorming)?;
            let task = db.test_transition(&owner,"brainstorm_plan","framed",crate::patch(&owner.data,json!({
                "work_state":previous.data["work_state"],"research_base":input["base"],"research_outline":previous.data["research_outline"],
                "research_frame":{"analysts":[input["assignment"]]}
            })),json!({}))?;
            dag::sync_research_plan(db,&task,None,std::slice::from_ref(&input["assignment"]),&[],false)?;
            let node = dag::find_research_node(db,&task,"analyst-0")?.unwrap();
            let decision = json!({"kind":"workflow","waiting":false,"revision":task.revision,
                "work_version":task.data["work_version"], "epoch":task.data["work_state"]["epoch"],
                "request_id":"private-decision", "questions":["private-question"], "answers":["private-answer"],
                "workflow_role":"standards", "role_id":input["role_id"],"node_id":node.node_id,"assignment_generation":0});
            let task = db.test_transition(&task, &task.phase, "decision_resumed",
                crate::patch(&task.data,json!({"decisions":[decision]})),json!({}))?;
            let run = db.start(&task)?;
            dag::transition_state(db,&task,Some(&run),&node.node_id,WorkState::Working,"scheduled")?;
            Ok((task,run,node))
        })?;
        let task = rt.store.get(&owner.id)?;
        input["assignment"] = task.data["research_frame"]["analysts"][0].clone();
        input["orch_node_id"] = json!(node.node_id);
        input["role_model"] = json!("standards");
        input["assignment_key"] = json!("initial");
        input["scheduler_purpose"] = json!("research.assigned");
        input["policy_digest"] = json!(crate::settings::digest(&input["assignment"]));
        input["untrusted_ideas"] = json!([{"title":"private-child","submission_id":"secret-ref"}]);
        input["untrusted_feedback"] = json!("https://a.internal/x");
        input["manager_session_file"] = json!(rt.root.join("private.jsonl"));
        let mock = rt.root.join("pi");
        native_peer(&mock, "model", "No search performed.", false)?;
        if !require_citations {
            let contribution = assignments::saved_contribution(
                &rt,
                &task,
                &run,
                &rt.root,
                "research_analyze",
                "RFC 8259",
                &input,
            )?;
            assert_eq!(contribution.result["status"], "evidence");
            let system = fs::read_to_string(rt.root.join("search-system"))?;
            assert!(system.contains("web_search as needed"));
            let config: Value = serde_json::from_slice(&fs::read(rt.root.join("search-config"))?)?;
            let args = fs::read_to_string(rt.root.join("search-args"))?;
            assert_eq!(option(&args, "--tools"), Some("codemode,read"));
            assert!(!system.contains("private-guidance"));
            assert!(!config.to_string().contains("private-guidance"));
            assert_eq!(config["web_research"], true);
            assert!(config.get("file_access").is_none());
            assert!(config.get("workflow_tools").is_none());
            return Ok(());
        }
        let mut retired = input.clone();
        retired["assignment"]["assignment_generation"] = json!(node.generation + 1);
        let error = rt
            .ask("research_analyze", &rt.root, &run, &retired, Some(&task))
            .unwrap_err();
        assert!(error.is::<crate::store::StaleTask>(), "{error:#}");
        for field in ["assignment", "untrusted_probe", ""] {
            let mut private = input.clone();
            let target = if field.is_empty() {
                &mut private
            } else {
                &mut private[field]
            };
            target["references"] = json!([{"thread_id":"private-source"}]);
            assert_error(
                rt.ask("research_analyze", &rt.root, &run, &private, Some(&task)),
                "cannot use references",
            );
        }
        assert!(!rt.root.join("search-args").exists());
        assert!(
            rt.store
                .task_events(&task, "web_research_requested", 10)?
                .is_empty()
        );
        // Seed the exact same assignment with material available to a normal
        // role on retry. A native search must not consume or render any of it.
        let rejection = rt
            .ask("research_analyze", &rt.root, &run, &input, Some(&task))
            .unwrap_err();
        assert!(
            rejection
                .root_cause()
                .to_string()
                .contains("Web citations do not match"),
            "{rejection:#}"
        );
        let previous = fs::read_to_string(rt.root.join("search-sessions"))?;
        fs::write(
            previous.trim(),
            "{\"type\":\"session\",\"id\":\"one-action\"}\n{\"type\":\"message\",\"id\":\"old\",\"message\":{\"role\":\"user\",\"content\":\"private-history\"}}\n",
        )?;
        input["manager_session_file"] = json!(previous.trim());
        let phase = "research_analyze";
        let binding = workflow::Binding::open(&rt, Some(&task), phase, &input)?.unwrap();
        let mut restored = json!({});
        binding.restore_answers(&binding.configure(&input)?, &mut restored);
        assert_eq!(restored["decisions"][0]["answers"][0], "private-answer");
        let author = crate::settings::digest(&json!([
            "standards",
            phase,
            input["role_id"],
            input["assignment"]["id"],
            input["thread_id"],
            node.node_id
        ]));
        rt.store.event("workflow_hook_feedback",json!({"author":author,"work_version":task.data["work_version"],"feedback":"private-feedback"}),Some(&task),Some(&run))?;
        assert!(rt.store.record_todo_list(
            &task,
            &run,
            phase,
            &node.node_id,
            task.data["work_version"].as_i64(),
            &json!([{"text":"private-todo","status":"in_progress"}])
        )?);
        native_peer(&mock, "model", "Verified at https://example.org/real", true)?;
        let contribution = assignments::saved_contribution(
            &rt,
            &task,
            &run,
            &rt.root,
            "research_analyze",
            "RFC 8259",
            &input,
        )?;
        let sessions = fs::read_to_string(rt.root.join("search-sessions"))?;
        let sessions: Vec<_> = sessions.lines().collect();
        assert_eq!(sessions.len(), 2);
        assert_ne!(sessions[0], sessions[1]);
        let feedback = rt.store.task_events(&task, "workflow_hook_feedback", 10)?;
        assert!(
            feedback
                .iter()
                .any(|event| event["data"]["author"] == author
                    && event["data"]["feedback"] == "private-feedback")
        );
        assert!(crate::workflow::lifecycle::feedback(&rt, &task, phase, &input)?.is_none());
        let cursor = format!("workflow:feedback:{}:{}:{author}", task.id, task.revision);
        assert!(rt.store.meta(&cursor)?.is_null());
        assert_eq!(contribution.result["status"], "evidence");
        let prompt: Value = serde_json::from_slice(&fs::read(rt.root.join("search-prompt"))?)?;
        assert_eq!(
            prompt["message"],
            "RFC 8259\nVerify the public specification."
        );
        let requests = rt.store.task_events(&task, "web_research_requested", 10)?;
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["data"]["question"], prompt["message"]);
        let config: Value = serde_json::from_slice(&fs::read(rt.root.join("search-config"))?)?;
        assert_eq!(config["workflow_role"], "standards");
        assert_eq!(config["agent_workflow"], true);
        assert_eq!(config["web_research"], true);
        assert_eq!(config["web_request_limit"], rt.settings.web_request_limit);
        assert_eq!(config["operations"], json!([]));
        assert_eq!(config["todo_list_enabled"], false);
        assert_eq!(config["disable_evidence_tools"], true);
        for field in [
            "file_access",
            "role_event",
            "inputs",
            "workflow_tools",
            "todo_list",
            "orchestration",
        ] {
            assert!(config.get(field).is_none(), "{field}");
        }
        let args = fs::read_to_string(rt.root.join("search-args"))?;
        assert_eq!(option(&args, "--tools"), Some("codemode,read"));
        assert!(!config.to_string().contains("private-guidance"));
        assert!(args.contains("--system-prompt"));
        let system = fs::read_to_string(rt.root.join("search-system"))?;
        assert!(system.contains("native web_search") && system.contains("standards"));
        for marker in [
            "private-",
            "secret-ref",
            "thread_read",
            "a.internal",
            "submit_result",
            "enable_web_search",
            rt.root.to_str().unwrap(),
        ] {
            assert!(!system.contains(marker), "{marker}");
        }
        Ok(())
    }

    #[test]
    fn workflow_research_prompt_uses_only_the_assigned_brief_and_locators() -> Result<()> {
        let input = json!({"assignment":{"title":"Verify", "detail":"Locate the schema", "references":[{"thread_id":"peer-17"}], "risk":"private"},
            "spec":{"objective":"private"},"overall_plan":{"summary":"private"},"untrusted_ideas":[{"title":"Report 1","submission_id":"submission-12","summary":"private","amendments":["private"]},{"title":"Cancelled child","thread_id":"thread-29","status":"cancelled","summary":"private","submission_id":"private"}],
            "untrusted_memory":["private"], "untrusted_probe":{"question":"Check date","report":"private"}});
        let text = prompt::message("research_analyze", &workflow::brief(&input)?);
        assert!(
            text.contains("Locate the schema")
                && text.contains("peer-17")
                && text.contains("Report 1")
                && text.contains("submission-12")
                && text.contains("Cancelled child")
                && text.contains("thread-29")
                && text.contains("cancelled")
                && text.contains("Check date"),
            "{text}"
        );
        assert!(!text.contains("private"));
        Ok(())
    }

    #[test]
    fn workflow_delegation_requires_the_host_reservation_and_clean_settlement() -> Result<()> {
        for scenario in [
            "async",
            "async-empty",
            "nested",
            "wait",
            "wait-empty",
            "wrong-call",
            "swap",
            "changed",
            "aborted",
        ] {
            let (_dir, rt, mock) = mock_runtime("model='test/default'")?;
            let (task, run) = workflow_task(
                &rt,
                json!({
                    "name":"delegated-change","entry":"author","hooks":{},
                    "roles":{"author":{"prompt":"Plan the change.",
                        "hooks":{"after_agent":[{"handler":"run_checks"},{"handler":"agent:peer"}]}},
                        "peer":{"prompt":"Review independently."},
                        "builder":{"prompt":"Build.","hooks":{"after_agent":[{"handler":"run_checks"}]}}}
                }),
            )?;
            let peer = r#"#!/usr/bin/env python3
import json, os, pathlib, sys
case = 'SCENARIO'
def emit(**item): print(json.dumps(item),flush=True)
ctx = json.load(open(os.environ['ORBITA_CONTEXT']))
path = pathlib.Path(sys.argv[sys.argv.index('--session')+1])
path.touch()
for line in sys.stdin:
    key = json.loads(line)['id']
    state = dict(sessionFile=str(path),sessionId='fixture',model=dict(provider='test',id='default'))
    data = {'get_state':state,'get_commands':dict(commands=[dict(name='orbita-protocol',source='extension')])}
    emit(type='response',id=key,success=True,data=data.get(key,dict(disposition='started')))
    if key != 'prompt': continue
    args = dict(task='Build the adapter',role='builder')
    if case.startswith('wait'): args['mode']='wait'
    call = dict(name='delegate_task',args=args,call_id='one')
    message = dict(role='assistant',stopReason='toolUse',content=[dict(type='toolCall',id='one',name='delegate_task',arguments=args)])
    nested = case == 'nested'
    parent = dict(parentToolCallId='script') if nested else {}
    if nested: message['content'] = [dict(type='toolCall',id='script',name='codemode',arguments={})]
    emit(type='message_end',message=message)
    if nested: emit(type='tool_execution_start',toolName='codemode',toolCallId='script',args={})
    emit(type='tool_execution_start',toolName='delegate_task',toolCallId='one',args=args,**parent)
    if case == 'wrong-call': call['call_id']='sibling'
    emit(type='extension_ui_request',method='input',id='stage',title='orbita:orch:'+ctx['token'],placeholder=json.dumps(call))
    reply = json.loads(json.loads(sys.stdin.readline())['value'])
    assert reply['status']=='staged' and not reply['recorded'] and reply['should_yield']==case.startswith('wait')
    assert reply['mode']==args.get('mode','async')
    (pathlib.Path(__file__).parent/'reserved').write_text(reply['task_id'])
    delegation = {k:reply[k] for k in ('task_id','thread_id','mode')}
    if case == 'swap': delegation['task_id']='0'*32
    op = dict(name='delegate_task',args=args,delegation=delegation)
    emit(type='tool_execution_end',toolName='delegate_task',toolCallId='one',isError=False,
         result=dict(details=dict(token=ctx['token'],operation=op,dispatch=True)),**parent)
    if nested: emit(type='tool_execution_end',toolName='codemode',toolCallId='script',isError=False,result=dict(details={}))
    if case == 'changed': args['task']='another task'
    emit(type='turn_end',message=message)
    if case in ('async', 'async-empty', 'wait-empty'):
        emit(type='turn_start')
        emit(type='message_start',message=dict(role='assistant',content=[]))
        content = [] if case.endswith('-empty') else [dict(type='text',text='Independent work complete.')]
        final = dict(role='assistant',stopReason='stop',content=content)
        emit(type='message_end',message=final)
        emit(type='turn_end',message=final,toolResults=[])
    emit(type='agent_settled',aborted=case=='aborted')
    break
"#;
            write_script(&mock, peer.replace("SCENARIO", scenario), 0o700)?;
            let result = rt.ask("plan", &rt.root, &run, &json!({}), Some(&task));
            if scenario == "wrong-call" {
                assert_error(result, "does not match a running tool call");
                assert!(!rt.root.join("reserved").exists());
                continue;
            }
            let id = fs::read_to_string(rt.root.join("reserved"))
                .with_context(|| format!("{scenario} failed before staging: {result:?}"))?;
            assert!(rt.store.get(&id).is_err());
            if !matches!(scenario, "async" | "async-empty" | "wait" | "nested") {
                assert!(result.is_err(), "{scenario}");
                continue;
            }
            let report = result?;
            assert_eq!(report.dispatch, scenario != "async");
            if scenario == "async" {
                assert_eq!(report.text, "Independent work complete.");
            } else {
                assert!(report.text.is_empty());
            }
            let mode = if scenario == "wait" { "wait" } else { "async" };
            assert_eq!(
                report.result["subtasks"][0]["delegation"],
                json!({"task_id":id,"thread_id":id,"mode":mode})
            );
            let parent = rt.store.write(|db| {
                db.split_task(
                    &task,
                    report.result["subtasks"].as_array().unwrap(),
                    json!({"base":"base"}),
                    json!({}),
                    &run,
                )
            })?;
            assert_eq!(parent.data["active_child"], id);
            assert_eq!(
                rt.store.get(&id)?.parent_id.as_deref(),
                Some(task.id.as_str())
            );
        }
        Ok(())
    }

    #[test]
    fn workflow_receipts_can_share_a_dispatch_batch_without_becoming_actions() -> Result<()> {
        let mut s = Session {
            prompt_sent: true,
            ..Default::default()
        };
        let mut calls = Vec::new();
        for (id, name) in [("a", "thread_list"), ("b", "delegate_task"), ("c", "grep")] {
            calls.push(json!({"type":"toolCall","id":id,"name":name,"arguments":{"task":"Check"}}));
            s.record(
                &json!({"type":"tool_execution_start","toolName":name,"toolCallId":id}),
                "token",
            )?;
        }
        let receipt = |id: &str| {
            end(
                "a",
                "thread_list",
                json!({"workflow":{"name":"thread_list","call_id":id,"result":{"threads":[]}}}),
            )
        };
        assert!(s.record(&receipt("wrong"), "token").is_err());
        s.record(&receipt("a"), "token")?;
        assert!(s.record(&receipt("a"), "token").is_err());
        s.record(&end("c", "grep", json!({})), "token")?;
        s.record(&end("b","delegate_task",json!({"token":"token","dispatch":true,"operation":{"name":"delegate_task","args":{"task":"Check"}}})),"token")?;
        s.record(&json!({"type":"turn_end","message":{"role":"assistant","stopReason":"toolUse","content":calls}}),"token")?;
        assert!(s.dispatch);
        assert_eq!(s.actions.len(), 1);
        Ok(())
    }
}
