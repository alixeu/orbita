use super::*;
use crate::workspace::git_text;
use std::fs;

pub(super) fn with_pi(dir: &Path) -> Result<Runtime> {
    let bin = dir.join("fixture-pi");
    crate::test_support::write_script(
        &bin,
        include_str!("../../../tests/fixtures/pi.sh").replace(
            "/*BRAINSTORM_FIXTURE*/",
            include_str!("../../../tests/fixtures/brainstorm.cjs"),
        ),
        0o755,
    )?;
    let rt = runtime(dir, &format!("{GROUP}\n[pi]\nbinary={}\n", json!(bin)))?;
    crate::test_support::init_repo(&rt.root)?;
    fs::create_dir(rt.root.join("src"))?;
    fs::write(rt.root.join("src/answer.txt"), "initial\n")?;
    git_text(&rt.root, &["add", "--", "src"])?;
    git_text(&rt.root, &["commit", "-qm", "baseline"])?;
    Ok(rt)
}

fn enqueue_brainstorm(rt: &Runtime, objective: &str) -> Result<Task> {
    rt.store.write(|db| db.add_topic(objective))
}

#[test]
fn telegram_ask_deduplicates_and_replans_the_addressed_child_from_its_checkpoint() -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let parent = rt.store.write(|db| db.add_description("改进答案工作流"))?;
    for _ in 0..3 {
        assert!(
            rt.tick()?,
            "{}",
            rt.store.get(&parent.id)?.data["action_error"]
        );
    }
    let parent = rt.store.get(&parent.id)?;
    let child = rt.store.get(string(&parent.data, "active_child")?)?;
    assert_eq!(child.phase, "check");
    let command = format!("/follow@fixture_bot {}@1 补一下旧接口兼容的验收", child.id);
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-124, 84, &command, None);
    fake.message(-123, 86, &command, None);
    fake.message(-123, 84, &command, None);
    let duplicate = fake.updates.borrow().last().unwrap().clone();
    let error = fake.throttle(&rt, "sendMessage", 3, None).unwrap_err();
    assert_eq!(retry_after(&error), Some(3));
    assert_eq!(rt.store.get(&child.id)?, child);
    assert!(!rt.tick()?);
    assert_eq!(
        rt.store
            .read(|db| Ok(db.scalar::<i64>("SELECT count(*) FROM telegram_work", [])?))?,
        1
    );
    let config = fs::read_to_string(rt.root.join(".loop.toml"))?;
    let resumed = crate::test_support::local_runtime(&rt.root, &config)?;
    assert_eq!(resumed.store.path, rt.store.path);
    fake.push(duplicate);
    fake.sync(&resumed)?;
    assert!(
        fake.last_message()["text"]
            .as_str()
            .unwrap()
            .contains("已接收")
    );
    assert!(resumed.tick_guidance()?);
    let replanning = resumed.store.get(&child.id)?;
    assert_eq!(replanning.phase, "plan");
    assert_eq!(replanning.revision, child.revision);
    assert_eq!(
        replanning.data["previous_checkpoint"],
        child.data["checkpoint"]
    );
    assert_eq!(
        replanning.data["operator_guidance"][0]["text"],
        "补一下旧接口兼容的验收"
    );
    assert_eq!(resumed.store.get(&parent.id)?, parent);
    assert_eq!(fake.sync(&resumed)?["work_receipts_sent"], 1);
    assert!(string(&fake.last_message(), "text")?.contains("已登记"));
    assert!(resumed.tick()?);
    assert_eq!(fake.sync(&resumed)?["work_receipts_sent"], 0);
    let planned = resumed.store.get(&child.id)?;
    assert_eq!(planned.data["plan"], "已纳入旧接口兼容验收。");
    assert_eq!(
        resumed
            .store
            .task_events(&child, "guidance_used", 10)?
            .len(),
        1
    );
    let saved = git_text(
        &resumed.root,
        &[
            "show",
            &format!("{}:src/answer.txt", string(&planned.data, "checkpoint")?),
        ],
    )?;
    assert_eq!(saved, "42");
    assert_eq!(
        resumed
            .store
            .task_events(&child, "guidance_received", 10)?
            .len(),
        1
    );
    let sessions = resumed.store.pi_sessions(&child.id)?;
    assert!(sessions.iter().any(|event| event["data"]["phase"] == "plan"
        && event["data"]["guidance"][0] == replanning.data["operator_guidance"][0]["id"]));
    Ok(())
}

