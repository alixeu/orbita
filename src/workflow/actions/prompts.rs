//! Map live host requests to controls. Labels and descriptions never select behavior.
use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{Card, Input, Operation};
use crate::store::{Db, Task};
use crate::{brainstorming, nonempty_text, string};

pub(super) fn operator<'a>(
    task: &'a Task,
    request: &'a Value,
    cards: &mut Vec<Card<'a>>,
) -> Result<()> {
    let data = &task.data;
    let id = string(request, "id")?;
    let question = string(request, "question")?;
    let resume = &data["block"]["resume"];
    let scout = request["kind"] == "scout";
    if scout {
        ensure!(
            task.source == "scout" && resume == "plan",
            "任务来源与确认请求不符。"
        );
    } else {
        ensure!(
            request["kind"] == "task"
                && matches!(
                    resume.as_str(),
                    Some("plan" | "implement" | "check" | "review")
                ),
            "无效的范围请求。"
        );
    }
    let scope = &data["development_scope_requests"][id];
    if !scope.is_null() {
        ensure!(
            resume == "review"
                && scope["head"].is_string()
                && scope["head"] == data["candidate"]
                && scope["receipts"].is_object(),
            "待确认的范围已变化。"
        );
    }
    let options = request["options"].as_object().context("缺少可选答复。")?;
    for (key, option) in options {
        ensure!(
            key != "text"
                && !key.trim().is_empty()
                && (!scout || matches!(key.as_str(), "A" | "B")),
            "无效的答复选项。"
        );
        let option = nonempty_text(option).context("缺少答复内容。")?;
        let label = match (scout, !scope.is_null(), key.as_str()) {
            (true, _, "A") => "开始处理",
            (true, _, "B") => "不处理",
            (_, true, "A") => "保留原要求并修订",
            (_, true, "B") => "接受所列变更并复核",
            _ => option,
        };
        cards.push(Card::new(
            Operation::Reply {
                request: id,
                choice: key,
            },
            label,
            question,
            Input::None,
            true,
        ));
    }
    let label = if scout {
        "补充说明并开始处理"
    } else {
        "填写答复"
    };
    cards.push(Card::new(
        Operation::Reply {
            request: id,
            choice: "text",
        },
        label,
        question,
        Input::Text,
        scout,
    ));
    Ok(())
}

pub(super) fn approval<'a>(
    db: &Db<'_>,
    task: &Task,
    prompt: &'a Value,
    cards: &mut Vec<Card<'a>>,
) -> Result<()> {
    let data = &task.data;
    let request = string(prompt, "id")?;
    let kind = string(prompt, "kind")?;
    let question = nonempty_text(&prompt["question"]).unwrap_or("请核对当前版本的成果。");
    let decide = |action, choice| Operation::Decide {
        request,
        action,
        choice,
    };
    let reason = if prompt["reason_optional"] == false {
        Input::Text
    } else {
        Input::OptionalText
    };
    ensure!(
        kind == "final" || !task.terminal(),
        "已结束的任务没有该请求。"
    );
    match kind {
        "direction" => {
            let options = prompt["options"]
                .as_object()
                .filter(|v| !v.is_empty())
                .context("缺少可选方案。")?;
            for (key, item) in options {
                let title = string(item, "title")?;
                let detail = item["detail"].as_str().unwrap_or_default();
                cards.push(Card::new(
                    decide("choose", Some(key.as_str())),
                    format!("{key} · {title}"),
                    format!("{question}\n{detail}"),
                    reason,
                    false,
                ));
            }
        }
        "coverage" => {
            ensure!(
                prompt["options"]["accept"].is_object()
                    && brainstorming::issues::only_waivable(data)
                    && prompt["issues"] == brainstorming::issues::open_view(data)
                    && prompt["goals"] == data["brainstorm_goals"],
                "待确认的范围已变化。"
            );
            let items = brainstorming::issues::blocking_lines(data).join("\n");
            cards.push(Card::new(
                decide("choose", Some("accept")),
                "接受所列范围变更",
                format!("{question}\n{items}\n确认后仍需复核，原目标不会自动视为达成。"),
                reason,
                true,
            ));
        }
        "final" => {
            ensure!(
                prompt["documents"] == data["brainstorm_documents"]
                    && prompt["digest"] == data["brainstorm_digest"],
                "当前成果与请求不匹配。"
            );
            db.require_delivery(task, Some(request))?;
            if brainstorming::review::require_current_evidence(db, task).is_ok() {
                let digest = string(prompt, "digest")?;
                let paths = task
                    .brainstorm_documents()?
                    .into_iter()
                    .map(|(path, _)| path)
                    .collect::<Vec<_>>()
                    .join("、");
                let detail = format!(
                    "确认第 {} 版成果并归档。写入任务工作树需要单独授权。\n{paths}\n摘要 {digest}",
                    prompt["version"]
                );
                cards.push(Card::new(
                    decide("approve", None),
                    "批准并归档",
                    detail,
                    reason,
                    true,
                ));
            }
        }
        _ => anyhow::bail!("无法识别当前请求。"),
    }
    let detail = if kind == "final" {
        "请核对本次交付的成果。"
    } else {
        question
    };
    cards.push(Card::new(
        decide("revise", None),
        "退回修订",
        detail,
        reason,
        true,
    ));
    cards.push(Card::new(
        decide("defer", None),
        "暂缓决定",
        detail,
        Input::OptionalText,
        false,
    ));
    let reject = if task.delivered_brainstorm() {
        "拒绝本版成果"
    } else {
        "拒绝并取消任务"
    };
    cards.push(Card::new(
        decide("reject", None),
        reject,
        detail,
        Input::OptionalText,
        true,
    ));
    Ok(())
}

pub(super) fn files<'a>(db: &Db<'_>, task: &'a Task, cards: &mut Vec<Card<'a>>) -> Result<()> {
    let data = &task.data;
    if task.phase != "done"
        || data["deliverable_intent"]["kind"] != "staged_apply"
        || data["brainstorm_decision"]["action"] == "reject"
        || !data["files_applied"].is_null()
        || !data["apply_authorization"].is_null()
    {
        return Ok(());
    }
    let checked = brainstorming::preview_apply(db, task)?;
    let preview = &checked["preview"];
    if preview["ready"] == true {
        let digest = string(&data["apply_preview"], "digest")?;
        let diff = string(preview, "diff")?;
        let paths = crate::array_items(&preview["paths"])
            .map(|entry| {
                let operation = match string(entry, "action")? {
                    "add" => "新增",
                    "replace" => "替换",
                    "retain" => "保留",
                    "delete" => "删除",
                    "archive" => "归档",
                    _ => anyhow::bail!("无法识别文件变更。"),
                };
                Ok(format!("{operation} {}", string(entry, "path")?))
            })
            .collect::<Result<Vec<_>>>()?
            .join("\n");
        let detail = format!(
            "仅写入本任务的工作树。请核对变更路径、归档和删除操作。\n摘要 {digest}\n{paths}\n\n{diff}"
        );
        cards.push(Card::new(
            Operation::ApplyFiles(digest),
            "应用文件变更",
            detail,
            Input::None,
            true,
        ));
    }
    Ok(())
}
