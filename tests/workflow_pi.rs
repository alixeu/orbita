//! cargo test --offline --test workflow_pi -- --ignored
//! Python hosts the scripted provider and restarts this test in an isolated HOME.
use std::{env, fs, path::Path, process::Command};

use anyhow::{Result, ensure};
use orbita::{
    Runtime, brainstorming, string,
    workflow::{
        actions, chat, config,
        library::{Role, Shelf, Tool},
    },
};
use serde_json::{Value, json};

fn save(path: &Path, value: &Value) -> Result<()> {
    fs::write(path, serde_json::to_vec(value)?)?;
    Ok(())
}

fn load(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

#[test]
#[ignore = "requires the pinned Pi in tests/offline/node_modules"]
fn real_pi() -> Result<()> {
    let Some(home) = env::var_os("PI_WORKFLOW_FIXTURE_HOME") else {
        let output = Command::new("python3")
            .args(["-IB", "tests/workflow-pi-offline.py"])
            .env("PI_WORKFLOW_TEST", env::current_exe()?)
            .status()?;
        ensure!(output.success(), "Pi fixture failed: {output}");
        return Ok(());
    };
    let home = Path::new(&home);
    let repo = &home.join("repo");
    ensure!(env::home_dir().as_deref() == Some(home) && env::current_dir()? == *repo);
    if env::var_os("PI_LIBRARY_FIXTURE").is_some() {
        return library_chat(home, repo);
    }
    // The provider observes the same thread IDs and receipts returned to callers.
    let first = home.join("first.json");
    let pending = home.join("pending.json");
    if !first.exists() {
        let native = chat::turn(
            repo,
            None,
            Some("fixture/parent"),
            Some("write and check the answer, code violet-73"),
            None,
            false,
        )?;
        assert_eq!(native["text"], "verified-42");
        assert_eq!(native["thread_id"], native["session_id"]);
        let initial = chat::turn(
            repo,
            None,
            Some("fixture/parent"),
            Some("Remember CHAT_ONLY_9047. What is 7 plus 11?"),
            None,
            true,
        )?;
        assert_ne!(native["thread_id"], initial["thread_id"]);
        assert_eq!(initial["thread_id"], initial["session_id"]);
        return save(&first, &json!({"native":native, "initial":initial}));
    }
    let first = load(&first)?;
    let initial = &first["initial"];
    let thread = string(initial, "thread_id")?;
    let turn = |message: Option<&str>, answer: Option<&Value>| {
        chat::turn(repo, Some(thread), None, message, answer, false)
    };
    if !pending.exists() {
        let native = &first["native"];
        let id = Some(string(native, "thread_id")?);
        let recall = chat::turn(repo, id, None, Some("recall the code"), None, false)?;
        assert_eq!(recall["text"], "remembered-violet");
        assert_eq!(recall["thread_id"], native["thread_id"]);
        assert_eq!(recall["session_id"], native["session_id"]);
        assert_ne!(recall["run_id"], native["run_id"]);
        let history = chat::turn(repo, id, None, None, None, false)?;
        assert_eq!(
            history["plan"],
            json!([{"step":"Check the result","status":"completed"}])
        );
        assert_eq!(history["tasks"], json!([]));
        let template = home.join("team.json");
        let prompt = home.join("counter.md");
        fs::write(&prompt, "Count each digit once. COUNTER_ONLY_086")?;
        save(
            &template,
            &json!({"name":"Numbers", "entry":"writer", "roles":{
                "writer":{"prompt":"Draft an answer. WRITER_ONLY_457"},
                "counter":{"name":"Digit counter", "description":"Check digit counts.",
                           "prompt":"./counter.md", "model":"fixture/unused"}
            }}),
        )?;
        let snapshot = config::load(&template)?;
        chat::set_team(repo, id, Some((&snapshot, &["counter".into()])))?;
        fs::remove_file(template)?;
        fs::remove_file(prompt)?;
        let second = turn(Some("Record that check and read the saved plan."), None)?;
        assert_eq!(second["text"], "Plan saved.");
        assert_eq!(second["thread_id"], thread);
        assert_ne!(second["run_id"], initial["run_id"]);
        assert_eq!(second["session_id"], initial["session_id"]);
        assert!(second["suggestion"].is_null());
        let request = turn(Some("Ask me to choose the output format."), None)?;
        assert_eq!(request["thread_id"], thread);
        assert_eq!(request["waiting"], true);
        let partial = json!({
            "request_id": request["request_id"],
            "answers": [{"header":"Details","selected":["Total","Operands"]}]
        });
        let saved = turn(None, Some(&partial))?;
        assert_eq!(saved["waiting"], true);
        assert_eq!(saved["run_id"], request["run_id"]);
        return save(&pending, &json!({"request":request,"plan":second["plan"]}));
    }
    let pending = load(&pending)?;
    let request_id = &pending["request"]["request_id"];
    let reopened = turn(None, None)?;
    assert_eq!(&reopened["request_id"], request_id);
    assert_eq!(reopened["plan"], pending["plan"]);
    assert_eq!(
        reopened["decision"]["answers"][0]["selected"],
        json!(["Operands", "Total"])
    );
    let decision = json!({
        "request_id": request_id,
        "answers": [{"header":"Output","selected":[],"other":"CSV_ONLY_322"}]
    });
    let resumed = turn(None, Some(&decision))?;
    assert_eq!(resumed["text"], "Use CSV.");
    assert_eq!(resumed["session_id"], thread);
    assert_eq!(resumed["thread_id"], thread);
    assert!(resumed.get("waiting").is_none());
    let messages = resumed["messages"].as_array().unwrap();
    let response: Value = serde_json::from_str(string(&messages[messages.len() - 2], "text")?)?;
    assert_eq!(response["answers"].as_array().unwrap().len(), 2);
    assert_eq!(response["answers"][0]["header"], "Output");
    assert_eq!(response["answers"][1]["header"], "Details");
    assert_eq!(&response["request_id"], request_id);
    let error = turn(None, Some(&decision)).unwrap_err();
    assert!(error.to_string().contains("already answered"), "{error:#}");
    assert_eq!(turn(None, None)?["run_id"], resumed["run_id"]);
    assert_eq!(resumed["tasks"], json!([]));
    for file in ["brainstorming.yaml", "development.yaml"] {
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/workflows")
                .join(file),
            repo.join(file),
        )?;
    }
    let delegated = turn(Some("Ask an assistant to count the digits in 2026."), None)?;
    save(&home.join("delegated.json"), &delegated)?;
    // The native thread must recover the selected role without the template or prompt file.
    let native = string(&first["native"], "thread_id")?;
    let counted = chat::turn(
        repo,
        Some(native),
        None,
        Some("Check with the counter."),
        None,
        false,
    )?;
    assert_eq!(counted["text"], "Count verified.");
    let history = chat::turn(repo, Some(native), None, None, None, false)?;
    assert_eq!(history["team"]["name"], "Numbers");
    assert_eq!(history["tasks"][0]["role"], "counter");
    assert_eq!(history["tasks"][0]["role_name"], "Digit counter");
    assert!(!history.to_string().contains("COUNTER_ONLY_086"));
    assert!(!home.join(".loopllm/projects").exists());
    assert!(!repo.join(".loop.toml").exists() && !repo.join(".git").exists());
    ensure!(
        Command::new("git")
            .args(["init", "-q", "--template="])
            .status()?
            .success()
    );
    // Only the disposable project gets a baseline. Both the author and its
    // researcher must see the same files in their managed worktree.
    fs::create_dir(repo.join("rules"))?;
    fs::write(
        repo.join("rules/retry.txt"),
        format!("attempts=3\n{}", "RAW_RULE_7421\n".repeat(512)),
    )?;
    fs::write(repo.join("rules/RAW_FILENAME_815"), "unrelated")?;
    for args in [
        &["add", "rules"][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "Test retry rules",
        ],
    ] {
        ensure!(Command::new("git").args(args).status()?.success());
    }
    fs::write(
        repo.join(".loop.toml"),
        "[pi]\nmodel='fixture/parent'\n[run]\nhost_work_limit=1\nstep_timeout=45\nmax_tool_calls=10\n",
    )?;
    for mode in ["wait", "async"] {
        workflow(home, repo, thread, mode, &pending["plan"])?;
    }
    let summary = chat::turn(
        repo,
        Some(native),
        None,
        Some("Check the next number and summarize."),
        None,
        false,
    )?;
    assert_eq!(summary["thread_id"], native);
    assert_eq!(summary["text"], "Six digits confirmed.");
    save(&home.join("summary.json"), &summary)
}

