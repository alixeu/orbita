//! Hook operations use separate keys from dispatch receipts. A crash after the
//! operation commits but before dispatch returns must not start another model call.
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use super::journal::{notify, plan_current};
use super::*;
use crate::workflow::{hook_agent, sample};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Job {
    key: String,
    handler: String,
    index: usize,
    asynchronous: bool,
    task_id: String,
    revision: i64,
    generation: i64,
    snapshot: String,
    work_version: Value,
    author: String,
    run: String,
    phase: String,
    event: String,
    source: String,
    version: String,
    status: String,
    context: Value,
    plan: Option<i64>,
    cwd: PathBuf,
    model: String,
    #[serde(default)]
    sampling: bool,
}

impl Job {
    fn id(&self) -> String {
        digest(&json!(self.key))
    }
    fn pending(&self) -> String {
        format!("workflow:pending:{}", self.id())
    }
    fn path(&self, rt: &Runtime) -> PathBuf {
        rt.store
            .directory
            .join("workflow-samples")
            .join(format!("{}.jsonl", self.id()))
    }
    fn live(&self, db: &Db<'_>, task: &Task) -> Result<bool> {
        if self.revision != task.revision
            || self.snapshot != task.data["agent_workflow"]["digest"]
            || self.work_version != task.data["work_version"]
        {
            return Ok(false);
        }
        if self.event == "after_workflow" {
            return Ok(task.generation == self.generation && task.terminal());
        }
        if task.terminal() || matches!(task.phase.as_str(), "blocked" | "failed") {
            return Ok(false);
        }
        if db.pending_guidance(task)? {
            return Ok(false);
        }
        let active = task.generation == self.generation && db.run_is_current(task, &self.run)?;
        if self.event == "after_tool" && self.status == "failed" {
            return Ok(active);
        }
        if let Some(plan) = self.plan {
            return Ok(
                (active || db.run_recorded(task, &self.run)?) && plan_current(db, task, plan)?
            );
        }
        // A background reviewer can start after the author has yielded the
        // slot. The independent worker still checks the live child and source.
        Ok(active
            || (self.asynchronous
                && self.handler.starts_with("agent:")
                && db.run_recorded(task, &self.run)?
                && task.generation == self.generation + 1))
    }
    fn execute(
        &self,
        rt: &Runtime,
        task: &Task,
        definition: &Value,
        session: &Path,
    ) -> Result<Value> {
        rt.with_workflow_worker(task, |worker| {
            worker.store.read(|db| {
                let current = db.get(&self.task_id)?;
                ensure!(
                    crate::workflow::same_binding(&current, task) && self.live(db, &current)?,
                    StaleTask(task.id.clone())
                );
                Ok(())
            })?;
            self.execute_current(worker, task, definition, session)
        })
    }

    fn execute_current(
        &self,
        rt: &Runtime,
        task: &Task,
        definition: &Value,
        session: &Path,
    ) -> Result<Value> {
        let role = string(&self.context, "workflow_role")?;
        let scope = if self.event.ends_with("_workflow") {
            definition
        } else {
            &definition["roles"][role]
        };
        let declaration = &scope["hooks"][&self.event][self.index];
        ensure!(
            declaration["handler"] == self.handler
                && (declaration["async"] == true) == self.asynchronous,
            "Registered workflow handler no longer matches snapshot"
        );
        if let Some(target) = self.handler.strip_prefix("agent:") {
            if self.asynchronous
                && (self.context.get("fork").is_some() || declaration.get("prompt").is_some())
            {
                ensure!(
                    &self.context["fork"]["question"]
                        == declaration
                            .get("prompt")
                            .unwrap_or(&definition["roles"][target]["prompt"]),
                    "Agent hook question no longer matches snapshot"
                );
            }
            let question_rule =
                (self.asynchronous && declaration.get("prompt").is_some()).then_some(declaration);
            return hook_agent::Request {
                rt,
                task,
                run: &self.run,
                phase: &self.phase,
                context: &self.context,
                role: target,
                key: &self.key,
            }
            .execute(question_rule);
        }
        ensure!(self.handler == "sample", "Invalid workflow job");
        let mut prompt = string(declaration, "prompt")?.to_owned();
        if !self.asynchronous {
            prompt.push_str("\nReturn only a JSON object with a boolean passed and, on rejection, a nonempty feedback string.");
        }
        sample::sample(rt, session, &self.cwd, &self.model, &prompt)
    }

