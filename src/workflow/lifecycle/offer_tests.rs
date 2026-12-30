use super::*;
use crate::brainstorming::{document_digest, local_actor, test_delivery};
use crate::store::TaskMode;
use crate::test_support::local_runtime;
use crate::workflow::config;
use rusqlite::params;

fn runtime(root: &Path) -> Result<Runtime> {
    local_runtime(
        root,
        "[pi]\nbinary='/usr/bin/false'\n[checks.test]\nargv=['true']\n",
    )
}

fn root(rt: &Runtime, mode: TaskMode, offer: bool) -> Result<Task> {
    let mut checks = vec![];
    if mode.is_development() {
        checks.push(json!({"handler":"run_checks"}));
    }
    checks.push(json!({"handler":"agent:reader"}));
    let mut definition = json!({"name":"Local delivery", "entry":"author", "roles":{
        "author":{"prompt":"Write", "hooks":{"after_agent":checks}}, "reader":{"prompt":"Review"}
    }});
    if offer {
        definition["hooks"] = json!({"after_workflow":[{"handler":"offer_handoff"}]});
    }
    let snapshot = config::load_text(Path::new("local.json"), &definition.to_string())?;
    rt.store.write(|db| {
        db.add_local_mode(
            &mode.spec_from_text("Store a note.")?,
            json!({"agent_workflow":snapshot}),
            mode,
        )
    })
}

fn reviewed(rt: &Runtime, offer: bool) -> Result<Task> {
    let root = root(rt, TaskMode::Development, offer)?;
    rt.store.write(|db| {
        let binding = json!({"base":"a".repeat(40),"head":"b".repeat(40),
            "policy":rt.settings.policy,"revision":root.revision});
        let checked = db.patch_task(&root,"review","checks_passed",json!({
            "base":binding["base"],"candidate":binding["head"],"policy":binding["policy"],
            "validation":crate::patch(&binding,json!({"checks":{"test":{"exit":0,"assertions":{}}}})),
            "review":crate::patch(&binding,json!({"verdict":"approve"}))
        }), json!({}))?;
        let approved = crate::engine::review::test_bound_approval(db, &checked)?;
        db.test_transition(&approved,"done","accepted",Value::Null,json!({}))
    })
}

#[test]
fn offer_is_a_local_replayable_receipt_not_an_automatic_launch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = runtime(dir.path())?;
    let task = reviewed(&rt, true)?;
    let offered = || rt.store.read(|db| handoff_offered(db, &task));
    assert!(!offered()?);
    let mut child = task.clone();
    child.parent_id = Some(crate::id());
    workflow(&rt, &child, "", "after_workflow")?;
    assert!(rt.store.task_events(&task, "workflow_hook", 10)?.is_empty());
    // Crash after dispatch, before marking the ending. The sweep replays the same receipt.
    workflow(&rt, &task, "", "after_workflow")?;
    assert!(rt.recover_workflow_endings()?);
    assert!(!rt.recover_workflow_endings()?);
    let events = rt.store.task_events(&task, "workflow_hook", 10)?;
    assert_eq!(events.len(), 1);
    let data = &events[0]["data"];
    assert_eq!(data["event"], "after_workflow");
    assert_eq!(data["status"], "completed");
    assert_eq!(data["receipt"]["handler"], "offer_handoff");
    assert_eq!(data["receipt"]["state"], "checked");
    assert_eq!(data["receipt"]["passed"], true);
    assert!(data["session_id"].is_null());
    assert!(events[0]["run_id"].is_null());
    rt.store.read(|db| {
        let writes = db.total_changes();
        assert!(handoff_offered(db, &task)?);
        assert!(!handoff_offered(db, &child)?);
        assert_eq!(db.total_changes(), writes);
        assert_eq!(db.scalar::<i64>("SELECT count(*) FROM tasks", [])?, 1);
        assert_eq!(db.scalar::<i64>("SELECT count(*) FROM runs", [])?, 0);
        assert_eq!(db.scalar::<i64>("SELECT count(*) FROM events WHERE kind IN ('workflow_hook_agent_started','workflow_hook_result','pi_session','workflow_handoff')", [])?, 0);
        Ok(())
    })?;
    rt.store.write(|db| {
        for (path, bad) in [
            ("/key", json!("copied")),
            ("/version", json!("old")),
            ("/status", json!("failed")),
            ("/receipt/state", json!("fault")),
            ("/receipt/binding", json!("other")),
            ("/receipt/passed", json!(false)),
            ("/receipt/handler", json!("github_sync")),
        ] {
            let mut changed = data.clone();
            *changed.pointer_mut(path).unwrap() = bad;
            db.execute(
                "UPDATE events SET data=? WHERE id=?",
                params![changed, events[0]["id"]],
            )?;
            assert!(!handoff_offered(db, &task)?, "{path}");
        }
        db.execute(
            "UPDATE events SET data=? WHERE id=?",
            params![data, events[0]["id"]],
        )?;
        assert!(handoff_offered(db, &task)?);
        let ledger = db.scalar::<String>(
            "SELECT key FROM metadata WHERE key LIKE 'workflow:boundary:%'",
            [],
        )?;
        let saved = db.meta(&ledger)?;
        db.execute("UPDATE metadata SET value='{' WHERE key=?", [&ledger])?;
        assert!(!handoff_offered(db, &task)?);
        db.set_meta(&ledger, &saved)?;
        assert!(handoff_offered(db, &task)?);
        db.execute("DELETE FROM events WHERE kind='candidate_approved'", [])?;
        assert!(!handoff_offered(db, &task)?);
        Ok(())
    })
}

