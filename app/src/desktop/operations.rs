use super::{Desktop, ui::*};
use crate::model::{
    Action, Key, Model, Page,
    details::{Command as Detail, Selection},
    tracking::{Command as Track, Document},
};
use gpui::{prelude::*, *};
use orbita::Channel;
use orbita_app::engine::{Run, details::Input};
use std::collections::BTreeSet;

use orbita::operations::{RunRecovery, TaskOperation};

mod controls;
mod details;
mod documents;
mod review;

#[derive(Default)]
pub(super) struct Operations {
    // A sheet can outlive the frame that requested it. Never accept a second
    // request while the first one is awaiting a response.
    prompting: bool,
}

fn thread_tooltip(text: String) -> impl Fn(&mut Window, &mut App) -> AnyView {
    move |window, cx| gpui_component::tooltip::Tooltip::new(text.clone()).build(window, cx)
}

fn doc(document: Document) -> Action {
    Action::Tracking(Track::View(document))
}

fn heading(p: Palette, title: impl Into<SharedString>) -> Div {
    label(title, 16., p.ink)
        .font_weight(FontWeight::SEMIBOLD)
        .min_w_0()
}

fn group() -> Div {
    col().w_full().min_w_0().flex_none().gap(px(6.))
}

fn prose(p: Palette, text: impl Into<SharedString>) -> Div {
    label(text, 14., p.ink)
        .w_full()
        .max_w(px(800.))
        .flex_none()
        .line_height(rems(1.75))
}

fn section(p: Palette, name: &str, text: &str) -> Div {
    group()
        .child(label(name.to_owned(), BODY, p.ink).font_weight(FontWeight::SEMIBOLD))
        .child(prose(p, text.to_owned()))
}

// These records combine receipts and literal file contents. Keep their text intact.
fn source_text(p: Palette, name: &'static str, text: &str) -> Div {
    group()
        .child(label(name, BODY, p.ink).font_weight(FontWeight::SEMIBOLD))
        .child(
            label(text.to_owned(), BODY, p.ink)
                .w_full()
                .flex_none()
                .font_family("Menlo")
                .line_height(rems(1.65)),
        )
}

fn thread_title(thread: &orbita_app::engine::tasks::Thread) -> &str {
    if thread.title.trim().is_empty() {
        &thread.id
    } else {
        &thread.title
    }
}

fn fact(p: Palette, name: &str, value: impl Into<SharedString>) -> Div {
    row()
        .items_start()
        .gap(px(12.))
        .flex_none()
        .child(
            label(name.to_owned(), CAPTION, p.muted)
                .w(rems(6.))
                .flex_none(),
        )
        .child(label(value, BODY, p.ink).min_w_0().flex_1())
}

fn scroll(id: impl Into<SharedString>) -> Stateful<Div> {
    col()
        .id(id.into())
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(px(SECTION_GAP + 4.))
        .overflow_y_scroll()
        .px(px(PAGE_PAD))
        .pt(px(SECTION_GAP))
        .pb(px(PAGE_PAD))
}

// Key the transition and scroll position to the open record, never its draft or text.
fn detail(key: String, body: impl IntoElement) -> AnyElement {
    motion::enter(
        col()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .overflow_hidden()
            .child(body),
        SharedString::from(format!("open-{key}")),
        motion::Entrance::Content,
    )
}

fn split(side: impl IntoElement, body: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(side)
        .child(body)
}

const PANE_RATIO: f32 = 0.26;
const PANE_MIN: f32 = 212.;
const PANE_MAX: f32 = 264.;
const PANE_INSET: f32 = 8.;
const ITEM_GAP: f32 = 8.;
const ITEM_ICON: f32 = 15.;
const ITEM_PAD: f32 = 9.;

fn nav_heading(p: Palette, title: impl Into<SharedString>) -> Div {
    label(title, CAPTION, p.muted)
        .font_weight(FontWeight::SEMIBOLD)
        .mx(px(ITEM_PAD))
        .mb(px(4.))
        .flex_none()
}

