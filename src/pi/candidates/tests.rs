use super::*;
use rusqlite::params;

fn report(actions: Vec<Value>) -> Report {
    Report {
        actions,
        text: "Short summary".into(),
        dispatch: false,
        failed_tools: Default::default(),
        decision_conflict: false,
        decision_receipt: None,
        result: Value::Null,
        model: String::new(),
        thinking: None,
        session: "author".into(),
        tools: 0,
    }
}

fn draft() -> Vec<Value> {
    vec![
        json!({"name":"document","args":{"path":"proposal.md","text":"First paragraph\n\nSecond paragraph"}}),
        json!({"name":"add_acceptance","args":{"text":"Re-run all tests and confirm they pass."}}),
        review(),
    ]
}

fn review() -> Value {
    json!({"name":"request_review","args":{}})
}

fn document(text: &str) -> Value {
    json!({"name":"document","args":{"path":"proposal.md","text":text}})
}

#[test]
#[ignore = "offline merge replay"]
fn replay_merge_response_repair() -> Result<()> {
    let path = std::env::var_os("ORBITA_MERGE_REPLAY")
        .unwrap_or_else(|| "tests/offline/merge.json".into());
    let replay: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let invariant = replay["state"]["research_outline"]["invariants"][0]
        .as_str()
        .unwrap();
    let failed = &replay["drafts"][0];
    let corrected = &replay["drafts"][1]["content"];
    let context = json!({"untrusted_candidate_documents":corrected["documents"]});
    let mut actions = Vec::new();
    // Responses are no longer draft operations. Replay each location as a
    // separate acceptance item so repair itself must coalesce repeated items.
    for response in corrected["responses"].as_array().unwrap() {
        for location in response["locations"].as_array().unwrap() {
            let text = format!("{invariant}: {location}");
            actions.push(json!({"name":"add_acceptance","args":{"text":text}}));
        }
    }
    assert_eq!(actions.len(), 3);
    actions.push(review());
    let changes = repair::apply(&mut actions, Some(failed))?;
    assert_eq!(changes.as_array().unwrap().len(), 2);
    let result = brainstorming::complete(
        "brainstorm_synthesize",
        true,
        &context,
        "Repaired draft",
        &actions,
    )?;
    brainstorming::validate("brainstorm_synthesize", &result, true, &context)?;
    assert_eq!(result["documents"], corrected["documents"]);
    assert!(result.get("responses").is_none());
    let expected = corrected["responses"][1]["locations"].as_array().unwrap();
    assert_ne!(expected[0]["quote"], expected[1]["quote"]);
    let items = result["implementation_acceptance"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let mut checks = Vec::new();
    for (item, location) in items.iter().zip(expected) {
        assert_eq!(item, &format!("{invariant}: {location}"));
        let mut check = location.clone();
        check["assessment"] = item.clone();
        checks.push(check);
    }
    brainstorming::review::validate(
        &json!({"status":"verified","summary":invariant,"checks":checks}),
        &context,
    )
}

#[test]
fn frozen_directories_detect_wrong_prefix_and_allow_valid_paths() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (task, run) = fixture(&store)?;
    let tree = tempfile::tempdir()?;
    for file in [
        "docs/design/old.md",
        "docs/research/keep.md",
        "docs/research/index.md",
    ] {
        let path = tree.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, "old")?;
    }
    let open = |ctx: &Value| {
        Writer::open(
            Workspace::new(tree.path(), ctx),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            "lead",
            &mut ctx.clone(),
        )
    };
    let save = |path: &str, text: &str| json!({"name":"document","args":{"path":path,"text":text}});
    let inspect = |args: Value| json!({"name":"inspect_candidate","args":args});
    let writer = open(&json!({}))?;
    for path in [
        "proposal/docs/design/new.md",
        "a/b/docs/design/new.md",
        "../outside.md",
    ] {
        assert!(
            writer
                .workspace
                .validate(&content(&[save(path, "draft")]))
                .is_err(),
            "{path}"
        );
    }
    let bad = save("proposal/docs/design/new.md", "Title\nTarget");
    let problem = writer.preview_actions(vec![bad.clone()], inspect(json!({})), None)?;
    assert!(problem["baseline_incomplete"].is_string());
    assert!(writer.preview_actions(vec![bad], review(), None).is_err());

    let docs = vec![save("docs/research/index.md", "[keep](keep.md)\nTarget")];
    let result =
        writer.preview_actions(docs.clone(), inspect(json!({"include_report":true})), None)?;
    assert_eq!(result["broken_link_count"], 0);
    let args = json!({"path":"docs/research/index.md","first_line":2});
    let review_context = json!({
        "untrusted_candidate_documents": content(&docs)["documents"],
        "untrusted_inspection": writer.preview_actions(docs, review(), None)?,
    });
    assert_eq!(
        preflight::reviewed(&review_context, &inspect(args), tree.path())?["excerpt"]["quote"],
        "Target"
    );
    assert!(
        preflight::reviewed(
            &review_context,
            &save("docs/research/index.md", "new"),
            tree.path()
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn automatic_restore_preserves_metadata_and_requires_request_review() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (task, run) = fixture(&store)?;
    let ctx = json!({"version":1,"base":"frozen"});
    let open = || {
        Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            "lead",
            &mut ctx.clone(),
        )
    };
    let mut initial = report(draft()[..2].to_vec());
    assert!(open()?.settle(&mut initial, &ctx).is_err());
    let writer = open()?;
    let read = json!({"name":"inspect_candidate","args":{"path":"proposal.md","first_line":1,"last_line":1}});
    assert_eq!(
        writer.preview_actions(vec![], read, None)?["excerpt"]["quote"],
        "First paragraph"
    );
    assert!(
        writer
            .settle(&mut report(vec![document("New\n\nSecond paragraph")]), &ctx)
            .is_err()
    );
    let mut fixed = report(vec![document("New\n\nSecond paragraph"), review()]);
    open()?.settle(&mut fixed, &ctx)?;
    assert_eq!(
        fixed.result["documents"][0]["text"],
        "New\n\nSecond paragraph"
    );
    assert_eq!(
        fixed.result["implementation_acceptance"][0],
        draft()[1]["args"]["text"]
    );
    Ok(())
}

