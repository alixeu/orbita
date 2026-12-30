//! Agent messages belong to a research version, not a particular Pi process.
//! SQLite is authoritative. This counter only avoids polling SQLite while idle.
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::{Node, Runtime, StaleTask, Task, string, version};
use crate::interaction::available_nodes;
use crate::orchestration::mailbox::workflow::{handled_probes, prompt_messages};

mod probes;

static CHANGES: AtomicU64 = AtomicU64::new(0);

pub(super) fn changed() {
    CHANGES.fetch_add(1, Ordering::Release);
}

pub(super) fn shared(task: &Task) -> bool {
    task.research_phase()
        && !isolated(task)
        && task.data["research_outline"]["scale"]["mode"] == "standard"
}

pub(crate) fn isolated(task: &Task) -> bool {
    task.data["research_outline"]["scale"]["mode"] == "independent"
        || crate::array_items(&task.data["operator_guidance"])
            .any(|g| g["node"].as_str().is_some_and(|n| !n.is_empty()))
}

pub(super) fn pending(rt: &Runtime, task: &Task, sender: &str) -> Result<Vec<Value>> {
    let all = rt.store.read(|db| prompt_messages(db, task, 0))?;
    let answered: std::collections::HashSet<_> = all
        .iter()
        .flat_map(|m| crate::array_items(&m["in_reply_to"]))
        .filter_map(Value::as_i64)
        .collect();
    Ok(all
        .into_iter()
        .filter(|m| {
            m["sender"] == sender
                && m["delivery"] == "coordinate"
                && !answered.contains(&m["id"].as_i64().unwrap())
        })
        .collect())
}

pub(crate) struct Mailbox<'a> {
    rt: &'a Runtime,
    task: &'a Task,
    run: &'a str,
    role: &'a str,
    cursor: i64,
    changes: u64,
    initial: Vec<i64>,
    pub(crate) researcher: bool,
}

impl<'a> Mailbox<'a> {
    pub(crate) fn open(
        rt: &'a Runtime,
        task: &'a Task,
        run: &'a str,
        phase: &str,
        context: &'a Value,
        prompt: &mut Value,
    ) -> Result<Option<Self>> {
        if (!shared(task) && !matches!(phase, "brainstorm_synthesize" | "brainstorm_verify"))
            || context["version"] != version(task)?
            || context["base"] != task.data["research_base"]
        {
            return Ok(None);
        }
        let researcher = phase == "research_analyze";
        let synthesis = matches!(phase, "brainstorm_synthesize" | "brainstorm_verify");
        if !synthesis && !matches!(phase, "research_analyze" | "research_supervise") {
            return Ok(None);
        }
        let role = string(context, "role_id")?;
        if researcher
            && (context["purpose"] == "independent"
                || context["assignment"]["independent"] == true
                || matches!(Node::parse(role), Some(Node::Analyst(index)) if super::private_research(task, index)))
        {
            return Ok(None);
        }
        if !synthesis
            && role != "research_lead"
            && !available_nodes(task).iter().any(|n| n.key() == role)
        {
            return Ok(None);
        }
        let mut mailbox = Self {
            rt,
            task,
            run,
            role,
            cursor: 0,
            changes: 0,
            initial: Vec::new(),
            researcher,
        };
        let mut inbox = mailbox.read(false)?;
        if let Some(ids) = context["finding_ids"].as_array() {
            // The wake already contains these messages as its current question.
            inbox.retain(|m| !ids.contains(&m["id"]));
        }
        if !synthesis {
            inbox.retain_mut(|m| {
                if m["sender"] == role {
                    m["sender_copy"] = json!(true);
                }
                m["recipient"] == role || m["sender"] == role
            });
        }
        if researcher {
            mailbox.initial = inbox
                .iter()
                .filter(|m| m["recipient"] == role && probes::requested(m))
                .filter_map(|m| m["id"].as_i64())
                .collect();
        }
        if synthesis && inbox.iter().any(probes::requested) {
            let done = rt.store.read(|db| handled_probes(db, task))?;
            for m in inbox.iter_mut().filter(|m| probes::requested(m)) {
                m["resolution"] = if m["id"].as_i64().is_some_and(|id| done.contains(&id)) {
                    json!("research material submitted; still needs judgment on whether resolved")
                } else {
                    json!(
                        "Unresolved. The manager can decide directly, call follow_up for more research, or explain the remaining limitation."
                    )
                };
            }
        }
        if researcher && context["untrusted_probe"].is_object() {
            let prior: Vec<_> = crate::array_items(&task.data["research_supplements"])
                .filter(|s| s["target"] == role)
                .collect();
            if !prior.is_empty() {
                prompt["untrusted_supplements"] = json!(prior);
            }
            // Only the manager's question defines this follow-up.
            inbox.retain(|m| m["recipient"] != role || !probes::requested(m));
        }
        if !inbox.is_empty() {
            for message in &mut inbox {
                crate::settings::agents::public_routes(message);
            }
            prompt["untrusted_findings"] = Value::Array(inbox);
        }
        if synthesis || context["untrusted_probe"].is_object() {
            return Ok(None);
        }
        Ok(Some(mailbox))
    }