fn sidebar(p: Palette, title: impl Into<SharedString>, id: &'static str) -> Stateful<Div> {
    let title = title.into();
    col()
        .min_h_0()
        .id(id)
        .role(Role::Navigation)
        .aria_label(title.clone())
        .w(relative(PANE_RATIO))
        .min_w(px(PANE_MIN))
        .max_w(px(PANE_MAX))
        .flex_none()
        .bg(p.panel)
        .border_r_1()
        .border_color(p.line)
        .py(px(14.))
        .px(px(PANE_INSET))
        .gap(px(2.))
        .overflow_y_scroll()
        .child(nav_heading(p, title))
}

fn toolbar(p: Palette, title: &str, back: Action, cx: &Context<Desktop>) -> Div {
    row()
        .w_full()
        .gap(px(8.))
        .flex_none()
        .pl(px(14.))
        .pr(px(PAGE_PAD))
        .py(px(10.))
        .child(
            icon_button("ops-back", "arrow-left", p)
                .aria_label("返回")
                .on_click(Desktop::on_click(cx, back)),
        )
        .child(
            heading(p, title.to_owned())
                .flex_1()
                .truncate()
                .id("ops-title")
                .tooltip(thread_tooltip(title.to_owned())),
        )
}

fn frame(p: Palette, title: &str, back: Action, cx: &Context<Desktop>) -> Div {
    col().size_full().child(toolbar(p, title, back, cx))
}

fn command(
    p: Palette,
    id: &str,
    text: &str,
    primary: bool,
    action: Action,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    button(id.to_owned(), text.to_owned(), p, primary).on_click(Desktop::on_click(cx, action))
}

fn item(
    p: Palette,
    id: impl Into<SharedString>,
    icon: &str,
    title: impl Into<SharedString>,
    selected: bool,
    action: Action,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let title = title.into();
    menu_option(action_row(id), p)
        .aria_label(title.clone())
        .aria_selected(selected)
        .w_auto()
        .gap(px(ITEM_GAP))
        .px(px(ITEM_PAD))
        .py(px(5.))
        .when(selected, |el| {
            el.bg(p.selected).font_weight(FontWeight::MEDIUM)
        })
        .child(glyph(
            icon,
            ITEM_ICON,
            if selected { p.accent } else { p.muted },
        ))
        .child(
            label(title, BODY, p.ink)
                .flex_1()
                .min_w_0()
                .truncate()
                .text_ellipsis_middle(),
        )
        .on_click(Desktop::on_click(cx, action))
}

// Capture the exact visible operation before displaying a native confirmation.
// Workflow handoffs and confirmable cards use the model's stronger pinned review.
#[derive(PartialEq)]
enum Request {
    Channels(BTreeSet<Channel>),
    Task(TaskOperation),
    Submit(String, String),
}

impl Request {
    fn task(model: &Model, action: TaskOperation) -> Option<Self> {
        if model.page != Page::Controls {
            return None;
        }
        let task = model.operations.as_ref()?.task.as_ref()?;
        let enabled = match action {
            TaskOperation::RecoverRun => matches!(task.interrupted, RunRecovery::Available { .. }),
            TaskOperation::Restore => task.can_restore,
            TaskOperation::RetryEditor => task.retry_version.is_some(),
        };
        (enabled
            && model
                .run
                .as_ref()
                .is_some_and(|r| r.id == task.id && !r.context.read_only && !r.context.damaged))
        .then_some(Self::Task(action))
    }

    fn current(model: &Model) -> Option<Self> {
        match model.page {
            Page::Controls if model.can_sync() => Some(Self::Channels(model.channels.clone())),
            Page::Details => {
                let Selection::Action(i) = model.details.selection else {
                    return None;
                };
                let card = model.details.cards.get(i)?;
                (!card.confirm && card.input != Input::Workflow)
                    .then(|| Self::Submit(card.token.clone(), model.value(Key::DetailsText).into()))
            }
            _ => None,
        }
    }
}

