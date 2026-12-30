use std::collections::HashSet;
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};

use super::{Github, conflict, iso, marker_for, positive_id, short_issue};
use crate::settings::{digest, normalize_issue_labels};
use crate::store::Task;
use crate::{string, strings};

fn issue_markers<'a>(issue: &'a Value, binding: &Value, writer: Option<i64>) -> Vec<&'a str> {
    static MARKER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^<!-- pi-loop:([0-9]+):([0-9a-f]{32}) -->\r?$").unwrap());
    let Some(repo) = positive_id(&binding["repository_id"]) else {
        return Vec::new();
    };
    if positive_id(&issue["user"]["id"]).is_none_or(|id| Some(id) != writer)
        || !issue["pull_request"].is_null()
    {
        return Vec::new();
    }
    let repo = repo.to_string();
    MARKER
        .captures_iter(issue["body"].as_str().unwrap_or(""))
        .filter(|caps| caps[1] == repo)
        .map(|caps| caps.get(2).unwrap().as_str())
        .collect()
}

#[test]
fn issue_recovery_requires_the_configured_writer() {
    let binding = json!({"repository_id":42,"actor":1});
    let id = "1234567890abcdef1234567890abcdef";
    let issue = json!({"user":{"id":1},"body":format!("<!-- pi-loop:42:{id} -->")});
    assert!(issue_markers(&issue, &binding, None).is_empty());
    assert!(issue_markers(&issue, &binding, Some(17)).is_empty());
    assert_eq!(issue_markers(&issue, &binding, Some(1)), vec![id]);
}

fn since_param(timestamp: i64) -> String {
    form_urlencoded::byte_serialize(iso(timestamp).as_bytes()).collect()
}

