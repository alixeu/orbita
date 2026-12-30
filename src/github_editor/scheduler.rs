//! Asynchronous background scheduler for `github_editor`.
//!
//! Enqueues pending jobs for task milestones without running network or LLM
//! calls inside SQLite transactions or blocking main research/development loops.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::context;
use super::publication;
use super::recovery::{self, FailureDisposition};
use super::session::{self, SessionOutcome};
use crate::store::{Db, EditorJob, EditorJobStatus, EditorTarget, NewEditorJob, Task, TaskMode};
use crate::{Runtime, now};

const MAX_JOBS_PER_SYNC: usize = 4;

fn root_job(
    db: &Db<'_>,
    task: &Task,
    version: i64,
    source: &context::Source,
) -> Result<NewEditorJob> {
    let (milestone, mut priority) = event_for_task(task);
    let event_type = if source.event_id > 0 && !task.terminal() {
        let kind: String = db.scalar("SELECT kind FROM events WHERE id=?", [source.event_id])?;
        if matches!(kind.as_str(), "decision_requested" | "decision_answered") {
            priority = 100;
        }
        kind
    } else {
        milestone.to_owned()
    };
    Ok(NewEditorJob {
        task_id: task.id.clone(),
        parent_id: None,
        depth: 0,
        event_type,
        target_type: match task.mode {
            TaskMode::Brainstorming => EditorTarget::Discussion,
            TaskMode::Development => EditorTarget::Issue,
        },
        source_version: version,
        source_digest: Some(source.digest.clone()),
        generation: task.generation,
        priority,
        brief: None,
    })
}

fn event_for_task(task: &Task) -> (&'static str, i64) {
    if task.mode == TaskMode::Brainstorming {
        if task.data["brainstorm_decision"]["kind"] == "final" {
            ("decision_recorded", 90)
        } else if task.data["brainstorm_prompt"]["kind"] == "final" {
            ("draft_frozen", 100)
        } else if task.data["brainstorm_review"].is_object() {
            ("review_completed", 80)
        } else if task.data["research_outline"].is_object() {
            ("plan_updated", 40)
        } else {
            ("topic_created", 50)
        }
    } else if task.phase == "done" && task.data["merge_commit"].is_string() {
        ("pr_merged", 85)
    } else if task.data["pr"].is_number() {
        ("pr_updated", 60)
    } else if task.data["review"].is_object() {
        ("review_completed", 75)
    } else {
        ("development_started", 50)
    }
}

const ACTIVATION_PREFIX: &str = "editor_hook:";

fn activation_key(task: &Task) -> String {
    format!("{ACTIVATION_PREFIX}{}", task.id)
}

fn activation(task: &Task) -> Value {
    json!({
        "created_at":task.created_at,
        "revision":task.revision,
        "workflow_digest":task.data.get("agent_workflow_digest"),
    })
}

/// Only the lifecycle dispatcher may activate an editor, after matching
/// the event, role and (for tool hooks) tool in the frozen workflow.
pub(crate) fn workflow_sync(rt: &Runtime, task: &Task) -> Result<()> {
    if !rt.settings.github_editor.enabled {
        return Ok(());
    }
    rt.store.write(|db| {
        let current = db.get(&task.id)?;
        ensure!(
            current.revision == task.revision
                && current.generation == task.generation
                && crate::workflow::same_binding(&current, task),
            crate::store::StaleTask(task.id.clone())
        );
        let root = db.root_task(&current)?;
        if super::require_editor(rt, &root).is_err() || !context::sync_configured(&root)? {
            return Ok(());
        }
        // Commit the activation with the job. A job alone could come from
        // manual sync or required delivery. Neither subscribes to updates.
        enqueue_current(db, &root)?;
        db.set_meta(&activation_key(&root), &activation(&root))
    })
}

