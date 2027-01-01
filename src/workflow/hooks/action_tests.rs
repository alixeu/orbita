use super::*;

#[test]
fn dispatch_requires_matcher_evidence_before_invoking_a_handler() -> Result<()> {
    let definition = json!({"roles":{"author":{"hooks":{"before_tool":[rule()]}},"review":{}}});
    let event = Event {
        role: "author",
        event: "before_tool",
        tool: Some("write"),
        source: "call",
        version: "1",
        status: "running",
        chain: &[],
    };
    let mut receipts = Map::new();
    let result = dispatch(&definition, &event, &mut receipts, |_| {
        Ok(Reply::Registered)
    });
    assert!(result.is_err());
    assert!(receipts.is_empty());

    let chain = ["tool:thread_send".to_owned()];
    let nested = Event {
        chain: &chain,
        ..event
    };
    let context = json!({"tool_args":{"path":"README.md"}});
    let outcome = dispatch_with_context(
        &definition,
        &nested,
        Some((&context, &Value::Null)),
        &mut receipts,
        |_| panic!("Unmatched actions must never run"),
    )?;
    assert_eq!(outcome, Outcome::Continue);
    assert_eq!(receipts[&nested.key(0)]["state"], "skipped");
    Ok(())
}

#[test]
fn typed_action_replay_and_delivery() -> Result<()> {
    use crate::{
        orchestration::{dag, mailbox},
        store::TaskMode,
        workflow::{builtin, lifecycle},
    };
    let dir = tempfile::tempdir()?;
    let config = "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n[run]\nmax_tool_calls=4\n";
    let rt = crate::test_support::local_runtime(dir.path(), config)?;
    let mut snapshot = builtin(TaskMode::Brainstorming)?;
    let mut action = rule();
    action["recipient"] = json!("product");
    action["fields"] = json!(["context.role", "input.path"]);
    action["forward_result"] = json!(true);
    action["matcher"]["conditions"]
        .as_array_mut()
        .unwrap()
        .push(json!({"field":"outcome.status","op":"equals","value":"succeeded"}));
    snapshot["definition"]["roles"]["host"]["hooks"]["after_tool"] = json!([action]);
    snapshot["digest"] = json!(canonical_digest(&snapshot["definition"]));
    let (task,run)=rt.store.write(|db| {
        let initial=db.add_local_mode(&crate::brainstorming::spec_from_text("Review a change")?,json!({"agent_workflow":snapshot,"agent_workflow_digest":snapshot["digest"]}),TaskMode::Brainstorming)?;
        let frame=json!({"analysts":[{"title":"Product","workflow_role":"product","assignment_generation":0},{"title":"Tech","workflow_role":"tech","assignment_generation":0}]});
        let task=db.test_transition(&initial,"brainstorm_plan","framed",crate::patch(&initial.data,json!({"research_base":"base","work_state":{"step":"analyze","epoch":1,"stalled":0},"research_outline":{"scale":{"mode":"standard"}},"research_frame":frame})),json!({}))?;
        let run=db.start(&task)?;
        dag::sync_research_plan(db,&task,Some(&run),frame["analysts"].as_array().unwrap(),&[],false)?;
        db.event("pi_session",json!({"session_id":"source","phase":"brainstorm_overall","workflow_role":"host"}),Some(&task),Some(&run))?;
        Ok((task,run))
    })?;
    let emit = |rt: &crate::Runtime, id: &str, path: &str, session: &str, attempts: u64| {
        lifecycle::agent(
            rt,
            &task,
            &run,
            "brainstorm_overall",
            &json!({"session_id":session,"tool_attempts":attempts,"tool":"write","tool_call_id":id,"tool_args":{"path":path},"tool_error":false,"tool_result":{"content":"private raw text"}}),
            "after_tool",
            &dir.path().join("source.jsonl"),
            dir.path(),
            "fixture/test",
        )
    };
    emit(&rt, "skip", "README.md", "source", 1)?;
    emit(&rt, "send", "src/lib.rs", "source", 2)?;
    drop(rt);
    let rt = crate::test_support::local_runtime(dir.path(), config)?;
    emit(&rt, "skip", "README.md", "source", 1)?;
    emit(&rt, "send", "src/lib.rs", "source", 2)?;
    let events = rt.store.task_events(&task, "workflow_hook", 100)?;
    assert_eq!(events.len(), 2);
    let encoded = serde_json::to_string(&events)?;
    assert!(
        encoded.contains("skipped")
            && encoded.contains("registered")
            && !encoded.contains("private raw text")
    );
    for (id, path) in [("skip", "src/lib.rs"), ("send", "README.md")] {
        let conflict = emit(&rt, id, path, "source", 2).unwrap_err();
        assert!(format!("{conflict:#}").contains("Conflicting hook evidence"));
    }
    assert_eq!(
        rt.store
            .task_events(&task, "workflow_hook_conflict", 100)?
            .len(),
        2
    );
    rt.store.event(
        "workflow_hook_tool_reserved",
        json!({"session_id":"source","hook_key":"local"}),
        Some(&task),
        Some(&run),
    )?;
    let reserved = emit(&rt, "reserved", "src/lib.rs", "source", 2).unwrap_err();
    assert!(format!("{reserved:#}").contains("budget exhausted"));
    let forged = emit(&rt, "forged", "src/lib.rs", "wrong", 1).unwrap_err();
    assert!(format!("{forged:#}").contains("Stale hook source"));
    let over = emit(&rt, "over-budget", "src/lib.rs", "source", 3).unwrap_err();
    assert!(format!("{over:#}").contains("budget exhausted"));
    rt.store.read(|db| {
        let messages =
            mailbox::list_messages(db, &task.id, task.revision, dag::plan_version(&task))?;
        assert_eq!(messages.len(), 1);
        let body = serde_json::to_string(&messages)?;
        assert!(
            body.contains("succeeded")
                && body.contains("src/lib.rs")
                && !body.contains("private raw text")
        );
        Ok(())
    })
}

