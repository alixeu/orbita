//! `workflow` runs on the root before its first agent and after a committed ending.
//! Call `agent` at actual agent/tool boundaries. For `after_agent`, pass a settled
//! candidate, never a wait. Supply `session_id`, optional `candidate` and, for tools,
//! `tool`, `tool_call_id`, `tool_result` and `tool_error` in context.
//! A `RevisionRequired` error stops this candidate. Route its feedback to the author
//! and retry on a new candidate. All other errors are faults. The engine still owns
//! project validation and independent review. A hook never grants their approvals.
//! Read `feedback` into untrusted input before the author's next turn. `recover`
//! resumes registered background operations after process restart.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::hooks::{self, Call, Event, Reply};
use super::{roles, task_definition};
use crate::settings::digest;
use crate::store::{Db, StaleTask, Task};
use crate::{Runtime, nonempty_text, string};

mod actions;
pub mod external;
mod jobs;
mod journal;
#[cfg(test)]
mod offer_tests;
pub use jobs::recover;
pub use journal::feedback;
pub(crate) use journal::handoff_offered;
#[cfg(test)]
mod tests;

#[derive(Debug)]
pub struct RevisionRequired(pub String);
impl std::fmt::Display for RevisionRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Workflow revision required: {}", self.0)
    }
}
impl std::error::Error for RevisionRequired {}

struct Boundary<'a> {
    rt: &'a Runtime,
    task: &'a Task,
    run: &'a str,
    phase: &'a str,
    context: &'a Value,
    session: &'a Path,
    cwd: &'a Path,
    model: &'a str,
    event: Event<'a>,
}

fn author(role: &str, phase: &str, context: &Value) -> String {
    // A role can have several active assignments. Session files may rotate on repair.
    digest(&json!([
        role,
        phase,
        context["role_id"],
        context["assignment"]["id"],
        context["thread_id"],
        context["orch_node_id"]
    ]))
}

fn declares_handoff(definition: &Value) -> bool {
    crate::array_items(&definition["hooks"]["after_workflow"])
        .any(|item| item["handler"] == "offer_handoff")
}

fn ending_version(task: &Task, status: &str) -> String {
    let data = &task.data;
    let mut binding = json!([task.revision, task.generation, status, data["work_version"]]);
    // Preserve the original replay keys for snapshots predating offer_handoff.
    if status == "completed" && declares_handoff(&data["agent_workflow"]["definition"]) {
        binding = json!([
            binding,
            task.source,
            task.mode,
            data["agent_workflow_digest"],
            data["work_state"]["epoch"],
            data["work_state"]["candidate_id"],
            data["research_base"],
            data["brainstorm_digest"],
            data["brainstorm_decision"],
            data["brainstorm_export"],
            data["base"],
            data["candidate"],
            data["review"]["review_digest"],
            data["merge_commit"],
            data["files_applied"]["commit"],
            data["pr"],
            task.branch
        ]);
    }
    digest(&binding)
}

/// Publication or approval can finish in a later run. Only a recorded
/// entry-role session of this revision can supply the ending transcript.
pub(super) fn ending_session(rt: &Runtime, task: &Task) -> Result<Value> {
    let role = string(task_definition(task)?, "entry")?;
    rt.store.read(|db| {
        let session = db.scalar::<Value>(
            "SELECT e.data FROM events e JOIN runs r
             ON r.id=e.run_id AND r.task_id=e.task_id AND r.revision=e.revision
             WHERE e.task_id=? AND e.revision=? AND e.kind='pi_session'
             AND e.data->>'workflow_role'=? AND r.status='recorded'
             AND e.data->>'phase' IN ('implement','brainstorm_overall','brainstorm_synthesize')
             ORDER BY e.id DESC LIMIT 1",
            params![task.id, task.revision, role],
        );
        Ok(session.optional()?.unwrap_or_default())
    })
}