    fn agent_receipt(&self, db: &Db<'_>) -> Result<Value> {
        let identity =
            crate::orchestration::records::canonical_digest(&json!([self.task_id, self.key]));
        db.meta(&format!("workflow:hook_agent:{identity}"))
    }

    // The pending-job lock covers the entire call. A running receipt here
    // belongs to an interrupted worker, whose effects cannot safely be retried.
    fn interrupted(&self, rt: &Runtime, task: &Task) -> Result<bool> {
        if !self.handler.starts_with("agent:") {
            return Ok(false);
        }
        rt.store.write(|db| {
            let mut receipt = self.agent_receipt(db)?;
            if receipt["state"] == "fault" { return Ok(true); }
            if receipt["state"] != "running" { return Ok(false); }
            let node = receipt["orch_node_id"].as_str().or_else(||receipt["thread_id"].as_str()).context("Missing interrupted hook node")?;
            let working: bool = db.scalar("SELECT EXISTS(SELECT 1 FROM work_nodes WHERE root_task_id=?1 AND task_revision=?2 AND node_id=?3 AND active_session_id=?4 AND work_state='working')", (&self.task_id,self.revision,node,receipt["session_id"].as_str()))?;
            if working {
                crate::orchestration::dag::sync_research_node_result(db,task,nonempty(&self.run),node,crate::orchestration::model::WorkState::Cancelled,None,"interrupted_hook_agent")?;
            }
            receipt["state"] = json!("fault");
            receipt["error"] = json!("Interrupted agent hook. Outcome unknown.");
            let identity = crate::orchestration::records::canonical_digest(&json!([self.task_id, self.key]));
            db.set_meta(&format!("workflow:hook_agent:{identity}"), &receipt)?;
            db.event("workflow_hook_agent_fault",receipt,Some(task),nonempty(&self.run))?;
            Ok(true)
        })
    }

    fn result(&self, db: &Db<'_>) -> Result<Option<Value>> {
        db.latest_keyed_event(&self.task_id, "workflow_hook_result", &self.key)
    }

