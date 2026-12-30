use super::*;
use crate::test_support::{init_repo, write_script};
use crate::workspace::git_text;
use std::fs;

// The local RPC peer only produces text and review actions. The scheduler
// owns every commit, shell check, approval binding and integration receipt.
const PEER: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, sys, uuid
if '--version' in sys.argv: print('1.6.1'); sys.exit()
def emit(**data): print(json.dumps(data),flush=True)
ctx=json.load(open(os.environ['ORBITA_CONTEXT']))
ops={op['name']:op['parameters'] for op in ctx['operations']}
path=pathlib.Path(sys.argv[sys.argv.index('--session')+1]); path.touch()
sid=str(uuid.uuid4())
def call(name,**args):
    cid=str(uuid.uuid4()); assert name in ops,name
    emit(type='tool_execution_start',toolCallId=cid,toolName=name,args=args)
    emit(type='tool_execution_end',toolCallId=cid,toolName=name,isError=False,result={'details':{'token':ctx['token'],'operation':{'name':name,'args':args}}})
for raw in sys.stdin:
    frame=json.loads(raw); key=frame.get('id')
    state={'sessionFile':str(path),'sessionId':sid,'thinkingLevel':'medium','model':{'provider':'fixture','id':'offline'}}
    data={'get_state':state,'get_commands':{'commands':[{'name':'orbita-protocol','source':'extension'}]},'get_available_thinking_levels':{'levels':['low','medium','high','max']}}.get(key,{'disposition':'started'})
    emit(type='response',id=key,success=True,data=data)
    if key!='prompt': continue
    emit(type='agent_start'); prompt=frame['message']; role=ctx['workflow_role']
    if 'approve_review' in ops:
        assert role=='code_reviewer' and pathlib.Path('answer.txt').read_text()=='42\n'
        for goal in ops.get('review_acceptance',{}).get('properties',{}).get('id',{}).get('enum',[]):
            call('review_acceptance',id=goal,state='verified',check='unit',summary='Answer checked',counterexample='Missing output',delivery='answer.txt')
        call('approve_review')
    elif role=='researcher':
        assert 'save_progress' not in ops and 'result:implementation:' in prompt, prompt
    elif role=='developer':
        answer=pathlib.Path('answer.txt').read_text()
        assert answer=='42\n', (pathlib.Path.cwd(),answer)
        assert 'delegate_task' not in ops, list(ops)
        assert 'result:sub_' in prompt, prompt
    else:
        assert role=='implementer',role
        if 'save_progress' in ops: pathlib.Path('answer.txt').write_text('42\n')
        if 'name_branch' in ops: call('name_branch',slug='write-answer')
    emit(type='message_end',message={'role':'assistant','provider':'fixture','model':'offline','stopReason':'stop','content':[{'type':'text','text':'Checked answer.txt with unit.'}],'usage':{'input':12,'output':6,'totalTokens':18}})
    emit(type='agent_settled',aborted=False);sys.exit()
"#;

fn fixture() -> Result<(tempfile::TempDir, Runtime, Task, String, Value)> {
    fixture_with_workflow(builtin(TaskMode::Development)?)
}

fn fixture_with_workflow(
    snapshot: Value,
) -> Result<(tempfile::TempDir, Runtime, Task, String, Value)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    init_repo(&root)?;
    fs::write(root.join("answer.txt"), "0\n")?;
    git_text(&root, &["add", "answer.txt"])?;
    git_text(&root, &["commit", "-qm", "base"])?;
    let pi = root.join("pi");
    write_script(&pi, PEER, 0o755)?;
    fs::write(
        root.join(".loop.toml"),
        format!(
            "[pi]\nbinary={pi:?}\nmodel='fixture/offline'\n[project]\nallowed_paths=['answer.txt']\n[checks.unit]\nargv=['/bin/sh','-ec','grep -qx 42 answer.txt']\n"
        ),
    )?;
    let rt = Runtime::for_test(&root)?;
    let base = rt.base()?.unwrap();
    let (task, run, node) = rt.store.write(|db| {
        let owner = db.add_local(
            &crate::settings::spec_from_text("Deliver answer file")?,
            json!({"agent_workflow":snapshot}),
        )?;
        let mut context = json!({});
        configure_workflow(&owner, &mut context)?;
        let reserved = format!("n_{}",crate::id());
        let frame = crate::brainstorming::dispatch_plan(
            "brainstorm_overall",
            &context,
            &[json!({"name":"delegate_task","args":{"role":"researcher","task":"Verify answer requirements"},
            "delegation":{"task_id":reserved,"thread_id":reserved,"mode":"async"}})],
        )?;
        let mut data = patch(&owner.data, json!({"work_version":2,"research_base":base}));
        workflow::State::initial().store_into(&mut data);
        register(db, &owner, &mut data, frame)?;
        let task = db.test_transition(&owner, "plan", "research_assigned", data, json!({}))?;
        let run = db.start(&task)?;
        let analysts = task
            .data
            .pointer("/research_frame/analysts")
            .unwrap()
            .as_array()
            .unwrap();
        dag::sync_research_plan(db, &task, Some(&run), analysts, &[], false)?;
        let node = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
        assert_eq!(node.node_id,reserved);
        dag::transition_state(
            db,
            &task,
            Some(&run),
            &node.node_id,
            WorkState::Working,
            "scheduled",
        )?;
        Ok((task, run, node))
    })?;
    let mut input = research_input(&task, &json!({"base":base,"version":2}), 0, &node.node_id)?;
    branch::prepare(&rt, &task, &node, false, &mut input)?;
    input["invocation_id"] = json!(recovery::begin_invocation(&rt, &task, &run, &input)?.id);
    Ok((dir, rt, task, run, input))
}