#[test]
fn a_shared_checkout_does_not_make_an_independent_root_a_child() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = runtime(dir.path())?;
    let owner = root(&rt, TaskMode::Development, false)?;
    let task = reviewed(&rt, true)?;
    let shared = rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_set(data,'$.workspace_root_id',?) WHERE id=?",
            params![owner.id, task.id],
        )?;
        db.get(&task.id)
    })?;
    workflow(&rt, &shared, "", "after_workflow")?;
    assert!(rt.store.read(|db| handoff_offered(db, &shared))?);
    let child = rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET parent_id=? WHERE id=?",
            params![owner.id, shared.id],
        )?;
        db.get(&shared.id)
    })?;
    workflow(&rt, &child, "", "after_workflow")?;
    assert!(!rt.store.read(|db| handoff_offered(db, &child))?);
    assert!(!rt.store.read(|db| handoff_offered(db, &shared))?);
    assert_eq!(rt.store.task_events(&task, "workflow_hook", 10)?.len(), 1);
    Ok(())
}

#[test]
fn no_declaration_or_unsuccessful_ending_never_offers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = runtime(dir.path())?;
    let task = reviewed(&rt, false)?;
    let cancelled = root(&rt, TaskMode::Development, true)?;
    let blocked = root(&rt, TaskMode::Development, true)?;
    let end = |task: &Task, phase: &str| {
        rt.store
            .write(|db| db.test_transition(task, phase, phase, Value::Null, json!({})))
    };
    for task in [
        task,
        end(&cancelled, "cancelled")?,
        end(&blocked, "blocked")?,
    ] {
        workflow(&rt, &task, "", "after_workflow")?;
        assert!(!rt.store.read(|db| handoff_offered(db, &task))?);
        assert!(rt.store.task_events(&task, "workflow_hook", 10)?.is_empty());
    }
    Ok(())
}

#[test]
fn archived_delivery_needs_a_fresh_offer_bound_to_this_exact_result() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = runtime(dir.path())?;
    let root = root(&rt, TaskMode::Brainstorming, true)?;
    let manifest = json!({"format":1,"base":"a".repeat(40),"summary":"Storage",
        "paths":["notes.md"],"citations":[]});
    let docs =
        json!({"notes.md":"Keep a local database.","loop-manifest.json":manifest.to_string()});
    let prompt = json!({"id":"abcdef123456","kind":"final","version":1,"question":"Approve?",
        "documents":docs,"digest":document_digest(&docs)?,"optional":true});
    let delivered = rt.store.write(|db| test_delivery(db, &root, &prompt))?;
    workflow(&rt, &delivered, "", "after_workflow")?;
    let archived = rt.store.write(|db| {
        assert!(handoff_offered(db, &delivered)?);
        let approved = db.brainstorm_decide(
            &delivered,
            "abcdef123456",
            "approve",
            None,
            None,
            local_actor()?,
        )?;
        assert!(!handoff_offered(db, &approved)?);
        db.patch_task(
            &approved,
            "done",
            "brainstorm_exported",
            json!({"brainstorm_export":"archive"}),
            json!({}),
        )
    })?;
    assert!(!rt.store.read(|db| handoff_offered(db, &archived))?);
    workflow(&rt, &archived, "", "after_workflow")?;
    rt.store.write(|db| {
        assert!(handoff_offered(db, &archived)?);
        assert!(!handoff_offered(db, &delivered)?);
        let original = &archived.data;
        for (path, value) in [
            ("/work_version", json!(2)),
            ("/work_state/epoch", json!(2)),
            ("/work_state/candidate_id", json!("other")),
            ("/brainstorm_digest", json!("other")),
            ("/agent_workflow_digest", json!("other")),
            ("/brainstorm_documents/notes.md", json!("edited")),
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(path).unwrap() = value;
            db.execute(
                "UPDATE tasks SET data=? WHERE id=?",
                params![changed, archived.id],
            )?;
            let stale = db.get(&archived.id)?;
            assert!(!handoff_offered(db, &stale)?, "{path}");
            assert!(!handoff_offered(db, &archived)?, "{path}");
        }
        db.execute(
            "UPDATE tasks SET data=?,generation=generation+1 WHERE id=?",
            params![original, archived.id],
        )?;
        assert!(!handoff_offered(db, &db.get(&archived.id)?)?);
        db.execute(
            "UPDATE tasks SET generation=? WHERE id=?",
            params![archived.generation, archived.id],
        )?;
        assert!(handoff_offered(db, &archived)?);
        db.execute(
            "DELETE FROM events WHERE task_id=? AND kind='work_step'",
            [&archived.id],
        )?;
        assert!(!handoff_offered(db, &archived)?);
        Ok(())
    })
}
