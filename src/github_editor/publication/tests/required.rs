use super::*;
use crate::brainstorming::{document_digest, test_delivery};
use crate::github_editor::{context, contract::EditorComment, scheduler};
use crate::workflow::{
    config,
    publication::{destination, waiting},
};

fn reviewed(rt: &Runtime, mode: TaskMode) -> Result<Task> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/workflows")
        .join(format!("{}.yaml", mode.canonical_name()));
    reviewed_with(rt, mode, config::load(&path)?)
}

fn reviewed_with(rt: &Runtime, mode: TaskMode, workflow: Value) -> Result<Task> {
    let parked = rt.store.write(|db| {
        let root = db.add_local_mode(&mode.spec_from_text("Store the note.")?,
            json!({"agent_workflow":workflow,"require_publication":true,
                "publication_destination":destination(&rt.settings)}),mode)?;
        if mode.is_brainstorming() {
            let manifest = json!({"format":1,"base":"a".repeat(40),"summary":"Local notes",
                "paths":["notes.md"],"citations":[]});
            let docs = json!({"notes.md":"Store the note in a local database.",
                "loop-manifest.json":manifest.to_string()});
            let prompt = json!({"id":"abcdef123456","kind":"final","version":1,
                "question":"Approve?","documents":docs,"digest":document_digest(&docs)?,"optional":true});
            return test_delivery(db,&root,&prompt);
        }
        let binding = json!({"base":"a".repeat(40),"head":"b".repeat(40),"policy":rt.settings.policy,"revision":root.revision});
        let checked = db.patch_task(&root,"review","checks_passed",json!({
            "base":binding["base"],"candidate":binding["head"],"policy":binding["policy"],
            "validation":crate::patch(&binding,json!({"checks":{"test":{"exit":0,"assertions":{}}}})),
            "review":crate::patch(&binding,json!({"verdict":"approve"}))
        }),json!({}))?;
        let approved = crate::engine::review::test_bound_approval(db,&checked)?;
        assert!(crate::engine::review_matches(&approved,&rt.settings.policy));
        db.test_transition(&approved,"done","accepted",Value::Null,json!({}))
    })?;
    assert!(waiting(&parked));
    assert!(!rt.recover_workflow_endings()?);
    Ok(parked)
}

fn draft(rt: &Runtime, task: &Task) -> Result<PublicationSubmission> {
    let source = rt.store.read(|db| context::source(db, task))?;
    Ok(PublicationSubmission {
        task_id: task.id.clone(),
        target: context::recommended_target(task),
        version: context::current_source_version(task),
        source_digest: source.digest,
        title: "Local storage".into(),
        body: "Store notes in a local database.".into(),
        telegram_summary: "Local storage reviewed.".into(),
        assets: vec![],
        comments: (1..=2)
            .map(|i| EditorComment {
                key: task.mode.is_brainstorming().then(|| format!("finding-{i}")),
                reply_to: None,
                body: format!("Finding {i}"),
            })
            .collect(),
    })
}

fn publish(
    rt: &Runtime,
    task: &Task,
    draft: &PublicationSubmission,
    io: &mut Fake,
) -> Result<PublishedReceipt> {
    publish_with(
        rt,
        task,
        draft,
        draft.version,
        &draft.source_digest,
        None,
        io,
    )
}

