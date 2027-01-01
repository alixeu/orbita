//! Offline Pi substitute at the transport boundary only. The SQL store,
//! transactions, delegation, history and answer routing all run normally.
use super::*;
use anyhow::bail;
use std::fs;

pub(super) fn setup(repo: &Path) -> Result<Chat> {
    let store = Store::open_inbox(&repo.canonicalize()?.join("state"))?;
    private_directory(&store.directory.join("sessions"))?;
    Ok(Chat {
        repo: repo.to_owned(),
        home: repo.to_owned(),
        store,
        invoke: fake,
    })
}

fn fake(
    _: &Path,
    recording: rpc::Session<'_>,
    model: Option<&str>,
    prompt: &str,
    schemas: &[Value],
    on_call: &mut dyn FnMut(&Value) -> Result<Value>,
    checkpoint: &mut dyn FnMut(bool) -> Result<()>,
) -> Result<Value> {
    checkpoint(false)?;
    checkpoint(true)?;
    assert_eq!(schemas.len(), 9);
    let mut call = |name: &str, args: Value, key: &str| {
        on_call(&json!({"name":name,"args":args,"call_id":key}))
    };
    let file = recording.file;
    let session = file.file_stem().unwrap().to_str().unwrap();
    assert_eq!(recording.expected_id, Some(session));
    let contents = fs::read_to_string(file)?;
    let header: Value = serde_json::from_str(contents.lines().next().unwrap())?;
    assert_eq!(header["id"], session);
    let result = match prompt {
        "/workflow 启动测试" => "收到中文原文",
        "甲" | "乙" => {
            assert_eq!(model, Some(prompt));
            prompt
        }
        "first" => {
            assert_eq!(contents.lines().count(), 1);
            use std::io::Write;
            writeln!(fs::OpenOptions::new().append(true).open(file)?, "first")?;
            let info = call("orchestrator_capabilities", json!({}), "caps")?;
            assert_eq!(info["roles"], json!([]));
            assert_eq!(info["thread_id"], session);
            assert!(crate::array_items(&info["tools"]).any(|name| name == "delegate_task"));
            "first response"
        }
        "next" => {
            assert_eq!(contents.lines().nth(1), Some("first"));
            assert_eq!(model, Some("local/fake"));
            "next response"
        }
        _ if prompt == "ask" || prompt.contains("ask again") => {
            let plan = json!({"plan":[{"step":"test","status":"in_progress"}]});
            for key in ["plan", "plan", "unchanged"] {
                assert_eq!(call("update_plan", plan.clone(), key)?["version"], 1);
            }
            assert!(call("update_plan", json!({"plan":[]}), "plan")?["error"].is_string());
            let invalid = json!({"plan":[plan["plan"][0],plan["plan"][0]]});
            assert!(call("update_plan", invalid, "invalid")?["error"].is_string());
            let questions = json!({"questions":[
                {"header":"database","question":"Database?","multiSelect":false,"options":[{"label":"SQLite"}]},
                {"header":"features","question":"Choose","multiSelect":true,"options":[{"label":"local"},{"label":"cloud"}]}
            ]});
            let pending = call("request_decision", questions.clone(), "ask")?;
            assert_eq!(pending["answers"], json!([]), "{pending}");
            assert_eq!(pending, call("request_decision", questions, "ask")?);
            return Ok(pending);
        }
        "pick expert" => {
            assert!(recording.member.is_none());
            let info = call("orchestrator_capabilities", json!({}), "who")?;
            assert_eq!(
                info["roles"],
                json!([{"id":"expert","name":"Reviewer","description":"Review drafts"}])
            );
            for role in [json!("other"), json!(""), Value::Null] {
                assert!(
                    call(
                        "delegate_task",
                        json!({"role":role,"task":"invalid"}),
                        "invalid"
                    )?["error"]
                        .is_string()
                );
            }
            for field in ["model", "prompt"] {
                let args = json!({"role":"expert","task":"invalid",(field):"injected"});
                assert!(call("delegate_task", args, "invalid")?["error"].is_string());
            }
            let task = call(
                "delegate_task",
                json!({"role":"expert","task":"inspect","mode":"wait"}),
                "inspect",
            )?;
            assert_eq!(task["role"], "expert");
            assert_eq!(task["result"]["text"], "reviewed");
            assert!(!task.to_string().contains("PRIVATE"));
            "done"
        }
        "inspect" => {
            assert_eq!(recording.member.unwrap().prompt, "PRIVATE original");
            assert_eq!(
                call("orchestrator_capabilities", json!({}), "who")?["roles"],
                json!([])
            );
            assert!(
                call(
                    "delegate_task",
                    json!({"role":"expert","task":"invalid"}),
                    "spoof"
                )?["error"]
                    .is_string()
            );
            let general = call(
                "delegate_task",
                json!({"task":"nested","mode":"wait"}),
                "general",
            )?;
            assert_eq!(general["status"], "completed");
            assert!(general.get("role").is_none());
            "reviewed"
        }
        "capabilities after clear" => {
            let info = call("orchestrator_capabilities", json!({}), "who")?;
            assert_eq!(info["roles"], json!([]));
            assert!(
                call("orchestrator_capabilities", json!({"other":true}), "who")?["error"]
                    .is_string()
            );
            let replay = call(
                "delegate_task",
                json!({"role":"expert","task":"inspect","mode":"wait"}),
                "inspect",
            )?;
            assert_eq!(replay["result"]["text"], "reviewed");
            "unchanged"
        }
        "follow up" => {
            let info = call("orchestrator_capabilities", json!({}), "who")?;
            assert_eq!(info["roles"][0]["name"], "Editor");
            let list = call("thread_list", json!({"role":"expert"}), "by-role")?;
            let rows = list["threads"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["role"], "expert");
            let sent = call(
                "thread_send",
                json!({"to":rows[0]["thread_id"],"message":"inspect again"}),
                "again",
            )?;
            assert_eq!(sent["delivery"], "queued");
            "sent"
        }
        _ if prompt.contains("inspect again") => {
            assert_eq!(recording.member.unwrap().prompt, "PRIVATE original");
            "still original"
        }
        _ if prompt.contains("still original") => "confirmed",
        "private parent request" => {
            assert!(
                call(
                    "delegate_task",
                    json!({"task":"wrong","role":"host"}),
                    "wrong"
                )?["error"]
                    .is_string()
            );
            for (id, title) in [" ", "two\nlines", "split\u{2028}line", &"x".repeat(81)]
                .into_iter()
                .enumerate()
            {
                let invalid = json!({"task":"check","title":title});
                assert!(
                    call("delegate_task", invalid, &format!("invalid-{id}"))?["error"].is_string()
                );
            }
            let args = json!({"task":"check","title":"Independent check"});
            let task = call("delegate_task", args.clone(), "delegate")?;
            assert_eq!(task["status"], "pending");
            assert_eq!(task["title"], args["title"]);
            assert_eq!(task, call("delegate_task", args, "delegate")?);
            assert!(
                call("task_status", json!({"task_id":task["task_id"]}), "status")?["parent_id"]
                    .is_null()
            );
            "delegated"
        }
        "check" => {
            assert_eq!(contents.lines().count(), 1);
            let parent = call(
                "thread_read",
                json!({"thread_id":"parent","view":"messages","limit":1}),
                "read",
            )?;
            assert_ne!(parent["thread_id"], session);
            assert_eq!(parent["messages"][0]["text"], "private parent request");
            let list = call("thread_list", json!({"query":"private"}), "list")?;
            assert_eq!(list["threads"][0]["thread_id"], parent["thread_id"]);
            assert_eq!(
                call(
                    "thread_send",
                    json!({"to":"parent","message":"verified"}),
                    "report"
                )?["delivery"],
                "queued"
            );
            "verified"
        }
        "ask child" | "ask expert" | "reopen" => {
            let mut args = json!({"task":"ask","mode":"wait"});
            if prompt == "ask expert" {
                args["role"] = json!("expert");
            }
            let task = call("delegate_task", args, "ask-child")?;
            assert_eq!(task["status"], "waiting");
            if prompt == "reopen" {
                let args = json!({"to":task["thread_id"],"message":"ask again"});
                assert_eq!(call("thread_send", args, "reopen")?["delivery"], "queued");
            }
            "waiting for child"
        }
        "wait" => {
            let task = call(
                "delegate_task",
                json!({"task":"next level","mode":"wait"}),
                "wait",
            )?;
            assert_eq!(task["status"], "completed");
            assert_eq!(task["result"]["text"], "nested");
            let view = call(
                "thread_read",
                json!({"thread_id":task["thread_id"],"view":"result"}),
                "result",
            )?;
            assert_eq!(view["result"], task["result"]);
            "all done"
        }
        "retry failed parent" => {
            let task = call(
                "delegate_task",
                json!({"task":"fail once","mode":"wait"}),
                "worker",
            )?;
            assert_eq!(task["status"], "failed");
            let args = json!({"to":task["thread_id"],"message":"retry nested"});
            assert_eq!(call("thread_send", args, "retry")?["delivery"], "queued");
            "retrying"
        }
        "fail once" => {
            let prior = call("thread_list", json!({}), "nested")?;
            assert!(prior["threads"].is_array());
            bail!("failed before delegation");
        }
        _ if prompt.contains("retry nested") => {
            let args = json!({"task":"nested","mode":"wait"});
            let task = call("delegate_task", args.clone(), "nested")?;
            assert_eq!(task["status"], "completed");
            assert_eq!(call("delegate_task", args, "nested")?, task);
            let conflict = call("thread_list", json!({}), "nested")?;
            assert!(string(&conflict, "error")?.contains("Conflicting replay"));
            "retried"
        }
        _ if prompt.contains("retried") => "done",
        "next level" => {
            let task = call(
                "delegate_task",
                json!({"task":"nested","mode":"wait"}),
                "nested",
            )?;
            assert!(task["parent_id"].is_string());
            "nested"
        }
        "取消孙任务" => {
            let task = call(
                "delegate_task",
                json!({"task":"ask nested","mode":"wait"}),
                "task",
            )?;
            let leaf = &task["children"][0];
            let args = json!({"task_id":leaf,"reason":"撤销"});
            let receipt = call("task_cancel", args.clone(), "cancel")?;
            assert_eq!(receipt["cancelled"], json!([leaf]));
            assert_eq!(receipt, call("task_cancel", args.clone(), "cancel")?);
            assert_eq!(call("task_cancel", args, "repeat")?["cancelled"], json!([]));
            "pending"
        }
        _ if prompt.contains("撤销") => {
            assert_eq!(prompt.matches("cancelled").count(), 1);
            "parent resumed"
        }
        _ if prompt.contains("parent resumed") => "done",
        "cancel" => {
            let task = call(
                "delegate_task",
                json!({"task":"ask nested","mode":"wait"}),
                "task",
            )?;
            assert_eq!(task["status"], "waiting");
            let cancellation = json!({"task_id":task["task_id"],"reason":"changed scope"});
            let receipt = call("task_cancel", cancellation.clone(), "cancel")?;
            assert_eq!(receipt["status"], "cancelled");
            assert_eq!(crate::array_items(&receipt["cancelled"]).len(), 2);
            assert_eq!(receipt, call("task_cancel", cancellation, "cancel")?);
            "stopped"
        }
        "ask nested" => {
            let task = call(
                "delegate_task",
                json!({"task":"ask","mode":"wait"}),
                "grandchild",
            )?;
            assert_eq!(task["status"], "waiting");
            "waiting"
        }
        "nested" => "nested",
        "error" => bail!("Pi offline"),
        _ if prompt.contains("completed") && prompt.contains("verified") => "integrated",
        _ if prompt.contains("completed") && prompt.contains("chosen") => "integrated answer",
        _ if prompt.contains("SQLite") && prompt.contains("backup") => "chosen",
        _ => bail!("Unexpected prompt: {prompt}"),
    };
    Ok(
        json!({"text":result,"model":"local/fake","thinking":"low","session_id":session,"usage":{"calls":1}}),
    )
}

