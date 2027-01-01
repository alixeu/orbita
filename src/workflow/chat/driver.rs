//! Drive ordinary chat with the same Pi session on every wake. An OS lock
//! serializes user input for a conversation, including recovery after a crash.
//! Sibling assistants can run concurrently. Only their short writes serialize.
use super::runs::{Run, acknowledge, begin, finish};
use super::*;
#[cfg(test)]
mod live_tests;
pub(super) mod stream;
#[cfg(test)]
mod tests;
use crate::workflow::tools;
use std::sync::atomic::{AtomicUsize, Ordering};

// A waiting caller lends its slot to the callee. Excess async work stays in
// the durable pending queue until a running Pi process settles. Never spawn
// an OS thread just to wait for capacity.
struct Budget {
    stream: Option<(String, ChatStream)>,
    spare: AtomicUsize,
    settings: Option<crate::settings::Settings>,
}

fn cancel_invitation(db: &Db<'_>, state: &Thread, user_input: bool) -> Result<()> {
    let task = state.task_id.as_deref().context("Missing invited task.")?;
    let source = db.get(task)?.data["call_id"].clone();
    let root = Thread::root(db, &state.owner)?;
    // Only the initial send owns queued siblings. Answering a
    // decision resumes one task, never another member's request.
    for child in root.children(db, true)? {
        if child.id == task
            || (!user_input && child.phase == "pending" && child.data["call_id"] == source)
        {
            root.cancel(
                db,
                &json!({"task_id":child.id,"reason":"Execution was interrupted."}),
            )?;
            calls::notify(db, &child.id, false)?;
        }
    }
    Ok(())
}

impl Budget {
    fn stopped(&self) -> bool {
        self.stream
            .as_ref()
            .is_some_and(|(_, s)| s.flag().load(Ordering::Acquire))
    }

    fn stream(&self, thread: &str, run: &Run) -> Option<ChatStream> {
        let (root, stream) = self.stream.as_ref()?;
        if let Some(member) = run.member.as_ref().filter(|m| m.direct) {
            Some(stream.assistant(thread, member))
        } else {
            (root == thread).then(|| stream.clone())
        }
    }

    fn load(repo: &Path) -> Result<Self> {
        let settings = rpc::settings(repo)?;
        let limit = settings
            .as_ref()
            .map(|s| s.scheduling.host_work_limit)
            .unwrap_or(crate::scheduling::Limits::default().host_work_limit);
        Ok(Self {
            stream: None,
            // A configured zero opts out of admission limits. The caller
            // already occupies one slot when admission is bounded.
            spare: AtomicUsize::new((limit as usize).checked_sub(1).unwrap_or(usize::MAX)),
            settings,
        })
    }
}

// Keep Pi execution and host acceptance separate. Project only the operator's
// plan and output sizes, never raw arguments, tool output or transport IDs.
fn work_tools(
    db: &Db<'_>,
    thread: &str,
    run: &str,
    completed: &Value,
    stream: Option<&ChatStream>,
) -> Result<Vec<Value>> {
    let mut receipts: Vec<Value> = db.column(
        "SELECT json_object('id',json_extract(data,'$.call_id'),'parent',json_extract(data,'$.parent_call_id'),
            'name',json_extract(data,'$.name'),
            'plan',CASE WHEN json_extract(data,'$.name')='update_plan' THEN json_extract(data,'$.result.plan') END) FROM events WHERE kind='chat_tool' AND run_id=?1
            AND json_extract(data,'$.thread_id')=?2 ORDER BY id", params![run,thread])?;
    // Children finish before the script. Group by parent even for interleaved scripts.
    let mut children = std::collections::HashMap::<&str, Vec<&Value>>::new();
    for child in crate::array_items(completed) {
        if let Some(id) = child["parent"].as_str() {
            children.entry(id).or_default().push(child);
        }
    }
    let mut rows = Vec::new();
    for call in crate::array_items(completed)
        .filter(|call| !call["parent"].is_string())
        .flat_map(|parent| {
            let nested = parent["id"]
                .as_str()
                .and_then(|id| children.remove(id))
                .unwrap_or_default();
            std::iter::once(parent).chain(nested)
        })
    {
        let receipt = receipts.iter().position(|r| {
            r["id"] == call["id"] && r["parent"] == call["parent"] && r["name"] == call["name"]
        });
        let receipt = receipt.map(|index| receipts.remove(index));
        let mut row = work_tool(call, receipt.as_ref());
        if let Some(bytes) = call["id"].as_str().and_then(|id| stream?.output_bytes(id)) {
            row["output_bytes"] = json!(bytes);
        }
        rows.push(row);
    }
    rows.extend(receipts.iter().map(|call| work_tool(call, Some(call))));
    Ok(rows)
}

