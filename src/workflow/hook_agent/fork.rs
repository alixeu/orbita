//! A filtered Pi branch. Pi's RPC fork switches the active parent and copies
//! its whole history. Keep the parent's file untouched and seed a new JSONL
//! with only the host's frozen trigger projection, never raw transcript entries.
use super::*;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

pub(crate) fn parent(rt: &Runtime, task: &Task, run: &str, context: &Value) -> Result<PathBuf> {
    let source = string(context, "session_id")?;
    let record: Value = if context["workflow_hook_event"] == "after_workflow" {
        ensure!(
            task.phase == "done" && task.parent_id.is_none(),
            "Invalid workflow ending"
        );
        let session = lifecycle::ending_session(rt, task)?;
        ensure!(
            session["session_id"] == source,
            "Wrong workflow ending session"
        );
        session
    } else {
        rt.store.read(|db| {
            Ok(db.scalar(
                "SELECT data FROM events WHERE task_id=?1 AND revision=?2 AND kind='pi_session'
                AND data->>'session_id'=?3 AND run_id=?4 ORDER BY id DESC LIMIT 1",
                (&task.id, task.revision, source, run),
            )?)
        })?
    };
    ensure!(
        record["workflow_role"] == string(context, "workflow_role")?,
        "Wrong agent hook source role"
    );
    rt.store
        .pi_session_path(&record)
        .context("Missing recorded agent hook source session")
}

pub(crate) fn freeze(
    rt: &Runtime,
    task: &Task,
    run: &str,
    context: &Value,
    file: &Path,
    question: &str,
) -> Result<Value> {
    ensure!(
        !question.trim().is_empty() && question.len() <= 65536,
        "Invalid agent hook question"
    );
    let parent = parent(rt, task, run, context)?;
    ensure!(parent == file, "Unexpected agent hook source file");
    let copy = crate::workflow::sample::snapshot(file)?;
    let mut lines = BufReader::new(copy).lines();
    let header: Value = serde_json::from_str(&lines.next().context("Missing source session")??)?;
    ensure!(
        header["id"] == context["session_id"],
        "Wrong agent hook source identity"
    );
    let mut leaf = Value::Null;
    for line in lines {
        let entry: Value = serde_json::from_str(&line?)?;
        leaf = entry["id"].clone();
    }
    let projection = json!({"source_session":header["id"],"source_entry":leaf,
        "event":context["workflow_hook_event"],"role":context["workflow_role"],
        "tool":context["tool"],"call_id":context["tool_call_id"],"source":context["candidate"],
        "version":context["version"],"evidence_digest":context["evidence_digest"]});
    Ok(json!({"question":question,"context":projection}))
}