pub(super) fn start(chat: &Chat) -> Result<String> {
    Ok(string(&chat.turn(None, None, None, None, false)?, "thread_id")?.into())
}

fn invitation_fixture(
    _: &Path,
    session: rpc::Session<'_>,
    model: Option<&str>,
    prompt: &str,
    schemas: &[Value],
    call: &mut dyn FnMut(&Value) -> Result<Value>,
    checkpoint: &mut dyn FnMut(bool) -> Result<()>,
) -> Result<Value> {
    let member = session.member.context("Unexpected root invocation")?;
    assert!(member.direct);
    if member.id == "first" {
        assert_eq!(model, Some("fixture/role"));
        assert_eq!(member.thinking.as_deref(), Some("low"));
        assert_eq!(member.tools.as_ref().unwrap()["read"], "private guidance");
    } else {
        assert_eq!(model, Some("fixture/chat"));
        assert_eq!(member.tools, Some(json!({})));
    }
    if prompt == "startup failure" {
        bail!("unavailable model");
    }
    checkpoint(true)?;
    let caps = call(&json!({"call_id":"caps","name":"orchestrator_capabilities","args":{}}))?;
    assert!(caps["delegation"].is_null());
    assert!(crate::array_items(&caps["tools"]).any(|n| n == "codemode"));
    assert_eq!(
        crate::array_items(&caps["tools"]).any(|n| n == "read"),
        member.id == "first"
    );
    assert!(!crate::array_items(&caps["tools"]).any(|n| n == "bash"));
    for name in [
        "delegate_task",
        "thread_read",
        "thread_send",
        "task_status",
        "task_cancel",
        "thread_list",
    ] {
        assert!(!schemas.iter().any(|s| s["name"] == name));
        assert!(!crate::array_items(&caps["tools"]).any(|n| n == name));
        let denial = call(
            &json!({"call_id":name,"parentToolCallId":"script","name":name,"args":{"task":"injected"}}),
        )?;
        assert!(denial["error"].is_string());
    }
    if prompt == "question" {
        return call(
            &json!({"call_id":"ask","name":"request_decision","args":{"questions":[
                {"header":"database","question":"Database?","multiSelect":false,"options":[{"label":"SQLite"}]}
            ]}}),
        );
    }
    if prompt != "  原文\n" {
        let answer: Value = serde_json::from_str(prompt)?;
        assert_eq!(answer["answers"][0]["selected"][0], "SQLite");
    }
    Ok(json!({"text":member.name,"model":model,"session_id":session.expected_id}))
}

fn invitation_chat(repo: &Path) -> Result<(Chat, String, String)> {
    let mut chat = setup(repo)?;
    chat.invoke = invitation_fixture;
    let snapshot = crate::workflow::config::inline(Path::new("roles.json"), &json!({
        "name":"Group","entry":"first","roles":{
            "first":{"name":"One","prompt":"private instructions","model":"fixture/role","thinking":"low","tools":{"read":"private guidance","delegate_task":""}},
            "second":{"name":"Two","prompt":"independent","tools":{}},
            "other":{"prompt":"unselected","tools":{}}
        }
    }).to_string())?;
    let selected = ["first".into(), "second".into()];
    let team = Team::select(&snapshot, &selected, Some(repo))?;
    let initial = chat.save_team(None, Some(team))?;
    assert_eq!(initial["team"]["library"], true);
    assert_eq!(initial["tasks"], json!([]));
    let owner = string(&initial, "thread_id")?.to_owned();
    Ok((chat, owner, string(&initial["team"], "digest")?.to_owned()))
}

#[test]
fn library_team_freezes_project_aliases_without_advertising_them_to_agents() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path();
    let settings = repo.join(".loop.toml");
    let snapshot = crate::workflow::config::inline(Path::new("team.json"),&json!({
        "name":"Group","entry":"first","roles":{
            "first":{"name":"One","prompt":"private","model":"review","tools":{"read":"private guidance"}},
            "second":{"prompt":"private","model":"review","thinking":"off","tools":{"edit":"private edit guidance"}},
            "third":{"prompt":"private","tools":{}}
        }
    }).to_string())?;
    let ids = ["first".into(), "second".into(), "third".into()];
    let select = || Team::select(&snapshot, &ids, Some(repo));
    assert!(select().is_err());
    fs::write(&settings, "[pi.agents.review]\nmodel='incomplete'\n")?;
    assert!(select().is_err());
    fs::write(
        &settings,
        "[pi]\nthinking='low'\n[pi.agents.review]\nmodel='fixture/role'\n",
    )?;
    let team = select()?;
    assert_eq!(team.roster()[0], json!({"id":"first","name":"One"}));
    let initial = setup(repo)?.save_team(None, Some(team))?;
    let roles = &initial["team"]["roles"];
    assert_eq!(
        roles[0],
        json!({"id":"first","name":"One","model":"fixture/role","thinking":"low","access":"read_only"})
    );
    assert_eq!(roles[1]["thinking"], "off");
    assert_eq!(roles[1]["access"], "write");
    assert_eq!(
        roles[2],
        json!({"id":"third","name":"third","access":"reply"})
    );
    assert!(!roles.to_string().contains("private"));
    fs::write(
        &settings,
        "[pi.agents.review]\nmodel='fixture/changed'\nthinking='high'\n",
    )?;
    let digest = string(&initial["team"], "digest")?;
    assert_ne!(select()?.digest, digest);
    let mut reopened = setup(repo)?;
    reopened.invoke = invitation_fixture;
    let view = reopened.invite(
        string(&initial, "thread_id")?,
        None,
        "  原文\n",
        &ids[..1],
        InvitationContext {
            team_digest: digest,
            model: None,
        },
        None,
    )?;
    assert_eq!(view["team"], initial["team"]);
    assert_eq!(view["tasks"][0]["status"], "completed");
    Ok(())
}

