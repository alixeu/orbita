//! Reply to a registered workflow request. The card supplies the task and
//! revision, the command names the request, and the backend owns all answers.
use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{Poll, STALE, Update, question_parts};
use crate::interaction::Address;
use crate::store::{StaleTask, Task};
use crate::workflow::decision;
use crate::{array_items, positive_id, string};

pub(super) fn waiting(task: &Task) -> bool {
    task.phase == "waiting"
        && task.data["waiting"]["kind"] == "decision"
        && task.require_current_workspace().is_ok()
}

fn requests(pending: &Value) -> &[Value] {
    if pending.is_null() {
        &[]
    } else if let Some(batch) = pending["requests"].as_array() {
        batch
    } else {
        std::slice::from_ref(pending)
    }
}

// A..Z, AA..AZ, ... Even long option lists use the same codes in both directions.
fn letter(mut index: usize) -> String {
    let mut code = String::new();
    loop {
        code.insert(0, (b'A' + (index % 26) as u8) as char);
        if index < 26 {
            return code;
        }
        index = index / 26 - 1;
    }
}

fn messages(task: &Task, request: &Value, context: &str) -> Result<Vec<Value>> {
    let id = string(request, "request_id")?;
    let mut text = format!("{} · {}", string(&task.spec, "title")?, &task.id[..8]);
    if let Some(role) = request["workflow_role"].as_str() {
        text.push_str(&format!(" · {role}"));
    }
    for (i, q) in array_items(&request["questions"]).enumerate() {
        let header = string(q, "header")?;
        let kind = if q["multiSelect"] == true {
            "多选"
        } else {
            "单选"
        };
        text.push_str(&format!("\n\n{}. {header}（{kind}）", i + 1));
        if array_items(&request["answers"]).any(|a| a["header"] == header) {
            text.push_str(" · 已回答");
            continue;
        }
        text.push_str(&format!("\n{}", string(q, "question")?));
        for (j, opt) in array_items(&q["options"]).enumerate() {
            text.push_str(&format!("\n{}. {}", letter(j), string(opt, "label")?));
            if let Some(detail) = opt["description"].as_str().filter(|s| !s.is_empty()) {
                text.push_str(&format!(" — {detail}"));
            }
        }
        text.push_str("\n| 其他（填写文字）");
    }
    let footer = format!(
        "\n\n请回复本条消息，首行填写\n/answer {id}\n从第二行起每题一行，可分次作答。单选如「1 B」，只填其他如「1 | 自定义」。多选如「2 A,B」，也可写「2 A,B | 补充说明」。"
    );
    let mut parts = question_parts(&text, Some(context), &footer);
    parts.last_mut().context("Empty decision card.")?["reply_markup"] =
        json!({"force_reply":true, "input_field_placeholder":"/answer 请求ID，换行填写题号和答案"});
    Ok(parts)
}

// Decode only the explicit syntax. The shared validator enforces single vs
// multiple choice, duplicate headers, and conflicts with earlier replies.
fn answers(request: &Value, body: &str) -> Option<Value> {
    let mut batch = Vec::new();
    for line in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let (number, answer) = line.split_once(char::is_whitespace)?;
        let index = number.parse::<usize>().ok()?.checked_sub(1)?;
        let q = request["questions"].get(index)?;
        let (choices, other) = match answer.split_once(['|', '｜']) {
            Some((_, text)) if text.trim().is_empty() => return None,
            Some((choices, text)) => (choices, Some(text.trim())),
            None => (answer, None),
        };
        let mut selected = Vec::new();
        if !choices.trim().is_empty() {
            for code in choices.split([',', '，']) {
                let (_, option) = array_items(&q["options"])
                    .enumerate()
                    .find(|(i, _)| letter(*i).eq_ignore_ascii_case(code.trim()))?;
                selected.push(&option["label"]);
            }
        }
        batch.push(json!({"header":q["header"],"selected":selected,"other":other}));
    }
    let answers = Value::Array(batch);
    decision::merge_answers(&request["questions"], &request["answers"], &answers).ok()?;
    Some(answers)
}