#[test]
fn typed_action_any_and_absent_fields() -> Result<()> {
    let mut action = rule();
    action["matcher"]["mode"] = json!("any");
    action["matcher"]["conditions"]
        .as_array_mut()
        .unwrap()
        .push(json!({"field":"context.role","op":"not_equals","value":"author"}));
    for (fields, hit) in [(json!({}), false), (json!({"role":"review"}), true)] {
        assert_eq!(
            matcher::miss(&action, "before_tool", &json!({}), &fields)?.is_none(),
            hit
        );
    }
    Ok(())
}

#[test]
fn typed_action_projects_only_the_bound_receipt() -> Result<()> {
    let mut action = rule();
    action["tool"] = json!("delegate_task");
    action["matcher"]["conditions"] = json!([
        {"field":"receipt.status","op":"equals","value":"staged"},
        {"field":"outcome.status","op":"equals","value":"succeeded"},
        {"field":"context.role","op":"equals","value":"host"}
    ]);
    let mut context = json!({"tool_call_id":"call","tool_error":false,"tool_result":{"details":{"operation":{"name":"delegate_task","call_id":"call","result":{"status":"staged","private":"hidden"}}}}});
    let fields = json!({"role":"host"});
    assert!(matcher::miss(&action, "after_tool", &context, &fields)?.is_none());
    let projected = matcher::forwarded(&action, "after_tool", &context)?;
    assert_eq!(projected["receipt"]["status"], "staged");
    assert_eq!(projected["outcome"]["status"], "succeeded");
    assert!(!projected.to_string().contains("hidden"));
    let tool = &crate::workflow::semantics::catalog()?["delegate_task"];
    let mut fork = context.clone();
    fork["tool_args"] = json!({"role":"review","task":"private","references":[{"file":"secret"}]});
    assert_eq!(
        matcher::fork_fields(tool, "before_tool", &fork),
        json!({"input":{"role":"review"}})
    );
    assert_eq!(
        matcher::fork_fields(tool, "after_tool", &fork),
        crate::patch(&projected, json!({"input":{"role":"review"}}))
    );
    fork["tool_error"] = json!(true);
    assert_eq!(
        matcher::forwarded(&action, "after_tool", &fork)?,
        json!({"outcome":{"status":"failed"},"receipt":{}})
    );
    let evidence = |ctx: &Value| matcher::evidence("delegate_task", "after_tool", "succeeded", ctx);
    let original = evidence(&context)?;
    context["tool_result"]["details"]["token"] = json!("temporary");
    context["tool_attempts"] = json!(99);
    assert_eq!(original, evidence(&context)?);
    context["parent_tool_call_id"] = json!("script");
    assert_ne!(original, evidence(&context)?);
    context
        .as_object_mut()
        .unwrap()
        .remove("parent_tool_call_id");
    context["tool_result"]["details"]["operation"]["result"]["task_id"] = json!("reserved");
    assert_ne!(original, evidence(&context)?);
    context["tool_result"]["details"]["operation"]["call_id"] = json!("other");
    assert!(matcher::miss(&action, "after_tool", &context, &fields)?.is_some());
    let d = json!({"entry":"host","roles":{"review":{},"host":{"hooks":{"after_tool":[action]}}}});
    let preview = |status| {
        preview_with_context(
            &d,
            "host",
            "after_tool",
            Some("delegate_task"),
            None,
            "succeeded",
            &json!({"tool_result":{"details":{"operation":{"result":{"status":status}}}}}),
        )
    };
    assert_eq!(preview("staged")?["steps"][0]["order"], 1);
    assert_eq!(preview("started")?["matched"], false);
    Ok(())
}

