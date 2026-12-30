use super::*;
use crate::store::TaskMode;
use crate::workflow::builtin;

fn development() -> Value {
    builtin(TaskMode::Development).unwrap()["definition"].take()
}

fn brainstorming() -> Value {
    builtin(TaskMode::Brainstorming).unwrap()["definition"].take()
}

fn candidate() -> Event<'static> {
    Event {
        role: "developer",
        event: "after_agent",
        tool: None,
        source: "task-1/candidate-1",
        version: "revision-1/base-1/commit-1/evidence-1",
        status: "candidate",
        chain: &[],
    }
}

fn plan_update() -> Event<'static> {
    Event {
        role: "host",
        event: "after_tool",
        tool: Some("update_plan"),
        source: "task-1/run-1/call-1",
        version: "plan-2",
        status: "succeeded",
        chain: &[],
    }
}

fn pass() -> Reply {
    Reply::Checked(json!({"passed":true}))
}

fn restart(receipts: &Map<String, Value>) -> Map<String, Value> {
    serde_json::from_slice(&serde_json::to_vec(receipts).unwrap()).unwrap()
}

#[test]
fn preview_and_dispatch_share_scope_position_order_and_status() -> Result<()> {
    let mut definition = brainstorming();
    let items = definition["roles"]["host"]["hooks"]["after_tool"]
        .as_array_mut()
        .unwrap();
    items.insert(
        1,
        json!({"tool":"thread_read", "handler":"sample", "prompt":"private"}),
    );
    let event = plan_update();
    let check = |event: Event<'_>, expected: &[usize]| -> Result<Value> {
        let view = preview(
            &definition,
            event.role,
            event.event,
            event.tool,
            event.status,
        )?;
        assert!(!view.to_string().contains("private"));
        let steps = view["steps"].as_array().unwrap();
        let mut actual = Vec::new();
        dispatch(&definition, &event, &mut Map::new(), |call| {
            actual.push(call.index);
            let step = &steps[call.index];
            assert_eq!(step["handler"], call.handler);
            assert_eq!(step["order"], actual.len());
            assert_eq!(step["wait"], !call.asynchronous);
            Ok(if call.asynchronous {
                Reply::Registered
            } else {
                pass()
            })
        })?;
        assert_eq!(actual, expected);
        for (index, step) in steps.iter().enumerate() {
            assert_eq!(step["matched"], expected.contains(&index));
            assert!(!step["reason"].as_str().unwrap().is_empty());
        }
        Ok(view)
    };
    let view = check(event, &[0, 2])?;
    assert_eq!(view["steps"][2]["path"], "roles.host.hooks.after_tool[2]");
    assert_eq!(view["steps"][1]["order"], Value::Null);
    assert_eq!(view["steps"][1]["wait"], false);
    check(
        Event {
            tool: Some("thread_read"),
            ..event
        },
        &[1],
    )?;
    check(
        Event {
            tool: Some("thread_list"),
            ..event
        },
        &[],
    )?;
    let product = check(
        Event {
            role: "product",
            ..event
        },
        &[],
    )?;
    assert_eq!(product["steps"], json!([]));
    assert_eq!(product["matched"], false);
    check(
        Event {
            status: "cancelled",
            ..event
        },
        &[2],
    )?;
    let ending = Event {
        event: "after_workflow",
        status: "completed",
        tool: None,
        ..event
    };
    let view = check(ending, &[0, 1])?;
    assert_eq!(view["steps"][1]["handler"], "offer_handoff");
    assert_eq!(view["steps"][1]["async"], false);
    for status in ["failed", "cancelled"] {
        let view = check(Event { status, ..ending }, &[0])?;
        assert_eq!(view["steps"][1]["order"], Value::Null);
    }
    check(
        Event {
            event: "after_agent",
            status: "failed",
            tool: None,
            ..event
        },
        &[],
    )?;
    Ok(())
}

