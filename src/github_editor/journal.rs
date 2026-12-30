//! A workflow draft survives a dropped response. Receipts are observations,
//! never authority to write. Every replay still enters the checked publisher.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::contract::{EditorComment, PublicationSubmission, PublicationTarget};
use crate::settings::digest;
use crate::store::{Db, Publication, Task};
use crate::{Runtime, now};

fn key(id: &str, target: PublicationTarget) -> String {
    format!("editor_journal:{id}:{}", target.as_str())
}

fn main_digest(title: &str, body: &str) -> String {
    digest(&json!([title, body]))
}

pub(super) fn pending(
    rt: &Runtime,
    task: &Task,
    target: PublicationTarget,
    repo: &str,
) -> Result<Option<PublicationSubmission>> {
    task.workflow_definition()?;
    let journal = rt.store.meta(&key(&task.id, target))?;
    if journal.is_null() || journal["complete"] == true {
        return Ok(None);
    }
    ensure!(
        journal["repository"] == repo && journal["checksum"] == digest(&journal["draft"]),
        "Pending editor submission or repository changed."
    );
    let draft: PublicationSubmission = serde_json::from_value(journal["draft"].clone())?;
    ensure!(
        draft.task_id == task.id && draft.target == target,
        "Invalid pending editor target."
    );
    Ok(Some(draft))
}

/// New evidence supersedes prose. Preserve unacknowledged comments in the
/// next editable batch, with their original keys and parent relationships.
pub(super) fn carry_comments(
    rt: &Runtime,
    task: &Task,
    target: PublicationTarget,
    repo: &str,
) -> Result<Vec<EditorComment>> {
    let Some(old) = pending(rt, task, target, repo)? else {
        return Ok(Vec::new());
    };
    let journal = rt.store.meta(&key(&task.id, target))?;
    // A changed assignment generation can retire messages even when the
    // task revision and the last event are unchanged.
    let Some(through) = journal["event_id"].as_i64() else {
        return Ok(Vec::new());
    };
    let (_, digest) = rt
        .store
        .read(|db| super::context::event_position(db, task, through))?;
    if journal["event_digest"] != digest {
        return Ok(Vec::new());
    }
    Ok(old
        .comments
        .into_iter()
        .filter(|comment| journal["comments"].get(comment.key()).is_none())
        .collect())
}

pub(super) fn begin(
    rt: &Runtime,
    task: &Task,
    repo: &str,
    draft: &PublicationSubmission,
) -> Result<()> {
    let key = key(&task.id, draft.target);
    let saved = rt.store.meta(&key)?;
    ensure!(
        saved.is_null() || saved["repository"] == repo,
        "Publication repository changed."
    );
    let value = serde_json::to_value(draft)?;
    let checksum = digest(&value);
    if saved["source_digest"] == draft.source_digest && saved["needs_merge"] != true {
        ensure!(
            saved["checksum"] == checksum,
            "Publication uncertain: reconcile the original draft before resubmission."
        );
        return Ok(());
    }
    let raw = value.to_string();
    ensure!(
        crate::redact(&raw) == raw,
        "Redaction check failed for workflow draft."
    );
    let source = rt
        .store
        .read(|db| super::context::source(db, &db.get(&task.id)?))?;
    ensure!(
        source.digest == draft.source_digest,
        "Editor source changed before staging."
    );
    rt.store.set_meta(&key, &json!({
        "event_id":source.event_id,"event_digest":source.event_digest,
        "repository": repo, "draft": value, "checksum": checksum, "source_digest":draft.source_digest,
        "baseline":saved["main"]["digest"].as_str().or(saved["baseline"].as_str()),
        "previous_intent":saved["intent"], "comments":{}, "complete":false,
    }))
}

fn update(
    rt: &Runtime,
    draft: &PublicationSubmission,
    apply: impl FnOnce(&mut Value) -> Result<()>,
) -> Result<()> {
    let key = key(&draft.task_id, draft.target);
    rt.store.write(|db| {
        let mut journal = db.meta(&key)?;
        ensure!(
            journal["source_digest"] == draft.source_digest,
            "Editor draft superseded."
        );
        apply(&mut journal)?;
        db.set_meta(&key, &journal)
    })
}

pub(super) fn intent(rt: &Runtime, draft: &PublicationSubmission, body: &str) -> Result<()> {
    update(rt, draft, |journal| {
        journal["intent"] = json!(main_digest(&draft.title, body));
        Ok(())
    })
}

