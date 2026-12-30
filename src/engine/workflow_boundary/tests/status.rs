use super::*;
use crate::settings::spec_from_text;
use crate::workflow::publication;
use crate::{now, string};
use rusqlite::params;

fn unavailable(status: &Value) {
    assert_eq!(status["can_advance"], false, "{status}");
    assert_eq!(status["available_at"], Value::Null, "{status}");
    assert!(crate::nonempty_text(&status["detail"]).is_some());
}

#[test]
fn retry_time_does_not_override_pause_reservations_or_guidance() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let task = admit(&rt)?;
    let inspect = || rt.workflow_status(&task.id);
    let ready = inspect()?;
    assert_eq!(ready["can_advance"], true, "{ready}");
    assert!(ready["available_at"].is_null());
    let mut stale = task.clone();
    stale.revision -= 1;
    rt.store
        .write(|db| db.event("action_failed", json!({}), Some(&stale), None))?;
    assert!(inspect()?["latest_failure_event_id"].is_null());
    assert_eq!(inspect()?["needs_attention"], false);
    let retry = rt.store.write(|db| {
        let data = crate::patch(
            &task.data,
            json!({"action_error":{"message":"Offline transport error"}}),
        );
        db.transition(&task, "plan", "action_failed", data, json!({}), None, 600)
    })?;
    let failed_event = rt.store.read(|db| db.event_cursor())?;
    let later = inspect()?;
    assert_eq!(later["latest_failure_event_id"], failed_event);
    assert_eq!(later["needs_attention"], true);
    assert_eq!(later["can_advance"], false);
    assert_eq!(later["available_at"], retry.ready_at);
    assert_eq!(later["detail"], "Offline transport error");
    rt.store.set_meta("scheduler_paused", &json!(true))?;
    let paused = inspect()?;
    unavailable(&paused);
    assert_eq!(paused["paused"], true);
    assert_eq!(paused["needs_attention"], true);
    assert_eq!(paused["latest_failure_event_id"], failed_event);
    assert_eq!(rt.store.get(&task.id)?, retry);
    rt.store.set_meta("scheduler_paused", &json!(false))?;
    let run = rt.store.write(|db| {
        db.execute("UPDATE tasks SET ready_at=0 WHERE id=?", [&task.id])?;
        db.start(&db.get(&task.id)?)
    })?;
    let running = inspect()?;
    unavailable(&running);
    assert!(running["latest_failure_event_id"].is_null());
    assert_eq!(running["needs_attention"], false);
    assert_ne!(running["detail"], later["detail"]);
    assert_eq!(rt.store.read(|db| db.active_runs())?.len(), 1);
    // Even a failure recorded before the run releases its claim cannot
    // expose a retry or label an active task as failed.
    rt.store
        .write(|db| db.event("action_failed", json!({}), Some(&task), Some(&run)))?;
    let claimed = inspect()?;
    unavailable(&claimed);
    assert!(claimed["latest_failure_event_id"].is_null());
    assert_eq!(claimed["needs_attention"], false);
    rt.store.write(|db| {
        db.abandon(&run)?;
        db.execute("INSERT INTO telegram_work(id,bot_id,chat_id,operator_id,message_id,kind,task_id,root_id,version,node,text,state,data)
            VALUES('pending',1,1,1,1,'ask',?1,?1,?2,'plan','Check scope','queued','{}')", params![task.id, task.revision])?;
        Ok(())
    })?;
    let guided = inspect()?;
    unavailable(&guided);
    assert!(guided["pending"].is_null());
    assert!(rt.store.read(|db| db.pending_guidance(&task))?);
    Ok(())
}

