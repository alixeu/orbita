use super::{tests::task, *};
use crate::brainstorming::{actions, review};
use crate::workflow::{config, roles};
use anyhow::Result;

#[test]
fn unrelated_topics_do_not_supply_review_criteria_or_session_counts() {
    for (request, answer) in [
        (
            "给小学生解释三分之一。",
            "把苹果平均分成三份，其中一份就是三分之一。",
        ),
        (
            "Explain one third on a number line.",
            "One third lies between zero and one half.",
        ),
        (
            "Explain a missing close tag.",
            "A missing close tag can affect the next paragraph.",
        ),
        (
            "Describe the art portfolio.",
            "The portfolio includes six ink drawings.",
        ),
        ("举例说明同口径。", "同口径要求两个班级使用相同的出勤定义。"),
        (
            "Translate 官方收盘 into English.",
            "官方收盘 translates as official close.",
        ),
        (
            "Discover new poems.",
            "Discover poems by genre, but printing is out of scope.",
        ),
    ] {
        for mode in [TaskMode::Brainstorming, TaskMode::Development] {
            assert_eq!(
                classify(&task(request, mode)).required_sessions,
                1,
                "{request}"
            );
        }
        let mut data = json!({});
        ensure_goals(&mut data, request);
        let docs = json!([{"path":"lesson.md","text":answer}]);
        let meta = Meta::formal(1, "c1", "digest", Some("reader"), "whole");
        assess(&mut data, &docs, &meta);
        assert!(!issues::blocks_ready(&data), "{data}");
        assert_eq!(data["goal_coverage"][0]["status"], "unmet");
        let review = json!({"status":"verified","coverage":[{"goal_id":"g1","status":"met",
            "delivery":"lesson.md","evidence":answer,"counterexample":"An unrelated topic"}]});
        apply_review(&mut data, &review, &meta);
        assess_citations(&mut data, &review, &docs, &meta);
        refresh_goal_status(&mut data, true);
        assert_eq!(data["goal_coverage"][0]["status"], "met", "{data}");
    }
    let risk = classify(&task(
        "Resolve conflicting evidence.",
        TaskMode::Brainstorming,
    ));
    assert_eq!(risk.required_sessions, 3);
    assert_eq!(risk.reasons, ["evidence_risk"]);
}

