use super::*;
use crate::test_support::local_runtime;

#[test]
fn stop_workflow_rejects_waiting_answers_and_releases_roles() -> Result<()> {
    use crate::orchestration::{
        dag,
        model::{Domain, NodePolicy, WorkState},
    };
    use crate::workflow::decision;
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), "[pi]\nbinary='/usr/bin/false'\n")?;
    let (task, run, node) = rt.store.write(|db| {
        let task = db.add_description("Choose local storage")?;
        let run = db.start(&task)?;
        let node = dag::ensure_root_node(
            db,
            &task,
            1,
            Domain::Research,
            "Lead",
            "Choose storage",
            NodePolicy::research_root(false),
            Some(&run),
        )?;
        Ok((task, run, node))
    })?;
    let request = decision::request(
        &rt,
        &task,
        &run,
        &json!({}),
        &json!({
            "call_id":"select", "session_id":"session", "args":{"questions":[{
                "header":"Storage", "question":"Which backend?", "multiSelect":false,
                "options":[{"label":"SQLite"},{"label":"MySQL"}]}]}
        }),
    )?;
    let parked = decision::park(&rt, &task, &run)?;
    assert!(!decision::pending(&rt, &parked)?.is_null());
    let receipt = rt.stop_workflow(&task.id, task.revision)?;
    assert_eq!(receipt["roles"], 1);
    assert_eq!(receipt["runs"], 0);
    assert!(decision::pending(&rt, &parked)?.is_null());
    assert!(
        decision::answer(
            &rt,
            &parked,
            crate::string(&request, "request_id")?,
            &json!([{"header":"Storage", "selected":["SQLite"], "other":null}])
        )
        .is_err()
    );
    assert_eq!(
        rt.store
            .read(|db| dag::get_node(db, &node.node_id))?
            .work_state,
        WorkState::Cancelled
    );
    assert!(
        rt.store
            .task_events(&task, "decision_answered", 10)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn stop_workflow_waits_for_subprocess_acknowledgement() -> Result<()> {
    const CONFIG: &str = "[pi]\nbinary='/usr/bin/false'\n";
    const CHILD: &str = "ORBITA_TEST_STOP_WORKER_DIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let rt = local_runtime(std::path::Path::new(&path), CONFIG)?;
        let task = rt
            .store
            .get(&std::env::var("ORBITA_TEST_STOP_WORKER_TASK")?)?;
        return rt.with_workflow_worker(&task, |worker| {
            std::fs::write(rt.root.join("registered"), "")?;
            let deadline = Instant::now() + Duration::from_secs(8);
            while !worker.stopped() {
                ensure!(Instant::now() < deadline, "Missing process interrupt");
                thread::sleep(Duration::from_millis(10));
            }
            std::fs::write(rt.root.join("interrupted"), "")?;
            Ok(())
        });
    }
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let task = rt.store.write(|db| db.add_description("Process worker"))?;
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "runtime::stop_tests::stop_workflow_waits_for_subprocess_acknowledgement",
        ])
        .env(CHILD, dir.path())
        .env("ORBITA_TEST_STOP_WORKER_TASK", &task.id)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.path().join("registered").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let receipt = rt.stop_workflow(&task.id, task.revision);
    let interrupted = dir.path().join("interrupted").exists();
    assert!(child.wait()?.success());
    let receipt = receipt?;
    assert!(interrupted);
    assert_eq!(receipt["workers"].as_array().map(Vec::len), Some(1));
    assert_eq!(receipt["unconfirmed"], json!([]));
    Ok(())
}

