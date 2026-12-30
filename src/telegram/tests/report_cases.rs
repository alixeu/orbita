use super::*;
use crate::brainstorming;
use crate::store::NewPublication;

#[test]
fn private_and_group_chats_receive_only_the_pending_decisions() -> Result<()> {
    for config in [GROUP, "[telegram]\nchat_id=84"] {
        let dir = tempdir()?;
        let rt = runtime(dir.path(), config)?;
        let task = rt.store.write(|db| {
            let spec = brainstorming::spec_from_text("Choose a recovery strategy")?;
            let task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
            db.patch_task(&task, "brainstorm_plan", "fixture", json!({
                "brainstorm_kickoff":{"registrations":[],"request":[{"source":"objective","text":"PRIVATE NOTES"}]}
            }), json!({}))
        })?;
        let fake = Fake::default();
        fake.sync(&rt)?;
        assert!(fake.messages.borrow().is_empty());

        rt.store.write(|db| {
            db.patch_task(
                &task,
                "brainstorm_wait",
                "work_step",
                json!({
                    "brainstorm_prompt":{"id":"abcdef123456","kind":"direction","version":1,
                        "question":"How should recovery work?",
                        "options":{"A":{"title":"Resume","detail":"Keep completed rows."}}}
                }),
                json!({}),
            )
        })?;
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        let card = fake.last_message();
        let text = string(&card, "text")?;
        assert!(text.contains("How should recovery work?") && !text.contains("PRIVATE NOTES"));
        assert!(card["reply_markup"]["inline_keyboard"].is_array());

        let final_task = draft(&rt, "Resume from the checkpoint.")?;
        fake.sync(&rt)?;
        assert_eq!(fake.messages.borrow().len(), 1);
        seed_verified_publication(&rt, &final_task)?;
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        assert!(
            fake.last_message()["reply_markup"]
                .to_string()
                .contains("approve")
        );
        fake.sync(&rt)?;
        assert_eq!(fake.messages.borrow().len(), 2);
    }
    Ok(())
}

fn draft(rt: &Runtime, text: &str) -> Result<Task> {
    rt.store.write(|db| {
        let spec = brainstorming::spec_from_text("批次恢复")?;
        let mut task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
        let manifest = json!({"format":1,"artifact":"topic","base":"a".repeat(40),
            "summary":"先确认写入结果。", "paths":["说明.md","data.csv"],"citations":[],
            "implementation_acceptance":["重试后检查写入次数。"]});
        let documents = json!({"说明.md":text, "data.csv":"# 原始数据\n1,2\n",
            "loop-manifest.json":serde_json::to_string(&manifest)?});
        task.data["brainstorm_kickoff"] = json!({"registrations":[]});
        task.data["brainstorm_documents"] = documents.clone();
        let rendered = brainstorming::draft(&task)?;
        let hash = rendered.split('`').nth(1).context("Missing digest")?;
        let prompt = json!({"id":"abcdef123456","kind":"final","version":1,
            "question":"确认本版？","digest":hash,"documents":documents,"optional":true});
        crate::brainstorming::test_delivery(db, &task, &prompt)
    })
}

fn publish_verified(rt: &Runtime, task: &Task, url: &str) -> Result<crate::store::Publication> {
    rt.store.write(|db| {
        db.upsert_publication(&NewPublication {
            task_id: task.id.clone(),
            repository: "owner/project".into(),
            target_type: "discussion".into(),
            remote_id: Some("D_1".into()),
            remote_number: Some(7),
            remote_url: url.into(),
            source_version: 1,
            source_digest: crate::github_editor::context::source(db, task)?.digest,
            publication_digest: "pub-digest-v1".into(),
            title: "批次恢复方案".into(),
            telegram_summary: "先确认写入结果，再对失败行进行幂等重试。".into(),
            review_verdict: Some("verified".into()),
            assets_json: r#"[{"id":"flow","url":"https://github.com/owner/project/releases/download/pi-loop-visuals/flow.png"}]"#.into(),
            verified_at: Some(now()),
        })
    })
}

