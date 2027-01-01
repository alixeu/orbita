use super::super::runs::{answer, recover};
use super::super::tests::{setup, start};
use super::*;

#[test]
fn configured_zero_removes_the_default_host_limit() -> Result<()> {
    let temp = tempfile::tempdir()?;
    for (config, allowed) in [("", 5), ("host_work_limit=0", 12), ("host_work_limit=1", 0)] {
        if !config.is_empty() {
            std::fs::write(temp.path().join(".loop.toml"), format!("[run]\n{config}\n"))?;
        }
        let budget = Budget::load(temp.path())?;
        assert_eq!(
            (0..12).filter(|_| reserve(&budget.spare)).count(),
            allowed,
            "{config}"
        );
    }
    Ok(())
}

#[test]
fn interrupted_answer_is_restored_until_pi_accepts_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let pending = chat.turn(None, None, Some("ask"), None, false)?;
    let owner = string(&pending, "thread_id")?;
    let response = json!({"request_id":pending["request_id"], "answers":[
        {"header":"database","selected":["SQLite"]}, {"header":"features","other":"backup"}]});
    chat.store.write(|db| {
        assert!(answer(db, owner, &response)?);
        let run = begin(db, owner, None, &chat.session(owner), false)?.unwrap();
        assert!(run.prompt.contains("backup"));
        Ok(())
    })?;
    let chat = setup(temp.path())?;
    let resumed = chat.turn(Some(owner), None, None, None, false)?;
    assert_eq!(resumed["text"], "chosen");
    assert!(
        chat.turn(Some(owner), None, None, Some(&response), false)
            .is_err()
    );
    assert_eq!(
        chat.turn(Some(owner), None, None, None, false)?["messages"],
        resumed["messages"]
    );
    Ok(())
}

#[test]
fn only_the_acknowledged_prefix_is_consumed_on_interruption() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    chat.store.write(|db| {
        let mut thread = Thread::load(db, &owner)?;
        thread.message(db, "user", "never replay", json!({}))?;
        thread.save(db)?;
        let run = begin(db, &owner, None, &chat.session(&owner), false)?.unwrap();
        let mut thread = Thread::load(db, &owner)?;
        thread.message(db, "user", "first", json!({}))?;
        thread.save(db)?;
        acknowledge(db, &owner, &run)
    })?;
    let chat = setup(temp.path())?;
    let resumed = chat.turn(Some(&owner), None, None, None, false)?;
    assert_eq!(resumed["text"], "first response");
    assert_eq!(resumed["messages"].as_array().unwrap().len(), 3);
    Ok(())
}

#[test]
fn one_slot_lends_to_waiters_and_drains_queued_work_after_settlement() -> Result<()> {
    for (prompt, reply) in [
        ("private parent request", "integrated"),
        ("wait", "all done"),
    ] {
        let temp = tempfile::tempdir()?;
        let chat = setup(temp.path())?;
        let owner = start(&chat)?;
        chat.store.write(|db| {
            let mut thread = Thread::load(db, &owner)?;
            thread.message(db, "user", prompt, json!({}))?;
            thread.save(db)
        })?;
        let budget = Budget {
            spare: AtomicUsize::new(0),
            settings: None,
            stream: None,
        };
        let result = chat.drive(&owner, false, &budget)?.unwrap();
        assert_eq!(result["text"], reply);
        let tasks = chat.store.read(|db| db.all(false))?;
        assert!(tasks.iter().all(|task| task.phase == "completed"));
        if prompt == "private parent request" {
            let order:Vec<String>=chat.store.read(|db| db.column("SELECT kind FROM events WHERE kind IN ('chat_run_started','chat_run_finished') ORDER BY id",[]))?;
            assert_eq!(order, ["chat_run_started", "chat_run_finished"].repeat(3));
        }
    }
    Ok(())
}

#[test]
fn configured_session_quota_applies_to_one_delegated_family() -> Result<()> {
    let temp = tempfile::tempdir()?;
    std::fs::write(
        temp.path().join(".loop.toml"),
        "[run]\nhost_work_limit=1\ntask_session_limit=1\ntask_token_limit=100000\n",
    )?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    chat.turn(Some(&owner), None, Some("wait"), None, false)?;
    let tasks = chat.store.read(|db| db.all(false))?;
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].phase, "completed");
    assert_eq!(tasks[1].phase, "failed");
    assert!(string(&tasks[1].data, "reason")?.contains("task_session_limit"));
    Ok(())
}

