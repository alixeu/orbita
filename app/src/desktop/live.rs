//! Graph, timeline and journal share the same immutable execution records.
mod evidence;
mod followup;
mod graph;
mod records;
mod timeline;
use records::Records;
mod layout;
mod transport;
use super::{Desktop, ui::*};
use crate::{
    model::{
        Action, Page,
        studio::rules,
        tracking::{Command, Document},
    },
    trace::{self, Node},
};
use gpui::{prelude::*, *};
use layout::Rect;
use motion::Entrance;
use prism_ui::{
    ActivePrism,
    components::motion::{Animated, CubicBezier, MotionRole, Transition, animated_value},
};
use std::{cell::Cell, rc::Rc};

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum View {
    #[default]
    Graph,
    Time,
    Sessions,
    Journal,
    Hooks,
}
#[derive(Default)]
pub(super) struct Live {
    run: String,
    pub(super) requested_action: Option<(std::path::PathBuf, String, String)>,
    view: View,
    hover: Option<String>,
    selected: Option<String>,
    inspect: Option<String>,
    expanded_receipt: Option<String>,
    more: Option<FocusHandle>,
    more_button: Option<FocusHandle>,
    menu_size: Rc<Cell<Size<Pixels>>>,
    port: Rc<Cell<Bounds<Pixels>>>,
    geometry: timeline::Geometry,
    timeline_scroll: ScrollHandle,
    time_zoom: usize,
    time_offset: f64,
    hook_menu: Option<String>,
    hook_index: usize,
    hook_scroll: ScrollHandle,
    focus: std::collections::HashMap<String, (FocusHandle, Option<FocusHandle>)>,
    arriving: std::collections::HashMap<String, Animated>,
    restore_focus: Option<FocusHandle>,
    source: Option<String>,
    zoom: f32,
    fit: f32,
    pan: (f32, f32),
    drag: Option<Point<Pixels>>,
}
const HEADER: f32 = 52.;

fn tab(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    active: bool,
    p: Palette,
) -> Stateful<Div> {
    button(id, title, p, false)
        .px(px(8.))
        .bg(row_selection(p, active))
        .text_color(if active { p.ink } else { p.muted })
        .when(active, |s| s.font_weight(FontWeight::SEMIBOLD))
}

impl Live {
    fn switch_view(&mut self, view: View) {
        self.more = None;
        self.hook_menu = None;
        self.hover = None;
        self.view = view;
        if !matches!(view, View::Graph | View::Time) {
            self.inspect = None;
        }
    }

    fn menu_layer(
        &self,
        menu: Option<Stateful<Div>>,
        header: f32,
        p: Palette,
        animate: bool,
        window: &mut Window,
    ) -> Option<AnyElement> {
        // An action that navigates away drops the old view's animation.
        // Reopening during dismissal retargets the same opacity.
        let key = SharedString::from(format!(
            "run-menu-{}-{:?}",
            self.view as usize, self.inspect
        ));
        let target = if menu.is_some() { 1. } else { 0. };
        let opacity = window.with_global_id(key.into(), |id, window| {
            window.with_element_state(id, |previous, window| {
                let mut amount = previous.unwrap_or_else(|| Animated::new(0.));
                let now = std::time::Instant::now();
                if animate && self.hook_menu.is_none() {
                    amount.animate_to(target, Transition::bezier(180, CubicBezier::STANDARD), now);
                } else {
                    amount.set(target);
                }
                if !amount.is_settled(now) {
                    window.request_animation_frame();
                }
                (amount.value(now), amount)
            })
        });
        if let Some(menu) = menu {
            let size = self.menu_size.clone();
            return Some(
                div()
                    .absolute()
                    .right_3()
                    .top(px(header - 3.))
                    .opacity(0.2 + 0.8 * opacity)
                    .on_children_prepainted(move |children, _, _| size.set(children[0].size))
                    .child(menu)
                    .into_any_element(),
            );
        }
        // Paint only the receding glass. No hitbox, actions, AX controls or
        // input blocker survive the menu's actual close.
        (opacity > 0.).then(|| {
            let size = self.menu_size.get();
            canvas(|_, _, _| (), |_, _, _, _| ())
                .absolute()
                .right_3()
                .top(px(header - 3. - 5. * (1. - opacity)))
                .w(size.width)
                .h(size.height)
                .rounded(px(12.))
                .border_1()
                .border_color(p.line.opacity(opacity))
                .bg(p.overlay.opacity(0.45 * opacity))
                .into_any_element()
        })
    }

    fn arrival(&self, id: &str) -> f32 {
        self.arriving
            .get(id)
            .map_or(1., |a| a.value(std::time::Instant::now()).clamp(0., 1.))
    }

    fn select_evidence(&mut self, id: String) {
        self.selected = (self.zoom > 0.).then(|| id.clone());
        self.inspect = Some(id);
        self.hover = None;
    }
}
fn status(status: &str, p: Palette) -> (&'static str, &'static str, Hsla) {
    match status {
        "done" => ("已完成", "circle-check", p.ok),
        "failed" => ("失败", "circle-alert", p.danger),
        "error" => ("工具异常", "circle-alert", p.warn),
        "interrupted" => ("已中断", "circle-alert", p.warn),
        "stopped" => ("调度结束", "circle-dashed", p.muted),
        "running" => ("运行中", "activity", p.accent),
        "tool" => ("调用工具", "wrench", p.accent),
        "thinking" => ("思考中", "activity", p.accent),
        "replying" => ("回答中", "activity", p.accent),
        "skipped" => ("已跳过", "circle-dashed", p.muted),
        "waiting" => ("等待中", "clock-3", p.warn),
        "stale" => ("已过期", "clock-3", p.muted),
        _ => ("排队中", "circle-dashed", p.muted),
    }
}
fn view_doc(doc: Document) -> Action {
    Action::Tracking(Command::View(doc))
}
fn live_icon(
    id: impl Into<SharedString>,
    icon: &str,
    title: &'static str,
    p: Palette,
) -> Stateful<Div> {
    icon_button(id, icon, p)
        .aria_label(title)
        .tooltip(timeline::tooltip(title.to_owned()))
}

