//! Per-call review findings and decisions. Receipts are immutable. A later
//! conflict stores a new row and does not replace or approve the previous one.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::settings::digest;
use crate::store::{Db, StaleTask, Store, Task};

pub(crate) const RECEIPT: &str = "review_receipt";
pub(crate) const DECISION: &str = "review_decision";

pub(crate) struct ReviewScope<'a> {
    pub phase: &'a str,
    pub role: &'a str,
    pub role_id: &'a str,
    pub outer_phase: &'a str,
    pub session_id: &'a str,
    pub base: Option<&'a str>,
    pub version: Option<i64>,
    pub candidate_id: Option<&'a str>,
    pub direction: &'a str,
    pub evidence_digest: Option<&'a str>,
}

pub(crate) fn allow_revision(operations: &mut [Value]) {
    for op in operations {
        if !matches!(
            op["name"].as_str(),
            Some("approve_review" | "request_changes")
        ) {
            continue;
        }
        let Some(properties) = op
            .pointer_mut("/parameters/properties")
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        properties.entry("revises").or_insert_with(|| {
            json!({
                "type": "string",
                "minLength": 64,
                "maxLength": 64,
                "description": "Receipt id of the preceding review decision this call revises. Omit on the first decision and on an exact repeat. Required when a different decision is already recorded. The preceding receipt stays immutable."
            })
        });
    }
}

pub(crate) fn admit(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    scope: &ReviewScope<'_>,
    call_id: &str,
    name: &str,
    args: &Value,
) -> Result<Value> {
    ensure!(
        matches!(name, "approve_review" | "request_changes"),
        "Not a review decision."
    );
    ensure!(!call_id.is_empty(), "Missing review call id.");
    ensure!(db.run_is_current(task, run)?, StaleTask(task.id.clone()));
    let (clean, revises) = decision_body(args)?;
    let receipt_id = scoped_id(task, scope, name, &clean);
    let rows = load(db, task)?;
    let mine = scope_rows(&rows, scope);
    if let Some(existing) = mine.iter().find(|row| {
        row["session_id"] == scope.session_id
            && row["call_id"] == call_id
            && row["args"] == clean
            && row["tool"] == name
    }) {
        return Ok(echo(existing));
    }
    ensure!(
        !mine
            .iter()
            .any(|row| row["session_id"] == scope.session_id && row["call_id"] == call_id),
        "Review call id reused for different arguments."
    );
    let call = (call_id, name, &clean);
    let head = head_of(&mine);
    if let Some(head) = head {
        if head["tool"] == name
            && head["args"] == clean
            && revises
                .as_deref()
                .is_none_or(|id| head["receipt_id"] == id || head["preceding_receipt_id"] == id)
        {
            return Ok(json!({
                "business_status": "recorded",
                "idempotent": true,
                "receipt_id": head["receipt_id"],
                "message": format!(
                    "Review decision already recorded as receipt {}. It takes effect after clean completion and validation.",
                    head["receipt_id"].as_str().unwrap_or_default()
                ),
            }));
        }
        if revises.as_deref() == head["receipt_id"].as_str() {
            let receipt_id = digest(&json!([receipt_id, head["receipt_id"]]));
            let row = store(
                db,
                task,
                run,
                scope,
                call,
                (&receipt_id, head["receipt_id"].as_str()),
                "revised",
            )?;
            return Ok(json!({
                "business_status": "revised",
                "receipt_id": row["receipt_id"],
                "preceding_receipt_id": row["preceding_receipt_id"],
                "message": format!(
                    "Recorded; takes effect after clean completion and validation. This revises receipt {}. The preceding receipt remains.",
                    head["receipt_id"].as_str().unwrap_or_default()
                ),
            }));
        }
        let row = store(
            db,
            task,
            run,
            scope,
            call,
            (&receipt_id, head["receipt_id"].as_str()),
            "conflict",
        )?;
        let head_id = head["receipt_id"].as_str().unwrap_or_default();
        return Ok(json!({
            "business_status": "conflict",
            "receipt_id": head_id,
            "attempted_receipt_id": row["receipt_id"],
            "preceding_receipt_id": head_id,
            "message": format!(
                "A different review decision is already recorded as receipt {head_id}. It was not replaced. Submit one revised decision with revises set to {head_id}, or repeat the recorded decision exactly. This round stays unsettled until the conflict is clarified."
            ),
        }));
    }
    if let Some(id) = revises.as_deref() {
        let row = store(
            db,
            task,
            run,
            scope,
            call,
            (&receipt_id, Some(id)),
            "conflict",
        )?;
        return Ok(json!({
            "business_status": "conflict",
            "receipt_id": row["receipt_id"],
            "attempted_receipt_id": row["receipt_id"],
            "message": format!(
                "revises does not match a recorded receipt ({id}). No decision was replaced."
            ),
        }));
    }
    let row = store(db, task, run, scope, call, (&receipt_id, None), "recorded")?;
    Ok(json!({
        "business_status": "recorded",
        "receipt_id": row["receipt_id"],
        "message": "Recorded; takes effect after clean completion and validation. Continue working or reply directly.",
    }))
}

