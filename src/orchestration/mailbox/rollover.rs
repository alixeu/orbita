use super::*;
use crate::orchestration::dag;
use crate::store::{Store, TaskMode};
use serde_json::Value;

#[test]
fn answered_finding_reopens_on_material_promotion() -> Result<()> {
    exercise(false)
}

#[test]
fn replacing_sender_and_recipient_transfers_disputes_to_lead() -> Result<()> {
    exercise(true)
}

#[test]
fn late_rpc_receipts_do_not_replace_first_observation_or_ack_a_retired_sender() -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    store.write(|db| {
        let task = db.add_topic("Observe each message once")?;
        let run = db.start(&task)?;
        let lead = dag::sync_research_plan(
            db,
            &task,
            Some(&run),
            &[json!({"title":"Sample","assignment_generation":0})],
            &[],
            false,
        )?;
        let sender = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
        let publish = |body| -> Result<i64> {
            let req =
                serde_json::from_value(json!({"to":"parent","kind":"finding","message":body}))?;
            Ok(send_message(
                db,
                &task,
                Some(&run),
                &sender.node_id,
                sender.generation,
                Some("worker"),
                &req,
            )?
            .message_id)
        };
        let current = publish("Current")?;
        let stale = publish("Stale")?;
        let receipt = |id, session, state| {
            record_delivery(
                db,
                &task,
                Some(&run),
                &lead.node_id,
                session,
                &[id],
                state,
                "delivery",
            )
        };
        assert!(receipt(current, "", DeliveryState::Observed).is_err());
        assert!(receipt(current, "active", DeliveryState::Answered).is_err());
        receipt(current, "active", DeliveryState::Queued)?;
        assert!(get_message(db, current)?.observed_session_id.is_none());
        receipt(current, "active", DeliveryState::Observed)?;
        receipt(current, "late", DeliveryState::Deferred)?;
        receipt(current, "late", DeliveryState::Observed)?;
        let first = get_message(db, current)?;
        assert_eq!(first.observed_session_id.as_deref(), Some("active"));
        assert_eq!(first.delivery_state, DeliveryState::Observed);
        db.execute(
            "UPDATE work_nodes SET generation=generation+1 WHERE node_id=?1",
            [&sender.node_id],
        )?;
        assert!(pull_live_steer(db, &lead.node_id, lead.generation, 0)?.is_empty());
        receipt(stale, "late", DeliveryState::Observed)?;
        assert!(get_message(db, stale)?.observed_session_id.is_none());
        assert_eq!(
            db.scalar::<i64>(
                "SELECT count(*) FROM events WHERE kind='orch_message_delivery'",
                []
            )?,
            2
        );
        Ok(())
    })
}

