use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::gateway::{Gateway, message};
use super::{Poll, Update};
use crate::interaction::{Address, Kind};
use crate::settings::{SPEC_TEXT_LIMIT, digest};
mod config;
mod delivery;
mod retry;

use crate::settings::project_edit::ConfigEdit;
use crate::store::TaskMode;
use crate::{id, patch, positive_id, redact, string};

const PROJECTS_PER_PAGE: usize = 8;
const HELP: &str = "/start 选择项目\n/project 切换项目\n选择项目后，可通过已绑定的工作流新建任务\n/preview_apply 任务ID 查看文件预览与写入回执\n/reject_root 任务ID 原因 终止根任务并核对清理\n/list 查看任务树\n/retry 预览并重试阻塞的本地任务\n/pending 查看待决问题\n/answer 请求ID 题号 选项（回复工作流问题卡）\n/follow 给任务或角色补充要求\n/btw 向任务或角色旁问\n/config 查看或调整项目配置\n/cancel 取消新建";

#[derive(Default, Serialize, Deserialize)]
struct Session {
    project: Option<String>,
    nonce: String,
    screen: Screen,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Screen {
    #[default]
    Menu,
    Projects {
        page: usize,
        choices: Vec<String>,
        next: Option<Intent>,
    },
    Input(Trigger),
    Preview(Draft),
    Delivery {
        task: String,
        digest: String,
        page: usize,
    },
    RejectRoot {
        task: String,
        generation: i64,
        head: Value,
        reason: String,
    },
    ConfigInput,
    ConfigPreview(ConfigEdit),
    Retry {
        task: String,
        generation: i64,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Intent {
    New {
        trigger: Trigger,
        text: String,
        origin: i64,
    },
    List,
    Pending,
    Follow(String),
    Btw(String),
    Config(String),
    Retry(String),
    Delivery(String),
    RejectRoot(String),
}

#[derive(Serialize, Deserialize)]
struct Draft {
    trigger: Trigger,
    workflow_digest: String,
    spec: Value,
    #[serde(default)]
    deliverable: Option<Value>,
    origin: i64,
}

fn delivery_input(mode: TaskMode, text: &str) -> Result<(&str, Option<Value>)> {
    if mode == TaskMode::Brainstorming
        && let Some(input) = text.strip_prefix("--deliverable ")
    {
        let (manifest, request) = input
            .split_once('\n')
            .context("请在 --deliverable JSON 的下一行填写议题。")?;
        let intent: Value = serde_json::from_str(manifest).context("交付清单 JSON 无效。")?;
        ensure!(intent.is_object(), "交付清单必须是 JSON 对象。");
        return Ok((request, Some(intent)));
    }
    Ok((text, None))
}

fn preview_text(mut receipt: Value) -> Result<String> {
    let diff = receipt["preview"]
        .as_object_mut()
        .and_then(|p| p.remove("diff"));
    let mut text = serde_json::to_string_pretty(&receipt)?;
    if let Some(diff) = diff {
        text.push_str("\n\n");
        match diff {
            Value::String(diff) => text.push_str(&diff),
            value => text.push_str(&value.to_string()),
        }
    }
    Ok(redact(&text))
}

pub(super) fn session_key(bot: i64, chat: i64, thread: Option<i64>, actor: i64) -> String {
    format!(
        "telegram:session:{bot}:{chat}:{}:{actor}",
        thread.unwrap_or(0)
    )
}

// Commands identify local configuration keys only. Neither the command body
// nor a restored Telegram session can supply a workflow path.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Trigger {
    Task,
    Brainstorm,
}

impl Trigger {
    fn key(self) -> &'static str {
        match self {
            Self::Task => "telegram_task",
            Self::Brainstorm => "telegram_brainstorm",
        }
    }

    fn snapshot(self, project: &Poll<'_>) -> Result<Value> {
        let key = self.key();
        project
            .bot
            .rt
            .bound_workflow(key)
            .with_context(|| {
                format!("工作流校验失败，任务未创建。请检查 [workflows] 中的 {key}。")
            })?
            .with_context(|| {
                format!("此项目未绑定工作流，任务未创建。请在本机配置 [workflows] 中的 {key}。")
            })
    }
}

fn intake_label(snapshot: &Value) -> String {
    super::one_line(
        snapshot["definition"]["name"].as_str().unwrap_or_default(),
        48,
    )
}

fn project_label(project: &Poll<'_>, allowed: &[&Poll<'_>]) -> String {
    let mut label: String = redact(project.project_name()).chars().take(56).collect();
    if allowed
        .iter()
        .filter(|candidate| candidate.project_name() == project.project_name())
        .count()
        > 1
    {
        label.push_str(&format!(
            " · {}",
            project.project_id().chars().take(8).collect::<String>()
        ));
    }
    label
}