#[test]
fn interrupted_wait_replays_the_committed_report_once() -> Result<()> {
    for (nested, failed) in [(false, false), (true, false), (true, true)] {
        let temp = tempfile::tempdir()?;
        let chat = setup(temp.path())?;
        let owner = start(&chat)?;
        let (parent, run) = chat.store.write(|db| {
            let mut thread = Thread::load(db, &owner)?;
            thread.message(db, "user", "wait", json!({}))?;
            thread.save(db)?;
            let run = begin(db, &owner, None, &chat.session(&owner), false)?.unwrap();
            if !nested {
                return Ok((owner.clone(), run));
            }
            acknowledge(db, &owner, &run)?;
            let call =
                json!({"name":"delegate_task","args":{"task":"next level"},"call_id":"parent"});
            let dispatch = calls::dispatch(&chat.repo, db, &owner, &run.id, &call)?;
            assert_eq!(dispatch.value["status"], "pending");
            let parent = dispatch.start.unwrap();
            let run = begin(db, &parent, None, &chat.session(&parent), false)?.unwrap();
            let status = calls::status(db, &thread, string(&dispatch.value, "task_id")?)?;
            assert_eq!(status["status"], "running");
            Ok((parent, run))
        })?;
        chat.invoke(&parent, &run, &Budget::load(temp.path())?, None)?;
        // Losing the caller or failing its transport after committing the
        // wait receipt must leave the report available on restart.
        if failed {
            let error = Err(anyhow::anyhow!("transport closed"));
            chat.store
                .write(|db| finish(db, &parent, &run.id, &error, false))?;
        }
        let mut chat = setup(temp.path())?;
        chat.invoke = |_, _, _, prompt, _, _, checkpoint| {
            let (_, input) = prompt.split_once('\n').unwrap();
            let reports: Vec<Value> = serde_json::from_str(input)?;
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0]["task"]["status"], "completed");
            assert_eq!(reports[0]["text"], "nested");
            checkpoint(true)?;
            Ok(json!({"text":"nested"}))
        };
        let resumed = chat.turn(Some(&owner), None, None, None, false)?;
        assert_eq!(resumed["tasks"][0]["status"], "completed");
        assert_eq!(resumed["text"], "nested");
        let history = chat.turn(Some(&owner), None, None, None, false)?;
        assert_eq!(history["messages"], resumed["messages"]);
        assert_eq!(history["run_id"], resumed["run_id"]);
    }
    Ok(())
}

#[test]
fn settled_wait_keeps_concurrent_input_and_the_next_generation_report() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    let run = chat.store.write(|db| {
        let mut thread = Thread::load(db, &owner)?;
        thread.message(db, "user", "wait", json!({}))?;
        thread.save(db)?;
        Ok(begin(db, &owner, None, &chat.session(&owner), false)?.unwrap())
    })?;
    let result = chat.invoke(&owner, &run, &Budget::load(temp.path())?, None);
    assert_eq!(result.as_ref().unwrap()["text"], "all done");
    chat.store.write(|db| {
        let mut parent = Thread::load(db, &owner)?;
        let input = parent.message(db, "user", "concurrent", json!({}))?;
        parent.save(db)?;
        let task = &parent.children(db, false)?[0];
        let child = string(&task.data, "thread_id")?;
        let call =
            json!({"name":"thread_send","args":{"to":child,"message":"again"},"call_id":"again"});
        calls::dispatch(&chat.repo, db, &owner, &run.id, &call)?;
        let next = begin(db, child, None, &chat.session(child), false)?.unwrap();
        acknowledge(db, child, &next)?;
        let same_text = Ok(json!({"text":"nested"}));
        finish(db, child, &next.id, &same_text, false)?;
        assert!(finish(db, &owner, &run.id, &result, false)?);
        let inbox = Thread::load(db, &owner)?.inbox;
        assert_eq!(inbox.len(), 2);
        assert_eq!(inbox[0]["message_id"], input);
        assert_eq!(inbox[1]["task"]["result"]["run_id"], next.id);
        Ok(())
    })
}

