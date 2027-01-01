use super::*;
use crate::orchestration::{dag, delegation::configure_workflow, model::WorkState};
use crate::store::TaskMode;
use crate::workflow::{builtin, config, roles};

mod checked_implementation;
mod nexus;

pub(crate) fn dispatch(phase: &str, context: &Value, args: &[Value]) -> Result<Value> {
    let mut reservations = crate::orchestration::delegation::Reservations::default();
    let mut actions = Vec::new();
    let token = crate::id();
    for (index, args) in args.iter().enumerate() {
        let id = index.to_string();
        let call = json!({"name":"delegate_task","call_id":id,"args":args});
        let receipt = reservations.stage(
            &token,
            &call,
            context,
            context["can_delegate"].is_boolean(),
            phase == "research_analyze",
        )?;
        let operation = json!({"name":"delegate_task","args":args,"delegation":{
            "task_id":receipt["task_id"], "thread_id":receipt["thread_id"], "mode":receipt["mode"]
        }});
        reservations.accept(&json!({"toolCallId":id, "isError":false,
            "result":{"details":{"operation":operation, "dispatch":true}}}))?;
        actions.push(operation);
    }
    reservations.finish()?;
    let frame = crate::brainstorming::dispatch_plan(phase, context, &actions)?;
    research::validate(&frame, context)?;
    Ok(frame)
}

#[test]
fn delegation_preferences_do_not_limit_reservations_or_registration() -> Result<()> {
    let (dir, store) = crate::test_support::store()?;
    let snapshot=config::load_text(&dir.path().join("roles.json"),&json!({
        "name":"Scoped","entry":"lead","roles":{
            "lead":{"prompt":"Plan","delegates":["lead","reader"],"hooks":{"after_agent":[{"handler":"agent:reviewer"}]}},
            "reader":{"prompt":"Check","delegates":[]},
            "reviewer":{"prompt":"Review"}
        }
    }).to_string())?;
    let task = store.write(|db| {
        db.add_local_mode(
            &crate::settings::spec_from_text("Scope research")?,
            json!({"agent_workflow":snapshot}),
            TaskMode::Brainstorming,
        )
    })?;
    let mut context = json!({"workflow_role":"reviewer"});
    configure_workflow(&task, &mut context)?;
    let phase = "brainstorm_overall";
    let rejected =
        dispatch(phase, &context, &[json!({"task":"Repeat","role":"lead"})]).unwrap_err();
    assert!(
        rejected.to_string().contains("self_call_limit"),
        "{rejected:#}"
    );
    let frame = dispatch(
        phase,
        &context,
        &[
            json!({"task":"Read","role":"reader"}),
            json!({"task":"Check","role":"reviewer"}),
            json!({"task":"Ask"}),
        ],
    )?;
    let mut child = json!({
        "assignment":frame["analysts"][0],
        "scheduler_purpose":"research.assigned",
        "can_delegate":true
    });
    configure_workflow(&task, &mut child)?;
    assert_eq!(child["workflow_role"], "reader");
    assert!(
        crate::brainstorming::tools("research_analyze", true, &child)
            .iter()
            .any(|op| op["name"] == "delegate_task")
    );
    dispatch(
        "research_analyze",
        &child,
        &[json!({"task":"Ask","role":"lead"})],
    )?;
    dispatch("research_analyze", &child, &[json!({"task":"Ask"})])?;
    let mut invalid = frame.clone();
    invalid["analysts"][0]["role"] = json!("reviewer");
    assert!(research::validate(&invalid, &context).is_err());
    invalid["analysts"][0]["role"] = json!("unknown");
    invalid["analysts"][0]["workflow_role"] = json!("unknown");
    let mut data = task.data.clone();
    workflow::State::initial().store_into(&mut data);
    let error = store
        .write(|db| register(db, &task, &mut data, invalid))
        .unwrap_err();
    assert!(
        error.to_string().contains("Unknown workflow role"),
        "{error:#}"
    );
    store.write(|db| register(db, &task, &mut data, frame))?;
    Ok(())
}

