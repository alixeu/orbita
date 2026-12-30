use super::*;

#[test]
fn returning_researchers_read_reports_and_delegate_only_while_authorized() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let task = store.write(task)?;
    let mut ctx = json!({"scheduler_purpose":"research.assigned","untrusted_ideas":[{"summary":"One report"}]});
    crate::orchestration::delegation::configure_workflow(&task, &mut ctx)?;
    let has = |context: &Value, name: &str| {
        tools("research_analyze", true, context)
            .iter()
            .any(|tool| tool["name"] == name)
    };
    assert!(has(&ctx, "read_submission"));
    assert!(has(&ctx, "delegate_task"));
    ctx["can_delegate"] = json!(false);
    assert!(has(&ctx, "read_submission"));
    assert!(!has(&ctx, "delegate_task"));
    ctx["can_delegate"] = json!(true);
    let mut independent = ctx.clone();
    independent["purpose"] = json!("independent");
    assert!(!has(&independent, "read_submission"));
    ctx["assignment"] = json!({"independent":true});
    assert!(!has(&ctx, "read_submission"));
    assert!(tools("research_analyze", true, &ctx).is_empty());
    Ok(())
}

pub(crate) fn staged_frame(task: &Task, phase: &str, questions: &[&str]) -> Result<Value> {
    let mut context = json!({});
    crate::orchestration::delegation::configure_workflow(task, &mut context)?;
    let args: Vec<_> = questions
        .iter()
        .map(|question| json!({"task":question, "role":"researcher"}))
        .collect();
    assignments::staged_dispatch(phase, &context, &args)
}

fn task(db: &Db<'_>) -> Result<Task> {
    db.add_fixture(
        &spec_from_text("简述标识约定")?,
        Value::Null,
        TaskMode::Brainstorming,
    )
}

// A local RPC peer returns natural-language replies. Its second answer depends
// on the persisted first exchange, and the mock has no access to a real model.
pub(crate) fn research_runtime(
    limit: u64,
    mode: &str,
) -> Result<(tempfile::TempDir, Runtime, Task, String, Value)> {
    use crate::{
        test_support::{init_repo, write_script},
        workspace::git_text,
    };
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    init_repo(&root)?;
    git_text(&root, &["commit", "--allow-empty", "-qm", "base"])?;
    let mock = root.join("pi");
    write_script(
        &mock,
        r#"#!/bin/sh
set -eu
if grep -q '"web_research":true' "$ORBITA_CONTEXT"; then
    test ! -e .git
else
    grep -q '"web_research":false' "$ORBITA_CONTEXT"
    test -f .git
    git rev-parse --is-inside-work-tree | grep -qx true
fi
prev=
for arg do
    case "$arg" in --no-tools|--no-builtin-tools) exit 10 ;; esac
    if test "$prev" = --tools; then tools=$arg; fi
    if test "$prev" = --session; then session=$arg; touch "$session"; fi
    prev=$arg
done
for tool in read write edit bash grep find ls; do
    case ",$tools," in *",$tool,"*) ;; *) exit 11 ;; esac
done
IFS= read -r state
IFS= read -r commands
printf '%s\n' '{"type":"response","id":"get_commands","success":true,"data":{"commands":[{"name":"orbita-protocol","source":"extension"}]}}'
printf '{"type":"response","id":"get_state","success":true,"data":{"sessionFile":"%s","sessionId":"fixture","model":{"provider":"test","id":"model"}}}\n' "$session"
IFS= read -r frame
event_id=$(printf '%s' "$frame" | sed -n 's/.*orbita-protocol \([^ ]*\) .*/\1/p')
if test -n "$event_id"; then
    printf '%s\n' '{"type":"response","id":"prompt","success":true,"data":{"disposition":"handled"}}'
    printf '{"type":"message_end","message":{"role":"custom","customType":"pi-loop.event","details":{"id":"%s"}}}\n' "$event_id"
else
    printf '%s\n' '{"type":"response","id":"prompt","success":true,"data":{"disposition":"started"}}'