fn assert_settled(rt: &Runtime, parked: &Task, draft: &PublicationSubmission) -> Result<()> {
    let done = rt.store.get(&parked.id)?;
    assert_eq!(done.phase, "done");
    assert_eq!(done.generation, parked.generation + 1);
    assert!(done.data.get("waiting").is_none());
    let facts = rt.store.read(|db| diagnostics::delivery_facts(db, &done))?;
    assert_eq!(
        facts["current_verified"]["source_digest"],
        draft.source_digest
    );
    assert_eq!(facts["confirmed_event_id"], facts["event_id"]);
    assert!(!rt.recover_required_publications()?);
    assert!(!rt.recover_workflow_endings()?);
    for kind in ["workflow_ended", "publication_verified"] {
        assert_eq!(rt.store.task_events(&done, kind, 10)?.len(), 1);
    }
    let hooks = rt.store.task_events(&done, "workflow_hook", 10)?;
    let mut endings = hooks
        .iter()
        .filter(|e| e["data"]["event"] == "after_workflow")
        .map(|e| {
            let receipt = &e["data"]["receipt"];
            (
                receipt["handler"].as_str(),
                receipt["state"].as_str(),
                receipt["passed"].as_bool(),
            )
        })
        .collect::<Vec<_>>();
    endings.sort_unstable();
    assert_eq!(
        endings,
        [
            (Some("github_sync"), Some("registered"), None),
            (Some("offer_handoff"), Some("checked"), Some(true)),
        ]
    );
    assert_eq!(scheduler::enqueue_missing_jobs(rt)?, 0);
    Ok(())
}

#[test]
fn restart_before_first_write_requires_the_original_destination_and_profiles() -> Result<()> {
    for change in [
        "repository",
        "category",
        "missing",
        "profile",
        "workflow_recovery",
    ] {
        let (dir, rt) = runtime()?;
        let config = std::fs::read_to_string(dir.path().join(".loop.toml"))?;
        let mode = TaskMode::Brainstorming;
        let (rt, parked) = if change == "profile" {
            let with_profile = format!(
                "{config}\n[pi.agents.copy_editor]\nextends='github_editor'\ndescription='Copy editor'\nmodel='test/copy'\n"
            );
            let rt = crate::test_support::local_runtime(dir.path(), &with_profile)?;
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/workflows/brainstorming.yaml");
            // A missing role elsewhere in the workflow invalidates even a
            // still-configured github_editor.
            let yaml = std::fs::read_to_string(&path)?
                .replace("  tech:\n", "  tech:\n    model: copy_editor\n");
            let parked = reviewed_with(&rt, mode, config::load_text(&path, &yaml)?)?;
            (rt, parked)
        } else {
            let parked = reviewed(&rt, mode)?;
            (rt, parked)
        };
        // Hold the source phase constant so a stale digest cannot mask a
        // missing workflow_recovery guard. Ordinary blocks may report progress.
        let parked = if change == "workflow_recovery" {
            rt.store.write(|db| {
                db.execute("UPDATE tasks SET phase='blocked', data=json_set(data,'$.block.reason','checks') WHERE id=?", [&parked.id])?;
                db.get(&parked.id)
            })?
        } else {
            parked
        };
        let current = draft(&rt, &parked)?;
        scheduler::workflow_sync(&rt, &parked)?;
        let job = rt
            .store
            .write(|db| db.claim_next_editor_job(now()))?
            .unwrap();
        assert_eq!(job.task_id, parked.id);
        let changed = match change {
            "repository" => config.replace("acme/repo", "other/repo"),
            "category" => config.replace("DIC_category", "DIC_other"),
            "missing" => {
                rt.store.write(|db| {
                    db.execute("UPDATE tasks SET data=json_remove(data,'$.publication_destination') WHERE id=?", [&parked.id])?;
                    Ok(())
                })?;
                config
            }
            "workflow_recovery" => {
                rt.store.write(|db| {
                    db.execute("UPDATE tasks SET data=json_set(data,'$.block.reason','workflow_recovery') WHERE id=?", [&parked.id])?;
                    Ok(())
                })?;
                config
            }
            _ => config,
        };
        drop(rt);
        let rt = crate::test_support::local_runtime(dir.path(), &changed)?;
        let live = rt.store.get(&parked.id)?;
        assert_eq!(rt.validate_workflow(&live).is_err(), change == "profile");
        let live_digest = draft(&rt, &live)?.source_digest;
        if change == "missing" {
            assert_ne!(current.source_digest, live_digest);
        } else {
            assert_eq!(current.source_digest, live_digest, "{change}");
        }
        let mut launches = 0;
        assert!(
            scheduler::execute_with(&rt, &job, |_, _, _| {
                launches += 1;
                bail!("unexpected model launch")
            })
            .is_err(),
            "{change}"
        );
        assert_eq!(launches, 0, "{change}");
        let mut io = Fake::new();
        assert!(
            publish(&rt, &parked, &current, &mut io).is_err(),
            "{change}"
        );
        assert_eq!(
            (io.creates, io.updates, io.comments.len()),
            (0, 0, 0),
            "{change}"
        );
        assert!(scheduler::sync_task(&rt, &parked.id).is_err());
        assert!(!rt.recover_required_publications()?);
        assert_eq!(rt.store.get(&parked.id)?, live);
        assert!(rt.store.task_events(&live, "pi_session", 10)?.is_empty());

        // A new source would normally supersede the claimed job.
        rt.store.event(
            "decision_answered",
            json!({"answers":["SQLite"]}),
            Some(&live),
            None,
        )?;
        scheduler::workflow_sync(&rt, &live)?;
        let healthy = rt.store.write(|db| db.add_topic("Healthy ordinary root"))?;
        scheduler::workflow_sync(&rt, &healthy)?;
        rt.store.event(
            "review",
            json!({"summary":"New finding"}),
            Some(&healthy),
            None,
        )?;
        assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 1, "{change}");
        assert_eq!(
            rt.store.read(|db| db.latest_editor_root(&live.id))?,
            Some(job)
        );
        assert_eq!(
            rt.store
                .write(|db| db.claim_next_editor_job(now()))?
                .unwrap()
                .task_id,
            healthy.id
        );
    }
    Ok(())
}

