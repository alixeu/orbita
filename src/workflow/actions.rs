//! Local workflow controls. Only the host reconstructs the operation behind a card.
//! Structured questions keep their own partial-answer and resume protocol in `decision`.

mod prompts;
#[cfg(test)]
mod tests;

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use super::{continuation, decision, publication};
use crate::settings::digest;
use crate::store::{Db, Task};
use crate::{Runtime, brainstorming, engine, nonempty_text, string, telegram, workspace};

#[derive(Serialize)]
enum Operation<'a> {
    Decide {
        request: &'a str,
        action: &'static str,
        choice: Option<&'a str>,
    },
    Reply {
        request: &'a str,
        choice: &'a str,
    },
    ApplyFiles(&'a str),
    Retry,
    Replan,
    Revise,
    Continue,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Input {
    None,
    Text,
    OptionalText,
    Workflow,
}

impl Input {
    fn validate(self, input: &Value) -> Result<Option<&str>> {
        let fields = input.as_object().context("操作输入必须是对象。")?;
        let field = |key: &str| {
            fields
                .get(key)?
                .as_str()
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        };
        let text = field("text");
        let valid = match self {
            Self::None => fields.is_empty(),
            Self::OptionalText if fields.is_empty() => true,
            Self::Text | Self::OptionalText => fields.len() == 1 && text.is_some(),
            Self::Workflow => fields.len() == 2 && text.is_some() && field("workflow").is_some(),
        };
        ensure!(valid, "操作输入与当前请求不匹配。请核对后重试。");
        Ok(text)
    }
}

struct Card<'a> {
    operation: Operation<'a>,
    label: String,
    detail: String,
    input: Input,
    confirm: bool,
}

impl<'a> Card<'a> {
    fn new(
        operation: Operation<'a>,
        label: impl Into<String>,
        detail: impl Into<String>,
        input: Input,
        confirm: bool,
    ) -> Self {
        Self {
            operation,
            label: label.into(),
            detail: detail.into(),
            input,
            confirm,
        }
    }

    fn token(&self, binding: &str) -> String {
        digest(&json!([binding, self.operation, self.input, self.confirm]))
    }
}

// Reconstruct actions and their fingerprints from one consistent view. Changes to
// requests, candidates, previews or owners invalidate cards even at the same generation.
fn resolved<'a>(
    rt: &Runtime,
    db: &Db<'_>,
    task: &'a Task,
    actor: &Value,
) -> Result<Vec<(String, Card<'a>)>> {
    // A new brief can be corrected before its first run. Keep optional edits
    // off an executing plan so a continuous scheduler only stops for real input.
    let actionable = match task.phase.as_str() {
        "blocked" => true,
        _ if task.parent_id.is_some() => false,
        "brainstorm_wait" | "brainstorm_deferred" | "done" => true,
        "plan" | "brainstorm_plan" => !db.scalar::<bool>(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE task_id=? AND revision=?)",
            (&task.id, task.revision),
        )?,
        _ => false,
    };
    if !actionable {
        return Ok(Vec::new());
    }
    let parents = db.development_ancestors(task, true)?;
    let root = parents.last().unwrap_or(task);
    let scout = root.source == "scout"
        && task.parent_id.is_none()
        && task
            .pending_decision()
            .is_some_and(|d| d["kind"] == "scout");
    // A continuation may retain the upstream checkout while owning a new root.
    // Its source receipt, including the workspace owner, is verified below.
    let data = &root.data;
    if (root.source != "local" && !scout)
        || (root.mode.is_brainstorming()
            && (data["brainstorm_channel"] != actor["channel"]
                || data["brainstorm_owner"] != actor["user_id"]))
        || (workspace::root_task_id(root) != root.id
            && data["workflow_source"]["task_id"] != data["workspace_root_id"])
        || rt.validate_workflow(task).is_err()
        || !db.step_available(task)?
    {
        return Ok(Vec::new());
    }
    for current in std::iter::once(task).chain(&parents) {
        if (current.parent_id.is_some() && current.source != "subtask")
            || current.require_current_workspace().is_err()
            || db.pending_guidance(current)?
            || !decision::pending_in(db, current)?.is_null()
            || !db.workflow_origin_matches(current, true)?
        {
            return Ok(Vec::new());
        }
    }
    continuation::require_source(db, task)?;
    publication::require_destination(rt, root)?;
    let cards = available(rt, db, task)?;
    if cards.is_empty() {
        return Ok(Vec::new());
    }
    let mut saved = json!({
        "protocol":"workflow.actions.v1", "project":rt.project_id, "policy":rt.settings.policy,
        "task":task, "parents":parents, "actor":actor,
    });
    let binding = digest(&saved);
    // Opening a shared checkout mirrors the new root's checkpoint back into
    // the source without a transition. It is not part of the approved input.
    // Only the launch card must survive this mirror write for idempotent retry.
    let mut resolved = Vec::with_capacity(cards.len());
    for card in cards {
        let token = if matches!(card.operation, Operation::Continue)
            && let Some(retention) = saved["task"]["data"]["worktree_retention"].as_object_mut()
        {
            retention.remove("child_checkpoints");
            card.token(&digest(&saved))
        } else {
            card.token(&binding)
        };
        resolved.push((token, card));
    }
    Ok(resolved)
}

