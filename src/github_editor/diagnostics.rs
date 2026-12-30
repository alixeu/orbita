//! Read-only interpretation of GitHub Editor attempts.
use anyhow::Result;
use serde_json::{Value, json};

use super::context;
use crate::redact;
use crate::store::{Db, EditorJob, Task};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionStop {
    pub termination: &'static str,
    pub validation: &'static str,
    pub remote_action: &'static str,
    pub observed: Option<&'static str>,
}

pub(crate) fn classify_session(
    turn_ok: bool,
    is_root: bool,
    submit_called: bool,
    published: bool,
    subtask_done: bool,
    validation: &'static str,
    remote_action: &'static str,
) -> SessionStop {
    if published {
        return SessionStop {
            termination: "submitted",
            validation: if validation == "failed" {
                "failed"
            } else {
                "passed"
            },
            remote_action: "confirmed",
            observed: Some("submitted"),
        };
    }
    if !is_root && subtask_done {
        return SessionStop {
            termination: "submitted",
            validation: "not_run",
            remote_action: "none",
            observed: Some("submitted"),
        };
    }
    if !turn_ok {
        return SessionStop {
            termination: if remote_action == "uncertain" {
                "remote_uncertain"
            } else {
                "unknown"
            },
            validation,
            remote_action,
            observed: (remote_action == "uncertain").then_some("remote_lookup_incomplete"),
        };
    }
    if !is_root {
        return SessionStop {
            termination: "worker_missing_result",
            validation: "not_run",
            remote_action: "none",
            observed: Some("worker_missing_result"),
        };
    }
    if !submit_called {
        return SessionStop {
            termination: "missing_submit_publication",
            validation: "not_run",
            remote_action: "none",
            observed: Some("missing_submit_publication"),
        };
    }
    if validation == "failed" {
        return SessionStop {
            termination: "validation_failed",
            validation: "failed",
            remote_action,
            observed: Some("validation_error"),
        };
    }
    if remote_action == "uncertain" {
        return SessionStop {
            termination: "remote_uncertain",
            validation,
            remote_action: "uncertain",
            observed: Some("remote_lookup_incomplete"),
        };
    }
    SessionStop {
        termination: "unknown",
        validation,
        remote_action,
        observed: None,
    }
}

pub(crate) fn is_validation_message(message: &str) -> bool {
    const MARKERS: &[&str] = &[
        "Redaction check failed",
        "Stale submission",
        "does not match",
        "must not",
        "exceeds maximum",
        "Invalid asset",
        "Duplicate",
        "Missing publication",
        "Missing telegram_summary",
        "Submit the current source version",
        "Publication target does not match",
        "Discussion exceeds",
    ];
    MARKERS.iter().any(|marker| message.contains(marker))
}

pub(crate) fn is_uncertain_message(message: &str) -> bool {
    message.contains(super::remote::UNCERTAIN_PREFIX)
}

/// Publication facts for the current source digest only.
/// Approval, merge, and project-file writes are intentionally absent.
pub(crate) fn delivery_facts(db: &Db<'_>, task: &Task) -> Result<Value> {
    let version = context::current_source_version(task);
    let source = context::source(db, task)?;
    let digest = source.digest;
    let target = context::recommended_target(task).as_str();
    let current = db
        .verified_publication_exact(&task.id, target, version, &digest)?
        .map(|publication| {
            json!({
                "source_version": publication.source_version,
                "source_digest": redact(&publication.source_digest),
                "publication_digest": redact(&publication.publication_digest),
                "remote_url": redact(&publication.remote_url),
                "remote_id": publication.remote_id.as_deref().map(redact),
                "verified_at": publication.verified_at,
                "target_type": publication.target_type,
            })
        });
    let history: Vec<Value> = db
        .list_publications(&task.id)?
        .into_iter()
        .filter(|publication| {
            publication.target_type != target
                || publication.source_version != version
                || publication.source_digest != digest
                || publication.verified_at.is_none()
        })
        .map(|publication| {
            json!({
                "source_version": publication.source_version,
                "source_digest": redact(&publication.source_digest),
                "publication_digest": redact(&publication.publication_digest),
                "remote_url": redact(&publication.remote_url),
                "verified_at": publication.verified_at,
                "target_type": publication.target_type,
                "current": false,
            })
        })
        .collect();
    let mut attempts = Vec::new();
    for job in db.list_editor_jobs(Some(&task.id), 50)? {
        if job.parent_id.is_some() {
            continue;
        }
        attempts.push(attempt_view(&job)?);
    }
    Ok(json!({
        "schema": "github_editor_delivery/1",
        "source_version": version,
        "source_digest": redact(&digest),
        "target": target,
        "event_id": source.event_id,
        "confirmed_event_id": db.editor_confirmed_event(task)?,
        "base_digest": redact(&source.base_digest),
        "current_verified": current,
        "history": history,
        "does_not_imply": ["approval", "merge", "project_file_write"],
        "attempts": attempts,
    }))
}

