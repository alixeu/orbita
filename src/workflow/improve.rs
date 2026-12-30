//! Compare a proposed definition with one real boundary. Only the configuration
//! file can be changed here. Matching never dispatches handlers or writes receipts.

use std::{collections::BTreeSet, fs, io::Write, os::unix::fs::MetadataExt, path::Path};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use crate::{Runtime, store::Task, string};

use super::{config, hooks, task_definition, validate_delivery};

mod recording;
#[cfg(test)]
mod tests;

/// With no explicit event, use the latest recorded hook for this task. The
/// snapshot is the only persistent baseline, including any expanded prompts.
pub fn improve(
    rt: &Runtime,
    task: &Task,
    path: &Path,
    proposal: &Path,
    event_id: Option<i64>,
    apply: bool,
) -> Result<Value> {
    let original = task_definition(task)?;
    let current_text = read(path)?;
    let current = config::load_text(path, &current_text)?;
    let baseline_matches = current["definition"] == *original;
    ensure!(
        !apply || baseline_matches,
        "Workflow {} has changed since task {}. Compare again against a task with the current snapshot before applying.",
        path.display(),
        task.id
    );

    let text = read(proposal)?;
    let next = config::load_text(proposal, &text)?;
    validate_delivery(&next["definition"], task.mode, &rt.settings)?;
    // An otherwise valid proposal may resolve different prompts at its new
    // location or use YAML syntax in a file that must load as JSON.
    ensure!(
        config::load_text(path, &text)? == next,
        "Proposal resolves differently at {}. Check relative role and sample prompt paths.",
        path.display()
    );

    let (source, evidence) = history(rt, task, event_id)?;
    let replay = replay(rt, &source, original, &next["definition"]).map_err(|error| {
        anyhow::anyhow!(
            "Cannot replay workflow_hook event {}: {error:#}",
            source["id"]
        )
    })?;
    let mut changes = Vec::new();
    diff(
        "",
        &current["definition"],
        &next["definition"],
        &mut changes,
    );
    let original_digest = &task.data["agent_workflow"]["digest"];
    let report = json!({
        "applied":apply, "path":path, "proposal":proposal,
        "source":source, "evidence":evidence, "original_digest":original_digest,
        "current_digest":current["digest"], "proposal_digest":next["digest"],
        "baseline_matches":baseline_matches, "changes":changes, "replay":replay,
    });
    if apply {
        commit(path, &current_text, &current, proposal, &text, &next)?;
    }
    Ok(report)
}

// A result, suggestion or feedback can be saved before or after dispatch
// writes its receipt. Join by the hook key, never by the nearest timestamp.
fn history(rt: &Runtime, task: &Task, id: Option<i64>) -> Result<(Value, Option<Value>)> {
    rt.store.read(|db| {
        let kind = id.is_none().then_some("workflow_hook");
        let selected = db
            .events(Some(&task.id), 1, id, kind)?
            .pop()
            .with_context(|| match id {
                Some(id) => format!("Event {id} does not belong to task {}", task.id),
                None => format!("Task {} has no workflow_hook event to replay", task.id),
            })?;
        match selected["kind"].as_str() {
            Some("workflow_hook") => return Ok((selected, None)),
            Some(
                "workflow_hook_result"
                | "workflow_suggestion"
                | "workflow_hook_feedback"
                | "workflow_engine_handoff",
            ) => {}
            _ => bail!(
                "Event {} has no workflow hook input. Choose a workflow_hook event for task {}.",
                selected["id"],
                task.id
            ),
        }
        let key = string(&selected["data"], "key")?;
        let hook = db
            .scalar::<i64>(
                "SELECT id FROM events WHERE task_id=? AND revision=? AND kind='workflow_hook'
             AND json_extract(data,'$.key')=? ORDER BY id DESC LIMIT 1",
                params![task.id, selected["revision"], key],
            )
            .optional()?
            .with_context(|| format!("Missing workflow_hook for event {}", selected["id"]))?;
        let source = db
            .events(Some(&task.id), 1, Some(hook), Some("workflow_hook"))?
            .pop()
            .context("Missing workflow hook event")?;
        Ok((source, Some(selected)))
    })
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("Reading workflow {}", path.display()))
}

fn replay(rt: &Runtime, source: &Value, original: &Value, next: &Value) -> Result<Value> {
    let data = &source["data"];
    // `role` may be translated to a public profile name by the event reader.
    let role = if data.get("workflow_role").is_some() {
        string(data, "workflow_role")?
    } else {
        string(data, "role")?
    };
    let event = string(data, "event")?;
    let status = string(data, "status")?;
    let tool = match &data["tool"] {
        Value::Null => None,
        _ => Some(string(data, "tool")?),
    };
    let target = data["target"].as_str();
    let context = match tool {
        Some(name) => recording::context(rt, source, role, event, name, [original, next])?,
        None => Value::Null,
    };
    let preview = |definition| {
        hooks::preview_with_context(definition, role, event, tool, target, status, &context)
    };
    let before = preview(original)?;
    let after = if next["roles"].get(role).is_none()
        || (matches!(event, "before_workflow" | "after_workflow") && next["entry"] != role)
    {
        // Do not silently move a historical event to a newly introduced role.
        json!({"role":role,"event":event,"tool":tool,"status":status,"path":before["path"],
            "matched":false,"steps":[],"reason":"Original role no longer owns this event scope"})
    } else {
        preview(next)?
    };
    Ok(json!({"changed":before != after, "before":before, "after":after}))
}

fn diff(path: &str, before: &Value, after: &Value, changes: &mut Vec<Value>) {
    if before == after {
        return;
    }
    // Definitions have fixed field types and no nulls. Walk added and removed
    // subtrees too, so a new hook reports its target, tool and async setting.
    let fields: BTreeSet<_> = [before, after]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(|map| map.keys())
        .collect();
    let count = [before, after]
        .into_iter()
        .filter_map(Value::as_array)
        .map(Vec::len)
        .max()
        .unwrap_or(0);
    if !fields.is_empty() {
        for key in fields {
            let field = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            diff(&field, &before[key], &after[key], changes);
        }
    } else if count > 0 {
        for i in 0..count {
            diff(&format!("{path}[{i}]"), &before[i], &after[i], changes);
        }
    } else {
        changes.push(json!({"path":path, "before":before, "after":after}));
    }
}

fn commit(
    path: &Path,
    current_text: &str,
    current: &Value,
    proposal: &Path,
    text: &str,
    next: &Value,
) -> Result<()> {
    // Lock the existing file, then verify that the same inode is still named
    // by the path. A competing adoption may have replaced it while we waited.
    let file = fs::File::open(path)?;
    file.lock()?;
    let meta = file.metadata()?;
    let mut tmp = NamedTempFile::new_in(path.parent().context("Missing workflow directory")?)?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().set_permissions(meta.permissions())?;
    tmp.as_file().sync_all()?;
    ensure!(
        read(proposal)? == text
            && config::load_text(proposal, text)? == *next
            && config::load_text(path, text)? == *next,
        "Workflow proposal or referenced prompt has changed. Compare again before applying."
    );
    let live = fs::symlink_metadata(path)?;
    ensure!(
        live.is_file()
            && (live.dev(), live.ino()) == (meta.dev(), meta.ino())
            && config::load_text(path, current_text)? == *current
            && read(path)? == current_text,
        "Workflow {} has changed or is a symbolic link. Compare the original file again before applying.",
        path.display()
    );
    tmp.persist(path)?;
    Ok(())
}
