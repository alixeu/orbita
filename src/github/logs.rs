use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Github, positive_id, short_issue};
use crate::store::{StaleTask, Task};
use crate::{now, patch, redact, string, tail};

const MAX_UPDATES_PER_SYNC: usize = 4;

fn issue_summary(task: &Task) -> Result<String> {
    // Issue titles are plain text on GitHub, but comment bodies render Markdown.
    let mut title = String::new();
    for ch in short_issue(string(&task.spec, "title")?).chars() {
        if ch.is_ascii_punctuation() {
            title.push('\\');
        }
        title.push(ch);
    }
    let pull = positive_id(&task.data["pr"])
        .map(|n| format!("PR #{n}"))
        .unwrap_or_else(|| "合并请求".to_owned());
    let status = match task.phase.as_str() {
        "blocked" => match task.data["block"]["reason"].as_str() {
            Some("decision") => "等待你在 Telegram 确认，回复后继续。".to_owned(),
            Some("issue_revised") => "任务已暂停，请查看本地任务历史。".to_owned(),
            Some("manual_merge_required") => match task.data["block"]["checked_at"].as_i64() {
                Some(at) => format!(
                    "{} 核对时检查已通过，请确认最新检查后合并 {pull}。",
                    super::iso(at)
                ),
                None => format!("{pull} 等待人工合并，请先核对最新检查。"),
            },
            Some("merge_unverified") => format!("{pull} 已合并，合并结果仍待核实。"),
            Some("baseline_already_fixed") => {
                "目标分支上已无法复现原问题，请确认是否还需要修改。".to_owned()
            }
            Some("ci_stalled") => format!("{pull} 的检查超时，请查看 PR 中的检查结果。"),
            Some("publish_stalled") => "改动尚未发布，发布已超时，请查看本地任务历史。".to_owned(),
            Some("repair_limit" | "action_limit" | "github_action_limit") => {
                "多次尝试后仍未完成，已暂停，请查看本地任务历史。".to_owned()
            }
            _ => "任务已暂停，请查看本地任务历史并处理阻塞原因。".to_owned(),
        },
        "ci" => match task.data["ci_wait"]["reason"].as_str() {
            Some("configuration") => format!("{pull} 缺少有效的指定检查，请核对配置和授权后重跑。"),
            Some("environment") => format!("{pull} 检查异常，请核对运行环境及其他作业后重跑。"),
            Some("retry") => format!("{pull} 尚无有效检查结论，等待重新运行。"),
            _ => format!("改动已提交至 {pull}，正在等待检查结果。"),
        },
        "done" if task.data["merge_commit"].is_string() => {
            format!("已完成，改动已合并至目标分支（{pull}）。")
        }
        "done" => "已完成。".to_owned(),
        "cancelled" => "已取消。".to_owned(),
        _ => "正在处理。".to_owned(),
    };
    let mut summary = format!("**{title}**\n\n{status}");
    if task.source == "github" {
        summary.push_str(&format!(
            "\n\norbita 任务 `{}` · 修订 {}",
            task.id, task.revision
        ));
    }
    Ok(summary)
}