/// A terminal sweep may pass an empty run id after the engine has already
/// recorded the ending. Bind the event to the ending, never to the sweep.
pub fn workflow(rt: &Runtime, task: &Task, run: &str, event: &str) -> Result<()> {
    let definition = task_definition(task)?;
    if task.parent_id.is_some() {
        return Ok(());
    }
    let role = string(definition, "entry")?;
    let handlers = hooks::handlers(definition, role, event, None)?;
    let status = match event {
        "before_workflow" => "running",
        "after_workflow" => match task.phase.as_str() {
            "done" | "completed" => "completed",
            "cancelled" => "cancelled",
            "failed" | "blocked" => "failed",
            _ => bail!("after_workflow requires a committed ending"),
        },
        _ => bail!("Invalid workflow event {event}"),
    };
    if handlers.is_empty() {
        return Ok(());
    }
    let session = if status == "completed"
        && handlers
            .iter()
            .any(|item| item["handler"] != "github_sync" && item["handler"] != "offer_handoff")
    {
        ending_session(rt, task)?
    } else {
        Value::Null
    };
    let path = rt.store.pi_session_path(&session).unwrap_or_default();
    let version = if event == "before_workflow" {
        string(&task.data["agent_workflow"], "digest")?.to_owned()
    } else {
        ending_version(task, status)
    };
    Boundary {
        rt,
        task,
        run,
        phase: event,
        context: &session,
        session: &path,
        cwd: &rt.root,
        model: session["model"].as_str().unwrap_or(&rt.settings.model),
        event: Event {
            role,
            event,
            tool: None,
            source: &task.id,
            version: &version,
            status,
            chain: &[],
        },
    }
    .dispatch(definition)
}

#[allow(clippy::too_many_arguments)]
pub fn agent(
    rt: &Runtime,
    task: &Task,
    run: &str,
    phase: &str,
    context: &Value,
    event: &str,
    session_file: &Path,
    cwd: &Path,
    model: &str,
) -> Result<()> {
    let definition = task_definition(task)?;
    let Some(role) = roles::resolve_in(definition, task, phase, context)? else {
        return Ok(());
    };
    let tool = match event {
        "before_tool" | "after_tool" => Some(string(context, "tool")?),
        "before_agent" | "after_agent" => None,
        _ => bail!("Invalid agent event {event}"),
    };
    if event == "before_agent" && roles::uses_native_search(&definition["roles"][&role]) {
        ensure!(
            matches!(
                phase,
                "research_analyze" | "web_research" | "web_researcher"
            ),
            "Native web search requires a public research assignment"
        );
        ensure!(
            rt.settings.web_research_limit != 0 && !model.trim().is_empty(),
            "Native web search is unavailable for this model or runtime"
        );
    }
    let target = delegation_target(tool, context);
    if hooks::handlers_with_target(definition, &role, event, tool, target)?.is_empty()
        && !crate::array_items(&definition["roles"][&role]["hooks"][event]).any(|rule| {
            tool.is_some()
                && rule["tool"].as_str() == tool
                && (rule.get("matcher").is_some()
                    || rule["handler"] == "tool:thread_send"
                    || rule["handler"] == "tool:notify_local")
        })
    {
        return Ok(());
    }
    let status = match (event, context["status"].as_str()) {
        ("after_agent" | "after_tool", Some(status @ ("cancelled" | "failed"))) => status,
        ("after_agent", _) => "candidate",
        ("after_tool", _)
            if context["tool_error"] == true || context["tool_result"]["isError"] == true =>
        {
            "failed"
        }
        ("after_tool", _) => "succeeded",
        _ => "running",
    };
    let chain = context
        .get("workflow_hook_chain")
        .map(crate::strings)
        .transpose()?
        .unwrap_or_default();
    let session = nonempty_text(&context["session_id"])
        .or_else(|| session_file.file_stem()?.to_str())
        .unwrap_or(run);
    let point = if tool.is_some() {
        let call_id = string(context, "tool_call_id")?;
        ensure!(!call_id.trim().is_empty(), "Missing workflow tool call ID");
        json!([session, call_id])
    } else if status == "candidate" {
        if context["candidate"].is_null() {
            use sha2::{Digest, Sha256};
            let mut hash = Sha256::new();
            std::io::copy(&mut std::fs::File::open(session_file)?, &mut hash)?;
            json!(format!("{:x}", hash.finalize()))
        } else {
            json!(digest(&json!([
                context["candidate"],
                session,
                context["result"],
                context["workflow_citations"]
            ])))
        }
    } else {
        json!([run, session])
    };
    let source = digest(&json!([task.id, author(&role, phase, context), point]));
    let version = digest(&json!([
        task.revision,
        task.data["work_version"],
        task.data["agent_workflow"]["digest"],
        task.data["base"],
        task.data["policy"],
        context["version"],
        context["evidence_digest"],
        context["candidate_id"],
        (status == "candidate").then_some(&task.data["checkpoint"])
    ]));
    let boundary = Boundary {
        rt,
        task,
        run,
        phase,
        context,
        session: session_file,
        cwd,
        model,
        event: Event {
            role: &role,
            event,
            tool,
            source: &source,
            version: &version,
            status,
            chain: &chain,
        },
    };
    if let Some(tool) = tool {
        actions::bind(&boundary, tool)?;
    }
    boundary.dispatch(definition)
}