#[test]
fn malformed_events_or_declarations_do_not_start_any_work() {
    let mut definition = brainstorming();
    let event = plan_update();
    for bad in [
        Event {
            tool: None,
            ..event
        },
        Event {
            role: "missing",
            ..event
        },
        Event {
            status: "running",
            ..event
        },
        Event {
            event: "unknown",
            ..event
        },
        Event {
            role: "product",
            event: "before_workflow",
            tool: None,
            status: "pending",
            ..event
        },
    ] {
        assert!(preview(&definition, bad.role, bad.event, bad.tool, bad.status).is_err());
        assert!(dispatch(&definition, &bad, &mut Map::new(), |_| panic!()).is_err());
    }
    for bad in [
        Event {
            source: "",
            ..event
        },
        Event {
            version: " ",
            ..event
        },
    ] {
        assert!(dispatch(&definition, &bad, &mut Map::new(), |_| panic!()).is_err());
    }
    for bad in [
        json!({"tool":"update_plan","handler":"github_sync","async":"yes"}),
        json!({"tool":"update_plan","handler":"unknown"}),
        json!({"tool":"update_plan","handler":"run_checks"}),
        json!({"tool":"update_plan","handler":"github_sync","extra":true}),
    ] {
        definition["roles"]["host"]["hooks"]["after_tool"][1] = bad;
        assert!(
            preview(
                &definition,
                event.role,
                event.event,
                event.tool,
                event.status
            )
            .is_err()
        );
        assert!(dispatch(&definition, &event, &mut Map::new(), |_| panic!()).is_err());
    }
}

#[test]
fn revision_stops_now_and_replays_until_a_new_candidate() -> Result<()> {
    let definition = development();
    let mut receipts = Map::new();
    let event = candidate();
    let revision = dispatch(&definition, &event, &mut receipts, |call| {
        assert_eq!(call.handler, "sample");
        Ok(Reply::Checked(
            json!({"passed":false,"feedback":" missing offline test ","reasoning":"private"}),
        ))
    })?;
    assert_eq!(
        revision,
        Outcome::Revise {
            feedback: "missing offline test".into()
        }
    );
    assert_eq!(receipts.len(), 1);
    assert!(!serde_json::to_string(&receipts)?.contains("private"));
    assert_eq!(
        dispatch(&definition, &event, &mut restart(&receipts), |_| panic!())?,
        revision
    );
    let mut calls = Vec::new();
    let revised = Event {
        version: "revision-1/base-2/commit-2/evidence-2",
        ..event
    };
    assert_eq!(
        dispatch(&definition, &revised, &mut receipts, |call| {
            calls.push(call.handler);
            Ok(pass())
        })?,
        Outcome::Continue
    );
    assert_eq!(calls, ["sample", "run_checks", "agent:code_reviewer"]);
    assert_eq!(receipts.len(), 4);
    Ok(())
}

#[test]
fn faults_and_waits_resume_only_the_unfinished_operation() -> Result<()> {
    let definition = development();
    let event = candidate();
    let mut receipts = Map::new();
    let mut checks = String::new();
    let failure = dispatch(&definition, &event, &mut receipts, |call| {
        if call.index == 0 {
            return Ok(pass());
        }
        assert_eq!(call.handler, "run_checks");
        checks = call.key;
        bail!("check process lost")
    })
    .unwrap_err();
    assert!(format!("{failure:#}").contains("check process lost"));
    assert_eq!(receipts[&checks]["state"], "fault");
    let mut receipts = restart(&receipts);
    let mut review = String::new();
    assert_eq!(
        dispatch(&definition, &event, &mut receipts, |call| {
            if call.key == checks {
                return Ok(pass());
            }
            assert_eq!(call.handler, "agent:code_reviewer");
            review = call.key;
            Ok(Reply::Waiting)
        })?,
        Outcome::Waiting
    );
    assert_eq!(receipts[&review]["state"], "waiting");
    let mut receipts = restart(&receipts);
    assert_eq!(
        dispatch(&definition, &event, &mut receipts, |call| {
            assert_eq!(call.key, review);
            Ok(pass())
        })?,
        Outcome::Continue
    );
    assert_eq!(
        dispatch(&definition, &event, &mut restart(&receipts), |_| panic!())?,
        Outcome::Continue
    );
    Ok(())
}