#[test]
fn telegram_ask_via_selector_routes_cross_task_work_to_task_planner() -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let parent = rt.store.write(|db| db.add_description("改进答案工作流"))?;
    assert!(rt.tick()?);
    let first = rt.store.read(|db| {
        let root = db.get(&parent.id)?;
        Ok(string(&root.data, "active_child")?.to_owned())
    })?;
    let fake = Fake::default();
    select_project(&rt, Some(23))?;
    fake.push(
        json!({"message":{"chat":{"id":-123},"from":{"id":84},"text":"/follow 跨任务验收",
        "message_id":1000,"message_thread_id":23}}),
    );
    fake.sync(&rt)?;
    let card = fake.last_message();
    assert_eq!(card["message_thread_id"], 23);
    let buttons = card["reply_markup"]["inline_keyboard"].as_array().unwrap();
    let button = buttons
        .iter()
        .position(|row| row[0]["text"].as_str().unwrap().starts_with(&first[..8]))
        .unwrap();
    fake.click(&card, 85, button);
    let mut wrong_thread = card.clone();
    wrong_thread["message_thread_id"] = 55.into();
    fake.click(&wrong_thread, 84, button);
    fake.sync(&rt)?;
    assert!(!rt.tick_guidance()?);
    fake.click(&card, 84, button);
    fake.sync(&rt)?;
    assert!(rt.tick_guidance()?);
    let child = rt.store.get(&first)?;
    assert!(child.data["operator_guidance"].is_null());
    assert!(rt.tick_guidance()?);
    let updated = rt.store.get(&parent.id)?;
    assert_eq!(updated.phase, "children");
    assert_eq!(updated.data["operator_guidance"][0]["text"], "跨任务验收");
    assert_eq!(fake.sync(&rt)?["work_receipts_sent"], 1);
    assert_eq!(fake.last_message()["message_thread_id"], 23);
    assert!(string(&fake.last_message(), "text")?.contains("已登记"));
    Ok(())
}

#[test]
fn telegram_confirms_a_recheck_without_clearing_the_instability_record() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let task = rt.store.write(|db| {
        let task = db.add_description("确认复查")?;
        db.test_transition(&task,"blocked","check_unstable", json!({
            "candidate":"head","steps":3,"total_repairs":2,"unstable_checks":{"unit":true},
            "block":{"reason":"check_unstable","resume":"check","check":"unit", "message":"检查 unit 两次结果不一致。"}}),json!({}))
    })?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, &format!("/retry {}", &task.id[..8]), None);
    fake.sync(&rt)?;
    let preview = fake.last_message();
    let text = string(&preview, "text")?;
    assert!(text.contains("检查 unit 两次结果不一致"));
    assert!(text.contains("重跑完整检查并独立复查"));
    fake.click(&preview, 84, 0);
    fake.sync(&rt)?;
    let resumed = rt.store.get(&task.id)?;
    assert_eq!(resumed.phase, "check");
    assert_eq!(resumed.data["unstable_checks"]["unit"], true);
    assert_eq!(resumed.data["total_repairs"], 2);
    Ok(())
}