pub(crate) fn observe_tool(
    store: &Store,
    task: &Task,
    run: &str,
    scope: &ReviewScope<'_>,
    token: &str,
    event: &Value,
) -> Result<()> {
    if event["type"] != "tool_execution_end" || event["isError"] == true {
        return Ok(());
    }
    let details = &event["result"]["details"];
    if details["token"] != token {
        return Ok(());
    }
    let name = event["toolName"].as_str().unwrap_or_default();
    let call_id = event["toolCallId"].as_str().unwrap_or_default();
    if call_id.is_empty() {
        return Ok(());
    }
    if name == "check_document" && details["operation"]["name"] == name {
        return store.write(|db| {
            record_check(db, task, run, scope, call_id, &details["operation"]["args"])
        });
    }
    if !matches!(name, "approve_review" | "request_changes") {
        return Ok(());
    }
    let status = details["business_status"].as_str();
    if matches!(status, Some("duplicate" | "pending")) {
        return Ok(());
    }
    let args = if status == Some("conflict") {
        if !details["attempted_args"].is_object() {
            return Ok(());
        }
        &details["attempted_args"]
    } else if details["operation"]["name"] == name {
        &details["operation"]["args"]
    } else {
        return Ok(());
    };
    store.write(|db| admit(db, task, run, scope, call_id, name, args).map(|_| ()))
}

pub(crate) fn stage_validated(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    scope: &ReviewScope<'_>,
    actions: &[Value],
) -> Result<()> {
    ensure!(db.run_is_current(task, run)?, StaleTask(task.id.clone()));
    let decision = actions
        .iter()
        .filter(|op| {
            matches!(
                op["name"].as_str(),
                Some("approve_review" | "request_changes")
            )
        })
        .collect::<Vec<_>>();
    ensure!(
        decision.len() == 1,
        "Choose one review decision before settlement."
    );
    let name = decision[0]["name"].as_str().unwrap_or_default();
    let (clean, _) = decision_body(&decision[0]["args"])?;
    if let Some(id) = scope.candidate_id {
        let current = db.get(&task.id)?;
        ensure!(
            current.data["work_state"]["candidate_id"] == id,
            "Review candidate changed before settlement."
        );
        if let Some(digest) = scope.evidence_digest {
            ensure!(
                crate::brainstorming::review::evidence_digest(db, &current)? == digest,
                "Review evidence changed before settlement."
            );
        }
    }
    let rows = load(db, task)?;
    let mine = scope_rows(&rows, scope);
    let head = head_of(&mine).context("No recorded review decision to settle.")?;
    ensure!(
        head["tool"] == name && head["args"] == clean,
        "The settled decision does not match the recorded receipt. It was not replaced."
    );
    let receipt_id = &head["receipt_id"];
    if let Some(existing) = effective(db, task, scope)? {
        ensure!(
            &existing["receipt_id"] == receipt_id,
            "An effective review decision is already recorded for this candidate and was not replaced."
        );
        return Ok(());
    }
    db.event(
        "review_validated",
        json!({
            "schema_version": 1,
            "effective": false,
            "receipt_id": receipt_id,
            "tool": name,
            "phase": scope.phase,
            "role": scope.role,
            "role_id": scope.role_id,
            "outer_phase": scope.outer_phase,
            "session_id": scope.session_id,
            "candidate_base": scope.base,
            "candidate_version": scope.version,
            "candidate_id": scope.candidate_id,
            "review_direction": scope.direction,
            "evidence_digest": scope.evidence_digest,
            "args": clean,
        }),
        Some(task),
        Some(run),
    )?;
    Ok(())
}