    fn finish(
        &self,
        rt: &Runtime,
        task: &Task,
        started: Instant,
        output: Result<Value>,
    ) -> Result<Value> {
        let usage = output.as_ref().ok().map(|out| out["usage"].clone());
        let result = output.and_then(|value| {
            if self.asynchronous {
                let text = if self.handler == "sample" {
                    value["text"].as_str()
                } else {
                    nonempty_text(&value["feedback"])
                        .or_else(|| nonempty_text(&value["summary"]))
                        .or_else(|| nonempty_text(&value["text"]))
                };
                return Ok(json!(text.map(str::trim).filter(|s| !s.is_empty())));
            }
            // Deserialize directly to reject duplicate verdict keys. A malformed
            // model response is an execution fault, never a revision request.
            #[derive(Deserialize)]
            struct Check {
                passed: bool,
                #[serde(default)]
                feedback: String,
            }
            let check: Check = if self.handler == "sample" {
                serde_json::from_str(string(&value, "text")?)
                    .context("Expected a JSON verdict from synchronous sample")?
            } else {
                serde_json::from_value(value).context("Invalid agent hook result")?
            };
            if check.passed {
                return Ok(json!({"passed": true}));
            }
            let feedback = check.feedback.trim();
            ensure!(
                !feedback.is_empty(),
                "Missing feedback for failed workflow check"
            );
            Ok(json!({"passed": false, "feedback": crate::redact(feedback)}))
        });
        let mut record = json!({"key":self.key,"handler":self.handler,"phase":self.phase,"event":self.event,
            "role":self.context["workflow_role"],"session_id":self.context["session_id"],"tool":self.context["tool"],
            "tool_call_id":self.context["tool_call_id"],"source":self.source,"version":self.version,
            "status":self.status,"elapsed_ms":started.elapsed().as_millis(),"async":self.asynchronous});
        let current = rt.store.write(|db| {
            if self.asynchronous && self.result(db)?.is_some() {
                // A cancellation or competing registration already settled this key.
                return Ok(false);
            }
            // Synchronous workers have no pending-job cancellation receipt.
            // Check the stop boundary under the writer lock even when the
            // interrupted model returned no usage to journal.
            if db.scalar::<bool>(
                "SELECT EXISTS(SELECT 1 FROM events WHERE task_id=?1 AND revision=?2
                 AND kind IN ('workflow_stopped','parent_plan_ended'))",
                params![self.task_id, self.revision],
            )? {
                if self.asynchronous {
                    db.delete_meta(&self.pending())?;
                }
                return Ok(false);
            }
            let current = db.get(&self.task_id)?;
            let live = crate::workflow::same_binding(&current, task) && self.live(db, &current)?;
            let run = nonempty(&self.run);
            if self.handler.starts_with("agent:") {
                let receipt = self.agent_receipt(db)?;
                record["agent_session_id"] = receipt["session_id"].clone();
                record["agent_role"] = receipt["role"].clone();
                record["context_digest"] = receipt["context_digest"].clone();
                record["question_digest"] = receipt["question_digest"].clone();
                record["agent_state"] = receipt["state"].clone();
            }
            if self.handler == "sample"
                && let Some(usage) = usage
            {
                // Use the normal Pi accounting stream. Never save the sample
                // prompt, conversation contents or hidden reasoning here.
                let trace = json!({
                    "type":"message_end", "loop_role":self.context["workflow_role"],
                    "loop_model":self.model, "loop_phase":self.phase,
                    "loop_session_id":self.context["session_id"],
                    "loop_session_role":self.context["workflow_role"],
                    "workflow_hook_key":self.key, "message":{"role":"assistant","usage":usage}
                });
                db.event("pi_trace", trace, Some(task), run)?;
            }
            // A stop may have settled the job while Pi was returning usage.
            // Keep the accounting trace without replacing the cancellation receipt.
            if self.asynchronous && self.result(db)?.is_some() {
                return Ok(false);
            }
            match &result {
                _ if !live => record["state"] = json!("stale"),
                Err(error) => {
                    record["state"] = json!("fault");
                    record["error"] = json!(crate::redact(&error.to_string()));
                }
                Ok(value) => {
                    record["state"] = json!("completed");
                    if !self.asynchronous {
                        record["check"] = value.clone();
                    } else if let Some(text) = nonempty_text(value) {
                        if self.event == "after_workflow" {
                            let suggestion = json!({
                                "key":self.key, "session_id":self.context["session_id"],
                                "generation":task.generation, "text":crate::redact(text)
                            });
                            db.event("workflow_suggestion", suggestion, Some(task), run)?;
                        } else {
                            notify(
                                db,
                                task,
                                &self.run,
                                &self.author,
                                &self.key,
                                &self.source,
                                text,
                                self.plan,
                            )?;
                        }
                    }
                }
            }
            db.event("workflow_hook_result", record, Some(task), run)?;
            if self.asynchronous {
                db.delete_meta(&self.pending())?;
            }
            Ok(live)
        })?;
        // A failed hint is settled locally. Only faults persisting its outcome
        // need to propagate to the worker.
        if self.asynchronous {
            Ok(Value::Null)
        } else if !current {
            Err(StaleTask(self.task_id.clone()).into())
        } else {
            result
        }
    }
}

