use super::*;
use crate::test_support::{assert_error, local_runtime, with_tools};

// Unbound GitHub, no App credentials, and an empty token file independent of
// the host's environment. A channel can report health without external I/O.
const CONFIG: &str = "
[project]
allowed_paths=['src/**']
[pi]
binary='/usr/bin/false'
[checks.test]
argv=['true']
[github]
repository='acme/repo'
branch='main'
workflow='.github/workflows/test.yml'
required_job='test'
[github_editor]
enabled=true
repository='acme/repo'
ideas_category_id='DIC_category'
[telegram]
chat_id=1
token_file='/dev/null'
";

#[test]
fn only_selected_channels_sync_and_only_github_resumes_delivery() -> Result<()> {
    for mask in 0..8 {
        let selected = Channel::ALL
            .into_iter()
            .enumerate()
            .filter_map(|(bit, kind)| (mask & (1 << bit) != 0).then_some(kind))
            .collect::<BTreeSet<_>>();
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), CONFIG)?;
        rt.store.set_meta("github_paused_since", &json!(123))?;
        let review = rt.operations(None)?;
        let result = if selected.is_empty() {
            assert!(rt.run_operator_channels(&review, &selected).is_err());
            rt.run_local_once()?
        } else {
            rt.run_operator_channels(&review, &selected)?
        }
        .unwrap();
        assert_eq!(result["progressed"], false);
        let delivery = rt.store.meta("github_health")?;
        let publishing = rt.store.meta("github_editor_health")?;
        let bot = rt.store.meta("telegram_health")?;
        if selected.contains(&Channel::Github) {
            assert_eq!(delivery["result"]["bound"], false);
            assert!(rt.store.meta("github_paused_since")?.is_null());
        } else {
            assert!(delivery.is_null());
            assert_eq!(rt.store.meta("github_paused_since")?, 123);
        }
        if selected.contains(&Channel::GithubEditor) {
            assert_eq!(publishing["result"]["published"], 0);
        } else {
            assert!(publishing.is_null());
        }
        if selected.contains(&Channel::Telegram) {
            assert!(
                bot["error"]
                    .as_str()
                    .is_some_and(|s| s.contains("telegram.token_file"))
            );
        } else {
            assert!(bot.is_null());
        }
    }
    Ok(())
}

fn interrupted_guidance(rt: &Runtime) -> Result<crate::store::Task> {
    rt.store.write(|db| {
        let task = db.add_description("Interrupted guidance")?;
        db.start(&task)?;
        db.execute(
            "INSERT INTO telegram_work(id,bot_id,chat_id,operator_id,message_id,kind,task_id,root_id,version,node,text,state,data)
             VALUES('ask',1,1,1,1,'ask',?1,?1,?2,'plan','Check scope','running','{}')",
            rusqlite::params![task.id, task.revision],
        )?;
        Ok(task)
    })
}

fn guidance_state(rt: &Runtime) -> Result<String> {
    rt.store
        .read(|db| Ok(db.scalar("SELECT state FROM telegram_work WHERE id='ask'", [])?))
}

#[test]
fn missing_bindings_never_transfer_queue_ownership_to_an_explicit_round() -> Result<()> {
    with_tools(thread::current().name().unwrap(), &[], true, |root| {
        let rt = local_runtime(root, "[pi]\nbinary='/usr/bin/false'\n")?;
        let task = interrupted_guidance(&rt)?;
        let local = rt.run_local_once()?;
        assert_eq!(rt.run_channels_once(&BTreeSet::from([]))?, local);
        assert_eq!(rt.run_channels_once(&BTreeSet::from(Channel::ALL))?, local);
        assert_eq!(guidance_state(&rt)?, "running");
        assert_eq!(rt.store.get(&task.id)?, task);
        Ok(())
    })
}

