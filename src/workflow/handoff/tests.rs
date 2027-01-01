use super::*;
use crate::{
    brainstorming, id,
    test_support::{assert_error, init_repo},
};
use std::path::PathBuf;
use tempfile::{TempDir, tempdir};

struct Project {
    _temp: TempDir,
    repo: PathBuf,
    home: PathBuf,
    workflow: PathBuf,
}

impl Project {
    fn new(mode: TaskMode) -> Result<Self> {
        let temp = tempdir()?;
        let root = temp.path().canonicalize()?;
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        init_repo(&repo)?;
        fs::write(
            repo.join(".loop.toml"),
            "[project]\nallowed_paths=['src/**']\n[checks.test]\nargv=['true']\n",
        )?;
        let workflow = repo.join("selected.yaml");
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/workflows")
            .join(format!("{}.yaml", mode.canonical_name()));
        fs::copy(source, &workflow)?;
        Ok(Self {
            _temp: temp,
            repo,
            home: root.join("home"),
            workflow,
        })
    }

    fn chat(&self) -> Result<String> {
        let thread = id();
        let key = crate::settings::digest(&json!(self.repo));
        Store::open_inbox(&self.home.join("chats").join(key))?.write(|db| {
            db.set_meta(
                &format!("chat_thread:{thread}"),
                &json!({"thread_id":thread, "owner":thread}),
            )
        })?;
        Ok(thread)
    }

    fn launch(&self, thread: &str, brief: &str) -> Result<Value> {
        launch_in(&self.repo, thread, brief, &self.workflow, false, &self.home)
    }

    fn updates(&self, thread: &str) -> Result<Vec<Value>> {
        updates_in(&self.repo, thread, &self.home)
    }

    fn runtime(&self) -> Result<Runtime> {
        Runtime::open_in(&self.repo, self.home.clone())
    }
}

#[test]
fn saved_copy_survives_edits_without_merging_identical_handoffs() -> Result<()> {
    let p = Project::new(TaskMode::Development)?;
    let thread = p.chat()?;
    let first = uuid::Uuid::new_v4().to_string();
    let other = uuid::Uuid::new_v4().to_string();
    let start = |key: &str| -> Result<String> {
        let (_, receipt) = launch(
            &p.repo,
            &thread,
            "same",
            SavedCopy::checked(key, &config::load(&p.workflow)?)?.at(&p.workflow),
            false,
            &p.home,
            |_| Ok(()),
        )?;
        Ok(string(&receipt, "task_id")?.to_owned())
    };
    let original = start(&first)?;
    let duplicate = start(&other)?;
    assert_ne!(original, duplicate);
    assert_eq!(start(&first)?, original);
    let legacy = p.launch(&thread, "same")?;
    assert!(p.runtime()?.workflow_status(string(&legacy, "task_id")?)?["template_id"].is_null());
    let checked = SavedCopy::checked(&first, &config::load(&p.workflow)?)?;
    let text = fs::read_to_string(&p.workflow)?;
    fs::write(
        &p.workflow,
        text.replacen("name: development", "name: renamed", 1),
    )?;
    assert_error(
        p.runtime()?
            .start_workflow_request(checked.at(&p.workflow), "same", false, "stale"),
        "Workflow changed after preflight",
    );
    let edited = start(&first)?;
    assert_ne!(original, edited);
    let rt = p.runtime()?;
    for id in [&original, &edited] {
        assert_eq!(rt.workflow_status(id)?["template_id"], first);
    }
    assert_eq!(rt.workflow_status(&duplicate)?["template_id"], other);
    rt.store.read(|db| {
        assert_eq!(
            db.get(&original)?.workflow_definition()?["name"],
            "development"
        );
        assert_eq!(db.get(&edited)?.workflow_definition()?["name"], "renamed");
        Ok(())
    })?;
    let another = Project::new(TaskMode::Development)?;
    assert!(
        Runtime::open_in(&another.repo, p.home.clone())?
            .workflow_status(&original)
            .is_err()
    );
    Ok(())
}