fn control(
    id: &'static str,
    title: impl Into<SharedString>,
    action: Action,
    primary: bool,
    p: Palette,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    button(id, title, p, primary)
        .px(px(10.))
        .on_click(Desktop::on_click(cx, action))
}
fn measured(cell: Rc<Cell<Bounds<Pixels>>>, cx: &Context<Desktop>) -> impl IntoElement + use<> {
    // Desktop computes the graph transform before this canvas is laid out.
    // Invalidate that owner even when a drawer is the current painting view.
    let owner = cx.entity_id();
    canvas(
        move |bounds, _, _| cell.replace(bounds) != bounds,
        move |_, changed, _, app| {
            if changed {
                // Covered windows may never receive another display tick.
                app.defer(move |app| app.notify(owner));
            }
        },
    )
    .absolute()
    .size_full()
}
pub(super) fn availability_hint(at: i64) -> String {
    let time = chrono::DateTime::from_timestamp(at, 0)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| at.to_string());
    format!("最早可推进时间（本地）{time}")
}

pub(super) fn compact_id(value: &str) -> String {
    let len = value.chars().count();
    if len <= 10 {
        return value.to_owned();
    }
    format!(
        "{}…{}",
        value.chars().take(4).collect::<String>(),
        value.chars().skip(len - 4).collect::<String>()
    )
}

pub(in crate::desktop) fn hook_numbers(
    run: &orbita_app::engine::Run,
) -> std::collections::HashMap<(i64, i64), String> {
    let nodes = trace::project(run);
    Records::new(run, &nodes, None).hook_numbers()
}

fn journal_detail(kind: &str, detail: &str) -> String {
    // event_detail can prepend the phase to the failure message.
    if matches!(kind, "action_failed" | "action_exhausted")
        && let Some((phase, message)) = detail.trim().split_once('\n')
        && phase
            .trim()
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_')
    {
        return journal_preview(message);
    }
    journal_preview(detail)
}

fn journal_preview(text: &str) -> String {
    let line = text
        .trim_start()
        .split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .next()
        .unwrap_or_default();
    for (index, _) in line.match_indices('<') {
        let tag = &line[index + 1..];
        if tag.starts_with(['!', '/'])
            || tag.starts_with(|c: char| c.is_ascii_alphabetic()) && tag.contains('>')
        {
            return line[..index].trim_end().to_owned();
        }
    }
    line.trim_end().to_owned()
}

pub(super) fn caption(text: &str, limit: usize) -> String {
    let mut used = 0;
    for (i, ch) in text.char_indices() {
        used += if ch.is_ascii() { 1 } else { 2 };
        if used > limit || ch == '\n' {
            return format!("{}…", text[..i].trim_end());
        }
    }
    text.to_owned()
}
fn stamp(seconds: i64) -> String {
    let s = seconds.max(0);
    format!("{:02}:{:02}", s / 60, s % 60)
}
fn hook_action(n: &Node, identity: &records::Identity) -> String {
    let handler = identity.handler.as_str();
    let action = match handler {
        "" => return n.title.clone(),
        "sample" => "采样检查",
        "github_sync" => "同步到 GitHub",
        "run_checks" => "候选检查",
        "collect_citations" => "核验引用",
        "offer_handoff" => "提供后续选择",
        _ if let Some(tool) = handler.strip_prefix("tool:") => return rules::tool_label(tool),
        _ if let Some(role) = handler.strip_prefix("agent:") => return format!("调用 {role}"),
        _ => "执行规则",
    };
    action.to_owned()
}

// event_detail puts the handler and protocol fields on the first line.
// Leave operator feedback (including independent review verdicts) intact.
fn hook_result<'a>(n: &'a Node, identity: &records::Identity) -> &'a str {
    let (context, feedback) = n.detail.split_once('\n').unwrap_or((&n.detail, ""));
    if identity.handler.is_empty() || !context.split(" · ").any(|s| s == identity.handler) {
        return &n.detail;
    }
    if !feedback.is_empty() {
        return feedback;
    }
    match (identity.handler.as_str(), n.status.as_str()) {
        (rules::LOCAL, "done") => "本地通知已送达",
        (rules::LOCAL, "queued") => "通知已登记，等待送达回执",
        (rules::LOCAL, "failed") => "本地通知发送失败",
        (rules::SEND, "done") => "接收会话已收到消息",
        (rules::SEND, "queued") => "消息已登记，等待接收回执",
        (rules::SEND, "failed") => "会话消息发送失败",
        _ => "",
    }
}

// The runtime stores (tag, source, version, role, event, tool, index) in
// the receipt key. A display name or handler alone cannot identify a stage.
fn hook_labels(n: &Node, role_name: &str, identity: &records::Identity) -> (String, String) {
    type HookKey = (
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        usize,
    );
    let stage = serde_json::from_str::<HookKey>(&identity.receipt)
        .ok()
        .filter(|(tag, _, _, role, ..)| tag == "hook" && role == &n.role)
        .map(|(_, _, _, _, event, tool, _)| (event, tool));
    let role = if role_name.is_empty() {
        "角色"
    } else {
        role_name
    };
    let tool = stage
        .as_ref()
        .and_then(|(_, tool)| tool.as_deref())
        .map(|id| format!("「{}」", rules::tool_label(id)))
        .unwrap_or_else(|| "工具".into());
    let title = match stage.as_ref().map(|(event, _)| event.as_str()) {
        Some("before_agent") => format!("{role} 开始前"),
        Some("after_agent") => format!("{role} 返回时"),
        Some("before_tool") => format!("{role} · {tool}执行前"),
        Some("after_tool") => format!("{role} · {tool}执行后"),
        Some("before_workflow") => format!("{role} · 工作流开始前"),
        Some("after_workflow") => format!("{role} · 工作流结束后"),
        _ if !role_name.is_empty() => format!("{role_name} · Hook"),
        _ => "Hook".to_owned(),
    };
    let mut handler = hook_action(n, identity);
    if !n.title.is_empty() && n.title != identity.handler && n.title != handler {
        handler = format!("{} · {handler}", n.title);
    }
    (title, handler)
}

