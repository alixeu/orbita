mod support;

use std::{fs, path::Path, process::Command};

use anyhow::{Context, Result, ensure};
use orbita::{
    Runtime,
    store::{Task, TaskMode},
    string,
    workflow::{self, chat, config, hooks},
};
use serde_json::{Value, json};

const BRAINSTORMING: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/workflows/brainstorming.yaml"
);
const DEVELOPMENT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/workflows/development.yaml"
);
const PROJECT: &str = "[project]\nallowed_paths=['src/**']\n[checks.local]\nargv=['/usr/bin/true']\n[pi]\nbinary='/usr/bin/false'\n";
const EDITOR: &str =
    "[github_editor]\nenabled=true\nrepository='owner/project'\nideas_category_id='DIC_local'\n";

fn isolated(test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    support::isolated("", "/usr/bin:/bin", |home| {
        let repo = home.join("project");
        fs::create_dir(&repo)?;
        test(&repo)
    })
}

fn project(repo: &Path, extra: &str) -> Result<Runtime> {
    let init = Command::new("git")
        .current_dir(repo)
        .args(["init", "-q", "--template="])
        .output()?;
    ensure!(init.status.success(), "{init:?}");
    fs::write(repo.join(".loop.toml"), format!("{PROJECT}{extra}"))?;
    Runtime::open(repo)
}

#[test]
fn validation_and_hook_preview_are_offline_even_outside_a_repository() -> Result<()> {
    isolated(|repo| {
        let frozen = config::load(Path::new(BRAINSTORMING))?;
        assert_eq!(frozen["version"], 1);
        assert!(frozen["digest"].is_string());
        let definition = config::definition(&frozen)?;
        assert_eq!(definition["entry"], "host");
        let preview =
            |role, tool| hooks::preview(definition, role, "after_tool", tool, "succeeded");
        let host = preview("host", Some("update_plan"))?;
        assert_eq!(host["status"], "succeeded");
        let steps = host["steps"].as_array().context("steps")?;
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0]["handler"], "sample");
        assert_eq!(steps[1]["handler"], "github_sync");
        assert!(
            steps
                .iter()
                .all(|item| item["matched"] == true && item["wait"] == false)
        );
        let product = preview("product", Some("update_plan"))?;
        assert_eq!(product["matched"], false);
        assert!(product["reason"].is_string());
        assert!(preview("host", None).is_err());

        let dev = config::load(Path::new(DEVELOPMENT))?;
        let after_agent =
            |status| hooks::preview(&dev["definition"], "developer", "after_agent", None, status);
        let candidate = after_agent("candidate")?;
        assert_eq!(candidate["status"], "candidate");
        let handlers: Vec<_> = candidate["steps"]
            .as_array()
            .context("candidate steps")?
            .iter()
            .map(|step| {
                assert_eq!(step["wait"], true);
                &step["handler"]
            })
            .collect();
        assert_eq!(handlers, ["sample", "run_checks", "agent:code_reviewer"]);
        assert_eq!(after_agent("cancelled")?["matched"], false);
        assert!(!Path::new(".loopllm").exists());
        assert_eq!(fs::read_dir(repo)?.count(), 0);
        Ok(())
    })
}

#[test]
fn empty_chat_needs_no_workflow_or_scheduler_project() -> Result<()> {
    isolated(|repo| {
        fs::write(repo.join("development.yaml"), "invalid workflow")?;
        let chat = chat::turn(repo, None, Some("offline"), None, None, false)?;
        let thread = string(&chat, "thread_id")?;
        assert_eq!(chat["model"], "offline");
        assert_eq!(chat["tasks"], json!([]));
        assert!(chat["run_id"].is_null());
        assert_eq!(
            chat::turn(repo, Some(thread), None, None, None, false)?["thread_id"],
            thread
        );
        assert!(!repo.join(".loop.toml").exists());
        assert!(!Path::new(".loopllm/projects").exists());
        Ok(())
    })
}