impl Github<'_> {
    // A cancelled root can reconcile an existing Issue and publish its final
    // status. It cannot resume execution or initiate Issue creation.
    pub(super) fn guard_issue_log(&self, task: &Task) -> Result<()> {
        if task.phase != "cancelled" {
            return self.guard(Some(task));
        }
        self.rt.guard()?;
        self.rt.store.read(|db| {
            let current = db.get(&task.id)?;
            ensure!(
                &current == task && current.parent_id.is_none(),
                StaleTask(task.id.clone())
            );
            db.require_workflow_workspace(&current)
        })?;
        self.rt.ensure_running()
    }

    pub(super) fn sync_issue_logs(&self, binding: &Value) -> Result<Value> {
        let store = &self.rt.store;
        let linked: Vec<(String, Value)> = store.read(|db| {
            db.rows("SELECT t.id,coalesce(m.value,'{}') FROM tasks t LEFT JOIN metadata m ON m.key='issue_log:'||t.id
                WHERE json_type(t.data,'$.agent_workflow')='object'
                AND (t.mode<>'brainstorming' OR (t.source='github' AND t.issue IS NOT NULL)) AND t.parent_id IS NULL AND (
                    t.issue IS NOT NULL OR (t.phase<>'cancelled' AND (t.source<>'scout' OR t.phase<>'done')) OR EXISTS
                    (SELECT 1 FROM effects WHERE key=t.id||':issue' AND state IN ('sent','confirmed')))
                AND coalesce(json_extract(m.value,'$.complete'),0)=0 AND coalesce(json_extract(m.value,'$.next_at'),0)<=?
                ORDER BY coalesce(json_extract(m.value,'$.attempted_at'),-1),t.rowid",
                [now()], |row| row.try_into())
        })?;
        let (mut confirmed, mut deferred) = (0, 0);
        for (id, mut progress) in linked {
            if confirmed + deferred >= MAX_UPDATES_PER_SYNC || self.rt.stopped() {
                break;
            }
            let key = format!("issue_log:{id}");
            let Some(mut task) = store.read(|db| db.issue_log_task(&id))? else {
                continue;
            };
            let outcome = (|| {
                if task.issue.is_none() {
                    if task
                        .pending_decision()
                        .is_some_and(|d| d["kind"] == "scout")
                        || store.read(|db| db.scout_needs_approval(&task))?
                    {
                        return Ok(false);
                    }
                    task = self.ensure_issue(&task, binding)?;
                    ensure!(
                        task.issue.is_some(),
                        "Waiting to reconcile the issue requested before the task ended."
                    );
                }
                self.publish_issue_log(&task, binding, &key, &mut progress)
            })();
            match outcome {
                Ok(sent) => confirmed += usize::from(sent),
                Err(error) if error.is::<StaleTask>() => deferred += 1,
                Err(error) if crate::store::is_database_error(&error) => return Err(error),
                Err(_) if self.rt.stopped() => break,
                Err(error) => {
                    let attempts = progress["attempts"].as_i64().unwrap_or(0).saturating_add(1);
                    let at = now();
                    store.write(|db| {
                        db.set_meta(&key, &patch(&progress, json!({"attempts":attempts,"attempted_at":at,"next_at":at+self.retry_delay(attempts)})))?;
                        if attempts == 1 { db.event("issue_log_deferred", json!({"message":tail(&redact(&error.to_string()), 1000)}), Some(&task), None)?; }
                        Ok(())
                    })?;
                    deferred += 1;
                }
            }
        }
        Ok(json!({"confirmed":confirmed,"deferred":deferred}))
    }

    fn publish_issue_log(
        &self,
        task: &Task,
        binding: &Value,
        key: &str,
        progress: &mut Value,
    ) -> Result<bool> {
        let store = &self.rt.store;
        let number = task.issue.context("Missing Issue number.")?;
        let summary = issue_summary(task)?;
        let actor = self
            .issue_actor(binding)
            .context("Missing GitHub Issue author ID.")?;
        if progress["summary"] == summary && progress["actor"] == actor {
            return Ok(false);
        }
        let marker = format!(
            "<!-- pi-loop:status:{}:{} -->",
            binding["repository_id"], task.id
        );
        let body = format!("{summary}\n\n{marker}");
        let route = format!("/issues/{number}/comments");
        let comments = self.list(&format!("{route}?per_page=100"), "issue comment")?;
        ensure!(
            comments.iter().all(super::valid_comment),
            "GitHub returned an invalid issue comment."
        );
        let existing = comments.iter().find(|c| {
            c["user"]["id"] == actor
                && c["body"].as_str().and_then(|s| s.lines().last()) == Some(marker.as_str())
        });
        let existing_id = existing
            .map(|comment| positive_id(&comment["id"]).context("Invalid issue summary comment ID."))
            .transpose()?;
        let comment_id = if existing.is_none_or(|comment| comment["body"] != body) {
            let (method, route) = match existing_id {
                Some(id) => ("PATCH", format!("/issues/comments/{id}")),
                None => ("POST", route),
            };
            // A write can succeed even when its reply is lost. Re-read the marked
            // comment on retry, including when the task returns to its old status.
            progress["summary"] = Value::Null;
            store.set_meta(key, progress)?;
            self.check_issue_claim(task, binding)?;
            self.guard_issue_log(task)?;
            let receipt = self.write(method, &route, &json!({"body":body}))?;
            let id =
                positive_id(&receipt["id"]).context("Invalid issue summary comment receipt.")?;
            ensure!(
                existing_id.is_none_or(|expected| expected == id)
                    && positive_id(&receipt["user"]["id"]) == Some(actor)
                    && receipt["body"] == body,
                "GitHub did not confirm the expected Issue status comment."
            );
            id
        } else {
            existing_id.context("Missing observed comment ID.")?
        };
        store.set_meta(
            key,
            &json!({"summary":summary,"actor":actor,"comment_id":comment_id,"complete":task.terminal(),"attempted_at":now()}),
        )?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_summary_omits_private_decisions() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut task = store.write(|db| db.add_description("Public task"))?;
        task.phase = "blocked".into();
        task.data = json!({"block":{"reason":"decision","decision":{"question":"private"}}});
        assert!(!issue_summary(&task)?.contains("private"));
        task.phase = "implement".into();
        task.data = json!({"decision":{"revision":task.revision,"text":"private"}});
        assert!(!issue_summary(&task)?.contains("private"));
        Ok(())
    }
}
