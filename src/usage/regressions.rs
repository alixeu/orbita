use super::*;
use crate::settings::spec_from_text;
use rusqlite::params;
use serde_json::json;

fn family(db: &Db<'_>) -> Result<[Task; 3]> {
    let add = |title| db.add_local(&spec_from_text(title)?, Value::Null);
    let root = add("Root request")?;
    let child = add("Child request")?;
    let leaf = add("Retired leaf request")?;
    for (parent, task) in [(&root, &child), (&child, &leaf)] {
        db.execute(
            "UPDATE tasks SET parent_id=?1 WHERE id=?2",
            params![parent.id, task.id],
        )?;
    }
    db.execute("UPDATE tasks SET phase='cancelled' WHERE id=?1", [&leaf.id])?;
    Ok([root, db.get(&child.id)?, db.get(&leaf.id)?])
}

fn settings(path: &std::path::Path, limits: &str) -> Result<Settings> {
    Settings::from_text(
        &format!("[project]\nallowed_paths=['*']\n[checks.unit]\nargv=['true']\n[run]\n{limits}\n"),
        path,
    )
}

fn receipt(id: &str, usage: Value) -> Value {
    json!({"type":"message_end","loop_role":"review","loop_session_id":id,
        "message":{"role":"assistant","usage":usage}})
}

#[test]
fn concurrent_handshakes_cannot_spend_the_same_estimate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['*']\n[checks.unit]\nargv=['true']\n[run]\ntask_token_limit=100\n",
    )?;
    let (task, run) = rt.store.write(|db| {
        let task = db.add_local(&spec_from_text("Budget")?, Value::Null)?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    let start = |id| {
        rt.record_pi_session(
            json!({"session_id":id,"role":"review","estimated_tokens":80}),
            Some(&task),
            Some(&run),
        )
    };
    let results = std::thread::scope(|s| {
        let one = s.spawn(|| start("one"));
        let two = s.spawn(|| start("two"));
        [one.join().unwrap(), two.join().unwrap()]
    });
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    assert!(
        results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .all(|e| e.is::<TaskBudgetReached>())
    );
    rt.store.write(|db| {
        let budget = || -> Result<Value> { Ok(json!(db.task_budget(&task, &rt.settings)?)) };
        let before = budget()?;
        assert_eq!(before["token_admission"]["reserved"], 80);
        assert_eq!(before["token_admission"]["available"], 20);
        assert_eq!(before["token_admission"]["soft"], true);
        assert_eq!(before["tokens"]["used"], 0);
        let winner = if results[0].is_ok() { "one" } else { "two" };
        db.event(
            "pi_trace",
            receipt(winner, json!({"totalTokens":40})),
            Some(&task),
            Some(&run),
        )?;
        assert_eq!(budget()?["token_admission"]["available"], 60);
        Ok(())
    })?;
    // Normal Pi handshakes have no estimate. The first observed request is now 40.
    rt.record_pi_session(
        json!({"session_id":"retry","role":"review"}),
        Some(&task),
        Some(&run),
    )?;
    rt.store.write(|db| {
        let budget = || -> Result<Value> { Ok(json!(db.task_budget(&task, &rt.settings)?)) };
        assert_eq!(budget()?["token_admission"]["reserved"], 40);
        assert_eq!(budget()?["token_admission"]["available"], 20);
        db.abandon(&run)?;
        assert_eq!(budget()?["token_admission"]["reserved"], 0);
        assert_eq!(budget()?["token_admission"]["available"], 60);
        Ok(())
    })
}

#[test]
fn receipt_costs_keep_unknown_prices_and_reasoning_separate() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let task = db.add_local(&spec_from_text("Costs")?, Value::Null)?;
        let send = |usage| db.event("pi_trace", receipt("s", usage), Some(&task), Some("run"));
        send(json!({"input":3,"output":7,"reasoning":5,"cost":{"total":0.03}}))?;
        send(json!({"totalTokens":6}))?;
        let totals = json!(db.agent_usage(Some(&task.id))?.totals);
        assert_eq!(totals["total"], 16);
        assert_eq!(totals["reasoning"], 5);
        assert_eq!(totals["peak_request_tokens"], 10);
        assert_eq!(
            totals["cost"]["known"],
            json!([{"currency":null,"rate_version":null,"amount":0.03}])
        );
        assert_eq!(totals["cost"]["unreported_messages"], 1);
        send(json!({"totalTokens":1,"cost":{"total":0,"currency":"USD","rateVersion":"a"}}))?;
        send(json!({"totalTokens":1,"cost":{"total":0.02,"currency":"EUR","rateVersion":"a"}}))?;
        send(json!({"totalTokens":1,"cost":{"total":-1}}))?;
        let cost = &json!(db.agent_usage(Some(&task.id))?.totals)["cost"];
        assert_eq!(cost["known"].as_array().unwrap().len(), 3);
        assert_eq!(cost["reported_messages"], 3);
        assert_eq!(cost["unreported_messages"], 2);
        Ok(())
    })
}

