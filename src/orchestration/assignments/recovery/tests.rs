use super::*;
use crate::Runtime;
use crate::brainstorming::research_tests::research_runtime;
use crate::orchestration::submissions::{self, SubmissionLease, SubmitOutcome};
use std::sync::Barrier;

fn fixture() -> Result<(tempfile::TempDir, Runtime, Task, String, SubmissionLease)> {
    let (dir, rt, owner, old, _) = research_runtime(4, "standard")?;
    let config = rt.root.join(".loop.toml");
    let settings = std::fs::read_to_string(&config)?;
    std::fs::write(
        config,
        settings.replace("[run]", "[run]\nhost_work_limit=1"),
    )?;
    let rt = Runtime::for_test(&rt.root)?;
    let (task, run, node) = rt.store.write(|db| {
        let mut data = owner.data.clone();

        data["research_frame"]["analysts"]
            .as_array_mut()
            .unwrap()
            .truncate(1);
        let task = db.transition(
            &owner,
            "brainstorm_plan",
            "work_step",
            data,
            json!({}),
            Some(&old),
            0,
        )?;
        let run = db.start(&task)?;
        dag::sync_research_plan(
            db,
            &task,
            Some(&run),
            task.data["research_frame"]["analysts"].as_array().unwrap(),
            &[],
            false,
        )?;
        let node = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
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
    let issued = begin_invocation(
        &rt,
        &task,
        &run,
        &json!({
            "policy_digest":"policy","role_id":"analyst-0","role_model":"researcher","orch_node_id":node.node_id,"assignment_key":"initial","scheduler_purpose":"research.assigned",
            "assignment":task.data["research_frame"]["analysts"][0]
        }),
    )?;
    let lease = SubmissionLease {
        scope: scope(&task)?,
        node_id: node.node_id,
        generation: 0,
        invocation_id: issued.id,
        purpose: "research.assigned".into(),
        assignment_key: "initial".into(),
        input_digest: records::canonical_digest(&task.data["research_frame"]["analysts"][0]),
        independent: false,
        parent_submission_id: None,
        probe_question: None,
        model_identity: Some(json!({"canonical":"fixture/worker"})),
        policy_digest: "policy".into(),
        session_id: Some("worker".into()),
    };
    Ok((dir, rt, task, run, lease))
}

fn submit(rt: &Runtime, task: &Task, run: &str, lease: &SubmissionLease) -> Result<SubmitOutcome> {
    rt.store.write(|db| {
        submissions::submit_settled_tx(db, task, run, lease, "Complete research report")
    })
}

#[test]
fn settled_reply_requires_the_current_workflow_and_session() -> Result<()> {
    let (_dir, rt, task, run, lease) = fixture()?;
    let mut unbound = task.clone();
    unbound
        .data
        .as_object_mut()
        .unwrap()
        .remove("agent_workflow");
    assert!(submit(&rt, &unbound, &run, &lease).is_err());
    assert!(
        rt.store
            .write(|db| dag::sync_research_plan(db, &unbound, Some(&run), &[], &[], false))
            .is_err()
    );
    let mut missing = lease.clone();
    missing.session_id = None;
    assert!(submit(&rt, &task, &run, &missing).is_err());
    missing.session_id = lease.session_id.clone();
    missing.model_identity = None;
    assert!(submit(&rt, &task, &run, &missing).is_err());
    missing.model_identity = Some(json!({"canonical":"  "}));
    assert!(submit(&rt, &task, &run, &missing).is_err());
    let settle = |text: &str| {
        rt.store
            .write(|db| submissions::submit_settled_tx(db, &task, &run, &lease, text))
    };
    let invalid = settle("  ")?;
    assert!(!invalid.ok && !invalid.recorded);
    assert_eq!(invalid.error.unwrap().field, "report");
    rt.store.read(|db| {
        assert!(records::list(db, &lease.scope, RecordKind::Submission)?.is_empty());
        assert_eq!(
            records::list(db, &lease.scope, RecordKind::Attempt)?.len(),
            1
        );
        assert_eq!(
            dag::get_node(db, &lease.node_id)?.work_state,
            WorkState::Working
        );
        Ok(())
    })?;
    let body = format!(
        "  {{\"status\":\"blocked\",\"report\":null}}\n{}\n",
        "e\u{0301}🌱测试".repeat(1000)
    );
    let result = settle(&body)?;
    assert!(result.recorded && result.ok);
    let again = settle(&body)?;
    assert!(again.duplicate && !again.recorded);
    assert_eq!(result.submission_id, again.submission_id);
    assert!(settle("changed").is_err());
    let mut different = lease.clone();
    different.session_id = Some("other".into());
    assert!(
        rt.store
            .write(|db| submissions::submit_settled_tx(db, &task, &run, &different, &body))
            .is_err()
    );
    different.session_id = lease.session_id.clone();
    different.model_identity = Some(json!({"canonical":"other/model"}));
    assert!(
        rt.store
            .write(|db| submissions::submit_settled_tx(db, &task, &run, &different, &body))
            .is_err()
    );
    rt.store.read(|db| {
        let saved = records::list(db, &lease.scope, RecordKind::Submission)?;
        assert_eq!(saved.len(), 1);
        let record = &saved[0];
        assert_eq!(record.body["status"], "deliver");
        assert_eq!(record.body["report"], body);
        assert_eq!(record.session_id, lease.session_id);
        assert_eq!(record.body["invocation_id"], lease.invocation_id);
        assert_eq!(
            string(&record.body, "summary")?.chars().count(),
            submissions::MAX_SUMMARY_SCALARS
        );
        let page = submissions::read_submission_tx(
            db,
            &task,
            &run,
            &json!({"role_id":"research_lead"}),
            &record.id,
            "report",
            0,
            records::DEFAULT_PAGE_LIMIT,
        )?;
        assert_eq!(page.total, body.chars().count());
        assert!(!page.complete);
        assert_eq!(
            page.text,
            body.chars()
                .take(records::DEFAULT_PAGE_LIMIT)
                .collect::<String>()
        );
        Ok(())
    })
}

#[test]
fn rejected_replies_never_store_the_rejected_text() -> Result<()> {
    let (_dir, rt, task, run, lease) = fixture()?;
    let private = format!("ghp_{}", "x".repeat(40));
    assert_ne!(crate::redact(&private), private);
    let receipt = rt
        .store
        .write(|db| submissions::submit_settled_tx(db, &task, &run, &lease, &private))?;
    assert!(!receipt.ok);
    assert_eq!(receipt.error.unwrap().code, "secret_detected");
    rt.store.read(|db| {
        assert!(records::list(db, &lease.scope, RecordKind::Submission)?.is_empty());
        let attempts = records::list(db, &lease.scope, RecordKind::Attempt)?;
        assert_eq!(attempts.len(), 1);
        assert!(!attempts[0].body.to_string().contains(&private));
        Ok(())
    })?;
    assert!(
        !json!(
            rt.store
                .task_events(&task, "research_submission_rejected", 10)?
        )
        .to_string()
        .contains(&private)
    );
    Ok(())
}

fn reservation() -> Value {
    let id = format!("n_{}", crate::id());
    json!({"task_id":id,"thread_id":id,"mode":"async"})
}

#[test]
fn nested_dispatch_survives_interruption_and_retires_with_its_parent() -> Result<()> {
    use crate::orchestration::assignments::branch;
    let (_dir, rt, task, run, lease) = fixture()?;
    let assignments = task.data["research_frame"]["analysts"].as_array().unwrap();
    let mut input = json!({"assignment":assignments[0], "invocation_id":lease.invocation_id, "orch_node_id":lease.node_id});
    crate::orchestration::delegation::configure_workflow(&task, &mut input)?;
    let jobs = json!({"status":"frame","summary":"Cross-check evidence","analysts":[
        {"title":"Independent","role":"critic","detail":"Blind check","independent":true,"workflow_role":"critic","delegation":reservation()},
        {"title":"Peer","role":"tech","detail":"Contrast options","delegation":reservation()}
    ]});
    let mut at_limit = rt.store.read(|db| dag::get_node(db, &lease.node_id))?;
    for (depth, can_split) in [(1, true), (4, true), (7, true), (8, false)] {
        at_limit.depth = depth;
        let mut test_input = json!({"scheduler_purpose":"research.assigned"});
        crate::orchestration::delegation::configure_workflow(&task, &mut test_input)?;
        branch::prepare(&rt, &task, &at_limit, false, &mut test_input)?;
        let tools = crate::brainstorming::tools("research_analyze", true, &test_input);
        assert_eq!(
            tools.iter().any(|op| op["name"] == "delegate_task"),
            can_split
        );
    }
    let children = rt.store.write(|db| {
        branch::dispatch(db, &task, &run, &input, &jobs)?;
        dag::direct_children(db, &lease.node_id)
    })?;
    assert_eq!(children.len(), 2);
    assert!(children[0].policy.independent);
    assert_eq!(
        rt.store.read(|db| dag::assignment(db, &children[0]))?["assignment"]["workflow_role"],
        "critic"
    );
    assert!(submit(&rt, &task, &run, &lease).is_err());
    assert!(
        rt.store
            .write(|db| branch::dispatch(db, &task, &run, &input, &jobs))
            .is_err()
    );

    let mut original = None;
    for (i, child) in children.iter().enumerate() {
        let job = rt.store.write(|db| {
            dag::transition_state(
                db,
                &task,
                Some(&run),
                &child.node_id,
                WorkState::Working,
                "scheduled",
            )?;
            Ok(dag::assignment(db, child)?["assignment"].clone())
        })?;
        if i == 1 {
            // An interrupted sibling must be the only runnable node.
            rt.store.write(|db| {
                dag::sync_research_plan(db, &task, Some(&run), assignments, &[], false)?;
                restore(db, &task, &run, assignments, &mut [Value::Null])?;
                let ready = dag::ready_nodes(db, &task.id, task.revision, version(&task)?)?;
                assert_eq!(ready.len(), 1);
                assert_eq!(ready[0].node_id, child.node_id);
                assert!(
                    dag::parents_ready_to_resume(db, &task.id, task.revision, version(&task)?)?
                        .is_empty()
                );
                dag::transition_state(
                    db,
                    &task,
                    Some(&run),
                    &child.node_id,
                    WorkState::Working,
                    "scheduled",
                )
            })?;
        }
        let mut child_input = json!({"policy_digest":"policy","role_id":child.display_id(),"role_model":job["role"],"orch_node_id":child.node_id,"assignment":job,
            "assignment_key":"initial","scheduler_purpose":"research.assigned"});
        let invocation = begin_invocation(&rt, &task, &run, &child_input)?;
        child_input["invocation_id"] = json!(invocation.id);
        let child_lease = SubmissionLease {
            node_id: child.node_id.clone(),
            invocation_id: invocation.id,
            independent: child.policy.independent,
            input_digest: records::canonical_digest(&child_input["assignment"]),
            ..lease.clone()
        };
        if i == 0 {
            assert!(
                rt.store
                    .write(|db| branch::dispatch(db, &task, &run, &child_input, &jobs))
                    .is_err()
            );
        } else {
            assert!(
                rt.store
                    .read(|db| submissions::read_submission_tx(
                        db,
                        &task,
                        &run,
                        &child_input,
                        original.as_deref().unwrap(),
                        "report",
                        0,
                        100
                    ))
                    .is_err()
            );
        }
        let id = submit(&rt, &task, &run, &child_lease)?
            .submission_id
            .unwrap();
        if i == 0 {
            original = Some(id);
        }
    }
    let parent = rt.store.write(|db| {
        dag::sync_research_plan(db, &task, Some(&run), assignments, &[], false)?;
        restore(db, &task, &run, assignments, &mut [Value::Null])?;
        let ready = dag::parents_ready_to_resume(db, &task.id, task.revision, version(&task)?)?;
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].node_id, lease.node_id);
        dag::transition_state(
            db,
            &task,
            Some(&run),
            &lease.node_id,
            WorkState::Working,
            "scheduled",
        )
    })?;
    branch::prepare(&rt, &task, &parent, true, &mut input)?;
    assert_eq!(input["untrusted_ideas"].as_array().unwrap().len(), 2);
    assert_eq!(
        input["untrusted_ideas"][0]["submission_id"],
        original.as_deref().unwrap()
    );
    input["scheduler_purpose"] = json!("research.assigned");
    input["assignment_key"] = json!("initial");
    input["policy_digest"] = json!("policy");
    input["invocation_id"] = json!(begin_invocation(&rt, &task, &run, &input)?.id);
    rt.store.write(|db| {
        let page = submissions::read_submission_tx(
            db,
            &task,
            &run,
            &input,
            original.as_deref().unwrap(),
            "report",
            0,
            100,
        )?;
        assert_eq!(page.text, "Complete research report");
        dag::sync_research_plan(
            db,
            &task,
            Some(&run),
            &[json!({"assignment_generation":1,"title":"New"})],
            &[],
            false,
        )?;
        for child in children {
            assert_eq!(
                dag::get_node(db, &child.node_id)?.work_state,
                WorkState::Cancelled
            );
        }
        Ok(())
    })
}