#[test]
fn preflight_and_both_launchers_use_the_entry_hooks_and_frozen_publication_contract() -> Result<()>
{
    isolated(|repo| {
        let rt = project(repo, EDITOR)?;
        let chat = chat::turn(repo, None, None, None, None, false)?;
        let thread = string(&chat, "thread_id")?;
        for (index, mode) in [TaskMode::Brainstorming, TaskMode::Development]
            .into_iter()
            .enumerate()
        {
            // Neither the legacy filename nor display name can override entry hooks.
            let name = if mode.is_development() {
                "brainstorming"
            } else {
                "development"
            };
            let file = repo.join(format!("{name}.yaml"));
            let mut steps = vec![json!({"handler":"agent:audit"})];
            if mode.is_development() {
                steps.insert(0, json!({"handler":"run_checks"}));
            }
            let definition = json!({
                "name":name, "entry":"owner",
                "hooks":{"after_workflow":[{"handler":"github_sync"}]},
                "roles":{
                    "owner":{"prompt":"Deliver","hooks":{"after_agent":steps}},
                    "audit":{"prompt":"Independently verify the candidate"}
                }
            });
            fs::write(&file, serde_json::to_vec(&definition)?)?;
            let snapshot = rt.preflight_workflow(&file, true)?;
            assert_eq!(snapshot, config::load(&file)?);
            assert_eq!(
                workflow::delivery_mode(config::definition(&snapshot)?)?,
                mode
            );
            assert_eq!(rt.store.read(|db| db.all(false))?.len(), 3 * index);

            let local = rt.start_workflow(&file, "Request", true)?;
            let launch =
                |required| chat::launch_with_publication(repo, thread, "Request", &file, required);
            let notice = launch(true)?;
            let published = rt.store.get(string(&notice, "task_id")?)?;
            let ordinary = chat::launch(repo, thread, "Request", &file)?;
            assert_eq!(notice["workflow"]["workflow"], name);
            assert_eq!(launch(true)?["task_id"], published.id);
            assert_eq!(launch(false)?["task_id"], ordinary["task_id"]);
            assert_ne!(published.id, local.id);
            assert_ne!(ordinary["task_id"], published.id);
            assert!(
                rt.store
                    .get(string(&ordinary, "task_id")?)?
                    .data
                    .get("require_publication")
                    .is_none()
            );
            assert_eq!(published.data["workflow_source_thread"], thread);
            for root in [local, published] {
                assert_eq!(root.mode, mode);
                assert_eq!(root.workflow_definition()?, &snapshot["definition"]);
                assert_eq!(root.data["agent_workflow"], snapshot);
                assert_eq!(root.data["agent_workflow_digest"], snapshot["digest"]);
                assert_eq!(root.data["require_publication"], true);
                assert_eq!(
                    root.data["publication_destination"],
                    json!({"repository":"owner/project","ideas_category_id":"DIC_local"})
                );
            }
        }
        assert_eq!(rt.store.read(|db| db.all(false))?.len(), 6);
        Ok(())
    })
}

#[test]
fn required_publication_needs_a_valid_editor_before_admission() -> Result<()> {
    isolated(|repo| {
        let rt = project(repo, "")?;
        let path = Path::new(DEVELOPMENT);
        let chat = chat::turn(repo, None, None, None, None, false)?;
        let thread = string(&chat, "thread_id")?;
        for error in [
            rt.preflight_workflow(path, true).unwrap_err(),
            rt.start_workflow(path, "Publish", true).unwrap_err(),
            chat::launch_with_publication(repo, thread, "Publish", path, true).unwrap_err(),
        ] {
            assert!(
                format!("{error:#}").contains("github_editor.enabled"),
                "{error:#}"
            );
        }
        fs::write(
            repo.join(".loop.toml"),
            format!("{PROJECT}[github_editor]\nenabled=true\n"),
        )?;
        let error = Runtime::open(repo)
            .err()
            .context("accepted incomplete editor")?;
        assert!(
            format!("{error:#}").contains("github_editor.repository"),
            "{error:#}"
        );
        assert!(rt.store.read(|db| db.all(false))?.is_empty());
        Ok(())
    })
}