fn advance(rt: &Runtime) -> Result<Task> {
    let before = rt
        .store
        .read(|db| db.next())?
        .context("Missing runnable task")?;
    assert!(rt.tick()?);
    let after = rt.store.get(&before.id)?;
    ensure!(
        after.data["action_error"].is_null() && after.phase != "blocked",
        "{} -> {}: {} {}",
        before.phase,
        after.phase,
        after.data["action_error"],
        after.data["block"]
    );
    Ok(after)
}

#[test]
fn reservation_collision_rolls_back_the_entire_report_batch() -> Result<()> {
    let (_dir, rt, task, run, input) = fixture()?;
    let caller = string(&input, "orch_node_id")?;
    let child = format!("n_{}", crate::id());
    let propose = |other: &str| {
        crate::brainstorming::dispatch_plan(
            "research_analyze",
            &input,
            &[
                json!({"name":"delegate_task","args":{"task":"Verify branch"},"delegation":{"task_id":child,"thread_id":child,"mode":"async"}}),
                json!({"name":"delegate_task","args":{"task":"Verify other branch"},"delegation":{"task_id":other,"thread_id":other,"mode":"async"}}),
            ],
        )
    };
    for conflict in [&child, caller] {
        let frame = propose(conflict)?;
        assert!(
            rt.store
                .write(|db| branch::dispatch(db, &task, &run, &input, &frame))
                .is_err()
        );
        assert!(
            rt.store
                .read(|db| dag::research_children(db, caller))?
                .is_empty()
        );
    }
    let second = format!("n_{}", crate::id());
    let frame = propose(&second)?;
    rt.store.write(|db| {
        branch::dispatch(db, &task, &run, &input, &frame)?;
        for id in [&child, &second] {
            let node = dag::get_node(db, id)?;
            assert_eq!(node.parent_id.as_deref(), Some(caller));
            assert_eq!(
                dag::assignment(db, &node)?["assignment"]["delegation"]["task_id"],
                *id
            );
        }
        Ok(())
    })?;
    assert!(
        rt.store
            .write(|db| branch::dispatch(db, &task, &run, &input, &frame))
            .is_err()
    );
    Ok(())
}

#[test]
fn new_research_batch_retires_previous_ids_without_rebinding_them() -> Result<()> {
    let (_dir, rt, task, run, input) = fixture()?;
    let caller = string(&input, "orch_node_id")?;
    let old_child = format!("n_{}", crate::id());
    let frame = crate::brainstorming::dispatch_plan(
        "research_analyze",
        &input,
        &[
            json!({"name":"delegate_task","args":{"task":"Verify first branch"},
        "delegation":{"task_id":old_child,"thread_id":old_child,"mode":"async"}}),
        ],
    )?;
    rt.store.write(|db| {
        branch::dispatch(db, &task, &run, &input, &frame)?;
        let new_id = format!("n_{}", crate::id());
        let mut replacement = task.data["research_frame"]["analysts"][0].clone();
        replacement["assignment_generation"] = json!(1);
        replacement["delegation"] = json!({"task_id":new_id,"thread_id":new_id,"mode":"async"});
        for _ in 0..2 {
            dag::sync_research_plan(
                db,
                &task,
                Some(&run),
                std::slice::from_ref(&replacement),
                &[],
                false,
            )?;
            let active = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
            assert_eq!(active.node_id, new_id);
            assert_eq!(active.generation, 1);
            for prior in [caller, &old_child] {
                assert_eq!(dag::get_node(db, prior)?.work_state, WorkState::Cancelled);
            }
        }
        Ok(())
    })
}

