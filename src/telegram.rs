//! Telegram task intake and decisions. The update cursor, answer and outbound actions share
//! a transaction. Network calls run outside database transactions.

use std::collections::VecDeque;
use std::fmt;
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::brainstorming::PublishTarget;
use crate::interaction::Kind;
use crate::settings::{TelegramSettings, literal};
use crate::store::{Db, Store, Task, TaskList, TaskMode};
use crate::{Runtime, now, patch, positive_id, process, redact, string};

mod digest;
mod gateway;
mod github_notices;
mod intake;
mod work;
mod workflow;

const STALE: &str = "此问题已处理或已更新。发送 /pending 可查看待决问题。";
const UPDATES: [&str; 2] = ["message", "callback_query"];
const APPROVE_PUSH: &str = "approve_push";
const FINAL_CARD_VERSION: i64 = 7;

// Final approval cards are authorized only by a verified GitHub publication receipt
// bound to the exact frozen draft version, source digest, and publication digest.
fn current_final_card(receipt: &Value, decision: &Value) -> bool {
    decision["kind"] == "final"
        && receipt["version"] == FINAL_CARD_VERSION
        && receipt["draft_version"] == decision["version"]
        && decision["digest"].is_string()
        && receipt["digest"] == decision["digest"]
        && receipt["publication_digest"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        && receipt["review_url"]
            .as_str()
            .is_some_and(|s| s.starts_with("https://github.com/"))
}

static CALLBACK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\Ad:([0-9a-f]{32}):([0-9a-f]{12}):([A-E]|text|approve|approve_push|revise|defer|reject)\z")
        .unwrap()
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[0-9]+:[A-Za-z0-9_-]+\z").unwrap());

#[derive(Debug)]
struct BotError {
    message: String,
    code: Option<i64>,
    retry: Option<i64>,
}

impl fmt::Display for BotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BotError {}

pub(crate) fn retry_after(error: &anyhow::Error) -> Option<i64> {
    error.downcast_ref::<BotError>()?.retry
}

fn rejection(error: &anyhow::Error) -> Option<i64> {
    error
        .downcast_ref::<BotError>()?
        .code
        .filter(|code| matches!(code, 400 | 403))
}

fn token(config: &TelegramSettings) -> Result<String> {
    let raw = if let Some(file) = config.token_file.as_ref() {
        let raw = std::fs::read_to_string(file)
            .map_err(|_| anyhow!("Cannot read telegram.token_file."))?;
        ensure!(raw.is_ascii(), "Cannot read telegram.token_file.");
        raw
    } else {
        std::env::var("ORBITA_TELEGRAM_TOKEN").unwrap_or_default()
    };
    let token = raw.trim();
    ensure!(
        TOKEN.is_match(token),
        "Set ORBITA_TELEGRAM_TOKEN or telegram.token_file to the bot token."
    );
    Ok(token.into())
}

fn api_result(method: &str, token: &str, bytes: &[u8]) -> Result<Value> {
    let mut body: Value = serde_json::from_slice(bytes)
        .map_err(|_| anyhow!("Telegram {method} failed to return a Bot API response."))?;
    if body["ok"] == true
        && let Some(result) = body.get_mut("result")
    {
        return Ok(result.take());
    }
    let description = body["description"]
        .as_str()
        .unwrap_or("Invalid response")
        .replace(token, "[redacted]");
    let description: String = redact(&description).chars().take(300).collect();
    Err(BotError {
        message: format!("Telegram {method}: {description}"),
        code: body["error_code"].as_i64(),
        retry: body["parameters"]["retry_after"]
            .as_i64()
            .filter(|n| *n > 0),
    }
    .into())
}

fn curl_request(token: &str, method: &str, fields: &Value) -> Result<(Command, String)> {
    // Keep the token and all message data out of argv. Quote each curl config value separately.
    let mut stdin = format!("url = \"https://api.telegram.org/bot{token}/{method}\"\n");
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.args([
        "--disable",
        "--silent",
        "--proto",
        "=https",
        "--header",
        "Content-Type: application/json",
        "--config",
        "-",
    ])
    .env_remove("ORBITA_TELEGRAM_TOKEN")
    .env_remove("PI_LOOP_TELEGRAM_TOKEN");
    stdin.push_str(&format!(
        "data-raw = {}\n",
        serde_json::to_string(&fields.to_string())?
    ));
    Ok((cmd, stdin))
}

fn request(rt: &Runtime, token: &str, method: &str, fields: &Value) -> Result<Value> {
    let (mut cmd, stdin) = curl_request(token, method, fields)?;
    let output = process::run(
        &mut cmd,
        Some(stdin.as_bytes()),
        Duration::from_secs(10),
        32 * 1024 * 1024,
        Some(&rt.stop),
    )
    .map_err(|_| anyhow!("Telegram {method} failed to return a Bot API response."))?;
    ensure!(
        output.status.success(),
        "Telegram {method} failed to return a Bot API response."
    );
    api_result(method, token, &output.stdout)
}

impl Runtime {
    fn telegram_guard(&self) -> Result<()> {
        self.guard()?;
        if let Some(owner) = self.store.read(|db| db.verified_telegram_owner())? {
            ensure!(
                self.settings.telegram.as_ref().is_some_and(|cfg| {
                    cfg.chat_id == owner && cfg.operators.as_slice() == [owner]
                }),
                "The configured destination or operators differ from the verified private owner."
            );
        }
        Ok(())
    }

    pub(crate) fn telegram_sync(&self) -> Result<Value> {
        self.telegram_guard()?;
        let config = self
            .settings
            .telegram
            .as_ref()
            .context("Configure [telegram] in .loop.toml to use the decision bot.")?;
        let token = token(config)?;
        Bot {
            rt: self,
            transport: &|method, fields| request(self, &token, method, fields),
        }
        .sync(&token)
    }
}

type Transport<'a> = dyn Fn(&str, &Value) -> Result<Value> + 'a;

struct Bot<'a> {
    rt: &'a Runtime,
    transport: &'a Transport<'a>,
}

impl Bot<'_> {
    fn call(&self, method: &str, fields: Value) -> Result<Value> {
        self.rt.telegram_guard()?;
        if matches!(method, "sendMessage" | "editMessageReplyMarkup") {
            ensure!(
                self.rt
                    .settings
                    .telegram
                    .as_ref()
                    .is_some_and(|cfg| fields["chat_id"].as_i64() == Some(cfg.chat_id)),
                "Outgoing messages require the configured Telegram chat ID."
            );
        }
        (self.transport)(method, &fields)
    }
}

impl<'a> Poll<'a> {
    fn new(bot: &'a Bot<'a>, id: i64, username: &'a str) -> Result<Self> {
        let cfg = bot
            .rt
            .settings
            .telegram
            .as_ref()
            .context("Missing Telegram binding.")?;
        Ok(Self {
            bot,
            cfg,
            id,
            username,
            cursor: format!("telegram:updates:{id}"),
            refresh: format!("telegram:refresh:{id}:{}", cfg.chat_id),
            delivery: format!("telegram:delivery:{id}:{}", cfg.chat_id),
        })
    }
}

fn human(sender: &Value) -> Option<i64> {
    if sender.get("is_bot").is_some_and(|bot| bot != false) {
        return None;
    }
    positive_id(&sender["id"])
}

pub(crate) fn operator_reply(
    db: &Db<'_>,
    task: &Task,
    decision_id: &str,
    choice: &str,
    text: Option<&str>,
    actor: Option<i64>,
) -> Result<Task> {
    task.require_current_workspace()?;
    let decision = task
        .pending_decision()
        .filter(|decision| decision["id"] == decision_id)
        .context("The decision does not match the current task revision.")?;
    let answer = if choice == "text" {
        literal(&json!(text), "operator reply", 4096)?
    } else {
        ensure!(text.is_none(), "Unknown decision option.");
        decision["options"][choice]
            .as_str()
            .context("Unknown decision option.")?
            .into()
    };
    let kind = decision["kind"].as_str().unwrap_or("task");
    let selected = json!({"id":decision_id, "kind":kind, "question":decision["question"],
                          "choice":choice, "text":answer, "revision":task.revision});
    let mut data = patch(
        &task.data,
        json!({"block":null,"decision":selected,"action_error":null}),
    );
    if data["decisions"].is_null() {
        data["decisions"] = json!([]);
    }
    data["decisions"]
        .as_array_mut()
        .context("Invalid decision history.")?
        .push(selected.clone());
    let mut phase = string(&task.data["block"], "resume")?;
    if kind == "scout" {
        match choice {
            "B" => phase = "cancelled",
            "text" => data["scout_notes"] = json!(answer),
            _ => (),
        }
    }
    let mut event = patch(&selected, json!({"phase":phase}));
    if let Some(actor) = actor {
        event["channel"] = json!("telegram");
        event["operator_id"] = json!(actor);
        event["issue_ack"] = json!(true);
    }
    db.transition(task, phase, "decision_answered", data, event, None, 0)
}

