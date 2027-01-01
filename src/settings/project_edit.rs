//! Telegram configuration previews and guarded edits of the existing operator file.
use std::{
    fs::File,
    io::{self, Write},
    os::unix::fs::{MetadataExt, fchown},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tempfile::NamedTempFile;
use toml_edit::{DocumentMut, ImDocument, InlineTable, Item, Table, TableLike};

use super::{Settings, digest, operator_config};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ConfigEdit {
    command: String,
    before: String,
    after: String,
}

pub(crate) fn run_values(cfg: &Settings) -> impl Iterator<Item = (&'static str, i64)> {
    [
        ("poll_interval", cfg.poll_interval),
        ("scan_interval", cfg.scan_interval),
        ("web_research_limit", cfg.web_research_limit),
        ("web_request_limit", cfg.web_request_limit as i64),
        ("task_session_limit", cfg.task_session_limit as i64),
        ("task_token_limit", cfg.task_token_limit as i64),
        ("max_tool_calls", cfg.max_tool_calls as i64),
    ]
    .into_iter()
    .chain(cfg.scheduling.values())
}

pub(crate) fn display_limit(key: &str, value: i64) -> String {
    let label = match (key, value) {
        ("web_research_limit", 0) => "关闭联网研究",
        ("web_research_limit", -1)
        | ("web_request_limit" | "task_session_limit" | "task_token_limit" | "max_tool_calls", 0) => {
            "不限"
        }
        ("host_work_limit", 0) => "不参与主机名额计数",
        ("max_load_percent" | "min_memory_mb" | "min_disk_mb" | "pending_review_limit", 0) => {
            "关闭此限制"
        }
        _ => return value.to_string(),
    };
    format!("{value}（{label}）")
}

fn config_table<'a>(doc: &'a mut DocumentMut, path: &[&str]) -> Result<&'a mut dyn TableLike> {
    let mut item = doc.as_item_mut();
    for key in path {
        let inline = item.is_inline_table();
        let parent = item
            .as_table_like_mut()
            .context("Expected a Pi configuration table.")?;
        let dotted = parent.is_dotted();
        item = parent.entry(key).or_insert_with(|| {
            if inline {
                return toml_edit::value(InlineTable::new());
            }
            let mut table = Table::new();
            table.set_implicit(true);
            table.set_dotted(dotted);
            Item::Table(table)
        });
    }
    item.as_table_like_mut()
        .context("Expected a Pi configuration table.")
}

fn edit_agent(source: &str, role: &str, key: &str, value: &str) -> Result<String> {
    let path: &[&str] = if role == "default" {
        &["pi"]
    } else {
        &["pi", "agents", role]
    };
    let parsed = ImDocument::parse(source)?;
    let scope = path
        .iter()
        .try_fold(parsed.as_item(), |item, key| item.get(*key));
    let old = scope.and_then(|table| table.get(key));
    let next = (value != "inherit").then_some(value);
    let mut text = source.to_owned();
    if old.and_then(Item::as_str) == next {
        return Ok(text);
    }
    match (old.and_then(Item::span), next) {
        (Some(span), Some(value)) => {
            text.replace_range(span, &toml_edit::Value::from(value).to_string())
        }
        (Some(span), None) if scope.is_some_and(Item::is_table) => {
            // Delete only the assignment, preserving comments around the value.
            let start = source[..span.start].rfind('\n').map_or(0, |i| i + 1);
            let line = source[span.end..]
                .split_inclusive('\n')
                .next()
                .unwrap_or("");
            let end = if line.trim().is_empty() {
                span.end + line.len()
            } else {
                span.end
            };
            text.replace_range(start..end, "");
        }
        _ => {
            let mut doc: DocumentMut = source.parse()?;
            let table = config_table(&mut doc, path)?;
            if let Some(value) = next {
                table.insert(key, toml_edit::value(value));
            } else {
                table.remove(key);
            }
            text = doc.to_string();
            if !source.ends_with('\n') && text.ends_with('\n') {
                text.pop();
            }
            if source.contains("\r\n")
                && source
                    .split_inclusive('\n')
                    .all(|line| !line.ends_with('\n') || line.ends_with("\r\n"))
            {
                text = text.replace('\n', "\r\n");
            }
        }
    }
    if source.starts_with('\u{feff}') && !text.starts_with('\u{feff}') {
        text.insert(0, '\u{feff}');
    }
    Ok(text)
}