fn delegation_target<'a>(tool: Option<&str>, context: &'a Value) -> Option<&'a str> {
    (tool == Some("delegate_task"))
        .then(|| context["tool_args"]["role"].as_str())
        .flatten()
}

impl Boundary<'_> {
    fn current(&self, db: &Db<'_>) -> Result<()> {
        let task = db.get(&self.task.id)?;
        let ending = self.event.event == "after_workflow"
            || (self.event.event == "after_agent"
                && matches!(self.event.status, "failed" | "cancelled")
                && (self.task.terminal() || self.task.phase == "blocked"));
        let valid_run = if ending {
            self.run.is_empty() || db.run_recorded(&task, self.run)?
        } else if self.event.event == "after_tool" && self.event.status == "failed" {
            !task.terminal()
                && !db.pending_guidance(&task)?
                && db.run_is_current(&task, self.run)?
        } else {
            db.run_is_current(self.task, self.run)?
                || (self.phase == "hook_agent"
                    && self.context["workflow_hook_async"] == true
                    && db.run_recorded(&task, self.run)?)
        };
        ensure!(
            task.revision == self.task.revision
                && task.generation == self.task.generation
                && task.phase == self.task.phase
                && task.data["work_version"] == self.task.data["work_version"]
                && super::same_binding(&task, self.task)
                && (self.event.event != "after_workflow"
                    || (task.parent_id.is_none()
                        && ending_version(&task, self.event.status) == self.event.version))
                && valid_run,
            StaleTask(task.id)
        );
        Ok(())
    }

    fn execute(&self, definition: &Value, call: Call<'_>) -> Result<Reply> {
        self.rt.store.read(|db| self.current(db))?;
        let event = self.event;
        let fields = json!({"role":event.role,"thread_id":self.context["session_id"],"task_id":self.task.id,"run_id":self.run,
            "cwd":self.cwd.to_str(),"call_id":self.context["tool_call_id"],"parent_call_id":self.context["parent_tool_call_id"]});
        if let Some(reason) =
            hooks::matcher::miss(call.declaration, event.event, self.context, &fields)?
        {
            return Ok(Reply::Skipped(reason));
        }
        match call.handler {
            "tool:notify_local" => return external::dispatch(self, definition, &call),
            "tool:thread_send" => return actions::send(self, definition, &call, &fields),
            "offer_handoff" => {
                // The checked receipt is the entire effect. No target, job or session.
                ensure!(
                    event.event == "after_workflow"
                        && event.status == "completed"
                        && self.task.parent_id.is_none(),
                    "offer_handoff requires a completed workflow root"
                );
            }
            "github_sync" => {
                // This entry point only registers an idempotent editor job. The
                // editor scheduler performs remote work and owns its retries.
                crate::github_editor::workflow_sync(self.rt, self.task)?;
                if call.asynchronous {
                    return Ok(Reply::Registered);
                }
            }
            "collect_citations" => verify_citations(
                &self.context["workflow_citations"],
                string(self.context, "candidate")?,
            )?,
            "run_checks" => {
                ensure!(
                    self.phase == "implement"
                        && self.task.mode.is_development()
                        && !call.asynchronous
                        && !self.rt.settings.checks.is_empty(),
                    "run_checks requires a development candidate and registered checks"
                );
                return self.engine(definition, &call);
            }
            handler if handler.starts_with("agent:") || handler == "sample" => {
                if event.event == "after_agent"
                    && definition["entry"] == event.role
                    && !call.asynchronous
                    && matches!(
                        self.phase,
                        "implement" | "brainstorm_overall" | "brainstorm_synthesize"
                    )
                    && let Some(target) = handler.strip_prefix("agent:")
                    && roles::reviewer(definition, self.task.mode)? == target
                {
                    return self.engine(definition, &call);
                }
                return jobs::start(self, definition, call);
            }
            _ => bail!("Unknown workflow handler {}", call.handler),
        }
        ensure!(!call.asynchronous, "{} must be synchronous", call.handler);
        Ok(Reply::Checked(json!({"passed":true})))
    }

    fn engine(&self, definition: &Value, call: &Call<'_>) -> Result<Reply> {
        // The engine executes this suffix against the frozen candidate. Record
        // a wait, never a synthetic pass, even if the run is later replayed.
        let mut stages = vec![call.handler.to_owned()];
        for item in hooks::handlers(definition, self.event.role, "after_agent", None)?
            .into_iter()
            .skip(call.index + 1)
        {
            let target = string(item, "handler")?;
            ensure!(
                item["async"] != true
                    && call.handler == "run_checks"
                    && stages.len() == 1
                    && target.strip_prefix("agent:")
                        == Some(roles::reviewer(definition, self.task.mode)?),
                "Cannot run {target} after an engine-owned delivery stage"
            );
            stages.push(target.to_owned());
        }
        self.rt.store.write(|db| {
            self.current(db)?;
            let kind = "workflow_engine_handoff";
            if db.latest_keyed_event(&self.task.id, kind, &call.key)?.is_none() {
                let data = json!({
                    "key":call.key, "stages":stages, "phase":self.phase, "session_id":self.context["session_id"],
                    "source":self.event.source, "version":self.event.version
                });
                db.event(kind, data, Some(self.task), Some(self.run))?;
            }
            Ok(Reply::Waiting)
        })
    }
}

