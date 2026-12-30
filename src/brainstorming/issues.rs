//! Cross-round issue ledger. Findings and formal decisions are separate records.
//! A later review cannot erase an earlier receipt, and silence is not a resolution.

use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};

use crate::orchestration::records;

#[derive(Clone, Debug)]
pub(crate) struct Meta {
    pub version: i64,
    pub candidate_id: String,
    pub candidate_digest: String,
    pub session_id: Option<String>,
    pub direction: String,
    pub formal: bool,
    pub call_id: Option<String>,
}

impl Meta {
    pub(crate) fn formal(
        version: i64,
        candidate_id: &str,
        candidate_digest: &str,
        session_id: Option<&str>,
        direction: &str,
    ) -> Self {
        Self {
            version,
            candidate_id: candidate_id.to_owned(),
            candidate_digest: candidate_digest.to_owned(),
            session_id: session_id.map(str::to_owned),
            direction: direction.to_owned(),
            formal: true,
            call_id: None,
        }
    }
}

pub(crate) fn ingest(data: &mut Value, review: &Value, meta: &Meta) -> Vec<Value> {
    let mut receipts = Vec::new();
    for finding in crate::array_items(&review["findings"]) {
        receipts.push(settle(data, finding, meta));
    }
    if review["status"] == "revise"
        && review["evidence_request"].is_null()
        && receipts.is_empty()
        && meta.direction != "whole"
        && meta.direction != "adjudicate"
    {
        let goal = &data["brainstorm_goals"][0];
        let finding = json!({"goal_id":goal["id"],"failing_input":meta.candidate_id,"expected":goal["text"],
            "actual":review["summary"],"evidence":review["summary"],"severity":"blocker","kind":"review_return"});
        receipts.push(settle(data, &finding, meta));
    }
    for resolution in crate::array_items(&review["resolutions"]) {
        let response = apply_resolution(data, resolution, &meta.candidate_digest);
        if response["status"] == "resolved"
            && let Some(item) =
                find_mut(data, resolution["receipt_id"].as_str().unwrap_or_default())
        {
            item["resolved_by"] = json!(meta.session_id);
            item["resolved_version"] = json!(meta.version);
        }
        receipts.push(response);
    }
    receipts
}