/// Read current local operations. No token grants authority independently of the task.
pub fn list(rt: &Runtime, id: &str) -> Result<Vec<Value>> {
    rt.store.read(|db| {
        let task = db.get(id)?;
        ensure!(task.id == id, "请使用完整任务编号。");
        list_in(rt, db, &task)
    })
}

/// Project the task loaded from this same read transaction.
pub fn list_in(rt: &Runtime, db: &Db<'_>, task: &Task) -> Result<Vec<Value>> {
    let actor = brainstorming::local_actor()?;
    // An invalidated receipt leaves the task inspectable but read-only.
    let cards = match resolved(rt, db, task, &actor) {
        Ok(cards) => cards,
        Err(error) if crate::store::optional_read_failed(&error) => return Err(error),
        Err(_) => return Ok(Vec::new()),
    };
    Ok(cards
        .into_iter()
        .map(|(token, card)| {
            json!({
                "token":token, "label":crate::redact(&card.label), "detail":crate::redact(&card.detail),
                "input":card.input, "confirm":card.confirm,
            })
        })
        .collect())
}

/// Rebuild the same set under the task lock and an immediate transaction. Starting
/// an independent root has its own admission transaction which rechecks this source.
pub fn apply(rt: &Runtime, id: &str, token: &str, input: &Value) -> Result<Task> {
    let (task, launch) = rt.store.update(id, |db| {
        rt.guard()?;
        let task = db.get(id)?;
        ensure!(task.id == id, "请使用完整任务编号。");
        let mut actor = brainstorming::local_actor()?;
        let (_, card) = resolved(rt, db, &task, &actor)?
            .into_iter()
            .find(|(key, _)| key == token)
            .context("此操作已失效或无权执行，请刷新任务。")?;
        let text = card.input.validate(input)?;
        let updated = match card.operation {
            Operation::Decide {
                request,
                action,
                choice,
            } => db.brainstorm_decide(&task, request, action, choice, text, actor)?,
            Operation::Reply { request, choice } => {
                telegram::operator_reply(db, &task, request, choice, text, None)?
            }
            Operation::ApplyFiles(preview) => {
                actor["preview_digest"] = json!(preview);
                brainstorming::confirm_apply(db, &task, actor)?
            }
            Operation::Retry => db.retry(&task)?,
            Operation::Replan => engine::restart_plan(db, &task, "用户要求重新规划。", None)?,
            Operation::Revise => {
                let mut spec = task
                    .mode
                    .spec_from_text(text.context("请输入新的任务目标。")?)?;
                for key in ["constraints", "acceptance_criteria", "authorized_inputs"] {
                    if let Some(value) = task.spec.get(key) {
                        spec[key] = value.clone();
                    }
                }
                db.revise(&task, &spec, None)?
            }
            Operation::Continue => {
                return Ok((
                    task,
                    Some((
                        Path::new(string(input, "workflow")?),
                        text.context("请输入后续任务简报。")?,
                    )),
                ));
            }
        };
        Ok((updated, None))
    })?;
    match launch {
        Some((path, brief)) => continuation::start(rt, &task, path, brief),
        None => Ok(task),
    }
}

