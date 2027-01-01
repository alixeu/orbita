use super::{Key, Model, Page, Update, Workflow};
use anyhow::{Context, Result, ensure};
use orbita_app::engine::{
    self,
    details::{self, Card, Input, Results},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

// Library::choose_project canonicalizes the path. The engine token binds the
// operation, input contract, revision and candidate, independently of row order.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Owner {
    project: Option<PathBuf>,
    task: String,
}

#[derive(PartialEq, Eq, Hash)]
pub(super) struct ActionKey {
    // Only a validated Loaded response may bind a task for submission.
    owner: Option<Owner>,
    token: String,
}

struct Draft {
    text: String,
    workflow: Option<String>,
}

#[derive(Default)]
pub(super) struct Drafts {
    parked: HashMap<ActionKey, Draft>,
    rejected: HashMap<Owner, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    #[default]
    Overview,
    Unsent,
    Version(usize),
    Compare,
    Action(usize),
}

mod sources;
pub use sources::SourcePage;

#[derive(Default)]
pub struct State {
    sources: Vec<SourcePage>,
    child_expanded: std::collections::HashSet<(Owner, String, i64)>,
    pub results: Option<Results>,
    pub cards: Vec<Card>,
    pub selection: Selection,
    pub workflow: Option<String>,
    pub confirmation: Option<Value>,
    owner: Option<Owner>,
    confirmed_token: Option<String>,
    target: Option<Workflow>,
}

impl State {
    fn invalidate_confirmation(&mut self) {
        self.confirmation = None;
        self.confirmed_token = None;
        self.target = None;
    }

