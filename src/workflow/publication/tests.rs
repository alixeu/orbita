use super::*;
use crate::github_editor::context;
use crate::store::NewPublication;
use crate::test_support::local_runtime;

const CONFIG: &str = "[project]\nallowed_paths=['src/**']\n[pi]\nbinary='/usr/bin/false'\n[checks.test]\nargv=['true']\n[github_editor]\nenabled=true\nrepository='acme/repo'\nideas_category_id='DIC_category'\n";

fn add(rt: &Runtime, mode: TaskMode, required: bool) -> Result<Task> {
    let snapshot = crate::workflow::builtin(mode)?;
    let mut data = json!({"agent_workflow":snapshot});
    if required {
        data["require_publication"] = json!(true);
        data["publication_destination"] = destination(&rt.settings);
    }
    rt.store
        .write(|db| db.add_local_mode(&mode.spec_from_text("Publish this note.")?, data, mode))
}

#[test]
fn only_an_explicit_workflow_root_waits_and_cancellation_clears_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let ordinary = add(&rt, TaskMode::Development, false)?;
    let root = add(&rt, TaskMode::Development, true)?;
    rt.store.write(|db| {
        let fixture = db.add_description("Publish this note.")?;
        for task in [fixture, ordinary] {
            assert_eq!(
                db.test_transition(&task, "done", "accepted", Value::Null, json!({}))?
                    .phase,
                "done"
            );
        }
        let mut child = root.clone();
        child.parent_id = Some(crate::id());
        assert_eq!(
            delivery_phase(db, &child, "done", &mut child.data.clone())?,
            "done"
        );
        let run = db.start(&root)?;
        let parked = db.transition(
            &root,
            "done",
            "accepted",
            Value::Null,
            json!({}),
            Some(&run),
            0,
        )?;
        assert!(waiting(&parked));
        assert!(!db.run_is_current(&root, &run)?);
        assert!(db.next()?.is_none());
        assert!(
            db.test_transition(&parked, "done", "bypass", Value::Null, json!({}))
                .is_err()
        );
        let cancelled =
            db.test_transition(&parked, "cancelled", "cancelled", Value::Null, json!({}))?;
        assert_eq!(cancelled.phase, "cancelled");
        assert!(cancelled.data.get("waiting").is_none());
        Ok(())
    })
}

fn record_issue(
    db: &Db<'_>,
    parked: &Task,
    source: context::Source,
) -> Result<crate::store::Publication> {
    db.upsert_publication(&NewPublication {
        task_id: parked.id.clone(),
        repository: "acme/repo".into(),
        target_type: "issue".into(),
        remote_id: Some("I_1".into()),
        remote_number: Some(1),
        remote_url: "https://github.com/acme/repo/issues/1".into(),
        source_version: parked.revision,
        source_digest: source.digest,
        publication_digest: "fake".into(),
        title: "Example".into(),
        telegram_summary: String::new(),
        review_verdict: None,
        assets_json: "[]".into(),
        verified_at: Some(crate::now()),
    })
}

fn parked_issue(rt: &Runtime, lose_approval: bool) -> Result<Task> {
    let root = add(rt, TaskMode::Development, true)?;
    rt.store.write(|db| {
        let binding = json!({"base":"a".repeat(40),"head":"b".repeat(40),
            "policy":rt.settings.policy,"revision":root.revision});
        let checked = db.patch_task(&root,"review","checks_passed",json!({
            "base":binding["base"],"candidate":binding["head"],"policy":binding["policy"],
            "validation":crate::patch(&binding,json!({"checks":{"test":{"exit":0,"assertions":{}}}})),
            "review":crate::patch(&binding,json!({"verdict":"approve"}))
        }), json!({}))?;
        let approved = engine::review::test_bound_approval(db, &checked)?;
        let parked = db.test_transition(&approved,"done","accepted",Value::Null,json!({}))?;
        assert!(waiting(&parked));
        current_delivery(db, &parked)?;
        if lose_approval {
            assert_eq!(db.execute("DELETE FROM events WHERE task_id=? AND kind='candidate_approved'", [&parked.id])?, 1);
        }

        // Verify the editor's exact current source even after the approval was lost.
        let source = context::source(db, &parked)?;
        let event_id = source.event_id;
        let issue = record_issue(db, &parked, source)?;
        let progress = json!({"revision":parked.revision,"event_id":event_id,
            "source_version":issue.source_version,"source_digest":issue.source_digest,
            "publication_digest":issue.publication_digest,
            "main":{"id":issue.remote_id,"verified_at":issue.verified_at},"comments":{}});
        db.set_meta(&format!("editor_receipt:{}",issue.id), &progress)?;
        db.set_meta(&format!("editor_progress:{}:issue",parked.id), &progress)?;
        db.set_meta(&format!("editor_journal:{}:issue",parked.id),
            &crate::patch(&progress,json!({"complete":true,"repository":issue.repository})))?;
        assert!(verified(db, &parked)?);
        Ok(parked)
    })
}

