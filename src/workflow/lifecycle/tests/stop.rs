use super::*;

#[test]
fn stop_workflow_interrupts_active_sample_without_a_late_suggestion() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    fs::write(rt.root.join("reply"), "late suggestion")?;
    fs::write(rt.root.join("hold"), "")?;
    assert!(rt.store.record_todo_list(
        &task,
        &run,
        "implement",
        &task.id,
        None,
        &json!([{"text":"Keep this plan","status":"in_progress"}])
    )?);
    emit(
        &rt,
        &task,
        &run,
        json!({"tool":"update_plan","tool_call_id":"plan-1","tool_result":{"saved":1}}),
    )?;
    wait_until(|| Ok(rt.root.join("calls").exists()))?;
    let samples = rt.store.directory.join("workflow-samples");
    assert!(fs::read_dir(&samples)?.next().is_some());
    let started = Instant::now();
    let receipt = rt.stop_workflow(&task.id, task.revision)?;
    assert_eq!(receipt["jobs"], 1);
    wait_until(|| Ok(fs::read_dir(&samples)?.next().is_none()))?;
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!rt.stopped());
    recover(&rt)?;
    let results = rt.store.task_events(&task, "workflow_hook_result", 10)?;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["data"]["state"], "cancelled");
    assert_eq!(
        rt.store.task_events(&task, "todo_list_updated", 10)?.len(),
        1
    );
    assert!(
        feedback(&rt, &task, "implement", &json!({}))
            .unwrap_err()
            .is::<StaleTask>()
    );
    assert!(
        rt.store
            .task_events(&task, "workflow_hook_feedback", 10)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn stop_workflow_remains_the_last_boundary_after_a_synchronous_sample_exits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    fs::write(rt.root.join("reply"), r#"{"passed":true}"#)?;
    fs::write(rt.root.join("hold"), "")?;
    std::thread::scope(|scope| -> Result<()> {
        let worker = scope.spawn(|| emit(&rt, &task, &run, json!({"candidate":"held"})));
        wait_until(|| Ok(rt.root.join("calls").exists()))?;
        let receipt = rt.stop_workflow(&task.id, task.revision)?;
        assert_eq!(receipt["workers"].as_array().map(Vec::len), Some(1));
        assert_eq!(receipt["unconfirmed"], json!([]));
        assert!(worker.join().unwrap().unwrap_err().is::<StaleTask>());
        Ok(())
    })?;
    let home = rt.state_home.clone();
    drop(rt);
    let reopened = crate::store::Store::open(&home)?;
    let latest = reopened.read(|db| db.events(Some(&task.id), 1, None, None))?;
    assert_eq!(latest[0]["kind"], "workflow_ended");
    assert_eq!(latest[0]["data"]["reason"], "operator_stop");
    Ok(())
}