    fn action_key(&self) -> Option<ActionKey> {
        let Selection::Action(i) = self.selection else {
            return None;
        };
        Some(ActionKey {
            owner: self.owner.clone(),
            token: self.cards.get(i)?.token.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    OpenSession {
        task: String,
        revision: i64,
        event: i64,
        index: usize,
    },
    ChildReceipt {
        key: String,
        anchor: i64,
        receipt: i64,
        expand: bool,
    },
    Source(i64),
    ReturnSource,
    ExpandReceipt(i64),
    AnswerSource(i64),
    Select(Selection),
    Workflow(String),
    Submit,
    Edit,
    Confirm,
}

pub(super) enum Response {
    Source(Owner, i64, i64, usize, bool, details::SessionHistory),
    Loaded(Owner, Box<engine::Run>, Results),
    Applied(ActionKey, Result<Box<engine::Run>>),
    Rejected(
        ActionKey,
        anyhow::Error,
        Result<(Box<engine::Run>, Results)>,
    ),
    Exported(PathBuf),
}

fn payload(kind: Input, text: &str, workflow: Option<&Path>) -> Result<Value> {
    match kind {
        Input::None => Ok(json!({})),
        Input::OptionalText if text.trim().is_empty() => Ok(json!({})),
        Input::Text | Input::OptionalText => {
            ensure!(!text.trim().is_empty(), "请输入内容。");
            Ok(json!({"text": text}))
        }
        Input::Workflow => {
            let path = workflow.context("请选择工作流。")?;
            ensure!(!text.trim().is_empty(), "请输入任务简报。");
            Ok(json!({"workflow": path.to_str().context("工作流路径无效。")?, "text": text}))
        }
    }
}

impl Model {
    fn details_owner(&self, id: &str) -> Owner {
        Owner {
            project: self.library.project().map(Path::to_owned),
            task: id.to_owned(),
        }
    }

    pub fn has_rejected_draft(&self) -> bool {
        self.details.selection == Selection::Unsent
            || self
                .details
                .owner
                .as_ref()
                .is_some_and(|owner| self.detail_drafts.rejected.contains_key(owner))
    }

    pub fn has_unsaved_details(&self) -> bool {
        let active = self.details.action_key();
        !self.detail_drafts.rejected.is_empty()
            || (self.details.selection == Selection::Unsent
                && !self.value(Key::DetailsText).is_empty())
            || (active.is_some()
                && (!self.value(Key::DetailsText).is_empty() || self.details.workflow.is_some()))
            || self
                .detail_drafts
                .parked
                .keys()
                .any(|key| Some(key) != active.as_ref())
    }

    // A failed refresh or directory change must leave the visible form intact.
    // Never include a confirmation, a reviewed definition or a grant in a draft.
    pub(super) fn park_details(&mut self) {
        self.details.invalidate_confirmation();
        if self.details.selection == Selection::Unsent
            && let Some(owner) = &self.details.owner
        {
            let text = self.value(Key::DetailsText).to_owned();
            if text.is_empty() {
                self.detail_drafts.rejected.remove(owner);
            } else {
                self.detail_drafts.rejected.insert(owner.clone(), text);
            }
            return;
        }
        let Some(key) = self.details.action_key() else {
            return;
        };
        let text = self.value(Key::DetailsText);
        if text.is_empty() && self.details.workflow.is_none() {
            self.detail_drafts.parked.remove(&key);
        } else {
            let draft = Draft {
                text: text.to_owned(),
                workflow: self.details.workflow.clone(),
            };
            self.detail_drafts.parked.insert(key, draft);
        }
    }

    pub(super) fn reconcile_details(&mut self, run: &engine::Run) {
        let owner = self.details_owner(&run.id);
        self.detail_drafts.parked.retain(|key, _| {
            key.owner.as_ref() != Some(&owner)
                || run.actions.iter().any(|a| a["token"] == key.token)
        });
    }

    // Opening history or a follow-up can replace the task behind the current form.
    // Preserve only unfinished input.
    pub(super) fn replace_details_run(&mut self, run: engine::Run) {
        if self.run.as_ref().is_some_and(|old| {
            old.id != run.id
                || old.context.revision != run.context.revision
                || old.context.is_subtask != run.context.is_subtask
        }) {
            self.tracking.session = None;
            self.tracking.viewer = None;
            if self.form.as_ref().is_some_and(|f| f.source != Page::Chat) {
                self.park_form();
            }
        }
        self.park_details();
        self.reconcile_details(&run);
        self.inputs.remove(&Key::DetailsText);
        self.details = State::default();
        self.tracking.loaded_from = None;
        self.event = run.events.len().saturating_sub(1);
        self.snapshot = Workflow::from_definition(&run.definition).ok();
        self.recording_faces = self
            .snapshot
            .as_ref()
            .map(|flow| {
                self.library
                    .recording_faces(flow, run.context.workflow_key.as_deref())
            })
            .unwrap_or_default();
        self.run = Some(run);
        self.restore_run_answers();
        self.review = None;
    }

    pub(super) fn replace_returned_run(&mut self, run: engine::Run) {
        let sources = std::mem::take(&mut self.details.sources);
        let loaded_from = self.tracking.loaded_from;
        self.replace_details_run(run);
        self.tracking.loaded_from = loaded_from;
        self.details.sources = sources;
    }

    fn select_details(&mut self, selection: Selection) {
        self.park_details();
        self.inputs.remove(&Key::DetailsText);
        self.details.workflow = None;
        self.details.selection = selection;
        if selection == Selection::Unsent
            && let Some(owner) = &self.details.owner
            && let Some(text) = self.detail_drafts.rejected.remove(owner)
        {
            self.inputs.insert(Key::DetailsText, text);
        }
        if let Some(key) = self.details.action_key()
            && let Some(draft) = self.detail_drafts.parked.remove(&key)
        {
            self.inputs.insert(Key::DetailsText, draft.text);
            self.details.workflow = draft
                .workflow
                .filter(|key| self.library.path_for(key).is_ok());
        }
    }

    pub(super) fn open_details(&mut self) -> Result<()> {
        self.details.invalidate_confirmation();
        let id = self.run_id()?;
        let owner = self.details_owner(&id);
        self.spawn("读取任务详情", move |repo| {
            let (run, results) = details::read(repo, &id)?;
            Ok(Update::Details(Box::new(Response::Loaded(
                owner,
                Box::new(run),
                results,
            ))))
        })
    }

    pub(super) fn details_response(&mut self, response: Response) -> Result<()> {
        match response {
            Response::Source(owner, revision, origin, depth, direct, history) => {
                self.receive_source(owner, revision, origin, depth, direct, history)?;
            }
            Response::Loaded(owner, run, results) => {
                ensure!(
                    owner == self.details_owner(&self.run_id()?) && run.id == owner.task,
                    "任务已切换，请刷新。"
                );
                let cards = run
                    .actions
                    .iter()
                    .map(Card::deserialize)
                    .collect::<Result<Vec<_>, _>>()?;
                let previous = self
                    .details
                    .action_key()
                    .filter(|key| key.owner.as_ref() == Some(&owner))
                    .and_then(|key| cards.iter().position(|c| c.token == key.token));
                let selection = if let Some(index) = previous {
                    Selection::Action(index)
                } else if !results.versions.is_empty() {
                    Selection::Version(0)
                } else if !cards.is_empty() {
                    Selection::Action(0)
                } else {
                    Selection::Overview
                };
                self.replace_details_run(*run);
                self.details.results = Some(results);
                self.details.owner = Some(owner);
                self.details.cards = cards;
                self.select_details(selection);
            }
            Response::Rejected(key, error, refreshed) => {
                let owner = self.details_owner(&self.run_id()?);
                ensure!(
                    key.owner.as_ref() == Some(&owner)
                        && self.details.action_key().as_ref() == Some(&key),
                    "任务已切换，请刷新。"
                );
                self.park_details();
                // A changed token may never inherit another operation's draft or confirmation.
                // Keep expired input as plain text, including any handoff selection.
                let actions = refreshed
                    .as_ref()
                    .map(|(run, _)| run.actions.as_slice())
                    .unwrap_or_default();
                for card in &self.details.cards {
                    if actions.iter().any(|a| a["token"] == card.token) {
                        continue;
                    }
                    let expired = ActionKey {
                        owner: Some(owner.clone()),
                        token: card.token.clone(),
                    };
                    let Some(draft) = self.detail_drafts.parked.remove(&expired) else {
                        continue;
                    };
                    let saved = self
                        .detail_drafts
                        .rejected
                        .entry(owner.clone())
                        .or_default();
                    if !saved.is_empty() {
                        saved.push_str("\n\n");
                    }
                    if let Some(workflow) = &draft.workflow {
                        saved.push_str(&format!("工作流 {workflow}\n"));
                    }
                    saved.push_str(&draft.text);
                }
                if let Ok((run, results)) = refreshed {
                    self.details_response(Response::Loaded(owner, run, results))?;
                } else {
                    self.details.cards.clear();
                    self.details.invalidate_confirmation();
                    if let Some(run) = self.run.as_mut() {
                        run.actions.clear();
                    }
                    self.select_details(Selection::Overview);
                }
                if self.has_rejected_draft() {
                    self.select_details(Selection::Unsent);
                }
                return Err(error);
            }
            Response::Applied(key, updated) => {
                // Applying and re-reading are separate operations. If just the
                // read fails, the submitted brief must not be offered again.
                self.detail_drafts.parked.remove(&key);
                ensure!(
                    self.details.action_key().as_ref() == Some(&key),
                    "任务已切换，请刷新。"
                );
                self.inputs.remove(&Key::DetailsText);
                self.details = State::default();
                self.replace_details_run(*updated?);
                self.page = Page::Run;
            }
            Response::Exported(path) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.notice = format!("已导出 {name}");
            }
        }
        Ok(())
    }

    pub(super) fn details_command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::OpenSession { .. }
            | Command::ChildReceipt { .. }
            | Command::Source(_)
            | Command::ReturnSource
            | Command::AnswerSource(_)
            | Command::ExpandReceipt(_) => self.source_command(command)?,
            _ if self.page != Page::Details => anyhow::bail!("请先打开任务详情。"),
            Command::Select(selection) => self.select_details(selection),
            Command::Workflow(key) => {
                self.library.design(&key)?;
                self.details.workflow = Some(key);
                self.details.invalidate_confirmation();
            }
            Command::Edit => self.details.invalidate_confirmation(),
            Command::Submit | Command::Confirm => {
                let Selection::Action(i) = self.details.selection else {
                    anyhow::bail!("请选择待办操作。");
                };
                let card = self.details.cards.get(i).context("请刷新待办操作。")?;
                let path = self
                    .details
                    .workflow
                    .as_deref()
                    .map(|key| self.library.path_for(key))
                    .transpose()?;
                let input = payload(card.input, self.value(Key::DetailsText), path.as_deref())?;
                let token = card.token.clone();
                let target = if card.input == Input::Workflow {
                    let key = self.details.workflow.as_deref().context("请选择工作流。")?;
                    Some(self.library.design(key)?.validate()?)
                } else {
                    None
                };
                if matches!(command, Command::Confirm) {
                    ensure!(
                        self.details.confirmation.take().as_ref() == Some(&input)
                            && self.details.confirmed_token.take().as_ref() == Some(&token)
                            && self
                                .details
                                .target
                                .take()
                                .as_ref()
                                .map(Workflow::definition)
                                == target.as_ref().map(Workflow::definition),
                        "操作、输入或目标模板已更改，请重新核对。"
                    );
                } else if card.confirm || target.is_some() {
                    self.details.confirmation = Some(input);
                    self.details.confirmed_token = Some(token);
                    self.details.target = target;
                    return Ok(());
                }
                let id = self.run_id()?;
                ensure!(
                    self.details.owner.as_ref() == Some(&self.details_owner(&id))
                        && self
                            .run
                            .as_ref()
                            .is_some_and(|r| r.actions.iter().any(|a| a["token"] == token)),
                    "待办已更改，请刷新。"
                );
                let key = self.details.action_key().context("请刷新待办操作。")?;
                self.spawn("正在提交操作", move |repo| {
                    let mut input = input;
                    // Runtime re-checks the source token. Freeze exactly the target
                    // reviewed at confirmation, including any expanded prompts.
                    let _pinned = if let Some(target) = target {
                        let temp = tempfile::tempdir()?;
                        let path = temp.path().join("workflow.json");
                        target.save(&path)?;
                        input["workflow"] = json!(path);
                        Some(temp)
                    } else {
                        None
                    };
                    let updated = match details::apply(repo, &id, &token, &input) {
                        Ok(updated) => updated,
                        Err(error) => {
                            let refreshed = details::read(repo, &id)
                                .map(|(run, results)| (Box::new(run), results));
                            let error = match &refreshed {
                                Ok(_) => error.context("操作未完成，已刷新任务。"),
                                Err(refresh) => error.context(format!(
                                    "操作未完成，刷新失败，请重新读取任务。{refresh}"
                                )),
                            };
                            return Ok(Update::Details(Box::new(Response::Rejected(
                                key, error, refreshed,
                            ))));
                        }
                    };
                    let run = engine::inspect(repo, &updated)
                        .map(Box::new)
                        .with_context(|| format!("操作已提交，请重新打开任务 {updated}。"));
                    Ok(Update::Details(Box::new(Response::Applied(key, run))))
                })?;
            }
        }
        Ok(())
    }

    pub fn export_task(&mut self, path: PathBuf, summary: bool) -> Result<()> {
        let id = self.run_id()?;
        self.spawn("导出任务记录", move |repo| {
            if summary {
                details::export_summary(repo, &id, &path)?;
            } else {
                details::export_task(repo, &id, &path)?;
            }
            Ok(Update::Details(Box::new(Response::Exported(path))))
        })
    }
}
