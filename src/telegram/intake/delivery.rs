//! Delivery cards use the same actor, project, thread, nonce and replay checks as retry cards.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Interaction, Poll, Screen, message, project_label};
use crate::{brainstorming, redact};

fn pages(text: &str) -> Vec<&str> {
    let mut pages = Vec::new();
    let (mut start, mut units) = (0, 0);
    for (index, ch) in text.char_indices() {
        if units + ch.len_utf16() > 3300 {
            pages.push(&text[start..index]);
            start = index;
            units = 0;
        }
        units += ch.len_utf16();
    }
    pages.push(&text[start..]);
    pages
}

impl Interaction<'_, '_> {
    pub(super) fn delivery_actor(&self, project: &Poll<'_>) -> Value {
        json!({"channel":"telegram", "user_id":self.actor,"chat_id":project.cfg.chat_id,
            "bot_id":project.id, "update_id":self.update.id,
            "message_id":message(self.update)["message_id"]})
    }

    pub(super) fn delivery(&mut self, id: &str, expected: Option<&str>, page: usize) -> Result<()> {
        let Some(project) = self.selected() else {
            return self.notice(super::super::STALE);
        };
        let rt = project.bot.rt;
        rt.telegram_guard()?;
        let Ok(task) = rt.store.get(id) else {
            return self.notice("请用 /preview_apply 任务ID 查看交付预览。");
        };
        if task.historical_workspace() {
            return self.notice("历史任务只读。请使用 /btw 任务ID 查阅状态。");
        }
        let (receipt, facts) = rt.store.read(|db| {
            Ok((
                brainstorming::preview_apply(db, &task)?,
                brainstorming::observe(db, &task)?,
            ))
        })?;
        let digest = receipt["preview"]["digest"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let ready = receipt["preview"]["ready"] == true;
        if expected.is_some_and(|old| old != digest) {
            return self.notice(super::super::STALE);
        }
        let text = format!(
            "{}\n{}",
            crate::redact(&brainstorming::facts_text(&facts)),
            super::preview_text(receipt)?
        );
        let chunks = pages(&text);
        let Some(chunk) = chunks.get(page) else {
            return self.notice(super::super::STALE);
        };
        let text = format!(
            "{} · {} · {}/{}\n{}",
            project_label(project, self.allowed),
            task.id,
            page + 1,
            chunks.len(),
            chunk
        );
        let mut buttons = Vec::new();
        if page > 0 {
            buttons.push(("上一页".into(), "prev".into()));
        }
        if page + 1 < chunks.len() {
            buttons.push(("下一页".into(), "next".into()));
        } else if ready
            && !digest.is_empty()
            && task.data["deliverable_intent"]["kind"] == "staged_apply"
            && task.phase == "done"
            && task.data["brainstorm_decision"]["action"] != "reject"
            && facts["states"]["root_rejected"] != true
            && facts["states"]["files_applied"] != true
            && facts["states"]["user_confirmed_apply"] != true
        {
            buttons.push(("确认并按预览写入任务工作树".into(), "apply".into()));
        }
        buttons.push(("返回".into(), "cancel".into()));
        self.show(
            Screen::Delivery {
                task: task.id,
                digest,
                page,
            },
            &text,
            buttons,
            None,
        )
    }

    pub(super) fn reject_preview(&mut self, text: &str) -> Result<()> {
        let Some(project) = self.selected() else {
            return self.notice(super::super::STALE);
        };
        let Some((id, reason)) = text.split_once(char::is_whitespace) else {
            return self.notice("请用 /reject_root 任务ID 原因，终止整项交付。");
        };
        let rt = project.bot.rt;
        rt.telegram_guard()?;
        let Ok(task) = rt.store.get(id) else {
            return self.notice("请核对任务 ID。");
        };
        if let Err(error) = task.require_current_workspace() {
            return self.notice(&error.to_string());
        }
        if let Some(root) = task.data["workspace_root_id"]
            .as_str()
            .or(task.parent_id.as_deref())
        {
            return self.notice(&format!("请核对根任务后使用 /reject_root {root} 原因"));
        }
        if reason.trim().is_empty() || reason.chars().count() > 2000 {
            return self.notice("请选择根任务并提供 1 至 2000 字的原因。");
        }
        let facts = rt.store.read(|db| brainstorming::observe(db, &task))?;
        let head = task.data["worktree_retention"]["head_sha"].clone();
        let text = format!(
            "{} · {}\n{}\n版本 {} · 候选 {} · HEAD {}\n{}\n\n终止整项交付，核对通过后移除任务工作树。返修请使用退回修订。",
            project_label(project, self.allowed),
            task.id,
            task.spec["title"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(160)
                .collect::<String>(),
            facts["candidate"]["version"],
            facts["candidate"]["id"],
            head,
            reason.chars().take(1200).collect::<String>()
        );
        self.show(
            Screen::RejectRoot {
                task: task.id,
                generation: task.generation,
                head,
                reason: reason.into(),
            },
            &text,
            vec![
                ("确认拒绝根任务".into(), "end".into()),
                ("取消".into(), "cancel".into()),
            ],
            None,
        )
    }

    pub(super) fn confirm_delivery(
        &mut self,
        id: String,
        digest: Option<String>,
        rejection: Option<(i64, Value, String)>,
    ) -> Result<()> {
        let Some(project) = self.selected() else {
            return self.notice(super::super::STALE);
        };
        let rt = project.bot.rt;
        rt.telegram_guard()?;
        if !project.processed(self.update)? {
            let mut actor = self.delivery_actor(project);
            let result = rt.store.update(&id, |db| {
                let task = db.get(&id)?;
                task.require_current_workspace()?;
                let (updated, notice) = if let Some((generation, head, reason)) = rejection {
                    ensure!(
                        task.generation == generation
                            && task.data["worktree_retention"]["head_sha"] == head,
                        "The task has changed. Review it again."
                    );
                    (
                        brainstorming::reject_root(db, &task, &reason, actor)?,
                        format!("已终止根任务 {id}，核对通过后移除工作树。"),
                    )
                } else {
                    actor["preview_digest"] = json!(digest.context("Missing preview digest.")?);
                    let updated = brainstorming::confirm_apply(db, &task, actor)?;
                    let notice = format!(
                        "已确认，等待写入任务工作树。用 /preview_apply {id} 查看提交回执。\n{}",
                        updated.data["apply_authorization"]["digest"]
                    );
                    (updated, notice)
                };
                project.work_reply(db, self.update, message(self.update), &notice, Value::Null)?;
                Ok(updated)
            });
            match result {
                Ok(updated) if crate::workspace::current_root_rejection(&updated) => {
                    rt.cleanup_task_worktree(&updated)?;
                }
                Ok(_) => (),
                Err(error) if crate::store::is_database_error(&error) => return Err(error),
                Err(error) => {
                    return self.notice(
                        &redact(&format!("操作未执行。{error}"))
                            .chars()
                            .take(95)
                            .collect::<String>(),
                    );
                }
            }
        }
        self.session.nonce.clear();
        self.session.screen = Screen::Menu;
        self.save_session()
    }
}

#[test]
fn telegram_preview_is_lossless_and_reserves_space_for_the_header() {
    let text = "abc🌿设计\n".repeat(2048);
    let split = pages(&text);
    assert!(split.len() > 1 && split.iter().all(|page| page.encode_utf16().count() <= 3300));
    assert_eq!(split.concat(), text);
}