#[test]
fn changing_both_category_bindings_invalidates_receipts_and_pending_comments() -> Result<()> {
    for complete in [true, false] {
        let (dir, rt) = runtime()?;
        let config = std::fs::read_to_string(dir.path().join(".loop.toml"))?;
        let parked = reviewed(&rt, TaskMode::Brainstorming)?;
        let original = draft(&rt, &parked)?;
        let repo = "acme/repo";
        let mut io = Fake::new();
        if complete {
            publish(&rt, &parked, &original, &mut io)?;
        } else {
            journal::begin(&rt, &parked, repo, &original)?;
        }
        let before = rt.store.read(|db| context::source(db, &parked))?;
        drop(rt);

        // Simulate a damaged stored binding alongside matching project settings.
        // The repository, review, event cursor and revision stay unchanged.
        let reopen = |category: &str| -> Result<(Runtime, Task)> {
            let rt = crate::test_support::local_runtime(
                dir.path(),
                &config.replace("DIC_category", category),
            )?;
            let task = rt.store.write(|db| {
                db.execute("UPDATE tasks SET data=json_set(data,'$.publication_destination.ideas_category_id',?) WHERE id=?",
                    [category, &parked.id])?;
                db.get(&parked.id)
            })?;
            crate::workflow::publication::require_destination(&rt, &task)?;
            Ok((rt, task))
        };
        let (rt, changed) = reopen("DIC_other")?;
        let after = rt.store.read(|db| context::source(db, &changed))?;
        assert_eq!(before.base_digest, after.base_digest);
        assert_eq!(before.event_id, after.event_id);
        if complete {
            assert!(!rt.recover_required_publications()?);
            assert!(waiting(&rt.store.get(&parked.id)?));
            let facts = rt
                .store
                .read(|db| diagnostics::delivery_facts(db, &changed))?;
            assert!(facts["current_verified"].is_null());
            assert_eq!(facts["history"][0]["source_digest"], original.source_digest);
            assert!(reconcile_before_editor(&rt, &changed)?.is_none());
        } else {
            assert!(journal::carry_comments(&rt, &changed, original.target, repo)?.is_empty());
        }
        assert_ne!(before.event_digest, after.event_digest);
        assert_ne!(original.source_digest, after.digest);
        assert!(publish(&rt, &changed, &original, &mut io).is_err());
        drop(rt);

        let (rt, restored) = reopen("DIC_category")?;
        assert_eq!(draft(&rt, &restored)?.source_digest, original.source_digest);
        if complete {
            assert_eq!(
                scheduler::sync_task(&rt, &restored.id)?["reused_remote"],
                true
            );
            assert_settled(&rt, &parked, &original)?;
            assert_eq!((io.creates, io.updates, io.comments.len()), (1, 0, 2));
        } else {
            assert_eq!(
                journal::carry_comments(&rt, &restored, original.target, repo)?,
                original.comments
            );
            assert_eq!((io.creates, io.updates, io.comments.len()), (0, 0, 0));
        }
    }
    Ok(())
}