fn hook_duration(n: &Node) -> Option<String> {
    // A standalone synchronous receipt also has an end, equal to its start.
    let end = n.end?;
    if n.at <= 0 || end <= n.at {
        return None;
    }
    let from = chrono::DateTime::from_timestamp(n.at, 0)?;
    let to = chrono::DateTime::from_timestamp(end, 0)?;
    Some(format!("耗时 {}", stamp((to - from).num_seconds())))
}

fn hook_time_summary(n: &Node, at: String) -> String {
    match hook_duration(n) {
        Some(duration) => format!("{at} · {duration}"),
        None => at,
    }
}

fn hook_times(n: &Node, start: i64) -> String {
    let elapsed = |at: i64| stamp(at.saturating_sub(start));
    let at = elapsed(n.at);
    match (n.end, hook_duration(n)) {
        (Some(end), Some(duration)) => format!("触发 +{at} · 结束 +{} · {duration}", elapsed(end)),
        (None, _) if matches!(n.status.as_str(), "running" | "queued" | "waiting") => {
            format!("触发 +{at}")
        }
        _ => format!("回执 +{at}"),
    }
}

impl Desktop {
    fn open_execution(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focused) = window.focused(cx)
            && self
                .live
                .focus
                .values()
                .any(|(role, hook)| role == &focused || hook.as_ref() == Some(&focused))
        {
            self.live.restore_focus = Some(focused);
        }
        self.live.select_evidence(id.clone());
        if self.model.busy().is_none()
            && self.model.run.as_ref().is_some_and(|run| {
                run.context.links.iter().any(|l| {
                    l.record.as_ref().is_some_and(|e| {
                        e.kind == "pi_session"
                            && !e.session.is_empty()
                            && format!("{}:{}", l.task, e.id) == id
                    })
                })
            })
        {
            self.dispatch(Action::Tracking(Command::Session(id)), window, cx);
        } else {
            cx.notify();
        }
    }

    fn run_modes(
        &self,
        compact: bool,
        scale: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let width = if compact { 36. } else { 102. * scale };
        let mut track = row()
            .relative()
            .flex_none()
            .rounded(px(11.))
            .bg(p.control)
            .p(px(3.));
        // Secondary views live in the menu. Neither segment is active there.
        if matches!(self.live.view, View::Graph | View::Time) {
            let target = if self.live.view == View::Graph {
                0.
            } else {
                1.
            };
            let position = if window.is_window_active() && !p.reduce_motion && !cx.reduce_motion() {
                animated_value(
                    window,
                    cx,
                    "run-mode-position",
                    target,
                    MotionRole::StateChange,
                )
            } else {
                target
            };
            track = track.child(
                div()
                    .absolute()
                    .left(px(3. + position.clamp(0., 1.) * width))
                    .top(px(3.))
                    .w(px(width))
                    .h(px(28.))
                    .rounded(px(8.))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.line)
                    .shadow(vec![
                        BoxShadow::new(px(0.), px(1.), p.shadow.opacity(0.5)).blur_radius(px(3.)),
                    ]),
            );
        }
        for (view, title, icon) in [
            (View::Graph, "角色关系图", "workflow"),
            (View::Time, "时间轴", "chart-gantt"),
        ] {
            let active = self.live.view == view;
            track = track.child(
                live_icon(format!("trace-mode-{title}"), icon, title, p)
                    .aria_selected(active)
                    .w(px(width))
                    .h(px(28.))
                    .when(!compact, |s| {
                        s.gap_1().child(
                            label(title, BODY, if active { p.ink } else { p.muted }).font_weight(
                                if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                },
                            ),
                        )
                    })
                    .on_click(cx.listener(move |d, _, _, cx| {
                        d.live.switch_view(view);
                        cx.notify();
                    })),
            );
        }
        track
    }

    pub(super) fn live_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette;
        let history = control(
            "live-history",
            "运行历史",
            Action::Go(Page::History),
            false,
            p,
            cx,
        );
        let Some(run) = self.model.run.as_ref() else {
            return col()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(label("暂无运行记录", 16., p.muted))
                .child(history)
                .into_any_element();
        };
        // GPUI drops element state when the run page unmounts. A waiting
        // run is already on screen even when it has no focus handles yet.
        let mounted = window.with_global_id("live-run".into(), |id, window| {
            window.with_element_state(id, |previous, _| (previous.is_some(), ()))
        });
        let continuing = mounted && self.live.run == run.id;
        if !mounted {
            self.live.more = None;
        }
        if self.live.run != run.id {
            self.live = Live {
                run: run.id.clone(),
                ..Default::default()
            }
        }
        let mut nodes = timeline::executions(run);
        let reviewer = self
            .model
            .snapshot
            .as_ref()
            .and_then(|workflow| workflow.final_reviewer());
        let facts = Records::new(run, &nodes, reviewer);
        for (i, n) in nodes.iter_mut().enumerate() {
            let data = facts.ids[i].execution();
            // Keep the launch-specific title (including the invocation number)
            // when the session metadata repeats the same assignment.
            if n.kind == "agent" && (n.title.is_empty() || n.title == n.role) {
                if let Some(title) = data["title"].as_str().filter(|s| !s.is_empty()) {
                    n.title = title.to_owned();
                } else if let Some(role) = self
                    .model
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.roles.iter().find(|role| role.id == n.role))
                {
                    n.title = role.name.clone();
                }
            }
            if n.kind == "agent" && n.status == "running" {
                match data["state"].as_str() {
                    Some("done") => {
                        n.status = "done".into();
                        n.end = data["state_at"].as_i64();
                    }
                    Some("error") => n.status = "error".into(),
                    Some(state @ ("thinking" | "replying" | "tool")) => n.status = state.into(),
                    _ => {}
                }
            }
        }
        let sessions = nodes
            .iter()
            .zip(&facts.ids)
            .filter(|(n, identity)| n.kind == "agent" && !identity.session.is_empty())
            .map(|(_, identity)| &identity.session)
            .collect::<std::collections::HashSet<_>>()
            .len();
        let lanes = timeline::Lanes::cached(&nodes, &facts, &mut self.live.geometry);
        if self.live.inspect.is_none()
            && let Some(previous) = self.live.restore_focus.take()
        {
            window.focus(&previous, cx);
        }
        let mut handles = std::mem::take(&mut self.live.focus);
        // Only new launches arrive. Panning an existing card into view, changing
        // the time range or reloading the same records must not replay the graph.
        let motion_enabled = window.is_window_active() && !p.reduce_motion && !cx.reduce_motion();
        let animate =
            continuing && motion_enabled && matches!(self.live.view, View::Graph | View::Time);
        let now = std::time::Instant::now();
        self.live
            .arriving
            .retain(|_, a| animate && !a.is_settled(now));
        for &i in &lanes.rows {
            let id = &nodes[i].id;
            let (role, hook) = handles.remove(id).unwrap_or_else(|| {
                if animate {
                    let mut arrival = Animated::new(0.);
                    arrival.animate_to(1., cx.prism().transition(MotionRole::Enter), now);
                    self.live.arriving.insert(id.clone(), arrival);
                }
                (cx.focus_handle().tab_index(0).tab_stop(true), None)
            });
            let hook = (!lanes.hooks[i].is_empty())
                .then(|| hook.unwrap_or_else(|| cx.focus_handle().tab_index(0).tab_stop(true)));
            self.live.focus.insert(id.clone(), (role, hook));
        }
        if !self.live.arriving.is_empty() {
            window.request_animation_frame();
        }
        let focused = lanes.rows.iter().copied().find(|&i| {
            let (role, hook) = &self.live.focus[&nodes[i].id];
            role.is_focused(window) || hook.as_ref().is_some_and(|h| h.is_focused(window))
        });
        let failure = facts
            .failures
            .first()
            .or_else(|| facts.recovered.first())
            .copied();
        let pending = self.model.pending(Page::Run);
        let busy = self.model.busy().is_some();
        let writable = !run.context.read_only;
        self.live.requested_action = None;
        let has_actions = writable && !run.actions.is_empty();
        let round = if busy || !writable || !pending.is_empty() || self.model.project_running() {
            None
        } else if let Some(event) = run.retry_event() {
            Some((
                "live-retry",
                "重试本轮",
                Action::Retry(run.id.clone(), event),
                "只重试当前任务的这次失败",
            ))
        } else if run.can_advance && !run.action_failed() {
            Some((
                "live-advance",
                "推进一轮",
                Action::Advance,
                "处理项目队列，可能运行其他任务",
            ))
        } else {
            None
        };
        let width = self.content_width(window);
        let height = self.content_height(window);
        let scale = f32::from(window.rem_size()) / BODY;
        let header = HEADER.max(42. * scale);
        let sidebar_width = self.sidebar_width(window);
        let hidden = sidebar_width < 116.;
        let inset = if window.is_fullscreen() {
            12.
        } else {
            (84. - sidebar_width).max(12.)
        };
        let compact = width - inset < 720. * scale;
        let subtitle = match self.live.view {
            View::Journal => " · 事件记录",
            View::Sessions => " · 全部会话",
            View::Hooks => " · Hook 回执",
            _ => "",
        };
        let unconfirmed = run.context.unconfirmed_worker_count != Some(0);
        let delayed = run.available_at.filter(|_| run.action_failed());
        let mut phase = run.status_label();
        if let Some(at) = delayed {
            phase.push_str(&format!(" · {}", availability_hint(at)));
        }
        let stage = orbita_app::engine::details::phase_name(&run.phase);
        if !phase.starts_with(stage) {
            phase = format!("{phase} · {stage}");
        }
        if let Some(job) = self.model.busy() {
            phase.push_str(&format!(" · {job}"));
        }
        let brief = run.context.brief.trim();
        let subject = if run.title.is_empty() || run.title == run.id {
            brief.lines().next().unwrap_or("运行记录")
        } else {
            run.title.trim()
        };
        let info = format!(
            "{phase} · 运行 #{} · {sessions} 会话{subtitle}",
            compact_id(&run.id)
        );
        let hint = format!(
            "{subject}\n运行 #{} · 修订 {} · {phase}\n{}",
            run.id,
            run.context.revision,
            caption(brief, 260)
        );
        let modes = self.run_modes(compact, scale, window, cx);
        let mut top = self
            .title_region("titlebar", header, cx)
            .pl(px(inset))
            .pr_3()
            .gap_1()
            .when(hidden, |s| {
                s.child(super::sidebar::orbita_logo())
                    .child(self.sidebar_toggle(cx))
            })
            .when(!busy, |s| {
                let (title, action) = if self.model.snapshot.is_none() {
                    ("运行历史", Action::Go(Page::History))
                } else if !run.context.read_only
                    && let Some(key) = self.sidebar.workflow_key(&run.context.digest)
                    && self.model.studio.can_reopen_recording(key, &run.definition)
                {
                    (
                        "返回编排",
                        Action::Studio(super::Studio::OpenRecording {
                            task: run.id.clone(),
                            key: key.to_owned(),
                        }),
                    )
                } else {
                    ("运行快照", view_doc(Document::Snapshot))
                };
                s.child(
                    live_icon("live-back", "arrow-left", title, p)
                        .when(!compact, |b| {
                            b.w_auto()
                                .px_2()
                                .gap_1()
                                .child(label(title, CAPTION, p.ink))
                        })
                        .on_click(Desktop::on_click(cx, action)),
                )
            })
            .child(
                col()
                    .id("live-subject")
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .tooltip(timeline::tooltip(hint))
                    .child(
                        label(
                            info,
                            CAPTION,
                            if unconfirmed {
                                p.warn
                            } else if run.action_failed() || run.phase == "blocked" {
                                p.danger
                            } else {
                                p.muted
                            },
                        )
                        .truncate(),
                    )
                    .child(
                        label(caption(subject, 96), 15., p.ink)
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate(),
                    ),
            );
        top = top.child(modes);
        if !busy {
            top = top.child(
                live_icon("workspace-menu", "search", "搜索与导航  ⌘K", p)
                    .on_click(cx.listener(|d, _, w, c| d.toggle_menu(w, c))),
            );
        }
        if !run.terminal
            && !run.context.read_only
            && !self.model.background.iter().any(|b| {
                b.active()
                    && b.target.id == run.id
                    && self.model.library.project() == Some(b.target.repo.as_path())
            })
        {
            top = top.child(self.stop_workflow_button(cx));
        }
        let more_button = self
            .live
            .more_button
            .get_or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true));
        top = top.child(
            live_icon("live-more", "ellipsis", "更多运行操作", p)
                .track_focus(more_button)
                .aria_expanded(self.live.more.is_some())
                .bg(row_selection(p, self.live.more.is_some()))
                .on_click(cx.listener(|d, _, w, c| {
                    d.live.hook_menu = None;
                    d.live.hover = None;
                    let first = c.focus_handle().tab_index(0).tab_stop(true);
                    w.focus(&first, c);
                    d.live.more = Some(first);
                    c.notify();
                })),
        );
        let open_actions = |from_menu: bool| {
            let target =
                match run.actions.as_slice() {
                    [one] => self.model.library.project().zip(one["token"].as_str()).map(
                        |(project, token)| (project.to_owned(), run.id.clone(), token.to_owned()),
                    ),
                    _ => None,
                };
            cx.listener(move |d, _: &ClickEvent, w, c| {
                if from_menu {
                    d.close_live_menu(w, c);
                }
                d.dispatch(Action::Go(Page::Details), w, c);
                if d.model.page == Page::Details {
                    d.live.requested_action = target.clone();
                }
            })
        };
        let mut menu = self.live.more.as_ref().map(|first| {
            let mut menu = sheet(p)
                .id("live-menu")
                .tab_group()
                .aria_label("运行操作")
                .border_1()
                .border_color(p.line)
                .w(px((288. * scale).min(width - 24.)))
                .max_h(px(height - header - 12.))
                .overflow_y_scroll()
                .p_2()
                .gap_1()
                .on_key_down(cx.listener(|d, e: &KeyDownEvent, w, c| {
                    match e.keystroke.key.as_str() {
                        "escape" => d.close_live_menu(w, c),
                        "down" => w.focus_next(c),
                        "up" => w.focus_prev(c),
                        "enter" | "space" => (),
                        _ => return,
                    }
                    c.stop_propagation();
                }));
            for (view, id, title, icon) in [
                (
                    View::Sessions,
                    "live-sessions",
                    "全部会话",
                    "messages-square",
                ),
                (View::Hooks, "live-hooks", "Hook 回执", "zap"),
                (View::Journal, "trace-mode-事件记录", "事件记录", "list"),
            ] {
                menu = menu.child(
                    menu_option(action_row(id), p)
                        .aria_label(title)
                        .aria_selected(self.live.view == view)
                        .when(view == View::Sessions, |s| s.track_focus(first))
                        .bg(row_selection(p, self.live.view == view))
                        .gap_2()
                        .child(glyph(icon, 15., p.muted))
                        .child(label(title, BODY, p.ink).flex_1())
                        .when(self.live.view == view, |s| {
                            s.child(glyph("check", 14., p.accent))
                        })
                        .on_click(cx.listener(move |d, _, w, c| {
                            d.close_live_menu(w, c);
                            d.live.switch_view(view);
                        })),
                );
            }
            menu = menu.child(divider(p));
            if let Some(index) = failure {
                let id = nodes[index].id.clone();
                let title = if run.action_failed() {
                    "失败详情".to_owned()
                } else {
                    format!("历史失败 {}", facts.failures.len() + facts.recovered.len())
                };
                menu = menu.child(
                    menu_option(action_row("live-failed"), p)
                        .aria_label(title.clone())
                        .child(label(title, BODY, p.danger))
                        .on_click(cx.listener(move |d, _, w, c| {
                            d.close_live_menu(w, c);
                            d.live.switch_view(View::Graph);
                            d.live.zoom = 0.;
                            d.open_execution(id.clone(), w, c);
                        })),
                );
            }
            if busy {
                menu = menu.child(self.busy_controls(cx).flex_wrap().flex_none());
                for (id, title, visible) in [
                    ("live-answer", "待决策", writable && !pending.is_empty()),
                    ("live-actions", "待办操作", has_actions),
                    ("live-details", "任务详情", true),
                ] {
                    if visible {
                        menu = menu.child(button_enabled(id, title, p, false, false));
                    }
                }
            } else {
                let mut options = vec![];
                if !run.context.read_only {
                    if !pending.is_empty() {
                        options.push(("live-answer", "待决策", Action::Go(Page::Decision)));
                    }
                    if has_actions {
                        menu = menu.child(
                            menu_option(action_row("live-actions"), p)
                                .aria_label("待办操作")
                                .child(label("待办操作", BODY, p.ink))
                                .on_click(open_actions(true)),
                        );
                    }
                    if run.can_advance && !run.action_failed() && pending.is_empty() {
                        options.push(("live-continuous", "连续推进项目队列", Action::Continuous));
                    }
                }
                if !run.context.damaged && !brief.is_empty() {
                    options.push(("live-brief", "任务简报", view_doc(Document::Brief)));
                }
                if run.older_events.is_some() {
                    options.push((
                        "live-older",
                        "更早记录",
                        Action::Tracking(Command::OlderEvents),
                    ));
                }
                options.extend([
                    ("live-snapshot", "运行快照", view_doc(Document::Snapshot)),
                    ("live-history", "运行历史", Action::Go(Page::History)),
                    (
                        "live-activity",
                        "运行活动",
                        Action::Tracking(Command::Activity),
                    ),
                    ("live-controls", "运行控制", Action::Go(Page::Controls)),
                    ("live-details", "任务详情", Action::Go(Page::Details)),
                ]);
                for (id, title, action) in options {
                    menu = menu.child(
                        menu_option(action_row(id), p)
                            .aria_label(title)
                            .child(label(title, BODY, p.ink))
                            .on_click(cx.listener(move |d, _, w, c| {
                                d.close_live_menu(w, c);
                                d.dispatch(action.clone(), w, c);
                            })),
                    );
                }
                menu = menu.child(self.todo_actions(cx).flex_none());
            }
            if let Some(review) = facts.review_summary() {
                menu = menu.child(label(review, CAPTION, p.muted).px_2().flex_none());
            }
            menu
        });
        let drawer_width = (width * 0.4).clamp(350., 440.).min(width);
        let drawer = self.evidence(&nodes, &facts, drawer_width, cx);
        let workspace = width - if drawer.is_some() { drawer_width } else { 0. };
        let mut view = col().relative().size_full().child(top);
        let mut body_height = height - header;
        let failed_event = run
            .events
            .iter()
            .enumerate()
            .next_back()
            .filter(|(_, event)| {
                (event.kind == "action_failed"
                    && Some(event.id) == run.context.latest_failure_event_id)
                    || (event.kind == "action_exhausted"
                        && run.phase == "blocked"
                        && matches!(
                            run.detail.as_str(),
                            "action_limit" | "repeated_review_error"
                        ))
            });
        let question = pending.first().and_then(|d| d.questions.first());
        let reason = if let Some(q) = question {
            // The queue exposes its first open request at the top level.
            let requester = run.pending["workflow_role"]
                .as_str()
                .or_else(|| run.pending["role_id"].as_str())
                .or_else(|| run.pending["thread_id"].as_str())
                .unwrap_or_default();
            format!("{requester} 等你答复 · {}", q.text)
        } else if let Some((_, event)) = failed_event {
            let message = journal_detail(&event.kind, &event.detail);
            if message.is_empty() || message == run.detail {
                run.detail.clone()
            } else {
                format!("{message} · {}", run.detail)
            }
        } else if busy
            && writable
            && !run.terminal
            && let Some(node) = nodes
                .iter()
                .rev()
                .find(|n| n.kind == "agent" && timeline::working(n))
        {
            let (state, _, _) = status(&node.status, p);
            format!("{} · {state} · {}", node.title, run.detail)
        } else if let Some((_, _, _, hint)) = &round
            && run.phase != "children"
        {
            (*hint).to_owned()
        } else {
            match run.detail.as_str() {
                "Project paused." => "项目已暂停".into(),
                "Waiting for an earlier subtask." => "等待前序子任务完成".into(),
                "Waiting for verified publication by GitHub Editor." => {
                    "等待 GitHub 编辑器核验发布回执".into()
                }
                "Waiting for GitHub delivery or checks." => "等待 GitHub 交付或检查".into(),
                "Waiting for queued guidance to be processed." => "等待处理已排队的指导".into(),
                "Waiting for review." => "等待复核".into(),
                "Review deferred." => "复核已暂缓".into(),
                "A run is already using this task or its files." => {
                    "已有执行正在使用此任务或其文件".into()
                }
                _ => run.detail.clone(),
            }
        };
        if round.is_some() || has_actions || question.is_some() || !run.terminal || !writable {
            let stacked = compact
                && (round.is_some()
                    || has_actions
                    || writable && question.is_some()
                    || failed_event.is_some());
            let line = 44. * scale.max(1.);
            let bar_height = if stacked { line * 2. } else { line };
            body_height -= bar_height;
            let mut bar = row().flex_none().h(px(line)).gap_2();
            if let Some((id, title, action, hint)) = round {
                bar = bar.child(
                    control(id, title, action, true, p, cx)
                        .tooltip(timeline::tooltip(hint.to_owned())),
                );
            }
            if writable && question.is_some() {
                bar = bar.child(
                    button_enabled("answer-now", "回答问题", p, true, !busy).when(!busy, |el| {
                        el.on_click(Desktop::on_click(cx, Action::Go(Page::Decision)))
                    }),
                );
            }
            if has_actions {
                let labels = run
                    .actions
                    .iter()
                    .filter_map(|a| a["label"].as_str())
                    .collect::<Vec<_>>();
                let title = match labels.as_slice() {
                    [one] => caption(one, if compact { 8 } else { 20 }),
                    _ => format!("待办操作 · {}", run.actions.len()),
                };
                bar = bar.child(
                    button_enabled("available-actions", title, p, false, !busy)
                        .when(!busy, |el| el.on_click(open_actions(false)))
                        .tooltip(timeline::tooltip(labels.join("\n"))),
                );
            }
            let reason = if let Some(job) = self.model.busy() {
                format!("{job} · {reason}")
            } else {
                reason
            };
            let explanation = label(
                caption(&reason, 160),
                CAPTION,
                if run.action_failed() || run.phase == "blocked" {
                    p.danger
                } else {
                    p.muted
                },
            )
            .id("live-reason")
            .flex_1()
            .min_w_0()
            .truncate()
            .tooltip(timeline::tooltip(reason));
            if let Some((index, _)) = failed_event {
                bar = bar.child(
                    button_enabled("failure-event", "失败记录", p, false, !busy)
                        .when(!busy, |el| {
                            el.on_click(Desktop::on_click(cx, view_doc(Document::Event(index))))
                        }),
                );
            }
            let strip = col()
                .flex_none()
                .h(px(bar_height))
                .px_3()
                .border_b_1()
                .border_color(p.line);
            view = view.child(if stacked {
                strip
                    .child(row().h(px(line)).child(explanation))
                    .child(bar.id("live-actions-scroll").overflow_x_scroll())
            } else {
                strip.child(bar.child(explanation))
            });
        }
        let empty = if !busy && writable && !pending.is_empty() {
            "等待答复"
        } else if run.events.is_empty() && !run.terminal && busy {
            "等待运行事件"
        } else {
            "暂无会话记录"
        };
        let mut overlay = None;
        let body = if self.live.view == View::Journal {
            self.live_journal(&facts, &nodes, cx)
        } else if lanes.rows.is_empty() && matches!(self.live.view, View::Graph | View::Time) {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .child(label(empty, 14., p.muted))
                .into_any_element()
        } else if self.live.view == View::Graph {
            let (tools, canvas, trail) =
                self.trace_graph(&lanes, &nodes, &facts, (workspace, body_height), window, cx);
            let graph = col().relative().flex_1().min_h_0().bg(p.bg).child(canvas);
            if workspace < 250. * scale {
                menu = menu.map(|m| m.child(row().flex_none().child(tools)));
                graph.into_any_element()
            } else {
                let tools_width = ((156. + 94. * lanes.graph.lanes.len() as f32).min(440.) * scale)
                    .min(workspace - 20.);
                let mut controls = row()
                    .absolute()
                    .bottom_2()
                    .right_2()
                    .left_2()
                    .justify_end()
                    .gap_3();
                if workspace - tools_width > 180. {
                    controls = controls.children(trail);
                }
                overlay = Some(
                    controls.child(
                        row()
                            .w(px(tools_width))
                            .flex_none()
                            .p_1()
                            .rounded(px(12.))
                            .border_1()
                            .border_color(p.line)
                            .bg(p.overlay)
                            .occlude()
                            .shadow(vec![
                                BoxShadow::new(px(0.), px(2.), p.shadow.opacity(0.6))
                                    .blur_radius(px(9.)),
                            ])
                            .child(tools),
                    ),
                );
                graph.pb(px(50.)).into_any_element()
            }
        } else if self.live.view == View::Time {
            menu = menu.map(|m| m.child(row().flex_none().child(self.timeline_controls(cx))));
            self.timeline(&lanes, &nodes, &facts, workspace, scale, cx)
        } else {
            self.trace_list(&nodes, &facts, cx)
        };
        // Longer questions and choices use the complete decision form.
        if let Some(menu) = menu.as_mut()
            && !busy
            && writable
            && let Some(request) = pending.first().filter(|r| {
                r.allows_inline()
                    && r.questions[0].text.chars().count() <= 20
                    && !r.questions[0].text.contains('\n')
                    && r.questions[0]
                        .options
                        .iter()
                        .all(|s| s.chars().count() <= 7 && !s.contains('\n'))
            })
        {
            let q = &request.questions[0];
            let answer = self.model.inline_answer();
            let mut choices = row()
                .px(px(16.))
                .flex_wrap()
                .flex_none()
                .gap_2()
                .pb_2()
                .child(label(q.text.clone(), BODY, p.ink).min_w(px(160.)).flex_1());
            for (i, opt) in q.options.iter().enumerate() {
                let selected = answer.is_some_and(|a| a.selections[0].contains(opt));
                let id = request.id.clone();
                choices = choices.child(
                    tab(format!("choice-{i}"), opt.clone(), selected, p)
                        .max_w(px(140. * scale))
                        .overflow_hidden()
                        .on_click(Desktop::on_click(
                            cx,
                            Action::Tracking(Command::Choose(id, i)),
                        )),
                );
            }
            if answer.is_some_and(|a| !a.selections[0].is_empty()) {
                choices = choices.child(control(
                    "live-confirm",
                    "确认提交",
                    Action::Tracking(Command::ConfirmAnswer(request.id.clone())),
                    true,
                    p,
                    cx,
                ));
            }
            menu.extend([choices.into_any_element()]);
        }
        let animate_menu =
            continuing && motion_enabled && self.search.is_none() && !self.model.settings_open;
        let menu_layer = self.live.menu_layer(menu, header, p, animate_menu, window);
        view.child(
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(motion::enter(
                    col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .relative()
                        .child(body)
                        .children(overlay),
                    ("run-view", self.live.view as usize),
                    Entrance::Content,
                ))
                .children(drawer),
        )
        .when_some(
            focused.filter(|_| {
                self.live.inspect.is_none()
                    && self.live.hook_menu.is_none()
                    && matches!(self.live.view, View::Graph | View::Time)
            }),
            |view, i| {
                view.child(
                    sheet(p)
                        .id("execution-summary")
                        .absolute()
                        .right_3()
                        .bottom(px(42.))
                        .w(px(312.))
                        .max_h(px(248.))
                        .overflow_y_scroll()
                        .p_3()
                        .child(label(
                            self.session_summary(&nodes[i], &facts, i),
                            12.,
                            p.ink,
                        )),
                )
            },
        )
        .when(self.live.more.is_some(), |view| {
            view.child(div().absolute().size_full().occlude().on_mouse_down(
                MouseButton::Left,
                cx.listener(|d, _, w, c| {
                    d.close_live_menu(w, c);
                    c.stop_propagation()
                }),
            ))
        })
        .children(menu_layer)
        .into_any_element()
    }

    fn close_live_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live.more = None;
        if let Some(handle) = &self.live.more_button {
            window.focus(handle, cx);
        }
        cx.notify();
    }

    fn live_journal(&self, facts: &Records, nodes: &[Node], cx: &Context<Self>) -> AnyElement {
        let p = self.palette;
        let mut list = col()
            .id("live-journal")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(12.))
            .py(px(4.));
        let events = &self.model.run.as_ref().unwrap().events;
        let start = facts.start;
        let mut visible = false;
        for (index, event) in events.iter().enumerate() {
            visible = true;
            let selected =
                self.live.source.as_deref() == Some(&format!("{}:{}", self.live.run, event.id));
            let hook = facts.hook_events.get(&(event.revision, event.id)).copied();
            let title = hook
                .map(|j| format!("{} · {}", facts.id(j, &nodes[j]), nodes[j].title))
                .unwrap_or_else(|| journal_preview(&event.title));
            let mut item = row()
                .id(("journal-event", index))
                .role(Role::Button)
                .tab_index(0)
                .aria_label(title.clone())
                .flex_none()
                .overflow_hidden()
                .min_h(px(48.))
                .py(px(6.))
                .gap(px(10.))
                .border_b_1()
                .border_color(p.line)
                .px(px(6.))
                .cursor_pointer()
                .bg(row_selection(p, selected))
                .hover(move |s| s.bg(if selected { p.selected } else { p.hover }))
                .child(
                    label(stamp(event.at.saturating_sub(start)), CAPTION, p.muted)
                        .min_w(px(52.))
                        .whitespace_nowrap()
                        .flex_none(),
                )
                .child(label(event.kind.clone(), 12., p.ink).w(px(155.)).truncate())
                .child(
                    label(event.role.clone(), 12., p.muted)
                        .w(px(90.))
                        .truncate(),
                )
                .child(
                    col()
                        .min_w_0()
                        .flex_1()
                        .child(label(title, 13., p.ink).truncate())
                        .child(
                            label(journal_detail(&event.kind, &event.detail), 11., p.muted)
                                .truncate(),
                        ),
                )
                .on_click(Desktop::on_click(cx, view_doc(Document::Event(index))));
            let source = format!("{}:{}", self.live.run, event.id);
            let projected = hook
                .map(|j| nodes[j].id.clone())
                .unwrap_or_else(|| source.clone());
            item = item.child(
                button(format!("jump-{index}"), "定位", p, false)
                    .bg(transparent_black())
                    .on_click(cx.listener(move |d, _, w, c| {
                        c.stop_propagation();
                        d.live.source = Some(source.clone());
                        if let Some(node) = d.model.run.as_ref().and_then(|run| {
                            timeline::executions(run)
                                .into_iter()
                                .find(|n| n.id == projected || n.event == Some(index))
                        }) {
                            d.live.switch_view(View::Graph);
                            if node.kind == "agent" {
                                d.open_execution(node.id, w, c);
                            } else {
                                d.live.select_evidence(node.id);
                                c.notify();
                            }
                        } else {
                            d.dispatch(view_doc(Document::Event(index)), w, c)
                        }
                    })),
            );
            list = list.child(item.child(glyph("chevron-right", 16., p.muted)));
        }
        list.when(!visible, |el| {
            el.child(label("暂无已完成的事件", 13., p.muted))
        })
        .into_any_element()
    }
    fn trace_list(&self, nodes: &[Node], facts: &Records, cx: &Context<Self>) -> AnyElement {
        let p = self.palette;
        let mut list = col()
            .id(if self.live.view == View::Hooks {
                "trace-hooks"
            } else {
                "trace-list"
            })
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(12.))
            .py(px(4.));
        let mut pending: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter(|(i, n)| match self.live.view {
                View::Hooks => n.kind == "hook",
                View::Sessions if n.kind == "tool" => facts.parent[*i].is_none(),
                View::Sessions => n.kind != "hook",
                _ => true,
            })
            .map(|(i, _)| (i, 0usize))
            .collect();
        if pending.is_empty() {
            return list
                .child(label(
                    if self.live.view == View::Hooks {
                        "尚无 Hook 回执"
                    } else {
                        "暂无会话"
                    },
                    14.,
                    p.muted,
                ))
                .into_any_element();
        }
        pending.sort_by_key(|&(i, _)| nodes[i].at);
        pending.reverse();
        let start = facts.start;
        // Trace projection links tools only to their launching session or
        // open Code Mode call. Keep unpaired calls at the top level.
        while let Some((i, depth)) = pending.pop() {
            let n = &nodes[i];
            if self.live.view == View::Sessions {
                pending.extend(
                    facts.children[i]
                        .iter()
                        .rev()
                        .copied()
                        .filter(|&j| nodes[j].kind == "tool")
                        .map(|j| (j, depth + 1)),
                );
            }
            let (name, icon, color) = status(&n.status, p);
            let event = n.event;
            let role_name = self
                .model
                .snapshot
                .as_ref()
                .and_then(|w| w.roles.iter().find(|r| r.id == n.role))
                .map(|r| r.name.as_str())
                .unwrap_or(n.role.as_str());
            let hook = n.kind == "hook";
            let secondary = matches!(n.kind.as_str(), "tool" | "event");
            let number = compact_id(facts.id(i, n));
            let (title, subtitle) = if hook {
                hook_labels(n, role_name, &facts.ids[i])
            } else {
                let title = match n.kind.as_str() {
                    "tool" => format!("工具 · {}", n.title),
                    "event" => format!("事件 · {}", n.title),
                    _ => n.title.clone(),
                };
                (title, format!("{role_name} · {number}"))
            };
            let settled =
                self.model.run.as_ref().is_some_and(|r| r.terminal) && n.status == "done" && !hook;
            let mut line = row()
                .id(("trace-record", i))
                .role(Role::Button)
                .tab_index(0)
                .aria_label(format!("{title} · {number} · {name}"))
                .focus_visible(move |s| s.bg(p.selected))
                .min_h(px(if secondary { 40. } else { 48. }))
                .py(px(if secondary { 3. } else { 6. }))
                .flex_none()
                .border_b_1()
                .border_color(p.line)
                .px(px(6.))
                .gap(px(8.))
                .hover(move |s| s.bg(p.hover))
                .when(!settled, |s| {
                    s.child(glyph(icon, 16., color)).child(
                        label(name, CAPTION, color)
                            .min_w(px(54.))
                            .whitespace_nowrap()
                            .flex_none(),
                    )
                })
                .child(
                    row()
                        .w(px(210.))
                        .pl(px(depth.min(2) as f32 * 14.))
                        .gap(px(6.))
                        .when(secondary, |s| {
                            s.child(glyph(
                                if n.kind == "tool" {
                                    "wrench"
                                } else {
                                    "activity"
                                },
                                13.,
                                p.muted,
                            ))
                        })
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    label(title, if secondary { CAPTION } else { BODY }, p.ink)
                                        .when(!secondary, |s| s.font_weight(FontWeight::MEDIUM))
                                        .truncate(),
                                )
                                .child(label(subtitle, 11., p.muted).truncate()),
                        ),
                )
                .when(hook, |s| {
                    s.child(
                        col()
                            .flex_none()
                            .child(label(format!("回执 {number}"), CAPTION, p.ink))
                            .child(label(hook_times(n, start), 11., p.muted).whitespace_nowrap()),
                    )
                })
                .when(!hook, |s| {
                    s.child(
                        label(stamp(n.at.saturating_sub(start)), CAPTION, p.muted)
                            .min_w(px(57.))
                            .whitespace_nowrap()
                            .flex_none(),
                    )
                })
                .child(
                    label(
                        if hook {
                            hook_result(n, &facts.ids[i]).to_owned()
                        } else {
                            n.detail.clone()
                        },
                        CAPTION,
                        p.muted,
                    )
                    .truncate()
                    .min_w_0()
                    .flex_1(),
                );
            if let Some(index) = event.filter(|_| n.kind == "event") {
                line = line
                    .cursor_pointer()
                    .child(glyph("chevron-right", 16., p.muted))
                    .on_click(Desktop::on_click(cx, view_doc(Document::Event(index))));
            } else {
                let id = n.id.clone();
                let session = n.kind == "agent";
                line = line
                    .cursor_pointer()
                    .child(glyph("chevron-right", 16., p.muted))
                    .on_click(cx.listener(move |d, _, w, cx| {
                        d.live.switch_view(View::Graph);
                        if session {
                            d.open_execution(id.clone(), w, cx);
                        } else {
                            d.live.select_evidence(id.clone());
                            cx.notify();
                        }
                    }));
            }
            list = list.child(line);
        }
        list.into_any_element()
    }
}
