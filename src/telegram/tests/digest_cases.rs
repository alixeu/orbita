use super::*;
use chrono::{Local, NaiveDate, TimeZone};

const KEY: &str = "telegram:digest:30:-123";

#[test]
fn digest_publishes_once_after_the_local_due_time() -> Result<()> {
    let dir = tempdir()?;
    let rt = runtime(dir.path(), &format!("{GROUP}digest_at='09:00'\n"))?;
    let task = blocked(
        &rt,
        "Keep the old interface?",
        json!({"A":"Keep","B":"Change"}),
    )?;
    assert!(rt.store.meta(KEY)?.is_null());
    let fake = Fake::default();
    let transport = |method: &str, fields: &Value| fake.call(method, fields);
    let bot = Bot {
        rt: &rt,
        transport: &transport,
    };
    let poll = Poll::new(&bot, 30, "fixture_bot")?;
    let local = |hour| Local.with_ymd_and_hms(2026, 10, 20, hour, 0, 0).unwrap();
    assert_eq!(poll.deliver_digest(&local(8))?, 0);
    assert_eq!(poll.deliver_digest(&local(9))?, 1);
    let sent = rt.store.meta(KEY)?;
    assert_eq!(sent["status"], "sent");
    assert_eq!(sent["message_id"], 1);
    assert!(sent["cursor"].as_i64().unwrap() > 0);
    assert_eq!(poll.deliver_digest(&local(10))?, 0);
    let messages = fake.messages.borrow();
    assert_eq!(messages.len(), 1);
    assert!(string(&messages[0], "text")?.contains(&task.id[..8]));
    assert!(
        messages[0]["text"]
            .as_str()
            .unwrap()
            .contains("待决定 · Fix duplicate orders")
    );
    assert!(string(&messages[0], "text")?.starts_with("任务简报 · "));
    assert_eq!(messages[0]["chat_id"], -123);
    assert_eq!(rt.store.get(&task.id)?, task);
    Ok(())
}

#[test]
fn digest_keeps_the_cursor_when_the_send_receipt_is_lost() -> Result<()> {
    let dir = tempdir()?;
    let rt = runtime(dir.path(), &format!("{GROUP}digest_at='09:00'\n"))?;
    blocked(&rt, "Choose a contract", json!({"A":"A","B":"B"}))?;
    let fake = Fake::default();
    let transport = |method: &str, fields: &Value| -> Result<Value> {
        fake.call(method, fields)?;
        bail!("Response lost after Telegram received the message")
    };
    let at = |day| {
        NaiveDate::from_ymd_opt(2026, 10, day)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .unwrap()
    };
    {
        let bot = Bot {
            rt: &rt,
            transport: &transport,
        };
        assert_error(
            Poll::new(&bot, 30, "fixture_bot")?.deliver_digest(&at(20)),
            "Response lost",
        );
    }
    let pending = rt.store.meta(KEY)?;
    assert_eq!(pending["status"], "awaiting_receipt");
    assert_eq!(pending["cursor"], 0);
    let reopened = runtime(&rt.root, &format!("{GROUP}digest_at='09:00'\n"))?;
    let transport = |method: &str, fields: &Value| fake.call(method, fields);
    let bot = Bot {
        rt: &reopened,
        transport: &transport,
    };
    let poll = Poll::new(&bot, 30, "fixture_bot")?;
    assert_eq!(poll.deliver_digest(&at(20))?, 0);
    assert_eq!(fake.messages.borrow().len(), 1);
    assert_eq!(reopened.store.meta(KEY)?, pending);
    assert_eq!(poll.deliver_digest(&at(21))?, 1);
    assert_eq!(fake.messages.borrow().len(), 2);
    assert_eq!(
        reopened.store.meta(KEY)?["cursor"],
        pending["pending_cursor"]
    );
    assert_eq!(poll.deliver_digest(&at(22))?, 0);
    Ok(())
}

#[test]
fn scheduled_digest_skips_reviewed_pulls() -> Result<()> {
    let dir = tempdir()?;
    let rt = runtime(
        dir.path(),
        &format!(
            "{GROUP}digest_at='00:00'\n[github]\nrepository='owner/project'\nbranch='main'\nworkflow='.github/workflows/ci.yml'\nrequired_job='ci'\n"
        ),
    )?;
    let evidence =
        json!({"base":"base","head":"candidate","policy":rt.settings.policy,"revision":1});
    rt.store.write(|db| {
        let task = db.add_description("Fix the formatter")?;
        let published = db.patch_task(
            &task,
            "ci",
            "pull_published",
            json!({"pr":42,"base":"base","candidate":"candidate","policy":rt.settings.policy,
            "validation":patch(&evidence,json!({"checks":{"unit":{"exit":0}}})),
            "review":patch(&evidence,json!({"verdict":"approve"}))}),
            json!({}),
        )?;
        assert!(!crate::engine::review_matches(
            &published,
            &rt.settings.policy
        ));
        let approved = crate::engine::review::test_bound_approval(db, &published)?;
        assert!(crate::engine::review_matches(
            &approved,
            &rt.settings.policy
        ));
        Ok(())
    })?;
    let fake = Fake::default();
    assert_eq!(fake.sync(&rt)?["digests_sent"], 0);
    assert!(fake.messages.borrow().is_empty());
    Ok(())
}