#[test]
fn checkout_collects_explicit_restored_or_default_docs_and_verifies_reviewer_integrity()
-> Result<()> {
    let direct = json!({"deliverable_intent":{"kind":"direct_paths","paths":["a.md","alias/a.md","proposal.md","notes.md","docs/guide.md","docs/other.md"]}});
    let work = tempfile::tempdir()?;
    let tree = work.path();
    std::fs::write(tree.join("other.md"), "unrelated")?;
    std::fs::write(tree.join("proposal.md"), "default body")?;
    std::fs::write(tree.join("a.md"), "alpha")?;
    let checkout = checkout::Checkout::open(tree, None, true, &[], &direct)?;
    let mut actions = vec![
        json!({"name":"write","args":{"path":"ignored.md","sha256":"deadbeef"}}),
        json!({"name":"edit","args":{"path":"ignored.md","sha256":"deadbeef"}}),
        review(),
    ];
    checkout.collect(&mut actions)?;
    assert_eq!(
        content(&actions)["documents"],
        json!([{"path":"proposal.md","text":"default body"}])
    );
    let mut explicit =
        vec![json!({"name":"request_review","args":{"paths":["a.md","proposal.md","a.md"]}})];
    checkout.collect(&mut explicit)?;
    assert_eq!(
        content(&explicit)["documents"],
        json!([{"path":"a.md","text":"alpha"},{"path":"proposal.md","text":"default body"}])
    );
    let review_dir = tempfile::tempdir()?;
    let review_checkout = checkout::Checkout::open(
        review_dir.path(),
        None,
        false,
        &[json!({"path":"a.md","text":"frozen"})],
        &direct,
    )?;
    review_checkout.verify_unmodified()?;
    std::fs::write(review_dir.path().join("a.md"), "tampered")?;
    assert!(review_checkout.verify_unmodified().is_err());
    let outside = tempfile::tempdir()?;
    std::os::unix::fs::symlink(outside.path(), tree.join("alias"))?;
    assert!(
        checkout::Checkout::open(
            tree,
            None,
            true,
            &[json!({"path":"alias/a.md","text":"unsafe"})],
            &direct
        )
        .is_err()
    );
    assert!(!outside.path().join("a.md").exists());
    Ok(())
}