#[test]
fn a_declared_reviewer_can_block_missing_valuation_evidence() -> Result<()> {
    let request = "When one holding has no official close, state the valuation source, validity time, missing-data rule and a numeric example.";
    let snapshot = config::load_text(std::path::Path::new("audit.json"), &json!({
        "name":"audit", "entry":"writer", "roles":{
            "writer":{"prompt":"Write a note.","hooks":{"after_agent":[{"handler":"agent:auditor"}]}},
            "auditor":{"prompt":request}
        }
    }).to_string())?;
    let mut note = task(request, TaskMode::Brainstorming);
    note.data = json!({"agent_workflow":snapshot,"agent_workflow_digest":snapshot["digest"]});
    let role = roles::resolve(&note, "brainstorm_verify", &json!({}))?.unwrap();
    assert_eq!(role, "auditor");
    assert_eq!(
        note.workflow_definition()?["roles"][&role]["prompt"],
        request
    );
    let mut data = json!({});
    ensure_goals(&mut data, request);
    let docs = json!([{"path":"ledger.md","text":"We will not change positions."}]);
    let context =
        json!({"untrusted_candidate_documents":docs,"goal_coverage":data["brainstorm_goals"]});
    let meta = Meta::formal(1, "c1", "digest-1", Some("auditor"), "whole");
    assess(&mut data, &docs, &meta);
    assert!(!issues::blocks_ready(&data));
    let reason = "Missing the valuation source, validity time, fallback and numeric example.";
    let result = actions::complete(
        "brainstorm_verify",
        true,
        &context,
        reason,
        &[
            json!({"name":"request_changes","args":{"reason":reason,"findings":[{
                "goal_id":"g1","failing_input":"One holding has no official close.","expected":request,
                "actual":reason,"evidence":docs[0]["text"],"severity":"blocker"
            }]}}),
        ],
    )?;
    review::validate(&result, &context)?;
    assert_eq!(result["status"], "revise");
    let receipts = issues::ingest(&mut data, &result, &meta);
    assess(&mut data, &docs, &meta);
    assert!(issues::blocks_ready(&data));
    assert!(!issues::only_waivable(&data));
    assert_eq!(data["unresolved_items"][0]["summary"], reason);
    assert_eq!(data["goal_coverage"][0]["status"], "unmet");
    let evidence = "Source: exchange close as of 16:00. If missing, carry the last valid price. Example: 10 shares.";
    let fixed = Meta::formal(2, "c2", "digest-2", Some("auditor-2"), "whole");
    let corrected = json!([{"path":"ledger.md","text":evidence}]);
    let mut revised = context.clone();
    revised["untrusted_candidate_documents"] = corrected.clone();
    revised["open_issues"] = issues::open_view(&data);
    let resolution = actions::complete(
        "brainstorm_verify",
        true,
        &revised,
        "Checked the missing close.",
        &[
            json!({"name":"check_document","args":{"path":"ledger.md","quote":evidence,"assessment":"Source and fallback checked."}}),
            json!({"name":"approve_review","args":{"assessment":"Verified the example.",
            "coverage":[{"goal_id":"g1","status":"met","delivery":"ledger.md","counterexample":"Missing close","evidence":evidence}],
            "resolutions":[{"receipt_id":receipts[0]["receipt_id"],"outcome":"fixed","evidence":evidence}]}}),
        ],
    )?;
    review::validate(&resolution, &revised)?;
    assert_eq!(
        issues::ingest(&mut data, &resolution, &meta)[0]["status"],
        "rejected_resolution"
    );
    assert_eq!(
        issues::ingest(&mut data, &resolution, &fixed)[0]["status"],
        "resolved"
    );
    apply_review(&mut data, &resolution, &fixed);
    assess_citations(&mut data, &resolution, &corrected, &fixed);
    assess(&mut data, &corrected, &fixed);
    refresh_goal_status(&mut data, true);
    assert!(!issues::blocks_ready(&data));
    assert_eq!(data["goal_coverage"][0]["status"], "met");
    Ok(())
}

#[test]
fn old_host_receipts_need_goal_evidence_on_a_changed_candidate() {
    for identity in ["host:valuation", "host:metric"] {
        let mut note = task("Explain one third.", TaskMode::Brainstorming);
        let old = Meta::formal(1, "c1", "old", None, "host");
        ensure_goals(&mut note.data, "Explain one third.");
        host_issue(
            &mut note.data,
            &old,
            identity,
            "g1",
            ("case", "expected", "missing"),
            "old",
            false,
        );
        assert!(classify(&note).complex);
        let text = "One third is one of three equal parts.";
        let docs = json!([{"path":"lesson.md","text":text}]);
        let review = json!({"status":"verified","coverage":[{"goal_id":"g1","status":"met",
            "delivery":"lesson.md","evidence":text,"counterexample":"Four equal parts"}]});
        let mut resolved = review.clone();
        resolved["resolutions"] = json!([{"receipt_id":note.data["brainstorm_issues"][0]["receipt_id"],
            "outcome":"fixed","evidence":text}]);
        assess_citations(&mut note.data, &resolved, &docs, &old);
        assert!(issues::blocks_ready(&note.data));
        let new = Meta::formal(2, "c2", "new", None, "host");
        assess(&mut note.data, &docs, &new);
        assert!(issues::blocks_ready(&note.data));
        assess_citations(&mut note.data, &review, &docs, &new);
        assert!(issues::blocks_ready(&note.data));
        assess_citations(&mut note.data, &resolved, &docs, &new);
        assert!(!issues::blocks_ready(&note.data));
        assert_eq!(note.data["brainstorm_issues"][0]["resolved_digest"], "new");
    }
}
