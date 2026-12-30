use super::{FIELDS, field};
use crate::string;
use anyhow::{Result, ensure};
use serde_json::{Value, json};

// Resolve against a scratch copy. Nothing is installed if any edit, including
// the last one, is stale, ambiguous or mixed with another business operation.
pub(super) fn apply(actions: &mut Vec<Value>, previous: Option<&Value>) -> Result<Value> {
    resolve_with_paths(actions, previous, true, None)
}

// A live preview may be incomplete. Only settlement enforces the final repair receipt.
pub(super) fn resolve_with_paths(
    actions: &mut Vec<Value>,
    previous: Option<&Value>,
    final_check: bool,
    explicit_paths: Option<&[String]>,
) -> Result<Value> {
    let Some(base) = previous.filter(|_| {
        (!actions.is_empty() || !final_check)
            && actions.iter().all(|a| {
                a["name"] == "request_review" || a["name"].as_str().and_then(field).is_some()
            })
    }) else {
        return Ok(Value::Null);
    };
    ensure!(
        !final_check
            || actions
                .last()
                .is_some_and(|action| action["name"] == "request_review"),
        "Call request_review again after fixing."
    );
    let derived_paths: Option<Vec<String>> = explicit_paths
        .filter(|p| !p.is_empty())
        .map(|p| p.to_vec())
        .or_else(|| {
            actions
                .iter()
                .find(|op| op["name"] == "request_review")
                .and_then(|op| op["args"]["paths"].as_array())
                .filter(|arr| !arr.is_empty())
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
        });
    let mut next = Vec::new();
    let mut changes = Vec::new();
    let mut repaired = Vec::new();
    for &(source, key) in FIELDS {
        for item in crate::array_items(&base["content"][key]) {
            if source == "document"
                && let Some(paths) = derived_paths.as_deref()
                && !paths
                    .iter()
                    .any(|p| item["path"].as_str() == Some(p.as_str()))
            {
                repaired.push(source);
                continue;
            }
            next.push(json!({"name":source,"args":item}));
        }
    }
    for (i, op) in actions.iter().enumerate() {
        let name = string(op, "name")?;
        let args = &op["args"];
        if name == "request_review" {
            ensure!(
                i + 1 == actions.len(),
                "Request review only once after all fixes are complete."
            );
            next.push(op.clone());
            repaired.push(name);
            continue;
        }
        if name == "document"
            && let Some(file) = next
                .iter_mut()
                .find(|a| a["name"] == name && a["args"]["path"] == args["path"])
        {
            if file["args"] != *args {
                *file = op.clone();
                changes.push(op.clone());
                repaired.push(name);
            }
            continue;
        }
        if next.contains(op) {
            continue;
        }
        changes.push(op.clone());
        next.push(op.clone());
        repaired.push(name);
    }
    if final_check {
        ensure!(
            (base["checked"] == true && actions.iter().any(|a| a["name"] == "document"))
                || base["dispatch"] == true
                || base["receipt_only"] == true
                || super::content(&next) != base["content"]
                || base["failed_operations"] == json!(["request_review"]),
            "The previous candidate draft is incomplete; fix the missing items first. Retry unchanged only when a read receipt was missing."
        );
        for failed in crate::array_items(&base["failed_operations"]) {
            ensure!(
                repaired.iter().any(|name| failed == *name),
                "Previous {failed} did not complete; fix it first."
            );
        }
    }
    *actions = next;
    Ok(json!(changes))
}
