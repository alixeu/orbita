use super::*;
use crate::github_editor::{context, contract::EditorComment, scheduler, session};
use crate::store::EditorJobStatus;
use crate::workflow::decision;

fn root(rt: &Runtime, mode: TaskMode) -> Result<Task> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/workflows")
        .join(format!("{}.yaml", mode.canonical_name()));
    let snapshot = crate::workflow::config::load(&path)?;
    rt.store.write(|db| {
        db.add_local_mode(
            &mode.spec_from_text("Choose local storage.")?,
            json!({"agent_workflow":snapshot}),
            mode,
        )
    })
}

fn draft(rt: &Runtime, task: &Task) -> Result<PublicationSubmission> {
    let source = rt.store.read(|db| context::source(db, task))?;
    Ok(PublicationSubmission {
        task_id: task.id.clone(),
        target: context::recommended_target(task),
        version: context::current_source_version(task),
        source_digest: source.digest,
        title: "Storage options".into(),
        body: "Waiting for a decision.".into(),
        telegram_summary: "Question recorded.".into(),
        assets: vec![],
        comments: vec![],
    })
}

fn publish(
    rt: &Runtime,
    task: &Task,
    draft: &PublicationSubmission,
    io: &mut Fake,
) -> Result<PublishedReceipt> {
    publish_with(
        rt,
        task,
        draft,
        draft.version,
        &draft.source_digest,
        None,
        io,
    )
}

fn record_challenge(rt: &Runtime, task: &Task, run: &str) -> Result<String> {
    let (sender, recipient) = rt.store.write(|db| {
        use crate::orchestration::dag;
        let root = dag::sync_research_plan(
            db,
            task,
            Some(run),
            &[json!({"title":"Technology","workflow_role":"tech","assignment_generation":0})],
            &[],
            false,
        )?;
        Ok((
            dag::find_research_node(db, task, "analyst-0")?.unwrap(),
            root,
        ))
    })?;
    for (generation, summary) in [
        (sender.generation + 1, "Stale objection"),
        (sender.generation, "Offline conflict"),
    ] {
        rt.store.event("orch_message_sent", json!({"kind":"challenge","summary":summary,
            "sender_id":sender.node_id,"sender_generation":generation,"recipient_id":recipient.node_id,
            "recipient_generation":recipient.generation,"version":sender.plan_version}), Some(task), Some(run))?;
    }
    rt.store.event(
        "orch_message_sent",
        json!({"kind":"challenge","summary":"Unbound objection"}),
        Some(task),
        Some(run),
    )?;
    Ok(sender.node_id)
}

#[test]
fn reassigned_message_below_a_later_event_invalidates_draft_and_comments() -> Result<()> {
    let (_dir, rt) = runtime()?;
    let task = root(&rt, TaskMode::Brainstorming)?;
    let run = rt.store.write(|db| db.start(&task))?;
    let sender = record_challenge(&rt, &task, &run)?;
    rt.store.event(
        "review",
        json!({"summary":"Later review"}),
        Some(&task),
        Some(&run),
    )?;
    let source = || rt.store.read(|db| context::source(db, &task));
    let before = source()?;
    let mut pending = draft(&rt, &task)?;
    pending.comments.push(EditorComment {
        key: Some("risk".into()),
        body: "Offline conflict".into(),
        reply_to: None,
    });
    journal::begin(&rt, &task, "acme/repo", &pending)?;
    let carry = || journal::carry_comments(&rt, &task, pending.target, "acme/repo");
    assert_eq!(carry()?, pending.comments);
    rt.store.write(|db| {
        db.execute(
            "UPDATE work_nodes SET generation=generation+2 WHERE node_id=?",
            [&sender],
        )?;
        Ok(())
    })?;
    let after = source()?;
    assert_eq!(before.event_id, after.event_id);
    assert_ne!(before.digest, after.digest);
    assert!(carry()?.is_empty());
    let mut io = Fake::new();
    assert!(publish(&rt, &task, &pending, &mut io).is_err());
    assert_eq!((io.creates, io.updates, io.comments.len()), (0, 0, 0));
    Ok(())
}

