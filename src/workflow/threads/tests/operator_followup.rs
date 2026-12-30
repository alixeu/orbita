use super::*;

#[test]
fn operator_followup_reaches_running_rpc_and_survives_reopen() -> Result<()> {
    use std::time::{Duration, Instant};
    let (_dir, original, task, run, mut input) =
        crate::brainstorming::research_tests::research_runtime(8, "standard")?;
    crate::test_support::write_script(
        &original.root.join("pi"),
        r#"#!/usr/bin/env python3
import json, pathlib, signal, sys
signal.alarm(15)
def emit(**fields):
    print(json.dumps(fields), flush=True)
session = sys.argv[sys.argv.index('--session')+1]
pathlib.Path(session).touch()
for _ in range(2):
    command = json.loads(input())
    data = {'commands':[{'name':'orbita-protocol','source':'extension'}]} if command['id']=='get_commands' else {'sessionFile':session,'sessionId':'rpc-child','model':{'provider':'test','id':'model'}}
    emit(type='response', id=command['id'], success=True, data=data)
prompt = json.loads(input())['message']
custom = 'orbita-protocol ' in prompt
emit(type='response', id='prompt', success=True, data={'disposition':'handled' if custom else 'started'})
if custom:
    emit(type='message_end',message={'role':'custom','customType':'pi-loop.event','details':{'id':prompt.split('orbita-protocol ')[1].split()[0]}})
frame = json.loads(input())
assert frame['type']=='steer' and frame['message'].endswith('Which source?')
emit(type='response',id=frame['id'],success=True,data={'disposition':'queued'})
emit(type='message_end',message={'role':'user','content':[{'type':'text','text':frame['message']}]})
emit(type='message_end',message={'role':'assistant','stopReason':'stop','content':[{'type':'text','text':'Source A'}]})
emit(type='agent_settled',aborted=False)
"#,
        0o700,
    )?;
    let rt = Runtime::for_test(&original.root)?;
    let sender = Runtime::for_test(&original.root)?;
    let node = rt.store.write(|db| {
        let jobs = input["untrusted_framing"]["analysts"].as_array().unwrap();
        dag::sync_research_plan(db, &task, Some(&run), jobs, &[], false)?;
        let node = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
        dag::transition_state(
            db,
            &task,
            Some(&run),
            &node.node_id,
            WorkState::Working,
            "scheduled",
        )
    })?;
    input["orch_node_id"] = json!(node.node_id);
    input["assignment_key"] = json!("initial");
    input["scheduler_purpose"] = json!("research.assigned");
    input["policy_digest"] = json!(crate::settings::digest(&input["assignment"]));
    let send = || {
        sender.send_session_message(
            &task.id,
            &task.id,
            task.revision,
            "rpc-child",
            "Which source?",
            "rpc-once",
        )
    };
    let receipt = std::thread::scope(|scope| -> Result<Value> {
        let worker = scope.spawn(|| {
            crate::orchestration::assignments::saved_contribution(
                &rt,
                &task,
                &run,
                &rt.root,
                "research_analyze",
                "Researcher",
                &input,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(12);
        let sent = loop {
            match send() {
                Err(_) if !worker.is_finished() && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                result => break result,
            }
        };
        worker.join().unwrap()?;
        sent
    })?;
    assert!(send().is_err());
    let reopened = Runtime::for_test(&original.root)?;
    let events = reopened.store.task_events(&task, "operator_delivery", 10)?;
    assert!(
        events
            .iter()
            .any(|event| event["data"]["delivery"] == "observed"
                && event["data"]["session_id"] == "rpc-child"
                && event["data"]["message_id"] == receipt["message_id"])
    );
    Ok(())
}

#[test]
fn operator_followup_requires_live_pi_and_distinct_input_confirmation() -> Result<()> {
    let c = Case::new()?;
    let node = &c.product;
    let task = &c.task;
    let send = |session: &str, text: &str| {
        c.rt.send_session_message(&task.id, &task.id, task.revision, session, text, "once")
    };
    c.rt.store.write(|db| {
        db.execute("UPDATE work_nodes SET active_run_id=?1,work_state='working' WHERE node_id=?2", params![c.run,node.node_id])?;
        db.event("pi_session",json!({"session_id":"physical","workflow_role":"product","orch_node_id":node.node_id,"assignment_generation":node.generation,"version":dag::plan_version(task)}),Some(task),Some(&c.run))?;
        Ok(())
    })?;
    assert!(send("physical", "question").is_err());
    let mut stale = task.clone();
    stale.data["workflow_source_thread"] = json!("earlier-chat");
    let stale_inbox = operator::Inbox::open(&c.rt, &stale, &c.run, node, "physical");
    assert!(send("physical", "question").is_err());
    drop(stale_inbox);
    let mut inbox = operator::Inbox::open(&c.rt, task, &c.run, node, "physical");
    let foreign = Case::new()?;
    assert!(
        foreign
            .rt
            .send_session_message(
                &task.id,
                &task.id,
                task.revision,
                "physical",
                "question",
                "once"
            )
            .is_err()
    );
    assert!(
        c.rt.send_session_message(
            &task.id,
            "other",
            task.revision,
            "physical",
            "question",
            "once"
        )
        .is_err()
    );
    assert!(send(&node.node_id, "question").is_err());
    assert!(
        c.rt.send_session_message(
            "other",
            &task.id,
            task.revision,
            "physical",
            "question",
            "once"
        )
        .is_err()
    );
    assert!(
        c.rt.send_session_message(
            &task.id,
            &task.id,
            task.revision + 1,
            "physical",
            "question",
            "once"
        )
        .is_err()
    );
    let receipt = send("physical", "question")?;
    assert_eq!(receipt["delivery"], "saved");
    assert_eq!(receipt["session_id"], "physical");
    assert_eq!(send("physical", "question")?, receipt);
    assert!(send("physical", "changed").is_err());
    let batch: Value = serde_json::from_str(&inbox.pull(&c.rt)?.unwrap())?;
    assert_eq!(batch[0]["message"], "question");
    assert!(inbox.pull(&c.rt)?.is_none());
    for status in ["queued", "observed"] {
        inbox.confirm(&c.rt, &json!({"ids":[batch[0]["id"]],"status":status}))?;
        assert_eq!(send("physical", "question")?["delivery"], status);
    }
    assert!(c.messages()?.is_empty());
    drop(inbox);
    assert!(send("physical", "question").is_err());
    let _inbox = operator::Inbox::open(&c.rt, task, &c.run, node, "physical");
    c.rt.store.write(|db| {
        db.event("pi_session",json!({"session_id":"physical","workflow_role":"tech","orch_node_id":node.node_id,"assignment_generation":node.generation,"version":dag::plan_version(task)}),Some(task),Some(&c.run))?;
        Ok(())
    })?;
    assert!(send("physical", "question").is_err());
    c.rt.store.write(|db| {
        db.event("pi_session",json!({"session_id":"physical","workflow_role":"product","orch_node_id":node.node_id,"assignment_generation":node.generation,"version":dag::plan_version(task)}),Some(task),Some(&c.run))?;
        db.execute("UPDATE work_nodes SET work_state='completed' WHERE node_id=?1", [&node.node_id])?;
        Ok(())
    })?;
    assert!(send("physical", "question").is_err());
    c.rt.store.write(|db| {
        db.execute(
            "UPDATE work_nodes SET work_state='working',generation=generation+1 WHERE node_id=?1",
            [&node.node_id],
        )?;
        Ok(())
    })?;
    assert!(send("physical", "question").is_err());
    Ok(())
}
