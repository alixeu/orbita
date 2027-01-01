use super::*;
use crate::Runtime;

/// Confirm a workflow for the current ordinary chat's unfinished plan item.
#[allow(clippy::too_many_arguments)]
pub fn launch_todo_with_admission<'a>(
    repo: &Path,
    thread: &str,
    brief: &str,
    path: impl Into<handoff::Selection<'a>>,
    require_publication: bool,
    index: usize,
    expected_step: &str,
    expected_boundary: i64,
    retry_of: Option<(&str, i64)>,
    check: impl FnOnce(&Runtime) -> Result<()>,
) -> Result<(Runtime, Value)> {
    launch_in(
        repo,
        &crate::state::home()?,
        thread,
        brief,
        path,
        require_publication,
        index,
        expected_step,
        expected_boundary,
        retry_of,
        check,
    )
}

// A plan revision can change another row or just its status. Only a removal
// or replacement at this position starts a new identity, even if text returns.
fn boundary(db: &Db<'_>, state: &Thread, index: usize, step: &str) -> Result<i64> {
    Ok(db.scalar(
        "SELECT coalesce(max(json_extract(data,'$.result.version')),0) FROM events
         WHERE kind='chat_tool' AND json_extract(data,'$.thread_id')=?1
         AND json_extract(data,'$.name')='update_plan'
         AND json_extract(data,'$.result.version')<=?2
         AND json_extract(data,?3) IS NOT ?4",
        params![
            state.thread_id,
            state.version,
            format!("$.result.plan[{index}].step"),
            step
        ],
    )?)
}

fn identity(db: &Db<'_>, state: &Thread, index: usize, step: &str) -> Result<Value> {
    let boundary = boundary(db, state, index, step)?;
    Ok(json!({"index":index,"step":step,"boundary":boundary}))
}

fn matches_item(db: &Db<'_>, state: &Thread, item: &Value) -> Result<Option<usize>> {
    let Some(index) = item["index"].as_u64().map(|i| i as usize) else {
        return Ok(None);
    };
    let Some(step) = state.plan.get(index).and_then(|row| row["step"].as_str()) else {
        return Ok(None);
    };
    Ok((item["step"] == step && identity(db, state, index, step)? == *item).then_some(index))
}

// Only project-verified workflow messages can affect the current plan view.
// Keep the model's plan and historical tool results unchanged.
pub(super) fn effective_plan(db: &Db<'_>, state: &Thread) -> Result<Vec<Value>> {
    let mut plan = state.plan.clone();
    if plan.is_empty() || db.meta(&format!("chat_handoff:{}", state.thread_id))? != true {
        return Ok(plan);
    }
    let items: Vec<Value> = db.column(
        "SELECT coalesce(json_extract(data,'$.update.todo'),json_extract(data,'$.task.todo')) FROM events
         WHERE kind='chat_message' AND json_extract(data,'$.thread_id')=?1
         AND json_extract(data,'$.role')='workflow'
         AND coalesce(json_extract(data,'$.update.phase'),json_extract(data,'$.task.phase'))='done'
         AND coalesce(json_type(data,'$.update.todo'),json_type(data,'$.task.todo'))='object'",
        [&state.thread_id],
    )?;
    for item in items {
        if let Some(index) = matches_item(db, state, &item)? {
            plan[index]["status"] = json!("completed");
        }
    }
    Ok(plan)
}

// Only display snapshots carry the identity used by desktop confirmation.
pub(super) fn boundaries(db: &Db<'_>, state: &Thread) -> Result<Vec<i64>> {
    state
        .plan
        .iter()
        .enumerate()
        .map(|(index, row)| boundary(db, state, index, string(row, "step")?))
        .collect()
}

fn current_item(db: &Db<'_>, state: &Thread, index: usize, step: &str) -> Result<Value> {
    let item = state.plan.get(index).context("Unknown plan item.")?;
    ensure!(
        !step.trim().is_empty() && item["step"] == step,
        "Plan item changed."
    );
    ensure!(
        matches!(item["status"].as_str(), Some("pending" | "in_progress")),
        "Expected an unfinished plan item."
    );
    identity(db, state, index, step)
}

