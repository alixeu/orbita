use super::{Model, Page, Summary, Update};
use anyhow::{Context, Result, ensure};
use orbita_app::engine::tasks;
use orbita_app::engine::timeline::{self, EventPage, HistoryCursor, HistoryPage};

mod viewer;
use tasks::Activity;
pub use viewer::{Document, Viewer};

const LOADING_HISTORY: &str = "读取运行记录";

#[derive(Default)]
pub struct State {
    pub attention_only: bool,
    pub history_loaded: bool,
    pub page: usize,
    pub viewer: Option<Viewer>,
    pub older: Option<HistoryCursor>,
    pub(super) loaded_from: Option<(i64, i64)>,
    pub selected: Vec<Summary>,
    pub integration: Option<Integration>,
    pub activity: Activity,
    pub thread: Option<usize>,
    pub session: Option<(String, String, orbita_app::engine::details::SessionHistory)>,
}

pub enum Integration {
    Confirm,
    Report(String),
}

#[derive(Clone, Debug)]
pub enum Command {
    View(Document),
    OpenEvent {
        task: String,
        revision: i64,
        event: i64,
    },
    Session(String),
    Back,
    Choose(String, usize),
    ConfirmAnswer(String),
    AttentionOnly(bool),
    OlderHistory,
    NewerHistory,
    OlderEvents,
    Activity,
    Thread(Option<usize>),
    Toggle(String),
    Clear,
    ReviewSelection,
    Cancel,
    Integrate,
}

pub(super) enum Response {
    History(HistoryPage, Option<HistoryCursor>),
    Session(String, String, orbita_app::engine::details::SessionHistory),
    Files(String, usize, orbita_app::engine::review::Review),
    Checked(Box<super::launch::Admission>),
    Events(String, i64, EventPage, Option<(i64, i64)>),
    Activity(String, Activity),
    Integrated(String),
}

impl Model {
    pub(super) fn load_history(&mut self) -> Result<()> {
        self.tracking.integration = None;
        self.tracking.history_loaded = false;
        self.tracking.page = 0;
        self.tracking.older = None;
        self.history.clear();
        self.fetch_history(None)
    }

    pub fn loading_history(&self) -> bool {
        self.busy() == Some(LOADING_HISTORY)
    }

    fn fetch_history(&mut self, cursor: Option<HistoryCursor>) -> Result<()> {
        let attention_only = self.tracking.attention_only;
        self.spawn(LOADING_HISTORY, move |repo| {
            let page = if attention_only {
                timeline::attention_page(repo, cursor)?
            } else {
                timeline::history_page(repo, cursor)?
            };
            Ok(Update::Tracking(Box::new(Response::History(page, cursor))))
        })
    }

    pub fn decision_ready(&self) -> bool {
        if self.page != Page::Decision || self.busy().is_some() {
            return false;
        }
        let Some(form) = &self.form else { return false };
        let draft = form.current();
        let owner = match form.source {
            Page::Chat => self.talk.as_ref().map(|t| &t.id),
            Page::Run | Page::Details => self.run.as_ref().map(|r| &r.id),
            _ => None,
        };
        owner == Some(&form.owner)
            && self.pending(form.source).contains(&draft.decision)
            && orbita_app::chat::answer(&draft.decision, &draft.selections, &draft.notes).is_ok()
    }

    pub fn inline_answer(&self) -> Option<&super::Draft> {
        let form = self.form.as_ref()?;
        let run = self.run.as_ref()?;
        let draft = form.current();
        (form.owner == run.id
            && form.source == Page::Run
            && draft.decision.allows_inline()
            && self.pending(Page::Run).first() == Some(&draft.decision))
        .then_some(draft)
    }

    pub fn history_items(&self) -> &[Summary] {
        self.history
            .chunks(timeline::PAGE_SIZE)
            .nth(self.tracking.page)
            .unwrap_or_default()
    }

    pub fn has_older_history(&self) -> bool {
        self.tracking.older.is_some()
            || (self.tracking.page + 1) * timeline::PAGE_SIZE < self.history.len()
    }

