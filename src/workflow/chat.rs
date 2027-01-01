//! Ordinary Pi sessions. No Runtime, task or workflow is needed to open a thread.
//! The queue's existing Store is kept outside the scheduler's project catalog.
//! Only independently delegated work has rows in `tasks`.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{decision, handoff, sample};
use crate::store::{Db, Store, Task, private_directory};
use crate::{id, now, string};

mod activity;
pub use activity::latest_messages;
mod calls;
mod driver;
pub use driver::stream::{ChatBatch, ChatControl, ChatOutcome, ChatStream, stream_pair};
pub(crate) mod rpc;
mod runs;
mod team;
use team::{Member, Team};
pub use team::{set_library_team, set_team};
mod todo;
pub use todo::{launch_todo_with_admission, todo_links};
#[cfg(test)]
mod task_scale;
#[cfg(test)]
mod tests;

/// Team and root model shown to the operator before sending an invitation.
#[derive(Clone, Copy, Debug)]
pub struct InvitationContext<'a> {
    pub team_digest: &'a str,
    /// The saved root selector, including None when the view had no selection.
    pub model: Option<&'a str>,
}

#[cfg(test)]
pub(super) fn check_pinned_chat(repo: &Path, home: &Path) -> Result<()> {
    let chat = Chat::open_in(repo, home)?;
    let mut thread: Option<String> = None;
    for step in ["chat", "resume"] {
        let result = chat.turn(
            thread.as_deref(),
            Some("fixture/critic"),
            Some(step),
            None,
            false,
        )?;
        assert_eq!(result["text"], "done");
        assert_eq!(result["plan"][0]["step"], step);
        assert!(result["usage"]["contextTokens"].is_u64());
        assert!(
            result["usage"]["contextWindow"]
                .as_u64()
                .is_some_and(|n| n > 0)
        );
        let session = string(&result, "thread_id")?;
        let reopened = source_history_in(repo, home, session, session)?;
        assert_eq!(reopened["usage"], result["usage"]);
        let index = crate::array_items(&reopened["messages"]).len() - 1;
        assert_eq!(
            reopened["work"][index.to_string()]["usage"],
            result["usage"]
        );
        assert_eq!(std::fs::read_to_string(repo.join("chat-write"))?, step);
        if let Some(id) = &thread {
            assert_eq!(result["session_id"], id.as_str());
        }
        thread = Some(session.to_owned());
    }
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Thread {
    thread_id: String,
    owner: String,
    model: Option<String>,
    task_id: Option<String>,
    team: Option<Team>,
    member: Option<Member>,
    active_run: Option<String>,
    active_generation: Option<i64>,
    last_run: Option<String>,
    plan: Vec<Value>,
    version: usize,
    decision: Option<Value>,
    inbox: Vec<Value>,
    result: Option<Value>,
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    let text = string(args, key)?;
    ensure!(!text.trim().is_empty(), "Missing {key}.");
    Ok(text)
}

fn page(args: &Value) -> Result<(i64, i64)> {
    let offset = args
        .get("offset")
        .map_or(Some(0), Value::as_i64)
        .filter(|n| *n >= 0)
        .context("Invalid offset.")?;
    let limit = args
        .get("limit")
        .map_or(Some(50), Value::as_i64)
        .filter(|n| (1..=100).contains(n))
        .context("Invalid limit.")?;
    Ok((offset, limit))
}

impl Thread {
    fn create(db: &Db<'_>, repo: &Path, session: String) -> Result<Self> {
        ensure!(crate::valid_id(&session), "Invalid Pi session ID.");
        ensure!(
            db.meta(&format!("chat_thread:{session}"))?.is_null(),
            "Chat thread already exists."
        );
        let file = session_path(db.directory, &session);
        rpc::create_session(repo, &file, &session)?;
        Ok(Self {
            owner: session.clone(),
            thread_id: session,
            ..Self::default()
        })
    }

    fn load(db: &Db<'_>, thread: &str) -> Result<Self> {
        ensure!(crate::valid_id(thread), "Invalid thread ID.");
        let value = db.meta(&format!("chat_thread:{thread}"))?;
        ensure!(value["thread_id"] == thread, "Unknown thread {thread}.");
        let state: Self = serde_json::from_value(value)?;
        state.check_identity(db)?;
        Ok(state)
    }

    fn root(db: &Db<'_>, id: &str) -> Result<Self> {
        let state = Self::load(db, id)?;
        ensure!(
            state.task_id.is_none() && state.owner == id,
            "Expected an ordinary source thread."
        );
        Ok(state)
    }

    fn for_run(db: &Db<'_>, id: &str, run: &str) -> Result<Self> {
        let thread = Self::load(db, id)?;
        thread.check_run(db, run)?;
        Ok(thread)
    }

    fn check_run(&self, db: &Db<'_>, run: &str) -> Result<()> {
        ensure!(
            self.active_run.as_deref() == Some(run),
            "Stale or cancelled chat run."
        );
        if let Some(task_id) = &self.task_id {
            let task = db.get(task_id)?;
            ensure!(
                task.source == "chat"
                    && string(&task.data, "thread_id")? == self.thread_id
                    && task.phase == "running"
                    && self.active_generation == Some(task.generation),
                "Stale assistant generation."
            );
        }
        Ok(())
    }

    fn save(&self, db: &Db<'_>) -> Result<()> {
        db.set_meta(
            &format!("chat_thread:{}", self.thread_id),
            &serde_json::to_value(self)?,
        )
    }

    fn event(&self, db: &Db<'_>, kind: &str, mut data: Value) -> Result<()> {
        data["thread_id"] = json!(self.thread_id);
        let task = self.task_id.as_deref().map(|id| db.get(id)).transpose()?;
        db.event(kind, data, task.as_ref(), self.active_run.as_deref())?;
        Ok(())
    }

    fn message(&mut self, db: &Db<'_>, role: &str, text: &str, mut extra: Value) -> Result<String> {
        let message_id = id();
        extra["message_id"] = json!(message_id);
        extra["role"] = json!(role);
        extra["text"] = json!(text);
        self.event(db, "chat_message", extra.clone())?;
        if role != "assistant" {
            self.inbox.push(extra);
        }
        Ok(message_id)
    }

    fn messages(
        &self,
        db: &Db<'_>,
        version: i64,
        message_id: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Value>> {
        db.column(
            "SELECT json_remove(data, '$.invitation_capacity', '$.shared_workspace_writers')
             FROM events WHERE kind='chat_message'
             AND json_extract(data,'$.thread_id')=?1 AND id<=?2
             AND (?3 IS NULL OR json_extract(data,'$.message_id')=?3)
             ORDER BY id LIMIT ?4 OFFSET ?5",
            params![self.thread_id, version, message_id, limit, offset],
        )
    }

    // Status and cancellation must not decode unrelated historical task bodies.
    fn child_states(&self, db: &Db<'_>) -> Result<Vec<(String, bool)>> {
        db.rows(
            "SELECT id, phase IN ('pending','running','waiting') FROM tasks
             WHERE source='chat' AND json_extract(data,'$.source_thread')=? ORDER BY rowid",
            [&self.thread_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    fn children(&self, db: &Db<'_>, unfinished: bool) -> Result<Vec<Task>> {
        db.rows(
            "SELECT * FROM tasks WHERE source='chat' AND json_extract(data,'$.source_thread')=?1
             AND (NOT ?2 OR phase IN ('pending','running','waiting')) ORDER BY rowid",
            params![self.thread_id, unfinished],
            Task::from_row,
        )
    }

    fn task_history(&self, db: &Db<'_>) -> Result<Vec<Value>> {
        let tasks = self.children(db, false)?;
        if tasks.is_empty() {
            return Ok(Vec::new());
        }
        // Read only the status columns for the next level, once even when
        // reopening an older inbox read-only. Preserve sibling insertion order.
        let sources = tasks
            .iter()
            .map(|task| string(&task.data, "thread_id"))
            .collect::<Result<Vec<_>>>()?;
        let mut states = std::collections::HashMap::<String, Vec<_>>::new();
        let mut query = db.prepare(
            "SELECT json_extract(data,'$.source_thread'), id, phase IN ('pending','running','waiting')
             FROM tasks WHERE source='chat'
             AND json_extract(data,'$.source_thread') IN (SELECT value FROM json_each(?))
             ORDER BY rowid",
        )?;
        let mut rows = query.query([json!(sources)])?;
        while let Some(row) = rows.next()? {
            states
                .entry(row.get(0)?)
                .or_default()
                .push((row.get(1)?, row.get(2)?));
        }
        tasks
            .iter()
            .map(|task| {
                calls::describe_with_states(db, self, task, |child| {
                    Ok(states.remove(&child.thread_id).unwrap_or_default())
                })
            })
            .collect()
    }

    fn has_active_children(&self, db: &Db<'_>) -> Result<bool> {
        Ok(self.child_states(db)?.iter().any(|&(_, active)| active))
    }

    fn related(&self, db: &Db<'_>, id: &str) -> Result<Self> {
        let target = Self::load(db, id)?;
        ensure!(
            target.owner == self.owner,
            "Thread outside this conversation."
        );
        Ok(target)
    }

    fn resolve(&self, db: &Db<'_>, id: &str) -> Result<Self> {
        let task;
        let target = match id {
            "root" => &self.owner,
            "parent" => {
                task = db.get(self.task_id.as_deref().context("No parent thread.")?)?;
                string(&task.data, "source_thread")?
            }
            _ => id,
        };
        self.related(db, target)
    }

    fn delegation_title(&self, db: &Db<'_>) -> Result<Option<String>> {
        let Some(id) = &self.task_id else {
            return Ok(None);
        };
        Ok(db.scalar(
            "SELECT json_extract(spec,'$.title') FROM tasks WHERE id=?",
            [id],
        )?)
    }

    fn list(&self, db: &Db<'_>, args: &Value) -> Result<Value> {
        let (offset, limit) = page(args)?;
        let mut matches = db.rows(
            "SELECT substr(key,length('chat_thread:')+1), json_extract(t.spec,'$.title')
             FROM metadata LEFT JOIN tasks t ON t.id=json_extract(value,'$.task_id')
                AND t.source='chat' AND json_extract(t.data,'$.thread_id')=json_extract(value,'$.thread_id')
             WHERE key GLOB 'chat_thread:*' AND json_extract(value,'$.owner')=?6
             AND (?1 IS NULL OR json_extract(value,'$.member.id')=?1)
             AND (?2 IS NULL OR json_extract(value,'$.task_id')=?2)
             AND (?3 IS NULL OR instr(key,?3)>0
                OR instr(lower(json_extract(t.spec,'$.title')),lower(?3))>0
                OR EXISTS (SELECT 1 FROM events WHERE kind='chat_message'
                AND json_extract(data,'$.thread_id')=json_extract(value,'$.thread_id')
                AND instr(lower(json_extract(data,'$.text')),lower(?3))>0))
             ORDER BY key LIMIT ?4 OFFSET ?5",
            params![
                args["role"].as_str(),
                args["task_id"].as_str(),
                args["query"].as_str(),
                limit + 1,
                offset,
                self.owner
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?;
        let next = (matches.len() > limit as usize).then(|| offset + limit);
        matches.truncate(limit as usize);
        let mut rows = Vec::with_capacity(matches.len());
        for (id, title) in matches {
            let other = self.related(db, &id)?;
            rows.push(json!({"thread_id":id,"task_id":other.task_id,"title":title,
                "role":other.member.map(|member|member.id),"model":other.model,"run_id":other.last_run}));
        }
        Ok(json!({"threads":rows,"next_offset":next}))
    }

    fn read(&self, db: &Db<'_>, args: &Value) -> Result<Value> {
        let other = self.resolve(db, text(args, "thread_id")?)?;
        let target = &other.thread_id;
        let view = text(args, "view")?;
        let mut response = json!({"thread_id":target,"view":view,"task_id":other.task_id,
            "title":other.delegation_title(db)?});
        match view {
            "messages" => {
                let (offset, limit) = page(args)?;
                let version: i64 = match args.get("version") {
                    Some(v) => v.as_i64().context("Invalid message version.")?,
                    None => db.scalar(
                        "SELECT coalesce(max(id),0) FROM events WHERE kind='chat_message'
                         AND json_extract(data,'$.thread_id')=?",
                        [target],
                    )?,
                };
                let mut rows =
                    other.messages(db, version, args["message_id"].as_str(), offset, limit + 1)?;
                ensure!(
                    args.get("message_id")
                        .is_none_or(|id| id.is_string() && !rows.is_empty()),
                    "Unknown message."
                );
                response["next_offset"] =
                    json!((rows.len() > limit as usize).then(|| offset + limit));
                rows.truncate(limit as usize);
                response["messages"] = Value::Array(rows);
                response["version"] = json!(version);
            }
            "todos" => {
                let version = args
                    .get("version")
                    .map_or(Some(other.version as u64), Value::as_u64)
                    .context("Invalid plan version.")?;
                response["version"] = json!(version);
                response["todos"] = if version == other.version as u64 {
                    Value::Array(todo::effective_plan(db, &other)?)
                } else {
                    db.scalar(
                        "SELECT json_extract(data,'$.result.plan') FROM events WHERE kind='chat_tool'
                         AND json_extract(data,'$.thread_id')=? AND json_extract(data,'$.name')='update_plan'
                         AND json_extract(data,'$.result.version')=? LIMIT 1",
                        params![target, version],
                    ).context("Unknown plan version.")?
                };
            }
            "result" => {
                let result = if let Some(version) = args.get("version") {
                    let run = version.as_str().context("Invalid result version.")?;
                    let text: String = db
                        .scalar(
                            "SELECT json_extract(data,'$.text') FROM events
                        WHERE kind='chat_message' AND json_extract(data,'$.thread_id')=?
                        AND json_extract(data,'$.role')='assistant' AND run_id=? LIMIT 1",
                            params![target, run],
                        )
                        .context("Unknown result version.")?;
                    json!({"run_id":run,"text":text})
                } else {
                    other.result.unwrap_or_default()
                };
                response["version"] = result["run_id"].clone();
                response["result"] = result;
            }
            _ => bail!("Unknown thread view."),
        }
        Ok(response)
    }

    fn send(&self, db: &Db<'_>, args: &Value) -> Result<Value> {
        let mut recipient = self.resolve(db, text(args, "to")?)?;
        ensure!(
            recipient.thread_id != self.thread_id,
            "Cannot send to yourself."
        );
        if let Some(id) = recipient.task_id.as_deref() {
            let task = db.get(id)?;
            ensure!(task.phase != "cancelled", "Task cancelled.");
            if matches!(task.phase.as_str(), "completed" | "failed") {
                ensure!(
                    string(&task.data, "source_thread")? == self.thread_id,
                    "Only the delegator may reopen this task."
                );
                db.execute(
                    "UPDATE tasks SET phase='pending',generation=generation+1,revision=revision+1,
                    data=json_remove(data,'$.result','$.reason') WHERE id=?",
                    [id],
                )?;
                recipient.result = None;
            }
        }
        let message_id = recipient.message(
            db,
            "agent",
            text(args, "message")?,
            json!({"from":self.thread_id, "source_run":self.active_run, "reply_to":args["reply_to"],
                "references":args["references"],"result_ref":args["result_ref"]}),
        )?;
        recipient.save(db)?;
        Ok(json!({"message_id":message_id,"to":recipient.thread_id,"delivery":"queued"}))
    }

    fn delegate(&self, repo: &Path, db: &Db<'_>, call_id: &str, args: &Value) -> Result<Value> {
        let brief = text(args, "task")?;
        if args.get("title").is_some() {
            let title = text(args, "title")?;
            ensure!(
                title.chars().count() <= 80
                    && !title
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
                "Expected a single-line title of at most 80 characters."
            );
        }
        let member = if args.get("role").is_some() {
            let role = text(args, "role")?;
            Some(
                self.team
                    .as_ref()
                    .and_then(|team| team.roles.iter().find(|m| m.id == role))
                    .context("Role unavailable in this chat. Omit role for a general assistant.")?
                    .clone(),
            )
        } else {
            None
        };
        ensure!(
            args.as_object()
                .context("Expected delegation arguments.")?
                .keys()
                .all(|key| matches!(
                    key.as_str(),
                    "task" | "title" | "mode" | "role" | "references"
                )),
            "Unknown delegation field. Use references instead of pass_context."
        );
        ensure!(
            args.get("mode")
                .is_none_or(|mode| mode == "async" || mode == "wait" || mode == "yield"),
            "Expected mode async, wait or yield."
        );
        // Keep the caller's exact arguments for replay. The child needs a
        // qualified locator because its own session has a different ID.
        let mut spec = args.clone();
        if let Some(refs) = spec.get_mut("references") {
            for reference in refs.as_array_mut().context("Expected references array.")? {
                ensure!(
                    reference
                        .as_object()
                        .context("Expected a message reference.")?
                        .keys()
                        .all(|key| matches!(key.as_str(), "thread_id" | "message_id")),
                    "Unexpected field in message reference."
                );
                if reference.get("thread_id").is_none() && reference.get("message_id").is_some() {
                    reference["thread_id"] = json!(self.thread_id);
                }
                let target = text(reference, "thread_id")?;
                self.related(db, target)?;
                if let Some(message) = reference.get("message_id") {
                    let known = db.scalar::<bool>(
                        "SELECT EXISTS(SELECT 1 FROM events WHERE kind='chat_message'
                         AND json_extract(data,'$.thread_id')=? AND json_extract(data,'$.message_id')=?)",
                        params![target, message.as_str().context("Expected message ID.")?],
                    )?;
                    ensure!(known, "Unknown message reference.");
                }
            }
        }
        // Repeating an ancestor's exact brief and references cannot make progress.
        // Independent siblings may still investigate the same question in parallel.
        let mut ancestor = self.task_id.clone();
        while let Some(id) = ancestor {
            let task = db.get(&id)?;
            ensure!(
                string(&task.spec, "task")?.trim() != brief.trim()
                    || crate::array_items(&task.spec["references"]).as_slice()
                        != crate::array_items(&spec["references"]).as_slice(),
                "Recursive delegation repeats an ancestor's brief and references."
            );
            ancestor = task.parent_id;
        }
        self.enqueue(repo, db, call_id, &spec, member)
    }

    fn enqueue(
        &self,
        repo: &Path,
        db: &Db<'_>,
        call_id: &str,
        spec: &Value,
        member: Option<Member>,
    ) -> Result<Value> {
        let brief = text(spec, "task")?;
        let task = id();
        let mut child = Thread {
            owner: self.owner.clone(),
            model: member
                .as_ref()
                .and_then(|role| role.model.clone())
                .or_else(|| self.model.clone()),
            task_id: Some(task.clone()),
            member,
            ..Thread::create(db, repo, id())?
        };
        let mut data = json!({"source_thread":self.thread_id,"source_run":self.active_run,"call_id":call_id,"thread_id":child.thread_id});
        if let Some(member) = &child.member {
            data["member_digest"] = json!(member.digest());
        }
        db.execute(
            "INSERT INTO tasks(id,spec,source,parent_id,revision,generation,phase,ready_at,data,created_at)
             VALUES(?1,?2,'chat',?3,1,1,'pending',?4,?5,?4)",
            params![task, spec, self.task_id, now(), data],
        )?;
        child.message(
            db,
            "task",
            brief,
            json!({"references":spec["references"],"source_thread":self.thread_id}),
        )?;
        child.save(db)?;
        calls::status(db, self, &task)
    }

    fn cancel(&self, db: &Db<'_>, args: &Value) -> Result<Value> {
        let task = db.get(text(args, "task_id")?)?;
        let reason = text(args, "reason")?;
        let mut ancestor = &task;
        let mut parent;
        while ancestor.data["source_thread"] != self.thread_id {
            parent = db.get(
                ancestor
                    .parent_id
                    .as_deref()
                    .context("Can only cancel your own descendants.")?,
            )?;
            ancestor = &parent;
        }
        let tasks = db.rows(
            "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION
             SELECT t.id FROM tasks t JOIN tree ON t.parent_id=tree.id)
             SELECT * FROM tasks WHERE id IN tree AND source='chat' AND phase IN ('pending','running','waiting')",
            [&task.id],
            Task::from_row,
        )?;
        let mut cancelled = vec![];
        for task in tasks {
            let mut child = self.related(db, string(&task.data, "thread_id")?)?;
            child.event(db, "chat_cancelled", json!({"reason":reason}))?;
            if child.active_run.is_some() {
                child.event(
                    db,
                    "chat_run_finished",
                    json!({"status":"cancelled","reason":reason}),
                )?;
            }
            child.active_run = None;
            child.active_generation = None;
            child.decision = None;
            child.inbox.clear();
            child.save(db)?;
            db.execute(
                "UPDATE tasks SET phase='cancelled',generation=generation+1,data=json_set(data,'$.reason',?) WHERE id=?",
                params![reason, task.id],
            )?;
            cancelled.push(task.id);
        }
        // The cancelling caller gets its own receipt. If a higher ancestor
        // cancelled this branch, wake only the surviving immediate parent.
        let mut result = if cancelled.contains(&task.id)
            && string(&task.data, "source_thread")? != self.thread_id
        {
            calls::notify(db, &task.id, false)?
        } else {
            calls::status(db, self, &task.id)?
        };
        result["cancelled"] = json!(cancelled);
        Ok(result)
    }
}

/// Recognize only the generated first line of a linked workflow brief.
/// A matching string typed into an ordinary chat is still user text.
pub fn workflow_reply_quote<'a>(
    thread: &str,
    handoff: bool,
    text: &'a str,
) -> Option<(&'a str, &'a str)> {
    if !handoff {
        return None;
    }
    let (heading, body) = text.split_once('\n')?;
    let (source, message) = heading
        .strip_prefix("# Quoted reply · ")?
        .split_once(" · ")?;
    (source == thread && crate::valid_id(message) && !body.trim().is_empty())
        .then_some((message, body))
}

/// Read the selected ordinary chat or one of its assistants without waking Pi,
/// recovering interrupted runs or creating a store.
pub fn source_history(repo: &Path, root: &str, source: &str) -> Result<Value> {
    source_history_in(repo, &crate::state::home()?, root, source)
}

fn source_history_in(repo: &Path, home: &Path, root: &str, source: &str) -> Result<Value> {
    let (repo, store) = existing_chat_store(repo, home)?;
    if source != root {
        return store.read(|db| {
            let assistant = Thread::root(db, root)?.related(db, source)?;
            display_history(db, assistant)
        });
    }
    let snapshot = store.read(|db| root_snapshot(db, root))?;
    Ok(project_history(&repo, home, root, snapshot))
}

fn root_snapshot(db: &Db<'_>, root: &str) -> Result<(Value, bool)> {
    let view = history(db, root)?;
    Ok((view, db.meta(&format!("chat_handoff:{root}"))? == true))
}

// Read the project only after the chat transaction closes. A failed queue
// refresh must not turn a committed team edit or delivered message into a retry.
fn project_history(
    repo: &Path,
    home: &Path,
    root: &str,
    (mut view, linked): (Value, bool),
) -> Value {
    if !linked {
        return view;
    }
    let updates = match handoff::updates_in(repo, root, home) {
        Ok(updates) => updates,
        Err(error) => {
            view["workflow_error"] = json!(crate::redact(&format!("{error:#}")));
            Vec::new()
        }
    };
    let phases: std::collections::HashMap<_, _> = updates
        .iter()
        .filter_map(|update| Some((update["task_id"].as_str()?, update["phase"].as_str()?)))
        .collect();
    for link in view["related_workflows"].as_array_mut().unwrap() {
        link["phase"] = json!(link["task_id"].as_str().and_then(|id| phases.get(id)));
    }
    for update in updates {
        let item = &update["todo"];
        if update["phase"] == "done"
            && let Some(index) = item["index"].as_u64()
            && view["todo_boundaries"][index as usize] == item["boundary"]
            && let Some(row) = view["plan"].get_mut(index as usize)
            && row["step"] == item["step"]
        {
            row["status"] = json!("completed");
        }
    }
    view
}

pub(crate) fn history(db: &Db<'_>, thread_id: &str) -> Result<Value> {
    display_history(db, Thread::root(db, thread_id)?)
}

fn report_receipt(task: &str, parent: &str, source: &str, run: &str) -> Value {
    json!({"task_id":task,"thread_id":source,"source_thread":parent,
        "status":"completed","result":{"run_id":run}})
}

fn restore_reports(db: &Db<'_>, parent: &str, messages: &mut [(Value, i64)]) -> Result<()> {
    use std::collections::{HashMap, HashSet};

    // An independent report already owns this run, even if Pi consumed
    // identical progress before the assistant finished.
    let mut claimed: HashSet<_> = messages
        .iter()
        .filter_map(|(m, _)| m["task"]["result"]["run_id"].as_str())
        .collect();
    let mut seen = HashSet::new();
    let mut reports = HashMap::new();
    for (index, (message, event)) in messages.iter().enumerate().rev() {
        if message["role"] != "agent" {
            continue;
        }
        let Some(run) = message["source_run"].as_str() else {
            continue;
        };
        let from = string(message, "from")?;
        let id = string(message, "message_id")?;
        let text = string(message, "text")?;
        let latest = seen.insert((from, run, text));
        let key = format!("chat_report:{parent}:{from}:{run}:{id}");
        // Only an absent row is a legacy or unpromoted delivery. JSON null is corrupt.
        let Some(receipt) = db
            .scalar::<Value>("SELECT value FROM metadata WHERE key=?", [key])
            .optional()?
        else {
            continue;
        };
        let task = string(&receipt, "task_id")?;
        ensure!(
            latest && claimed.insert(run) && receipt == report_receipt(task, parent, from, run),
            "Mismatched or reused chat report."
        );
        reports
            .entry(task.to_owned())
            .or_insert_with(HashMap::new)
            .insert(run, (index, *event, from, text, receipt));
    }
    if reports.is_empty() {
        return Ok(());
    }

    // Reopening replaces the task result. Read each task's journal once
    // through task_events, checking the original reply and event order.
    let mut query = db.prepare(
        "SELECT e.run_id, json_extract(t.data,'$.thread_id'),
            min(e.id) FILTER (WHERE e.kind='chat_run_started') AS started,
            min(e.id) FILTER (WHERE e.kind='chat_message') AS reply,
            min(e.id) FILTER (WHERE e.kind='chat_run_finished'
                AND json_extract(e.data,'$.status')='completed') AS finished,
            max(json_extract(e.data,'$.text')) FILTER (WHERE e.kind='chat_message')
         FROM tasks t JOIN events e ON e.task_id=t.id
         WHERE t.id=?1 AND t.source='chat' AND json_extract(t.data,'$.source_thread')=?2
           AND json_extract(e.data,'$.thread_id')=json_extract(t.data,'$.thread_id')
           AND (e.kind IN ('chat_run_started','chat_run_finished')
             OR (e.kind='chat_message' AND json_extract(e.data,'$.role')='assistant'
                 AND json_extract(e.data,'$.run_id')=e.run_id))
         GROUP BY e.run_id, e.revision
         HAVING count(*)=3 AND started < reply AND reply < finished",
    )?;
    let mut verified = Vec::new();
    for (task, mut runs) in reports {
        let mut rows = query.query(params![task, parent])?;
        while let Some(row) = rows.next()? {
            let run = row.get_ref(0)?.as_str()?;
            if let Some((index, event, from, text, receipt)) = runs.remove(run) {
                ensure!(
                    row.get_ref(1)?.as_str()? == from
                        && row.get::<_, i64>(2)? < event
                        && event < row.get::<_, i64>(3)?
                        && row.get_ref(5)?.as_str()? == text,
                    "Mismatched chat report delivery."
                );
                verified.push((index, receipt));
            }
        }
        ensure!(runs.is_empty(), "Missing chat report completion.");
    }
    for (index, receipt) in verified {
        messages[index].0["task"] = receipt;
    }
    Ok(())
}

fn display_history(db: &Db<'_>, thread: Thread) -> Result<Value> {
    let thread_id = thread.thread_id.as_str();
    // Interrupted previews belong only in display history. Keep them out of
    // the inbox, Pi session, and message queries available to agents.
    let mut messages = db.rows(
        // Merge the two partial indexes in journal order.
        "SELECT data,id FROM events WHERE kind='chat_message' AND json_extract(data,'$.thread_id')=?1
         UNION ALL
         SELECT data,id FROM events WHERE kind='chat_interrupted' AND json_extract(data,'$.thread_id')=?1
         ORDER BY id",
        [thread_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    restore_reports(db, thread_id, &mut messages)?;
    let messages: Vec<Value> = messages.into_iter().map(|(message, _)| message).collect();
    // A run can settle without a reply (for example, at a decision). Its
    // confirmed settings and usage still belong to that run, not the previous reply.
    let runs: Vec<(String, Value, Option<Value>)> = db.rows(
        "SELECT f.run_id, f.data, w.data FROM events f LEFT JOIN events w
            ON w.kind='chat_work' AND w.run_id=f.run_id AND json_extract(w.data,'$.thread_id')=?1
         WHERE f.kind='chat_run_finished' AND json_extract(f.data,'$.thread_id')=?1
            AND json_extract(f.data,'$.status')='completed'",
        [thread_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let mut by_run = std::collections::HashMap::new();
    let mut last = Value::Null;
    for (run, receipt, work) in runs {
        if thread.last_run.as_ref() == Some(&run) {
            last = receipt.clone();
        }
        if let Some(mut work) = work {
            work["run_id"] = json!(run);
            work["model"] = receipt["model"].clone();
            work["thinking"] = receipt["thinking"].clone();
            by_run.insert(run, work);
        }
    }
    let work = messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| {
            if message["role"] != "assistant" {
                return None;
            }
            Some((
                index.to_string(),
                by_run.remove(message["run_id"].as_str()?)?,
            ))
        })
        .collect::<serde_json::Map<_, _>>();
    let mut output = json!({"thread_id":thread_id,"session_id":thread_id,"model":thread.model,
        "run_id":thread.last_run,"reported_model":last["model"],"thinking":last["thinking"],
        "usage":last["usage"],
        "todo_boundaries":todo::boundaries(db, &thread)?,
        "plan":todo::effective_plan(db, &thread)?,"version":thread.version});
    output["work"] = Value::Object(work);
    if let Some(id) = &thread.task_id {
        output["task_id"] = json!(id);
        output["title"] = json!(thread.delegation_title(db)?);
        output["messages"] = Value::Array(messages);
        return Ok(output);
    }
    let tasks = thread.task_history(db)?;
    // Check each candidate against its delegation before exposing a pending
    // decision, including those from grandchildren.
    let pending: Vec<String> = db.column(
        "SELECT substr(key,length('chat_thread:')+1) FROM metadata
         WHERE key GLOB 'chat_thread:*' AND json_extract(value,'$.owner')=?1
         AND json_extract(value,'$.decision') IS NOT NULL ORDER BY rowid",
        [thread_id],
    )?;
    let mut decisions = Vec::with_capacity(pending.len());
    for id in pending {
        let source = thread.related(db, &id)?;
        let request = source.decision.context("Missing chat decision.")?;
        ensure!(
            request["thread_id"] == id
                && request["task_id"] == json!(source.task_id)
                && request["run_id"] == json!(source.last_run),
            "Stale decision source."
        );
        decisions.push(request);
    }
    // workflow_updates contains only this turn's changes. Rebuild the navigation
    // links from host receipts so previous attempts survive refresh and retry.
    let mut seen = std::collections::HashSet::new();
    let related: Vec<_> = messages
        .iter()
        .rev()
        .filter(|message| message["role"] == "workflow")
        .filter_map(|message| message.get("update").or_else(|| message.get("task")))
        .filter(|receipt| receipt["source_thread"] == thread_id)
        .filter_map(|receipt| {
            let id = receipt["task_id"].as_str()?;
            seen.insert(id).then(|| {
                json!({
                    "task_id": id, "workflow": receipt["workflow"], "phase": receipt["phase"]
                })
            })
        })
        .collect();
    output["messages"] = Value::Array(messages);
    output["team"] = json!(thread.team.as_ref().map(Team::summary));
    output["related_workflows"] = Value::Array(related);
    output["tasks"] = Value::Array(tasks);
    if let Some(request) = decisions.first() {
        output["waiting"] = json!(true);
        output["decision"] = request.clone();
        output["request_id"] = request["request_id"].clone();
        output["questions"] = request["questions"].clone();
        output["decisions"] = json!(decisions);
    }
    Ok(output)
}

fn session_path(directory: &Path, thread: &str) -> PathBuf {
    directory.join("sessions").join(format!("{thread}.jsonl"))
}

type Invoke = fn(
    &Path,
    rpc::Session<'_>,
    Option<&str>,
    &str,
    &[Value],
    &mut dyn FnMut(&Value) -> Result<Value>,
    &mut dyn FnMut(bool) -> Result<()>,
) -> Result<Value>;

struct Chat {
    repo: PathBuf,
    home: PathBuf,
    store: Store,
    invoke: Invoke,
}

fn chat_paths(repo: &Path, home: &Path) -> Result<(PathBuf, PathBuf)> {
    let repo = repo.canonicalize()?;
    ensure!(repo.is_dir(), "Expected a project directory.");
    let key = crate::settings::digest(&json!(repo.to_str().context("Invalid project path")?));
    Ok((repo, home.join("chats").join(key)))
}

fn existing_chat_store(repo: &Path, home: &Path) -> Result<(PathBuf, Store)> {
    let (repo, directory) = chat_paths(repo, home)?;
    ensure!(
        directory.canonicalize()? == directory,
        "Invalid source chat store."
    );
    Ok((repo, Store::at(&directory)))
}

impl Chat {
    fn open(repo: &Path) -> Result<Self> {
        Self::open_in(repo, &crate::state::home()?)
    }

    fn open_in(repo: &Path, home: &Path) -> Result<Self> {
        let (repo, directory) = chat_paths(repo, home)?;
        let store = Store::open_inbox(&directory)?;
        private_directory(&store.directory.join("sessions"))?;
        Ok(Self {
            repo,
            home: home.to_owned(),
            store,
            invoke: rpc::run_chat,
        })
    }

    fn projected_history(&self, thread: &str) -> Result<Value> {
        let snapshot = self.store.read(|db| root_snapshot(db, thread))?;
        Ok(project_history(&self.repo, &self.home, thread, snapshot))
    }

    fn record_updates(&self, thread: &str, updates: Vec<Value>, field: &str) -> Result<Vec<Value>> {
        self.store.write(|db| {
            let mut state = Thread::root(db, thread)?;
            let mut fresh = vec![];
            for update in updates {
                let key = format!("chat_update:{thread}:{}", crate::settings::digest(&update));
                if db.meta(&key)?.is_null() {
                    state.message(db, "workflow", &update.to_string(), json!({(field):update}))?;
                    db.set_meta(&key, &json!(true))?;
                    fresh.push(update);
                }
            }
            if !fresh.is_empty() {
                state.save(db)?;
            }
            Ok(fresh)
        })
    }
}

/// Start a fresh conversation or resume the specified ordinary thread.
/// With no message or answer, recover pending work and return the history.
pub fn turn(
    repo: &Path,
    thread: Option<&str>,
    model: Option<&str>,
    message: Option<&str>,
    answer: Option<&Value>,
    suggest: bool,
) -> Result<Value> {
    Chat::open(repo)?.turn(thread, model, message, answer, suggest)
}

/// Hand off a brief to a separate workflow while retaining its source history.
pub fn launch(repo: &Path, thread: &str, brief: &str, path: &Path) -> Result<Value> {
    launch_with_publication(repo, thread, brief, path, false)
}

/// Bind the handoff to the same explicit publication contract as a local launch.
pub fn launch_with_publication(
    repo: &Path,
    thread: &str,
    brief: &str,
    path: &Path,
    require_publication: bool,
) -> Result<Value> {
    launch_with_admission(repo, thread, brief, path, require_publication, |_| Ok(()))
        .map(|(_, receipt)| receipt)
}

/// Check the admitting runtime before recording the handoff. Return that same
/// runtime so callers can read the task without resolving the project again.
pub fn launch_with_admission<'a>(
    repo: &Path,
    thread: &str,
    brief: &str,
    path: impl Into<handoff::Selection<'a>>,
    require_publication: bool,
    check: impl FnOnce(&crate::Runtime) -> Result<()>,
) -> Result<(crate::Runtime, Value)> {
    ensure!(!brief.trim().is_empty(), "Empty workflow brief.");
    let home = crate::state::home()?;
    let chat = Chat::open_in(repo, &home)?;
    let _guard = chat.store.lock(thread)?;
    let path = path.into();
    let (rt, task) = handoff::launch(
        &chat.repo,
        thread,
        brief,
        path,
        require_publication,
        &home,
        |rt| {
            check(rt)?;
            chat.store.write(|db| {
                let state = Thread::root(db, thread)?;
                db.set_meta(&format!("chat_handoff:{thread}"), &json!(true))?;
                state.event(
                    db,
                    "chat_message",
                    json!({"role":"user","message_id":id(),"text":brief,"workflow":path.path}),
                )
            })
        },
    )?;
    chat.record_updates(thread, vec![task.clone()], "task")?;
    Ok((
        rt,
        json!({"thread_id":thread,"workflow":task,"task_id":task["task_id"]}),
    ))
}
