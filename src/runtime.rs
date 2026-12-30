use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicI64, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::github::{AppScope, AppToken, Github};
use crate::progress::task_progress;
use crate::settings::Settings;
use crate::store::{Db, Store};
use crate::usage::{UsageReport, UsageTotals};
use crate::{now, redact, state, tail, telegram, workspace};

mod stop;
#[cfg(test)]
mod stop_tests;

pub struct Runtime {
    pub root: PathBuf,
    pub settings: Settings,
    pub store: Store,
    pub(crate) state_home: PathBuf,
    pub(crate) project_id: String,
    pub(crate) app_tokens: Mutex<std::collections::BTreeMap<AppScope, AppToken>>,
    pub(crate) telegram_bot: AtomicI64,
    pub stop: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Channel {
    Github,
    GithubEditor,
    Telegram,
}

impl Channel {
    pub const ALL: [Self; 3] = [Self::Github, Self::GithubEditor, Self::Telegram];

    pub fn label(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::GithubEditor => "Editor",
            Self::Telegram => "Telegram",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::GithubEditor => "github_editor",
            Self::Telegram => "telegram",
        }
    }
}

fn queue_metrics(row: &mut Value, task: &crate::store::Task, usage: &UsageReport) {
    row["cache_hit_rate"] = json!(
        usage
            .by_task
            .get(&task.id)
            .and_then(UsageTotals::cache_hit_rate)
    );
    let Some(starts) = usage.sessions.by_task.get(&task.id) else {
        return;
    };
    let mut roles: HashMap<_, _> = row
        .get_mut("brainstorm_roles")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .map(|role| {
            (
                role["id"].as_str().unwrap_or_default().to_owned(),
                (role, UsageTotals::default()),
            )
        })
        .collect();
    let mut latest = None;
    for start in starts {
        if start.revision.is_some_and(|r| r != task.revision)
            || start.version.is_some_and(|v| {
                task.data["work_version"]
                    .as_i64()
                    .is_some_and(|current| current != v)
            })
        {
            continue;
        }
        if start.phase != "web_research" {
            latest = Some(start);
        }
        let key = match start.phase.as_str() {
            "web_research" => format!("web-session-{}", start.id),
            "brainstorm_verify" => "verifier".into(),
            "brainstorm_synthesize" => "research_lead".into(),
            _ => start.role.clone(),
        };
        if let Some((role, totals)) = roles.get_mut(&key) {
            totals.merge(&start.tokens);
            role["model"] = json!(start.model);
            role["thinking"] = json!(start.thinking);
        }
    }
    for (role, totals) in roles.into_values() {
        role["cache_hit_rate"] = json!(totals.cache_hit_rate());
        role["usage"] = json!(totals);
    }
    if let Some(start) = latest {
        row["model"] = json!(start.model);
        row["thinking"] = json!(start.thinking);
    }
}

fn task_summaries(db: &Db<'_>, usage: &UsageReport) -> Result<Vec<Value>> {
    let empty = UsageTotals::default();
    let tasks: Vec<_> = db
        .all(false)?
        .into_iter()
        .map(|task| {
            if task.mode == crate::store::TaskMode::Brainstorming {
                db.brainstorm_display(&task)
            } else {
                Ok(task)
            }
        })
        .collect::<Result<_>>()?;
    let mut todos = db.latest_todo_lists(&tasks)?;
    tasks.into_iter().map(|task| {
        let todo_list = todos.by_task.remove(&task.id).unwrap_or(Value::Null);
        let mut row = json!({
            "id":task.id, "mode":task.mode, "parent_id":task.parent_id, "position":task.data["position"],
            "parent_revision":task.data["parent_revision"], "plan_group":task.data["plan_group"], "children":task.data["children"],
            "title":task.spec["title"], "progress":task_progress(&task,None).snapshot(),
            "usage":usage.by_task.get(&task.id).unwrap_or(&empty), "todo_list":todo_list
        });
        if task.mode == crate::store::TaskMode::Brainstorming {
            if task.phase == "brainstorm_plan" {
                let run=&task.data["research_run"];
                row["awaiting_resume"] = json!(matches!(run["status"].as_str(),Some("interrupted"|"superseded")));
                row["research_run"]=run.clone();
            }
            let mut roles = crate::task_summary::brainstorming_roles(&task.data);
            if let Some(by_role) = todos.by_role.get(&task.id) {
                for entry in &mut roles {
                    if let Some(role_id) = entry["id"].as_str()
                        && let Some(items) = by_role.get(role_id).and_then(Value::as_array)
                        && !items.is_empty()
                    {
                        let completed = items
                            .iter()
                            .filter(|item| item["status"] == "completed")
                            .count();
                        entry["progress"] = json!(format!("{completed}/{}", items.len()));
                    }
                }
            }
            row["brainstorm_roles"] = json!(roles);
        }
        queue_metrics(&mut row, &task, usage);
        Ok(row)
    }).collect()
}