#[test]
fn preview_and_submission_share_the_same_snapshot_and_keep_original_criteria() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (task, run) = fixture(&store)?;
    let root = tempfile::tempdir()?;
    std::fs::create_dir(root.path().join("design"))?;
    std::fs::write(root.path().join("design/old.md"), "old summary")?;
    let context = json!({"version":1,"base":"frozen"});
    let open = || {
        Writer::open(
            Workspace::new(root.path(), &context),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            "lead",
            &mut context.clone(),
        )
    };
    let first = open()?;
    let doc = json!({"name":"document","args":{"path":"proposal.md","text":"Title\n[old](design/missing.md)"}});
    let check = json!({"name":"add_acceptance","args":{"text":"Reduce by about one third"}});
    let actions = vec![doc, check.clone()];
    let inspect = json!({"name":"inspect_candidate","args":{"path":"proposal.md","first_line":2,"include_report":true}});
    let preview = first.preview_actions(actions.clone(), inspect.clone(), None)?;
    assert_eq!(preview["broken_link_count"], 1);
    assert_eq!(preview["excerpt"]["quote"], "[old](design/missing.md)");
    assert!(
        first
            .preview_actions(actions.clone(), review(), None)
            .is_err()
    );
    assert_eq!(open()?.head, 0);
    let mut original = report(actions);
    assert!(
        first
            .settle(&mut original, &context)
            .unwrap_err()
            .to_string()
            .contains("broken relative link")
    );
    let second = open()?;
    let mut actions = vec![
        document("Title\nNew body"),
        json!({"name":"add_acceptance","args":{"text":"Reduce by at least one third"}}),
    ];
    let pre = second.preview_actions(actions.clone(), inspect, None)?;
    assert_eq!(pre["broken_link_count"], 0);
    assert_eq!(pre["excerpt"]["quote"], "New body");
    assert_eq!(pre["acceptance_change"]["original"][0], check["args"]);
    actions.push(review());
    let mut repaired = report(actions);
    second.settle(&mut repaired, &context)?;
    assert_eq!(
        repaired.result["inspection"]["documents_digest"],
        pre["documents_digest"]
    );
    assert_eq!(
        repaired.result["inspection"]["acceptance_change"],
        pre["acceptance_change"]
    );
    Ok(())
}

#[test]
fn same_turn_change_is_preserved_across_review_and_isolated_by_version() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (task, run) = fixture(&store)?;
    let context = json!({"version":1,"base":"fixed"});
    let open = |mut ctx: Value| {
        Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            "lead",
            &mut ctx,
        )
    };
    let mut initial = report(draft());
    open(context.clone())?.settle(&mut initial, &context)?;
    let original = json!([draft()[1]["args"]]);
    let revised = open(json!({"version":1,"base":"fixed","untrusted_review":{"status":"revise"}}))?;
    assert_eq!(revised.original_acceptance(&[]), original);
    for other in [
        json!({"version":2,"base":"fixed"}),
        json!({"version":1,"base":"other"}),
    ] {
        assert_eq!(open(other)?.original_acceptance(&[]), json!([]));
    }
    Ok(())
}

#[test]
fn dispatch_collects_only_changed_files_and_keeps_restored_paths() -> Result<()> {
    let direct = json!({"deliverable_intent":{"kind":"direct_paths","paths":["a.md","alias/a.md","proposal.md","notes.md","docs/guide.md","docs/other.md"]}});
    let root = tempfile::tempdir()?;
    let tree = root.path();
    crate::test_support::init_repo(tree)?;
    std::fs::write(tree.join("proposal.md"), "Tracked proposal")?;
    crate::workspace::git_text(tree, &["add", "proposal.md"])?;
    crate::workspace::git_text(tree, &["commit", "-qm", "Tracked proposal"])?;
    let checkout = checkout::Checkout::open(tree, None, true, &[], &direct)?;
    assert!(checkout.dispatch_docs()?.is_empty());
    let restored = [json!({"path":"proposal.md","text":"Tracked proposal"})];
    let checkout = checkout::Checkout::open(tree, None, true, &restored, &direct)?;
    std::fs::write(tree.join("notes.md"), "Additional findings")?;
    let docs = checkout.dispatch_docs()?;
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[0]["args"], restored[0]);
    assert_eq!(docs[1]["args"]["path"], "notes.md");
    let restored = content(&docs);
    let checkout = checkout::Checkout::open(
        tree,
        None,
        true,
        restored["documents"].as_array().unwrap(),
        &direct,
    )?;
    assert!(checkout.dispatch_docs()?.is_empty());
    Ok(())
}

