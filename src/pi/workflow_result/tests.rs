use super::*;
use crate::brainstorming::research_tests::research_runtime;
use crate::orchestration::{assignments, dag, model::WorkState, records::Record};
use crate::store::TaskMode;

struct Fixture {
    _dir: tempfile::TempDir,
    rt: Runtime,
    task: Task,
    run: String,
    input: Value,
}

impl Fixture {
    fn new() -> Result<Self> {
        let (dir, rt, previous, old, mut input) = research_runtime(8, "standard")?;
        let workflow = crate::workflow::builtin(TaskMode::Brainstorming)?;
        let (task, run, node) = rt.store.write(|db| {
            db.abandon(&old)?;
            let owner = db.add_local_mode(
                &crate::brainstorming::spec_from_text("Workflow research settlement")?,
                json!({"agent_workflow":workflow}),
                TaskMode::Brainstorming,
            )?;
            let task = db.test_transition(
                &owner,
                "brainstorm_plan",
                "framed",
                crate::patch(
                    &owner.data,
                    json!({
                        "work_state":previous.data["work_state"], "research_base":input["base"],
                        "research_outline":previous.data["research_outline"],
                        "research_frame":{"analysts":[input["assignment"]]}
                    }),
                ),
                json!({}),
            )?;
            let run = db.start(&task)?;
            dag::sync_research_plan(
                db,
                &task,
                Some(&run),
                std::slice::from_ref(&input["assignment"]),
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
        input["orch_node_id"] = json!(node.node_id);
        input["assignment_key"] = json!("initial");
        input["scheduler_purpose"] = json!("research.assigned");
        input["policy_digest"] = json!(crate::settings::digest(&input["assignment"]));
        Ok(Self {
            _dir: dir,
            rt,
            task,
            run,
            input,
        })
    }

    fn ask(&self) -> Result<Value> {
        Ok(assignments::saved_contribution(
            &self.rt,
            &self.task,
            &self.run,
            &self.rt.root,
            "research_analyze",
            "读入",
            &self.input,
        )?
        .result)
    }

    fn records(&self, kind: RecordKind) -> Result<Vec<Record>> {
        let scope = State::load(&self.task.data)?.scope(&self.task)?;
        self.rt.store.read(|db| records::list(db, &scope, kind))
    }

    // Keep the original offline handshake and role-event acknowledgement. Fail
    // if the RPC peer would be able to submit through a legacy extension tool.
    fn answer(&self, text: &str, aborted: bool) -> Result<()> {
        let path = self.rt.root.join("pi");
        let script = std::fs::read_to_string(&path)?;
        let (start, _) = script
            .split_once("\nguide=")
            .context("Missing fixture handshake.")?;
        let reply = |body| json!({"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":body}]}});
        let events = [
            reply("intermediate"),
            reply(text),
            json!({"type":"agent_settled", "aborted":aborted}),
        ];
        let frames = events
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        crate::test_support::write_script(
            &path,
            format!(
                r#"{start}
if grep -Eq '"name":"(submit_result|correct_submission)"' "$ORBITA_CONTEXT"; then exit 19; fi
grep -q '"agent_workflow":true' "$ORBITA_CONTEXT"
printf '%s\n' '{}'
"#,
                frames.replace('\'', "'\\''")
            ),
            0o700,
        )
    }
}

#[test]
fn settled_answer_is_exact_scoped_and_recoverable() -> Result<()> {
    let f = Fixture::new()?;
    let text = format!(
        "  {{\"submission_id\":\"forged\",\"status\":\"blocked\"}}\n{}\n",
        "核对🌱".repeat(1800)
    );
    f.answer(&text, false)?;
    let result = f.ask()?;
    let submissions = f.records(RecordKind::Submission)?;
    assert_eq!(submissions.len(), 1);
    let record = &submissions[0];
    assert_eq!(result["status"], "evidence");
    assert_eq!(result["submission_id"], record.id);
    assert_ne!(record.id, "forged");
    assert_eq!(record.body["status"], "deliver");
    assert_eq!(record.body["report"], text);
    assert_eq!(result["notes"], text);
    assert_eq!(
        string(&result, "full_summary")?.chars().count(),
        submissions::MAX_SUMMARY_SCALARS
    );
    assert_eq!(record.body["model_identity"]["canonical"], "test/model");
    let input = crate::patch(
        &f.input,
        json!({"invocation_id":record.body["invocation_id"]}),
    );
    let replay = |run: &str, ctx: &Value, session: &str, body: &str| {
        settle(&f.rt, &f.task, run, ctx, session, body)
    };
    let fake = json!({"status":"deliver","summary":"forged","report":"forged"});
    let error = replay(&f.run, &input, "fixture", &fake.to_string()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not match its Pi invocation")
    );
    let repeated = replay(&f.run, &input, "fixture", &text)?;
    assert_eq!(repeated["submission_id"], record.id);
    assert!(replay(&f.run, &input, "fixture", "changed").is_err());
    assert!(replay(&f.run, &input, "other", &text).is_err());
    for patch in [
        json!({"invocation_id":"other"}),
        json!({"assignment_key":"revision_1"}),
        json!({"role_id":"analyst-1"}),
        json!({"policy_digest":"other"}),
        json!({"version":2}),
    ] {
        assert!(replay(&f.run, &crate::patch(&input, patch), "fixture", &text).is_err());
    }
    let (task, next) = f.rt.store.write(|db| {
        db.abandon(&f.run)?;
        let current = db.get(&f.task.id)?;
        let next = db.start(&current)?;
        Ok((current, next))
    })?;
    for run in [&f.run, &next] {
        assert!(replay(run, &input, "fixture", &text).is_err());
    }
    let resumed = Fixture {
        task,
        run: next,
        rt: Runtime::for_test(&f.rt.root)?,
        ..f
    };
    assert_eq!(resumed.ask()?, result);
    assert_eq!(resumed.records(RecordKind::Invocation)?.len(), 1);
    assert_eq!(resumed.records(RecordKind::Submission)?.len(), 1);
    let notifications =
        resumed
            .rt
            .store
            .task_events(&resumed.task, "workflow_result_returned", 10)?;
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["data"]["result_ref"], record.id);
    assert_eq!(notifications[0]["data"]["session_id"], "fixture");
    assert_eq!(
        resumed
            .rt
            .store
            .task_events(&resumed.task, "research_contribution", 10)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn follow_up_notifies_with_its_own_receipt_and_keeps_original() -> Result<()> {
    let mut f = Fixture::new()?;
    let first = f.ask()?;
    let question = "核对原文";
    (f.task, f.run) = f.rt.store.write(|db| {
        let data = crate::patch(
            &f.task.data,
            json!({
                "research_ideas":[{"result":first}], "research_probe":{"question":question}
            }),
        );
        let next = db.transition(
            &f.task,
            "brainstorm_plan",
            "work_step",
            data,
            json!({}),
            Some(&f.run),
            0,
        )?;
        let run = db.start(&next)?;
        Ok((next, run))
    })?;
    f.input = crate::patch(
        &f.input,
        json!({
            "assignment_key":"probe_1", "scheduler_purpose":"research.followup",
            "parent_submission_id":first["submission_id"], "untrusted_probe":{"question":question}
        }),
    );
    let probe = f.ask()?;
    assert_ne!(probe["submission_id"], first["submission_id"]);
    let reports = f.records(RecordKind::Submission)?;
    assert_eq!(reports.len(), 2);
    let supplement = reports
        .iter()
        .find(|r| r.id == probe["submission_id"])
        .unwrap();
    assert_eq!(supplement.body["submission_kind"], "supplement");
    assert_eq!(
        supplement.body["parent_submission_id"],
        first["submission_id"]
    );
    let node =
        f.rt.store
            .read(|db| dag::get_node(db, string(&f.input, "orch_node_id")?))?;
    assert_eq!(
        node.result.unwrap()["submission_id"],
        first["submission_id"]
    );
    let notices =
        f.rt.store
            .task_events(&f.task, "workflow_result_returned", 10)?;
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[0]["data"]["result_ref"], probe["submission_id"]);
    Ok(())
}

