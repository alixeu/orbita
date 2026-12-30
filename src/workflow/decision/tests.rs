use super::*;
use crate::{store::TaskMode, test_support::local_runtime};
use tempfile::tempdir;

const PROJECT: &str = "[pi]\nmodel='fixture/test'\n";

fn start(rt: &Runtime, mode: TaskMode) -> Result<(Task, String)> {
    let workflow = crate::workflow::builtin(mode)?;
    rt.store.write(|db| {
        let task = db.add_local_mode(
            &mode.spec_from_text("Choose local storage.")?,
            json!({"agent_workflow":workflow}),
            mode,
        )?;
        let run = db.start(&task)?;
        Ok((task, run))
    })
}

fn call() -> Value {
    json!({"call_id":"choose-1", "session_id":"pi-1", "args":{"questions":[
        {"header":"Database", "question":"Which database?", "multiSelect":false, "options":[{"label":"SQLite"},{"label":"MySQL"}]},
        {"header":"Scope", "question":"What is in scope?", "multiSelect":true, "options":[{"label":"Sync"},{"label":"Offline"}]}
    ]}})
}

fn answers() -> Value {
    json!([
        {"header":"Database", "selected":["SQLite"], "other":null},
        {"header":"Scope", "selected":["Offline"], "other":"Export"}
    ])
}

#[test]
fn partial_answers_survive_restart_and_only_one_channel_resumes() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let (task, run) = start(&rt, TaskMode::Development)?;
    let context = json!({"thread_id":"entry"});
    let first = request(&rt, &task, &run, &context, &call())?;
    let id = string(&first, "request_id")?;
    assert_eq!(first["waiting"], true);
    assert_eq!(request(&rt, &task, &run, &context, &call())?, first);
    let waiting = park(&rt, &task, &run)?;
    assert_eq!(waiting.phase, "waiting");
    assert!(!waiting.retryable());
    assert!(rt.store.read(|db| db.active_runs())?.is_empty());
    assert!(rt.store.read(|db| db.next())?.is_none());
    assert_eq!(waiting.data["agent_workflow"], task.data["agent_workflow"]);
    assert!(park(&rt, &task, &run).is_err());
    let mut stale = waiting.clone();
    stale.data["agent_workflow_digest"] = json!("wrong");
    assert!(pending(&rt, &stale)?.is_null());
    assert!(answer(&rt, &stale, id, &answers()).is_err());
    let second = json!([answers()[1]]);
    let partial = answer(&rt, &task, id, &second)?;
    assert_eq!(partial["waiting"], true);
    assert_eq!(partial["answers"], second);
    drop(rt);

    let rt = local_runtime(dir.path(), PROJECT)?;
    rt.store
        .recover(|_, _| panic!("parked run must be closed"))?;
    assert_eq!(pending(&rt, &waiting)?, partial);
    assert_eq!(answer(&rt, &waiting, id, &second)?, partial);
    let conflict = json!([answers()[0],{"header":"Scope","selected":["Sync"]}]);
    assert!(answer(&rt, &waiting, id, &conflict).is_err());
    assert_eq!(pending(&rt, &waiting)?, partial);
    let full = answer(&rt, &waiting, id, &json!({"answers":[answers()[0]]}))?;
    assert_eq!(full["answers"], answers());
    assert_eq!(full["waiting"], false);
    assert_eq!(answer(&rt, &waiting, id, &answers())?, full);
    assert!(answer(&rt, &waiting, id, &conflict).is_err());
    assert!(pending(&rt, &waiting)?.is_null());
    for kind in [
        "decision_requested",
        "decision_partial",
        "decision_answered",
        "decision_resumed",
    ] {
        assert_eq!(rt.store.task_events(&task, kind, 10)?.len(), 1, "{kind}");
    }
    let resumed = rt.store.read(|db| db.next())?.unwrap();
    assert_eq!(resumed.phase, task.phase);
    assert_eq!(resumed.decision_context()["decisions"], json!([full]));
    let run = rt.store.write(|db| db.start(&resumed))?;
    let replay = crate::patch(&call(), json!({"session_id":"pi-2","call_id":"choose-2"}));
    assert_eq!(request(&rt, &resumed, &run, &context, &replay)?, full);
    assert!(park(&rt, &resumed, &run).is_err());
    Ok(())
}