#[test]
fn only_selected_workers_recover_interrupted_channel_work() -> Result<()> {
    // Isolate immediate lease reacquisition from forks in other tests.
    with_tools(thread::current().name().unwrap(), &[], true, |root| {
        let rt = local_runtime(root, CONFIG)?;
        let task = interrupted_guidance(&rt)?;
        crate::github_editor::workflow_sync(&rt, &task)?;
        let job = rt
            .store
            .write(|db| db.claim_next_editor_job(now()))?
            .unwrap();
        let guidance = || guidance_state(&rt);
        let editor = || rt.store.read(|db| db.get_editor_job(&job.id));
        rt.run_channels_once(&BTreeSet::from([Channel::Github]))?;
        assert_eq!(rt.store.task_events(&task, "run_interrupted", 2)?.len(), 1);
        assert_eq!(guidance()?, "running");
        assert_eq!(editor()?, job);
        assert!(rt.store.meta("github_editor_health")?.is_null());

        // Recovery is local even while actual dispatch is rate limited.
        rt.store
            .set_meta("github_editor_health", &json!({"retry_at":i64::MAX}))?;
        rt.run_channels_once(&BTreeSet::from([Channel::GithubEditor]))?;
        assert_eq!(editor()?.status, crate::store::EditorJobStatus::RetryWait);
        assert_eq!(editor()?.attempts, job.attempts);
        assert_eq!(guidance()?, "running");
        assert!(rt.store.meta("github_paused_since")?.is_i64());
        rt.run_channels_once(&BTreeSet::from([Channel::Telegram]))?;
        assert_eq!(guidance()?, "queued");
        assert_eq!(rt.store.get(&task.id)?, task);
        Ok(())
    })
}

#[test]
fn editor_and_telegram_cannot_admit_a_document_push() -> Result<()> {
    with_tools(thread::current().name().unwrap(), &[], true, |root| {
        let rt = local_runtime(root, CONFIG)?;
        rt.store
            .set_meta("github_editor_health", &json!({"retry_at":i64::MAX}))?;
        let task = rt.store.write(|db| {
            let task = db.add_topic("Document awaiting delivery")?;
            db.execute(
                "UPDATE tasks SET phase='brainstorm_publish' WHERE id=?",
                [&task.id],
            )?;
            db.get(&task.id)
        })?;
        rt.run_channels_once(&BTreeSet::from([Channel::GithubEditor, Channel::Telegram]))?;
        assert_eq!(rt.store.get(&task.id)?, task);
        assert!(rt.store.task_events(&task, "run_started", 1)?.is_empty());
        // Deliberately missing approval evidence stops this run before any Git I/O.
        rt.run_channels_once(&BTreeSet::from([Channel::Github]))?;
        assert_eq!(rt.store.task_events(&task, "run_started", 1)?.len(), 1);
        assert!(!rt.store.get(&task.id)?.terminal());
        Ok(())
    })
}

#[test]
fn pause_stop_and_stale_settings_precede_recovery_and_intake() -> Result<()> {
    for (change, expected) in [
        ("pause", "项目已暂停"),
        ("stop", "The runtime is stopping"),
        ("editor", "Operator configuration"),
        ("policy", "Operator configuration"),
    ] {
        let dir = tempfile::tempdir()?;
        let rt = local_runtime(dir.path(), CONFIG)?;
        rt.store
            .write(|db| db.start(&db.add_description("Keep this run")?))?;
        match change {
            "pause" => rt.store.set_meta("scheduler_paused", &json!(true))?,
            "stop" => rt.stop.store(true, Ordering::Release),
            "editor" => std::fs::write(
                rt.root.join(".loop.toml"),
                CONFIG.replace("DIC_category", "DIC_new"),
            )?,
            _ => std::fs::write(
                rt.root.join(".loop.toml"),
                CONFIG.replace("chat_id=1", "chat_id=2"),
            )?,
        }
        assert_error(
            rt.run_channels_once(&BTreeSet::from(Channel::ALL)),
            expected,
        );
        assert_eq!(rt.stopped(), change != "pause");
        assert_eq!(rt.store.read(|db| db.active_runs())?.len(), 1);
        for key in ["github_health", "github_editor_health", "telegram_health"] {
            assert!(rt.store.meta(key)?.is_null());
        }
    }
    Ok(())
}
