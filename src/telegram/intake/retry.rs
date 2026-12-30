use anyhow::Result;
use serde_json::{Value, json};

use super::{Interaction, Poll, Screen, message, project_label};
use crate::interaction::looks_like_address;
use crate::store::StaleTask;

impl Interaction<'_, '_> {
    pub(super) fn preview_retry(&mut self, project: &Poll<'_>, token: &str) -> Result<()> {
        if !looks_like_address(token) || token.contains('/') {
            return self.notice("请用 /retry 任务ID 或 /retry 任务ID@1。用 /list 查看编号。");
        }
        let rt = project.bot.rt;
        rt.telegram_guard()?;
        let target = match rt.store.read(|db| db.parse_telegram_target(token)) {
            Ok(target) => target,
            Err(error) if crate::store::is_database_error(&error) => return Err(error),
            Err(_) => return self.notice("任务不存在、编号有歧义或版本已更新，请用 /list 核对。"),
        };
        let task = &target.task;
        if let Err(error) = task.require_current_workspace() {
            return self.notice(&error.to_string());
        }
        let Some(action) = task.recovery_action() else {
            return self
                .notice("该任务没有可在这里重试的检查、检查点或额度阻塞。待决问题请用 /pending。");
        };
        let title = task.spec["title"].as_str().unwrap_or_default();
        let text = format!(
            "{} · {}\n{}\n\n{}\n\n确认后将{action}，保留已用步数和修复次数。",
            project_label(project, self.allowed),
            target.address().label(),
            title.chars().take(120).collect::<String>(),
            target.status_text()?
        );
        self.show(
            Screen::Retry {
                task: task.id.clone(),
                generation: task.generation,
            },
            &text,
            vec![
                ("确认重试".into(), "retry".into()),
                ("取消".into(), "cancel".into()),
            ],
            None,
        )
    }

    pub(super) fn confirm_retry(&mut self, id: String, generation: i64) -> Result<()> {
        let Some(project) = self.selected() else {
            return self.notice("项目已不可用，请重新选择。");
        };
        let rt = project.bot.rt;
        rt.telegram_guard()?;
        if !project.processed(self.update)? {
            rt.store.update(&id, |db| {
                let task = db.get(&id)?;
                let active = match db.active_parent(&task) {
                    Ok(_) => true,
                    Err(error) if error.is::<StaleTask>() => false,
                    Err(error) => return Err(error),
                };
                let Some(action) = task.recovery_action().filter(|_| {
                    active
                        && task.generation == generation
                        && task.require_current_workspace().is_ok()
                }) else {
                    return project.record(
                        db,
                        self.update,
                        Some("任务状态已变化，请重新核对。"),
                        None,
                    );
                };
                if db.pending_guidance(&task)? {
                    return project.record(
                        db,
                        self.update,
                        Some("有待处理的指导，请稍后重新核对。"),
                        None,
                    );
                }
                let resumed = db.retry(&task)?;
                db.event(
                    "telegram_retry",
                    json!({"actor":self.actor,"generation":generation,
                    "reason":task.data["block"]["reason"],"update_id":self.update.id}),
                    Some(&resumed),
                    None,
                )?;
                let text = format!(
                    "任务 {} 已重新排队，将{action}。用 /btw {} 查看结果。",
                    &id[..8],
                    &id[..8]
                );
                project.work_reply(db, self.update, message(self.update), &text, Value::Null)
            })?;
        }
        self.session.nonce.clear();
        self.session.screen = Screen::Menu;
        self.save_session()
    }
}
