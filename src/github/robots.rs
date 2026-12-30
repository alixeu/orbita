//! Repository robot operations report their failures independently of delivery.
use super::Github;
use crate::{redact, tail};
use anyhow::Result;
use serde_json::{Value, json};

pub(super) fn error_report(error: &anyhow::Error) -> Value {
    json!({"error":tail(&redact(&format!("{error:#}")),1000)})
}

impl Github<'_> {
    pub(super) fn sync_robots(&self, binding: &Value) -> Result<Value> {
        let mut result = json!({});
        if let Some(label) = &self.cfg.dispatch_label {
            result["dispatch"] = self
                .dispatch_issues(binding, label)
                .unwrap_or_else(|e| error_report(&e));
        }
        if let Some(category) = &self.cfg.plan_category_id {
            result["discussion_plans"] = self
                .dispatch_discussions(binding, category)
                .unwrap_or_else(|e| error_report(&e));
        }
        if self.cfg.propose_security_fixes {
            result["security"] = self
                .propose_security_fix(binding)
                .unwrap_or_else(|e| error_report(&e));
        }
        if let Some(board) = &self.cfg.project_board {
            result["project"] = self
                .publish_board(board, binding)
                .unwrap_or_else(|e| error_report(&e));
        }
        if let Some(label) = &self.cfg.project_issue_status_label {
            result["project_issue_status"] = self
                .publish_project_issue_statuses(label, binding)
                .unwrap_or_else(|e| error_report(&e));
        }
        let failed = result.as_object().into_iter().flatten().any(|(_, v)| {
            v["error"].is_string()
                || v["retry_wait"].as_u64().unwrap_or(0) > 0
                || v["deferred"]
                    .as_array()
                    .is_some_and(|entries| !entries.is_empty())
        });
        result["ok"] = json!(!failed);
        Ok(result)
    }
}
