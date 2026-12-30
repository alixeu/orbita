use crate::brainstorming::research_tests::research_runtime;
use crate::orchestration::{
    assignments::coordination,
    turn::{NodeTurn, TurnKind},
};
use crate::process::Deadline;
use anyhow::Result;
use serde_json::json;
use std::{
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

// Hold a real manager turn until the expected senders have registered. Tests
// never rely on the OS scheduling two submissions inside a timing window.
fn queued(holder: &NodeTurn, count: usize) {
    let start = Instant::now();
    while holder.queue_len() != count + 1 {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::yield_now();
    }
}

#[test]
fn blocking_question_bypasses_reports_and_cancelled_ticket_leaves_no_gap() -> Result<()> {
    let (_dir, _rt, task, run, _) = research_runtime(1, "standard")?;
    let acquire = |message| {
        NodeTurn::acquire(
            &run,
            "lead",
            "sender",
            coordination::isolated(&task),
            message,
            &Deadline::new(Duration::from_secs(10), None, "manager"),
        )
    };
    let holder = acquire(TurnKind::Blocking)?;
    let key = holder.partition_key();
    let report = |contract: &str| TurnKind::Review {
        contract: contract.into(),
        payload: Some(json!(contract)),
    };
    let order = Mutex::new(Vec::new());
    thread::scope(|scope| -> Result<()> {
        let first = scope.spawn(|| -> Result<()> {
            let turn = acquire(report("first"))?;
            order.lock().unwrap().push("first");
            assert!(turn.take_reviews().is_empty());
            Ok(())
        });
        queued(&holder, 1);
        assert!(
            NodeTurn::acquire(
                &run,
                "lead",
                "cancelled",
                coordination::isolated(&task),
                TurnKind::Blocking,
                &Deadline::new(
                    Duration::ZERO,
                    Some(&std::sync::atomic::AtomicBool::new(true)),
                    "cancelled"
                )
            )
            .is_err()
        );
        let second = scope.spawn(|| -> Result<()> {
            let _turn = acquire(report("other contract"))?;
            order.lock().unwrap().push("second");
            Ok(())
        });
        queued(&holder, 2);
        let question = scope.spawn(|| -> Result<()> {
            let turn = acquire(TurnKind::Blocking)?;
            order.lock().unwrap().push("question");
            assert!(turn.take_reviews().is_empty());
            Ok(())
        });
        queued(&holder, 3);
        drop(holder);
        question.join().unwrap()?;
        first.join().unwrap()?;
        second.join().unwrap()
    })?;
    assert_eq!(*order.lock().unwrap(), ["question", "first", "second"]);
    assert!(!NodeTurn::has_partition(&key));
    Ok(())
}