#[test]
fn registration_is_deduplicated_and_suggestions_expire_with_the_source() -> Result<()> {
    let definition = brainstorming();
    let event = plan_update();
    let mut receipts = Map::new();
    let mut keys = Vec::new();
    let mut chain = Vec::new();
    assert!(
        dispatch(&definition, &event, &mut receipts, |call| {
            assert!(call.asynchronous);
            keys.push(call.key);
            if call.handler == "github_sync" {
                bail!("unable to enqueue");
            }
            chain = call.chain;
            Ok(Reply::Registered)
        })
        .is_err()
    );
    assert_eq!(keys.len(), 2);
    assert_eq!(receipts[&keys[0]]["state"], "registered");
    let mut receipts = restart(&receipts);
    assert_eq!(
        dispatch(&definition, &event, &mut receipts, |call| {
            assert_eq!(call.key, keys[1]);
            assert_eq!(call.handler, "github_sync");
            Ok(Reply::Registered)
        })?,
        Outcome::Continue
    );
    assert_eq!(
        dispatch(&definition, &event, &mut restart(&receipts), |_| panic!())?,
        Outcome::Continue
    );
    assert!(
        dispatch(
            &definition,
            &Event {
                chain: &chain,
                ..event
            },
            &mut receipts,
            |_| panic!()
        )
        .is_err()
    );
    let suggest = |e: Event<'_>| e.suggestion(&keys[0], 0, Ok(json!(" add recovery test ")));
    assert_eq!(suggest(event).as_deref(), Some("add recovery test"));
    assert_eq!(
        suggest(Event {
            version: "plan-3",
            ..event
        }),
        None
    );
    assert_eq!(
        suggest(Event {
            source: "task-1/run-2/call-1",
            ..event
        }),
        None
    );
    assert_eq!(
        suggest(Event {
            status: "cancelled",
            ..event
        }),
        None
    );
    assert_eq!(event.suggestion(&keys[0], 1, Ok(json!("late"))), None);
    for result in [
        Ok(json!("\n ")),
        Ok(json!({"passed":true})),
        Err(anyhow::anyhow!("timeout")),
    ] {
        assert_eq!(event.suggestion(&keys[0], 0, result), None);
    }
    Ok(())
}

#[test]
fn restart_between_registration_and_checkpoint_reuses_the_queued_job() -> Result<()> {
    let mut definition = development();
    definition["roles"]["developer"]["hooks"]["after_agent"] = json!([
        {"handler":"sample", "prompt":"check"},
        {"handler":"github_sync", "async":true},
        {"handler":"agent:code_reviewer"},
        {"handler":"github_sync", "async":true}
    ]);
    let event = candidate();
    let dir = tempfile::tempdir()?;
    let queue = dir.path().join("queue.sqlite");
    let checkpoint = dir.path().join("receipts.json");
    let mut receipts = Map::new();
    for attempt in 0..3 {
        let db = rusqlite::Connection::open(&queue)?;
        db.execute("CREATE TABLE IF NOT EXISTS jobs (id TEXT PRIMARY KEY)", [])?;
        let mut calls = Vec::new();
        let result = dispatch(&definition, &event, &mut receipts, |call| {
            calls.push(call.index);
            if call.asynchronous {
                db.execute(
                    "INSERT INTO jobs(id) VALUES (?) ON CONFLICT DO NOTHING",
                    [&call.key],
                )?;
                if attempt == 0 {
                    bail!("lost registration reply");
                }
                return Ok(Reply::Registered);
            }
            if call.index == 2 && attempt == 1 {
                return Ok(Reply::Waiting);
            }
            Ok(pass())
        });
        match attempt {
            0 => {
                assert!(result.is_err());
                assert_eq!(calls, [0, 1]);
            }
            1 => {
                assert_eq!(result?, Outcome::Waiting);
                assert_eq!(calls, [1, 2]);
            }
            _ => {
                assert_eq!(result?, Outcome::Continue);
                assert_eq!(calls, [2, 3]);
            }
        }
        let jobs: usize = db.query_row("SELECT count(*) FROM jobs", [], |row| row.get(0))?;
        assert_eq!(jobs, if attempt == 2 { 2 } else { 1 });
        std::fs::write(&checkpoint, serde_json::to_vec(&receipts)?)?;
        receipts = serde_json::from_slice(&std::fs::read(&checkpoint)?)?;
    }
    assert_eq!(
        dispatch(&definition, &event, &mut receipts, |_| panic!())?,
        Outcome::Continue
    );
    Ok(())
}