#[test]
fn required_publication_rejects_missing_sync_or_changed_destination_before_admission() -> Result<()>
{
    isolated(|repo| {
        let rt = project(repo, EDITOR)?;
        let mut definition = config::load(Path::new(DEVELOPMENT))?["definition"].take();
        definition["hooks"] = json!({});
        definition["roles"]["developer"]["hooks"]
            .as_object_mut()
            .context("developer hooks")?
            .remove("after_tool");
        let file = repo.join("no-sync.json");
        fs::write(&file, serde_json::to_vec(&definition)?)?;
        let preflight = rt.preflight_workflow(&file, true).unwrap_err();
        assert!(
            format!("{preflight:#}").contains("github_sync"),
            "{preflight:#}"
        );
        let error = rt.start_workflow(&file, "Publish", true).unwrap_err();
        assert!(format!("{error:#}").contains("github_sync"), "{error:#}");
        let changed = EDITOR.replace("owner/project", "owner/other");
        fs::write(repo.join(".loop.toml"), format!("{PROJECT}{changed}"))?;
        let preflight = rt
            .preflight_workflow(Path::new(DEVELOPMENT), true)
            .unwrap_err();
        assert!(
            format!("{preflight:#}").contains("destination changed"),
            "{preflight:#}"
        );
        let error = rt
            .start_workflow(Path::new(DEVELOPMENT), "Publish", true)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("destination changed"),
            "{error:#}"
        );
        assert!(rt.store.read(|db| db.all(false))?.is_empty());
        fs::write(repo.join(".loop.toml"), format!("{PROJECT}{EDITOR}"))?;
        assert!(
            rt.start_workflow(&file, "Publish", false)?
                .data
                .get("require_publication")
                .is_none()
        );
        Ok(())
    })
}

#[test]
fn publication_requirement_is_explicit_and_survives_reuse_and_revision() -> Result<()> {
    isolated(|repo| {
        let rt = project(repo, EDITOR)?;
        for path in [DEVELOPMENT, BRAINSTORMING] {
            let start = |required| {
                rt.start_workflow(Path::new(path), "Publish this result to GitHub", required)
            };
            let local = start(false)?;
            assert!(local.data.get("require_publication").is_none());
            let publish = start(true)?;
            assert_ne!(publish.id, local.id);
            assert_eq!(publish.data["require_publication"], true);
            assert_eq!(start(false)?.id, local.id);
            assert_eq!(start(true)?.id, publish.id);
            let mut spec = publish.spec.clone();
            spec["objective"] = json!("Update requirements");
            let revised = rt
                .store
                .update(&publish.id, |db| db.revise(&publish, &spec, None))?;
            assert_eq!(revised.revision, 2);
            assert_eq!(revised.data["require_publication"], true);
            assert_eq!(
                revised.data["agent_workflow"],
                publish.data["agent_workflow"]
            );
        }
        Ok(())
    })
}

#[test]
fn chat_handoff_reuses_only_the_original_source_thread() -> Result<()> {
    isolated(|repo| {
        let rt = project(repo, "")?;
        let dev = Path::new(DEVELOPMENT);
        let launch = |thread: &str| chat::launch(repo, thread, "Request", dev);
        let first = chat::turn(repo, None, None, None, None, false)?;
        let source = string(&first, "thread_id")?;
        let handoff = launch(source)?;
        let id = string(&handoff, "task_id")?;
        assert_eq!(launch(source)?["task_id"], id);
        let second = chat::turn(repo, None, None, None, None, false)?;
        let other = launch(string(&second, "thread_id")?)?;
        assert_ne!(other["task_id"], id);
        let standalone = rt.start_workflow(dev, "Request", false)?;
        assert_ne!(standalone.id, id);
        assert_ne!(other["task_id"], standalone.id);
        assert!(standalone.data.get("workflow_source_thread").is_none());
        assert_eq!(rt.store.get(id)?.data["workflow_source_thread"], source);
        let reopened = chat::turn(repo, Some(source), None, None, None, false)?;
        assert_eq!(reopened["thread_id"], source);
        assert!(reopened["run_id"].is_null());
        let messages = reopened["messages"].as_array().context("messages")?;
        assert!(
            messages
                .iter()
                .any(|message| message["task"]["task_id"] == id)
        );
        assert!(
            messages
                .iter()
                .all(|message| message["task"]["task_id"] != other["task_id"])
        );
        Ok(())
    })
}

