use std::path::Path;

use anyhow::{Context, Result};
use orbita::{
    Runtime, export,
    workflow::{actions, results},
};
use serde::Deserialize;
use serde_json::Value;

use super::{ContextInfo, Run, snapshot_with};

mod history;
pub use history::{Incoming, SessionHistory, session_history};

pub(super) fn source_thread(
    rt: &Runtime,
    db: &orbita::store::Db<'_>,
    task: &orbita::store::Task,
    status: &Value,
) -> Result<Option<String>> {
    if status["read_only"] == true {
        return Ok(None);
    }
    rt.workflow_source_thread_in(db, task)
}

pub(super) fn status_label(
    phase: &str,
    context: &ContextInfo,
    publication_waiting: bool,
    pending: &Value,
    available_at: Option<i64>,
) -> String {
    let Some(count) = context.unconfirmed_worker_count else {
        return "停止记录损坏 · 只读".into();
    };
    if count > 0 {
        let suffix = if context.damaged {
            " · 记录损坏 · 只读"
        } else if context.read_only {
            " · 只读"
        } else {
            ""
        };
        return format!("部分停止 · {count} 个未确认退出{suffix}");
    }
    if context.damaged {
        return "记录损坏 · 只读".into();
    }
    let label = if publication_waiting && phase == "waiting" {
        "等待 GitHub 发布核验"
    } else if !context.read_only && !pending.is_null() {
        "等待答复"
    } else if !context.read_only && context.review_waiting {
        if phase == "done" {
            "已交付 · 可选定稿"
        } else {
            "等待决定"
        }
    } else if !context.read_only
        && context.latest_failure_event_id.is_some()
        && !matches!(phase, "done" | "cancelled")
    {
        if available_at.is_some() {
            "本轮失败 · 等待重试"
        } else {
            "本轮失败"
        }
    } else {
        phase_name(phase)
    };
    if context.read_only {
        format!("{label} · 只读")
    } else {
        label.to_owned()
    }
}

pub fn phase_name(phase: &str) -> &str {
    match phase {
        "done" => "已完成",
        "failed" => "运行失败",
        "waiting" => "等待中",
        "children" => "子任务执行中",
        "ci" => "等待 GitHub 检查",
        "check" => "检查中",
        "approve" => "待定稿",
        "plan" | "brainstorm_plan" => "规划中",
        "review" => "复核中",
        "pr_review" | "development_review" => "代码复核中",
        "revise" => "退修中",
        "retry" => "准备重试",
        "candidate" | "brainstorm_candidate" => "候选成果",
        "publish" | "brainstorm_publish" => "发布中",
        "running" => "运行中",
        "queued" => "排队中",
        "cancelled" => "已取消",
        "blocked" => "已阻塞",
        "brainstorm_overall" => "起草文档",
        "brainstorm_synthesize" => "汇总方案",
        "brainstorm_verify" | "brainstorm_review" => "文档复核中",
        "brainstorm_wait" => "等待决定",
        "brainstorm_deferred" => "已暂缓",
        "brainstorm_export" => "等待本地归档",
        "research" | "brainstorm_research" => "调研中",
        "research_frame" => "制定调研计划",
        "research_analyze" => "调研分析中",
        "research_supervise" => "调研协调中",
        "research_review" => "调研复核中",
        "research_synthesize" => "汇总调研",
        "development" | "implement" => "开发中",
        "brainstorm_revision" => "修订文档",
        "brainstorm_supplement" => "补充资料",
        "research_wait" => "等待调研结果",
        "research_design" => "设计调研方案",
        "research_done" => "调研结束",
        "review_wait" => "等待复核",
        "development_wait" => "等待开发结果",
        "test" => "测试中",
        "integrate" => "集成中",
        "merge" => "合并中",
        other => other,
    }
}

pub(super) fn damaged_run(id: &str, status: &Value) -> Result<Run> {
    let context = ContextInfo {
        revision: status["revision"].as_i64().context("Missing revision")?,
        ..ContextInfo::from_status(status)?
    };
    let detail = if context.unconfirmed_worker_count.is_none() {
        "停止记录损坏，无法核实执行者是否已退出。只能查看历史摘要。"
    } else {
        "任务数据损坏，只能查看历史摘要。工作流、事件与交付记录暂不可用。"
    };
    Ok(Run {
        needs_attention: status["needs_attention"]
            .as_bool()
            .context("Invalid workflow attention flag")?,
        id: id.into(),
        title: orbita::pi::sessions::display_text(status["title"].as_str().unwrap_or(id)),
        phase: orbita::string(status, "phase")?.to_owned(),
        branch: String::new(),
        created_at: status["created_at"]
            .as_i64()
            .context("Missing creation time")?,
        definition: Value::Null,
        context,
        events: Vec::new(),
        pending: Value::Null,
        actions: Vec::new(),
        publication_waiting: false,
        older_events: None,
        terminal: status["terminal"] == true,
        can_advance: false,
        available_at: None,
        detail: detail.into(),
    })
}

#[derive(Default, Deserialize)]
pub struct Results {
    pub versions: Vec<Version>,
    pub comparison: String,
    pub usage: Value,
}

#[derive(Deserialize)]
pub struct Version {
    pub version: i64,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub delivery: Option<DocumentDelivery>,
}

#[derive(Deserialize)]
pub struct DocumentDelivery {
    pub files: Vec<DeliveryFile>,
    pub truncated: bool,
    pub candidate: String,
    pub delivered: bool,
    pub evaluation: Option<Evaluation>,
}

#[derive(Deserialize)]
pub struct DeliveryFile {
    pub path: String,
    pub content: String,
}

#[derive(Deserialize)]
pub struct Evaluation {
    pub verified: bool,
    pub reads: ToolCount,
    pub listings: ToolCount,
    pub commands: ToolCount,
}

#[derive(Deserialize)]
pub struct ToolCount {
    pub succeeded: usize,
    pub total: usize,
}

#[derive(Deserialize)]
pub struct Card {
    pub token: String,
    pub label: String,
    pub detail: String,
    pub input: Input,
    pub confirm: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    None,
    Text,
    OptionalText,
    Workflow,
}

pub fn read(repo: &Path, id: &str) -> Result<(Run, Results)> {
    let rt = Runtime::open(repo)?;
    snapshot_with(&rt, id, |db, task| {
        Ok(serde_json::from_value(results::read_in(&rt, db, task)?)?)
    })
}

pub fn apply(repo: &Path, id: &str, token: &str, input: &Value) -> Result<String> {
    let task = actions::apply(&Runtime::open(repo)?, id, token, input)?;
    Ok(task.id)
}

pub fn export_summary(repo: &Path, id: &str, path: &Path) -> Result<()> {
    export::summary_markdown(&Runtime::open(repo)?.store, id, repo, Some(path))
        .with_context(|| format!("无法导出到 {}", path.display()))?;
    Ok(())
}

pub fn export_task(repo: &Path, id: &str, path: &Path) -> Result<()> {
    export::task_markdown(&Runtime::open(repo)?.store, id, path)
        .with_context(|| format!("无法导出到 {}", path.display()))
}