#[test]
fn committed_child_request_can_be_answered_after_interruption() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    let request = chat.store.write(|db| {
        let mut thread = Thread::load(db, &owner)?;
        thread.message(db, "user", "ask", json!({}))?;
        thread.save(db)?;
        let run = begin(db, &owner, None, &chat.session(&owner), false)?.unwrap();
        acknowledge(db, &owner, &run)?;
        let task = calls::dispatch(
            &chat.repo,
            db,
            &owner,
            &run.id,
            &json!({
                "name":"delegate_task", "args":{"task":"ask"}, "call_id":"start"
            }),
        )?
        .value;
        let child = string(&task, "thread_id")?;
        let child_run = begin(db, child, None, &chat.session(child), false)?.unwrap();
        acknowledge(db, child, &child_run)?;
        let question =
            json!({"header":"Storage", "question":"Use what?", "options":[{"label":"SQLite"}]});
        let request = calls::dispatch(
            &chat.repo,
            db,
            child,
            &child_run.id,
            &json!({
                "name":"request_decision", "call_id":"choose", "args":{"questions":[question]}
            }),
        )?
        .value;
        // Simulate exit after the receipt committed but before either finish.
        Ok(request)
    })?;
    let chat = setup(temp.path())?;
    let response = json!({"request_id":request["request_id"], "answers":[{"header":"Storage", "other":"SQLite backup"}]});
    let output = chat.turn(Some(&owner), None, None, Some(&response), false)?;
    assert_eq!(output["text"], "integrated answer");
    assert_eq!(output["tasks"][0]["status"], "completed");
    Ok(())
}

#[test]
fn damaged_finished_grandchild_cannot_block_cancellation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    let result = chat.turn(Some(&owner), None, Some("wait"), None, false)?;
    let parent = string(&result["tasks"][0], "task_id")?;
    let child = string(&result["tasks"][0], "thread_id")?;
    let (run, descendant) = chat.store.write(|db| {
        let mut root = Thread::load(db, &owner)?;
        root.message(db, "user", "again", json!({}))?;
        root.save(db)?;
        let run = begin(db, &owner, None, &chat.session(&owner), false)?.unwrap();
        let call =
            json!({"name":"thread_send","args":{"to":child,"message":"again"},"call_id":"again"});
        calls::dispatch(&chat.repo, db, &owner, &run.id, &call)?;
        let descendant: String = db.scalar(
            "UPDATE tasks SET spec='!' WHERE parent_id=? AND phase='completed' RETURNING id",
            [parent],
        )?;
        Ok((run, descendant))
    })?;
    let status = chat.store.write(|db| {
        let stop = json!({"name":"task_cancel","args":{"task_id":parent,"reason":"stop"},"call_id":"stop"});
        Ok(calls::dispatch(&chat.repo, db, &owner, &run.id, &stop)?.value)
    })?;
    assert_eq!(status["cancelled"], json!([parent]));
    assert_eq!(status["children"], json!([descendant]));
    assert_eq!(status["waiting_for"], json!([]));
    assert_eq!(chat.store.get(parent)?.phase, "cancelled");
    Ok(())
}

#[test]
fn late_result_cannot_complete_a_cancelled_or_superseded_task() -> Result<()> {
    let temp = tempfile::tempdir()?;
    std::fs::write(
        temp.path().join(".loop.toml"),
        "[pi]\nbinary='/usr/bin/false'\n",
    )?;
    let mut chat = setup(temp.path())?;
    chat.invoke = rpc::run_chat;
    let budget = Budget::load(temp.path())?;
    let owner = start(&chat)?;
    let (run, task, child, active) = chat.store.write(|db| {
        let mut thread = Thread::load(db, &owner)?;
        thread.message(db, "user", "delegate", json!({}))?;
        thread.save(db)?;
        let run = begin(db, &owner, None, &chat.session(&owner), false)?.unwrap();
        acknowledge(db, &owner, &run)?;
        let call = json!({"name":"delegate_task","args":{"task":"work"},"call_id":"new"});
        let receipt = calls::dispatch(&chat.repo, db, &owner, &run.id, &call)?.value;
        let task = string(&receipt, "task_id")?;
        let child = string(&receipt, "thread_id")?;
        assert!(crate::valid_id(task) && crate::valid_id(child));
        let active = begin(db, child, None, &chat.session(child), false)?.unwrap();
        assert!(calls::dispatch(&chat.repo, db, child, &active.id, &call).is_err());
        db.execute(
            "UPDATE tasks SET generation=generation+1 WHERE id=?",
            [task],
        )?;
        assert!(acknowledge(db, child, &active).is_err());
        assert!(recover(db, child).is_err());
        Ok((run, task.to_owned(), child.to_owned(), active))
    })?;
    let stale = chat.invoke(&child, &active, &budget, None).unwrap_err();
    assert!(stale.to_string().contains("generation"), "{stale:#}");
    chat.store.write(|db| {
        let late = Ok(json!({"text":"stale"}));
        assert!(finish(db, &child, &active.id, &late, false).is_err());
        let cancel =
            json!({"name":"task_cancel","args":{"task_id":task,"reason":"stop"},"call_id":"stop"});
        calls::dispatch(&chat.repo, db, &owner, &run.id, &cancel)?;
        assert!(finish(db, &child, &active.id, &late, false).is_err());
        assert!(Thread::load(db, &owner)?.inbox.is_empty());
        Ok(())
    })?;
    let cancelled = chat.invoke(&child, &active, &budget, None).unwrap_err();
    assert!(cancelled.to_string().contains("cancelled"), "{cancelled:#}");
    assert_eq!(
        std::fs::read_to_string(chat.session(&child))?
            .lines()
            .count(),
        1
    );
    Ok(())
}