#[test]
fn copied_changed_or_corrupt_receipts_never_approve_new_work() -> Result<()> {
    let mut definition = development();
    let event = candidate();
    let mut receipts = Map::new();
    dispatch(&definition, &event, &mut receipts, |_| Ok(pass()))?;
    let previous = receipts[&event.key(0)].clone();
    for newer in [
        Event {
            version: "new-evidence",
            ..event
        },
        Event {
            source: "new-run",
            ..event
        },
    ] {
        receipts.insert(newer.key(0), previous.clone());
        assert!(dispatch(&definition, &newer, &mut receipts, |_| panic!()).is_err());
    }
    let mut corrupt = restart(&receipts);
    corrupt.get_mut(&event.key(0)).unwrap()["passed"] = Value::Null;
    assert!(dispatch(&definition, &event, &mut corrupt, |_| panic!()).is_err());
    definition["roles"]["developer"]["hooks"]["after_agent"][0]["prompt"] =
        json!("Check new requirements");
    assert!(dispatch(&definition, &event, &mut receipts, |_| panic!()).is_err());
    Ok(())
}

#[test]
fn agent_cycle_stops_before_the_origin_is_restarted() -> Result<()> {
    let mut definition = brainstorming();
    definition["roles"]["reviewer"]["hooks"] = json!({"after_agent":[{"handler":"agent:host"}]});
    let event = Event {
        role: "host",
        ..candidate()
    };
    let mut chain = Vec::new();
    let mut receipts = Map::new();
    dispatch(&definition, &event, &mut receipts, |call| {
        chain = call.chain;
        Ok(Reply::Waiting)
    })?;
    let child = Event {
        role: "reviewer",
        source: "child-run",
        chain: &chain,
        ..event
    };
    let error = dispatch(&definition, &child, &mut receipts, |_| panic!()).unwrap_err();
    assert!(error.to_string().contains("Recursive"));
    Ok(())
}

#[test]
fn workflow_start_and_repeated_declarations_have_stable_distinct_keys() -> Result<()> {
    let mut definition = development();
    let start = Event {
        event: "before_workflow",
        status: "pending",
        ..candidate()
    };
    let items = definition["hooks"]["before_workflow"]
        .as_array_mut()
        .unwrap();
    items.push(items[0].clone());
    let mut receipts = Map::new();
    dispatch(&definition, &start, &mut receipts, |_| {
        Ok(Reply::Registered)
    })?;
    assert_eq!(receipts.len(), 2);
    let running = Event {
        status: "running",
        ..start
    };
    assert_eq!(
        dispatch(&definition, &running, &mut restart(&receipts), |_| panic!())?,
        Outcome::Continue
    );
    let before_agent = Event {
        role: "developer",
        event: "before_agent",
        ..running
    };
    let before_tool = Event {
        event: "before_tool",
        tool: Some("bash"),
        ..before_agent
    };
    definition["roles"]["developer"]["hooks"]["before_agent"] = json!([{"handler":"github_sync"}]);
    definition["roles"]["developer"]["hooks"]["before_tool"] = json!([
        {"tool":"bash", "handler":"sample", "prompt":"Check the planned command"}
    ]);
    for (event, expected) in [(before_agent, "github_sync"), (before_tool, "sample")] {
        dispatch(&definition, &event, &mut receipts, |call| {
            assert_eq!(call.handler, expected);
            Ok(pass())
        })?;
    }
    assert_eq!(receipts.len(), 4);
    Ok(())
}

#[test]
fn malformed_checks_and_wrong_reply_modes_are_execution_faults() {
    let definition = development();
    for reply in [
        Reply::Registered,
        Reply::Checked(json!(true)),
        Reply::Checked(json!({"passed":"true"})),
        Reply::Checked(json!({"passed":false})),
        Reply::Checked(json!({"passed":false,"feedback":" "})),
        Reply::Checked(json!({"passed":true,"feedback":123})),
    ] {
        let mut receipts = Map::new();
        let mut once = Some(reply);
        assert!(
            dispatch(&definition, &candidate(), &mut receipts, |_| Ok(once
                .take()
                .unwrap()))
            .is_err()
        );
        assert_eq!(receipts.values().next().unwrap()["state"], "fault");
    }
    for reply in [Reply::Waiting, pass()] {
        let mut once = Some(reply);
        assert!(
            dispatch(&brainstorming(), &plan_update(), &mut Map::new(), |_| Ok(
                once.take().unwrap()
            ))
            .is_err()
        );
    }
}
