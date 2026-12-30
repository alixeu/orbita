//! Read-only, bounded presentation of task output. Only public result fields
//! cross this boundary. Session recordings, raw check output and the workflow
//! snapshot belong to other views.
use anyhow::Result;
use serde_json::{Value, json};

use crate::store::{Db, Task};
use crate::{Runtime, brainstorming, pi::sessions::display_text};

mod commits;
mod documents;
#[cfg(test)]
mod tests;

const MAX_VERSIONS: usize = 16;
const BODY_LIMIT: usize = 32_000;

fn text(value: &str, limit: usize) -> String {
    // Redact entire credentials before a display limit can split one in two.
    let mut clean = display_text(value);
    if let Some((end, _)) = clean.char_indices().nth(limit) {
        clean.truncate(end);
        clean.push('…');
    }
    clean
}

fn version(number: i64, title: &str, summary: &str, body: &str) -> Value {
    json!({"version":number,"title":text(title,120),"summary":text(summary,400),
        "body":text(body,BODY_LIMIT)})
}

/// Public draft text for the review page. A task snapshot alone cannot
/// establish approval. Only the receipt-backed results view reports it.
pub fn review_evidence(task: &Task) -> Result<String> {
    const LIMIT: usize = 256 * 1024;
    const TRUNCATED: &str = "\n[Evidence truncated]";
    if !task.brainstorming_delivery() {
        return Ok(String::new());
    }
    let data = &task.data;
    let mut sections = Vec::new();
    if let Some(summary) = crate::nonempty_text(&data["brainstorm_review"]["summary"]) {
        sections.push(format!("Review\n{summary}"));
    }
    if data["brainstorm_documents"].is_object() || task.phase == "brainstorm_deferred" {
        sections.push(
            brainstorming::draft(task).unwrap_or_else(|_| "Saved proposal unavailable.".into()),
        );
    }
    let mut evidence = display_text(&sections.join("\n\n"));
    if evidence.len() > LIMIT {
        evidence.truncate(evidence.floor_char_boundary(LIMIT - TRUNCATED.len()));
        evidence.push_str(TRUNCATED);
    }
    Ok(evidence)
}

/// Resolve a task prefix and read results and descendant usage in one snapshot.
pub fn read(rt: &Runtime, id: &str) -> Result<Value> {
    rt.store.read(|db| {
        let task = db.get(id)?;
        read_in(rt, db, &task)
    })
}

/// Project the task loaded from this same read transaction.
pub fn read_in(rt: &Runtime, db: &Db<'_>, task: &Task) -> Result<Value> {
    let (versions, comparison) = if task.is_workflow_reply() {
        // The reply is a conversation message, never a version of a formal delivery.
        (Vec::new(), String::new())
    } else if task.brainstorming_delivery() {
        documents::read(db, task)?
    } else {
        commits::read(db, task, &rt.settings.policy)?
    };
    // Keep the family counters. Session paths, role and provider metadata
    // and individual event IDs are not needed by the results page.
    let usage = db.usage_with_subtasks(&task.id)?;
    let totals = usage.totals;
    let sessions = usage.sessions;
    Ok(
        json!({"versions":versions,"comparison":text(&comparison,8_000),
        "usage":{"totals":{
            "total":totals.total,"input":totals.input,"output":totals.output,
            "cache_read":totals.cache_read,"cache_write":totals.cache_write,
            "reported_messages":totals.reported_messages,"partial_messages":totals.partial_messages,
            "unreported_messages":totals.unreported_messages
        },"sessions":{
            "starts":sessions.starts,"physical_sessions":sessions.physical_sessions,
            "reported_starts":sessions.reported_starts,"unreported_starts":sessions.unreported_starts,
            "pending_starts":sessions.pending_starts}}}),
    )
}