#[test]
fn new_objection_question_and_answer_before_a_draft_wake_the_same_thread() -> Result<()> {
    let (_dir, rt) = runtime()?;
    let task = root(&rt, TaskMode::Brainstorming)?;
    let run = rt.store.write(|db| db.start(&task))?;
    let jobs = || rt.store.read(|db| db.list_editor_jobs(Some(&task.id), 20));
    let mut io = Fake::new();
    for _ in 0..2 {
        crate::workflow::lifecycle::workflow(&rt, &task, &run, "before_workflow")?;
    }
    assert_eq!(jobs()?.len(), 1);
    let stale = draft(&rt, &task)?;
    let claimed = rt
        .store
        .write(|db| db.claim_next_editor_job(now()))?
        .unwrap();
    record_challenge(&rt, &task, &run)?;
    assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 1);
    assert!(publish(&rt, &task, &stale, &mut io).is_err());
    assert_eq!(io.creates, 0);
    let call = json!({"call_id":"ask","session_id":"pi-1","args":{"questions":[
        {"header":"Store","question":"Which database?","multiSelect":false,"options":[{"label":"SQLite"},{"label":"MySQL"}]}
    ]}});
    let question = decision::request(&rt, &task, &run, &json!({}), &call)?;
    assert_eq!(jobs()?.len(), 3);
    assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 0);
    rt.store.write(|db| {
        for _ in 0..204 {
            db.event("pi_trace", json!({}), Some(&task), Some(&run))?;
        }
        Ok(())
    })?;
    rt.store.event(
        "review",
        json!({"role":"github_editor","summary":"Editor reply"}),
        Some(&task),
        Some(&run),
    )?;
    assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 0);
    let parked = decision::park(&rt, &task, &run)?;
    assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 0);
    assert_eq!(
        draft(&rt, &parked)?.source_digest,
        draft(&rt, &task)?.source_digest
    );
    let history = jobs()?;
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].event_type, "decision_requested");
    assert!(
        history
            .iter()
            .skip(1)
            .all(|j| j.status == EditorJobStatus::Superseded)
    );
    let file = session::session_file(&rt, &claimed).context("Missing persistent root session.")?;
    assert_eq!(session::session_file(&rt, &history[0]), Some(file));
    let materials = rt.store.read(|db| context::research_materials(db, &task))?;
    assert!(materials.contains("Offline conflict") && materials.contains("Which database?"));
    assert!(!materials.contains("Editor reply"));
    assert!(!materials.contains("Stale objection") && !materials.contains("Unbound objection"));
    let waiting = draft(&rt, &task)?;
    let first = publish(&rt, &task, &waiting, &mut io)?;
    assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 0);
    let base = context::current_source_digest(&task);
    assert!(
        rt.store
            .read(|db| db.verified_publication_for_version(&task.id, waiting.version, &base))?
            .is_some()
    );
    let answer = json!([{"header":"Store","selected":["SQLite"],"other":null}]);
    for _ in 0..2 {
        decision::answer(&rt, &task, string(&question, "request_id")?, &answer)?;
    }
    assert_eq!(jobs()?.len(), 4);
    assert_eq!(jobs()?[0].event_type, "decision_answered");
    assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 0);
    assert!(
        rt.store
            .read(|db| db.verified_publication_for_version(&task.id, waiting.version, &base))?
            .is_none()
    );
    let delta = rt.store.read(|db| context::research_materials(db, &task))?;
    assert!(
        delta.contains("decision_answered")
            && delta.contains("SQLite")
            && !delta.contains("Offline conflict")
    );
    let mut answered = draft(&rt, &task)?;
    answered.body = "SQLite chosen.".into();
    assert_eq!(waiting.version, answered.version);
    assert_ne!(waiting.source_digest, answered.source_digest);
    let second = publish(&rt, &task, &answered, &mut io)?;
    assert_eq!(first.publication.remote_id, second.publication.remote_id);
    assert_eq!((io.creates, io.updates), (1, 1));
    let facts = rt.store.read(|db| diagnostics::delivery_facts(db, &task))?;
    assert_eq!(facts["confirmed_event_id"], facts["event_id"]);
    assert!(facts["event_id"].as_i64().unwrap() > 0);
    Ok(())
}