    fn load_events(&mut self, target: Option<(i64, i64)>) -> Result<()> {
        let run = self.run.as_ref().context("请选择任务。")?;
        let id = run.id.clone();
        let cursor = run.older_events.context("已到最早记录。")?;
        self.spawn("读取更早的事件", move |repo| {
            let mut page = timeline::older_events(repo, &id, cursor)?;
            if let Some((revision, event)) = target {
                let mut before = cursor;
                let mut newer = Vec::new();
                while !page
                    .events
                    .iter()
                    .any(|e| e.id == event && e.revision == revision)
                {
                    // Even pages containing only hidden Pi rows advance the raw
                    // cursor. Once past the target, no earlier page can contain it.
                    before = page
                        .older
                        .filter(|&next| next < before && next > event)
                        .context("找不到此事件，请刷新运行记录。")?;
                    newer.push(page.events);
                    page = timeline::older_events(repo, &id, before)?;
                }
                page.events.extend(newer.into_iter().rev().flatten());
            }
            Ok(Update::Tracking(Box::new(Response::Events(
                id, cursor, page, target,
            ))))
        })
    }

    pub(super) fn tracking_command(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Session(key) => {
                ensure!(
                    self.page == Page::Run && self.run.as_ref().is_some_and(|r| !r.context.damaged),
                    "请打开运行记录。"
                );
                let run = self.run.as_ref().context("任务记录不可用。")?;
                let owner = run.id.clone();
                let link = run
                    .context
                    .links
                    .iter()
                    .find(|link| {
                        link.record.as_ref().is_some_and(|event| {
                            matches!(event.kind.as_str(), "pi_session" | "workflow_hook")
                                && !event.session.is_empty()
                                && format!("{}:{}", link.task, event.id) == key
                        })
                    })
                    .context("会话启动记录已切换。")?;
                let event = link.record.as_ref().context("缺少会话启动记录。")?;
                let (revision, anchor) = (event.revision, event.id);
                let task = link.task.clone();
                // Live child sessions keep the in-place composer. Closed sessions
                // and the root can open the full history page.
                if task == owner
                    && (run.terminal
                        || (link.parent_node.is_empty()
                            && link.parent_session.is_empty()
                            // A resumed Pi session can inherit its parent from
                            // the node assignment rather than the launch event.
                            && !crate::trace::project(run).iter().any(|node| {
                                node.id == key && node.parent.is_some() && node.status == "running"
                            })))
                    && let Some(index) = run.events.iter().position(|e| {
                        e.id == anchor && e.revision == revision && e.session == event.session
                    })
                {
                    return self.details_command(super::details::Command::OpenSession {
                        task,
                        revision,
                        event: anchor,
                        index,
                    });
                }
                self.tracking.session = None;
                self.spawn("核对会话记录", move |repo| {
                    let history = orbita_app::engine::details::session_history(
                        repo, &task, revision, anchor,
                    )?;
                    Ok(Update::Tracking(Box::new(Response::Session(
                        owner, key, history,
                    ))))
                })?;
            }
            Command::View(page) => self.view_document(page)?,
            Command::OpenEvent {
                task,
                revision,
                event,
            } => {
                let run = self
                    .run
                    .as_ref()
                    .filter(|r| self.page == Page::Run && r.id == task)
                    .context("任务已切换。")?;
                if let Some(index) = run
                    .events
                    .iter()
                    .position(|e| e.id == event && e.revision == revision)
                {
                    return self.view_document(Document::Event(index));
                }
                ensure!(
                    run.older_events.is_some_and(|before| event < before)
                        && run.context.links.iter().any(|link| link.task == task
                            && link
                                .record
                                .as_ref()
                                .is_some_and(|e| e.id == event && e.revision == revision)),
                    "找不到此事件，请刷新运行记录。"
                );
                self.load_events(Some((revision, event)))?;
            }
            Command::Back => {
                if self.page == Page::Agent
                    && self
                        .viewer()
                        .is_some_and(|viewer| viewer.documents.len() == 1)
                {
                    self.close_agent()?;
                } else {
                    self.close_document()?;
                }
            }
            Command::ConfirmAnswer(id) => {
                ensure!(
                    self.page == Page::Run
                        && self.inline_answer().is_some_and(
                            |draft| draft.decision.id == id && !draft.selections[0].is_empty()
                        ),
                    "请先核对当前问题。"
                );
                self.page = Page::Decision;
                self.submit()?;
            }
            Command::Choose(request, choice) => {
                ensure!(self.page == Page::Run, "请打开当前任务。");
                let pending = self.pending(Page::Run);
                let current = pending.first().context("请刷新待答问题。")?;
                ensure!(
                    current.id == request
                        && current.allows_inline()
                        && choice < current.questions[0].options.len(),
                    "问题已更改。"
                );
                self.request(0)?;
                self.toggle(0, choice);
            }
            Command::AttentionOnly(only) => {
                ensure!(self.page == Page::History, "请打开运行历史。");
                self.tracking.attention_only = only;
                self.load_history()?;
            }
            Command::OlderHistory => {
                if (self.tracking.page + 1) * timeline::PAGE_SIZE < self.history.len() {
                    self.tracking.page += 1;
                } else if let Some(cursor) = self.tracking.older {
                    self.fetch_history(Some(cursor))?;
                }
            }
            Command::NewerHistory => self.tracking.page = self.tracking.page.saturating_sub(1),
            Command::OlderEvents => self.load_events(None)?,
            Command::Activity => {
                let id = self.run_id()?;
                self.spawn("读取线程与消息", move |repo| {
                    let activity = tasks::activity(repo, &id)?;
                    Ok(Update::Tracking(Box::new(Response::Activity(id, activity))))
                })?;
            }
            Command::Thread(index) => self.tracking.thread = index,
            Command::Toggle(id) => {
                self.tracking.integration = None;
                if let Some(i) = self.tracking.selected.iter().position(|s| s.id == id) {
                    self.tracking.selected.remove(i);
                } else {
                    ensure!(self.tracking.selected.len() < 8, "最多选择 8 个任务。");
                    let item = self
                        .history_items()
                        .iter()
                        .find(|s| s.id == id)
                        .context("请刷新任务列表。")?
                        .clone();
                    self.tracking.selected.push(item);
                }
            }
            Command::Clear => {
                self.tracking.selected.clear();
                self.tracking.integration = None;
            }
            Command::ReviewSelection => {
                ensure!(
                    (2..=8).contains(&self.tracking.selected.len()),
                    "请选择 2 至 8 个任务。"
                );
                self.tracking.integration = Some(Integration::Confirm);
            }
            Command::Cancel => self.tracking.integration = None,
            Command::Integrate => {
                ensure!(
                    self.page == Page::History
                        && matches!(self.tracking.integration, Some(Integration::Confirm)),
                    "请先确认要检查的任务。"
                );
                let ids = self
                    .tracking
                    .selected
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>();
                self.spawn("正在运行组合检查", move |repo| {
                    let report = tasks::integrate(repo, &ids)?;
                    Ok(Update::Tracking(Box::new(Response::Integrated(report))))
                })?;
                self.tracking.integration = None;
            }
        }
        Ok(())
    }

    pub(super) fn tracking_response(&mut self, response: Response) -> Result<()> {
        match response {
            Response::Session(owner, key, history) => {
                ensure!(
                    self.run_id()? == owner && self.page == Page::Run,
                    "任务已切换。"
                );
                self.tracking.session = Some((owner, key, history));
            }
            Response::Files(id, index, review) => {
                ensure!(self.run_id()? == id, "任务已切换。");
                self.show_files(index, review)?;
            }
            Response::Checked(checked) => self.checked_launch(*checked)?,
            Response::History(page, cursor) => {
                if self.tracking.older != cursor {
                    return Ok(());
                }
                self.tracking.history_loaded = true;
                if cursor.is_some() && !page.tasks.is_empty() {
                    self.tracking.page += 1;
                }
                self.history.extend(page.tasks);
                self.tracking.older = page.older;
            }
            Response::Events(id, cursor, mut page, target) => {
                let Some(run) = self
                    .run
                    .as_mut()
                    .filter(|r| r.id == id && r.older_events == Some(cursor))
                else {
                    return Ok(());
                };
                if page.events.is_empty() {
                    self.notice = "此页没有可显示的事件".into();
                } else {
                    self.event = self
                        .event
                        .saturating_add(page.events.len())
                        .min(page.events.len() + run.events.len() - 1);
                    self.tracking.loaded_from = page.events.first().map(|e| (e.revision, e.id));
                    page.events.append(&mut run.events);
                    timeline::pair_intervals(&mut page.events);
                    run.events = page.events;
                }
                run.older_events = page.older;
                if let Some((revision, event)) = target
                    && self.page == Page::Run
                {
                    let index = run
                        .events
                        .iter()
                        .position(|e| e.id == event && e.revision == revision)
                        .context("找不到此事件，请刷新运行记录。")?;
                    self.view_document(Document::Event(index))?;
                }
            }
            Response::Activity(id, activity) => {
                if self.run_id()? == id {
                    self.tracking.activity = activity;
                    self.tracking.thread = None;
                    self.page = Page::Activity;
                }
            }
            Response::Integrated(report) => {
                self.tracking.integration = Some(Integration::Report(report));
            }
        }
        Ok(())
    }
}