#[test]
fn notification_failure_rolls_back_submission_and_node_transition() -> Result<()> {
    let f = Fixture::new()?;
    f.rt.store.write(|db| {
        db.execute(
            "CREATE TRIGGER fail_notification BEFORE INSERT ON events
            WHEN NEW.kind='workflow_result_returned'
            BEGIN SELECT RAISE(ABORT, 'fixture notification failure'); END",
            [],
        )?;
        Ok(())
    })?;
    let error = f.ask().unwrap_err();
    assert!(
        format!("{error:#}").contains("fixture notification failure"),
        "{error:#}"
    );
    assert!(f.records(RecordKind::Submission)?.is_empty());
    f.rt.store.write(|db| {
        let node = dag::get_node(db, string(&f.input, "orch_node_id")?)?;
        assert_eq!(node.work_state, WorkState::Working);
        assert!(node.result.is_none());
        assert_eq!(
            db.scalar::<i64>(
                "SELECT count(*) FROM work_messages WHERE root_task_id=?1",
                [&f.task.id]
            )?,
            0
        );
        db.execute("DROP TRIGGER fail_notification", [])?;
        Ok(())
    })?;
    let result = f.ask()?;
    assert_eq!(result["notes"], "初始研究");
    assert_eq!(f.records(RecordKind::Submission)?.len(), 1);
    assert_eq!(
        f.rt.store
            .task_events(&f.task, "workflow_result_returned", 10)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn aborted_reply_never_becomes_evidence() -> Result<()> {
    let f = Fixture::new()?;
    f.answer("unsettled answer", true)?;
    let error = f.ask().unwrap_err();
    assert!(format!("{error:#}").contains("aborted"), "{error:#}");
    assert!(f.records(RecordKind::Submission)?.is_empty());
    assert!(f.records(RecordKind::Attempt)?.is_empty());
    Ok(())
}

#[test]
fn rejected_reply_commits_only_sanitized_attempt() -> Result<()> {
    let f = Fixture::new()?;
    let secret = format!("Authorization: Bearer {}", "fixture".repeat(4));
    f.answer(&secret, false)?;
    let error = f.ask().unwrap_err();
    assert!(
        format!("{error:#}").contains("secret_detected"),
        "{error:#}"
    );
    let attempts = f.records(RecordKind::Attempt)?;
    assert_eq!(attempts.len(), 1);
    let duplicate = crate::patch(
        &f.input,
        json!({"invocation_id":attempts[0].body["invocation_id"]}),
    );
    assert!(settle(&f.rt, &f.task, &f.run, &duplicate, "fixture", &secret).is_err());
    assert_eq!(f.records(RecordKind::Attempt)?.len(), 1);
    assert_eq!(
        f.rt.store
            .task_events(&f.task, "research_submission_rejected", 10)?
            .len(),
        1
    );
    assert!(!attempts[0].body.to_string().contains(&secret));
    assert!(f.records(RecordKind::Submission)?.is_empty());
    assert!(
        f.rt.store
            .task_events(&f.task, "research_contribution", 10)?
            .is_empty()
    );
    let node =
        f.rt.store
            .read(|db| dag::get_node(db, string(&f.input, "orch_node_id")?))?;
    assert_eq!(node.work_state, WorkState::Working);
    assert!(node.result.is_none());
    Ok(())
}