fi
guide="$frame"
case "$guide" in
    *再次提问*) case "$frame" in *第一次答复*) reply=第二次答复 ;; *) exit 8 ;; esac ;;
    *首次提问*) reply=第一次答复 ;;
    *复用会话*)
        test -s "$session"
        case "$frame" in *共享材料*|*manager_session_file*) exit 7 ;; esac
        reply=已复用 ;;
    *独立会话*)
        test ! -s "$session"
        case "$frame" in *内部讨论*) exit 9 ;; esac
        reply=已隔离 ;;
    *保存状态*) printf '%s\n' '{"type":"session","id":"fixture"}' '{"type":"message","id":"first","message":{"role":"assistant","content":[{"type":"text","text":"内部讨论"}]}}' >> "$session"; reply=内部讨论 ;;
    *) reply=初始研究 ;;
esac
printf '{"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"%s"}]}}\n' "$reply"
printf '%s\n' '{"type":"agent_settled","aborted":false}'
"#,
        0o700,
    )?;
    fs::write(
        root.join(".loop.toml"),
        format!(
            "[project]\nallowed_paths=['src/**']\n[pi]\nbinary={mock:?}\n[run]\ntask_session_limit={limit}\n[checks.unit]\nargv=['true']\n"
        ),
    )?;
    let rt = Runtime::for_test(&root)?;
    let base = rt.base()?.unwrap();
    let (owner, run) = rt.store.write(|db| {
        let owner = task(db)?;
        let mut frame = staged_frame(&owner,"brainstorm_overall",&["核对前导零","核对导出原文"])?;
        frame["summary"] = json!("共享材料");
        for job in frame["analysts"].as_array_mut().unwrap() {
            job["assignment_generation"] = json!(0);
        }
        let owner = db.test_transition(
            &owner,
            "brainstorm_plan",
            "framed",
            patch(
                &owner.data,
                json!({
                    "work_state":{"step":"analyze","epoch":1,"stalled":0},"research_frame":frame,"research_base":base,
                    "research_outline":{"summary":"共享材料","scale":{"mode":mode}}
                }),
            ),
            json!({}),
        )?;
        let run = db.start(&owner)?;
        Ok((owner, run))
    })?;
    let input = json!({"role_model":"researcher","assignment":owner.data["research_frame"]["analysts"][0],"role_id":"analyst-0","base":base,
        "version":version(&owner)?,"spec":owner.spec,"workflow":"delivery","untrusted_framing":owner.data["research_frame"],"operator_guidance":[]});
    Ok((dir, rt, owner, run, input))
}