#[test]
fn unbound_tasks_stay_read_only_and_damaged_bindings_block_once_without_running() -> Result<()> {
    isolated(|repo| {
        let rt = project(repo, "")?;
        let tick = || rt.run_local_once()?.context("scheduler tick");
        let check = |task: Task, expect_block: bool, corrupt: fn(&mut Value)| -> Result<()> {
            assert_eq!(rt.store.read(|db| db.next())?.as_ref(), Some(&task));
            let mut damaged = task.clone();
            corrupt(&mut damaged.data);
            rt.store.write(|db| {
                assert_eq!(
                    db.execute(
                        "UPDATE tasks SET data=? WHERE id=?",
                        (&damaged.data, &task.id)
                    )?,
                    1
                );
                Ok(())
            })?;
            assert_eq!(rt.store.get(&task.id[..8])?, damaged);
            let history = || {
                rt.store
                    .read(|db| db.events(Some(&task.id), -1, None, None))
            };
            let before = history()?;
            let error = damaged.workflow_definition().unwrap_err();
            assert!(format!("{error:#}").contains("agent_workflow"), "{error:#}");
            assert!(rt.recovery_check(&task.id).is_err());
            assert!(rt.store.write(|db| db.start(&task)).is_err());
            assert!(rt.store.write(|db| db.start(&damaged)).is_err());
            assert!(
                rt.store
                    .write(|db| db.revise(&damaged, &task.spec, None))
                    .is_err()
            );
            assert!(rt.store.read(|db| db.next())?.is_none());
            assert_eq!(history()?, before);
            assert_eq!(tick()?["progressed"], expect_block);
            let current = rt.store.get(&task.id)?;
            let after = history()?;
            if expect_block {
                assert_eq!(current.phase, "blocked");
                let block = &current.data["block"];
                assert_eq!(block["reason"], "workflow_recovery");
                assert_eq!(block["resume"], damaged.phase);
                assert!(string(block, "message")?.contains("agent_workflow"));
                for key in [
                    "agent_workflow",
                    "agent_workflow_digest",
                    "workflow_source_thread",
                ] {
                    assert_eq!(current.data.get(key), damaged.data.get(key));
                }
                assert_eq!(after.len(), before.len() + 1);
                assert_eq!(after[0]["kind"], "workflow_recovery");
                assert!(after[0]["run_id"].is_null());
                assert_eq!(after[1..], before);
                assert!(rt.store.write(|db| db.retry(&current)).is_err());
            } else {
                assert_eq!(current, damaged);
                assert_eq!(after, before);
            }
            assert!(rt.recovery_check(&task.id).is_err());
            assert_eq!(tick()?["progressed"], false);
            assert_eq!(rt.store.get(&task.id)?, current);
            assert_eq!(history()?, after);
            assert!(rt.store.pi_sessions(&task.id)?.is_empty());
            let runs: i64 = rt.store.read(|db| {
                Ok(db.query_row(
                    "SELECT count(*) FROM runs WHERE task_id=?",
                    [&task.id],
                    |row| row.get(0),
                )?)
            })?;
            assert_eq!(runs, 0);
            Ok(())
        };
        let start = |path: &str| rt.start_workflow(Path::new(path), "Same request", false);
        check(start(BRAINSTORMING)?, true, |data| {
            data.as_object_mut().unwrap().remove("agent_workflow");
        })?;
        let remove_snapshot_and_digest = |data: &mut Value| {
            let fields = data.as_object_mut().unwrap();
            fields.remove("agent_workflow");
            fields.remove("agent_workflow_digest");
        };
        check(start(DEVELOPMENT)?, false, remove_snapshot_and_digest)?;
        check(start(DEVELOPMENT)?, true, |data| {
            data["agent_workflow"]["definition"]["roles"]["developer"]["prompt"] = json!("Altered");
        })?;
        let chat = chat::turn(repo, None, None, None, None, false)?;
        let handoff = chat::launch(
            repo,
            string(&chat, "thread_id")?,
            "Same request",
            Path::new(DEVELOPMENT),
        )?;
        let from_chat = rt.store.get(string(&handoff, "task_id")?)?;
        assert_eq!(from_chat.data["workflow_source_thread"], chat["thread_id"]);
        check(from_chat, true, remove_snapshot_and_digest)?;
        assert!(rt.store.get("unknown").is_err());
        Ok(())
    })
}

