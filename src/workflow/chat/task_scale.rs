use super::*;

#[test]
#[ignore = "on-disk delegation scale probe"]
fn reopen_delegations() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let repo = home.join("project");
    let foreign = home.join("other");
    std::fs::create_dir(&repo)?;
    std::fs::create_dir(&foreign)?;
    let chat = Chat::open_in(&repo, &home)?;
    let other = Chat::open_in(&foreign, &home)?;
    let create = |chat: &Chat| {
        chat.store.write(|db| {
            let thread = Thread::create(db, &chat.repo, id())?;
            thread.save(db)?;
            Ok(thread)
        })
    };
    let root = create(&chat)?;
    let unrelated = create(&chat)?;
    let external = create(&other)?;
    let mut expected = Vec::new();
    for (count, local, remote) in [
        (100, 0, 0),
        (1000, 0, 0),
        (1000, 0, 1000),
        (1000, 2000, 1000),
    ] {
        let start = std::time::Instant::now();
        chat.store.write(|db| {
            for i in expected.len()..count {
                let spec = json!({"task":"review","title":i.to_string()});
                let status = root.delegate(&repo, db, &i.to_string(), &spec)?;
                let msg = json!({"role":"agent","from":status["thread_id"],"text":"progress","message_id":id()});
                root.event(db,"chat_message",msg)?;
                expected.push(status);
            }
            for i in 0..local {
                unrelated.delegate(&repo, db, &i.to_string(), &json!({"task":"unrelated"}))?;
            }
            Ok(())
        })?;
        if remote > 0 && local == 0 {
            other.store.write(|db| {
                for i in 0..remote {
                    external.delegate(&foreign, db, &i.to_string(), &json!({"task":"external"}))?;
                }
                Ok(())
            })?;
            assert!(
                source_history_in(&repo, &home, &external.thread_id, &external.thread_id).is_err()
            );
        }
        eprintln!("incremental setup {:?}", start.elapsed());
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let view = source_history_in(&repo, &home, &root.thread_id, &root.thread_id)?;
            eprintln!(
                "assistants={count} unrelated={local} foreign={remote} history={:?}",
                start.elapsed()
            );
            assert_eq!(view["tasks"].as_array().unwrap(), &expected);
            assert_eq!(view["messages"].as_array().unwrap().len(), count);
        }
    }
    Ok(())
}

#[test]
fn reopened_tasks_match_individual_status_for_interleaved_children() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().canonicalize()?;
    let chat = tests::setup(&repo)?;
    let (root, expected) = chat.store.write(|db| {
        let root = Thread::create(db, &repo, id())?;
        root.save(db)?;
        let delegate = |parent: &Thread, brief: &str| {
            parent.delegate(&repo, db, brief, &json!({"task":brief}))
        };
        let a = delegate(&root, "first")?;
        let b = delegate(&root, "second")?;
        let first = root.related(db, string(&a, "thread_id")?)?;
        let second = root.related(db, string(&b, "thread_id")?)?;
        let settled = delegate(&first, "settled")?;
        delegate(&second, "other branch")?;
        delegate(&first, "pending")?;
        db.execute(
            "UPDATE tasks SET phase='completed' WHERE id=?",
            [string(&settled, "task_id")?],
        )?;
        let expected = [a, b]
            .iter()
            .map(|task| calls::status(db, &root, string(task, "task_id")?))
            .collect::<Result<Vec<_>>>()?;
        // Reopen an inbox predating the indexes first as a read-only source,
        // then through the normal writable upgrade.
        db.execute_batch("DROP INDEX chat_tasks_by_source; DROP INDEX chat_pending_by_owner")?;
        Ok((root.thread_id, expected))
    })?;
    let view = chat.store.read(|db| history(db, &root))?;
    assert_eq!(view["tasks"], json!(expected));
    let upgraded = tests::setup(&repo)?;
    assert_eq!(upgraded.store.read(|db| history(db, &root))?, view);
    Ok(())
}