#[test]
fn invitations_are_independent_attributed_and_never_wake_the_root() -> Result<()> {
    let temp = tempfile::tempdir()?;
    fs::write(temp.path().join(".loop.toml"), "[run]\nhost_work_limit=1\n")?;
    let (chat, owner, digest) = invitation_chat(temp.path())?;
    for ids in [
        vec![],
        vec!["first".into(), "other".into()],
        vec!["first".into(), "first".into()],
    ] {
        assert!(
            chat.invite(
                &owner,
                None,
                "invalid",
                &ids,
                InvitationContext {
                    team_digest: &digest,
                    model: None
                },
                None
            )
            .is_err()
        );
    }
    let recipients = ["second".into(), "first".into()];
    let result = chat.invite(
        &owner,
        Some("fixture/chat"),
        "  原文\n",
        &recipients,
        InvitationContext {
            team_digest: &digest,
            model: None,
        },
        None,
    )?;
    assert_eq!(result["tasks"].as_array().unwrap().len(), 2);
    let messages = result["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["recipients"], json!(recipients));
    assert_eq!(messages[0]["recipient_names"], json!(["Two", "One"]));
    for (i, name) in ["Two", "One"].iter().enumerate() {
        let m = &messages[i + 1];
        assert_eq!(m["role"], "agent");
        assert_eq!(m["text"], *name);
        assert_eq!(m["task"]["role_name"], *name);
        assert_eq!(m["task"]["direct"], true);
        assert_eq!(m["task"]["source_message"], messages[0]["message_id"]);
        assert_eq!(m["task"]["task_id"], result["tasks"][i]["task_id"]);
        assert_eq!(m["from"], result["tasks"][i]["thread_id"]);
    }
    assert!(!result.to_string().contains("private"));
    assert_eq!(
        setup(temp.path())?.turn(Some(&owner), None, None, None, false)?,
        result
    );
    let child = string(&result["tasks"][0], "thread_id")?;
    chat.store.write(|db| {
        let key = format!("chat_thread:{child}");
        let mut state = db.meta(&key)?;
        state["member"]["tools"] = json!({"bash":""});
        db.set_meta(&key, &state)
    })?;
    assert!(chat.store.read(|db| history(db, &owner)).is_err());
    Ok(())
}

#[test]
fn parallel_invitation_persists_fast_reply_while_first_is_running() -> Result<()> {
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir()?;
    fs::write(temp.path().join(".loop.toml"), "[run]\nhost_work_limit=2\n")?;
    let (mut chat, owner, digest) = invitation_chat(temp.path())?;
    chat.invoke = |repo, session, _, _, _, _, ack| {
        ack(true)?;
        let member = session.member.unwrap();
        if member.id == "first" {
            let reader = setup(repo)?;
            let started = Instant::now();
            loop {
                let view = reader.store.read(|db| {
                    let state = Thread::load(db, session.expected_id.unwrap())?;
                    history(db, &state.owner)
                })?;
                if view["tasks"][1]["status"] == "completed" {
                    assert_eq!(view["tasks"][0]["status"], "running");
                    assert_eq!(view["messages"][1]["text"], "Two");
                    break;
                }
                ensure!(
                    started.elapsed() < Duration::from_secs(3),
                    "Fast reply was blocked."
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(json!({"text":member.name}))
    };
    let view = chat.invite(
        &owner,
        None,
        "parallel",
        &["first".into(), "second".into()],
        InvitationContext {
            team_digest: &digest,
            model: None,
        },
        None,
    )?;
    assert_eq!(view["tasks"][0]["status"], "completed", "{view}");
    for (reply, task) in [(1, 1), (2, 0)] {
        let message = &view["messages"][reply];
        assert_eq!(message["task"]["task_id"], view["tasks"][task]["task_id"]);
        assert_eq!(message["from"], view["tasks"][task]["thread_id"]);
        assert_eq!(
            message["task"]["source_message"],
            view["messages"][0]["message_id"]
        );
    }
    assert_eq!(view["messages"][2]["text"], "One");
    assert_eq!(
        view,
        setup(temp.path())?.turn(Some(&owner), None, None, None, false)?
    );
    Ok(())
}

#[test]
fn invitation_decisions_resume_once_and_failures_leave_no_pending_work() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (chat, owner, digest) = invitation_chat(temp.path())?;
    let recipients = ["first".into()];
    let pending = chat.invite(
        &owner,
        None,
        "question",
        &recipients,
        InvitationContext {
            team_digest: &digest,
            model: None,
        },
        None,
    )?;
    assert_eq!(pending["waiting"], true);
    assert!(
        chat.invite(
            &owner,
            None,
            "new",
            &recipients,
            InvitationContext {
                team_digest: &digest,
                model: None
            },
            None
        )
        .is_err()
    );
    let mut chat = setup(temp.path())?;
    chat.invoke = invitation_fixture;
    let answer = json!({"request_id":pending["request_id"],"answers":[{"header":"database","selected":["SQLite"]}]});
    let done = chat.turn(Some(&owner), None, None, Some(&answer), false)?;
    assert_eq!(done["messages"][1]["text"], "One");
    assert!(
        chat.turn(Some(&owner), None, None, Some(&answer), false)
            .is_err()
    );
    let failed = chat.invite(
        &owner,
        None,
        "startup failure",
        &recipients,
        InvitationContext {
            team_digest: &digest,
            model: None,
        },
        None,
    )?;
    assert_eq!(failed["messages"][3]["task"]["status"], "failed");
    assert_eq!(chat.turn(Some(&owner), None, None, None, false)?, failed);
    let sessions = || {
        chat.store.read(|db| -> Result<i64> {
            Ok(db.scalar("SELECT count(*) FROM events WHERE kind='pi_session'", [])?)
        })
    };
    let before = sessions()?;
    let (control, stream) = stream_pair();
    control.stop();
    let err = chat
        .invite(
            &owner,
            None,
            "stop",
            &["first".into(), "second".into()],
            InvitationContext {
                team_digest: &digest,
                model: None,
            },
            Some(stream),
        )
        .unwrap_err();
    assert_eq!(err.root_cause().to_string(), "Execution was interrupted.");
    let stopped = chat.turn(Some(&owner), None, None, None, false)?;
    for i in [2, 3] {
        assert_eq!(stopped["tasks"][i]["status"], "cancelled");
    }
    assert_eq!(sessions()?, before);
    for i in [5, 6] {
        assert_eq!(stopped["messages"][i]["task"]["status"], "cancelled");
    }
    chat.set_team(Some(&owner), None)?;
    Ok(())
}

#[test]
fn stale_root_model_blocks_only_invitations_that_inherit_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (chat, owner, digest) = invitation_chat(temp.path())?;
    let other = setup(temp.path())?;
    let previous = chat.turn(Some(&owner), Some("fixture/old"), None, None, false)?;
    let refreshed = other.turn(Some(&owner), Some("fixture/chat"), None, None, false)?;
    let recipients = ["first".into(), "second".into()];
    let send = |ids: &[String], model, expected| {
        chat.invite(
            &owner,
            model,
            "  原文\n",
            ids,
            InvitationContext {
                team_digest: &digest,
                model: expected,
            },
            None,
        )
    };
    let old = previous["model"].as_str();
    assert!(send(&recipients, None, old).is_err());
    assert!(send(&recipients, None, None).is_err());
    assert_eq!(chat.turn(Some(&owner), None, None, None, false)?, refreshed);
    assert_eq!(
        fs::read_dir(chat.store.directory.join("sessions"))?.count(),
        1
    );
    let accepted = send(&recipients, None, refreshed["model"].as_str())?;
    assert_eq!(accepted["tasks"].as_array().unwrap().len(), 2);
    send(&recipients[..1], None, old)?;
    send(&recipients, Some("fixture/chat"), old)?;
    Ok(())
}

#[test]
fn stale_invitation_rejects_same_role_id_after_team_edit() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (chat, owner, digest) = invitation_chat(temp.path())?;
    let edited = crate::workflow::config::inline(
        Path::new("roles.json"),
        r#"{"name":"Group","entry":"first","roles":{"first":{"name":"One","prompt":"edited","tools":{}},"second":{"name":"Two","prompt":"independent","tools":{}}}}"#,
    )?;
    let other = setup(temp.path())?;
    let team = Team::select(
        &edited,
        &["first".into(), "second".into()],
        Some(temp.path()),
    )?;
    let updated = other.save_team(Some(&owner), Some(team))?;
    assert!(
        chat.invite(
            &owner,
            Some("fixture/chat"),
            "stale",
            &["first".into()],
            InvitationContext {
                team_digest: &digest,
                model: None
            },
            None
        )
        .is_err()
    );
    assert_eq!(chat.turn(Some(&owner), None, None, None, false)?, updated);
    Ok(())
}

#[test]
fn stopping_an_answer_preserves_other_invited_decisions() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (chat, owner, digest) = invitation_chat(temp.path())?;
    let pending = chat.invite(
        &owner,
        Some("fixture/chat"),
        "question",
        &["first".into(), "second".into()],
        InvitationContext {
            team_digest: &digest,
            model: None,
        },
        None,
    )?;
    let answer = json!({"request_id":pending["request_id"],"answers":[{"header":"database","selected":["SQLite"]}]});
    let (control, stream) = stream_pair();
    control.stop();
    assert!(
        chat.turn_inner(Some(&owner), None, None, Some(&answer), false, Some(stream))
            .is_err()
    );
    let restored = setup(temp.path())?.turn(Some(&owner), None, None, None, false)?;
    assert_eq!(restored["decision"], pending["decisions"][1]);
    let tasks = restored["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    for (index, status) in ["cancelled", "waiting"].iter().enumerate() {
        let task = tasks
            .iter()
            .find(|t| t["task_id"] == pending["decisions"][index]["task_id"])
            .unwrap();
        assert_eq!(task["status"], *status);
    }
    Ok(())
}