#[test]
fn returning_researcher_appends_batches_and_recovers_every_report() -> Result<()> {
    use crate::orchestration::assignments::branch;
    let (_dir, rt, task, run, lease) = fixture()?;
    let assignments = task.data["research_frame"]["analysts"].as_array().unwrap();
    let mut input = json!({
        "assignment":assignments[0], "invocation_id":lease.invocation_id,
        "orch_node_id":lease.node_id, "assignment_key":"initial",
        "scheduler_purpose":"research.assigned", "policy_digest":"policy", "role_id":"analyst-0","role_model":assignments[0]["role"]
    });
    crate::orchestration::delegation::configure_workflow(&task, &mut input)?;
    let batch = |start: usize, count: usize| {
        let jobs = (start..start + count)
            .map(|i| {
                json!({"delegation":reservation(),"title":format!("Check {i}"),"role":"tech","detail":format!("Verify source {i}?")})
            })
            .collect::<Vec<_>>();
        json!({"status":"frame","summary":"Verify sources","analysts":jobs})
    };
    let dispatch = |request: &Value, jobs: &Value| {
        rt.store
            .write(|db| branch::dispatch(db, &task, &run, request, jobs))
    };
    assert!(dispatch(&input, &batch(0, 0)).is_err());
    let mut receipts = Vec::new();
    // Duplicate batches fail atomically. A new source permits another check.
    for (round, count) in [1, 9, 1].into_iter().enumerate() {
        let mut jobs = batch(round * 10, count);
        if count > 1 {
            let mut duplicated = jobs.clone();
            duplicated["analysts"][1] = duplicated["analysts"][0].clone();
            assert!(dispatch(&input, &duplicated).is_err());
        }
        if round > 0 {
            assert!(dispatch(&input, &batch(0, 1)).is_err());
            jobs["analysts"][0] = batch(0, 1)["analysts"][0].clone();
            let mut replay = batch(30, 2);
            replay["analysts"][1] = jobs["analysts"][0].clone();
            replay["analysts"][1]["references"] = json!([]);
            assert!(dispatch(&input, &replay).is_err());
            jobs["analysts"][0]["reason"] = json!(format!("New independent source {round}"));
        }
        let targets = dispatch(&input, &jobs)?;
        assert_eq!(targets.len(), count);
        assert!(dispatch(&input, &jobs).is_err());
        let pending = rt.store.write(|db| {
            dag::sync_research_plan(db, &task, Some(&run), assignments, &[], false)?;
            restore(db, &task, &run, assignments, &mut [Value::Null])?;
            dag::ready_nodes(db, &task.id, task.revision, version(&task)?)
        })?;
        assert_eq!(pending.len(), count);
        for child in pending {
            let job = rt.store.write(|db| {
                dag::transition_state(
                    db,
                    &task,
                    Some(&run),
                    &child.node_id,
                    WorkState::Working,
                    "scheduled",
                )?;
                Ok(dag::assignment(db, &child)?["assignment"].clone())
            })?;
            let invocation = begin_invocation(
                &rt,
                &task,
                &run,
                &json!({
                    "policy_digest":"policy","role_id":child.display_id(),"role_model":job["role"],"orch_node_id":child.node_id,"assignment":job,
                    "assignment_key":"initial","scheduler_purpose":"research.assigned"
                }),
            )?;
            let child_lease = SubmissionLease {
                node_id: child.node_id,
                invocation_id: invocation.id,
                input_digest: records::canonical_digest(&job),
                ..lease.clone()
            };
            let id = submit(&rt, &task, &run, &child_lease)?
                .submission_id
                .unwrap();
            receipts.push((child_lease.node_id, id));
        }
        let parent = rt.store.write(|db| {
            restore(db, &task, &run, assignments, &mut [Value::Null])?;
            let ready = dag::parents_ready_to_resume(db, &task.id, task.revision, version(&task)?)?;
            assert_eq!(ready.len(), 1);
            dag::transition_state(
                db,
                &task,
                Some(&run),
                &lease.node_id,
                WorkState::Working,
                "scheduled",
            )
        })?;
        branch::prepare(&rt, &task, &parent, true, &mut input)?;
        assert!(input["delegation_role_schema"].is_object());
        let old = input.clone();
        input["invocation_id"] = json!(begin_invocation(&rt, &task, &run, &input)?.id);
        assert!(dispatch(&old, &batch(100, 1)).is_err());
        assert_eq!(input["untrusted_ideas"][0]["title"], "Check 0");
        let reports = input["untrusted_ideas"].as_array().unwrap();
        assert_eq!(reports.len(), receipts.len());
        rt.store.read(|db| {
            let children = dag::direct_children(db, &lease.node_id)?;
            assert_eq!(children.len(), receipts.len());
            for (i, child) in children.iter().enumerate() {
                assert_eq!(child.display_id(), format!("analyst-0.{i}"));
                let id = reports[i]["submission_id"].as_str().unwrap();
                assert!(receipts.contains(&(child.node_id.clone(), id.to_owned())));
                let page =
                    submissions::read_submission_tx(db, &task, &run, &input, id, "report", 0, 100)?;
                assert_eq!(page.text, "Complete research report");
            }
            Ok(())
        })?;
    }
    let current = SubmissionLease {
        invocation_id: string(&input, "invocation_id")?.to_owned(),
        ..lease
    };
    assert!(submit(&rt, &task, &run, &current)?.recorded);
    Ok(())
}