#[allow(clippy::too_many_arguments)]
fn launch_in<'a>(
    repo: &Path,
    home: &Path,
    thread: &str,
    brief: &str,
    path: impl Into<handoff::Selection<'a>>,
    require_publication: bool,
    index: usize,
    expected_step: &str,
    expected_boundary: i64,
    retry_of: Option<(&str, i64)>,
    check: impl FnOnce(&Runtime) -> Result<()>,
) -> Result<(Runtime, Value)> {
    ensure!(!brief.trim().is_empty(), "Empty workflow brief.");
    let chat = Chat::open_in(repo, home)?;
    let _guard = chat.store.lock(thread)?;
    let item = chat
        .store
        .read(|db| current_item(db, &Thread::root(db, thread)?, index, expected_step))?;
    ensure!(
        item["boundary"] == expected_boundary,
        "Plan item changed. Refresh the plan before confirming."
    );
    let (rt, task) = handoff::launch_intent(
        &chat.repo,
        thread,
        brief,
        path,
        require_publication,
        home,
        handoff::Intent::Todo(&item, retry_of),
        |rt| {
            check(rt)?;
            chat.store.write(|db| {
                let state = Thread::root(db, thread)?;
                ensure!(
                    current_item(db, &state, index, expected_step)? == item,
                    "Plan changed during admission."
                );
                db.set_meta(&format!("chat_handoff:{thread}"), &json!(true))
            })
        },
    )?;
    chat.record_updates(thread, vec![task.clone()], "task")?;
    Ok((
        rt,
        json!({"thread_id":thread,"workflow":task,"task_id":task["task_id"]}),
    ))
}

/// Resolve only the current attempt of each item from the project's live queue.
pub fn todo_links(repo: &Path, thread: &str) -> Result<Vec<Value>> {
    links_in(repo, thread, &crate::state::home()?)
}

fn links_in(repo: &Path, thread: &str, home: &Path) -> Result<Vec<Value>> {
    let (repo, store) = existing_chat_store(repo, home)?;
    let updates = handoff::todo_updates_in(&repo, thread, home)?;
    store.read(|db| {
        let state = Thread::root(db, thread)?;
        let mut links = vec![];
        for update in &updates {
            let Some(item) = update.get("todo") else {
                continue;
            };
            if let Some(index) = matches_item(db, &state, item)? {
                links.push(json!({
                    "index":index, "step":item["step"], "boundary":item["boundary"],
                    "task_id":update["task_id"], "revision":update["revision"],
                    "phase":update["phase"], "completed":update["phase"] == "done" && update["retry_hold"] != "unavailable",
                    "retry_hold":update["retry_hold"], "reason":update["reason"]
                }));
            }
        }
        Ok(links)
    })
}

#[test]
fn todo_links_do_not_create_or_initialize_storage() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().canonicalize()?;
    let home = repo.join("home");
    assert!(links_in(&repo, &id(), &home).is_err());
    assert!(!home.exists());

    let chat = Chat::open_in(&repo, &home)?;
    let thread = super::tests::start(&chat)?;
    let sessions = chat.store.directory.join("sessions");
    std::fs::rename(&sessions, repo.join("recordings"))?;
    let before = std::fs::read(&chat.store.path)?;
    assert!(links_in(&repo, &thread, &home)?.is_empty());
    assert!(!sessions.exists());
    assert!(std::fs::read(&chat.store.path)? == before);
    Ok(())
}