struct Interaction<'a, 'bot> {
    gateway: &'a Gateway<'bot>,
    ui: &'a Poll<'bot>,
    allowed: &'a [&'a Poll<'bot>],
    update: Update<'a>,
    actor: i64,
    key: String,
    session: Session,
}

impl<'bot> Gateway<'bot> {
    pub(super) fn intake(
        &self,
        ui: &Poll<'bot>,
        allowed: &[&Poll<'bot>],
        update: Update<'_>,
        actor: i64,
    ) -> Result<()> {
        let key = session_key(
            self.id,
            ui.cfg.chat_id,
            positive_id(&message(update)["message_thread_id"]),
            actor,
        );
        let saved = self.store.meta(&key)?;
        // Obsolete cards must not block polling or select a project on the operator's behalf.
        let session = serde_json::from_value(saved).unwrap_or_default();
        Interaction {
            gateway: self,
            ui,
            allowed,
            update,
            actor,
            key,
            session,
        }
        .handle()
    }
}

impl<'a, 'bot> Interaction<'a, 'bot> {
    fn selected(&self) -> Option<&'a Poll<'bot>> {
        let id = self.session.project.as_deref()?;
        self.allowed
            .iter()
            .copied()
            .find(|project| project.project_id() == id)
    }

    fn handle(mut self) -> Result<()> {
        let source = message(self.update);
        let query = &self.update.raw["callback_query"];
        if !query.is_null() {
            if let Some(callback) = query["data"]
                .as_str()
                .and_then(|text| text.strip_prefix("p:"))
            {
                return self.callback(source, callback);
            }
            return self
                .gateway
                .store
                .write(|db| self.ui.record(db, self.update, Some(super::STALE), None));
        }
        let raw = source["text"].as_str().unwrap_or_default();
        let text = raw.trim_start();
        let reply = &source["reply_to_message"];
        if !reply.is_null() {
            if positive_id(&reply["message_thread_id"]) == positive_id(&source["message_thread_id"])
                && reply["forward_origin"].is_null()
                && let Some(binding) = self.binding(reply)?
            {
                if self.matches(&binding) && matches!(self.session.screen, Screen::ConfigInput) {
                    return self.run(Intent::Config(text.into()));
                }
                if self.matches(&binding)
                    && let Screen::Input(trigger) = self.session.screen
                {
                    return self.describe(
                        trigger,
                        raw,
                        positive_id(&source["message_id"]).unwrap_or(0),
                    );
                }
                return Ok(());
            }
            return self
                .selected()
                .map_or(Ok(()), |project| project.dispatch(self.update));
        }
        let (command, body) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let description = if text[command.len()..].starts_with("\r\n") {
            &body[1..]
        } else {
            body
        };
        let (command, mention) = command.split_once('@').unwrap_or((command, ""));
        if !mention.is_empty() && !mention.eq_ignore_ascii_case(self.gateway.username) {
            return Ok(());
        }
        let body = body.trim_start();
        let origin = positive_id(&source["message_id"]).unwrap_or(0);
        let intent = match command {
            "/start" | "/project" => return self.picker(0, None, None),
            "/cancel" => return self.menu(),
            "/brainstorm" | "/task" => Intent::New {
                trigger: if command == "/task" {
                    Trigger::Task
                } else {
                    Trigger::Brainstorm
                },
                text: description.into(),
                origin,
            },
            "/preview_apply" => Intent::Delivery(body.trim().into()),
            "/reject_root" => Intent::RejectRoot(body.trim().into()),
            "/config" => Intent::Config(body.into()),
            "/list" => Intent::List,
            "/retry" => Intent::Retry(body.trim().into()),
            "/pending" => Intent::Pending,
            "/follow" => Intent::Follow(body.into()),
            "/btw" => Intent::Btw(body.into()),
            _ => return Ok(()),
        };
        self.run(intent)
    }

    fn binding(&self, message: &Value) -> Result<Option<Value>> {
        let Some(id) = self.ui.bot_message(message) else {
            return Ok(None);
        };
        let binding = self.gateway.store.meta(&self.ui.card_key(id))?;
        Ok((binding["purpose"] == "intake").then_some(binding))
    }

