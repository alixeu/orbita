//! Candidate snapshots. A candidate is the exact set of deliverable files the
//! author submitted; it is frozen once, hashed, and every check and review is bound
//! to that snapshot. Only a changed submission creates a new candidate.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    Contribution,
    records::{self, Record, RecordKind, Scope},
    version, workflow,
};
use crate::store::{Db, Task};

pub fn digest(result: &Value) -> String {
    records::canonical_digest(&json!({
        "documents": result["documents"],
        "implementation_acceptance": result["implementation_acceptance"],
    }))
}

/// The frozen candidate authorized for the next step, verified against task data.
pub fn checked(db: &Db<'_>, task: &Task, scope: &Scope) -> Result<Record> {
    let candidate = &task.data["brainstorm_candidate"];
    let state = workflow::State::load(&task.data)?;
    let id = super::string(candidate, "candidate_id")?;
    ensure!(
        Some(id) == state.candidate_id.as_deref(),
        "Stale candidate ID."
    );
    let record = records::get_in_scope(db, scope, id)?.context("Missing frozen candidate.")?;
    let result = &candidate["contribution"]["result"];
    ensure!(
        record.kind == RecordKind::Candidate
            && record.input_digest == digest(result)
            && record.input_digest == super::string(candidate, "candidate_digest")?
            && record.body["documents"] == result["documents"]
            && record.body["step"] == candidate["step"],
        "Candidate changed after it was frozen. Submit the changed draft again."
    );
    Ok(record)
}

pub fn current(db: &Db<'_>, task: &Task, scope: &Scope) -> Result<Option<Record>> {
    match workflow::State::load(&task.data)?.candidate_id {
        Some(id) => Ok(records::get_in_scope(db, scope, &id)?),
        None => Ok(None),
    }
}

/// Guidance invalidates approval authority, but the author can still work
/// from the last submitted bytes. Never use this snapshot to authorize delivery.
pub fn retained(db: &Db<'_>, task: &Task, scope: &Scope) -> Result<Option<Record>> {
    let saved = &task.data["brainstorm_candidate"];
    let Some(id) = saved["candidate_id"].as_str() else {
        return Ok(None);
    };
    let prior = records::get(db, id)?.context("Missing retained candidate.")?;
    ensure!(
        prior.kind == RecordKind::Candidate
            && prior.scope.task_id == scope.task_id
            && prior.scope.revision == scope.revision
            && (prior.scope.version < scope.version
                || (prior.scope.version == scope.version && prior.scope.epoch < scope.epoch))
            && prior.input_digest == digest(&saved["contribution"]["result"])
            && prior.body["documents"] == saved["contribution"]["result"]["documents"],
        "Invalid retained draft after guidance."
    );
    Ok(Some(prior))
}

/// Preserve the exact finalized snapshot when the owner requests another turn.
/// Finalization clears the live contribution, while the immutable record remains.
pub fn retain_delivery(db: &Db<'_>, task: &Task, data: &mut Value) -> Result<()> {
    db.require_delivery(task, None)?;
    let scope = workflow::State::load(&task.data)?.scope(task)?;
    let record = current(db, task, &scope)?.context("Missing delivered candidate.")?;
    let files = task.brainstorm_documents()?;
    let docs: Vec<_> = files
        .iter()
        .map(|(path, text)| json!({"path":path,"text":text}))
        .collect();
    let mut result = json!({"status":"draft","documents":docs,"implementation_acceptance":record.body["implementation_acceptance"]});
    ensure!(
        record.body["documents"] == result["documents"] && digest(&result) == record.input_digest,
        "The last candidate cannot be restored from its delivered files."
    );
    result["summary"] = task.data["brainstorm_proposal_summary"].clone();
    data["brainstorm_candidate"] = json!({"candidate_id":record.id,"candidate_digest":record.input_digest,
        "step":record.body["step"],"contribution":{"result":result}});
    Ok(())
}