#[test]
fn request_replays_only_the_same_project_intent() -> Result<()> {
    let p = Project::new(TaskMode::Development)?;
    let start = |token: &str, brief: &str| {
        p.runtime()?
            .start_workflow_request(&p.workflow, brief, false, token)
    };
    let first = start("first", "same")?;
    let second = start("second", "same")?;
    assert_ne!(first.id, second.id);
    let revised = p
        .runtime()?
        .store
        .write(|db| db.revise(&second, &second.spec, None))?;
    let replay = start("second", "same")?;
    assert_eq!(second.id, replay.id);
    assert_eq!(revised.revision, replay.revision);
    assert!(start("second", "changed").is_err());
    assert!(start(" ", "same").is_err());
    let other = Project::new(TaskMode::Development)?;
    assert_ne!(
        first.id,
        other
            .runtime()?
            .start_workflow_request(&p.workflow, "same", false, "first")?
            .id
    );
    Ok(())
}

#[test]
fn plain_reads_and_bad_input_do_not_admit_a_task() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let source = id();
    let config_path = project.repo.join(".loop.toml");
    fs::remove_file(&config_path)?;
    assert!(project.updates(&source)?.is_empty());
    assert!(project.launch(&source, "Apply changes").is_err());
    assert!(!project.home.exists());
    let source = project.chat()?;
    assert!(project.launch(&source, "Apply changes").is_err());
    assert!(!project.home.join("projects").exists());
    assert!(!project.repo.join(".git/pi-loop-id").exists());
    fs::write(config_path, "[project]\nbrainstorming_only=true\n")?;
    let error = project.launch(&source, "Apply changes").unwrap_err();
    assert!(format!("{error:#}").contains("project checks"));
    fs::write(
        &project.workflow,
        "name: brainstorming\nentry: missing\nroles: {}\n",
    )?;
    assert!(project.launch(&source, "Plan").is_err());
    fs::write(
        &project.workflow,
        "name: brainstorming\nentry: host\nroles:\n  host: { prompt: Plan }\n",
    )?;
    let error = project.launch(&source, "Plan").unwrap_err();
    assert!(format!("{error:#}").contains("reviewer"));
    let rt = project.runtime()?;
    assert!(rt.store.read(|db| db.all(false))?.is_empty());
    Ok(())
}

#[test]
fn bound_preflight_confines_files_and_shares_manual_admission_without_queueing() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let rt = project.runtime()?;
    let path = &project.workflow;
    let manual = || rt.preflight_workflow(path, false);
    let bound = || rt.preflight_bound_workflow(path);
    let mut definition = config::load(path)?["definition"].take();
    definition["name"] = json!("Custom checks");
    definition["roles"]["developer"]["prompt"] = json!("role.md");
    fs::write(project.repo.join("role.md"), "Local prompt")?;
    fs::write(path, definition.to_string())?;
    let frozen = bound()?;
    assert_eq!(frozen, manual()?);
    assert_eq!(
        frozen["definition"]["roles"]["developer"]["prompt"],
        "Local prompt"
    );

    let outside = project.repo.parent().unwrap();
    fs::write(outside.join("role.md"), "Operator-selected prompt")?;
    let external = outside.join("external.yaml");
    fs::copy(path, &external)?;
    assert!(rt.preflight_bound_workflow(&external).is_err());
    let imported = rt.preflight_workflow(&external, false)?;
    assert_eq!(
        imported["definition"]["roles"]["developer"]["prompt"],
        "Operator-selected prompt"
    );
    definition["roles"]["developer"]["prompt"] = json!("../role.md");
    fs::write(path, definition.to_string())?;
    assert!(bound().is_err());
    assert_eq!(manual()?, imported);

    definition["roles"]["developer"]["prompt"] = json!("role.md");
    definition["roles"]["developer"]["hooks"]["after_agent"] = json!([{"handler":"run_checks"}]);
    fs::write(path, definition.to_string())?;
    for error in [manual().unwrap_err(), bound().unwrap_err()] {
        assert!(format!("{error:#}").contains("independent"), "{error:#}");
    }
    assert!(rt.store.read(|db| db.all(false))?.is_empty());
    Ok(())
}

