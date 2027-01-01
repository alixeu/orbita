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

fn search_results(desktop: &Desktop, query: &str) -> Vec<(&'static str, String, Action)> {
    let model = &desktop.model;
    let query = query.trim().to_lowercase();
    let empty = query.is_empty();
    let mut found = Vec::new();
    let mut add = |icon: &'static str, name: String, action| {
        if empty || name.to_lowercase().contains(&query) {
            found.push((icon, name, action))
        }
    };

    // These titles come from the current project's in-memory library. Only
    // opening a result needs to read the underlying conversation.
    let recent = model.library.recent();
    for id in recent.iter().take(if empty { 3 } else { recent.len() }) {
        add(
            "message-circle",
            format!("会话 · {}", desktop.chat_row_title(id)),
            Action::Conversation(conversation::Command::Open(id.clone())),
        );
    }
    if desktop.in_design() {
        for (icon, name, cmd) in [
            ("pencil", "重命名工作流", Studio::Rename),
            ("sparkles", "用一句话修改", Studio::Revise),
            ("copy", "创建副本", Studio::Duplicate),
        ] {
            add(icon, name.into(), Action::Studio(cmd));
        }
        if model.studio.key().is_some() {
            add(
                "git-compare",
                "对比历史版本".into(),
                Action::Editing(editing::Command::History),
            );
        }
    }
    if model.page != Page::Decision {
        add("square-pen", "新建会话".into(), Action::NewChat);
    }
    if model.page != Page::Chat {
        add("message-circle", "会话".into(), Action::Go(Page::Chat));
    }
    add(
        "workflow",
        "新建工作流".into(),
        Action::Studio(Studio::Home),
    );
    add("library-big", "协作库".into(), Action::Collection);
    if model.library.project().is_some() || !empty {
        let launch = if desktop.in_design() {
            Action::Studio(Studio::Launch)
        } else if model.page == Page::Launch {
            Action::Go(Page::Launch)
        } else {
            Action::Prepare(false)
        };
        add("play", "发起任务".into(), launch);
        add("history", "运行历史".into(), Action::Go(Page::History));
        if model.run.is_some() || !empty {
            add("activity", "运行现场".into(), Action::Go(Page::Run));
            add(
                "sliders-horizontal",
                "任务控制".into(),
                Action::Go(Page::Controls),
            );
        }
    }
    if model.page == Page::Chat
        && matches!(model.conversation.view, conversation::View::Messages)
        && let Some(chat) = &model.talk
        && recent.contains(&chat.id)
    {
        add(
            "history",
            "恢复会话…".into(),
            Action::Resume(chat.id.clone()),
        );
    }
    add("folder-open", "选择项目目录…".into(), Action::ChooseFolder);
    add("settings", "设置…".into(), Action::Settings);
    if empty {
        return found;
    }

    add("library-big", "工作流库".into(), Action::Go(Page::Library));
    add("workflow", "工作流编排".into(), Action::Go(Page::Studio));
    if let Some(draft) = &model.studio.draft
        && model.page == Page::Studio
    {
        for id in draft.ids() {
            add(
                "users-round",
                format!("角色 · {}  @{id}", draft.label(&id)),
                Action::Studio(Studio::Role(id)),
            );
        }
    }
    for (key, name) in model.library.choices() {
        add(
            "workflow",
            format!("工作流 · {name}"),
            Action::Select(key.to_owned()),
        );
    }
    for (id, title, _) in desktop.project_topics() {
        add(
            "activity",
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
        self.work.composer_menu.is_some()
            || self.model.conversation.model_picker.is_some()
            || self.prediction_form_open()
            || self.chat_info_open()
            || self.model.settings_open
            || (self.model.page == Page::Studio
                && (self.model.studio.overlay() || self.model.editing.open))
    }

    pub(super) fn sidebar_surface(&self) -> Surface {
        // The modal scrim is painted on the base GPUI surface, below native
        // views. Keep the rail under it while a sheet is open or closing.
        let covered = self.modal() || self.search.is_some() || self.shell.scrim_fraction > 0.;
        Surface::new("sidebar", SurfaceRole::Sidebar).when(covered || !self.palette.glass, |rail| {
            rail.material(Material::Solid)
        })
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
        if input.update(c, |state, c| state.marked_text_range(w, c).is_some()) {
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

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            self.finish_dismissal(window, cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_some() {
            self.close_menu(window, cx);
            return;
        }
        if !self.available() {
            return;
        }
        self.shell.previous_focus = window.focused(cx).map(|focus| focus.downgrade());
        self.shell.result = 0;
        self.shell.results_scroll = ScrollHandle::new();
        let state = cx.new(|c| {
            input::InputState::new(window, c).placeholder("搜索工作流、角色、主题、会话或页面")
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
                        if state.update(c, |input, c| input.marked_text_range(w, c).is_none())
                            && let Some((_, _, action)) = search_results(this, &query)
                                .into_iter()
                                .nth(this.shell.result)
                        {
                            this.activate_result(action, w, c);
                        }
                    }
                    _ => {}
                }
            },
        )
        .detach();
        window.focus(&state.focus_handle(cx), cx);
        self.search = Some(state);
        cx.notify();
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
        } else if self.work.composer_menu.is_some() {
            self.close_composer_menu(window, cx);
        } else if self.prediction_form_open() {
            self.close_prediction_form(window, cx);
        } else if self.search.is_some() {
            self.close_menu(window, cx);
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
            50.
        } else {
            52.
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
        let live = self.run_page() || m.page == Page::History;
        let (icon, title) = if m.page == Page::Studio {
            match &m.studio.draft {
                None => ("workflow", "新建工作流".to_owned()),
                Some(draft) if m.studio.view == View::Manuscript => {
                    ("file-pen-line", draft.name().to_owned())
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
        let chat = m.page == Page::Chat;
        let navigation_hint = if graph {
            format!("{} · 搜索与导航  ⌘K", self.board.summary())
        } else if chat && m.library.project().is_some() {
            format!("{title} · 搜索与导航  ⌘K")
        } else {
            "搜索与导航  ⌘K".to_owned()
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
            });
        let menu = action_row("workspace-menu")
            .role(Role::Button)
            .tab_index(0)
            .aria_label("搜索与导航")
            .aria_expanded(self.search.is_some())
            .aria_description(title.clone())
            .when(chat, |s| s.max_w(px(196.)))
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
            .child(glyph(if chat { "search" } else { icon }, 16., p.muted))
            .child(
                label(
                    title,
                    if chat { BODY } else { 14. },
                    if chat { p.muted } else { p.ink },
                )
                .font_weight(FontWeight::SEMIBOLD)
                .min_w_0()
                .truncate(),
            )
            .when(!chat, |s| s.child(glyph("chevron-down", 12., p.muted)))
            .on_click(cx.listener(|this, _, w, c| this.toggle_menu(w, c)));
        let mut right = row().min_w_0().justify_end().pr(px(16.)).gap_1();
        let left = if chat {
            right = right.child(menu);
            left.child(self.chat_header(cx))
        } else {
            left.child(menu)
        };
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
            if self.content_width(window) >= 900. || m.studio.can_undo() || m.studio.can_redo() {
                right = right.gap_2().child(edits);
            }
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
            right = right
                .flex_none()
                .gap_2()
                .child(self.board_tools(window, cx));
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

    fn activate_result(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        // Resuming can resend a turn. Opening a recent chat must never do so.
        if let Action::Resume(id) = action {
            if let Some(project) = self.model.library.project().map(ToOwned::to_owned) {
                self.close_menu(window, cx);
                self.confirm_resume(project, id, window, cx);
            }
        } else {
            self.dispatch(action, window, cx);
        }
    }

    fn panel_frame(&self, travel: Pixels) -> Div {
        let page = self.model.page;
        let panel = self.shell.panel.clone();
        // Measure the actual sheet, including any change in search results,
        // provider rows or the window's available height.
        // Clip Prism's native shadow host to the frame so clicks just outside
        // still reach the dismiss target behind it.
        col()
            .overflow_hidden()
            .on_children_prepainted(move |children, window, _| {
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
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.shell.results_scroll);
        let results = search_results(self, &query);
        if results.is_empty() {
            list = list.child(label("未找到匹配项", BODY, p.muted).p_3());
        }
        for (i, (icon, name, action)) in results.into_iter().enumerate() {
            let project = m.library.project().map(ToOwned::to_owned);
            let selected = i == self.shell.result;
            list = list.child(
                menu_option(row().id(("result", i)), p)
                    .aria_label(name.clone())
                    .aria_selected(selected)
                    .h(px(32.))
                    .gap_2()
                    .when(selected, |s| s.bg(p.selected))
                    .child(glyph(icon, 16., if selected { p.accent } else { p.muted }))
                    .child(label(name, BODY, p.ink).flex_1().min_w_0().truncate())
                    .when(selected, |s| {
                        s.child(glyph("corner-down-left", 14., p.accent))
                    })
                    .on_click(cx.listener(move |this, _, w, c| {
                        if this.model.library.project() == project.as_deref() {
                            this.activate_result(action.clone(), w, c);
                        }
                    })),
            );
        }
        let top = px(self.header_height(window) + 12.);
        let dismiss_scrim = cx.processor(|this, (), w, c| {
            if !w.has_active_prompt() {
                this.close_menu(w, c);
            }
        });
        let panel_width = px(430.);
        let panel = self
            .panel_frame(px(-5.))
            .mt(top)
            .w(panel_width)
            .max_w(viewport.width - px(32.))
            .child(
                named_sheet(p, "navigation")
                    // Use the actual sheet bounds in capture, before focus changes
                    // or native composition can consume the matching mouse-up.
                    .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, w, c| {
                        if event.button == MouseButton::Left {
                            w.prevent_default();
                            c.stop_propagation();
                            this.close_menu(w, c);
                        }
                    }))
                    .w_full()
                    .max_h(px(490.).min(viewport.height - top - px(20.)))
                    .p(px(10.))
                    .gap(px(8.))
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .flex_none()
                            .gap_2()
                            .capture_action(cx.listener(|this, _: &input::MoveUp, w, c| {
                                this.move_result(false, w, c)
                            }))
                            .capture_action(cx.listener(|this, _: &input::MoveDown, w, c| {
                                this.move_result(true, w, c)
                            }))
                            .child(div().flex_1().min_w_0().child(search_field(
                                state,
                                "搜索工作流、角色、主题、会话或页面",
                                p,
                            )))
                            .child(
                                icon_button("close-search", "x", p)
                                    .aria_label("关闭搜索")
                                    .on_click(cx.listener(|this, _, w, c| this.close_menu(w, c))),
                            ),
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
            // Keep the accessible target's center outside the sheet. Capture
            // on the sheet handles physical presses anywhere else on the scrim.
            .child(
                div()
                    .id("search-scrim")
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .w(((viewport.width - panel_width) / 2.).max(px(16.)))
                    .occlude()
                    .role(Role::Button)
                    .aria_label("点击遮罩关闭搜索")
                    .tab_stop(false)
                    .on_a11y_action(AccessibleAction::Click, move |_, w, c| {
                        dismiss_scrim((), w, c)
                    })
                    .on_click(cx.listener(|this, _, w, c| {
                        c.stop_propagation();
                        this.close_menu(w, c);
                    })),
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
        let available = self.demo_available();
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
                            if !available {
                                "请先完成当前操作，再进入演示。"
                            } else {
                                "只读浏览内置或所选组织的协作关系和规则，不启动模型或修改项目。"
                            },
                            CAPTION,
                            p.muted,
                        )),
                )
                .child(
                    col()
                        .gap_2()
                        .child(
                            button_enabled("enter-demo", "进入演示", p, true, available)
                                .on_click(cx.listener(|s, _, w, c| s.enter_demo(w, c))),
                        )
                        .child(
                            button_enabled("open-demo-yaml", "打开组织 YAML", p, false, available)
                                .on_click(cx.listener(|s, _, w, c| s.open_demo_yaml(w, c))),
                        ),
                ),
        );
        body = body.child(divider(p)).child(self.provider_controls(cx));
        let panel = self
            .panel_frame(px(8.))
            .w(px(528.))
            .max_w(window.viewport_size().width - px(32.))
            .child(
                named_sheet(p, "settings")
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
        } else if let Some(anchor) = self.work.composer_menu {
            Some((
                "附件与输入处理",
                self.composer_menu(anchor, cx).into_any_element(),
            ))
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
                // A native host includes a shadow margin, even for a square
                // rail. Bound it to the visible width during the slide.
                div()
                    .w(px(self.sidebar_width(window)))
                    .h_full()
                    .flex_none()
                    .overflow_hidden()
                    .child(rail.when(covered, |rail| {
                        rail.a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
                    }))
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
                        match self.model.page {
                            Page::Studio if self.in_design() => {
                                ("editor", self.model.studio.view as usize)
                            }
                            page => ("page", page as usize),
                        },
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
                .bg(p.overlay)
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