pub(super) fn start(boundary: &Boundary<'_>, definition: &Value, call: Call<'_>) -> Result<Reply> {
    let Boundary {
        rt,
        task,
        run,
        context,
        event,
        ..
    } = *boundary;
    let mut job = Job {
        key: call.key,
        handler: call.handler.to_owned(),
        index: call.index,
        asynchronous: call.asynchronous,
        task_id: task.id.clone(),
        revision: task.revision,
        generation: task.generation,
        work_version: task.data["work_version"].clone(),
        snapshot: string(&task.data["agent_workflow"], "digest")?.to_owned(),
        author: author(event.role, boundary.phase, context),
        run: run.to_owned(),
        phase: boundary.phase.to_owned(),
        event: event.event.to_owned(),
        source: event.source.to_owned(),
        version: event.version.to_owned(),
        status: event.status.to_owned(),
        model: boundary.model.to_owned(),
        sampling: false,
        cwd: boundary.cwd.to_owned(),
        plan: None,
        context: json!({"workflow_role":event.role,"workflow_hook_chain":call.chain,"workflow_hook_event":event.event,
            "workflow_hook_async":call.asynchronous,"session_id":context["session_id"],
            "tool":event.tool,"tool_call_id":context["tool_call_id"],"candidate":event.source,"role_id":context["role_id"]}),
    };
    // A sample only needs its frozen transcript. Only an independent role
    // receives private evidence locators, never the native search route.
    if let Some(target) = call.handler.strip_prefix("agent:")
        && !roles::uses_native_search(&definition["roles"][target])
    {
        job.context["thread_id"] = json!(
            nonempty_text(&context["thread_id"])
                .or_else(|| nonempty_text(&context["orch_node_id"]))
        );
        job.context["references"] = context
            .get("references")
            .unwrap_or(&context["assignment"]["references"])
            .clone();
        job.context["version"] = context
            .get("version")
            .unwrap_or(&task.data["work_version"])
            .clone();
        job.context["evidence_digest"] = context["evidence_digest"].clone();
    }
    if let Some(record) = rt.store.read(|db| job.result(db))? {
        if job.asynchronous {
            return Ok(Reply::Registered);
        }
        if record["state"] == "completed" {
            return Ok(Reply::Checked(record["check"].clone()));
        }
    }
    if !job.asynchronous {
        let started = Instant::now();
        let output = if job.handler == "sample" && job.event == "after_tool" {
            snapshot(boundary.session, context)
                .and_then(|copy| job.execute(rt, task, definition, copy.path()))
        } else {
            job.execute(rt, task, definition, boundary.session)
        };
        return job.finish(rt, task, started, output).map(Reply::Checked);
    }
    let key = job.pending();
    if rt.store.meta(&key)?.is_null() {
        if event.tool == Some("update_plan") && event.event == "after_tool" {
            let role = nonempty_text(&context["orch_node_id"]).unwrap_or(&task.id);
            job.plan = rt.store.read(|db| {
                let plan = db.scalar(
                    "SELECT id FROM events WHERE task_id=? AND revision=? AND run_id=?
                     AND kind='todo_list_updated' AND json_extract(data,'$.role')=? ORDER BY id DESC LIMIT 1",
                    params![task.id, task.revision, run, crate::settings::agents::public_role_id(role)],
                );
                Ok(plan.optional()?)
            })?;
        }
        // Only an explicit question inherits a frozen transcript. An ordinary
        // reviewer can start before Pi has created its first session file.
        if job.handler.starts_with("agent:")
            && let Some(question) = call.declaration.get("prompt")
        {
            let question = question.as_str().context("Invalid agent hook question")?;
            match hook_agent::fork::freeze(rt, task, run, &job.context, boundary.session, question)
            {
                Ok(mut snapshot) => {
                    if let Some(name) = event.tool
                        && let Some(tool) = crate::workflow::semantics::catalog()?.get(name)
                    {
                        snapshot["context"]["trigger"] =
                            hooks::matcher::fork_fields(tool, event.event, context);
                    }
                    job.context["fork"] = snapshot;
                }
                Err(error) => {
                    job.finish(rt, task, Instant::now(), Err(error))?;
                    return Ok(Reply::Registered);
                }
            }
        }
        if job.handler == "sample"
            && let Err(error) = freeze(rt, &job, boundary.session, context)
        {
            job.finish(rt, task, Instant::now(), Err(error))?;
            return Ok(Reply::Registered);
        }
        let registered = rt.store.write(|db| {
            boundary.current(db)?;
            // A competing recovery can finish between the first lookup and
            // registration. Never resurrect a settled operation.
            if job.result(db)?.is_some()
                || (job.handler.starts_with("agent:") && !db.meta(&key)?.is_null())
            {
                return Ok(false);
            }
            db.set_meta(&key, &serde_json::to_value(&job)?)?;
            Ok(true)
        });
        if !matches!(registered, Ok(true)) && job.handler == "sample" {
            let _ = fs::remove_file(job.path(rt));
        }
        if !registered? {
            return Ok(Reply::Registered);
        }
    }
    spawn(rt, key)?;
    Ok(Reply::Registered)
}

