use super::*;
use crate::workflow::{config, decision};

fn questions() -> Value {
    json!([
        {"header":"数据库","question":"用哪种数据库？","multiSelect":false,"options":[
            {"label":"MySQL（推荐）","description":"生态成熟"},{"label":"SQLite"}]},
        {"header":"范围","question":"首版要支持什么？","multiSelect":true,"options":[
            {"label":"离线"},{"label":"同步"}]}
    ])
}

fn park(rt: &Runtime, mode: TaskMode, calls: &[Value]) -> Result<(Task, Vec<String>)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/workflows")
        .join(format!("{}.yaml", mode.canonical_name()));
    let snapshot = config::load(&path)?;
    let (task, run) = rt.store.write(|db| {
        let task = db.add_local_mode(
            &mode.spec_from_text("选择数据存储")?,
            json!({"agent_workflow":snapshot}),
            mode,
        )?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    let mut ids = Vec::new();
    for (i, qs) in calls.iter().enumerate() {
        let receipt = decision::request(
            rt,
            &task,
            &run,
            &json!({"thread_id":format!("thread-{i}")}),
            &json!({"call_id":format!("call-{i}"),"session_id":format!("session-{i}"),"args":{"questions":qs}}),
        )?;
        ids.push(string(&receipt, "request_id")?.to_owned());
    }
    Ok((decision::park(rt, &task, &run)?, ids))
}

#[test]
fn partial_and_terminal_answers_survive_restart_without_duplicate_acceptance() -> Result<()> {
    let dir = tempdir()?;
    let config = format!("{GROUP}digest_at='00:00'\n");
    let rt = runtime(dir.path(), &config)?;
    let (task, ids) = park(&rt, TaskMode::Development, &[questions()])?;
    let id = &ids[0];
    let fake = Fake::default();
    assert!(task.pending_decision().is_none());
    {
        let digest = Fake::default();
        let bot = Bot {
            rt: &rt,
            transport: &|m, f| digest.call(m, f),
        };
        let poll = Poll::new(&bot, 30, "fixture_bot")?;
        assert_eq!(poll.deliver_digest(&chrono::Local::now())?, 1);
        assert!(string(&digest.last_message(), "text")?.contains(&task.id[..8]));
    }
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    let card = fake.last_message();
    let text = string(&card, "text")?;
    for expected in [
        "1. 数据库（单选）",
        "用哪种数据库？",
        "A. MySQL（推荐） — 生态成熟",
        "B. SQLite",
        "2. 范围（多选）",
        "其他",
        id,
    ] {
        assert!(text.contains(expected), "{expected}");
    }
    assert_eq!(card["reply_markup"]["force_reply"], true);
    let partial = format!("/answer@Fixture_Bot {id}\n2 b，A | 备份");
    fake.message(-123, 84, &partial, Some(&card));
    fake.message(-123, 84, &partial, Some(&card));
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    let progress = fake.last_message();
    assert!(string(&progress, "text")?.contains("2. 范围（多选） · 已回答"));
    let expected = json!([{"header":"数据库","selected":[],"other":"PostgreSQL"},
        {"header":"范围","selected":["离线","同步"],"other":"备份"}]);
    drop(rt);
    let rt = runtime(dir.path(), &config)?;
    assert_eq!(
        decision::pending(&rt, &task)?["answers"],
        json!([expected[1]])
    );
    assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
    select_project(&rt, None)?;
    fake.message(-123, 84, "/pending", None);
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    let refreshed = fake.last_message();
    let answer = format!("/answer {id}\n1 | PostgreSQL");
    fake.message(-123, 84, &answer, Some(&progress));
    fake.message(
        -123,
        84,
        &format!("/answer {id} 1 A\n2 B"),
        Some(&refreshed),
    );
    fake.sync(&rt)?;
    assert_eq!(
        decision::pending(&rt, &task)?["answers"],
        json!([expected[1]])
    );
    fake.message(-123, 84, &answer, Some(&refreshed));
    fake.sync(&rt)?;
    let resumed = rt.store.get(&task.id)?;
    assert_eq!(resumed.phase, "plan");
    assert_eq!(resumed.data["decisions"][0]["answers"], expected);
    assert_eq!(
        decision::answer(&rt, &task, id, &expected)?["answers"],
        expected
    );
    fake.message(-123, 85, &format!("/answer {id} 1 A"), Some(&refreshed));
    fake.sync(&rt)?;
    assert_eq!(rt.store.get(&task.id)?, resumed);
    for kind in ["decision_partial", "decision_answered", "decision_resumed"] {
        assert_eq!(rt.store.task_events(&task, kind, 10)?.len(), 1, "{kind}");
    }
    let audit = rt
        .store
        .task_events(&task, "telegram_decision_received", 10)?;
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0]["data"]["operator_id"], 84);
    Ok(())
}