#[test]
fn answer_before_park_requeues_original_phase_without_a_retry() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let (task, run) = start(&rt, TaskMode::Brainstorming)?;
    assert!(park(&rt, &task, &run).is_err());
    let receipt = request(&rt, &task, &run, &json!({}), &call())?;
    let id = string(&receipt, "request_id")?;
    let full = answer(&rt, &task, id, &answers())?;
    assert_eq!(rt.store.get(&task.id)?, task);
    let resumed = park(&rt, &task, &run)?;
    assert_eq!(resumed.phase, "brainstorm_plan");
    assert_eq!(resumed.generation, task.generation + 1);
    assert_eq!(resumed.data["work_state"], task.data["work_state"]);
    assert_eq!(resumed.decision_context()["decisions"], json!([full]));
    assert!(rt.store.read(|db| db.active_runs())?.is_empty());
    assert_eq!(rt.store.read(|db| db.next())?, Some(resumed));
    Ok(())
}

#[test]
fn superseded_tasks_and_cross_thread_calls_cannot_answer_or_replace_a_request() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let (task, run) = start(&rt, TaskMode::Development)?;
    let context = json!({"thread_id":"author"});
    assert!(request(&rt, &task, "other-run", &context, &call()).is_err());
    let receipt = request(&rt, &task, &run, &context, &call())?;
    let id = string(&receipt, "request_id")?;
    let mut changed = call();
    changed["args"]["questions"][0]["question"] = json!("Changed?");
    assert!(request(&rt, &task, &run, &context, &changed).is_err());
    assert!(request(&rt, &task, &run, &json!({"thread_id":"reviewer"}), &call()).is_err());
    assert_eq!(pending(&rt, &task)?, receipt);
    let waiting = park(&rt, &task, &run)?;
    let revised = rt.store.write(|db| {
        db.revise(
            &waiting,
            &crate::settings::spec_from_text("Change direction.")?,
            None,
        )
    })?;
    assert!(answer(&rt, &waiting, id, &answers()).is_err());
    assert!(answer(&rt, &revised, id, &answers()).is_err());
    assert!(pending(&rt, &revised)?.is_null());
    assert!(rt.store.read(|db| pending_in(db, &waiting))?.is_null());
    assert_eq!(rt.store.get(&task.id)?, revised);
    Ok(())
}

#[test]
fn concurrent_researchers_share_one_wait_but_keep_separate_receipts() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let (task, run) = start(&rt, TaskMode::Brainstorming)?;
    let nodes = rt.store.write(|db| {
        let analysts = [
            json!({"assignment_generation":1}),
            json!({"assignment_generation":1}),
        ];
        dag::sync_research_plan(db, &task, Some(&run), &analysts, &[], true)?;
        Ok([
            dag::find_research_node(db, &task, "analyst-0")?.unwrap(),
            dag::find_research_node(db, &task, "analyst-1")?.unwrap(),
        ])
    })?;
    let ctx = |index: usize| json!({"orch_node_id":nodes[index].node_id,"assignment_generation":1,"workflow_role":"researcher"});
    let stale = crate::patch(&ctx(0), json!({"assignment_generation":2}));
    assert!(request(&rt, &task, &run, &stale, &call()).is_err());
    let first = request(&rt, &task, &run, &ctx(0), &call())?;
    let sibling = crate::patch(&call(), json!({"session_id":"other-pi"}));
    let second = request(&rt, &task, &run, &ctx(1), &sibling)?;
    assert_ne!(first["request_id"], second["request_id"]);
    let waiting = park(&rt, &task, &run)?;
    assert_eq!(pending(&rt, &waiting)?["requests"], json!([first, second]));
    let mut other_answers = answers();
    other_answers[0]["selected"] = json!(["MySQL"]);
    answer(
        &rt,
        &waiting,
        string(&second, "request_id")?,
        &other_answers,
    )?;
    assert_eq!(rt.store.get(&task.id)?, waiting);
    assert_eq!(pending(&rt, &waiting)?, first);
    answer(&rt, &waiting, string(&first, "request_id")?, &answers())?;
    let resumed = rt.store.get(&task.id)?;
    assert_eq!(resumed.phase, task.phase);
    let history = resumed.decision_context();
    assert_eq!(history["decisions"][0]["answers"], answers());
    assert_eq!(history["decisions"][1]["answers"], other_answers);
    assert_eq!(
        rt.store.task_events(&task, "decision_resumed", 10)?.len(),
        1
    );
    Ok(())
}