#[test]
fn stale_invocation_is_rejected_even_with_the_same_run_and_generation() -> Result<()> {
    let (_dir, rt, task, run, mut lease) = fixture()?;
    let new_turn = begin_invocation(
        &rt,
        &task,
        &run,
        &json!({
            "policy_digest":"policy","role_id":"analyst-0","role_model":"researcher","orch_node_id":lease.node_id,"assignment_key":"initial","scheduler_purpose":"research.assigned",
            "assignment":task.data["research_frame"]["analysts"][0]
        }),
    )?;
    assert!(
        submit(&rt, &task, &run, &lease)
            .unwrap_err()
            .to_string()
            .contains("active research invocation")
    );
    lease.invocation_id = new_turn.id;
    assert!(submit(&rt, &task, &run, &lease)?.recorded);
    Ok(())
}

#[test]
fn manager_can_request_immediate_review_at_dispatch() -> Result<()> {
    let (_dir, rt, mut task, run, mut lease) = fixture()?;
    task.data["research_frame"]["analysts"][0]["review"] = json!(true);
    let result = submit(&rt, &task, &run, &lease)?;
    assert!(result.recorded && result.needs_parent_accept);
    // A guided revision still needs acceptance if the host restarts after submission.
    lease.parent_submission_id = result.submission_id;
    lease.purpose = "research.revision".into();
    lease.assignment_key = "revision_1".into();
    let assignment = &task.data["research_frame"]["analysts"][0];
    lease.input_digest = records::canonical_digest(assignment);
    lease.invocation_id = begin_invocation(
        &rt,
        &task,
        &run,
        &json!({
            "policy_digest":"policy","role_id":"analyst-0","role_model":"researcher","orch_node_id":lease.node_id, "assignment_key":lease.assignment_key,
            "scheduler_purpose":lease.purpose, "parent_submission_id":lease.parent_submission_id,
            "assignment":assignment
        }),
    )?
    .id;
    let revision = submit(&rt, &task, &run, &lease)?;
    assert!(revision.recorded && revision.needs_parent_accept);
    assert_eq!(
        rt.store
            .read(|db| dag::get_node(db, &lease.node_id))?
            .work_state,
        WorkState::ResultAvailable
    );
    Ok(())
}