#[test]
fn dispatch_restores_latest_draft_across_phases_and_isolates_epochs() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (mut task, run) = fixture(&store)?;
    task.data["work_version"] = json!(1);
    let open = |phase: &'static str| {
        Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &task,
            &run,
            phase,
            "research_lead",
            &mut json!({"version":1,"base":"same"}),
        )
    };
    let dispatch = report(vec![
        json!({"name":"delegate_task","args":{"task":"Assess risks"}}),
    ]);
    open("brainstorm_overall")?.save_dispatch(&dispatch, &[document("First")])?;
    let writer = open("brainstorm_synthesize")?;
    assert_eq!(writer.restored()[0]["text"], "First");
    writer.save_dispatch(&dispatch, &[])?;
    writer.save_dispatch(&dispatch, &[document("First")])?;
    assert_eq!(open("brainstorm_synthesize")?.head, 1);
    writer.save_dispatch(&dispatch, &[document("Second")])?;
    let writer = open("brainstorm_synthesize")?;
    assert_eq!(writer.head, 2);
    assert_eq!(writer.restored()[0]["text"], "Second");
    assert_eq!(
        store.read(|db| staged_documents(db, &task))?,
        writer.restored()
    );
    let mut actions = vec![review()];
    repair::apply(&mut actions, writer.previous.as_ref())?;
    assert_eq!(actions, [document("Second"), review()]);
    let mut next = task.clone();
    let mut state = crate::orchestration::workflow::State::load(&next.data)?;
    state.epoch += 1;
    state.store_into(&mut next.data);
    assert!(store.read(|db| staged_documents(db, &next))?.is_empty());
    assert!(
        Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &next,
            &run,
            "brainstorm_synthesize",
            "research_lead",
            &mut json!({"version":1,"base":"same"})
        )?
        .restored()
        .is_empty()
    );
    Ok(())
}

#[test]
fn dispatch_keeps_saved_acceptance_and_excludes_coordination_actions() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (task, run) = fixture(&store)?;
    let open = || {
        Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            "research_lead",
            &mut json!({"version":1,"base":"same"}),
        )
    };
    let initial = report(draft());
    open()?.save_incomplete(&initial)?;
    let dispatch = report(vec![
        json!({"name":"delegate_task","args":{"task":"Assess costs"}}),
    ]);
    open()?.save_dispatch(&dispatch, &[document("Revised")])?;
    let staged = open()?.previous.unwrap();
    assert_eq!(
        staged["content"],
        content(&[document("Revised"), initial.actions[1].clone()])
    );
    Ok(())
}

fn fixture(store: &Store) -> Result<(Task, String)> {
    let spec = json!({"title":"test","objective":"test","constraints":"none","acceptance_criteria":"test"});
    store.write(|db| {
        let task = db.add_fixture(&spec, json!({}), crate::store::TaskMode::Brainstorming)?;
        let run = db.start(&task)?;
        Ok((task, run))
    })
}

#[test]
fn portable_inbound_for_single_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    std::fs::create_dir_all(root.join("portal"))?;
    std::fs::write(root.join("NOTES.md"), "# Setup\n# FAQ")?;
    std::fs::write(
        root.join("portal/home.md"),
        "[old](../NOTES.md#setup) [valid](../NOTES.md#faq) [preexisting](../NOTES.md#unused)",
    )?;
    let ws = workspace::Workspace::new(root, &json!({}));
    let docs = [json!({"path":"NOTES.md","text":"# Getting started\n# FAQ"})];
    let report = ws.inspect(&docs);
    assert_eq!(report["broken_inbound_count"], 1);
    let page = ws.inspect_links_page(&docs, "inbound", 0);
    assert_eq!(page["total_count"], 1);
    assert_eq!(page["links"], report["broken_inbound_links"]);
    assert_eq!(
        ws.inspect(&[json!({"path":"NOTES.md","text":"# Setup\n# FAQ"})])["broken_inbound_count"],
        0
    );
    Ok(())
}

#[test]
fn single_file_checks_external_anchors_without_measuring_unrelated_roots() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join("outside"))?;
    std::fs::write(dir.path().join("README.md"), "# Reference")?;
    std::fs::write(dir.path().join("outside/unavailable.md"), [0xff, 0xfe])?;
    let ws = workspace::Workspace::new(dir.path(), &json!({}));
    let docs =
        [json!({"path":"memo.md","text":"[old](README.md#previous) [new](README.md#reference)"})];
    let report = ws.inspect(&docs);
    assert_eq!(report["broken_link_count"], 1);
    assert!(report.get("baseline_incomplete").is_none());
    Ok(())
}

#[test]
fn r06_interrupted_draft_restores_bytes_without_an_approval() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (task, run) = fixture(&store)?;
    let open = || {
        Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            "author",
            &mut json!({"version":1,"base":"same"}),
        )
    };
    open()?.save_interrupted(
        "writer",
        "provider loop stop",
        &[document("unfinished bytes")],
    )?;
    let writer = open()?;
    let staged = writer.previous.as_ref().unwrap();
    assert_eq!(staged["checked"], false);
    assert!(staged["errors"].to_string().contains("provider loop stop"));
    assert_eq!(
        staged["content"]["documents"][0]["text"],
        "unfinished bytes"
    );
    writer.save_interrupted("next", "timeout", &[document("partial")])?;
    assert_eq!(open()?.head, 1);
    Ok(())
}