#[test]
fn invitations_overlap_only_within_read_only_capacity() -> Result<()> {
    use std::sync::atomic::Ordering::SeqCst;
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);
    for (tools, limit, expected) in [
        (json!({"read":""}), 2, 2),
        (json!({}), 1, 1),
        (json!({"bash":""}), 3, 1),
        (json!({"edit":""}), 3, 1),
        (json!({"write":""}), 3, 1),
        (Value::Null, 3, 1),
    ] {
        let temp = tempfile::tempdir()?;
        std::fs::write(
            temp.path().join(".loop.toml"),
            format!("[run]\nhost_work_limit={limit}\n"),
        )?;
        let mut chat = setup(temp.path())?;
        chat.invoke = |_, session, _, prompt, _, _, checkpoint| {
            checkpoint(true)?;
            assert_eq!(prompt, "independent");
            let member = session.member.unwrap();
            PEAK.fetch_max(ACTIVE.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(if member.id == "one" {
                120
            } else {
                30
            }));
            ACTIVE.fetch_sub(1, SeqCst);
            Ok(json!({"text":member.id}))
        };
        let ids = ["one".into(), "two".into(), "three".into()];
        let mut role = json!({"prompt":"test"});
        if !tools.is_null() {
            role["tools"] = tools.clone();
        }
        let snapshot = crate::workflow::config::inline(
            Path::new("roles.json"),
            &json!({
                "name":"Group","entry":"one","roles":{"one":role,"two":role,"three":role}
            })
            .to_string(),
        )?;
        let initial = chat.save_team(None, Some(Team::select(&snapshot, &ids, None)?))?;
        let view = chat.invite(
            string(&initial, "thread_id")?,
            None,
            "independent",
            &ids,
            InvitationContext {
                team_digest: string(&initial["team"], "digest")?,
                model: None,
            },
            None,
        )?;
        assert_eq!(
            view["messages"][0]["shared_workspace_writers"],
            if limit == 3 { json!(ids) } else { json!([]) }
        );
        assert_eq!(PEAK.swap(0, SeqCst), expected, "{tools}");
        assert_eq!(view["messages"][0]["recipients"], json!(ids));
        let mut replies = ids.clone();
        if expected == 2 {
            replies.swap(0, 1);
        }
        for (index, id) in replies.iter().enumerate() {
            assert_eq!(view["tasks"][index]["role"], ids[index]);
            assert_eq!(view["messages"][index + 1]["text"], *id);
            assert_eq!(view["messages"][index + 1]["task"]["role"], *id);
        }
    }
    Ok(())
}

#[test]
fn only_a_newly_accepted_yield_releases_the_caller_slot() -> Result<()> {
    let temp = tempfile::tempdir()?;
    std::fs::write(temp.path().join(".loop.toml"), "[run]\nhost_work_limit=1\n")?;
    let mut chat = setup(temp.path())?;
    chat.invoke = |_, _, _, prompt, _, call, checkpoint| {
        checkpoint(true)?;
        match prompt {
            "pair" => {
                let delegate = |task, mode, id| json!({"name":"delegate_task","args":{"task":task,"mode":mode},"call_id":id});
                let rejected = call(&delegate("", "yield", "bad"))?;
                assert!(rejected["error"].is_string() && rejected["should_yield"].is_null());
                let first = call(&delegate("left", "async", "a"))?;
                assert!(first["should_yield"].is_null());
                let last = delegate("right", "yield", "b");
                let accepted = call(&last)?;
                assert_eq!(accepted["should_yield"], true);
                let replay = call(&last)?;
                assert_eq!(replay["task_id"], accepted["task_id"]);
                assert!(replay["should_yield"].is_null());
                Ok(json!({"text":""}))
            }
            "left" | "right" => Ok(json!({"text":format!("{prompt} done")})),
            _ => {
                assert!(prompt.contains("left done") && prompt.contains("right done"));
                Ok(json!({"text":"combined"}))
            }
        }
    };
    let turn = chat.turn(None, None, Some("pair"), None, false)?;
    assert_eq!(turn["text"], "combined");
    assert_eq!(turn["tasks"].as_array().unwrap().len(), 2);
    Ok(())
}