#[test]
fn reply_template_from_library_does_not_restore_optional_chat_tools() -> Result<()> {
    use crate::workflow::{
        capabilities, config,
        library::{Role, Shelf},
    };
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().canonicalize()?;
    let chat = setup(&repo)?;
    let ids = ["writer".to_owned()];
    let shelf = Shelf {
        roles: vec![Role {
            id: ids[0].clone(),
            name: "Writer".into(),
            prompt: "Write a summary.".into(),
            ..Role::default()
        }],
        ..Shelf::default()
    };
    let mut draft = shelf.definition("Summary", &ids)?;
    draft["outcome"] = json!("reply");
    draft["roles"]["writer"]
        .as_object_mut()
        .unwrap()
        .remove("tools");
    let snapshot = config::inline(Path::new("summary.json"), &draft.to_string())?;
    let initial = chat.set_team(None, Some((&snapshot, &ids)))?;
    let (thread, run, caps) = chat.store.write(|db| {
        let root = Thread::root(db, string(&initial, "thread_id")?)?;
        let task = root.delegate(
            &repo,
            db,
            "summary",
            &json!({"role":"writer","task":"Summarize"}),
        )?;
        let thread = string(&task, "thread_id")?;
        let run =
            runs::begin(db, thread, None, &session_path(db.directory, thread), false)?.unwrap();
        let caps = calls::dispatch(
            &repo,
            db,
            thread,
            &run.id,
            &json!({"call_id":"query","name":"orchestrator_capabilities","args":{}}),
        )?
        .value;
        Ok((thread.to_owned(), run, caps))
    })?;
    // Capture the actual Pi registration before any model request.
    let fake = repo.join("pi");
    fs::write(
        &fake,
        r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
    if [ "$1" = "--tools" ]; then printf '%s' "$2" > registered; exit 1; fi
    shift
done
exit 1
"#,
    )?;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700))?;
    fs::write(
        repo.join(".loop.toml"),
        format!(
            "[pi]\nbinary='{}'\nmodel='fixture/test'\nprofile='{}'\n",
            fake.display(),
            repo.join("profile").display()
        ),
    )?;
    let file = session_path(&chat.store.directory, &thread);
    rpc::run_chat(
        &repo,
        rpc::Session {
            file: &file,
            expected_id: Some(&thread),
            member: run.member.as_ref(),
        },
        None,
        &run.prompt,
        &crate::workflow::tools::chat_schemas(),
        &mut |_| unreachable!(),
        &mut |_| Ok(()),
    )
    .unwrap_err();
    let registered = fs::read_to_string(repo.join("registered"))?;
    let names = registered
        .split(',')
        .map(|name| name.trim_start_matches('+'))
        .collect::<Vec<_>>();
    for name in capabilities::OPTIONAL {
        assert!(
            !crate::array_items(&caps["tools"]).any(|n| n == *name),
            "{name}"
        );
        assert!(!names.contains(name), "{name}");
    }
    assert!(names.contains(&"codemode"));
    assert!(names.contains(&"request_decision"));
    assert_eq!(
        Team::select(&snapshot, &ids, Some(&repo))?.roles[0].tools,
        Some(json!({}))
    );
    Ok(())
}

#[test]
fn template_assistants_keep_explicit_tool_limits_without_inheriting_model() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let snapshot = crate::workflow::config::inline(
        Path::new("roles.json"),
        r#"{"name":"Group","entry":"first","roles":{"first":{"prompt":"inspect","model":"fixture/ignored","tools":{"read":""}}}}"#,
    )?;
    let initial = chat.set_team(None, Some((&snapshot, &["first".into()])))?;
    assert_eq!(initial["team"]["library"], false);
    chat.store.write(|db| {
        let root = Thread::root(db, string(&initial, "thread_id")?)?;
        let child = root.delegate(
            &chat.repo,
            db,
            "request",
            &json!({"task":"inspect","role":"first"}),
        )?;
        let thread = string(&child, "thread_id")?;
        let run =
            runs::begin(db, thread, None, &session_path(db.directory, thread), false)?.unwrap();
        assert!(run.model.is_none());
        let caps = calls::dispatch(
            &chat.repo,
            db,
            thread,
            &run.id,
            &json!({"call_id":"query","name":"orchestrator_capabilities","args":{}}),
        )?
        .value;
        for name in ["read", "codemode", "thread_read"] {
            assert!(crate::array_items(&caps["tools"]).any(|n| n == name));
        }
        for name in ["delegate_task", "write", "bash"] {
            assert!(!crate::array_items(&caps["tools"]).any(|n| n == name));
        }
        assert!(
            calls::dispatch(
                &chat.repo,
                db,
                thread,
                &run.id,
                &json!({"call_id":"denied","name":"delegate_task","args":{"task":"new"}})
            )
            .is_err()
        );
        Ok(())
    })
}

#[test]
fn chat_team_is_explicit_and_reopened_assistants_keep_their_instructions() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("team.json");
    let load = |name: &str, prompt: &str| -> Result<Value> {
        fs::write(
            &path,
            json!({"name":"Team","entry":"other","roles":{
                "other":{"prompt":"PRIVATE unselected"},
                "expert":{"name":name,"description":"Review drafts","prompt":prompt}
            }})
            .to_string(),
        )?;
        crate::workflow::config::load(&path)
    };
    let snapshot = load("Reviewer", "PRIVATE original")?;
    let chat = setup(temp.path())?;
    let selected = ["expert".to_string()];
    for ids in [
        vec![],
        vec!["".into()],
        vec!["missing".into()],
        vec!["expert".into(), "expert".into()],
    ] {
        assert!(chat.set_team(None, Some((&snapshot, &ids))).is_err());
    }
    let mut forged = snapshot.clone();
    forged["definition"]["roles"]["expert"]["prompt"] = json!("changed");
    assert!(chat.set_team(None, Some((&forged, &selected))).is_err());
    let initial = chat.set_team(None, Some((&snapshot, &selected)))?;
    let owner = string(&initial, "thread_id")?;
    assert_eq!(initial["messages"], json!([]));
    assert_eq!(initial["tasks"], json!([]));
    let replacement = load("Editor", "PRIVATE changed")?;
    let chat = setup(temp.path())?;
    let first = chat.turn(Some(owner), None, Some("pick expert"), None, false)?;
    assert_eq!(first["team"], initial["team"]);
    // Older template members omit tools, which enables the default native catalog.
    assert_eq!(first["team"]["roles"][0]["access"], "shell");
    assert_eq!(first["tasks"][0]["role_name"], "Reviewer");
    let child = string(&first["tasks"][0], "thread_id")?;
    assert!(chat.set_team(Some(child), None).is_err());
    let updated = chat.set_team(Some(owner), Some((&replacement, &selected)))?;
    assert_eq!(updated["team"]["roles"][0]["name"], "Editor");
    assert_eq!(updated["tasks"], first["tasks"]);
    let followup = setup(temp.path())?.turn(Some(owner), None, Some("follow up"), None, false)?;
    assert_eq!(followup["text"], "confirmed");
    let cleared = chat.set_team(Some(owner), None)?;
    assert!(cleared["team"].is_null());
    assert_eq!(cleared["tasks"][0]["role_name"], "Reviewer");
    assert_eq!(
        setup(temp.path())?.turn(Some(owner), None, None, None, false)?,
        cleared
    );
    let replay = chat.turn(
        Some(owner),
        None,
        Some("capabilities after clear"),
        None,
        false,
    )?;
    assert_eq!(replay["tasks"], cleared["tasks"]);
    for output in [&initial, &first, &updated, &followup, &cleared, &replay] {
        assert!(!output.to_string().contains("PRIVATE"));
    }
    chat.store.write(|db| {
        let key = format!("chat_thread:{child}");
        let mut state = db.meta(&key)?;
        state["member"] = Value::Null;
        db.set_meta(&key, &state)
    })?;
    assert!(chat.store.read(|db| history(db, owner)).is_err());
    Ok(())
}

#[test]
fn implicit_start_never_reuses_another_thread() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let first = start(&chat)?;
    assert_ne!(start(&chat)?, first);
    Ok(())
}

#[test]
fn failed_session_reservation_preserves_the_file_and_rolls_back_the_thread() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let thread = id();
    let file = session_path(&chat.store.directory, &thread);
    fs::write(&file, "prior recording")?;
    let result = chat
        .store
        .write(|db| Thread::prepare_turn(&chat.repo, db, &thread, true, None, Some("hello"), None));
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&file)?, "prior recording");
    assert!(chat.store.meta(&format!("chat_thread:{thread}"))?.is_null());
    assert!(
        chat.store
            .read(|db| db.events(None, 1, None, Some("chat_message")))?
            .is_empty()
    );
    Ok(())
}

#[test]
fn missing_or_swapped_recordings_fail_before_starting_pi() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let first = start(&chat)?;
    let second = start(&chat)?;
    let file = session_path(&chat.store.directory, &first);
    let other = fs::read(session_path(&chat.store.directory, &second))?;
    fs::write(&file, &other)?;
    let mut reopened = setup(temp.path())?;
    reopened.invoke = rpc::run_chat;
    for missing in [false, true] {
        if missing {
            fs::remove_file(&file)?;
        }
        let error = reopened
            .turn(Some(&first), None, Some("continue"), None, false)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("mismatched Pi session"),
            "{error:#}"
        );
        if missing {
            assert!(!file.exists());
        } else {
            assert_eq!(fs::read(&file)?, other);
        }
    }
    Ok(())
}