#[test]
fn failed_tool_needs_repair_and_a_stale_run_cannot_write() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (task, run) = fixture(&store)?;
    let context = json!({"version":1,"base":"same"});
    let open = || {
        Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            "author",
            &mut context.clone(),
        )
    };
    let mut failed = report(draft());
    failed.actions.remove(1);
    failed.failed_tools.insert("add_acceptance".into());
    open()?.save_incomplete(&failed)?;
    let writer = open()?;
    let previous = writer.previous.as_ref().unwrap();
    assert_eq!(previous["failed_operations"], json!(["add_acceptance"]));
    for actions in [
        vec![],
        vec![review()],
        vec![document("Ignore missing acceptance"), review()],
    ] {
        assert!(writer.settle(&mut report(actions), &context).is_err());
        assert_eq!(open()?.head, 1);
    }
    let mut retry = report(vec![draft()[1].clone(), review()]);
    store.write(|db| db.abandon(&run))?;
    let err = writer.settle(&mut retry, &context).unwrap_err();
    assert!(err.is::<StaleTask>());
    assert_eq!(open()?.head, 1);
    Ok(())
}

#[test]
fn reviewer_return_restores_only_the_exact_checked_submission() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (mut task, run) = fixture(&store)?;
    let mut context = json!({"version":1,"base":"snapshot"});
    let mut original = report(draft());
    Writer::open(
        Workspace::new(_dir.path(), &Value::Null),
        &store,
        &task,
        &run,
        "brainstorm_synthesize",
        "author",
        &mut context,
    )?
    .settle(&mut original, &context)?;
    freeze_result(&store, &mut task, &run, &original.result)?;
    task.data["brainstorm_review"] = json!({"status":"revise","summary":"Add recovery condition"});
    context["untrusted_review"] = task.data["brainstorm_review"].clone();
    context["untrusted_candidate_documents"] = original.result["documents"].clone();
    context["untrusted_candidate"] = json!({
        "candidate_id": task.data["brainstorm_candidate"]["candidate_id"]
    });
    let open = |who: &'static str, ctx: &mut Value| {
        Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            who,
            ctx,
        )
    };
    assert!(open("other", &mut context.clone())?.previous.is_none());
    let mut wrong = context.clone();
    wrong["untrusted_candidate_documents"][0]["text"] = json!("different");
    assert!(open("author", &mut wrong).is_err());
    let writer = open("author", &mut context)?;
    assert!(
        writer
            .settle(&mut report(vec![review()]), &context)
            .is_err()
    );
    let mut revised = report(vec![
        document("First paragraph\n\nRevised after review"),
        review(),
    ]);
    writer.settle(&mut revised, &context)?;
    assert_eq!(
        revised.result["documents"][0]["text"],
        "First paragraph\n\nRevised after review"
    );
    assert_eq!(revised.result["review_required"], true);
    let (_, staged) = store.read(|db| db.draft_history(writer.task, &writer.scope))?;
    assert_eq!(staged["restored_from"]["candidate_version"], 1);
    assert_eq!(
        staged["restored_from"]["scope_hash"],
        writer.previous.as_ref().unwrap()["scope_hash"]
    );
    assert_eq!(
        staged["changes"][0]["args"],
        json!({"path":revised.result["documents"][0]["path"]})
    );
    assert_eq!(staged["content"]["documents"], revised.result["documents"]);
    assert_eq!(
        staged["restored_from"]["candidate_id"],
        context["untrusted_candidate"]["candidate_id"]
    );
    Ok(())
}

fn freeze_result(store: &Store, task: &mut Task, run: &str, result: &Value) -> Result<()> {
    store.write(|db| {
        let submission = crate::orchestration::research::Contribution {
            role: "research_lead".into(),
            result: result.clone(),
            dialogue: Value::Null,
        };
        let mut data = task.data.clone();
        crate::brainstorming::candidate::freeze(
            db,
            task,
            run,
            "synthesize",
            &submission,
            &mut data,
        )?;
        task.data = data;
        Ok(())
    })
}