#[test]
fn workflow_delegates_only_a_brief_and_references_from_the_frozen_pool() -> Result<()> {
    let (dir, store) = crate::test_support::store()?;
    let path = dir.path().join("roles.json");
    std::fs::write(
        &path,
        json!({"name":"development","entry":"writer","roles":{
            "writer":{"prompt":"private writer instructions"},
            "auditor":{"prompt":"private analyst instructions"}
        }})
        .to_string(),
    )?;
    let snapshot = config::load(&path)?;
    // A display name alone cannot grant a document workflow a checked checkout.
    assert_eq!(
        crate::workflow::delivery_mode(&snapshot["definition"])?,
        TaskMode::Brainstorming
    );
    let mut task = store.write(|db| {
        db.add_local_mode(
            &crate::settings::spec_from_text("private parent objective")?,
            json!({"agent_workflow":snapshot}),
            TaskMode::Brainstorming,
        )
    })?;
    std::fs::remove_file(path)?;
    let mut context = json!({"base":"base","version":1});
    configure_workflow(&task, &mut context)?;
    let tools = crate::brainstorming::tools("brainstorm_overall", true, &context);
    let delegate = tools
        .iter()
        .find(|op| op["name"] == "delegate_task")
        .unwrap();
    assert!(!delegate.to_string().contains("private"));
    let assign = |args: &[Value]| dispatch("brainstorm_overall", &context, args);
    let first = json!({"title":"Audit the evidence","task":"Check the claim","role":"auditor","references":[{"thread_id":"parent","message_id":"msg-17"}]});
    let mut second = first.clone();
    second["references"][0]["message_id"] = json!(18);
    second["mode"] = json!("wait");
    let frame = assign(&[
        first.clone(),
        second,
        json!({"task":"Explore alternatives"}),
    ])?;
    assert_eq!(frame["analysts"][0]["title"], "Audit the evidence");
    assert_eq!(frame["analysts"][0]["detail"], "Check the claim");
    assert!(assign(&[first.clone(), first.clone()]).is_err());
    assert!(assign(&[first.clone(), patch(&first, json!({"title":"Rename"}))]).is_err());
    for invalid in [
        json!({"role":"researcher"}),
        json!({"role":null}),
        json!({"pass_context":false}),
        json!({"mode":"immediate"}),
        json!({"mode":null}),
        json!({"delegation":{"task_id":"forged"}}),
        json!({"context":"fork"}),
        json!({"references":[{"thread_id":"parent","text":"inline history"}]}),
        json!({"references":[{}]}),
        json!({"references":"bad"}),
        json!({"title":null}),
        json!({"title":"  "}),
        json!({"title":"one\ntwo"}),
        json!({"title":"a".repeat(81)}),
        json!({"task":" "}),
    ] {
        assert!(assign(&[patch(&first, invalid)]).is_err());
    }
    let mut incomplete = frame.clone();
    incomplete["analysts"][1]
        .as_object_mut()
        .unwrap()
        .remove("delegation");
    let mut data = task.data.clone();
    assert!(
        store
            .write(|db| register(db, &task, &mut data, incomplete))
            .is_err()
    );
    assert_eq!(data, task.data);
    task.data["research_frame"] = frame;
    task.data["operator_guidance"] = json!([{"text":"private directions"}]);
    task.data["research_probe"] =
        json!({"question":"Recheck applicability","summary":"private reason"});
    task.data["research_ideas"] = json!([{"result":{"notes":"private prior report"}}]);
    let parent = patch(
        &context,
        json!({"untrusted_material":["private evidence"],"untrusted_candidate_documents":["private draft"],"brainstorm_plan":"private plan"}),
    );
    let input = research_input(&task, &parent, 0, "node")?;
    assert_eq!(input["assignment"]["references"], first["references"]);
    assert_eq!(input["workflow_role"], "auditor");
    assert_eq!(
        roles::resolve(&task, "research_analyze", &input)?.as_deref(),
        Some("auditor")
    );
    assert!(!input.to_string().contains("private"));
    let follow_up = follow_up_input(&task, &parent, 0, "node", "submission")?;
    assert!(!follow_up.to_string().contains("private"));
    assert_eq!(
        follow_up["untrusted_probe"]["question"],
        "Recheck applicability"
    );
    let generic = research_input(&task, &parent, 2, "other")?;
    assert_eq!(generic.get("workflow_role"), Some(&Value::Null));
    assert!(roles::resolve(&task, "research_analyze", &generic)?.is_none());
    assert!(
        dispatch(
            "research_analyze",
            &generic,
            &[json!({"role":"writer","task":"Review wording"})]
        )
        .is_ok()
    );
    task.data["research_frame"]["analysts"][0]["role"] = json!("unknown");
    assert!(research_input(&task, &parent, 0, "node").is_err());
    task.data.as_object_mut().unwrap().remove("agent_workflow");
    assert!(configure_workflow(&task, &mut json!({})).is_err());
    Ok(())
}