fn one_line(value: &str, limit: usize) -> String {
    redact(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

fn frozen_workflow_name(task: &Task) -> Option<&str> {
    task.workflow_definition().ok()?["name"].as_str()
}

fn task_heading(name: Option<&str>) -> String {
    match name {
        Some(name) => format!("工作流 {}", one_line(name, 48)),
        None => "任务".into(),
    }
}

fn pending_prompt(task: &Task) -> Option<&Value> {
    if task.require_current_workspace().is_err() {
        return None;
    }
    if task.data["brainstorm_channel"] == "local" && task.mode == TaskMode::Brainstorming {
        return task.pending_brainstorm_prompt();
    }
    task.pending_decision()
}

fn brainstorm_action<'a>(prompt: &Value, key: &'a str) -> Option<(&'a str, Option<&'a str>)> {
    match (prompt["kind"].as_str(), key) {
        (Some("direction"), _) if prompt["options"][key].is_object() => Some(("choose", Some(key))),
        (Some("final"), "approve") => Some(("approve", None)),
        (Some("direction" | "final"), "revise" | "defer" | "reject") => Some((key, None)),
        _ => None,
    }
}

fn selection_text(query: &Value, choice: &str) -> String {
    let label = match choice {
        "approve" => "批准定稿",
        APPROVE_PUSH => "定稿并推送",
        "revise" => "退回修订",
        "defer" => "暂缓",
        "reject" => "拒绝",
        _ => choice,
    };
    let actor = if query["message"]["chat"]["id"]
        .as_i64()
        .is_some_and(|id| id < 0)
    {
        query["from"]["first_name"]
            .as_str()
            .map(|name| name.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("用户（{}）", query["from"]["id"]))
    } else {
        "你".into()
    };
    format!("{actor}选择了「{label}」")
}

fn brainstorm_ack(action: &str, task: &Task) -> String {
    match action {
        "approve" => format!(
            "已批准定稿，待本地归档。发送 /btw {} 查看任务状态。",
            task.id
        ),
        "defer" if task.delivered_brainstorm() => {
            "方案已暂缓定稿。发送 /pending 可重新打开操作菜单。".into()
        }
        "defer" => "议题已暂缓。".into(),
        "reject" if task.delivered_brainstorm() => {
            "已记录不采纳这一版，方案和工作树仍保留。".into()
        }
        "reject" => "已拒绝当前方向，工作树仍保留。".into(),
        _ => "已确认决定，议题将继续。".into(),
    }
}

fn question_messages(
    task: &Task,
    decision: &Value,
    context: Option<&str>,
    publication: Option<&crate::store::Publication>,
) -> Result<Vec<Value>> {
    let brainstorming = task.mode == TaskMode::Brainstorming;
    if brainstorming {
        decision["version"]
            .as_i64()
            .context("Missing brainstorming decision identity.")?;
    }
    let mut header = format!("{} · {}", string(&task.spec, "title")?, &task.id[..8]);
    if let Some(issue) = task.issue {
        header.push_str(&format!(" · Issue #{issue}"));
    }
    let mut text = if let Some(pub_rec) = publication {
        let verdict = match pub_rec.review_verdict.as_deref() {
            Some("verified" | "approve") => "\n\n✅ 独立评审已通过",
            Some("revise") => "\n\n⚠️ 独立评审建议修订",
            _ => "",
        };
        let target_label = match pub_rec.target_type.as_str() {
            "discussion" => "GitHub Discussions · Ideas",
            _ => "GitHub Issues",
        };
        let summary = redact(pub_rec.telegram_summary.trim());
        format!(
            "{header}{verdict}\n\n{summary}\n\n📖 查看完整方案与图示：\n{target_label}\n{}",
            pub_rec.remote_url
        )
    } else {
        format!("{header}\n\n{}", string(decision, "question")?)
    };
    if task.data["deliverable_intent"]["kind"] == "staged_apply" {
        text.push_str(&format!(
            "\n\n批准定稿只归档。要按预览写入任务工作树，请用 /preview_apply {}",
            task.id
        ));
    }
    let is_final = publication.is_some();
    let id = string(decision, "id")?;
    let mut keyboard = Vec::new();
    let mut option = |key: &str, letter: Option<&str>, title: &str, detail: Option<&str>| {
        if !is_final {
            text.push_str("\n\n");
            if let Some(letter) = letter {
                text.push_str(&format!("{letter}. "));
            }
            text.push_str(title);
            if let Some(detail) = detail {
                text.push('\n');
                text.push_str(detail);
            }
        }
        let label_text = redact(title)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let short: String = label_text.chars().take(36).collect();
        let label = match letter {
            Some(letter) => format!("{letter} · {short}"),
            None => short,
        };
        keyboard.push(json!([{"text":label,"callback_data":format!("d:{}:{id}:{key}",task.id)}]));
    };
    if brainstorming {
        if decision["kind"] == "direction" {
            let options = decision["options"]
                .as_object()
                .context("Invalid direction options.")?;
            for (key, value) in options {
                let title = string(value, "title")?;
                option(key, Some(key), title, Some(string(value, "detail")?));
            }
        } else if is_final {
            option("approve", None, "批准定稿", None);
        }
        option("revise", None, "退回修订", None);
        option("defer", None, "暂缓", None);
        option("reject", None, "拒绝", None);
    } else {
        let options = decision["options"]
            .as_object()
            .context("Invalid decision options.")?;
        let letter = ["A", "B", "C", "D", "E", "F"]
            .into_iter()
            .find(|key| !options.contains_key(*key))
            .context("Too many decision options.")?;
        let action = if decision["kind"] == "scout" {
            "做，并补充注意事项"
        } else {
            "人工输入"
        };
        for (key, value) in options {
            let title = value.as_str().context("Invalid decision option.")?;
            option(key, Some(key), title, None);
        }
        option("text", Some(letter), action, None);
    }
    if is_final {
        keyboard[0]
            .as_array_mut()
            .expect("approval button row")
            .push(json!({
                "text":"定稿并推送","callback_data":format!("d:{}:{id}:{APPROVE_PUSH}",task.id)
            }));
    }
    let mut messages = question_parts(&text, context, "");
    messages.last_mut().context("Empty Telegram question.")?["reply_markup"] =
        json!({"inline_keyboard":keyboard});
    Ok(messages)
}

// Keep reply instructions intact on the final part, even for long questions.
fn question_parts(text: &str, context: Option<&str>, footer: &str) -> Vec<Value> {
    let text = redact(text);
    let prefix = context.map_or_else(String::new, |context| format!("{context}\n\n"));
    let budget = 4096 - prefix.encode_utf16().count() - footer.encode_utf16().count();
    let mut parts = if text.encode_utf16().count() <= budget {
        vec![text]
    } else {
        // Each Unicode scalar may use two UTF-16 code units.
        text.chars()
            .collect::<Vec<_>>()
            .chunks(budget / 2)
            .map(|part| part.iter().collect::<String>())
            .filter(|part| !part.trim().is_empty())
            .collect()
    };
    if let Some(last) = parts.last_mut() {
        last.push_str(footer);
    }
    parts.into_iter()
        .map(|text| json!({"text":format!("{prefix}{text}"),"link_preview_options":{"is_disabled":true}}))
        .collect()
}

// These keys and serialized action pairs are also read from existing Python databases.
struct Poll<'a> {
    bot: &'a Bot<'a>,
    cfg: &'a TelegramSettings,
    id: i64,
    username: &'a str,
    cursor: String,
    refresh: String,
    delivery: String,
}

#[derive(Clone, Copy)]
struct Update<'a> {
    id: i64,
    raw: &'a Value,
}

#[derive(Serialize, Deserialize)]
struct Delivery {
    update_id: i64,
    actions: VecDeque<(String, Value)>,
}