#[test]
fn unmatched_receipts_cannot_release_a_reservation_or_claim_the_first_request() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let task = db.add_local(&spec_from_text("Review")?, Value::Null)?;
        let run = db.start(&task)?;
        let send = |frame| db.event("pi_trace", frame, Some(&task), Some(&run));
        let valid = receipt("one", json!({"totalTokens":7}));
        send(valid.clone())?;
        db.event(
            "pi_session",
            json!({"role":"review","session_id":"one","reserved_tokens":40}),
            Some(&task),
            Some(&run),
        )?;
        for id in [Value::Null, json!(" "), json!("other")] {
            let mut frame = valid.clone();
            frame["loop_session_id"] = id;
            send(frame)?;
        }
        let mut wrong_role = valid.clone();
        wrong_role["loop_session_role"] = json!("critic");
        send(wrong_role)?;
        db.event("pi_trace", valid.clone(), Some(&task), Some("other-run"))?;
        let report = db.agent_usage(Some(&task.id))?;
        assert_eq!(report.totals.total, 42);
        assert_eq!(report.sessions.pending_starts, 1);
        let start = &report.sessions.by_task[&task.id][0];
        assert_eq!(start.reserved_tokens, Some(40));
        assert_eq!(start.tokens, UsageTotals::default());
        assert_eq!(db.task_role_costs(&task)?["review"].1.unreported_runs, 1);
        send(valid)?;
        let sessions = db.agent_usage(Some(&task.id))?.sessions;
        assert_eq!(sessions.reported_starts, 1);
        let start = &sessions.by_task[&task.id][0];
        assert_eq!(start.reserved_tokens, None);
        assert_eq!(start.tokens.total, 7);
        let review = sessions
            .by_role
            .iter()
            .find(|row| row.role == "review")
            .unwrap();
        assert_eq!(review.first_request_tokens.total, 7);
        assert_eq!(db.task_role_costs(&task)?["review"].1.unreported_runs, 0);
        Ok(())
    })
}

#[test]
fn same_role_replies_do_not_hide_missing_or_pending_starts() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let task = db.add_local(&spec_from_text("Review")?, Value::Null)?;
        let run = db.start(&task)?;
        let start = |id: &str| -> Result<i64> {
            let event_id = db.event(
                "pi_session",
                json!({"role":"review", "session_id":id}),
                Some(&task),
                Some(&run),
            )?;
            db.event(
                "pi_trace",
                json!({"type":"agent_start","loop_role":"review","loop_session_id":id}),
                Some(&task),
                Some(&run),
            )?;
            Ok(event_id)
        };
        let first = start("one")?;
        start("two")?;
        for _ in 0..2 {
            db.event(
                "pi_trace",
                receipt("two", json!({"totalTokens":0})),
                Some(&task),
                Some(&run),
            )?;
        }
        let active = json!(db.agent_usage(Some(&task.id))?);
        assert_eq!(active["sessions"]["pending_starts"], 1);
        assert_eq!(db.task_role_costs(&task)?["review"].1.unreported_runs, 1);
        assert_eq!(active["sessions"]["reported_starts"], 1);
        db.abandon(&run)?;
        let report = json!(db.agent_usage(Some(&task.id))?);
        assert_eq!(report["totals"]["unreported_runs"], 0);
        assert_eq!(report["sessions"]["unreported_starts"], 1);
        assert_eq!(report["sessions"]["by_role"][0]["unreported_starts"], 1);
        assert_eq!(
            report["sessions"]["by_role"][0]["unreported_start_ids"],
            json!([first])
        );
        assert_eq!(report["sessions"]["reported_starts"], 1);
        assert_eq!(report["sessions"]["pending_starts"], 0);
        Ok(())
    })
}

#[test]
fn retired_grandchild_tokens_belong_to_the_root_budget() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let [root, _, leaf] = family(db)?;
        db.event(
            "pi_trace",
            receipt("s", json!({"totalTokens":30})),
            Some(&leaf),
            None,
        )?;
        assert_eq!(db.usage_with_subtasks(&root.id)?.totals.total, 30);
        Ok(())
    })
}

#[test]
fn each_limit_applies_independently_from_every_depth() -> Result<()> {
    let (dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let tasks = family(db)?;
        for task in &tasks {
            db.event(
                "pi_session",
                json!({"session_id":"s","role":"review"}),
                Some(task),
                Some("run"),
            )?;
            db.event(
                "pi_trace",
                receipt("s", json!({"totalTokens":30})),
                Some(task),
                Some("run"),
            )?;
        }
        for limit in [
            "task_session_limit=3",
            "task_token_limit=90",
            "task_session_limit=3\ntask_token_limit=90",
        ] {
            let cfg = settings(dir.path(), limit)?;
            for task in &tasks {
                let budget = db.task_budget(task, &cfg)?.unwrap();
                assert_eq!(budget.root_id, tasks[0].id);
                assert!(
                    db.check_task_budget(task, &cfg)
                        .unwrap_err()
                        .is::<TaskBudgetReached>(),
                    "{}",
                    json!(budget)
                );
                assert_eq!(
                    budget.sessions.map(|q| q.used),
                    (cfg.task_session_limit > 0).then_some(3)
                );
                assert_eq!(
                    budget.tokens.map(|q| q.used),
                    (cfg.task_token_limit > 0).then_some(90)
                );
            }
        }
        Ok(())
    })
}