#[test]
fn verified_issue_cannot_complete_without_the_candidate_approval_event() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let parked = parked_issue(&rt, true)?;
    assert!(!rt.recover_required_publication(&parked.id)?);
    assert_eq!(rt.store.get(&parked.id)?, parked);
    assert!(
        rt.store
            .task_events(&parked, "publication_verified", 1)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn required_publication_rechecks_the_frozen_destination_live_and_after_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let parked = parked_issue(&rt, false)?;
    let ordinary = add(&rt, TaskMode::Development, false)?;
    require_destination(&rt, &parked)?;
    for config in [
        CONFIG.replace("acme/repo", "acme/other"),
        CONFIG.replace("DIC_category", "DIC_other"),
        CONFIG.replace("enabled=true", "enabled=false"),
    ] {
        let restarted = local_runtime(dir.path(), &config)?;
        for runtime in [&rt, &restarted] {
            require_destination(runtime, &ordinary)?;
            assert!(require_destination(runtime, &parked).is_err());
            assert!(!runtime.recover_required_publications()?);
            assert_eq!(runtime.store.get(&parked.id)?, parked);
        }
    }
    let mut invalid = local_runtime(dir.path(), CONFIG)?;
    invalid.settings.github_editor.ideas_category_id = Some("DIC_other".into());
    assert!(require_destination(&invalid, &parked).is_err());
    assert!(!invalid.recover_required_publications()?);
    invalid.settings.github_editor = rt.settings.github_editor.clone();
    invalid.settings.checks.clear();
    assert!(!invalid.recover_required_publications()?);
    assert_eq!(rt.store.get(&parked.id)?, parked);
    assert!(rt.recover_required_publications()?);
    assert_eq!(rt.store.get(&parked.id)?.phase, "done");
    Ok(())
}

#[test]
fn required_publication_never_infers_a_missing_destination_from_a_receipt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let parked = parked_issue(&rt, false)?;
    let historical = rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.publication_destination') WHERE id=?",
            [&parked.id],
        )?;
        db.get(&parked.id)
    })?;
    assert!(!crate::workflow::same_binding(&historical, &parked));
    assert!(require_destination(&rt, &historical).is_err());
    assert!(!rt.recover_required_publications()?);
    assert_eq!(rt.store.get(&parked.id)?, historical);
    let mut redirected = parked.clone();
    redirected.data["publication_destination"]["ideas_category_id"] = json!("DIC_other");
    assert!(!crate::workflow::same_binding(&redirected, &parked));
    assert!(require_destination(&rt, &redirected).is_err());
    let mut optional = parked.clone();
    optional.data["require_publication"] = json!(false);
    assert!(!crate::workflow::same_binding(&optional, &parked));
    Ok(())
}

#[test]
fn local_run_does_not_publish_or_accept_a_bare_verified_row_at_event_zero() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), CONFIG)?;
    let root = add(&rt, TaskMode::Development, true)?;
    let parked = rt.store.write(|db| {
        let parked = db.patch_task(
            &root,
            "done",
            "accepted",
            json!({"policy":rt.settings.policy}),
            json!({}),
        )?;
        let source = context::source(db, &parked)?;
        assert_eq!(source.event_id, 0);
        record_issue(db, &parked, source)?;
        assert!(github_editor::delivery_facts(db, &parked)?["current_verified"].is_object());
        assert!(!verified(db, &parked)?);
        Ok(parked)
    })?;
    rt.run_local_once()?;
    let after = rt.store.get(&parked.id)?;
    assert_eq!(after.generation, parked.generation);
    assert!(waiting(&after));
    assert!(
        rt.store
            .task_events(&after, "workflow_ended", 10)?
            .is_empty()
    );
    assert!(
        rt.store
            .read(|db| db.list_editor_jobs(Some(&after.id), 1))?
            .is_empty()
    );
    Ok(())
}