#[test]
fn a_terminal_task_never_exposes_or_accepts_a_stale_decision() -> Result<()> {
    for phase in ["done", "cancelled"] {
        let dir = tempdir()?;
        let rt = local_runtime(dir.path(), PROJECT)?;
        let (task, run) = start(&rt, TaskMode::Development)?;
        let first = request(&rt, &task, &run, &json!({}), &call())?;
        let waiting = park(&rt, &task, &run)?;
        let terminal = rt
            .store
            .write(|db| db.test_transition(&waiting, phase, "ended", Value::Null, json!({})))?;
        assert!(rt.store.read(|db| pending_in(db, &waiting))?.is_null());
        assert!(pending(&rt, &terminal)?.is_null());
        assert!(answer(&rt, &waiting, string(&first, "request_id")?, &answers()).is_err());
        assert_eq!(rt.store.get(&task.id)?, terminal);
        assert!(
            rt.store
                .task_events(&task, "decision_answered", 1)?
                .is_empty()
        );
    }
    Ok(())
}

#[test]
fn a_channel_rollback_does_not_resume_or_consume_the_answer() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let (task, run) = start(&rt, TaskMode::Development)?;
    let receipt = request(&rt, &task, &run, &json!({}), &call())?;
    let waiting = park(&rt, &task, &run)?;
    let id = string(&receipt, "request_id")?;
    let rollback: Result<()> = rt.store.write(|db| {
        let (_, sync) = answer_in(db, &waiting, id, &answers())?;
        assert!(sync);
        assert_eq!(db.get(&task.id)?.phase, task.phase);
        anyhow::bail!("cursor write failed")
    });
    assert_eq!(rollback.unwrap_err().to_string(), "cursor write failed");
    assert_eq!(pending(&rt, &waiting)?, receipt);
    assert_eq!(rt.store.get(&task.id)?, waiting);
    let (accepted, sync) = rt
        .store
        .write(|db| answer_in(db, &waiting, id, &answers()))?;
    assert!(sync);
    let (duplicate, sync) = rt
        .store
        .write(|db| answer_in(db, &waiting, id, &answers()))?;
    assert!(!sync);
    assert_eq!(accepted, duplicate);
    assert_eq!(
        rt.store.task_events(&task, "decision_answered", 10)?.len(),
        1
    );
    Ok(())
}

#[test]
fn superseded_run_cannot_silently_answer_a_replacement_call() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let (task, run) = start(&rt, TaskMode::Development)?;
    let prior = request(&rt, &task, &run, &json!({}), &call())?;
    let next = rt.store.write(|db| {
        db.abandon(&run)?;
        db.start(&task)
    })?;
    assert!(pending(&rt, &task)?.is_null());
    assert!(!needs_park(&rt, &task)?);
    assert!(answer(&rt, &task, string(&prior, "request_id")?, &answers()).is_err());
    let replacement = request(&rt, &task, &next, &json!({}), &call())?;
    assert_ne!(prior["request_id"], replacement["request_id"]);
    assert_eq!(pending(&rt, &task)?, replacement);
    Ok(())
}

#[test]
fn crash_after_early_answer_requeues_with_the_answer_applied_once() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let (task, run) = start(&rt, TaskMode::Development)?;
    let prior = request(&rt, &task, &run, &json!({}), &call())?;
    let full = answer(&rt, &task, string(&prior, "request_id")?, &answers())?;
    rt.store.recover(|_, _| Ok(None))?;
    let next = rt.store.write(|db| db.start(&task))?;
    assert!(needs_park(&rt, &task)?);
    assert!(pending(&rt, &task)?.is_null());
    let resumed = park(&rt, &task, &next)?;
    assert!(!needs_park(&rt, &resumed)?);
    assert_eq!(resumed.decision_context()["decisions"], json!([full]));
    Ok(())
}

#[test]
fn interrupted_between_request_and_park_replays_the_original_request() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let (task, run) = start(&rt, TaskMode::Development)?;
    let first = request(&rt, &task, &run, &json!({}), &call())?;
    rt.store.recover(|_, _| Ok(None))?;
    let recovered = rt.store.write(|db| db.start(&task))?;
    assert!(park(&rt, &task, &run).is_err());
    let next = crate::patch(
        &call(),
        json!({"call_id":"retry","session_id":"new-session"}),
    );
    assert_eq!(request(&rt, &task, &recovered, &json!({}), &next)?, first);
    let waiting = park(&rt, &task, &recovered)?;
    assert_eq!(pending(&rt, &waiting)?, first);
    assert_eq!(
        rt.store.task_events(&task, "decision_requested", 10)?.len(),
        1
    );
    Ok(())
}