fn nonempty(s: &str) -> Option<&str> {
    (!s.is_empty()).then_some(s)
}

fn verify_citations(report: &Value, answer: &str) -> Result<()> {
    // Pi supplies the provider receipt for this session and reservation. The
    // candidate is untrusted, so a URL in its body alone proves nothing.
    let urls = report["sources"]
        .as_array()
        .context("Missing native web citations")?;
    ensure!(
        !urls.is_empty()
            && matches!(report["status"].as_str(), Some("researched" | "partial"))
            && urls.iter().all(
                |url| crate::array_items(&report["searches"]).any(
                    |search| search["provider_native"] == true
                        && search["searched"] == true
                        && crate::array_items(&search["sources"]).any(|source| source == url)
                )
            ),
        "Web citations do not match a native search response"
    );
    static URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"https?://[^\s<>"\[\]()，。；！？]+"#).unwrap()
    });
    let mut seen = false;
    for found in URL.find_iter(answer) {
        let url = found
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '`'])
            .split('#')
            .next()
            .unwrap_or_default();
        ensure!(
            url.starts_with("https://") && urls.iter().any(|source| source == url),
            "Unverified URL in native web research"
        );
        seen = true;
    }
    ensure!(seen, "Missing visible native web citations");
    Ok(())
}