#[test]
fn workflow_scheduler_replays_a_settled_assistant_and_keeps_cancelled_slots_retired() -> Result<()>
{
    let (_dir, rt, _, prior, _) =
        crate::brainstorming::research_tests::research_runtime(1, "standard")?;
    let script = rt.root.join("pi");
    let peer = std::fs::read_to_string(&script)?;
    let (handshake, _) = peer
        .split_once("\nguide=")
        .context("Missing fixture handshake.")?;
    crate::test_support::write_script(
        &script,
        format!(
            r#"{handshake}
grep -q '"agent_workflow":true' "$ORBITA_CONTEXT"
if grep -q 'pass_context' "$ORBITA_CONTEXT"; then exit 15; fi
case "$frame" in *private_parent*) exit 16 ;; esac
printf '%s\n' '{{"type":"message_end","message":{{"role":"assistant","stopReason":"stop","content":[{{"type":"text","text":"Checked the public sample"}}]}}}}' '{{"type":"agent_settled","aborted":false}}'
"#
        ),
        0o700,
    )?;

    let snapshot = builtin(TaskMode::Brainstorming)?;
    let (task, run, node, cancelled) = rt.store.write(|db| {
        db.abandon(&prior)?;
        let task = db.add_local_mode(
            &crate::settings::spec_from_text("private_parent")?,
            json!({"agent_workflow":snapshot}),
            TaskMode::Brainstorming,
        )?;
        let mut context = json!({});
        configure_workflow(&task, &mut context)?;
        let frame = dispatch(
            "brainstorm_overall",
            &context,
            &[
                json!({"task":"Inspect public sample"}),
                json!({"role":"product","task":"Compare alternatives"}),
            ],
        )?;
        let mut data = task.data.clone();
        register(db, &task, &mut data, frame)?;
        data["research_base"] = json!("base");
        let task = db.test_transition(&task, &task.phase, "work_step", data, json!({}))?;
        let run = db.start(&task)?;
        let analysts = task
            .data
            .pointer("/research_frame/analysts")
            .unwrap()
            .as_array()
            .unwrap();
        dag::sync_research_plan(db, &task, Some(&run), analysts, &[], false)?;
        let node = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
        dag::transition_state(
            db,
            &task,
            Some(&run),
            &node.node_id,
            WorkState::Working,
            "scheduled",
        )?;
        let cancelled = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
        Ok((task, run, node, cancelled))
    })?;
    let parent = json!({"base":"base","version":1,"untrusted_material":["private_parent"]});
    let input = research_input(&task, &parent, 0, &node.node_id)?;
    let report = saved_contribution(
        &rt,
        &task,
        &run,
        &rt.root,
        "research_analyze",
        "Researcher 1",
        &input,
    )?;
    assert_eq!(report.result["notes"], "Checked the public sample");
    let submitted = &report.result["submission_id"];
    crate::workflow::tools::call(
        &rt,
        &task,
        &run,
        "brainstorm_overall",
        &parent,
        &json!({
            "name":"task_cancel", "args":{"task_id":cancelled.node_id,"reason":"No longer needed"},
            "call_id":"retire","session_id":"author"
        }),
    )?;
    let late = research_input(&task, &parent, 1, &cancelled.node_id)?;
    assert!(recovery::begin_invocation(&rt, &task, &run, &late).is_err());
    let (live, retry) = rt.store.write(|db| {
        let mut data = patch(&task.data, json!({"research_ideas":[report,null]}));
        assert_eq!(settled_count(db, &task, &mut data)?, 1);
        assert_eq!(data["research_frame"]["analysts"][1]["cancelled"], true);
        data["research_frame"]["analysts"][1]["assignment_generation"] = json!(99);
        assert!(settled_count(db, &task, &mut data).is_err());
        db.abandon(&run)?;
        let live = db.get(&task.id)?;
        let retry = db.start(&live)?;
        Ok((live, retry))
    })?;
    let next = self::run(
        &rt,
        &live,
        &retry,
        Workspace {
            root: rt.root.clone(),
            permit: rt.work_permit()?,
        },
        &parent,
    )?;
    assert_eq!(next.data["research_outline"]["scale"]["analysts"], 1);
    assert_eq!(
        next.data["research_ideas"][0]["result"]["submission_id"],
        *submitted
    );
    assert_eq!(next.data["work_state"]["step"], "synthesize");
    assert_eq!(
        rt.store
            .task_events(&next, "workflow_result_returned", 10)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn retired_slots_outside_the_current_frame_do_not_resume_a_parent() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let task = db.add_topic("Retired slots")?;
        let run = db.start(&task)?;
        let analysts =
            [json!({"title":"A", "detail":"A", "role":"researcher", "assignment_generation":0})];
        dag::sync_research_plan(db, &task, Some(&run), &analysts, &[], false)?;
        let child = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
        dag::transition_state(
            db,
            &task,
            Some(&run),
            &child.node_id,
            WorkState::Cancelled,
            "retired",
        )?;
        assert!(
            dag::parents_ready_to_resume(db, &task.id, task.revision, version(&task)?)?.is_empty()
        );
        Ok(())
    })
}

