use super::{Desktop, ui::*};
use crate::model::{
    Action, Model, Page, conversation, editing,
    preferences::Preference,
    studio::{Command as Studio, Dialog, View, inspector, prose, rules},
    tracking,
};
use gpui::{base::StyledExt as _, prelude::*, *};
use gpui_component::{FocusTrapElement, input};
use std::{cell::Cell, rc::Rc};

use prism_ui::{
    Material, SegmentedControl, Surface, SurfaceRole,
    components::motion::{Animated, CubicBezier, Transition},
};

#[derive(Clone, Copy)]
struct PanelFrame {
    page: Page,
    viewport: Size<Pixels>,
    bounds: Bounds<Pixels>,
    travel: Pixels,
}

#[derive(Default)]
pub(super) struct Shell {
    previous_focus: Option<WeakFocusHandle>,
    result: usize,
    results_scroll: ScrollHandle,
    sidebar: Option<Animated>,
    pub(super) sidebar_fraction: f32,
    scrim: Option<Animated>,
    scrim_fraction: f32,
    panel: Rc<Cell<Option<PanelFrame>>>,
    exiting: Option<PanelFrame>,
}

// Keep the saved layout on first paint and retarget from the current position
// if another toggle arrives before the previous transition finishes.
fn visibility(
    state: &mut Option<Animated>,
    visible: bool,
    ms: u64,
    reduce: bool,
    window: &Window,
) -> f32 {
    let target = if visible { 1. } else { 0. };
    let value = state.get_or_insert_with(|| Animated::new(target));
    if reduce {
        value.set(target);
        return target;
    }
    let now = std::time::Instant::now();
    value.animate_to(target, Transition::bezier(ms, CubicBezier::STANDARD), now);
    if !value.is_settled(now) {
        window.request_animation_frame();
    }
    value.value(now)
}

pub(super) fn search_field(
    state: &Entity<input::InputState>,
    name: &'static str,
    p: Palette,
) -> input::Input {
    input::Input::new(state)
        .aria_label(name)
        .prefix(glyph("search", 15., p.muted))
        .cleanable(true)
        .w_full()
        .min_h(px(30.))
        .px(px(10.))
        .rounded(px(FIELD_RADIUS))
        .bg(p.well)
        .border_color(p.line)
}

const VIEWS: [(&str, &str, &str, View); 4] = [
    ("nav-graph", "workflow", "关系画布", View::Graph),
    (
        "nav-manuscript",
        "file-pen-line",
        "规则手稿",
        View::Manuscript,
    ),
    ("nav-lanes", "rows-3", "并行轨道", View::Lanes),
    (
        "nav-roundtable",
        "messages-square",
        "会话圆桌",
        View::Roundtable,
    ),
];

actions!(
    orbita_shell,
    [
        Quit,
        CloseWindow,
        Minimize,
        Hide,
        Preferences,
        NewChat,
        Save,
        SubmitInput,
        Navigation,
        ToggleSidebar,
        DismissOverlay
    ]
);

#[cfg(debug_assertions)]
actions!(orbita_shell, [ToggleAppearance]);

pub(super) fn menus(cx: &mut App) {
    #[cfg(debug_assertions)]
    if std::env::var_os("ORBITA_APP_HOME").is_some_and(|path| !path.is_empty()) {
        cx.bind_keys([KeyBinding::new("cmd-alt-t", ToggleAppearance, None)]);
    }
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-,", Preferences, None),
        KeyBinding::new("cmd-n", NewChat, None),
        KeyBinding::new("cmd-s", Save, None),
        KeyBinding::new("cmd-enter", SubmitInput, None),
        KeyBinding::new("cmd-enter", SubmitInput, Some("Input")),
        KeyBinding::new("escape", DismissOverlay, Some("OrbitaOverlay")),
        KeyBinding::new("escape", DismissOverlay, Some("OrbitaDemo")),
        KeyBinding::new("cmd-alt-s", ToggleSidebar, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("cmd-k", Navigation, None),
        KeyBinding::new("cmd-f", Navigation, None),
        KeyBinding::new("cmd-z", input::Undo, Some("Orbita")),
        KeyBinding::new("cmd-shift-z", input::Redo, Some("Orbita")),
    ]);
    cx.set_menus(vec![
        Menu {
            disabled: false,
            name: "orbita".into(),
            items: vec![
                MenuItem::action("设置…", Preferences),
                MenuItem::separator(),
                MenuItem::action("隐藏 orbita", Hide),
                MenuItem::action("退出 orbita", Quit),
            ],
        },
        Menu {
            disabled: false,
            name: "文件".into(),
            items: vec![
                MenuItem::action("新建会话", NewChat),
                MenuItem::action("保存工作流", Save),
                MenuItem::action("搜索与导航", Navigation),
            ],
        },
        Menu {
            disabled: false,
            name: "编辑".into(),
            items: vec![
                MenuItem::os_action("撤销", input::Undo, OsAction::Undo),
                MenuItem::os_action("重做", input::Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("剪切", input::Cut, OsAction::Cut),
                MenuItem::os_action("复制", input::Copy, OsAction::Copy),
                MenuItem::os_action("粘贴", input::Paste, OsAction::Paste),
                MenuItem::os_action("全选", input::SelectAll, OsAction::SelectAll),
            ],
        },
        Menu {
            disabled: false,
            name: "窗口".into(),
            items: vec![
                MenuItem::action("切换侧边栏", ToggleSidebar),
                MenuItem::action("最小化", Minimize),
                MenuItem::action("关闭窗口", CloseWindow),
            ],
        },
    ]);
}

