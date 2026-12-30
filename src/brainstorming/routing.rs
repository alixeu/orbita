//! Route each frozen draft using committed researcher submissions and reviews.

use crate::orchestration::workflow::{Awaiting, State, Step};
use anyhow::Result;
use serde_json::{Value, json};

use super::{
    records::{self, Record, RecordKind, Scope},
    review,
};
use crate::store::{Db, Task};

/// Maximum unchanged resubmissions accepted after work was requested.
pub const STALL_LIMIT: usize = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// The lead writes or revises the draft. `reason` is what was requested.
    Draft {
        reason: Option<String>,
    },
    Review,
    /// Waivable gaps stay visible. Accepting them is a separate user decision.
    Coverage {
        reason: String,
    },
    /// A reviewer asked for one follow-up. It is not another name for the same review.
    Supplement {
        question: String,
        node_id: String,
        depth: u8,
    },
    Deliver,
    Defer {
        reason: String,
    },
}

/// Pure routing over committed facts for one frozen candidate.
#[cfg(test)]
pub fn decide(db: &Db<'_>, task: &Task, candidate: &Record) -> Result<Next> {
    decide_with(db, task, candidate, &task.data)
}

pub(crate) fn decide_with(
    db: &Db<'_>,
    task: &Task,
    candidate: &Record,
    data: &Value,
) -> Result<Next> {
    let next = match review::gate(db, task, candidate, data)? {
        review::Gate::Ready => Next::Deliver,
        review::Gate::Revise { reason } => Next::Draft {
            reason: Some(format!("Independent review requests changes:\n{reason}")),
        },
        review::Gate::Review { .. } => Next::Review,
        review::Gate::Coverage { reason } => Next::Coverage { reason },
        review::Gate::Supplement {
            question,
            node_id,
            depth,
        } => Next::Supplement {
            question,
            node_id,
            depth,
        },
    };
    if next == Next::Deliver {
        let reviews = review::records_for(db, task)?;
        if let Some(latest) = review::latest(&reviews, &candidate.input_digest)
            && crate::orchestration::mailbox::review_needs_rerun(db, task, &latest.body)?
        {
            return Ok(Next::Review);
        }
    }
    Ok(next)
}

/// Apply a routing decision after a candidate was frozen. Unchanged resubmissions
/// after a request are counted and eventually defer instead of looping.
pub fn route(
    db: &Db<'_>,
    task: &Task,
    candidate: &Record,
    changed: bool,
    data: &mut Value,
) -> Result<(Next, State)> {
    let mut state = State::load(data)?;
    state.last_error = None;
    let mut next = decide_with(db, task, candidate, data)?;
    if let review::Gate::Review { direction } = review::gate(db, task, candidate, data)? {
        data["brainstorm_review_direction"] = json!(direction);
    }
    // A new snapshot can restore old content. Check only this guidance epoch,
    // since new guidance may legitimately ask for a previous draft.
    if changed && records::repeats_candidate(db, candidate)? {
        next = Next::Defer {
            reason:
                "The revision returned to a previous draft without resolving the requested changes."
                    .into(),
        };
    } else if !changed && state.awaiting.is_some() && matches!(next, Next::Draft { .. }) {
        state.stalled += 1;
        if state.stalled > STALL_LIMIT {
            let gaps = super::issues::blocking_lines(data).join("\n");
            let mut reason =
                "The draft was resubmitted without changes after requested work.".to_owned();
            if !gaps.is_empty() {
                reason.push_str("\nStill open:\n");
                reason.push_str(&gaps);
            }
            next = Next::Defer { reason };
        }
    } else {
        state.stalled = 0;
    }
    state.awaiting = match &next {
        Next::Draft { reason } => Some(Awaiting {
            reason: reason.clone().unwrap_or_default(),
        }),
        _ => None,
    };
    state.step = match &next {
        Next::Draft { .. } => Step::Synthesize,
        Next::Review | Next::Supplement { .. } => Step::Verify,
        Next::Coverage { .. } | Next::Deliver | Next::Defer { .. } => Step::Finalize,
    };
    if let Next::Defer { reason } = &next {
        state.last_error = Some(reason.clone());
    }
    state.store_into(data);
    Ok((next, state))
}