#[test]
fn optional_sync_preserves_the_original_event_digest() -> Result<()> {
    let (_dir, rt) = runtime()?;
    rt.store.write(|db| {
        let mut task = db.add_topic("Optional publication")?;
        let family = db.editor_event_family(&task)?;
        let (cursor, events) = db.editor_event_position(&family, i64::MAX)?;
        let original = crate::settings::digest(&json!([
            task.data["agent_workflow"]["digest"],
            family,
            events
        ]));
        let source = context::source(db, &task)?;
        assert_eq!(source.event_id, cursor);
        assert_eq!(source.event_digest, original);
        task.data["require_publication"] = json!(false);
        let explicit = context::source(db, &task)?;
        assert_eq!(explicit.event_digest, original);
        assert_eq!(explicit.digest, source.digest);
        Ok(())
    })
}

#[test]
fn queued_destination_mismatch_leaves_attempts_for_a_corrected_restart() -> Result<()> {
    let (dir, rt) = runtime()?;
    let config = std::fs::read_to_string(dir.path().join(".loop.toml"))?;
    let task = reviewed(&rt, TaskMode::Brainstorming)?;
    scheduler::workflow_sync(&rt, &task)?;
    let queued = rt
        .store
        .read(|db| db.latest_editor_root(&task.id))?
        .unwrap();
    drop(rt);

    let rt =
        crate::test_support::local_runtime(dir.path(), &config.replace("acme/repo", "other/repo"))?;
    let healthy = rt
        .store
        .write(|db| db.add_topic("Publish ordinary progress."))?;
    scheduler::workflow_sync(&rt, &healthy)?;
    assert_eq!(scheduler::claim_ready(&rt)?.unwrap().task_id, healthy.id);
    assert!(scheduler::claim_ready(&rt)?.is_none());
    assert_eq!(rt.store.read(|db| db.get_editor_job(&queued.id))?, queued);
    drop(rt);

    let rt = crate::test_support::local_runtime(dir.path(), &config)?;
    let claimed = scheduler::claim_ready(&rt)?.unwrap();
    assert_eq!(claimed.id, queued.id);
    assert_eq!(claimed.attempts, 1);
    Ok(())
}

#[test]
fn destination_change_during_issue_lookup_stops_the_write() -> Result<()> {
    let (dir, rt) = runtime()?;
    let task = reviewed(&rt, TaskMode::Development)?;
    let current = draft(&rt, &task)?;
    let path = dir.path().join(".loop.toml");
    let mut io = Fake::new();
    io.on_lookup = Some(Box::new(move || {
        let config = std::fs::read_to_string(&path)?;
        std::fs::write(path, config.replace("acme/repo", "other/repo"))?;
        Ok(())
    }));
    assert!(publish(&rt, &task, &current, &mut io).is_err());
    assert!(io.on_lookup.is_none());
    assert_eq!((io.creates, io.updates, io.comments.len()), (0, 0, 0));
    assert!(waiting(&rt.store.get(&task.id)?));
    Ok(())
}

