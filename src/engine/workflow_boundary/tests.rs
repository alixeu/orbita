use super::*;
use crate::store::TaskMode;
use crate::test_support::local_runtime;
use crate::workflow::{config, decision};
use std::path::Path;
use tempfile::tempdir;

mod status;

const PROJECT: &str = "[pi]\nmodel='fixture/local'\nbinary='/usr/bin/false'\n";

fn admit(rt: &Runtime) -> Result<Task> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflows/development.yaml");
    let workflow = config::load(&path)?;
    let mode = TaskMode::Development;
    rt.store.write(|db| {
        db.add_local_mode(
            &mode.spec_from_text("Check the local storage implementation.")?,
            json!({"agent_workflow":workflow}),
            mode,
        )
    })
}

#[test]
fn missing_snapshot_stops_before_tools_or_model_and_preserves_history() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let original = admit(&rt)?;
    let damaged = rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.agent_workflow') WHERE id=?",
            [&original.id],
        )?;
        db.get(&original.id)
    })?;
    assert!(rt.recovery_check(&original.id).is_err());
    assert!(rt.store.write(|db| db.start(&damaged)).is_err());
    rt.process_task(&damaged)?;
    assert!(
        rt.store
            .task_events(&original, "run_started", 10)?
            .is_empty()
    );
    let current = rt.store.get(&original.id)?;
    assert_eq!(current.phase, "blocked");
    assert_eq!(current.data["block"]["reason"], "workflow_recovery");
    assert_eq!(
        current.data["agent_workflow_digest"],
        original.data["agent_workflow_digest"]
    );
    assert!(
        rt.store
            .task_events(&original, "pi_session", 10)?
            .is_empty()
    );
    assert!(
        rt.store
            .task_events(&original, "workflow_ended", 10)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn execution_rechecks_the_persisted_binding_after_claim() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let task = admit(&rt)?;
    let run = rt.store.write(|db| db.start(&task))?;
    let unbound = rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.agent_workflow','$.agent_workflow_digest') WHERE id=?",
            [&task.id],
        )?;
        db.get(&task.id)
    })?;
    for handle in [&task, &unbound] {
        assert!(TaskRun::new(&rt, handle, &run).execute(&mut None).is_err());
    }
    for kind in ["pi_session", "workflow_hook", "action_failed"] {
        assert!(rt.store.task_events(&task, kind, 10)?.is_empty());
    }
    assert_eq!(rt.store.get(&task.id)?, unbound);
    Ok(())
}

#[test]
fn invalid_snapshots_do_not_defer_new_work_or_starve_ending_recovery() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let old = admit(&rt)?;
    let corrupt = admit(&rt)?;
    let valid = admit(&rt)?;
    rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET phase='blocked', data=json_set(json_remove(data,'$.agent_workflow','$.agent_workflow_digest'),'$.block.reason','decision') WHERE id=?",
            [&old.id],
        )?;
        db.execute("UPDATE tasks SET phase='cancelled' WHERE id IN (?,?)", [&corrupt.id, &valid.id])?;
        db.execute("UPDATE tasks SET data=json_set(data,'$.agent_workflow.digest','invalid') WHERE id=?", [&corrupt.id])?;
        Ok(())
    })?;
    assert!(rt.recover_workflow_endings()?);
    assert!(!rt.recover_workflow_endings()?);
    assert_eq!(rt.store.task_events(&valid, "workflow_ended", 10)?.len(), 1);
    assert!(
        rt.store
            .task_events(&corrupt, "workflow_hook", 10)?
            .is_empty()
    );
    let status = rt
        .store
        .read(|db| db.scheduling_status(&rt.settings, &rt.store.directory))?;
    assert_eq!(status["pending_reviews"], 0);
    assert!(rt.recovery_check(&old.id).is_err());
    let unbound = rt.store.get(&old.id)?;
    assert!(rt.process_task(&unbound).is_err());
    assert_eq!(rt.store.get(&old.id)?, unbound);
    Ok(())
}

#[test]
fn recover_once_after_external_cancellation_and_never_replay_a_superseded_ending() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let task = admit(&rt)?;
    let run = rt.store.write(|db| db.start(&task))?;
    let action = TaskRun::new(&rt, &task, &run);
    action.begin_workflow()?;
    action.begin_workflow()?;
    let blocked = action.block("action_limit", None)?;
    assert!(action.begin_workflow().unwrap_err().is::<StaleTask>());
    let resumed = rt.store.write(|db| db.retry(&blocked))?;
    rt.end_workflow(&blocked, &run)?;
    assert!(!rt.recover_workflow_endings()?);
    let cancelled = rt.store.write(|db| {
        db.test_transition(
            &resumed,
            "cancelled",
            "user_cancelled",
            Value::Null,
            json!({}),
        )
    })?;
    drop(rt);
    let rt = local_runtime(dir.path(), PROJECT)?;
    assert!(rt.recover_workflow_endings()?);
    assert!(!rt.recover_workflow_endings()?);
    rt.end_workflow(&cancelled, "")?;
    assert_eq!(
        rt.store
            .task_events(&cancelled, "workflow_ended", 10)?
            .len(),
        1
    );
    let hooks = rt.store.task_events(&cancelled, "workflow_hook", 10)?;
    for event in ["before_workflow", "after_workflow"] {
        assert_eq!(
            hooks
                .iter()
                .filter(|hook| hook["data"]["event"] == event)
                .count(),
            1,
            "{hooks:?}"
        );
    }
    Ok(())
}