#[test]
fn nested_dispatch_rechecks_real_requester_instead_of_checkout_owner() -> Result<()> {
    let mut d = builtin(TaskMode::Development)?["definition"].take();
    d["roles"]["developer"]["delegates"] = json!(["implementer"]);
    d["roles"]["researcher"]["delegates"] = json!([]);
    d["roles"]["researcher"]["wait_for"] = json!(["implementer"]);
    let snapshot =
        crate::workflow::config::load_text(std::path::Path::new("scoped.json"), &d.to_string())?;
    let (_dir, rt, task, run, input) = fixture_with_workflow(snapshot)?;
    let original = super::dispatch(
        "research_analyze",
        &input,
        &[json!({"task":"Write 42","role":"implementer"})],
    )?;
    let mut forged = input.clone();
    forged["assignment"]["role"] = json!("developer");
    forged["assignment"]["workflow_role"] = json!("developer");
    assert!(
        rt.store
            .write(|db| branch::dispatch(db, &task, &run, &forged, &original))
            .is_err()
    );
    let mut changed = original.clone();
    assert_eq!(changed["analysts"][0]["delegation"]["mode"], "wait");
    changed["analysts"][0]["delegation"]["mode"] = json!("async");
    assert!(
        rt.store
            .write(|db| branch::dispatch(db, &task, &run, &input, &changed))
            .is_err()
    );
    rt.store.write(|db| {
        let foreign = db.add_local(
            &crate::settings::spec_from_text("Another research task")?,
            task.data.clone(),
        )?;
        let foreign_run = db.start(&foreign)?;
        assert!(branch::dispatch(db, &foreign, &foreign_run, &input, &original).is_err());
        let mut stale = task.clone();
        stale.revision += 1;
        assert!(branch::dispatch(db, &stale, &run, &input, &original).is_err());
        branch::dispatch(db, &task, &run, &input, &original)?;
        let job = &original["analysts"][0];
        let mut forged = crate::settings::spec_from_text("Replace the authorized task")?;
        for field in ["role", "workflow_role", "delegation"] {
            forged[field] = job[field].clone();
        }
        assert!(
            db.validate_split(&task, &[forged])
                .unwrap_err()
                .to_string()
                .contains("Mismatched implementation specification")
        );
        let updated = implementation::start(db, &task, &run, "policy")?.unwrap();
        assert_eq!(updated.phase, "children");
        Ok(())
    })
}

#[test]
fn checked_reservations_reject_wrong_ids_before_releasing_any_sibling() -> Result<()> {
    let (_dir, rt, task, run, input) = fixture()?;
    let caller = string(&input, "orch_node_id")?;
    let task_id = crate::id();
    let thread_id = format!("n_{task_id}");
    let sibling = format!("n_{}", crate::id());
    let propose = |id: &str, thread: &str| {
        crate::brainstorming::dispatch_plan(
            "research_analyze",
            &input,
            &[
                json!({"name":"delegate_task","args":{"task":"Inspect the contract"},"delegation":{"task_id":sibling,"thread_id":sibling,"mode":"async"}}),
                json!({"name":"delegate_task","args":{"task":"Deliver the implementation","role":"implementer"},"delegation":{"task_id":id,"thread_id":thread,"mode":"async"}}),
            ],
        )
    };
    let taken = format!("n_{}", task.id);
    assert!(propose(&task_id, &taken).is_err());
    let mut mismatched = propose(&task_id, &thread_id)?;
    mismatched["analysts"][1]["delegation"]["thread_id"] = json!(taken);
    for frame in [
        propose(&task.id, &taken)?,
        mismatched,
        propose(&task_id, &task_id)?,
        propose(&thread_id, &thread_id)?,
    ] {
        assert!(
            rt.store
                .write(|db| branch::dispatch(db, &task, &run, &input, &frame))
                .is_err()
        );
        assert!(
            rt.store
                .read(|db| dag::research_children(db, caller))?
                .is_empty()
        );
    }
    let frame = propose(&task_id, &thread_id)?;
    rt.store.write(|db| {
        branch::dispatch(db, &task, &run, &input, &frame)?;
        assert_eq!(
            dag::get_node(db, &thread_id)?.work_state,
            WorkState::WaitingForParent
        );
        assert_eq!(dag::get_node(db, &sibling)?.work_state, WorkState::Pending);
        assert!(db.get(&task_id).is_err());
        Ok(())
    })
}

