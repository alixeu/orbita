//! An explicit handoff creates an independent local root. The source chat owns
//! notification deduplication. Reading an update must never register a project,
//! prepare a worktree, consume a decision or reload a workflow from disk.

use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{chat, config, decision, publication, validated_delivery_mode};
use crate::progress::task_progress;
use crate::store::{Db, Store, Task, TaskMode, damaged_row, is_database_error};
use crate::{Runtime, state, string, workspace};

#[derive(Clone, Copy)]
pub(super) enum Intent<'a> {
    Legacy,
    Request(&'a str),
    Todo(&'a Value),
}

impl Runtime {
    /// Retry one confirmed launch without merging independent confirmations.
    pub fn start_workflow_request(
        &self,
        path: &Path,
        brief: &str,
        require_publication: bool,
        request_id: &str,
    ) -> Result<Task> {
        ensure!(!request_id.trim().is_empty(), "Empty workflow request ID.");
        self.enqueue_workflow(
            path,
            brief,
            require_publication,
            None,
            Intent::Request(request_id),
        )
    }
    /// Freeze the selected workflow and start or reuse an independent local root.
    pub fn start_workflow(
        &self,
        path: &Path,
        brief: &str,
        require_publication: bool,
    ) -> Result<Task> {
        self.enqueue_workflow(path, brief, require_publication, None, Intent::Legacy)
    }

    /// Resolve prompts and check project admission without creating a task or workspace.
    pub fn preflight_workflow(&self, path: &Path, require_publication: bool) -> Result<Value> {
        self.freeze_workflow(path, require_publication)
            .map(|(snapshot, _)| snapshot)
    }

    /// A host trigger must resolve both its definition and prompts inside this project.
    pub(crate) fn preflight_bound_workflow(&self, path: &Path) -> Result<Value> {
        let snapshot = config::load_bound(path, &self.root)?;
        self.check_workflow_admission(path, &snapshot["definition"], false)?;
        Ok(snapshot)
    }

    pub(super) fn freeze_workflow(
        &self,
        path: &Path,
        require_publication: bool,
    ) -> Result<(Value, TaskMode)> {
        let snapshot = config::load(path)?;
        let mode =
            self.check_workflow_admission(path, &snapshot["definition"], require_publication)?;
        Ok((snapshot, mode))
    }

    fn check_workflow_admission(
        &self,
        path: &Path,
        definition: &Value,
        require_publication: bool,
    ) -> Result<TaskMode> {
        let current = crate::settings::Settings::load(&self.root, &self.store.directory)?;
        ensure!(
            current.policy == self.settings.policy,
            "Project policy changed. Reopen the project."
        );
        let mode = validated_delivery_mode(definition, &self.settings)
            .with_context(|| format!("无法启动工作流 {}", path.display()))?;
        if require_publication {
            ensure!(
                definition["outcome"] != "reply",
                "A reply cannot require publication."
            );
            // Editor settings are outside the runtime policy digest. Recheck the
            // validated destination before accepting a required publication.
            ensure!(
                self.settings.github_editor.enabled && current.github_editor.enabled,
                "Required publication needs github_editor.enabled = true."
            );
            ensure!(
                publication::destination(&self.settings) == publication::destination(&current),
                "GitHub Editor destination changed. Reopen the project."
            );
            ensure!(
                crate::github_editor::definition_sync_configured(definition),
                "Required publication needs a github_sync hook."
            );
        }
        Ok(mode)
    }

    fn enqueue_workflow(
        &self,
        path: &Path,
        brief: &str,
        require_publication: bool,
        source: Option<(&str, &str)>,
        intent: Intent<'_>,
    ) -> Result<Task> {
        let (snapshot, mode) = self.freeze_workflow(path, require_publication)?;
        let spec = mode.spec_from_text(brief)?;
        let source_thread = source.map(|(thread, _)| thread);
        let binding = source.map(|(thread, dir)| {
            json!({
                "project_id": self.project_id, "source_thread": thread, "source_dir": dir,
            })
        });
        // Serialize retries with admission, including the source and delivery contract.
        let identity = match intent {
            Intent::Legacy => None,
            Intent::Request(id) => Some(json!(["request", self.project_id, id])),
            Intent::Todo(item) => Some(json!(["todo", binding, item])),
        };
        let key = identity.map(|v| format!("workflow_request:{}", crate::settings::digest(&v)));
        let contract =
            crate::settings::digest(&json!([brief, snapshot, require_publication, binding]));
        let (task, created) = self.store.write(|db| {
            if let Some(key) = &key {
                let receipt = db.meta(key)?;
                if !receipt.is_null() {
                    let task = db.get(string(&receipt, "task_id")?)?;
                    let original = db.meta(&format!("workflow_intent:{}", task.id))?;
                    ensure!(
                        task.source == "local"
                            && task.parent_id.is_none()
                            && original["key"] == key.as_str()
                            && original["contract"] == receipt["contract"]
                            && task.data["workflow_source_thread"].as_str() == source_thread,
                        "Invalid workflow request binding."
                    );
                    if let Some(binding) = &binding {
                        ensure!(
                            source_binding(db, &task.id)? == *binding,
                            "Workflow source changed."
                        );
                    }
                    if let Intent::Todo(item) = intent {
                        ensure!(
                            original["todo"] == *item && original["contract"].is_string(),
                            "Invalid todo binding."
                        );
                    }
                    let retry = matches!(intent, Intent::Todo(_))
                        && matches!(task.phase.as_str(), "cancelled" | "failed" | "blocked");
                    if retry {
                        if let Some(hold) = todo_retry_hold(db, &task)? {
                            let reason = match hold {
                                RetryHold::UnconfirmedExit => "执行者尚未确认退出",
                                RetryHold::Decision => "仍有问题等待答复或决定",
                                RetryHold::Unavailable => "原任务记录损坏",
                            };
                            anyhow::bail!("{reason}，暂不能重新派单。请查看原任务 {}。", task.id);
                        }
                    } else {
                        ensure!(
                            receipt["contract"] == contract
                                && task.mode == mode
                                && task.workflow_definition()? == &snapshot["definition"]
                                && task.data["agent_workflow_digest"] == snapshot["digest"]
                                && (task.data["require_publication"] == true)
                                    == require_publication,
                            "Workflow request parameters changed."
                        );
                        publication::require_destination(self, &task)?;
                        return Ok((task, false));
                    }
                }
            } else if let Some(task) = db.matching_local_root_with_options(
                &spec,
                mode,
                &snapshot,
                source_thread,
                require_publication,
            )? {
                publication::require_destination(self, &task)?;
                if let Some(binding) = binding {
                    ensure!(
                        source_binding(db, &task.id)? == binding,
                        "Workflow source has changed."
                    );
                }
                return Ok((task, false));
            }
            let mut data = json!({"agent_workflow": snapshot});
            if let Some(thread) = source_thread {
                data["workflow_source_thread"] = json!(thread);
            }
            if require_publication {
                data["require_publication"] = json!(true);
                data["publication_destination"] = publication::destination(&self.settings);
            }
            let task = db.add_local_mode(&spec, data, mode)?;
            if let Some(key) = &key {
                // Root data can be rebuilt during revision and brainstorming admission.
                // Keep the original intent independent of the mutable task body.
                let mut original = json!({"key":key,"contract":contract});
                if let Intent::Todo(item) = intent {
                    original["todo"] = item.clone();
                }
                db.set_meta(&format!("workflow_intent:{}", task.id), &original)?;
                db.set_meta(key, &json!({"task_id":task.id,"contract":contract}))?;
            }
            ensure!(
                task.data["agent_workflow_digest"] == snapshot["digest"]
                    && task.data["workflow_source_thread"].as_str() == source_thread,
                "Missing workflow binding."
            );
            if let Some(binding) = binding {
                db.event("workflow_handoff", binding, Some(&task), None)?;
            }
            Ok((task, true))
        })?;
        self.prepare_new_root(task, created)
    }

    // Commit before preparing Git. A failed checkout leaves a recoverable root;
    // idempotent retries must not reopen its workspace.
    pub(super) fn prepare_new_root(&self, task: Task, created: bool) -> Result<Task> {
        if created {
            self.prepare_task_workspace(&task)
                .with_context(|| format!("任务 {} 已入队，准备工作区失败", task.id))
        } else {
            Ok(task)
        }
    }
}

#[cfg(test)]
fn launch_in(
    repo: &Path,
    source_thread: &str,
    brief: &str,
    path: &Path,
    require_publication: bool,
    home: &Path,
) -> Result<Value> {
    launch(
        repo,
        source_thread,
        brief,
        path,
        require_publication,
        home,
        |_| Ok(()),
    )
    .map(|(_, receipt)| receipt)
}

pub(super) fn launch(
    repo: &Path,
    source_thread: &str,
    brief: &str,
    path: &Path,
    require_publication: bool,
    home: &Path,
    before_enqueue: impl FnOnce(&Runtime) -> Result<()>,
) -> Result<(Runtime, Value)> {
    launch_intent(
        repo,
        source_thread,
        brief,
        path,
        require_publication,
        home,
        Intent::Legacy,
        before_enqueue,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn launch_intent(
    repo: &Path,
    source_thread: &str,
    brief: &str,
    path: &Path,
    require_publication: bool,
    home: &Path,
    intent: Intent<'_>,
    before_enqueue: impl FnOnce(&Runtime) -> Result<()>,
) -> Result<(Runtime, Value)> {
    let repo = repo.canonicalize()?;
    let dir = repo.to_str().context("Invalid chat directory")?;
    ensure!(crate::valid_id(source_thread), "Invalid source thread ID.");
    let thread = chat_store(home, dir)?.meta(&format!("chat_thread:{source_thread}"))?;
    ensure!(
        thread["thread_id"] == source_thread
            && thread["owner"] == source_thread
            && thread["task_id"].is_null(),
        "Unknown ordinary source thread."
    );
    let rt = Runtime::open_in(&repo, home.to_owned())
        .context("启动工作流需要已配置 .loop.toml 的 Git 主工作区。")?;
    ensure!(
        repo.starts_with(&rt.root),
        "Workflow source is outside the project."
    );
    before_enqueue(&rt)?;
    let task = rt.enqueue_workflow(
        path,
        brief,
        require_publication,
        Some((source_thread, dir)),
        intent,
    )?;
    let receipt = rt
        .store
        .read(|db| update(db, &task.id, source_thread))
        .with_context(|| format!("任务 {} 已入队，无法读取状态", task.id))?;
    Ok((rt, receipt))
}

fn source_binding(db: &Db<'_>, id: &str) -> Result<Value> {
    let mut bindings = db.event_bodies(id, None, "workflow_handoff", 2)?;
    ensure!(
        bindings.len() == 1,
        "Missing or ambiguous workflow handoff."
    );
    Ok(bindings.remove(0))
}

/// Only an explicit thread_read may cross back into the originating chat.
/// Resolve the live ancestry, never a path or a source ID from tool arguments.
pub(crate) fn source(rt: &Runtime, task: &Task, thread_id: &str) -> Result<Value> {
    ensure!(crate::valid_id(thread_id), "Invalid source thread ID.");
    let binding = rt.store.read(|db| {
        let live = db.get(&task.id)?;
        ensure!(
            live.generation == task.generation
                && live.revision == task.revision
                && live.parent_id == task.parent_id
                && super::same_binding(&live, task)
                && live.data.get("workflow_source_thread")
                    == task.data.get("workflow_source_thread")
                && live.phase != "cancelled",
            "Stale workflow task."
        );
        let root = db.development_ancestors(&live, true)?.pop().unwrap_or(live);
        ensure!(
            root.source == "local"
                && root.data["workflow_source_thread"] == thread_id
                && root.data["agent_workflow_digest"].is_string(),
            "Unknown workflow source thread."
        );
        root.workflow_definition()?;
        let binding = source_binding(db, &root.id)?;
        ensure!(
            binding["source_thread"] == thread_id
                && binding["project_id"] == rt.project_id
                && db.meta("project_root")? == json!(rt.root),
            "Workflow source project changed."
        );
        Ok(binding)
    })?;
    let dir = string(&binding, "source_dir")?;
    let repo = Path::new(dir);
    let relative = repo
        .strip_prefix(&rt.root)
        .context("Workflow source is outside the project.")?;
    ensure!(
        relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            && repo.canonicalize()? == repo,
        "Invalid workflow source directory."
    );
    let (root, git_dir) = workspace::main_checkout(repo)?;
    ensure!(
        root == rt.root
            && state::directory_id(&git_dir)?.as_ref() == Some(&rt.project_id)
            && state::directory_id(&rt.store.directory)?.as_ref() == Some(&rt.project_id),
        "Workflow source checkout changed."
    );

    chat_store(&rt.state_home, dir)?.read(|db| chat::history(db, thread_id))
}

// Match Chat::open's key without creating a missing store or sessions.
fn chat_store(home: &Path, dir: &str) -> Result<Store> {
    let directory = home
        .join("chats")
        .join(crate::settings::digest(&json!(dir)));
    ensure!(
        directory.canonicalize()? == directory,
        "Invalid source chat store."
    );
    Ok(Store::at(&directory))
}

pub(super) fn updates(repo: &Path, source_thread: &str) -> Result<Vec<Value>> {
    updates_in(repo, source_thread, &state::home()?)
}

pub(super) fn updates_in(repo: &Path, source_thread: &str, home: &Path) -> Result<Vec<Value>> {
    project_updates(repo, source_thread, home, |db, ids| {
        Ok(ids
            .into_iter()
            .map(|id| {
                update(db, &id, source_thread).unwrap_or_else(|error| {
                    json!({
                        "task_id":id, "source_thread":source_thread,
                        "recovery_error":crate::redact(&format!("{error:#}")),
                    })
                })
            })
            .collect())
    })
}

pub(super) fn todo_updates_in(repo: &Path, source_thread: &str, home: &Path) -> Result<Vec<Value>> {
    project_updates(repo, source_thread, home, |db, ids| {
        let mut links = Vec::new();
        for id in ids {
            let (item, valid_contract) = match current_todo(db, &id) {
                Ok(Some(link)) => link,
                Ok(None) => continue,
                Err(error) if is_database_error(&error) && !damaged_row(&error) => {
                    return Err(error);
                }
                Err(_) => continue, // No verified identity to associate with a plan item.
            };
            // A broken work state can prevent Task construction. Only the
            // verified link and indexed cancellation evidence remain usable.
            let (phase, hold) = match db.get(&id) {
                Ok(task) => {
                    let hold = if valid_contract {
                        match todo_retry_hold(db, &task) {
                            Ok(hold) => hold,
                            Err(error) if is_database_error(&error) && !damaged_row(&error) => {
                                return Err(error);
                            }
                            Err(_) => Some(RetryHold::Unavailable),
                        }
                    } else {
                        Some(RetryHold::Unavailable)
                    };
                    (task.phase, hold)
                }
                Err(error) if damaged_row(&error) => {
                    let (phase, revision): (String, i64) = db.query_row(
                        "SELECT phase,revision FROM tasks WHERE id=?",
                        [&id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    let hold =
                        stop_hold(db, &id, &phase, revision)?.or(Some(RetryHold::Unavailable));
                    (phase, hold)
                }
                Err(error) => return Err(error),
            };
            links.push(json!({"task_id":id,"todo":item,"phase":phase,"retry_hold":hold}));
        }
        Ok(links)
    })
}

fn project_updates(
    repo: &Path,
    source_thread: &str,
    home: &Path,
    project: impl FnOnce(&Db<'_>, Vec<String>) -> Result<Vec<Value>>,
) -> Result<Vec<Value>> {
    ensure!(crate::valid_id(source_thread), "Invalid source thread ID.");
    let repo = repo.canonicalize()?;
    if !repo.ancestors().any(|dir| dir.join(".git").exists()) {
        return Ok(Vec::new());
    }
    let Ok((root, git_dir)) = workspace::main_checkout(&repo) else {
        return Ok(Vec::new());
    };
    let Some(id) = state::directory_id(&git_dir)? else {
        return Ok(Vec::new());
    };
    // Match both markers and the stored root. A copied .git directory cannot
    // receive the original checkout's updates. Do not open unrelated queues.
    let catalog = home.join("projects");
    let Some(entries) = state::optional_file(fs::read_dir(&catalog))? else {
        return Ok(Vec::new());
    };
    ensure!(
        catalog.canonicalize()? == catalog,
        "项目数据目录不能经过符号链接"
    );
    let mut store = None;
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() && state::directory_id(&entry.path())?.as_ref() == Some(&id)
        {
            ensure!(store.is_none(), "项目标识重复 {id}");
            store = Some(Store::at(&entry.path()));
        }
    }
    let Some(store) = store else {
        return Ok(Vec::new());
    };
    store.read(|db| {
        ensure!(
            db.meta("project_root")?.as_str()
                == Some(root.to_str().context("Invalid project root")?),
            "项目路径不匹配，请检查项目登记。"
        );
        let ids = db.column::<String>(
            "SELECT t.id FROM tasks t WHERE t.source='local' AND t.parent_id IS NULL
             AND json_extract(t.data, '$.workflow_source_thread')=?1
             AND EXISTS (SELECT 1 FROM events e WHERE e.task_id=t.id AND e.kind='workflow_handoff'
                AND json_extract(e.data, '$.source_thread')=?1 AND json_extract(e.data, '$.project_id')=?2
                AND json_extract(e.data, '$.source_dir')=?3)
             ORDER BY t.created_at,t.rowid",
            [source_thread, &id, repo.to_str().context("Invalid chat directory")?],
        )?;
        project(db, ids)
    })
}

fn current_decision(db: &Db<'_>, task: &Task) -> Result<Option<Value>> {
    let pending = decision::pending_in(db, task)?;
    Ok(if pending.is_null() {
        task.pending_decision()
            .or_else(|| task.pending_brainstorm_prompt())
    } else {
        Some(&pending)
    }
    .map(decision_reference))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum RetryHold {
    UnconfirmedExit,
    Decision,
    Unavailable,
}

fn stop_hold(db: &Db<'_>, id: &str, phase: &str, revision: i64) -> Result<Option<RetryHold>> {
    if phase != "cancelled" {
        return Ok(None);
    }
    Ok(match db.unconfirmed_worker_count(id, revision)? {
        Some(0) => None,
        Some(_) => Some(RetryHold::UnconfirmedExit),
        None => Some(RetryHold::Unavailable),
    })
}

fn todo_retry_hold(db: &Db<'_>, task: &Task) -> Result<Option<RetryHold>> {
    if let Some(hold) = stop_hold(db, &task.id, &task.phase, task.revision)? {
        return Ok(Some(hold));
    }
    if task.workflow_definition().is_err() {
        return Ok(Some(RetryHold::Unavailable));
    }
    Ok((!task.terminal() && current_decision(db, task)?.is_some()).then_some(RetryHold::Decision))
}

fn current_todo(db: &Db<'_>, id: &str) -> Result<Option<(Value, bool)>> {
    let original = db.meta(&format!("workflow_intent:{id}"))?;
    let Some(item) = original.get("todo") else {
        return Ok(None);
    };
    let binding = source_binding(db, id)?;
    let key = format!(
        "workflow_request:{}",
        crate::settings::digest(&json!(["todo", binding, item]))
    );
    ensure!(original["key"] == key, "Invalid todo binding.");
    let receipt = db.meta(&key)?;
    if receipt["task_id"] != id {
        return Ok(None);
    }
    let valid_contract =
        original["contract"].is_string() && original["contract"] == receipt["contract"];
    Ok(Some((item.clone(), valid_contract)))
}

fn update(db: &Db<'_>, id: &str, source_thread: &str) -> Result<Value> {
    let task = db.get(id)?;
    ensure!(
        task.source == "local"
            && task.parent_id.is_none()
            && task.data["workflow_source_thread"] == source_thread,
        "Invalid workflow source."
    );
    let definition = task.workflow_definition()?;
    ensure!(
        task.data["agent_workflow_digest"].is_string(),
        "Missing agent_workflow_digest."
    );
    let decision = current_decision(db, &task)?;
    let mut receipt = json!({
        "task_id": task.id, "thread_id": task.id, "source_thread": source_thread,
        "workflow": definition["name"], "entry": definition["entry"],
        "phase": task.phase, "revision": task.revision, "version": task.data["work_version"],
        "progress": task_progress(&task, None).snapshot(), "decision": decision,
        "reason": task.data["block"]["reason"], "result": result_reference(&task),
    });
    if let Some((item, true)) = current_todo(db, id)? {
        receipt["todo"] = item;
    }
    Ok(receipt)
}

// A final brainstorming prompt embeds the document bundle. Copy only visible
// questions and their references, including simultaneous requests from peers.
fn decision_reference(request: &Value) -> Value {
    let mut out = json!({});
    for key in [
        "id",
        "request_id",
        "thread_id",
        "kind",
        "revision",
        "version",
        "digest",
        "question",
        "questions",
        "options",
        "answers",
        "waiting",
        "optional",
        "reason_optional",
    ] {
        if let Some(value) = request.get(key) {
            out[key] = value.clone();
        }
    }
    if let Some(batch) = request["requests"].as_array() {
        out["requests"] = Value::Array(batch.iter().map(decision_reference).collect());
    }
    out
}

fn result_reference(task: &Task) -> Option<Value> {
    if task.phase != "done" {
        return None;
    }
    if task.mode.is_brainstorming() {
        return Some(
            json!({"version": task.data["work_version"], "digest": task.data["brainstorm_digest"],
            "archive": task.local_archive()}),
        );
    }
    Some(
        json!({"candidate": task.data["candidate"], "pr": task.data["pr"],
        "merge_commit": task.data["merge_commit"], "branch": task.branch}),
    )
}

#[cfg(test)]
mod tests;
