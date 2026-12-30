//! Research orchestration using the shared work tree and mailbox.

pub(crate) mod access;
pub(crate) mod assignments;
pub mod dag;
pub(crate) mod delegation;
pub mod mailbox;
pub mod model;
pub(crate) mod records;
pub(crate) mod research;
pub mod scheduler;
pub(crate) mod submissions;
pub mod tools;
pub mod turn;
pub(crate) mod workflow;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Db, Task, TaskMode};
    use anyhow::Result;
    use dag::sync_research_plan;
    use mailbox::{DispatchAction, SendMessageRequest, send_message};
    use model::{DeliveryMode, MessageKind};
    use serde_json::json;

    fn add_research_task(db: &Db<'_>, title: &str) -> Result<Task> {
        let spec = crate::brainstorming::spec_from_text(title)?;
        db.add_fixture(&spec, json!({"work_version": 1}), TaskMode::Brainstorming)
    }

    #[test]
    fn i04_blind_track_isolates_only_its_own_mailbox() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = add_research_task(db, "Mixed tracks")?;
            sync_research_plan(
                db,
                &task,
                None,
                &[
                    json!({"assignment_generation":0,"title":"Blind","independent":true}),
                    json!({"assignment_generation":0,"title":"Peer B"}),
                    json!({"assignment_generation":0,"title":"Peer C"}),
                ],
                &[],
                false,
            )?;
            let send = |from: &str, to: &str| {
                let sender = dag::find_research_node(db, &task, from)?.unwrap();
                let msg: SendMessageRequest = serde_json::from_value(json!({
                    "to":to,"kind":"finding","message":"Check the root document"
                }))?;
                send_message(db, &task, None, &sender.node_id, 0, None, &msg)
            };
            send("analyst-1", "analyst-2")?;
            assert!(send("analyst-1", "analyst-0").is_err());
            assert!(send("analyst-0", "analyst-2").is_err());
            Ok(())
        })
    }

    #[test]
    fn independent_research_blocks_delegation_and_enforces_isolation() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = add_research_task(db, "平铺隔离验证")?;
            let root = sync_research_plan(
                db,
                &task,
                None,
                &[
                    json!({"assignment_generation":0,"title": "分支A", "detail": "查证A"}),
                    json!({"assignment_generation":0,"title": "分支B", "detail": "查证B"}),
                ],
                &[],
                true,
            )?;
            let a = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
            let b = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
            assert!(root.policy.independent && a.policy.independent && b.policy.independent);
            let mut context =
                json!({"assignment":{"independent":true},"scheduler_purpose":"research.assigned"});
            delegation::configure_workflow(&task, &mut context)?;
            assert!(
                !crate::brainstorming::tools("research_analyze", true, &context)
                    .iter()
                    .any(|tool| tool["name"] == "delegate_task")
            );
            // Independent isolation blocks peer messaging and peer visibility.
            assert!(
                send_message(
                    db,
                    &task,
                    None,
                    &a.node_id,
                    0,
                    None,
                    &SendMessageRequest {
                        to: b.node_id.clone(),
                        kind: MessageKind::Finding,
                        delivery: DeliveryMode::Auto,
                        message: "不应穿透隔离".into(),
                        evidence_refs: vec![],
                        reply_to: None,
                        ref_message_ids: vec![],
                        request_id: None,
                    },
                )
                .is_err()
            );
            assert!(!access::can_read_submission(&context));
            // Blocking question to parent is still permitted.
            let q = send_message(
                db,
                &task,
                None,
                &a.node_id,
                0,
                None,
                &SendMessageRequest {
                    to: "parent".into(),
                    kind: MessageKind::Question,
                    delivery: DeliveryMode::Wait,
                    message: "请明确验收口径".into(),
                    evidence_refs: vec![],
                    reply_to: None,
                    ref_message_ids: vec![],
                    request_id: Some("q-1".into()),
                },
            )?;
            assert!(matches!(
                q.action,
                DispatchAction::BlockingParentWait { .. }
            ));
            Ok(())
        })
    }

    #[test]
    fn peer_messaging_deduplicates_without_a_message_quota() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = add_research_task(db, "平级协作与风险门禁")?;
            let root = sync_research_plan(
                db,
                &task,
                None,
                &[
                    json!({"assignment_generation":0,"title": "分支A", "detail": "查证A"}),
                    json!({"assignment_generation":0,"title": "分支B", "detail": "查证B"}),
                ],
                &[],
                false,
            )?;
            let a = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
            let b = dag::find_research_node(db, &task, "analyst-1")?.unwrap();
            // Peer wait is forbidden.
            assert!(
                send_message(
                    db,
                    &task,
                    None,
                    &a.node_id,
                    0,
                    None,
                    &SendMessageRequest {
                        to: b.node_id.clone(),
                        kind: MessageKind::Question,
                        delivery: DeliveryMode::Wait,
                        message: "互等死锁".into(),
                        evidence_refs: vec![],
                        reply_to: None,
                        ref_message_ids: vec![],
                        request_id: None,
                    },
                )
                .is_err()
            );
            let req = SendMessageRequest {
                to: b.node_id.clone(),
                kind: MessageKind::Finding,
                delivery: DeliveryMode::Auto,
                message: "核实到边界反例".into(),
                evidence_refs: vec![],
                reply_to: None,
                ref_message_ids: vec![],
                request_id: Some("peer-1".into()),
            };
            let first = send_message(db, &task, None, &a.node_id, 0, None, &req)?;
            let replay = send_message(db, &task, None, &a.node_id, 0, None, &req)?;
            assert!(first.created && !replay.created && first.message_id == replay.message_id);

            for i in 0..15 {
                let mut next = req.clone();
                next.request_id = Some(format!("additional-{i}"));
                next.message = format!("Additional finding {i}");
                assert!(send_message(db, &task, None, &a.node_id, 0, None, &next)?.created);
            }
            assert!(
                dag::list_tree_rows(db, &task.id, task.revision, root.plan_version)?
                    .iter()
                    .any(|row| row.node.node_id == a.node_id && row.node.title == "分支A")
            );
            Ok(())
        })
    }
}
