mod stop;

use super::*;
use crate::test_support::{local_runtime, write_script};
use crate::workflow::config;
use std::{
    fs,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const TRANSCRIPT: &str = r#"{"type":"session","version":3,"id":"source"}
{"type":"message","id":"u","parentId":null,"message":{"role":"user","content":"goal"}}
{"type":"message","id":"a","parentId":"u","message":{"role":"assistant","content":[{"type":"text","text":"candidate"}]}}
"#;

// Only the Pi process is replaced. The production dispatcher, snapshot, command
// transport, usage events, scheduling and SQLite transactions all run here.
fn setup(root: &Path) -> Result<(Runtime, Task, String)> {
    let mut rt = local_runtime(
        root,
        "[pi]\nmodel='fixture/test'\n[checks.unit]\nargv=['true']\n",
    )?;
    let pi = root.join("pi");
    write_script(
        &pi,
        r#"#!/usr/bin/env node
const fs=require('fs');
const q=JSON.parse(fs.readFileSync(process.env.ORBITA_CONTEXT));
fs.appendFileSync('calls', JSON.stringify(fs.readFileSync(q.session_file,'utf8'))+'\n');
const start=Date.now();
while (fs.existsSync('hold') && Date.now()-start < 4000) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10);
console.log(JSON.stringify({type:'orbita_sample',model:q.model,stopReason:'stop',text:fs.readFileSync('reply','utf8'),usage:{input:2,output:1,totalTokens:3}}));
"#,
        0o700,
    )?;
    rt.settings.pi_bin = pi.to_string_lossy().into_owned();
    fs::write(root.join("source.jsonl"), TRANSCRIPT)?;
    let path = root.join("workflow.json");
    fs::write(&path,json!({"name":"development","entry":"developer","hooks":{
        "before_workflow":[{"handler":"github_sync","async":true}],
        "after_workflow":[{"handler":"github_sync","async":true}]},
            "roles":{"implementer":{"prompt":"Implement","hooks":{"after_agent":[{"handler":"run_checks"}]}},"web_researcher":{"prompt":"Research","web_search":true},"developer":{"prompt":"Develop","hooks":{
        "after_agent":[{"handler":"sample","prompt":"Verify the candidate."},{"handler":"run_checks"},{"handler":"agent:code_reviewer"}],
        "after_tool":[{"tool":"read","handler":"sample","prompt":"Check the read result."},
                      {"tool":"update_plan","handler":"sample","prompt":"Suggest an improvement.","async":true}]}},"code_reviewer":{"prompt":"Review"}}}).to_string())?;
    let snapshot = config::load(&path)?;
    let (task, run) = rt.store.write(|db| {
        let task = db.add_local(
            &crate::settings::spec_from_text("Implement recovery")?,
            json!({"agent_workflow":snapshot}),
        )?;
        let task = db.test_transition(&task, "implement", "planned", Value::Null, Value::Null)?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    Ok((rt, task, run))
}

fn emit(rt: &Runtime, task: &Task, run: &str, ctx: Value) -> Result<()> {
    let event = if ctx["tool"].is_string() {
        "after_tool"
    } else {
        "after_agent"
    };
    agent(
        rt,
        task,
        run,
        "implement",
        &crate::patch(&json!({"session_id":"source"}), ctx),
        event,
        &rt.root.join("source.jsonl"),
        &rt.root,
        "fixture/test",
    )
}

#[test]
fn rejection_replays_to_author_once_and_only_a_new_candidate_reaches_the_engine() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    let reply = rt.root.join("reply");
    fs::write(&reply, r#"{"passed":false,"feedback":"missing recovery"}"#)?;
    let events = |kind| rt.store.task_events(&task, kind, 100);
    for _ in 0..2 {
        let error = emit(&rt, &task, &run, json!({"candidate":"first"})).unwrap_err();
        assert_eq!(
            error.downcast_ref::<RevisionRequired>().unwrap().0,
            "missing recovery"
        );
    }
    assert!(events("workflow_engine_handoff")?.is_empty());
    assert_eq!(events("workflow_hook")?.len(), 1);
    assert!(feedback(&rt, &task, "review", &json!({}))?.is_none());
    let notes = feedback(&rt, &task, "implement", &json!({}))?.unwrap();
    assert_eq!(notes[0]["feedback"], "missing recovery");
    assert!(feedback(&rt, &task, "implement", &json!({}))?.is_none());
    fs::write(&reply, "not a verdict")?;
    assert!(
        !emit(&rt, &task, &run, json!({"candidate":"second"}))
            .unwrap_err()
            .is::<RevisionRequired>()
    );
    assert_eq!(
        events("workflow_hook")?[0]["data"]["receipt"]["state"],
        "fault"
    );
    assert!(feedback(&rt, &task, "implement", &json!({}))?.is_none());
    assert!(events("workflow_engine_handoff")?.is_empty());
    fs::write(&reply, r#"{"passed":true}"#)?;
    for _ in 0..2 {
        emit(&rt, &task, &run, json!({"candidate":"third"}))?;
    }
    let handoffs = events("workflow_engine_handoff")?;
    assert_eq!(handoffs.len(), 1);
    assert_eq!(
        handoffs[0]["data"]["stages"],
        json!(["run_checks", "agent:code_reviewer"])
    );
    assert_eq!(
        events("workflow_hook")?[0]["data"]["receipt"]["state"],
        "waiting"
    );
    assert!(!crate::engine::review_matches(
        &rt.store.get(&task.id)?,
        &rt.settings.policy
    ));
    let traces = events("pi_trace")?;
    assert_eq!(traces.len(), 3);
    assert!(
        traces
            .iter()
            .all(|trace| trace["run_id"] == run && trace["data"]["message"]["usage"]["input"] == 2)
    );
    assert_eq!(
        fs::read_to_string(rt.root.join("calls"))?.lines().count(),
        3
    );
    Ok(())
}

fn wait_until(mut condition: impl FnMut() -> Result<bool>) -> Result<()> {
    let start = Instant::now();
    while !condition()? {
        ensure!(
            start.elapsed() < Duration::from_secs(6),
            "background hook did not settle"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[test]
fn plan_hint_is_frozen_nonblocking_recoverable_and_discarded_after_a_plan_change() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    let plan = |version| {
        rt.store.record_todo_list(
            &task,
            &run,
            "implement",
            &task.id,
            None,
            &json!([{"text":format!("plan {version}"),"status":"in_progress"}]),
        )
    };
    let tool = |version| json!({"tool":"update_plan","tool_call_id":format!("plan-{version}"),"tool_result":{"saved":version}});
    fs::write(rt.root.join("reply"), "check recovery")?;
    fs::write(rt.root.join("hold"), "")?;
    assert!(plan(2)?);
    emit(&rt, &task, &run, tool(2))?;
    let calls = rt.root.join("calls");
    wait_until(|| Ok(calls.exists()))?;
    assert!(
        rt.store
            .task_events(&task, "workflow_hook_result", 10)?
            .is_empty()
    );
    assert!(plan(3)?);
    fs::remove_file(rt.root.join("hold"))?;
    wait_until(|| {
        Ok(rt
            .store
            .task_events(&task, "workflow_hook_result", 10)?
            .len()
            == 1)
    })?;
    assert_eq!(
        rt.store.task_events(&task, "workflow_hook_result", 1)?[0]["data"]["state"],
        "stale"
    );
    assert!(feedback(&rt, &task, "implement", &json!({}))?.is_none());
    // Simulate exit after enqueue. Recovery must not read the now changed live file.
    rt.stop.store(true, Ordering::Release);
    let mut event = tool(3);
    event["references"] = json!([{"thread_id":"private-thread"}]);
    emit(&rt, &task, &run, event)?;
    let pending: Value = rt.store.read(|db| {
        Ok(db.scalar(
            "SELECT value FROM metadata WHERE key GLOB 'workflow:pending:*'",
            [],
        )?)
    })?;
    assert!(!pending.to_string().contains("private-thread"));
    fs::write(rt.root.join("source.jsonl"), "corrupt live session")?;
    let fresh = rt.research_runtime();
    recover(&fresh)?;
    recover(&fresh)?;
    wait_until(|| {
        Ok(rt
            .store
            .task_events(&task, "workflow_hook_result", 10)?
            .len()
            == 2)
    })?;
    emit(&fresh, &task, &run, tool(3))?;
    let notes = feedback(&fresh, &task, "implement", &json!({}))?.unwrap();
    assert_eq!(notes[0]["feedback"], "check recovery");
    assert!(feedback(&fresh, &task, "implement", &json!({}))?.is_none());
    let history = fs::read_to_string(calls)?;
    assert_eq!(history.lines().count(), 2);
    assert!(history.lines().last().unwrap().contains("plan-3"));
    assert_eq!(rt.store.task_events(&task, "pi_trace", 10)?.len(), 2);
    assert_eq!(rt.store.read(|db| db.all(false))?.len(), 1);
    Ok(())
}

#[test]
fn delegation_hooks_journal_the_exact_target_and_run_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, _, _) = setup(dir.path())?;
    let hook = json!({"handler":"sample","name":"Inspect","tool":"delegate_task","target":"peer","prompt":"Check the request."});
    let snapshot=config::load_text(Path::new("delegation.json"),&json!({
        "name":"Scoped","entry":"lead","roles":{
            "lead":{"prompt":"Plan","self_call_limit":1,"delegates":[],"wait_for":["peer"],"hooks":{"after_agent":[{"handler":"run_checks"},{"handler":"agent:peer"}],"before_tool":[hook],"after_tool":[hook]}},
            "peer":{"prompt":"Review"}
        }
    }).to_string())?;
    crate::workflow::validate_for_task(
        &snapshot,
        crate::store::TaskMode::Development,
        &rt.settings,
    )?;
    let (task, run) = rt.store.write(|db| {
        let task = db.add_local(
            &crate::settings::spec_from_text("Check delegation")?,
            json!({"agent_workflow":snapshot, "delegation_enabled":true}),
        )?;
        let task = db.test_transition(&task, "plan", "planning", task.data.clone(), json!({}))?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    fs::write(rt.root.join("reply"), r#"{"passed":true}"#)?;
    let capabilities = |mut context: Value, available: bool| -> Result<Value> {
        crate::orchestration::delegation::configure_workflow(&task, &mut context)?;
        let mut schemas = crate::workflow::tools::schemas(&task);
        schemas.extend(crate::pi::development_tools("plan", &context));
        let names = schemas
            .iter()
            .filter_map(|s| s["name"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(names.contains(&"delegate_task"), available);
        let caps = crate::workflow::tools::call_with_tools(
            &rt,
            &task,
            &run,
            "plan",
            &context,
            &json!({"name":"orchestrator_capabilities","args":{},"call_id":format!("caps-{available}")}),
            &names,
        )?;
        assert_eq!(caps["tools"], json!(names));
        if available {
            assert_eq!(
                caps["roles"],
                json!([
                    {"id":"lead","name":"lead","preferred":false,"wait_required":false},
                    {"id":"peer","name":"peer","preferred":false,"wait_required":true}
                ])
            );
            assert_eq!(caps["delegation"]["tool"], "delegate_task");
            assert_eq!(caps["delegation"]["role_required"], false);
        } else {
            assert_eq!(
                caps["roles"],
                json!([{"id":"lead","name":"lead"},{"id":"peer","name":"peer"}])
            );
            assert_eq!(caps.get("delegation"), Some(&Value::Null));
        }
        Ok(context)
    };
    // Integration planning reopens the candidate without another split.
    capabilities(json!({"integration_candidate":"candidate"}), false)?;
    let context = capabilities(json!({}), true)?;
    let parse = |args: Value| crate::orchestration::delegation::parse(&context, &args);
    assert_eq!(parse(json!({"task":"Check"}))?, "");
    assert_eq!(parse(json!({"task":"Check","role":"lead"}))?, "lead");
    assert!(parse(json!({"task":"Check","role":"missing"})).is_err());
    assert!(
        crate::orchestration::delegation::validate_workflow_assignment(
            &context,
            &json!({"role":"lead","workflow_role":"peer"}),
        )
        .is_err()
    );
    assert_eq!(parse(json!({"task":"Check","role":"peer"}))?, "peer");
    assert!(parse(json!({"task":"Check","role":"peer","mode":"async"})).is_err());
    assert_eq!(
        parse(json!({"task":"Check","role":"peer","mode":"wait"}))?,
        "peer"
    );
    let matched = json!({"role":"peer","task":"private"});
    assert_eq!(parse(matched.clone())?, "peer");
    for (id, args) in [
        ("absent", json!({"task":"peer"})),
        ("other", json!({"role":"lead","task":"Check"})),
        ("matched", matched.clone()),
        ("matched", matched),
    ] {
        let mut ctx = json!({"session_id":"source","tool":"delegate_task","tool_call_id":id,"tool_args":args});
        for event in ["before_tool", "after_tool"] {
            if event == "after_tool" {
                ctx["tool_result"] = json!({"role":"peer","text":"done"});
            }
            agent(
                &rt,
                &task,
                &run,
                "plan",
                &ctx,
                event,
                &rt.root.join("source.jsonl"),
                &rt.root,
                "fixture/test",
            )?;
        }
    }
    let events = rt.store.task_events(&task, "workflow_hook", 10)?;
    assert_eq!(events.len(), 2);
    for name in ["before_tool", "after_tool"] {
        let data = &events
            .iter()
            .find(|row| row["data"]["event"] == name)
            .unwrap()["data"];
        assert_eq!(data["tool_call_id"], "matched");
        assert!(data.get("parent_tool_call_id").is_none());
        assert_eq!(data["target"], "peer");
        assert!(!data.to_string().contains("private"));
    }
    assert_eq!(
        fs::read_to_string(rt.root.join("calls"))?.lines().count(),
        2
    );
    Ok(())
}

#[test]
fn sync_tool_sample_sees_the_saved_result_without_touching_the_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    fs::write(rt.root.join("reply"), r#"{"passed":true}"#)?;
    let call = json!({"tool":"read","tool_call_id":"read-42", "parent_tool_call_id":"script", "tool_result":{"text":"verified content"}});
    emit(&rt, &task, &run, call.clone())?;
    emit(&rt, &task, &run, call)?;
    let calls = fs::read_to_string(rt.root.join("calls"))?;
    assert_eq!(calls.lines().count(), 1);
    assert!(calls.contains("read-42") && calls.contains("verified content"));
    let hooks = rt.store.task_events(&task, "workflow_hook", 10)?;
    let event = hooks
        .iter()
        .find(|row| row["data"]["tool_call_id"] == "read-42")
        .unwrap();
    assert_eq!(event["data"]["parent_tool_call_id"], "script");
    assert!(!event.to_string().contains("verified content"));
    assert_eq!(
        fs::read_to_string(rt.root.join("source.jsonl"))?,
        TRANSCRIPT
    );
    assert_eq!(
        rt.store
            .read(|db| Ok(db.agent_usage(Some(&task.id))?.totals.total))?,
        3
    );
    fs::write(rt.root.join("reply"), r#"{"passed":false,"passed":true}"#)?;
    let error = emit(&rt, &task, &run, json!({"candidate":"ambiguous"})).unwrap_err();
    assert!(!error.is::<RevisionRequired>());
    assert!(
        rt.store
            .task_events(&task, "workflow_engine_handoff", 10)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn a_stored_snapshot_without_its_digest_marker_cannot_resume() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    let damaged = rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.agent_workflow_digest') WHERE id=?",
            [&task.id],
        )?;
        db.get(&task.id)
    })?;
    config::definition(&damaged.data["agent_workflow"])?;
    assert!(damaged.workflow_definition().is_err());
    assert!(!crate::workflow::same_binding(&damaged, &damaged));
    assert!(workflow(&rt, &damaged, &run, "before_workflow").is_err());
    assert_eq!(rt.store.get(&task.id)?, damaged);
    assert!(rt.store.task_events(&task, "workflow_hook", 1)?.is_empty());
    Ok(())
}

#[test]
fn a_lost_workflow_binding_cannot_dispatch_or_consume_feedback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_set(data,'$.agent_workflow_digest','changed') WHERE id=?",
            [&task.id],
        )?;
        Ok(())
    })?;
    assert!(
        workflow(&rt, &task, &run, "before_workflow")
            .unwrap_err()
            .is::<StaleTask>()
    );
    assert!(
        feedback(&rt, &task, "implement", &json!({}))
            .unwrap_err()
            .is::<StaleTask>()
    );
    assert!(rt.store.task_events(&task, "workflow_hook", 1)?.is_empty());
    let mut unbound = task;
    unbound.data = json!({});
    assert!(workflow(&rt, &unbound, &run, "before_workflow").is_err());
    assert!(emit(&rt, &unbound, &run, json!({"candidate":"old"})).is_err());
    assert!(!rt.root.join("calls").exists());
    Ok(())
}

#[test]
fn terminal_sweep_and_start_replay_without_new_jobs_or_fake_runs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    for _ in 0..2 {
        workflow(&rt, &task, &run, "before_workflow")?;
    }
    let ended = rt.store.write(|db| {
        db.transition(
            &task,
            "cancelled",
            "cancelled",
            Value::Null,
            Value::Null,
            Some(&run),
            0,
        )
    })?;
    for _ in 0..2 {
        workflow(&rt, &ended, "", "after_workflow")?;
    }
    let events = rt.store.task_events(&task, "workflow_hook", 10)?;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["data"]["status"], "cancelled");
    assert_eq!(events[0]["data"]["role"], "developer");
    assert!(events[0]["run_id"].is_null());
    assert!(
        emit(&rt, &task, &run, json!({"candidate":"late"}))
            .unwrap_err()
            .is::<StaleTask>()
    );
    Ok(())
}

#[test]
fn native_search_defaults_to_unlimited_and_respects_disabled_research() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut rt, task, run) = setup(dir.path())?;
    let begin = |rt: &Runtime, role: &str| {
        agent(
            rt,
            &task,
            &run,
            "research_analyze",
            &json!({"session_id":role,"workflow_role":role}),
            "before_agent",
            &rt.root.join("source.jsonl"),
            &rt.root,
            "fixture/test",
        )
    };
    assert_eq!(rt.settings.web_request_limit, 0);
    begin(&rt, "web_researcher")?;
    assert!(rt.store.task_events(&task, "workflow_hook", 10)?.is_empty());
    rt.settings.web_research_limit = 0;
    assert!(begin(&rt, "web_researcher").is_err());
    Ok(())
}