#[test]
fn invalid_inputs_never_redirect_or_mutate_the_selected_thread() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let original = chat.turn(None, None, Some("/workflow 启动测试"), None, false)?;
    let owner = string(&original, "thread_id")?;
    assert_eq!(original["text"], "收到中文原文");
    assert_eq!(original["messages"][0]["text"], "/workflow 启动测试");
    assert!(original["tasks"].as_array().unwrap().is_empty());

    let answer = json!({"request_id":id(),"answers":[]});
    assert!(chat.turn(None, None, None, Some(&answer), false).is_err());
    assert!(
        chat.turn(Some(owner), Some("bad"), Some("new"), Some(&answer), false)
            .is_err()
    );
    assert!(
        chat.turn(Some(owner), Some("bad"), None, Some(&answer), false)
            .is_err()
    );
    assert!(
        chat.turn(Some(owner), Some("--bad"), None, None, false)
            .is_err()
    );
    assert!(
        chat.turn(Some(owner), None, Some("　 "), None, false)
            .is_err()
    );
    assert!(chat.turn(Some(&id()), None, None, None, false).is_err());
    assert!(chat.turn(Some("../"), None, None, None, false).is_err());
    let restored = chat.turn(Some(owner), None, None, None, false)?;
    assert_eq!(restored["model"], original["model"]);
    assert_eq!(restored["messages"], original["messages"]);
    assert_eq!(restored["run_id"], original["run_id"]);
    Ok(())
}

#[test]
fn concurrent_turns_do_not_steal_models_or_interleave_messages() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let thread = start(&chat)?;
    std::thread::scope(|scope| -> Result<()> {
        let send = |model| chat.turn(Some(&thread), Some(model), Some(model), None, false);
        let a = scope.spawn(move || send("甲"));
        let b = scope.spawn(move || send("乙"));
        assert_eq!(a.join().unwrap()?["text"], "甲");
        assert_eq!(b.join().unwrap()?["text"], "乙");
        Ok(())
    })?;
    let history = chat.turn(Some(&thread), None, None, None, false)?;
    let messages = history["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    for pair in messages.as_chunks::<2>().0 {
        assert_eq!(pair[0]["role"], "user");
        assert_eq!(pair[1]["role"], "assistant");
        assert_eq!(pair[0]["text"], pair[1]["text"]);
    }
    Ok(())
}

#[test]
fn team_changes_preserve_workflow_notifications_without_waking_pi() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    chat.record_updates(&owner, vec![json!({"phase":"completed"})], "update")?;
    let saved = chat.set_team(Some(&owner), None)?;
    assert_eq!(saved["messages"][0]["update"]["phase"], "completed");
    assert_eq!(chat.turn(Some(&owner), None, None, None, false)?, saved);
    Ok(())
}

#[test]
fn empty_turn_drains_undelivered_input_once() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    chat.store.write(|db| {
        let mut state = Thread::load(db, &owner)?;
        state.message(db, "user", "first", json!({}))?;
        state.save(db)
    })?;
    let chat = setup(temp.path())?;
    assert!(chat.set_team(Some(&owner), None).is_err());
    let resumed = chat.turn(Some(&owner), None, None, None, false)?;
    assert_eq!(resumed["text"], "first response");
    assert_eq!(
        chat.turn(Some(&owner), None, None, None, false)?["messages"],
        resumed["messages"]
    );
    Ok(())
}

#[test]
fn ordinary_turns_reopen_same_session_without_tasks_or_workflow() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path();
    let chat = setup(repo)?;
    let thread = start(&chat)?;
    assert!(
        chat.store
            .meta(&format!("chat_handoff:{thread}"))?
            .is_null()
    );
    assert_eq!(
        chat.turn(Some(&thread), None, None, None, false)?["messages"],
        json!([])
    );
    let first = chat.turn(Some(&thread), None, Some("first"), None, false)?;
    assert_eq!(first["text"], "first response");
    let chat = setup(repo)?;
    let reopened = chat.turn(Some(&thread), None, None, None, false)?;
    assert_eq!(reopened["thread_id"], thread);
    assert_eq!(reopened["usage"], json!({"calls":1}));
    assert_eq!(reopened["reported_model"], "local/fake");
    assert_eq!(reopened["thinking"], "low");
    let next = chat.turn(Some(&thread), None, Some("next"), None, false)?;
    assert_eq!(next["text"], "next response");
    assert_eq!(first["session_id"], thread);
    assert_eq!(first["session_id"], next["session_id"]);
    assert_ne!(first["run_id"], next["run_id"]);
    assert_eq!(crate::array_items(&next["messages"]).len(), 4);
    assert!(chat.store.read(|db| db.all(false))?.is_empty());
    assert!(
        chat.turn(Some(&thread), None, Some("error"), None, false)
            .is_err()
    );
    let failed = chat.turn(Some(&thread), None, None, None, false)?;
    assert!(failed["text"].is_null());
    assert!(failed["usage"].is_null());
    assert!(failed["reported_model"].is_null());
    assert!(failed["thinking"].is_null());
    assert_eq!(failed["work"]["1"]["thinking"], "low");
    assert!(
        chat.store
            .read(|db| Ok(Thread::load(db, &thread)?.active_run.is_none()))?
    );
    assert!(!repo.join(".loop.toml").exists());
    assert_ne!(start(&chat)?, thread);
    Ok(())
}

#[test]
fn only_successful_runs_can_promote_identical_progress_after_reopening() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let root = start(&chat)?;
    chat.store.write(|db| {
        let parent = Thread::root(db, &root)?;
        let task = parent.delegate(&chat.repo, db, "check", &json!({"task":"check"}))?;
        let child = string(&task, "thread_id")?;
        let file = session_path(&chat.store.directory, child);
        let mut deliveries = Vec::new();
        for success in [true, false, true] {
            if !deliveries.is_empty() {
                Thread::root(db, &root)?.send(db, &json!({"to":child,"message":"again"}))?;
            }
            let run = runs::begin(db, child, None, &file, false)?.unwrap();
            runs::acknowledge(db, child, &run)?;
            let sent = Thread::for_run(db, child, &run.id)?
                .send(db, &json!({"to":"parent","message":"same"}))?;
            let output = if success {
                Ok(json!({"text":"same"}))
            } else {
                Err(anyhow::anyhow!("transport failed"))
            };
            runs::finish(db, child, &run.id, &output, false)?;
            deliveries.push((run.id, string(&sent, "message_id")?.to_owned()));
        }
        let view = history(db, &root)?;
        let messages: Vec<_> = crate::array_items(&view["messages"])
            .filter(|m| m["text"] == "same")
            .collect();
        assert_eq!(messages.len(), 3);
        for i in [0, 2] {
            assert_eq!(messages[i]["task"]["result"]["run_id"], deliveries[i].0);
        }
        assert!(messages[1].get("task").is_none());
        let (run, message) = &deliveries[1];
        db.set_meta(
            &format!("chat_report:{root}:{child}:{run}:{message}"),
            &report_receipt(string(&task, "task_id")?, &root, child, run),
        )?;
        assert!(history(db, &root).is_err());
        Ok(())
    })
}