impl Poll<'_> {
    fn prompt_key(&self, task_id: &str, decision_id: &str) -> String {
        format!(
            "telegram:prompt:{}:{}:{task_id}:{decision_id}",
            self.id, self.cfg.chat_id
        )
    }

    fn meta(&self, key: &str) -> Result<Value> {
        self.bot.rt.store.meta(key)
    }

    fn same_chat(&self, message: &Value) -> bool {
        message["chat"]["id"].as_i64() == Some(self.cfg.chat_id)
    }

    fn actor(&self, sender: &Value, message: &Value) -> Option<i64> {
        human(sender).filter(|id| self.cfg.operators.contains(id) && self.same_chat(message))
    }

    fn bot_message(&self, message: &Value) -> Option<i64> {
        positive_id(&message["message_id"])
            .filter(|_| self.same_chat(message) && message["from"]["id"].as_i64() == Some(self.id))
    }

    fn send(&self, mut fields: Value) -> Result<i64> {
        fields
            .as_object_mut()
            .context("Invalid Telegram message fields.")?
            .entry("chat_id")
            .or_insert(json!(self.cfg.chat_id));
        let msg = self.bot.call("sendMessage", fields)?;
        self.message_receipt(&msg)
    }

    fn message_receipt(&self, msg: &Value) -> Result<i64> {
        positive_id(&msg["message_id"])
            .filter(|_| self.same_chat(msg))
            .context("Telegram returned an unexpected message receipt.")
    }

    fn context(&self, task: &Task) -> String {
        let rt = self.bot.rt;
        let project = rt
            .settings
            .github
            .as_ref()
            .map(|cfg| cfg.repository.as_str())
            .or_else(|| rt.root.file_name().and_then(|name| name.to_str()))
            .unwrap_or_else(|| rt.root.to_str().unwrap_or("本机项目"));
        let project: String = redact(project).chars().take(256).collect();
        format!(
            "项目 {project} · {}",
            task_heading(frozen_workflow_name(task))
        )
    }

    fn review_link_current(&self, db: &Db<'_>, task: &Task, receipt: &Value) -> Result<bool> {
        let Some(url) = receipt["review_url"].as_str() else {
            return Ok(false);
        };
        let Some(pub_digest) = receipt["publication_digest"].as_str() else {
            return Ok(false);
        };
        let Some(version) = receipt["draft_version"].as_i64() else {
            return Ok(false);
        };
        let Some(source_digest) = receipt["digest"].as_str() else {
            return Ok(false);
        };
        let Some(pub_rec) =
            db.verified_publication_for_version(&task.id, version, source_digest)?
        else {
            return Ok(false);
        };
        Ok(pub_rec.remote_url == url && pub_rec.publication_digest == pub_digest)
    }

    fn notify(&self, task_id: &str, refresh: &Value) -> Result<usize> {
        let store = &self.bot.rt.store;
        let lock = store.lock(task_id)?;
        let task = store.get(task_id)?;
        if workflow::waiting(&task) {
            return self.notify_workflow(&task, refresh);
        }
        let Some(decision) = pending_prompt(&task) else {
            return Ok(0);
        };
        let key = self.prompt_key(task_id, string(decision, "id")?);
        let saved = self.meta(&key)?;
        let deferred_notice = saved["deferred_notice_at"].clone();
        let final_card = task.mode == TaskMode::Brainstorming && decision["kind"] == "final";
        // Final brainstorming approval cards are sent ONLY after GitHub Editor
        // publishes and verifies the exact version and source digest.
        let publication = if final_card {
            let Some(version) = decision["version"].as_i64() else {
                return Ok(0);
            };
            let Some(source_digest) = decision["digest"].as_str() else {
                return Ok(0);
            };
            let Some(pub_rec) = store
                .read(|db| db.verified_publication_for_version(&task.id, version, source_digest))?
            else {
                return Ok(0);
            };
            Some(pub_rec)
        } else {
            None
        };
        let compatible = if final_card {
            let pub_rec = publication.as_ref().unwrap();
            current_final_card(&saved, decision)
                && saved["review_url"].as_str() == Some(pub_rec.remote_url.as_str())
                && saved["publication_digest"].as_str() == Some(pub_rec.publication_digest.as_str())
        } else {
            saved["version"] == 3
        };
        let mut receipt = if saved["refresh"] == *refresh && compatible {
            saved.clone()
        } else {
            Value::Null
        };
        if let Some(message_id) = positive_id(&receipt["message_id"]) {
            let deferred_at = &task.data["brainstorm_deferred_at"];
            if task.phase == "brainstorm_deferred"
                && deferred_at.is_i64()
                && deferred_notice != *deferred_at
            {
                let title = string(&task.spec, "title")?;
                let text = redact(&format!(
                    "{}\n\n{} · {}\n\n10 分钟未收到决定，已自动暂缓。点原问题的按钮即可继续，也可发送 /pending。",
                    self.context(&task),
                    title,
                    &task.id[..8]
                ));
                self.send(json!({"text":text,"reply_parameters":{"message_id":message_id,"allow_sending_without_reply":true}}))?;
                receipt["deferred_notice_at"] = deferred_at.clone();
                store.set_meta(&key, &receipt)?;
            }
            return Ok(0);
        }
        let start = receipt["parts"].as_u64().unwrap_or(0) as usize;
        let version = if final_card { FINAL_CARD_VERSION } else { 3 };
        if final_card {
            store.read(|db| db.require_delivery(&task, decision["id"].as_str()))?;
        }
        let messages = question_messages(
            &task,
            decision,
            Some(&self.context(&task)),
            publication.as_ref(),
        )?;
        let count = messages.len();
        for (i, fields) in messages.into_iter().enumerate().skip(start) {
            let message_id = self.send(fields)?;
            let mut receipt = json!({"version":version,"parts":i+1,"refresh":refresh});
            if let Some(pub_rec) = &publication {
                receipt["format"] = json!("github_link");
                receipt["draft_version"] = decision["version"].clone();
                receipt["digest"] = decision["digest"].clone();
                receipt["publication_digest"] = json!(pub_rec.publication_digest);
                receipt["review_url"] = json!(pub_rec.remote_url);
                receipt["verified_at"] = json!(pub_rec.verified_at);
            }
            if i + 1 == count {
                receipt["message_id"] = json!(message_id);
            }
            if !deferred_notice.is_null() {
                receipt["deferred_notice_at"] = deferred_notice.clone();
            }
            store.write(|db| {
                db.set_meta(&key, &receipt)?;
                if i + 1 == count {
                    self.bind_task_card(db, message_id, &task, None)?;
                    if let Some(pub_rec) = &publication {
                        db.mark_editor_jobs_notified(
                            &task.id,
                            pub_rec.source_version,
                            &pub_rec.source_digest,
                        )?;
                    }
                }
                Ok(())
            })?;
        }
        drop(lock);
        if final_card
            && !compatible
            && let Some(old) = positive_id(&saved["message_id"])
        {
            // The saved message ID already invalidates the old keyboard if this edit fails.
            let _ = self.bot.call("editMessageReplyMarkup",json!({"chat_id":self.cfg.chat_id,"message_id":old,"reply_markup":{"inline_keyboard":[]}}));
        }
        Ok(1)
    }

    fn record(
        &self,
        db: &Db<'_>,
        update: Update<'_>,
        notice: Option<&str>,
        keyboard: Option<i64>,
    ) -> Result<()> {
        self.record_actions(db, update, self.response_actions(update, notice, keyboard))
    }

    fn response_actions(
        &self,
        update: Update<'_>,
        notice: Option<&str>,
        keyboard: Option<i64>,
    ) -> VecDeque<(String, Value)> {
        let mut actions = VecDeque::new();
        if let Some(query_id) = update.raw["callback_query"]["id"].as_str() {
            let mut fields = json!({"callback_query_id":query_id});
            if let Some(text) = notice {
                fields["text"] = json!(text);
            }
            actions.push_back(("answerCallbackQuery".into(), fields));
        } else if let Some(text) = notice {
            actions.push_back((
                "sendMessage".into(),
                self.reply_fields(&update.raw["message"], text, Value::Null),
            ));
        }
        if let Some(id) = keyboard {
            actions.push_back(("editMessageReplyMarkup".into(), json!({"chat_id":self.cfg.chat_id,"message_id":id,"reply_markup":{"inline_keyboard":[]}})));
        }
        actions
    }

    fn record_actions(
        &self,
        db: &Db<'_>,
        update: Update<'_>,
        actions: VecDeque<(String, Value)>,
    ) -> Result<()> {
        let update_id = update.id;
        if !actions.is_empty() {
            db.set_meta(&self.delivery, &json!(Delivery { update_id, actions }))?;
        }
        db.set_meta(&self.cursor, &json!({"next":update_id + 1,"at":now()}))
    }

    fn acknowledge(&self, update: Update<'_>, notice: Option<&str>) -> Result<()> {
        self.bot
            .rt
            .store
            .write(|db| self.record(db, update, notice, None))
    }

    fn deliver(&self) -> Result<()> {
        self.deliver_from(&self.bot.rt.store)
    }

    fn deliver_from(&self, store: &Store) -> Result<()> {
        let pending = store.meta(&self.delivery)?;
        if pending.is_null() || pending.as_object().is_some_and(|obj| obj.is_empty()) {
            return Ok(());
        }
        let mut pending: Delivery = serde_json::from_value(pending)?;
        while let Some((method, mut fields)) = pending.actions.pop_front() {
            let thread_id = positive_id(&fields["message_thread_id"]);
            let binding = fields
                .as_object_mut()
                .and_then(|object| object.remove("_work_binding"));
            let result = match method.as_str() {
                "sendMessage" => self.send(fields).map(Some),
                "answerCallbackQuery" | "editMessageReplyMarkup" => {
                    self.bot.call(&method, fields).map(|_| None)
                }
                _ => bail!("Invalid pending Telegram action."),
            };
            let (sent, rejected) = match result {
                Ok(sent) => (sent, None),
                Err(e) => (None, Some(rejection(&e).ok_or(e)?)),
            };
            store.write(|db| {
                if let (Some(sent), Some(binding)) = (sent, binding) {
                    if let Some(fingerprint) = binding["assignment_fingerprint"].as_str() {
                        db.set_meta(
                            &format!("telegram:task-receipt:{fingerprint}"),
                            &json!(sent),
                        )?;
                    }
                    self.bind_card(db, sent, binding, thread_id)?;
                }
                if let Some(code) = rejected {
                    db.event(
                        "telegram_delivery_unavailable",
                        json!({"update_id":pending.update_id,"method":method,"code":code}),
                        None,
                        None,
                    )?;
                }
                let remaining = if pending.actions.is_empty() {
                    Value::Null
                } else {
                    json!(pending)
                };
                db.set_meta(&self.delivery, &remaining)
            })?;
        }
        Ok(())
    }

    fn request_text(
        &self,
        task: &Task,
        decision: &Value,
        query: &Value,
        actor: i64,
        mut receipt: Value,
        choice: &str,
    ) -> Result<Value> {
        let query_id = string(query, "id")?;
        let actor = actor.to_string();
        if receipt["inputs"][&actor]["callback"] == query_id {
            return Ok(receipt);
        }
        let (prompt, hint) = if choice == APPROVE_PUSH {
            (
                "请回复这条消息，输入「推送 仓库相对目录」，例如「推送 docs/tech」。用「推送 .」按原路径更新。确认后在独立任务分支和临时 Worktree 提交本版文档及定稿回执并推送到 origin，不会自动迁移旧文件。",
                "推送 docs/tech",
            )
        } else if decision["kind"] == "scout" {
            (
                "请回复这条消息，写下处理时要注意的事项。发送后 Pi 将开始规划。",
                "输入注意事项",
            )
        } else {
            (
                "请回复这条消息，写下你的决定。发送后 Pi 将按你的答复继续。",
                "输入你的决定",
            )
        };
        let text = format!(
            "{}\n\n{} · {}\n\n{prompt}",
            self.context(task),
            string(&task.spec, "title")?,
            &task.id[..8]
        );
        let text = if choice == APPROVE_PUSH {
            format!(
                "{}，等待确认目录。\n\n{text}",
                selection_text(query, choice)
            )
        } else {
            text
        };
        let mut fields = self.reply_fields(&query["message"], &text, Value::Null);
        fields["reply_markup"] = json!({"force_reply":true,"input_field_placeholder":hint});
        let id = self.send(fields)?;
        let mut input = json!({"callback":query_id,"message_id":id});
        if choice == APPROVE_PUSH {
            input["selection"] = json!(choice);
        }
        receipt["inputs"][actor] = input;
        Ok(receipt)
    }

    fn choose(&self, update: Update<'_>) -> Result<()> {
        let query = &update.raw["callback_query"];
        let message = &query["message"];
        let (Some(actor), Some(query_id)) =
            (self.actor(&query["from"], message), query["id"].as_str())
        else {
            return self.acknowledge(update, None);
        };
        if let Some(action) = query["data"]
            .as_str()
            .filter(|action| action.starts_with("w:"))
        {
            return self.choose_work(update, actor, message, action);
        }
        let stale = || self.acknowledge(update, Some(STALE));
        let (Some(caps), Some(keyboard)) = (
            query["data"]
                .as_str()
                .and_then(|data| CALLBACK.captures(data)),
            self.bot_message(message),
        ) else {
            return stale();
        };
        let (task_id, decision_id, choice) = (&caps[1], &caps[2], &caps[3]);
        let key = self.prompt_key(task_id, decision_id);
        let store = &self.bot.rt.store;
        let matches_keyboard =
            |receipt: &Value| positive_id(&receipt["message_id"]) == Some(keyboard);
        if !matches_keyboard(&self.meta(&key)?) {
            return stale();
        }
        let _lock = store.lock(task_id)?;
        let receipt = self.meta(&key)?;
        if !matches_keyboard(&receipt) {
            return stale();
        }
        let task = store.get(task_id)?;
        let Some(decision) = pending_prompt(&task).filter(|d| d["id"] == decision_id) else {
            return store.write(|db| self.record(db, update, Some(STALE), Some(keyboard)));
        };
        let brainstorming = task.mode == TaskMode::Brainstorming;
        let final_keyboard = (brainstorming && decision["kind"] == "final").then_some(keyboard);
        if final_keyboard.is_some() && !current_final_card(&receipt, decision) {
            return stale();
        }
        if brainstorming
            && matches!(choice, "approve" | APPROVE_PUSH)
            && (final_keyboard.is_none()
                || !store.read(|db| self.review_link_current(db, &task, &receipt))?)
        {
            return store.write(|db| {
                self.record(
                    db,
                    update,
                    Some("该版本的 GitHub 发布已变更或不可用，请发送 /pending 刷新卡片。"),
                    final_keyboard,
                )
            });
        }
        let publish = brainstorming && decision["kind"] == "final" && choice == APPROVE_PUSH;
        if publish || (!brainstorming && choice == "text") {
            let result = self.request_text(&task, decision, query, actor, receipt, choice);
            return store.write(|db| {
                let notice = match result {
                    Ok(receipt) => {
                        db.set_meta(&key, &receipt)?;
                        "请回复刚发出的输入提示。"
                    }
                    Err(e) => {
                        let code = rejection(&e).ok_or(e)?;
                        db.event(
                            "telegram_input_unavailable",
                            json!({"update_id":update.id,"decision_id":decision_id,"code":code}),
                            Some(&task),
                            None,
                        )?;
                        "无法发送输入提示。请发送 /pending 后重试。"
                    }
                };
                self.record(db, update, Some(notice), final_keyboard)
            });
        }
        if brainstorming {
            let Some((action, option)) = brainstorm_action(decision, choice) else {
                return stale();
            };
            return store.write(|db| {
                if action == "approve" && !self.review_link_current(db,&task,&receipt)? {
                    return self.record(db,update,Some(STALE),final_keyboard);
                }
                if db.pending_guidance(&task)? {
                    self.record(
                        db,
                        update,
                        Some("本版的指导正在处理，请等待处理回执。"),
                        final_keyboard,
                    )?;
                    return Ok(());
                }
                let identity = json!({"channel":"telegram","user_id":actor,"chat_id":self.cfg.chat_id,
                    "bot_id":self.id,"message_id":keyboard,"callback_query_id":query_id,"selection":choice});
                db.brainstorm_decide(&task, decision_id, action, option, None, identity)?;
                let notice = brainstorm_ack(action, &task);
                let mut actions = self.response_actions(update, Some(&notice), Some(keyboard));
                if final_keyboard.is_some() {
                    let text = format!("{}\n{notice}", selection_text(query, choice));
                    actions.push_back(("sendMessage".into(), self.reply_fields(message, &text, Value::Null)));
                }
                self.record_actions(db, update, actions)
            });
        }
        if decision["options"].get(choice).is_none() {
            return stale();
        }
        let ended = store.write(|db| {
            let updated = operator_reply(db, &task, decision_id, choice, None, Some(actor))?;
            let notice = if updated.phase == "cancelled" {
                "已跳过这个巡检问题。".into()
            } else {
                format!("已选择 {choice}，任务将继续。")
            };
            self.record(db, update, Some(&notice), Some(keyboard))?;
            Ok(updated.terminal())
        })?;
        if ended {
            let _ = self.bot.rt.cleanup_ended_worktrees();
        }
        Ok(())
    }

    fn text_reply(&self, update: Update<'_>, message: &Value, actor: i64) -> Result<bool> {
        let reply = &message["reply_to_message"];
        let Some(id) = self.bot_message(reply).filter(|_| {
            reply["forward_origin"].is_null()
                && positive_id(&reply["message_thread_id"])
                    == positive_id(&message["message_thread_id"])
        }) else {
            return Ok(false);
        };
        let actor_key = actor.to_string();
        let matches_reply =
            |receipt: &Value| positive_id(&receipt["inputs"][&actor_key]["message_id"]) == Some(id);
        let store = &self.bot.rt.store;
        let waiting = store.read(|db| db.pending_decisions())?;
        for pending in waiting {
            let Some(decision) = pending_prompt(&pending) else {
                continue;
            };
            let decision_id = string(decision, "id")?;
            let key = self.prompt_key(&pending.id, decision_id);
            let receipt = self.meta(&key)?;
            if !matches_reply(&receipt) {
                continue;
            }
            if pending.mode == TaskMode::Brainstorming
                && decision["kind"] == "final"
                && !current_final_card(&receipt, decision)
            {
                self.acknowledge(update, Some(STALE))?;
                return Ok(true);
            }
            let publication =
                (receipt["inputs"][&actor_key]["selection"] == APPROVE_PUSH).then(|| {
                    let rt = self.bot.rt;
                    let directory = message["text"]
                        .as_str()
                        .and_then(|text| text.trim().strip_prefix("推送 "))
                        .context("需要明确的推送指令")?;
                    PublishTarget::new(&rt.root, &rt.settings, &pending, directory)
                });
            store.update(&pending.id, |db| {
                let task = db.get(&pending.id)?;
                let Some(decision) = pending_prompt(&task).filter(|d| d["id"] == decision_id) else {
                    return self.record(db, update, Some(STALE), None);
                };
                let receipt = db.meta(&key)?;
                if !matches_reply(&receipt) {
                    return self.record(db, update, None, None);
                }
                if let Some(publication) = publication {
                    if task.mode != TaskMode::Brainstorming
                        || !current_final_card(&receipt, decision)
                        || !self.review_link_current(db,&task,&receipt)?
                        || receipt["inputs"][&actor_key]["selection"] != APPROVE_PUSH
                    {
                        return self.record(db, update, Some(STALE), None);
                    }
                    if db.pending_guidance(&task)? {
                        return self.record(db, update, Some("本版的指导正在处理，请等待处理回执。"), None);
                    }
                    let target = match publication {
                        Ok(target) => target,
                        Err(error) => {
                            let reason: String = redact(&error.to_string()).chars().take(200).collect();
                            return self.record(db, update, Some(&format!("定稿尚未记录。{reason}。请检查 origin 或回复「推送 docs/tech」这样的指令。")), None);
                        }
                    };
                    let identity = json!({"channel":"telegram","user_id":actor,"chat_id":self.cfg.chat_id,
                        "bot_id":self.id,"message_id":message["message_id"],"message_thread_id":message["message_thread_id"]});
                    let approved = db.brainstorm_approve_and_push(&task, decision_id, None, target, identity)?;
                    let publication = &approved.data["brainstorm_publication"];
                    let branch = string(publication, "branch")?;
                    let directory = string(publication, "directory")?;
                    let notice = format!("已批准定稿。Loop 将归档并推送到 origin/{branch}。\n目录 {directory}");
                    return self.record(db, update, Some(&notice), None);
                }
                let brainstorming = task.mode == TaskMode::Brainstorming;
                let limit = if brainstorming { 4000 } else { 4096 };
                let Ok(reply) = literal(&message["text"], "operator reply", limit) else {
                    return self.record(
                        db,
                        update,
                        Some(&format!("请回复原输入提示，发送 1 至 {limit} 个字符的文字。")),
                        None,
                    );
                };
                let notice = if brainstorming {
                    if db.pending_guidance(&task)? {
                        return self.record(db, update, Some("本版的指导正在处理，请等待处理回执。"), None);
                    }
                    let selection = &receipt["inputs"][&actor_key]["selection"];
                    let Some((action, choice)) = selection.as_str().and_then(|key| brainstorm_action(decision, key)) else {
                        return self.record(db, update, Some(STALE), None);
                    };
                    let identity = json!({"channel":"telegram","user_id":actor,
                        "chat_id":self.cfg.chat_id,"bot_id":self.id,"message_id":message["message_id"]});
                    // Only the approval button can authorize a final draft.
                    if action == "approve" {
                        return self.record(db, update, Some(STALE), None);
                    }
                    db.brainstorm_decide(&task, decision_id, action, choice, Some(&reply), identity)?;
                    brainstorm_ack(action, &task)
                } else {
                    operator_reply(db, &task, decision_id, "text", Some(&reply), Some(actor))?;
                    if decision["kind"] == "scout" {
                        "已记录注意事项，任务进入规划。".into()
                    } else {
                        "已收到你的答复，任务将继续。".into()
                    }
                };
                self.record(
                    db,
                    update,
                    Some(&notice),
                    positive_id(&receipt["message_id"]),
                )
            })?;
            return Ok(true);
        }
        Ok(false)
    }

    fn receive(&self, update: Update<'_>) -> Result<()> {
        let message = &update.raw["message"];
        let Some(actor) = self.actor(&message["from"], message) else {
            return self.acknowledge(update, None);
        };
        let is_reply = !message["reply_to_message"].is_null();
        if is_reply && self.text_reply(update, message, actor)? {
            return Ok(());
        }
        let text = message["text"].as_str().unwrap_or_default().trim_start();
        let (command, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let (name, mention) = command.split_once('@').unwrap_or((command, ""));
        let addressed = mention.is_empty() || mention.eq_ignore_ascii_case(self.username);
        if !addressed && name.starts_with('/') {
            return self.acknowledge(update, None);
        }
        if name == "/answer" && is_reply {
            return self.answer_workflow(update, message, actor, arg.trim_start());
        }
        if name == "/list" && addressed {
            return self.offer_task_tree(update, message, actor);
        }
        let work = match name {
            "/follow" if addressed => Some((Kind::Ask, arg.trim_start())),
            "/btw" if addressed => Some((Kind::Btw, arg.trim_start())),
            _ => None,
        };
        if (work.is_some() || is_reply) && self.receive_work(update, message, actor, work)? {
            return Ok(());
        }
        self.acknowledge(update, None)
    }

    fn request_pending(&self, update: Update<'_>, message: &Value) -> Result<()> {
        self.bot.rt.store.write(|db| {
            db.set_meta(&self.refresh, &json!({"update":update.id,"at":now()}))?;
            if !db
                .pending_decisions()?
                .iter()
                .any(|task| workflow::waiting(task) || pending_prompt(task).is_some())
            {
                return self.work_reply(db, update, message, "当前没有待决问题。", Value::Null);
            }
            self.record(db, update, None, None)
        })
    }

    fn flush_questions(&self) -> Result<usize> {
        let waiting = self
            .bot
            .rt
            .store
            .read(|db| db.task_ids(TaskList::Decisions))?;
        let refresh = self.meta(&self.refresh)?;
        let mut sent = 0;
        for id in waiting {
            sent += self.notify(&id, &refresh)?;
        }
        Ok(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::spec_from_text;
    use crate::store::decision_block;
    use crate::test_support::assert_error;
    use std::{cell::RefCell, path::Path};
    use tempfile::{TempDir, tempdir};

    mod delivery_cases;
    mod digest_cases;
    mod github_notice_cases;
    mod intake_cases;
    mod publication_cases;
    mod report_cases;
    mod work_cases;
    mod workflow_cases;

    const GROUP: &str = "[telegram]\nchat_id=-123\noperator_ids=[84,85]\n";

    fn seed_verified_publication(rt: &Runtime, task: &Task) -> Result<()> {
        let latest = rt.store.get(&task.id)?;
        let prompt = latest
            .pending_brainstorm_prompt()
            .context("Missing pending brainstorming prompt for fixture publication")?;
        let version = prompt["version"]
            .as_i64()
            .context("Missing fixture version.")?;
        rt.store.write(|db| {
            let source = crate::github_editor::context::source(db, &latest)?;
            assert_eq!(prompt["digest"], source.base_digest);
            db.upsert_publication(&crate::store::NewPublication {
                task_id: latest.id.clone(),
                repository: "owner/repo".into(),
                target_type: "discussion".into(),
                remote_id: Some("D_fixture".into()),
                remote_number: Some(1),
                remote_url: "https://github.com/owner/repo/discussions/1".into(),
                source_version: version,
                source_digest: source.digest,
                publication_digest: format!("pub-fixture-{version}"),
                title: string(&latest.spec, "title")?.to_owned(),
                telegram_summary: "Concise editorial summary for approval.".into(),
                review_verdict: Some("verified".into()),
                assets_json: "[]".into(),
                verified_at: Some(now()),
            })
        })?;
        Ok(())
    }
    const CURSOR: &str = "telegram:updates:30";
    const DELIVERY: &str = "telegram:delivery:30:-123";

    fn runtime(root: &Path, telegram: &str) -> Result<Runtime> {
        const PROJECT: &str = "[project]\nallowed_paths=['src/**']\n[checks.unit]\nargv=['true']\n";
        crate::test_support::local_runtime(root, &format!("{PROJECT}{telegram}"))
    }

    fn fixture() -> Result<(TempDir, Runtime)> {
        let dir = tempdir()?;
        let rt = runtime(dir.path(), GROUP)?;
        Ok((dir, rt))
    }

    fn blocked(rt: &Runtime, question: &str, options: Value) -> Result<Task> {
        rt.store.write(|db| {
            let task = db.add_description("Fix duplicate orders")?;
            let block = decision_block("plan", task.revision, question, options, "task");
            db.test_transition(
                &task,
                "blocked",
                "decision_requested",
                json!({"block":block}),
                block["decision"].clone(),
            )
        })
    }

    fn gateway_store(rt: &Runtime) -> Result<Store> {
        Store::open_inbox(&rt.state_home.join("telegram-test"))
    }

    fn select_project(rt: &Runtime, thread: Option<i64>) -> Result<()> {
        let project = &rt.project_id;
        gateway_store(rt)?.set_meta(
            &intake::session_key(30, -123, thread, 84),
            &json!({"project":project,"nonce":"","screen":"menu"}),
        )
    }

    fn poll_with(rt: &Runtime, transport: impl Fn(&str, &Value) -> Result<Value>) -> Result<Value> {
        Bot {
            rt,
            transport: &transport,
        }
        .sync_projects(&gateway_store(rt)?, [], 30)
    }

    #[derive(Default)]
    struct Fake {
        updates: RefCell<Vec<Value>>,
        messages: RefCell<Vec<Value>>,
        calls: RefCell<Vec<(String, Value)>>,
    }

    impl Fake {
        fn call(&self, method: &str, fields: &Value) -> Result<Value> {
            self.calls
                .borrow_mut()
                .push((method.into(), fields.clone()));
            Ok(match method {
                "getMe" => json!({"id":30,"username":"fixture_bot"}),
                "getUpdates" => {
                    let offset = fields["offset"].as_i64().unwrap_or(0);
                    Value::Array(
                        self.updates
                            .borrow()
                            .iter()
                            .filter(|u| u["update_id"].as_i64().unwrap() >= offset)
                            .cloned()
                            .collect(),
                    )
                }
                "sendMessage" => {
                    let mut messages = self.messages.borrow_mut();
                    let msg = patch(
                        fields,
                        json!({"message_id":messages.len()+1,"chat":{"id":fields["chat_id"]},"from":{"id":30}}),
                    );
                    messages.push(msg.clone());
                    msg
                }
                "answerCallbackQuery" | "editMessageReplyMarkup" => json!(true),
                _ => panic!("unexpected method {method}"),
            })
        }

        fn sync(&self, rt: &Runtime) -> Result<Value> {
            poll_with(rt, |method, fields| self.call(method, fields))
        }

        fn throttle(
            &self,
            rt: &Runtime,
            method: &str,
            delay: i64,
            after_messages: Option<usize>,
        ) -> Result<Value> {
            poll_with(rt, |called, fields| {
                if called == method
                    && after_messages.is_none_or(|n| self.messages.borrow().len() == n)
                {
                    let error =
                        json!({"ok":false, "error_code":429, "parameters":{"retry_after":delay}});
                    return api_result(called, "fixture", &serde_json::to_vec(&error)?);
                }
                self.call(called, fields)
            })
        }

        fn push(&self, item: Value) {
            let mut updates = self.updates.borrow_mut();
            let id = updates.len() + 1;
            updates.push(patch(&item, json!({"update_id":id})));
        }

        fn click(&self, message: &Value, user: i64, button: usize) {
            let id = self.updates.borrow().len() + 1;
            self.push(json!({"callback_query":{"id":id.to_string(),"from":{"id":user},"message":message,
                                               "data":message["reply_markup"]["inline_keyboard"][button][0]["callback_data"]}}));
        }

        fn message(&self, chat: i64, actor: i64, text: &str, reply: Option<&Value>) {
            let id = self.updates.borrow().len() + 1000;
            self.push(json!({"message":{"chat":{"id":chat},"from":{"id":actor},"text":text,"message_id":id,"reply_to_message":reply}}));
        }

        fn last_message(&self) -> Value {
            self.messages.borrow().last().unwrap().clone()
        }
    }

    #[test]
    fn start_opens_project_picker_and_pending_refreshes_selected_project() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let fake = Fake::default();
        fake.message(-123, 84, "/start@other_bot", None);
        fake.push(json!({"message":{"chat":{"id":-123},"from":{"id":84},
            "text":"/start@fixture_bot","message_id":2000,"message_thread_id":23}}));
        assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
        assert_eq!(fake.messages.borrow().len(), 1);
        let welcome = fake.last_message();
        let text = string(&welcome, "text")?;
        for command in [
            "/start", "/project", "/pending", "/list", "/follow", "/btw", "/cancel",
        ] {
            assert!(
                text.lines()
                    .any(|line| line.split_whitespace().next() == Some(command)),
                "missing help for {command}"
            );
        }
        assert_eq!(welcome["message_thread_id"], 23);
        assert_eq!(welcome["reply_parameters"]["message_id"], 2000);

        fake.click(&welcome, 84, 0);
        fake.sync(&rt)?;
        let menu = fake.last_message();
        assert_eq!(menu["message_thread_id"], 23);
        assert_eq!(
            menu["reply_markup"]["inline_keyboard"][0][0]["text"],
            "任务列表"
        );
        for command in ["/task", "/brainstorm"] {
            assert!(!text.contains(command));
            assert!(!menu["reply_markup"].to_string().contains(command));
        }

        blocked(&rt, "Which scope should we use?", json!({"A":"Small"}))?;
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        fake.click(&menu, 84, 1);
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        assert!(string(&fake.last_message(), "text")?.contains("Which scope should we use?"));
        Ok(())
    }

    #[test]
    fn existing_brainstorming_prompt_resumes_from_telegram_after_restart() -> Result<()> {
        let (dir, rt) = fixture()?;
        let task = rt.store.write(|db| {
            let spec = crate::brainstorming::spec_from_text("Explore the morning report")?;
            let task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
            let prompt = json!({
                "id":"11060fc5621b", "kind":"direction", "version":1,
                "question":"How should a partial report be published?", "resume_step":"synthesize",
                "options":{"A":{"title":"Publish on time", "detail":"Mark missing sources."}}
            });
            db.test_transition(
                &task,
                "brainstorm_wait",
                "work_step",
                patch(
                    &task.data,
                    json!({"brainstorm_prompt":prompt,"research_ideas":["existing research"]}),
                ),
                json!({}),
            )
        })?;
        let fake = Fake::default();
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        let question = fake.last_message();
        assert!(string(&question, "text")?.contains("· 工作流 brainstorming"));
        assert!(string(&question, "text")?.starts_with("项目 "));
        assert!(string(&question, "text")?.contains("Mark missing sources."));
        rt.defer_overdue_brainstorming(task.ready_at + 599)?;
        assert_eq!(rt.store.get(&task.id)?.phase, "brainstorm_wait");
        rt.defer_overdue_brainstorming(task.ready_at + 600)?;
        let deferred = rt.store.get(&task.id)?;
        assert_eq!(deferred.phase, "brainstorm_deferred");
        assert_eq!(
            deferred.pending_brainstorm_prompt(),
            task.pending_brainstorm_prompt()
        );
        assert!(rt.store.read(|db| db.next())?.is_none());
        fake.sync(&rt)?;
        let notice = fake.last_message();
        assert!(string(&notice, "text")?.contains("已自动暂缓"));
        assert_eq!(
            notice["reply_parameters"]["message_id"],
            question["message_id"]
        );
        fake.sync(&rt)?;
        assert_eq!(fake.last_message(), notice);
        drop(rt);

        let rt = runtime(dir.path(), GROUP)?;
        fake.click(&question, 86, 0);
        fake.sync(&rt)?;
        assert_eq!(rt.store.get(&task.id)?.phase, "brainstorm_deferred");
        fake.click(&question, 84, 0);
        fake.sync(&rt)?;
        assert_eq!(fake.last_message(), notice);
        let resumed = rt.store.get(&task.id)?;
        assert_eq!(resumed.phase, "brainstorm_plan");
        assert_eq!(resumed.data["work_state"]["step"], "synthesize");
        assert_eq!(resumed.data["research_ideas"], json!(["existing research"]));
        let decision = &resumed.data["brainstorm_decision"];
        assert_eq!(decision["request_id"], "11060fc5621b");
        assert_eq!(decision["choice"], "A");
        assert_eq!(decision["actor"]["channel"], "telegram");
        assert_eq!(decision["actor"]["user_id"], 84);
        assert!(decision["reason"].is_null());
        assert_eq!(rt.store.read(|db| db.next())?, Some(resumed.clone()));
        fake.click(&question, 84, 0);
        fake.sync(&rt)?;
        assert_eq!(rt.store.get(&task.id)?, resumed);
        Ok(())
    }

    #[test]
    fn telegram_approval_exports_the_frozen_draft() -> Result<()> {
        let dir = tempdir()?;
        let rt = crate::test_support::local_runtime(
            dir.path(),
            &format!("[project]\nbrainstorming_only=true\n{GROUP}"),
        )?;
        let task = rt.store.write(|db| {
            let spec = crate::brainstorming::spec_from_text("Review a frozen draft")?;
            let mut task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
            let documents = json!({
                "proposal.md":"Frozen proposal",
                "loop-manifest.json":json!({"format":1,"base":"base","summary":"","paths":["proposal.md"],"citations":[]}).to_string()
            });
            task.data["brainstorm_documents"] = documents.clone();
            let draft = crate::brainstorming::draft(&task)?;
            let hash = draft.split('`').nth(1).context("Missing draft digest.")?;
            let prompt = json!({"id":"abcdef123456", "kind":"final", "version":1,
                "question":"Approve?", "digest":hash, "documents":documents});
            crate::brainstorming::test_delivery(db, &task, &prompt)
        })?;
        seed_verified_publication(&rt, &task)?;
        let fake = Fake::default();
        fake.message(-123, 84, "/task Should not create a development task", None);
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        assert_eq!(
            rt.store.read(|db| db.task_ids(TaskList::All))?,
            std::slice::from_ref(&task.id)
        );
        let question = fake.last_message();
        let prompt = string(&question, "text")?;
        assert!(prompt.contains("https://github.com/owner/repo/discussions/1"));
        assert!(prompt.contains("Concise editorial summary"));
        fake.click(&question, 84, 0);
        fake.sync(&rt)?;
        let approved = rt.store.get(&task.id)?;
        assert!(approved.data["brainstorm_decision"]["reason"].is_null());
        assert!(approved.data["brainstorm_export"].is_null());
        let calls = fake.calls.borrow();
        let (_, ack) = calls
            .iter()
            .find(|(method, _)| method == "answerCallbackQuery")
            .context("Missing approval receipt")?;
        let notice = string(ack, "text")?;
        assert!(notice.contains("待本地归档"), "{notice}");
        assert!(notice.contains(&format!("/btw {}", task.id)));
        assert!(notice.chars().count() <= 200);
        drop(calls);
        assert_eq!(approved.phase, "brainstorm_export");
        assert_eq!(
            approved.data["brainstorm_decision"]["digest"],
            task.data["brainstorm_digest"]
        );
        assert!(rt.tick()?);
        let finished = rt.store.get(&task.id)?;
        assert_eq!(finished.phase, "done");
        let export = Path::new(string(&finished.data, "brainstorm_export")?);
        assert_eq!(
            std::fs::read_to_string(export.join("proposal.md"))?,
            "Frozen proposal"
        );
        let receipt_path = export.join("decision.md");
        let receipt = std::fs::read_to_string(&receipt_path)?;
        assert!(receipt.contains("- 决策来源 Telegram\n"));
        assert_eq!(crate::brainstorming::export(&finished, export)?, export);
        let copy = export.with_file_name("copy");
        crate::brainstorming::export(&finished, &copy)?;
        assert_eq!(std::fs::read_to_string(copy.join("decision.md"))?, receipt);
        std::fs::write(&receipt_path, receipt.replace("`84`", "`85`"))?;
        assert!(crate::brainstorming::export(&finished, export).is_err());
        std::fs::write(&receipt_path, &receipt)?;
        std::fs::write(export.join("proposal.md"), "Forged proposal")?;
        assert!(crate::brainstorming::export(&finished, export).is_err());
        Ok(())
    }

    #[test]
    fn delivered_telegram_proposal_remains_available_after_deferring_approval() -> Result<()> {
        let dir = tempdir()?;
        let rt = crate::test_support::local_runtime(
            dir.path(),
            &format!("[project]\nbrainstorming_only=true\n{GROUP}"),
        )?;
        let task = rt.store.write(|db| {
            let spec = crate::brainstorming::spec_from_text("Review a delivered proposal")?;
            let mut task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
            let documents = json!({
                "proposal.md":"proposal",
                "loop-manifest.json":json!({"format":1,"base":"base","summary":"","paths":["proposal.md"],"citations":[]}).to_string()
            });
            task.data["brainstorm_documents"] = documents.clone();
            let draft = crate::brainstorming::draft(&task)?;
            let hash = draft.split('`').nth(1).context("Missing draft digest")?;
            let prompt = json!({"id":"abcdef123456", "kind":"final", "version":1,
                "question":"方案已交付", "digest":hash, "documents":documents, "optional":true});
            crate::brainstorming::test_delivery(db, &task, &prompt)
        })?;
        seed_verified_publication(&rt, &task)?;
        let fake = Fake::default();
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        let card = fake.last_message();
        assert!(string(&card, "text")?.contains("https://github.com/owner/repo/discussions/1"));
        fake.click(&card, 84, 2);
        fake.sync(&rt)?;
        let confirmation = fake.last_message();
        assert!(string(&confirmation, "text")?.contains("用户（84）选择了「暂缓」"));
        assert_eq!(
            confirmation["reply_parameters"]["message_id"],
            card["message_id"]
        );
        let deferred = rt.store.get(&task.id)?;
        assert_eq!(deferred.phase, "done");
        assert!(deferred.pending_brainstorm_prompt().is_some());
        assert!(fake.calls.borrow().iter().any(|(method, fields)| {
            method == "editMessageReplyMarkup"
                && fields["message_id"] == card["message_id"]
                && fields["reply_markup"]["inline_keyboard"] == json!([])
        }));
        assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
        select_project(&rt, None)?;
        // Deferral is a new source event. The same draft needs a fresh verified receipt.
        fake.message(-123, 84, "/pending@fixture_bot", None);
        assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
        assert_eq!(rt.store.get(&task.id)?, deferred);
        seed_verified_publication(&rt, &deferred)?;
        fake.message(-123, 84, "/pending@fixture_bot", None);
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        let refreshed = fake.last_message();
        assert_ne!(refreshed["message_id"], card["message_id"]);
        fake.click(&refreshed, 84, 0);
        fake.sync(&rt)?;
        assert_eq!(rt.store.get(&task.id)?.phase, "brainstorm_export");
        Ok(())
    }

    #[test]
    fn private_owner_is_checked_before_polling_and_writes() -> Result<()> {
        let (dir, rt) = fixture()?;
        rt.store.event(
            "telegram_owner_bound",
            json!({"chat_type":"private","operator_id":84}),
            None,
            None,
        )?;
        for config in [
            GROUP,
            "",
            "[telegram]\nchat_id=85",
            "[telegram]\nchat_id=84\noperator_ids=[84,85]",
        ] {
            let rt = runtime(dir.path(), config)?;
            let bot = Bot {
                rt: &rt,
                transport: &|_, _| panic!("unexpected Telegram call"),
            };
            assert_error(rt.telegram_sync(), "verified private owner");
            assert!(bot.sync("30:fixture-owner-guard").is_err());
        }
        let rt = runtime(dir.path(), "[telegram]\nchat_id=84")?;
        let fake = Fake::default();
        let bot = Bot {
            rt: &rt,
            transport: &|m, f| fake.call(m, f),
        };
        let calls = fake.calls.borrow().len();
        assert!(bot.call("sendMessage", json!({"chat_id":-123})).is_err());
        assert_eq!(fake.calls.borrow().len(), calls);
        Ok(())
    }

    #[test]
    fn assignment_replay_recovers_existing_task_and_fingerprint_receipt() -> Result<()> {
        let (dir, rt) = intake_cases::bound_fixture(TaskMode::Development)?;
        let fake = Fake::default();
        select_project(&rt, None)?;
        fake.message(-123, 99, "/task wrong sender", None);
        fake.message(84, 84, "/task wrong chat", None);
        fake.message(-123, 84, "/task@other_bot wrong bot", None);
        fake.push(json!({"message":{"chat":{"id":-123},"from":{"id":84,"is_bot":true},"text":"/task from bot","message_id":99}}));
        fake.push(json!({"message":{"chat":{"id":-123},"from":{"id":84},"text":"/task@Fixture_Bot 修复\n保留原接口。","message_id":916}}));
        gateway_store(&rt)?.set_meta(CURSOR, &json!({"next":60000,"at":now()-86400}))?;
        fake.sync(&rt)?;
        let preview = fake.last_message();
        assert_eq!(fake.messages.borrow().len(), 1);
        assert!(rt.store.read(|db| db.all(false))?.is_empty());
        fake.click(&preview, 84, 0);
        let result = poll_with(&rt, |m, f| {
            let response = fake.call(m, f)?;
            ensure!(m != "sendMessage", "response lost after delivery");
            Ok(response)
        });
        assert!(result.is_err());
        assert_eq!(rt.store.meta(CURSOR)?["next"], 7);
        let rt = runtime(dir.path(), GROUP)?;
        fake.sync(&rt)?;
        let tasks = rt.store.read(|db| db.all(false))?;
        assert_eq!(tasks.len(), 1);
        let task = &tasks[0];
        assert_eq!(task.source, "telegram");
        assert_eq!(task.spec["objective"], "修复\n保留原接口。");
        let fingerprint = "c4f35672e1cd92ecce62a19883ffef0eb1fae3bdee675ab3866bdc3c4c3250e8";
        assert_eq!(task.fingerprint.as_deref(), Some(fingerprint));
        assert_eq!(
            rt.store
                .meta(&format!("telegram:task-receipt:{fingerprint}"))?,
            3
        );
        fake.click(&preview, 84, 0);
        fake.sync(&rt)?;
        assert_eq!(fake.messages.borrow().len(), 3);
        assert_eq!(
            fake.messages.borrow()[1]["text"],
            fake.last_message()["text"]
        );
        assert_eq!(fake.last_message()["reply_parameters"]["message_id"], 916);
        let events = rt.store.task_events(task, "telegram_task_received", 10)?;
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0]["data"],
            json!({"operator_id":84,"bot_id":30,"chat_id":-123,"message_id":916})
        );
        Ok(())
    }

    #[test]
    fn replies_require_the_latest_keyboard_its_actor_and_its_authoring_bot() -> Result<()> {
        let (dir, rt) = fixture()?;
        let task = blocked(
            &rt,
            "How should duplicates be handled?",
            json!({"A":"Keep","B":"Skip"}),
        )?;
        let decision = task
            .pending_decision()
            .context("Expected operator decision.")?;
        let key = format!(
            "telegram:prompt:30:-123:{}:{}",
            task.id,
            string(decision, "id")?
        );
        // A keyboard written by an earlier schema has no text binding. Republish it once.
        rt.store
            .set_meta(&key, &json!({"message_id":777,"parts":1,"refresh":null}))?;
        let fake = Fake::default();
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        let question = fake.last_message();
        assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
        fake.click(&patch(&question, json!({"message_id":777})), 84, 0);
        fake.click(&question, 100, 0);
        fake.click(&patch(&question, json!({"from":{"id":31}})), 84, 0);
        fake.click(&patch(&question, json!({"chat":{"id":-456}})), 84, 0);
        fake.click(&question, 84, 2);
        fake.sync(&rt)?;
        let old = fake.last_message();
        assert_eq!(old["reply_markup"]["force_reply"], true);
        assert_eq!(
            old["reply_parameters"]["message_id"],
            question["message_id"]
        );
        let ack = fake
            .calls
            .borrow()
            .iter()
            .find(|(m, f)| m == "answerCallbackQuery" && f["callback_query_id"] == "2")
            .unwrap()
            .1
            .clone();
        assert!(ack.get("text").is_none());
        rt.store.set_meta(CURSOR, &json!({}))?;
        let rt = runtime(dir.path(), GROUP)?;
        fake.sync(&rt)?;
        assert_eq!(fake.messages.borrow().len(), 2);
        select_project(&rt, None)?;
        fake.message(-123, 84, "/pending@fixture_bot", None);
        fake.sync(&rt)?;
        let question = fake.last_message();
        fake.click(&question, 84, 2);
        fake.sync(&rt)?;
        let prompt = fake.last_message();
        fake.message(-123, 84, "/task superseded prompt", Some(&old));
        fake.message(-123, 85, "other operator", Some(&prompt));
        fake.message(-124, 84, "wrong chat", Some(&prompt));
        fake.message(
            -123,
            84,
            "foreign prompt",
            Some(&patch(&prompt, json!({"chat":{"id":-124}}))),
        );
        fake.message(
            -123,
            84,
            "other bot",
            Some(&patch(&prompt, json!({"from":{"id":31}}))),
        );
        fake.message(-123, 84, "  ", Some(&prompt));
        fake.sync(&rt)?;
        assert!(rt.store.get(&task.id)?.pending_decision().is_some());
        assert!(string(&fake.last_message(), "text")?.contains("1 至 4096"));
        let text = "/task 是文档示例。\n保留它。";
        fake.message(-123, 84, text, Some(&prompt));
        fake.message(-123, 84, "/task expired prompt", Some(&prompt));
        fake.click(&question, 85, 1);
        let writer = rusqlite::Connection::open(&rt.store.path)?;
        writer.busy_timeout(Duration::ZERO)?;
        poll_with(&rt, |m, f| {
            writer.execute_batch("BEGIN IMMEDIATE; ROLLBACK")?;
            fake.call(m, f)
        })?;
        let tasks = rt.store.read(|db| db.all(false))?;
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].data["decision"]["text"], text);
        assert_eq!(tasks[0].phase, "plan");
        let events = rt.store.task_events(&task, "decision_answered", 10)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["data"]["operator_id"], 84);
        assert_eq!(events[0]["data"]["channel"], "telegram");
        Ok(())
    }

    #[test]
    fn decision_cursor_and_each_delivery_survive_rollback_throttling_and_restart() -> Result<()> {
        let (dir, rt) = fixture()?;
        let task = blocked(&rt, "Handle duplicate?", json!({"A":"Keep","B":"Skip"}))?;
        let fake = Fake::default();
        fake.sync(&rt)?;
        let keyboard = fake.last_message();
        fake.click(&keyboard, 84, 1);
        rt.store.write(|db| Ok(db.execute_batch("CREATE TRIGGER fail_cursor BEFORE INSERT ON metadata WHEN NEW.key='telegram:updates:30' BEGIN SELECT RAISE(ABORT,'before cursor commit'); END")?))?;
        assert!(fake.sync(&rt).is_err());
        rt.store.read(|db| {
            assert!(db.get(&task.id)?.pending_decision().is_some());
            assert!(db.task_events(&task, "decision_answered", 10)?.is_empty());
            assert!(db.meta(DELIVERY)?.is_null());
            assert!(db.meta(CURSOR)?.is_null());
            Ok(())
        })?;
        rt.store
            .write(|db| Ok(db.execute_batch("DROP TRIGGER fail_cursor")?))?;
        let error = fake
            .throttle(&rt, "answerCallbackQuery", 17, None)
            .unwrap_err();
        assert_eq!(retry_after(&error), Some(17));
        assert_eq!(rt.store.meta(CURSOR)?["next"], 2);
        assert_eq!(rt.store.get(&task.id)?.data["decision"]["choice"], "B");
        fake.updates.borrow_mut().clear();
        let rt = runtime(dir.path(), "[telegram]\nchat_id=84")?;
        fake.sync(&rt)?;
        assert_eq!(
            fake.calls
                .borrow()
                .iter()
                .filter(|(m, _)| m == "answerCallbackQuery")
                .count(),
            0
        );
        let rt = runtime(dir.path(), GROUP)?;
        let result = poll_with(&rt, |m, f| {
            ensure!(m != "editMessageReplyMarkup", "interrupted");
            fake.call(m, f)
        });
        assert!(result.is_err());
        let remaining = rt.store.meta(DELIVERY)?;
        assert_eq!(
            remaining,
            json!({"update_id":1,"actions":[["editMessageReplyMarkup",{"chat_id":-123,"message_id":keyboard["message_id"],"reply_markup":{"inline_keyboard":[]}}]]})
        );
        let rt = runtime(dir.path(), GROUP)?;
        fake.sync(&rt)?;
        fake.sync(&rt)?;
        let calls = fake.calls.borrow();
        let mut acks = calls.iter().filter(|(m, _)| m == "answerCallbackQuery");
        assert!(string(&acks.next().unwrap().1, "text")?.contains("已选择 B"));
        assert!(acks.next().is_none());
        assert_eq!(
            calls
                .iter()
                .filter(|(m, _)| m == "editMessageReplyMarkup")
                .count(),
            1
        );
        assert!(rt.store.meta(DELIVERY)?.is_null());
        assert_eq!(
            rt.store.task_events(&task, "decision_answered", 10)?.len(),
            1
        );
        Ok(())
    }

    #[test]
    fn unconfirmed_prompts_ignore_commands_and_pending_replies_stay_with_their_bot() -> Result<()> {
        let (dir, rt) = fixture()?;
        let task = blocked(&rt, "Handle duplicate?", json!({"A":"Keep"}))?;
        let fake = Fake::default();
        fake.sync(&rt)?;
        fake.click(&fake.last_message(), 84, 1);
        let result = poll_with(&rt, |m, f| {
            let response = fake.call(m, f)?;
            ensure!(
                f["reply_markup"]["force_reply"] != true,
                "lost ForceReply receipt"
            );
            Ok(response)
        });
        assert!(result.is_err());
        let unconfirmed = fake.last_message();
        let rt = runtime(dir.path(), GROUP)?;
        fake.sync(&rt)?;
        let confirmed = fake.last_message();
        assert_ne!(confirmed["message_id"], unconfirmed["message_id"]);
        fake.message(-123, 84, "/task stray command", Some(&unconfirmed));
        fake.message(-123, 84, "keep the original receipt", Some(&confirmed));
        let error = fake.throttle(&rt, "sendMessage", 3, None).unwrap_err();
        assert_eq!(retry_after(&error), Some(3));
        rt.store.read(|db| {
            assert_eq!(db.all(false)?.len(), 1);
            assert_eq!(
                db.get(&task.id)?.data["decision"]["text"],
                "keep the original receipt"
            );
            assert_eq!(db.meta(DELIVERY)?["actions"][0][0], "sendMessage");
            assert_eq!(db.meta(CURSOR)?["next"], 4);
            Ok(())
        })?;
        fake.updates.borrow_mut().clear();
        let sent = fake.messages.borrow().len();
        Bot {
            rt: &rt,
            transport: &|m, f| {
                if m == "getMe" {
                    return Ok(json!({"id":31,"username":"another_bot"}));
                }
                fake.call(m, f)
            },
        }
        .sync_projects(&gateway_store(&rt)?, [], 31)?;
        assert_eq!(fake.messages.borrow().len(), sent);
        let rt = runtime(dir.path(), GROUP)?;
        fake.sync(&rt)?;
        fake.sync(&rt)?;
        assert_eq!(fake.messages.borrow().len(), sent + 1);
        assert_eq!(fake.last_message()["text"], "已收到你的答复，任务将继续。");
        assert!(rt.store.meta(DELIVERY)?.is_null());
        Ok(())
    }

    #[test]
    fn rejected_prompts_and_expired_callbacks_allow_the_next_assignment() -> Result<()> {
        let (_dir, rt) = intake_cases::bound_fixture(TaskMode::Development)?;
        let task = blocked(&rt, "Handle duplicate?", json!({"A":"Keep"}))?;
        let fake = Fake::default();
        fake.sync(&rt)?;
        fake.click(&fake.last_message(), 84, 1);
        select_project(&rt, None)?;
        fake.message(-123, 84, "/task next assignment", None);
        poll_with(&rt, |m, f| {
            if f["reply_markup"]["force_reply"] == true {
                return api_result(m, "fixture", br#"{"ok":false,"error_code":403}"#);
            }
            if m == "answerCallbackQuery" {
                return api_result(m, "fixture", br#"{"ok":false,"error_code":400}"#);
            }
            fake.call(m, f)
        })?;
        rt.store.read(|db| {
            assert!(db.get(&task.id)?.pending_decision().is_some());
            assert_eq!(db.task_events(&task, "telegram_input_unavailable", 10)?[0]["data"]["code"],403);
            assert_eq!(db.events(None,10,None,Some("telegram_delivery_unavailable"))?[0]["data"]["code"],400);
            assert_eq!(gateway_store(&rt)?.meta(CURSOR)?["next"], 3);
            assert_eq!(db.all(false)?.len(), 1);
            Ok(())
        })?;
        fake.click(&fake.last_message(), 84, 0);
        fake.sync(&rt)?;
        assert_eq!(
            rt.store.read(|db| db.all(false))?[1].spec["title"],
            "next assignment"
        );
        Ok(())
    }

    #[test]
    fn multipart_unicode_questions_resume_at_the_first_unconfirmed_part() -> Result<()> {
        let (dir, rt) = fixture()?;
        let options: serde_json::Map<_, _> = ["A", "B", "C", "D", "E"]
            .into_iter()
            .map(|k| (k.into(), format!("{}{k}", "🌱".repeat(599)).into()))
            .collect();
        let task = blocked(&rt, &"🌱".repeat(2500), Value::Object(options))?;
        let key = format!(
            "telegram:prompt:30:-123:{}:{}",
            task.id,
            string(
                task.pending_decision()
                    .context("Expected multipart question.")?,
                "id"
            )?
        );
        let fake = Fake::default();
        let error = fake.throttle(&rt, "sendMessage", 9, Some(1)).unwrap_err();
        assert_eq!(retry_after(&error), Some(9));
        assert_eq!(
            rt.store.meta(&key)?,
            json!({"version":3,"parts":1,"refresh":null})
        );
        let rt = runtime(dir.path(), GROUP)?;
        assert_eq!(fake.sync(&rt)?["questions_sent"], 1);
        assert_eq!(fake.sync(&rt)?["questions_sent"], 0);
        let messages = fake.messages.borrow();
        let rendered: String = messages
            .iter()
            .map(|m| m["text"].as_str().unwrap())
            .collect();
        assert_eq!(rendered.matches('🌱').count(), 2500 + 5 * 599);
        assert!(
            messages
                .iter()
                .all(|m| m["text"].as_str().unwrap().encode_utf16().count() <= 4096)
        );
        assert_eq!(
            messages
                .iter()
                .filter(|m| m.get("reply_markup").is_some())
                .count(),
            1
        );
        let keyboard = messages.last().unwrap()["reply_markup"]["inline_keyboard"]
            .as_array()
            .unwrap();
        assert!(
            keyboard
                .iter()
                .all(|r| r[0]["callback_data"].as_str().unwrap().len() <= 64)
        );
        assert_eq!(keyboard.last().unwrap()[0]["text"], "F · 人工输入");
        Ok(())
    }

    #[test]
    fn scout_answers_bind_to_revision_and_keep_notes_and_history() -> Result<()> {
        let (_dir, rt) = fixture()?;
        rt.store.write(|db| {
            let spec = spec_from_text("Fix duplicate orders")?;
            let data = json!({"agent_workflow":crate::workflow::builtin(TaskMode::Development)?});
            let (task, _) = db.add(&spec, "scout", None, None, None, data.clone())?;
            let old = string(
                task.pending_decision()
                    .context("Expected scout question.")?,
                "id",
            )?;
            let revised = db.revise(&task, &spec, None)?;
            assert!(operator_reply(db, &revised, old, "A", None, Some(84)).is_err());
            let id = string(
                revised
                    .pending_decision()
                    .context("Expected revised question.")?,
                "id",
            )?;
            assert!(operator_reply(db, &revised, id, "C", None, None).is_err());
            let accepted =
                operator_reply(db, &revised, id, "text", Some("  保留签名。  "), Some(84))?;
            assert_eq!(accepted.phase, "plan");
            assert_eq!(accepted.data["scout_notes"], "保留签名。");
            assert_eq!(
                accepted.data["decisions"],
                json!([accepted.data["decision"]])
            );
            assert_eq!(accepted.data["decision"]["revision"], revised.revision);
            let (second, _) = db.add(&spec, "scout", None, None, None, data)?;
            let id = string(
                second
                    .pending_decision()
                    .context("Expected second question.")?,
                "id",
            )?;
            assert_eq!(
                operator_reply(db, &second, id, "B", None, None)?.phase,
                "cancelled"
            );
            Ok(())
        })
    }

    #[test]
    fn request_keeps_token_and_message_off_argv_and_redacts_bot_errors() -> Result<()> {
        let token = "123:unit-fixture";
        let fields = json!({"chat_id":84,"text":"line\n\"\\\r\t\u{0000}url = fake"});
        let (cmd, stdin) = curl_request(token, "sendMessage", &fields)?;
        assert!(
            !cmd.get_args()
                .any(|arg| arg.to_string_lossy().contains(token)
                    || arg.to_string_lossy().contains("fake"))
        );
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "ORBITA_TELEGRAM_TOKEN" && v.is_none())
        );
        let mut lines = stdin.lines();
        assert!(lines.next().unwrap().contains(token));
        let payload: String =
            serde_json::from_str(lines.next().unwrap().strip_prefix("data-raw = ").unwrap())?;
        assert_eq!(serde_json::from_str::<Value>(&payload)?, fields);
        assert!(lines.next().is_none());
        for bytes in [
            format!("https://api.telegram.org/bot{token}/getMe"),
            json!({"ok":false,"error_code":429,"description":token,"parameters":{"retry_after":7}})
                .to_string(),
        ] {
            let error = api_result("getMe", token, bytes.as_bytes()).unwrap_err();
            assert!(!format!("{error:#}").contains(token));
        }
        Ok(())
    }
}
