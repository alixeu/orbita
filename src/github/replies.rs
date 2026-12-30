use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Github, valid_comment};
use crate::store::{StaleTask, Task};
use crate::{now, positive_id, redact, tail};

const MAX_REPLIES_PER_SYNC: usize = 4;

impl Github<'_> {
    pub(super) fn sync_issue_replies(&self, binding: &Value) -> Result<Value> {
        let store = &self.rt.store;
        let replies = store.read(|db| db.pending_issue_replies(MAX_REPLIES_PER_SYNC))?;
        let (mut confirmed, mut deferred) = (0, 0);
        for (event, revision, task, retry) in replies {
            if self.rt.stopped() {
                break;
            }
            let key = format!("issue_reply_retry:{event}");
            let message = match self.publish_issue_reply(&task, binding, event, revision) {
                Ok(true) => {
                    if retry.is_some() {
                        store.write(|db| db.delete_meta(&key))?;
                    }
                    confirmed += 1;
                    continue;
                }
                Ok(false) => None,
                Err(error) if error.is::<StaleTask>() => {
                    deferred += 1;
                    continue;
                }
                Err(error) if crate::store::is_database_error(&error) => return Err(error),
                Err(_) if self.rt.stopped() => break,
                Err(error) => Some(redact(&error.to_string())),
            };
            let attempts = retry
                .and_then(|retry| retry["attempts"].as_i64())
                .unwrap_or(0)
                .saturating_add(1);
            store.write(|db| {
                db.set_meta(
                    &key,
                    &json!({"attempts":attempts,"next_at":now()+self.retry_delay(attempts)}),
                )?;
                if let Some(message) = &message
                    && attempts == 1
                {
                    db.event(
                        "issue_reply_deferred",
                        json!({"event":event,"message":tail(message, 1000)}),
                        Some(&task),
                        None,
                    )?;
                }
                Ok(())
            })?;
            deferred += 1;
        }
        Ok(json!({"confirmed":confirmed,"deferred":deferred}))
    }

    fn publish_issue_reply(
        &self,
        task: &Task,
        binding: &Value,
        event: i64,
        revision: i64,
    ) -> Result<bool> {
        let number = task.issue.context("Missing Issue number.")?;
        let actor = if self.cfg.require_app_writes {
            self.writer(super::AppScope::Issues, binding)
        } else {
            positive_id(&binding["actor"])
        }
        .context("Missing Issue reply writer.")?;
        if self.cfg.require_app_writes {
            self.write_token(super::AppScope::Issues)?;
        }
        let marker = format!(
            "<!-- pi-loop:issue-reply:{}:{}:{event} -->",
            binding["repository_id"], task.id
        );
        let route = format!("/issues/{number}/comments");
        let body =
            format!("已收到通过 Telegram 提交的人工答复（需求版本 {revision}）。\n\n{marker}");
        self.check_issue_claim(task, binding)?;
        let receipt = self.effect(
            &format!("{}:issue-reply:{event}", task.id),
            task,
            false,
            || {
                let comments = self.list(&format!("{route}?per_page=100"), "issue comment")?;
                ensure!(
                    comments.iter().all(valid_comment),
                    "GitHub returned an invalid issue comment."
                );
                let existing = comments.iter().find(|c| {
                    c["user"]["id"] == actor
                        && c["body"].as_str().and_then(|s| s.lines().last())
                            == Some(marker.as_str())
                });
                let Some(comment) = existing else {
                    return Ok(Value::Null);
                };
                let id = positive_id(&comment["id"]).context("Invalid Issue reply comment ID.")?;
                Ok(json!({"comment":id}))
            },
            || {
                let fields = json!({"body":body});
                let reply = if self.cfg.require_app_writes {
                    self.write("POST", &route, &fields)?
                } else {
                    self.api("POST", &route, Some(&fields), false, false)?
                };
                ensure!(
                    reply["user"]["id"] == actor,
                    "Issue reply author differs from the bound GitHub account."
                );
                let id =
                    positive_id(&reply["id"]).context("Invalid Issue reply comment receipt.")?;
                Ok(json!({"comment":id}))
            },
        )?;
        Ok(!receipt.is_null())
    }
}
