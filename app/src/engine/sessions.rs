use crate::chat::Chat;
use anyhow::{Context, Result};
use orbita::workflow::chat::{self, ChatOutcome, ChatStream};
pub use orbita::workflow::chat::{InvitationContext, todo_links};
use serde_json::Value;
use std::path::Path;

pub fn source_history(dir: &Path, root: &str, source: &str) -> Result<Chat> {
    let history = chat::source_history(dir, root, source).context("无法读取来源会话。")?;
    Ok(serde_json::from_value(history)?)
}

pub fn team_template(path: &Path) -> Result<Value> {
    orbita::workflow::config::load(path).context("无法读取团队模板。")
}

pub fn set_team(
    dir: &Path,
    thread: Option<&str>,
    selection: Option<(&Value, &[String])>,
) -> Result<Chat> {
    let history = chat::set_team(dir, thread, selection).context("无法更新会话团队。")?;
    Ok(serde_json::from_value(history)?)
}

pub fn set_library_team(
    dir: &Path,
    thread: Option<&str>,
    snapshot: &Value,
    ids: &[String],
) -> Result<Chat> {
    let history =
        chat::set_library_team(dir, thread, snapshot, ids).context("无法应用协作库成员。")?;
    Ok(serde_json::from_value(history)?)
}

pub enum Reply {
    Turn(Chat, Option<anyhow::Error>),
    Stopped(Chat),
}

pub enum Input<'a> {
    Message(&'a str),
    Invite {
        text: &'a str,
        recipients: &'a [String],
        expected: InvitationContext<'a>,
    },
    Answer(&'a Value),
    Resume,
}

pub fn turn(
    dir: &Path,
    stream: ChatStream,
    id: Option<&str>,
    model: Option<&str>,
    input: Input<'_>,
    suggest: bool,
) -> Result<Reply> {
    // Reserve a thread so a failed first send can resume persisted input.
    let new: Option<Chat> = if id.is_none() {
        Some(serde_json::from_value(chat::turn(
            dir, None, None, None, None, false,
        )?)?)
    } else {
        None
    };
    let thread = id.or_else(|| new.as_ref().map(|c| c.id.as_str()));
    let result = match input {
        Input::Message(message) => stream.turn(dir, thread, model, Some(message), None, suggest),
        Input::Invite {
            text,
            recipients,
            expected,
        } => stream
            .invite(
                dir,
                thread.context("请先应用团队。")?,
                model,
                text,
                recipients,
                expected,
            )
            .context("点名发送失败，请在「团队」中刷新会话，核对收件人、模型与运行记录。"),
        Input::Answer(answer) => stream.turn(dir, thread, model, None, Some(answer), suggest),
        Input::Resume => stream.turn(dir, thread, model, None, None, suggest),
    };
    match result {
        Ok(ChatOutcome::Completed(data)) => Ok(Reply::Turn(serde_json::from_value(data)?, None)),
        Ok(ChatOutcome::Stopped(data)) => Ok(Reply::Stopped(serde_json::from_value(data)?)),
        Err(error) => match new {
            Some(chat) => Ok(Reply::Turn(chat, Some(error))),
            None => Err(error),
        },
    }
}

fn receipt(value: &serde_json::Value, session: &str) -> anyhow::Result<&'static str> {
    anyhow::ensure!(
        !session.is_empty() && value["session_id"] == session,
        "会话回执不匹配，请刷新记录。"
    );
    match value["delivery"].as_str() {
        Some("saved") => Ok("已保存，等待 Pi 排队"),
        Some("queued") => Ok("已排队，等待会话接收"),
        Some("observed") => Ok("会话已接收"),
        Some("deferred") => Ok("会话已推迟接收"),
        _ => anyhow::bail!("无法确认追问状态，请刷新记录。"),
    }
}

pub fn send(
    project: &Path,
    root: &str,
    task: &str,
    revision: i64,
    session: &str,
    text: &str,
    request: &str,
) -> Result<&'static str> {
    anyhow::ensure!(project.canonicalize()? == project, "项目目录已更改。");
    let result = orbita::Runtime::open(project)?
        .send_session_message(root, task, revision, session, text, request)?;
    anyhow::ensure!(
        result["root_id"] == root
            && result["task_id"] == task
            && result["revision"] == revision
            && result["request_id"] == request,
        "追问回执与当前任务不匹配。"
    );
    receipt(&result, session)
}