#[test]
fn retry_preview_requires_the_current_operator_and_task_generation() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let task = rt.store.write(|db| {
        let task = db.add_description("核对导入数量")?;
        db.test_transition(
            &task,
            "blocked",
            "check_evidence_invalid",
            json!({
            "candidate":"head","steps":3,"total_repairs":2,
            "block":{"reason":"check_evidence_invalid","resume":"check","check":"unit",
            "message":"检查 unit 的断言 item_count 未通过。"}}),
            json!({}),
        )
    })?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, "/list", None);
    fake.sync(&rt)?;
    assert!(string(&fake.last_message(), "text")?.contains("重新检查同一候选"));
    let label = &task.id[..8];
    fake.message(-123, 84, &format!("/btw {label}"), None);
    fake.sync(&rt)?;
    let status = fake.last_message();
    assert!(string(&status, "text")?.contains("item_count"));
    assert!(string(&status, "text")?.contains("/retry"));
    let retry = format!("/retry {label}@1");
    fake.message(-123, 84, &retry, None);
    fake.sync(&rt)?;
    let preview = fake.last_message();
    assert!(string(&preview, "text")?.contains("item_count"));
    assert_eq!(
        preview["reply_markup"]["inline_keyboard"][0][0]["text"],
        "确认重试"
    );
    fake.click(&preview, 85, 0);
    fake.sync(&rt)?;
    assert_eq!(rt.store.get(&task.id)?, task);
    let changed = rt
        .store
        .write(|db| db.patch_task(&task, "blocked", "updated", json!({}), json!({})))?;
    fake.click(&preview, 84, 0);
    fake.sync(&rt)?;
    assert_eq!(rt.store.get(&task.id)?, changed);
    fake.message(-123, 84, &retry, None);
    fake.sync(&rt)?;
    let preview = fake.last_message();
    fake.click(&preview, 84, 0);
    fake.sync(&rt)?;
    assert!(string(&fake.last_message(), "text")?.contains("已重新排队"));
    let resumed = rt.store.get(&task.id)?;
    assert_eq!(resumed.phase, "check");
    assert_eq!(resumed.data["total_repairs"], 2);
    assert_eq!(resumed.data["candidate"], "head");
    fake.click(&preview, 84, 0);
    fake.sync(&rt)?;
    assert_eq!(rt.store.task_events(&task, "operator_retry", 10)?.len(), 1);
    Ok(())
}

#[test]
fn completed_todo_cannot_hide_pending_document_review() -> Result<()> {
    use crate::{
        brainstorming::audit_view,
        orchestration::{records, workflow},
    };
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let task = enqueue_brainstorm(&rt, "Review the draft before delivery.")?;
    let task = rt.store.write(|db| {
        let mut data = task.data.clone();
        let mut wf = workflow::State::load(&data)?;
        let scope = records::Scope::new(&task.id, task.revision, 1, wf.epoch);
        let (candidate, _) = records::insert_idempotent(
            db,
            &scope,
            records::RecordKind::Candidate,
            "draft",
            "digest",
            None,
            None,
            None,
            None,
            None,
            &json!({"documents":[{"path":"a.md","text":"Draft"}]}),
        )?;
        wf.candidate_id = Some(candidate.id);
        wf.step = workflow::Step::Verify;
        wf.store_into(&mut data);
        data["todo_list"] = json!([{"text":"Complete review","status":"completed"}]);
        db.test_transition(&task, "brainstorm_plan", "fixture", data, json!({}))
    })?;
    let pending = "reviewing";
    rt.store.read(|db| {
        assert_eq!(audit_view(db, &task)?["milestone"], pending);
        let display = db.brainstorm_display(&task)?;
        assert_eq!(display.data["brainstorm_audit"]["milestone"], pending);
        Ok(())
    })?;
    let path = dir.path().join("session.md");
    crate::export::task_markdown(&rt.store, &task.id, &path)?;
    assert!(fs::read_to_string(path)?.contains(pending));
    let summary = crate::export::summary_markdown(&rt.store, &task.id, dir.path(), None)?;
    assert!(fs::read_to_string(summary)?.contains(pending));
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, "/list", None);
    fake.sync(&rt)?;
    assert!(string(&fake.last_message(), "text")?.contains(pending));
    Ok(())
}