#[test]
fn findings_reach_live_and_late_recipients_without_exposing_other_material() -> Result<()> {
    use assignments::coordination::Mailbox;
    let (_dir, rt, task, run, input) = research_runtime(10, "standard")?;
    let open = |role: &'static str| patch(&input, json!({"role_id":role}));
    let peer = open("analyst-1");
    use crate::orchestration::{dag, mailbox, model::WorkState};
    let (sender, receiver) = rt.store.write(|db| {
        let jobs = input["untrusted_framing"]["analysts"].as_array().unwrap();
        dag::sync_research_plan(db, &task, Some(&run), jobs, &[], false)?;
        let sender = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
        let receiver = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
        dag::transition_state(
            db,
            &task,
            Some(&run),
            &receiver.node_id,
            WorkState::Working,
            "started",
        )?;
        Ok((sender, receiver))
    })?;
    let send = |id: &str, to: &str| {
        crate::workflow::tools::call(
            &rt,
            &task,
            &run,
            "research_analyze",
            &json!({"orch_node_id":sender.node_id,"assignment_generation":sender.generation}),
            &json!({"name":"thread_send","session_id":"first","call_id":id,
                "args":{"to":to,"message":"证据已被撤回"}}),
        )
    };
    let sent = send("one", &receiver.node_id)?;
    assert_eq!(sent["delivery"], "steer");
    assert_eq!(send("one", &receiver.node_id)?, sent);
    assert!(send("self", &sender.node_id).is_err());
    assert!(send("review", "reviewer").is_err());
    rt.store.write(|db| {
        let queued = serde_json::from_value(
            json!({"to":receiver.node_id,"kind":"finding","message":"下轮补交","delivery":"queue"}),
        )?;
        mailbox::send_message(
            db,
            &task,
            Some(&run),
            &sender.node_id,
            sender.generation,
            Some("first"),
            &queued,
        )?;
        let live = mailbox::pull_live_steer(db, &receiver.node_id, receiver.generation, 0)?;
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].body, "证据已被撤回");
        assert!(
            mailbox::pull_live_steer(db, &receiver.node_id, receiver.generation, live[0].id)?
                .is_empty()
        );
        assert!(
            mailbox::pull_live_steer(db, &receiver.node_id, receiver.generation + 1, 0).is_err()
        );
        Ok(())
    })?;
    assert_eq!(
        rt.store.task_events(&task, "orch_message_sent", 10)?.len(),
        2
    );
    let retry = rt.store.write(|db| {
        db.abandon(&run)?;
        let retry = db.start(&task)?;
        dag::transition_state(
            db,
            &task,
            Some(&retry),
            &receiver.node_id,
            WorkState::Pending,
            "interrupted",
        )?;
        Ok(retry)
    })?;
    assert!(
        send("late", &receiver.node_id)
            .unwrap_err()
            .is::<StaleTask>()
    );
    let mut restored = json!({});
    let mut reopened =
        Mailbox::open(&rt, &task, &retry, "research_analyze", &peer, &mut restored)?.unwrap();
    assert_eq!(restored["untrusted_findings"].as_array().unwrap().len(), 2);
    assert!(reopened.steer()?.is_none());
    for phase in ["brainstorm_synthesize", "brainstorm_verify"] {
        let mut later = json!({});
        assert!(
            Mailbox::open(
                &rt,
                &task,
                &retry,
                phase,
                &open("research_lead"),
                &mut later
            )?
            .is_none()
        );
        assert_eq!(later["untrusted_findings"], restored["untrusted_findings"]);
    }
    for changes in [
        json!({"research_outline":{"scale":{"mode":"independent"}}}),
        json!({"operator_guidance":[{"node":"analyst-0","text":"仅限本分工"}]}),
    ] {
        let mut isolated = task.clone();
        isolated.data = patch(&isolated.data, changes);
        let mut private = json!({});
        assert!(
            Mailbox::open(
                &rt,
                &isolated,
                &retry,
                "research_analyze",
                &peer,
                &mut private
            )?
            .is_none()
        );
        assert!(private["untrusted_findings"].is_null());
        assert!(assignments::coordination::isolated(&isolated));
    }
    for (key, value) in [("version", json!(2)), ("base", json!("another"))] {
        let mut other = peer.clone();
        other[key] = value;
        let mut fresh = json!({});
        assert!(
            Mailbox::open(&rt, &task, &retry, "research_analyze", &other, &mut fresh)?.is_none()
        );
        assert!(fresh["untrusted_findings"].is_null());
    }
    Ok(())
}

fn consult(rt: &Runtime, owner: &Task, run: &str, input: &Value, question: &str) -> Result<String> {
    let context = patch(
        input,
        json!({
            "role_id":"research_lead", "researcher":input["role_id"],
            "overall_plan":owner.data["research_outline"],
            "untrusted_prior_analysis":{"role":input["assignment"]["title"],
                "result":{"status":"consult","summary":"Cross-assignment coordination","question":question}}
        }),
    );
    let reply = assignments::saved_contribution(
        rt,
        owner,
        run,
        &rt.root,
        "research_supervise",
        "research_lead",
        &context,
    )?;
    assert_eq!(reply.result["status"], "guide");
    Ok(string(&reply.result, "instruction")?.to_owned())
}

#[test]
fn clarification_waits_for_a_real_decision_and_never_approves_the_draft() -> Result<()> {
    for explicit in [false, true] {
        clarification_replay(explicit)?;
    }
    Ok(())
}