fn available<'a>(rt: &Runtime, db: &Db<'_>, task: &'a Task) -> Result<Vec<Card<'a>>> {
    let mut cards = Vec::new();
    let data = &task.data;
    if let Some(request) = task.pending_decision() {
        if task.mode.is_development() && data["brainstorm_prompt"].is_null() {
            prompts::operator(task, request, &mut cards)?;
        }
        return Ok(cards);
    }
    if let Some(prompt) = task.pending_brainstorm_prompt() {
        prompts::approval(db, task, prompt, &mut cards)?;
    } else if !data["brainstorm_prompt"].is_null() {
        // Applying an authorized preview retains the archived prompt until the write finishes.
        let applying = task.retryable()
            && data["block"]["resume"] == "brainstorm_export"
            && data["apply_authorization"]["digest"].is_string()
            && data["apply_authorization"]["digest"] == data["apply_preview"]["digest"];
        if !applying {
            return Ok(cards);
        }
    }
    if task.phase == "done" && task.parent_id.is_none() {
        if task.mode.is_brainstorming() {
            prompts::files(db, task, &mut cards)?;
        }
        if continuation::available(rt, db, task)? {
            cards.push(Card::new(
                Operation::Continue,
                "用成果启动工作流",
                "选择已保存的工作流副本并填写后续任务简报。新任务将引用本次成果。",
                Input::Workflow,
                true,
            ));
        }
    } else if cards.is_empty() {
        recovery(task, &mut cards);
    }
    Ok(cards)
}

fn recovery(task: &Task, cards: &mut Vec<Card<'_>>) {
    let data = &task.data;
    let block = &data["block"];
    let phase = if task.phase == "blocked" {
        if !task.retryable()
            || nonempty_text(&block["reason"]).is_none()
            || !block["decision"].is_null()
        {
            return;
        }
        block["resume"].as_str().unwrap_or_default()
    } else {
        task.phase.as_str()
    };
    let planning = match phase {
        "plan" | "implement" | "check" | "review" if task.mode.is_development() => true,
        "publish" | "ci" if task.mode.is_development() => false,
        "brainstorm_plan" | "brainstorm_export" | "brainstorm_publish"
            if task.mode.is_brainstorming() =>
        {
            false
        }
        "brainstorm_deferred"
            if task.phase == "brainstorm_deferred" && task.mode.is_brainstorming() =>
        {
            false
        }
        _ => return,
    };
    if task.phase == "blocked" {
        let detail =
            nonempty_text(&block["message"]).unwrap_or("从当前阻塞点恢复，重新核验所需条件。");
        cards.push(Card::new(
            Operation::Retry,
            task.recovery_action().unwrap_or("重试当前步骤"),
            detail,
            Input::None,
            true,
        ));
        if task.parent_id.is_none() && planning && data["pending_checkpoint_run"].is_null() {
            cards.push(Card::new(
                Operation::Replan,
                "重新规划",
                "保留当前目标和已确认的决定，重新生成计划并执行检查和审核。",
                Input::None,
                true,
            ));
        }
    }
    if task.parent_id.is_none() && task.issue.is_none() && data["pending_checkpoint_run"].is_null()
    {
        cards.push(Card::new(
            Operation::Revise,
            "修订任务目标",
            "输入完整的新目标。新修订保留原有约束和验收条件，重新规划并审核。",
            Input::Text,
            true,
        ));
    }
}