#[test]
fn list_shows_plan_groups_and_children_in_tree_order() -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let parent = rt.store.write(|db| db.add_description("改进答案工作流"))?;
    assert!(rt.tick()?);
    // Group labels are stored display metadata, outside the workflow delegation schema.
    rt.store.write(|db| {
        let parent = db.get(&parent.id)?;
        let children = crate::strings(&parent.data["children"])?;
        assert_eq!(children.len(), 2);
        for id in children {
            let child = db.get(&id)?;
            db.patch_task(
                &child,
                &child.phase,
                "fixture",
                json!({"plan_group":"答案处理"}),
                json!({}),
            )?;
        }
        Ok(())
    })?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, "/list", None);
    fake.sync(&rt)?;
    let card = fake.last_message();
    let text = string(&card, "text")?;
    let rows: Vec<_> = text.lines().collect();
    let root = rows
        .iter()
        .position(|row| row.contains("改进答案工作流"))
        .unwrap();
    assert!(rows[root + 1].starts_with("↳ 答案处理"));
    assert!(rows[root + 2].starts_with("\u{a0}\u{a0}↳ Set the answer"));
    assert!(rows[root + 3].starts_with("\u{a0}\u{a0}↳ Export the answer"));
    assert_eq!(
        card["reply_markup"]["inline_keyboard"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    fake.click(&card, 84, 1);
    fake.sync(&rt)?;
    let actions = fake.last_message();
    assert_eq!(
        actions["reply_markup"]["inline_keyboard"][1][0]["text"],
        "/btw 提问"
    );
    fake.click(&actions, 84, 1);
    fake.sync(&rt)?;
    let input = fake.last_message();
    assert_eq!(input["reply_markup"]["force_reply"], true);
    assert!(string(&input, "text")?.contains("输入你想旁问的问题"));
    fake.message(-123, 84, "请解释这个子任务", Some(&input));
    fake.sync(&rt)?;
    assert!(string(&fake.last_message(), "text")?.contains("已接收旁问"));
    Ok(())
}

#[test]
fn list_groups_roots_by_frozen_workflow_name_after_the_source_is_removed() -> Result<()> {
    let (_dir, rt) = intake_cases::bound_fixture(TaskMode::Development)?;
    let file = rt.root.join("intake.json");
    for (workflow, title) in [
        ("Repair", "Fix imports"),
        ("Audit", "Inspect storage"),
        ("Repair", "Fix storage"),
    ] {
        let mut definition: Value = serde_json::from_slice(&fs::read(&file)?)?;
        definition["name"] = json!(workflow);
        fs::write(&file, definition.to_string())?;
        let snapshot = rt.bound_workflow("telegram_task")?.unwrap();
        rt.store.write(|db| {
            db.add_local(&spec_from_text(title)?, json!({"agent_workflow":snapshot}))
        })?;
    }
    fs::remove_file(file)?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, "/list", None);
    fake.sync(&rt)?;
    let cards = fake.messages.borrow();
    assert_eq!(cards.len(), 2);
    let section = |name: &str| {
        cards
            .iter()
            .filter_map(|card| card["text"].as_str())
            .find(|text| text.starts_with(&format!("工作流 {name}\n\n")))
            .unwrap()
    };
    let repairs = section("Repair");
    assert!(repairs.contains("Fix imports") && repairs.contains("Fix storage"));
    assert!(!repairs.contains("Inspect storage"));
    assert!(section("Audit").contains("Inspect storage"));
    Ok(())
}