#[test]
fn invalid_models_and_incomplete_delivery_never_reuse_a_previous_draft() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let rt = project.runtime()?;
    let source = project.chat()?;
    let brief = "Fix login";
    let start = || rt.start_workflow(&project.workflow, brief, false);
    let first = start()?;
    let definition = &first.data["agent_workflow"]["definition"];
    let mut self_review = definition.clone();
    self_review["name"] = json!("prototype");
    self_review["roles"]["developer"]["hooks"]["after_agent"] =
        json!([{"handler":"run_checks"},{"handler":"agent:developer"}]);
    let mut unavailable = definition.clone();
    unavailable["roles"]["developer"]["model"] = json!("unconfigured/selector");
    let mut unchecked = definition.clone();
    unchecked["roles"]["developer"]["hooks"]["after_agent"] =
        json!([{"handler":"agent:code_reviewer"}]);
    for (draft, reason) in [
        (self_review, "independent"),
        (unavailable, ".model"),
        (unchecked, "run_checks"),
    ] {
        fs::write(&project.workflow, draft.to_string())?;
        assert!(
            format!(
                "{:#}",
                rt.preflight_workflow(&project.workflow, false).unwrap_err()
            )
            .contains(reason)
        );
        assert!(format!("{:#}", start().unwrap_err()).contains(reason));
        assert!(format!("{:#}", project.launch(&source, brief).unwrap_err()).contains(reason));
    }
    fs::remove_file(&project.workflow)?;
    assert!(start().is_err());
    assert_eq!(rt.store.read(|db| db.all(false))?, vec![first]);
    Ok(())
}

#[test]
fn publication_needs_a_valid_editor_and_sync_and_keeps_its_own_root() -> Result<()> {
    let project = Project::new(TaskMode::Brainstorming)?;
    let start =
        |rt: &Runtime, required| rt.start_workflow(&project.workflow, "Choose storage", required);
    assert_error(start(&project.runtime()?, true), "github_editor.enabled");
    let path = project.repo.join(".loop.toml");
    let settings = fs::read_to_string(&path)?;
    let config = format!("{settings}\n[github_editor]\nenabled=true\n");
    fs::write(&path, &config)?;
    assert!(
        project
            .runtime()
            .err()
            .context("Incomplete editor accepted")?
            .to_string()
            .contains("github_editor.repository")
    );
    fs::write(
        &path,
        format!("{config}repository='owner/repo'\nideas_category_id='category'\n"),
    )?;
    let rt = project.runtime()?;
    let original = fs::read(&project.workflow)?;
    let mut no_sync = config::load(&project.workflow)?["definition"].take();
    no_sync["hooks"] = json!({});
    no_sync["roles"]["host"]["hooks"]
        .as_object_mut()
        .unwrap()
        .remove("after_tool");
    fs::write(&project.workflow, no_sync.to_string())?;
    assert_error(start(&rt, true), "github_sync");
    assert!(rt.store.read(|db| db.all(false))?.is_empty());
    fs::write(&project.workflow, original)?;
    let local = start(&rt, false)?;
    let publish = start(&rt, true)?;
    assert!(local.data.get("require_publication").is_none());
    assert_eq!(publish.data["require_publication"], true);
    assert_ne!(local.id, publish.id);
    assert_eq!(start(&rt, false)?, local);
    assert_eq!(start(&rt, true)?, publish);
    let workspace = rt.workspace_status(&publish)?;
    assert!(workspace.registered && workspace.exists);
    assert_eq!(workspace.root_task_id, publish.id);
    assert!(!workspace.path.starts_with(&project.repo));
    assert_ne!(workspace.path, rt.workspace_status(&local)?.path);
    fs::write(
        &path,
        format!("{config}repository='owner/other'\nideas_category_id='category'\n"),
    )?;
    assert_error(start(&rt, true), "destination changed");
    fs::write(&path, settings)?;
    assert_error(start(&rt, true), "github_editor.enabled");
    Ok(())
}