/// Decision events can arrive while the originating tool is still waiting.
pub(crate) fn wake_editor(rt: &Runtime, task: &Task) -> Result<()> {
    if !rt.settings.github_editor.enabled {
        return Ok(());
    }
    rt.store.write(|db| {
        let current = db.get(&task.id)?;
        let root = db.root_task(&current)?;
        if db.meta(&activation_key(&root))? == activation(&root) {
            refresh(rt, db, &root)?;
        }
        Ok(())
    })
}

fn refresh(rt: &Runtime, db: &Db<'_>, task: &Task) -> Result<bool> {
    // Skip an invalid binding without aborting the scan of healthy roots.
    if super::require_editor(rt, task).is_err() || !context::sync_configured(task)? {
        return Ok(false);
    }
    enqueue_current(db, task)
}

fn enqueue_current(db: &Db<'_>, task: &Task) -> Result<bool> {
    let version = context::current_source_version(task);
    let source = context::source(db, task)?;
    if db
        .verified_publication_exact(
            &task.id,
            context::recommended_target(task).as_str(),
            version,
            &source.digest,
        )?
        .is_some()
    {
        return Ok(false);
    }
    let before = db.latest_editor_root(&task.id)?;
    if before.as_ref().is_some_and(|job| {
        job.status == EditorJobStatus::Failed
            && job.source_version == version
            && job.source_digest.as_ref() == Some(&source.digest)
    }) {
        // Exhausted retries require a new source or an explicit manual sync.
        return Ok(false);
    }
    let job = db.enqueue_editor_job(&root_job(db, task, version, &source)?)?;
    Ok(before.is_none_or(|prev| prev.id != job.id))
}

/// Catch up active editors and required publication waits after a restart.
pub(crate) fn enqueue_missing_jobs(rt: &Runtime) -> Result<usize> {
    if !rt.settings.github_editor.enabled {
        return Ok(0);
    }
    rt.store.write(|db| {
        // Required publication waits can precede the first hook activation.
        let candidates: Vec<(Task, Value)> = db.rows(
            "SELECT t.*, m.value AS editor_activation FROM tasks t
             LEFT JOIN metadata m ON m.key=?1 || t.id AND json_valid(m.value)
             WHERE t.parent_id IS NULL AND (m.key IS NOT NULL OR t.phase='waiting')
             ORDER BY t.created_at,t.rowid",
            [ACTIVATION_PREFIX],
            |row| Ok((Task::from_row(row)?, row.get("editor_activation")?)),
        )?;
        let mut enqueued = 0;
        for (task, saved) in candidates {
            if (crate::workflow::publication::waiting(&task) || saved == activation(&task))
                && refresh(rt, db, &task)?
            {
                enqueued += 1;
            }
        }
        Ok(enqueued)
    })
}

