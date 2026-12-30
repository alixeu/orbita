use std::collections::{BTreeMap, HashMap, VecDeque};

use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};

use super::{CALLBACK, Poll, Update, rejection};
use crate::interaction::{Address, Kind, Origin, looks_like_address};
use crate::settings::literal;
use crate::store::{Db, Task};
use crate::task_summary::{RowId, Tree};
use crate::{Runtime, id, patch, positive_id, redact, string};

fn thread(message: &Value) -> Option<i64> {
    positive_id(&message["message_thread_id"])
}

fn bound(kind: &str, address: &Address) -> Value {
    json!({"purpose":kind,"address":address})
}

impl Db<'_> {
    pub(crate) fn recover_telegram_work(&self) -> Result<()> {
        self.execute(
            "UPDATE telegram_work SET state='queued' WHERE state='running'",
            [],
        )?;
        Ok(())
    }
}

impl Poll<'_> {
    pub(super) fn card_key(&self, message_id: i64) -> String {
        format!(
            "telegram:card:{}:{}:{message_id}",
            self.id, self.cfg.chat_id
        )
    }

    pub(super) fn bind_card(
        &self,
        db: &Db<'_>,
        message_id: i64,
        mut binding: Value,
        thread_id: Option<i64>,
    ) -> Result<()> {
        binding["thread_id"] = thread_id.into();
        db.set_meta(&self.card_key(message_id), &binding)
    }

    pub(super) fn bind_task_card(
        &self,
        db: &Db<'_>,
        message_id: i64,
        task: &Task,
        thread_id: Option<i64>,
    ) -> Result<()> {
        self.bind_card(
            db,
            message_id,
            bound("task", &Address::new(task, String::new())),
            thread_id,
        )
    }

    fn reference_id(&self, reference: &Value, message: &Value) -> Option<i64> {
        self.bot_message(reference).filter(|_| {
            thread(reference) == thread(message) && reference["forward_origin"].is_null()
        })
    }

    pub(super) fn owns_reference(
        &self,
        reference: &Value,
        message: &Value,
        actor: i64,
        action: Option<&str>,
    ) -> Result<bool> {
        let Some(id) = self.reference_id(reference, message) else {
            return Ok(false);
        };
        self.bot.rt.store.read(|db| {
            let binding = db.meta(&self.card_key(id))?;
            if !binding.is_null() && positive_id(&binding["thread_id"]) == thread(message) {
                return Ok(true);
            }
            if let Some(caps) = action.and_then(|data| CALLBACK.captures(data)) {
                return Ok(db.meta(&self.prompt_key(&caps[1], &caps[2]))?["message_id"].as_i64() == Some(id));
            }
            if action.is_some() {
                return Ok(false);
            }
            let prompt_keys = self.prompt_key("*", "*");
            Ok(db.scalar("SELECT EXISTS(
                SELECT 1 FROM metadata AS receipt WHERE receipt.key GLOB ?1 AND (
                    json_extract(receipt.value,'$.message_id')=?2 OR EXISTS (
                        SELECT 1 FROM json_each(receipt.value,'$.inputs') AS input
                        WHERE input.key=?3 AND json_extract(input.value,'$.message_id')=?2))
                UNION ALL SELECT 1 FROM metadata JOIN tasks ON metadata.key='telegram:task-receipt:'||tasks.fingerprint
                    JOIN events ON events.task_id=tasks.id AND events.kind='telegram_task_received'
                    WHERE metadata.value=?4 AND json_extract(events.data,'$.bot_id')=?5 AND json_extract(events.data,'$.chat_id')=?6)",
                params![prompt_keys, id, actor.to_string(), id.to_string(), self.id, self.cfg.chat_id])?)
        })
    }

    pub(super) fn reply_card(&self, db: &Db<'_>, message: &Value) -> Result<Value> {
        let reply = &message["reply_to_message"];
        let Some(message_id) = self.reference_id(reply, message) else {
            return Ok(Value::Null);
        };
        let key = self.card_key(message_id);
        let binding = db.meta(&key)?;
        if binding["thread_id"].as_i64() != thread(message) {
            return Ok(Value::Null);
        }
        Ok(binding)
    }

    pub(super) fn reply_fields(&self, message: &Value, text: &str, binding: Value) -> Value {
        let mut fields = json!({"text":redact(text),"link_preview_options":{"is_disabled":true}});
        if let Some(thread_id) = thread(message) {
            fields["message_thread_id"] = thread_id.into();
        }
        if let Some(message_id) = positive_id(&message["message_id"]) {
            fields["reply_parameters"] =
                json!({"message_id":message_id,"allow_sending_without_reply":true});
        }
        if !binding.is_null() {
            fields["_work_binding"] = binding;
        }
        fields
    }

    pub(super) fn work_reply(
        &self,
        db: &Db<'_>,
        update: Update<'_>,
        message: &Value,
        text: &str,
        binding: Value,
    ) -> Result<()> {
        self.record_work_message(db, update, self.reply_fields(message, text, binding))
    }

    pub(super) fn record_work_message(
        &self,
        db: &Db<'_>,
        update: Update<'_>,
        fields: Value,
    ) -> Result<()> {
        let mut actions = VecDeque::new();
        if let Some(callback) = update.raw["callback_query"]["id"].as_str() {
            actions.push_back((
                "answerCallbackQuery".into(),
                json!({"callback_query_id":callback}),
            ));
        }
        actions.push_back(("sendMessage".into(), fields));
        self.record_actions(db, update, actions)
    }

    pub(super) fn offer_task_tree(
        &self,
        update: Update<'_>,
        message: &Value,
        actor: i64,
    ) -> Result<()> {
        self.bot.rt.store.write(|db| {
            let summaries = Runtime::queue_rows(db)?;
            let rt = self.bot.rt;
            let scheduling = db.scheduling_status(&rt.settings, &rt.store.directory)?;
            let tasks: HashMap<_, _> = db.all(false)?.into_iter().map(|task| (task.id.clone(), task)).collect();
            // Keep each root's roles, groups and descendants in queue order.
            let mut sections = BTreeMap::<_, Vec<_>>::new();
            for subtree in summaries.chunk_by(|_, next| next["parent_id"].is_string()) {
                let root = &tasks[string(&subtree[0], "id")?];
                sections.entry(super::frozen_workflow_name(root)).or_default()
                    .extend(Tree::expanded(subtree, root.mode).rows);
            }
            let mut actions = VecDeque::new();
            for (name, section) in sections {
                let heading = super::task_heading(name);
                let mut rows = Vec::new();
                for row in section {
                    let address = match &row.id {
                        RowId::Task(id) => Some(Address::new(&tasks[id], String::new())),
                        RowId::Role { task_id, role_id } => {
                            let addr = Address::new(&tasks[task_id], role_id.clone());
                            db.telegram_target(&addr).ok().map(|_| addr)
                        }
                        RowId::Group(_) => None,
                    };
                    let title = super::one_line(row.title(), 55);
                    let indent = if row.depth == 0 { String::new() } else {
                        format!("{}↳ ", "\u{a0}\u{a0}".repeat(row.depth - 1))
                    };
                    let mut label = address.as_ref().map_or_else(|| title.clone(), |address| format!("{title} · {}", address.label()));
                    if let RowId::Task(id) = &row.id {
                        let settlement = db.task_settlement(&tasks[id]);
                        label.push_str(&format!(" · {}", settlement.label_zh()));
                        if tasks[id].historical_workspace() {
                            label.push_str(" · 历史只读");
                        } else if let Some(action) = tasks[id].recovery_action() {
                            label.push_str(&format!(" · 阻塞 · {action}"));
                        }
                        for goal in crate::array_items(&tasks[id].data["goal_coverage"])
                            .filter(|row|matches!(row["status"].as_str(),Some("unmet"|"partial"|"tradeoff_pending"))).take(3) {
                            let id=goal["id"].as_str().map(str::to_owned).unwrap_or_else(||goal["id"].to_string());
                            label.push_str(&format!(" · {} {}",id.chars().take(24).collect::<String>(),goal["status"].as_str().unwrap_or_default()));
                        }
                        if tasks[id].brainstorming_delivery() {
                            let audit = crate::brainstorming::audit_view(db, &tasks[id])?;
                            let summary = crate::brainstorming::audit_summary(&audit);
                            label.push_str(&format!(" · {}", summary.chars().take(90).collect::<String>()));
                        }
                    }
                    rows.push((format!("{indent}{label}"), address));
                }
                for page in rows.chunks(16) {
                    let mut text = format!("{heading}\n\n");
                    if scheduling["defer_new"] == true || scheduling["host_pause"].is_string() {
                        text.push_str(string(&scheduling, "summary")?);
                        text.push('\n');
                    }
                    let mut choices = Vec::new();
                    let mut labels = Vec::new();
                    for (line, address) in page {
                        text.push_str(line);
                        text.push('\n');
                        if let Some(address) = address {
                            choices.push(address);
                            labels.push(line.clone());
                        }
                    }
                    let fields = if choices.is_empty() {
                        self.reply_fields(message, text.trim_end(), Value::Null)
                    } else {
                        let binding = json!({"purpose":"selector","tree":true,"operator_id":actor,"choices":choices,"source_message_id":message["message_id"]});
                        self.selector_fields(message, text.trim_end(), binding, labels)
                    };
                    actions.push_back(("sendMessage".into(), fields));
                }
            }
            if actions.is_empty() {
                return self.work_reply(db, update, message, "当前没有任务。", Value::Null);
            }
            self.record_actions(db, update, actions)
        })
    }

    pub(super) fn receive_work(
        &self,
        update: Update<'_>,
        message: &Value,
        actor: i64,
        command: Option<(Kind, &str)>,
    ) -> Result<bool> {
        self.bot.rt.store.write(|db| {
            let card = self.reply_card(db, message)?;
            if card["purpose"] == "work_input" {
                if card["operator_id"].as_i64() != Some(actor) {
                    self.record(db, update, None, None)?;
                    return Ok(true);
                }
                let address: Address = serde_json::from_value(card["address"].clone())?;
                let kind: Kind = serde_json::from_value(card["kind"].clone())?;
                let text = message["text"].as_str().unwrap_or_default();
                if command.is_some_and(|(explicit, _)| explicit != kind)
                    || (command.is_none() && text.trim_start().starts_with('/'))
                {
                    self.work_reply(
                        db,
                        update,
                        message,
                        "指令和输入卡用途不符。请直接回复正文，或新发命令，用 /btw 旁问、/follow 指导。",
                        Value::Null,
                    )?;
                    return Ok(true);
                }
                if command.is_none() {
                    self.work_on_address(
                        db,
                        update,
                        message,
                        actor,
                        kind,
                        &address,
                        Some(text),
                        &card["reference"],
                    )?;
                    return Ok(true);
                }
                // Explicit commands must also match the card's task, role and version.
            }
            let Some((kind, arg)) = command else {
                return Ok(false);
            };
            if !message["reply_to_message"].is_null() && card["address"].is_null() {
                self.work_reply(
                    db,
                    update,
                    message,
                    "请回复本机器人登记的任务卡，或新发命令并带上任务编号。",
                    Value::Null,
                )?;
                return Ok(true);
            }
            let (first, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
            let named = looks_like_address(first);
            let body = if named { rest } else { arg };
            let body = if body.trim().is_empty() { "" } else { body };
            let reply = (!card["address"].is_null())
                .then(|| serde_json::from_value::<Address>(card["address"].clone()))
                .transpose()?;
            let canonical = if named {
                match db.parse_telegram_target(first) {
                    Ok(target) => Some(target.address()),
                    Err(error) => {
                        let prefix = first.split(['@', '/']).next().unwrap_or_default();
                        let ambiguous: bool = db.scalar(
                            "SELECT count(*)>1 FROM tasks WHERE id GLOB ?1",
                            [format!("{prefix}*")],
                        )?;
                        if ambiguous && reply.is_none() {
                            self.offer_targets(
                                db,
                                update,
                                message,
                                actor,
                                kind,
                                body,
                                Some(first),
                            )?;
                        } else {
                            self.work_reply(
                                db,
                                update,
                                message,
                                &redact(&error.to_string()),
                                Value::Null,
                            )?;
                        }
                        return Ok(true);
                    }
                }
            } else {
                reply.clone()
            };
            if let Some(address) = canonical {
                if reply.as_ref().is_some_and(|reply| *reply != address) {
                    self.work_reply(
                        db,
                        update,
                        message,
                        "指令中的编号和回复卡片指向不同目标或版本。请新发命令。",
                        Value::Null,
                    )?;
                } else {
                    self.work_on_address(
                        db,
                        update,
                        message,
                        actor,
                        kind,
                        &address,
                        Some(body),
                        &card["reference"],
                    )?;
                }
            } else {
                self.offer_targets(db, update, message, actor, kind, body, None)?;
            }
            Ok(true)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn work_on_address(
        &self,
        db: &Db<'_>,
        update: Update<'_>,
        message: &Value,
        actor: i64,
        kind: Kind,
        address: &Address,
        text: Option<&str>,
        reference: &Value,
    ) -> Result<()> {
        let target = match db.telegram_target(address) {
            Ok(target) => target,
            Err(error) => {
                return self.work_reply(
                    db,
                    update,
                    message,
                    &redact(&error.to_string()),
                    Value::Null,
                );
            }
        };
        let address = target.address();
        let title = target.task.spec["title"].as_str().unwrap_or_default();
        let header = format!(
            "{}\n{title} · {} · {}",
            self.context(&target.task),
            address.label(),
            target.name()
        );
        if kind == Kind::Btw
            && text != Some("")
            && let Err(error) = target.task.require_current_workspace()
        {
            return self.work_reply(db, update, message, &error.to_string(), Value::Null);
        }
        if kind == Kind::Ask
            && let Err(error) = db.validate_ask_target(&target)
        {
            return self.work_reply(
                db,
                update,
                message,
                &format!("{header}\n\n{}", redact(&error.to_string())),
                Value::Null,
            );
        }
        let binding = bound("task", &address);
        if text == Some("") && kind == Kind::Btw {
            let mut text = format!("{header}\n\n{}", target.status_text()?);
            if target.task.historical_workspace() {
                return self.work_reply(db, update, message, &text, Value::Null);
            }
            if address.node.is_empty()
                && crate::workflow::continuation::available(self.bot.rt, db, &target.task)?
            {
                text.push_str("\n可在本机选择目标工作流，继续使用本次成果。");
            }
            let facts = crate::brainstorming::observe(db, &target.task)?;
            if let Some(home) = facts["homepage"].as_str() {
                text.push_str(&format!("\n{home}"));
            }
            if let Some(path) = facts["worktree"]["path"]
                .as_str()
                .filter(|_| facts["worktree"]["present"] == true)
            {
                text.push_str(&format!(
                    "\n工作树 {path} · {}",
                    facts["worktree"]["retention_reason"]
                        .as_str()
                        .unwrap_or_default()
                ));
            }
            if facts["apply_preview"].is_object() {
                text.push_str(&format!(
                    "\n/preview_apply {} 查看写入预览和回执",
                    target.task.id
                ));
            }
            let evidence = db.evidence_summary(&target.task)?;
            if !evidence.is_empty() {
                text.push_str("\n\n");
                text.extend(evidence.chars().take(950));
                if evidence.chars().count() > 950 {
                    text.push_str("…（仅显示部分证据）");
                }
            }
            let mut units = 0;
            let text = text
                .chars()
                .take_while(|ch| {
                    units += ch.len_utf16();
                    units <= 4096
                })
                .collect::<String>();
            return self.work_reply(db, update, message, &text, binding);
        }
        let text = text.unwrap_or_default();
        if text.is_empty() {
            let binding = json!({"purpose":"work_input","operator_id":actor,"kind":kind,"address":address,"reference":reference});
            let prompt = match kind {
                Kind::Ask => "请回复这条消息，补充对该目标的要求。",
                Kind::Btw => "请回复这条消息，输入你想旁问的问题。",
            };
            let mut fields = self.reply_fields(message, &format!("{header}\n\n{prompt}"), binding);
            fields["reply_markup"] = json!({"force_reply":true,"selective":true,"input_field_placeholder":"输入问题或补充要求"});
            return self.record_work_message(db, update, fields);
        }
        let Ok(_) = literal(
            &json!(text),
            "Telegram question",
            crate::settings::SPEC_TEXT_LIMIT,
        ) else {
            return self.work_reply(
                db,
                update,
                message,
                &format!(
                    "请发送 1 至 {} 个字符的文字。",
                    crate::settings::SPEC_TEXT_LIMIT
                ),
                Value::Null,
            );
        };
        let Some(message_id) = positive_id(&message["message_id"]) else {
            return self.record(db, update, None, None);
        };
        let origin = Origin {
            bot: self.id,
            chat: self.cfg.chat_id,
            thread: thread(message),
            actor,
            message: message_id,
        };
        let fresh = db.enqueue_telegram_work(origin, kind, &target, &redact(text), reference)?;
        if !fresh {
            return self.record(db, update, None, None);
        }
        let notice = if kind == Kind::Ask {
            "已接收。按当前版本交给该节点，下一次相关步骤处理。"
        } else {
            "已接收旁问，按此刻已保存的记录作答。"
        };
        self.work_reply(
            db,
            update,
            message,
            &format!("{header}\n\n{notice}"),
            binding,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn offer_targets(
        &self,
        db: &Db<'_>,
        update: Update<'_>,
        message: &Value,
        actor: i64,
        kind: Kind,
        text: &str,
        ambiguous: Option<&str>,
    ) -> Result<()> {
        let active = ambiguous.is_none() && kind == Kind::Ask;
        let mut choices = Vec::new();
        let mut labels = Vec::new();
        let prefix = ambiguous.map(|input| input.split(['@', '/']).next().unwrap_or_default());
        for task in db.telegram_choices(active, prefix)? {
            let targets = if let Some(input) = ambiguous {
                let end = input.find(['@', '/']).unwrap_or(input.len());
                let (_, suffix) = input.split_at(end);
                let Ok(target) = db.parse_telegram_target(&format!("{}{suffix}", task.id)) else {
                    continue;
                };
                vec![target]
            } else {
                db.telegram_targets_for_task(&task)?
            };
            for target in targets {
                if kind == Kind::Ask && db.validate_ask_target(&target).is_err() {
                    continue;
                }
                let address = target.address();
                let label = if target.is_root() {
                    redact(target.task.spec["title"].as_str().unwrap_or_default())
                } else {
                    redact(target.name())
                };
                labels.push(format!(
                    "{} · {}",
                    address.label(),
                    label.chars().take(30).collect::<String>()
                ));
                choices.push(address);
                if choices.len() == 16 {
                    break;
                }
            }
            if choices.len() == 16 {
                break;
            }
        }
        if choices.is_empty() {
            return self.work_reply(db, update, message, "当前没有可选目标。", Value::Null);
        }
        let binding = json!({"purpose":"selector","kind":kind,"operator_id":actor,"text":text,"choices":choices,"source_message_id":message["message_id"]});
        let fields = self.selector_fields(
            message,
            "请选择任务或子节点。也可新发命令并带上完整编号。",
            binding,
            labels,
        );
        self.record_work_message(db, update, fields)
    }

    fn selector_fields(
        &self,
        message: &Value,
        text: &str,
        mut binding: Value,
        labels: Vec<String>,
    ) -> Value {
        let selector = id();
        binding["selector"] = json!(selector);
        let keyboard: Vec<_> = labels.into_iter().enumerate().map(|(index, text)| {
            json!([{"text":text,"callback_data":format!("w:{selector}:{index}")}])
        }).collect();
        let mut fields = self.reply_fields(message, text, binding);
        fields["reply_markup"] = json!({"inline_keyboard":keyboard});
        fields
    }

    fn offer_work_kind(
        &self,
        db: &Db<'_>,
        update: Update<'_>,
        message: &Value,
        actor: i64,
        address: Address,
    ) -> Result<()> {
        let target = match db.telegram_target(&address) {
            Ok(target) => target,
            Err(error) => {
                return self.work_reply(db, update, message, &error.to_string(), Value::Null);
            }
        };
        if target.task.historical_workspace() {
            return self.work_reply(db, update, message, &target.status_text()?, Value::Null);
        }
        let mut kinds = Vec::new();
        let mut labels = Vec::new();
        if db.validate_ask_target(&target).is_ok() {
            kinds.push(Kind::Ask);
            labels.push("/follow 补充要求".to_owned());
        }
        kinds.push(Kind::Btw);
        labels.push("/btw 提问".to_owned());
        let choices = vec![&address; kinds.len()];
        let binding = json!({"purpose":"selector","kinds":kinds,"operator_id":actor,"choices":choices,"source_message_id":message["message_id"]});
        let mut description = format!("{} · {}", address.label(), target.name());
        if target.task.recovery_action().is_some() {
            description.push_str(&format!("\n\n{}", target.status_text()?));
        }
        let fields = self.selector_fields(message, &description, binding, labels);
        self.record_work_message(db, update, fields)
    }

    pub(super) fn choose_work(
        &self,
        update: Update<'_>,
        actor: i64,
        message: &Value,
        callback: &str,
    ) -> Result<()> {
        let binding = self.bot_message(message).map(|id| self.card_key(id));
        let store = &self.bot.rt.store;
        store.write(|db| {
            let Some(key) = &binding else {
                return self.record(db, update, Some("任务选择已失效。"), None);
            };
            let card = db.meta(key)?;
            let selected = callback
                .strip_prefix("w:")
                .and_then(|value| value.split_once(':'))
                .and_then(|(selector, index)| {
                    let index = index.parse::<usize>().ok()?;
                    (card["purpose"] == "selector"
                        && card["selector"] == selector
                        && card["operator_id"].as_i64() == Some(actor)
                        && card["thread_id"].as_i64() == thread(message))
                    .then(|| card["choices"].get(index).map(|address| (index, address)))
                    .flatten()
                });
            let Some((index, selected)) = selected else {
                return self.record(db, update, Some("任务选择已失效或属于其他操作者。"), None);
            };
            let address: Address = serde_json::from_value(selected.clone())?;
            let source = patch(message, json!({"message_id":card["source_message_id"]}));
            if card["tree"] == true {
                return self.offer_work_kind(db, update, &source, actor, address);
            }
            let (kind, text) = if let Some(kind) = card["kinds"].get(index) {
                (kind, None)
            } else {
                (&card["kind"], Some(string(&card, "text")?))
            };
            let kind: Kind = serde_json::from_value(kind.clone())?;
            db.set_meta(key, &Value::Null)?;
            self.work_on_address(
                db,
                update,
                &source,
                actor,
                kind,
                &address,
                text,
                &Value::Null,
            )
        })
    }

    pub(super) fn deliver_work(&self) -> Result<usize> {
        let store = &self.bot.rt.store;
        let items = store.read(|db| {
            db.column::<Value>(
                "SELECT json_object('id',o.id,'notice',o.notice,'binding',json(o.binding),
                    'message_id',w.message_id,'message_thread_id',w.thread_id)
                 FROM telegram_work_outbox o JOIN telegram_work w ON w.id=o.work_id
                 WHERE w.bot_id=?1 AND w.chat_id=?2 AND w.operator_id IN (SELECT value FROM json_each(?3))
                 ORDER BY o.id LIMIT 16",
                params![self.id, self.cfg.chat_id, json!(self.cfg.operators)],
            )
        })?;
        let mut count = 0;
        for mut item in items {
            let fields = self.reply_fields(&item, string(&item, "notice")?, Value::Null);
            let sent = match self.send(fields) {
                Ok(message_id) => Some(message_id),
                Err(error) => {
                    rejection(&error).ok_or(error)?;
                    None
                }
            };
            store.write(|db| {
                if let Some(message_id) = sent
                    && !item["binding"].is_null()
                {
                    let mut binding = item["binding"].take();
                    binding["purpose"] = "task".into();
                    self.bind_card(db, message_id, binding, item["message_thread_id"].as_i64())?;
                }
                db.execute(
                    "DELETE FROM telegram_work_outbox WHERE id=?1",
                    [item["id"].as_i64()],
                )?;
                Ok(())
            })?;
            count += usize::from(sent.is_some());
        }
        Ok(count)
    }
}