#[test]
fn required_publication_stays_bound_to_the_first_destination_across_restarts() -> Result<()> {
    for mode in [TaskMode::Development, TaskMode::Brainstorming] {
        let project = Project::new(mode)?;
        let path = project.repo.join(".loop.toml");
        let settings = fs::read_to_string(&path)?;
        let reopen = |repo: &str, category: &str| -> Result<Runtime> {
            fs::write(
                &path,
                format!(
                    "{settings}\n[github_editor]\nenabled=true\nrepository='{repo}'\nideas_category_id='{category}'\n"
                ),
            )?;
            project.runtime()
        };
        let start = |rt: &Runtime, required| {
            rt.start_workflow(&project.workflow, "Choose storage", required)
        };
        let rt = reopen("owner/repo", "category")?;
        let required = start(&rt, true)?;
        assert_eq!(required.data["require_publication"], true);
        assert_eq!(
            required.data["publication_destination"],
            json!({
                "repository":"owner/repo", "ideas_category_id":"category"
            })
        );
        let local = start(&rt, false)?;
        assert!(local.data.get("publication_destination").is_none());
        drop(rt);
        let refusal = format!(
            "Task {} requires its original GitHub Editor destination",
            required.id
        );

        for (repo, category) in [("owner/other", "category"), ("owner/repo", "other")] {
            let rt = reopen(repo, category)?;
            assert_error(start(&rt, true), &refusal);
            assert_eq!(start(&rt, false)?, local);
            assert_eq!(rt.store.get(&required.id)?, required);
            assert_eq!(rt.store.read(|db| db.all(false))?.len(), 2);
        }
        let rt = reopen("owner/repo", "category")?;
        assert_eq!(start(&rt, true)?, required);
        // Older required roots have no destination. Current settings cannot supply it.
        rt.store.write(|db| {
            db.execute(
                "UPDATE tasks SET data=json_remove(data,'$.publication_destination') WHERE id=?",
                [&required.id],
            )?;
            Ok(())
        })?;
        let historical = rt.store.get(&required.id)?;
        assert_error(start(&rt, true), &refusal);
        assert_eq!(rt.store.get(&required.id)?, historical);
        assert_eq!(rt.store.read(|db| db.all(false))?.len(), 2);
    }
    Ok(())
}

#[test]
fn a_fresh_admission_cannot_rebind_an_unbound_historical_root() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let rt = project.runtime()?;
    let start = || rt.start_workflow(&project.workflow, "Fix login", false);
    let first = start()?;
    rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.agent_workflow','$.agent_workflow_digest') WHERE id=?",
            [&first.id],
        )?;
        Ok(())
    })?;
    let historical = rt.store.get(&first.id)?;
    assert!(historical.workflow_definition().is_err());
    let current = start()?;
    assert_ne!(current.id, first.id);
    assert_eq!(current.data["agent_workflow"], first.data["agent_workflow"]);
    assert_eq!(start()?, current);
    assert_eq!(rt.store.get(&first.id)?, historical);
    Ok(())
}

#[test]
fn missing_mismatched_or_delegated_threads_cannot_register_a_project() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let thread = project.chat()?;
    let chats = chat_store(&project.home, project.repo.to_str().unwrap())?;
    assert!(project.launch(&id(), "Fix login").is_err());
    for meta in [
        json!({"thread_id":id(), "owner":thread}),
        json!({"thread_id":thread, "owner":id()}),
        json!({"thread_id":thread, "owner":thread, "task_id":id()}),
    ] {
        chats.write(|db| db.set_meta(&format!("chat_thread:{thread}"), &meta))?;
        assert!(project.launch(&thread, "Fix login").is_err());
    }
    assert!(!project.home.join("projects").exists());
    assert!(!project.repo.join(".git/pi-loop-id").exists());
    Ok(())
}

#[test]
fn launch_is_scoped_to_source_and_snapshot_and_reopens_without_config() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let (a, b) = (project.chat()?, project.chat()?);
    let brief = "Investigate the login failure";
    let first = project.launch(&a, brief)?;
    let other = project.launch(&b, brief)?;
    assert_eq!(first["thread_id"], first["task_id"]);
    assert_ne!(first["thread_id"], a);
    assert_ne!(first["task_id"], other["task_id"]);
    assert_eq!(project.launch(&a, brief)?, first);
    let rt = project.runtime()?;
    let saved = rt.store.get(string(&first, "task_id")?)?;
    let standalone = rt.start_workflow(&project.workflow, brief, false)?;
    assert_ne!(standalone.id, saved.id);
    assert!(standalone.data.get("workflow_source_thread").is_none());
    assert!(
        rt.store
            .task_events(&standalone, "workflow_handoff", 1)?
            .is_empty()
    );
    assert_eq!(
        rt.start_workflow(&project.workflow, brief, false)?,
        standalone
    );
    assert!(saved.parent_id.is_none());
    assert_eq!(saved.spec, TaskMode::Development.spec_from_text(brief)?);
    assert_eq!(saved.data["workflow_source_thread"], a);
    assert_eq!(
        saved.data["agent_workflow"],
        config::load(&project.workflow)?
    );
    assert_eq!(
        saved.data["agent_workflow_digest"],
        saved.data["agent_workflow"]["digest"]
    );
    let mut changed = saved.data["agent_workflow"]["definition"].clone();
    changed["roles"]["developer"]["prompt"] = json!("Check the login code.");
    fs::write(&project.workflow, changed.to_string())?;
    let next = project.launch(&a, brief)?;
    assert_ne!(next["task_id"], first["task_id"]);
    fs::remove_file(&project.workflow)?;
    fs::remove_file(project.repo.join(".loop.toml"))?;
    rt.store.write(|db| {
        for (phase, session) in [("plan", "planner"), ("web_research", "search")] {
            db.event(
                "pi_session",
                json!({"phase":phase, "session_id":session}),
                Some(&saved),
                None,
            )?;
        }
        Ok(())
    })?;
    let mut started = first;
    started["thread_id"] = json!("planner");
    assert_eq!(project.updates(&a)?, vec![started, next]);
    assert_eq!(project.updates(&b)?, vec![other]);
    assert_eq!(rt.store.get(&saved.id)?, saved);
    Ok(())
}