fn request_storage(rt: &Runtime, task: &Task) -> Result<Value> {
    let run = rt.store.write(|db| db.start(task))?;
    decision::request(
        rt,
        task,
        &run,
        &json!({}),
        &json!({
            "call_id":"select", "session_id":"session", "args":{"questions":[{
                "header":"Storage", "question":"Which backend?", "multiSelect":false,
                "options":[{"label":"SQLite"},{"label":"MySQL"}]}]}
        }),
    )
}

#[test]
fn early_answer_survives_restart_before_park_and_is_applied_exactly_once() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let task = admit(&rt)?;
    let request = request_storage(&rt, &task)?;
    let id = crate::string(&request, "request_id")?;
    let answers = json!([{"header":"Storage", "selected":["SQLite"], "other":null}]);
    let receipt = decision::answer(&rt, &task, id, &answers)?;
    assert!(decision::pending(&rt, &task)?.is_null());
    assert_eq!(rt.store.get(&task.id)?, task);
    drop(rt);

    let rt = local_runtime(dir.path(), PROJECT)?;
    rt.store.recover(|_, _| Ok(None))?;
    rt.process_task(&task)?;
    let resumed = rt.store.get(&task.id)?;
    assert_eq!(resumed.phase, task.phase);
    assert_eq!(resumed.generation, task.generation + 1);
    assert_eq!(resumed.decision_context()["decisions"], json!([receipt]));
    assert!(!decision::needs_park(&rt, &resumed)?);
    assert!(rt.store.read(|db| db.active_runs())?.is_empty());

    // Replayed channel answer and a stale queue entry must not reapply it.
    assert_eq!(decision::answer(&rt, &resumed, id, &answers)?, receipt);
    rt.process_task(&task)?;
    assert_eq!(rt.store.get(&task.id)?, resumed);
    for kind in [
        "decision_requested",
        "decision_answered",
        "decision_resumed",
    ] {
        assert_eq!(rt.store.task_events(&task, kind, 10)?.len(), 1, "{kind}");
    }
    for kind in [
        "pi_session",
        "decision_parked",
        "action_failed",
        "workflow_ended",
    ] {
        assert!(rt.store.task_events(&task, kind, 10)?.is_empty(), "{kind}");
    }
    Ok(())
}

#[test]
fn interrupted_decision_parks_without_new_agent_or_ending() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let task = admit(&rt)?;
    let request = request_storage(&rt, &task)?;
    rt.store.recover(|_, _| Ok(None))?;
    rt.process_task(&task)?;
    let parked = rt.store.get(&task.id)?;
    assert_eq!(parked.phase, "waiting");
    assert_eq!(decision::pending(&rt, &parked)?, request);
    assert!(!rt.recover_workflow_endings()?);
    for kind in ["pi_session", "workflow_ended", "action_failed"] {
        assert!(rt.store.task_events(&task, kind, 10)?.is_empty());
    }
    Ok(())
}

#[test]
fn rejection_preserves_the_author_checkpoint_and_has_a_separate_retry_budget() -> Result<()> {
    let dir = tempdir()?;
    let mut rt = local_runtime(dir.path(), PROJECT)?;
    rt.settings.retries = 1;
    let task = admit(&rt)?;
    let task = rt.store.write(|db| {
        db.patch_task(
            &task,
            "implement",
            "planned",
            json!({"checkpoint":"old"}),
            json!({}),
        )
    })?;
    let run = rt.store.write(|db| db.start(&task))?;
    let revision = lifecycle::RevisionRequired("Missing evidence".into()).into();
    let action = TaskRun::new(&rt, &task, &run);
    let next = action.return_for_revision(&revision, Some("updated"))?;
    assert!(
        action
            .return_for_revision(&revision, None)
            .unwrap_err()
            .is::<StaleTask>()
    );
    assert_eq!(next.phase, "implement");
    assert_eq!(next.data["checkpoint"], "updated");
    assert!(next.data["action_error"].is_null());
    assert_eq!(
        next.data["workflow_revision"]["feedback"],
        "Missing evidence"
    );
    let run = rt.store.write(|db| db.start(&next))?;
    let blocked = TaskRun::new(&rt, &next, &run).return_for_revision(&revision, None)?;
    assert_eq!(blocked.data["block"]["reason"], "workflow_revision_limit");
    assert!(rt.recover_workflow_endings()?);
    assert_eq!(
        rt.store
            .task_events(&task, "workflow_revision_requested", 10)?
            .len(),
        2
    );
    assert!(rt.store.task_events(&task, "action_failed", 10)?.is_empty());
    Ok(())
}