#[test]
fn list_keeps_tasks_beyond_the_first_telegram_message() -> Result<()> {
    let (_dir, rt) = fixture()?;
    rt.store.write(|db| {
        for index in 1..=17 {
            db.add_description(&format!("任务 {index:02}"))?;
        }
        Ok(())
    })?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, "/list", None);
    fake.sync(&rt)?;
    assert_eq!(fake.messages.borrow().len(), 2);
    let second = fake.last_message();
    assert!(string(&second, "text")?.contains("任务 01"));
    fake.click(&second, 84, 0);
    fake.sync(&rt)?;
    assert_eq!(
        fake.last_message()["reply_markup"]["inline_keyboard"][0][0]["text"],
        "/follow 补充要求"
    );
    Ok(())
}

#[test]
fn discussion_status_shows_real_work_and_backlog_without_starting_another_session() -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let path = rt.root.join(".loop.toml");
    let original = fs::read_to_string(&path)?;
    fs::write(path, format!("{original}\n[run]\npending_review_limit=1\n"))?;
    let rt = Runtime::for_test(&rt.root)?;
    let task = enqueue_brainstorm(&rt, "直接给草案的简单题")?;
    while rt.tick()? {}
    let queued = enqueue_brainstorm(&rt, "事实核验夹具")?;
    assert!(!rt.tick()?);
    let status = rt
        .store
        .read(|db| db.scheduling_status(&rt.settings, &rt.store.directory))?;
    assert_eq!(status["defer_new"], true);
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, "/list", None);
    fake.sync(&rt)?;
    assert!(
        fake.messages.borrow().iter().any(|msg| msg["text"]
            .as_str()
            .is_some_and(|text| text.contains("暂缓新任务"))),
        "{:?}",
        fake.messages.borrow()
    );
    fake.message(-123, 84, &format!("/btw {}", task.id), None);
    fake.sync(&rt)?;
    let reply = fake.last_message();
    let text = string(&reply, "text")?;
    assert!(
        text.contains("历版记录  2 次会话")
            && text.contains("复核 1 次")
            && text.contains("交稿 1 版"),
        "{text}"
    );
    assert_eq!(rt.store.pi_sessions(&task.id)?.len(), 2);
    assert_eq!(rt.store.get(&queued.id)?, queued);
    Ok(())
}

#[test]
fn list_binds_a_plain_reply_to_the_selected_analyst_and_version() -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let task = enqueue_brainstorm(&rt, "并行研究夹具")?;
    assert!(rt.tick()?);
    let fake = Fake::default();
    select_project(&rt, Some(23))?;
    fake.message(-123, 84, "/list@other_bot", None);
    fake.push(json!({"message":{"chat":{"id":-123},"from":{"id":84},
        "text":"/list@fixture_bot","message_id":2000,"message_thread_id":23}}));
    fake.sync(&rt)?;
    assert_eq!(fake.messages.borrow().len(), 1);
    let list = fake.last_message();
    let text = string(&list, "text")?;
    assert!(
        text.lines()
            .any(|line| line.starts_with("\u{a0}\u{a0}↳ ") && line.ends_with("/researcher-0"))
    );
    let buttons = list["reply_markup"]["inline_keyboard"].as_array().unwrap();
    let analyst = buttons
        .iter()
        .position(|row| row[0]["text"].as_str().unwrap().contains("researcher-0"))
        .unwrap();
    fake.click(&list, 84, analyst);
    fake.sync(&rt)?;
    let actions = fake.last_message();
    assert_eq!(actions["message_thread_id"], 23);
    assert_eq!(
        actions["reply_markup"]["inline_keyboard"][0][0]["text"],
        "/follow 补充要求"
    );
    fake.click(&actions, 85, 0);
    fake.click(&actions, 84, 0);
    fake.sync(&rt)?;
    let input = fake.last_message();
    assert_eq!(input["reply_markup"]["force_reply"], true);
    assert_eq!(input["reply_markup"]["selective"], true);
    assert_eq!(input["message_thread_id"], 23);
    assert_eq!(input["reply_parameters"]["message_id"], 2000);
    let label = format!("{}@1/researcher-0", &task.id[..8]);
    assert!(
        input["text"].as_str().unwrap().contains(&label),
        "expected {label} in {}",
        input["text"]
    );
    for (actor, thread_id) in [(85, 23), (84, 24), (84, 23)] {
        let id = fake.updates.borrow().len() + 2000;
        fake.push(json!({"message":{"chat":{"id":-123},"from":{"id":actor},
            "text":"核对双进程下的共享配额","message_id":id,"message_thread_id":thread_id,
            "reply_to_message":input}}));
    }
    fake.sync(&rt)?;
    let received = rt.store.task_events(&task, "guidance_received", 10)?;
    assert_eq!(received.len(), 1);
    assert_eq!(received[0]["data"]["text"], "核对双进程下的共享配额");
    assert_eq!(
        received[0]["data"]["target"],
        json!({"task":task.id,"node":"analyst-0","version":1})
    );
    assert!(rt.tick_guidance()?);
    assert_eq!(
        rt.store.get(&task.id)?.data["operator_guidance"][0]["node"],
        "analyst-0"
    );
    Ok(())
}