#[test]
fn final_draft_waits_for_verified_github_publication_then_sends_single_card_with_all_actions()
-> Result<()> {
    let dir = tempdir()?;
    let rt = runtime(
        dir.path(),
        &format!(
            "{GROUP}[github_editor]\nenabled=true\nrepository='owner/project'\nideas_category_id='DIC_ideas'\n"
        ),
    )?;
    // Even a huge draft (> 8,000 chars) gets full approval buttons once GitHub publishes it.
    let task = draft(&rt, &"长文".repeat(12_000))?;
    let fake = Fake::default();

    // No verified publication yet -> NO Telegram approval message is sent at all.
    assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
    assert!(fake.messages.borrow().is_empty());

    // The current source still requires a verified publication.
    rt.store.write(|db| {
        db.upsert_publication(&NewPublication {
            task_id: task.id.clone(),
            repository: "owner/project".into(),
            target_type: "discussion".into(),
            remote_id: Some("D_1".into()),
            remote_number: Some(7),
            remote_url: "https://github.com/owner/project/discussions/7".into(),
            source_version: 1,
            source_digest: crate::github_editor::context::source(db, &task)?.digest,
            publication_digest: "unverified".into(),
            title: "批次恢复方案".into(),
            telegram_summary: "未校验摘要".into(),
            review_verdict: Some("verified".into()),
            assets_json: "[]".into(),
            verified_at: None,
        })
    })?;
    assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
    assert!(fake.messages.borrow().is_empty());

    // Verified publication for exact (version, source_digest) -> send single concise card!
    let url = "https://github.com/owner/project/discussions/7";
    publish_verified(&rt, &task, url)?;
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    assert_eq!(fake.messages.borrow().len(), 1);
    let card = fake.last_message();
    let text = string(&card, "text")?;
    assert!(text.contains(url));
    assert!(text.contains("先确认写入结果"));
    assert!(text.contains("独立评审已通过"));
    assert!(!text.contains("orbita "));
    assert!(!text.contains("长文"));
    let callbacks = card["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row.as_array().unwrap())
        .map(|button| {
            let data = button["callback_data"].as_str().unwrap();
            assert!(data.len() <= 64 && CALLBACK.is_match(data));
            data.rsplit(':').next().unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        callbacks,
        ["approve", APPROVE_PUSH, "revise", "defer", "reject"]
    );

    // Re-syncing does not duplicate the approval message.
    assert_eq!(fake.sync(&rt)?["questions_sent"], 0);

    // Clicking approve succeeds and binds to the original frozen digest.
    fake.click(&card, 84, 0);
    fake.sync(&rt)?;
    assert_eq!(
        rt.store.get(&task.id)?.data["brainstorm_decision"]["digest"],
        task.data["brainstorm_digest"]
    );
    Ok(())
}

#[test]
fn task_status_only_suggests_handoff_after_the_runtime_confirms_it() -> Result<()> {
    let dir = tempdir()?;
    // Use a registered checkout with a separate state directory so the real
    // archive export is outside Git metadata.
    let home = dir.path().canonicalize()?.join("loop-home");
    let rt = intake_cases::registered(
        &home,
        "recovery",
        &format!("[project]\nbrainstorming_only=true\n{GROUP}"),
        None,
    )?;
    let task = draft(&rt, "Review the recovery plan.")?;
    select_project(&rt, None)?;
    let fake = Fake::default();
    let status = || -> Result<Value> {
        fake.message(-123, 84, &format!("/btw {}", task.id), None);
        fake.sync(&rt)?;
        Ok(fake.last_message())
    };
    let hint = "可在本机选择目标工作流";
    assert!(rt.recover_workflow_endings()?);
    // A checked offer alone does not replace the operator's approval.
    assert!(
        rt.store
            .read(|db| crate::workflow::lifecycle::handoff_offered(db, &task))?
    );
    assert!(!string(&status()?, "text")?.contains(hint));
    seed_verified_publication(&rt, &task)?;
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    fake.click(&fake.last_message(), 84, 0);
    fake.sync(&rt)?;
    assert_eq!(rt.store.get(&task.id)?.phase, "brainstorm_export");
    assert!(!string(&status()?, "text")?.contains(hint));
    assert!(rt.tick()?);
    let archived = rt.store.get(&task.id)?;
    assert_eq!(archived.phase, "done", "{}", archived.data["action_error"]);
    assert!(archived.data["brainstorm_export"].is_string());
    let reply = status()?;
    assert!(string(&reply, "text")?.contains(hint), "{reply}");
    assert!(reply["reply_markup"].is_null());
    assert_eq!(rt.store.get(&task.id)?, archived);
    assert_eq!(rt.store.read(|db| db.all(false))?.len(), 1);
    Ok(())
}

#[test]
fn obsolete_final_cards_and_forged_shortcuts_cannot_approve_or_create_work() -> Result<()> {
    let (_dir, rt) = fixture()?;
    // This draft includes explicit implementation acceptance criteria.
    let task = draft(&rt, "Review the recovery plan.")?;
    seed_verified_publication(&rt, &task)?;
    let fake = Fake::default();
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    let old = fake.last_message();
    let decision = task.pending_brainstorm_prompt().unwrap();
    let prompt = string(decision, "id")?;
    let key = format!("telegram:prompt:30:-123:{}:{prompt}", task.id);
    let receipt = rt.store.meta(&key)?;
    assert!(current_final_card(&receipt, decision));
    assert!(receipt.get("development").is_none() && receipt.get("start").is_none());
    rt.store.set_meta(
        &key,
        &patch(
            &receipt,
            json!({
                "version":6, "development":true, "start":true,
                "inputs":{"84":{"message_id":777,"selection":APPROVE_PUSH}}
            }),
        ),
    )?;

    let shortcut = |card: &Value, id: &str| {
        fake.push(
            json!({"callback_query":{"id":id, "from":{"id":84}, "message":card,
            "data":format!("d:{}:{prompt}:approve_start", task.id)}}),
        );
    };
    // The gateway processes updates before it can replace an obsolete card.
    shortcut(&old, "legacy");
    fake.click(&old, 84, 0);
    fake.click(&old, 84, 1);
    let input = json!({"chat":{"id":-123}, "from":{"id":30}, "message_id":777});
    fake.message(-123, 84, "推送 docs/archive", Some(&input));
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    assert!(
        fake.messages
            .borrow()
            .iter()
            .any(|message| message["text"] == STALE)
    );
    let refreshed = fake.last_message();
    assert_ne!(refreshed["message_id"], old["message_id"]);
    assert!(fake.calls.borrow().iter().any(|(method, fields)| {
        method == "editMessageReplyMarkup"
            && fields["message_id"] == old["message_id"]
            && fields["reply_markup"]["inline_keyboard"] == json!([])
    }));
    fake.click(&old, 84, 0);
    shortcut(&refreshed, "forged");
    fake.sync(&rt)?;
    let stale = fake
        .calls
        .borrow()
        .iter()
        .filter(|(method, fields)| method == "answerCallbackQuery" && fields["text"] == STALE)
        .count();
    assert_eq!(stale, 5);
    assert_eq!(rt.store.get(&task.id)?, task);
    assert_eq!(rt.store.read(|db| db.all(false))?.len(), 1);

    fake.click(&refreshed, 84, 0);
    fake.sync(&rt)?;
    let approved = rt.store.get(&task.id)?;
    assert_eq!(approved.phase, "brainstorm_export");
    let decision = &approved.data["brainstorm_decision"];
    assert_eq!(decision["actor"]["selection"], "approve");
    assert_eq!(decision["actor"]["user_id"], 84);
    assert_eq!(decision["digest"], receipt["digest"]);
    assert_eq!(rt.store.read(|db| db.all(false))?.len(), 1);
    Ok(())
}

#[test]
fn changed_or_unverified_publication_rejects_approval_callback() -> Result<()> {
    let dir = tempdir()?;
    let rt = runtime(
        dir.path(),
        &format!(
            "{GROUP}[github_editor]\nenabled=true\nrepository='owner/project'\nideas_category_id='DIC_ideas'\n"
        ),
    )?;
    let task = draft(&rt, &"🦀".repeat(5_000))?;
    let url = "https://github.com/owner/project/discussions/9";
    publish_verified(&rt, &task, url)?;
    let fake = Fake::default();
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    let linked = fake.last_message();
    assert!(linked["reply_markup"].to_string().contains("approve"));

    // Mutate the publication digest and clear verification so the card is now stale.
    rt.store.write(|db| {
        db.upsert_publication(&NewPublication {
            task_id: task.id.clone(),
            repository: "owner/project".into(),
            target_type: "discussion".into(),
            remote_id: Some("D_1".into()),
            remote_number: Some(9),
            remote_url: url.into(),
            source_version: 1,
            source_digest: crate::github_editor::context::source(db, &task)?.digest,
            publication_digest: "pub-digest-v1-changed".into(),
            title: "批次恢复方案".into(),
            telegram_summary: "已修改".into(),
            review_verdict: Some("verified".into()),
            assets_json: "[]".into(),
            verified_at: None,
        })
    })?;
    fake.click(&linked, 84, 0);
    fake.sync(&rt)?;
    assert!(
        rt.store
            .get(&task.id)?
            .pending_brainstorm_prompt()
            .is_some()
    );
    Ok(())
}