    fn matches(&self, binding: &Value) -> bool {
        binding["actor"].as_i64() == Some(self.actor)
            && positive_id(&binding["thread_id"])
                == positive_id(&message(self.update)["message_thread_id"])
            && binding["nonce"].as_str() == Some(self.session.nonce.as_str())
    }

    fn callback(&mut self, source: &Value, callback: &str) -> Result<()> {
        let stale = "此操作已失效。发送 /project 选择项目。";
        let Some((nonce, action)) = callback.split_once(':') else {
            return self.notice(stale);
        };
        if !source["forward_origin"].is_null()
            || nonce != self.session.nonce
            || !self
                .binding(source)?
                .is_some_and(|binding| self.matches(&binding))
        {
            return self.notice(stale);
        }
        match (&self.session.screen, action) {
            (Screen::Projects { page, next, .. }, "prev") => {
                self.picker(page.saturating_sub(1), next.clone(), None)
            }
            (Screen::Projects { page, next, .. }, "next") => {
                self.picker(page + 1, next.clone(), None)
            }
            (
                Screen::Projects {
                    page,
                    choices,
                    next,
                },
                action,
            ) => {
                let Some(project) = action
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| choices.get(index))
                    .cloned()
                else {
                    return self.notice(stale);
                };
                if !self
                    .allowed
                    .iter()
                    .any(|candidate| candidate.project_id() == project)
                {
                    return self.picker(*page, next.clone(), Some("该项目已不可用，请重新选择。"));
                }
                let next = next.clone();
                self.session.project = Some(project);
                self.session.screen = Screen::Menu;
                self.session.nonce.clear();
                if let Some(intent) = next {
                    self.run(intent)
                } else {
                    self.menu()
                }
            }
            (Screen::Menu, "config") => self.run(Intent::Config(String::new())),
            (Screen::ConfigPreview(edit), "save") => self.save_config(edit.clone()),
            (Screen::Retry { task, generation }, "retry") => {
                self.confirm_retry(task.clone(), *generation)
            }
            (Screen::Delivery { task, digest, page }, "next" | "prev") => {
                let next = if action == "next" {
                    page.saturating_add(1)
                } else {
                    page.saturating_sub(1)
                };
                self.delivery(&task.clone(), Some(&digest.clone()), next)
            }
            (Screen::Delivery { task, digest, .. }, "apply") => {
                self.confirm_delivery(task.clone(), Some(digest.clone()), None)
            }
            (
                Screen::RejectRoot {
                    task,
                    generation,
                    head,
                    reason,
                },
                "end",
            ) => self.confirm_delivery(
                task.clone(),
                None,
                Some((*generation, head.clone(), reason.clone())),
            ),
            (
                Screen::Delivery { .. }
                | Screen::RejectRoot { .. }
                | Screen::ConfigPreview(_)
                | Screen::Retry { .. },
                "cancel",
            ) => self.menu(),
            (Screen::Menu, "project") => self.picker(0, None, None),
            (Screen::Menu, "brainstorm") => self.describe(Trigger::Brainstorm, "", 0),
            (Screen::Menu, "task") => self.describe(Trigger::Task, "", 0),
            (Screen::Menu, "list") => self.run(Intent::List),
            (Screen::Menu, "pending") => self.run(Intent::Pending),
            (Screen::Preview(draft), "edit") => self.describe(draft.trigger, "", 0),
            (Screen::Preview(_), "publish") => self.publish(),
            (Screen::Preview(_), "cancel") => self.menu(),
            _ => self.notice(stale),
        }
    }

    fn run(&mut self, intent: Intent) -> Result<()> {
        let Some(project) = self.selected() else {
            return self.picker(0, Some(intent), None);
        };
        let source = message(self.update);
        match intent {
            Intent::Delivery(id) => self.delivery(&id, None, 0),
            Intent::RejectRoot(text) => self.reject_preview(&text),
            Intent::Config(command) => self.config(project, &command),
            Intent::Retry(token) => self.preview_retry(project, &token),
            Intent::New {
                trigger,
                text,
                origin,
            } => self.describe(trigger, &text, origin),
            command => {
                if !project.processed(self.update)? {
                    match &command {
                        Intent::List => project.offer_task_tree(self.update, source, self.actor)?,
                        Intent::Pending => project.request_pending(self.update, source)?,
                        Intent::Follow(text) | Intent::Btw(text) => {
                            let kind = if matches!(command, Intent::Follow(_)) {
                                Kind::Ask
                            } else {
                                Kind::Btw
                            };
                            let source = patch(source, json!({"reply_to_message":null}));
                            project.receive_work(
                                self.update,
                                &source,
                                self.actor,
                                Some((kind, text)),
                            )?;
                        }
                        Intent::Delivery(_)
                        | Intent::RejectRoot(_)
                        | Intent::Config(_)
                        | Intent::Retry(_)
                        | Intent::New { .. } => unreachable!(),
                    }
                }
                self.save_session()
            }
        }
    }