#[test]
fn guidance_input_rejects_conflicting_commands_and_addresses() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let task = enqueue_brainstorm(&rt, "指导卡")?;
    let other = enqueue_brainstorm(&rt, "另一任务")?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, &format!("/follow {}", task.id), None);
    fake.sync(&rt)?;
    let input = fake.last_message();
    assert!(input["text"].as_str().unwrap().contains("补充"));
    for command in [
        "/btw 为什么这样做".to_owned(),
        format!("/follow {} 改要求", other.id),
    ] {
        fake.message(-123, 84, &command, Some(&input));
        fake.sync(&rt)?;
        assert!(
            rt.store
                .task_events(&task, "guidance_received", 10)?
                .is_empty()
        );
        assert_eq!(rt.store.get(&task.id)?, task);
        assert_eq!(rt.store.get(&other.id)?, other);
        assert!(
            fake.last_message()["text"]
                .as_str()
                .unwrap()
                .contains("新发命令")
        );
    }
    fake.message(-123, 84, "继续核对来源", Some(&input));
    fake.sync(&rt)?;
    assert_eq!(
        rt.store.task_events(&task, "guidance_received", 10)?.len(),
        1
    );
    Ok(())
}

#[test]
fn list_rejects_input_if_the_selected_version_has_changed() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let task = enqueue_brainstorm(&rt, "原始议题")?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(-123, 84, "/list", None);
    fake.sync(&rt)?;
    fake.click(&fake.last_message(), 84, 0);
    fake.sync(&rt)?;
    fake.click(&fake.last_message(), 84, 0);
    fake.sync(&rt)?;
    let input = fake.last_message();
    rt.store.update(&task.id, |db| {
        db.apply_brainstorm_guidance(&task, json!({"message":"调整范围"}), true)
    })?;
    fake.message(-123, 84, "补充旧版证据", Some(&input));
    fake.sync(&rt)?;
    assert!(
        fake.last_message()["text"]
            .as_str()
            .unwrap()
            .contains("目标版本已更新")
    );
    assert!(
        rt.store
            .task_events(&task, "guidance_received", 10)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn telegram_btw_uses_a_snapshot_and_its_reply_can_be_promoted_to_guidance() -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let task = enqueue_brainstorm(&rt, "并行研究夹具")?;
    while rt.tick()? {}
    let frozen = rt.store.get(&task.id)?;
    assert_eq!(frozen.phase, "done");
    seed_verified_publication(&rt, &frozen)?;
    let fake = Fake::default();
    fake.sync(&rt)?;
    let approval = fake.last_message();
    assert_eq!(
        approval["reply_markup"]["inline_keyboard"][0][0]["text"],
        "批准定稿"
    );
    let who = format!("{}@1/analyst-0", &task.id[..8]);
    select_project(&rt, None)?;
    fake.message(-123, 84, &format!("/btw {who} 请解释已核实的依据"), None);
    fake.sync(&rt)?;
    assert!(rt.tick_btw()?);
    fake.sync(&rt)?;
    let evidence = fake.last_message();
    assert!(
        evidence["text"]
            .as_str()
            .unwrap()
            .contains("已保存的研究材料")
    );
    assert!(evidence["text"].as_str().unwrap().contains("16 tokens"));
    assert!(evidence["text"].as_str().unwrap().contains("依据事件 #"));
    assert_eq!(rt.store.get(&task.id)?, frozen);
    assert!(
        rt.store
            .pi_sessions(&task.id)?
            .iter()
            .all(|session| session["data"]["phase"] != "telegram_btw")
    );
    fake.message(-123, 84, "/follow 核对双进程下的共享配额", Some(&evidence));
    fake.click(&approval, 84, 0);
    fake.sync(&rt)?;
    assert_eq!(rt.store.get(&task.id)?, frozen);
    assert!(fake.calls.borrow().iter().any(|(method, payload)| {
        method == "answerCallbackQuery"
            && payload["text"]
                .as_str()
                .is_some_and(|text| text.contains("指导正在处理"))
    }));
    assert!(rt.tick_guidance()?);
    let revised = rt.store.get(&task.id)?;
    assert_eq!(revised.data["work_version"], 2);
    assert_eq!(revised.data["research_base"], frozen.data["research_base"]);
    assert_eq!(
        revised.data["research_ideas"],
        frozen.data["research_ideas"]
    );
    assert_eq!(
        revised.data["operator_guidance"][0]["reference"]["question"],
        "请解释已核实的依据"
    );
    assert!(revised.data["brainstorm_prompt"].is_null());
    fake.click(&approval, 84, 0);
    fake.sync(&rt)?;
    assert!(
        fake.calls
            .borrow()
            .iter()
            .any(|(method, payload)| method == "answerCallbackQuery" && payload["text"] == STALE)
    );
    while rt.tick()? {}
    let updated = rt.store.get(&task.id)?;
    assert_eq!(
        updated.phase, "done",
        "step={:?} err={:?}",
        updated.data["work_state"]["step"], updated.data["action_error"]
    );
    assert_eq!(
        updated.data["research_ideas"][1],
        frozen.data["research_ideas"][1]
    );
    assert!(
        updated.data["brainstorm_documents"]["proposal.md"]
            .as_str()
            .unwrap()
            .contains("共享配额验收")
    );
    assert_eq!(updated.data["brainstorm_prompt"]["version"], 2);
    assert_ne!(
        updated.data["brainstorm_digest"],
        frozen.data["brainstorm_digest"]
    );
    let sessions = rt.store.pi_sessions(&task.id)?;
    assert!(
        sessions
            .iter()
            .any(|s| s["data"]["phase"] == "brainstorm_synthesize" && s["data"]["version"] == 2)
    );
    Ok(())
}