fn library_chat(home: &Path, repo: &Path) -> Result<()> {
    let checkpoint = home.join("invitation.json");
    let members: [String; 2] = ["reader".into(), "critic".into()];
    let invite = |view: &Value, model: Option<&str>, message: &str, recipients: &[String]| {
        let (_, stream) = chat::stream_pair();
        match stream.invite(
            repo,
            string(view, "thread_id")?,
            model,
            message,
            recipients,
            chat::InvitationContext {
                team_digest: string(&view["team"], "digest")?,
                model: view["model"].as_str(),
            },
        )? {
            chat::ChatOutcome::Completed(history) => Ok(history),
            chat::ChatOutcome::Stopped(_) => anyhow::bail!("Invitation interrupted"),
        }
    };
    if !checkpoint.exists() {
        let shelf = Shelf {
            roles: vec![
                Role {
                    id: members[0].clone(),
                    name: "Source reader".into(),
                    model: "source-fixture/reader-model".into(),
                    prompt: "Verify the source. READER_ONLY_731".into(),
                    tools: vec!["source".into()],
                    ..Role::default()
                },
                Role {
                    id: members[1].clone(),
                    name: "Independent critic".into(),
                    prompt: "Challenge the premise. CRITIC_ONLY_239".into(),
                    ..Role::default()
                },
            ],
            tools: vec![Tool {
                id: "source".into(),
                name: "Check evidence".into(),
                tool: "read".into(),
                guidance: "Read answer.py first. SOURCE_GUIDE_619".into(),
            }],
            ..Shelf::default()
        };
        let snapshot = shelf.chat_snapshot("Evidence", &members)?;
        let empty = chat::set_library_team(repo, None, &snapshot, &members)?;
        assert_eq!(empty["messages"], json!([]));
        assert_eq!(empty["tasks"], json!([]));
        assert!(
            invite(
                &empty,
                None,
                "Invalid selection",
                &[members[0].clone(), "unknown".into()]
            )
            .is_err()
        );
        let single = invite(
            &empty,
            Some("fixture/discussion"),
            "Check the saved answer.",
            &members[..1],
        )?;
        assert_eq!(single["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(single["tasks"][0]["status"], "completed", "{single}");
        return save(&checkpoint, &single);
    }
    let single = load(&checkpoint)?;
    let thread = string(&single, "thread_id")?;
    let restored = chat::source_history(repo, thread, thread)?;
    for key in ["team", "messages", "tasks", "model"] {
        assert_eq!(restored[key], single[key]);
    }
    let both = invite(
        &restored,
        None,
        "Assess the result independently.",
        &members,
    )?;
    for task in both["tasks"].as_array().unwrap() {
        let child = chat::source_history(repo, thread, string(task, "thread_id")?)?;
        let expected = match string(task, "role")? {
            "reader" => "source-fixture/reader-model",
            "critic" => "fixture/discussion",
            role => anyhow::bail!("Unexpected recipient {role}"),
        };
        assert_eq!(child["reported_model"], expected, "{task}");
    }
    save(&home.join("discussion.json"), &both)
}

fn workflow(home: &Path, repo: &Path, thread: &str, mode: &str, plan: &Value) -> Result<()> {
    let path = repo.join("brainstorming.yaml");
    let definition = if mode == "wait" {
        include_str!("fixtures/workflow-pi/codemode.yaml")
    } else {
        include_str!("fixtures/workflows/brainstorming.yaml")
    };
    fs::write(&path, definition)?;
    let mut expected = config::load(&path)?["definition"].take();
    if mode == "wait" {
        expected["roles"]["host"]["tools"] =
            json!({"read":"Inspect retry rules. HOST_GUIDE_912", "write":"", "delegate_task":""});
        expected["roles"]["reviewer"]["tools"] =
            json!({"read":"Check the proposal. REVIEW_GUIDE_555"});
        save(&path, &expected)?;
    }
    let goal = format!("Write a one-file retry policy for a lost receipt. HOST_ONLY_431_{mode}");
    let (rt, started) = chat::launch_with_admission(repo, thread, &goal, &path, false, |_| Ok(()))?;
    let id = string(&started, "task_id")?;
    assert_eq!(started["thread_id"], thread);
    assert_ne!(string(&started["workflow"], "thread_id")?, thread);
    assert_eq!(chat::launch(repo, thread, &goal, &path)?["task_id"], id);
    let store = rt.store;
    let admitted = store.get(id)?;
    let roots = || -> Result<Vec<String>> {
        let mut ids: Vec<_> = store
            .read(|db| db.all(false))?
            .into_iter()
            .filter(|task| task.parent_id.is_none())
            .map(|task| task.id)
            .collect();
        ids.sort();
        Ok(ids)
    };
    let admitted_roots = roots()?;
    assert_eq!(admitted.data["workflow_source_thread"], thread);
    let snapshot = &admitted.data["agent_workflow"];
    assert_eq!(snapshot["version"], 1);
    assert_eq!(snapshot["definition"]["entry"], "host");
    assert_eq!(snapshot["definition"], expected);
    save(
        &home.join(format!("{mode}.json")),
        &json!({"task_id":id,"roles": snapshot["definition"]["roles"]}),
    )?;
    fs::write(&path, "entry: deleted\n")?;
    for tick in 0..8 {
        let rt = Runtime::open(repo)?;
        let outcome = rt.run_local_once()?;
        let task = rt.store.get(id)?;
        let data = &task.data;
        assert_eq!(&data["agent_workflow"], snapshot);
        assert!(data["action_error"].is_null(), "{}", data["action_error"]);
        if tick == 0 {
            let analysts = &data["research_frame"]["analysts"];
            ensure!(
                analysts.as_array().is_some_and(|jobs| jobs.len() == 1),
                "{mode} first tick expected one researcher, got {analysts} in {} generation {} with {outcome:?}. Recent events: {:?}",
                task.phase,
                task.generation,
                rt.store.read(|db| db.events(Some(id), 4, None, None))?
            );
            let delegation = &analysts[0]["delegation"];
            assert_eq!(delegation["mode"], mode);
            save(&home.join(format!("{mode}-delegation.json")), delegation)?;
        }
        if task.phase == "brainstorm_plan" {
            continue;
        }
        assert_eq!(task.phase, "done", "{}", data["block"]);
        assert_eq!(data["brainstorm_review"]["status"], "verified");
        let audit = rt.store.read(|db| brainstorming::audit_view(db, &task))?;
        assert_eq!(audit["delivered"], true);
        assert_eq!(audit["approved"], false);
        assert_eq!(audit["published"], false);
        // The ending receipt cannot substitute for the owner's approval.
        assert!(
            actions::list(&rt, id)?
                .iter()
                .all(|action| action["input"] != "workflow")
        );
        save(
            &home.join(format!("{mode}-result.json")),
            &json!({"sessions":rt.store.pi_sessions(id)?,"proposal":data["brainstorm_documents"]["proposal.md"]}),
        )?;
        let turn = |message| chat::turn(repo, Some(thread), None, message, None, false);
        let history = turn(None)?;
        let updates = history["workflow_updates"].as_array().unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["task_id"], id);
        assert_eq!(updates[0]["result"]["digest"], data["brainstorm_digest"]);
        assert!(turn(None)?["workflow_updates"].is_null());
        let hooks = store.read(|db| db.events(Some(id), 100, None, Some("workflow_hook")))?;
        let offers: Vec<_> = hooks
            .iter()
            .map(|e| &e["data"])
            .filter(|data| data["receipt"]["handler"] == "offer_handoff")
            .collect();
        assert_eq!(offers.len(), 1, "{offers:?}");
        assert_eq!(offers[0]["event"], "after_workflow");
        assert_eq!(offers[0]["receipt"]["state"], "checked");
        assert_eq!(offers[0]["receipt"]["passed"], true);
        assert_eq!(roots()?, admitted_roots);
        let resumed = turn(Some("Continue the original conversation."))?;
        assert_eq!(resumed["text"], "Still here.");
        assert_eq!(&resumed["plan"], plan);
        return Ok(());
    }
    anyhow::bail!("{mode} workflow {id} did not complete")
}