#[test]
fn five_returns_restore_each_exact_candidate_not_the_null_review_draft() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (mut task, run) = fixture(&store)?;
    for n in 1..=6 {
        let mut context = json!({"version":1,"base":"snapshot"});
        let mut actions = vec![document(&format!("draft-{n}-unique-body")), review()];
        if n > 1 {
            actions[1]["args"]["revision_notes"] = json!(format!("notes-for-{n}"));
            context = returned_context(&task);
        }
        let writer = Writer::open(
            Workspace::new(_dir.path(), &Value::Null),
            &store,
            &task,
            &run,
            "brainstorm_synthesize",
            "author",
            &mut context,
        )?;
        if n > 1 {
            let previous = writer.previous.as_ref().unwrap();
            assert_eq!(
                previous["content"]["documents"][0]["text"],
                format!("draft-{}-unique-body", n - 1)
            );
            assert_eq!(
                previous["candidate_id"],
                task.data["brainstorm_candidate"]["candidate_id"]
            );
        }
        let mut submission = report(actions);
        writer.settle(&mut submission, &context)?;
        freeze_result(&store, &mut task, &run, &submission.result)?;
        task.data["brainstorm_review"] = json!({"status":"revise","summary":format!("return-{n}")});
    }
    let history = store.read(|db| crate::brainstorming::candidate::revision_history(db, &task))?;
    assert_eq!(history.len(), 5, "{history:?}");
    for n in 2..=6 {
        assert_eq!(
            history[n - 2]["revision_notes"],
            json!(format!("notes-for-{n}"))
        );
    }
    let mut context = returned_context(&task);
    let writer = Writer::open(
        Workspace::new(_dir.path(), &Value::Null),
        &store,
        &task,
        &run,
        "brainstorm_synthesize",
        "author",
        &mut context,
    )?;
    assert_eq!(
        writer.previous.as_ref().unwrap()["content"]["documents"][0]["text"],
        "draft-6-unique-body"
    );
    let mut stale = context.clone();
    stale["untrusted_candidate_documents"][0]["text"] = json!("draft-1-unique-body");
    let err = match Writer::open(
        Workspace::new(_dir.path(), &Value::Null),
        &store,
        &task,
        &run,
        "brainstorm_synthesize",
        "author",
        &mut stale,
    ) {
        Ok(_) => panic!("stale documents were restored"),
        Err(err) => err,
    };
    assert!(
        err.to_string()
            .contains("does not match the returned documents"),
        "{err}"
    );
    task.data["brainstorm_candidate"] = Value::Null;
    task.data["work_state"]["candidate_id"] = Value::Null;
    let err = match Writer::open(
        Workspace::new(_dir.path(), &Value::Null),
        &store,
        &task,
        &run,
        "brainstorm_synthesize",
        "author",
        &mut json!({"version":1,"base":"snapshot","untrusted_review":task.data["brainstorm_review"]}),
    ) {
        Ok(_) => panic!("missing candidate_id restored a draft"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("no candidate_id"), "{err}");
    Ok(())
}

fn returned_context(task: &Task) -> Value {
    json!({
        "version": 1,
        "base": "snapshot",
        "untrusted_review": task.data["brainstorm_review"],
        "untrusted_candidate_documents": task.data["brainstorm_candidate"]["contribution"]["result"]["documents"],
        "untrusted_candidate": {"candidate_id": task.data["brainstorm_candidate"]["candidate_id"]}
    })
}

#[test]
fn legacy_shared_draft_is_preserved_without_granting_the_next_author_access() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (mut task, _) = fixture(&store)?;
    let hash = "a".repeat(64);
    // The legacy retirement receipt predates per-revision staging.
    let prior = json!({"revision":task.revision,"direct":{},"staged":{"proposal.md":hash}});
    store.write(|db| {
        db.event("brainstorm_revision_retired",prior.clone(),Some(&task),None)?;
        task.revision += 1;
        task.data["previous_candidate_lineage"] = prior;
        assert_eq!(managed_candidate_hashes(db,&task,CandidateUse::PreserveStaged)?["proposal.md"],hash);
        assert!(managed_candidate_hashes(db,&task,CandidateUse::AuthorStaged)?.is_empty());
        task.data = brainstorming::replacement_data(db, &task, &task.spec)?;
        task.revision += 1;
        assert_eq!(task.data["previous_candidate_lineage"]["preserved_staging"][".loopllm/candidate-staging/proposal.md"],hash);
        for usage in [CandidateUse::PreserveStaged,CandidateUse::AuthorStaged] {
            assert!(managed_candidate_hashes(db,&task,usage)?.is_empty());
        }
        Ok(())
    })
}