    fn save_session(&self) -> Result<()> {
        self.gateway.store.write(|db| {
            db.set_meta(&self.key, &json!(self.session))?;
            self.ui.record_actions(db, self.update, Default::default())
        })
    }

    fn picker(&mut self, page: usize, next: Option<Intent>, notice: Option<&str>) -> Result<()> {
        let pages = self.allowed.len().div_ceil(PROJECTS_PER_PAGE);
        let page = page.min(pages.saturating_sub(1));
        let mut choices = Vec::new();
        let mut buttons = Vec::new();
        for project in self
            .allowed
            .iter()
            .skip(page * PROJECTS_PER_PAGE)
            .take(PROJECTS_PER_PAGE)
        {
            let mut label = project_label(project, self.allowed);
            if self.session.project.as_deref() == Some(project.project_id()) {
                label.insert_str(0, "✓ ");
            }
            buttons.push((label, choices.len().to_string()));
            choices.push(project.project_id().to_owned());
        }
        if page > 0 {
            buttons.push(("上一页".into(), "prev".into()));
        }
        if page + 1 < pages {
            buttons.push(("下一页".into(), "next".into()));
        }
        let text = format!(
            "{}选择项目\n\n{HELP}",
            notice.map_or(String::new(), |text| format!("{text}\n"))
        );
        self.show(
            Screen::Projects {
                page,
                choices,
                next,
            },
            &text,
            buttons,
            None,
        )
    }

    fn menu(&mut self) -> Result<()> {
        let Some(project) = self.selected() else {
            return self.picker(0, None, None);
        };
        let mut buttons = Vec::new();
        for (trigger, command) in [(Trigger::Brainstorm, "brainstorm"), (Trigger::Task, "task")] {
            if let Ok(snapshot) = trigger.snapshot(project) {
                buttons.push((
                    format!("新建 {} · /{command}", intake_label(&snapshot)),
                    command.into(),
                ));
            }
        }
        buttons.extend(
            [
                ("任务列表", "list"),
                ("待决问题", "pending"),
                ("项目配置", "config"),
                ("切换项目", "project"),
            ]
            .map(|(label, key)| (label.into(), key.into())),
        );
        self.show(
            Screen::Menu,
            &project_label(project, self.allowed),
            buttons,
            None,
        )
    }

    fn describe(&mut self, trigger: Trigger, text: &str, origin: i64) -> Result<()> {
        let Some(project) = self.selected() else {
            return self.picker(
                0,
                Some(Intent::New {
                    trigger,
                    text: text.into(),
                    origin,
                }),
                None,
            );
        };
        let snapshot = match trigger.snapshot(project) {
            Ok(snapshot) => snapshot,
            Err(error) => return self.notice(&error.to_string()),
        };
        let mode = crate::workflow::delivery_mode(&snapshot["definition"])?;
        let heading = format!(
            "{} · {}",
            project_label(project, self.allowed),
            intake_label(&snapshot)
        );
        let (request, deliverable) = match delivery_input(mode, text) {
            Ok(parsed) => parsed,
            Err(error) => return self.notice(&redact(&error.to_string())),
        };
        let Ok(spec) = mode.spec_from_text(request) else {
            let prompt = format!(
                "{heading}\n\n请回复这条消息，输入 1 至 {SPEC_TEXT_LIMIT} 个字符的描述，可写多行。"
            );
            let prompt = if mode.is_brainstorming() {
                format!("{prompt}\n可在首行指定 --deliverable JSON。")
            } else {
                prompt
            };
            return self.show(
                Screen::Input(trigger),
                &prompt,
                Vec::new(),
                Some("输入描述"),
            );
        };
        let objective = if deliverable.is_some() {
            text
        } else {
            string(&spec, "objective")?
        };
        let suffix = "\n…（预览截断，发布使用全文）";
        let budget = 4096 - heading.encode_utf16().count() - 2;
        let mut available = budget - suffix.encode_utf16().count();
        let mut excerpt = if objective.encode_utf16().count() <= budget {
            objective.to_owned()
        } else {
            let mut excerpt: String = objective
                .chars()
                .take_while(|character| {
                    if let Some(left) = available.checked_sub(character.len_utf16()) {
                        available = left;
                        true
                    } else {
                        false
                    }
                })
                .collect();
            excerpt.push_str(suffix);
            excerpt
        };
        excerpt.insert_str(0, &format!("{heading}\n\n"));
        let buttons = [
            ("发布", "publish"),
            ("修改描述", "edit"),
            ("取消", "cancel"),
        ];
        self.show(
            Screen::Preview(Draft {
                trigger,
                workflow_digest: string(&snapshot, "digest")?.into(),
                spec,
                origin,
                deliverable,
            }),
            &excerpt,
            buttons
                .into_iter()
                .map(|(label, key)| (label.into(), key.into()))
                .collect(),
            None,
        )
    }