#[test]
fn local_tick_quarantines_damage_without_syncing_or_requeuing_telegram() -> Result<()> {
    isolated(|repo| {
        // A missing token file prevents any network request even in the control run.
        let rt = project(
            repo,
            "[telegram]\nchat_id=84\ntoken_file='~/missing-test-token'\n",
        )?;
        let task = rt.start_workflow(Path::new(DEVELOPMENT), "Check local recovery", false)?;
        rt.store.write(|db| {
            db.execute("UPDATE tasks SET data=json_remove(data,'$.agent_workflow') WHERE id=?", [&task.id])?;
            db.execute(
                "INSERT INTO telegram_work(id,bot_id,chat_id,operator_id,message_id,kind,task_id,root_id,version,node,text,state,data)
                 VALUES ('question',1,84,84,1,'btw',?1,?1,1,'plan','Status?','running','{}'),
                        ('guidance',1,84,84,2,'ask',?1,?1,1,'plan','Check tests','queued','{}')",
                [&task.id],
            )?;
            db.set_meta("scheduler_paused", &json!(true))
        })?;
        let pending = || {
            rt.store.read(|db| {
                Ok(db.query_row(
                    "SELECT json_group_object(id, json_array(state, data)) FROM telegram_work",
                    [],
                    |row| row.get::<_, Value>(0),
                )?)
            })
        };
        let before = pending()?;
        let damaged = rt.store.get(&task.id)?;
        assert!(rt.run_local_once().is_err());
        assert_eq!(rt.store.get(&task.id)?, damaged);
        rt.store
            .write(|db| db.set_meta("scheduler_paused", &json!(false)))?;
        assert_eq!(
            rt.run_local_once()?.context("local tick")?["progressed"],
            true
        );
        let blocked = rt.store.get(&task.id)?;
        assert_eq!(blocked.phase, "blocked");
        assert_eq!(blocked.data["block"]["reason"], "workflow_recovery");
        assert_eq!(
            rt.run_local_once()?.context("idle tick")?["progressed"],
            false
        );
        assert_eq!(rt.store.get(&task.id)?, blocked);
        assert_eq!(pending()?, before);
        assert!(rt.store.meta("telegram_health")?.is_null());
        assert!(
            rt.store
                .read(|db| db.events(None, -1, None, Some("telegram_sync_unavailable")))?
                .is_empty()
        );

        // Selecting Telegram retries sync and recovers interrupted jobs.
        rt.run_channels_once(&[orbita::Channel::Telegram].into())?;
        assert!(string(&rt.store.meta("telegram_health")?, "error")?.contains("token_file"));
        assert_eq!(pending()?["question"][0], "queued");
        Ok(())
    })
}

#[test]
fn brainstorming_binds_local_delivery_and_rejects_development_semantics() -> Result<()> {
    isolated(|repo| {
        let rt = project(repo, "")?;
        let path = Path::new(BRAINSTORMING);
        let snapshot = config::load(path)?;
        assert!(
            workflow::validate_for_task(&snapshot, TaskMode::Development, &rt.settings).is_err()
        );
        let topic = rt.start_workflow(path, "Topic", false)?;
        assert_eq!(topic.mode, TaskMode::Brainstorming);
        assert_eq!(topic.data["brainstorm_channel"], "local");
        assert_eq!(topic.workflow_definition()?["entry"], "host");
        assert_eq!(topic.data["agent_workflow"], snapshot);
        assert_eq!(topic.data["agent_workflow_digest"], snapshot["digest"]);
        Ok(())
    })
}