pub(super) fn issued(rt: &Runtime, draft: &PublicationSubmission) -> Result<bool> {
    let journal = rt.store.meta(&key(&draft.task_id, draft.target))?;
    Ok(journal["source_digest"] == draft.source_digest
        && journal["intent"] == main_digest(&draft.title, &draft.body))
}

pub(super) fn check_main(rt: &Runtime, draft: &PublicationSubmission, node: &Value) -> Result<()> {
    let journal = rt.store.meta(&key(&draft.task_id, draft.target))?;
    let observed = main_digest(
        crate::string(node, "title")?,
        node["body"].as_str().unwrap_or_default(),
    );
    if journal["main"]["digest"] == observed
        || journal["baseline"] == observed
        || journal["intent"] == observed
        || journal["previous_intent"] == observed
        || rt.store.meta(&format!(
            "editor_observed:{}:{}",
            draft.task_id, draft.source_digest
        ))? == observed
    {
        return Ok(());
    }
    update(rt, draft, |journal| {
        journal["needs_merge"] = json!(true);
        Ok(())
    })?;
    anyhow::bail!(
        "Remote post changed outside the editor. Read and merge the current post before writing."
    )
}

pub(super) fn needs_merge(rt: &Runtime, draft: &PublicationSubmission) -> Result<bool> {
    Ok(rt.store.meta(&key(&draft.task_id, draft.target))?["needs_merge"] == true)
}

/// A previously confirmed comment disappearing is a human change or an
/// incomplete read. Neither authorizes the editor to recreate it.
pub(super) fn require_unconfirmed(
    rt: &Runtime,
    draft: &PublicationSubmission,
    comment: &EditorComment,
) -> Result<()> {
    let journal = rt.store.meta(&key(&draft.task_id, draft.target))?;
    ensure!(
        journal["comments"].get(comment.key()).is_none(),
        "Publication uncertain: a previously confirmed comment is missing."
    );
    Ok(())
}

/// A linked, human-authored post must first have been read by this editor.
pub(super) fn observed(rt: &Runtime, task: &Task, source: &str, node: &Value) -> Result<()> {
    let observed = main_digest(
        crate::string(node, "title")?,
        node["body"].as_str().unwrap_or_default(),
    );
    rt.store.set_meta(
        &format!("editor_observed:{}:{source}", task.id),
        &json!(observed),
    )
}

pub(super) fn main_receipt(
    rt: &Runtime,
    draft: &PublicationSubmission,
    id: &str,
    body: &str,
) -> Result<()> {
    update(rt, draft, |journal| {
        journal["main"] =
            json!({"id":id,"digest":main_digest(&draft.title, body),"verified_at":now()});
        Ok(())
    })
}

pub(super) fn comment_receipt(
    rt: &Runtime,
    draft: &PublicationSubmission,
    comment: &EditorComment,
    id: &str,
) -> Result<()> {
    update(rt, draft, |journal| {
        let entry = &mut journal["comments"][comment.key()];
        ensure!(
            entry.is_null() || entry["id"] == id,
            "Comment identity changed."
        );
        *entry = json!({"id":id,"digest":digest(&json!(comment)),"verified_at":now()});
        Ok(())
    })
}

/// Commit the cursor in the same transaction as the verified publication.
pub(super) fn complete(
    db: &Db<'_>,
    task: &Task,
    draft: &PublicationSubmission,
    publication: &Publication,
    source: &super::context::Source,
) -> Result<()> {
    let key = key(&task.id, draft.target);
    let mut journal = db.meta(&key)?;
    ensure!(
        journal["source_digest"] == source.digest
            && journal["main"]["digest"] == main_digest(&draft.title, &draft.body)
            && journal["main"]["id"]
                == publication
                    .remote_id
                    .as_deref()
                    .context("Missing remote id.")?,
        "Missing verified main post receipt."
    );
    for comment in &draft.comments {
        ensure!(
            journal["comments"][comment.key()]["digest"] == digest(&json!(comment)),
            "Missing verified comment receipt."
        );
    }
    let progress = json!({"revision":task.revision, "event_id":source.event_id, "source_digest":source.digest,
        "base_digest":source.base_digest, "source_version":draft.version, "publication_digest":publication.publication_digest,
        "main":journal["main"], "comments":journal["comments"]});
    db.set_meta(&format!("editor_receipt:{}", publication.id), &progress)?;
    db.set_meta(
        &format!("editor_progress:{}:{}", task.id, draft.target.as_str()),
        &progress,
    )?;
    journal["complete"] = json!(true);
    journal["draft"] = Value::Null;
    db.set_meta(&key, &journal)
}