fn search_results(desktop: &Desktop, query: &str) -> Vec<(String, Action)> {
    let model = &desktop.model;
    let query = query.trim().to_lowercase();
    let mut found = Vec::new();
    let mut add = |name: String, action| {
        if name.to_lowercase().contains(&query) {
            found.push((name, action))
        }
    };
    if let Some(draft) = &model.studio.draft
        && model.page == Page::Studio
    {
        for id in draft.ids() {
            add(
                format!("角色 · {}  @{id}", draft.label(&id)),
                Action::Studio(Studio::Role(id)),
            );
        }
    }
    for (key, name) in model.library.choices() {
        add(format!("工作流 · {name}"), Action::Select(key.to_owned()));
    }
    for (_, _, name, view) in VIEWS {
        add(name.to_owned(), Action::Studio(Studio::View(view)));
    }
    add("协作库".into(), Action::Collection);
    for (name, page) in [
        ("工作流库", Page::Library),
        ("会话", Page::Chat),
        ("工作室", Page::Studio),
        ("运行现场", Page::Run),
        ("运行历史", Page::History),
        ("任务控制", Page::Controls),
    ] {
        add(name.to_owned(), Action::Go(page));
    }
    add("设置".into(), Action::Settings);
    for id in model.library.recent() {
        add(
            format!("会话 · {}", desktop.chat_row_title(id)),
            Action::Conversation(conversation::Command::Open(id.clone())),
        );
    }
    for (id, title, _) in desktop.project_topics() {
        add(
            format!("主题 · {}", title.replace(['\r', '\n'], " ")),
            Action::OpenRun(id.to_owned()),
        );
    }
    found
}

fn header_run_id(id: &str) -> String {
    format!("#{}", super::live::compact_id(id))
}

fn escape(model: &Model) -> Option<Action> {
    use inspector::Screen;
    let s = &model.studio;
    Some(match model.page {
        Page::Studio if model.editing.open => Action::Editing(editing::Command::Back),
        Page::Studio if s.prose.open() => Action::Studio(Studio::Prose(prose::Command::Cancel)),
        Page::Studio if s.dialog != Dialog::None => Action::Studio(Studio::Dismiss),
        Page::Studio if s.rules.open() => Action::Studio(Studio::Rules(rules::Command::Back)),
        Page::Studio if s.inspector.open() => {
            Action::Studio(Studio::Inspector(match s.inspector.screen {
                Screen::Role | Screen::Connect | Screen::Delivery => inspector::Command::Close,
                _ => inspector::Command::Back,
            }))
        }
        Page::Decision => Action::Go(model.form.as_ref()?.source),
        Page::Chat if !matches!(model.conversation.view, conversation::View::Messages) => {
            Action::Conversation(conversation::Command::Back)
        }
        Page::History if model.tracking.integration.is_some() => {
            Action::Tracking(tracking::Command::Cancel)
        }
        Page::Launch => Action::Go(model.launch.origin_page()),
        Page::Agent => Action::CloseAgent,
        Page::Pick => Action::Go(if model.library.workflow.is_some() {
            Page::Launch
        } else {
            model.launch.origin_page()
        }),
        Page::Preview => Action::Go(model.preview_source),
        _ => return None,
    })
}

fn submit(model: &Model) -> Option<Action> {
    use conversation::{Command as C, View as Chat};
    Some(match model.page {
        Page::Studio if model.studio.draft.is_none() => Action::Studio(Studio::Generate),
        Page::Chat => match model.conversation.view {
            Chat::Messages => Action::Send,
            Chat::Template { .. } | Chat::Studio => Action::Conversation(C::Generate),
            Chat::Status | Chat::Team { .. } => return None,
        },
        _ => return None,
    })
}

impl Desktop {
    pub(super) fn chat_info_open(&self) -> bool {
        self.model.page == Page::Chat
            && matches!(self.model.conversation.view, conversation::View::Status)
    }

    pub(super) fn modal(&self) -> bool {
        self.model.conversation.model_picker.is_some()
            || self.prediction_form_open()
            || self.chat_info_open()
            || self.model.settings_open
            || (self.model.page == Page::Studio
                && (self.model.studio.overlay() || self.model.editing.open))
    }

    pub(super) fn sidebar_surface(&self) -> Surface {
        // Keep the sidebar on the GPUI layer beneath the scrim and sheet.
        Surface::new("sidebar", SurfaceRole::Sidebar).when(
            self.modal() || self.search.is_some() || self.shell.scrim_fraction > 0.,
            |rail| rail.material(Material::Solid),
        )
    }