impl Poll<'_> {
    // Called under the same task lock as approval prompts. Only the final part
    // is a reply target. A refresh replaces that binding for this request.
    pub(super) fn notify_workflow(&self, task: &Task, refresh: &Value) -> Result<usize> {
        let rt = self.bot.rt;
        let pending = decision::pending(rt, task)?;
        let mut sent = 0;
        for request in requests(&pending) {
            let id = string(request, "request_id")?;
            let key = self.prompt_key(&task.id, id);
            let saved = self.meta(&key)?;
            let answered = array_items(&request["answers"]).len();
            let start = if saved["refresh"] == *refresh && saved["answered"] == answered {
                if positive_id(&saved["message_id"]).is_some() {
                    continue;
                }
                saved["parts"].as_u64().unwrap_or(0) as usize
            } else {
                0
            };
            let parts = messages(task, request, &self.context(task))?;
            let count = parts.len();
            for (i, fields) in parts.into_iter().enumerate().skip(start) {
                let message_id = self.send(fields)?;
                rt.store.write(|db| {
                    let mut receipt = json!({"parts":i+1,"refresh":refresh,"answered":answered});
                    if i + 1 == count {
                        receipt["message_id"] = json!(message_id);
                        let binding = json!({"purpose":"workflow_decision", "request_id":id,
                            "address":Address::new(task, String::new()), "revision":task.revision});
                        self.bind_card(db, message_id, binding, None)?;
                    }
                    db.set_meta(&key, &receipt)
                })?;
            }
            sent += 1;
        }
        Ok(sent)
    }

    pub(super) fn answer_workflow(
        &self,
        update: Update<'_>,
        message: &Value,
        actor: i64,
        arg: &str,
    ) -> Result<()> {
        let rt = self.bot.rt;
        let card = rt.store.read(|db| self.reply_card(db, message))?;
        let (id, body) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
        if card["purpose"] != "workflow_decision"
            || card["request_id"] != id
            || !message["forward_origin"].is_null()
            || positive_id(&message["message_id"]).is_none()
        {
            return self.acknowledge(update, Some(STALE));
        }
        let task_id = string(&card["address"], "task")?;
        let key = self.prompt_key(task_id, id);
        let completed = rt.store.update(task_id, |db| {
            let reject = |notice: &str| {
                self.record(db, update, Some(notice), None)?;
                Ok(None)
            };
            let saved = db.meta(&key)?;
            let task = db.get(task_id)?;
            if saved["message_id"] != message["reply_to_message"]["message_id"]
                || saved["refresh"] != db.meta(&self.refresh)?
                || self.reply_card(db, message)? != card
                || card["revision"] != task.revision
                || !waiting(&task)
            {
                return reject(STALE);
            }
            if db.pending_guidance(&task)? {
                return reject("本版的指导正在处理，请等待处理回执。");
            }
            let pending = decision::pending_in(db, &task)?;
            let Some(request) = requests(&pending).iter().find(|r| r["request_id"] == id) else {
                return reject(STALE);
            };
            let Some(batch) = answers(request, body) else {
                return reject("未保存。请检查题号、选项和单选限制，已回答的题目不能更改。发送 /pending 可查看剩余问题。");
            };
            let (receipt, complete) = decision::answer_in(db, &task, id, &batch)?;
            if receipt["answers"] != request["answers"] {
                db.event("telegram_decision_received", json!({"request_id":id, "operator_id":actor,
                    "chat_id":self.cfg.chat_id, "bot_id":self.id, "message_id":message["message_id"],
                    "update_id":update.id}), Some(&task), None)?;
            }
            let notice = if complete {
                "本次请求已答完。"
            } else {
                "已保存部分答案。发送 /pending 可查看剩余问题。"
            };
            self.record(db, update, Some(notice), None)?;
            Ok(complete.then_some(task))
        });
        // Let a stale transition roll back the entire answer before acknowledging it.
        match completed {
            Err(e) if e.is::<StaleTask>() => self.acknowledge(update, Some(STALE)),
            Err(e) => Err(e),
            Ok(task) => {
                if let Some(task) = task {
                    decision::sync(rt, &task);
                }
                Ok(())
            }
        }
    }
}