#[test]
fn active_descendants_drive_the_parent_without_lending_it_their_decisions() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let root = admit(&rt)?;
    let inspect = || rt.workflow_status(&root.id);
    let (leaf, sibling) = rt.store.write(|db| {
        let split = |parent: &Task, specs: &[Value]| {
            db.split_task(
                parent,
                specs,
                json!({"base":"base","policy":rt.settings.policy}),
                json!({}),
                &db.start(parent)?,
            )
        };
        let group = split(
            &root,
            &[spec_from_text("Add storage")?, spec_from_text("Add docs")?],
        )?;
        let child = db.get(string(&group.data, "active_child")?)?;
        let nested = split(&child, &[spec_from_text("Add driver")?])?;
        let leaf = db.get(string(&nested.data, "active_child")?)?;
        let delayed = db.transition(
            &leaf,
            "plan",
            "action_failed",
            Value::Null,
            json!({}),
            None,
            600,
        )?;
        Ok((
            delayed,
            group.data["children"][1].as_str().unwrap().to_owned(),
        ))
    })?;
    unavailable(&rt.workflow_status(&sibling)?);
    let delayed = inspect()?;
    assert_eq!(delayed["phase"], "children");
    assert_eq!(delayed["can_advance"], false);
    assert_eq!(delayed["available_at"], leaf.ready_at, "{delayed}");
    assert!(delayed["latest_failure_event_id"].is_null());
    assert_eq!(delayed["needs_attention"], false);
    assert_eq!(rt.workflow_status(&leaf.id)?["needs_attention"], true);
    assert!(rt.workflow_status(&leaf.id)?["latest_failure_event_id"].is_i64());
    let leaf = rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET ready_at=? WHERE id=?",
            params![now(), leaf.id],
        )?;
        db.get(&leaf.id)
    })?;
    assert_eq!(rt.store.read(|db| db.next())?, Some(leaf.clone()));
    assert_eq!(inspect()?["can_advance"], true);
    let request = request_storage(&rt, &leaf)?;
    assert_eq!(rt.workflow_status(&leaf.id)?["pending"], request);
    let parked = decision::park(&rt, &leaf, string(&request, "run_id")?)?;
    let before = rt.store.read(|db| db.events(None, 100, None, None))?;
    let parent = inspect()?;
    unavailable(&parent);
    assert!(parent["pending"].is_null());
    assert_eq!(parent["needs_attention"], false);
    let waiting = rt.workflow_status(&leaf.id)?;
    unavailable(&waiting);
    assert_eq!(waiting["pending"], decision::pending(&rt, &parked)?);
    assert_eq!(waiting["pending"], request);
    assert_eq!(waiting["needs_attention"], true);
    assert_eq!(inspect()?, parent);
    assert_eq!(
        rt.store.read(|db| db.events(None, 100, None, None))?,
        before
    );
    decision::answer(
        &rt,
        &parked,
        string(&request, "request_id")?,
        &json!([{"header":"Storage","selected":["SQLite"]}]),
    )?;
    assert_eq!(inspect()?["can_advance"], true);
    rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_set(data,'$.active_child',id) WHERE id=?",
            [&root.id],
        )?;
        Ok(())
    })?;
    unavailable(&inspect()?);
    unavailable(&rt.workflow_status(&leaf.id)?);
    Ok(())
}

#[test]
fn verified_editor_wait_and_channel_delivery_never_create_local_questions() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(
        dir.path(),
        &format!(
            "{PROJECT}\n[github_editor]\nenabled=true\nrepository='acme/repo'\nideas_category_id='DIC_category'\n"
        ),
    )?;
    let root = rt.store.write(|db| db.add_local(&spec_from_text("Track publication")?,
        json!({"require_publication":true,"publication_destination":publication::destination(&rt.settings)})))?;
    assert_eq!(rt.workflow_status(&root.id)?["publication_waiting"], false);
    let parked = rt
        .store
        .write(|db| db.test_transition(&root, "done", "accepted", Value::Null, json!({})))?;
    assert!(publication::waiting(&parked));
    let delivery = admit(&rt)?;
    let topic = rt.store.write(|db| db.add_topic("Write a guide"))?;
    assert_eq!(rt.workflow_status(&topic.id)?["can_advance"], true);
    for (task, phase) in [
        (&parked, "waiting"),
        (&delivery, "publish"),
        (&delivery, "ci"),
        (&topic, "brainstorm_publish"),
    ] {
        let current = rt.store.write(|db| {
            let saved = db.get(&task.id)?;
            if saved.phase == phase {
                return Ok(saved);
            }
            db.test_transition(&saved, phase, "delivery", Value::Null, json!({}))
        })?;
        let status = rt.workflow_status(&current.id)?;
        unavailable(&status);
        assert_eq!(status["publication_waiting"], true);
        assert_eq!(status["needs_attention"], false, "{status}");
        assert_eq!(status["terminal"], false);
        assert!(status["pending"].is_null());
        assert_eq!(rt.store.get(&current.id)?, current);
    }
    let cancelled = rt.store.write(|db| {
        db.test_transition(&parked, "cancelled", "cancelled", Value::Null, json!({}))
    })?;
    let status = rt.workflow_status(&cancelled.id)?;
    unavailable(&status);
    assert_eq!(status["terminal"], true);
    assert_eq!(status["publication_waiting"], false);
    assert_eq!(status["unconfirmed_worker_count"], 0);
    assert_eq!(status["needs_attention"], false);
    Ok(())
}