#[test]
fn progress_must_match_the_unique_historical_report() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    for consumed in [false, true] {
        let root = start(&chat)?;
        chat.store.write(|db| {
            let task = Thread::root(db, &root)?.delegate(
                &chat.repo,
                db,
                "check",
                &json!({"task":"check"}),
            )?;
            let child = string(&task, "thread_id")?;
            let file = session_path(&chat.store.directory, child);
            let run = runs::begin(db, child, None, &file, false)?.unwrap();
            runs::acknowledge(db, child, &run)?;
            let sender = Thread::for_run(db, child, &run.id)?;
            let progress = |text: &str| -> Result<String> {
                let sent = sender.send(db, &json!({"to":"parent","message":text}))?;
                Ok(format!(
                    "chat_report:{root}:{child}:{}:{}",
                    run.id,
                    string(&sent, "message_id")?
                ))
            };
            let wrong = progress("same")?;
            let first = progress("different")?;
            let last = progress("different")?;
            if consumed {
                let file = session_path(&chat.store.directory, &root);
                let parent = runs::begin(db, &root, None, &file, false)?.unwrap();
                runs::acknowledge(db, &root, &parent)?;
            }
            runs::finish(db, child, &run.id, &Ok(json!({"text":"different"})), false)?;
            let receipt = report_receipt(string(&task, "task_id")?, &root, child, &run.id);
            let view = history(db, &root)?;
            if consumed {
                assert_eq!(view["messages"][3]["task"]["result"]["run_id"], run.id);
                db.set_meta(&last, &receipt)?;
                assert!(history(db, &root).is_err());
                return Ok(());
            }
            assert_eq!(view["messages"][2]["task"], receipt);
            assert!(view["messages"][1].get("task").is_none());
            db.delete_meta(&last)?;
            for key in [wrong, first] {
                db.set_meta(&key, &receipt)?;
                assert!(history(db, &root).is_err());
                db.delete_meta(&key)?;
            }
            // A stale sender cannot claim a delivery after the reply.
            db.set_meta(&progress("different")?, &receipt)?;
            assert!(history(db, &root).is_err());
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn promoted_report_rejects_corrupt_receipts_and_accepts_legacy_messages() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let result = chat.turn(None, None, Some("private parent request"), None, false)?;
    let root = string(&result, "thread_id")?;
    let message = &result["messages"][1];
    let from = string(message, "from")?;
    let run = string(message, "source_run")?;
    let id = string(message, "message_id")?;
    let key = format!("chat_report:{root}:{from}:{run}:{id}");
    chat.store.write(|db| {
        let receipt = db.meta(&key)?;
        assert_eq!(receipt["task_id"], result["tasks"][0]["task_id"]);
        for field in [
            "task_id",
            "thread_id",
            "source_thread",
            "status",
            "result.run_id",
            "null",
        ] {
            let mut damaged = receipt.clone();
            match field {
                "result.run_id" => damaged["result"]["run_id"] = json!("wrong"),
                "null" => damaged = Value::Null,
                _ => damaged[field] = json!("wrong"),
            }
            db.set_meta(&key, &damaged)?;
            assert!(history(db, root).is_err(), "accepted damaged {field}");
        }
        db.delete_meta(&key)?;
        let legacy = history(db, root)?;
        assert_eq!(legacy["messages"][1]["text"], message["text"]);
        assert!(legacy["messages"][1].get("task").is_none());
        Ok(())
    })
}

fn handoff_chat(repo: &Path, home: &Path) -> Result<Chat> {
    fs::create_dir(repo)?;
    crate::test_support::init_repo(repo)?;
    fs::write(
        repo.join(".loop.toml"),
        "[project]\nallowed_paths=['src/**']\n[checks.test]\nargv=['true']\n",
    )?;
    Chat::open_in(repo, home)
}

#[test]
fn source_history_projects_an_ordinary_handoff_without_rewriting_the_quote() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let home = root.join("home");
    let repo = root.join("repo");
    let chat = handoff_chat(&repo, &home)?;
    let thread = start(&chat)?;
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflows/brainstorming.yaml");
    let reply = id();
    let brief = format!("# Quoted reply · {thread} · {reply}\nOriginal answer");
    let (rt, receipt) = handoff::launch(&repo, &thread, &brief, &path, false, &home, |_| {
        chat.store.write(|db| {
            let state = Thread::root(db, &thread)?;
            db.set_meta(&format!("chat_handoff:{thread}"), &json!(true))?;
            for message in [
                json!({"role":"assistant","message_id":reply,"text":"Original answer"}),
                json!({"role":"user","message_id":id(),"text":brief}),
                json!({"role":"user","message_id":id(),"text":brief,"workflow":path}),
            ] {
                state.event(db, "chat_message", message)?;
            }
            Ok(())
        })
    })?;
    let task = string(&receipt, "task_id")?.to_owned();
    chat.record_updates(&thread, vec![receipt.clone()], "task")?;
    let original = chat.store.read(|db| history(db, &thread))?;
    rt.store.write(|db| {
        let queued = db.get(&task)?;
        db.test_transition(
            &queued,
            "done",
            "workflow_ended",
            queued.data.clone(),
            json!({}),
        )?;
        Ok(())
    })?;
    assert!(rt.store.get(&task)?.terminal());
    let view = source_history_in(&repo, &home, &thread, &thread)?;
    assert_eq!(view["related_workflows"][0]["phase"], "done");
    assert_eq!(view["messages"], original["messages"]);
    assert_eq!(view["messages"][1]["text"], brief);
    let quote =
        |row: &Value, owner: &str| workflow_reply_quote(owner, row["workflow"].is_string(), &brief);
    assert_eq!(quote(&view["messages"][1], &thread), None);
    assert_eq!(quote(&view["messages"][2], &id()), None);
    assert_eq!(
        quote(&view["messages"][2], &thread),
        Some((reply.as_str(), "Original answer"))
    );
    assert_eq!(chat.store.read(|db| history(db, &thread))?, original);

    // A refresh error after committing the team must not invite a second save.
    rt.store
        .write(|db| db.set_meta("project_root", &json!(root)))?;
    let saved = chat.set_team(Some(&thread), None)?;
    assert!(saved["workflow_error"].is_string());
    assert!(saved["related_workflows"][0]["phase"].is_null());
    assert_eq!(saved["messages"], original["messages"]);

    // Even a copied chat receipt with the same IDs cannot import the phase
    // from a different project or register this checkout on a read.
    let other = root.join("other");
    let copied = handoff_chat(&other, &home)?;
    copied.store.write(|db| {
        Thread::create(db, &other, thread.clone())?.save(db)?;
        db.set_meta(&format!("chat_handoff:{thread}"), &json!(true))
    })?;
    copied.record_updates(&thread, vec![receipt], "task")?;
    let isolated = source_history_in(&other, &home, &thread, &thread)?;
    assert_eq!(isolated["related_workflows"][0]["task_id"], task);
    assert!(isolated["related_workflows"][0]["phase"].is_null());
    assert!(!other.join(".git/pi-loop-id").exists());
    Ok(())
}

#[test]
fn source_history_reads_current_todo_without_recording_a_turn() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let home = root.join("home");
    let repo = root.join("repo");
    let chat = handoff_chat(&repo, &home)?;
    let thread = start(&chat)?;
    chat.store.write(|db| {
        let mut state = Thread::root(db, &thread)?;
        state.plan = vec![json!({"step":"build","status":"pending"})];
        state.save(db)?;
        db.set_meta(&format!("chat_handoff:{thread}"), &json!(true))
    })?;
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflows/brainstorming.yaml");
    let item = json!({"index":0,"step":"build","boundary":0});
    let launch = |previous: Option<(&str, i64)>| {
        let (rt, receipt) = handoff::launch_intent(
            &repo,
            &thread,
            "brief",
            &path,
            false,
            &home,
            handoff::Intent::Todo(&item, previous),
            |_| Ok(()),
        )?;
        let task = rt.store.get(string(&receipt, "task_id")?)?;
        chat.record_updates(&thread, vec![receipt], "task")?;
        Ok::<_, anyhow::Error>((rt, task))
    };
    let read = || source_history_in(&repo, &home, &thread, &thread);
    let stored = || {
        chat.store.read(|db| {
            let count: i64 = db.scalar("SELECT count(*) FROM events", [])?;
            Ok((history(db, &thread)?, count))
        })
    };
    let (rt, first) = launch(None)?;
    let before_stop = stored()?;
    rt.stop_workflow(&first.id, first.revision)?;
    let stopped = read()?;
    assert_eq!(stopped["related_workflows"][0]["phase"], "cancelled");
    assert_eq!(stopped["plan"][0]["status"], "pending");
    assert_eq!(stored()?, before_stop);

    let (rt, retry) = launch(Some((&first.id, first.revision)))?;
    let original = stored()?;
    for phase in ["failed", "done"] {
        rt.store.write(|db| {
            db.execute("UPDATE tasks SET phase=? WHERE id=?", [phase, &retry.id])?;
            Ok(())
        })?;
        let view = read()?;
        assert_eq!(view["related_workflows"][0]["task_id"], retry.id);
        assert_eq!(view["related_workflows"][0]["phase"], phase);
        let status = if phase == "done" {
            "completed"
        } else {
            "pending"
        };
        assert_eq!(view["plan"], json!([{"step":"build","status":status}]));
        assert_eq!(view["messages"], original.0["messages"]);
        assert_eq!(read()?, view);
        assert_eq!(stored()?, original);
        let saved = chat.set_team(Some(&thread), None)?;
        assert_eq!(saved["plan"], view["plan"]);
        assert_eq!(saved["related_workflows"], view["related_workflows"]);
        assert_eq!(saved["messages"], original.0["messages"]);
        assert_eq!(stored()?.1, original.1);
    }
    // Replacing a plan item and restoring the same text starts a new item.
    chat.store.write(|db| {
        let mut state = Thread::root(db, &thread)?;
        for step in ["replacement", "build"] {
            state.version += 1;
            state.plan[0]["step"] = json!(step);
            state.event(
                db,
                "chat_tool",
                json!({"name":"update_plan","result":{"version":state.version,"plan":state.plan}}),
            )?;
        }
        state.save(db)
    })?;
    assert_eq!(read()?["plan"][0]["status"], "pending");

    // A stopped root remains navigable only through its own unique handoff.
    rt.store.write(|db| {
        let task = db.get(&first.id)?;
        let source = || rt.workflow_source_thread_in(db, &task);
        assert_eq!(source()?.as_deref(), Some(thread.as_str()));
        let binding = db
            .event_bodies(&first.id, None, "workflow_handoff", 1)?
            .remove(0);
        for field in ["project_id", "source_thread", "source_dir"] {
            let mut changed = binding.clone();
            changed[field] = json!(id());
            db.execute(
                "UPDATE events SET data=? WHERE task_id=? AND kind='workflow_handoff'",
                params![changed, first.id],
            )?;
            assert_eq!(source()?, None);
        }
        db.event("workflow_handoff", binding, Some(&task), None)?;
        assert!(source().is_err());
        Ok(())
    })
}