/// Enqueue and immediately process a single task via `github_editor`.
pub(crate) fn sync_task(rt: &Runtime, task_id_prefix: &str) -> Result<Value> {
    ensure!(
        rt.settings.github_editor.enabled,
        "Enable [github_editor] in .loop.toml before syncing."
    );
    let task = rt.store.get(task_id_prefix)?;
    if let Err(error) = super::require_editor(rt, &task) {
        // Only reconcile previously issued writes. Do not resume a batch,
        // start a session or settle a workflow with an invalid binding.
        if !task.historical_workspace()
            && task.parent_id.is_none()
            && crate::workspace::root_task_id(&task) == task.id
            && let Some(url) = publication::reconcile_before_editor(rt, &task)?
        {
            return Ok(json!({"ok":true,"task_id":task.id,"url":url,"reused_remote":true}));
        }
        return Err(error);
    }
    let (job, receipt) = rt.store.write(|db| {
        let task = db.get(&task.id)?;
        super::require_editor(rt, &task)?;
        let version = context::current_source_version(&task);
        let source = context::source(db, &task)?;
        let receipt = db.verified_publication_exact(
            &task.id,
            context::recommended_target(&task).as_str(),
            version,
            &source.digest,
        )?;
        if let Some(publication) = &receipt {
            ensure!(
                rt.settings
                    .github_editor
                    .repository()
                    .is_some_and(|repo| repo.eq_ignore_ascii_case(&publication.repository)),
                "Publication repository changed."
            );
            return Ok((None, receipt));
        }
        let job = db.enqueue_editor_job(&root_job(db, &task, version, &source)?)?;
        Ok((Some(job), receipt))
    })?;
    let settle = || -> Result<()> {
        if crate::workflow::publication::waiting(&task) {
            if rt.recover_required_publication(&task.id)? {
                rt.recover_workflow_endings()?;
            }
            ensure!(
                !crate::workflow::publication::waiting(&rt.store.get(&task.id)?),
                "The publication or delivery evidence still requires verification."
            );
        }
        Ok(())
    };
    if let Some(publication) = receipt {
        settle()?;
        return Ok(
            json!({"ok":true,"job_id":job.map(|j| j.id),"task_id":task.id,"url":publication.remote_url,"reused_remote":true}),
        );
    }
    let job = job.context("Expected an editor job without a publication receipt.")?;
    let job = rt.store.write(|db| db.claim_editor_job(&job.id))?;
    match execute_claimed(rt, &job) {
        Ok(url) => {
            settle()?;
            Ok(json!({"ok": true, "job_id": job.id, "task_id": job.task_id, "url": url}))
        }
        Err(error) => {
            let (msg, _) = record_failure(rt, &job, &error)?;
            Ok(json!({"ok": false, "job_id": job.id, "task_id": job.task_id, "error": msg}))
        }
    }
}

/// A restart can invalidate a queued binding. Leave it pending for a
/// corrected configuration without spending attempts or a healthy job's slot.
pub(super) fn claim_ready(rt: &Runtime) -> Result<Option<EditorJob>> {
    rt.store.write(|db| {
        db.claim_next_editor_job_if(now(), |task| super::require_editor(rt, task).is_ok())
    })
}

/// One tick of the asynchronous `Channel::GithubEditor` background worker.
pub(crate) fn sync_once(rt: &Runtime) -> Result<Value> {
    if !rt.settings.github_editor.enabled {
        return Ok(json!({"ok": true, "enabled": false}));
    }
    let enqueued = enqueue_missing_jobs(rt)?;
    let mut published = 0usize;
    let mut deferred = Vec::new();
    let mut failed = Vec::new();

    for _ in 0..MAX_JOBS_PER_SYNC {
        if rt.stopped() {
            break;
        }
        let Some(job) = claim_ready(rt)? else {
            break;
        };
        match execute_claimed(rt, &job) {
            Ok(_) => published += 1,
            Err(error) => {
                let (msg, retry_at) = record_failure(rt, &job, &error)?;
                let mut entry = json!({"job_id": job.id, "task_id": job.task_id, "error": msg});
                if let Some(at) = retry_at {
                    entry["retry_at"] = json!(at);
                    deferred.push(entry);
                } else {
                    failed.push(entry);
                }
            }
        }
    }

    let ok = failed.is_empty();
    let queue = rt.store.read(|db| db.editor_queue_summary())?;
    Ok(json!({
        "ok": ok,
        "enqueued": enqueued,
        "published": published,
        "deferred": deferred,
        "failed": failed,
        "queue": queue,
    }))
}

