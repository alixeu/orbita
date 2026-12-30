use std::collections::HashSet;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use crate::settings::{clean_path, reserved_git_path};
use crate::string;

use super::prose;

pub(in crate::pi) fn uses_checklist(context: &Value) -> bool {
    context["review_scope"]["index"].is_null()
        && (crate::engine::formal_acceptance(&context["acceptance_items"])
            || context["structured_review"] == true
                && (context["acceptance_items"].is_array() || context["test_risks"].is_array()))
}

/// Even in natural-language review mode (without full `structured_review`), whenever the diff
/// scanner flags deleted/weakened/skipped tests or expanded mocks (`test_risks`), require
/// explicit per-signal `review_test_risk` clearance before approving.
pub(in crate::pi) fn requires_test_risk_reviews(context: &Value) -> bool {
    context["test_risks"]
        .as_array()
        .is_some_and(|risks| !risks.is_empty())
        && context["review_scope"]["index"].is_null()
}

fn keys(value: &Value, allowed: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
}

fn location(value: &Value) -> Result<(&str, u64)> {
    let path = string(value, "path")?;
    ensure!(
        !reserved_git_path(clean_path(path)?),
        "Invalid review evidence path."
    );
    let line = value["line"]
        .as_u64()
        .filter(|line| *line > 0)
        .context("Expected a positive source line.")?;
    Ok((path, line))
}

fn validate_evidence(id: u64, evidence: &Value, context: &Value, reads: &[Value]) -> Result<()> {
    ensure!(
        keys(
            evidence,
            &["path", "line", "check", "assertion", "assertions"]
        ),
        "Unexpected evidence field for {id}."
    );
    let has_assertions = evidence
        .get("assertions")
        .and_then(Value::as_array)
        .is_some_and(|entries| !entries.is_empty());
    if evidence.get("path").is_some() || evidence.get("line").is_some() {
        let (path, line) = location(evidence)?;
        ensure!(
            reads.iter().any(|read| read["path"] == path
                && read["first_line"]
                    .as_u64()
                    .is_some_and(|first| first > 0 && first <= line)
                && read["last_line"]
                    .as_u64()
                    .is_some_and(|last| line < last || line == last && read["truncated"] == false)),
            "No read receipt covers {path}:{line} for acceptance item {id}."
        );
    } else {
        ensure!(
            evidence.get("check").is_some() || has_assertions,
            "Missing check or source location for {id}."
        );
    }
    if let Some(check) = evidence.get("check") {
        let check = check.as_str().context("Expected a check name.")?;
        ensure!(
            crate::engine::check_passed(&context["checks"][check])
                && context["checks"][check]["scope"] != "diff_only",
            "No current passing functional check named {check:?}."
        );
    }
    if evidence.get("assertion").is_some() {
        ensure!(
            crate::engine::passing_assertion(&context["checks"], evidence),
            "The assertion referenced for acceptance item {id} did not pass in the current check receipt."
        );
    }
    if let Some(entries) = evidence.get("assertions") {
        let entries = entries
            .as_array()
            .filter(|items| !items.is_empty())
            .context("Expected a non-empty assertions list.")?;
        for entry in entries {
            ensure!(
                keys(entry, &["check", "assertion"])
                    && crate::engine::passing_assertion(&context["checks"], entry),
                "Every assertion referenced for acceptance item {id} must pass in the current check receipt."
            );
        }
    }
    Ok(())
}

fn goal(context: &Value, value: &Value) -> Result<u64> {
    let id = value["goal_id"].as_u64().context("Missing goal ID.")?;
    ensure!(
        crate::array_items(&context["acceptance_items"]).any(|item| item["id"] == id),
        "Unknown goal ID {id}."
    );
    Ok(id)
}