#[test]
fn amendment_references_only_reach_the_new_parent_message_once() -> Result<()> {
    use crate::orchestration::mailbox;
    let (_dir, rt, task, run, lease) = fixture()?;
    let submission = submit(&rt, &task, &run, &lease)?.submission_id.unwrap();
    rt.store
        .write(|db| crate::workflow::threads::return_submission(db, &task, &run, &submission))?;
    let messages = || {
        rt.store
            .read(|db| mailbox::list_messages(db, &task.id, task.revision, lease.scope.version))
    };
    let before = messages()?;
    assert_eq!(before.len(), 1);
    let amend = || {
        rt.store.write(|db| {
            submissions::amend_submission_tx(
                db,
                &task,
                Some(&run),
                &json!({"role_id":"analyst-0"}),
                &submission,
                "correction",
                "sample size",
                "The sample had twelve entries.",
                None,
            )
        })
    };
    let receipt = amend()?;
    let after = messages()?;
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before[0]);
    let message = &after[1];
    let author = rt.store.read(|db| dag::get_node(db, &lease.node_id))?;
    assert_eq!(receipt["message_id"], message.id);
    assert_eq!(message.sender_id, author.node_id);
    assert_eq!(Some(&message.recipient_id), author.parent_id.as_ref());
    assert_eq!(
        message.evidence_refs,
        [
            format!("submission:{submission}"),
            format!("amendment:{}", receipt["amendment_id"]),
            "kind:correction".to_owned()
        ]
    );
    let duplicate = amend()?;
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["amendment_id"], receipt["amendment_id"]);
    assert_eq!(messages()?, after);
    Ok(())
}

