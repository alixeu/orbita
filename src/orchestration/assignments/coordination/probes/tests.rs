use super::*;
use crate::orchestration::{dag, mailbox};
use crate::store::{Db, Task};
use crate::{brainstorming::spec_from_text, patch, store::TaskMode};
use anyhow::Result;
use serde_json::json;

fn send(
    rt: &crate::Runtime,
    task: &Task,
    run: &str,
    to: &str,
    kind: &str,
) -> Result<mailbox::SendOutcome> {
    rt.store.write(|db| {
        let source = dag::find_research_node(db, task, "analyst-0")?.unwrap();
        let request =
            serde_json::from_value(json!({"to":to,"message":"请核对分母？","kind":kind}))?;
        mailbox::send_message(
            db,
            task,
            Some(run),
            &source.node_id,
            source.generation,
            Some("sender"),
            &request,
        )
    })
}

fn fixture(db: &Db<'_>) -> Result<Task> {
    let task = db.add_fixture(
        &spec_from_text("核对研究结论")?,
        Value::Null,
        TaskMode::Brainstorming,
    )?;
    db.test_transition(&task, "brainstorm_plan", "framed", patch(&task.data,json!({
        "research_base":"base","work_state":{"step":"synthesize","epoch":1,"stalled":0},"research_outline":{"scale":{"mode":"standard"}},
        "research_frame":{"analysts":[{"title":"原文","assignment_generation":0},{"title":"验算","assignment_generation":0}]},
        "research_ideas":[{"result":{"notes":"原始材料"}},{"result":{"notes":"原结论"}}]
    })),json!({}))
}

fn active_team(db: &Db<'_>) -> Result<(Task, String)> {
    let task = fixture(db)?;
    let run = db.start(&task)?;
    dag::sync_research_plan(
        db,
        &task,
        Some(&run),
        task.data["research_frame"]["analysts"].as_array().unwrap(),
        &[],
        false,
    )?;
    Ok((task, run))
}

fn peer_event(db: &Db<'_>, task: &Task, run: &str, kind: &str) -> Result<i64> {
    let source = dag::find_research_node(db, task, "analyst-0")?.unwrap();
    let request =
        serde_json::from_value(json!({"to":"analyst-1","message":"Review evidence","kind":kind}))?;
    let sent = mailbox::send_message(
        db,
        task,
        Some(run),
        &source.node_id,
        source.generation,
        Some("sender"),
        &request,
    )?;
    Ok(mailbox::get_message(db, sent.message_id)?.event_id)
}

#[test]
fn delivery_requires_a_successful_turn_in_the_same_session() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let (task, run) = active_team(db)?;
        let a = peer_event(db,&task,&run,"question")?;
        let b = peer_event(db,&task,&run,"challenge")?;
        for (id,status) in [(a,"queued"),(b,"observed")] {
            db.event("research_delivery",json!({"version":1,"session_id":"active","role_id":"analyst-1","ids":[id],"status":status}),Some(&task),Some(&run))?;
        }
        for session in ["other","active"] {
            db.event("research_contribution",json!({"version":1,"base":"base","session_id":session,"role_id":"analyst-1","action":"research_analyze","contribution":{"result":{"notes":"答复"}}}),Some(&task),Some(&run))?;
            let done = mailbox::workflow::handled_probes(db, &task)?;
            assert!(!done.contains(&a));
            assert_eq!(done.contains(&b), session == "active");
        }
        Ok(())
    })
}

#[test]
fn later_launch_in_the_same_recording_does_not_ack_interrupted_delivery() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let (task, run) = active_team(db)?;
        let id = peer_event(db, &task, &run, "question")?;
        let identity = json!({"version":1,"base":"base","session_id":"same","role_id":"analyst-1"});
        for (kind, extra) in [
            ("research_delivery", json!({"status":"observed","ids":[id]})),
            ("pi_session", json!({"phase":"research_analyze"})),
            (
                "research_contribution",
                json!({"action":"research_analyze"}),
            ),
        ] {
            db.event(kind, patch(&identity, extra), Some(&task), Some(&run))?;
        }
        assert!(!mailbox::workflow::handled_probes(db, &task)?.contains(&id));
        Ok(())
    })
}

