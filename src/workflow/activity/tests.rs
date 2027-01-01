use super::*;
use crate::orchestration::{mailbox, model::NodePolicy, workflow};
use crate::settings::spec_from_text as spec;
use crate::workflow::{threads, tools};
use crate::{patch, test_support::local_runtime};

fn fixture() -> Result<(tempfile::TempDir, Runtime)> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    Ok((dir, rt))
}

#[test]
fn launch_metrics_survive_reopen_and_exclude_parallel_sessions() -> Result<()> {
    let (dir, rt) = fixture()?;
    let task = rt.store.write(|db| {
        let task = db.add_description("Trace role")?;
        let run = db.start(&task)?;
        db.event("workflow_hook",json!({"key":"before","event":"before_agent","session_id":"second"}),Some(&task),Some(&run))?;
        for session in ["first", "second"] {
            db.event("pi_session",json!({"phase":"plan","session_id":session,"workflow_role":"planner"}),Some(&task),Some(&run))?;
            db.event("pi_trace",json!({"type":"message_end","loop_session_id":session,"message":{"role":"assistant","usage":{"input":2,"cacheRead":6,"cacheWrite":2,"output":5}}}),Some(&task),Some(&run))?;
        }
        db.event("pi_trace",json!({"type":"tool_execution_start","loop_session_id":"second","contextUsage":{"tokens":12,"contextWindow":1000}}),Some(&task),Some(&run))?;
        db.event("workflow_hook",json!({"key":"after","event":"after_tool","session_id":"second","tool_call_id":"call-2"}),Some(&task),Some(&run))?;
        db.event("workflow_hook_result",json!({"key":"after","session_id":"second","passed":true}),Some(&task),Some(&run))?;
        for step in ["old", "new"] {
            db.event("todo_list_updated",json!({"role":task.id,"todos":[{"text":step,"status":"completed"}]}),Some(&task),Some(&run))?;
        }
        Ok(task)
    })?;
    let view = read(&rt, &task.id)?;
    let row = &view["threads"][0];
    assert_eq!(row["session_id"], "second");
    assert_eq!(row["execution"]["tokens"], 15);
    assert_eq!(row["execution"]["cache_hit_rate"], 0.6);
    assert_eq!(row["execution"]["state"], "tool");
    assert_eq!(row["execution"]["context_tokens"], 12);
    assert_eq!(row["execution"]["context_window"], 1000);
    let hooks = row["execution"]["hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), 2);
    assert_eq!(hooks[0]["event"], "before_agent");
    assert_eq!(hooks[1]["source_call"], "call-2");
    assert!(hooks[1]["latest_event_id"].as_i64() > hooks[1]["id"].as_i64());
    assert_eq!(row["execution"]["todos"][0]["text"], "new");
    let mut reopened = rt;
    reopened.store = crate::store::Store::open(&dir.path().canonicalize()?.join("state"))?;
    assert_eq!(view, read(&reopened, &task.id)?);
    Ok(())
}

#[test]
fn context_usage_keeps_missing_distinct_from_compaction_clear() -> Result<()> {
    let (_dir, rt) = fixture()?;
    rt.store.write(|db| {
        let task = db.add_description("Context snapshot")?;
        let run = db.start(&task)?;
        let launch = db.event(
            "pi_session",
            json!({"session_id":"context","workflow_role":"planner"}),
            Some(&task),
            Some(&run),
        )?;
        let message = |context: Option<Value>| {
            let mut frame = json!({"type":"message_end","loop_session_id":"context","message":{"role":"assistant",
                "usage":{"input":4,"output":2,"cacheRead":3,"cacheWrite":1,"totalTokens":10}}});
            if let Some(context) = context {
                frame["contextUsage"] = context;
            }
            frame
        };
        db.event(
            "pi_trace",
            json!({"type":"context_usage","loop_session_id":"context",
                "contextUsage":{"tokens":128,"contextWindow":4096}}),
            Some(&task),
            Some(&run),
        )?;
        db.event("pi_trace", message(None), Some(&task), Some(&run))?;
        let rows = executions(db, &task)?;
        assert_eq!(rows[&launch]["context_tokens"], 128);

        db.event(
            "pi_trace",
            json!({"type":"context_usage","loop_session_id":"context",
                "contextUsage":{"tokens":null,"contextWindow":4096}}),
            Some(&task),
            Some(&run),
        )?;
        let rows = executions(db, &task)?;
        assert!(rows[&launch].get("context_tokens").is_some());
        assert!(rows[&launch]["context_tokens"].is_null());
        assert_eq!(rows[&launch]["context_window"], 4096);

        db.event(
            "pi_trace",
            json!({"type":"compaction_end","loop_session_id":"context",
                "result":{"usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2}}}),
            Some(&task),
            Some(&run),
        )?;
        let rows = executions(db, &task)?;
        assert!(rows[&launch]["context_tokens"].is_null());
        Ok(())
    })
}

#[test]
fn partial_usage_does_not_publish_missing_components_as_zero() -> Result<()> {
    let (_dir, rt) = fixture()?;
    rt.store.write(|db| {
        let task = db.add_description("Partial usage")?;
        let run = db.start(&task)?;
        let launch = db.event(
            "pi_session",
            json!({"session_id":"partial","workflow_role":"planner"}),
            Some(&task),
            Some(&run),
        )?;
        db.event(
            "pi_trace",
            json!({"type":"message_end","loop_session_id":"partial","message":{"role":"assistant",
                "usage":{"input":4,"output":2,"totalTokens":6}}}),
            Some(&task),
            Some(&run),
        )?;
        let rows = executions(db, &task)?;
        let info = &rows[&launch];
        assert_eq!(info["tokens"], 6);
        assert_eq!(info["partial"], true);
        for field in [
            "cache_hit_rate",
            "cache_read",
            "cache_write",
            "input",
            "output",
        ] {
            assert!(info.get(field).is_none(), "unexpected {field}: {info}");
        }
        Ok(())
    })
}

#[test]
fn execution_metrics_keep_their_original_task_revision() -> Result<()> {
    let (_dir, rt) = fixture()?;
    rt.store.write(|db| {
        let original = db.add_description("Historical execution metrics")?;
        let old_launch = db.event(
            "pi_session",
            json!({"session_id":"reused","workflow_role":"planner"}),
            Some(&original),
            None,
        )?;
        db.event(
            "pi_trace",
            json!({"type":"message_end","loop_session_id":"reused","message":{"role":"assistant",
                "usage":{"input":4,"output":2,"cacheRead":3,"cacheWrite":1,"totalTokens":10}}}),
            Some(&original),
            None,
        )?;
        let current = db.revise(&original, &spec("Second revision")?, None)?;
        let new_launch = db.event(
            "pi_session",
            json!({"session_id":"reused","workflow_role":"planner"}),
            Some(&current),
            None,
        )?;
        db.event(
            "pi_trace",
            json!({"type":"message_end","loop_session_id":"reused","message":{"role":"assistant",
                "usage":{"input":8,"output":4,"cacheRead":1,"cacheWrite":3,"totalTokens":16}}}),
            Some(&current),
            None,
        )?;

        let rows = executions(db, &current)?;
        assert_eq!(rows[&old_launch]["tokens"], 10);
        assert_eq!(rows[&new_launch]["tokens"], 16);
        assert_eq!(rows[&old_launch]["cache_hit_rate"], 3.0 / 8.0);
        assert_eq!(rows[&new_launch]["cache_hit_rate"], 1.0 / 12.0);
        Ok(())
    })
}

fn send(rt: &Runtime, task: &Task, run: &str, to: &str, message: &str) -> Result<Value> {
    tools::call(
        rt,
        task,
        run,
        "plan",
        &json!({}),
        &json!({"name":"thread_send","session_id":"sender","call_id":message,
            "args":{"to":to,"message":message,"references":["private-reference"]}}),
    )
}

#[test]
fn development_messages_follow_live_members_and_actual_prompt_entry() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let (root, child, run, peer) = rt.store.write(|db| {
        let root = db.add_description("Integrate modules")?;
        let fields = json!({"base":"base","policy":"p","plan":"Integrate"});
        let root = db.split_task(
            &root,
            &[spec("Build components")?, spec("Review docs")?],
            fields.clone(),
            json!({}),
            &db.start(&root)?,
        )?;
        let parent = db.get(string(&root.data, "active_child")?)?;
        let parent = db.split_task(
            &parent,
            &[spec("Wire protocol")?, spec("Update schema")?],
            fields,
            json!({}),
            &db.start(&parent)?,
        )?;
        let child = db.get(string(&parent.data, "active_child")?)?;
        let peer = db.get(parent.data["children"][1].as_str().unwrap())?;
        let unrelated = db.add_description("Outside")?;
        db.event(
            "dev_finding",
            json!({"message":"outside","recipient":child.id,"recipient_revision":child.revision}),
            Some(&unrelated),
            None,
        )?;
        db.event(
            "dev_finding",
            json!({"message":"old","recipient":peer.id,"recipient_revision":peer.revision+1}),
            Some(&child),
            None,
        )?;
        let run = db.start(&child)?;
        Ok((root, child, run, peer))
    })?;
    let sent = send(&rt, &child, &run, "parent", "up")?;
    let before = read(&rt, &root.id)?;
    assert_eq!(before, read(&rt, &child.id)?);
    assert_eq!(array_items(&before["threads"]).len(), 5);
    let parent = &before["threads"][1];
    let leaf = &before["threads"][2];
    assert_eq!(leaf["task_id"], child.id);
    assert_eq!(leaf["parent"], parent["id"]);
    assert_eq!(
        before["messages"],
        json!([{"id":format!("event:{}",sent["message_id"]),"sender":leaf["id"],"recipient":parent["id"],"status":"queued","summary":"up"}])
    );
    let (resumed, run) = rt.store.write(|db| {
        db.abandon(&run)?;
        let parent = db.get(child.parent_id.as_deref().unwrap())?;
        let resumed = db.test_transition(
            &parent,
            "implement",
            "resumed",
            parent.data.clone(),
            json!({}),
        )?;
        let run = db.start(&resumed)?;
        let items = threads::development_inbox(db, &resumed)?;
        assert_eq!(items.len(), 1);
        threads::observe_development(
            db,
            &resumed,
            &run,
            "recipient",
            &json!({"untrusted_development_messages":items}),
        )?;
        Ok((resumed, run))
    })?;
    send(&rt, &resumed, &run, &peer.id, "down")?;
    let after = read(&rt, &root.id)?;
    assert_eq!(after["messages"][0]["status"], "observed");
    assert_eq!(after["messages"][0]["recipient"], after["threads"][1]["id"]);
    assert_eq!(after["messages"][1]["sender"], after["threads"][1]["id"]);
    assert_eq!(after["messages"][1]["recipient"], peer.id);
    assert_eq!(after["messages"][1]["status"], "queued");
    assert!(!after.to_string().contains("private-reference"));
    Ok(())
}

#[test]
fn nested_same_role_results_and_mailbox_are_generation_scoped() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let (task, run, parent, nested) = rt.store.write(|db| {
        let task = db.add_topic("Study options")?;
        let jobs = json!([{"title":"One","workflow_role":"tech","assignment_generation":2},
            {"title":"Two","workflow_role":"tech","assignment_generation":2}]);
        let data = patch(&task.data, json!({"research_frame":{"analysts":jobs}}));
        let task = db.test_transition(&task, "brainstorm_plan", "framed", data, json!({}))?;
        let run = db.start(&task)?;
        dag::sync_research_plan(db, &task, Some(&run), jobs.as_array().unwrap(), &[], false)?;
        let parent = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
        let nested = dag::upsert_research_node(
            db,
            &task,
            Some(&run),
            &parent,
            "analyst-1.0",
            "Nested",
            "private brief",
            WorkState::Working,
            2,
            &NodePolicy::default(),
            None,
        )?;
        db.execute(
            "UPDATE work_nodes SET context_spec_json=?2 WHERE node_id=?1",
            params![
                nested.node_id,
                json!({"assignment":{"workflow_role":"tech","assignment_generation":2}})
            ],
        )?;
        db.event(
            "agent_reply",
            json!({"text":"private response","thinking":"private reasoning"}),
            Some(&task),
            Some(&run),
        )?;
        db.event(
            "workflow_thread_tool",
            json!({"args":{"text":"private args"}}),
            Some(&task),
            Some(&run),
        )?;
        Ok((task, run, parent, nested))
    })?;
    let input = json!({"orch_node_id":nested.node_id,"assignment_generation":2});
    threads::notify_fixture(&rt, &task, &run, &input, "sender", "核对完成")?;
    let before = read(&rt, &task.id)?;
    assert_eq!(before, read(&rt, &task.id)?);
    assert_eq!(
        array_items(&before["threads"])
            .filter(|t| t["role"] == "tech")
            .count(),
        3
    );
    let leaf = &before["threads"][3];
    assert_eq!(leaf["id"], nested.node_id);
    assert_eq!(leaf["parent"], parent.node_id);
    assert_eq!(leaf["result"], "核对完成");
    assert_eq!(leaf["generation"], 2);
    assert!(!before.to_string().contains("private"));
    let msg = &before["messages"][0];
    assert_eq!(msg["sender"], nested.node_id);
    assert_eq!(msg["recipient"], parent.node_id);
    rt.store.write(|db| {
        for (node,id) in [(&parent,"observer"),(&nested,"sender")]{
            db.event("pi_session",json!({"session_id":id,"orch_node_id":node.node_id,"assignment_generation":node.generation,"version":node.plan_version}),Some(&task),Some(&run))?;
        }
        let messages = mailbox::list_messages(db, &task.id, task.revision, nested.plan_version)?;
        assert_eq!(messages.len(), 1);
        assert!(messages[0].observed_session_id.is_none());
        assert_eq!(msg["status"], messages[0].delivery_state.as_str());
        mailbox::record_prompt_entry(db, &task, Some(&run), "observer", &[messages[0].id])?;
        Ok(())
    })?;
    let after = read(&rt, &task.id)?;
    assert_eq!(after["messages"][0]["status"], "observed");
    assert_eq!(after["threads"][3]["id"], "sender");
    assert_eq!(after["threads"][3]["parent"], "observer");
    assert_eq!(after["messages"][0]["sender"], "sender");
    assert_eq!(after["messages"][0]["recipient"], "observer");
    rt.store.write(|db| {
        db.execute(
            "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?1",
            [&parent.node_id],
        )?;
        Ok(())
    })?;
    let fresh = read(&rt, &task.id)?;
    assert_eq!(array_items(&fresh["threads"]).len(), 2);
    assert_eq!(fresh["messages"], json!([]));
    assert!(!fresh.to_string().contains("核对完成"));
    Ok(())
}

#[test]
fn researcher_is_the_single_parent_of_a_checked_implementation() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let (owner, child, run, requester, request) = rt.store.write(|db| {
        let owner = db.add_description("Deliver protocol")?;
        let jobs = json!([{"title":"Constraints","role":"researcher","workflow_role":"researcher","assignment_generation":1}]);
        let mut data = patch(&owner.data,json!({"research_frame":{"analysts":jobs},"research_base":"base","work_version":2}));
        workflow::State::initial().store_into(&mut data);
        let owner = db.test_transition(&owner,"plan","assigned",data,json!({}))?;
        let run = db.start(&owner)?;
        dag::sync_research_plan(db,&owner,Some(&run),jobs.as_array().unwrap(),&[],false)?;
        let requester = dag::find_research_node(db,&owner,"analyst-0")?.unwrap();
        dag::transition_state(db,&owner,Some(&run),&requester.node_id,WorkState::WaitingForChildren,"delegated")?;
        let id = crate::id();
        let thread = format!("n_{id}");
        let delegation = json!({"task_id":id,"thread_id":thread,"mode":"async"});
        let request = dag::upsert_assignment(db,&owner,Some(&run),&requester,dag::Assignment {
            node_key:"analyst-0.0",title:"Request",brief:"private detail",state:WorkState::WaitingForParent,
            generation:requester.generation,policy:&NodePolicy::default(),result:None,thread_id:Some(&thread),
        })?;
        let saved = json!({"requester_id":requester.node_id,"implementation":true,"epoch":workflow::State::load(&owner.data)?.epoch,
            "assignment":{"role":"implementer","workflow_role":"implementer","assignment_generation":request.generation,"delegation":delegation}});
        db.execute("UPDATE work_nodes SET context_spec_json=?2 WHERE node_id=?1",params![request.node_id,saved])?;
        let job = patch(&spec("Build adapter")?,json!({"role":"implementer","delegation":delegation}));
        let owner = db.split_task(&owner,&[job],json!({"base":"base","policy":"p","plan":"Deliver","research_implementations":[thread]}),json!({}),&run)?;
        let child = db.get(&id)?;
        let run = db.start(&child)?;
        Ok((owner,child,run,requester,request))
    })?;
    send(&rt, &child, &run, "parent", "Ready for checks")?;
    let view = read(&rt, &owner.id)?;
    assert_eq!(view, read(&rt, &child.id)?);
    assert_eq!(array_items(&view["threads"]).len(), 3);
    let row = &view["threads"][2];
    assert_eq!(row["id"], request.node_id);
    assert_eq!(row["task_id"], child.id);
    assert_eq!(row["parent"], requester.node_id);
    assert_eq!(row["role"], "implementer");
    assert_eq!(row["title"], child.spec["title"]);
    assert_eq!(row["result"], "");
    assert_eq!(view["messages"][0]["sender"], row["id"]);
    assert_eq!(view["messages"][0]["recipient"], row["parent"]);
    assert_eq!(view["messages"][0]["summary"], "Ready for checks");
    rt.store.write(|db| {
        db.execute(
            "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?1",
            [&request.node_id],
        )?;
        Ok(())
    })?;
    let retired = read(&rt, &owner.id)?;
    assert_eq!(array_items(&retired["threads"]).len(), 2);
    assert_eq!(retired["messages"], json!([]));
    Ok(())
}

#[test]
fn historical_task_is_bounded_and_does_not_register_a_thread() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let id = rt.store.write(|db| {
        let task = db.add_description("Archive")?;
        db.execute("UPDATE tasks SET phase='done', data=json_object('summary',?2), spec=json_object('title',?3) WHERE id=?1",
            params![task.id,format!("Authorization: Bearer {}", "x".repeat(500)),"题".repeat(500)])?;
        Ok(task.id)
    })?;
    let view = read(&rt, &id)?;
    assert_eq!(view["messages"], json!([]));
    let row = &view["threads"][0];
    assert_eq!(row["title"], "题".repeat(160));
    assert_eq!(row["result"], "Authorization: Bearer [redacted]");
    assert_eq!(row["role"], "");
    rt.store.read(|db| {
        assert_eq!(
            db.scalar::<usize>("SELECT count(*) FROM work_nodes", [])?,
            0
        );
        Ok(())
    })
}

#[test]
fn trace_state_uses_last_duplicate_type() -> Result<()> {
    let (_dir, rt) = fixture()?;
    rt.store.write(|db| {
        let task = db.add_description("Trace")?;
        let run = db.start(&task)?;
        db.event(
            "pi_session",
            json!({"session_id":"s"}),
            Some(&task),
            Some(&run),
        )?;
        db.event("pi_trace", json!({}), Some(&task), Some(&run))?;
        // Construct the persisted JSON directly since json! collapses duplicate keys.
        db.execute(
            "UPDATE events SET data=?1 WHERE kind='pi_trace' AND task_id=?2",
            params![
                r#"{"session_id":"s","type":"agent_end","type":"tool_execution_start"}"#,
                task.id
            ],
        )?;
        let rows = executions(db, &task)?;
        assert_eq!(rows.values().next().unwrap()["state"], "tool");
        Ok(())
    })
}