#[test]
fn peer_challenges_are_visible_without_blocking_submission() -> Result<()> {
    use crate::orchestration::mailbox;
    let (_dir, rt, task, run, lease) = fixture()?;
    rt.store.write(|db| {
        let assignments = [json!({"assignment_generation":0,"title":"Reporter"}), json!({"assignment_generation":0,"title":"Peer"})];
        dag::sync_research_plan(db,&task,Some(&run),&assignments,&[],false)?;
        let peer = dag::find_research_node(db,&task,"analyst-1")?.unwrap();
        let request = serde_json::from_value(json!({"to":"analyst-0","kind":"challenge","message":"Check the contradictory evidence"}))?;
        mailbox::send_message(db,&task,Some(&run),&peer.node_id,0,None,&request)?;
        Ok(())
    })?;
    let delivered = submit(&rt, &task, &run, &lease)?;
    assert!(delivered.recorded && !delivered.needs_parent_accept);
    rt.store.read(|db| {
        assert_eq!(
            records::list(db, &lease.scope, RecordKind::Submission)?.len(),
            1
        );
        assert!(records::list(db, &lease.scope, RecordKind::Attempt)?.is_empty());
        assert!(dag::get_node(db, &lease.node_id)?.result.is_some());
        Ok(())
    })
}

