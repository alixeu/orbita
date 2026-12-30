use super::*;
use crate::test_support::init_repo;
use crate::workspace::git_text;

#[test]
fn only_a_verified_current_github_card_can_authorize_the_offered_actions() {
    let decision = json!({"kind":"final", "version":7, "digest":"a".repeat(64)});
    let receipt = json!({
        "version": FINAL_CARD_VERSION,
        "draft_version": 7,
        "digest": decision["digest"],
        "publication_digest": "pub-7",
        "review_url": "https://github.com/owner/repo/discussions/7",
    });
    assert!(current_final_card(&receipt, &decision));
    assert!(!current_final_card(
        &receipt,
        &patch(&decision, json!({"kind":"direction"}))
    ));
    for change in [
        json!({"version": 5}),
        json!({"version": 6, "development":true, "start":true}),
        json!({"draft_version": 6}),
        json!({"digest": "b".repeat(64)}),
        json!({"publication_digest": ""}),
        json!({"review_url": ""}),
    ] {
        assert!(!current_final_card(&patch(&receipt, change), &decision));
    }
}

#[test]
fn telegram_publishes_only_after_the_current_operator_replies_with_a_directory() -> Result<()> {
    let dir = tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        &format!("[project]\nbrainstorming_only=true\n[run]\nretries=1\n{GROUP}"),
    )?;
    init_repo(&rt.root)?;
    git_text(&rt.root, &["commit", "--allow-empty", "-qm", "Baseline"])?;
    let base = git_text(&rt.root, &["rev-parse", "HEAD"])?;
    let remote = tempdir()?;
    let origin = remote.path().canonicalize()?;
    git_text(
        &origin,
        &["init", "--bare", "--initial-branch=main", "--template="],
    )?;
    git_text(
        &rt.root,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    )?;
    git_text(&rt.root, &["push", "origin", "main"])?;

    let task = rt.store.write(|db| {
        let spec = crate::brainstorming::spec_from_text("Publish the reviewed guide")?;
        let task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
        let mut task = db.patch_task(
            &task, &task.phase, "research_started", json!({"research_base":base}), json!({}),
        )?;
        let manifest = json!({"format":1,"artifact":"topic","base":base,"summary":"A guide and its assessment",
            "paths":["guide.md","assessment/results.csv"],"citations":[]});
        let documents = json!({"guide.md":"# Frozen guide\r\n", "assessment/results.csv":"id,result\n1,pass\n",
            "loop-manifest.json":serde_json::to_string(&manifest)?});
        task.data["brainstorm_documents"] = documents.clone();
        let draft = crate::brainstorming::draft(&task)?;
        let digest = draft.split('`').nth(1).context("Missing draft digest.")?;
        let prompt = json!({"id":"abcdef123456","kind":"final","version":1,
            "question":"Approve?","digest":digest,"documents":documents,"optional":true});
        crate::brainstorming::test_delivery(db, &task, &prompt)
    })?;
    seed_verified_publication(&rt, &task)?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    let card = fake.last_message();
    let buttons = &card["reply_markup"]["inline_keyboard"][0];
    assert_eq!(buttons[0]["text"], "批准定稿");
    assert_eq!(buttons[1]["text"], "定稿并推送");
    assert!(string(&buttons[1], "callback_data")?.len() <= 64);
    let click_publish = |card: &Value, user| {
        let query_id = fake.updates.borrow().len() + 1;
        fake.push(
            json!({"callback_query":{"id":query_id.to_string(),"from":{"id":user},"message":card,
            "data":card["reply_markup"]["inline_keyboard"][0][1]["callback_data"]}}),
        );
    };
    let pending = || -> Result<bool> {
        Ok(rt
            .store
            .get(&task.id)?
            .pending_brainstorm_prompt()
            .is_some())
    };
    let keyboard_edits = |card: &Value| {
        fake.calls
            .borrow()
            .iter()
            .filter(|(method, fields)| {
                method == "editMessageReplyMarkup"
                    && fields["message_id"] == card["message_id"]
                    && fields["reply_markup"]["inline_keyboard"] == json!([])
            })
            .count()
    };
    click_publish(&card, 99);
    fake.sync(&rt)?;
    assert_eq!(keyboard_edits(&card), 0);
    assert_eq!(fake.messages.borrow().len(), 1);
    click_publish(&card, 84);
    fake.sync(&rt)?;
    assert_eq!(keyboard_edits(&card), 1);
    let old_input = fake.last_message();
    assert_eq!(old_input["reply_markup"]["force_reply"], true);
    assert!(string(&old_input, "text")?.contains("选择了「定稿并推送」，等待确认目录"));
    assert_eq!(
        old_input["reply_parameters"]["message_id"],
        card["message_id"]
    );
    assert!(pending()?);
    fake.message(-123, 85, "推送 docs/wrong-operator", Some(&old_input));
    fake.sync(&rt)?;
    assert!(pending()?);

    fake.message(-123, 84, "/pending", None);
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    let refreshed = fake.last_message();
    fake.message(-123, 84, "推送 docs/old-prompt", Some(&old_input));
    fake.sync(&rt)?;
    assert!(pending()?);
    click_publish(&refreshed, 84);
    fake.sync(&rt)?;
    assert_eq!(keyboard_edits(&refreshed), 1);
    let input = fake.last_message();
    assert_eq!(input["reply_markup"]["force_reply"], true);
    for reply in ["好", "👍", "docs/tech", "推送 ../outside"] {
        fake.message(-123, 84, reply, Some(&input));
        fake.sync(&rt)?;
        assert!(pending()?, "{reply}");
        assert!(string(&fake.last_message(), "text")?.contains("定稿尚未记录"));
    }

    fake.message(-123, 84, "推送 docs/tech", Some(&input));
    assert!(fake.throttle(&rt, "sendMessage", 2, None).is_err());
    let approved = rt.store.get(&task.id)?;
    assert_eq!(approved.phase, "brainstorm_export");
    let decision = &approved.data["brainstorm_decision"];
    assert_eq!(decision["actor"]["channel"], "telegram");
    assert_eq!(decision["actor"]["user_id"], 84);
    assert_eq!(decision["digest"], task.data["brainstorm_digest"]);
    assert_eq!(
        approved.data["brainstorm_publication"]["directory"],
        "docs/tech"
    );
    let branch = string(&approved.data["brainstorm_publication"], "branch")?;
    let reference = format!("refs/heads/{branch}");
    fake.sync(&rt)?;
    assert_eq!(keyboard_edits(&refreshed), 1);
    assert!(string(&fake.last_message(), "text")?.contains(branch));
    fake.message(-123, 84, "推送 docs/replayed-reply", Some(&input));
    fake.sync(&rt)?;
    assert_eq!(
        rt.store.task_events(&task, "brainstorm_decided", 10)?.len(),
        1
    );
    assert_eq!(
        rt.store.read(|db| db.task_ids(TaskList::All))?,
        std::slice::from_ref(&task.id)
    );

    assert!(rt.tick()?);
    assert_eq!(rt.store.get(&task.id)?.phase, "brainstorm_publish");
    assert_eq!(fake.sync(&rt)?["document_notices_sent"], 0);
    git_text(&origin, &["update-ref", &reference, &base])?;
    assert!(rt.tick_with_publication(true)?);
    rt.store.write(|db| {
        db.execute("UPDATE tasks SET ready_at=0 WHERE id=?", [&task.id])?;
        Ok(())
    })?;
    assert!(rt.tick_with_publication(true)?);
    assert_eq!(rt.store.get(&task.id)?.phase, "blocked");
    assert_eq!(fake.sync(&rt)?["document_notices_sent"], 1);
    let notice = fake.last_message();
    assert!(string(&notice, "text")?.contains("文档发布受阻"));
    assert_eq!(
        notice["reply_parameters"]["message_id"],
        decision["actor"]["message_id"]
    );
    assert_eq!(fake.sync(&rt)?["document_notices_sent"], 0);

    git_text(&origin, &["update-ref", "-d", &reference, &base])?;
    rt.store
        .update(&task.id, |db| db.retry(&db.get(&task.id)?))?;
    assert!(rt.tick_with_publication(true)?);
    let published = rt.store.get(&task.id)?;
    assert_eq!(
        published.phase, "done",
        "{}",
        published.data["action_error"]
    );
    let head = string(&published.data["brainstorm_publication"], "commit")?;
    assert_eq!(git_text(&origin, &["rev-parse", &reference])?, head);
    assert_eq!(
        git_text(
            &origin,
            &["show", &format!("{head}:docs/tech/assessment/results.csv")]
        )?,
        "id,result\n1,pass"
    );
    assert_eq!(fake.sync(&rt)?["document_notices_sent"], 0);
    Ok(())
}