#[test]
fn source_history_is_read_only_and_scoped_to_the_project_and_root() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().canonicalize()?;
    let home = repo.join("home");
    let mut chat = Chat::open_in(&repo, &home)?;
    chat.invoke = fake;
    let other = start(&chat)?;
    let read = |root: &str, source: &str| source_history_in(&repo, &home, root, source);
    assert_eq!(read(&other, &other)?["messages"], json!([]));

    let result = chat.turn(None, None, Some("private parent request"), None, false)?;
    let root = string(&result, "thread_id")?;
    let child = string(&result["tasks"][0], "thread_id")?;
    let source = read(root, child)?;
    assert_eq!(source["thread_id"], child);
    assert_eq!(source["messages"][0]["source_thread"], root);
    assert_eq!(source["messages"][1]["text"], "verified");
    let reopened = read(root, root)?;
    let report = &reopened["messages"][1];
    assert_eq!(report["from"], child);
    assert_eq!(report["task"]["task_id"], result["tasks"][0]["task_id"]);
    assert_eq!(report["task"]["status"], "completed");
    assert_eq!(
        report["task"]["result"]["run_id"],
        source["messages"][1]["run_id"]
    );
    assert_eq!(source["work"]["1"]["model"], "local/fake");
    assert_eq!(source["work"]["1"]["thinking"], "low");
    assert_eq!(source["work"]["1"]["usage"], json!({"calls":1}));
    assert!(!source.to_string().contains("private parent request"));
    assert!(read(&other, child).is_err());
    assert!(read(root, &other).is_err());
    assert!(read(child, child).is_err());
    assert!(read(child, root).is_err());
    let activity = |dir: &Path, ids: &[String]| activity::latest_messages_in(dir, &home, ids);
    let known = [root.to_owned(), other.clone(), id()];
    let times = activity(&repo, &known)?;
    assert_eq!(times.len(), 1);
    assert!(times[root] > 0 && times[root] <= now());
    assert!(activity(&repo, &[child.to_owned()]).is_err());
    assert!(activity(&home, &known).is_err());
    chat.store.write(|db| {
        let mut second = Thread::root(db, &other)?;
        second.message(db, "user", "first", json!({}))?;
        second.message(db, "assistant", "latest", json!({}))?;
        db.execute(
            "UPDATE events SET created_at=CASE json_extract(data,'$.role')
             WHEN 'user' THEN 200 ELSE 100 END WHERE kind='chat_message'
             AND json_extract(data,'$.thread_id')=?",
            [&other],
        )?;
        Ok(())
    })?;
    let refreshed = activity(&repo, &known)?;
    assert_eq!(refreshed.len(), 2);
    assert_eq!(refreshed[root], times[root]);
    assert_eq!(refreshed[&other], 100);
    assert!(source_history_in(&home, &home, root, child).is_err());
    assert_eq!(fs::read_dir(home.join("chats"))?.count(), 1);

    chat.store.write(|db| {
        let parent = Thread::root(db, root)?;
        parent.related(db, child)?.event(
            db,
            "chat_interrupted",
            json!({"role":"interrupted","text":"partial"}),
        )?;
        parent.send(db, &json!({"to":child,"message":"follow up"}))?;
        Ok(())
    })?;
    let reopened = read(root, child)?;
    assert_eq!(reopened["messages"][2]["text"], "partial");
    assert_eq!(reopened["messages"][3]["text"], "follow up");
    let snapshot = read(root, root)?;
    assert_eq!(snapshot["tasks"][0]["status"], "pending");
    assert_eq!(snapshot["messages"], result["messages"]);

    // The owner field alone cannot establish a delegation.
    chat.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_set(data,'$.source_thread',?) WHERE id=?",
            params![other, string(&result["tasks"][0], "task_id")?],
        )?;
        Ok(())
    })?;
    assert!(read(root, child).is_err());
    Ok(())
}

#[test]
fn source_history_preserves_a_waiting_assistants_decision_on_its_root() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().canonicalize()?;
    let home = repo.join("home");
    fs::write(repo.join(".loop.toml"), "[run]\nhost_work_limit=1\n")?;
    let mut chat = Chat::open_in(&repo, &home)?;
    chat.invoke = fake;
    let other = start(&chat)?;
    let pending = chat.turn(None, None, Some("ask child"), None, false)?;
    let root = string(&pending, "thread_id")?;
    let child = string(&pending["tasks"][0], "thread_id")?;
    assert_eq!(pending["tasks"][0]["status"], "waiting");
    assert!(source_history_in(&repo, &home, &other, child).is_err());
    let source = source_history_in(&repo, &home, root, child)?;
    assert_eq!(source["messages"][0]["source_thread"], root);
    assert_eq!(source["plan"][0]["step"], "test");
    assert!(source.get("decisions").is_none());
    let reopened = source_history_in(&repo, &home, root, root)?;
    assert_eq!(reopened["decision"]["thread_id"], child);
    assert_eq!(reopened["decisions"], pending["decisions"]);
    assert_eq!(reopened["tasks"], pending["tasks"]);
    Ok(())
}

#[test]
fn independent_delegation_replays_and_reports_exactly_once() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let thread = start(&chat)?;
    let output = chat.turn(
        Some(&thread),
        None,
        Some("private parent request"),
        None,
        false,
    )?;
    assert_eq!(output["text"], "integrated");
    let tasks = chat.store.read(|db| db.all(false))?;
    assert_eq!(tasks.len(), 1);
    assert!(tasks[0].parent_id.is_none());
    assert!(tasks[0].data.get("agent_workflow").is_none());
    assert_eq!(tasks[0].data["source_thread"], thread);
    assert_eq!(tasks[0].spec["title"], "Independent check");
    assert_eq!(tasks[0].spec["task"], "check");
    assert_eq!(tasks[0].phase, "completed");
    let child = string(&tasks[0].data, "thread_id")?;
    chat.store.read(|db| {
        let root = Thread::root(db, &thread)?;
        let list = root.list(db, &json!({"query":"independent"}))?;
        assert_eq!(list["threads"][0]["thread_id"], child);
        assert_eq!(list["threads"][0]["title"], "Independent check");
        let detail = root.read(db, &json!({"thread_id":child,"view":"messages"}))?;
        assert_eq!(detail["title"], "Independent check");
        let history = display_history(db, root.related(db, child)?)?;
        assert_eq!(history["title"], "Independent check");
        assert_eq!(history["task_id"], tasks[0].id);
        Ok(())
    })?;
    assert!(
        chat.turn(Some(child), None, Some("first"), None, false)
            .is_err()
    );
    assert_eq!(
        crate::array_items(&output["messages"])
            .filter(|m| m["text"] == "verified")
            .count(),
        1
    );
    assert_eq!(
        chat.turn(Some(&thread), None, None, None, false)?["messages"],
        output["messages"]
    );
    Ok(())
}

#[test]
fn nested_wait_returns_in_tool_receipt_without_duplicate_wake() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let thread = start(&chat)?;
    let result = chat.turn(Some(&thread), None, Some("wait"), None, false)?;
    assert_eq!(result["text"], "all done");
    let tasks = chat.store.read(|db| db.all(false))?;
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[1].parent_id.as_ref(), Some(&tasks[0].id));
    Ok(())
}

#[test]
fn cancelling_waiting_subtree_retains_history_and_invalidates_answers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    let result = chat.turn(Some(&owner), None, Some("cancel"), None, false)?;
    assert_ne!(result["waiting"], true);
    assert_eq!(result["text"], "stopped");
    let tasks = chat.store.read(|db| db.all(false))?;
    assert_eq!(tasks.len(), 2);
    for task in tasks {
        assert_eq!(task.phase, "cancelled");
        assert_eq!(task.generation, 2);
        let thread = string(&task.data, "thread_id")?;
        let stale = chat.store.write(|db| {
            let state = Thread::load(db, thread)?;
            assert!(state.decision.is_none());
            calls::dispatch(
                &chat.repo,
                db,
                thread,
                state.last_run.as_deref().unwrap(),
                &json!({
                    "name":"thread_send","call_id":"late","args":{"to":"parent","message":"late"}
                }),
            )
        });
        assert!(stale.is_err());
    }
    Ok(())
}

#[test]
fn cancelling_only_the_grandchild_wakes_its_parent_once() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let result = chat.turn(None, None, Some("取消孙任务"), None, false)?;
    assert_eq!(result["tasks"][0]["status"], "completed");
    assert_eq!(result["tasks"][0]["result"]["text"], "parent resumed");
    assert_eq!(result["text"], "done");
    assert_ne!(result["waiting"], true);
    let child = string(&result["tasks"][0], "thread_id")?;
    let count: i64 = chat.store.read(|db| Ok(db.scalar(
        "SELECT count(*) FROM events WHERE kind='chat_message' AND json_extract(data,'$.thread_id')=? AND json_extract(data,'$.task.status')='cancelled'",
        [child]
    )?))?;
    assert_eq!(count, 1);
    Ok(())
}

#[test]
fn abandoned_run_is_recorded_without_repeating_its_prompt() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    chat.store.write(|db| {
        let mut state = Thread::load(db, &owner)?;
        state.active_run = Some(id());
        state.event(db, "chat_run_started", json!({}))?;
        state.save(db)
    })?;
    let chat = setup(temp.path())?;
    assert!(chat.set_team(Some(&owner), None).is_err());
    let result = chat.turn(Some(&owner), None, Some("first"), None, false)?;
    assert_eq!(result["text"], "first response");
    let cancelled: i64=chat.store.read(|db| Ok(db.scalar("SELECT count(*) FROM events WHERE kind='chat_run_finished' AND json_extract(data,'$.status')='cancelled'",[])?))?;
    assert_eq!(cancelled, 1);
    Ok(())
}

#[test]
fn a_mismatched_receipt_cannot_consume_a_pending_decision() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let pending = chat.turn(None, None, Some("ask"), None, false)?;
    let owner = string(&pending, "thread_id")?;
    let response = json!({"request_id": pending["request_id"], "answers":[{"header":"database","selected":["SQLite"]}]});
    let key = format!("chat_call:{owner}:ask");
    let mut corrupt = chat.store.meta(&key)?;
    corrupt["value"]["request_id"] = json!(id());
    chat.store.write(|db| db.set_meta(&key, &corrupt))?;
    let err = chat
        .turn(Some(owner), None, None, Some(&response), false)
        .unwrap_err();
    assert!(err.to_string().contains("receipt"), "{err:#}");
    assert_eq!(chat.store.meta(&key)?, corrupt);
    let restored = chat.turn(Some(owner), None, None, None, false)?;
    assert_eq!(restored["decision"], pending["decision"]);
    Ok(())
}