/// Promote only inside the same transaction as the independent review, mailbox
/// checks and issue ledger. A later failure rolls back the promotion.
pub(crate) fn settle_recorded(db: &Db<'_>, task: &Task, run: &str, record: &Value) -> Result<()> {
    ensure!(db.run_is_current(task, run)?, StaleTask(task.id.clone()));
    let mut row = db
        .run_receipt(task, run, "review_validated", None)
        .context("A clean validated review receipt is required.")?;
    ensure!(
        row["candidate_id"] == record["candidate_id"]
            && row["review_direction"] == record["direction"]
            && row["session_id"] == record["session_id"]
            && row["evidence_digest"] == record["evidence_digest"]
            && matches!(
                (row["tool"].as_str(), record["status"].as_str()),
                (Some("request_changes"), Some("revise"))
                    | (Some("approve_review"), Some("verified"))
            ),
        "Review identity, decision or evidence changed before settlement."
    );
    let scope = ReviewScope {
        phase: "brainstorm_verify",
        role: "verifier",
        role_id: "verifier",
        outer_phase: &task.phase,
        session_id: row["session_id"].as_str().unwrap_or_default(),
        base: row["candidate_base"].as_str(),
        version: row["candidate_version"].as_i64(),
        candidate_id: row["candidate_id"].as_str(),
        direction: row["review_direction"].as_str().unwrap_or("whole"),
        evidence_digest: row["evidence_digest"].as_str(),
    };
    if let Some(prior) = effective(db, task, &scope)? {
        ensure!(
            prior["receipt_id"] == row["receipt_id"],
            "Review already settled."
        );
        return Ok(());
    }
    row["effective"] = json!(true);
    db.event(DECISION, row, Some(task), Some(run))?;
    Ok(())
}

pub(crate) fn visible_findings(
    store: &Store,
    task: &Task,
    base: Option<&str>,
    version: Option<i64>,
) -> Result<Value> {
    let rows = store.read(|db| load(db, task))?;
    let effective = store.read(|db| effective_ids(db, task))?;
    let mine = select_candidate(&rows, base, version);
    let items: Vec<Value> = mine
        .into_iter()
        .filter(|row| row["business_status"] != "duplicate")
        .map(|row| {
            let mut item = row.clone();
            item["effective"] = json!(is_effective(&row, &effective));
            item
        })
        .collect();
    Ok(json!({
        "note": "Preserved per-call review findings. They are not a formal approval. A conflicting call does not replace the preceding receipt. Repeat the recorded decision or set revises to its receipt id.",
        "items": items,
    }))
}