impl Desktop {
    pub(super) fn operations_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.model.page {
            Page::Details => self.task_details(window, cx),
            Page::Activity => self.activity_page(window, cx),
            Page::Controls => self.controls_page(cx),
            Page::Review => self.review_page(cx),
            Page::Agent => self.document_page(cx),
            _ => div(),
        }
        .into_any_element()
    }

    fn confirm_operation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_controls(None, window, cx);
    }

    fn confirm_controls(
        &mut self,
        operation: Option<TaskOperation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_inputs(cx);
        let m = &self.model;
        if self.operations.prompting || m.busy().is_some() {
            return;
        }
        let current = move |m: &Model| match operation {
            Some(action) => Request::task(m, action),
            None => Request::current(m),
        };
        let inventory = (m.page == Page::Controls).then(|| m.operations.clone());
        let Some(request) = current(m) else {
            return;
        };
        let project = m.library.project().map(ToOwned::to_owned);
        let task = m.run.as_ref().map(|run| run.id.clone());
        let (title, detail, action) = match &request {
            Request::Channels(ch) => {
                let names = ch
                    .iter()
                    .map(|kind| kind.label())
                    .collect::<Vec<_>>()
                    .join("、");
                (
                    format!("同步 {names} 并推进一轮？"),
                    {
                        let targets = m
                            .operations
                            .as_ref()
                            .map(|state| {
                                ch.iter()
                                    .filter_map(|kind| {
                                        state.channels.get(kind)?.repository.as_deref()
                                    })
                                    .collect::<Vec<_>>()
                                    .join("、")
                            })
                            .unwrap_or_default();
                        format!(
                            "本轮可能向外部服务发送数据，并处理项目队列中的其他任务。\n{targets}"
                        )
                    },
                    Action::Sync,
                )
            }
            Request::Task(action) => {
                let Some(state) = m.operations.as_ref() else {
                    return;
                };
                let Some(task) = state.task.as_ref() else {
                    return;
                };
                let (title, detail) = match action {
                    TaskOperation::RecoverRun => {
                        let RunRecovery::Available { task, run } = &task.interrupted else {
                            return;
                        };
                        (
                            "恢复中断执行？",
                            format!(
                                "核对任务 {task} 的中断执行 {run}，如有有效检查点则登记。不会推进队列或同步渠道。"
                            ),
                        )
                    }
                    TaskOperation::Restore => (
                        "恢复本地工作树？",
                        format!(
                            "从已核验检查点 {} 恢复工作树和已提交文件。无法找回丢失的未提交修改。不会推进队列或同步渠道。",
                            task.checkout
                                .as_ref()
                                .and_then(|w| w.checkpoint.as_deref())
                                .unwrap_or_default()
                        ),
                    ),
                    TaskOperation::RetryEditor => (
                        "重试 GitHub Editor 发布？",
                        format!(
                            "将对 {} 的 V{} 重新执行 Editor，可能调用模型、向 GitHub 发送材料并完成等待发布的工作流。",
                            state
                                .channels
                                .get(&Channel::GithubEditor)
                                .and_then(|c| c.repository.as_deref())
                                .unwrap_or_default(),
                            task.retry_version.unwrap_or_default()
                        ),
                    ),
                };
                (title.to_owned(), detail, Action::TaskOperation(*action))
            }
            Request::Submit(_, text) => {
                let Selection::Action(i) = m.details.selection else {
                    return;
                };
                let card = &m.details.cards[i];
                (
                    format!("确认{}？", card.label),
                    format!("{}\n{}", card.detail, text),
                    Action::DetailsCommand(Detail::Submit),
                )
            }
        };
        let scope = project
            .as_deref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let body = format!("{scope}\n{}\n{detail}", task.as_deref().unwrap_or_default());
        self.operations.prompting = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(&body),
            &[PromptButton::ok("确认执行"), PromptButton::cancel("取消")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let confirmed = matches!(answer.await, Ok(0));
            let _ = this.update_in(cx, move |this, w, cx| {
                this.operations.prompting = false;
                this.flush_inputs(cx);
                let m = &this.model;
                if confirmed
                    && m.busy().is_none()
                    && project.as_deref() == m.library.project()
                    && task.as_ref() == m.run.as_ref().map(|r| &r.id)
                    && inventory
                        .as_ref()
                        .is_none_or(|previous| previous == &m.operations)
                    && current(m).as_ref() == Some(&request)
                {
                    this.dispatch(action, w, cx);
                }
            });
        })
        .detach();
    }

    fn controls_page(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let m = &self.model;
        let mut header = toolbar(p, "运行控制", Action::Go(Page::Run), cx);
        let mut body = scroll("queue");
        if let Some(path) = m.library.project() {
            body = body.child(fact(p, "项目队列", path.display().to_string()));
            if m.busy().is_none() {
                header = header.child(command(
                    p,
                    "refresh-operations",
                    "刷新状态",
                    false,
                    Action::RefreshOperations,
                    cx,
                ));
            }
        } else {
            header = header.child(command(
                p,
                "choose-repo",
                "选择项目",
                true,
                Action::ChooseFolder,
                cx,
            ));
            body = body.child(label("选择项目后可查看队列和同步渠道。", BODY, p.muted).flex_none());
        }
        if let Some(run) = &m.run {
            let mut local = group()
                .child(heading(p, run.title.clone()))
                .child(label(format!("{}  ·  {}", run.id, run.phase), CAPTION, p.muted))
                .child(label(
                    "本地推进会处理项目队列，可能执行其他任务。连续推进会在等待输入、任务失败或队列不再前进时停止。",
                    BODY,
                    p.muted,
                ));
            if run.can_advance && m.project_running() {
                local = local.child(label("等待本项目后台轮次结束，再刷新状态。", 13., p.muted));
            } else if run.can_advance
                && m.busy().is_none()
                && m.operations
                    .as_ref()
                    .and_then(|s| s.task.as_ref())
                    .is_some_and(|t| !t.read_only)
            {
                local = local.child(
                    row()
                        .gap_2()
                        .child(command(p, "once", "推进一轮", true, Action::Advance, cx))
                        .child(command(
                            p,
                            "continuous",
                            "连续推进",
                            false,
                            Action::Continuous,
                            cx,
                        )),
                );
            } else if let Some(RunRecovery::Available { task, .. }) = m
                .operations
                .as_ref()
                .and_then(|state| state.task.as_ref())
                .map(|inspection| &inspection.interrupted)
            {
                local = local.child(label(
                    format!("任务 {task} 执行中断，请在下方核对并恢复。"),
                    13.,
                    p.warn,
                ));
            } else {
                local = local.child(label(run.detail.clone(), 13., p.muted));
            }
            body = body.child(local);
        }
        body = body.child(self.recovery_section(p, cx));
        let mut channels = group().child(heading(p, "同步渠道")).child(label(
            "仅对本轮启用。同步可能读取和发送外部数据，并推进项目队列。",
            13.,
            p.muted,
        ));
        for kind in Channel::ALL {
            channels = channels.child(self.channel_row(kind, cx));
        }
        if m.can_stop() {
            channels = channels.child(row().child(command(
                p,
                "stop-sync",
                "停止本轮",
                false,
                Action::Stop,
                cx,
            )));
        } else if m.busy().is_none() {
            let enabled = m.can_sync();
            channels = channels.child(row().child(
                button_enabled("sync", "同步并推进一轮", p, enabled, enabled).when(enabled, |b| {
                    b.on_click(cx.listener(|this, _, w, cx| this.confirm_operation(w, cx)))
                }),
            ));
        }
        body = body.child(channels).child(self.provider_controls(cx));
        if let Some(state) = &m.operations {
            body = body.child(self.publication_section(p, state, cx));
        }
        col().size_full().child(header).child(body)
    }

    fn activity_page(&self, window: &Window, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let state = &self.model.tracking;
        let data = &state.activity;
        let mut side = sidebar(p, format!("线程 · {}", data.threads.len()), "threads").child(item(
            p,
            "all-mail",
            "inbox",
            "全部消息",
            state.thread.is_none(),
            Action::Tracking(Track::Thread(None)),
            cx,
        ));
        let pane_width = (self.content_width(window) * PANE_RATIO).clamp(PANE_MIN, PANE_MAX);
        let style = window.text_style();
        let rem = window.rem_size();
        let mut wrapper = cx.text_system().line_wrapper(style.font(), rem);
        for (i, depth) in data.tree() {
            let thread = &data.threads[i];
            let indent = px(depth.min(6) as f32 * 10.);
            // Match the pane separator, insets and the menu row's icon and padding.
            let available =
                px(pane_width - 1. - 2. * (PANE_INSET + ITEM_PAD) - ITEM_ICON - ITEM_GAP) - indent;
            let full = if thread.role.trim().is_empty() {
                thread_title(thread).to_owned()
            } else {
                format!("{} · {}", thread.role, thread_title(thread))
            };
            let line = full.replace(['\n', '\r'], " ");
            let runs = [style.to_run(line.len())];
            let (title, _) =
                wrapper.truncate_line(line.into(), available, "…", &runs, TruncateFrom::End);
            let tooltip = format!("{full}\n线程 {}", thread.id);
            side = side.child(
                item(
                    p,
                    format!("thread-{i}"),
                    "git-branch",
                    title,
                    state.thread == Some(i),
                    Action::Tracking(Track::Thread(Some(i))),
                    cx,
                )
                .min_w_0()
                .ml(indent)
                .aria_label(full)
                .aria_description(format!("线程 {}", thread.id))
                .tooltip(thread_tooltip(tooltip)),
            );
        }
        let header = toolbar(p, "协作记录", Action::Go(Page::Run), cx).child(command(
            p,
            "refresh-mail",
            "刷新",
            false,
            Action::Tracking(Track::Activity),
            cx,
        ));
        let selected = state.thread.and_then(|i| data.threads.get(i));
        let key = format!("messages-{:?}", selected.map(|t| &t.id));
        let mut body = scroll(key.clone());
        // Activity validates the current plan and omits retired relationships.
        // The parent endpoint is a thread ID, which can differ from its task ID.
        let current = self.model.run.as_ref().map(|r| r.id.as_str());
        if let Some(parent) = data
            .threads
            .iter()
            .filter(|thread| Some(thread.task_id.as_str()) == current)
            .filter_map(|thread| thread.parent.as_ref())
            .find_map(|id| {
                data.threads
                    .iter()
                    .find(|t| t.id == *id && Some(t.task_id.as_str()) != current)
            })
        {
            let title = format!("上级任务 · {} · {}", parent.task_id, thread_title(parent));
            body = body.child(
                item(
                    p,
                    "parent-task",
                    "arrow-up-right",
                    title.clone(),
                    false,
                    Action::OpenRun(parent.task_id.clone()),
                    cx,
                )
                .w_full()
                .tooltip(thread_tooltip(title)),
            );
        }
        if let Some(t) = selected {
            let title = thread_title(t).to_owned();
            let generation = format!("第 {} 代", t.generation);
            let metadata = [t.role.as_str(), &generation, &t.status]
                .into_iter()
                .filter(|value| !value.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            body = body.child(
                group()
                    .child(
                        heading(p, title.clone())
                            .w_full()
                            .truncate()
                            .id("thread-title")
                            .tooltip(thread_tooltip(title)),
                    )
                    .child(label(metadata, 12., p.muted))
                    .child(fact(p, "任务", t.task_id.clone()))
                    .child(fact(p, "线程", t.id.clone()))
                    .when(
                        Some(t.task_id.as_str()) != current && !t.task_id.is_empty(),
                        |el| {
                            el.child(row().child(command(
                                p,
                                "thread-task",
                                "打开关联任务",
                                false,
                                Action::OpenRun(t.task_id.clone()),
                                cx,
                            )))
                        },
                    ),
            );
            if !t.result.is_empty() {
                body = body.child(section(p, "线程结果", &t.result));
            }
        }
        let messages = data.messages_for(selected);
        body = if messages.is_empty() {
            body.child(label("暂无消息", BODY, p.muted).flex_none())
        } else {
            body.child(section(p, "消息记录", &messages))
        };
        col()
            .size_full()
            .child(header)
            .child(split(side, detail(key, body)))
    }
}
