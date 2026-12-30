//! Preserve attempt provenance separately from completed independent judgments.
use super::*;
use std::collections::BTreeSet;

pub(super) fn snapshot(db: &Db<'_>, task: &Task) -> Result<Value> {
    if !task.mode.is_development() {
        return Ok(Value::Null);
    }
    let events: Vec<Value> = db.column(
        "SELECT json_set(data,'$.event_id',id,'$.kind',kind,'$.run_id',run_id)
         FROM events WHERE task_id=?1 AND revision=?2 AND
         (kind IN ('development_review_started','development_review_direction','development_review_call')
          OR (kind='pi_session' AND (json_extract(data,'$.role')='review'
            OR json_extract(data,'$.role_id') LIKE 'review:%' OR json_extract(data,'$.phase')='review'))
          OR json_type(data,'$.review.directions')='array') ORDER BY id",
        params![task.id, task.revision])?;
    let mut sessions = BTreeSet::new();
    let mut starts = Vec::new();
    let mut calls = Vec::new();
    let mut directions = Vec::new();
    let mut prior = Vec::new();
    for event in &events {
        match event["kind"].as_str() {
            Some("development_review_started") => starts.push(event),
            Some("development_review_call") => calls.push(event),
            Some("development_review_direction") => directions.push(event),
            Some("pi_session") => (),
            _ => {
                prior.push(event);
                continue;
            }
        }
        if let Some(id) =
            nonempty_text(&event["session_id"]).or_else(|| nonempty_text(&event["session"]))
        {
            sessions.insert(id);
        }
    }
    let review = &task.data["review"];
    let bound = review["head"].is_string()
        && review["head"] == task.data["candidate"]
        && review["revision"] == task.revision;
    let current = if bound { review } else { &Value::Null };
    let active = if current["directions"].is_array() {
        crate::array_items(&current["directions"]).collect::<Vec<_>>()
    } else {
        directions
            .iter()
            .copied()
            .filter(|row| row["head"].is_string() && row["head"] == task.data["candidate"])
            .collect()
    };
    for row in &active {
        if let Some(session) = nonempty_text(&row["session"]) {
            sessions.insert(session);
        }
    }
    Ok(
        json!({"revision":task.revision,"head":task.data["candidate"],"settled":current["directions"].is_array(),
        "goals":current["goals"],"history":current["history"],"directions":active,"direction_events":directions,
        "starts":starts,"calls":calls,"previous_rounds":prior,"sessions":sessions,
        "attempt_count":starts.len(),"session_count":sessions.len(),"call_count":calls.len(),
        "judgment_count":directions.len()}),
    )
}

pub(super) fn append(lines: &mut Vec<String>, snapshot: &Value) {
    if !snapshot.is_object()
        || (snapshot["attempt_count"] == 0
            && snapshot["session_count"] == 0
            && snapshot["call_count"] == 0
            && snapshot["judgment_count"] == 0)
    {
        return;
    }
    lines.push(format!("Development review · revision {} · {} attempts · {} distinct sessions · {} calls · {} judgments",
        snapshot["revision"],snapshot["attempt_count"],snapshot["session_count"],snapshot["call_count"],snapshot["judgment_count"]));
    for start in crate::array_items(&snapshot["starts"]) {
        if !crate::array_items(&snapshot["direction_events"])
            .any(|row| row["attempt_event"] == start["event_id"])
        {
            lines.push(format!(
                "#{} {} · no recorded judgment · {}",
                start["event_id"],
                start["direction"].as_str().unwrap_or("whole"),
                start["head"].as_str().unwrap_or("?")
            ));
        }
    }
    let rows = if snapshot["direction_events"]
        .as_array()
        .is_some_and(|v| !v.is_empty())
    {
        &snapshot["direction_events"]
    } else {
        &snapshot["directions"]
    };
    for row in crate::array_items(rows) {
        lines.push(format!(
            "{} · {} · {} · session {} · {} · {}",
            row["direction"].as_str().unwrap_or("whole"),
            row["verdict"].as_str().unwrap_or("unknown"),
            row["head"].as_str().unwrap_or("?"),
            row["session"].as_str().unwrap_or("?"),
            row["model"].as_str().unwrap_or("?"),
            row["summary"].as_str().unwrap_or("")
        ));
        for field in ["acceptance", "findings", "dispositions"] {
            for entry in crate::array_items(&row[field]) {
                lines.push(format!("  {field} · {entry}"));
            }
        }
    }
    for row in crate::array_items(&snapshot["history"]) {
        lines.push(format!("Prior finding · {row}"));
    }
}