#[test]
fn telegram_ask_arriving_during_merge_withholds_the_outdated_draft() -> Result<()> {
    guidance_withholds_draft(2, "synthesize")
}

#[test]
fn telegram_ask_during_pending_review_invalidates_the_pending_candidate() -> Result<()> {
    guidance_withholds_draft(3, "verify")
}

fn guidance_withholds_draft(ticks: usize, step: &str) -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let task = enqueue_brainstorm(&rt, "并行研究夹具")?;
    let mut ready = false;
    let mut current = rt.store.get(&task.id)?;
    for _ in 0..ticks.max(32) {
        current = rt.store.get(&task.id)?;
        if current.phase == "brainstorm_plan" && current.data["work_state"]["step"] == step {
            ready = true;
            break;
        }
        rt.tick()?;
    }
    assert!(
        ready,
        "failed to reach brainstorming step {step} (phase={}, step={}, error={})",
        current.phase, current.data["work_state"]["step"], current.data["action_error"]
    );
    let snapshot = rt.store.get(&task.id)?;
    assert_eq!(snapshot.data["work_state"]["step"], step);
    let run = rt.store.write(|db| db.start(&snapshot))?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(
        -123,
        84,
        &format!("/follow {}@1/analyst-0 核对双进程下的共享配额", task.id),
        None,
    );
    fake.sync(&rt)?;
    assert!(!rt.tick_guidance()?);
    let held = crate::brainstorming::run(&rt, &snapshot, &run)?;
    assert_eq!(held.phase, "brainstorm_plan");
    assert!(held.data["brainstorm_prompt"].is_null());
    assert_eq!(
        rt.store
            .task_events(&task, "brainstorm_draft_withheld", 2)?
            .len(),
        1
    );
    assert!(rt.tick_guidance()?);
    let revised = rt.store.get(&task.id)?;
    assert!(revised.data["work_state"]["candidate_id"].is_null());
    assert!(revised.data["brainstorm_review"].is_null());
    assert_eq!(revised.data["work_state"]["step"], "synthesize");
    while rt.tick()? {}
    let latest = rt.store.get(&task.id)?;
    assert_eq!(
        latest.phase, "done",
        "step={} error={}",
        latest.data["work_state"]["step"], latest.data["action_error"]
    );
    assert_eq!(latest.data["work_version"], 1);
    assert!(
        latest.data["brainstorm_documents"]["proposal.md"]
            .as_str()
            .unwrap()
            .contains("共享配额验收")
    );
    Ok(())
}