    fn publish(&mut self) -> Result<()> {
        let Screen::Preview(draft) = &self.session.screen else {
            unreachable!()
        };
        let Some(project) = self.selected() else {
            return self.notice("项目已不可用，请发送 /project 重新选择。");
        };
        project.bot.rt.telegram_guard()?;
        if !project.processed(self.update)? {
            let source = message(self.update);
            let origin = json!({"bot_id":project.id,"chat_id":project.cfg.chat_id,"message_id":draft.origin});
            let fingerprint = digest(&json!(["telegram", origin]));
            let snapshot = match draft.trigger.snapshot(project) {
                Ok(snapshot) if snapshot["digest"] == draft.workflow_digest => snapshot,
                Ok(_) => return self.notice("工作流已变更，任务未创建。请重新预览。"),
                Err(error) => return self.notice(&error.to_string()),
            };
            let mode = crate::workflow::delivery_mode(&snapshot["definition"])?;
            let result = project.bot.rt.store.write(|db| {
                let (task, created) = db.add_telegram(&draft.spec, mode, &fingerprint, &snapshot)?;
                if created {
                    if let Some(intent) = draft.deliverable.clone() {
                        db.record_deliverable_intent(&task, intent, self.delivery_actor(project))?;
                    }
                    db.event("telegram_task_received", patch(&origin, json!({"operator_id":self.actor})), Some(&task), None)?;
                }
                let notice = format!("已入队 · {} · {}\n任务 {}", project_label(project, self.allowed), intake_label(&snapshot), task.id);
                let binding = json!({"purpose":"task","address":Address::new(&task, String::new()),"assignment_fingerprint":fingerprint});
                let source = patch(source, json!({"message_id":draft.origin}));
                project.work_reply(db, self.update, &source, &notice, binding)
            });
            if let Err(error) = result {
                if crate::store::is_database_error(&error) || draft.deliverable.is_none() {
                    return Err(error);
                }
                return self.notice(&redact(&format!("交付清单未登记，任务未创建。{error}")));
            }
        }
        // The project transaction above is replay-safe even if saving this session fails.
        self.session = Session {
            project: self.session.project.clone(),
            ..Default::default()
        };
        self.save_session()
    }

    fn notice(&self, text: &str) -> Result<()> {
        self.gateway.store.write(|db| {
            if !self.session.nonce.is_empty() || self.session.project.is_some() {
                db.set_meta(&self.key, &json!(self.session))?;
            }
            if self.update.raw["callback_query"].is_null() {
                self.ui
                    .work_reply(db, self.update, message(self.update), text, Value::Null)
            } else {
                self.ui.record(db, self.update, Some(text), None)
            }
        })
    }

    fn show(
        &mut self,
        screen: Screen,
        text: &str,
        buttons: Vec<(String, String)>,
        force_reply: Option<&str>,
    ) -> Result<()> {
        let source = message(self.update);
        positive_id(&source["message_id"]).context("Missing Telegram message identity.")?;
        self.session.nonce = id();
        self.session.screen = screen;
        let binding = json!({"purpose":"intake","nonce":self.session.nonce,"actor":self.actor});
        let mut fields = self.ui.reply_fields(source, text, binding);
        if let Some(hint) = force_reply {
            fields["reply_markup"] = json!({"force_reply":true,"input_field_placeholder":hint});
        } else {
            let rows: Vec<_> = buttons.into_iter().map(|(label, key)| json!([{"text":label,"callback_data":format!("p:{}:{key}",self.session.nonce)}])).collect();
            fields["reply_markup"] = json!({"inline_keyboard":rows});
        }
        self.gateway.store.write(|db| {
            db.set_meta(&self.key, &json!(self.session))?;
            self.ui.record_work_message(db, self.update, fields)
        })
    }
}