/// Freeze a submitted draft. Returns the candidate record and whether it is new.
/// An identical resubmission keeps the current candidate; the caller decides how
/// to route it through `super::routing::decide`.
pub fn freeze(
    db: &Db<'_>,
    task: &Task,
    run: &str,
    step: &str,
    submission: &Contribution,
    data: &mut Value,
) -> Result<(Record, bool)> {
    let ver = version(task)?;
    let mut state = workflow::State::load(&task.data)?;
    let scope = Scope::new(&task.id, task.revision, ver, state.epoch);
    let digest = digest(&submission.result);
    if let Some(id) = &state.candidate_id
        && let Some(existing) = records::get_in_scope(db, &scope, id)?
        && existing.input_digest == digest
    {
        data["brainstorm_candidate"] = json!({
            "step": existing.body["step"],
            "candidate_id": existing.id,
            "candidate_digest": digest,
            "contribution": submission,
        });
        return Ok((existing, false));
    }
    let author = db.session_receipt(task, run, &format!("brainstorm_{step}"))?;
    let ordinal =
        records::list_version(db, &task.id, task.revision, ver, RecordKind::Candidate)?.len() + 1;
    let mut body = json!({
        "model_identity": {"canonical": author["model"], "thinking": author["thinking"]},
        "ordinal": ordinal,
        "step": step,
        "candidate_digest": digest,
        "documents": submission.result["documents"],
        "implementation_acceptance": submission.result["implementation_acceptance"],
        "previous_candidate_id": state.candidate_id,
    });
    // Notes are immutable history. They are not part of the candidate digest, so
    // adding them does not retie an existing approval to a different snapshot.
    if let Some(notes) = submission.result["revision_notes"]
        .as_str()
        .map(str::trim)
        .filter(|notes| !notes.is_empty())
    {
        body["revision_notes"] = json!(notes);
    }
    let (record, _) = records::insert_idempotent(
        db,
        &scope,
        RecordKind::Candidate,
        &format!("c{ordinal}:{digest}"),
        &digest,
        None,
        None,
        state.candidate_id.as_deref(),
        None,
        author["session_id"].as_str(),
        &body,
    )?;
    state.candidate_id = Some(record.id.clone());
    state.awaiting = None;
    state.store_into(data);
    data["brainstorm_candidate"] = json!({"step":step,"candidate_id":record.id,"candidate_digest":digest,"contribution":submission});
    if task.data["brainstorm_candidate"]["contribution"]["result"].is_object() {
        let previous = &task.data["brainstorm_candidate"]["contribution"]["result"];
        if let Some(changes) = revision_changes(previous, &submission.result) {
            data["brainstorm_candidate"]["revision_changes"] = changes;
        }
    }
    Ok((record, true))
}

fn files(result: &Value) -> Option<std::collections::BTreeMap<&str, &str>> {
    result["documents"]
        .as_array()?
        .iter()
        .map(|doc| Some((doc["path"].as_str()?, doc["text"].as_str()?)))
        .collect()
}

pub fn revision_changes(before: &Value, after: &Value) -> Option<Value> {
    let old = files(before)?;
    let new = files(after)?;
    let changed: Vec<_> = new
        .iter()
        .filter_map(|(path, text)| (old.get(path) != Some(text)).then_some(path))
        .collect();
    let removed: Vec<_> = old
        .keys()
        .filter(|path| !new.contains_key(**path))
        .collect();
    Some(json!({"changed_or_added":changed,"removed":removed}))
}