fn clarification_replay(explicit: bool) -> Result<()> {
    use crate::workflow::{decision, tools};
    let (_dir, rt, owner, run, input) = research_runtime(2, "standard")?;
    let node = rt.store.write(|db| {
        use crate::orchestration::dag;
        let jobs = input["untrusted_framing"]["analysts"].as_array().unwrap();
        dag::sync_research_plan(db, &owner, Some(&run), jobs, &[], false)?;
        dag::find_research_node(db, &owner, "analyst-0")?.context("Missing researcher.")
    })?;
    let context = patch(&input, json!({"orch_node_id":node.node_id}));
    let mut call = json!({"name":"request_decision","session_id":"caller","call_id":"scope",
        "args":{"questions":[{"header":"范围","question":"保留前导零吗？","options":[{"label":"保留"},{"label":"移除"}]}]}});
    let mut replay = call.clone();
    replay["call_id"] = json!("scope-retry");
    let with_default = if explicit { &mut call } else { &mut replay };
    with_default["args"]["questions"][0]["multiSelect"] = json!(false);
    let ask =
        |task: &Task, run: &str| tools::call(&rt, task, run, "research_analyze", &context, &call);
    let first = ask(&owner, &run)?;
    assert_eq!(first["waiting"], true);
    assert_eq!(first["thread_id"], node.node_id);
    assert_eq!(first["assignment_generation"], node.generation);
    assert_eq!(first["session_id"], "caller");
    assert_eq!(ask(&owner, &run)?, first);
    let waiting = decision::park(&rt, &owner, &run)?;
    assert_eq!(waiting.phase, "waiting");
    assert_eq!(decision::pending(&rt, &waiting)?, first);
    assert!(ask(&owner, &run).unwrap_err().is::<StaleTask>());
    let answer = if explicit {
        json!([{"header":"范围","other":"Use the source format"}])
    } else {
        json!([{"header":"范围","selected":["保留"],"other":null}])
    };
    let receipt = decision::answer(&rt, &waiting, string(&first, "request_id")?, &answer)?;
    assert_eq!(receipt["waiting"], false);
    let resumed = rt.store.get(&owner.id)?;
    assert_eq!(resumed.phase, owner.phase);
    assert_eq!(resumed.data["work_state"], owner.data["work_state"]);
    assert!(resumed.data["brainstorm_decision"].is_null());
    let retry = rt.store.write(|db| db.start(&resumed))?;
    assert_eq!(ask(&resumed, &retry)?, receipt);
    let repeated = tools::call(&rt, &resumed, &retry, "research_analyze", &context, &replay)?;
    assert_eq!(repeated, receipt);
    let mut exact = call.clone();
    exact["call_id"] = json!("scope-exact");
    assert_eq!(
        decision::request(&rt, &resumed, &retry, &context, &exact)?,
        receipt
    );
    for answers in [json!([]), json!([{"header":"范围","selected":["Unknown"]}])] {
        let mut corrupt = receipt.clone();
        corrupt["answers"] = answers;
        rt.store
            .write(|db| db.event("decision_answered", corrupt, Some(&owner), Some(&run)))?;
        for request in [&replay, &exact, &call] {
            decision::request(&rt, &resumed, &retry, &context, request).unwrap_err();
        }
    }
    assert_eq!(
        rt.store
            .task_events(&owner, "decision_requested", 10)?
            .len(),
        1
    );
    assert_eq!(
        rt.store.task_events(&owner, "decision_resumed", 10)?.len(),
        1
    );
    assert!(rt.store.pi_sessions(&owner.id)?.is_empty());
    Ok(())
}

#[test]
fn supervisor_guidance_replays_after_restart_without_charging_again() -> Result<()> {
    let (_dir, rt, owner, run, input) = research_runtime(2, "standard")?;
    let ask = |run: &str, text: &str| consult(&rt, &owner, run, &input, text);
    std::thread::scope(|scope| -> Result<()> {
        let first = scope.spawn(|| ask(&run, "首次提问？"));
        assert!(ask(&run, "首次提问？")?.contains("第一次答复"));
        assert!(first.join().unwrap()?.contains("第一次答复"));
        Ok(())
    })?;
    assert!(ask(&run, "再次提问？")?.contains("第二次答复"));
    let turns = rt.store.task_events(&owner, "research_dialogue", 10)?;
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1]["data"]["question"], "首次提问？");
    let answer = &turns[0]["data"];
    assert_eq!(answer["sender"], "research_lead");
    assert_eq!(answer["recipient"], "researcher-0");
    assert_eq!(answer["question"], "再次提问？");
    assert!(answer["session_id"].is_string());
    let retry = rt.store.write(|db| {
        db.abandon(&run)?;
        db.start(&db.get(&owner.id)?)
    })?;
    assert!(ask(&run, "首次提问？").unwrap_err().is::<StaleTask>());
    assert!(ask(&retry, "首次提问？")?.contains("第一次答复"));
    let sessions = rt.store.pi_sessions(&owner.id)?;
    assert_eq!(sessions.len(), 2);
    assert!(sessions[0]["data"]["session_file"].is_string());
    assert_eq!(
        sessions[0]["data"]["session_file"],
        sessions[1]["data"]["session_file"]
    );
    assert_eq!(
        rt.store.read(|db| db.research_outcomes(&owner))?["sessions"],
        2
    );
    let turns = rt.store.read(|db| db.dialogue(&owner, false, -1))?;
    assert_eq!(
        turns
            .iter()
            .filter(|t| t["kind"] == "research_dialogue")
            .count(),
        2
    );
    assert_eq!(turns.iter().filter(|t| t["status"] == "guide").count(), 2);
    // A fresh question can still reach the lead after two recorded starts.
    ask(&retry, "New question")?;
    assert_eq!(rt.store.pi_sessions(&owner.id)?.len(), 3);
    Ok(())
}