#[test]
fn restart_waits_for_all_comments_and_current_events_then_settles_once() -> Result<()> {
    let (dir, rt) = runtime()?;
    let parked = reviewed(&rt, TaskMode::Brainstorming)?;
    let mut io = Fake::new();
    let old = draft(&rt, &parked)?;
    io.drop_comment = Some(2);
    assert!(publish(&rt, &parked, &old, &mut io).is_err());
    assert_eq!((io.creates, io.comments.len()), (1, 2));
    drop(rt);
    let config = std::fs::read_to_string(dir.path().join(".loop.toml"))?;
    let rt = crate::test_support::local_runtime(dir.path(), &config)?;
    rt.run_local_once()?;
    assert!(waiting(&rt.store.get(&parked.id)?));
    assert!(
        rt.store
            .task_events(&parked, "workflow_hook", 10)?
            .is_empty()
    );
    publish(&rt, &parked, &old, &mut io)?;
    assert_eq!((io.creates, io.comments.len()), (1, 2));
    rt.store.event(
        "decision_answered",
        json!({"answers":["SQLite"]}),
        Some(&parked),
        None,
    )?;
    assert!(!rt.recover_required_publications()?);
    assert!(waiting(&rt.store.get(&parked.id)?));
    let mut current = draft(&rt, &parked)?;
    assert_eq!(current.version, old.version);
    assert_ne!(current.source_digest, old.source_digest);
    current.body = "Use SQLite for notes.".into();
    publish(&rt, &parked, &current, &mut io)?;
    assert_eq!((io.creates, io.updates, io.comments.len()), (1, 1, 2));
    drop(rt);
    let rt = crate::test_support::local_runtime(dir.path(), &config)?;
    rt.run_local_once()?;
    assert_settled(&rt, &parked, &current)
}

#[test]
fn a_new_revision_does_not_inherit_a_verified_discussion() -> Result<()> {
    let (_dir, rt) = runtime()?;
    let first = reviewed(&rt, TaskMode::Brainstorming)?;
    let mut io = Fake::new();
    let original = draft(&rt, &first)?;
    publish(&rt, &first, &original, &mut io)?;
    let next = rt.store.write(|db| {
        let revised = db.revise(
            &first,
            &first.mode.spec_from_text("Keep notes offline.")?,
            None,
        )?;
        assert!(revised.data.get("waiting").is_none());
        let mut prompt = first.data["brainstorm_prompt"].clone();
        prompt["version"] = revised.data["work_version"].clone();
        test_delivery(db, &revised, &prompt)
    })?;
    assert!(waiting(&next));
    assert!(context::current_source_version(&next) > original.version);
    assert!(!rt.recover_required_publications()?);
    assert!(waiting(&rt.store.get(&next.id)?));
    assert!(publish(&rt, &first, &original, &mut io).is_err());
    assert_eq!((io.creates, io.updates), (1, 0));
    Ok(())
}

#[test]
fn manual_sync_reuses_verified_issue_and_rechecks_development_evidence() -> Result<()> {
    for stale in [false, true] {
        let (_dir, rt) = runtime()?;
        let parked = reviewed(&rt, TaskMode::Development)?;
        let mut io = Fake::new();
        let current = draft(&rt, &parked)?;
        publish(&rt, &parked, &current, &mut io)?;
        if stale {
            rt.store
                .event("checks_passed", json!({}), Some(&parked), None)?;
        }
        let facts = rt
            .store
            .read(|db| diagnostics::delivery_facts(db, &parked))?;
        assert_eq!(
            facts["current_verified"]["source_digest"],
            current.source_digest
        );
        let result = scheduler::sync_task(&rt, &parked.id);
        if stale {
            assert!(result.is_err());
            assert!(waiting(&rt.store.get(&parked.id)?));
            assert!(!rt.recover_workflow_endings()?);
        } else {
            assert_eq!(result?["reused_remote"], true);
            assert_settled(&rt, &parked, &current)?;
        }
    }
    Ok(())
}