#[test]
fn tampered_record_or_staged_snapshot_is_not_restored() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let (mut task, run) = fixture(&store)?;
    let mut context = json!({"version":1,"base":"snapshot"});
    let mut original = report(vec![document("exact bytes"), review()]);
    Writer::open(
        Workspace::new(_dir.path(), &Value::Null),
        &store,
        &task,
        &run,
        "brainstorm_synthesize",
        "author",
        &mut context,
    )?
    .settle(&mut original, &context)?;
    freeze_result(&store, &mut task, &run, &original.result)?;
    task.data["brainstorm_review"] = json!({"status":"revise","summary":"again"});
    let saved: Value = store.read(|db| {
        Ok(db.scalar(
            "SELECT data FROM events WHERE task_id=?1 AND kind='brainstorm_candidate_staged' ORDER BY id DESC LIMIT 1",
            params![task.id],
        )?)
    })?;
    let event_id: i64 = store.read(|db| {
        Ok(db.scalar(
            "SELECT id FROM events WHERE task_id=?1 AND kind='brainstorm_candidate_staged' ORDER BY id DESC LIMIT 1",
            params![task.id],
        )?)
    })?;
    store.write(|db| {
        let mut annotated = saved.clone();
        annotated["hashes"]["decisions"] = json!("a".repeat(64));
        db.execute(
            "UPDATE events SET data=?1 WHERE id=?2",
            params![annotated.to_string(), event_id],
        )?;
        let managed = managed_candidate_hashes(db, &task, CandidateUse::AuthorStaged)?;
        assert_eq!(
            managed["proposal.md"],
            saved["hashes"]["files"][0]["sha256"]
        );
        annotated["hashes"]["files"][0]["sha256"] = json!("0".repeat(64));
        db.execute(
            "UPDATE events SET data=?1 WHERE id=?2",
            params![annotated.to_string(), event_id],
        )?;
        assert!(managed_candidate_hashes(db, &task, CandidateUse::AuthorStaged).is_err());
        db.execute(
            "UPDATE events SET data=json_remove(?1,'$.storage') WHERE id=?2",
            params![saved.to_string(), event_id],
        )?;
        for usage in [
            CandidateUse::Direct,
            CandidateUse::AuthorStaged,
            CandidateUse::PreserveStaged,
        ] {
            let err = managed_candidate_hashes(db, &task, usage).unwrap_err();
            assert!(err.to_string().contains("storage"));
        }
        let mut tampered = saved.clone();
        tampered["hashes"]["content"] = json!("f".repeat(64));
        db.execute(
            "UPDATE events SET data=?1 WHERE id=?2",
            params![tampered.to_string(), event_id],
        )?;
        Ok(())
    })?;
    let err = match Writer::open(
        Workspace::new(_dir.path(), &Value::Null),
        &store,
        &task,
        &run,
        "brainstorm_synthesize",
        "author",
        &mut returned_context(&task),
    ) {
        Ok(_) => panic!("tampered snapshot was restored"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("hash check"), "{err}");
    store.write(|db| {
        db.execute(
            "UPDATE events SET data=?1 WHERE id=?2",
            params![saved.to_string(), event_id],
        )?;
        let id = task.data["brainstorm_candidate"]["candidate_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let body: String = db.scalar(
            "SELECT body_json FROM work_records WHERE id=?1",
            params![id],
        )?;
        let mut body: Value = serde_json::from_str(&body)?;
        body["documents"][0]["text"] = json!("tampered bytes");
        db.execute(
            "UPDATE work_records SET body_json=?1 WHERE id=?2",
            params![body.to_string(), id],
        )?;
        Ok(())
    })?;
    let err = match Writer::open(
        Workspace::new(_dir.path(), &Value::Null),
        &store,
        &task,
        &run,
        "brainstorm_synthesize",
        "author",
        &mut returned_context(&task),
    ) {
        Ok(_) => panic!("tampered record was restored"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("integrity check"), "{err}");
    Ok(())
}

fn git(root: &std::path::Path, args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .status()?;
    ensure!(status.success(), "git {args:?} failed");
    Ok(())
}

#[test]
fn implicit_delivery_never_overwrites_a_tracked_proposal() -> Result<()> {
    let root = tempfile::tempdir()?;
    crate::test_support::init_repo(root.path())?;
    let original = root.path().join("proposal.md");
    std::fs::write(&original, "old\n")?;
    git(root.path(), &["add", "proposal.md"])?;
    git(root.path(), &["commit", "-qm", "original"])?;
    let checkout = checkout::Checkout::open(
        root.path(),
        None,
        true,
        &[],
        &json!({"workflow":"delivery"}),
    )?;
    std::fs::write(checkout.session_dir.join("proposal.md"), "Version 1\n")?;
    assert_eq!(std::fs::read_to_string(&original)?, "old\n");
    assert_eq!(
        checkout.collect_docs(None)?[0]["args"]["text"],
        "Version 1\n"
    );
    let direct = checkout::Checkout::open(
        root.path(),
        None,
        true,
        &[],
        &json!({"workflow":"delivery","deliverable_intent":{"kind":"direct_paths","paths":["proposal.md"]}}),
    )?;
    assert_eq!(direct.session_dir, root.path());
    Ok(())
}

#[test]
fn questions_do_not_resubmit_retained_candidate_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let candidate = vec![json!({"path":"proposal.md","text":"last reviewed draft"})];
    let checkout = checkout::Checkout::open(root.path(), None, true, &candidate, &json!({}))?;
    for name in ["request_decision", "follow_up"] {
        let mut actions = vec![json!({"name":name,"args":{}})];
        checkout.collect(&mut actions)?;
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["name"], name);
    }
    let mut review_ops = vec![review()];
    checkout.collect(&mut review_ops)?;
    assert_eq!(review_ops[0]["args"], candidate[0]);
    Ok(())
}