    fn in_design(&self) -> bool {
        self.model.page == Page::Studio && self.model.studio.draft.is_some()
    }
    fn available(&self) -> bool {
        !self.modal() && self.search.is_none() && self.model.busy().is_none()
    }
    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_close(window, cx) {
            window.remove_window();
        }
    }
    // Only an explicit dismissal returns to the same surface. Choosing a
    // command must leave no panel or dimming layer over its destination.
    fn finish_dismissal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.exiting = self.shell.panel.take();
        let previous = self
            .shell
            .previous_focus
            .take()
            .and_then(|focus| focus.upgrade())
            .filter(|focus| focus.is_rendered(window));
        window.focus(
            previous.as_ref().unwrap_or_else(|| self.default_focus()),
            cx,
        );
    }

    pub(super) fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closing = self.model.settings_open;
        if !closing {
            self.shell.previous_focus = window.focused(cx).map(|focus| focus.downgrade());
        }
        self.dispatch(Action::Settings, window, cx);
        if closing && !self.model.settings_open {
            self.finish_dismissal(window, cx);
        }
    }

    fn move_result(&mut self, down: bool, w: &mut Window, c: &mut Context<Self>) {
        let Some(input) = &self.search else { return };
        let query = input.read(c).value();
        if query.trim().is_empty()
            || input.update(c, |state, c| state.marked_text_range(w, c).is_some())
        {
            return;
        }
        c.stop_propagation();
        let count = search_results(self, &query).len();
        if count == 0 {
            return;
        }
        self.shell.result = if down {
            (self.shell.result + 1).min(count - 1)
        } else {
            self.shell.result.saturating_sub(1)
        };
        self.shell.results_scroll.scroll_to_item(self.shell.result);
        c.notify();
    }

    pub(super) fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.modal() && self.model.busy().is_none() {
            if self.search.take().is_some() {
                self.finish_dismissal(window, cx);
            } else {
                self.shell.previous_focus = window.focused(cx).map(|focus| focus.downgrade());
                self.shell.result = 0;
                self.shell.results_scroll = ScrollHandle::new();
                let state = cx.new(|c| {
                    input::InputState::new(window, c)
                        .placeholder("搜索工作流、角色、主题、会话或页面")
                });
                cx.subscribe_in(
                    &state,
                    window,
                    |this, state, event: &input::InputEvent, w, c| {
                        if this.search.as_ref() != Some(state) {
                            return;
                        }
                        match event {
                            input::InputEvent::Change => {
                                this.shell.result = 0;
                                this.shell.results_scroll.set_offset(Default::default());
                                c.notify();
                            }
                            input::InputEvent::PressEnter { .. } => {
                                let query = state.read(c).value();
                                if !query.trim().is_empty()
                                    && state.update(c, |input, c| {
                                        input.marked_text_range(w, c).is_none()
                                    })
                                    && let Some((_, action)) = search_results(this, &query)
                                        .into_iter()
                                        .nth(this.shell.result)
                                {
                                    this.dispatch(action, w, c);
                                }
                            }
                            _ => {}
                        }
                    },
                )
                .detach();
                window.focus(&state.focus_handle(cx), cx);
                self.search = Some(state);
            }
            cx.notify();
        }
    }
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.model.conversation.model_picker.is_some() {
            if self.model.busy().is_none() {
                self.dispatch(
                    Action::Conversation(conversation::Command::Back),
                    window,
                    cx,
                );
            }
        } else if self.prediction_form_open() {
            self.close_prediction_form(window, cx);
        } else if self.search.is_some() {
            self.toggle_menu(window, cx);
        } else if self.model.settings_open && self.model.busy().is_none() {
            self.toggle_settings(window, cx);
        } else if self.model.busy().is_none()
            && let Some(action) = escape(&self.model)
        {
            self.dispatch(action, window, cx);
        } else {
            return false;
        }
        true
    }

    fn route_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key == "escape" && self.dismiss(window, cx) {
            return true;
        }
        self.available()
            && !self.input_focused(window, cx)
            && !self.sidebar_input_focused(window, cx)
            && self.live_key(key, window, cx)
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.platform || modifiers.alt || modifiers.control {
            return;
        }
        if self.route_key(&event.keystroke.key, window, cx) {
            cx.stop_propagation();
        }
    }
    #[cfg(debug_assertions)]
    fn toggle_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.appearance = Some(!self.palette.dark);
        self.apply_theme(window, cx);
    }

    pub(super) fn header_height(&self, window: &Window) -> f32 {
        if self.content_width(window) < 900. || window.viewport_size().height < px(760.) {
            44.
        } else {
            48.
        }
    }

    pub(super) fn content_height(&self, window: &Window) -> f32 {
        let height = f32::from(window.viewport_size().height);
        if self.live_header() {
            height
        } else {
            height - self.header_height(window)
        }
    }

    fn live_header(&self) -> bool {
        self.model.page == Page::Run && self.model.run.is_some()
    }

    pub(super) fn title_region(
        &self,
        id: &'static str,
        height: f32,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        row()
            .id(id)
            .flex_none()
            .h(px(height))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, w, _| {
                    // A focusable child has already claimed the press.
                    if w.default_prevented() {
                        this.dragging = false;
                        return;
                    }
                    this.dragging = ev.click_count == 1;
                    if ev.click_count == 2 {
                        w.titlebar_double_click();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = false),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, w, _| {
                if std::mem::take(&mut this.dragging) && ev.dragging() {
                    w.start_window_move();
                }
            }))
    }

    pub(super) fn run_page(&self) -> bool {
        matches!(
            self.model.page,
            Page::Run
                | Page::Agent
                | Page::Details
                | Page::Activity
                | Page::Review
                | Page::Controls
        )
    }

    pub(super) fn busy_controls(&self, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let p = self.palette;
        let mut right = row().min_w_0().gap_1();
        if let Some(status) = m.busy() {
            right = right.child(label(status, 12., p.accent).truncate());
            if m.can_background() {
                right = right.child(button("park-round", "转入后台", p, false).on_click(
                    cx.listener(|this, _, w, c| match this.model.park_round() {
                        Ok(()) => this.after_update(w, c),
                        Err(error) => this.error(error, w, c),
                    }),
                ));
            }
            if m.can_stop() {
                right = right.child(
                    button("stop-job", "停止本轮", p, false)
                        .on_click(Desktop::on_click(cx, Action::Stop)),
                );
            }
        }
        right
    }

    fn header(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let p = self.palette;
        let m = &self.model;
        let design = self.in_design();
        let graph = design && m.studio.view == View::Graph;
        let navigation_hint = if graph {
            format!("{} · 搜索与导航  ⌘K", self.board.summary())
        } else {
            "搜索与导航  ⌘K".to_owned()
        };
        let live = self.run_page() || m.page == Page::History;
        let (icon, title) = if m.page == Page::Studio {
            match &m.studio.draft {
                None => ("workflow", "新建工作流".to_owned()),
                Some(_) if m.studio.view == View::Manuscript => {
                    ("file-pen-line", "规则手稿".to_owned())
                }
                Some(draft) => ("workflow", draft.name().to_owned()),
            }
        } else if self.run_page()
            && let Some(snapshot) = &m.snapshot
        {
            ("workflow", snapshot.name.clone())
        } else if let Some(project) = m.library.project() {
            (
                "folder-open",
                super::sidebar::project_label(project, &m.library.projects()),
            )
        } else {
            ("search", "搜索与导航".to_owned())
        };
        let left = row()
            .flex_1()
            .min_w_0()
            .pl(px(if window.is_fullscreen() {
                12.
            } else {
                (90. - self.sidebar_width(window)).max(12.)
            }))
            .pr_3()
            .gap_1()
            .when(self.sidebar_width(window) < 116., |el| {
                el.child(super::sidebar::orbita_logo())
                    .child(self.sidebar_toggle(cx))
            })
            .child(
                action_row("workspace-menu")
                    .role(Role::Button)
                    .tab_index(0)
                    .aria_label("搜索与导航")
                    .aria_expanded(self.search.is_some())
                    .aria_description(title.clone())
                    .tooltip(move |w, c| {
                        gpui_component::tooltip::Tooltip::new(navigation_hint.clone()).build(w, c)
                    })
                    .cursor_pointer()
                    .gap(px(6.))
                    .rounded(px(CONTROL_RADIUS))
                    .h(px(30.))
                    .min_w_0()
                    .px_2()
                    .hover(move |s| s.bg(p.hover))
                    .focus_visible(move |s| s.bg(p.selected))
                    .child(glyph(icon, 16., p.muted))
                    .child(
                        label(title, 14., p.ink)
                            .font_weight(FontWeight::SEMIBOLD)
                            .min_w_0()
                            .truncate(),
                    )
                    .child(glyph("chevron-down", 12., p.muted))
                    .on_click(cx.listener(|this, _, w, c| this.toggle_menu(w, c))),
            );
        let mut right = row().min_w_0().justify_end().pr(px(20.)).gap_1();
        if m.busy().is_some() {
            right = right.child(self.busy_controls(cx));
        } else if design {
            let mut edits = row().flex_none().gap(px(2.));
            for (id, icon, name, enabled, action) in [
                (
                    "studio-undo",
                    "undo-2",
                    "撤销",
                    m.studio.can_undo(),
                    Studio::Undo,
                ),
                (
                    "studio-redo",
                    "redo-2",
                    "重做",
                    m.studio.can_redo(),
                    Studio::Redo,
                ),
            ] {
                edits = edits.child(if enabled {
                    icon_button(id, icon, p)
                        .aria_label(name)
                        .tooltip(move |w, c| {
                            gpui_component::tooltip::Tooltip::new(name).build(w, c)
                        })
                        .on_click(Desktop::on_click(cx, Action::Studio(action)))
                        .into_any_element()
                } else {
                    row()
                        .size(px(28.))
                        .justify_center()
                        .child(glyph(icon, 16., p.disabled))
                        .into_any_element()
                });
            }
            right = right.gap_2().child(edits);
            let dirty = m.studio.dirty() || m.studio.key().is_none();
            right = if dirty {
                right.child(
                    button("studio-save", "保存", p, true)
                        .aria_label("保存工作流")
                        .on_click(cx.listener(|this, _, w, c| {
                            if this.model.studio.dirty() || this.model.studio.key().is_none() {
                                this.dispatch(Action::Studio(Studio::Save), w, c)
                            }
                        })),
                )
            } else {
                right.child(
                    row()
                        .gap_1()
                        .child(glyph("check", 14., p.muted))
                        .child(label("已保存", CAPTION, p.muted)),
                )
            };
            if matches!(m.studio.view, View::Graph | View::Manuscript) {
                right = right
                    .flex_none()
                    .gap_2()
                    .child(self.board_tools(window, cx));
            }
        } else if !live && m.page != Page::Library {
            if m.page == Page::Chat
                && matches!(m.conversation.view, conversation::View::Messages)
                && let (Some(chat), Some(project)) = (&m.talk, m.library.project())
                && m.library.recent().contains(&chat.id)
            {
                let id = chat.id.clone();
                let project = project.to_owned();
                right = right.child(button("resume-current", "恢复会话…", p, false).on_click(
                    cx.listener(move |this, _, w, c| {
                        this.confirm_resume(project.clone(), id.clone(), w, c)
                    }),
                ));
            }
            if m.library.sidebar_hidden() {
                right = right.child(
                    icon_button("open-library", "layers", p)
                        .aria_label("协作库")
                        .tooltip(|window, cx| {
                            gpui_component::tooltip::Tooltip::new("协作库").build(window, cx)
                        })
                        .on_click(Desktop::on_click(cx, Action::Collection)),
                );
            }
        } else if live && let Some(run) = &m.run {
            let full_id = format!("#{}", run.id);
            right = right.child(
                button("recent-runs", header_run_id(&run.id), p, false)
                    .aria_label(format!("运行历史，当前运行 {full_id}"))
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(full_id.clone()).build(window, cx)
                    })
                    .child(glyph("chevron-down", 12., p.muted))
                    .on_click(Desktop::on_click(cx, Action::Go(Page::History))),
            );
        }
        self.title_region("titlebar", self.header_height(window), cx)
            .child(left)
            .child(right)
            .into_any_element()
    }

    fn navigation_items(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let m = &self.model;
        let menu_item =
            |id: &'static str, icon: AnyElement, title: &'static str, action: Action| {
                menu_option(action_row(id), p)
                    .aria_label(title)
                    .h(px(32.))
                    .gap(px(9.))
                    .child(icon)
                    .child(label(title, BODY, p.ink))
                    .on_click(Desktop::on_click(cx, action))
            };
        let item =
            |id, icon: &str, title, action| menu_item(id, glyph(icon, 16., p.muted), title, action);
        let section = |title: &'static str| {
            label(title, CAPTION, p.muted)
                .font_weight(FontWeight::SEMIBOLD)
                .px(px(10.))
                .py(px(6.))
        };
        let launch = if self.in_design() {
            Action::Studio(Studio::Launch)
        } else if m.page == Page::Launch {
            Action::Go(Page::Launch)
        } else {
            Action::Prepare(false)
        };
        let main = col()
            .flex_1()
            .min_w_0()
            .child(section("工作区"))
            .child(item(
                "nav-home",
                "workflow",
                "工作室首页",
                Action::Studio(Studio::Home),
            ))
            .child(item(
                "nav-library",
                "library-big",
                "协作库",
                Action::Collection,
            ))
            .child(item(
                "nav-chat",
                "message-circle",
                "会话",
                Action::Go(Page::Chat),
            ))
            .child(item("nav-launch", "play", "发起任务", launch))
            .child(item(
                "nav-run",
                "activity",
                "运行现场",
                Action::Go(Page::Run),
            ))
            .child(item(
                "nav-history",
                "history",
                "运行历史",
                Action::Go(Page::History),
            ))
            .child(item(
                "nav-controls",
                "sliders-horizontal",
                "任务控制",
                Action::Go(Page::Controls),
            ))
            .child(section("应用"))
            .child(item(
                "nav-project",
                "folder-open",
                "选择项目目录…",
                Action::ChooseFolder,
            ))
            .child(item("nav-settings", "settings", "设置…", Action::Settings));
        let mut content = row().w_full().min_w_0().items_start().gap_2().child(main);
        if m.page == Page::Studio {
            let mut draft = col()
                .flex_1()
                .min_w_0()
                .border_l_1()
                .border_color(p.line)
                .pl_2()
                .child(section("切换视图"));
            for (id, icon, name, view) in VIEWS {
                draft = draft.child(
                    item(id, icon, name, Action::Studio(Studio::View(view)))
                        .aria_selected(self.in_design() && m.studio.view == view)
                        .when(self.in_design() && m.studio.view == view, |s| {
                            s.bg(p.selected)
                                .child(div().flex_1())
                                .child(glyph("check", 14., p.accent))
                        }),
                );
            }
            if self.in_design() {
                draft = draft.child(section("当前工作流"));
                for (id, icon, name, cmd) in [
                    ("nav-rename", "pencil", "重命名", Studio::Rename),
                    ("nav-brief", "notebook-text", "本次简报", Studio::Brief),
                    ("nav-trials", "flask-conical", "试跑", Studio::Trials),
                    ("nav-revise", "sparkles", "用一句话修改", Studio::Revise),
                    ("nav-copy", "copy", "创建副本", Studio::Duplicate),
                ] {
                    draft = draft.child(item(id, icon, name, Action::Studio(cmd)));
                }
                if m.studio.key().is_some() {
                    draft = draft.child(item(
                        "nav-versions",
                        "git-compare",
                        "对比历史版本",
                        Action::Editing(editing::Command::History),
                    ));
                }
            }
            content = content.child(draft);
        }
        content
    }

    fn panel_frame(&self, travel: Pixels) -> Div {
        let page = self.model.page;
        let panel = self.shell.panel.clone();
        // Measure the actual sheet, including any change in search results,
        // provider rows or the window's available height.
        col().on_children_prepainted(move |children, window, _| {
            panel.set(Some(PanelFrame {
                page,
                viewport: window.viewport_size(),
                bounds: children[0],
                travel,
            }));
        })
    }

    fn navigation(
        &self,
        state: &Entity<input::InputState>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let m = &self.model;
        let viewport = window.viewport_size();
        let query = state.read(cx).value();
        let mut list = col()
            .id("navigation-scroll")
            .w_full()
            .min_h_0()
            .overflow_y_scroll();
        if query.trim().is_empty() {
            list = list.child(self.navigation_items(cx).flex_none());
        } else {
            list = list.track_scroll(&self.shell.results_scroll);
            let results = search_results(self, &query);
            if results.is_empty() {
                list = list.child(label("未找到匹配项", BODY, p.muted).p_3());
            }
            for (i, (name, action)) in results.into_iter().enumerate() {
                let project = m.library.project().map(ToOwned::to_owned);
                let selected = i == self.shell.result;
                list = list.child(
                    menu_option(row().id(("result", i)), p)
                        .aria_label(name.clone())
                        .aria_selected(selected)
                        .h(px(32.))
                        .gap_2()
                        .when(selected, |s| s.bg(p.selected))
                        .child(label(name, BODY, p.ink).flex_1().min_w_0().truncate())
                        .when(selected, |s| {
                            s.child(glyph("corner-down-left", 14., p.accent))
                        })
                        .on_click(cx.listener(move |this, _, w, c| {
                            if this.model.library.project() == project.as_deref() {
                                this.dispatch(action.clone(), w, c);
                            }
                        })),
                );
            }
        }
        let top = px(self.header_height(window) + 12.);
        let panel = self
            .panel_frame(px(-5.))
            .mt(top)
            .w(px(if m.page == Page::Studio { 510. } else { 410. }))
            .max_w(viewport.width - px(32.))
            .child(
                sheet(p)
                    .id("navigation")
                    .w_full()
                    .max_h(px(490.).min(viewport.height - top - px(20.)))
                    .p(px(10.))
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .capture_action(cx.listener(|this, _: &input::MoveUp, w, c| {
                                this.move_result(false, w, c)
                            }))
                            .capture_action(cx.listener(|this, _: &input::MoveDown, w, c| {
                                this.move_result(true, w, c)
                            }))
                            .child(search_field(state, "搜索工作流、角色、主题、会话或页面", p)),
                    )
                    .child(list),
            );
        row()
            .absolute()
            .inset_0()
            .items_start()
            .justify_center()
            .occlude()
            .bg(p.scrim.opacity(self.shell.scrim_fraction))
            .child(
                div()
                    .id("menu-dismiss")
                    .absolute()
                    .inset_0()
                    .on_click(cx.listener(|this, _, w, c| this.toggle_menu(w, c))),
            )
            .child(motion::enter(
                panel,
                "navigation-entry",
                motion::Entrance::Popover,
            ))
            .into_any_element()
    }

    fn settings(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let p = self.palette;
        let m = &self.model;
        let header = row()
            .flex_none()
            .px(px(20.))
            .h(px(54.))
            .gap_2()
            .child(glyph("settings", 18., p.muted))
            .child(
                label("设置", 16., p.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_1(),
            )
            .child(
                icon_button("close-settings", "x", p)
                    .aria_label("关闭设置")
                    .on_click(cx.listener(|this, _, w, c| this.toggle_settings(w, c))),
            );
        let mut body = col()
            .w_full()
            .flex_none()
            .px(px(20.))
            .py(px(16.))
            .gap(px(12.));
        let desktop = cx.entity();
        let theme = SegmentedControl::new("appearance")
            .options(["跟随系统", "浅色", "深色"])
            .selected(match self.appearance {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            })
            .full_width()
            .on_select(move |i, w, c| {
                desktop.update(c, |this, c| {
                    this.appearance = [None, Some(false), Some(true)][i];
                    this.apply_theme(w, c);
                    c.notify();
                })
            });
        let setting = |name: &'static str, control: SegmentedControl| {
            row()
                .flex_none()
                .justify_between()
                .gap_3()
                .child(label(name, BODY, p.ink))
                .child(div().w(px(272.)).child(control))
        };
        body = body.child(setting("外观", theme));
        for (key, name, choices) in [
            (
                Preference::Glass,
                "面板背景",
                &["自动", "半透明", "纯色"][..],
            ),
            (Preference::Sidebar, "角色详情", &["隐藏", "自动", "显示"]),
            (Preference::Text, "文本大小", &["小", "标准", "大"]),
            (Preference::Suggestions, "会话建议", &["关闭", "开启"]),
        ] {
            let desktop = cx.entity();
            let options = SegmentedControl::new(name)
                .options(choices.iter().copied())
                .selected(m.preference(key))
                .full_width()
                .on_select(move |i, w, c| {
                    desktop.update(c, |this, c| {
                        this.dispatch(Action::SetPreference(key, i), w, c)
                    })
                });
            body = body.child(setting(name, options));
        }
        let busy = m.active_work();
        body = body.child(divider(p)).child(
            row()
                .justify_between()
                .gap_3()
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(label("演示模式", BODY, p.ink))
                        .child(label(
                            if busy.is_some() {
                                "请等待当前任务结束后再进入。"
                            } else {
                                "离线浏览只读示例，退出后回到当前工作区。"
                            },
                            CAPTION,
                            p.muted,
                        )),
                )
                .child(
                    button_enabled("enter-demo", "进入演示", p, false, busy.is_none())
                        .on_click(cx.listener(|s, _, w, c| s.enter_demo(w, c))),
                ),
        );
        body = body.child(divider(p)).child(self.provider_controls(cx));
        let panel = self
            .panel_frame(px(8.))
            .w(px(528.))
            .max_w(window.viewport_size().width - px(32.))
            .child(
                sheet(p)
                    .id("settings")
                    .w_full()
                    .max_h(window.viewport_size().height - px(48.))
                    .child(header)
                    .child(divider(p))
                    .child(
                        col()
                            .id("settings-scroll")
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(body),
                    ),
            );
        row()
            .absolute()
            .inset_0()
            .justify_center()
            .occlude()
            .bg(p.scrim.opacity(self.shell.scrim_fraction))
            .child(motion::enter(
                panel,
                "settings-entry",
                motion::Entrance::Panel,
            ))
            .into_any_element()
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.palette = palette(cx);
        if self.demo.is_some() {
            window.set_window_edited(false);
            return div()
                .id("orbita-demo")
                .size_full()
                .track_focus(&self.focus)
                .key_context("OrbitaDemo")
                .on_action(cx.listener(|s, _: &DismissOverlay, w, c| s.exit_demo(w, c)))
                .on_action(cx.listener(|s, _: &CloseWindow, w, c| s.close_window(w, c)))
                .on_action(cx.listener(|s, _: &Quit, w, c| s.close_window(w, c)))
                .on_action(cx.listener(|_, _: &Minimize, w, _| w.minimize_window()))
                .on_action(cx.listener(|_, _: &Hide, _, c| c.hide()))
                .child(self.demo_view(window, cx));
        }
        window.set_window_edited(self.model.studio.dirty());
        let p = self.palette;
        let viewport = window.viewport_size();
        let reduce = p.reduce_motion || !window.is_window_active();
        self.shell.sidebar_fraction = visibility(
            &mut self.shell.sidebar,
            !self.model.library.sidebar_hidden(),
            240,
            reduce,
            window,
        );
        let open = self.search.is_some() || self.model.settings_open;
        if !open {
            self.shell.panel.set(None);
        }
        if open
            || self.modal()
            || self
                .shell
                .exiting
                .is_some_and(|frame| frame.page != self.model.page || frame.viewport != viewport)
        {
            self.shell.exiting = None;
        }
        self.shell.scrim_fraction = visibility(
            &mut self.shell.scrim,
            open,
            180,
            reduce || (!open && self.shell.exiting.is_none()),
            window,
        );
        if self.shell.scrim_fraction == 0. {
            self.shell.exiting = None;
        }
        // The Run header also needs the unique saved copy when the rail is hidden.
        if self.shell.sidebar_fraction > 0. || self.live_header() {
            self.sidebar.sync_workflows(&self.model.library);
        }
        // The graph header reads the selection and validation from this frame’s board projection.
        let page = self.page(window, cx);
        let sidebar = self.sidebar(window, cx);
        let overlay = if self.model.conversation.model_picker.is_some() {
            Some(("模型与思考强度", self.chat_model_overlay(window, cx)))
        } else if let Some(form) = self.prediction_overlay(cx) {
            Some(("输入预测设置", form.into_any_element()))
        } else if self.chat_info_open() {
            Some(("会话信息", self.chat_info_overlay(cx).into_any_element()))
        } else if let Some(state) = &self.search {
            Some(("搜索与导航", self.navigation(state, window, cx)))
        } else if self.model.settings_open {
            Some(("设置", self.settings(window, cx)))
        } else if self.model.page == Page::Studio {
            self.build_overlay(window, cx)
                .map(|layer| ("工作流", layer))
                .or_else(|| {
                    self.rules_overlay(window, cx)
                        .map(|layer| ("Hook 规则", layer))
                })
                .or_else(|| {
                    self.inspector_overlay(window, cx)
                        .map(|layer| ("角色与关系", layer))
                })
        } else {
            None
        };
        // Keep both underlying views mounted for editor and scroll state.
        // AccessKit excludes their descendants only while a dialog is present.
        let covered = overlay.is_some();
        let mut root = div()
            .flex()
            .id("orbita")
            .key_context("Orbita")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .text_color(p.ink)
            .on_action(cx.listener(|this, _: &ToggleSidebar, w, c| {
                if !this.modal() && this.search.is_none() {
                    this.toggle_sidebar(w, c)
                }
            }))
            .on_action(cx.listener(|this, _: &Quit, w, c| this.close_window(w, c)))
            .on_action(cx.listener(|this, _: &CloseWindow, w, c| this.close_window(w, c)))
            .on_action(cx.listener(|_, _: &Minimize, w, _| w.minimize_window()))
            .on_action(cx.listener(|_, _: &Hide, _, c| c.hide()))
            .on_action(cx.listener(|this, _: &Navigation, w, c| this.toggle_menu(w, c)))
            .on_action(cx.listener(|this, _: &Preferences, w, c| {
                if this.available()
                    || (this.model.settings_open && this.model.conversation.model_picker.is_none())
                {
                    this.toggle_settings(w, c)
                }
            }))
            .on_action(cx.listener(|this, _: &NewChat, w, c| {
                if this.available() && this.model.page != Page::Decision {
                    this.dispatch(Action::NewChat, w, c)
                }
            }))
            .on_action(cx.listener(|this, _: &SubmitInput, w, c| {
                if this.model.conversation.model_picker.is_some() {
                    if this.model.busy().is_none() {
                        this.dispatch(Action::Conversation(conversation::Command::Custom), w, c);
                    }
                } else if this.available()
                    && !this.sidebar_input_focused(w, c)
                    && let Some(action) = submit(&this.model)
                {
                    this.dispatch(action, w, c)
                }
            }))
            .on_action(cx.listener(|this, _: &Save, w, c| {
                if this.available() && this.in_design() {
                    this.dispatch(Action::Studio(Studio::Save), w, c)
                }
            }))
            .on_action(cx.listener(|this, _: &input::Undo, w, c| {
                if this.available()
                    && this.in_design()
                    && this.model.studio.can_undo()
                    && !this.input_focused(w, c)
                    && !this.sidebar_input_focused(w, c)
                {
                    this.dispatch(Action::Studio(Studio::Undo), w, c)
                }
            }))
            .on_action(cx.listener(|this, _: &input::Redo, w, c| {
                if this.available()
                    && this.in_design()
                    && this.model.studio.can_redo()
                    && !this.input_focused(w, c)
                    && !this.sidebar_input_focused(w, c)
                {
                    this.dispatch(Action::Studio(Studio::Redo), w, c)
                }
            }))
            .on_action(cx.listener(|this, _: &input::Escape, w, c| {
                if !this.route_key("escape", w, c) {
                    c.propagate();
                }
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.quick_key(event, window, cx);
            }))
            .on_key_down(cx.listener(Self::handle_key))
            .children(sidebar.map(|rail| {
                rail.when(covered, |rail| {
                    rail.a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
                })
            }))
            .child(
                col()
                    .id("workspace-content")
                    .role(Role::Main)
                    .when(covered, |body| {
                        body.a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
                    })
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .relative()
                    .bg(p.bg)
                    .when(!self.live_header(), |body| {
                        body.child(self.header(window, cx))
                    })
                    .child(motion::reveal(
                        div().flex_1().min_w_0().min_h_0().child(page),
                        ("page", self.model.page as usize),
                        reduce,
                        cx,
                    )),
            );
        #[cfg(debug_assertions)]
        {
            root = root.on_action(
                cx.listener(|this, _: &ToggleAppearance, w, c| this.toggle_appearance(w, c)),
            );
        }
        if let Some((title, layer)) = overlay {
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .key_context("OrbitaOverlay")
                    .on_action(cx.listener(|this, _: &DismissOverlay, w, c| {
                        this.dismiss(w, c);
                    }))
                    .child(layer)
                    .focus_trap("orbita-overlay", &self.popup)
                    .role(Role::Dialog)
                    .aria_label(title)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal()),
            );
        } else if let Some(frame) = self.shell.exiting {
            // Reuse only the sheet's style. Its occlusion, focus trap,
            // accessibility nodes and input handlers retire immediately.
            let alpha = self.shell.scrim_fraction;
            let silhouette = div()
                .refine_style(sheet(p).style())
                .absolute()
                .left(frame.bounds.origin.x)
                .top(frame.bounds.origin.y + frame.travel * (1. - alpha))
                .w(frame.bounds.size.width)
                .h(frame.bounds.size.height);
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(alpha)
                    .bg(p.scrim)
                    .child(silhouette),
            );
        }
        if !self.model.notice.is_empty() {
            root = root.child(
                row()
                    .absolute()
                    // Keep the manuscript controls accessible while the
                    // operator reads or dismisses the save confirmation.
                    .bottom(px(if self.model.page == Page::Studio {
                        84.
                    } else {
                        26.
                    }))
                    .left(px(self.sidebar_width(window)))
                    .w(px(self.content_width(window)))
                    .px_4()
                    .justify_center()
                    .child(
                        row()
                            .min_w_0()
                            .occlude()
                            .bg(p.card)
                            .border_1()
                            .border_color(p.line)
                            .rounded_xl()
                            .shadow_md()
                            .pl_4()
                            .pr_1()
                            .gap_2()
                            .py_1()
                            .child(
                                col()
                                    .id("notice-body")
                                    .min_w_0()
                                    .max_w(px(620.))
                                    .max_h(px(96.))
                                    .overflow_y_scroll()
                                    .child(
                                        label(self.model.notice.clone(), 13., p.ink)
                                            .flex_none()
                                            .whitespace_normal(),
                                    ),
                            )
                            .child(
                                icon_button("dismiss-notice", "x", p)
                                    .aria_label("关闭通知")
                                    .on_click(cx.listener(|this, _, _, c| {
                                        this.model.notice.clear();
                                        c.notify();
                                    })),
                            ),
                    ),
            );
        }
        root
    }
}