fn exercise(replace: bool) -> Result<()> {
    let (_dir, store) = crate::test_support::store()?;
    let restart = || Store::open(&store.directory);
    let jobs = |generation: i64| {
        [
            json!({"title":"Sampler","assignment_generation":generation}),
            json!({"title":"Validator","assignment_generation":generation}),
        ]
    };
    let (task, run, lead, sender, peer) = store.write(|db| {
        let task = db.add_fixture(
            &crate::brainstorming::spec_from_text("Check measurements.")?,
            json!({}),
            TaskMode::Brainstorming,
        )?;
        let task = db.test_transition(
            &task,
            "brainstorm_plan",
            "start",
            task.data.clone(),
            json!({}),
        )?;
        let run = db.start(&task)?;
        let lead = dag::sync_research_plan(db, &task, Some(&run), &jobs(0), &[], false)?;
        Ok((
            task.clone(),
            run,
            lead,
            dag::find_research_node(db, &task, "analyst-0")?.unwrap(),
            dag::find_research_node(db, &task, "analyst-1")?.unwrap(),
        ))
    })?;
    let send = |who: &WorkNode, args: Value| {
        restart()?.write(|db| {
            Ok(send_message(
                db,
                &task,
                Some(&run),
                &who.node_id,
                who.generation,
                Some("fixture"),
                &serde_json::from_value(args)?,
            )?
            .message_id)
        })
    };
    let finding = send(
        &sender,
        json!({"to":"parent","kind":"finding","message":"Published sample A"}),
    )?;
    let enter = |ids: &[i64]| {
        restart()?.write(|db| record_prompt_entry(db, &task, Some(&run), "lead-session", ids))
    };
    assert_eq!(enter(&[finding])?, vec![finding]);
    if !replace {
        send(
            &lead,
            json!({"to":"analyst-0","kind":"guidance","reply_to":finding,"message":"Please verify that sample."}),
        )?;
        assert_eq!(
            restart()?
                .read(|db| get_message(db, finding))?
                .delivery_state,
            DeliveryState::Answered
        );
    }
    let rule = |who: &WorkNode, id: i64, disposition: &str, prior: Option<i64>| {
        restart()?.write(|db|adjudicate(db,&task,Some(&run),&who.node_id,who.generation,Some("lead-session"),&serde_json::from_value(json!({"message_ids":[id],"material":true,"disposition":disposition,"revises":prior,"affected_goals":["g1"],"rationale":"Verified the independent sample window."}))?))
    };
    let gate = || restart()?.read(|db| approval_gate(db, &task));
    let digest = || restart()?.read(|db| crate::brainstorming::review::evidence_digest(db, &task));
    let prompt = || restart()?.read(|db| workflow::prompt_messages(db, &task, 0));
    let before = digest()?;
    let promotion = rule(&lead, finding, "needs_evidence", None)?;
    let promoted = digest()?;
    assert_ne!(before, promoted);
    assert!(
        !gate()?.allowed,
        "answered material finding was silently cleared"
    );
    assert!(prompt()?.iter().any(|r| r["message_id"] == finding
        && r["prior_adjudication"]["receipt_id"] == promotion.receipt_id));
    assert!(!rule(&lead, finding, "needs_evidence", None)?.created);
    assert_eq!(digest()?, promoted);
    if replace {
        let challenge = send(
            &peer,
            json!({"to":"analyst-0","kind":"challenge","message":"Published sample B"}),
        )?;
        let old_prompt = json!({"untrusted_findings":prompt()?});
        let old = digest()?;
        let sync = || {
            restart()?
                .write(|db| dag::sync_research_plan(db, &task, Some(&run), &jobs(1), &[], false))
        };
        sync()?;
        let transferred = digest()?;
        assert!(
            !gate()?.allowed,
            "generation rollover silently cleared material disputes"
        );
        assert_ne!(old, transferred);
        sync()?;
        assert_eq!(transferred, digest()?);
        let rows = prompt()?;
        for id in [finding, challenge] {
            let entries = rows
                .iter()
                .filter(|r| r["message_id"] == id)
                .collect::<Vec<_>>();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["recipient"], "research_lead");
            assert_eq!(entries[0]["material"], true);
            assert_eq!(entries[0]["owner_node_id"], lead.node_id);
            assert!(entries[0]["transfer_event_id"].is_i64());
        }
        assert!(rule(&sender, finding, "adopted", Some(promotion.receipt_id)).is_err());
        let current = restart()?.read(|db| get_node(db, &sender.node_id))?;
        let status = restart()?.read(|db| {
            crate::workflow::threads::history::read(
                db,
                &task,
                &current,
                &json!({"thread_id":current.node_id,"view":"messages"}),
            )
        })?;
        assert!(!status.to_string().contains("Published sample"));
        assert!(rule(&current, challenge, "rejected", None).is_err());
        let acknowledge = |context: &Value| {
            restart()?.write(|db| {
                record_context_entry(
                    db,
                    &task,
                    &run,
                    "lead-session",
                    context,
                    &prompt_message_ids(context),
                )
            })
        };
        assert!(acknowledge(&old_prompt)?.is_empty());
        let new_prompt = json!({"untrusted_findings":rows});
        let ids = prompt_message_ids(&new_prompt);
        assert_eq!(acknowledge(&new_prompt)?, vec![finding, challenge]);
        assert!(enter(&ids)?.is_empty());
        assert_eq!(gate()?.pending_material.len(), 2);
        assert!(rule(&current, challenge, "rejected", None).is_err());
        let receipt = rule(&lead, challenge, "rejected", None)?;
        assert_eq!(
            receipt.receipt_id,
            rule(&lead, challenge, "rejected", None)?.receipt_id
        );
        assert_eq!(gate()?.pending_material.len(), 1);
    }
    assert!(!rule(&lead, finding, "needs_evidence", None)?.created);
    assert!(rule(&lead, finding, "adopted", None).is_err());
    let pending = digest()?;
    let settled = rule(&lead, finding, "adopted", Some(promotion.receipt_id))?;
    assert_ne!(pending, digest()?);
    assert!(gate()?.allowed);
    assert!(prompt()?.is_empty());
    assert_eq!(
        settled.receipt_id,
        rule(&lead, finding, "adopted", Some(promotion.receipt_id))?.receipt_id
    );
    Ok(())
}