fn preserve_permissions(source: &File, target: &File) -> io::Result<()> {
    let old = source.metadata()?;
    let new = target.metadata()?;
    if (old.uid(), old.gid()) != (new.uid(), new.gid()) {
        fchown(target, Some(old.uid()), Some(old.gid()))?;
    }
    target.set_permissions(old.permissions())?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: both descriptors stay open while copyfile copies the original ACL.
        if unsafe {
            libc::fcopyfile(
                source.as_raw_fd(),
                target.as_raw_fd(),
                std::ptr::null_mut(),
                libc::COPYFILE_ACL,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn persist_config(root: &Path, directory: &File, config: &File, text: &str) -> Result<()> {
    let mut temp = NamedTempFile::new_in(root)?;
    temp.write_all(text.as_bytes())?;
    preserve_permissions(config, temp.as_file())?;
    temp.as_file().sync_all()?;
    temp.persist(root.join(".loop.toml"))?;
    directory.sync_all()?;
    Ok(())
}

fn fields(command: &str) -> Result<[&str; 3]> {
    ensure!(command.len() <= 300, "输入过长。");
    command
        .split_whitespace()
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| anyhow::anyhow!("需要填写字段、角色或参数名、值。"))
}

fn transform(source: &str, settings: &Settings, [field, key, value]: [&str; 3]) -> Result<String> {
    match field {
        "model" | "thinking" => {
            ensure!(settings.agents().get(key).is_some(), "未知角色。");
            edit_agent(source, key, field, value)
        }
        "run" => {
            let (mut updated, unchanged) = if key == "compare_baseline_checks" {
                let flag = value.parse::<bool>()?;
                (
                    toml_edit::Value::from(flag),
                    settings.compare_baseline_checks == flag,
                )
            } else {
                let current = run_values(settings)
                    .find(|(name, _)| *name == key)
                    .context("未知调度参数。")?
                    .1;
                let number = value.parse::<i64>()?;
                (toml_edit::Value::from(number), current == number)
            };
            if unchanged {
                return Ok(source.to_owned());
            }
            let mut doc: DocumentMut = source.parse()?;
            let table = config_table(&mut doc, &["run"])?;
            if let Some(existing) = table.get(key).and_then(toml_edit::Item::as_value) {
                *updated.decor_mut() = existing.decor().clone();
            }
            table.insert(key, toml_edit::Item::Value(updated));
            Ok(doc.to_string())
        }
        _ => anyhow::bail!("未知配置字段。"),
    }
}

pub(crate) fn thinking_label(agent: &serde_json::Value) -> &str {
    agent["thinking"].as_str().unwrap_or("Pi 默认")
}

impl ConfigEdit {
    pub(crate) fn preview(root: &Path, state_dir: &Path, command: &str) -> Result<(Self, String)> {
        let fields @ [field, key, _] = fields(command)?;
        let source = io::read_to_string(operator_config(root)?)?;
        let settings = Settings::from_project_text(root, &source, state_dir)?;
        let text = transform(&source, &settings, fields)?;
        let next = Settings::from_project_text(root, &text, state_dir)?;
        let is_run = field == "run";
        let display = |s: &Settings| -> String {
            if is_run && key == "compare_baseline_checks" {
                return s.compare_baseline_checks.to_string();
            }
            if is_run && let Some((_, value)) = run_values(s).find(|(name, _)| *name == key) {
                return display_limit(key, value);
            }
            let agents = s.agents();
            format!(
                "{} · {}",
                agents[key]["model"].as_str().unwrap_or("Pi 默认"),
                thinking_label(&agents[key])
            )
        };
        let summary = format!(
            "{command}\n当前：{}\n保存后：{}",
            display(&settings),
            display(&next)
        );
        Ok((
            Self {
                command: command.into(),
                before: digest(&json!(source)),
                after: digest(&json!(text)),
            },
            summary,
        ))
    }

    pub(crate) fn save(&self, root: &Path, state_dir: &Path) -> Result<()> {
        let directory = File::open(root)?;
        directory.lock()?;
        let config = operator_config(root)?;
        let source = io::read_to_string(&config)?;
        let current = digest(&json!(source));
        if current == self.after {
            return Ok(());
        }
        ensure!(current == self.before, "项目配置已更改，请重新预览。");
        let settings = Settings::from_project_text(root, &source, state_dir)?;
        let text = transform(&source, &settings, fields(&self.command)?)?;
        ensure!(digest(&json!(text)) == self.after, "配置预览已过期。");
        Settings::from_project_text(root, &text, state_dir)?;
        persist_config(root, &directory, &config, &text)
    }
}

mod model_binding;

#[cfg(test)]
mod tests;