fn rule() -> Value {
    json!({"handler":"tool:thread_send","async":true,"tool":"write","recipient":"review","message":"Check file","matcher":{"mode":"all","conditions":[{"field":"input.path","op":"equals","value":"src/lib.rs"}]}})
}

#[test]
fn typed_action_validation() {
    let roles = json!({"review":{}});
    let valid = |item: &Value, event| {
        crate::workflow::config::hook(item, "test", event, roles.as_object().unwrap()).is_ok()
    };
    assert!(valid(&rule(), "before_tool"));
    for (path, value) in [
        ("/async", json!(false)),
        ("/recipient", json!("other")),
        ("/matcher/conditions/0/value", json!(true)),
        ("/matcher/conditions/0/field", json!("result.isError")),
        ("/matcher/mode", json!("eval")),
        ("/matcher/conditions/0/op", json!("exec")),
    ] {
        let mut item = rule();
        *item.pointer_mut(path).unwrap() = value;
        assert!(!valid(&item, "before_tool"), "{path}");
    }
    let mut item = rule();
    item["forward_result"] = json!(true);
    assert!(!valid(&item, "before_tool"));
}

#[test]
fn staged_delegation_matches_the_host_reservation_and_preview() -> Result<()> {
    use crate::orchestration::delegation::Reservations;
    let mut action = rule();
    action["tool"] = json!("delegate_task");
    action["target"] = json!("peer");
    let definition = |item: &Value| json!({"entry":"host","roles":{"review":{},"peer":{},"host":{"hooks":{"after_tool":[item]}}}});
    let args = json!({"role":"peer","task":"Check the proposal"});
    for wait in [false, true] {
        let mut reservations = Reservations::default();
        let scope = json!({"agent_workflow":true,"delegation_role_schema":{"enum":["peer"]},
            "delegation_wait_for":if wait {vec!["peer"]} else {vec![]}});
        let call = json!({"name":"delegate_task","call_id":"assign","args":args});
        let staged = reservations.stage("token", &call, &scope, false, false)?;
        let mut event = json!({"toolCallId":"assign","isError":false,"result":{"details":{
            "dispatch":true,"operation":{"name":"delegate_task","args":args,
            "delegation":{"task_id":staged["task_id"],"thread_id":staged["thread_id"],"mode":staged["mode"]}}}}});
        reservations.accept(&event)?;
        event["result"]["details"]["operation"]["call_id"] = json!("assign");
        let context =
            json!({"tool_call_id":"assign","tool_args":args,"tool_result":event["result"]});
        assert_eq!(
            matcher::forwarded(&action, "after_tool", &context)?["receipt"],
            staged
        );
        action["matcher"]["conditions"] = json!([
            {"field":"input.role","op":"equals","value":"peer"},
            {"field":"receipt.recorded","op":"equals","value":false},
            {"field":"receipt.should_yield","op":"equals","value":wait},
            {"field":"receipt.status","op":"equals","value":"staged"}
        ]);
        assert!(matcher::miss(&action, "after_tool", &context, &Value::Null)?.is_none());
        let preview = |target, input: Value| {
            preview_with_context(
                &definition(&action),
                "host",
                "after_tool",
                Some("delegate_task"),
                target,
                "succeeded",
                &json!({"tool_args":input,"tool_result":{"details":{"operation":{"result":staged}}}}),
            )
        };
        assert_eq!(preview(Some("peer"), json!({}))?["matched"], true);
        assert_eq!(preview(None, args.clone())?["matched"], true);
        assert!(preview(Some("review"), args.clone()).is_err());
    }
    Ok(())
}

