//! Ordinary Pi chat. A turn owns its thread even when the first Pi call fails.
use super::{
    Form, Key, Model, Page, Update,
    preferences::Preference,
    studio::{self, prose::Stamp},
};
use crate::library::LibraryWrite;
use anyhow::{Context, Result, ensure};
use orbita::workflow::template;
use orbita_app::{
    chat::{self, Chat},
    engine::workflows::Workflow,
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
};

use orbita_app::engine::{
    provider::{Catalog, chat_catalog},
    sessions,
};

fn check_choice(catalog: &Catalog, id: &str, thinking: Option<&str>) -> Result<()> {
    let levels = catalog
        .get(id)
        .context("模型不可用，请检查 Pi 登录状态并重新选择。")?;
    ensure!(
        thinking.is_none_or(|level| levels.iter().any(|item| item == level)),
        "该模型不支持所选思考强度，请重新选择。"
    );
    Ok(())
}

mod drafts;
pub use drafts::Attachment;

pub const SELECTOR: Key = Key::ChatField(0);
pub const REQUEST: Key = Key::ChatField(1);
pub const GOAL: Key = Key::ChatField(2);

#[derive(Clone, Debug)]
pub enum Command {
    StopReply(String),
    Status,
    Open(String),
    Info(String),
    ReturnToSource(String),
    Source(String),
    Team,
    RefreshTeam,
    RecoverDraft,
    TeamTemplate(String),
    PickRoster(Option<String>, Vec<String>),
    LibraryTeam(Value, Vec<String>),
    Address(Option<String>),
    Quote {
        thread: String,
        message: String,
        range: Option<std::ops::Range<usize>>,
        workflow: bool,
    },
    ToggleMember(String),
    ApplyTeam,
    ClearTeam,
    Models,
    Select(Option<String>),
    Thinking(String, String),
    Custom,
    Suggestions,
    InsertSuggestion(String),
    Build,
    BuildStudio,
    LocalStudio,
    Adjust,
    Generate,
    Back,
}

#[derive(Default)]
pub enum View {
    #[default]
    Messages,
    Status,
    Team {
        snapshot: Option<(String, Value)>,
        selected: BTreeSet<String>,
        roster: Option<(String, Vec<String>)>,
    },
    Studio,
    Template {
        current: Option<Value>,
        from: Page,
    },
}