#[test]
fn workflow_reconciles_each_comment_after_disconnect_and_protects_human_edits() -> Result<()> {
    for mode in [TaskMode::Brainstorming, TaskMode::Development] {
        let (_dir, rt) = runtime()?;
        let task = root(&rt, mode)?;
        rt.store.event(
            "decision_answered",
            json!({"answer":"Storage"}),
            Some(&task),
            None,
        )?;
        let mut original = draft(&rt, &task)?;
        for index in 1..=3 {
            original.comments.push(EditorComment {
                key: mode.is_brainstorming().then(|| format!("event-{index}")),
                reply_to: (mode.is_brainstorming() && index > 1).then(|| "event-1".into()),
                body: format!("Contribution {index}"),
            });
        }
        let mut io = Fake::new();
        io.drop_comment = Some(2);
        let failure = publish(&rt, &task, &original, &mut io).unwrap_err();
        assert!(
            diagnostics::is_uncertain_message(&format!("{failure:#}")),
            "{failure:#}"
        );
        assert_eq!((io.creates, io.comments.len()), (1, 2));
        assert_eq!(rt.store.read(|db| db.editor_confirmed_event(&task))?, 0);
        assert!(
            rt.store
                .read(|db| db.list_publications(&task.id))?
                .is_empty()
        );
        assert!(
            adopt_matching_remote(
                &rt,
                &task,
                "acme/repo",
                original.target,
                original.version,
                &original.source_digest,
                &mut io
            )?
            .is_none()
        );
        assert!(
            rt.store
                .read(|db| db.list_publications(&task.id))?
                .is_empty()
        );
        let recovered = journal::pending(&rt, &task, original.target, "acme/repo")?.unwrap();
        let ready = publish(&rt, &task, &recovered, &mut io)?;
        assert!(publish(&rt, &task, &recovered, &mut io)?.reused_remote);
        assert_eq!((io.creates, io.updates, io.comments.len()), (1, 0, 3));
        let receipt = rt
            .store
            .meta(&format!("editor_receipt:{}", ready.publication.id))?;
        assert_eq!(receipt["comments"].as_object().unwrap().len(), 3);
        assert!(receipt["main"]["verified_at"].is_number());
        assert!(rt.store.read(|db| db.editor_confirmed_event(&task))? > 0);
        rt.store.event(
            "decision_answered",
            json!({"answers":["SQLite"]}),
            Some(&task),
            None,
        )?;
        if mode.is_brainstorming() {
            io.discussions[0]["body"] = json!("Human edit");
        } else {
            io.issues[0]["body"] = json!("Human edit");
        }
        let mut next = draft(&rt, &task)?;
        next.body = "Revised".into();
        assert!(publish(&rt, &task, &next, &mut io).is_err());
        assert_eq!(io.updates, 0);
        assert!(journal::needs_merge(&rt, &next)?);
        let node = if mode.is_brainstorming() {
            &io.discussions[0]
        } else {
            &io.issues[0]
        };
        journal::observed(&rt, &task, &next.source_digest, node)?;
        next.body = "Human edit and new decision".into();
        publish(&rt, &task, &next, &mut io)?;
        assert_eq!(io.updates, 1);
    }
    Ok(())
}

#[test]
fn changed_source_reuses_confirmed_comments_and_carries_unconfirmed_replies() -> Result<()> {
    let (_dir, rt) = runtime()?;
    let task = root(&rt, TaskMode::Brainstorming)?;
    let mut initial = draft(&rt, &task)?;
    initial.comments = vec![
        EditorComment {
            key: Some("question".into()),
            body: "What storage?".into(),
            reply_to: None,
        },
        EditorComment {
            key: Some("objection".into()),
            body: "Offline risk".into(),
            reply_to: Some("question".into()),
        },
        EditorComment {
            key: Some("finding".into()),
            body: "Measured cost".into(),
            reply_to: Some("question".into()),
        },
    ];
    let mut io = Fake::new();
    io.drop_comment = Some(2);
    assert!(publish(&rt, &task, &initial, &mut io).is_err());
    rt.store.event(
        "decision_answered",
        json!({"answers":["SQLite"]}),
        Some(&task),
        None,
    )?;
    assert!(publish(&rt, &task, &initial, &mut io).is_err());
    let mut next = draft(&rt, &task)?;
    next.body = "Use SQLite".into();
    next.comments = journal::carry_comments(&rt, &task, next.target, "acme/repo")?;
    assert_eq!(next.comments, initial.comments[1..]);
    publish(&rt, &task, &next, &mut io)?;
    assert_eq!((io.creates, io.updates, io.comments.len()), (1, 1, 3));
    assert_eq!(io.comments[2]["replyTo"]["id"], io.comments[0]["id"]);
    Ok(())
}