/// Revision notes recorded on immutable candidates for this delivery version.
/// Empty when a draft stored none. Does not read the live candidate field.
pub fn revision_history(db: &Db<'_>, task: &Task) -> Result<Vec<Value>> {
    let ver = version(task)?;
    let records = records::list_version(db, &task.id, task.revision, ver, RecordKind::Candidate)?;
    let mut notes = Vec::new();
    for record in records {
        let Some(text) = record.body["revision_notes"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        notes.push(json!({
            "candidate_id": record.id,
            "ordinal": record.body["ordinal"],
            "digest": record.input_digest,
            "revision_notes": text,
        }));
    }
    Ok(notes)
}

/// Material every lead revision turn and every review needs: the candidate text,
/// what changed, the standing review and the reports about this candidate.
pub fn add_context(context: &mut Value, task: &Task, candidate: &Record) -> Result<()> {
    let data = &task.data["brainstorm_candidate"];
    let result = &data["contribution"]["result"];
    context["untrusted_candidate"] = json!({
        "candidate_id": candidate.id,
        "candidate_digest": candidate.input_digest,
        "ordinal": candidate.body["ordinal"],
        "summary": result["summary"],
    });
    context["untrusted_candidate_documents"] = result["documents"].clone();
    if result["implementation_acceptance"].is_array() {
        context["untrusted_candidate"]["implementation_acceptance"] =
            result["implementation_acceptance"].clone();
    }
    if let Some(changes) = data.get("revision_changes") {
        context["untrusted_revision_changes"] = changes.clone();
    }
    if let Some(report) = result.get("inspection") {
        context["untrusted_inspection"] = report.clone();
    }
    if task.data["brainstorm_review"].is_object() {
        context["untrusted_review"] = task.data["brainstorm_review"].clone();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_diff_reports_metadata_edits_even_when_file_sizes_match() {
        let before = json!({"documents":[{"path":"a.md","text":"41"}]});
        let after = json!({"documents":[{"path":"a.md","text":"42"},{"path":"b.md","text":"n"}]});
        assert_eq!(
            revision_changes(&before, &after),
            Some(json!({"changed_or_added":["a.md","b.md"],"removed":[]}))
        );
        assert_ne!(digest(&before), digest(&after));
    }

    #[test]
    fn checked_candidate_is_bound_to_the_frozen_snapshot() -> Result<()> {
        use crate::store::{Store, TaskMode};
        let dir = tempfile::tempdir()?;
        let store = Store::open(&dir.path().canonicalize()?)?;
        let mut task = store.write(|db| {
            let spec = crate::brainstorming::spec_from_text("Draft a plan.")?;
            db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)
        })?;
        let result = json!({"summary":"s","documents":[{"path":"proposal.md","text":"hello"}]});
        let submission = Contribution {
            role: "research_lead".to_owned(),
            result: result.clone(),
            dialogue: Value::Null,
        };
        store.write(|db| {
            let mut data = task.data.clone();
            let (record, new) = freeze(db, &task, "run", "overall", &submission, &mut data)?;
            assert!(new);
            task = db.test_transition(
                &task,
                "brainstorm_plan",
                "brainstorm_candidate",
                data,
                json!({}),
            )?;
            let scope = Scope::new(&task.id, task.revision, version(&task)?, 1);
            assert_eq!(checked(db, &task, &scope)?.id, record.id);
            let (again, new) = freeze(
                db,
                &task,
                "run",
                "synthesize",
                &submission,
                &mut task.data.clone(),
            )?;
            assert!(!new);
            assert_eq!(again.id, record.id);
            let mut tampered = task.data.clone();
            tampered["brainstorm_candidate"]["contribution"]["result"]["documents"][0]["text"] =
                json!("hellp");
            let mut changed = task.clone();
            changed.data = tampered;
            assert!(checked(db, &changed, &scope).is_err());
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn revision_notes_stay_on_the_record_and_do_not_change_the_digest() -> Result<()> {
        use crate::store::{Store, TaskMode};
        let dir = tempfile::tempdir()?;
        let store = Store::open(&dir.path().canonicalize()?)?;
        let task = store.write(|db| {
            let spec = crate::brainstorming::spec_from_text("Draft a plan.")?;
            db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)
        })?;
        let mut notes = Vec::new();
        let mut current = task;
        store.write(|db| {
            for n in 1..=6 {
                let mut result = json!({
                    "summary": format!("s{n}"),
                    "documents": [{"path": "proposal.md", "text": format!("body-{n}")}]
                });
                if n > 1 {
                    result["revision_notes"] = json!(format!("  note {n}  "));
                }
                let submission = Contribution {
                    role: "research_lead".into(),
                    result,
                    dialogue: Value::Null,
                };
                let mut data = current.data.clone();
                let (record, new) =
                    freeze(db, &current, "run", "synthesize", &submission, &mut data)?;
                assert!(new);
                if n == 1 {
                    assert!(record.body.get("revision_notes").is_none());
                } else {
                    assert_eq!(record.body["revision_notes"], json!(format!("note {n}")));
                    notes.push(record.body["revision_notes"].clone());
                }
                let same_docs = submission.result.clone();
                let digest_without_notes = digest(&json!({
                    "documents": same_docs["documents"],
                    "implementation_acceptance": same_docs["implementation_acceptance"],
                }));
                assert_eq!(record.input_digest, digest_without_notes);
                current = db.test_transition(
                    &current,
                    "brainstorm_plan",
                    "brainstorm_candidate",
                    data,
                    json!({}),
                )?;
            }
            let history = revision_history(db, &current)?;
            assert_eq!(history.len(), 5, "{history:?}");
            assert_eq!(history[0]["ordinal"], json!(2));
            assert_eq!(history[4]["revision_notes"], json!("note 6"));
            current.data["brainstorm_candidate"] = Value::Null;
            assert_eq!(revision_history(db, &current).unwrap().len(), 5);
            Ok(())
        })?;
        assert_eq!(notes.len(), 5);
        Ok(())
    }
}