fn record_failure(
    rt: &Runtime,
    job: &EditorJob,
    error: &anyhow::Error,
) -> Result<(String, Option<i64>)> {
    let safe = recovery::format_safe_error(error);
    if rt.store.read(|db| db.get_editor_job(&job.id))?.status == EditorJobStatus::Superseded {
        return Ok((safe, None));
    }
    if !rt
        .store
        .read(|db| db.editor_attempt_recorded(&job.id, job.attempts.max(1)))?
    {
        let message = safe.to_ascii_lowercase();
        let (termination, validation, remote_action, observed) =
            if message.contains("without calling submit_publication") {
                (
                    "missing_submit_publication",
                    "not_recorded",
                    "none",
                    Some("missing_submit_publication"),
                )
            } else if message.contains("publication uncertain") {
                (
                    "remote_uncertain",
                    "not_recorded",
                    "uncertain",
                    Some("remote_lookup_incomplete"),
                )
            } else {
                ("unknown", "not_recorded", "not_recorded", None)
            };
        rt.store.write(|db| {
            db.append_editor_attempt(
                &job.id,
                &crate::store::EditorAttemptNote {
                    n: job.attempts.max(1),
                    role: &job.role,
                    termination,
                    validation,
                    tool_sequence: &[],
                    remote_action,
                    observed,
                },
            )
        })?;
    }
    let disposition = if super::eligible_root(&rt.store.get(&job.task_id)?) {
        recovery::classify_failure(error, job.attempts, now())
    } else {
        FailureDisposition::Permanent { error: safe }
    };
    match disposition {
        FailureDisposition::Retry {
            next_retry_at,
            error,
        } => {
            rt.store
                .write(|db| db.retry_editor_job(&job.id, next_retry_at, &error))?;
            Ok((error, Some(next_retry_at)))
        }
        FailureDisposition::Permanent { error } => {
            rt.store.write(|db| {
                db.set_editor_job_status(
                    &job.id,
                    EditorJobStatus::Failed,
                    None,
                    None,
                    None,
                    Some(&error),
                )
            })?;
            Ok((error, None))
        }
    }
}

fn execute_claimed(rt: &Runtime, job: &EditorJob) -> Result<String> {
    execute_with(rt, job, session::run_job)
}

