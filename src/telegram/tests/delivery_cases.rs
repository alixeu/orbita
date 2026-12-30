use super::*;
use crate::{brainstorming, test_support::init_repo, workspace::git_text};
use std::fs;

#[test]
fn telegram_rejection_requires_the_same_operator_and_generation() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let task = rt.store.write(|db| db.add_description("Do the work"))?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    let command = format!("/reject_root {} End this delivery", task.id);
    fake.message(-123, 84, &command, None);
    fake.sync(&rt)?;
    let card = fake.last_message();
    assert_eq!(
        card["reply_markup"]["inline_keyboard"][0][0]["text"],
        "确认拒绝根任务"
    );
    fake.click(&card, 85, 0);
    fake.sync(&rt)?;
    assert_eq!(rt.store.get(&task.id)?, task);
    let changed = rt
        .store
        .write(|db| db.patch_task(&task, &task.phase, "edited", json!({}), json!({})))?;
    fake.click(&card, 84, 0);
    fake.sync(&rt)?;
    assert_eq!(rt.store.get(&task.id)?, changed);
    fake.message(-123, 84, &command, None);
    fake.sync(&rt)?;
    let card = fake.last_message();
    fake.click(&card, 84, 0);
    fake.sync(&rt)?;
    let rejected = rt.store.get(&task.id)?;
    assert!(crate::workspace::current_root_rejection(&rejected));
    assert_eq!(rejected.data["root_rejection"]["actor"]["user_id"], 84);
    assert!(rt.store.write(|db| db.start(&rejected)).is_err());
    Ok(())
}

#[test]
fn unmet_compound_goal_retains_suffix_and_utf8_span_across_operator_views() -> Result<()> {
    let (dir, rt) = fixture()?;
    let source = "保留原文，核对📄附件，说明结论";
    let excerpt = "核对📄附件";
    let start = source.find(excerpt).unwrap();
    let end = start + excerpt.len();
    let task = rt.store.write(|db| {
        let spec = brainstorming::spec_from_text(source)?;
        let mut data = json!({});
        brainstorming::coverage::ensure_goals(&mut data, source);
        data["brainstorm_goals"][0]["assessed"] = json!("met");
        data["brainstorm_goals"][0]["evidence"] = json!("Original retained.");
        data["brainstorm_goals"][2]["assessed"] = json!("met");
        data["brainstorm_goals"][2]["evidence"] = json!("Conclusion recorded.");
        brainstorming::coverage::refresh_goal_status(&mut data, true);
        let task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
        db.patch_task(&task, &task.phase, "goals_recorded", data, json!({}))
    })?;
    let facts = rt.store.read(|db| brainstorming::observe(db, &task))?;
    assert_eq!(facts["goals"].as_array().unwrap().len(), 3);
    assert_eq!(facts["goals"][0]["status"], "met");
    assert_eq!(facts["goals"][2]["status"], "met");
    let goal = &facts["goals"][1];
    assert_eq!(goal["status"], "unmet");
    assert_eq!(goal["source_line"], source);
    assert_eq!(goal["source_group"], "g1");
    assert_eq!(goal["id"], "g1.2");
    assert_eq!(goal["source_start"], start);
    assert_eq!(goal["source_end"], end);
    assert_eq!(source.get(start..end), goal["text"].as_str());
    let path = dir.path().join("report.md");
    crate::export::task_markdown(&rt.store, &task.id, &path)?;
    for text in [brainstorming::facts_text(&facts), fs::read_to_string(path)?] {
        assert!(
            text.contains("g1.2") && text.contains(excerpt) && text.contains("1 未满足"),
            "{text}"
        );
        assert!(!text.contains("目标记录均已闭合"));
    }
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, "/list", None);
    fake.sync(&rt)?;
    assert!(string(&fake.last_message(), "text")?.contains("g1.2 unmet"));
    fake.message(-123, 84, &format!("/preview_apply {}", task.id), None);
    fake.sync(&rt)?;
    let card = fake.last_message();
    let text = string(&card, "text")?;
    assert!(text.contains("g1.2") && text.contains(excerpt), "{text}");
    Ok(())
}