#[cfg(test)]
fn unsettled_findings(
    store: &Store,
    task: &Task,
    base: Option<&str>,
    version: Option<i64>,
) -> Result<Vec<Value>> {
    let visible = visible_findings(store, task, base, version)?;
    Ok(visible["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| item["effective"] != true)
        .collect())
}

fn record_check(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    scope: &ReviewScope<'_>,
    call_id: &str,
    args: &Value,
) -> Result<()> {
    ensure!(db.run_is_current(task, run)?, StaleTask(task.id.clone()));
    let mut clean = args.clone();
    super::redact_value(&mut clean);
    let receipt_id = scoped_id(task, scope, "check_document", &clean);
    let rows = load(db, task)?;
    if rows.iter().any(|row| {
        row["session_id"] == scope.session_id
            && row["call_id"] == call_id
            && row["receipt_id"] == receipt_id
            && row["tool"] == "check_document"
    }) {
        return Ok(());
    }
    store(
        db,
        task,
        run,
        scope,
        (call_id, "check_document", &clean),
        (&receipt_id, None),
        "recorded",
    )?;
    Ok(())
}

fn decision_body(args: &Value) -> Result<(Value, Option<String>)> {
    let mut clean = args.clone();
    let revises = clean
        .as_object_mut()
        .and_then(|fields| fields.remove("revises"));
    let revises = match revises {
        None => None,
        Some(Value::String(id)) if is_receipt_id(&id) => Some(id),
        Some(_) => bail!("revises must be the preceding receipt id."),
    };
    super::redact_value(&mut clean);
    Ok((clean, revises))
}

fn scoped_id(task: &Task, scope: &ReviewScope<'_>, name: &str, args: &Value) -> String {
    digest(&json!([
        task.id,
        task.revision,
        scope.base,
        scope.version,
        scope.candidate_id,
        scope.direction,
        scope.evidence_digest,
        name,
        args
    ]))
}

fn is_receipt_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn store(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    scope: &ReviewScope<'_>,
    (call_id, name, args): (&str, &str, &Value),
    (receipt_id, preceding): (&str, Option<&str>),
    status: &str,
) -> Result<Value> {
    let row = json!({
        "schema_version": 1,
        "call_id": call_id,
        "receipt_id": receipt_id,
        "preceding_receipt_id": preceding,
        "tool": name,
        "business_status": status,
        "phase": scope.phase,
        "role": scope.role,
        "role_id": scope.role_id,
        "outer_phase": scope.outer_phase,
        "session_id": scope.session_id,
        "candidate_base": scope.base,
        "candidate_version": scope.version,
        "candidate_id": scope.candidate_id,
        "review_direction": scope.direction,
        "evidence_digest": scope.evidence_digest,
        "args": args,
        "effective": false,
    });
    db.event(RECEIPT, row.clone(), Some(task), Some(run))?;
    Ok(row)
}

fn echo(row: &Value) -> Value {
    let status = row["business_status"].as_str().unwrap_or("recorded");
    if status == "conflict" {
        let head = row["preceding_receipt_id"]
            .as_str()
            .unwrap_or_else(|| row["receipt_id"].as_str().unwrap_or_default());
        return json!({
            "business_status": "conflict",
            "receipt_id": head,
            "attempted_receipt_id": row["receipt_id"],
            "preceding_receipt_id": row["preceding_receipt_id"],
            "message": format!(
                "A different review decision is already recorded as receipt {head}. It was not replaced. Submit one revised decision with revises set to {head}, or repeat the recorded decision exactly. This round stays unsettled until the conflict is clarified."
            ),
        });
    }
    json!({
        "business_status": status,
        "idempotent": true,
        "receipt_id": row["receipt_id"],
        "preceding_receipt_id": row["preceding_receipt_id"],
        "message": format!(
            "Review decision already recorded as receipt {}. It takes effect after clean completion and validation.",
            row["receipt_id"].as_str().unwrap_or_default()
        ),
    })
}

fn load(db: &Db<'_>, task: &Task) -> Result<Vec<Value>> {
    db.event_bodies(&task.id, Some(task.revision), RECEIPT, -1)
}

pub(super) fn same_scope(row: &Value, scope: &ReviewScope<'_>) -> bool {
    same_candidate(row, scope.base, scope.version)
        && row["candidate_id"].as_str() == scope.candidate_id
        && row["review_direction"] == scope.direction
        && row["evidence_digest"].as_str() == scope.evidence_digest
}

fn scope_rows<'a>(rows: &'a [Value], scope: &ReviewScope<'_>) -> Vec<&'a Value> {
    rows.iter().filter(|r| same_scope(r, scope)).collect()
}

pub(crate) fn failed_leads(
    db: &Db<'_>,
    task: &Task,
    candidate_id: &str,
    direction: &str,
) -> Result<Vec<Value>> {
    let effective = effective_ids(db, task)?;
    Ok(load(db, task)?
        .into_iter()
        .filter(|row| {
            row["candidate_id"] == candidate_id
                && row["review_direction"] == direction
                && row["tool"] != "check_document"
                && !is_effective(row, &effective)
        })
        .collect())
}

fn is_effective(row: &Value, effective: &[Value]) -> bool {
    row["business_status"] != "conflict" && effective.contains(&row["receipt_id"])
}

fn candidate_rows<'a>(
    rows: &'a [Value],
    base: Option<&str>,
    version: Option<i64>,
) -> Vec<&'a Value> {
    rows.iter()
        .filter(|row| same_candidate(row, base, version))
        .collect()
}