impl Runtime {
    pub fn open(repo: &Path) -> Result<Self> {
        Self::open_in(repo, state::home()?)
    }

    #[cfg(test)]
    pub(crate) fn for_test(repo: &Path) -> Result<Self> {
        Self::open_in(repo, repo.canonicalize()?.join(".git/test-loop-home"))
    }

    pub(crate) fn open_in(repo: &Path, state_home: PathBuf) -> Result<Self> {
        let (root, git_dir) = workspace::main_checkout(repo)?;
        let (settings, store) = state::open_project(&root, &git_dir, &state_home)?;
        Ok(Self {
            root,
            settings,
            project_id: state::directory_id(&store.directory)?.context("缺少项目标识")?,
            store,
            state_home,
            app_tokens: Mutex::default(),
            telegram_bot: AtomicI64::new(0),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    /// A cancelled research batch cannot stop other tasks on the same scheduler.
    pub(crate) fn research_runtime(&self) -> Self {
        Self {
            root: self.root.clone(),
            settings: self.settings.clone(),
            store: self.store.clone(),
            state_home: self.state_home.clone(),
            project_id: self.project_id.clone(),
            app_tokens: Mutex::default(),
            telegram_bot: AtomicI64::new(self.telegram_bot.load(Ordering::Relaxed)),
            stop: Arc::default(),
        }
    }

    pub(crate) fn guard(&self) -> Result<()> {
        self.guard_settings(false)
    }

    fn guard_settings(&self, check_editor: bool) -> Result<()> {
        self.ensure_running()?;
        let current = Settings::load(&self.root, &self.store.directory)?;
        // The editor destination is deliberately outside the task policy digest.
        // Its enabled flag also determines who owns GitHub issue logs.
        if current.policy != self.settings.policy
            || (check_editor
                && (current.github_editor.enabled != self.settings.github_editor.enabled
                    || crate::workflow::publication::destination(&current)
                        != crate::workflow::publication::destination(&self.settings)))
            || current.issue_app != self.settings.issue_app
            || current.task_session_limit != self.settings.task_session_limit
            || current.task_token_limit != self.settings.task_token_limit
            || current.scheduling != self.settings.scheduling
        {
            self.stop.store(true, Ordering::Release);
            bail!(
                "Operator configuration or executable changed. Reopen the project with the new policy."
            );
        }
        Ok(())
    }

    pub(crate) fn ensure_running(&self) -> Result<()> {
        ensure!(!self.stopped(), "The runtime is stopping.");
        Ok(())
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Read-only inventory of the selected task. Never check out files, resume a
    /// run or replay an external effect to test recovery.
    pub fn recovery_check(&self, id: &str) -> Result<Value> {
        let (task, sessions, pending) = self.store.read(|db| {
            let task = db.get(id)?;
            let pending = db
                .pending_effects()?
                .into_iter()
                .filter(|e| e["task_id"] == task.id)
                .count();
            let sessions = db.pi_session_events(&task.id)?;
            Ok((task, sessions, pending))
        })?;
        self.validate_workflow(&task)?;
        let mut objects = Vec::new();
        let mut missing = Vec::new();
        for field in [
            "base",
            "assigned_base",
            "checkpoint",
            "known_good",
            "candidate",
            "research_base",
        ] {
            let Some(sha) = task.data[field].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let found = crate::settings::valid_sha(sha)
                && crate::workspace::head_sha(&self.root, sha)?.as_deref() == Some(sha);
            if !found {
                missing.push(field);
            }
            objects.push(json!({"field":field,"commit":sha,"available":found}));
        }
        let missing_recordings = sessions
            .iter()
            .filter(|e| self.store.pi_session_path(&e["data"]).is_none())
            .count();
        let current = self.store.get(&task.id)?;
        let stale = current.revision != task.revision || current.generation != task.generation;
        Ok(
            json!({"task":task.id,"revision":task.revision,"snapshot_changed":stale,
            "git_objects":objects,"missing_objects":missing,"session_starts":sessions.len(),
            "starts_without_recording":missing_recordings,"pending_external_actions":pending,
            "status":if stale {"changed"}else if !missing.is_empty(){"missing_objects"}else if pending>0{"reconcile_external"}else if objects.is_empty(){"no_pinned_objects"}else{"objects_present"},
            "scope":"仅检查当前任务记录的提交、会话文件是否存在及待确认动作，未执行恢复、外部查询或重试。"}),
        )
    }

    pub(crate) fn queue_rows(db: &Db<'_>) -> Result<Vec<Value>> {
        fn push_subtree(
            out: &mut Vec<Value>,
            children: &mut HashMap<String, Vec<Value>>,
            node: Value,
        ) -> Result<()> {
            let id = crate::string(&node, "id")?.to_owned();
            let current = node["children"].as_array().cloned();
            let mut group = children.remove(&id).unwrap_or_default();
            for child in &mut group {
                child["previous_plan"] = json!(
                    !current
                        .as_ref()
                        .is_some_and(|ids| ids.contains(&child["id"]))
                );
            }
            group.sort_by_key(|child| child["previous_plan"] == true);
            out.push(node);
            for child in group {
                push_subtree(out, children, child)?;
            }
            Ok(())
        }
        let mut roots = Vec::new();
        let mut children = HashMap::<String, Vec<Value>>::new();
        for row in task_summaries(db, &db.agent_usage(None)?)? {
            if let Some(parent) = row["parent_id"].as_str() {
                children.entry(parent.to_owned()).or_default().push(row);
            } else {
                roots.push(row);
            }
        }
        let mut rows = Vec::new();
        for root in roots.into_iter().rev() {
            push_subtree(&mut rows, &mut children, root)?;
        }
        Ok(rows)
    }

    fn sync_once(&self, channel: Channel) -> Result<()> {
        let name = channel.name();
        let key = format!("{name}_health");
        let previous = self.store.meta(&key)?;
        if previous["retry_at"].as_i64().is_some_and(|at| at > now()) {
            return Ok(());
        }
        let result =
            self.guard_settings(channel != Channel::Telegram)
                .and_then(|_| match channel {
                    Channel::Github => {
                        Github::new(self)?.sync_delivery(!self.settings.github_editor.enabled)
                    }
                    Channel::GithubEditor => {
                        let result = crate::github_editor::sync_once(self)?;
                        if self.recover_required_publications()? {
                            self.recover_workflow_endings()?;
                        }
                        Ok(result)
                    }
                    Channel::Telegram => self.telegram_sync(),
                });
        self.store.write(|db| {
            let health = match result {
                Ok(data) => json!({"at":now(),"result":data}),
                Err(error) => {
                    let message = redact(&format!("{error:#}"));
                    let message = tail(&message, 2000);
                    if previous["error"] != message {
                        db.event(
                            &format!("{name}_sync_unavailable"),
                            json!({"message":message}),
                            None,
                            None,
                        )?;
                    }
                    let mut health = json!({"at":now(), "error":message});
                    if let Some(delay) = telegram::retry_after(&error) {
                        health["retry_at"] = now().saturating_add(delay).into();
                    }
                    health
                }
            };
            db.set_meta(&key, &health)
        })
    }

    /// Advance the project once without syncing channels or claiming Telegram work.
    /// Required publication still waits for verified delivery receipts.
    pub fn run_local_once(&self) -> Result<Option<Value>> {
        self.run_channels_once(&BTreeSet::new())
    }

    /// Retry only the displayed failure. Never run project intake, other work,
    /// recovery hooks, or an idle scan as a side effect of this request.
    pub fn retry_local_once(&self, id: &str, failed_event: i64) -> Result<()> {
        let _lock = state::runtime_lock(&self.store.directory)?;
        self.guard()?;
        ensure!(
            workspace::lifecycle_enabled(),
            "Workspace lifecycle is disabled."
        );
        let task = self.store.get(id)?;
        ensure!(task.id == id, "Select the full task ID.");
        self.retry_selected(&task, failed_event)
    }

    /// Advance the project once, syncing only the selected, configured channels.
    /// GitHub delivery (including document pushes) and Editor jobs are independent.
    /// Hooks can still enqueue work, and recovery can settle verified receipts.
    /// An empty selection is identical to [`Self::run_local_once`].
    pub fn run_channels_once(&self, selected: &BTreeSet<Channel>) -> Result<Option<Value>> {
        let _lock = state::runtime_lock(&self.store.directory)?;
        if !workspace::lifecycle_enabled() {
            return Ok(Some(
                json!({"progressed":false,"workspace_lifecycle":"off"}),
            ));
        }
        ensure!(self.store.meta("scheduler_paused")? != true, "项目已暂停。");
        let github = selected.contains(&Channel::Github);
        let editor = selected.contains(&Channel::GithubEditor);
        let telegram = selected.contains(&Channel::Telegram) && self.settings.telegram.is_some();
        // Recheck before recovery, even if all selected channels are idle or in backoff.
        self.guard_settings(github || editor)?;
        let github = github && self.settings.github.is_some();
        let blocked = self.recover_workflow_bindings()?;
        self.store.recover_while(
            || !self.stopped(),
            |task, run| {
                let result = self.interrupted_checkpoint(task, run);
                // A missing Git executable or inaccessible repository is a project failure.
                if result
                    .as_ref()
                    .is_err_and(|error| error.is::<std::io::Error>())
                {
                    self.base().map_err(std::io::Error::other)?;
                }
                result
            },
        )?;
        if self.stopped() {
            return Ok(None);
        }
        let mut channels = Vec::new();
        if telegram {
            self.store.write(|db| db.recover_telegram_work())?;
        }
        if self.settings.github.is_some() {
            self.store.write(|db| db.set_delivery_paused(!github))?;
            if github {
                channels.push(Channel::Github);
            }
        } else {
            self.store.read(|db| db.ensure_github_idle())?;
        }
        if telegram {
            channels.push(Channel::Telegram);
        }
        if editor && self.settings.github_editor.enabled {
            self.store.write(|db| db.recover_stale_editor_jobs(now()))?;
            channels.push(Channel::GithubEditor);
        }
        crate::workflow::lifecycle::recover(self)?;
        // Intake may affect this tick. The editor can drain after it, even
        // when the network is slow or the GitHub App is unavailable.
        for &channel in &channels {
            if !self.stopped() && matches!(channel, Channel::Github | Channel::Telegram) {
                self.sync_once(channel)?;
            }
        }
        if self.stopped() {
            return Ok(None);
        }
        self.defer_overdue_brainstorming(now())?;
        let progressed =
            !self.stopped()
                && if telegram {
                    thread::scope(|scope| -> Result<bool> {
                        let side = scope.spawn(|| self.tick_btw());
                        let guidance = self.tick_guidance()?;
                        let main = !guidance && self.tick_with_publication(github)?;
                        Ok(side.join().expect("Telegram question worker panicked")?
                            || guidance
                            || main)
                    })?
                } else {
                    self.tick_with_publication(github)?
                };
        thread::scope(|scope| -> Result<()> {
            let mut workers = Vec::new();
            for &channel in &channels {
                if channel != Channel::Telegram && !self.stopped() {
                    workers.push(scope.spawn(move || self.sync_once(channel)));
                }
            }
            for worker in workers {
                worker.join().expect("GitHub worker panicked")?;
            }
            Ok(())
        })?;
        if telegram && !self.stopped() {
            self.sync_once(Channel::Telegram)?;
        }
        let publications = self.recover_required_publications()?;
        let recovered = self.recover_workflow_endings()? || publications;
        Ok(Some(
            json!({"progressed":progressed || recovered || blocked,"next_scout":self.store.meta("scout_after")?}),
        ))
    }
}

#[cfg(test)]
mod channel_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_git_objects_and_pending_effects_are_not_replayed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        crate::test_support::init_repo(dir.path())?;
        std::fs::write(
            dir.path().join(".loop.toml"),
            "[pi]\n[run]\nweb_research_limit=0\n",
        )?;
        let rt = Runtime::for_test(dir.path())?;
        let task = rt.store.write(|db| {
            let task = db.add_local(
                &crate::settings::spec_from_text("audit missing checkpoint")?,
                json!({"checkpoint":"b".repeat(40)}),
            )?;
            db.effect_started("pending:publish", &task)?;
            Ok(task)
        })?;
        let state = rt.recovery_check(&task.id)?;
        assert_eq!(state["status"], "missing_objects");
        assert_eq!(state["pending_external_actions"], 1);
        assert_eq!(state, rt.recovery_check(&task.id)?);
        assert_eq!(rt.settings.web_research_limit, 0);
        assert_eq!(rt.store.get(&task.id)?, task);
        assert!(rt.store.read(|db| db.active_runs())?.is_empty());
        Ok(())
    }

    #[test]
    fn unbound_remote_history_and_chat_do_not_block_a_local_workflow() -> Result<()> {
        let dir = tempfile::tempdir()?;
        crate::test_support::init_repo(dir.path())?;
        std::fs::write(
            dir.path().join(".loop.toml"),
            "[pi]\nbinary='/usr/bin/false'\n",
        )?;
        let rt = Runtime::for_test(dir.path())?;
        let (old, chat, damaged, valid) = rt.store.write(|db| {
            let old = db.add_description("Legacy publication")?;
            db.effect_started("unresolved", &old)?;
            let chat = db.add_description("Detached assistant")?;
            db.execute("UPDATE tasks SET data=json_remove(data,'$.agent_workflow','$.agent_workflow_digest')", [])?;
            db.execute("UPDATE tasks SET phase='publish',issue=42 WHERE id=?", [&old.id])?;
            db.execute("UPDATE tasks SET source='chat' WHERE id=?", [&chat.id])?;
            let damaged = db.add_topic("消失的快照")?;
            db.execute("UPDATE tasks SET data=json_remove(data,'$.agent_workflow') WHERE id=?", [&damaged.id])?;
            let valid = db.add_description("修复空列表计数")?;
            let valid = db.test_transition(&valid, "implement", "plan_frozen", json!({}), json!({}))?;
            Ok((db.get(&old.id)?, db.get(&chat.id)?, damaged, valid))
        })?;
        assert_eq!(rt.run_local_once()?.unwrap()["progressed"], true);
        assert_eq!(rt.store.get(&old.id)?, old);
        assert_eq!(rt.store.get(&chat.id)?, chat);
        assert_eq!(rt.store.get(&valid.id)?.generation, valid.generation + 1);
        assert!(!rt.store.get(&valid.id)?.branch.is_empty());
        let blocked = rt.store.get(&damaged.id)?;
        assert_eq!(blocked.phase, "blocked");
        assert_eq!(blocked.data["block"]["reason"], "workflow_recovery");
        assert!(!rt.recover_workflow_bindings()?);
        for task in [&old, &chat, &damaged] {
            assert!(rt.store.task_events(task, "run_started", 1)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn local_round_checks_lease_and_policy_before_recovery_and_keeps_pending_guidance() -> Result<()>
    {
        // A concurrent fork can inherit the lease until exec. Exercise the
        // immediate handoff in a process with no other tests spawning children.
        crate::test_support::with_tools(
            thread::current().name().context("Missing test name")?,
            &[],
            true,
            check_local_round,
        )
    }

    fn check_local_round(repo: &Path) -> Result<()> {
        crate::test_support::init_repo(repo)?;
        let config = repo.join(".loop.toml");
        std::fs::write(&config, "[pi]\nbinary='/usr/bin/false'\n")?;
        let rt = Runtime::for_test(repo)?;
        let task = rt.store.write(|db| {
            let task = db.add_description("Check guidance before resuming")?;
            db.start(&task)?;
            db.execute(
                "INSERT INTO telegram_work(id,bot_id,chat_id,operator_id,message_id,kind,task_id,root_id,version,node,text,state,data)
                 VALUES('pending',1,1,1,1,'ask',?1,?1,?2,'plan','Check scope','queued','{}')",
                rusqlite::params![task.id, task.revision],
            )?;
            Ok(task)
        })?;
        let lease = state::runtime_lock(&rt.store.directory)?;
        crate::test_support::assert_error(rt.run_local_once(), "Could not lock this repository");
        assert!(!rt.stopped());
        assert_eq!(rt.store.read(|db| db.active_runs())?.len(), 1);
        drop(lease);
        std::fs::write(
            &config,
            "[pi]\nbinary='/usr/bin/false'\n[run]\ntask_session_limit=3\n",
        )?;
        crate::test_support::assert_error(
            rt.run_local_once(),
            "Operator configuration or executable changed",
        );
        assert!(rt.stopped());
        assert_eq!(rt.store.read(|db| db.active_runs())?.len(), 1);

        // Telegram is disabled here. A local tick must still respect queued guidance.
        let rt = Runtime::for_test(repo)?;
        assert_eq!(rt.run_local_once()?.unwrap()["progressed"], false);
        assert_eq!(rt.store.get(&task.id)?, task);
        assert_eq!(rt.store.task_events(&task, "run_interrupted", 2)?.len(), 1);
        assert!(rt.store.read(|db| db.active_runs())?.is_empty());
        assert!(rt.store.read(|db| Ok(db.scalar::<bool>(
            "SELECT state='queued' AND data='{}' FROM telegram_work WHERE id='pending'",
            [],
        )?))?);
        Ok(())
    }
}