    fn read(&mut self, live: bool) -> Result<Vec<Value>> {
        let changes = CHANGES.load(Ordering::Acquire);
        if live && changes == self.changes {
            return Ok(Vec::new());
        }
        let messages = self.rt.store.read(|db| {
            ensure!(
                db.run_is_current(self.task, self.run)?,
                StaleTask(self.task.id.clone())
            );
            prompt_messages(db, self.task, self.cursor)
        })?;
        self.changes = changes;
        if let Some(last) = messages.last() {
            self.cursor = last["id"].as_i64().unwrap();
        }
        Ok(messages)
    }

    pub(crate) fn steer(&mut self) -> Result<Option<String>> {
        let mut batch = self.read(true)?;
        batch.retain(|m| m["recipient"] == self.role && m["delivery"] != "queue");
        if batch.is_empty() {
            return Ok(None);
        }
        for m in &mut batch {
            crate::settings::agents::public_routes(m);
        }
        Ok(Some(serde_json::to_string(&batch)?))
    }

    pub(crate) fn observe_initial(&mut self, session: &str) -> Result<()> {
        if !self.initial.is_empty() && !session.is_empty() {
            self.receipt(
                session,
                &json!({"status":"observed","ids":self.initial,
                "summary":"targeted request entered initial research context"}),
            )?;
            self.initial.clear();
        }
        Ok(())
    }