#[test]
fn todo_reopens_retries_and_rejects_stale_items() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let home = root.join("home");
    let repo = root.join("repo");
    std::fs::create_dir(&repo)?;
    crate::test_support::init_repo(&repo)?;
    std::fs::write(
        repo.join(".loop.toml"),
        "[project]\nallowed_paths=['src/**']\n[checks.test]\nargv=['true']\n",
    )?;
    // Brainstorming requires a persisted work state even on a cancelled row.
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflows/brainstorming.yaml");
    let thread = id();
    let chat = Chat::open_in(&repo, &home)?;
    chat.store.write(|db| {
        let mut state = Thread::create(db, &repo, thread.clone())?;
        state.plan = vec![
            json!({"step":"build","status":"pending"}),
            json!({"step":"build","status":"completed"}),
        ];
        state.save(db)
    })?;
    let read_boundary = || {
        chat.store.read(|db| {
            history(db, &thread)?["todo_boundaries"][0]
                .as_i64()
                .context("Missing plan item boundary")
        })
    };
    let original_boundary = read_boundary()?;
    let confirm = |index, step: &str, boundary, retry_of: Option<(&str, i64)>| {
        launch_in(
            &repo,
            &home,
            &thread,
            "brief",
            &path,
            false,
            index,
            step,
            boundary,
            retry_of,
            |_| Ok(()),
        )
    };
    let launch = |index, step: &str| confirm(index, step, original_boundary, None);
    let retry_task = |task: &Task| {
        confirm(
            0,
            "build",
            original_boundary,
            Some((&task.id, task.revision)),
        )
    };
    assert!(launch(0, "old").is_err());
    assert!(launch(1, "build").is_err());
    let (rt, first) = launch(0, "build")?;
    assert_eq!(first["task_id"], launch(0, "build")?.1["task_id"]);
    let phase = |task: &Value, phase: &str| {
        rt.store.write(|db| {
            db.execute(
                "UPDATE tasks SET phase=? WHERE id=?",
                [phase, string(task, "task_id")?],
            )?;
            Ok(())
        })
    };
    chat.store.write(|db| {
        let mut state = Thread::root(db, &thread)?;
        state.version += 1;
        state.plan[1]["step"] = json!("other edit");
        state.event(
            db,
            "chat_tool",
            json!({"name":"update_plan","result":{"version":state.version,"plan":state.plan}}),
        )?;
        state.save(db)
    })?;
    assert_eq!(
        links_in(&repo, &thread, &home)?[0]["task_id"],
        first["task_id"]
    );
    assert_eq!(first["task_id"], launch(0, "build")?.1["task_id"]);
    let task_count = || {
        rt.store
            .read(|db| Ok(db.scalar::<i64>("SELECT count(*) FROM tasks", [])?))
    };
    let assert_held = |task: &Task, reason: &str| -> Result<()> {
        let before = task_count()?;
        let error = retry_task(task)
            .err()
            .context("Unexpected second attempt")?;
        assert!(error.to_string().contains(&task.id), "{error:#}");
        assert_eq!(rt.store.get(&task.id)?, *task);
        assert_eq!(task_count()?, before);
        let links = links_in(&repo, &thread, &home)?;
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["task_id"], task.id);
        assert_eq!(links[0]["phase"], task.phase);
        assert_eq!(links[0]["completed"], false);
        assert_eq!(links[0]["retry_hold"], reason);
        assert!(!links[0].to_string().contains("workflow:worker:"));
        assert!(
            handoff::updates_in(&repo, &thread, &home)?
                .iter()
                .all(|update| update.get("retry_hold").is_none())
        );
        Ok(())
    };
    let root_task = rt.store.get(string(&first, "task_id")?)?;
    let stopped = rt.with_workflow_worker(&root_task, |_| {
        rt.stop_workflow(&root_task.id, root_task.revision)?;
        assert_held(&rt.store.get(&root_task.id)?, "unconfirmed_exit")?;
        let saved = rt.store.get(&root_task.id)?;
        for field in ["agent_workflow", "work_state"] {
            rt.store.write(|db| {
                db.execute(
                    "UPDATE tasks SET data=json_remove(?1,?2) WHERE id=?3",
                    params![saved.data, format!("$.{field}"), saved.id],
                )?;
                Ok(())
            })?;
            let links = links_in(&repo, &thread, &home)?;
            assert_eq!(links.len(), 1, "Missing link after losing {field}");
            assert_eq!(links[0]["task_id"], saved.id);
            assert_eq!(links[0]["retry_hold"], "unconfirmed_exit");
            assert!(retry_task(&saved).is_err());
        }
        Ok(saved)
    })?;
    assert_eq!(
        links_in(&repo, &thread, &home)?[0]["retry_hold"],
        "unavailable"
    );
    assert!(retry_task(&stopped).is_err());
    phase(&first, "done")?;
    let damaged = links_in(&repo, &thread, &home)?;
    assert_eq!(damaged[0]["phase"], "done");
    assert_eq!(damaged[0]["completed"], false);
    phase(&first, "cancelled")?;
    let receipt = rt.store.write(|db| {
        db.execute("UPDATE tasks SET data=?1 WHERE id=?2", params![stopped.data, stopped.id])?;
        let receipt: Value = db.scalar("SELECT data FROM events WHERE task_id=? AND kind='workflow_stopped'", [&stopped.id])?;
        db.execute("UPDATE events SET data=json_remove(data,'$.workers') WHERE task_id=? AND kind='workflow_stopped'", [&stopped.id])?;
        Ok(receipt)
    })?;
    assert_held(&stopped, "unavailable")?;
    rt.store.write(|db| {
        db.execute(
            "UPDATE events SET data=? WHERE task_id=? AND kind='workflow_stopped'",
            params![receipt, stopped.id],
        )?;
        Ok(())
    })?;
    assert!(links_in(&repo, &thread, &home)?[0]["retry_hold"].is_null());
    assert!(
        launch_in(
            &repo,
            &home,
            &thread,
            "new brief",
            &path,
            false,
            0,
            "build",
            original_boundary,
            Some((&stopped.id, stopped.revision)),
            |_| anyhow::bail!("Admission denied")
        )
        .is_err()
    );
    assert_eq!(
        links_in(&repo, &thread, &home)?[0]["task_id"],
        first["task_id"]
    );
    let before_retry = task_count()?;
    let stale_first = launch(0, "build");
    assert_eq!(task_count()?, before_retry);
    assert!(stale_first.is_err());
    assert!(
        confirm(
            0,
            "build",
            original_boundary,
            Some((&stopped.id, stopped.revision + 1))
        )
        .is_err()
    );
    assert_eq!(task_count()?, before_retry);
    let (_, second) = retry_task(&stopped)?;
    assert_eq!(retry_task(&stopped)?.1["task_id"], second["task_id"]);
    assert_eq!(task_count()?, before_retry + 1);
    assert_ne!(first["task_id"], second["task_id"]);
    phase(&first, "done")?;
    let links = links_in(&repo, &thread, &home)?;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0]["task_id"], second["task_id"]);
    assert_eq!(links[0]["completed"], false);
    let second_task = rt.store.get(string(&second, "task_id")?)?;
    let run = rt.store.write(|db| db.start(&second_task))?;
    decision::request(
        &rt,
        &second_task,
        &run,
        &json!({}),
        &json!({"call_id":"select", "session_id":"session", "args":{"questions":[{
            "header":"Storage", "question":"Which backend?", "multiSelect":false,
            "options":[{"label":"SQLite"},{"label":"MySQL"}]}]}}),
    )?;
    assert_eq!(
        links_in(&repo, &thread, &home)?[0]["retry_hold"],
        "decision"
    );
    assert_eq!(launch(0, "build")?.1["task_id"], second_task.id);
    let blocked = rt.store.write(|db| {
        db.abandon(&run)?;
        let block = crate::store::decision_block(
            &second_task.phase,
            second_task.revision,
            "Continue?",
            json!([]),
            "text",
        );
        db.patch_task(
            &second_task,
            "blocked",
            "operator_needed",
            json!({"block":block}),
            json!({}),
        )
    })?;
    assert_held(&blocked, "decision")?;
    rt.store.write(|db| {
        db.patch_task(
            &blocked,
            "blocked",
            "operator_needed",
            json!({"block":{"reason":"task_budget","message":"private command output"}}),
            json!({}),
        )
    })?;
    assert!(links_in(&repo, &thread, &home)?[0]["retry_hold"].is_null());
    let blocked_links = links_in(&repo, &thread, &home)?;
    assert!(blocked_links[0]["reason"].is_string());
    assert!(
        !blocked_links[0]
            .to_string()
            .contains("private command output")
    );
    assert!(retry_task(&stopped).is_err());
    assert_eq!(task_count()?, before_retry + 1);
    let (_, retry) = retry_task(&blocked)?;
    assert!(retry_task(&stopped).is_err());
    assert_eq!(task_count()?, before_retry + 2);
    assert_ne!(second["task_id"], retry["task_id"]);
    phase(&retry, "done")?;
    assert_eq!(links_in(&repo, &thread, &home)?[0]["completed"], true);
    chat.record_updates(
        &thread,
        handoff::updates_in(&repo, &thread, &home)?,
        "update",
    )?;
    chat.store.read(|db| {
        let restored = history(db, &thread)?;
        assert_eq!(
            restored["plan"][0],
            json!({"step":"build","status":"completed"})
        );
        let related = restored["related_workflows"].as_array().unwrap();
        assert_eq!(related.len(), 3);
        for (task, phase) in [(&first, "done"), (&second, "blocked"), (&retry, "done")] {
            assert!(
                related
                    .iter()
                    .any(|item| item["task_id"] == task["task_id"] && item["phase"] == phase)
            );
        }
        let state = Thread::root(db, &thread)?;
        assert_eq!(state.plan[0]["status"], "pending");
        let view = state.read(db, &json!({"view":"todos","thread_id":"root"}))?;
        assert_eq!(view["todos"][0]["status"], "completed");
        Ok(())
    })?;
    assert_eq!(retry["task_id"], launch(0, "build")?.1["task_id"]);
    chat.store.write(|db| {
        let mut state = Thread::root(db, &thread)?;
        state.plan[1]["status"] = json!("pending");
        state.save(db)
    })?;
    let (_, other) = launch(1, "other edit")?;
    let assert_isolated = || -> Result<()> {
        let links = links_in(&repo, &thread, &home)?;
        assert_eq!(links.len(), 2);
        assert_eq!(links[0]["task_id"], retry["task_id"]);
        assert_eq!(links[0]["retry_hold"], "unavailable");
        assert_eq!(links[0]["completed"], false);
        assert_eq!(links[1]["task_id"], other["task_id"]);
        assert!(links[1]["retry_hold"].is_null());
        Ok(())
    };
    let retry_id = string(&retry, "task_id")?;
    let key = format!("workflow_intent:{retry_id}");
    let original = rt.store.meta(&key)?;
    let mut broken = original.clone();
    broken["contract"] = json!("mismatched");
    rt.store.set_meta(&key, &broken)?;
    assert_isolated()?;
    let updates = handoff::updates_in(&repo, &thread, &home)?;
    let damaged = updates
        .iter()
        .find(|update| update["task_id"] == retry_id)
        .unwrap();
    assert_eq!(damaged["phase"], "done");
    assert!(damaged.get("todo").is_none());
    assert!(launch(0, "build").is_err());
    let request_key = string(&original, "key")?;
    let request = rt.store.meta(request_key)?;
    phase(&retry, "failed")?;
    rt.store.write(|db| {
        for name in [key.as_str(), request_key] {
            db.execute(
                "UPDATE metadata SET value=json_remove(value,'$.contract') WHERE key=?",
                [name],
            )?;
        }
        Ok(())
    })?;
    assert_isolated()?;
    assert!(launch(0, "build").is_err());
    rt.store.write(|db| {
        db.set_meta(request_key, &request)?;
        db.set_meta(&key, &original)?;
        db.execute("UPDATE tasks SET phase='waiting', data=json_set(data,'$.waiting',json_object('kind','decision')) WHERE id=?", [retry_id])?;
        Ok(())
    })?;
    assert_isolated()?;
    chat.store.write(|db| {
        let mut state = Thread::root(db, &thread)?;
        state.version += 1;
        state.plan[1]["step"] = json!("replaced");
        state.plan[0]["step"] = json!("replacement");
        state.event(
            db,
            "chat_tool",
            json!({"name":"update_plan","result":{"version":state.version,"plan":state.plan}}),
        )?;
        state.version += 1;
        state.plan[0]["step"] = json!("build");
        state.save(db)
    })?;
    assert!(links_in(&repo, &thread, &home)?.is_empty());
    let before = task_count()?;
    let stale = launch(0, "build");
    assert_eq!(task_count()?, before);
    assert!(stale.is_err());
    let fresh = read_boundary()?;
    assert_ne!(fresh, original_boundary);
    let (_, replacement) = confirm(0, "build", fresh, None)?;
    assert_eq!(
        replacement["task_id"],
        confirm(0, "build", fresh, None)?.1["task_id"]
    );
    assert_eq!(task_count()?, before + 1);
    assert_eq!(links_in(&repo, &thread, &home)?[0]["boundary"], fresh);
    Ok(())
}