#[test]
fn invalid_stop_receipts_are_isolated_from_other_history_rows() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let task = admit(&rt)?;
    let other = rt.store.write(|db| db.add_topic("Independent topic"))?;
    rt.stop_workflow(&task.id, task.revision)?;
    let valid = rt
        .store
        .read(|db| db.event_bodies(&task.id, Some(task.revision), "workflow_stopped", 1))?
        .remove(0);
    assert_eq!(rt.workflow_status(&task.id)?["unconfirmed_worker_count"], 0);
    let key = format!("workflow:worker:{}", "a".repeat(32));
    for body in [
        "{".to_owned(),
        "{}".to_owned(),
        json!({"task_id":task.id, "revision":task.revision, "status":"cancelled"}).to_string(),
        crate::patch(&valid, json!({"workers":null})).to_string(),
        crate::patch(&valid, json!({"workers":["workflow:worker:bad"]})).to_string(),
        crate::patch(&valid, json!({"workers":[key,key]})).to_string(),
        crate::patch(&valid, json!({"task_id":other.id})).to_string(),
    ] {
        rt.store.write(|db| {
            db.execute(
                "UPDATE events SET data=? WHERE task_id=? AND kind='workflow_stopped'",
                params![body, task.id],
            )?;
            Ok(())
        })?;
        rt.store.read(|db| {
            let status = rt.workflow_status_in(db, &task.id)?;
            unavailable(&status);
            assert_eq!(status.get("unconfirmed_worker_count"), Some(&Value::Null));
            assert_eq!(status["damaged"], true);
            assert_eq!(status["read_only"], true);
            assert_eq!(status["needs_attention"], true);
            assert_eq!(status["revision"], task.revision);
            assert_eq!(status["created_at"], task.created_at);
            assert_eq!(
                rt.workflow_status_in(db, &other.id)?["needs_attention"],
                false
            );
            Ok(())
        })?;
    }
    rt.store.write(|db| {
        db.execute(
            "UPDATE events SET data=? WHERE task_id=? AND kind='workflow_stopped'",
            params![valid, task.id],
        )?;
        db.event("workflow_stopped", valid, Some(&task), None)?;
        assert_eq!(db.unconfirmed_worker_count(&task.id, task.revision)?, None);
        db.execute("CREATE TEMP TABLE events (id INTEGER)", [])?;
        let error = db
            .unconfirmed_worker_count(&task.id, task.revision)
            .unwrap_err();
        assert!(crate::store::is_database_error(&error));
        Ok(())
    })
}