#[test]
fn failed_real_check_never_returns_an_implementation_to_the_researcher() -> Result<()> {
    let (_dir, rt, task, run, input) = fixture()?;
    let frame = dispatch(
        "research_analyze",
        &input,
        &[json!({"task":"Write 42", "role":"implementer"})],
    )?;
    rt.store.write(|db| {
        branch::dispatch(db, &task, &run, &input, &frame)?;
        db.abandon(&run)
    })?;
    let parent = advance(&rt)?;
    assert_eq!(parent.phase, "children");
    assert_eq!(advance(&rt)?.phase, "implement");
    crate::test_support::write_script(
        &rt.root.join("pi"),
        PEER.replace("write_text('42", "write_text('41"),
        0o755,
    )?;
    let bad = advance(&rt)?;
    assert_eq!(bad.phase, "check");
    assert!(rt.tick()?);
    let failed = rt.store.get(&bad.id)?;
    assert!(!matches!(failed.phase.as_str(), "done" | "review"));
    assert!(!crate::engine::review_matches(&failed, &rt.settings.policy));
    assert_eq!(rt.store.get(&task.id)?.phase, "children");
    assert!(
        rt.store
            .task_events(&parent, "workflow_result_returned", 10)?
            .is_empty()
    );
    let request = parent.data["research_implementations"][0].as_str().unwrap();
    let node = rt.store.read(|db| dag::get_node(db, request))?;
    assert_eq!(node.work_state, WorkState::WaitingForParent);
    assert!(node.result.is_none());
    Ok(())
}

