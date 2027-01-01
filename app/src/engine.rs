//! The desktop controls admission, explicit scheduler rounds, and explicit replies.
//! All task and decision state lives in the project's runtime store.
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use orbita::{
    Runtime,
    pi::sessions::display_text,
    string,
    workflow::{actions, chat, decision, repair},
};
use serde_json::Value;

pub mod authoring;
pub mod collection;
pub mod details;
pub mod operations;
pub mod organization;
pub mod prediction;
pub mod provider;
pub mod review;
pub mod sessions;
pub mod tasks;
pub mod workflows;
pub use orbita::workspace::locate_root;
pub mod timeline;
mod trace;
pub use trace::TraceLink;

/// Best-effort display metadata for the currently selected project.
/// `branch --show-current` is read-only and returns an empty string for detached HEAD.
pub fn composer_branch(project: &Path) -> Option<String> {
    orbita::workspace::git_text(project, &["branch", "--show-current"])
        .ok()
        .filter(|branch| !branch.is_empty())
}

/// Explicit desktop setup for a new, trusted Git project. Let the core detect
/// its checks and Pi defaults. Never replace an existing operator policy.
pub fn configure(repo: &Path) -> Result<()> {
    use orbita::workspace;
    use std::io::Write;
    let root = workspace::locate_root(repo)?;
    ensure!(
        workspace::head_sha(&root, "HEAD")?.is_some(),
        "A baseline Git commit is required."
    );
    let mut draft = tempfile::NamedTempFile::new_in(&root)?;
    draft.write_all(b"[pi]\n")?;
    draft.as_file().sync_all()?;
    draft
        .persist_noclobber(root.join(".loop.toml"))
        .context("Cannot create .loop.toml")?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub needs_attention: bool,
    pub id: String,
    pub title: String,
    pub phase: String,
    pub branch: String,
    pub created_at: i64,
    pub definition: Value,
    pub context: ContextInfo,
    pub events: Vec<Event>,
    pub pending: Value,
    pub actions: Vec<Value>,
    pub publication_waiting: bool,
    pub older_events: Option<i64>,
    pub terminal: bool,
    pub can_advance: bool,
    pub available_at: Option<i64>,
    pub detail: String,
}

/// Display-only identity and provenance. Never infer permissions from this data.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextInfo {
    pub workflow_key: Option<String>,
    /// Compact journal across the selected task and its verified descendants.
    pub links: Arc<[TraceLink]>,
    /// None means the runtime could not verify an existing stop receipt.
    pub unconfirmed_worker_count: Option<u64>,
    pub revision: i64,
    pub read_only: bool,
    pub damaged: bool,
    pub review_waiting: bool,
    pub latest_failure_event_id: Option<i64>,
    pub digest: String,
    pub is_subtask: bool,
    pub brief: String,
    pub origin: String,
    pub source_task: Option<String>,
    pub source_thread: Option<String>,
    pub publication: bool,
    pub destination: String,
    pub candidate: Option<String>,
}

impl ContextInfo {
    fn from_status(status: &Value) -> Result<Self> {
        Ok(Self {
            workflow_key: status["template_id"].as_str().map(str::to_owned),
            unconfirmed_worker_count: serde_json::from_value(
                status
                    .get("unconfirmed_worker_count")
                    .context("Missing unconfirmed worker count")?
                    .clone(),
            )?,
            read_only: status["read_only"] == true,
            damaged: status["damaged"] == true,
            review_waiting: status["review_waiting"] == true,
            latest_failure_event_id: status["latest_failure_event_id"].as_i64(),
            ..Self::default()
        })
    }

