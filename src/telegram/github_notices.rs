use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};

use super::{Poll, gateway::BOT_BINDING, rejection, retry_after};
use crate::{now, positive_id, redact, settings::commit_sha, store::Db};

const BATCH: i64 = 8;

fn key(bot: i64, chat: i64, repo: &str) -> String {
    format!("telegram:github:{bot}:{chat}:{repo}")
}

impl Poll<'_> {
    pub(super) fn deliver_github_notices(&self) -> Result<usize> {
        let Some(cfg) = &self.bot.rt.settings.github else {
            return Ok(0);
        };
        let key = key(self.id, self.cfg.chat_id, &cfg.repository);
        self.deliver_events(&key, |db, cursor, end| {
            db.column(
                "SELECT json_object('id',e.id,'kind',e.kind,'task',t.id,'revision',t.revision,
                    'title',json_extract(t.spec,'$.title'),'issue',t.issue,
                    'pr',coalesce(json_extract(e.data,'$.pr'),json_extract(t.data,'$.pr')),
                    'head',coalesce(json_extract(e.data,'$.head'),json_extract(t.data,'$.published')))
                 FROM events e JOIN tasks t ON t.id=e.task_id AND t.revision=e.revision
                 WHERE e.id>? AND e.id<=? AND (
                    (e.kind='manual_merge_withdrawn' AND t.phase='ci')
                    OR (t.phase='blocked' AND e.kind IN ('manual_merge_required','remote_conflict',
                        'merge_unverified','github_action_exhausted')
                        AND json_extract(t.data,'$.block.reason')=CASE e.kind
                            WHEN 'github_action_exhausted' THEN 'github_action_limit' ELSE e.kind END))
                 ORDER BY e.id LIMIT ?",
                params![cursor,end,BATCH],
            )
        }, |event| json!({"text":notice(&cfg.repository, event),"link_preview_options":{"is_disabled":true}}))
    }

    pub(super) fn deliver_document_notices(&self) -> Result<usize> {
        let key = format!("telegram:documents:{}:{}", self.id, self.cfg.chat_id);
        self.deliver_events(&key, |db, cursor, end| {
            db.column(
                "SELECT json_object('id',e.id,'task',t.id,
                    'actor',json_extract(t.data,'$.brainstorm_decision.actor'))
                 FROM events e JOIN tasks t ON t.id=e.task_id AND t.revision=e.revision
                 WHERE e.id>?1 AND e.id<=?2 AND t.mode='brainstorming'
                   AND json_extract(t.data,'$.brainstorm_decision.actor.channel')='telegram'
                   AND json_extract(t.data,'$.brainstorm_decision.actor.bot_id')=?3
                   AND json_extract(t.data,'$.brainstorm_decision.actor.chat_id')=?4
                   AND json_extract(t.data,'$.brainstorm_decision.actor.user_id') IN (SELECT value FROM json_each(?5))
                   AND json_type(t.data,'$.brainstorm_publication')='object'
                   AND e.kind='action_exhausted' AND t.phase='blocked'
                   AND json_extract(e.data,'$.phase') IN ('brainstorm_export','brainstorm_publish')
                   AND json_extract(e.data,'$.phase')=json_extract(t.data,'$.block.resume')
                   AND json_extract(e.data,'$.work_version')=json_extract(t.data,'$.brainstorm_publication.version')
                 ORDER BY e.id LIMIT ?6",
                params![cursor, end, self.id, self.cfg.chat_id, json!(self.cfg.operators), BATCH],
            )
        }, |event| {
            let task = event["task"].as_str().unwrap_or_default();
            let text = format!("{} · {task}\n文档发布受阻。发送 /btw {task} 查看任务状态。", self.project_name());
            self.reply_fields(&event["actor"], &text, Value::Null)
        })
    }

    fn deliver_events(
        &self,
        key: &str,
        load: impl FnOnce(&Db<'_>, i64, i64) -> Result<Vec<Value>>,
        message: impl Fn(&Value) -> Value,
    ) -> Result<usize> {
        let store = &self.bot.rt.store;
        let (cursor, end, events) = store.read(|db| {
            // On first contact include recent events even if the scheduler ran before Telegram.
            let cursor = match db.meta(key)?.as_i64() {
                Some(id) => id,
                None => db.scalar(
                    "SELECT coalesce(max(id),0) FROM events WHERE created_at<?",
                    [now() - 3600],
                )?,
            };
            let end: i64 = db.event_cursor()?;
            Ok((cursor, end, load(db, cursor, end)?))
        })?;
        let mut previous = cursor;
        let mut count = 0;
        for event in &events {
            let id = event["id"].as_i64().unwrap();
            let receipt = format!("{key}:event:{id}");
            let fields = message(event);
            // Claim before the API call. A missing response cannot safely be retried.
            store.write(|db| {
                db.set_meta(BOT_BINDING, &json!(self.id))?;
                db.set_meta(&receipt, &json!({"status":"awaiting_receipt"}))?;
                db.set_meta(key, &json!(id))
            })?;
            match self.send(fields) {
                Ok(message_id) => {
                    store.set_meta(&receipt, &json!({"status":"sent","message_id":message_id}))?;
                    count += 1;
                }
                Err(error) => {
                    if retry_after(&error).is_some() {
                        store.write(|db| {
                            db.set_meta(&receipt, &json!({"status":"retry"}))?;
                            db.set_meta(key, &json!(previous))
                        })?;
                    } else if let Some(code) = rejection(&error) {
                        store.set_meta(&receipt, &json!({"status":"rejected","code":code}))?;
                    }
                    return Err(error);
                }
            }
            previous = id;
        }
        if events.len() < BATCH as usize && store.meta(key)?.as_i64() != Some(end) {
            store.set_meta(key, &json!(end))?;
        }
        Ok(count)
    }
}

fn notice(repo: &str, event: &Value) -> String {
    let link = positive_id(&event["pr"])
        .map(|n| format!("pull/{n}"))
        .or_else(|| positive_id(&event["issue"]).map(|n| format!("issues/{n}")));
    let label = match event["kind"].as_str() {
        Some("manual_merge_required") => "等待人工合并 PR",
        Some("manual_merge_withdrawn") => "CI 通过状态已失效，请暂缓合并",
        Some("remote_conflict") => "远端状态冲突，需要人工处理",
        Some("merge_unverified") => "合并结果待核实",
        _ => "GitHub 操作重试已用尽",
    };
    let title = redact(event["title"].as_str().unwrap_or("未命名任务"))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect::<String>();
    let mut text = format!(
        "{repo} · {label}\n{title}\n任务 {} · 修订 {}",
        event["task"]
            .as_str()
            .unwrap()
            .chars()
            .take(8)
            .collect::<String>(),
        event["revision"]
    );
    if let Some(head) = commit_sha(&event["head"]) {
        text.push_str(&format!(" · {}", &head[..7]));
    }
    if let Some(link) = link {
        text.push_str(&format!("\nhttps://github.com/{repo}/{link}"));
    }
    text
}