#[test]
fn research_cannot_register_an_implementation_check() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    let context = json!({"workflow_role":"implementer", "session_id":"research", "candidate":"only a report"});
    let error = agent(
        &rt,
        &task,
        &run,
        "research_analyze",
        &context,
        "after_agent",
        &rt.root.join("source.jsonl"),
        &rt.root,
        "fixture/test",
    )
    .unwrap_err();
    assert!(
        error
            .root_cause()
            .to_string()
            .contains("run_checks requires")
    );
    assert!(
        rt.store
            .task_events(&task, "workflow_engine_handoff", 10)?
            .is_empty()
    );
    assert!(!rt.root.join("calls").exists());
    Ok(())
}

#[test]
fn private_check_feedback_cannot_enter_a_native_search_prompt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (rt, task, run) = setup(dir.path())?;
    let context = json!({"workflow_role":"web_researcher", "session_id":"search", "role_id":"r-1",
        "assignment":{"references":[{"thread_id":"private-thread"}]}});
    let author = author("web_researcher", "research_analyze", &context);
    rt.store.write(|db| {
        journal::notify(
            db,
            &task,
            &run,
            &author,
            "check",
            "v2",
            "private-thread",
            None,
        )
    })?;
    assert!(feedback(&rt, &task, "research_analyze", &context)?.is_none());
    let err = agent(
        &rt,
        &task,
        &run,
        "hook_agent",
        &context,
        "before_agent",
        &rt.root.join("source.jsonl"),
        &rt.root,
        "fixture/test",
    )
    .unwrap_err();
    assert!(
        err.root_cause()
            .to_string()
            .contains("public research assignment")
    );
    assert!(!rt.root.join("calls").exists());
    Ok(())
}

#[test]
fn visible_sources_must_match_actual_native_searches() -> Result<()> {
    let url = "https://example.org/spec";
    let report = json!({"status":"researched","sources":[url],"searches":[{"provider_native":true,"searched":true,"sources":[url]}]});
    verify_citations(&report, "[Spec](https://example.org/spec#details)")?;
    assert!(
        verify_citations(
            &report,
            "https://example.org/spec and https://example.org/fake"
        )
        .is_err()
    );
    assert!(verify_citations(&report, "no source").is_err());
    assert!(verify_citations(&json!([url]), url).is_err());
    for key in ["provider_native", "searched", "sources"] {
        let mut bad = report.clone();
        bad["searches"][0][key] = Value::Null;
        assert!(verify_citations(&bad, url).is_err());
    }
    Ok(())
}