/// Seal delivery inside the caller's transaction after recomputing every fact.
pub fn deliver_tx(
    db: &Db<'_>,
    task: &Task,
    scope: &Scope,
    candidate: &Record,
    document_digest: &str,
    review_summary: &str,
    data: &Value,
) -> Result<Record> {
    let next = decide_with(db, task, candidate, data)?;
    anyhow::ensure!(next == Next::Deliver, "Cannot deliver: {next:?}.");
    let body = json!({
        "candidate_id": candidate.id,
        "candidate_digest": candidate.input_digest,
        "document_digest": document_digest,
        "review": review_summary,
        "evidence_digest": review::evidence_digest(db,task)?,
        "goal_coverage": data["goal_coverage"],
        "issues": data["brainstorm_issues"],
    });
    let (record, _) = records::insert_idempotent(
        db,
        scope,
        RecordKind::Delivery,
        &candidate.id,
        document_digest,
        None,
        None,
        None,
        Some(&candidate.id),
        None,
        &body,
    )?;
    Ok(record)
}

/// Research assignments and the effective context policy for each.
pub fn registrations(task: &Task) -> Value {
    let rows: Vec<Value> = crate::array_items(&task.data["research_frame"]["analysts"])
        .map(|job| {
            json!({
                "kind": "research",
                "role": job["role"],
                "title": job["title"],
                "detail": job["detail"],
                "independent": job["independent"] == true,
                "status": if job["cancelled"] == true { "cancelled" } else { "registered" },
            })
        })
        .collect();
    Value::Array(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brainstorming::spec_from_text;
    use crate::store::{Store, TaskMode};

    fn candidate(store: &Store, task: &Task, digest: &str) -> (Task, Record) {
        store
            .write(|db| {
                let scope = Scope::new(&task.id, task.revision, 1, 1);
                let ordinal = records::list(db, &scope, RecordKind::Candidate)?.len() + 1;
                let (record, _) = records::insert_idempotent(
                    db,
                    &scope,
                    RecordKind::Candidate,
                    &format!("candidate-{ordinal}"),
                    digest,
                    None,
                    None,
                    None,
                    None,
                    None,
                    &json!({"documents":[]}),
                )?;
                let mut state = State::initial();
                state.candidate_id = Some(record.id.clone());
                let mut data = task.data.clone();
                state.store_into(&mut data);
                let task = db.test_transition(
                    task,
                    "brainstorm_plan",
                    "brainstorm_candidate",
                    data,
                    json!({}),
                )?;
                Ok((task, record))
            })
            .unwrap()
    }

    fn setup() -> Result<(tempfile::TempDir, Store, Task)> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(&dir.path().canonicalize()?)?;
        let task = store.write(|db| {
            let spec = spec_from_text("Compare two options.")?;
            let task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
            db.transition(
                &task,
                "brainstorm_plan",
                "brainstorm_start",
                task.data.clone(),
                json!({}),
                None,
                0,
            )
        })?;
        Ok((dir, store, task))
    }

    #[test]
    fn every_review_finding_returns_to_the_author() -> Result<()> {
        let (_dir, store, task) = setup()?;
        let (task, candidate) = candidate(&store, &task, "c1");
        let scope = Scope::new(&task.id, task.revision, 1, 1);
        assert_eq!(
            store.read(|db| decide(db, &task, &candidate))?,
            Next::Review
        );
        let revise = json!({"status":"revise","summary":"Add the missing evidence."});
        store.write(|db| {
            review::record_tx(db, &task, "run", &scope, &revise, &candidate)?;
            Ok(())
        })?;
        assert!(matches!(
            store.read(|db| decide(db, &task, &candidate))?,
            Next::Draft { .. }
        ));
        let approved = json!({"status":"verified","summary":"Fine now."});
        store.write(|db| {
            review::record_tx(db, &task, "run", &scope, &approved, &candidate)?;
            Ok(())
        })?;
        assert_eq!(
            store.read(|db| decide(db, &task, &candidate))?,
            Next::Deliver
        );
        store.write(|db| {
            review::record_tx(db, &task, "run", &scope, &revise, &candidate)?;
            Ok(())
        })?;
        assert!(matches!(
            store.read(|db| decide(db, &task, &candidate))?,
            Next::Draft { reason: Some(reason) } if reason.contains("missing evidence")
        ));
        Ok(())
    }

    #[test]
    fn only_fresh_submissions_reopen_review_of_an_unchanged_draft() -> Result<()> {
        let (_dir, store, task) = setup()?;
        let (mut task, candidate) = candidate(&store, &task, "c1");
        let scope = &candidate.scope;
        let revise = json!({"status":"revise","summary":"Verify rollback."});
        store.write(|db| review::record_tx(db, &task, "run", scope, &revise, &candidate))?;
        task.data["brainstorm_plan"] = json!({"checklist":"- Verify rollback."});
        task.data["research_frame"] = json!({"analysts":[{"title":"Rollback"}]});
        store.write(|db| {
            assert!(matches!(decide(db, &task, &candidate)?, Next::Draft { .. }));
            let submit = |key: &str| {
                records::insert_idempotent(
                    db,
                    scope,
                    RecordKind::Submission,
                    key,
                    "research",
                    None,
                    None,
                    None,
                    None,
                    None,
                    &json!({"summary":"Rollback verified."}),
                )
            };
            let changes = || review::submissions_since_return(db, &task, &candidate.id);
            assert_eq!(changes()?, Some(vec![]));
            let (first, _) = submit("one")?;
            assert_eq!(changes()?, Some(vec![first.id]));
            assert_eq!(decide(db, &task, &candidate)?, Next::Review);
            review::record_tx(db, &task, "run", scope, &revise, &candidate)?;
            submit("one")?;
            assert_eq!(changes()?, Some(vec![]));
            let approved = json!({"status":"verified","summary":"Verified."});
            review::record_tx(db, &task, "run", scope, &approved, &candidate)?;
            submit("one")?;
            assert_eq!(changes()?, None);
            assert_eq!(decide(db, &task, &candidate)?, Next::Deliver);
            submit("two")?;
            assert!(
                deliver_tx(
                    db,
                    &task,
                    scope,
                    &candidate,
                    "docs",
                    "Verified.",
                    &task.data
                )
                .is_err()
            );
            assert!(records::list(db, scope, RecordKind::Delivery)?.is_empty());
            review::record_tx(db, &task, "run", scope, &approved, &candidate)?;
            let delivery = deliver_tx(
                db,
                &task,
                scope,
                &candidate,
                "docs",
                "Verified.",
                &task.data,
            )?;
            assert_eq!(delivery.body["review"], "Verified.");
            Ok(())
        })
    }

    #[test]
    fn approval_is_bound_to_the_exact_candidate_id() -> Result<()> {
        let (_dir, store, task) = setup()?;
        let (task, first) = candidate(&store, &task, "same");
        let approved = json!({"status":"verified","summary":"Verified."});
        store.write(|db| review::record_tx(db, &task, "run", &first.scope, &approved, &first))?;
        let (task, second) = candidate(&store, &task, "same");
        assert_eq!(store.read(|db| decide(db, &task, &second))?, Next::Review);
        Ok(())
    }

    #[test]
    fn unchanged_resubmission_after_a_request_stalls_then_defers() -> Result<()> {
        let (_dir, store, task) = setup()?;
        let (task, candidate) = candidate(&store, &task, "c1");
        let revise = json!({"status":"revise","summary":"Verify rollback."});
        store.write(|db| {
            review::record_tx(db, &task, "run", &candidate.scope, &revise, &candidate)
        })?;
        let run = |data: &mut Value, changed: bool| {
            store
                .read(|db| route(db, &task, &candidate, changed, data))
                .unwrap()
        };
        let mut data = task.data.clone();
        let (next, state) = run(&mut data, true);
        assert!(matches!(next, Next::Draft { .. }));
        assert_eq!(state.stalled, 0);
        let (next, state) = run(&mut data, false);
        assert!(matches!(next, Next::Draft { .. }) && state.stalled == 1);
        let (next, state) = run(&mut data, false);
        assert!(matches!(next, Next::Defer { .. }) && state.stalled == 2);
        Ok(())
    }

    #[test]
    fn cycling_back_to_earlier_content_defers_within_an_epoch() -> Result<()> {
        let (_dir, store, task) = setup()?;
        let (task, _) = candidate(&store, &task, "a");
        let (task, revision) = candidate(&store, &task, "b");
        let mut data = task.data.clone();
        let (next, _) = store.read(|db| route(db, &task, &revision, true, &mut data))?;
        assert_eq!(next, Next::Review);
        let (task, mut restored) = candidate(&store, &task, "a");
        let mut data = task.data.clone();
        let (next, state) = store.read(|db| route(db, &task, &restored, true, &mut data))?;
        assert!(matches!(next, Next::Defer { .. }));
        assert_eq!(state.step, Step::Finalize);
        restored.scope.epoch += 1;
        let (next, _) = store.read(|db| route(db, &task, &restored, true, &mut data))?;
        assert_eq!(next, Next::Review);
        Ok(())
    }

    #[test]
    fn registrations_show_effective_context_policy() -> Result<()> {
        let (_dir, _store, mut task) = setup()?;
        task.data["research_frame"] = json!({"analysts":[
            {"title":"Costs","detail":"d","independent":true},
            {"title":"Risk","detail":"d"}
        ]});
        let rows = registrations(&task);
        assert_eq!(rows[0]["independent"], true);
        assert_eq!(rows[1]["independent"], false);
        Ok(())
    }
}