#[test]
fn copied_checkout_marker_cannot_redirect_another_projects_updates() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let source = project.chat()?;
    let initial = project.launch(&source, "Keep this project private")?;
    let other = Project::new(TaskMode::Development)?;
    assert!(updates_in(&other.repo, &source, &project.home)?.is_empty());
    fs::copy(
        project.repo.join(".git/pi-loop-id"),
        other.repo.join(".git/pi-loop-id"),
    )?;
    let error = updates_in(&other.repo, &source, &project.home).unwrap_err();
    assert!(error.to_string().contains("项目路径不匹配"));
    assert_eq!(project.updates(&source)?, vec![initial]);
    Ok(())
}

#[test]
fn only_the_bound_chat_is_read_on_demand_from_a_live_root_or_child() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let thread = id();
    let dir = project.repo.join("src");
    fs::create_dir(&dir)?;
    let key = crate::settings::digest(&json!(dir));
    let chats = Store::open_inbox(&project.home.join("chats").join(key))?;
    chats.write(|db| {
        db.set_meta(
            &format!("chat_thread:{thread}"),
            &json!({"thread_id":thread, "owner":thread}),
        )?;
        db.event(
            "chat_message",
            json!({"thread_id":thread, "role":"user", "text":"private context"}),
            None,
            None,
        )?;
        Ok(())
    })?;
    assert!(project.launch(&thread, "Fix login").is_err());
    let notice = launch_in(
        &dir,
        &thread,
        "Fix login",
        &project.workflow,
        false,
        &project.home,
    )?;
    let rt = project.runtime()?;
    let task = rt.store.get(string(&notice, "task_id")?)?;
    assert!(!serde_json::to_string(&task)?.contains("private context"));
    assert!(project.updates(&thread)?.is_empty());
    assert_eq!(updates_in(&dir, &thread, &project.home)?, vec![notice]);
    assert!(source(&rt, &task, &id()).is_err());
    let mut stale = task.clone();
    stale.data["agent_workflow"]["definition"]["entry"] = json!("implementer");
    assert!(source(&rt, &stale, &thread).is_err());
    stale = task.clone();
    stale.data["workflow_source_thread"] = json!(id());
    assert!(source(&rt, &stale, &thread).is_err());
    let history = source(&rt, &task, &thread)?;
    assert_eq!(history["messages"][0]["text"], "private context");
    assert!(!chats.directory.join("sessions").exists());
    let (active, queued) = rt.store.write(|db| {
        let run = db.start(&task)?;
        let children = [
            TaskMode::Development.spec_from_text("Read login code")?,
            TaskMode::Development.spec_from_text("Write regression tests")?,
        ];
        let parent = db.split_task(
            &task,
            &children,
            json!({"base":"base","policy":"policy","plan":"split"}),
            json!({}),
            &run,
        )?;
        Ok((
            db.get(string(&parent.data, "active_child")?)?,
            db.get(parent.data["children"][1].as_str().unwrap())?,
        ))
    })?;
    assert!(source(&rt, &task, &thread).is_err());
    assert!(source(&rt, &queued, &thread).is_err());
    assert_eq!(source(&rt, &active, &thread)?, history);
    let marker = project.repo.join(".git/pi-loop-id");
    fs::write(&marker, id())?;
    assert!(source(&rt, &active, &thread).is_err());
    fs::write(&marker, &rt.project_id)?;
    rt.store.write(|db| {
        db.execute(
            "UPDATE events SET data=json_set(data,'$.source_dir',?1)
                    WHERE task_id=?2 AND kind='workflow_handoff'",
            [project.home.to_str().unwrap(), &task.id],
        )?;
        Ok(())
    })?;
    assert!(
        launch_in(
            &dir,
            &thread,
            "Fix login",
            &project.workflow,
            false,
            &project.home
        )
        .is_err()
    );
    let error = source(&rt, &active, &thread).unwrap_err();
    assert!(error.to_string().contains("outside the project"));
    Ok(())
}

