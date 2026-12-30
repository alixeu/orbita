//! Read-only operator inventory. Keep credentials, arbitrary errors, model
//! output and untrusted remote URLs out of the host-facing projection.
use crate::{
    Channel, Runtime,
    github_editor::{self, context},
    settings::{digest, valid_sha},
    store::{EditorJobStatus, EditorTarget, Task},
    workflow::publication,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Unknown,
    Failed,
    Deferred,
    Unbound,
    Ok,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelState {
    pub configured: bool,
    pub repository: Option<String>,
    pub health: Health,
    pub checked: Option<i64>,
    pub retry_at: Option<i64>,
}

fn channel(configured: bool, repository: Option<String>, record: Value) -> ChannelState {
    let result = &record["result"];
    let retry_at = record["retry_at"]
        .as_i64()
        .or_else(|| result["retry_at"].as_i64());
    let health = if !record["error"].is_null()
        || result["ok"] == false
        || result["robots"]["ok"] == false
        || crate::array_items(&result["failed"]).next().is_some()
    {
        Health::Failed
    } else if result["bound"] == false {
        Health::Unbound
    } else if retry_at.is_some()
        || result["polling"] == false
        || crate::array_items(&result["deferred"]).next().is_some()
    {
        Health::Deferred
    } else if result.is_object() && record["at"].is_i64() {
        Health::Ok
    } else {
        Health::Unknown
    };
    ChannelState {
        configured,
        repository,
        health,
        checked: record["at"].as_i64(),
        retry_at,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Recovery {
    pub missing_objects: Vec<String>,
    pub git_objects: Vec<Object>,
    pub session_starts: usize,
    pub starts_without_recording: usize,
    pub pending_external_actions: usize,
    pub snapshot_changed: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Object {
    pub field: String,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    pub exists: bool,
    pub registered: bool,
    pub dirty: bool,
    pub head: Option<String>,
    pub checkpoint: Option<String>,
    pub restoring: bool,
    pub removed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorEntry {
    pub task: String,
    pub version: i64,
    pub target: EditorTarget,
    pub status: EditorJobStatus,
    pub attempts: i64,
    pub retry_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub target: EditorTarget,
    pub version: i64,
    pub number: Option<i64>,
    pub published_at: i64,
    pub verified_at: Option<i64>,
    pub current: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RunRecovery {
    #[default]
    None,
    Busy,
    Available {
        task: String,
        run: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspection {
    pub interrupted: RunRecovery,
    pub id: String,
    pub revision: i64,
    pub generation: i64,
    pub read_only: bool,
    pub recovery: Option<Recovery>,
    pub checkout: Option<Checkout>,
    pub can_restore: bool,
    pub retry_version: Option<i64>,
    pub receipts: Vec<Receipt>,
    fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operations {
    pub channels: BTreeMap<Channel, ChannelState>,
    pub counts: Vec<(EditorJobStatus, i64)>,
    pub jobs: Vec<EditorEntry>,
    pub selected: Option<String>,
    pub task: Option<Inspection>,
    binding: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskOperation {
    RecoverRun,
    Restore,
    RetryEditor,
}

impl Runtime {
    fn operator_binding(&self) -> String {
        let s = &self.settings;
        digest(&json!([
            self.project_id,
            self.root,
            s.policy,
            publication::destination(s),
            s.github_editor.enabled,
            s.github
                .as_ref()
                .map(|g| (&g.repository, &g.branch, &g.operators)),
            s.telegram
                .as_ref()
                .map(|t| (t.chat_id, &t.operators, &t.token_file))
        ]))
    }

    pub fn operations(&self, selected: Option<&str>) -> Result<Operations> {
        self.operations_with_lease(selected, None)
    }

    fn operations_with_lease(
        &self,
        selected: Option<&str>,
        lease: Option<&std::fs::File>,
    ) -> Result<Operations> {
        if let Some(id) = selected {
            ensure!(crate::valid_id(id), "Expected a complete task ID.");
        }
        let s = &self.settings;
        let task = selected.and_then(|id| self.store.get(id).ok().filter(|t| t.id == id));
        let recovery = task.as_ref().and_then(|t| {
            serde_json::from_value::<Recovery>(self.recovery_check(&t.id).ok()?).ok()
        });
        let checkout = task.as_ref().and_then(|t| {
            let w = self.workspace_status(t).ok()?;
            Some(Checkout {
                exists: w.exists,
                registered: w.registered,
                dirty: w.dirty,
                head: w.head.filter(|h| valid_sha(h)),
                restoring: w.retention == "restoring",
                removed: w.retention == "removed",
                checkpoint: t
                    .data
                    .get("worktree_retention")
                    .and_then(|r| r["head_sha"].as_str())
                    .filter(|h| valid_sha(h))
                    .map(str::to_owned),
            })
        });
        self.store.read(|db| {
            let mut channels = BTreeMap::new();
            for kind in Channel::ALL {
                let (configured, repository) = match kind {
                    Channel::Github => (
                        s.github.is_some(),
                        s.github.as_ref().map(|g| g.repository.clone()),
                    ),
                    Channel::GithubEditor if s.github_editor.enabled => {
                        (true, s.github_editor.repository.clone())
                    }
                    Channel::GithubEditor => (false, None),
                    Channel::Telegram => (s.telegram.is_some(), None),
                };
                let record = db.meta(&format!("{}_health", kind.name()))?;
                channels.insert(kind, channel(configured, repository, record));
            }
            let queue = db.editor_queue_summary()?;
            let counts = EditorJobStatus::ALL
                .iter()
                .map(|&status| (status, queue[status.as_str()].as_i64().unwrap_or_default()))
                .collect();
            let jobs = db
                .list_editor_jobs(selected, 50)?
                .into_iter()
                .filter(|j| crate::valid_id(&j.task_id))
                .map(|j| EditorEntry {
                    task: j.task_id,
                    version: j.source_version,
                    target: j.target_type,
                    status: j.status,
                    attempts: j.attempts,
                    retry_at: (j.status == EditorJobStatus::RetryWait).then_some(j.next_retry_at),
                })
                .collect();
            let task = task
                .map(|t| self.inspect_operations(db, t, recovery, checkout, lease))
                .transpose()?;
            Ok(Operations {
                channels,
                counts,
                jobs,
                task,
                selected: selected.map(str::to_owned),
                binding: self.operator_binding(),
            })
        })
    }

    fn inspect_operations(
        &self,
        db: &crate::store::Db<'_>,
        t: Task,
        recovery: Option<Recovery>,
        checkout: Option<Checkout>,
        lease: Option<&std::fs::File>,
    ) -> Result<Inspection> {
        let unchanged = db.get(&t.id).is_ok_and(|current| {
            current.revision == t.revision
                && current.generation == t.generation
                && current.data == t.data
        });
        let read_only = !unchanged
            || !github_editor::eligible_root(&t)
            || self.workflow_status_in(db, &t.id)?["read_only"] == true
            || recovery.as_ref().is_none_or(|r| r.snapshot_changed);
        let can_restore = !read_only
            && t.source == "local"
            && t.data
                .get("worktree_retention")
                .is_some_and(|w| w["available"] == true)
            && (!t.mode.is_brainstorming()
                || t.data.get("brainstorm_owner")
                    == crate::brainstorming::local_actor()?.get("user_id"))
            && checkout
                .as_ref()
                .is_some_and(|w| (!w.exists || w.restoring) && w.checkpoint.is_some());
        let source = context::source(db, &t).ok().map(|s| s.digest);
        let target = context::recommended_target(&t).as_str();
        let version = context::current_source_version(&t);
        let receipts = db
            .list_publications(&t.id)?
            .into_iter()
            .map(|p| {
                let current = !read_only
                    && p.source_version == version
                    && p.target_type == target
                    && source.as_ref() == Some(&p.source_digest)
                    && self
                        .settings
                        .github_editor
                        .repository()
                        .is_some_and(|r| r.eq_ignore_ascii_case(&p.repository));
                Ok(Receipt {
                    target: EditorTarget::parse(&p.target_type)?,
                    version: p.source_version,
                    number: p.remote_number,
                    published_at: p.published_at,
                    verified_at: p.verified_at,
                    current,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let latest = db.latest_editor_root(&t.id)?;
        let retry_version = latest
            .as_ref()
            .filter(|j| {
                !read_only
                    && self.settings.github_editor.enabled
                    && publication::require_destination(self, &t).is_ok()
                    && j.status == EditorJobStatus::Failed
                    && j.generation == t.generation
                    && j.source_version == version
                    && j.target_type.as_str() == target
                    && source.is_some()
                    && j.source_digest == source
                    && !receipts
                        .iter()
                        .any(|p| p.current && p.verified_at.is_some())
            })
            .map(|_| version);
        let fingerprint = digest(&json!([
            t.data,
            t.created_at,
            t.phase,
            source,
            latest.map(|j| j.id)
        ]));
        Ok(Inspection {
            interrupted: if read_only {
                RunRecovery::None
            } else {
                self.run_recovery(db, &t, lease)?
            },
            id: t.id,
            revision: t.revision,
            generation: t.generation,
            read_only,
            recovery,
            checkout,
            can_restore,
            retry_version,
            receipts,
            fingerprint,
        })
    }

    // A running receipt alone cannot distinguish a crash from a live scheduler.
    // Probe without fencing or recovering anything. The action takes the lease again.
    fn run_recovery(
        &self,
        db: &crate::store::Db<'_>,
        root: &Task,
        lease: Option<&std::fs::File>,
    ) -> Result<RunRecovery> {
        if root.terminal() || self.stopped() || db.meta("scheduler_paused")? == true {
            return Ok(RunRecovery::None);
        }
        let mut task = root.clone();
        while task.phase == "children" {
            let child = db.get(crate::string(&task.data, "active_child")?)?;
            ensure!(
                child.parent_id.as_ref() == Some(&task.id),
                "Invalid active subtask."
            );
            db.require_runnable(&child)?;
            task = child;
        }
        if task.terminal() || db.step_available(&task)? {
            return Ok(RunRecovery::None);
        }
        for entry in db.active_runs()? {
            if entry["task_id"] == task.id
                && entry["revision"] == task.revision
                && entry["generation"] == task.generation
                && entry["phase"] == task.phase
            {
                if lease.is_none()
                    && crate::state::try_runtime_lock(&self.store.directory)?.is_none()
                {
                    return Ok(RunRecovery::Busy);
                }
                return Ok(RunRecovery::Available {
                    task: task.id,
                    run: crate::string(&entry, "id")?.to_owned(),
                });
            }
        }
        Ok(RunRecovery::None)
    }

    pub fn run_operator_channels(
        &self,
        review: &Operations,
        selected: &BTreeSet<Channel>,
    ) -> Result<Option<Value>> {
        let current = self.operations(review.selected.as_deref())?;
        ensure!(
            current.binding == review.binding
                && !selected.is_empty()
                && selected.iter().all(|kind| {
                    review.channels.get(kind).is_some_and(|c| c.configured)
                        && current.channels.get(kind).is_some_and(|c| c.configured)
                }),
            "Channel configuration changed or unavailable."
        );
        ensure!(
            review.selected.is_none()
                || (current.task == review.task
                    && current.task.as_ref().is_some_and(|t| !t.read_only)),
            "Selected task is stale or unavailable."
        );
        self.run_channels_once(selected)
    }

    pub fn apply_task_operation(&self, review: &Operations, action: TaskOperation) -> Result<()> {
        let task = review.task.as_ref().context("Missing task inspection.")?;
        if action == TaskOperation::RecoverRun {
            ensure!(
                review.selected.as_ref() == Some(&task.id)
                    && matches!(task.interrupted, RunRecovery::Available { .. }),
                "No interrupted run to recover."
            );
        }
        let lease = if matches!(
            action,
            TaskOperation::RetryEditor | TaskOperation::RecoverRun
        ) {
            Some(crate::state::runtime_lock(&self.store.directory)?)
        } else {
            None
        };
        let live = self.operations_with_lease(Some(&task.id), lease.as_ref())?;
        ensure!(
            live.binding == review.binding && live.task.as_ref() == Some(task) && !task.read_only,
            "Task or settings changed. Refresh before continuing."
        );
        match action {
            TaskOperation::RecoverRun => {
                self.guard()?;
                let RunRecovery::Available { task, run } = &task.interrupted else {
                    anyhow::bail!("No interrupted run to recover.");
                };
                self.store.recover_runs_while(
                    Some((task, run)),
                    || !self.stopped(),
                    |task, run| self.interrupted_checkpoint(task, run),
                )?;
            }
            TaskOperation::Restore => {
                ensure!(task.can_restore, "No recoverable local checkpoint.");
                self.continue_workspace(&task.id)?;
            }
            TaskOperation::RetryEditor => {
                ensure!(
                    task.retry_version.is_some(),
                    "No current failed Editor job."
                );
                let result = github_editor::sync_task(self, &task.id)?;
                ensure!(result["ok"] == true, "Editor did not confirm publication.");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        store::{NewEditorJob, NewPublication},
        test_support::{init_repo, local_runtime},
    };

    const CONFIG: &str = "[pi]\nmodel='fixture/test'\nbinary='/usr/bin/false'\n[github_editor]\nenabled=true\nrepository='owner/repo'\nideas_category_id='DIC_fixture'\n";

    #[test]
    fn operator_channels_require_availability_in_the_review_too() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), CONFIG)?;
        rt.store
            .set_meta("github_editor_health", &json!({"retry_at":i64::MAX}))?;
        let mut review = rt.operations(None)?;
        let selected = BTreeSet::from([Channel::GithubEditor]);
        review
            .channels
            .get_mut(&Channel::GithubEditor)
            .unwrap()
            .configured = false;
        assert!(rt.run_operator_channels(&review, &selected).is_err());
        review.channels.remove(&Channel::GithubEditor);
        assert!(rt.run_operator_channels(&review, &selected).is_err());
        Ok(())
    }

    #[test]
    fn missing_task_unconfigured_channels_and_redacted_health() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), CONFIG)?;
        rt.store.write(|db| {
            db.set_meta(
                "github_health",
                &json!({"at":1,"result":{"robots":{"ok":false}}}),
            )?;
            db.set_meta(
                "github_editor_health",
                &json!({"at":42,"result":{"ok":true,"deferred":[{"error":"private-token"}]}}),
            )?;
            db.set_meta(
                "telegram_health",
                &json!({"at":20,"error":"private-token","retry_at":100}),
            )
        })?;
        let review = rt.operations(None)?;
        let github = &review.channels[&Channel::Github];
        let editor = &review.channels[&Channel::GithubEditor];
        let telegram = &review.channels[&Channel::Telegram];
        assert!(!github.configured && editor.configured && !telegram.configured);
        assert_eq!(github.health, Health::Failed);
        assert_eq!(editor.health, Health::Deferred);
        assert_eq!(telegram.health, Health::Failed);
        assert_eq!(telegram.retry_at, Some(100));
        assert!(!format!("{review:?}").contains("private-token"));
        assert!(
            rt.run_operator_channels(&review, &BTreeSet::from([Channel::Github]))
                .is_err()
        );
        assert!(rt.run_operator_channels(&review, &BTreeSet::new()).is_err());
        assert!(rt.operations(Some("abcdef")).is_err());
        let missing = rt.operations(Some(&crate::id()))?;
        assert!(missing.task.is_none());
        assert!(
            rt.run_operator_channels(&missing, &BTreeSet::from([Channel::GithubEditor]))
                .is_err()
        );
        assert!(
            rt.apply_task_operation(&missing, TaskOperation::Restore)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn interrupted_run_recovery_requires_a_free_lease_and_the_reviewed_run() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), "[pi]\nbinary='/usr/bin/false'\n")?;
        let task = rt
            .store
            .write(|db| db.add_description("Recover this task only"))?;
        let inspect = || rt.operations(Some(&task.id));
        let idle = inspect()?;
        assert_eq!(idle.task.as_ref().unwrap().interrupted, RunRecovery::None);
        let run = rt.store.write(|db| db.start(&task))?;
        let lease = crate::state::runtime_lock(&rt.store.directory)?;
        assert_eq!(inspect()?.task.unwrap().interrupted, RunRecovery::Busy);
        drop(lease);
        let review = inspect()?;
        assert_eq!(
            review.task.as_ref().unwrap().interrupted,
            RunRecovery::Available {
                task: task.id.clone(),
                run: run.clone(),
            }
        );
        assert_eq!(rt.store.read(|db| db.active_runs())?.len(), 1);
        let recover = |inventory| rt.apply_task_operation(inventory, TaskOperation::RecoverRun);
        assert!(recover(&idle).is_err());
        let lease = crate::state::runtime_lock(&rt.store.directory)?;
        assert!(recover(&review).is_err());
        drop(lease);
        let other = rt.store.write(|db| {
            db.abandon(&run)?;
            db.start(&task)?;
            db.start(&db.add_description("Unrelated task")?)
        })?;
        assert!(recover(&review).is_err());
        let current = inspect()?;
        rt.store.set_meta("scheduler_paused", &json!(true))?;
        assert!(recover(&current).is_err());
        rt.store.set_meta("scheduler_paused", &json!(false))?;
        recover(&current)?;
        assert!(recover(&current).is_err());
        let remaining = rt.store.read(|db| db.active_runs())?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0]["id"], other);
        assert_eq!(rt.store.task_events(&task, "run_interrupted", 2)?.len(), 1);
        assert_eq!(rt.store.get(&task.id)?, task);
        Ok(())
    }

    #[test]
    fn interrupted_run_recovery_follows_only_the_active_child() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), "[pi]\nbinary='/usr/bin/false'\n")?;
        let (root, child, run) = rt.store.write(|db| {
            let root = db.add_description("Deliver both changes")?;
            let root = db.split_task(
                &root,
                &[crate::settings::spec_from_text("Implement first change")?],
                json!({"base":"sha0"}),
                json!({}),
                &db.start(&root)?,
            )?;
            let child = db.get(crate::string(&root.data, "active_child")?)?;
            let run = db.start(&child)?;
            Ok((root, child, run))
        })?;
        let review = rt.operations(Some(&root.id))?;
        assert_eq!(
            review.task.as_ref().unwrap().interrupted,
            RunRecovery::Available {
                task: child.id.clone(),
                run,
            }
        );
        rt.apply_task_operation(&review, TaskOperation::RecoverRun)?;
        assert_eq!(rt.store.task_events(&child, "run_interrupted", 2)?.len(), 1);
        assert!(
            rt.store
                .task_events(&root, "run_interrupted", 2)?
                .is_empty()
        );
        assert_eq!(rt.workflow_status(&root.id)?["can_advance"], true);
        Ok(())
    }

    #[test]
    fn vanished_worktree_requires_fresh_review_and_restores_its_owned_checkpoint() -> Result<()> {
        use crate::workspace::git_text;
        use std::fs;
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        init_repo(root)?;
        fs::write(root.join(".loop.toml"), "[project]\nallowed_paths=['**']\n")?;
        fs::write(root.join("tracked"), "original")?;
        git_text(root, &["add", "tracked"])?;
        git_text(root, &["commit", "-qm", "initial"])?;
        let rt = Runtime::for_test(root)?;
        let task = rt
            .store
            .write(|db| db.add_description("Restore local checkpoint"))?;
        let base = rt.base()?.unwrap();
        let tree = rt.task_worktree(&task, &base)?;
        let path = tree.as_ref().to_owned();
        drop(tree);
        let old = rt.operations(Some(&task.id))?;
        assert!(!old.task.as_ref().unwrap().can_restore);
        fs::rename(&path, root.join("missing"))?;
        assert!(
            rt.apply_task_operation(&old, TaskOperation::Restore)
                .is_err()
        );
        assert!(!path.exists());
        let review = rt.operations(Some(&task.id))?;
        assert!(review.task.as_ref().unwrap().can_restore, "{review:?}");
        rt.apply_task_operation(&review, TaskOperation::Restore)?;
        assert_eq!(fs::read_to_string(path.join("tracked"))?, "original");
        assert!(
            rt.apply_task_operation(&review, TaskOperation::Restore)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn current_job_and_verified_receipt_have_distinct_lifetimes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        init_repo(dir.path())?;
        let rt = local_runtime(dir.path(), CONFIG)?;
        let task = rt
            .store
            .write(|db| db.add_topic("Test an Editor receipt"))?;
        let version = context::current_source_version(&task);
        let source = rt.store.read(|db| context::source(db, &task))?.digest;
        let job = rt.store.write(|db| {
            let job = db.enqueue_editor_job(&NewEditorJob {
                task_id: task.id.clone(),
                parent_id: None,
                depth: 0,
                event_type: "topic_created".into(),
                target_type: EditorTarget::Discussion,
                source_version: version,
                source_digest: Some(source.clone()),
                generation: task.generation,
                priority: 5,
                brief: None,
            })?;
            db.retry_editor_job(&job.id, 999, "private-token")
        })?;
        let review = rt.operations(Some(&task.id))?;
        let selected = review.task.as_ref().unwrap();
        assert!(selected.recovery.is_some());
        assert!(!selected.checkout.as_ref().unwrap().exists);
        assert!(!selected.can_restore && selected.retry_version.is_none());
        assert_eq!(review.jobs[0].retry_at, Some(999));
        assert!(review.counts.contains(&(EditorJobStatus::RetryWait, 1)));
        assert!(
            rt.apply_task_operation(&review, TaskOperation::Restore)
                .is_err()
        );
        rt.store.write(|db| {
            db.set_editor_job_status(
                &job.id,
                EditorJobStatus::Failed,
                None,
                None,
                None,
                Some("private-token"),
            )
        })?;
        let failed = rt.operations(Some(&task.id))?;
        assert_eq!(failed.task.as_ref().unwrap().retry_version, Some(version));
        let receipt = rt.store.write(|db| {
            db.upsert_publication(&NewPublication {
                task_id: task.id.clone(),
                repository: "owner/repo".into(),
                target_type: "discussion".into(),
                remote_id: None,
                remote_number: Some(7),
                remote_url: "https://example.invalid/?private-token".into(),
                source_version: version,
                source_digest: source,
                publication_digest: "digest".into(),
                title: "private-token".into(),
                telegram_summary: "private-token".into(),
                review_verdict: None,
                assets_json: String::new(),
                verified_at: None,
            })
        })?;
        let unverified = rt.operations(Some(&task.id))?;
        assert_eq!(unverified.task.unwrap().receipts[0].verified_at, None);
        rt.store
            .write(|db| db.mark_publication_verified(&receipt.id, 123))?;
        let latest = rt.operations(Some(&task.id))?;
        assert!(!format!("{latest:?}").contains("private-token"));
        let inspection = latest.task.unwrap();
        assert_eq!(inspection.retry_version, None);
        assert!(inspection.receipts[0].current);
        assert_eq!(inspection.receipts[0].verified_at, Some(123));
        assert!(
            rt.apply_task_operation(&failed, TaskOperation::RetryEditor)
                .is_err()
        );
        Ok(())
    }
}
