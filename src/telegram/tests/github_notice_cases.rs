use super::*;

const CFG: &str = "[github]\nrepository='owner/project'\nbranch='main'\nworkflow='.github/workflows/ci.yml'\nrequired_job='ci'\n";
const HEAD: &str = "78cec0a7469ac17296bf12387ec4fed5ad523eb4";

#[test]
fn reports_only_current_github_actions_with_receipts_and_without_duplicates() -> Result<()> {
    let dir = tempdir()?;
    let rt = runtime(dir.path(), &format!("{GROUP}{CFG}"))?;
    let last = rt.store.write(|db| {
        let mut task = db.add_description("Fix duplicate orders")?;
        for (kind, data) in [
            (
                "github_dispatch_admitted",
                json!({"kind":"discussion","number":3}),
            ),
            (
                "github_dispatch_admitted",
                json!({"kind":"issue","number":2}),
            ),
            ("pull_published", json!({"pr":4,"head":HEAD})),
            (
                "ci_failed",
                json!({"head":HEAD,"failure":{"output":"private logs"}}),
            ),
            ("ci_passed", json!({"receipt":{"head_sha":HEAD}})),
            ("merged", json!({"pr":4})),
        ] {
            task = db.test_transition(&task, "ci", kind, json!({"pr":4}), data)?;
        }
        let mut last = 0;
        for (kind, reason) in [
            ("manual_merge_required", "manual_merge_required"),
            ("remote_conflict", "remote_conflict"),
            ("merge_unverified", "merge_unverified"),
            ("github_action_exhausted", "github_action_limit"),
        ] {
            let task = db.add_description(kind)?;
            let task = db.patch_task(
                &task,
                "blocked",
                "fixture",
                json!({"pr":4,"block":{"reason":reason}}),
                json!({}),
            )?;
            last = db.event(kind, json!({"head":HEAD}), Some(&task), None)?;
        }
        Ok(last)
    })?;
    let fake = Fake::default();
    assert_eq!(fake.sync(&rt)?["github_notices_sent"], 4);
    assert_eq!(fake.sync(&rt)?["github_notices_sent"], 0);
    let messages = fake.messages.borrow();
    assert_eq!(messages.len(), 4);
    for (message, part) in
        messages
            .iter()
            .zip(["人工合并", "远端状态冲突", "合并结果待核实", "重试已用尽"])
    {
        let text = message["text"].as_str().unwrap();
        assert!(
            text.contains(part) && text.contains("78cec0a") && text.ends_with("/pull/4"),
            "{text}"
        );
        assert!(!text.contains("private logs"));
        assert_eq!(message["chat_id"], -123);
    }
    assert_eq!(
        rt.store.meta(&format!(
            "telegram:github:30:-123:owner/project:event:{last}"
        ))?["message_id"],
        4
    );
    Ok(())
}

#[test]
fn withdrawn_merge_supersedes_the_pending_merge_request() -> Result<()> {
    let dir = tempdir()?;
    let rt = runtime(dir.path(), &format!("{GROUP}{CFG}"))?;
    rt.store.write(|db| {
        let task = db.add_description("Recheck the current head")?;
        let blocked = db.patch_task(
            &task,
            "blocked",
            "manual_merge_required",
            json!({"pr":4,"block":{"reason":"manual_merge_required"}}),
            json!({}),
        )?;
        db.patch_task(
            &blocked,
            "ci",
            "manual_merge_withdrawn",
            json!({"block":null}),
            json!({}),
        )
    })?;
    let fake = Fake::default();
    assert_eq!(fake.sync(&rt)?["github_notices_sent"], 1);
    assert!(string(&fake.last_message(), "text")?.contains("暂缓合并"));
    Ok(())
}

#[test]
fn github_throttle_retries_but_unknown_receipt_is_not_duplicated() -> Result<()> {
    let dir = tempdir()?;
    let rt = runtime(dir.path(), &format!("{GROUP}{CFG}"))?;
    rt.store.write(|db| {
        let task = db.add_description("Check a PR")?;
        db.patch_task(
            &task,
            "blocked",
            "manual_merge_required",
            json!({"pr":4,"block":{"reason":"manual_merge_required"}}),
            json!({}),
        )
    })?;
    let fake = Fake::default();
    assert_eq!(
        retry_after(&fake.throttle(&rt, "sendMessage", 5, None).unwrap_err()),
        Some(5)
    );
    let transport = |method: &str, fields: &Value| -> Result<Value> {
        let result = fake.call(method, fields)?;
        if method == "sendMessage" {
            bail!("lost receipt");
        }
        Ok(result)
    };
    let bot = Bot {
        rt: &rt,
        transport: &transport,
    };
    assert_error(bot.sync("30:fixture"), "lost receipt");
    assert_eq!(fake.sync(&rt)?["github_notices_sent"], 0);
    assert_eq!(fake.messages.borrow().len(), 1);
    Ok(())
}

#[test]
fn first_delivery_filters_history_and_keeps_project_and_revision_boundaries() -> Result<()> {
    let first = tempdir()?;
    let second = tempdir()?;
    let rt = runtime(first.path(), &format!("{GROUP}{CFG}"))?;
    let other = runtime(second.path(), &format!("[telegram]\nchat_id=42\n{CFG}"))?;
    rt.store.write(|db| {
        let task = db.add_description("Prior revision")?;
        db.event("manual_merge_required", json!({"pr":17}), Some(&task), None)?;
        let revised = db.revise(&task, &spec_from_text("New revision")?, None)?;
        db.patch_task(
            &revised,
            "blocked",
            "manual_merge_required",
            json!({"pr":18,"block":{"reason":"manual_merge_required"}}),
            json!({}),
        )?;
        Ok(())
    })?;
    other.store.write(|db| {
        let task = db.add_description("Another project")?;
        let old = db.event("manual_merge_required", json!({"pr":98}), Some(&task), None)?;
        db.execute(
            "UPDATE events SET created_at=? WHERE id=?",
            rusqlite::params![now() - 7200, old],
        )?;
        db.patch_task(
            &task,
            "blocked",
            "manual_merge_required",
            json!({"pr":99,"block":{"reason":"manual_merge_required"}}),
            json!({}),
        )?;
        Ok(())
    })?;
    let fake = Fake::default();
    let transport = |method: &str, fields: &Value| fake.call(method, fields);
    let bot = Bot {
        rt: &rt,
        transport: &transport,
    };
    let result = bot.sync_projects(&gateway_store(&rt)?, [&other], 30)?;
    assert_eq!(result["github_notices_sent"], 2);
    let messages = fake.messages.borrow();
    assert!(
        messages
            .iter()
            .any(|m| m["chat_id"] == -123 && m["text"].as_str().unwrap().ends_with("/pull/18"))
    );
    assert!(
        messages
            .iter()
            .any(|m| m["chat_id"] == 42 && m["text"].as_str().unwrap().ends_with("/pull/99"))
    );
    Ok(())
}