#[test]
fn decision_updates_do_not_consume_or_resurrect_requests() -> Result<()> {
    let project = Project::new(TaskMode::Development)?;
    let source = project.chat()?;
    let initial = project.launch(&source, "Choose local storage")?;
    let rt = project.runtime()?;
    let task = rt.store.get(string(&initial, "task_id")?)?;
    let run = rt.store.write(|db| db.start(&task))?;
    let questions =
        json!([{"header":"Storage", "question":"Which database?", "options":[{"label":"SQLite"}]}]);
    let request = decision::request(
        &rt,
        &task,
        &run,
        &json!({"thread_id":task.id}),
        &json!({"call_id":"choice", "session_id":"entry", "args":{"questions":questions}}),
    )?;
    let peer = id();
    let second = decision::request(
        &rt,
        &task,
        &run,
        &json!({"thread_id":peer}),
        &json!({"call_id":"other-choice", "session_id":"peer", "args":{"questions":questions}}),
    )?;
    let waiting = decision::park(&rt, &task, &run)?;
    let updates = project.updates(&source)?;
    assert_eq!(updates[0]["phase"], "waiting");
    assert_eq!(updates[0]["decision"]["questions"], questions);
    assert_eq!(updates[0]["decision"]["request_id"], request["request_id"]);
    assert!(updates[0]["result"].is_null());
    assert_eq!(project.updates(&source)?, updates);
    let requests = &updates[0]["decision"]["requests"];
    assert_eq!(requests[0]["request_id"], request["request_id"]);
    assert_eq!(requests[1]["request_id"], second["request_id"]);
    assert_eq!(requests[1]["thread_id"], peer);
    assert!(requests[1].get("session_id").is_none());
    assert_eq!(
        decision::pending(&rt, &waiting)?["requests"],
        json!([request, second])
    );
    let answer = json!([{"header":"Storage", "selected":["SQLite"]}]);
    decision::answer(&rt, &waiting, string(&request, "request_id")?, &answer)?;
    assert_eq!(
        project.updates(&source)?[0]["decision"]["request_id"],
        second["request_id"]
    );
    decision::answer(&rt, &waiting, string(&second, "request_id")?, &answer)?;
    assert!(project.updates(&source)?[0]["decision"].is_null());
    Ok(())
}

#[test]
fn delivery_uses_references_and_a_damaged_binding_is_isolated() -> Result<()> {
    let project = Project::new(TaskMode::Brainstorming)?;
    let source = project.chat()?;
    let initial = project.launch(&source, "Choose onboarding")?;
    assert_eq!(initial["entry"], "host");
    let other = project.launch(&source, "Compare options")?;
    let rt = project.runtime()?;
    let manifest = json!({"format":1, "base":"a".repeat(40), "summary":"Onboarding",
        "paths":["proposal.md"], "citations":[]});
    let docs = json!({"proposal.md":"This text stays in the archive.",
        "loop-manifest.json": manifest.to_string()});
    let digest = brainstorming::document_digest(&docs)?;
    rt.store.write(|db| {
        let task = db.get(string(&initial, "task_id")?)?;
        let prompt = json!({"id":"abcdef123456", "kind":"final", "question":"Approve?", "version":1,
            "digest":digest, "documents":docs, "optional":true});
        brainstorming::test_delivery(db, &task, &prompt)?;
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.agent_workflow') WHERE id=?",
            [string(&other, "task_id")?],
        )?;
        Ok(())
    })?;
    let updates = project.updates(&source)?;
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0]["phase"], "done");
    assert_eq!(updates[0]["decision"]["question"], "Approve?");
    assert_eq!(updates[0]["result"]["digest"], digest);
    assert_eq!(updates[0]["result"]["version"], 1);
    assert_eq!(
        updates[0]["result"]["archive"],
        json!({"status":"方案已交付，可选定稿","path":null,"version":1})
    );
    assert!(!updates[0].to_string().contains("This text stays"));
    assert_eq!(updates[1]["task_id"], other["task_id"]);
    assert!(string(&updates[1], "recovery_error")?.contains("agent_workflow"));
    assert!(updates[1]["result"].is_null());
    Ok(())
}