#[test]
fn redispatch_keeps_reports_for_lead_and_retires_old_peers() -> Result<()> {
    let (_dir, rt, task, run, lease) = fixture()?;
    let id = submit(&rt, &task, &run, &lease)?.submission_id.unwrap();
    rt.store.write(|db| {
        dag::sync_research_plan(
            db,
            &task,
            Some(&run),
            &[
                json!({"assignment_generation":0,"title":"Original"}),
                json!({"assignment_generation":0,"title":"Peer"}),
            ],
            &[],
            false,
        )?;
        let peer = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
        dag::sync_research_plan(
            db,
            &task,
            Some(&run),
            &[json!({"title":"New assignment","assignment_generation":1})],
            &[],
            false,
        )?;
        let fresh = dag::get_node(db, &lease.node_id)?;
        assert_eq!(fresh.generation, 1);
        assert!(fresh.result.is_none());
        assert_eq!(
            dag::get_node(db, &peer.node_id)?.work_state,
            WorkState::Cancelled
        );
        let lead = json!({"role_id":"research_lead"});
        assert_eq!(
            submissions::read_submission_tx(db, &task, &run, &lead, &id, "report", 0, 200)?.text,
            "Complete research report"
        );
        Ok(())
    })
}

#[test]
fn s09_rollback_after_insert_leaves_no_receipt_or_completion() -> Result<()> {
    let (_dir, rt, task, run, lease) = fixture()?;
    rt.store.write(|db| {
        db.execute("CREATE TRIGGER reject_result BEFORE UPDATE OF result_json ON work_nodes BEGIN SELECT RAISE(ABORT,'injected storage failure'); END",[])?;
        Ok(())
    })?;
    let err = submit(&rt, &task, &run, &lease).unwrap_err();
    assert!(format!("{err:#}").contains("injected storage failure"));
    rt.store.write(|db| {
        assert!(records::list(db,&lease.scope,RecordKind::Submission)?.is_empty());
        assert_eq!(dag::get_node(db,&lease.node_id)?.work_state,WorkState::Working);
        assert_eq!(db.scalar::<i64>("SELECT count(*) FROM events WHERE json_extract(data,'$.reason')='result_submitted'",[])?,0);
        db.execute("DROP TRIGGER reject_result",[])?;
        Ok(())
    })?;
    assert!(submit(&rt, &task, &run, &lease)?.recorded);
    Ok(())
}

#[test]
fn e04_duplicate_callback_race_has_one_commit() -> Result<()> {
    let (_dir, rt, task, run, lease) = fixture()?;
    let barrier = Barrier::new(2);
    let race = || {
        barrier.wait();
        submit(&rt, &task, &run, &lease)
    };
    let (first, second) = std::thread::scope(|s| {
        let other = s.spawn(race);
        (race(), other.join().unwrap())
    });
    let (first, second) = (first?, second?);
    assert_ne!(first.recorded, second.recorded);
    assert_ne!(first.duplicate, second.duplicate);
    assert_eq!(first.submission_id, second.submission_id);
    rt.store.read(|db| {
        assert_eq!(records::list(db,&lease.scope,RecordKind::Submission)?.len(),1);
        assert_eq!(db.scalar::<i64>("SELECT count(*) FROM events WHERE json_extract(data,'$.reason')='result_submitted'",[])?,1);
        Ok(())
    })
}

#[test]
fn g05_stale_and_cancelled_callbacks_cannot_write() -> Result<()> {
    let (_dir, rt, task, run, mut lease) = fixture()?;
    rt.store.write(|db| {
        db.execute(
            "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?1",
            [&lease.node_id],
        )?;
        Ok(())
    })?;
    assert!(submit(&rt, &task, &run, &lease).is_err());
    lease.generation += 1;
    rt.store.write(|db| {
        dag::transition_state(
            db,
            &task,
            Some(&run),
            &lease.node_id,
            WorkState::Cancelled,
            "cancelled",
        )?;
        Ok(())
    })?;
    assert!(submit(&rt, &task, &run, &lease).is_err());
    rt.store.read(|db| {
        assert!(records::list(db, &lease.scope, RecordKind::Submission)?.is_empty());
        assert_eq!(
            dag::get_node(db, &lease.node_id)?.work_state,
            WorkState::Cancelled
        );
        Ok(())
    })
}