#[test]
fn editor_thread_list_uses_workflow_role_instead_of_slot() -> Result<()> {
    use crate::orchestration::dag;
    let (_dir, rt) = runtime()?;
    let initial = root(&rt, TaskMode::Brainstorming)?;
    let (task,run,tech) = rt.store.write(|db| {
        let analysts=json!([
            {"title":"Product", "workflow_role":"product","assignment_generation":0},
            {"title":"Technology", "workflow_role":"tech","assignment_generation":0}
        ]);
        let data = crate::patch(&initial.data,json!({
            "research_base":"base", "work_state":{"step":"analyze","epoch":1,"stalled":0},
            "research_outline":{"scale":{"mode":"standard"}}, "research_frame":{"analysts":analysts}
        }));
        let task=db.test_transition(&initial,"brainstorm_plan","framed",data,json!({}))?;
        let run=db.start(&task)?;
        dag::sync_research_plan(db,&task,Some(&run),analysts.as_array().unwrap(),&[],false)?;
        let tech=dag::find_research_node(db,&task,"analyst-1")?.unwrap();
        db.event("agent_reply",json!({"orch_node_id":tech.node_id,"assignment_generation":tech.generation,
            "session_id":"private-session","text":"Internal notes"}),Some(&task),Some(&run))?;
        Ok((task,run,tech))
    })?;
    for (role, phase, step) in [
        (&task.id, "brainstorm_overall", "Overall plan"),
        (
            &tech.node_id,
            "research_analyze",
            "Research plan Authorization: Bearer confidential",
        ),
    ] {
        rt.store.record_todo_list(
            &task,
            &run,
            phase,
            role,
            Some(tech.plan_version),
            &json!([{"text":step,"status":"pending"}]),
        )?;
    }
    let source = rt.store.read(|db| context::source(db, &task))?;
    let view = |name: &str, args: Value| {
        rt.store
            .read(|db| context::thread_view(db, &task, &source.digest, name, &args))
    };
    let page = view("thread_list", json!({"role":"tech"}))?;
    assert_eq!(page["total"], 1);
    assert_eq!(page["threads"][0]["thread_id"], tech.node_id);
    assert_eq!(page["threads"][0]["role"], "tech");
    let messages = view(
        "thread_read",
        json!({"thread_id":tech.node_id,"view":"messages"}),
    )?;
    assert_eq!(messages["role"], "tech");
    assert_eq!(messages["messages"], json!([]));
    assert!(!messages.to_string().contains("private-session"));
    assert!(view("thread_send", json!({})).is_err());
    let main = view("thread_read", json!({"thread_id":"root","view":"todos"}))?;
    assert_eq!(main["todos"][0]["step"], "Overall plan");
    let args = json!({"thread_id":tech.node_id,"view":"todos"});
    let child = view("thread_read", args.clone())?;
    assert_eq!(
        child["todos"][0]["step"],
        "Research plan Authorization: Bearer [redacted]"
    );
    assert!(
        view(
            "thread_read",
            crate::patch(&args, json!({"version":main["version"]}))
        )
        .is_err()
    );
    rt.store.event(
        "decision_requested",
        json!({"question":"Which option?"}),
        Some(&task),
        Some(&run),
    )?;
    assert!(view("thread_read", args).is_err());
    Ok(())
}

