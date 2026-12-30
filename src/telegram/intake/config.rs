use super::{ConfigEdit, Interaction, Poll, Screen, project_label};
use crate::redact;
use crate::settings::project_edit::{run_values, thinking_label};
use anyhow::Result;
use std::fmt::Write;

impl Interaction<'_, '_> {
    pub(super) fn config(&mut self, project: &Poll<'_>, command: &str) -> Result<()> {
        let rt = project.bot.rt;
        rt.telegram_guard()?;
        let title = format!("{} · 项目配置", project_label(project, self.allowed));
        if !command.is_empty()
            && let Ok((edit, preview)) = ConfigEdit::preview(&rt.root, &rt.store.directory, command)
        {
            let mut preview: String = redact(&preview).chars().take(1400).collect();
            if command.split_whitespace().nth(1) == Some("compare_baseline_checks") {
                preview.push_str("\n切换基线对照会使旧计划失效。开启后，失败项最多增加一次基线检查和一次候选复查。");
            }
            let text = format!("{title}\n\n{preview}\n\n保存后，重新打开项目即可载入配置。");
            return self.show(
                Screen::ConfigPreview(edit),
                &text,
                vec![
                    ("保存".into(), "save".into()),
                    ("取消".into(), "cancel".into()),
                ],
                None,
            );
        }
        let mut text = title;
        if !command.is_empty() {
            text.push_str("\n输入无效，请检查角色、字段和值后重新输入。");
        }
        text.push_str("\n\n角色 · 模型 · 思考强度\n");
        if let Some(agents) = rt.settings.agents().as_object() {
            for (role, agent) in agents {
                let model: String = redact(agent["model"].as_str().unwrap_or("Pi 默认"))
                    .chars()
                    .take(70)
                    .collect();
                writeln!(text, "{role} · {model} · {}", thinking_label(agent))?;
            }
        }
        let status = rt
            .store
            .read(|db| db.scheduling_status(&rt.settings, &rt.store.directory))?;
        writeln!(
            text,
            "\n调度参数\n{}",
            status["summary"].as_str().unwrap_or_default()
        )?;
        for (name, value) in run_values(&rt.settings) {
            writeln!(
                text,
                "{name} = {}",
                crate::settings::project_edit::display_limit(name, value)
            )?;
        }
        writeln!(
            text,
            "compare_baseline_checks = {}",
            rt.settings.compare_baseline_checks
        )?;
        text.push_str("\n回复一行修改并预览，例如\nmodel review provider/model-id\nthinking review high\nrun poll_interval 30\nrun compare_baseline_checks true\nrun pending_review_limit 5\n\n资源阈值为 0 时关闭。host_work_limit 限制共享调度并发，max_load_percent 按每核一分钟平均负载计算，内存和磁盘下限以 MiB 计。待审达到上限时暂缓新任务和巡检。\n基线对照可选 true 或 false。开启后，失败项最多增加一次基线检查和一次候选复查。切换会使旧计划失效。\n\n模型和强度支持 inherit。强度可选 off、minimal、low、medium、high、xhigh、max。轮询间隔 1–300 秒，巡检间隔 1–86400 秒，联网研究默认不限次（-1），0 关闭联网。HTTP 请求默认不限次（0）。两项均可设正整数限额。任务会话数与 token 额度由父子任务共享，0 表示不限。token 按已上报用量判断，达到额度后停止新会话。");
        self.show(Screen::ConfigInput, &text, vec![], Some("输入一项配置修改"))
    }

    pub(super) fn save_config(&mut self, edit: ConfigEdit) -> Result<()> {
        let Some(project) = self.selected() else {
            return self.notice("项目已不可用，请发送 /project 重新选择。");
        };
        let rt = project.bot.rt;
        rt.telegram_guard()?;
        let label = project_label(project, self.allowed);
        let message = match edit.save(&rt.root, &rt.store.directory) {
            Ok(()) => format!("{label} · 配置已保存到 .loop.toml。"),
            Err(_) => format!("{label} · 保存失败。请用 /config 重新读取配置并预览。"),
        };
        self.show(
            Screen::Menu,
            &message,
            vec![
                ("项目配置".into(), "config".into()),
                ("切换项目".into(), "project".into()),
            ],
            None,
        )
    }
}