fn attempt_view(job: &EditorJob) -> Result<Value> {
    let mut stored = job.diagnostic()?;
    let attempts = stored["attempts"]
        .as_array_mut()
        .expect("validated editor attempts");
    for attempt in attempts {
        redact_attempt(attempt);
    }
    Ok(json!({
        "job_id": job.id,
        "role": redact(&job.role),
        "status": job.status.as_str(),
        "source_version": job.source_version,
        "source_digest": job.source_digest.as_deref().map(redact),
        "attempts": stored["attempts"],
        "supersession": stored.get("supersession").filter(|value| !value.is_null()).cloned().map(redact_supersession),
    }))
}

fn redact_attempt(attempt: &mut Value) {
    for key in [
        "role",
        "termination",
        "validation",
        "remote_action",
        "observed",
    ] {
        if let Some(text) = attempt[key].as_str() {
            attempt[key] = json!(redact(text));
        }
    }
    attempt["cause"] = json!("unknown");
    if let Some(tools) = attempt["tool_sequence"].as_array() {
        attempt["tool_sequence"] = json!(
            tools
                .iter()
                .filter_map(|tool| tool.as_str().map(redact))
                .collect::<Vec<_>>()
        );
    }
}

fn redact_supersession(mut value: Value) -> Value {
    if let Some(text) = value["by_digest"].as_str() {
        value["by_digest"] = json!(redact(text));
    }
    value["cause"] = json!("unknown");
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{EditorJobStatus, EditorTarget, NewEditorJob};
    use serde_json::json;

    #[test]
    fn facts_keep_only_the_current_digest_and_never_imply_approval() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_local(
                &json!({
                    "title": "Editor facts",
                    "objective": "Keep publication separate from approval.",
                    "constraints": "Do not merge.",
                    "acceptance_criteria": "Current digest only."
                }),
                json!({"review": {"verdict": "pass"}, "merge_commit": "abc"}),
            )?;
            let digest = context::source(db, &task)?.digest;
            let version = context::current_source_version(&task);
            db.upsert_publication(&crate::store::NewPublication {
                task_id: task.id.clone(),
                repository: "acme/repo".into(),
                target_type: "issue".into(),
                remote_id: Some("I1".into()),
                remote_number: Some(3),
                remote_url: "https://github.com/acme/repo/issues/3".into(),
                source_version: version - 1,
                source_digest: "older-digest".into(),
                publication_digest: "pub-old".into(),
                title: "Old".into(),
                telegram_summary: "old".into(),
                review_verdict: Some("approve".into()),
                assets_json: "[]".into(),
                verified_at: Some(10),
            })?;
            db.upsert_publication(&crate::store::NewPublication {
                task_id: task.id.clone(),
                repository: "acme/repo".into(),
                target_type: "issue".into(),
                remote_id: Some("I1".into()),
                remote_number: Some(3),
                remote_url: "https://github.com/acme/repo/issues/3".into(),
                source_version: version,
                source_digest: digest.clone(),
                publication_digest: "pub-new".into(),
                title: "Current".into(),
                telegram_summary: "current".into(),
                review_verdict: Some("approve".into()),
                assets_json: "[]".into(),
                verified_at: Some(20),
            })?;
            let job = db.enqueue_editor_job(&NewEditorJob {
                task_id: task.id.clone(),
                parent_id: None,
                depth: 0,
                event_type: "review_completed".into(),
                target_type: EditorTarget::Issue,
                source_version: version,
                source_digest: Some(digest.clone()),
                generation: task.generation,
                priority: 1,
                brief: Some("do not show this brief".into()),
            })?;
            db.set_editor_job_status(
                &job.id,
                EditorJobStatus::Failed,
                None,
                None,
                None,
                Some("GitHub Editor session ended without calling submit_publication. Authorization: Bearer tokenvalue"),
            )?;
            let task = db.get(&task.id)?;
            assert_eq!(delivery_facts(db, &task)?["attempts"][0]["attempts"], json!([]));
            db.append_editor_attempt(&job.id, &crate::store::EditorAttemptNote {
                n: 1, role: &job.role, termination: "missing_submit_publication",
                validation: "not_run", tool_sequence: &[], remote_action: "none",
                observed: Some("missing_submit_publication"),
            })?;
            let facts = delivery_facts(db, &task)?;
            assert_eq!(facts["schema"], "github_editor_delivery/1");
            assert_eq!(facts["current_verified"]["publication_digest"], "pub-new");
            assert_eq!(facts["current_verified"]["source_digest"], digest);
            assert_eq!(facts["history"][0]["source_digest"], "older-digest");
            assert_eq!(facts["history"][0]["current"], false);
            assert_eq!(
                facts["does_not_imply"],
                json!(["approval", "merge", "project_file_write"])
            );
            assert!(facts.get("approved").is_none());
            assert!(facts.get("merged").is_none());
            assert_eq!(
                facts["attempts"][0]["attempts"][0]["termination"],
                "missing_submit_publication"
            );
            assert_eq!(facts["attempts"][0]["attempts"][0]["cause"], "unknown");
            let rendered = facts.to_string();
            assert!(!rendered.contains("do not show this brief"));
            assert!(!rendered.contains("tokenvalue"));
            assert!(!rendered.contains("Bearer"));
            db.execute("UPDATE github_editor_jobs SET result_json='{' WHERE id=?", [&job.id])?;
            assert!(delivery_facts(db, &task).is_err());
            Ok(())
        })
    }
}