#[test]
fn self_call_limit_is_rechecked_after_two_parallel_reservations() -> Result<()> {
    let (_dir, rt, _, _, _) =
        crate::brainstorming::research_tests::research_runtime(1, "standard")?;
    let mode = TaskMode::Brainstorming;
    let mut definition = builtin(mode)?["definition"].clone();
    let entry = string(&definition, "entry")?.to_owned();
    definition["roles"][&entry]["self_call_limit"] = json!(1);
    let snapshot = config::load_text(&rt.root.join("enabled.json"), &definition.to_string())?;
    let (task, run) = rt.store.write(|db| {
        let task = db.add_local_mode(&crate::settings::spec_from_text("Independent branches")?, json!({"agent_workflow":snapshot}), mode)?;
        let mut context = json!({});
        configure_workflow(&task, &mut context)?;
        let frame = dispatch("brainstorm_overall", &context, &[
            json!({"role":entry,"task":"Read the protocol"}),
            json!({"role":entry,"task":"Look for release notes"}),
        ])?;
        let mut data = patch(&task.data, json!({"work_version":1,"work_state":{"step":"overall","epoch":1,"stalled":0},"research_base":"base"}));
        register(db, &task, &mut data, frame)?;
        let task = db.test_transition(&task, &task.phase, "work_step", data, json!({}))?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    for index in 0..2 {
        let node = rt.store.write(|db| {
            let node = dag::find_research_node(db, &task, &format!("analyst-{index}"))?.unwrap();
            dag::transition_state(
                db,
                &task,
                Some(&run),
                &node.node_id,
                WorkState::Working,
                "scheduled",
            )
        })?;
        let mut input = research_input(
            &task,
            &json!({"base":"base","version":1}),
            index,
            &node.node_id,
        )?;
        branch::prepare(&rt, &task, &node, false, &mut input)?;
        input["invocation_id"] = json!(recovery::begin_invocation(&rt, &task, &run, &input)?.id);
        let calls = [json!({"role":entry,"task":"Recheck one item"})];
        let denied = dispatch("research_analyze", &input, &calls).unwrap_err();
        assert!(
            denied.to_string().contains("self_call_limit=1"),
            "{denied:#}"
        );
        let mut forged = input.clone();
        forged
            .as_object_mut()
            .unwrap()
            .remove("exhausted_self_call");
        let recursive = dispatch("research_analyze", &forged, &calls)?;
        let denied = rt
            .store
            .write(|db| branch::dispatch(db, &task, &run, &input, &recursive))
            .unwrap_err();
        assert!(
            denied.to_string().contains("self_call_limit=1"),
            "{denied:#}"
        );
        assert!(
            rt.store
                .read(|db| dag::research_children(db, &node.node_id))?
                .is_empty()
        );
    }
    Ok(())
}

#[test]
fn workflow_both_modes_persist_nested_research_and_reject_stale_invocations() -> Result<()> {
    let (_dir, rt, _, _, _) =
        crate::brainstorming::research_tests::research_runtime(1, "standard")?;
    for mode in [TaskMode::Brainstorming, TaskMode::Development] {
        let snapshot = builtin(mode)?;
        let (task, run, node) = rt.store.write(|db| {
            let task = db.add_local_mode(&crate::settings::spec_from_text("private root objective")?, json!({"agent_workflow":snapshot}), mode)?;
            let mut context = json!({});
            configure_workflow(&task, &mut context)?;
            let frame = dispatch("brainstorm_overall", &context, &[json!({"role":"researcher","task":"Compare supported versions"})])?;
            let mut data = patch(&task.data, json!({"work_version":1,"work_state":{"step":"overall","epoch":1,"stalled":0},"research_base":"base"}));
            register(db, &task, &mut data, frame)?;
            let task = db.test_transition(&task, &task.phase, "work_step", data, json!({}))?;
            let run = db.start(&task)?;
            dag::sync_research_plan(db, &task, Some(&run), task.data["research_frame"]["analysts"].as_array().unwrap(), &[], false)?;
            let node = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
            let node = dag::transition_state(db, &task, Some(&run), &node.node_id, WorkState::Working, "scheduled")?;
            Ok((task, run, node))
        })?;
        let mut input =
            research_input(&task, &json!({"base":"base","version":1}), 0, &node.node_id)?;
        branch::prepare(&rt, &task, &node, false, &mut input)?;
        input["invocation_id"] = json!(recovery::begin_invocation(&rt, &task, &run, &input)?.id);
        let frame = dispatch(
            "research_analyze",
            &input,
            &[
                json!({"role":"web_researcher","task":"Find public release dates"}),
                json!({"role":"web_researcher","task":"Verify public support periods"}),
            ],
        )?;
        let mut bypass = input.clone();
        bypass.as_object_mut().unwrap().remove("disabled_self_call");
        bypass
            .as_object_mut()
            .unwrap()
            .remove("exhausted_self_call");
        let recursive = dispatch(
            "research_analyze",
            &bypass,
            &[json!({"role":"researcher","task":"Narrower study"})],
        )?;
        let denied = rt
            .store
            .write(|db| branch::dispatch(db, &task, &run, &input, &recursive))
            .unwrap_err();
        assert!(denied.to_string().contains("self_call_limit"), "{denied:#}");
        assert!(
            rt.store
                .read(|db| dag::research_children(db, &node.node_id))?
                .is_empty()
        );
        let children = rt.store.write(|db| {
            for (key, state) in [
                ("hook-running", WorkState::Working),
                ("hook-complete", WorkState::Completed),
            ] {
                dag::upsert_research_node(
                    db,
                    &task,
                    Some(&run),
                    &node,
                    key,
                    "Hook",
                    "Review",
                    state,
                    0,
                    &Default::default(),
                    None,
                )?;
            }
            branch::dispatch(db, &task, &run, &input, &frame)?;
            assert_eq!(dag::direct_children(db, &node.node_id)?.len(), 4);
            dag::research_children(db, &node.node_id)
        })?;
        assert_eq!(children.len(), 2);
        assert_ne!(children[0].node_id, children[1].node_id);
        assert!(
            rt.store
                .write(|db| branch::dispatch(db, &task, &run, &input, &frame))
                .is_err()
        );
        rt.store.write(|db| {
            assert!(branch::restore(db, &task, &run, &node, 1)?);
            for child in &children {
                let saved = dag::assignment(db, child)?;
                let mut grandchild = assignment_input(
                    &task,
                    &input,
                    child.display_id(),
                    &saved["assignment"],
                    &child.node_id,
                )?;
                branch::prepare(&rt, &task, child, false, &mut grandchild)?;
                assert_eq!(
                    roles::resolve(&task, "research_analyze", &grandchild)?.as_deref(),
                    Some("web_researcher")
                );
                assert!(!grandchild.to_string().contains("private root"));
                assert!(
                    !grandchild
                        .to_string()
                        .contains("Compare supported versions")
                );
                assert!(
                    dispatch(
                        "research_analyze",
                        &grandchild,
                        &[json!({"task":"Select applicable versions"})]
                    )
                    .is_ok()
                );
            }
            let ready =
                || dag::parents_ready_to_resume(db, &task.id, task.revision, version(&task)?);
            assert!(ready()?.is_empty());
            for child in &children {
                dag::cancel_workflow_node(db, &task, &run, child, "Withdrawn")?;
            }
            // Restart synchronizes the top-level plan before restoring branches.
            let analysts = task
                .data
                .pointer("/research_frame/analysts")
                .unwrap()
                .as_array()
                .unwrap();
            dag::sync_research_plan(db, &task, Some(&run), analysts, &[], false)?;
            let pending = dag::get_node(db, &node.node_id)?;
            assert!(branch::restore(db, &task, &run, &pending, 1)?);
            assert_eq!(ready()?, vec![dag::get_node(db, &node.node_id)?]);
            Ok(())
        })?;
        branch::prepare(&rt, &task, &node, true, &mut input)?;
        let reports = input["untrusted_ideas"].as_array().unwrap();
        assert_eq!(reports.len(), 2);
        assert!(reports.iter().all(|item| item["status"] == "cancelled"));
        rt.store.write(|db| {
            let waiting = dag::get_node(db, &node.node_id)?;
            dag::cancel_workflow_node(db, &task, &run, &waiting, "Withdrawn")?;
            let ready = dag::parents_ready_to_resume(db, &task.id, task.revision, version(&task)?)?;
            assert_eq!(ready.len(), 1);
            assert!(ready[0].parent_id.is_none());
            db.execute(
                "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?1",
                [&node.node_id],
            )?;
            assert!(
                dag::parents_ready_to_resume(db, &task.id, task.revision, version(&task)?)?
                    .is_empty()
            );
            Ok(())
        })?;
    }
    Ok(())
}