fn select_candidate(rows: &[Value], base: Option<&str>, version: Option<i64>) -> Vec<Value> {
    let matching = candidate_rows(rows, base, version);
    if !matching.is_empty() {
        return matching.into_iter().cloned().collect();
    }
    let latest = rows
        .iter()
        .filter_map(|row| row["candidate_version"].as_i64())
        .max();
    rows.iter()
        .filter(|row| {
            latest.is_none_or(|version| row["candidate_version"].as_i64() == Some(version))
        })
        .filter(|row| base.is_none_or(|base| row["candidate_base"].as_str() == Some(base)))
        .cloned()
        .collect()
}

fn same_candidate(row: &Value, base: Option<&str>, version: Option<i64>) -> bool {
    row["candidate_base"].as_str() == base && row["candidate_version"].as_i64() == version
}

fn head_of<'a>(rows: &[&'a Value]) -> Option<&'a Value> {
    let mut head: Option<&Value> = None;
    for row in rows {
        if row["tool"] == "check_document" {
            continue;
        }
        match row["business_status"].as_str() {
            Some("recorded") if head.is_none() => head = Some(*row),
            Some("revised")
                if row["preceding_receipt_id"]
                    == head
                        .map(|item| item["receipt_id"].clone())
                        .unwrap_or(Value::Null) =>
            {
                head = Some(*row)
            }
            _ => {}
        }
    }
    head
}

fn effective_ids(db: &Db<'_>, task: &Task) -> Result<Vec<Value>> {
    db.column(
        "SELECT json_quote(json_extract(data,'$.receipt_id')) FROM events
         WHERE task_id=?1 AND revision=?2 AND kind=?3 AND json_extract(data,'$.effective')=1
         ORDER BY id",
        (&task.id, task.revision, DECISION),
    )
}