impl Github<'_> {
    fn issues_since(&self, timestamp: i64) -> Result<Vec<Value>> {
        let route = format!(
            "/issues?state=all&since={}&per_page=100",
            since_param(timestamp)
        );
        let mut issues = self.list(&route, "issue")?;
        issues.retain(|issue| issue["pull_request"].is_null());
        Ok(issues)
    }

    pub(super) fn check_issue_claim(&self, task: &Task, binding: &Value) -> Result<()> {
        let number = task.issue.context("Missing Issue number.")?;
        let claims: Vec<(String, bool)> = self.rt.store.read(|db| {
            db.rows(
                "SELECT e.task_id,e.state='confirmed' AS confirmed FROM tasks t JOIN effects e ON e.key=t.id||':issue'
                 WHERE t.issue IS NULL AND (e.state='sent' OR (e.state='confirmed' AND json_extract(e.receipt,'$.number')=?))
                 ORDER BY confirmed DESC,t.created_at,t.id",
                [number],
                |row| row.try_into(),
            )
        })?;
        let issue = match claims.first() {
            None => return Ok(()),
            Some((_, true)) => Value::Null,
            Some((_, false)) => self.issue(number)?,
        };
        let markers = issue_markers(&issue, binding, self.issue_actor(binding));
        for (task_id, confirmed) in claims {
            if confirmed || markers.contains(&task_id.as_str()) {
                return conflict(format!(
                    "Issue #{number} has a creation intent for {task_id} and is linked to {}.",
                    task.id
                ));
            }
        }
        Ok(())
    }

    fn find_created_issue(&self, task: &Task, binding: &Value) -> Result<Value> {
        let mut matched = None;
        for issue in self.issues_since(task.created_at.saturating_sub(180))? {
            let markers = issue_markers(&issue, binding, self.issue_actor(binding));
            if !markers.contains(&task.id.as_str()) {
                continue;
            }
            if markers.len() != 1 {
                return conflict("The Issue contains multiple Loop task markers.");
            }
            if matched.is_some() {
                return conflict("More than one Issue matches this Loop task.");
            }
            matched = Some(
                positive_id(&issue["number"])
                    .context("GitHub returned an invalid Issue number.")?,
            );
        }
        let Some(number) = matched else {
            return Ok(Value::Null);
        };
        if self
            .rt
            .store
            .effect(&format!("{}:issue", task.id))?
            .0
            .is_none()
        {
            return conflict("An Issue matches this task without a recorded creation intent.");
        }
        Ok(json!({"number":number}))
    }

    fn verify_issue_labels(&self, labels: &[String]) -> Result<()> {
        let available = self
            .list("/labels?per_page=100", "label")?
            .iter()
            .map(|label| Ok(string(label, "name")?.to_lowercase()))
            .collect::<Result<HashSet<_>>>()?;
        let missing: Vec<_> = labels
            .iter()
            .filter(|name| !available.contains(&name.to_lowercase()))
            .map(String::as_str)
            .collect();
        ensure!(
            missing.is_empty(),
            "GitHub Issue labels missing in {}: {}.",
            self.cfg.repository,
            missing.join(", ")
        );
        Ok(())
    }

    pub(super) fn ensure_issue(&self, task: &Task, binding: &Value) -> Result<Task> {
        if task.issue.is_some() {
            self.check_issue_claim(task, binding)?;
            return Ok(task.clone());
        }
        let key = format!("{}:issue", task.id);
        let store = &self.rt.store;
        if task.phase == "cancelled" {
            self.guard_issue_log(task)?;
            let received =
                self.reconcile_creation(&key, task, || self.find_created_issue(task, binding))?;
            return self.attach_issue_receipt(task, received);
        }
        let task_labels = task
            .data
            .get("issue_labels")
            .map(strings)
            .transpose()?
            .unwrap_or_default();
        let labels = normalize_issue_labels(
            self.cfg
                .issue_labels
                .iter()
                .chain(&task_labels)
                .map(String::as_str),
        )?;
        let received = self.effect(
            &key,
            task,
            false,
            || {
                let receipt = self.find_created_issue(task, binding)?;
                if receipt.is_null() && store.effect(&key)?.0.is_none() {
                    if !labels.is_empty() {
                        self.verify_issue_labels(&labels)?;
                    }
                    if self.cfg.require_app_writes || self.rt.settings.issue_app.is_some() {
                        // Authenticate before recording a creation intent. A signing or
                        // installation error cannot have submitted an Issue.
                        self.write_token(super::AppScope::Issues)?;
                    }
                }
                Ok(receipt)
            },
            || {
                let title = short_issue(string(&task.spec, "title")?);
                let body = format!(
                    "Loop 任务 `{}` 的进度日志。\n\n{}",
                    task.id,
                    marker_for(binding, task)
                );
                let mut request = json!({"title":title,"body":body});
                if !labels.is_empty() {
                    request["labels"] = json!(labels);
                }
                let response = self.write("POST", "/issues", &request)?;
                if self.cfg.require_app_writes || self.rt.settings.issue_app.is_some() {
                    ensure!(
                        positive_id(&response["user"]["id"]) == self.issue_actor(binding),
                        "GitHub Issue receipt has a different author than the configured App."
                    );
                }
                let number = positive_id(&response["number"])
                    .context("GitHub returned an invalid Issue creation receipt.")?;
                Ok(json!({"number":number}))
            },
        )?;
        self.attach_issue_receipt(task, received)
    }

    fn attach_issue_receipt(&self, task: &Task, received: Value) -> Result<Task> {
        if received.is_null() {
            return Ok(task.clone());
        }
        let Some(number) = positive_id(&received["number"]) else {
            return conflict(format!(
                "Invalid Issue creation receipt for task {}.",
                task.id
            ));
        };
        self.rt.store.write(|db| {
            if let Some(other) = db.issue_task_id(number)?
                && other != task.id
            {
                return conflict(format!(
                    "Issue #{number} has a creation receipt for {} and is linked to {other}.",
                    task.id
                ));
            }
            db.attach_issue(&task.id, number, &digest(&task.spec))
        })
    }
}