fn display_tool_name(value: &Value) -> &str {
    value
        .as_str()
        .filter(|name| {
            crate::pi::NATIVE_TOOLS.contains(name)
                || crate::workflow::semantics::catalog()
                    .is_ok_and(|catalog| catalog.contains_key(*name))
        })
        .unwrap_or("tool")
}

fn work_tool(call: &Value, receipt: Option<&Value>) -> Value {
    let mut row = json!({"name":display_tool_name(&call["name"]),"status":call["status"],"nested":call["parent"].is_string(),"accepted":receipt.is_some()});
    if let Some(plan) = receipt.and_then(|r| r["plan"].as_array()) {
        row["plan"] = json!(plan);
    }
    row
}

fn validated_model(model: Option<&str>) -> Result<Option<&str>> {
    let model = model.map(str::trim);
    ensure!(
        model.is_none_or(|m| !m.is_empty()
            && !m.starts_with('-')
            && !m.chars().any(char::is_control)),
        "Invalid Pi model selector."
    );
    Ok(model)
}

fn reserve(counter: &AtomicUsize) -> bool {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
        .is_ok()
}

impl Chat {
    fn session(&self, thread: &str) -> PathBuf {
        session_path(&self.store.directory, thread)
    }

    fn invoke(
        &self,
        thread: &str,
        run: &Run,
        budget: &Budget,
        stream: Option<&ChatStream>,
    ) -> Result<Value> {
        let roles: Vec<_> = run.role_ids.iter().map(String::as_str).collect();
        let mut schemas = tools::chat_schemas_for(&roles);
        if let Some(member) = &run.member {
            schemas.retain(|schema| member.allows(schema["name"].as_str().unwrap()));
        }
        std::thread::scope(|scope| {
            let mut workers = vec![];
            let mut callback = |call: &Value| -> Result<Value> {
                let dispatch = self
                    .store
                    .write(|db| calls::dispatch(&self.repo, db, thread, &run.id, call));
                let mut dispatch = match dispatch {
                    Ok(value) => value,
                    Err(error) => {
                        // A rejected argument can be repaired in the same Pi turn.
                        // A superseded run must stop without executing more tools.
                        self.store.read(|db| Thread::for_run(db, thread, &run.id))?;
                        return Ok(json!({"error":crate::redact(&format!("{error:#}"))}));
                    }
                };
                if call["name"] == "task_cancel" {
                    for id in
                        crate::array_items(&dispatch.value["cancelled"]).filter_map(Value::as_str)
                    {
                        let task = self.store.get(id)?;
                        rpc::cancel(&self.session(string(&task.data, "thread_id")?));
                    }
                }
                if let Some(child) = dispatch.start {
                    if call["args"]["mode"] == "wait" {
                        self.assist(&child, true, budget)?;
                        return self.store.write(|db| {
                            calls::settle_wait(db, thread, &run.id, call, &dispatch.value)
                        });
                    }
                    // Only a newly committed delegation can end this turn. A
                    // replay returns the stored task snapshot without yielding.
                    if call["args"]["mode"] == "yield" {
                        dispatch.value["should_yield"] = json!(true);
                    }
                    if reserve(&budget.spare) {
                        workers.push(scope.spawn(move || {
                            let result = self.assist(&child, false, budget);
                            budget.spare.fetch_add(1, Ordering::Relaxed);
                            result
                        }));
                    }
                }
                Ok(dispatch.value)
            };
            let session = rpc::Session {
                file: &self.session(thread),
                expected_id: Some(thread),
                member: run.member.as_ref(),
            };
            let mut checkpoint = |accepted: bool| {
                if accepted {
                    self.store.write(|db| acknowledge(db, thread, run))
                } else {
                    self.store
                        .read(|db| Thread::for_run(db, thread, &run.id))
                        .map(drop)
                }
            };
            let model = run.model.as_deref();
            let result = if let Some(stream) = stream {
                rpc::run(
                    &self.repo,
                    session,
                    rpc::Policy::Chat(model, Some(stream)),
                    &run.prompt,
                    &schemas,
                    &mut callback,
                    &mut checkpoint,
                )
            } else {
                (self.invoke)(
                    &self.repo,
                    session,
                    model,
                    &run.prompt,
                    &schemas,
                    &mut callback,
                    &mut checkpoint,
                )
            };
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("Assistant panicked."))??;
            }
            result
        })
    }

    fn assist(&self, thread: &str, direct: bool, budget: &Budget) -> Result<()> {
        self.assistant_result(thread, self.drive(thread, direct, budget).map(drop))
    }

    fn assistant_result(&self, thread: &str, result: Result<()>) -> Result<()> {
        if let Err(error) = result {
            let phase = self.store.read(|db| {
                let state = Thread::load(db, thread)?;
                let phase = db
                    .get(state.task_id.as_deref().context("Missing delegation.")?)?
                    .phase;
                if phase == "cancelled" && state.member.is_some_and(|m| m.direct) {
                    bail!("Execution was interrupted.");
                }
                Ok(phase)
            })?;
            if !matches!(phase.as_str(), "failed" | "cancelled") {
                return Err(error);
            }
        }
        Ok(())
    }

    // Only descend through ownership edges. Reading or messaging a different
    // thread never makes it a dependency or permits a reverse wait.
    fn drive(&self, thread: &str, direct: bool, budget: &Budget) -> Result<Option<Value>> {
        let mut output = None;
        loop {
            let children = self.store.read(|db| {
                Thread::load(db, thread)?
                    .children(db, true)?
                    .iter()
                    .map(|child| Ok(string(&child.data, "thread_id")?.to_owned()))
                    .collect::<Result<Vec<String>>>()
            })?;
            for child in children {
                self.assist(&child, false, budget)?;
            }
            if budget.stopped()
                && self.store.write(|db| {
                    let state = Thread::load(db, thread)?;
                    if state.member.as_ref().is_some_and(|m| m.direct)
                        && state.decision.is_none()
                        && state.inbox.iter().any(|m| m["role"] != "workflow")
                    {
                        cancel_invitation(
                            db,
                            &state,
                            state.inbox.iter().any(|m| m["role"] == "user"),
                        )?;
                        return Ok(true);
                    }
                    Ok(false)
                })?
            {
                bail!("Execution was interrupted.");
            }
            let Some(run) = self.store.write(|db| {
                begin(
                    db,
                    thread,
                    budget.settings.as_ref(),
                    &self.session(thread),
                    direct,
                )
            })?
            else {
                break;
            };
            let stream = budget.stream(thread, &run);
            let stream = stream.as_ref();
            let (result, elapsed) = self.execute(thread, &run, budget, stream);
            let (settled, again) = self.settle(thread, &run, direct, stream, result, elapsed)?;
            output = Some(settled);
            if !again {
                break;
            }
        }
        Ok(output)
    }

    fn execute(
        &self,
        thread: &str,
        run: &Run,
        budget: &Budget,
        stream: Option<&ChatStream>,
    ) -> (Result<Value>, u128) {
        let started = std::time::Instant::now();
        let invited = run.member.as_ref().is_some_and(|m| m.direct);

        if let Some(stream) = stream {
            // A single foreground turn can span several Pi runs.
            stream.begin_run();
        }
        let result = if invited && stream.is_some_and(|s| s.flag().load(Ordering::Acquire)) {
            Err(anyhow::anyhow!("Execution was interrupted."))
        } else {
            self.invoke(thread, run, budget, stream)
        };
        let elapsed = started.elapsed().as_millis();
        (result, elapsed)
    }

    fn settle(
        &self,
        thread: &str,
        run: &Run,
        direct: bool,
        stream: Option<&ChatStream>,
        mut result: Result<Value>,
        elapsed: u128,
    ) -> Result<(Value, bool)> {
        let invited = run.member.as_ref().is_some_and(|m| m.direct);
        let mut receipt = None;
        let again = self.store.write(|db| {
            if let Ok(output) = &mut result {
                let tools = output
                    .as_object_mut()
                    .and_then(|object| object.remove("completed_tools"))
                    .unwrap_or_default();
                if crate::nonempty_text(&output["text"]).is_some() {
                    let state = Thread::for_run(db, thread, &run.id)?;
                    state.event(
                        db,
                        "chat_work",
                        json!({
                            "elapsed_ms":elapsed, "continued":!run.user_input,
                            "tools":work_tools(db,thread,&run.id,&tools,stream)?,
                            "progress":stream.map(ChatStream::progress).unwrap_or_default(),
                            "usage":output["usage"]
                        }),
                    )?;
                }
            }
            if let Err(error) = &result
                && let Some(stream) = stream
                && stream.flag().load(Ordering::Acquire)
                && error.root_cause().to_string() == "Execution was interrupted."
            {
                let text = stream.take_preview();
                if !text.trim().is_empty() {
                    Thread::for_run(db, thread, &run.id)?.event(
                        db,
                        "chat_interrupted",
                        json!({"role":"interrupted","run_id":run.id,"text":text}),
                    )?;
                }
                if invited {
                    let state = Thread::for_run(db, thread, &run.id)?;
                    cancel_invitation(db, &state, run.user_input)?;
                    receipt = Some(("cancelled".to_owned(), None));
                    return Ok(false);
                }
            }
            let again = finish(db, thread, &run.id, &result, direct)?;
            if invited && stream.is_some() {
                let state = Thread::load(db, thread)?;
                let task = db.get(state.task_id.as_deref().context("Missing invited task.")?)?;
                let text = task.data.get("result").and_then(|v| v["text"].as_str());
                receipt = Some((task.phase, text.map(str::to_owned)));
            }
            Ok(again)
        })?;
        if let (Some(stream), Some((phase, text))) = (stream, receipt) {
            stream.settled(phase, text.as_deref());
        }
        let mut settled = result?;
        settled["user_input"] = json!(run.user_input);
        Ok((settled, again))
    }

    // Only fresh invitations under the idle root lock qualify. They cannot
    // delegate or message peers, so the caller and all spare slots are free.
    // Recovery, answers and ordinary delegation still follow drive's ordering.
    fn invite_wave(&self, ids: &[(String, bool)], budget: &Budget) -> Result<()> {
        let (runs, stopped) = self.store.write(|db| {
            let mut runs = Vec::new();
            for (id, _) in ids {
                if budget.stopped() {
                    cancel_invitation(db, &Thread::load(db, id)?, false)?;
                    return Ok((runs, true));
                }
                if let Some(run) =
                    begin(db, id, budget.settings.as_ref(), &self.session(id), false)?
                {
                    runs.push((id, run));
                }
            }
            Ok((runs, false))
        })?;
        std::thread::scope(|scope| {
            let workers: Vec<_> = runs
                .iter()
                .map(|(id, run)| {
                    scope.spawn(move || {
                        let stream = budget.stream(id, run);
                        let stream = stream.as_ref();
                        let (result, elapsed) = self.execute(id, run, budget, stream);
                        // Journal replies as they settle, independently of recipient order.
                        let settled = self.settle(id, run, false, stream, result, elapsed);
                        self.assistant_result(id, settled.map(drop))
                    })
                })
                .collect();
            let mut outcome = Ok(());
            for worker in workers {
                outcome = outcome.and(
                    worker
                        .join()
                        .map_err(|_| anyhow::anyhow!("Assistant panicked."))?,
                );
            }
            outcome?;
            ensure!(!stopped, "Execution was interrupted.");
            Ok(())
        })
    }

    fn suggest(&self, thread: &str, output: &Value) -> Result<Value> {
        let model = string(output, "model")?;
        let sample = sample::sample_with_settings(
            rpc::settings(&self.repo)?.as_ref(),
            &self.session(thread),
            &self.repo,
            model,
            "Suggest one short follow-up question the current user is likely to ask, in their own language and tone. \
             Return an empty string if there is no clear follow-up. Never make decisions for the user or imitate a notification.",
        )?;
        self.store.write(|db| {
            let state = Thread::load(db, thread)?;
            ensure!(
                output["run_id"] == json!(state.last_run)
                    && state.decision.is_none()
                    && state.inbox.is_empty(),
                "Stale suggestion."
            );
            db.event(
                "chat_suggestion",
                json!({"thread_id":thread,"usage":sample["usage"]}),
                None,
                state.last_run.as_deref(),
            )?;
            Ok(sample["text"].clone())
        })
    }

    pub(super) fn invite(
        &self,
        thread: &str,
        model: Option<&str>,
        message: &str,
        recipients: &[String],
        expected: InvitationContext<'_>,
        stream: Option<ChatStream>,
    ) -> Result<Value> {
        ensure!(!message.trim().is_empty(), "Empty message.");
        ensure!(!recipients.is_empty(), "Select at least one recipient.");
        let model = validated_model(model)?;
        let _guard = self.store.lock(thread)?;
        let mut budget = Budget::load(&self.repo)?;
        budget.stream = stream.map(|s| (thread.to_owned(), s));
        let capacity = budget.spare.load(Ordering::Relaxed).saturating_add(1);
        let children = self.store.write(|db| {
            let mut root = Thread::root(db, thread)?;
            root.require_idle(db)?;
            let team = root.team.as_ref().context("Select a chat team first.")?;
            ensure!(
                team.digest == expected.team_digest,
                "Chat team changed. Refresh the team and review the recipients before sending."
            );
            let mut seen = std::collections::HashSet::new();
            let members = recipients
                .iter()
                .map(|role| {
                    ensure!(seen.insert(role), "Duplicate recipient {role:?}.");
                    let mut member = team
                        .roles
                        .iter()
                        .find(|m| m.id == *role)
                        .with_context(|| format!("Unknown chat recipient {role:?}."))?
                        .clone();
                    member.direct = true;
                    Ok(member)
                })
                .collect::<Result<Vec<_>>>()?;
            if let Some(model) = model {
                root.model = Some(model.to_owned());
                root.save(db)?;
            } else if members.iter().any(|member| member.model.is_none()) {
                ensure!(
                    root.model.as_deref() == expected.model,
                    "Chat model changed. Refresh the chat and review the model before sending."
                );
            }
            let exclusive: Vec<_> = members
                .iter()
                .filter(|member| {
                    // Direct RPC disables extensions and MCP. Code Mode uses the
                    // same frozen native catalog, including implicit defaults.
                    ["bash", "write", "edit"]
                        .iter()
                        .any(|tool| member.allows(tool))
                })
                .map(|member| member.id.clone())
                .collect();
            let source = id();
            root.event(
                db,
                "chat_message",
                json!({"message_id":source,"role":"user","text":message,"recipients":recipients,
                "shared_workspace_writers":exclusive, "invitation_capacity":capacity.min(members.len()),
                "recipient_names":members.iter().map(|m| &m.name).collect::<Vec<_>>()}),
            )?;
            let mut children = Vec::new();
            for member in members {
                let spec = json!({"role":member.id,"task":message});
                let writer = exclusive.contains(&member.id);
                let status = root.enqueue(&self.repo, db, &source, &spec, Some(member))?;
                children.push((string(&status, "thread_id")?.to_owned(), writer));
            }
            Ok(children)
        })?;
        for group in children.chunk_by(|a, b| !a.1 && !b.1) {
            for wave in group.chunks(capacity) {
                if let [(id, _)] = wave {
                    self.assist(id, false, &budget)?;
                } else {
                    self.invite_wave(wave, &budget)?;
                }
            }
        }
        self.projected_history(thread)
    }

    pub(super) fn turn(
        &self,
        thread: Option<&str>,
        model: Option<&str>,
        message: Option<&str>,
        response: Option<&Value>,
        suggest: bool,
    ) -> Result<Value> {
        self.turn_inner(thread, model, message, response, suggest, None)
    }

    pub(super) fn turn_inner(
        &self,
        thread: Option<&str>,
        model: Option<&str>,
        message: Option<&str>,
        response: Option<&Value>,
        suggest: bool,
        stream: Option<ChatStream>,
    ) -> Result<Value> {
        ensure!(
            response.is_none() || (thread.is_some() && message.is_none()),
            "An answer requires an existing thread and no message."
        );
        ensure!(
            message.is_none_or(|s| !s.trim().is_empty()),
            "Empty message."
        );
        let model = validated_model(model)?;
        let new = thread.is_none();
        let thread = thread.map(str::to_owned).unwrap_or_else(id);
        let thread = thread.as_str();
        let _guard = self.store.lock(thread)?;
        let wake = self.store.write(|db| {
            Thread::prepare_turn(&self.repo, db, thread, new, model, message, response)
        })?;
        let mut updates = Ok(Vec::new());
        if !new && self.store.meta(&format!("chat_handoff:{thread}"))? == true {
            updates = match handoff::updates_in(&self.repo, thread, &self.home) {
                Ok(changes) => Ok(self.record_updates(thread, changes, "update")?),
                Err(error) => Err(error),
            };
        }
        let stop = stream.as_ref().map(ChatStream::flag);
        let result = if wake {
            Budget::load(&self.repo)
                .and_then(|mut budget| {
                    budget.stream = stream.map(|stream| (thread.to_owned(), stream));
                    self.drive(thread, false, &budget)
                })
                .with_context(|| format!("Chat thread {thread} failed."))?
        } else {
            None
        };
        let mut output = self.projected_history(thread)?;
        match updates {
            Ok(fresh) if !fresh.is_empty() => output["workflow_updates"] = Value::Array(fresh),
            Err(error) => output["workflow_error"] = json!(crate::redact(&format!("{error:#}"))),
            _ => {}
        }
        let user_input = result
            .as_ref()
            .is_some_and(|value| value["user_input"] == true);
        if let Some(result) = result
            && result["waiting"] != true
        {
            for field in ["text", "usage", "session_id"] {
                output[field] = result[field].clone();
            }
        }
        if suggest
            && !stop.is_some_and(|flag| flag.load(Ordering::Acquire))
            && user_input
            && output["waiting"] != true
            && crate::nonempty_text(&output["text"]).is_some()
            && let Ok(hint) = self.suggest(thread, &output)
            && crate::nonempty_text(&hint).is_some()
        {
            output["suggestion"] = hint;
        }
        Ok(output)
    }
}