pub enum ModelPicker {
    Loading,
    Loaded(Result<Catalog>),
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub enum Disclosure {
    Work(usize),
    Tool(usize, usize),
    Incoming(usize),
    Excerpt(usize),
    RecipientModels,
    Relations,
    Tasks,
    Usage,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Recipients {
    pub ids: Vec<String>,
    digest: String,
}

impl Recipients {
    fn select(chat: &Chat, ids: Vec<String>) -> Result<Self> {
        if ids.is_empty() {
            return Ok(Self::default());
        }
        let team = chat.team.as_ref().context("请先应用团队。")?;
        let digest = team["digest"]
            .as_str()
            .context("请重新加载会话团队。")?
            .to_owned();
        Ok(Self { ids, digest })
    }
}

#[derive(Default)]
pub struct State {
    pub view: View,
    pub suggest: bool,
    pub expanded: std::collections::HashSet<(String, Disclosure)>,
    pub source: Option<Box<Chat>>,
    pub returning_task: Option<String>,
    pub focus_composer: bool,
    pub attachment: Option<Attachment>,
    pub recipients: Recipients,
    saved: Option<(String, drafts::Saved)>,
    pub draft_conflict: bool,
    pending_save: Option<(String, drafts::Saved)>,
    pub model_picker: Option<ModelPicker>,
    suggestion_turn: Option<(String, usize, String)>,
    pub(super) edited_during_turn: bool,
    pub model: Option<String>,
    pub thinking: Option<String>,
    awaiting_template: Option<Destination>,
    // None is the as-yet unsent new conversation.
    drafts: HashMap<Option<String>, Draft>,
}

impl State {
    pub(super) fn has_unsaved_drafts(&self) -> bool {
        self.attachment.is_some() || self.drafts.values().any(Draft::has_text)
    }
}

/// In-memory composition state, scoped to one canonical directory. A live
/// run, launch checks and action confirmations never enter this cache.
#[derive(Default)]
pub(super) struct Project {
    chat: Option<Chat>,
    state: State,
    inputs: HashMap<Key, String>,
    answers: Vec<Form>,
}

impl Project {
    pub(super) fn has_edits(&self) -> bool {
        self.inputs
            .iter()
            .any(|(&key, text)| key != SELECTOR && !text.is_empty())
            || self.state.has_unsaved_drafts()
            || !self.answers.is_empty()
    }
}

struct Draft {
    saved: Option<(String, drafts::Saved)>,
    recipients: Recipients,
    attachment: Option<Attachment>,
    message: String,
    request: String,
    goal: String,
    model: Option<String>,
    thinking: Option<String>,
    awaiting_template: Option<Destination>,
}

impl Draft {
    fn has_text(&self) -> bool {
        self.attachment.is_some()
            || !self.message.is_empty()
            || !self.request.is_empty()
            || !self.goal.is_empty()
    }
}

pub(super) enum Turn {
    Resume(String),
    Send(String),
    Generate(String, Destination),
    Answer(Value),
}

impl Turn {
    fn allows_suggestion(&self) -> bool {
        matches!(self, Self::Send(_) | Self::Answer(_))
    }
}

pub(super) enum Destination {
    Preview,
    Studio(String),
    Revision(Box<Stamp>),
}

pub(super) enum Reply {
    Stopped(Box<Chat>),
    Open {
        chat: Box<Chat>,
        info: bool,
    },
    ReturnToSource {
        chat: Box<Chat>,
        task: String,
    },
    Source(Box<Chat>),
    Team(Box<Chat>, LibraryWrite, Vec<String>),
    Profiles(Result<Catalog>),
    Turn {
        chat: Box<Chat>,
        turn: Turn,
        error: Option<anyhow::Error>,
    },
}

impl Model {
    pub fn recipients_current(&self) -> bool {
        let selected = &self.conversation.recipients;
        selected.ids.is_empty()
            || self
                .talk
                .as_ref()
                .and_then(|c| c.team.as_ref())
                .is_some_and(|team| {
                    team["digest"] == selected.digest.as_str()
                        && team["roles"].as_array().is_some_and(|roles| {
                            selected
                                .ids
                                .iter()
                                .all(|id| roles.iter().any(|r| r["id"] == id.as_str()))
                        })
                })
    }

    pub(super) fn conversation_command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::StopReply(token) => return self.stop_chat(&token),
            Command::Status => {
                if let Some(chat) = &self.talk {
                    return self.open_chat(chat.id.clone(), true);
                }
                self.show_chat(true);
            }
            Command::Open(id) => return self.open_chat(id, false),
            Command::Info(id) => return self.open_chat(id, true),
            Command::ReturnToSource(task) => {
                let run = self
                    .run
                    .as_ref()
                    .filter(|run| {
                        self.page == Page::Run
                            && run.id == task
                            && !run.context.read_only
                            && !run.context.damaged
                    })
                    .context("来源任务已切换或不可用。")?;
                let thread = run
                    .context
                    .source_thread
                    .clone()
                    .context("此任务没有来源会话。")?;
                self.sync_chat_draft()?;
                return self.spawn("读取来源会话", move |dir| {
                    let chat = Box::new(sessions::source_history(dir, &thread, &thread)?);
                    ensure!(
                        chat.id == thread
                            && chat
                                .related_workflows
                                .iter()
                                .any(|link| link["task_id"] == task),
                        "此项目中没有与该任务匹配的会话回执。"
                    );
                    Ok(Update::Chat(Box::new(Reply::ReturnToSource { chat, task })))
                });
            }
            Command::Source(id) => {
                let root = self.talk.as_ref().context("请先打开会话。")?.id.clone();
                return self.spawn("读取来源会话", move |dir| {
                    let chat = sessions::source_history(dir, &root, &id)?;
                    Ok(Update::Chat(Box::new(Reply::Source(Box::new(chat)))))
                });
            }
            Command::RecoverDraft => return self.recover_chat_draft(),
            Command::RefreshTeam => {
                let id = self.talk.as_ref().context("请先打开会话。")?.id.clone();
                return self.read_chat(id, false);
            }
            Command::Team => {
                self.conversation.view = View::Team {
                    snapshot: None,
                    selected: self
                        .talk
                        .as_ref()
                        .and_then(|chat| chat.team.as_ref())
                        .filter(|team| team["library"] == true)
                        .and_then(|team| team["roles"].as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|role| role["id"].as_str().map(str::to_owned))
                        .collect(),
                    roster: None,
                };
            }
            Command::PickRoster(team_id, ids) => {
                self.conversation.view = View::Team {
                    snapshot: None,
                    selected: ids.iter().cloned().collect(),
                    roster: team_id.map(|id| (id, ids)),
                };
            }
            Command::Address(id) => {
                self.discard_suggestion();
                if let Some(id) = id {
                    let mut recipients = if self.recipients_current() {
                        self.conversation.recipients.ids.clone()
                    } else {
                        Vec::new()
                    };
                    if let Some(index) = recipients.iter().position(|r| r == &id) {
                        recipients.remove(index);
                    } else {
                        recipients.push(id);
                    }
                    self.conversation.recipients = Recipients::select(
                        self.talk.as_ref().context("请先应用团队。")?,
                        recipients,
                    )?;
                } else {
                    self.conversation.recipients = Recipients::default();
                }
                self.sync_chat_draft()?;
                self.conversation.focus_composer = true;
            }
            Command::Quote {
                thread,
                message,
                range,
                workflow,
            } => {
                let reply = self
                    .talk
                    .as_ref()
                    .filter(|c| c.id == thread)
                    .and_then(|c| {
                        c.messages
                            .iter()
                            .find(|m| m.answer_id() == Some(message.as_str()))
                    })
                    .context("会话已切换，请重新选择回答。")?;
                let text = match range {
                    Some(range) => reply
                        .text
                        .get(range)
                        .filter(|s| !s.trim().is_empty())
                        .context("请先在回答中选取要引用的文字。")?,
                    None => &reply.text,
                };
                let quote = format!("# Quoted reply · {thread} · {message}\n{text}");
                if workflow {
                    return self.prepare_answer(quote);
                }
                let draft = self.value(Key::Message);
                let next = if draft.is_empty() {
                    quote
                } else {
                    format!("{draft}\n\n{quote}")
                };
                self.set_input(Key::Message, next);
                self.conversation.focus_composer = true;
            }
            Command::TeamTemplate(key) => {
                let snapshot = sessions::team_template(&self.library.path_for(&key)?)?;
                let selected = snapshot["definition"]["roles"]
                    .as_object()
                    .context("模板缺少角色。")?
                    .keys()
                    .cloned()
                    .collect();
                self.conversation.view = View::Team {
                    snapshot: Some((key, snapshot)),
                    selected,
                    roster: None,
                };
            }
            Command::ToggleMember(id) => {
                let View::Team {
                    snapshot,
                    selected,
                    roster,
                } = &mut self.conversation.view
                else {
                    anyhow::bail!("请先打开会话团队。");
                };
                if let Some((_, snapshot)) = snapshot {
                    ensure!(
                        snapshot["definition"]["roles"].get(&id).is_some(),
                        "模板中没有此角色。"
                    );
                }
                *roster = None;
                if !selected.remove(&id) {
                    selected.insert(id);
                }
            }
            Command::LibraryTeam(snapshot, ids) => {
                self.sync_chat_draft()?;
                let thread = self.talk.as_ref().map(|chat| chat.id.clone());
                let guard = self.library.begin_team_save(None)?;
                return self.spawn("应用协作库成员", move |dir| {
                    let chat = sessions::set_library_team(dir, thread.as_deref(), &snapshot, &ids)?;
                    let recipients = if ids.len() == 1 { ids } else { Vec::new() };
                    Ok(Update::Chat(Box::new(Reply::Team(
                        Box::new(chat),
                        guard,
                        recipients,
                    ))))
                });
            }
            Command::ApplyTeam | Command::ClearTeam => {
                self.sync_chat_draft()?;
                let thread = self.talk.as_ref().map(|chat| chat.id.clone());
                let selection = if matches!(command, Command::ApplyTeam) {
                    let View::Team {
                        snapshot: Some(snapshot),
                        selected,
                        ..
                    } = &self.conversation.view
                    else {
                        anyhow::bail!("请先选择团队模板。");
                    };
                    ensure!(!selected.is_empty(), "请至少选择一个角色。");
                    Some((
                        snapshot.clone(),
                        selected.iter().cloned().collect::<Vec<_>>(),
                    ))
                } else {
                    ensure!(thread.is_some(), "当前会话还没有团队。");
                    None
                };
                let guard = self
                    .library
                    .begin_team_save(selection.as_ref().map(|((key, _), _)| key.clone()))?;
                return self.spawn("更新会话团队", move |dir| {
                    let selection = selection
                        .as_ref()
                        .map(|((_, snapshot), ids)| (snapshot, ids.as_slice()));
                    let chat = sessions::set_team(dir, thread.as_deref(), selection)?;
                    Ok(Update::Chat(Box::new(Reply::Team(
                        Box::new(chat),
                        guard,
                        Vec::new(),
                    ))))
                });
            }
            Command::Models => {
                self.spawn("读取 Pi 模型", |dir| {
                    Ok(Update::Chat(Box::new(Reply::Profiles(chat_catalog(dir)))))
                })?;
                // The picker can cover chat, a template request, or a Studio revision.
                // Keep the underlying page and its editing session in place.
                self.conversation.model_picker = Some(ModelPicker::Loading);
                return Ok(());
            }
            Command::Select(None) => {
                self.discard_suggestion();
                self.conversation.model = None;
                self.conversation.thinking = None;
                self.close_model_picker();
                return Ok(());
            }
            Command::Select(Some(_)) | Command::Thinking(..) | Command::Custom => {
                let (id, level) = match command {
                    Command::Select(Some(id)) => (id, None),
                    Command::Thinking(id, level) => (id, Some(level)),
                    Command::Custom => (self.value(SELECTOR).trim().to_owned(), None),
                    _ => unreachable!(),
                };
                let Some(ModelPicker::Loaded(Ok(catalog))) = &self.conversation.model_picker else {
                    anyhow::bail!("请重新读取 Pi 模型。");
                };
                check_choice(catalog, &id, level.as_deref())?;
                self.discard_suggestion();
                self.conversation.model = Some(id);
                self.conversation.thinking = level;
                self.close_model_picker();
                return Ok(());
            }
            Command::Suggestions => {
                self.set_preference(
                    Preference::Suggestions,
                    usize::from(!self.conversation.suggest),
                )?;
            }
            Command::InsertSuggestion(token) => {
                let (current, text) = self.chat_suggestion().context("追问建议已失效。")?;
                ensure!(current == token, "追问建议已失效。");
                self.set_input(Key::Message, text.to_owned());
            }
            Command::BuildStudio => {
                if self.value(GOAL).is_empty() {
                    let text = if self.page == Page::Studio && self.studio.draft.is_none() {
                        self.value(studio::GOAL)
                    } else {
                        self.talk
                            .as_ref()
                            .map(Chat::handoff_brief)
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| self.value(Key::Message))
                    };
                    self.inputs.insert(GOAL, text.into());
                }
                self.conversation.view = View::Studio;
            }
            Command::LocalStudio => {
                ensure!(
                    matches!(self.conversation.view, View::Studio),
                    "请先打开工作流起草页。"
                );
                let goal = self.value(GOAL).to_owned();
                ensure!(!goal.trim().is_empty(), "请先填写工作流目标。");
                self.studio_command(studio::Command::Home)?;
                self.inputs.insert(studio::GOAL, goal);
                self.studio_command(studio::Command::Generate)?;
                self.conversation.view = View::Messages;
                self.inputs.remove(&GOAL);
                return Ok(());
            }
            Command::Build | Command::Adjust => {
                let from = self.page;
                let current = if matches!(command, Command::Build) {
                    None
                } else if from == Page::Preview {
                    let draft = Workflow::from_text(self.value(Key::TemplateText))?;
                    Some(draft.definition().clone())
                } else {
                    let workflow = self.library.workflow.as_ref().context("请先选择工作流。")?;
                    Some(workflow.definition().clone())
                };
                self.conversation.view = View::Template { current, from };
            }
            Command::Generate if matches!(self.conversation.view, View::Studio) => {
                let goal = self.value(GOAL).to_owned();
                let request = format!(
                    "Write model-facing instructions in English. User goal follows verbatim.\n{goal}"
                );
                let prompt = template::prompt(&request, None)?;
                return self.chat_turn(Turn::Generate(prompt, Destination::Studio(goal)));
            }
            Command::Generate => {
                let View::Template { current, .. } = &self.conversation.view else {
                    anyhow::bail!("请先选择创建或调整模板。");
                };
                let request = self.value(REQUEST);
                ensure!(!request.trim().is_empty(), "请输入模板需求。");
                let prompt = template::prompt(request, current.as_ref())?;
                return self.chat_turn(Turn::Generate(prompt, Destination::Preview));
            }
            Command::Back if self.conversation.model_picker.is_some() => {
                self.close_model_picker();
                return Ok(());
            }
            Command::Back => {
                self.conversation.source = None;
                if let View::Template { from, .. } = std::mem::take(&mut self.conversation.view) {
                    return self.go(from);
                }
            }
        }
        self.page = Page::Chat;
        Ok(())
    }

    fn close_model_picker(&mut self) {
        self.conversation.model_picker = None;
        self.inputs.remove(&SELECTOR);
    }

    pub fn chat_suggestion(&self) -> Option<(&str, &str)> {
        let (thread, count, token) = self.conversation.suggestion_turn.as_ref()?;
        let chat = self.talk.as_ref()?;
        if !self.conversation.suggest
            || self.page != Page::Chat
            || !matches!(self.conversation.view, View::Messages)
            || self.busy().is_some()
            || !self.value(Key::Message).is_empty()
            || chat.id != *thread
            || chat.messages.len() != *count
            || !self.pending(Page::Chat).is_empty()
        {
            return None;
        }
        Some((token, chat.suggestion.as_deref()?))
    }

    pub(super) fn discard_suggestion(&mut self) {
        self.conversation.suggestion_turn = None;
        self.conversation.edited_during_turn = self.busy().is_some();
        if let Some(chat) = &mut self.talk {
            chat.suggestion = None;
        }
    }

    pub(super) fn switch_chat_project(&mut self, previous: PathBuf) {
        if let Err(error) = self.flush_previous_chat() {
            self.notice = format!("草稿未保存 · {error:#}");
        }
        self.discard_suggestion();
        self.park_form();
        let suggest = self.conversation.suggest;
        let inputs = [Key::Message, REQUEST, GOAL, SELECTOR]
            .into_iter()
            .filter_map(|key| self.inputs.remove(&key).map(|value| (key, value)))
            .collect();
        let project = Project {
            chat: self.talk.take(),
            state: std::mem::take(&mut self.conversation),
            inputs,
            answers: std::mem::take(&mut self.parked_forms),
        };
        if project.has_edits()
            || project.state.draft_conflict
            || project.state.awaiting_template.is_some()
        {
            self.chat_projects.insert(previous, project);
        }
        if let Some(project) = self
            .library
            .project()
            .and_then(|path| self.chat_projects.remove(path))
        {
            self.talk = project.chat;
            self.conversation = project.state;
            self.inputs.extend(project.inputs);
            self.parked_forms = project.answers;
        }
        self.conversation.suggest = suggest;
    }

    pub(super) fn chat_new(&mut self) -> Result<()> {
        self.sync_chat_draft()?;
        self.leave_launch();
        self.switch_chat(None);
        self.talk = None;
        self.conversation.focus_composer = true;
        self.conversation.view = View::Messages;
        self.page = Page::Chat;
        Ok(())
    }

    fn switch_chat(&mut self, next: Option<&str>) {
        let previous = self.talk.as_ref().map(|chat| chat.id.clone());
        if previous.as_deref() == next {
            return;
        }
        if self
            .form
            .as_ref()
            .is_some_and(|form| form.source == Page::Chat)
        {
            self.park_form();
        }
        let current = Draft {
            saved: self.conversation.saved.take(),
            recipients: std::mem::take(&mut self.conversation.recipients),
            attachment: self.conversation.attachment.take(),
            message: self.inputs.remove(&Key::Message).unwrap_or_default(),
            request: self.inputs.remove(&REQUEST).unwrap_or_default(),
            goal: self.inputs.remove(&GOAL).unwrap_or_default(),
            model: self.conversation.model.take(),
            thinking: self.conversation.thinking.take(),
            awaiting_template: std::mem::take(&mut self.conversation.awaiting_template),
        };
        if current.has_text()
            || !current.recipients.ids.is_empty()
            || current.model.is_some()
            || current.awaiting_template.is_some()
        {
            self.conversation.drafts.insert(previous, current);
        }
        if let Some(draft) = self.conversation.drafts.remove(&next.map(str::to_owned)) {
            self.inputs.insert(Key::Message, draft.message);
            self.inputs.insert(REQUEST, draft.request);
            self.inputs.insert(GOAL, draft.goal);
            self.conversation.model = draft.model;
            self.conversation.thinking = draft.thinking;
            self.conversation.saved = draft.saved;
            self.conversation.recipients = draft.recipients;
            self.conversation.attachment = draft.attachment;
            self.conversation.awaiting_template = draft.awaiting_template;
        }
    }

    // Opening a sidebar row must not recover pending inputs or wake Pi.
    // Use the same snapshot for messages, decisions and the information panel.
    fn open_chat(&mut self, id: String, info: bool) -> Result<()> {
        // A linked task can finish while this same chat remains mounted.
        if self
            .talk
            .as_ref()
            .is_some_and(|thread| thread.id == id && thread.related_workflows.is_empty())
        {
            self.show_chat(info);
            return Ok(());
        }
        self.read_chat(id, info)
    }

    fn read_chat(&mut self, id: String, info: bool) -> Result<()> {
        self.spawn("读取会话", move |dir| {
            let chat = Box::new(sessions::source_history(dir, &id, &id)?);
            Ok(Update::Chat(Box::new(Reply::Open { chat, info })))
        })
    }

    fn show_chat(&mut self, info: bool) {
        self.conversation.returning_task = None;
        self.conversation.source = None;
        self.conversation.view = if info { View::Status } else { View::Messages };
        self.page = Page::Chat;
    }

    pub(super) fn chat_resume(&mut self, id: String) -> Result<()> {
        self.sync_chat_draft()?;
        self.leave_launch();
        self.chat_turn(Turn::Resume(id))
    }

    pub(super) fn chat_send(&mut self) -> Result<()> {
        self.sync_chat_draft()?;
        ensure!(
            self.recipients_current(),
            "原团队或角色已更改，请重新点名或选择助手协调。"
        );
        let message = self.value(Key::Message);
        ensure!(!message.trim().is_empty(), "请输入消息。");
        self.chat_turn(Turn::Send(message.to_owned()))
    }

    pub(super) fn chat_answer(&mut self, reply: Value) -> Result<()> {
        let chat = self.talk.as_ref().context("会话已切换。")?;
        ensure!(
            self.form
                .as_ref()
                .is_some_and(|f| f.owner == chat.id && f.source == Page::Chat),
            "会话已切换，请重新打开问题。"
        );
        self.chat_turn(Turn::Answer(reply))
    }

    pub(crate) fn chat_revision(&mut self, stamp: Stamp) -> Result<()> {
        self.chat_turn(Turn::Generate(
            stamp.prompt()?,
            Destination::Revision(Box::new(stamp)),
        ))
    }

    fn chat_turn(&mut self, turn: Turn) -> Result<()> {
        if matches!(turn, Turn::Send(_) | Turn::Generate(..)) {
            ensure!(
                self.pending(Page::Chat).is_empty(),
                "请先回答会话中的问题。"
            );
        }
        self.discard_suggestion();
        let recipients = if matches!(turn, Turn::Send(_)) {
            self.conversation.recipients.ids.clone()
        } else {
            Vec::new()
        };
        let digest = self.conversation.recipients.digest.clone();
        let expected_model = self.talk.as_ref().and_then(|chat| chat.model.clone());
        let (label, id, model) = match &turn {
            // Recovery uses the persisted selector of the target session.
            Turn::Resume(id) => ("恢复会话", Some(id.clone()), None),
            _ => {
                let label = if matches!(turn, Turn::Generate(..)) {
                    "Agent 正在起草模板"
                } else if !recipients.is_empty() {
                    "正在等待点名回复"
                } else {
                    "Agent 正在回复"
                };
                (
                    label,
                    self.talk.as_ref().map(|chat| chat.id.clone()),
                    self.conversation.model.clone(),
                )
            }
        };
        let suggest = self.conversation.suggest
            && self.conversation.awaiting_template.is_none()
            && turn.allows_suggestion();
        let submitted = match &turn {
            Turn::Send(text) => Some(self.submitted_message(text)?),
            _ => None,
        };
        let target = id.clone();
        let thinking = model.as_ref().and(self.conversation.thinking.clone());
        let preview = submitted.as_ref().map(|text| orbita_app::chat::Message {
            author: "user".into(),
            text: text.clone(),
            message_id: None,
            run_id: None,
            request_id: None,
            workflow: None,
            recipients: recipients.clone(),
            shared_workspace_writers: None,
            invitation_capacity: None,
            recipient_names: self
                .talk
                .as_ref()
                .and_then(|chat| chat.team.as_ref())
                .and_then(|team| team["roles"].as_array())
                .map(|roles| {
                    recipients
                        .iter()
                        .filter_map(|id| {
                            roles.iter().find(|r| r["id"] == id.as_str())?["name"]
                                .as_str()
                                .map(str::to_owned)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            from: None,
            task: None,
        });
        let structured_reply = matches!(turn, Turn::Generate(..))
            || (!matches!(turn, Turn::Send(_)) && self.conversation.awaiting_template.is_some());
        let work = move |dir: &std::path::Path, stream: orbita::workflow::chat::ChatStream| {
            if let Some(id) = &model {
                check_choice(&chat_catalog(dir)?, id, thinking.as_deref())?;
            }
            let stream = stream.with_thinking(thinking)?;
            let input = match &turn {
                Turn::Send(_) => {
                    let text = submitted.as_deref().unwrap();
                    if recipients.is_empty() {
                        sessions::Input::Message(text)
                    } else {
                        sessions::Input::Invite {
                            text,
                            recipients: &recipients,
                            expected: sessions::InvitationContext {
                                team_digest: &digest,
                                model: expected_model.as_deref(),
                            },
                        }
                    }
                }
                Turn::Generate(text, _) => sessions::Input::Message(text),
                Turn::Answer(value) => sessions::Input::Answer(value),
                Turn::Resume(_) => sessions::Input::Resume,
            };
            let (chat, error) =
                match sessions::turn(dir, stream, id.as_deref(), model.as_deref(), input, suggest)?
                {
                    sessions::Reply::Turn(chat, error) => (chat, error),
                    sessions::Reply::Stopped(chat) => {
                        return Ok(Update::Chat(Box::new(Reply::Stopped(Box::new(chat)))));
                    }
                };
            let reply = Reply::Turn {
                chat: Box::new(chat),
                turn,
                error,
            };
            Ok(Update::Chat(Box::new(reply)))
        };
        self.spawn_chat(label, target.as_deref(), structured_reply, preview, work)
    }

    fn remember_chat(
        &mut self,
        chat: Chat,
        adopted: bool,
        guard: Option<LibraryWrite>,
    ) -> Result<()> {
        let chat = self.talk.insert(chat);
        self.library.remember(chat, guard).with_context(|| {
            format!(
                "会话 {} 已存在，但未能保存本地历史索引。当前会话和草稿已保留。",
                chat.id
            )
        })?;
        let previous = adopted.then(|| self.conversation.saved.take()).flatten();
        self.sync_chat_draft()?;
        if let Some((key, saved)) = previous {
            saved.remove_if_unchanged(&self.library.root().join("chat-drafts"), &key)?;
        }
        Ok(())
    }

    fn adopt_chat(&mut self, chat: Chat, info: bool) -> Result<()> {
        self.sync_chat_draft()?;
        self.discard_suggestion();
        self.switch_chat(Some(&chat.id));
        self.reconcile_chat_answers(&chat);
        self.talk = Some(chat);
        self.show_chat(info);
        Ok(())
    }

    pub(super) fn chat_received(&mut self, reply: Reply) -> Result<()> {
        let (mut chat, turn, error) = match reply {
            Reply::Open { chat, info } => return self.adopt_chat(*chat, info),
            Reply::ReturnToSource { chat, task } => {
                ensure!(
                    self.page == Page::Run
                        && self.run.as_ref().is_some_and(|run| run.id == task
                            && !run.context.read_only
                            && !run.context.damaged
                            && run.context.source_thread.as_deref() == Some(chat.id.as_str())),
                    "任务已切换，无法返回原会话。"
                );
                let id = chat.id.clone();
                let current_item = chat.workflow_item(&task).is_some();
                self.adopt_chat(*chat, true)?;
                let expanded = &mut self.conversation.expanded;
                if current_item {
                    expanded.remove(&(id.clone(), Disclosure::Relations));
                    expanded.insert((id, Disclosure::Tasks));
                } else {
                    expanded.insert((id, Disclosure::Relations));
                }
                self.conversation.returning_task = Some(task);
                return Ok(());
            }
            Reply::Source(chat) => {
                // A delegated session is a read-only overlay. Keep the root,
                // its composer and pending decisions mounted underneath it.
                self.conversation.source = Some(chat);
                self.conversation.view = View::Status;
                return Ok(());
            }
            Reply::Stopped(chat) => {
                let adopted = self.talk.is_none();
                if !adopted {
                    self.switch_chat(Some(&chat.id));
                }
                self.reconcile_chat_answers(&chat);
                self.conversation.edited_during_turn = false;
                self.conversation.awaiting_template = None;
                // The first stopped reply also owns a reserved Pi session. Persist
                // its draft and attachment before removing the unchanged unbound copy.
                self.remember_chat(*chat, adopted, None)?;
                self.notice = "已停止回复".into();
                return Ok(());
            }
            Reply::Team(chat, guard, recipients) => {
                self.page = Page::Chat;
                self.conversation.recipients = Recipients::select(&chat, recipients)?;
                self.conversation.focus_composer = true;
                let adopted = self.talk.is_none();
                self.conversation.view = View::Messages;
                self.discard_suggestion();
                self.reconcile_chat_answers(&chat);
                self.remember_chat(*chat, adopted, Some(guard))
                    .context("会话团队已更新，但本地保存未完成。")?;
                self.notice = "会话团队已更新，尚未发送消息".into();
                return Ok(());
            }
            Reply::Profiles(profiles) => {
                self.conversation.model_picker = Some(ModelPicker::Loaded(profiles));
                return Ok(());
            }
            Reply::Turn { chat, turn, error } => (*chat, turn, error),
        };
        if let Turn::Resume(expected) = &turn {
            ensure!(*expected == chat.id, "恢复的会话与请求不符。");
            self.switch_chat(Some(&chat.id));
        } else {
            ensure!(
                self.talk
                    .as_ref()
                    .is_none_or(|current| current.id == chat.id),
                "会话已切换，已忽略旧回复。"
            );
            // Pi stores the model selector, but --thinking is a per-launch
            // override. Preserve the selected pair for subsequent turns.
            if error.is_none() && self.conversation.thinking.is_none() {
                self.conversation.model = None;
            }
        }
        let adopted = self.talk.is_none() && !matches!(turn, Turn::Resume(_));
        let allows_suggestion = turn.allows_suggestion();
        if let Turn::Generate(_, destination) = turn {
            self.conversation.awaiting_template = Some(destination);
        } else if let Turn::Send(sent) = &turn
            && error.is_none()
        {
            self.conversation.attachment = None;
            if !self.conversation.edited_during_turn && self.value(Key::Message) == sent {
                self.inputs.remove(&Key::Message);
            }
            self.conversation.awaiting_template = None;
        }
        let revising = self.conversation.awaiting_template.is_some()
            && matches!(
                self.conversation.view,
                View::Template {
                    from: Page::Preview,
                    ..
                }
            );
        self.page = Page::Chat;
        self.reconcile_chat_answers(&chat);
        self.conversation.suggestion_turn = None;
        if self.conversation.suggest
            && !self.conversation.edited_during_turn
            && error.is_none()
            && allows_suggestion
            && self.value(Key::Message).is_empty()
            && self.conversation.awaiting_template.is_none()
            && chat::decisions(&chat.pending).is_empty()
            && chat.messages.last().is_some_and(|m| {
                matches!(m.author.as_str(), "assistant" | "agent") && !m.text.trim().is_empty()
            })
            && chat
                .suggestion
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty())
        {
            self.conversation.suggestion_turn =
                Some((chat.id.clone(), chat.messages.len(), orbita::id()));
        } else {
            chat.suggestion = None;
        }
        self.conversation.edited_during_turn = false;
        self.remember_chat(chat, adopted, None)?;
        let pending = !self.pending(Page::Chat).is_empty();
        if !revising || !pending {
            self.conversation.view = View::Messages;
        }
        // Keep the exact manual edits visible on parse errors or interrupted first sends.
        if revising && !pending {
            self.page = Page::Preview;
        }
        if let Some(error) = error {
            return Err(error.context("首次发送中断，可恢复此会话继续。"));
        }
        if !pending && let Some(target) = self.conversation.awaiting_template.take() {
            match &target {
                Destination::Studio(_) => self.conversation.view = View::Studio,
                Destination::Revision(_) => self.page = Page::Studio,
                _ => {}
            }
            let messages = &self.talk.as_ref().context("Missing chat")?.messages;
            let latest = messages
                .iter()
                .rev()
                .find(|msg| matches!(msg.author.as_str(), "assistant" | "user"))
                .filter(|msg| msg.author == "assistant")
                .context("Agent 尚未返回模板。")?;
            let mut snapshot =
                template::parse(&latest.text).context("模板校验失败，需求已保留。")?;
            let raw = snapshot["definition"].take();
            match target {
                Destination::Preview => {
                    self.preview_template(raw)?;
                    self.inputs.remove(&REQUEST);
                }
                Destination::Studio(goal) => {
                    self.studio_template(raw, goal)?;
                    self.conversation.view = View::Messages;
                    self.inputs.remove(&GOAL);
                }
                Destination::Revision(stamp) => self.receive_revision(*stamp, raw)?,
            }
        }
        Ok(())
    }
}
