use anyhow::Result;
use chrono::{DateTime, Local};
use serde_json::{Value, json};

use super::{Poll, gateway::BOT_BINDING, one_line, pending_prompt, rejection, retry_after};
use crate::store::{Db, Task};
use crate::{Runtime, positive_id};

const ITEM_LIMIT: usize = 12;
const DAY: i64 = 86_400;

struct Digest {
    text: String,
    cursor: i64,
    quiet: bool,
}

fn build(rt: &Runtime, db: &Db<'_>, after: i64, at: &DateTime<Local>) -> Result<Digest> {
    let cursor = db.event_cursor()?;
    let github = rt.settings.github.as_ref();
    let rows = db.rows(
        "SELECT t.*, coalesce((SELECT max(e.id) FROM events e WHERE e.task_id=t.id
            AND e.kind NOT IN ('pi_trace','pi_session','run_started','run_interrupted')),0) AS last_event
         FROM tasks t WHERE t.phase IN ('blocked','brainstorm_wait','brainstorm_deferred')
          OR (t.phase='waiting' AND json_extract(t.data,'$.waiting.kind')='decision')
          OR (t.phase='done' AND t.mode='brainstorming' AND json_type(t.data,'$.brainstorm_prompt')='object')",
        [],
        |row| Ok((Task::from_row(row)?, row.get::<_, i64>("last_event")?)),
    )?;
    let mut items = rows
        .into_iter()
        .filter_map(|(task, last_event)| {
            // Final approvals use the verified card.
            let decision = super::workflow::waiting(&task)
                || pending_prompt(&task).is_some_and(|prompt| prompt["kind"] != "final");
            let stalled = task.ready_at <= at.timestamp() - DAY;
            (decision && (after == 0 || last_event > after || stalled))
                .then_some((last_event, task))
        })
        .collect::<Vec<_>>();
    items.sort_by_key(|(event, _)| std::cmp::Reverse(*event));

    let project = github
        .map(|cfg| cfg.repository.as_str())
        .or_else(|| rt.root.file_name().and_then(|name| name.to_str()))
        .unwrap_or("本机项目");
    let mut text = format!("任务简报 · {} · {}", one_line(project, 96), at.date_naive());
    let mut shown = 0;
    for (_, task) in items.iter().take(ITEM_LIMIT) {
        let title = task.spec["title"].as_str().unwrap_or("未命名任务");
        let link = github.and_then(|cfg| {
            if let Some(pr) = positive_id(&task.data["pr"]) {
                Some(format!("https://github.com/{}/pull/{pr}", cfg.repository))
            } else {
                task.issue
                    .map(|issue| format!("https://github.com/{}/issues/{issue}", cfg.repository))
            }
        });
        let mut line = format!(
            "\n\n待决定 · {}\n任务 {}",
            one_line(title, 90),
            &task.id[..8]
        );
        if task.brainstorming_delivery() {
            let audit = crate::brainstorming::audit_view(db, task)?;
            line.push_str(&format!(
                "\n{}",
                crate::brainstorming::audit_summary(&audit)
            ));
        }
        if let Some(action) = task.recovery_action() {
            line.push_str(&format!("\n{action} · /retry {}", &task.id[..8]));
        }
        if let Some(link) = link.filter(|url| url.len() <= 200) {
            line.push_str(&format!(" · {link}"));
        }
        // Leave room for the overflow count in one Telegram message.
        if text.encode_utf16().count() + line.encode_utf16().count() > 3800 {
            break;
        }
        text.push_str(&line);
        shown += 1;
    }
    if items.len() > shown {
        text.push_str(&format!(
            "\n\n另有 {} 项，发送 /list 或打开项目队列查看。",
            items.len() - shown
        ));
    }
    Ok(Digest {
        text,
        cursor,
        quiet: items.is_empty(),
    })
}

fn delivery_key(bot: i64, chat: i64) -> String {
    format!("telegram:digest:{bot}:{chat}")
}

impl Poll<'_> {
    pub(super) fn deliver_digest(&self, at: &DateTime<Local>) -> Result<usize> {
        if self.cfg.digest_at.is_none_or(|due| at.time() < due) {
            return Ok(0);
        }
        let rt = self.bot.rt;
        let date = at.date_naive().to_string();
        let key = delivery_key(self.id, self.cfg.chat_id);
        let due = |state: &Value| {
            state["date"].as_str().is_none_or(|day| {
                day < date.as_str() || (day == date && state["status"] == "retry")
            })
        };
        if !due(&rt.store.meta(&key)?) {
            return Ok(0);
        }
        let pending = rt.store.write(|db| {
            let previous = db.meta(&key)?;
            if !due(&previous) {
                return Ok(None);
            }
            let cursor = previous["cursor"].as_i64().unwrap_or(0);
            let digest = build(rt, db, cursor, at)?;
            db.set_meta(BOT_BINDING, &json!(self.id))?;
            let mut state = json!({"date":date,"cursor":cursor,"status":"quiet"});
            if digest.quiet {
                db.set_meta(&key, &state)?;
                return Ok(None);
            }
            // Without a Bot API receipt a send can already have happened. Persist the
            // edition before sending so a restart cannot send it again on the same day.
            state["status"] = json!("awaiting_receipt");
            state["pending_cursor"] = json!(digest.cursor);
            db.set_meta(&key, &state)?;
            Ok(Some((digest, state)))
        })?;
        let Some((digest, mut state)) = pending else {
            return Ok(0);
        };
        match self.send(json!({"text":digest.text,"link_preview_options":{"is_disabled":true}})) {
            Ok(message_id) => {
                state = json!({"date":date,"cursor":digest.cursor,"status":"sent","message_id":message_id});
                rt.store.set_meta(&key, &state)?;
                Ok(1)
            }
            Err(error) => {
                let status = if retry_after(&error).is_some() {
                    Some("retry")
                } else if rejection(&error).is_some() {
                    Some("rejected")
                } else {
                    None
                };
                if let Some(status) = status {
                    state["status"] = json!(status);
                    rt.store.set_meta(&key, &state)?;
                }
                Err(error)
            }
        }
    }
}