#[test]
fn guidance_keeps_retained_original_private_from_isolated_probe() -> Result<()> {
    let (_dir, rt, task, run, mut lease) = fixture()?;
    let original = submit(&rt, &task, &run, &lease)?.submission_id.unwrap();
    let lead = json!({"role_id":"research_lead"});
    let (next, fresh) = rt.store.write(|db| {
        let mut data = task.data.clone();
        data["work_state"]["epoch"] = json!(lease.scope.epoch + 1);
        data["research_ideas"] = json!([{"result":{"submission_id":original}}]);
        let next = db.transition(
            &task,
            "brainstorm_plan",
            "guidance_applied",
            data,
            json!({}),
            Some(&run),
            0,
        )?;
        let fresh = db.start(&next)?;
        Ok((next, fresh))
    })?;
    let mut input = json!({
        "purpose":"independent","assignment":{"independent":true,"assignment_generation":0},
        "policy_digest":"policy","role_id":"analyst-0","role_model":"researcher","orch_node_id":lease.node_id,"scheduler_purpose":"research.followup",
        "assignment_key":"probe_once","parent_submission_id":original,
        "allowed_record_ids":[original]
    });
    let issued = begin_invocation(&rt, &next, &fresh, &input)?;
    input["invocation_id"] = json!(issued.id);
    rt.store.read(|db| {
        let read = |owner: &Task, run: &str, ctx: &Value| {
            submissions::read_submission_tx(db, owner, run, ctx, &original, "report", 0, 200)
        };
        assert!(read(&task, &run, &lead).is_err());
        assert_eq!(read(&next, &fresh, &lead)?.text, "Complete research report");
        assert!(read(&next, &fresh, &input).is_err());
        let mut denied = input.clone();
        denied["allowed_record_ids"] = Value::Null;
        assert!(read(&next, &fresh, &denied).is_err());
        denied["allowed_record_ids"] = json!(["other"]);
        denied["parent_submission_id"] = json!("other");
        assert!(read(&next, &fresh, &denied).is_err());
        Ok(())
    })?;
    assert!(submit(&rt, &task, &run, &lease).is_err());
    lease.purpose = "research.followup".into();
    lease.independent = true;
    lease.input_digest = records::canonical_digest(&input["assignment"]);
    lease.parent_submission_id = Some(original.clone());
    lease.probe_question = Some("Check one fact".into());
    lease.assignment_key = "probe_once".into();
    lease.invocation_id = issued.id;
    assert!(submit(&rt, &next, &fresh, &lease).is_err());
    lease.scope = scope(&next)?;
    lease.probe_question = Some("   ".into());
    assert!(submit(&rt, &next, &fresh, &lease).is_err());
    lease.probe_question = Some("Check one fact".into());
    let supplement = submit(&rt, &next, &fresh, &lease)?.submission_id.unwrap();
    rt.store.read(|db| {
        let replay = lookup(db, &next, &fresh, &input, "worker")?.unwrap();
        assert_eq!(replay.result["submission_id"], supplement);
        assert_eq!(
            dag::get_node(db, &lease.node_id)?.result.unwrap()["submission_id"],
            original
        );
        assert!(
            submissions::read_submission_tx(
                db,
                &next,
                &fresh,
                &input,
                &supplement,
                "report",
                0,
                200
            )
            .is_err()
        );
        Ok(())
    })?;
    begin_invocation(&rt, &next, &fresh, &input)?;
    rt.store.read(|db| {
        assert!(
            submissions::read_submission_tx(db, &next, &fresh, &input, &original, "report", 0, 200)
                .is_err()
        );
        Ok(())
    })
}