    fn from_task(
        task: &orbita::store::Task,
        status: &Value,
        source_thread: Option<String>,
    ) -> Result<Self> {
        let data = &task.data;
        let source = &data["workflow_source"];
        let repair = &data["review_input"];
        let source_task = source["task_id"]
            .as_str()
            .or_else(|| repair["task_id"].as_str())
            .map(str::to_owned);
        let origin = if let Some(id) = source["task_id"].as_str() {
            let mut lines = vec![format!("来源任务  {id}")];
            for (key, label) in [
                ("revision", "修订"),
                ("version", "交付版本"),
                ("candidate", "提交"),
                ("candidate_id", "候选"),
                ("delivery_id", "交付回执"),
                ("digest", "文档摘要"),
                ("workflow_digest", "来源定义摘要"),
                ("review_digest", "复核摘要"),
                ("evidence_digest", "证据摘要"),
            ] {
                if let Some(value) = source[key]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| source[key].as_i64().map(|n| n.to_string()))
                {
                    lines.push(format!("{label}  {value}"));
                }
            }
            lines.join("\n")
        } else if let Some(path) = repair["path"].as_str() {
            format!(
                "差异修复  {path}\n来源  {}\n基线  {}",
                source_task.as_deref().unwrap_or("工作区"),
                repair["base"].as_str().unwrap_or("未记录")
            )
        } else if let Some(thread) = &source_thread {
            format!("来源会话  {thread}")
        } else if let Some(id) = &task.parent_id {
            format!("上级任务  {id}")
        } else {
            format!("独立任务  ·  {}", task.source)
        };
        let dest = &data["publication_destination"];
        Ok(Self {
            links: Arc::default(),
            revision: task.revision,
            is_subtask: task.parent_id.is_some(),
            digest: data["agent_workflow_digest"]
                .as_str()
                .unwrap_or_default()
                .into(),
            brief: display_text(
                task.spec["original_request"]
                    .as_str()
                    .or_else(|| task.spec["objective"].as_str())
                    .unwrap_or_default(),
            ),
            origin: display_text(&origin),
            source_task,
            source_thread,
            publication: data["require_publication"] == true,
            destination: [
                dest["repository"].as_str(),
                dest["ideas_category_id"].as_str(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" / "),
            candidate: data["candidate"]
                .as_str()
                .filter(|sha| orbita::settings::valid_sha(sha))
                .map(str::to_owned),
            ..Self::from_status(status)?
        })
    }
}

// Quoting a reply puts its source IDs on the first line of the brief.
// Only substitute the body when that exact line is also the stored title.
fn task_title<'a>(title: &'a str, objective: &'a str) -> &'a str {
    if let Some((thread, message)) = title
        .strip_prefix("# Quoted reply · ")
        .and_then(|ids| ids.split_once(" · "))
        && [thread, message].iter().all(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        })
    {
        let mut lines = objective.lines();
        if lines.next() == Some(title)
            && let Some(body) = lines.map(str::trim).find(|line| !line.is_empty())
        {
            return body;
        }
    }
    if title == "# 背景" && objective.lines().next() == Some(title) {
        let mut in_delivery_goal = false;
        for line in objective.lines().skip(1) {
            let line = line.trim();
            if line.starts_with('#') {
                if line == "# 交付目标" {
                    in_delivery_goal = true;
                    continue;
                }
                if in_delivery_goal {
                    break;
                }
            } else if in_delivery_goal {
                let goal = line
                    .strip_prefix("- ")
                    .or_else(|| line.strip_prefix("* "))
                    .unwrap_or(line)
                    .trim();
                if !goal.is_empty() {
                    return goal;
                }
            }
        }
    }
    title
}

impl Run {
    pub fn status_label(&self) -> String {
        details::status_label(
            &self.phase,
            &self.context,
            self.publication_waiting,
            &self.pending,
            self.available_at,
        )
    }

    pub fn action_failed(&self) -> bool {
        self.context.latest_failure_event_id.is_some()
    }