    pub(crate) fn receipt(&self, session: &str, event: &Value) -> Result<()> {
        self.rt.store.write(|db| {
            ensure!(
                db.run_is_current(self.task, self.run)?,
                StaleTask(self.task.id.clone())
            );
            db.event(
                "research_delivery",
                json!({"version":version(self.task)?,"role_id":self.role,"session_id":session,
                "status":event["status"],"ids":event["ids"],"summary":event["summary"]}),
                Some(self.task),
                Some(self.run),
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
#[test]
fn late_orchestration_challenge_reaches_manager_without_scheduling_work() -> Result<()> {
    use crate::orchestration::{dag, mailbox};
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    let (task, run, event_id) = rt.store.write(|db| {
        let task = db.add_fixture(
            &crate::brainstorming::spec_from_text("交稿后收到反例")?,
            Value::Null,
            crate::store::TaskMode::Brainstorming,
        )?;
        let frame = json!({"analysts":[{"assignment_generation":0,"title":"核对"},{"assignment_generation":0,"title":"举证"}]});
        let ideas = json!([{"result":{"notes":"原稿"}},{"result":{"notes":"补充"}}]);
        let task = db.test_transition(&task, "brainstorm_plan", "framed", crate::patch(&task.data,json!({
            "research_base":"base","work_state":{"step":"synthesize","epoch":1,"stalled":0},"research_outline":{"scale":{"mode":"standard"}},
            "research_frame":frame,"research_ideas":ideas
        })),json!({}))?;
        let run = db.start(&task)?;
        dag::sync_research_plan(
            db,
            &task,
            Some(&run),
            frame["analysts"].as_array().unwrap(),
            ideas.as_array().unwrap(),
            false,
        )?;
        let b = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
        let req = serde_json::from_value(json!({"to":"analyst-0","kind":"challenge","message":"样本外反例"}))?;
        let outcome = mailbox::send_message(db, &task, Some(&run), &b.node_id, 0, None, &req)?;
        let msg = mailbox::get_message(db, outcome.message_id)?;
        let second = serde_json::from_value(json!({"to":"analyst-0","kind":"challenge","message":"已裁决的反例"}))?;
        let resolved = mailbox::send_message(db, &task, Some(&run), &b.node_id, 0, None, &second)?;
        let ruling = serde_json::from_value(json!({"to":"analyst-0","kind":"guidance","message":"已复核","ref_message_ids":[resolved.message_id]}))?;
        mailbox::send_message(db, &task, Some(&run), b.parent_id.as_deref().unwrap(), 0, None, &ruling)?;
        assert_eq!(mailbox::get_message(db,resolved.message_id)?.resolution_state,
            crate::orchestration::model::ResolutionState::Pending);
        let req=serde_json::from_value(json!({"message_ids":[resolved.message_id],"disposition":"rejected",
            "rationale":"The dates are out of the agreed range.","affected_goals":["g1"]}))?;
        mailbox::record_prompt_entry(db,&task,Some(&run),"lead",&[resolved.message_id])?;
        mailbox::adjudicate(db,&task,Some(&run),b.parent_id.as_deref().unwrap(),0,Some("lead"),&req)?;
        Ok((task,run,msg.event_id))
    })?;
    let mut prompt = json!({});
    Mailbox::open(
        &rt,
        &task,
        &run,
        "brainstorm_synthesize",
        &json!({"role_id":"research_lead","version":1,"base":"base"}),
        &mut prompt,
    )?;
    assert_eq!(
        prompt["untrusted_findings"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(prompt["untrusted_findings"][0]["id"], event_id);
    assert!(
        prompt["untrusted_findings"][0]["resolution"]
            .as_str()
            .is_some_and(|r| r.contains("Unresolved"))
    );
    let saved = rt.store.read(|db| db.get(&task.id))?;
    assert!(saved.data["research_probe"].is_null());
    assert_eq!(saved.data["work_state"]["step"], "synthesize");
    Ok(())
}

#[cfg(test)]
#[test]
fn replay_251_252_259_delivers_corrections_without_rereading_or_approving() -> Result<()> {
    use crate::orchestration::model::{DeliveryState, ResolutionState};
    use crate::orchestration::{dag, mailbox, submissions};
    let dir = tempfile::tempdir()?;
    let rt = crate::test_support::local_runtime(
        dir.path(),
        "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n",
    )?;
    let report = "满 20 条仍打不赢就退回上一版说法";
    let (task, run, author, peer, frame) = rt.store.write(|db| {
        let task = db.add_fixture(
            &crate::brainstorming::spec_from_text("交稿后的补充和撤回")?,
            Value::Null,
            crate::store::TaskMode::Brainstorming,
        )?;
        let frame = json!({"analysts":[
            {"assignment_generation":0,"title":"统计"},
            {"assignment_generation":0,"title":"架构"}
        ]});
        let ideas = json!([null,{"result":{"notes":"control"}}]);
        let task = db.test_transition(
            &task,
            "brainstorm_plan",
            "framed",
            crate::patch(
                &task.data,
                json!({
                    "research_base":"base","work_state":{"step":"synthesize","epoch":1,"stalled":0},
                    "research_outline":{"scale":{"mode":"standard"}},
                    "research_frame":frame,"research_ideas":ideas
                }),
            ),
            json!({}),
        )?;
        let run = db.start(&task)?;
        dag::sync_research_plan(
            db,
            &task,
            Some(&run),
            frame["analysts"].as_array().unwrap(),
            ideas.as_array().unwrap(),
            false,
        )?;
        let author = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
        let peer = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
        Ok((task, run, author, peer, frame))
    })?;
    let input = json!({
        "orch_node_id":author.node_id, "role_id":"analyst-0", "role_model":"researcher",
        "assignment_key":"initial", "scheduler_purpose":"research.assigned",
        "assignment":frame["analysts"][0],"policy_digest":"pol"
    });
    let issued = super::recovery::begin_invocation(&rt, &task, &run, &input)?;
    let (ids, submission_id) = rt.store.write(|db| {
        let scope = crate::orchestration::workflow::State::load(&task.data)?.scope(&task)?;
        let lease = submissions::SubmissionLease {
            scope: scope.clone(),
            node_id: author.node_id.clone(),
            generation: 0,
            invocation_id: issued.id,
            purpose: "research.assigned".into(),
            assignment_key: "initial".into(),
            input_digest: crate::orchestration::records::canonical_digest(&input["assignment"]),
            independent: false,
            parent_submission_id: None,
            probe_question: None,
            model_identity: Some(json!({"canonical":"fixture/worker"})),
            policy_digest: "pol".into(),
            session_id: Some("author-session".into()),
        };
        let submitted = submissions::submit_settled_tx(db, &task, &run, &lease, report)?;
        assert!(submitted.ok, "{:?}", submitted.error);
        let submission_id = submitted.submission_id.clone().unwrap();
        let send = |db: &crate::store::Db,
                    from: &crate::orchestration::model::WorkNode,
                    to: &str,
                    kind: &str,
                    body: &str| {
            let req = serde_json::from_value(json!({"to":to,"kind":kind,"message":body}))?;
            mailbox::send_message(
                db,
                &task,
                Some(&run),
                &from.node_id,
                0,
                Some("author-session"),
                &req,
            )
        };
        let supplement = send(
            db,
            &author,
            "parent",
            "finding",
            "supplement-251 threshold caveat",
        )?;
        let again = send(
            db,
            &author,
            "parent",
            "finding",
            "supplement-251 threshold caveat",
        )?;
        assert!(!again.created && again.message_id == supplement.message_id);
        let dispute = send(db, &peer, "analyst-0", "challenge", "dispute-252-body")?;
        let other = send(
            db,
            &peer,
            "parent",
            "finding",
            "supplement-259 statistics limit",
        )?;
        Ok((
            (supplement.message_id, dispute.message_id, other.message_id),
            submission_id,
        ))
    })?;
    let (id_251, id_252, id_259) = ids;
    let gate = rt.store.read(|db| mailbox::approval_gate(db, &task))?;
    assert!(!gate.allowed);
    assert!(
        gate.reasons
            .iter()
            .any(|r| r.contains(&format!("#{id_251}")) && r.contains("has not entered"))
    );
    assert!(
        gate.reasons
            .iter()
            .any(|r| r.contains(&format!("#{id_259}")))
    );
    let saved = rt.store.read(|db| mailbox::get_message(db, id_251))?;
    assert_eq!(saved.delivery_state, DeliveryState::Saved);
    assert!(saved.observed_session_id.is_none());

    let lead_ctx = json!({"role_id":"research_lead","version":1,"base":"base"});
    let mut prompt = json!({});
    Mailbox::open(
        &rt,
        &task,
        &run,
        "brainstorm_synthesize",
        &lead_ctx,
        &mut prompt,
    )?;
    let findings = prompt["untrusted_findings"].as_array().unwrap();
    let bodies: Vec<_> = findings
        .iter()
        .map(|m| m["summary"].as_str().unwrap_or(""))
        .collect();
    assert!(
        bodies.iter().any(|t| t.contains("supplement-251")),
        "{bodies:?}"
    );
    assert!(
        bodies.iter().any(|t| t.contains("supplement-259")),
        "{bodies:?}"
    );
    assert!(
        bodies.iter().any(|t| t.contains("dispute-252-body")),
        "{bodies:?}"
    );
    assert!(findings.iter().all(|m| {
        m["receipt"]
            .as_str()
            .is_some_and(|r| r.contains("not entered"))
            || m["invalidation"].is_string()
    }));
    let mut peer_prompt = json!({});
    Mailbox::open(
        &rt,
        &task,
        &run,
        "research_analyze",
        &json!({"role_id":"analyst-0","version":1,"base":"base"}),
        &mut peer_prompt,
    )?;
    let peer_text = peer_prompt["untrusted_findings"].to_string();
    assert!(peer_text.contains("dispute-252-body"), "{peer_text}");
    assert!(!peer_text.contains("supplement-259"), "{peer_text}");

    let entered = rt.store.write(|db| {
        mailbox::record_prompt_entry(
            db,
            &task,
            Some(&run),
            "lead-session",
            &mailbox::prompt_message_ids(&prompt),
        )
    })?;
    assert!(entered.contains(&id_251) && entered.contains(&id_259) && entered.contains(&id_252));
    let observed = rt.store.read(|db| mailbox::get_message(db, id_259))?;
    assert_eq!(observed.delivery_state, DeliveryState::Observed);
    assert_eq!(
        observed.observed_session_id.as_deref(),
        Some("lead-session")
    );
    assert_ne!(observed.delivery_state, DeliveryState::Saved);

    let mut second = json!({});
    Mailbox::open(
        &rt,
        &task,
        &run,
        "brainstorm_verify",
        &lead_ctx,
        &mut second,
    )?;
    let second_text = second["untrusted_findings"].to_string();
    assert!(!second_text.contains("supplement-251"), "{second_text}");
    assert!(!second_text.contains("supplement-259"), "{second_text}");
    assert!(!second_text.contains("dispute-252-body"), "{second_text}");
    assert!(
        second_text.contains(&format!("#{id_252}")) && second_text.contains("still unresolved"),
        "{second_text}"
    );

    let root = rt.store.read(|db| {
        let plan = crate::orchestration::workflow::version(&task)?;
        Ok(dag::find_root_node(db, &task.id, task.revision, plan)?.unwrap())
    })?;
    let ruling = serde_json::from_value(json!({
        "message_ids":[id_252],
        "disposition":"rejected",
        "rationale":"The counterexample uses a different sample window.",
        "affected_goals":["statistical threshold"]
    }))?;
    let (first_receipt, replay_receipt) = rt.store.write(|db| {
        let first = mailbox::adjudicate(
            db,
            &task,
            Some(&run),
            &root.node_id,
            root.generation,
            Some("lead-session"),
            &ruling,
        )?;
        let replay = mailbox::adjudicate(
            db,
            &task,
            Some(&run),
            &root.node_id,
            root.generation,
            Some("lead-session"),
            &ruling,
        )?;
        Ok((first, replay))
    })?;
    assert!(first_receipt.created);
    assert!(!replay_receipt.created && replay_receipt.receipt_id == first_receipt.receipt_id);
    let conflict = serde_json::from_value(json!({
        "message_ids":[id_252],
        "disposition":"adopted",
        "rationale":"A different ruling.",
        "affected_goals":["statistical threshold"]
    }))?;
    let denied = rt.store.write(|db| {
        mailbox::adjudicate(
            db,
            &task,
            Some(&run),
            &root.node_id,
            root.generation,
            Some("lead-session"),
            &conflict,
        )
    });
    assert!(
        denied
            .unwrap_err()
            .to_string()
            .contains("original was kept")
    );
    let dispute = rt.store.read(|db| mailbox::get_message(db, id_252))?;
    assert_eq!(dispute.resolution_state, ResolutionState::Dismissed);
    let mut third = json!({});
    Mailbox::open(
        &rt,
        &task,
        &run,
        "brainstorm_synthesize",
        &lead_ctx,
        &mut third,
    )?;
    let third_text = third["untrusted_findings"].to_string();
    assert!(
        !third_text.contains("dispute-252-body") && !third_text.contains(&format!("#{id_252}")),
        "{third_text}"
    );

    let restart = || crate::store::Store::open(&rt.store.directory);
    let adjudicate = |msg: i64, disposition: &str, revises: Option<i64>, material: bool| {
        let req = serde_json::from_value(
            json!({"message_ids":[msg],"disposition":disposition,"revises":revises,"material":material,
            "rationale":"The sample window has been independently checked.","affected_goals":["g1"]}),
        )?;
        restart()?.write(|db| {
            mailbox::adjudicate(
                db,
                &task,
                Some(&run),
                &root.node_id,
                root.generation,
                Some("lead-session"),
                &req,
            )
        })
    };
    let snapshot =
        || restart()?.read(|db| crate::brainstorming::review::evidence_digest(db, &task));
    let accepted = adjudicate(id_252, "adopted", Some(first_receipt.receipt_id), true)?;
    let old = snapshot()?;
    let rejected = adjudicate(id_252, "rejected", Some(accepted.receipt_id), true)?;
    let current = snapshot()?;
    let duplicate = adjudicate(id_252, "rejected", Some(accepted.receipt_id), true)?;
    assert_eq!(current, snapshot()?);
    assert_eq!(duplicate.receipt_id, rejected.receipt_id);
    let finding = rt.store.write(|db| {
        let peer = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
        let req = serde_json::from_value(
            json!({"to":"parent","kind":"finding","message":"Additional observed measurement."}),
        )?;
        let id = mailbox::send_message(
            db,
            &task,
            Some(&run),
            &peer.node_id,
            peer.generation,
            None,
            &req,
        )?
        .message_id;
        mailbox::record_prompt_entry(db, &task, Some(&run), "lead-session", &[id])?;
        Ok(id)
    })?;
    let promoted = adjudicate(finding, "needs_evidence", None, true)?;
    let gate = restart()?.read(|db| mailbox::approval_gate(db, &task))?;
    assert!(
        !gate.allowed
            && gate
                .pending_material
                .iter()
                .any(|row| row["message_id"] == finding),
        "promoted finding allowed={}; prior evidence reused={}",
        gate.allowed,
        old == current
    );
    assert_ne!(old, current);
    let pending = adjudicate(finding, "user_decision", Some(promoted.receipt_id), false)?;
    assert!(pending.material);
    assert!(
        !restart()?
            .read(|db| mailbox::approval_gate(db, &task))?
            .allowed
    );
    adjudicate(finding, "adopted", Some(pending.receipt_id), false)?;
    assert!(
        restart()?
            .read(|db| mailbox::approval_gate(db, &task))?
            .allowed
    );

    let amended = rt.store.write(|db| {
        submissions::amend_submission_tx(
            db,
            &task,
            None,
            &json!({"role_id":"analyst-0","session_id":"author-session"}),
            &submission_id,
            "retraction",
            "the 20-item switching rule",
            "Withdraw the rule that 20 losses force a rollback.",
            None,
        )
    })?;
    assert_eq!(amended["ok"], true);
    assert_eq!(amended["duplicate"], false);
    let original = rt.store.read(|db| {
        let record = crate::orchestration::records::get(db, &submission_id)?.unwrap();
        assert_eq!(record.body["report"], report);
        let page = submissions::read_submission_tx(
            db,
            &task,
            &run,
            &lead_ctx,
            &submission_id,
            "report",
            0,
            2000,
        )?;
        Ok((record.body["report"].as_str().unwrap().to_owned(), page))
    })?;
    assert!(original.1.text.contains("满 20 条"));
    assert!(original.1.original_retained);
    assert_eq!(original.1.amendments[0]["kind"], "retraction");
    assert!(
        original.1.amendments[0]["statement"]
            .as_str()
            .unwrap()
            .contains("Withdraw")
    );
    let dup = rt.store.write(|db| {
        submissions::amend_submission_tx(
            db,
            &task,
            None,
            &json!({"role_id":"analyst-0"}),
            &submission_id,
            "retraction",
            "the 20-item switching rule",
            "Withdraw the rule that 20 losses force a rollback.",
            None,
        )
    })?;
    assert_eq!(dup["duplicate"], true);
    assert_eq!(dup["amendment_id"], amended["amendment_id"]);

    let mut restarted = json!({});
    Mailbox::open(
        &rt,
        &task,
        &run,
        "brainstorm_synthesize",
        &lead_ctx,
        &mut restarted,
    )?;
    let restarted_text = restarted["untrusted_findings"].to_string();
    assert!(
        restarted_text.contains("Withdraw the rule"),
        "{restarted_text}"
    );
    let blocked = rt.store.read(|db| mailbox::ensure_can_approve(db, &task));
    let blocked = blocked.unwrap_err().to_string();
    assert!(blocked.contains("Material dispute") || blocked.contains("has not entered"));

    let amend_message = amended["message_id"].as_i64().unwrap();
    rt.store.write(|db| {
        mailbox::record_prompt_entry(db, &task, Some(&run), "lead-session", &[amend_message])?;
        let req = serde_json::from_value(json!({
            "message_ids":[amend_message],
            "disposition":"adopted",
            "rationale":"The submitted report still states the withdrawn rule.",
            "affected_goals":["switching rule"]
        }))?;
        mailbox::adjudicate(
            db,
            &task,
            Some(&run),
            &root.node_id,
            root.generation,
            Some("lead-session"),
            &req,
        )?;
        Ok(())
    })?;
    let open = rt.store.read(|db| mailbox::approval_gate(db, &task))?;
    assert!(open.allowed, "{:?}", open.reasons);

    let stale_id = rt.store.write(|db| {
        let peer = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
        let req = serde_json::from_value(
            json!({"to":"parent","kind":"finding","message":"stale-after-restart"}),
        )?;
        let outcome = mailbox::send_message(
            db,
            &task,
            Some(&run),
            &peer.node_id,
            peer.generation,
            None,
            &req,
        )?;
        db.execute(
            "UPDATE work_nodes SET generation=1 WHERE node_id=?1",
            [&peer.node_id],
        )?;
        Ok(outcome.message_id)
    })?;
    let mut stale_prompt = json!({});
    Mailbox::open(
        &rt,
        &task,
        &run,
        "brainstorm_synthesize",
        &lead_ctx,
        &mut stale_prompt,
    )?;
    let stale_row = stale_prompt["untrusted_findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["message_id"] == stale_id)
        .unwrap();
    assert_eq!(stale_row["invalidation"], "stale_generation");
    assert!(
        !stale_row["summary"]
            .as_str()
            .unwrap()
            .contains("stale-after-restart")
    );
    let still = rt.store.write(|db| {
        mailbox::record_prompt_entry(db, &task, Some(&run), "lead-session", &[stale_id])
    })?;
    assert!(still.is_empty());
    let stale_msg = rt.store.read(|db| mailbox::get_message(db, stale_id))?;
    assert_eq!(stale_msg.delivery_state, DeliveryState::Saved);
    let final_gate = rt.store.read(|db| mailbox::approval_gate(db, &task))?;
    assert!(final_gate.allowed, "{:?}", final_gate.reasons);
    Ok(())
}