#[test]
fn staged_telegram_delivery_binds_the_shown_diff_and_writes_only_in_the_task_tree() -> Result<()> {
    let (_dir, rt) = intake_cases::bound_fixture(TaskMode::Brainstorming)?;
    init_repo(&rt.root)?;
    fs::write(rt.root.join("guide.md"), "Old guide\n")?;
    git_text(&rt.root, &["add", "guide.md"])?;
    git_text(&rt.root, &["commit", "-qm", "initial"])?;
    let base = git_text(&rt.root, &["rev-parse", "HEAD"])?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123,84,"/brainstorm --deliverable {\"kind\":\"staged_apply\",\"paths\":[\"guide.md\"]}\nUpdate the guide after confirmation.",None);
    fake.sync(&rt)?;
    fake.click(&fake.last_message(), 84, 0);
    fake.sync(&rt)?;
    let task = rt
        .store
        .read(|db| db.all(false))?
        .pop()
        .context("Telegram task was not created")?;
    assert_eq!(task.data["deliverable_intent"]["kind"], "staged_apply");
    assert_eq!(task.data["deliverable_actor"]["user_id"], 84);
    let task = rt.store.write(|db| {
        db.patch_task(
            &task,
            &task.phase,
            "base",
            json!({"research_base":base}),
            json!({}),
        )
    })?;
    let path = rt.task_worktree(&task, &base)?.as_ref().to_path_buf();
    let task = rt.store.get(&task.id)?;
    let staging = path.join(".loopllm/candidate-staging");
    fs::create_dir_all(&staging)?;
    let body = "# Guide\n\nNew guide.\n";
    fs::write(staging.join("guide.md"), body)?;
    let docs = json!({"guide.md":body,"loop-manifest.json":json!({"format":1,"base":base,"summary":"Guide","paths":["guide.md"],"citations":[]}).to_string()});
    let prompt = json!({"id":"abcdef123456","kind":"final","question":"Approve?","version":1,"digest":brainstorming::document_digest(&docs)?,"documents":docs});
    let task = rt
        .store
        .write(|db| brainstorming::test_delivery(db, &task, &prompt))?;
    let preview = &task.data["apply_preview"];
    assert_eq!(preview["ready"], true, "{preview}");
    let show = format!("/preview_apply {}", task.id);
    fake.message(-123, 84, &show, None);
    fake.sync(&rt)?;
    let mut card = fake.last_message();
    let mut text = String::new();
    let mut button = None;
    for _ in 0..10 {
        text.push_str(string(&card, "text")?);
        let buttons = card["reply_markup"]["inline_keyboard"]
            .as_array()
            .context("No preview buttons")?;
        if let Some(next) = buttons.iter().position(|row| row[0]["text"] == "下一页") {
            fake.click(&card, 84, next);
            fake.sync(&rt)?;
            card = fake.last_message();
        } else {
            button = buttons
                .iter()
                .position(|row| row[0]["text"] == "确认并按预览写入任务工作树");
            break;
        }
    }
    assert!(
        text.contains("-Old guide") && text.contains("+New guide."),
        "{text}"
    );
    let button = button.with_context(|| format!("Missing staged confirmation button. {text}"))?;
    fake.click(&card, 85, button);
    fake.sync(&rt)?;
    assert!(rt.store.get(&task.id)?.data["apply_authorization"].is_null());
    assert_eq!(fs::read_to_string(path.join("guide.md"))?, "Old guide\n");
    fake.click(&card, 84, button);
    fake.sync(&rt)?;
    let queued = rt.store.get(&task.id)?;
    assert_eq!(queued.phase, "brainstorm_export");
    assert_eq!(
        queued.data["apply_authorization"]["digest"],
        preview["digest"]
    );
    assert!(queued.data["brainstorm_decision"].is_null());
    let run = rt.store.write(|db| db.start(&queued))?;
    let done = brainstorming::run(&rt, &queued, &run)?;
    assert_eq!(fs::read_to_string(path.join("guide.md"))?, body);
    assert_eq!(fs::read_to_string(rt.root.join("guide.md"))?, "Old guide\n");
    let facts = rt.store.read(|db| brainstorming::observe(db, &done))?;
    assert_eq!(facts["states"]["files_applied"], true, "{facts}");
    assert_eq!(facts["states"]["merged"], false);
    assert_eq!(facts["states"]["pushed"], false);
    Ok(())
}