#[test]
fn development_events_follow_only_current_plan_members() -> Result<()> {
    let (_dir, rt) = runtime()?;
    let initial = root(&rt, TaskMode::Development)?;
    rt.store.write(|db| {
        let spec = crate::settings::spec_from_text;
        let split = |root: &Task| {
            let group = db.split_task(
                root,
                &[spec("Build adapter")?, spec("Write docs")?],
                json!({"base":"input","policy":"p","plan":"Integrate"}),
                json!({}),
                &db.start(root)?,
            )?;
            let child = db.get(string(&group.data, "active_child")?)?;
            Ok::<_, anyhow::Error>((group, child))
        };
        let finding = |sender: &Task, recipient: &Task, text: &str| {
            db.event(
                "dev_finding",
                json!({"sender":sender.id, "recipient":recipient.id,
                "recipient_revision":recipient.revision, "message":text}),
                Some(sender),
                None,
            )
        };
        let (old, retired) = split(&initial)?;
        let prior = finding(&retired, &old, "retired finding")?;
        assert_eq!(context::source(db, &old)?.event_id, prior);
        let revised = db.revise(&old, &spec("Revised plan")?, None)?;
        assert_eq!(db.get(&retired.id)?.phase, "cancelled");
        assert!(context::research_materials(db,&old).is_err());
        assert!(!context::research_materials(db, &revised)?.contains("retired finding"));
        assert_eq!(context::source(db, &revised)?.event_id, 0);

        let (current, active) = split(&revised)?;
        let sibling = db.get(current.data["children"][1].as_str().unwrap())?;
        db.event(
            "dev_finding",
            json!({"parent":current.id,"message":"planner finding"}),
            Some(&active),
            None,
        )?;
        let live = finding(&active, &current, "current finding")?;
        let before = context::source(db, &current)?;
        assert_eq!(before.event_id, live);
        finding(&sibling, &current, "cancelled finding")?;
        db.patch_task(&sibling, "cancelled", "cancelled", json!({}), json!({}))?;
        finding(&current, &sibling, "cancelled destination")?;
        finding(&active, &old, "obsolete recipient revision")?;
        finding(&retired, &current, "late retired reply")?;
        db.event("dev_finding", json!({"sender":"retired-node","sender_generation":0,"message":"stale worker"}),
            Some(&active),None)?;
        let materials = context::research_materials(db, &current)?;
        assert!(materials.contains("current finding") && materials.contains("planner finding"));
        for stale in [
            "retired finding",
            "cancelled finding",
            "cancelled destination",
            "obsolete recipient revision",
            "late retired reply",
            "stale worker",
        ] {
            assert!(!materials.contains(stale), "{materials}");
        }
        let reduced=context::source(db,&current)?;
        assert_eq!(reduced.event_id, before.event_id);
        assert_ne!(reduced.digest, before.digest);
        let complete=db.test_transition(&active,"done","child_completed",active.data.clone(),json!({}))?;
        assert_eq!(context::source(db,&current)?.event_id,live);
        let page=json!([{"message_id":live,"recipient_revision":current.revision},{"message_id":prior,"recipient_revision":old.revision}]);
        assert_eq!(db.editor_message_events(&current,&page)?,vec![live]);
        let detached = db.test_transition(
            &current,
            "plan",
            "replan",
            current.replan_data(false),
            json!({}),
        )?;
        assert_eq!(detached.revision, current.revision);
        assert_eq!(db.get(&complete.id)?.phase,"done");
        assert!(db.editor_message_events(&detached,&page)?.is_empty());
        assert!(!context::research_materials(db, &detached)?.contains("current finding"));
        assert_eq!(context::source(db, &detached)?.event_id, 0);
        Ok(())
    })
}