#[test]
fn nexus_ops_failure_hook_matches_but_cannot_reenter_its_owner() -> Result<()> {
    // The public preview used in tests/nexus_hooks.rs stops before Step::call.
    let definition = json!({"roles":{"ops":{"self_call_limit":1,"hooks":{"after_tool":[{
        "tool":"bash","handler":"agent:ops","async":true,"prompt":"Investigate the failure.",
        "matcher":{"mode":"all","conditions":[
            {"field":"outcome.status","op":"equals","value":"failed"}
        ]}
    }]}}}});
    let event = Event {
        role: "ops",
        event: "after_tool",
        tool: Some("bash"),
        source: "call",
        version: "1",
        status: "failed",
        chain: &[],
    };
    let context = json!({"role":"ops","status":"failed","tool_result":{"isError":true}});
    let mut receipts = Map::new();
    let error = dispatch_with_context(
        &definition,
        &event,
        Some((&context, &context)),
        &mut receipts,
        |_| panic!("The owner must not start a recursive Hook"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("Recursive hook"), "{error:#}");
    let receipt = &receipts[&event.key(0)];
    assert_eq!(receipt["matched"], true);
    assert_eq!(receipt["state"], "fault");
    Ok(())
}

#[test]
fn only_explicit_async_failure_actions_can_handle_a_failed_tool() -> Result<()> {
    let condition = json!({"mode":"all","conditions":[{"field":"outcome.status","op":"equals","value":"failed"}]});
    let notify =
        json!({"tool":"bash","handler":"tool:notify_local","async":true,"recipient":"local"});
    let ask = json!({"tool":"bash","handler":"agent:review","async":true,"prompt":"What failed?"});
    let send = json!({"tool":"bash","handler":"tool:thread_send","async":true,"recipient":"review","message":"Check failure"});
    let rules = json!([
        crate::patch(&ask,json!({"matcher":condition})),
        crate::patch(&notify,json!({"matcher":condition})),
        crate::patch(&send,json!({"matcher":condition})), ask, notify, send,
        {"tool":"bash","handler":"agent:review","matcher":condition},
        {"tool":"bash","handler":"sample","async":true,"prompt":"Check","matcher":condition},
        {"tool":"bash","handler":"agent:review","async":true,"prompt":"Inspect","matcher":{
            "mode":"all","conditions":[{"field":"outcome.status","op":"not_equals","value":"succeeded"}]}}
    ]);
    let d = json!({"entry":"host","roles":{"review":{},"host":{"hooks":{"after_tool":rules}}}});
    let matches = |status| -> Result<Vec<u64>> {
        let view = preview(&d, "host", "after_tool", Some("bash"), status)?;
        Ok(crate::array_items(&view["steps"])
            .filter(|step| step["matched"] == true)
            .map(|step| step["index"].as_u64().unwrap())
            .collect())
    };
    assert_eq!(matches("failed")?, [0, 1, 2]);
    assert_eq!(matches("succeeded")?, [3, 4, 5]);
    assert!(matches("cancelled")?.is_empty());
    Ok(())
}