fn snapshot(session: &Path, context: &Value) -> Result<tempfile::NamedTempFile> {
    use std::io::{BufRead, BufReader, Seek, Write};
    let mut copy = sample::snapshot(session)?;
    // At tool_execution_end Pi may still be appending the result to JSONL.
    // Complete the private copy only when that exact call is absent.
    if !context["tool_result"].is_null() && !context["tool_call_id"].is_null() {
        let mut parent = Value::Null;
        let mut found = false;
        for line in BufReader::new(copy.as_file_mut()).lines() {
            let item: Value = serde_json::from_str(&line?)?;
            if item["type"] != "session" {
                parent = item["id"].clone()
            }
            if item["message"]["role"] == "toolResult"
                && item["message"]["toolCallId"] == context["tool_call_id"]
            {
                found = true
            }
        }
        if !found {
            let mut result = context["tool_result"].clone();
            crate::pi::redact_value(&mut result);
            let message = json!({"type":"message","id":crate::id(),"parentId":parent,
                "message":{"role":"toolResult","toolName":context["tool"],"toolCallId":context["tool_call_id"],
                "content":[{"type":"text","text":result.to_string()}],"isError":false,"timestamp":crate::now()*1000}});
            writeln!(copy, "{message}")?;
        }
        copy.rewind()?;
    }
    Ok(copy)
}

fn freeze(rt: &Runtime, job: &Job, session: &Path, context: &Value) -> Result<()> {
    let mut copy = if job.event == "after_tool" {
        snapshot(session, context)?
    } else {
        sample::snapshot(session)?
    };
    let path = job.path(rt);
    let folder = path.parent().context("Missing workflow sample directory")?;
    crate::store::private_directory(folder)?;
    let mut local = tempfile::NamedTempFile::new_in(folder)?;
    std::io::copy(&mut copy, &mut local)?;
    local.as_file().sync_all()?;
    local.persist(path)?;
    Ok(())
}

pub fn recover(rt: &Runtime) -> Result<()> {
    let keys: Vec<String> = rt.store.read(|db| {
        db.column(
            "SELECT key FROM metadata WHERE key GLOB 'workflow:pending:*'",
            [],
        )
    })?;
    for key in keys {
        spawn(rt, key)?;
    }
    Ok(())
}

fn spawn(rt: &Runtime, key: String) -> Result<()> {
    let mut worker = rt.research_runtime();
    worker.stop = rt.stop.clone();
    std::thread::Builder::new()
        .name("workflow-hook".into())
        .spawn(move || {
            if let Err(error) = process(&worker, &key) {
                let _ = worker.store.event(
                    "workflow_hook_error",
                    json!({"job":key,"error":crate::redact(&error.to_string())}),
                    None,
                    None,
                );
            }
        })?;
    Ok(())
}