#[test]
fn retiring_a_member_invalidates_pending_comments_below_the_cursor() -> Result<()> {
    let (_dir, rt) = runtime()?;
    let task = root(&rt, TaskMode::Development)?;
    let (current, child) = rt.store.write(|db| {
        let current = db.split_task(
            &task,
            &[crate::settings::spec_from_text("Review adapter")?],
            json!({"base":"input","policy":"p","plan":"Integrate"}),
            json!({}),
            &db.start(&task)?,
        )?;
        let child = db.get(string(&current.data, "active_child")?)?;
        db.event(
            "dev_finding",
            json!({"parent":current.id,"message":"Private old finding"}),
            Some(&child),
            None,
        )?;
        db.event(
            "review",
            json!({"summary":"Later root review"}),
            Some(&current),
            None,
        )?;
        Ok((current, child))
    })?;
    let mut pending = draft(&rt, &current)?;
    pending.comments.push(EditorComment {
        key: Some("finding".into()),
        body: "Private old finding".into(),
        reply_to: None,
    });
    journal::begin(&rt, &current, "acme/repo", &pending)?;
    let carry = || journal::carry_comments(&rt, &current, pending.target, "acme/repo");
    assert_eq!(carry()?, pending.comments);
    rt.store
        .write(|db| db.patch_task(&child, "cancelled", "cancelled", json!({}), json!({})))?;
    assert_ne!(draft(&rt, &current)?.source_digest, pending.source_digest);
    assert!(carry()?.is_empty());
    let mut io = Fake::new();
    assert!(publish(&rt, &current, &pending, &mut io).is_err());
    assert_eq!(io.creates, 0);
    Ok(())
}

#[test]
fn manual_retry_and_verified_receipt_do_not_subscribe_to_updates() -> Result<()> {
    let (_dir, mut rt) = runtime()?;
    rt.settings.pi_bin = "/usr/bin/false".into();
    let task = root(&rt, TaskMode::Brainstorming)?;
    let result = scheduler::sync_task(&rt, &task.id)?;
    assert_eq!(result["ok"], false);
    let job = rt
        .store
        .read(|db| db.latest_editor_root(&task.id))?
        .unwrap();
    assert_eq!(result["job_id"], job.id);
    assert_eq!(job.status, EditorJobStatus::RetryWait);
    assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 0);
    let retry = rt
        .store
        .write(|db| db.claim_next_editor_job(i64::MAX))?
        .unwrap();
    assert_eq!(retry.id, job.id);
    assert_eq!(retry.attempts, job.attempts + 1);
    let mut io = Fake::new();
    let verified = publish(&rt, &task, &draft(&rt, &task)?, &mut io)?;
    let url = scheduler::execute_with(&rt, &retry, |_, _, _| panic!("repeated a verified write"))?;
    assert_eq!(url, verified.publication.remote_url);
    assert_eq!(scheduler::sync_task(&rt, &task.id)?["reused_remote"], true);
    rt.store
        .event("todo_list_updated", json!({"todos":[]}), Some(&task), None)?;
    decision::sync(&rt, &task);
    assert_eq!(scheduler::enqueue_missing_jobs(&rt)?, 0);
    assert!(scheduler::claim_ready(&rt)?.is_none());
    assert_eq!(
        rt.store
            .read(|db| db.list_editor_jobs(Some(&task.id), 10))?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn changed_document_ancestry_blocks_writes_and_receipt_commit() -> Result<()> {
    let (_dir, rt) = runtime()?;
    let task = root(&rt, TaskMode::Brainstorming)?;
    let submission = draft(&rt, &task)?;
    let mut io = Fake::new();
    io.lose_create_response = true;
    assert!(publish(&rt, &task, &submission, &mut io).is_err());
    assert_eq!(io.creates, 1);
    let changed = rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_set(data,'$.workflow_source.task_id','missing') WHERE id=?",
            [&task.id],
        )?;
        db.get(&task.id)
    })?;
    assert_eq!(
        draft(&rt, &changed)?.source_digest,
        submission.source_digest
    );
    assert!(publish(&rt, &changed, &submission, &mut io).is_err());
    assert!(
        adopt_matching_remote(
            &rt,
            &changed,
            "acme/repo",
            submission.target,
            submission.version,
            &submission.source_digest,
            &mut io
        )
        .is_err()
    );
    assert!(
        verified_url(
            &rt,
            &changed,
            submission.target.as_str(),
            submission.version,
            &submission.source_digest
        )?
        .is_none()
    );
    assert_eq!((io.creates, io.updates), (1, 0));
    Ok(())
}

#[test]
fn disabled_workflow_sync_persists_nothing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
    let task = root(&rt, TaskMode::Development)?;
    scheduler::workflow_sync(&rt, &task)?;
    assert!(
        rt.store
            .read(|db| db.list_editor_jobs(Some(&task.id), 1))?
            .is_empty()
    );
    Ok(())
}