fn effective(db: &Db<'_>, task: &Task, scope: &ReviewScope<'_>) -> Result<Option<Value>> {
    let rows = db.event_bodies(&task.id, Some(task.revision), DECISION, -1)?;
    Ok(rows
        .into_iter()
        .find(|row| row["effective"] == true && same_scope(row, scope)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brainstorming::spec_from_text;
    use crate::store::TaskMode;

    fn settle_effective(
        db: &Db<'_>,
        task: &Task,
        run: &str,
        scope: &ReviewScope<'_>,
        actions: &[Value],
    ) -> Result<()> {
        stage_validated(db, task, run, scope, actions)?;
        settle_recorded(
            db,
            task,
            run,
            &json!({"candidate_id": scope.candidate_id, "direction": scope.direction,
            "evidence_digest": scope.evidence_digest, "session_id":scope.session_id,
            "status": if actions[0]["name"] == "request_changes" { "revise" } else { "verified" }}),
        )
    }

    fn scope() -> ReviewScope<'static> {
        ReviewScope {
            phase: "brainstorm_verify",
            role: "verifier",
            role_id: "verifier",
            outer_phase: "brainstorm_plan",
            session_id: "verify-session",
            base: Some("base"),
            version: Some(4),
            candidate_id: None,
            direction: "whole",
            evidence_digest: None,
        }
    }

    fn fixture() -> Result<(tempfile::TempDir, crate::Runtime, Task, String)> {
        let dir = tempfile::tempdir()?;
        let rt = crate::test_support::local_runtime(dir.path(), "[pi]\nmodel='fixture/test'\n")?;
        let task = rt.store.write(|db| {
            db.add_fixture(
                &spec_from_text("Review the draft")?,
                Value::Null,
                TaskMode::Brainstorming,
            )
        })?;
        let run = rt.store.write(|db| db.start(&task))?;
        Ok((dir, rt, task, run))
    }

    #[test]
    fn conflict_keeps_both_findings_and_settles_the_reaffirmed_head_once() -> Result<()> {
        let (_dir, rt, task, run) = fixture()?;
        let scope = scope();
        let first = json!({"reason": "Missing official close."});
        let second = json!({"reason": "Unknown order recovery."});
        let recorded = rt
            .store
            .write(|db| admit(db, &task, &run, &scope, "call-a", "request_changes", &first))?;
        assert_eq!(recorded["business_status"], "recorded");
        let head = recorded["receipt_id"].as_str().unwrap().to_owned();
        let conflict = rt.store.write(|db| {
            admit(
                db,
                &task,
                &run,
                &scope,
                "call-b",
                "request_changes",
                &second,
            )
        })?;
        assert_eq!(conflict["business_status"], "conflict");
        assert_eq!(conflict["receipt_id"], head);
        assert_ne!(conflict["attempted_receipt_id"], head);
        let again = rt.store.write(|db| {
            admit(
                db,
                &task,
                &run,
                &scope,
                "call-b",
                "request_changes",
                &second,
            )
        })?;
        assert_eq!(again["business_status"], "conflict");
        assert_eq!(
            again["attempted_receipt_id"],
            conflict["attempted_receipt_id"]
        );
        let open = unsettled_findings(&rt.store, &task, scope.base, scope.version)?;
        let blob = serde_json::to_string(&open)?;
        assert!(blob.contains("Missing official close."));
        assert!(blob.contains("Unknown order recovery."));
        assert!(open.iter().all(|item| item["effective"] != true));
        let wrong = json!({"name": "request_changes", "args": second});
        let rejected = rt
            .store
            .write(|db| settle_effective(db, &task, &run, &scope, std::slice::from_ref(&wrong)));
        assert!(rejected.is_err());
        let action = json!({"name": "request_changes", "args": first});
        rt.store
            .write(|db| settle_effective(db, &task, &run, &scope, std::slice::from_ref(&action)))?;
        rt.store
            .write(|db| settle_effective(db, &task, &run, &scope, std::slice::from_ref(&action)))?;
        let decisions: Vec<Value> = rt.store.read(|db| {
            db.column(
                "SELECT json(data) FROM events WHERE task_id=?1 AND kind=?2",
                rusqlite::params![task.id, DECISION],
            )
        })?;
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0]["receipt_id"], head);
        assert_eq!(decisions[0]["phase"], "brainstorm_verify");
        assert_eq!(decisions[0]["role"], "verifier");
        assert_eq!(decisions[0]["outer_phase"], "brainstorm_plan");
        let replaced = json!({"name": "approve_review", "args": {"assessment": "approve anyway"}});
        assert!(
            rt.store
                .write(|db| settle_effective(
                    db,
                    &task,
                    &run,
                    &scope,
                    std::slice::from_ref(&replaced)
                ))
                .is_err()
        );
        let still: Vec<Value> = rt.store.read(|db| {
            db.column(
                "SELECT json(data) FROM events WHERE task_id=?1 AND kind=?2",
                rusqlite::params![task.id, DECISION],
            )
        })?;
        assert_eq!(still.len(), 1);
        assert_eq!(still[0]["tool"], "request_changes");
        let visible = visible_findings(&rt.store, &task, None, Some(9))?;
        let text = serde_json::to_string(&visible)?;
        assert!(text.contains("Missing official close."));
        assert!(text.contains("Unknown order recovery."));
        Ok(())
    }

    #[test]
    fn interruption_and_transaction_rollback_leave_no_effective_approval() -> Result<()> {
        let (_dir, rt, task, run) = fixture()?;
        let scope = scope();
        let args = json!({"assessment":"Independent check."});
        let action = json!({"name":"approve_review","args":args});
        let original = rt
            .store
            .write(|db| admit(db, &task, &run, &scope, "first", "approve_review", &args))?;
        let again = rt
            .store
            .write(|db| admit(db, &task, &run, &scope, "again", "approve_review", &args))?;
        assert_eq!(original["receipt_id"], again["receipt_id"]);
        assert_eq!(again["idempotent"], true);
        rt.store
            .write(|db| stage_validated(db, &task, &run, &scope, &[action]))?;
        assert!(rt.store.read(|db| effective(db, &task, &scope))?.is_none());
        let record = json!({"status":"verified","session_id":scope.session_id,"direction":"whole"});
        let mut stale = record.clone();
        stale["candidate_id"] = json!("other");
        assert!(
            rt.store
                .write(|db| settle_recorded(db, &task, &run, &stale))
                .is_err()
        );
        let result: Result<()> = rt.store.write(|db| {
            settle_recorded(db, &task, &run, &record)?;
            ensure!(
                effective(db, &task, &scope)?.is_some(),
                "Decision should be visible in this transaction"
            );
            bail!("late evidence invalidated the transaction")
        });
        assert!(result.unwrap_err().to_string().contains("late evidence"));
        assert!(rt.store.read(|db| effective(db, &task, &scope))?.is_none());
        Ok(())
    }

    #[test]
    fn review_directions_and_evidence_changes_have_independent_heads() -> Result<()> {
        let (_dir, rt, task, run) = fixture()?;
        let mut s = scope();
        s.candidate_id = Some("candidate");
        s.direction = "goal";
        s.evidence_digest = Some("v1");
        let args = json!({"reason":"Unexplained recovery."});
        let submit = |scope: &ReviewScope<'_>| {
            rt.store
                .write(|db| admit(db, &task, &run, scope, "same-id", "request_changes", &args))
        };
        let a = submit(&s)?;
        s.direction = "delivery";
        let b = submit(&s)?;
        assert_ne!(a["receipt_id"], b["receipt_id"]);
        s.evidence_digest = Some("v2");
        let c = submit(&s)?;
        assert_ne!(b["receipt_id"], c["receipt_id"]);
        let leads = rt
            .store
            .read(|db| failed_leads(db, &task, "candidate", "delivery"))?;
        assert_eq!(leads.len(), 2);
        assert_eq!(scope_rows(&leads, &s).len(), 1);
        assert!(
            leads
                .iter()
                .all(|row| row["review_direction"] == "delivery")
        );
        Ok(())
    }

    #[test]
    fn revision_references_the_preceding_receipt_without_erasing_it() -> Result<()> {
        let (_dir, rt, task, run) = fixture()?;
        let scope = scope();
        let first = json!({"reason": "First finding."});
        let recorded = rt
            .store
            .write(|db| admit(db, &task, &run, &scope, "call-a", "request_changes", &first))?;
        let head = recorded["receipt_id"].as_str().unwrap().to_owned();
        let revised_args = json!({"reason": "Revised finding.", "revises": head});
        let revised = rt.store.write(|db| {
            admit(
                db,
                &task,
                &run,
                &scope,
                "call-c",
                "request_changes",
                &revised_args,
            )
        })?;
        assert_eq!(revised["business_status"], "revised");
        assert_eq!(revised["preceding_receipt_id"], head);
        let retry = rt.store.write(|db| {
            admit(
                db,
                &task,
                &run,
                &scope,
                "retry",
                "request_changes",
                &revised_args,
            )
        })?;
        assert_eq!(retry["receipt_id"], revised["receipt_id"]);
        assert_eq!(retry["idempotent"], true);
        let stale = json!({"reason": "Other.", "revises": "not-a-receipt"});
        assert!(
            rt.store
                .write(|db| admit(db, &task, &run, &scope, "call-d", "request_changes", &stale))
                .is_err()
        );
        let action = json!({"name": "request_changes", "args": {"reason": "Revised finding."}});
        rt.store
            .write(|db| settle_effective(db, &task, &run, &scope, std::slice::from_ref(&action)))?;
        let text = serde_json::to_string(&visible_findings(
            &rt.store,
            &task,
            scope.base,
            scope.version,
        )?)?;
        assert!(text.contains("First finding."));
        assert!(text.contains("Revised finding."));
        Ok(())
    }
}