#[test]
fn lead_resumes_one_recording_except_for_independent_assignments() -> Result<()> {
    for mode in ["standard", "independent"] {
        let (_dir, rt, owner, run, input) = research_runtime(3, mode)?;
        let other = patch(
            &input,
            json!({"role_model":"researcher","assignment":owner.data["research_frame"]["analysts"][1],"role_id":"analyst-1"}),
        );
        let ask = |input: &Value, text: &str| consult(&rt, &owner, &run, input, text);
        assert_eq!(ask(&input, "保存状态")?, "内部讨论");
        if mode == "standard" {
            assert_eq!(ask(&other, "复用会话")?, "已复用");
        } else {
            assert_eq!(ask(&other, "独立会话")?, "已隔离");
        }
        assert_eq!(ask(&input, "复用会话")?, "已复用");
        let sessions = rt.store.pi_sessions(&owner.id)?;
        let file = |idx: usize| &sessions[idx]["data"]["session_file"];
        assert_eq!(file(0), file(2));
        assert_eq!(file(0) == file(1), mode == "standard");
    }
    Ok(())
}

#[test]
fn compatible_manager_recording_survives_a_new_run() -> Result<()> {
    let (_dir, rt, owner, run, input) = research_runtime(2, "standard")?;
    let ask = |run: &str, text: &str| consult(&rt, &owner, run, &input, text);
    assert_eq!(ask(&run, "保存状态")?, "内部讨论");
    let retry = rt.store.write(|db| {
        db.abandon(&run)?;
        db.start(&db.get(&owner.id)?)
    })?;
    assert_ne!(run, retry);
    assert_eq!(ask(&retry, "复用会话")?, "已复用");
    let sessions = rt.store.pi_sessions(&owner.id)?;
    assert_eq!(sessions.len(), 2);
    assert_eq!(
        sessions[0]["data"]["session_file"],
        sessions[1]["data"]["session_file"]
    );
    Ok(())
}

#[test]
fn oversized_recording_rotates_and_recovers_the_previous_answer() -> Result<()> {
    let (_dir, rt, owner, run, input) = research_runtime(3, "standard")?;
    let ask = |text: &str| consult(&rt, &owner, &run, &input, text);
    assert_eq!(ask("首次提问")?, "第一次答复");
    let sessions = rt.store.pi_sessions(&owner.id)?;
    let file = string(&sessions[0]["data"], "session_file")?;
    fs::OpenOptions::new()
        .write(true)
        .open(file)?
        .set_len(2_000_001)?;
    assert_eq!(ask("再次提问")?, "第二次答复");
    let sessions = rt.store.pi_sessions(&owner.id)?;
    assert_eq!(sessions.len(), 2);
    assert_ne!(
        sessions[1]["data"]["session_file"],
        sessions[0]["data"]["session_file"]
    );
    assert_eq!(sessions[0]["data"]["logical_thread"], "research_lead");
    assert_eq!(
        sessions[1]["data"]["logical_thread"],
        sessions[0]["data"]["logical_thread"]
    );
    Ok(())
}