#[test]
fn mixed_team_mailboxes_exclude_private_researchers() -> Result<()> {
    use super::super::Mailbox;
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    let (mut task, run) = rt.store.write(|db| {
        let (task, run) = active_team(db)?;
        peer_event(db, &task, &run, "question")?;
        Ok((task, run))
    })?;
    task.data["research_frame"]["analysts"][1]["independent"] = json!(true);
    let shared = json!({"role_id":"analyst-0","version":1,"base":"base"});
    let private = patch(&shared, json!({"role_id":"analyst-1"}));
    let mut prompt = json!({});
    assert!(Mailbox::open(&rt, &task, &run, "research_analyze", &private, &mut prompt)?.is_none());
    assert_eq!(prompt, json!({}));
    assert!(Mailbox::open(&rt, &task, &run, "research_analyze", &shared, &mut prompt)?.is_some());
    rt.store.write(|db| {
        dag::sync_research_plan(
            db,
            &task,
            Some(&run),
            task.data["research_frame"]["analysts"].as_array().unwrap(),
            &[],
            false,
        )
    })?;
    assert!(send(&rt, &task, &run, "analyst-1", "question").is_err());
    Ok(())
}

#[test]
fn initial_mail_replays_once_and_probe_cannot_send_more_requests() -> Result<()> {
    use super::super::Mailbox;
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    let (task, run) = rt.store.write(active_team)?;
    let context = json!({"role_id":"analyst-0","version":1,"base":"base"});
    let first = send(&rt, &task, &run, "analyst-1", "challenge")?;
    let again = send(&rt, &task, &run, "analyst-1", "challenge")?;
    assert!(first.created && !again.created);
    assert_eq!(first.message_id, again.message_id);
    assert!(send(&rt, &task, &run, "analyst-1", "unknown").is_err());
    assert!(send(&rt, &task, &run, "parent", "finding")?.created);
    assert!(super::super::pending(&rt, &task, "analyst-0")?.is_empty());
    let peer = patch(&context, json!({"role_id":"analyst-1"}));
    let mut prompt = json!({});
    let mut receiver =
        Mailbox::open(&rt, &task, &run, "research_analyze", &peer, &mut prompt)?.unwrap();
    assert_eq!(prompt["untrusted_findings"][0]["intent"], "request_review");
    receiver.observe_initial("peer")?;
    receiver.observe_initial("peer")?;
    assert_eq!(
        rt.store.task_events(&task, "research_delivery", 10)?.len(),
        1
    );
    let probe = json!({"question":"Check the source date."});
    let mut probe_prompt = json!({});
    let input = patch(&peer, json!({"untrusted_probe":probe}));
    assert!(
        Mailbox::open(
            &rt,
            &task,
            &run,
            "research_analyze",
            &input,
            &mut probe_prompt
        )?
        .is_none()
    );
    assert!(probe_prompt["untrusted_findings"].is_null());
    let mut synthesis = json!({});
    Mailbox::open(
        &rt,
        &task,
        &run,
        "brainstorm_synthesize",
        &context,
        &mut synthesis,
    )?;
    assert!(
        synthesis["untrusted_findings"][0]["resolution"]
            .as_str()
            .unwrap()
            .contains("Unresolved")
    );
    Ok(())
}

#[test]
fn peer_messages_do_not_schedule_coordination() -> Result<()> {
    use super::super::pending;
    use crate::orchestration::assignments::{Job, schedule_test};
    use crate::orchestration::research::Contribution;
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    let (task, run) = rt.store.write(|db| {
        let task = fixture(db)?;
        let run = db.start(&task)?;
        Ok((task, run))
    })?;
    let analysts = task.data["research_frame"]["analysts"].as_array().unwrap();
    let rt_w = rt.research_runtime();
    let task_w = task.clone();
    let run_w = run.clone();
    schedule_test(&rt, &task, &run, analysts, 1, move |job| {
        match job {
            Job::Analyze(0) => {
                for kind in ["finding", "challenge", "update_request"] {
                    let first = send(&rt_w, &task_w, &run_w, "analyst-1", kind)?;
                    let duplicate = send(&rt_w, &task_w, &run_w, "analyst-1", kind)?;
                    assert!(first.created && !duplicate.created);
                    assert_eq!(first.message_id, duplicate.message_id);
                }
            }
            Job::Analyze(1) => {}
            Job::Coordinate(_) => panic!("Peer messages must not wake the manager"),
            _ => unreachable!(),
        }
        Ok(Contribution {
            role: "test".into(),
            result: json!({"notes":"已记录"}),
            dialogue: Value::Null,
        })
    })?;
    assert!(pending(&rt, &task, "analyst-0")?.is_empty());
    assert!(rt.store.read(|db| db.get(&task.id))?.data["research_probe"].is_null());
    Ok(())
}