pub(super) fn execute_with(
    rt: &Runtime,
    job: &EditorJob,
    launch: impl FnOnce(&Runtime, &EditorJob, &Task) -> Result<SessionOutcome>,
) -> Result<String> {
    // A successor may supersede an active job. Keep the shared Pi session
    // single-writer across processes, even while the old turn winds down.
    let key = crate::settings::digest(&json!([
        "editor-thread",
        job.task_id,
        job.target_type.as_str()
    ]));
    let _thread = rt.store.lock(&key[..32])?;
    let task = rt
        .store
        .get(&job.task_id)
        .context("Missing task for GitHub Editor job.")?;
    super::require_editor(rt, &task)?;
    ensure!(
        job.source_version == context::current_source_version(&task)
            && job.source_digest.as_deref()
                == Some(
                    rt.store
                        .read(|db| Ok(context::source(db, &task)?.digest))?
                        .as_str()
                ),
        "Editor job superseded by a different source version or digest."
    );
    // A verified current digest, or a remote object that already matches the
    // pending submission, must not be written again. An inconclusive lookup
    // stops before the model can submit.
    let outcome = if let Some(remote_url) = publication::reconcile_before_editor(rt, &task)? {
        rt.store.write(|db| {
            db.append_editor_attempt(
                &job.id,
                &crate::store::EditorAttemptNote {
                    n: job.attempts.max(1),
                    role: &job.role,
                    termination: "reconciled",
                    validation: "passed",
                    tool_sequence: &[],
                    remote_action: "confirmed",
                    observed: Some("read_back"),
                },
            )
        })?;
        SessionOutcome::Published {
            session_id: None,
            remote_url,
        }
    } else if let Some(remote_url) = publication::resume_workflow(rt, &task)? {
        SessionOutcome::Published {
            session_id: None,
            remote_url,
        }
    } else {
        super::require_source(
            rt,
            &task.id,
            job.source_version,
            job.source_digest
                .as_deref()
                .context("Missing Editor source digest.")?,
        )?;
        launch(rt, job, &task)?
    };
    match outcome {
        SessionOutcome::Published {
            session_id,
            remote_url,
        } => {
            rt.store.write(|db| {
                db.set_editor_job_status(
                    &job.id,
                    EditorJobStatus::Published,
                    session_id.as_deref(),
                    None,
                    Some(&remote_url),
                    None,
                )
            })?;
            Ok(remote_url)
        }
        SessionOutcome::SubtaskCompleted => {
            anyhow::bail!("Unexpected subtask completion in root editor scheduler.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::test_support::local_runtime;
    use crate::workflow::{config, decision, lifecycle, publication as delivery};

    const EDITOR: &str = "[pi]\nmodel='fixture/test'\nbinary='/usr/bin/false'\n[github_editor]\nenabled=true\nrepository='acme/repo'\nideas_category_id='DIC_category'\n";

    fn topic(rt: &Runtime, hooks: Value, role_hooks: Value, required: bool) -> Result<Task> {
        let definition = json!({"name":"notes", "entry":"author", "hooks":hooks, "roles":{
            "author":{"prompt":"Write a note.","hooks":{"after_agent":[{"handler":"agent:reviewer"}]}},
            "reviewer":{"prompt":"Check the note."},
            "analyst":{"prompt":"Find evidence.","hooks":role_hooks}
        }});
        let snapshot = config::load_text(&rt.root.join("notes.json"), &definition.to_string())?;
        let mut data = json!({"agent_workflow":snapshot});
        if required {
            data["require_publication"] = json!(true);
            data["publication_destination"] = delivery::destination(&rt.settings);
        }
        rt.store.write(|db| {
            db.add_local_mode(
                &TaskMode::Brainstorming.spec_from_text("Write notes.")?,
                data,
                TaskMode::Brainstorming,
            )
        })
    }

    #[test]
    fn scan_and_decision_cannot_activate_a_declared_hook() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), EDITOR)?;
        let task = rt
            .store
            .write(|db| db.add_topic("Wait for an actual hook"))?;
        assert_eq!(enqueue_missing_jobs(&rt)?, 0);
        decision::sync(&rt, &task);
        assert!(
            rt.store
                .read(|db| db.latest_editor_root(&task.id))?
                .is_none()
        );
        let run = rt.store.write(|db| db.start(&task))?;
        lifecycle::workflow(&rt, &task, &run, "before_workflow")?;
        assert!(
            rt.store
                .read(|db| db.latest_editor_root(&task.id))?
                .is_some()
        );

        // A different valid snapshot with the same task id and revision must
        // neither inherit the old activation nor launch the old pending job.
        let replacement = topic(
            &rt,
            json!({"after_workflow":[{"handler":"github_sync"}]}),
            json!({}),
            false,
        )?;
        let changed = rt.store.write(|db| {
            db.execute(
                "UPDATE tasks SET data=json_set(data,'$.agent_workflow',json(?1),'$.agent_workflow_digest',?2) WHERE id=?3",
                rusqlite::params![replacement.data["agent_workflow"], replacement.data["agent_workflow_digest"].as_str().unwrap(), task.id],
            )?;
            db.get(&task.id)
        })?;
        rt.validate_workflow(&changed)?;
        decision::sync(&rt, &changed);
        assert_eq!(enqueue_missing_jobs(&rt)?, 0);
        let stale = claim_ready(&rt)?.unwrap();
        assert!(execute_with(&rt, &stale, |_, _, _| panic!("launched a stale editor")).is_err());
        assert!(claim_ready(&rt)?.is_none());
        Ok(())
    }

    #[test]
    fn only_a_matching_role_tool_and_boundary_activate_the_frozen_revision() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), EDITOR)?;
        let task = topic(
            &rt,
            json!({}),
            json!({"after_tool":[{"handler":"github_sync","tool":"update_plan","async":true}]}),
            false,
        )?;
        let run = rt.store.write(|db| db.start(&task))?;
        let emit = |phase, tool, event| {
            lifecycle::agent(
                &rt,
                &task,
                &run,
                phase,
                &json!({"workflow_role":"analyst","tool":tool,"tool_call_id":"plan-1","session_id":"session"}),
                event,
                &rt.root.join("session.jsonl"),
                &rt.root,
                "fixture/test",
            )
        };
        lifecycle::workflow(&rt, &task, &run, "before_workflow")?;
        emit("brainstorm_overall", "update_plan", "after_tool")?;
        emit("research_analyze", "read", "after_tool")?;
        emit("research_analyze", "update_plan", "before_tool")?;
        rt.store
            .event("decision_requested", json!({}), Some(&task), Some(&run))?;
        decision::sync(&rt, &task);
        assert_eq!(enqueue_missing_jobs(&rt)?, 0);
        assert!(
            rt.store
                .read(|db| db.latest_editor_root(&task.id))?
                .is_none()
        );
        for _ in 0..2 {
            emit("research_analyze", "update_plan", "after_tool")?;
        }
        assert_eq!(rt.store.task_events(&task, "workflow_hook", 10)?.len(), 1);
        assert_eq!(
            rt.store
                .read(|db| db.list_editor_jobs(Some(&task.id), 10))?
                .len(),
            1
        );
        drop(rt);

        let rt = local_runtime(dir.path(), EDITOR)?;
        rt.store
            .event("todo_list_updated", json!({"todos":[]}), Some(&task), None)?;
        assert_eq!(enqueue_missing_jobs(&rt)?, 1);
        let revised = rt
            .store
            .write(|db| db.revise(&task, &task.mode.spec_from_text("Revise notes.")?, None))?;
        assert_ne!(revised.revision, task.revision);
        assert!(workflow_sync(&rt, &task).is_err());
        decision::sync(&rt, &revised);
        assert_eq!(enqueue_missing_jobs(&rt)?, 0);
        assert_eq!(
            rt.store
                .read(|db| db.list_editor_jobs(Some(&task.id), 10))?
                .len(),
            2
        );
        Ok(())
    }

    #[test]
    fn after_workflow_only_allows_required_wait_before_the_hook() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), EDITOR)?;
        let after = json!({"after_workflow":[{"handler":"github_sync","async":true}]});
        let optional = topic(&rt, after.clone(), json!({}), false)?;
        let required = topic(&rt, after, json!({}), true)?;
        let plain = topic(&rt, json!({}), json!({}), false)?;
        for task in [&optional, &required, &plain] {
            rt.store.event("review", json!({}), Some(task), None)?;
            decision::sync(&rt, task);
        }
        assert_eq!(enqueue_missing_jobs(&rt)?, 0);
        assert!(claim_ready(&rt)?.is_none());
        let manifest = json!({
            "format":1, "base":"a".repeat(40), "summary":"Notes",
            "paths":["notes.md"], "citations":[]
        });
        let docs = json!({"notes.md":"The note.","loop-manifest.json":manifest.to_string()});
        let prompt = json!({
            "id":"abcdef123456", "kind":"final", "version":1, "question":"Approve?",
            "documents":docs, "digest":crate::brainstorming::document_digest(&docs)?, "optional":true
        });
        let deliver = |task: &Task| {
            rt.store
                .write(|db| crate::brainstorming::test_delivery(db, task, &prompt))
        };
        let parked = deliver(&required)?;
        assert!(delivery::waiting(&parked));
        assert!(
            rt.store
                .task_events(&parked, "workflow_hook", 1)?
                .is_empty()
        );
        decision::sync(&rt, &parked);
        assert!(claim_ready(&rt)?.is_none());
        assert_eq!(enqueue_missing_jobs(&rt)?, 1);
        assert_eq!(claim_ready(&rt)?.unwrap().task_id, required.id);
        assert!(!rt.recover_required_publications()?);
        assert!(delivery::waiting(&rt.store.get(&required.id)?));
        let done = deliver(&optional)?;
        assert_eq!(enqueue_missing_jobs(&rt)?, 0);
        lifecycle::workflow(&rt, &done, "", "after_workflow")?;
        assert_eq!(claim_ready(&rt)?.unwrap().task_id, optional.id);
        assert!(claim_ready(&rt)?.is_none());
        Ok(())
    }

    #[test]
    fn missing_or_invalid_snapshot_cannot_launch_recover_or_block_the_queue() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(
            directory.path(),
            "[pi]\nmodel='fixture/test'\n[github_editor]\nenabled=true\nrepository='acme/repo'\nideas_category_id='DIC_category'\n",
        )?;
        for change in [
            "json_remove(data,'$.agent_workflow')",
            "json_set(data,'$.agent_workflow.digest','invalid')",
        ] {
            let task = rt.store.write(|db| db.add_topic("Legacy job"))?;
            workflow_sync(&rt, &task)?;
            let job = rt
                .store
                .write(|db| db.claim_next_editor_job(now()))?
                .unwrap();
            rt.store.write(|db| {
                db.execute(
                    &format!("UPDATE tasks SET data={change} WHERE id=?"),
                    [&task.id],
                )?;
                assert_eq!(db.recover_stale_editor_jobs(now())?, 0);
                assert_eq!(db.get_editor_job(&job.id)?, job);
                assert!(context::source(db, &task).is_err());
                Ok(())
            })?;
            assert!(
                execute_with(&rt, &job, |_, _, _| panic!("launched a historical editor")).is_err()
            );
            assert!(sync_task(&rt, &task.id).is_err());
            rt.store.write(|db| {
                db.execute(
                    "UPDATE github_editor_jobs SET status='pending' WHERE id=?",
                    [&job.id],
                )?;
                assert!(db.claim_editor_job(&job.id).is_err());
                Ok(())
            })?;
            assert_eq!(enqueue_missing_jobs(&rt)?, 0);
            assert!(
                rt.store
                    .write(|db| db.claim_next_editor_job(i64::MAX))?
                    .is_none()
            );
        }
        let active = rt.store.write(|db| db.add_topic("Current job"))?;
        workflow_sync(&rt, &active)?;
        rt.store.event(
            "review",
            json!({"summary":"New finding"}),
            Some(&active),
            None,
        )?;
        assert_eq!(enqueue_missing_jobs(&rt)?, 1);
        assert_eq!(
            rt.store
                .write(|db| db.claim_next_editor_job(now()))?
                .unwrap()
                .task_id,
            active.id
        );
        Ok(())
    }

    #[test]
    fn editor_lifecycle_claimed_before_rejection_never_launches_or_retries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(
            dir.path(),
            "[project]\nallowed_paths=['src/**']\n[checks.test]\nargv=['true']\n[github_editor]\nenabled=true\nrepository='acme/repo'\nideas_category_id='DIC_category'\n",
        )?;
        let mut launches = 0;
        for rejected in [true, false] {
            let task = rt.store.write(|db| {
                db.add_fixture(
                    &TaskMode::Development.spec_from_text("Publish progress.")?,
                    json!({}),
                    TaskMode::Development,
                )
            })?;
            workflow_sync(&rt, &task)?;
            rt.store.event(
                "review",
                json!({"summary":"New finding"}),
                Some(&task),
                None,
            )?;
            assert_eq!(enqueue_missing_jobs(&rt)?, 1);
            let job = rt
                .store
                .write(|db| db.claim_next_editor_job(now()))?
                .unwrap();
            assert_eq!(job.task_id, task.id);
            if rejected {
                rt.store.update(&task.id, |db| {
                    crate::brainstorming::reject_root(
                        db,
                        &task,
                        "Stop publishing.",
                        crate::brainstorming::local_actor()?,
                    )
                })?;
            }
            let result = execute_with(&rt, &job, |_, _, _| {
                launches += 1;
                Ok(SessionOutcome::Published {
                    session_id: None,
                    remote_url: "https://github.com/acme/repo/issues/1".to_owned(),
                })
            });
            if rejected {
                let error = result.unwrap_err();
                assert_eq!(launches, 0);
                assert!(record_failure(&rt, &job, &error)?.1.is_none());
                assert!(sync_task(&rt, &task.id).is_err());
                assert_eq!(enqueue_missing_jobs(&rt)?, 0);
                assert!(
                    rt.store
                        .write(|db| db.claim_next_editor_job(i64::MAX))?
                        .is_none()
                );
            } else {
                result?;
                assert_eq!(launches, 1);
            }
        }
        Ok(())
    }
}