fn validate_history(value: &Value, context: &Value, reads: &[Value]) -> Result<bool> {
    let mut pending = crate::array_items(&context["untrusted_review_findings"])
        .map(|issue| string(issue, "receipt_id"))
        .collect::<Result<HashSet<_>>>()?;
    let mut blocking = false;
    for disposition in crate::array_items(&value["dispositions"]) {
        let receipt = string(disposition, "receipt_id")?;
        ensure!(
            pending.remove(receipt),
            "Unknown or duplicate finding receipt {receipt}."
        );
        prose(&disposition["evidence"], "resolution evidence")?;
        let outcome = string(disposition, "outcome")?;
        ensure!(
            matches!(
                outcome,
                "fixed" | "reject" | "uphold" | "needs_user" | "accepted_change"
            ),
            "Invalid finding disposition."
        );
        if outcome == "accepted_change" {
            ensure!(
                context["accepted_changes"][receipt]["decision_id"].is_string(),
                "This scope change has no explicit operator approval."
            );
        }
        let prior = crate::array_items(&context["untrusted_review_findings"])
            .find(|item| item["receipt_id"] == receipt)
            .context("Missing finding receipt.")?;
        ensure!(
            outcome != "fixed"
                || !prior["head"].is_string()
                || prior["head"] != context["candidate"],
            "A finding on this same commit needs counterevidence or a new candidate, not an unsupported fix."
        );
        blocking |= outcome == "needs_user"
            || (outcome == "uphold" && prior["body"]["severity"] != "advisory");
        let mut source = disposition.clone();
        let fields = source
            .as_object_mut()
            .context("Missing disposition fields.")?;
        for key in ["receipt_id", "outcome", "evidence"] {
            fields.remove(key);
        }
        validate_evidence(0, &source, context, reads)?;
    }
    ensure!(
        pending.is_empty(),
        "Resolve all preserved finding receipts before deciding: {pending:?}."
    );
    for request in crate::array_items(&value["evidence_requests"]) {
        ensure!(
            context["complex_review"] == true
                && !matches!(
                    context["review_direction"].as_str(),
                    Some("supplement" | "reconciliation")
                ),
            "Evidence requests cannot be recursive."
        );
        let id = goal(context, request)?;
        prose(&request["question"], "evidence question")?;
        ensure!(
            crate::array_items(&value["acceptance"])
                .any(|item| item["id"] == id && item["state"] != "verified"),
            "Requested evidence must remain unverified."
        );
    }
    Ok(blocking)
}