/// Persist one failed-session clue. It does not become a formal return or approval,
/// and it does not replace a receipt that already exists.
pub(crate) fn record_failed_lead(data: &mut Value, call_id: &str, finding: &Value) -> Value {
    let meta = Meta {
        version: finding["version"].as_i64().unwrap_or(0),
        candidate_id: finding["candidate_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        candidate_digest: finding["candidate_digest"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        session_id: finding["session_id"].as_str().map(str::to_owned),
        direction: finding["direction"].as_str().unwrap_or("whole").to_owned(),
        formal: false,
        call_id: Some(call_id.to_owned()),
    };
    let mut receipt = settle(data, finding, &meta);
    if receipt["status"] == "recorded" && receipt["formal"] == false {
        if let Some(item) = find_mut(data, receipt["receipt_id"].as_str().unwrap_or_default()) {
            item["status"] = json!("unverified_lead");
            item["formal"] = json!(false);
            item["call_id"] = json!(call_id);
        }
        receipt["status_detail"] = json!("unverified_lead");
    }
    receipt
}

pub(crate) fn settle(data: &mut Value, finding: &Value, meta: &Meta) -> Value {
    let identity = identity(finding);
    let body = canonical_body(finding);
    if !meta.formal
        && let Some(prior) = data["brainstorm_issues"].as_array().and_then(|rows| {
            rows.iter()
                .find(|row| row["identity"] == identity && row["formal"] == true)
        })
    {
        return json!({
            "status": "kept_formal",
            "receipt_id": prior["receipt_id"],
            "formal": true,
            "kept": true
        });
    }
    if let Some(prior) = data["brainstorm_issues"]
        .as_array()
        .and_then(|rows| {
            rows.iter().find(|row| {
                row["identity"] == identity
                    && row["status"] != "superseded"
                    && row["formal"] == meta.formal
            })
        })
        .cloned()
    {
        if matches!(prior["status"].as_str(), Some("fixed" | "rejected"))
            && prior["resolved_digest"] != meta.candidate_digest
        {
            return revise(data, &prior, &body, &identity, meta);
        }
        if prior["body"] == body {
            return json!({
                "status": "duplicate",
                "receipt_id": prior["receipt_id"],
                "formal": true,
                "kept": true
            });
        }
        let revises = finding["revises"].as_str().filter(|id| !id.is_empty());
        if revises != Some(prior["receipt_id"].as_str().unwrap_or_default()) {
            let conflict = json!({
                "status": "conflict",
                "receipt_id": prior["receipt_id"],
                "kept": prior["body"],
                "rejected": body,
                "hint": format!(
                    "Submit a revision that includes revises={}.",
                    prior["receipt_id"].as_str().unwrap_or_default()
                )
            });
            push(data, "brainstorm_issue_conflicts", conflict.clone());
            return conflict;
        }
        if prior["severity"] == "blocker" && body["severity"] != "blocker" {
            return json!({"status":"rejected_resolution","error":"A blocker requires an evidence-based resolution."});
        }
        return revise(data, &prior, &body, &identity, meta);
    }
    let receipt_id = if meta.formal {
        format!("iss_{}", &records::canonical_digest(&json!(identity))[..16])
    } else {
        format!(
            "lead_{}",
            &records::canonical_digest(&json!([identity, meta.call_id]))[..16]
        )
    };
    let status = if meta.formal {
        "open"
    } else {
        "unverified_lead"
    };
    let row = json!({
        "receipt_id": receipt_id,
        "identity": identity,
        "body": body,
        "formal": meta.formal,
        "status": status,
        "severity": body["severity"],
        "waivable": body["waivable"],
        "goal_id": body["goal_id"],
        "first_version": meta.version,
        "candidate_id": meta.candidate_id,
        "candidate_digest": meta.candidate_digest,
        "reviewer_session": meta.session_id,
        "direction": meta.direction,
        "call_id": meta.call_id,
        "superseded_by": Value::Null
    });
    push(data, "brainstorm_issues", row);
    json!({"status":"recorded","receipt_id":receipt_id,"formal":meta.formal,"kept":true})
}

fn revise(data: &mut Value, prior: &Value, body: &Value, identity: &str, meta: &Meta) -> Value {
    let receipt_id = format!(
        "iss_{}",
        &records::canonical_digest(&json!([identity, prior["receipt_id"], body]))[..16]
    );
    let row = json!({
        "receipt_id": receipt_id,
        "identity": identity,
        "body": body,
        "formal": meta.formal,
        "status": "open",
        "severity": body["severity"],
        "waivable": body["waivable"],
        "goal_id": body["goal_id"],
        "first_version": prior["first_version"],
        "candidate_id": meta.candidate_id,
        "candidate_digest": meta.candidate_digest,
        "reviewer_session": meta.session_id,
        "direction": meta.direction,
        "revises": prior["receipt_id"],
        "call_id": meta.call_id,
        "superseded_by": Value::Null
    });
    if let Some(item) = find_mut(data, prior["receipt_id"].as_str().unwrap_or_default()) {
        item["status"] = json!("superseded");
        item["superseded_by"] = json!(receipt_id);
    }
    push(data, "brainstorm_issues", row);
    json!({"status":"revised","receipt_id":receipt_id,"formal":meta.formal,"kept":true})
}

fn apply_resolution(data: &mut Value, resolution: &Value, new_digest: &str) -> Value {
    let receipt_id = resolution["receipt_id"].as_str().unwrap_or_default();
    let outcome = resolution["outcome"].as_str().unwrap_or_default();
    let evidence = resolution["evidence"].as_str().unwrap_or_default();
    match resolve(data, receipt_id, outcome, evidence, new_digest) {
        Ok(value) => value,
        Err(err) => {
            json!({"status":"rejected_resolution","receipt_id":receipt_id,"error":err.to_string()})
        }
    }
}

pub(crate) fn resolve(
    data: &mut Value,
    receipt_id: &str,
    outcome: &str,
    evidence: &str,
    new_digest: &str,
) -> Result<Value> {
    let evidence = evidence.trim();
    ensure!(!evidence.is_empty(), "A resolution needs evidence.");
    let lowered = evidence.to_lowercase();
    ensure!(
        !lowered.contains("did not mention")
            && !lowered.contains("didn't mention")
            && !lowered.contains("not mentioned"),
        "Another reviewer's silence is not counterevidence."
    );
    let Some(item) = find_mut(data, receipt_id) else {
        bail!("Unknown finding {receipt_id}.");
    };
    ensure!(
        matches!(
            item["status"].as_str(),
            Some("open" | "unverified_lead" | "needs_user")
        ),
        "A closed finding cannot be rewritten."
    );
    ensure!(
        !item["identity"]
            .as_str()
            .is_some_and(|id| id.starts_with("host:"))
            || outcome == "fixed",
        "A host finding requires a successful host recheck."
    );
    match outcome {
        "fixed" | "uphold_fix" => {
            ensure!(
                !new_digest.is_empty() && item["candidate_digest"] != new_digest,
                "A fix must be shown on a different candidate digest."
            );
            item["status"] = json!("fixed");
        }
        "rejected" | "reject" => {
            item["status"] = json!("rejected");
        }
        "needs_user" => {
            ensure!(
                item["waivable"] == true || item["severity"] == "risk",
                "Safety and correctness blockers cannot be waived."
            );
            item["status"] = json!("needs_user");
            item["waivable"] = json!(true);
        }
        "uphold" => {
            item["status"] = json!("open");
            item["formal"] = json!(true);
        }
        other => bail!("Unknown resolution {other}."),
    }
    item["handling"] = json!(evidence);
    item["resolved_digest"] = json!(new_digest);
    Ok(json!({"status":"resolved","receipt_id":receipt_id,"outcome":outcome}))
}

pub(crate) fn blocks_ready(data: &Value) -> bool {
    blocking(data).next().is_some()
}

pub(crate) fn only_waivable(data: &Value) -> bool {
    let mut any = false;
    for item in blocking(data) {
        any = true;
        if item["status"] == "unverified_lead" || item["waivable"] != true {
            return false;
        }
    }
    any
}

pub(crate) fn blocking_lines(data: &Value) -> Vec<String> {
    blocking(data)
        .map(|item| {
            format!(
                "{} {} {}",
                item["receipt_id"].as_str().unwrap_or_default(),
                item["body"]["kind"].as_str().unwrap_or("finding"),
                item["body"]["actual"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

fn blocking(data: &Value) -> impl Iterator<Item = &Value> {
    crate::array_items(&data["brainstorm_issues"]).filter(|item| {
        matches!(
            item["status"].as_str(),
            Some("open" | "needs_user" | "unverified_lead")
        ) && (item["formal"] == true && item["severity"] == "blocker"
            || matches!(
                item["status"].as_str(),
                Some("unverified_lead" | "needs_user")
            ))
    })
}

pub(crate) fn accept_waivable(data: &mut Value, decision_id: &str) -> usize {
    let mut count = 0;
    if let Some(rows) = data["brainstorm_issues"].as_array_mut() {
        for item in rows {
            if item["waivable"] == true
                && matches!(item["status"].as_str(), Some("open" | "needs_user"))
            {
                item["status"] = json!("accepted_change");
                item["decision_id"] = json!(decision_id);
                count += 1;
            }
        }
    }
    count
}

pub(crate) fn open_view(data: &Value) -> Value {
    Value::Array(blocking(data).cloned().collect())
}

fn identity(finding: &Value) -> String {
    if let Some(id) = finding["finding_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        return id.trim().to_owned();
    }
    records::canonical_digest(&json!([
        finding["goal_id"],
        finding["failing_input"],
        finding["expected"],
        finding["actual"],
        finding["severity"]
    ]))
}

fn canonical_body(finding: &Value) -> Value {
    json!({
        "goal_id": finding["goal_id"].as_str().unwrap_or(""),
        "failing_input": finding["failing_input"].as_str().unwrap_or(""),
        "expected": finding["expected"].as_str().unwrap_or(""),
        "actual": finding["actual"].as_str().unwrap_or(""),
        "evidence": finding["evidence"].as_str().unwrap_or(""),
        "severity": if finding["severity"] == "risk" { "risk" } else { "blocker" },
        "waivable": finding["waivable"] == true,
        "kind": finding["kind"].as_str().unwrap_or("finding")
    })
}

fn push(data: &mut Value, key: &str, value: Value) {
    if !data[key].is_array() {
        data[key] = json!([]);
    }
    data[key].as_array_mut().expect("ledger").push(value);
}

fn find_mut<'a>(data: &'a mut Value, receipt_id: &str) -> Option<&'a mut Value> {
    data["brainstorm_issues"]
        .as_array_mut()?
        .iter_mut()
        .find(|row| row["receipt_id"] == receipt_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> Meta {
        Meta::formal(1, "cnd", "digest-a", Some("rev-1"), "evidence")
    }

    fn finding(actual: &str) -> Value {
        json!({
            "finding_id":"price","goal_id":"g1","failing_input":"missing close",
            "expected":"named source and example","actual":actual,
            "evidence":"draft omits the source","severity":"blocker"
        })
    }

    #[test]
    fn duplicate_keeps_one_receipt_and_a_conflict_keeps_the_original() {
        let mut data = json!({});
        let first = settle(&mut data, &finding("blank valuation"), &meta());
        let again = settle(&mut data, &finding("blank valuation"), &meta());
        assert_eq!(first["status"], "recorded");
        assert_eq!(again["status"], "duplicate");
        assert_eq!(again["receipt_id"], first["receipt_id"]);
        let clash = settle(&mut data, &finding("different actual"), &meta());
        assert_eq!(clash["status"], "conflict");
        assert_eq!(clash["kept"]["actual"], "blank valuation");
        assert_eq!(data["brainstorm_issues"].as_array().unwrap().len(), 1);
        assert_eq!(
            data["brainstorm_issue_conflicts"].as_array().unwrap().len(),
            1
        );
        let revised = settle(
            &mut data,
            &json!({
                "finding_id":"price","goal_id":"g1","failing_input":"missing close",
                "expected":"named source and example","actual":"different actual",
                "evidence":"draft omits the source","severity":"blocker",
                "revises": first["receipt_id"]
            }),
            &meta(),
        );
        assert_eq!(revised["status"], "revised");
        let rows = data["brainstorm_issues"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["status"], "superseded");
        assert_eq!(rows[0]["body"]["actual"], "blank valuation");
        assert_eq!(rows[1]["receipt_id"], revised["receipt_id"]);
    }

    #[test]
    fn a_failed_lead_is_not_a_verdict_and_cannot_overwrite_a_formal_finding() {
        let mut data = json!({});
        let lead = record_failed_lead(&mut data, "call-516", &finding("blank valuation"));
        assert_eq!(lead["formal"], false);
        assert_eq!(data["brainstorm_issues"][0]["status"], "unverified_lead");
        assert!(blocks_ready(&data));
        let formal = settle(&mut data, &finding("blank valuation"), &meta());
        assert_eq!(formal["status"], "recorded");
        let repeat = record_failed_lead(&mut data, "call-519", &finding("blank valuation"));
        assert_eq!(repeat["status"], "kept_formal");
        assert_eq!(
            data["brainstorm_issues"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["formal"] == true)
                .count(),
            1
        );
    }

    #[test]
    fn fix_needs_a_new_digest_and_silence_cannot_reject() {
        let mut data = json!({});
        let receipt = settle(&mut data, &finding("blank valuation"), &meta());
        let id = receipt["receipt_id"].as_str().unwrap();
        assert!(resolve(&mut data, id, "fixed", "added a source", "digest-a").is_err());
        assert!(
            resolve(
                &mut data,
                id,
                "rejected",
                "the other review did not mention it",
                "digest-b"
            )
            .is_err()
        );
        resolve(
            &mut data,
            id,
            "fixed",
            "source, validity and example now present",
            "digest-b",
        )
        .unwrap();
        assert_eq!(data["brainstorm_issues"][0]["status"], "fixed");
        assert!(!blocks_ready(&data));
    }

    #[test]
    fn one_conflict_does_not_drop_the_sibling_finding() {
        let mut data = json!({});
        let meta = meta();
        settle(&mut data, &finding("blank valuation"), &meta);
        let batch = json!({"findings":[
            finding("changed actual without revision"),
            {"finding_id":"files","goal_id":"g2","failing_input":"docs/design/safety.md",
             "expected":"file present","actual":"file absent","evidence":"candidate list","severity":"blocker"}
        ]});
        let receipts = ingest(&mut data, &batch, &meta);
        assert_eq!(receipts[0]["status"], "conflict");
        assert_eq!(receipts[1]["status"], "recorded");
        assert_eq!(data["brainstorm_issues"].as_array().unwrap().len(), 2);
        assert!(data["brainstorm_issues"][0]["body"]["actual"] == "blank valuation");
    }
}