#[test]
fn failed_parent_replays_only_its_current_delegation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let done = chat.turn(None, None, Some("retry failed parent"), None, false)?;
    assert_eq!(done["text"], "done");
    let parent = &done["tasks"][0];
    assert_eq!(parent["status"], "completed");
    let tasks = chat.store.read(|db| db.all(false))?;
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].generation, 2);
    assert_eq!(tasks[1].generation, 1);
    assert_eq!(parent["children"], json!([tasks[1].id]));
    Ok(())
}

#[test]
fn reopened_assistant_requires_a_new_answer_for_the_same_call() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let first = chat.turn(None, None, Some("ask child"), None, false)?;
    let owner = string(&first, "thread_id")?;
    let child = string(&first["decision"], "thread_id")?;
    let mut response = json!({"request_id":first["request_id"], "answers":[
        {"header":"database","selected":["SQLite"]}, {"header":"features","other":"backup"}]});
    let done = chat.turn(Some(owner), None, None, Some(&response), false)?;
    assert_eq!(done["tasks"][0]["status"], "completed");

    let second = chat.turn(Some(owner), None, Some("reopen"), None, false)?;
    assert_eq!(second["waiting"], true);
    assert_eq!(second["decision"]["thread_id"], child);
    assert_eq!(second["decision"]["generation"], 2);
    assert_eq!(second["decision"]["answers"], json!([]));
    assert_ne!(second["request_id"], first["request_id"]);
    assert!(
        chat.turn(Some(owner), None, None, Some(&response), false)
            .is_err()
    );
    response["request_id"] = second["request_id"].clone();
    let done = chat.turn(Some(owner), None, None, Some(&response), false)?;
    assert_eq!(done["text"], "integrated answer");
    Ok(())
}

fn pending_expert(chat: &Chat) -> Result<Value> {
    let path = chat.repo.join("team.json");
    fs::write(
        &path,
        r#"{"name":"Team","entry":"expert","roles":{"expert":{"prompt":"Review"}}}"#,
    )?;
    let snapshot = crate::workflow::config::load(&path)?;
    let initial = chat.set_team(None, Some((&snapshot, &["expert".into()])))?;
    chat.turn(
        Some(string(&initial, "thread_id")?),
        None,
        Some("ask expert"),
        None,
        false,
    )
}

#[test]
fn bare_message_references_use_the_caller_and_preserve_raw_replay() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let owner = start(&chat)?;
    chat.store.write(|db| {
        let mut root = Thread::root(db, &owner)?;
        let parent_message = root.message(db, "user", "source", json!({}))?;
        root.save(db)?;
        let assistant = root.delegate(&chat.repo, db, "assist", &json!({"task":"inspect"}))?;
        let caller = string(&assistant, "thread_id")?;
        let original = Thread::load(db, caller)?;
        let message = &original.inbox[0]["message_id"];
        let run =
            runs::begin(db, caller, None, &session_path(db.directory, caller), false)?.unwrap();
        let delegate = |references: Value| {
            let call = json!({"name":"delegate_task","call_id":"compare",
                "args":{"task":"compare","references":references}});
            calls::dispatch(&chat.repo, db, caller, &run.id, &call)
        };
        for invalid in [
            json!({}),
            json!({"message_id":parent_message}),
            json!({"thread_id":null,"message_id":message}),
        ] {
            assert!(delegate(json!([invalid])).is_err());
        }
        let explicit = json!({"thread_id":owner,"message_id":parent_message});
        let raw = json!([{"message_id":message},explicit]);
        let qualified = json!([{"thread_id":caller,"message_id":message},explicit]);
        let result = delegate(raw.clone())?;
        let task = db.get(string(&result.value, "task_id")?)?;
        assert_eq!(task.spec["references"], qualified);
        let child = Thread::load(db, string(&result.value, "thread_id")?)?;
        assert_eq!(child.inbox[0]["references"], qualified);
        assert_eq!(delegate(raw)?.value, result.value);
        assert!(delegate(qualified).is_err());
        assert!(
            child
                .delegate(&chat.repo, db, "repeat", &task.spec)
                .is_err()
        );
        Ok(())
    })
}

#[test]
fn ordinary_tools_only_reach_threads_in_the_callers_tree() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let other = start(&chat)?;
    let pending = pending_expert(&chat)?;
    let owner = string(&pending, "thread_id")?;
    let task = &pending["tasks"][0];
    let child = &task["thread_id"];
    chat.store.write(|db| {
        let root = Thread::root(db, owner)?;
        let sibling = root.delegate(&chat.repo, db, "sibling", &json!({"task":"sibling"}))?;
        for (caller, allowed) in [
            (other.as_str(), false),
            (string(&sibling, "thread_id")?, true),
        ] {
            let mut state = Thread::load(db, caller)?;
            if !allowed {
                state.message(db, "user", "query", json!({}))?;
                state.save(db)?;
            }
            let run =
                runs::begin(db, caller, None, &session_path(db.directory, caller), false)?.unwrap();
            let call = |name: &str, args: Value| {
                let request = json!({"name":name,"args":args,"call_id":id()});
                Ok::<_, anyhow::Error>(
                    calls::dispatch(&chat.repo, db, caller, &run.id, &request)?.value,
                )
            };
            for filter in [
                json!({}),
                json!({"role":"expert"}),
                json!({"task_id":task["task_id"]}),
                json!({"query":"ask"}),
            ] {
                let list = call("thread_list", filter)?;
                assert_eq!(
                    crate::array_items(&list["threads"]).any(|row| row["thread_id"] == *child),
                    allowed
                );
            }
            for (tool, args) in [
                ("task_status", json!({"task_id":task["task_id"]})),
                ("thread_read", json!({"thread_id":child,"view":"messages"})),
                ("thread_send", json!({"to":child,"message":"note"})),
                (
                    "delegate_task",
                    json!({"task":"compare","references":[{"thread_id":child}]}),
                ),
            ] {
                assert_eq!(call(tool, args).is_ok(), allowed, "{tool}");
            }
            assert!(
                call(
                    "task_cancel",
                    json!({"task_id":task["task_id"],"reason":"stop"})
                )
                .is_err()
            );
        }
        Ok(())
    })
}

#[test]
fn mismatched_assistant_owner_cannot_transfer_a_pending_decision() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let chat = setup(temp.path())?;
    let other = start(&chat)?;
    let pending = pending_expert(&chat)?;
    let owner = string(&pending, "thread_id")?;
    let child = string(&pending["decision"], "thread_id")?;
    let key = format!("chat_thread:{child}");
    let mut state = chat.store.meta(&key)?;
    state["owner"] = json!(other);
    chat.store.write(|db| db.set_meta(&key, &state))?;

    let answer = json!({"request_id":pending["request_id"],"answers":[{"header":"database","selected":["SQLite"]}]});
    assert!(
        chat.store
            .read(|db| Thread::root(db, &other)?.list(db, &json!({"role":"expert"})))
            .is_err()
    );
    let exposed = chat.store.read(|db| history(db, &other)).is_ok();
    let cleared = chat.set_team(Some(owner), None).is_ok();
    let answered = chat
        .turn(Some(&other), None, None, Some(&answer), false)
        .is_ok();
    assert_eq!((exposed, cleared, answered), (false, false, false));
    assert_eq!(chat.store.meta(&key)?, state);
    assert!(chat.store.meta(&format!("chat_thread:{owner}"))?["team"].is_object());
    Ok(())
}

#[test]
fn decisions_survive_restart_and_resume_the_requesting_thread_once() -> Result<()> {
    for (prompt, expected) in [("ask", "chosen"), ("ask child", "integrated answer")] {
        let temp = tempfile::tempdir()?;
        let chat = setup(temp.path())?;
        let owner = start(&chat)?;
        let pending = chat.turn(Some(&owner), None, Some(prompt), None, false)?;
        assert_eq!(pending["waiting"], true);
        assert_eq!(pending["decision"]["thread_id"] == owner, prompt == "ask");
        assert!(chat.set_team(Some(&owner), None).is_err());
        let request = &pending["request_id"];
        let partial = json!({"request_id":request,"answers":[{"header":"features","selected":["local"],"other":"backup"}]});
        let saved = chat.turn(Some(&owner), None, None, Some(&partial), false)?;
        assert_eq!(saved["waiting"], true);
        let chat = setup(temp.path())?;
        let restored = chat.turn(Some(&owner), None, None, None, false)?;
        assert_eq!(restored["decision"]["answers"][0]["other"], "backup");
        if prompt == "ask" {
            assert_eq!(restored["plan"][0]["step"], "test");
            assert!(chat.store.read(|db| db.all(false))?.is_empty());
        }
        let changed =
            json!({"request_id":request,"answers":[{"header":"features","selected":["cloud"]}]});
        assert!(
            chat.turn(Some(&owner), None, None, Some(&changed), false)
                .is_err()
        );
        let response =
            json!({"request_id":request,"answers":[{"header":"database","selected":["SQLite"]}]});
        let done = chat.turn(Some(&owner), None, None, Some(&response), false)?;
        assert_eq!(done["text"], expected);
        assert_ne!(done["waiting"], true);
        assert!(
            chat.turn(Some(&owner), None, None, Some(&response), false)
                .is_err()
        );
    }
    Ok(())
}