#[test]
fn telegram_can_guide_a_brainstorm() -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let topic = rt.store.write(|db| db.add_topic("绑定议题"))?;
    let fake = Fake::default();
    select_project(&rt, None)?;
    fake.message(
        -123,
        84,
        &format!("/follow {}@1 核对双进程下的共享配额", topic.id),
        None,
    );
    fake.sync(&rt)?;
    assert!(rt.tick_guidance()?);
    let updated = rt.store.get(&topic.id)?;
    let guidance = &updated.data["operator_guidance"][0];
    assert_eq!(guidance["text"], "核对双进程下的共享配额");
    assert_eq!(guidance["version"], 1);
    assert!(matches!(
        guidance["action"].as_str(),
        Some("apply" | "replan")
    ));
    Ok(())
}

#[test]
fn a_slow_btw_does_not_hold_telegram_polling_or_main_approval() -> Result<()> {
    let dir = tempdir()?;
    let rt = with_pi(dir.path())?;
    let task = enqueue_brainstorm(&rt, "直接给草案的简单题")?;
    while rt.tick()? {}
    seed_verified_publication(&rt, &task)?;
    let fake = Fake::default();
    fake.sync(&rt)?;
    let approval = fake.last_message();
    fake.message(-123, 84, "/btw 慢旁问", Some(&approval));
    fake.sync(&rt)?;
    std::thread::scope(|scope| -> Result<()> {
        let side = scope.spawn(|| rt.tick_btw());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !rt.store.read(|db| {
            Ok(db.scalar::<bool>(
                "SELECT EXISTS(SELECT 1 FROM telegram_work WHERE kind='btw' AND state='running')",
                [],
            )?)
        })? {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        select_project(&rt, None)?;
        fake.message(-123, 84, "/pending", None);
        fake.click(&approval, 84, 0);
        fake.sync(&rt)?;
        assert_eq!(rt.store.get(&task.id)?.phase, "brainstorm_export");
        assert!(rt.tick()?);
        assert_eq!(rt.store.get(&task.id)?.phase, "done");
        assert!(side.join().unwrap()?);
        Ok(())
    })?;
    fake.sync(&rt)?;
    assert!(
        fake.last_message()["text"]
            .as_str()
            .unwrap()
            .contains("旁问")
    );
    Ok(())
}