#[test]
fn role_outside_the_snapshot_cannot_resume_a_saved_assignment() -> Result<()> {
    let (_dir, rt, mut task, run, _lease) = fixture()?;
    task.data["research_frame"]["analysts"][0]["role"] = json!("removed_role");
    let workspace = super::super::Workspace {
        root: rt.root.clone(),
        permit: rt.work_permit()?,
    };
    let error = super::super::run(&rt, &task, &run, workspace, &json!({}))
        .err()
        .context("Unknown workflow role was allowed.")?;
    assert!(
        error.to_string().contains("Unknown workflow role"),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn operator_retry_relaunches_failed_research_with_a_fresh_invocation() -> Result<()> {
    let (_dir, rt, task, run, lease) = fixture()?;
    let (task, retry) = rt.store.write(|db| {
        dag::transition_state(db, &task, Some(&run), &lease.node_id, WorkState::Failed, "worker_failed")?;
        assert!(records::list(db,&lease.scope,RecordKind::Submission)?.is_empty());
        let mut data = task.data.clone();
        data["block"] = json!({"reason":"agent_blocked","message":"Missing input file.","resume":"brainstorm_plan"});
        let blocked = db.transition(&task, "blocked", "agent_blocked", data, json!({}), Some(&run), 0)?;
        let retried = db.retry(&blocked)?;
        let retry = db.start(&retried)?;
        assert_ne!(retry,run);
        Ok((retried, retry))
    })?;
    assert!(submit(&rt, &task, &retry, &lease).is_err());
    let workspace = super::super::Workspace {
        root: rt.root.clone(),
        permit: rt.work_permit()?,
    };
    let next = super::super::run(
        &rt,
        &task,
        &retry,
        workspace,
        &json!({"base":task.data["research_base"],"version":1,"workflow":"delivery"}),
    )?;
    assert_eq!(next.data["work_state"]["step"], "synthesize");
    assert_eq!(
        next.data["research_frame"]["analysts"][0]["assignment_generation"],
        lease.generation
    );
    let id = string(&next.data["research_ideas"][0]["result"], "submission_id")?;
    rt.store.read(|db| {
        let result = records::get_in_scope(db, &lease.scope, id)?.unwrap();
        assert_ne!(result.body["invocation_id"], lease.invocation_id);
        assert_eq!(result.node_id.as_deref(), Some(lease.node_id.as_str()));
        assert_eq!(result.body["report"], "初始研究");
        Ok(())
    })
}

#[test]
fn e03_one_slot_restart_replays_receipt() -> Result<()> {
    let (_dir, rt, task, run, lease) = fixture()?;
    let id = submit(&rt, &task, &run, &lease)?.submission_id.unwrap();
    let root = rt.root.clone();
    drop(rt);
    let rt = Runtime::for_test(&root)?;
    assert_eq!(rt.settings.scheduling.host_work_limit, 1);
    let retry = rt.store.write(|db| {
        db.abandon(&run)?;
        db.start(&task)
    })?;
    let workspace = super::super::Workspace {
        root,
        permit: rt.work_permit()?,
    };
    let next = super::super::run(
        &rt,
        &task,
        &retry,
        workspace,
        &json!({"base":task.data["research_base"],"version":1,"workflow":"delivery"}),
    )?;
    assert_eq!(next.data["work_state"]["step"], "synthesize");
    assert_eq!(
        next.data["research_ideas"][0]["result"]["submission_id"],
        id
    );
    assert_eq!(
        next.data["research_ideas"][0]["result"]["notes"],
        "Complete research report"
    );
    assert!(!next.data["research_summary"].as_str().unwrap().is_empty());
    rt.store.read(|db| {
        assert_eq!(
            records::list(db, &lease.scope, RecordKind::Submission)?.len(),
            1
        );
        let node = dag::get_node(db, &lease.node_id)?;
        assert_eq!(node.work_state, WorkState::Completed);
        assert_eq!(node.result.unwrap()["submission_id"], id);
        Ok(())
    })
}

#[test]
fn interrupted_submission_across_retry_and_goal_revision() -> Result<()> {
    use crate::workflow::actions;

    for committed in [false, true] {
        for revise in [false, true] {
            eprintln!("committed={committed}, revise={revise}");
            let (_dir, rt, task, run, lease) = fixture()?;
            let receipt = if committed {
                Some(submit(&rt, &task, &run, &lease)?.submission_id.unwrap())
            } else {
                None
            };
            let root = rt.root.clone();
            drop(rt);
            let rt = Runtime::for_test(&root)?;
            rt.store.recover(|_, _| unreachable!())?;
            assert!(submit(&rt, &task, &run, &lease).is_err());
            rt.store.write(|db| {
                let resumed = db.start(&task)?;
                let mut data = task.data.clone();
                data["block"] = json!({"reason":"agent_blocked","resume":"brainstorm_plan"});
                db.transition(
                    &task,
                    "blocked",
                    "agent_blocked",
                    data,
                    json!({}),
                    Some(&resumed),
                    0,
                )
            })?;
            let cards = actions::list(&rt, &task.id)?;
            let card = cards
                .iter()
                .find(|c| c["input"] == if revise { "text" } else { "none" })
                .with_context(|| format!("Missing recovery action in {cards:?}"))?;
            let input = if revise {
                json!({"text":"New goal"})
            } else {
                json!({})
            };
            let token = string(card, "token")?;
            let next = actions::apply(&rt, &task.id, token, &input)?;
            drop(rt);
            let rt = Runtime::for_test(&root)?;
            assert_eq!(rt.store.get(&task.id)?, next);
            assert!(actions::apply(&rt, &task.id, token, &input).is_err());
            assert_eq!(next.revision, task.revision + i64::from(revise));
            let fresh = rt.store.write(|db| db.start(&next))?;
            assert!(submit(&rt, &next, &fresh, &lease).is_err());
            assert_eq!(rt.store.get(&task.id)?, next);
            rt.store.read(|db| {
                let old = records::list(db, &lease.scope, RecordKind::Submission)?;
                assert_eq!(old.len(), usize::from(committed));
                if let Some(id) = &receipt {
                    assert_eq!(&old[0].id, id);
                    assert_eq!(old[0].body["report"], "Complete research report");
                    assert_eq!(
                        dag::get_node(db, &lease.node_id)?.work_state,
                        WorkState::Completed
                    );
                }
                let current = records::list(db, &scope(&next)?, RecordKind::Submission)?;
                assert_eq!(current.len(), usize::from(committed && !revise));
                Ok(())
            })?;
        }
    }
    Ok(())
}
