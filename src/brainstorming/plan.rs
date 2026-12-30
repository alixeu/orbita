//! Read-only checklist for the operator, shared researchers and reviewer.
//! Current progress lives exclusively in versioned todo_list_updated events.

use crate::store::{Db, Task};
use anyhow::Result;

pub(crate) fn checklist(db: &Db<'_>, task: &Task) -> Result<Option<String>> {
    let Some(items) = db.latest_todo_list(task)? else {
        // Previously saved free-form plans have no reliable per-item status.
        return Ok(
            crate::nonempty_text(&task.data["brainstorm_plan"]["checklist"]).map(str::to_owned),
        );
    };
    let lines = crate::array_items(&items)
        .map(|item| {
            let mark = match item["status"].as_str() {
                Some("completed") => "x",
                Some("in_progress") => "in_progress",
                _ => " ",
            };
            format!("- [{mark}] {}", item["text"].as_str().unwrap_or_default())
        })
        .collect::<Vec<_>>();
    Ok(Some(lines.join("\n")))
}