pub(in crate::pi) fn validate(value: &Value, context: &Value, reads: &[Value]) -> Result<()> {
    let status = string(value, "status")?;
    let mut allowed = vec!["status", "summary"];
    if context["acceptance_items"].is_array() {
        allowed.extend([
            "acceptance",
            "findings",
            "dispositions",
            "evidence_requests",
        ]);
    }
    if status == "approve" && context["test_risks"].is_array() {
        allowed.push("test_risk_reviews");
        crate::engine::test_risks::validate(&context["test_risks"], &value["test_risk_reviews"])?;
    }
    ensure!(
        matches!(status, "approve" | "reject") && keys(value, &allowed),
        "Unexpected review status or field."
    );
    prose(&value["summary"], "summary")?;
    if !context["acceptance_items"].is_array() {
        return Ok(());
    }
    let items = value["acceptance"]
        .as_array()
        .context("Missing acceptance verdicts.")?;
    let mut expected: HashSet<_> = context["acceptance_items"]
        .as_array()
        .context("Missing acceptance items.")?
        .iter()
        .filter_map(|item| item["id"].as_u64())
        .collect();
    let mut all_verified = true;
    for item in items {
        ensure!(
            keys(
                item,
                &[
                    "id",
                    "state",
                    "summary",
                    "evidence",
                    "counterexample",
                    "delivery"
                ]
            ),
            "Unexpected acceptance field."
        );
        let id = item["id"]
            .as_u64()
            .context("Expected a numeric acceptance ID.")?;
        ensure!(
            expected.remove(&id),
            "Unknown or repeated acceptance ID {id}."
        );
        let state = string(item, "state")?;
        ensure!(
            matches!(
                state,
                "verified" | "failed" | "unverified" | "partial" | "tradeoff_pending"
            ),
            "Invalid acceptance verdict for {id}."
        );
        prose(&item["summary"], "acceptance summary")?;
        if context["complex_review"] == true {
            prose(&item["counterexample"], "counterexample")?;
            prose(&item["delivery"], "delivery location")?;
        }
        all_verified &= state == "verified";
        if let Some(evidence) = item.get("evidence") {
            validate_evidence(id, evidence, context, reads)?;
        } else {
            ensure!(
                state != "verified",
                "Verified acceptance item {id} needs evidence."
            );
        }
    }
    if !expected.is_empty() {
        let mut missing = expected.into_iter().collect::<Vec<_>>();
        missing.sort_unstable();
        anyhow::bail!("Missing acceptance verdicts for IDs {missing:?}.");
    }
    let findings = value["findings"]
        .as_array()
        .context("Missing quality findings.")?;
    let mut blocking = validate_history(value, context, reads)?;
    for finding in findings {
        ensure!(
            keys(
                finding,
                &[
                    "severity",
                    "path",
                    "line",
                    "summary",
                    "fix",
                    "goal_id",
                    "failing_input",
                    "expected",
                    "actual",
                    "evidence"
                ]
            ),
            "Unexpected finding field."
        );
        let severity = string(finding, "severity")?;
        ensure!(
            matches!(severity, "blocking" | "advisory"),
            "Invalid finding severity."
        );
        location(finding)?;
        if context["complex_review"] == true {
            goal(context, finding)?;
            for field in ["failing_input", "expected", "actual", "evidence"] {
                prose(&finding[field], field)?;
            }
        }
        prose(&finding["summary"], "finding summary")?;
        prose(&finding["fix"], "finding fix")?;
        blocking |= severity == "blocking";
    }
    ensure!(
        (status == "approve") == (all_verified && !blocking),
        "Approval requires evidence for every acceptance item and no blocking quality finding."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciliation_needs_current_evidence_for_every_historical_receipt() -> Result<()> {
        let context = json!({"acceptance_items":[{"id":1,"text":"Handle missing price"}],"complex_review":true,
            "review_direction":"reconciliation","checks":{"unit":{"exit":0},"diff":{"exit":0,"scope":"diff_only"}},
            "untrusted_review_findings":[{"receipt_id":"valuation"},{"receipt_id":"order-recovery"}]});
        let mut review = json!({"status":"approve","summary":"Replayed both failures.","findings":[],
            "acceptance":[{"id":1,"state":"verified","summary":"Replayed missing price.","counterexample":"Missing close","delivery":"src/price.rs:1","evidence":{"check":"unit"}}],
            "dispositions":[{"receipt_id":"valuation","outcome":"fixed","evidence":"Replay fails on the prior commit.","check":"unit"}]});
        assert!(validate(&review, &context, &[]).is_err());
        review["dispositions"].as_array_mut().unwrap().push(json!({"receipt_id":"order-recovery","outcome":"reject","evidence":"The journal replays the order.","path":"src/order.rs","line":9}));
        assert!(validate(&review, &context, &[]).is_err());
        let reads =
            [json!({"path":"src/order.rs","first_line":9,"last_line":12,"truncated":false})];
        validate(&review, &context, &reads)?;
        for (field, value) in [
            ("receipt_id", "order-recovery"),
            ("outcome", "needs_user"),
            ("outcome", "uphold"),
            ("check", "diff"),
            ("evidence", " "),
        ] {
            let mut bad = review.clone();
            bad["dispositions"][0][field] = json!(value);
            assert!(validate(&bad, &context, &reads).is_err(), "{field}={value}");
        }
        for (field, value) in [
            ("counterexample", ""),
            ("delivery", " "),
            ("state", "tradeoff_pending"),
            ("state", "partial"),
        ] {
            let mut bad = review.clone();
            bad["acceptance"][0][field] = json!(value);
            assert!(validate(&bad, &context, &reads).is_err(), "{field}={value}");
        }
        review["status"] = json!("reject");
        review["acceptance"][0]["state"] = json!("tradeoff_pending");
        validate(&review, &context, &reads)?;
        review["evidence_requests"] = json!([{"goal_id":1,"question":"Repeat recursively"}]);
        assert!(validate(&review, &context, &reads).is_err());
        Ok(())
    }

    #[test]
    fn audit_design_review_requires_all_numbered_items() -> Result<()> {
        let context = json!({"acceptance_items":[{"id":1,"text":"a"},{"id":2,"text":"b"},{"id":3,"text":"c"}],
            "checks":{"unit":{"exit":0}}});
        assert!(uses_checklist(&context));
        let rejected = crate::pi::development::complete(
            "review",
            &context,
            "输出文件缺失，退回修复。",
            &[json!({"name":"request_changes","args":{}})],
        )?;
        validate(&rejected, &context, &[])?;
        assert_eq!(rejected["acceptance"][2]["state"], "unverified");
        let partial = json!({"status":"approve","summary":"ok","findings":[],
            "acceptance":[{"id":1,"state":"verified","summary":"a","evidence":{"check":"unit"}},
                          {"id":2,"state":"verified","summary":"b","evidence":{"check":"unit"}}]});
        assert!(
            validate(&partial, &context, &[])
                .unwrap_err()
                .to_string()
                .contains('3')
        );
        Ok(())
    }

    #[test]
    fn test_risks_require_individual_clearance_only_for_final_approval() -> Result<()> {
        let mut context = json!({"structured_review":true,"test_risks":[{"id":1},{"id":2}]});
        assert!(uses_checklist(&context));
        assert!(!uses_checklist(&json!({})));
        let mut result = crate::pi::development::complete(
            "review",
            &context,
            "已核对。",
            &[json!({"name":"approve_review","args":{}})],
        )?;
        assert_eq!(result["test_risk_reviews"], json!([]));
        assert!(
            crate::pi::development::tools("review", &context)
                .iter()
                .any(|tool| tool["name"] == "review_test_risk")
        );
        assert!(validate(&result, &context, &[]).is_err());
        validate(
            &json!({"status":"reject","summary":"请恢复被删除的用例。"}),
            &context,
            &[],
        )?;
        result["test_risk_reviews"] = json!([
            {"id":2,"disposition":"coverage_preserved","reason":"新参数化用例仍校验空输入。"},
            {"id":1,"disposition":"spec_correction","reason":"按规格改为校验完整错误码。"}
        ]);
        validate(&result, &context, &[])?;
        for (key, invalid) in [
            ("id", json!(2)),
            ("id", json!(3)),
            ("reason", json!(" ")),
            ("disposition", json!("unresolved")),
            ("extra", json!(true)),
        ] {
            let mut bad = result.clone();
            bad["test_risk_reviews"][1][key] = invalid;
            assert!(validate(&bad, &context, &[]).is_err());
        }
        context["acceptance_items"] = json!([{"id":1}]);
        context["review_scope"] = json!({"index":1});
        assert!(!uses_checklist(&context));
        context["review_scope"] = json!({"integration":true});
        assert!(uses_checklist(&context));
        assert!(validate(&result, &context, &[]).is_err());
        context["checks"] = json!({"unit":{"exit":0}});
        result["acceptance"] = json!([{"id":1,"state":"verified","summary":"覆盖错误码。","evidence":{"check":"unit"}}]);
        result["findings"] = json!([]);
        validate(&result, &context, &[])?;
        result["test_risk_reviews"] = json!([]);
        assert!(validate(&result, &context, &[]).is_err());
        Ok(())
    }

    #[test]
    fn approval_requires_current_evidence_for_each_acceptance_item() -> Result<()> {
        let context = json!({"acceptance_items":[{"id":1},{"id":2}],"checks":{"unit":{"exit":0}}});
        let mut result = json!({"status":"approve","summary":"已验证。","findings":[],"acceptance":[
            {"id":1,"state":"verified","summary":"断言已通过。","evidence":{"path":"src/lib.rs","line":5,"check":"unit"}},
            {"id":2,"state":"verified","summary":"已核对候选代码。","evidence":{"path":"src/lib.rs","line":8}}
        ]});
        assert!(validate(&result, &context, &[]).is_err());
        let reads = [json!({"path":"src/lib.rs","first_line":5,"last_line":9,"truncated":true})];
        validate(&result, &context, &reads)?;
        for line in [4, 9, 10] {
            result["acceptance"][1]["evidence"]["line"] = json!(line);
            assert!(validate(&result, &context, &reads).is_err());
        }
        result["acceptance"][1]["evidence"]["line"] = json!(8);
        result["acceptance"][1]["evidence"]["path"] = json!("src/other.rs");
        assert!(validate(&result, &context, &reads).is_err());
        result["acceptance"][1]["evidence"]["path"] = json!(".git/config");
        assert!(validate(&result, &context, &reads).is_err());
        result["acceptance"][1]["evidence"]["path"] = json!("src/lib.rs");
        result["acceptance"][1]["evidence"]["line"] = json!(0);
        assert!(validate(&result, &context, &reads).is_err());
        let mut diff_only = context.clone();
        diff_only["checks"]["unit"]["scope"] = json!("diff_only");
        result["acceptance"][1]["evidence"] = json!({"check":"unit"});
        assert!(validate(&result, &diff_only, &reads).is_err());
        result["acceptance"][1]["evidence"] = json!({"check":"missing"});
        assert!(validate(&result, &context, &reads).is_err());
        result["acceptance"][1]["summary"] = json!("单元检查覆盖第二项行为。");
        result["acceptance"][1]["evidence"] = json!({"check":"unit"});
        validate(&result, &context, &reads)?;
        result["acceptance"][1] =
            json!({"id":2,"state":"unverified","summary":"缺少第二条的检查。"});
        assert!(validate(&result, &context, &reads).is_err());
        result["status"] = json!("reject");
        validate(&result, &context, &reads)?;
        result["acceptance"][1]["id"] = json!(1);
        assert!(validate(&result, &context, &reads).is_err());
        Ok(())
    }

    #[test]
    fn multi_assertion_acceptance_requires_every_cited_assertion_to_pass() -> Result<()> {
        let context = json!({
            "acceptance_items": [{"id": 1, "text": "幂等导入且保留顺序"}],
            "checks": {"unit": {"exit": 0, "assertions": {
                "no_duplicates": {"state": "pass"},
                "preserve_order": {"state": "pass"}
            }}}
        });
        let full = json!({
            "status": "approve",
            "summary": "两条断言均通过。",
            "findings": [],
            "acceptance": [{"id": 1, "state": "verified", "summary": "去重与顺序均已通过。",
                "evidence": {"assertions": [
                    {"check": "unit", "assertion": "no_duplicates"},
                    {"check": "unit", "assertion": "preserve_order"}
                ]}}]
        });
        validate(&full, &context, &[])?;
        let mut failed_one = context.clone();
        failed_one["checks"]["unit"]["assertions"]["preserve_order"] = json!({"state": "fail"});
        assert!(validate(&full, &failed_one, &[]).is_err());
        Ok(())
    }
}
