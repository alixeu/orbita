//! Editor subtask delegation and result collection.
//!
//! Only the root editor (`parent_id IS NULL`) may publish to GitHub. Delegated
//! workers extract findings from large source bundles or author focused visual
//! drafts, returning structured `SubtaskResult` payloads.

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::contract::SubtaskResult;
use crate::Runtime;
use crate::store::{EditorJob, EditorJobStatus};

/// Persist the structured result produced by a delegated editor worker.
pub(crate) fn complete_subtask(
    rt: &Runtime,
    job_id: &str,
    session_id: Option<&str>,
    result: &SubtaskResult,
) -> Result<EditorJob> {
    let serialized = serde_json::to_string(result)?;
    rt.store.write(|db| {
        db.set_editor_job_status(
            job_id,
            EditorJobStatus::Published,
            session_id,
            Some(&serialized),
            None,
            None,
        )
    })
}

/// Collect status and results for all delegated subtasks of `parent_job_id`.
pub(crate) fn collect_subtasks(rt: &Runtime, parent_job_id: &str) -> Result<Value> {
    let subtasks = rt.store.read(|db| db.list_editor_subtasks(parent_job_id))?;
    let mut completed = Vec::new();
    let mut pending = Vec::new();
    let mut failed = Vec::new();
    for job in &subtasks {
        match job.status {
            EditorJobStatus::Published | EditorJobStatus::Notified => {
                let result: Value = job
                    .result_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or(Value::Null);
                completed.push(json!({
                    "id": job.id,
                    "role": job.role,
                    "brief": job.brief,
                    "result": result,
                }));
            }
            EditorJobStatus::Failed | EditorJobStatus::Superseded => {
                failed.push(json!({
                    "id": job.id,
                    "role": job.role,
                    "status": job.status.as_str(),
                    "brief": job.brief,
                    "error": job.last_error,
                }));
            }
            _ => {
                pending.push(json!({
                    "id": job.id,
                    "role": job.role,
                    "status": job.status.as_str(),
                    "brief": job.brief,
                }));
            }
        }
    }
    Ok(json!({
        "total": subtasks.len(),
        "completed_count": completed.len(),
        "pending_count": pending.len(),
        "failed_count": failed.len(),
        "completed": completed,
        "pending": pending,
        "failed": failed,
    }))
}

/// Mark a delegated subtask as failed with a safe redacted diagnostic.
pub(crate) fn fail_subtask(rt: &Runtime, job_id: &str, error: &str) -> Result<EditorJob> {
    rt.store
        .write(|db| {
            db.set_editor_job_status(
                job_id,
                EditorJobStatus::Failed,
                None,
                None,
                None,
                Some(error),
            )
        })
        .context("Failed to mark delegated editor subtask as failed.")
}