#[test]
fn cards_cannot_resume_an_unbound_or_corrupted_workflow() -> Result<()> {
    for damage in [
        "json_remove(data,'$.agent_workflow','$.agent_workflow_digest')",
        "json_set(data,'$.agent_workflow.definition.name','changed')",
    ] {
        let (_dir, rt) = fixture()?;
        let (task, ids) = park(&rt, TaskMode::Development, &[questions()])?;
        let fake = Fake::default();
        select_project(&rt, None)?;
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        let card = fake.last_message();
        let historical = rt.store.write(|db| {
            db.execute(
                &format!("UPDATE tasks SET data={damage} WHERE id=?"),
                [&task.id],
            )?;
            db.get(&task.id)
        })?;
        assert!(historical.workflow_definition().is_err());
        fake.message(
            -123,
            84,
            &format!("/answer {} 1 A\n2 B", ids[0]),
            Some(&card),
        );
        fake.message(-123, 84, &format!("/follow {} 补齐文档", task.id), None);
        fake.message(-123, 84, "/pending", None);
        assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
        assert_eq!(fake.last_message()["text"], "当前没有待决问题。");
        fake.message(-123, 84, &format!("/btw {}", task.id), None);
        fake.sync(&rt)?;
        assert!(string(&fake.last_message(), "text")?.contains("历史任务只读"));
        fake.message(-123, 84, "/list", None);
        fake.sync(&rt)?;
        let list = fake.last_message();
        let text = string(&list, "text")?;
        assert!(
            text.starts_with("任务\n\n") && text.contains("历史只读"),
            "{text}"
        );
        assert!(!text.contains("changed") && !text.contains("development"));
        assert_eq!(rt.store.get(&task.id)?, historical);
        for event in ["telegram_decision_received", "guidance_received"] {
            assert!(rt.store.task_events(&historical, event, 10)?.is_empty());
        }
    }
    Ok(())
}