#[test]
fn checkout_preserves_stable_bytes_and_separates_staged_preview() -> Result<()> {
    let archive = tempfile::tempdir()?;
    let direct = json!({"direct_archive":archive.path().canonicalize()?,"deliverable_intent":{"kind":"direct_paths","paths":["a.md","alias/a.md","proposal.md","notes.md","docs/guide.md","docs/other.md"]}});
    let root = tempfile::tempdir()?;
    crate::test_support::init_repo(root.path())?;
    std::fs::create_dir(root.path().join("docs"))?;
    std::fs::write(root.path().join("docs/guide.md"), "baseline\n")?;
    std::fs::write(root.path().join("docs/other.md"), "other\n")?;
    git(root.path(), &["add", "docs"])?;
    git(root.path(), &["commit", "-m", "base"])?;
    let candidate = vec![json!({"path":"docs/guide.md","text":"candidate\n"})];
    checkout::Checkout::open(root.path(), None, true, &candidate, &direct)?;
    assert_eq!(
        std::fs::read_to_string(root.path().join("docs/guide.md"))?,
        "candidate\n"
    );
    checkout::Checkout::open(root.path(), None, true, &candidate, &direct)?;
    assert_eq!(
        std::fs::read_to_string(root.path().join("docs/guide.md"))?,
        "candidate\n"
    );
    std::fs::write(root.path().join("docs/guide.md"), "dirty edit\n")?;
    std::fs::write(root.path().join("docs/other.md"), "dirty other\n")?;
    let both = vec![
        json!({"path":"docs/guide.md","text":"candidate\n"}),
        json!({"path":"docs/other.md","text":"replacement\n"}),
    ];
    let err = match checkout::Checkout::open(root.path(), None, true, &both, &direct) {
        Ok(_) => panic!("dirty files were overwritten"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("left unchanged"), "{err}");
    assert_eq!(
        std::fs::read_to_string(root.path().join("docs/guide.md"))?,
        "dirty edit\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("docs/other.md"))?,
        "dirty other\n"
    );
    std::fs::remove_file(root.path().join("docs/guide.md"))?;
    checkout::Checkout::open(root.path(), None, false, &candidate, &direct)?;
    assert_eq!(
        std::fs::read_to_string(root.path().join("docs/guide.md"))?,
        "candidate\n"
    );
    std::fs::write(root.path().join("docs/guide.md"), "project bytes\n")?;
    let staged = checkout::Checkout::open(
        root.path(),
        None,
        true,
        &[json!({"path":"docs/guide.md","text":"preview\n"})],
        &json!({"delivery_intent":"staged"}),
    )?;
    assert_eq!(
        std::fs::read_to_string(root.path().join("docs/guide.md"))?,
        "project bytes\n"
    );
    let staged_path = root
        .path()
        .join(crate::brainstorming::STAGING_ROOT)
        .join("docs/guide.md");
    assert_eq!(std::fs::read_to_string(&staged_path)?, "preview\n");
    let collected = staged.collect_docs(None)?;
    assert_eq!(
        content(&collected)["documents"],
        json!([{"path":"docs/guide.md","text":"preview\n"}])
    );
    let frozen = tempfile::tempdir()?;
    let review = checkout::Checkout::open(
        frozen.path(),
        None,
        false,
        &[json!({"path":"proposal.md","text":"frozen"})],
        &direct,
    )?;
    review.verify_unmodified()?;
    std::fs::write(frozen.path().join("proposal.md"), "tampered")?;
    assert!(review.verify_unmodified().is_err());
    std::fs::write(frozen.path().join("proposal.md"), "user edit")?;
    let err = match checkout::Checkout::open(
        frozen.path(),
        None,
        false,
        &[json!({"path":"proposal.md","text":"frozen"})],
        &direct,
    ) {
        Ok(_) => panic!("frozen review accepted a dirty file"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("left unchanged"), "{err}");
    assert_eq!(
        std::fs::read_to_string(frozen.path().join("proposal.md"))?,
        "user edit"
    );
    Ok(())
}