#[test]
fn researcher_requests_checked_work_and_resumes_only_after_child_approval() -> Result<()> {
    let (_dir, rt, task, run, input) = fixture()?;
    let caller = string(&input, "orch_node_id")?;
    let refs = json!([{"path":"answer.txt"},{"message_id":7},{"message_id":"event:8","version":2}]);
    let task_id = crate::id();
    let thread_id = format!("n_{task_id}");
    let reservation = json!({"task_id":task_id,"thread_id":thread_id,"mode":"wait"});
    let frame = crate::brainstorming::dispatch_plan(
        "research_analyze",
        &input,
        &[
            json!({"name":"delegate_task","args":{"title":"Write answer", "task":"Write 42 to answer.txt", "role":"implementer", "references":refs,"mode":"wait"},"delegation":reservation}),
        ],
    )?;
    let missing = rt
        .store
        .write(|db| branch::dispatch(db, &task, &run, &input, &frame));
    assert!(missing.unwrap_err().to_string().contains("session"));
    let request = rt.store.write(|db| {
        let parent = dag::get_node(db, caller)?;
        db.event(
            "pi_session",
            json!({"session_id":"research-source","orch_node_id":caller,"assignment_generation":parent.generation}),
            Some(&task),
            Some(&run),
        )?;
        db.event(
            "pi_session",
            json!({"session_id":"other-source","phase":"plan"}),
            Some(&task),
            Some(&run),
        )?;
        branch::dispatch(db, &task, &run, &input, &frame)?;
        let nodes = dag::research_children(db, caller)?;
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].work_state, WorkState::WaitingForParent);
        assert_eq!(nodes[0].node_id, thread_id);
        assert_eq!(nodes[0].title, "Write answer");
        assert!(dag::ready_nodes(db, &task.id, task.revision, 2)?.is_empty());
        db.abandon(&run)?;
        Ok(nodes[0].node_id.clone())
    })?;
    let rt = Runtime::for_test(&rt.root)?;
    let parent = advance(&rt)?;
    assert_eq!(parent.phase, "children");
    let child = rt.store.get(string(&parent.data, "active_child")?)?;
    assert_eq!(child.data["workflow_role"], "implementer");
    assert_eq!(child.id, task_id);
    assert_eq!(child.spec["title"], "Write answer");
    assert_eq!(child.spec["objective"], "Write 42 to answer.txt");
    assert_eq!(child.data["delegation"], reservation);
    rt.store.read(|db| {
        let requester = implementation::requester(db, &parent, &child)?.unwrap();
        assert_eq!(requester.node_id, caller);
        let mut stale = child.clone();
        stale.data["position"] = json!(2);
        assert!(implementation::requester(db, &parent, &stale).is_err());
        let node = dag::get_node(db, &request)?;
        let mut wrong_parent = node.clone();
        wrong_parent.parent_id = requester.parent_id.clone();
        assert!(implementation::binding(db, &parent, &wrong_parent).is_err());
        let mut wrong_generation = node;
        wrong_generation.generation += 1;
        assert!(implementation::binding(db, &parent, &wrong_generation).is_err());
        Ok(())
    })?;
    assert_eq!(
        child.data["references"],
        json!([{"path":"answer.txt"},{"message_id":7,"thread_id":"research-source"},
            {"message_id":"event:8","version":2,"thread_id":"research-source"}])
    );
    assert!(child.data.get("context_mode").is_none());
    assert!(child.data.get("preceding_deliveries").is_none());
    assert_eq!(child.data["agent_workflow"], parent.data["agent_workflow"]);
    assert_eq!(
        rt.store.task_worktree_directory(&parent)?,
        rt.store.task_worktree_directory(&child)?
    );
    for phase in ["implement", "check", "review"] {
        assert_eq!(advance(&rt)?.phase, phase);
        assert!(
            rt.store
                .task_events(&parent, "workflow_result_returned", 10)?
                .is_empty()
        );
    }
    let rt = Runtime::for_test(&rt.root)?;
    let approved = advance(&rt)?;
    assert_eq!(approved.phase, "done");
    assert!(crate::engine::review_matches(
        &approved,
        &rt.settings.policy
    ));
    let head = string(&approved.data, "candidate")?;
    assert_eq!(
        git_text(&rt.root, &["show", &format!("{head}:answer.txt")])?,
        "42"
    );
    let parent = rt.store.get(&task.id)?;
    assert_eq!(parent.phase, "plan");
    let returned = rt
        .store
        .task_events(&parent, "workflow_result_returned", 10)?;
    assert_eq!(returned.len(), 1);
    rt.store.read(|db| {
        let requester = implementation::requester(db, &parent, &approved)?.unwrap();
        assert_eq!(requester.node_id, caller);
        assert_eq!(
            dag::get_node(db, &request)?.result.unwrap()["thread_id"],
            thread_id
        );
        Ok(())
    })?;
    assert_eq!(returned[0]["data"]["parent_id"], caller);
    assert_eq!(returned[0]["data"]["node_id"], request);
    let mut resumed = input.clone();
    let node = rt.store.read(|db| dag::get_node(db, caller))?;
    branch::prepare(&rt, &parent, &node, true, &mut resumed)?;
    assert_eq!(resumed["untrusted_ideas"][0]["task_id"], child.id);
    assert_eq!(resumed["untrusted_ideas"][0]["title"], "Write answer");
    assert_eq!(resumed["untrusted_ideas"][0]["candidate"], head);
    let sessions = rt.store.task_events(&approved, "pi_session", 10)?;
    let implementation = sessions
        .iter()
        .find(|event| event["data"]["phase"] == "implement")
        .unwrap();
    let session = string(&implementation["data"], "session_id")?;
    assert_eq!(resumed["untrusted_ideas"][0]["node_id"], thread_id);
    assert_eq!(resumed["untrusted_ideas"][0]["thread_id"], session);
    assert_eq!(resumed["untrusted_findings"][0]["thread_id"], session);
    let message = returned[0]["data"]["message_id"].as_i64().unwrap();
    assert_eq!(resumed["untrusted_findings"][0]["message_id"], message);
    assert!(
        rt.store
            .read(|db| crate::orchestration::mailbox::get_message(db, message))?
            .observed_session_id
            .is_none()
    );
    let rt = Runtime::for_test(&rt.root)?;
    let merged = advance(&rt)?;
    assert_eq!(merged.phase, "plan");
    assert!(
        rt.store
            .read(|db| crate::orchestration::mailbox::get_message(db, message))?
            .observed_session_id
            .is_some()
    );
    assert!(merged.data["research_ideas"][0]["result"]["submission_id"].is_string());
    assert_eq!(merged.data["candidate"], head);
    let returns = rt
        .store
        .task_events(&merged, "workflow_result_returned", 10)?;
    assert_eq!(returns.len(), 2);
    let report = returns
        .iter()
        .find(|event| event["data"]["node_id"] == caller)
        .context("Missing addressed research report.")?;
    let report_id = report["data"]["message_id"].as_i64().unwrap();
    let observed = || {
        rt.store.read(|db| {
            Ok(crate::orchestration::mailbox::get_message(db, report_id)?.observed_session_id)
        })
    };
    assert!(observed()?.is_none());
    assert_eq!(advance(&rt)?.phase, "check");
    assert!(observed()?.is_some());
    assert_eq!(advance(&rt)?.phase, "review");
    let done = advance(&rt)?;
    assert_eq!(done.phase, "done");
    assert!(crate::engine::review_matches(&done, &rt.settings.policy));
    assert_eq!(done.data["validation"]["integration"][0]["head"], head);
    assert_eq!(
        rt.store
            .task_events(&done, "workflow_result_returned", 10)?
            .iter()
            .filter(|event| event["data"]["node_id"] == request)
            .count(),
        1
    );
    Ok(())
}