#[test]
fn stop_workflow_distinguishes_committed_stop_from_worker_exit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = "[pi]\nbinary='/usr/bin/false'\n";
    let rt = local_runtime(dir.path(), config)?;
    let operator = local_runtime(dir.path(), config)?;
    let (root, other) = rt.store.write(|db| {
        Ok((
            db.add_topic("Held worker")?,
            db.add_description("Independent worker")?,
        ))
    })?;
    let (ready, started) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    thread::scope(|scope| -> Result<()> {
        let runtime = &rt;
        let task = &root;
        let target = scope.spawn(move || {
            runtime.with_workflow_worker(task, |worker| {
                ready.send(())?;
                gate.recv_timeout(Duration::from_secs(8))?;
                ensure!(worker.stopped(), "Missing worker interrupt");
                Ok(())
            })
        });
        started.recv_timeout(Duration::from_secs(5))?;
        rt.with_workflow_worker(&other, |independent| {
            let receipt = operator.stop_workflow(&root.id, root.revision)?;
            let reopened = local_runtime(dir.path(), config)?;
            assert_eq!(reopened.store.get(&root.id)?.phase, "cancelled");
            assert!(reopened.with_workflow_worker(&root, |_| Ok(())).is_err());
            let key = receipt["unconfirmed"][0].as_str().expect("held worker");
            let saved = reopened.store.read(|db| db.meta(key))?;
            assert_eq!(saved["task_id"], root.id);
            assert_eq!(saved["revision"], root.revision);
            let pending = reopened.workflow_status(&root.id)?;
            assert_eq!(pending["unconfirmed_worker_count"], 1);
            assert_eq!(pending["needs_attention"], true);
            assert!(!pending.to_string().contains(key));
            assert_eq!(
                reopened.workflow_status(&other.id)?["unconfirmed_worker_count"],
                0
            );
            reopened.store.write(|db| {
                assert_eq!(
                    db.unconfirmed_worker_count(&root.id, root.revision + 1)?,
                    Some(0)
                );
                assert_eq!(
                    db.unconfirmed_worker_count(&other.id, root.revision)?,
                    Some(0)
                );
                db.execute(
                    "UPDATE events SET data=json_set(data,'$.workers',json('[]'))
                     WHERE task_id=? AND kind='workflow_stopped'",
                    [&root.id],
                )?;
                let incomplete = reopened.workflow_status_in(db, &root.id)?;
                assert_eq!(
                    incomplete.get("unconfirmed_worker_count"),
                    Some(&Value::Null)
                );
                assert_eq!(incomplete["damaged"], true);
                assert_eq!(incomplete["needs_attention"], true);
                db.execute(
                    "UPDATE events SET data=json_set(data,'$.workers',json_array(?))
                     WHERE task_id=? AND kind='workflow_stopped'",
                    (key, &root.id),
                )?;
                let omitted = format!("workflow:worker:{}", crate::id());
                db.set_meta(&omitted, &saved)?;
                assert_eq!(db.unconfirmed_worker_count(&root.id, root.revision)?, None);
                let stale = json!({"task_id":root.id, "revision":root.revision - 1});
                db.set_meta(&omitted, &stale)?;
                // The original registration still counts by key even if its
                // metadata no longer identifies the current revision.
                db.set_meta(key, &stale)?;
                assert_eq!(
                    db.unconfirmed_worker_count(&root.id, root.revision)?,
                    Some(1)
                );
                db.set_meta(key, &saved)?;
                db.delete_meta(&omitted)?;
                db.execute(
                    "UPDATE tasks SET data=json_remove(data,'$.work_state') WHERE id=?",
                    [&root.id],
                )?;
                Ok(())
            })?;
            let damaged = reopened.workflow_status(&root.id)?;
            assert_eq!(damaged["damaged"], true);
            assert_eq!(damaged["unconfirmed_worker_count"], 1);
            assert_eq!(damaged["needs_attention"], true);
            release.send(())?;
            target.join().unwrap()?;
            assert!(reopened.store.read(|db| db.meta(key))?.is_null());
            let confirmed = reopened.workflow_status(&root.id)?;
            assert_eq!(confirmed["unconfirmed_worker_count"], 0);
            assert_eq!(confirmed["needs_attention"], false);
            assert_eq!(receipt["status"], "cancelled");
            assert_eq!(receipt["unconfirmed"].as_array().map(Vec::len), Some(1));
            assert!(!independent.stopped());
            Ok(())
        })
    })
}

#[test]
fn stop_workflow_is_atomic_scoped_and_durable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = "[pi]\nbinary='/usr/bin/false'\n";
    let rt = local_runtime(dir.path(), config)?;
    let (root, child, run, other, other_run) = rt.store.write(|db| {
        let root = db.add_description("Build two changes")?;
        let root = db.split_task(
            &root,
            &[
                crate::settings::spec_from_text("Implement first change")?,
                crate::settings::spec_from_text("Implement second change")?,
            ],
            json!({"base":"sha0"}),
            json!({}),
            &db.start(&root)?,
        )?;
        let child = db.get(crate::string(&root.data, "active_child")?)?;
        let other = db.add_description("Unrelated active work")?;
        let run = db.start(&child)?;
        let other_run = db.start(&other)?;
        for task in [&child, &other] {
            db.set_meta(
                &format!("workflow:pending:{}", task.id),
                &json!({"task_id":task.id,"revision":task.revision,"key":task.id}),
            )?;
        }
        Ok((root, child, run, other, other_run))
    })?;
    assert!(rt.stop_workflow(&root.id[..8], root.revision).is_err());
    assert!(rt.stop_workflow(&child.id, child.revision).is_err());
    assert!(rt.stop_workflow(&root.id, root.revision + 1).is_err());
    let receipt = {
        let (ready, started) = std::sync::mpsc::channel();
        thread::scope(|workers| -> Result<Value> {
            let target = workers.spawn(|| {
                rt.with_workflow_worker(&child, |worker| {
                    ready.send(())?;
                    let start = Instant::now();
                    while !worker.stopped() && start.elapsed() < Duration::from_secs(5) {
                        thread::sleep(Duration::from_millis(20));
                    }
                    ensure!(worker.stopped(), "Target worker did not stop");
                    Ok(())
                })
            });
            rt.with_workflow_worker(&other, |unrelated| {
                started.recv_timeout(Duration::from_secs(5))?;
                let receipt = rt.stop_workflow(&root.id, root.revision)?;
                target.join().unwrap()?;
                assert!(!unrelated.stopped());
                Ok(receipt)
            })
        })?
    };
    assert_eq!(receipt["tasks"], 3);
    assert_eq!(receipt["unconfirmed"], json!([]));
    assert!(!rt.stopped());
    assert!(
        rt.store
            .write(|db| db.transition(
                &child,
                "done",
                "late_success",
                Value::Null,
                json!({}),
                Some(&run),
                0
            ))
            .is_err()
    );
    drop(rt);
    let rt = local_runtime(dir.path(), config)?;
    assert!(!rt.recover_workflow_endings()?);
    assert!(rt.store.write(|db| db.start(&db.get(&root.id)?)).is_err());
    assert!(
        rt.store
            .write(|db| db.effect_started("late-effect", &root))
            .is_err()
    );
    rt.store.read(|db| {
        assert_eq!(db.get(&root.id)?.phase, "cancelled");
        assert_eq!(db.get(&child.id)?.phase, "cancelled");
        assert!(!db.run_is_current(&child, &run)?);
        assert!(db.run_is_current(&other, &other_run)?);
        assert!(
            db.meta(&format!("workflow:pending:{}", child.id))?
                .is_null()
        );
        assert!(
            !db.meta(&format!("workflow:pending:{}", other.id))?
                .is_null()
        );
        Ok(())
    })
}