    /// The journal ID binds a retry to the exact failure shown in this snapshot.
    pub fn retry_event(&self) -> Option<i64> {
        self.events
            .last()
            .filter(|event| {
                self.can_advance
                    && !self.context.read_only
                    && self.context.latest_failure_event_id == Some(event.id)
                    && event.kind == "action_failed"
            })
            .map(|event| event.id)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub id: i64,
    pub revision: i64,
    pub version: Option<i64>,
    pub kind: String,
    pub session: String,
    pub run_id: String,
    pub call: String,
    pub tool: String,
    pub head: Option<String>,
    pub evidence: String,
    /// Only paired runtime operations or explicitly timed presentation records.
    pub end: Option<i64>,
    pub at: i64,
    /// Empty for scheduler events without a recorded workflow role.
    pub role: String,
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct Summary {
    pub workflow_key: Option<String>,
    pub digest: Option<String>,
    pub is_subtask: bool,
    pub status_label: String,
    pub needs_attention: bool,
    pub available_at: Option<i64>,
    pub read_only: bool,
    pub id: String,
    pub title: String,
    pub phase: String,
    pub created_at: i64,
}

#[derive(Clone, Default, PartialEq)]
pub enum Source {
    #[default]
    New,
    Chat(String),
    Todo {
        thread: String,
        index: usize,
        step: String,
        boundary: i64,
        retry_of: Option<(String, i64)>,
    },
    Review(Value),
}

/// The editor destination is deliberately outside the core policy digest.
/// Keep it in the desktop admission stamp even for optional synchronization.
#[derive(Clone, PartialEq)]
pub struct LaunchPolicy {
    copy: orbita::workflow::handoff::SavedCopy,
    store: PathBuf,
    policy: String,
    enabled: bool,
    repository: Option<String>,
    category: Option<String>,
}

impl LaunchPolicy {
    fn capture(rt: &Runtime, copy: orbita::workflow::handoff::SavedCopy) -> Self {
        let editor = &rt.settings.github_editor;
        Self {
            copy,
            store: rt.store.directory.clone(),
            policy: rt.settings.policy.clone(),
            enabled: editor.enabled,
            repository: editor.repository.clone(),
            category: editor.ideas_category_id.clone(),
        }
    }

    pub fn destination(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        Some(format!(
            "{} · 分类 {}",
            self.repository.as_ref()?,
            self.category.as_ref()?
        ))
    }
}

pub fn preflight(
    repo: &Path,
    path: &Path,
    publish: bool,
    definition: &Value,
    key: &str,
) -> Result<LaunchPolicy> {
    let rt = Runtime::open(repo)?;
    let snapshot = rt.preflight_workflow(path, publish)?;
    ensure!(
        snapshot["definition"] == *definition,
        "定义已更改，请重新预检。"
    );
    let copy = orbita::workflow::handoff::SavedCopy::checked(key, &snapshot)?;
    Ok(LaunchPolicy::capture(&rt, copy))
}

pub fn launch_checked(
    repo: &Path,
    definition: &Path,
    brief: &str,
    source: Source,
    publish: bool,
    expected: &LaunchPolicy,
) -> Result<Run> {
    let definition = expected.copy.at(definition);
    let check = |rt: &Runtime| {
        ensure!(
            LaunchPolicy::capture(rt, expected.copy.clone()) == *expected,
            "项目策略或发布目标已更改，请重新预检。"
        );
        Ok(())
    };
    // Chat owns its source lock and resolves the runtime under the same home.
    // Check it inside the handoff, before writing either history or the queue.
    let (rt, id) = match source {
        Source::Todo {
            thread,
            index,
            step,
            boundary,
            retry_of,
        } => {
            let (rt, receipt) = chat::launch_todo_with_admission(
                repo,
                &thread,
                brief,
                definition,
                publish,
                index,
                &step,
                boundary,
                retry_of
                    .as_ref()
                    .map(|(id, revision)| (id.as_str(), *revision)),
                check,
            )?;
            (rt, string(&receipt, "task_id")?.to_owned())
        }
        Source::Chat(thread) => {
            let (rt, receipt) =
                chat::launch_with_admission(repo, &thread, brief, definition, publish, check)?;
            (rt, string(&receipt, "task_id")?.to_owned())
        }
        Source::New => {
            let rt = Runtime::open(repo)?;
            check(&rt)?;
            let task = rt.start_workflow_request(
                definition,
                brief,
                publish,
                &uuid::Uuid::new_v4().to_string(),
            )?;
            (rt, task.id)
        }
        Source::Review(selection) => {
            let rt = Runtime::open(repo)?;
            check(&rt)?;
            let task = repair::start(&rt, definition, brief, &selection, publish)?;
            (rt, task.id)
        }
    };
    snapshot(&rt, &id)
}

pub fn inspect(repo: &Path, id: &str) -> Result<Run> {
    snapshot(&Runtime::open(repo)?, id)
}

pub fn answer(repo: &Path, id: &str, request: &str, answers: &Value) -> Result<Run> {
    let rt = Runtime::open(repo)?;
    let task = rt.store.get(id)?;
    ensure!(task.id == id, "请使用完整任务编号。");
    task.require_current_workspace()?;
    // The runtime merges partial answers, verifies the original request and
    // rejects conflicts, including when another channel answered concurrently.
    decision::answer(&rt, &task, request, answers)?;
    snapshot(&rt, &task.id)
}

/// Drive the local project queue and report the selected task even if another task ran.
pub fn drive(
    repo: &Path,
    id: &str,
    stop: Arc<AtomicBool>,
    continuous: bool,
    report: impl FnMut(Run),
) -> Result<Run> {
    drive_round(repo, id, stop, continuous, None, report)
}

/// A retry can only claim the displayed failure, even if the project changed
/// while the worker was starting. Project and channel rounds stay independent.
pub fn retry(
    repo: &Path,
    id: &str,
    failed_event: i64,
    stop: Arc<AtomicBool>,
    report: impl FnMut(Run),
) -> Result<Run> {
    drive_round(repo, id, stop, false, Some(failed_event), report)
}

fn drive_round(
    repo: &Path,
    id: &str,
    stop: Arc<AtomicBool>,
    continuous: bool,
    retry: Option<i64>,
    mut report: impl FnMut(Run),
) -> Result<Run> {
    let mut rt = Runtime::open(repo)?;
    rt.stop = stop;
    ensure!(rt.store.get(id)?.id == id, "请使用完整任务编号。");
    let status = rt.workflow_status(id)?;
    ensure!(
        status["can_advance"] == true || rt.stop.load(Ordering::Acquire),
        "This task cannot advance in a local round."
    );
    while !rt.stop.load(Ordering::Acquire) {
        let result = thread::scope(|scope| -> Result<Option<Value>> {
            let (sender, receiver) = mpsc::channel();
            let runtime = &rt;
            scope.spawn(move || {
                let result = match retry {
                    Some(event) => runtime.retry_local_once(id, event).map(|()| None),
                    None => runtime.run_local_once(),
                };
                let _ = sender.send(result);
            });
            loop {
                match receiver.recv_timeout(Duration::from_millis(750)) {
                    Ok(result) => return result,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Ok(current) = snapshot(&rt, id) {
                            report(current);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        anyhow::bail!("Scheduler interrupted")
                    }
                }
            }
        })?;
        let current = snapshot(&rt, id)?;
        if rt.stop.load(Ordering::Acquire) {
            break;
        }
        if !continuous
            || !current.can_advance
            || current.action_failed()
            || !result.is_some_and(|r| r["progressed"] == true)
        {
            return Ok(current);
        }
        report(current);
    }
    // Clear the worker's cancellation signal before projecting future eligibility.
    rt.stop = Arc::default();
    snapshot(&rt, id)
}

fn snapshot(rt: &Runtime, id: &str) -> Result<Run> {
    snapshot_with(rt, id, |_, _| Ok(())).map(|(run, ())| run)
}

fn snapshot_with<T: Default>(
    rt: &Runtime,
    id: &str,
    project: impl FnOnce(&orbita::store::Db<'_>, &orbita::store::Task) -> Result<T>,
) -> Result<(Run, T)> {
    // Resolve every visible field against the same journal snapshot.
    rt.store.read(|db| {
        let status = rt.workflow_status_in(db, id)?;
        if status["damaged"] == true {
            return Ok((details::damaged_run(id, &status)?, T::default()));
        }
        let task = db.get(id)?;
        let rows = db.events(Some(&task.id), timeline::PAGE_SIZE as i64 + 1, None, None)?;
        let page = timeline::event_page(db, &task, rows)?;
        let links = trace::read(db, &task)?;
        let definition = task.workflow_definition().cloned().unwrap_or_default();
        ensure!(task.id == id, "Select the full task ID.");
        let source_thread = details::source_thread(rt, db, &task, &status)?;
        let mut context = ContextInfo::from_task(&task, &status, source_thread)?;
        context.links = links.into();
        let extra = project(db, &task)?;
        let run = Run {
            needs_attention: status["needs_attention"]
                .as_bool()
                .context("Invalid workflow attention flag")?,
            context,
            title: display_text(task_title(
                task.spec["title"].as_str().unwrap_or(&task.id),
                task.spec["objective"].as_str().unwrap_or_default(),
            )),
            actions: if status["read_only"] == true {
                Vec::new()
            } else {
                actions::list_in(rt, db, &task)?
            },
            events: page.events,
            older_events: page.older,
            terminal: status["terminal"] == true,
            id: task.id,
            phase: string(&status, "phase")?.to_owned(),
            branch: if task.mode.is_development() && !definition.is_null() {
                task.branch
            } else {
                String::new()
            },
            created_at: task.created_at,
            definition,
            pending: status["pending"].clone(),
            can_advance: status["can_advance"] == true,
            publication_waiting: status["publication_waiting"] == true,
            available_at: status["available_at"].as_i64(),
            detail: display_text(status["detail"].as_str().unwrap_or_default()),
        };
        Ok((run, extra))
    })
}