#[test]
fn only_explicit_valid_answers_to_the_current_card_can_change_a_wait() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let (task, ids) = park(&rt, TaskMode::Development, &[questions()])?;
    let id = &ids[0];
    let fake = Fake::default();
    fake.sync(&rt)?;
    let card = fake.last_message();
    select_project(&rt, None)?;
    let good = format!("/answer {id} 1 B\n2 A");
    fake.message(-123, 84, &good, None);
    fake.message(-123, 99, &good, Some(&card));
    fake.message(-124, 84, &good, Some(&card));
    for changed in [
        json!({"from":{"id":31}}),
        json!({"forward_origin":{}}),
        json!({"message_thread_id":42}),
        json!({"message_id":999}),
    ] {
        fake.message(-123, 84, &good, Some(&patch(&card, changed)));
    }
    for input in ["好", "A", "1 B", "/answer wrong 1 B", "/answer"] {
        fake.message(-123, 84, input, Some(&card));
    }
    for body in [
        "",
        "1 A,B",
        "1 A | note",
        "1 | ",
        "2 A,A",
        "0 B",
        "9 A",
        "1 A\n1 A",
        "1 B\n2 Z",
    ] {
        fake.message(-123, 84, &format!("/answer {id} {body}"), Some(&card));
    }
    fake.message(
        -123,
        84,
        &format!("/answer@other_bot {id} 1 B"),
        Some(&card),
    );
    fake.sync(&rt)?;
    assert_eq!(decision::pending(&rt, &task)?["answers"], json!([]));
    let revised = rt
        .store
        .write(|db| db.revise(&task, &spec_from_text("新的方向")?, None))?;
    fake.message(-123, 84, &good, Some(&card));
    fake.sync(&rt)?;
    assert_eq!(rt.store.get(&task.id)?, revised);
    assert!(
        rt.store
            .task_events(&task, "decision_answered", 10)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn parallel_brainstorm_requests_never_approve_or_answer_each_other() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let (task, ids) = park(&rt, TaskMode::Brainstorming, &[questions(), questions()])?;
    let fake = Fake::default();
    assert_eq!(fake.sync(&rt)?["questions_sent"], 2);
    let first = fake.messages.borrow()[0].clone();
    let second = fake.last_message();
    let answer = format!("/answer {} 2 A\n1 B", ids[1]);
    fake.message(-123, 84, &answer, Some(&first));
    fake.sync(&rt)?;
    assert_eq!(
        decision::pending(&rt, &task)?["requests"][1]["waiting"],
        true
    );
    fake.message(-123, 84, &answer, Some(&second));
    fake.sync(&rt)?;
    assert_eq!(decision::pending(&rt, &task)?["request_id"], ids[0]);
    let terminal =
        json!([{"header":"数据库","selected":["MySQL（推荐）"]},{"header":"范围","other":"导出"}]);
    decision::answer(&rt, &task, &ids[0], &terminal)?;
    fake.message(
        -123,
        84,
        &format!("/answer {} 1 B\n2 A", ids[0]),
        Some(&first),
    );
    fake.sync(&rt)?;
    let resumed = rt.store.get(&task.id)?;
    assert_eq!(resumed.phase, "brainstorm_plan");
    assert_eq!(resumed.data["decisions"][0]["answers"][1]["other"], "导出");
    assert_eq!(
        resumed.data["decisions"][1]["answers"][0]["selected"],
        json!(["SQLite"])
    );
    assert!(resumed.data["brainstorm_decision"].is_null());
    assert_eq!(
        rt.store.task_events(&task, "decision_answered", 10)?.len(),
        2
    );
    Ok(())
}

#[test]
fn multipart_card_and_answer_cursor_recover_independently() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let opts: Vec<_> = (0..27)
        .map(|i| json!({"label":format!("option-{i}")}))
        .collect();
    let (task, ids) = park(
        &rt,
        TaskMode::Development,
        &[json!([{"header":"choose","question":"🌱".repeat(2500),"options":opts}])],
    )?;
    let fake = Fake::default();
    assert!(fake.throttle(&rt, "sendMessage", 1, Some(1)).is_err());
    assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
    let card = fake.last_message();
    let text: String = fake
        .messages
        .borrow()
        .iter()
        .map(|m| m["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(text.matches('🌱').count(), 2500);
    assert!(text.contains("AA. option-26"));
    assert!(fake.messages.borrow().iter().all(|m| {
        m["text"]
            .as_str()
            .is_some_and(|s| s.encode_utf16().count() <= 4096)
    }));
    fake.message(-123, 84, &format!("/answer {} 1 AA", ids[0]), Some(&card));
    rt.store.write(|db| Ok(db.execute_batch("CREATE TRIGGER fail_cursor BEFORE INSERT ON metadata WHEN NEW.key='telegram:updates:30' BEGIN SELECT RAISE(ABORT,'before cursor commit'); END")?))?;
    assert!(fake.sync(&rt).is_err());
    assert_eq!(decision::pending(&rt, &task)?["answers"], json!([]));
    assert!(rt.store.meta(DELIVERY)?.is_null());
    rt.store
        .write(|db| Ok(db.execute_batch("DROP TRIGGER fail_cursor")?))?;
    fake.sync(&rt)?;
    assert_eq!(
        rt.store.get(&task.id)?.data["decisions"][0]["answers"][0]["selected"],
        json!(["option-26"])
    );
    assert_eq!(
        rt.store.task_events(&task, "decision_answered", 10)?.len(),
        1
    );
    Ok(())
}