#[cfg(test)]
#[test]
fn interrupted_agent_job_retires_once_without_resending() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[pi]\nmodel='fixture/test'\n[checks.unit]\nargv=['true']\n",
    )?;
    let definition = json!({"name":"development","entry":"author","hooks":{},"roles":{
        "author":{"prompt":"Author","hooks":{
            "after_tool":[{"handler":"agent:critic","tool":"read","async":true,"prompt":"What is missing?"}],
            "after_agent":[{"handler":"run_checks"},{"handler":"agent:critic"}]}},
        "critic":{"prompt":"Check"}}});
    let snapshot = crate::orchestration::records::canonical_digest(&definition);
    let (task, run) = rt.store.write(|db| {
        let task = db.add_local(
            &crate::settings::spec_from_text("Check interrupted hook")?,
            json!({"agent_workflow":{"version":1,"definition":definition,"digest":snapshot}}),
        )?;
        let task = db.test_transition(&task, "implement", "planned", Value::Null, Value::Null)?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    let key = "interrupted-fork";
    let job: Job = serde_json::from_value(
        json!({"key":key,"handler":"agent:critic","index":0,"asynchronous":true,
            "task_id":task.id,"revision":task.revision,"generation":task.generation,"snapshot":snapshot,
            "work_version":task.data.get("work_version"),"author":"author","run":run,"phase":task.phase,
            "event":"after_tool","source":"source","version":"1","status":"succeeded",
            "context":{"workflow_role":"author","session_id":"source","tool":"read","tool_call_id":"read-1"},
            "cwd":rt.root,"model":"fixture/test"}),
    )?;
    let identity = crate::orchestration::records::canonical_digest(&json!([task.id, key]));
    rt.store.set_meta(
        &format!("workflow:hook_agent:{identity}"),
        &json!({"key":key,"session_id":"child","orch_node_id":"gone","state":"running"}),
    )?;
    rt.store
        .set_meta(&job.pending(), &serde_json::to_value(&job)?)?;
    process(&rt, &job.pending())?;
    process(&rt, &job.pending())?;
    assert!(rt.store.meta(&job.pending())?.is_null());
    let results = rt.store.task_events(&task, "workflow_hook_result", 10)?;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["data"]["state"], "fault");
    assert_eq!(results[0]["data"]["agent_session_id"], "child");
    assert_eq!(
        rt.store
            .task_events(&task, "workflow_hook_agent_fault", 10)?
            .len(),
        1
    );
    assert!(rt.store.task_events(&task, "pi_session", 10)?.is_empty());
    Ok(())
}

fn process(rt: &Runtime, key: &str) -> Result<()> {
    let id = digest(&json!(key));
    let _lock = rt.store.lock(&id[..32])?;
    let pending = rt.store.meta(key)?;
    if pending.is_null() || rt.stopped() {
        return Ok(());
    }
    let mut job: Job = serde_json::from_value(pending)?;
    ensure!(
        job.pending() == key && job.asynchronous,
        "Invalid workflow job key"
    );
    let mut task = rt.store.get(&job.task_id)?;
    if task.source == "chat"
        || task.data["workspace_lifecycle"] != 2
        || task.data.get("agent_workflow").is_none()
    {
        return Ok(());
    }
    let started = Instant::now();
    let live = rt.store.read(|db| job.live(db, &task))?;
    if !live {
        task.revision = job.revision;
    }
    let interrupted = job.interrupted(rt, &task)?;
    let output = if !live {
        Err(StaleTask(task.id.clone()).into())
    } else if interrupted {
        Err(anyhow::anyhow!(
            "Prior agent hook failed or was interrupted. Not replayed."
        ))
    } else if job.sampling {
        // The previous process died after starting a possibly billable request.
        // Its completion is unknown. A hint can safely be dropped.
        Err(anyhow::anyhow!("Interrupted workflow sample"))
    } else {
        (|| -> Result<Value> {
            let definition = task_definition(&task)?;
            crate::workflow::validate_delivery(definition, task.mode, &rt.settings)?;
            if job.handler == "sample" {
                job.sampling = true;
                rt.store.write(|db| {
                    let current = db.get(&job.task_id)?;
                    ensure!(
                        !db.meta(key)?.is_null() && job.live(db, &current)?,
                        StaleTask(task.id.clone())
                    );
                    db.set_meta(key, &serde_json::to_value(&job)?)
                })?;
            }
            job.execute(rt, &task, definition, &job.path(rt))
        })()
    };
    job.finish(rt, &task, started, output)?;
    if job.handler == "sample" {
        let _ = fs::remove_file(job.path(rt));
    }
    Ok(())
}