#[test]
fn invalidated_handoff_stops_the_target_without_replaying_the_offer() -> Result<()> {
    use crate::brainstorming::{document_digest, local_actor, test_delivery};
    let dir = tempdir()?;
    crate::test_support::init_repo(dir.path())?;
    std::fs::write(dir.path().join(".loop.toml"), PROJECT)?;
    let rt = Runtime::for_test(dir.path())?;
    let source = rt.store.write(|db| {
        let source = db.add_topic("Plan storage")?;
        let manifest = json!({"format":1, "base":"a".repeat(40), "summary":"Storage",
            "paths":["notes.md"], "citations":[], "implementation_acceptance":["Keep local notes."]});
        let docs = json!({"notes.md":"Use SQLite.", "loop-manifest.json":manifest.to_string()});
        let prompt = json!({"id":"abcdef123456","kind":"final","version":1,"question":"Approve?",
            "documents":docs,"digest":document_digest(&docs)?,"optional":true});
        let delivered = test_delivery(db, &source, &prompt)?;
        let approved = db.brainstorm_decide(&delivered, "abcdef123456", "approve", None, None, local_actor()?)?;
        db.patch_task(&approved, "done", "brainstorm_exported", json!({"brainstorm_export":"archive"}), json!({}))
    })?;
    let target = rt.fixture_design_handoff(&source, "Implement storage")?;
    assert_eq!(rt.workflow_status(&target.id)?["can_advance"], true);
    rt.store.write(|db| {
        assert!(
            db.execute(
                "DELETE FROM events WHERE task_id=? AND kind='workflow_hook'",
                [&source.id]
            )? > 0
        );
        Ok(())
    })?;
    let stale = rt.workflow_status(&target.id)?;
    unavailable(&stale);
    assert_eq!(stale["needs_attention"], true);
    assert!(string(&stale, "detail")?.contains("source"));
    assert_eq!(rt.store.get(&target.id)?, target);
    assert!(
        rt.store
            .task_events(&source, "workflow_hook", 1)?
            .is_empty()
    );
    assert!(rt.store.task_events(&target, "run_started", 1)?.is_empty());
    Ok(())
}

#[test]
fn damaged_work_state_remains_visible_without_reconstructing_a_task() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let task = rt.store.write(|db| {
        let task = db.add_topic("Record the release plan")?;
        db.execute(
            "UPDATE tasks SET data=json_remove(data, '$.work_state') WHERE id=?",
            [&task.id],
        )?;
        Ok(task)
    })?;
    assert!(rt.store.get(&task.id).is_err());
    let status = rt.workflow_status(&task.id)?;
    unavailable(&status);
    assert_eq!(status["phase"], task.phase);
    assert_eq!(status["needs_attention"], true);
    assert!(status["pending"].is_null());
    assert!(string(&status, "detail")?.contains("Read-only"));
    assert!(rt.store.get(&task.id).is_err());
    assert!(rt.workflow_status(&crate::id()).is_err());
    Ok(())
}

#[test]
fn history_and_block_messages_are_safe_and_read_only() -> Result<()> {
    let dir = tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    let task = admit(&rt)?;
    let inspect = || rt.workflow_status(&task.id);
    for patch in [
        json!({"workspace_lifecycle":1}),
        json!({"agent_workflow_digest":"changed"}),
    ] {
        let changed = rt.store.write(|db| {
            db.execute(
                "UPDATE tasks SET data=json_patch(?1,?2) WHERE id=?3",
                params![task.data, patch, task.id],
            )?;
            db.get(&task.id)
        })?;
        let status = inspect()?;
        unavailable(&status);
        assert!(string(&status, "detail")?.contains("Read-only"), "{status}");
        assert_eq!(rt.store.get(&task.id)?, changed);
    }
    rt.store.write(|db| {
        db.execute("UPDATE tasks SET data=? WHERE id=?", params![task.data, task.id])?;
        db.patch_task(&task,"blocked","operator_needed",json!({"block":{"reason":"decision","message":format!("Authorization: Bearer private-token\n{}", "文".repeat(1400))}}),json!({}))
    })?;
    let blocked = inspect()?;
    unavailable(&blocked);
    assert_eq!(blocked["needs_attention"], true);
    assert!(blocked["pending"].is_null());
    let message = string(&blocked, "detail")?;
    assert!(!message.contains("private-token"));
    assert!(message.contains("[redacted]") && message.chars().count() <= 1200);
    Ok(())
}