#[test]
fn consult_requires_explicit_guidance_and_supports_followup() -> Result<()> {
    let consult = json!({"status":"consult","summary":"发现材料冲突","question":"哪项约束优先？"});
    let context = json!({"untrusted_prior_analysis":{"result":consult}});
    let report = json!({"untrusted_prior_analysis":{"result":{"status":"evidence"}}});
    assert!(complete("research_supervise", true, &report, "可以通过", &[]).is_err());
    let accept = json!({"status":"accept","summary":"已读"});
    assert!(validate("research_supervise", &accept, true, &context).is_err());
    let guide = json!({"status":"guide","summary":"遵循硬约束","instruction":"核实时间边界"});
    validate("research_supervise", &guide, true, &context)?;
    let followup = json!({"assignment":{"title":"分析"},"lead_guidance":guide});
    let result = json!({"status":"evidence","summary":"核对结果","notes":"多行 Markdown 正文\n".repeat(800)});
    validate("research_analyze", &result, true, &followup)?;
    Ok(())
}

#[test]
fn web_reports_count_deliveries_independently_of_evidence_status() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let task = task(db)?;
        for status in ["researched", "partial", "unavailable"] {
            db.event(
                "web_research_result",
                json!({"mode":"delegate","report":{"status":status}}),
                Some(&task),
                Some("run"),
            )?;
        }
        assert_eq!(db.research_outcomes(&task)?["web_reports"], 3);
        Ok(())
    })
}

#[test]
fn parallel_roles_keep_missing_partial_and_unattributable_session_costs() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let task = task(db)?;
        let other = db.add_local(&crate::settings::spec_from_text("other")?,Value::Null)?;
        assert!(db.research_outcomes(&other)?.is_null());
        db.event("pi_session",json!({"role":"other","session_id":"other"}),Some(&other),Some("run"))?;
        for (name,id) in [("same","a"),("same","b"),("interrupted","c"),("handshake","d")] {
            db.event("pi_session",json!({"role":name,"session_id":id}),Some(&task),Some("run"))?;
            if name != "handshake" {
                for kind in ["loop_prompt_sent","agent_start"] {
                    db.event("pi_trace",json!({"loop_role":name,"loop_session_role":name,"loop_session_id":id,"type":kind}),Some(&task),Some("run"))?;
                }
            }
        }
        for (model,usage) in [("a",json!({"totalTokens":8})),("b",json!({"input":3})),("b",Value::Null)] {
            db.event("pi_trace",json!({"type":"message_end","loop_role":"same","loop_session_role":"same","loop_session_id":model,"message":{"role":"assistant","model":model,"usage":usage}}),Some(&task),Some("run"))?;
        }
        assert_eq!(db.agent_usage(Some(&task.id))?.totals.unreported_runs,1);
        let report = db.research_outcomes(&task)?;
        assert_eq!(report["sessions"],4);
        assert_eq!(report["tokens"]["total"],11);
        assert_eq!(report["tokens"]["unreported_runs"],2);
        assert_eq!(report["tokens"]["unreported_messages"],1);
        assert_eq!(report["tokens"]["partial_messages"],2);
        let roles = report["roles"].as_array().unwrap();
        assert_eq!(roles.len(),3);
        assert_eq!(roles[0]["tokens"]["unreported_runs"],1);
        assert_eq!(roles[1]["tokens"]["unreported_runs"],1);
        assert_eq!(roles[2]["sessions"],2);
        assert_eq!(roles[2]["tokens"]["total"],11);
        assert_eq!(report["approvals"],0);
        // One completed assistant cannot account for both same-name handshakes.
        for id in ["first","second"] {
            db.event("pi_session", json!({"role":"same","session_id":id}), Some(&task), Some("retry"))?;
        }
        let partial = json!({"type":"message_end","loop_role":"same","loop_session_role":"same","loop_session_id":"first","message":{"role":"assistant","usage":{"totalTokens":3}}});
        db.event("pi_trace",partial,Some(&task),Some("retry"))?;
        let retry = db.research_outcomes(&task)?;
        assert_eq!(retry["tokens"]["total"],14);
        assert_eq!(retry["tokens"]["unreported_runs"],3);
        assert_eq!(retry["roles"][2]["tokens"]["unreported_runs"],1);
        Ok(())
    })
}
