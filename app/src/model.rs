pub mod conversation;
pub mod details;
pub mod editing;
mod launch;
pub mod operations;
pub mod preferences;
mod stop;
mod stream;
pub mod studio;
pub(crate) mod todos;
pub mod tracking;

use crate::library::{Library, LiveLocation, LiveView, ProjectLocation, SavedView};
use anyhow::{Context, Result, ensure};
use launch::LaunchState;
use orbita_app::{
    chat::{self, Chat, Decision},
    engine::{
        self, Run, Summary,
        review::{self, Review},
        workflows::Workflow,
    },
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Studio,
    Agent,
    Launch,
    Library,
    Chat,
    Run,
    History,
    Decision,
    Review,
    Details,
    Activity,
    Controls,
    Blank,
    Preview,
    Pick,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Key {
    Studio(usize),
    Brief,
    Message,
    Other(usize),
    ChatField(usize),
    DetailsText,
    TemplateName,
    EntryId,
    EntryPrompt,
    TemplateText,
}

#[derive(Clone, Debug)]
pub enum Action {
    Studio(studio::Command),
    Settings,
    SetPreference(preferences::Preference, usize),
    Go(Page),
    Collection,
    ChooseFolder,
    Import,
    Export,
    Select(String),
    Prepare(bool),
    SwitchBrief(usize),
    Configure,
    Start,
    OpenRun(String),
    Retry(String, i64),
    Advance,
    Stop,
    CloseAgent,
    Send,
    Resume(String),
    NewChat,
    Request(usize),
    Toggle(usize, usize),
    Submit,
    Inspect(bool),
    File(usize),
    Repair,
    Editing(editing::Command),
    Conversation(conversation::Command),
    Tracking(tracking::Command),
    DetailsCommand(details::Command),
    ExportTask,
    ExportSummary,
    DeleteCopy(String),
    BlankPreview,
    RestoreTemplate(String),
    ValidateTemplate,
    SaveTemplate,
    ChooseWorkflow(String),
    Publish,
    Preflight,
    Continuous,
    RefreshOperations,
    TaskOperation(orbita::operations::TaskOperation),
    Channel(orbita::Channel),
    Sync,
}

enum Update {
    Restored {
        project: PathBuf,
        view: SavedView,
        chat: Result<Option<Box<Chat>>>,
        run: Result<Option<Box<Run>>>,
    },
    Launched {
        run: Box<Run>,
        notice: &'static str,
        source: Option<Result<Box<Chat>>>,
    },
    Run(Box<Run>),
    Refreshed(Box<Run>, Option<anyhow::Error>),
    ReturnedRun {
        target: stop::Target,
        anchor: Option<(i64, i64)>,
        run: Box<Run>,
    },
    Chat(Box<conversation::Reply>),
    Details(Box<details::Response>),
    Editing(Box<editing::Response>),
    Tracking(Box<tracking::Response>),
    Operations(Box<operations::Response>),
    Review(Review, bool),
    Configured,
}

struct Job {
    label: &'static str,
    receiver: Receiver<Result<Update>>,
    kind: JobKind,
}

enum JobKind {
    Plain,
    Chat(Box<stream::Live>),
    Round(Round),
}

struct Round {
    stop: Arc<AtomicBool>,
    progress: Receiver<Run>,
}

pub struct Form {
    pub source: Page,
    owner: String,
    pub requests: Vec<Draft>,
    pub request: usize,
}

pub struct Draft {
    pub decision: Decision,
    pub selections: Vec<Vec<String>>,
    notes: Vec<String>,
}

impl Draft {
    fn answered(&self) -> bool {
        self.selections.iter().any(|v| !v.is_empty())
            || self.notes.iter().any(|text| !text.is_empty())
    }
}

impl Form {
    fn has_answers(&self) -> bool {
        self.requests.iter().any(Draft::answered)
    }

    pub fn current(&self) -> &Draft {
        &self.requests[self.request]
    }
}

pub struct Model {
    pub studio: studio::State,
    pub settings_open: bool,
    preferences: preferences::State,
    pub library: Library,
    pub page: Page,
    inputs: HashMap<Key, String>,
    pub run: Option<Run>,
    pub snapshot: Option<Workflow>,
    recording_faces: HashMap<String, usize>,
    pub agent: usize,
    pub agent_origin: Page,
    pub event: usize,
    pub history: Vec<Summary>,
    pub talk: Option<Chat>,
    pub launch: LaunchState,
    pub channels: BTreeSet<orbita::Channel>,
    pub operations: Option<orbita::operations::Operations>,
    pub editing: editing::State,
    pub tracking: tracking::State,
    pub details: details::State,
    detail_drafts: details::Drafts,
    pub conversation: conversation::State,
    chat_projects: HashMap<PathBuf, conversation::Project>,
    parked_forms: Vec<Form>,
    pub preview_source: Page,
    drafts: launch::Drafts,
    pub form: Option<Form>,
    pub review: Option<Review>,
    pub task_review: bool,
    pub file: usize,
    pub notice: String,
    pub(crate) background: Vec<stop::Background>,
    finishing_rounds: HashMap<PathBuf, Receiver<Result<Update>>>,
    job: Option<Job>,
    workflow_stop: Option<stop::Pending>,
}

impl Model {
    pub fn open(root: PathBuf) -> Result<Self> {
        let mut model = Self::workspace(Library::open(root)?);
        model.restore_location(false)?;
        Ok(model)
    }

    fn saved_live(&self) -> Option<&LiveLocation> {
        let run = self.run.as_ref()?;
        let location = self.library.location()?;
        let live = location.live.as_ref()?;
        (location.run.as_deref() == Some(run.id.as_str()) && live.revision == run.context.revision)
            .then_some(live)
    }

    pub fn live_location(&self) -> Option<(LiveView, Option<&str>)> {
        self.saved_live()
            .map(|live| (live.view, live.selected.as_deref()))
    }

    pub fn save_live_location(&mut self, view: LiveView, selected: Option<String>) -> Result<()> {
        ensure!(self.page == Page::Run, "请先打开任务。");
        let run = self.run.as_ref().context("请选择任务。")?;
        self.persist_location(
            SavedView::Run,
            Some(LiveLocation {
                revision: run.context.revision,
                view,
                selected,
            }),
        )
    }

    fn save_location(&mut self) -> Result<()> {
        let view = match self.page {
            Page::Chat
                if self.conversation.source.is_none()
                    && matches!(self.conversation.view, conversation::View::Status) =>
            {
                SavedView::ChatInfo
            }
            Page::Chat => SavedView::Chat,
            Page::Run => SavedView::Run,
            Page::Details => SavedView::Details,
            Page::History => SavedView::History,
            Page::Library => SavedView::Library,
            Page::Studio if self.studio.draft.is_none() => SavedView::Studio,
            _ => return Ok(()),
        };
        self.persist_location(view, self.saved_live().cloned())
    }

    fn persist_location(&mut self, view: SavedView, live: Option<LiveLocation>) -> Result<()> {
        self.library
            .save_location(ProjectLocation {
                view,
                live,
                chat: self.talk.as_ref().map(|chat| chat.id.clone()),
                run: self.run.as_ref().map(|run| run.id.clone()),
            })
            .context("未能保存项目浏览位置。")
    }

    fn restore_location(&mut self, parked: bool) -> Result<()> {
        let Some(dir) = self.library.project() else {
            return Ok(());
        };
        let mut location = self
            .library
            .location()
            .cloned()
            .unwrap_or_else(|| ProjectLocation {
                chat: self.library.recent().first().cloned(),
                ..Default::default()
            });
        // An unsent new conversation has no ID. Never attach it to a saved thread.
        if parked {
            location.chat = self.talk.as_ref().map(|chat| chat.id.clone());
        }
        self.page = Page::Chat;
        if location == ProjectLocation::default() {
            return Ok(());
        }
        if dir.canonicalize().as_deref().ok() != Some(dir) || !dir.is_dir() {
            self.notice = "项目目录已更改，请重新打开。".into();
            return Ok(());
        }
        self.spawn("读取项目记录", move |dir| {
            let chat = location
                .chat
                .map(|id| engine::sessions::source_history(dir, &id, &id).map(Box::new))
                .transpose();
            let run = location
                .run
                .map(|id| engine::inspect(dir, &id).map(Box::new))
                .transpose();
            Ok(Update::Restored {
                project: dir.to_owned(),
                view: location.view,
                chat,
                run,
            })
        })
    }

    fn workspace(library: Library) -> Self {
        let preferences = preferences::State::load(library.root());
        let mut conversation = conversation::State::default();
        conversation.suggest = preferences.get(preferences::Preference::Suggestions) == 1;
        Self {
            studio: studio::State::default(),
            settings_open: false,
            preferences,
            library,
            page: Page::Chat,
            inputs: HashMap::new(),
            run: None,
            snapshot: None,
            recording_faces: HashMap::new(),
            agent: 0,
            agent_origin: Page::Run,
            event: 0,
            history: vec![],
            talk: None,
            launch: LaunchState::default(),
            channels: BTreeSet::new(),
            operations: None,
            editing: editing::State::default(),
            tracking: tracking::State::default(),
            details: details::State::default(),
            detail_drafts: details::Drafts::default(),
            conversation,
            chat_projects: HashMap::new(),
            parked_forms: Vec::new(),
            preview_source: Page::Blank,
            drafts: launch::Drafts::default(),
            form: None,
            review: None,
            task_review: false,
            file: 0,
            notice: String::new(),
            background: Vec::new(),
            finishing_rounds: HashMap::new(),
            job: None,
            workflow_stop: None,
        }
    }

    pub fn value(&self, key: Key) -> &str {
        if let Key::Other(i) = key
            && let Some(form) = &self.form
        {
            return &form.current().notes[i];
        }
        self.inputs
            .get(&key)
            .map(String::as_str)
            .unwrap_or_default()
    }

    pub fn set_input(&mut self, key: Key, value: String) {
        // A new draft may be identical to the hidden in-flight submission.
        if key == Key::Message && self.editor_value(key) != value {
            self.discard_suggestion();
        }
        if key == Key::Brief && self.value(key) != value {
            self.launch.invalidate();
        }
        if let Key::Other(i) = key
            && let Some(form) = &mut self.form
        {
            let draft = &mut form.requests[form.request];
            if !draft.decision.questions[i].multiple && !value.trim().is_empty() {
                draft.selections[i].clear();
            }
            draft.notes[i] = value;
        } else {
            self.inputs.insert(key, value);
        }
    }

    pub fn recording_face(&self, id: &str) -> usize {
        self.recording_role(id)
            .map(|(_, portrait)| portrait)
            .unwrap_or_else(|| self.library.face(id))
    }

    pub fn recording_role(&self, id: &str) -> Option<(usize, usize)> {
        let run = self.run.as_ref()?;
        let index = self
            .snapshot
            .as_ref()
            .and_then(|flow| flow.roles.iter().position(|r| r.id == id))
            .unwrap_or_default();
        let face = self
            .recording_faces
            .get(id)
            .copied()
            .unwrap_or_else(|| Library::fallback_face(&run.context.digest, id));
        Some((index, face))
    }

    pub fn has_unsaved_inputs(&self) -> bool {
        let goal = self.value(studio::GOAL);
        self.studio.unsaved()
            || (!goal.trim().is_empty()
                && !studio::PRESETS.contains(&goal)
                && !self.studio.saved_goal(goal))
            || self.unsaved_launch()
            || self.raw_drafts_pending()
            || self.conversation.has_unsaved_drafts()
            || !self.parked_forms.is_empty()
            || self
                .chat_projects
                .values()
                .any(conversation::Project::has_edits)
            || [
                Key::Message,
                conversation::REQUEST,
                conversation::GOAL,
                studio::prose::INPUT,
            ]
            .iter()
            .any(|key| !self.value(*key).is_empty())
            || self.form.as_ref().is_some_and(|form| {
                let pending = self.pending(form.source);
                form.requests
                    .iter()
                    .any(|d| d.answered() && pending.contains(&d.decision))
            })
            || self.has_unsaved_details()
    }

    pub fn busy(&self) -> Option<&'static str> {
        if self.workflow_stop.is_some() {
            return Some("停止中");
        }
        self.job.as_ref().map(|j| j.label)
    }

    pub fn input_disabled(&self, key: Key) -> bool {
        // Only the next draft remains editable while a message is in flight.
        self.job.is_some() && !(key == Key::Message && self.chat_submission().is_some())
    }

    pub fn can_stop(&self) -> bool {
        matches!(self.job.as_ref().map(|j| &j.kind), Some(JobKind::Round(r)) if !r.stop.load(Ordering::Acquire))
    }

    pub fn select_folder(&mut self, path: PathBuf) -> Result<()> {
        self.switch_project(path, true)
    }

    fn switch_project(&mut self, path: PathBuf, resume_page: bool) -> Result<()> {
        ensure!(self.busy().is_none(), "请等待当前操作完成。");
        let path = path.canonicalize()?;
        if self.library.project() == Some(path.as_path()) {
            return Ok(());
        }
        let previous = self.library.project().map(Path::to_owned);
        let parked = self.chat_projects.contains_key(&path);
        let had_project = previous.is_some();
        self.park_details();
        self.changing_project(path, resume_page)?;
        // A first directory adopts the text entered before choosing a project.
        // Only detach the old composer after selection succeeds.
        if let Some(previous) = previous {
            self.switch_chat_project(previous);
        }
        self.run = None;
        self.snapshot = None;
        self.recording_faces.clear();
        self.review = None;
        self.task_review = false;
        self.file = 0;
        self.agent = 0;
        self.event = 0;
        self.history.clear();
        self.tracking = tracking::State::default();
        self.editing = editing::State::default();
        self.details = details::State::default();
        self.channels.clear();
        self.operations = None;
        self.inputs.remove(&Key::DetailsText);
        if !resume_page {
            return Ok(());
        }
        if had_project && !matches!(self.page, Page::Launch | Page::Blank | Page::Preview) {
            return self.restore_location(parked);
        }
        if self.page == Page::Controls {
            self.refresh_operations()?;
        }
        if matches!(self.page, Page::History | Page::Review) {
            self.go(self.page)?;
        } else if !matches!(
            self.page,
            Page::Launch
                | Page::Chat
                | Page::Studio
                | Page::Library
                | Page::Blank
                | Page::Preview
                | Page::Controls
        ) {
            self.go(Page::Studio)?;
        }
        Ok(())
    }

    fn repo(&self) -> Result<PathBuf> {
        self.library
            .project()
            .context("请先选择项目目录。")
            .map(Path::to_path_buf)
    }

    pub fn import(&mut self, path: &Path) -> Result<()> {
        self.library.create(Workflow::read(path)?)?;
        if self.page == Page::Pick {
            self.launch.invalidate();
            self.enter_launch()?;
        } else {
            let key = self
                .library
                .active()
                .context("未找到导入的模板。")?
                .to_owned();
            self.perform(Action::Select(key))?;
        }
        self.notice = "已导入全局模板".into();
        Ok(())
    }

    pub fn perform(&mut self, action: Action) -> Result<()> {
        use Action::*;
        ensure!(self.workflow_stop.is_none(), "正在停止当前运行。");
        self.notice.clear();
        if let Conversation(conversation::Command::StopReply(token)) = &action {
            return self.stop_chat(token);
        }
        if matches!(action, Stop) {
            if let Some(job) = self.job.as_mut()
                && let JobKind::Round(round) = &job.kind
            {
                round.stop.store(true, Ordering::Release);
                job.label = "正在停止本轮";
            }
            return Ok(());
        }
        ensure!(self.job.is_none(), "请等待当前操作完成。");
        if matches!(action, Go(_) | Collection | ChooseFolder | Studio(_)) {
            self.settings_open = false;
        }
        match action {
            Studio(command) => self.studio_command(command)?,
            Settings => self.settings_open = !self.settings_open,
            SetPreference(key, index) => self.set_preference(key, index)?,
            Go(page) => self.go(page)?,
            Collection => self.go(Page::Library)?,
            Editing(command) => self.editing_command(command)?,
            Conversation(command) => {
                if self.page == Page::Pick && matches!(command, conversation::Command::Build) {
                    self.launch.create_from_picker();
                } else if matches!(self.page, Page::Launch | Page::Pick) {
                    self.leave_launch();
                }
                self.conversation_command(command)?;
            }
            Tracking(command) => self.tracking_command(command)?,
            DetailsCommand(command) => self.details_command(command)?,
            BlankPreview => self.blank_preview()?,
            RestoreTemplate(uid) => self.restore_template(&uid)?,
            ValidateTemplate => {
                let flow = Workflow::from_text(self.value(Key::TemplateText))?;
                self.notice = format!("校验通过 · {} 个角色", flow.roles.len());
            }
            SaveTemplate => self.save_template()?,
            DeleteCopy(key) => {
                self.library.delete(&key)?;
                self.studio.detach(&key);
                self.forget_launch_for(&key);
                if self.library.workflow.is_none() {
                    self.page = Page::Library;
                    self.editing = editing::State::default();
                }
                self.notice = "工作流模板已删除".into();
            }
            ChooseWorkflow(key) => {
                self.library.select(&key)?;
                self.launch.invalidate();
                self.enter_launch()?;
            }
            Preflight => self.preflight()?,
            Publish => {
                self.launch.invalidate();
                self.launch.publish = !self.launch.publish;
            }
            RefreshOperations => {
                ensure!(self.page == Page::Controls, "请从运行控制刷新。");
                self.refresh_operations()?;
            }
            TaskOperation(action) => self.task_operation(action)?,
            Channel(kind) => {
                ensure!(
                    self.channel_available(kind),
                    "渠道未配置或任务不可用，请刷新运行控制。"
                );
                if !self.channels.insert(kind) {
                    self.channels.remove(&kind);
                }
            }
            Sync => self.sync_channels()?,
            Continuous => self.start_round(true, None)?,
            Select(key) => self.studio_command(studio::Command::Open(key))?,
            CloseAgent => self.close_agent()?,
            Prepare(handoff) => self.prepare_launch(handoff)?,
            SwitchBrief(index) => self.switch_brief(index)?,
            Configure => self.spawn("创建项目配置", |repo| {
                engine::configure(repo)?;
                Ok(Update::Configured)
            })?,
            Start => self.start()?,
            OpenRun(id) => self.spawn("读取任务", move |dir| {
                Ok(Update::Run(Box::new(engine::inspect(dir, &id)?)))
            })?,
            Retry(id, event) => self.retry(&id, event)?,
            Advance => self.start_round(false, None)?,
            NewChat => self.chat_new()?,
            Resume(id) => self.chat_resume(id)?,
            Send => self.chat_send()?,
            Request(i) => self.request(i)?,
            Toggle(q, i) => self.toggle(q, i),
            Submit => self.submit()?,
            Inspect(task) => self.inspect(task)?,
            File(i) => self.file = i,
            Repair => self.prepare_repair()?,
            ChooseFolder | Import | Export | ExportTask | ExportSummary | Stop => {}
        }
        if self.job.is_none() {
            self.save_location()?;
        }
        Ok(())
    }

    fn go(&mut self, page: Page) -> Result<()> {
        let page = match page {
            Page::Launch if self.library.workflow.is_none() => Page::Library,
            Page::Run if self.run.is_none() => Page::History,
            other => other,
        };
        if page == Page::Library && self.studio.dialog == studio::Dialog::Rename {
            self.studio.dialog = studio::Dialog::None;
        }
        let template_question = page == Page::Decision
            && self.page == Page::Chat
            && matches!(self.conversation.view, conversation::View::Template { .. });
        match page {
            Page::Pick => self.choose_launch_target(),
            Page::Blank if self.page == Page::Pick => self.launch.create_from_picker(),
            Page::Blank if self.page == Page::Preview => self.return_to_blank(),
            Page::Blank | Page::Preview
                if matches!(self.page, Page::Blank | Page::Preview | Page::Chat) => {}
            Page::Launch if self.page != Page::Launch => self.enter_launch()?,
            Page::Launch => {}
            _ if !template_question => self.leave_launch(),
            _ => {}
        }
        if !matches!(page, Page::Chat | Page::Decision)
            || (page == Page::Chat && matches!(self.conversation.view, conversation::View::Status))
        {
            self.conversation.view = conversation::View::Messages;
        }
        if page == Page::History && self.library.project().is_some() {
            self.load_history()?;
        }
        if page == Page::Details {
            self.open_details()?;
        }
        if page == Page::Controls {
            self.refresh_operations()?;
        }
        if page == Page::Review && self.library.project().is_some() {
            self.inspect(self.run.is_some())?;
        }
        if page == Page::Run {
            self.restore_run_answers();
            self.event = self.event_count().saturating_sub(1);
        }
        if page == Page::Decision {
            self.request(0)?;
        }
        self.page = page;
        Ok(())
    }

    fn run_id(&self) -> Result<String> {
        Ok(self.run.as_ref().context("请选择任务。")?.id.clone())
    }

    fn inspect(&mut self, task: bool) -> Result<()> {
        let id = if task { Some(self.run_id()?) } else { None };
        self.spawn("正在读取 Git 变更", move |dir| {
            Ok(Update::Review(review::inspect(dir, id.as_deref())?, task))
        })?;
        self.review = None;
        self.page = Page::Review;
        Ok(())
    }

    pub fn pending(&self, source: Page) -> Vec<Decision> {
        let pending = if source == Page::Chat {
            self.talk.as_ref().map(|c| &c.pending)
        } else {
            self.run.as_ref().map(|r| &r.pending)
        };
        pending.map(chat::decisions).unwrap_or_default()
    }

    // Keep only unfinished answers. Requests are matched again against the
    // actual owner and full question set before any saved edits are reused.
    fn park_form(&mut self) {
        let Some(mut form) = self.form.take() else {
            return;
        };
        let current = if form.source == Page::Chat {
            self.talk.as_ref().map(|c| &c.id)
        } else {
            self.run.as_ref().map(|r| &r.id)
        };
        if current == Some(&form.owner) {
            let pending = self.pending(form.source);
            form.requests
                .retain(|draft| pending.contains(&draft.decision));
        }
        if form.has_answers() {
            form.request = 0;
            self.parked_forms.push(form);
        }
    }

    // A newly loaded snapshot may supersede a parked question. Keep edits
    // for other owners and leave the matching draft parked until requested.
    fn reconcile_chat_answers(&mut self, chat: &Chat) {
        if self.form.as_ref().is_some_and(|f| f.source == Page::Chat) {
            self.park_form();
        }
        let pending = chat::decisions(&chat.pending);
        self.parked_forms.retain_mut(|form| {
            if form.source != Page::Chat || form.owner != chat.id {
                return true;
            }
            form.requests
                .retain(|draft| pending.contains(&draft.decision));
            form.has_answers()
        });
    }

    // The live inline control reads the selected task's active form. Bind
    // only after receiving its own snapshot, with no automatic submission.
    fn restore_run_answers(&mut self) {
        let Some(run) = &self.run else { return };
        let Some(index) = self
            .parked_forms
            .iter()
            .position(|form| form.source != Page::Chat && form.owner == run.id)
        else {
            return;
        };
        let mut form = self.parked_forms.swap_remove(index);
        let pending = self.pending(Page::Run);
        form.requests
            .retain(|draft| pending.contains(&draft.decision));
        if form.has_answers() {
            self.park_form();
            self.form = Some(form);
        }
    }

    fn request(&mut self, i: usize) -> Result<()> {
        let source = if self.page == Page::Decision {
            self.form.as_ref().context("Missing decision")?.source
        } else {
            self.page
        };
        ensure!(
            matches!(source, Page::Chat | Page::Run | Page::Details),
            "请从当前会话或任务处理待答问题。"
        );
        let pending = self.pending(source);
        ensure!(i < pending.len(), "暂无待答请求。");
        let owner = if source == Page::Chat {
            self.talk.as_ref().context("Missing chat")?.id.clone()
        } else {
            self.run_id()?
        };
        // Other channels can answer or reorder requests while this form is
        // closed. Reuse a draft only if its original questions still match.
        self.park_form();
        let mut drafts = self
            .parked_forms
            .iter()
            .position(|f| (f.source == Page::Chat) == (source == Page::Chat) && f.owner == owner)
            .map(|index| self.parked_forms.swap_remove(index).requests)
            .unwrap_or_default();
        let requests = pending
            .into_iter()
            .map(|decision| {
                if let Some(index) = drafts.iter().position(|draft| draft.decision == decision) {
                    return drafts.swap_remove(index);
                }
                let count = decision.questions.len();
                Draft {
                    decision,
                    selections: vec![vec![]; count],
                    notes: vec![String::new(); count],
                }
            })
            .collect();
        self.form = Some(Form {
            source,
            owner,
            requests,
            request: i,
        });
        Ok(())
    }

    fn toggle(&mut self, q: usize, i: usize) {
        let Some(form) = &mut self.form else { return };
        let draft = &mut form.requests[form.request];
        let question = &draft.decision.questions[q];
        let choice = &question.options[i];
        let chosen = &mut draft.selections[q];
        if chosen.contains(choice) {
            chosen.retain(|v| v != choice);
        } else {
            if !question.multiple {
                chosen.clear();
                draft.notes[q].clear();
            }
            chosen.push(choice.clone());
        }
    }

    fn submit(&mut self) -> Result<()> {
        ensure!(self.page == Page::Decision, "请打开当前待答问题。");
        let f = self.form.as_ref().context("Missing decision")?;
        let draft = f.current();
        let owner = match f.source {
            Page::Chat => self.talk.as_ref().map(|chat| &chat.id),
            Page::Run | Page::Details => self.run.as_ref().map(|run| &run.id),
            _ => None,
        };
        ensure!(
            owner == Some(&f.owner) && self.pending(f.source).contains(&draft.decision),
            "待答问题已变更，请重新打开。"
        );
        let reply = chat::answer(&draft.decision, &draft.selections, &draft.notes)?;
        if f.source == Page::Chat {
            self.chat_answer(reply)
        } else {
            let id = self.run_id()?;
            let request = draft.decision.id.clone();
            self.spawn("提交决定", move |dir| {
                Ok(Update::Run(Box::new(engine::answer(
                    dir,
                    &id,
                    &request,
                    &reply["answers"],
                )?)))
            })
        }
    }

    fn spawn(
        &mut self,
        label: &'static str,
        work: impl FnOnce(&Path) -> Result<Update> + Send + 'static,
    ) -> Result<()> {
        // All live runtime, scheduler, Git and model operations pass this boundary.
        let repo = self.repo()?;
        self.spawn_worker(label, JobKind::Plain, move || work(&repo))
    }

    fn spawn_worker(
        &mut self,
        label: &'static str,
        kind: JobKind,
        work: impl FnOnce() -> Result<Update> + Send + 'static,
    ) -> Result<()> {
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("orbita worker".into())
            .spawn(move || {
                let _ = sender.send(work());
            })?;
        self.job = Some(Job {
            kind,
            label,
            receiver,
        });
        Ok(())
    }

    fn event_count(&self) -> usize {
        self.run.as_ref().map_or(0, |r| r.events.len())
    }

    pub fn tick(&mut self) -> Result<bool> {
        if self.workflow_stop.is_some() {
            return self.poll_workflow_stop();
        }
        let Some(job) = &self.job else {
            return self.refresh_due_run(orbita::now());
        };
        let reply = job.receiver.try_recv();
        if matches!(reply, Err(TryRecvError::Empty)) {
            if let JobKind::Round(round) = &job.kind
                && let Ok(current) = round.progress.try_recv()
                && self.run.as_ref() != Some(&current)
            {
                self.event = current.events.len().saturating_sub(1);
                self.run = Some(current);
                return Ok(true);
            }
            return Ok(self.poll_chat());
        }
        let stopped = match self.job.take().unwrap().kind {
            JobKind::Round(round) => Some(round.stop.load(Ordering::Acquire)),
            JobKind::Chat(live) => {
                ensure!(live.current(self), "会话已切换，已忽略旧回复。");
                None
            }
            JobKind::Plain => None,
        };
        self.channels.clear();
        match reply.context("后台操作意外中断，请刷新项目状态。")?? {
            Update::Restored {
                project,
                view,
                chat,
                run,
            } => {
                ensure!(
                    self.library.project() == Some(project.as_path())
                        && project.canonicalize()? == project,
                    "项目已更改，已忽略之前的浏览位置。"
                );
                let mut errors = Vec::new();
                match chat {
                    Ok(Some(chat)) => {
                        if let Err(error) = self.chat_received(conversation::Reply::Open {
                            chat,
                            info: view == SavedView::ChatInfo,
                        }) {
                            errors.push(format!("无法切换会话 · {error:#}"));
                        }
                    }
                    Ok(None) => (),
                    Err(error) => {
                        errors.push(format!("无法恢复会话 · {error:#}"));
                        // Park the unsent draft under its original ID before leaving a stale thread.
                        if self.talk.is_some()
                            && let Err(error) = self.chat_new()
                        {
                            errors.push(format!("无法暂存草稿 · {error:#}"));
                        }
                    }
                }
                match run {
                    Ok(Some(run)) => self.replace_details_run(*run),
                    Ok(None) => (),
                    Err(error) => errors.push(format!("无法恢复任务 · {error:#}")),
                }
                match view {
                    SavedView::Run if self.run.is_some() => self.go(Page::Run)?,
                    SavedView::Details if self.run.is_some() => self.go(Page::Details)?,
                    SavedView::History => self.go(Page::History)?,
                    SavedView::Library => self.go(Page::Library)?,
                    SavedView::Studio => self.go(Page::Studio)?,
                    _ => (),
                }
                for error in errors {
                    if !self.notice.is_empty() {
                        self.notice.push('\n');
                    }
                    self.notice.push_str(&error);
                }
                return Ok(true);
            }
            Update::Refreshed(run, error) => {
                self.replace_details_run(*run);
                if let Some(error) = error {
                    return Err(error);
                }
                return Ok(true);
            }
            Update::ReturnedRun {
                target,
                anchor,
                run,
            } => {
                let project = self.library.project();
                if self.page != Page::Run {
                    return Ok(true);
                }
                if !project.is_some_and(|repo| target.matches(repo, &run)) {
                    if let Some(repo) = project
                        && target.same_task(repo, &run)
                        && self
                            .run
                            .as_ref()
                            .is_some_and(|current| target.same_task(repo, current))
                    {
                        self.notice = "任务身份已更改，请重新打开运行。".into();
                    }
                    return Ok(true);
                }
                let Some(current) = self
                    .run
                    .as_ref()
                    .filter(|current| project.is_some_and(|repo| target.matches(repo, current)))
                else {
                    return Ok(true);
                };
                let Some(background) = self.background.iter().find(|entry| entry.matches(&target))
                else {
                    return Ok(true);
                };
                if !background.accepts_returned(&run)
                    || (current.terminal && !run.terminal)
                    || (current.phase == "cancelled" && run.phase != "cancelled")
                    || (current.context.read_only && !run.context.read_only)
                    || current.events.iter().map(|event| event.id).max()
                        > run.events.iter().map(|event| event.id).max()
                {
                    return Ok(true);
                }
                let anchor = anchor
                    .map(|(revision, event)| {
                        run.events
                            .iter()
                            .position(|item| item.revision == revision && item.id == event)
                            .context("找不到返回位置，请刷新运行记录。")
                    })
                    .transpose()?;
                self.replace_returned_run(*run);
                if let Some(index) = anchor {
                    self.event = index;
                }
                return Ok(true);
            }
            Update::Launched {
                run,
                notice,
                source,
            } => {
                self.inputs.remove(&Key::Brief);
                self.launch = LaunchState::default();
                self.notice = notice.into();
                self.replace_details_run(*run);
                self.page = Page::Run;
                if let Some(source) = source {
                    let chat = source.context("已打开关联任务，但来源会话刷新失败。")?;
                    ensure!(
                        self.talk
                            .as_ref()
                            .is_some_and(|current| current.id == chat.id),
                        "已打开关联任务，但来源会话已切换。"
                    );
                    self.discard_suggestion();
                    self.reconcile_chat_answers(&chat);
                    self.talk = Some(*chat);
                }
            }
            Update::Run(run) => {
                if let Some(stopped) = stopped
                    && !run.action_failed()
                {
                    // A late stop can race with completion or a wait for user input.
                    self.notice = if stopped && !run.terminal && run.can_advance {
                        "本轮已停止，可继续推进"
                    } else {
                        "运行状态已更新"
                    }
                    .into();
                }
                // Opening an existing topic parks the brief only after inspection succeeds.
                self.leave_launch();
                self.replace_details_run(*run);
                self.page = Page::Run;
            }
            Update::Chat(chat) => self.chat_received(*chat)?,
            Update::Editing(response) => self.editing_response(*response)?,
            Update::Details(response) => self.details_response(*response)?,
            Update::Tracking(response) => self.tracking_response(*response)?,
            Update::Configured => self.notice = "已创建 .loop.toml".into(),
            Update::Operations(response) => self.receive_operations(*response)?,
            Update::Review(review, task) => {
                self.file = 0;
                self.task_review = task;
                self.review = Some(review);
            }
        }
        self.save_location()?;
        Ok(true)
    }
}
