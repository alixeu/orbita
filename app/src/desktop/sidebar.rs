mod mini;
pub(super) mod roster;
use super::{
    Action, Desktop, Page,
    ui::{
        BODY, CAPTION, Palette, action_row, avatar, button, col, glyph, icon_button, ink, label,
        menu_option,
        motion::{self, Entrance},
        palette, row,
    },
};
use crate::model::preferences::Preference;
use crate::{
    library::Library,
    model::conversation::{Command, View},
};
use gpui::{prelude::*, *};
use gpui_component::input::{InputEvent, InputState, Textarea, TextareaState};
use mini::Mini;
use prism_ui::Surface;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

pub(super) fn orbita_logo() -> AnyElement {
    static LOGO: LazyLock<Arc<RenderImage>> = LazyLock::new(|| {
        let pixels = crate::avatars::decode_bgra(include_bytes!("../../assets/icons/orbita.png"));
        Arc::new(RenderImage::new([image::Frame::new(pixels)]))
    });
    img(Arc::clone(&LOGO))
        .size(px(25.))
        .flex_none()
        .into_any_element()
}

#[derive(Clone)]
pub(super) struct Template {
    key: String,
    title: String,
    root: PathBuf,
}
impl Render for Template {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .rounded_lg()
            .px_3()
            .py_1()
            .bg(p.accent_fill)
            .text_color(p.on_accent)
            .child(self.title.clone())
    }
}
struct Preview {
    digest: String,
    faces: HashMap<String, usize>,
    mini: Mini,
}

struct Composer {
    target: PathBuf,
    template: Template,
    input: Entity<TextareaState>,
}

struct ChatActivity {
    ids: Vec<String>,
    last_message: Option<String>,
    times: Result<HashMap<String, i64>, String>,
    _load: Task<()>,
}

fn activity_age(at: i64, now: i64, compact: bool) -> Option<String> {
    let seconds = now.checked_sub(at)?;
    if at <= 0 || seconds < 0 {
        return None;
    }
    let (count, unit) = match seconds {
        0..60 => return Some("刚刚".into()),
        60..3600 => (seconds / 60, if compact { "分" } else { "分钟" }),
        3600..86400 => (seconds / 3600, if compact { "时" } else { "小时" }),
        _ => (seconds / 86400, "天"),
    };
    Some(format!("{count}{unit}前"))
}

struct ProjectHistory {
    project: PathBuf,
    run: Option<String>,
    topics: Topics,
}

enum Topics {
    // Dropping the previous project's load cancels its pending UI update.
    Loading { _task: Task<()> },
    Ready(Vec<orbita_app::engine::Summary>),
    Failed(String),
}

#[derive(Default)]
pub(super) struct Sidebar {
    template_scroll: ScrollHandle,
    list_scroll: ScrollHandle,
    filter: Option<Entity<InputState>>,
    picker: Option<Template>,
    folder_template: Option<Template>,
    target_focus: Vec<FocusHandle>,
    topic_origin: Option<WeakFocusHandle>,
    composer: Option<Composer>,
    history: Option<ProjectHistory>,
    activity: Option<ChatActivity>,
    mini: HashMap<String, Result<Preview, String>>,
    scope: Option<PathBuf>,
    project: Option<PathBuf>,
    filtering: bool,
}

impl Sidebar {
    pub(super) fn chat_age(&self, id: &str) -> Option<String> {
        let at = self.activity.as_ref()?.times.as_ref().ok()?.get(id)?;
        activity_age(*at, orbita::now(), false)
    }

    pub(super) fn sync_workflows(&mut self, library: &Library) {
        if self.scope.as_deref() != Some(library.root()) {
            *self = Self {
                scope: Some(library.root().to_owned()),
                ..Default::default()
            };
        }
        // Folder dialogs and restored sessions can bypass the project row.
        if self.project.as_deref() != library.project() {
            self.project = library.project().map(Path::to_owned);
            self.activity = None;
            self.history = None;
            self.filtering = false;
            self.filter = None;
            self.list_scroll.set_offset(Default::default());
        }
        let choices = library.choices();
        self.mini
            .retain(|key, _| choices.iter().any(|(id, _)| key.as_str() == *id));
        for (key, _) in choices {
            if library.active() == Some(key)
                && !matches!(self.mini.get(key), Some(Ok(preview))
                    if library.selected_preview_matches(&preview.digest, &preview.faces))
            {
                self.mini.remove(key);
            }
            self.mini.entry(key.to_owned()).or_insert_with(|| {
                library
                    .preview(key)
                    .map(|(digest, design)| Preview {
                        digest,
                        mini: Mini::project(&design),
                        faces: design.faces,
                    })
                    .map_err(|e| orbita::pi::sessions::display_text(&format!("{e:#}")))
            });
        }
    }
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
pub(super) fn project_label(path: &Path, projects: &[PathBuf]) -> String {
    let mut peers = projects
        .iter()
        .filter(|other| other.as_path() != path && other.file_name() == path.file_name())
        .collect::<Vec<_>>();
    let label = name(path);
    if peers.is_empty() {
        return label;
    }
    // Put the distinguishing folder first so truncation cannot hide it.
    for (level, parent) in path.ancestors().enumerate().skip(1) {
        peers.retain(|other| {
            other
                .ancestors()
                .nth(level)
                .is_some_and(|p| p.file_name() == parent.file_name())
        });
        if peers.is_empty() {
            let relative = path.strip_prefix(parent).unwrap_or(path);
            return format!(
                "{}/{}",
                name(parent).trim_end_matches('/'),
                relative.display()
            );
        }
    }
    path.display().to_string()
}

pub(super) fn masthead() -> Div {
    let paper = rgb(ink::PAPER);
    let black = rgb(ink::BLACK);
    let red = rgb(ink::RED);
    // Fixed display type keeps the cutouts within the 179px compact rail.
    row()
        .relative()
        .h(px(46.))
        .flex_none()
        .justify_center()
        .w(px(188.))
        .child(ink::ticket(red.into(), paper.into()))
        .children(
            [
                ("O", 36., 37., -3., paper, black),
                ("R", 30., 33., 2., black, paper),
                ("B", 31., 35., -2., paper, black),
                ("I", 17., 31., 4., red, paper),
                ("T", 29., 35., -3., black, paper),
                ("A", 33., 36., 1., paper, black),
            ]
            .into_iter()
            .map(|(letter, width, size, offset, fill, color)| {
                row()
                    .relative()
                    .top(px(offset))
                    .w(px(width))
                    .h(px(size + 2.))
                    .flex_none()
                    .justify_center()
                    .bg(fill)
                    .border_1()
                    .border_color(black)
                    .text_size(px(size))
                    .line_height(px(size))
                    .font_weight(FontWeight::BLACK)
                    .text_color(color)
                    .when(matches!(letter, "R" | "I" | "A"), |s| s.italic())
                    .child(letter)
            }),
        )
}

fn nav_ticket(active: bool, p: Palette) -> Div {
    let (face, shadow) = if active {
        (p.panel, p.ink)
    } else {
        (p.ink, p.panel)
    };
    ink::ticket(face, shadow).group_hover("control", |s| s.opacity(0.84))
}

fn index_band(row: Div, title: &'static str, count: usize, p: Palette) -> Div {
    row.flex_none()
        .min_h(px(34.))
        .relative()
        .bg(p.panel)
        .child(ink::print(move |w, o, width, h| {
            ink::polygon(
                w,
                o,
                p.ink,
                &[(0., h - 3.), (width, h - 1.), (width, h), (0., h)],
            );
            ink::polygon(w, o, p.ok, &[(0., 4.), (6., 3.), (0., h - 6.)]);
        }))
        .child(heading(title, p))
        .child(
            label(format!("{count:02}"), BODY, p.ok)
                .font_weight(FontWeight::BLACK)
                .italic()
                .ml_1()
                .min_w_0()
                .flex_1()
                .truncate(),
        )
}

fn heading(title: impl Into<SharedString>, p: Palette) -> Div {
    label(title, CAPTION, p.muted)
        .font_weight(FontWeight::SEMIBOLD)
        .when(p.experimental, |s| {
            s.pl(px(8.))
                .text_size(rems(1.08))
                .line_height(rems(1.45))
                .text_color(p.ink)
                .font_weight(FontWeight::BLACK)
        })
}

fn section(title: impl Into<SharedString>, p: Palette) -> Div {
    heading(title, p)
        .mt(px(10.))
        .when(!p.experimental, |s| s.px(px(10.)))
        .truncate()
        .flex_none()
}

fn mark_attention(row: Stateful<Div>, title: &str, p: Palette) -> Stateful<Div> {
    row.aria_label(format!("{title} · 需关注"))
        .child(div().size(px(7.)).flex_none().rounded_full().bg(p.warn))
}

fn item(id: String, text: String, icon: Option<&str>, active: bool, p: Palette) -> Stateful<Div> {
    menu_option(action_row(id), p)
        .aria_label(text.clone())
        .tooltip({
            let text = text.clone();
            move |w, c| gpui_component::tooltip::Tooltip::new(text.clone()).build(w, c)
        })
        .aria_selected(active)
        .gap_2()
        .when(p.experimental && active, |s| {
            s.relative().rounded(px(0.)).child(
                div()
                    .absolute()
                    .left_0()
                    .w(px(3.))
                    .h(px(18.))
                    .bg(p.accent_fill),
            )
        })
        .when_some(icon, |el, icon| {
            let tint = match (p.experimental, active) {
                (true, true) => p.ink,
                (false, true) => p.accent,
                _ => p.muted,
            };
            el.child(glyph(icon, 14., tint))
        })
        .when(active, |s| s.bg(p.selected).font_weight(FontWeight::MEDIUM))
        .child(label(text, BODY, p.ink).min_w_0().flex_1().truncate())
}
impl Desktop {
    pub(super) fn chat_row_title(&self, id: &str) -> String {
        if let Some(title) = self.model.library.chat_title(id) {
            title.to_owned()
        } else if uuid::Uuid::parse_str(id).is_ok() {
            format!("会话 · {}", id.chars().take(6).collect::<String>())
        } else {
            id.to_owned()
        }
    }

    pub(super) fn return_to_messages(&mut self, w: &mut Window, c: &mut Context<Self>) {
        if let Some(chat) = &self.model.talk {
            self.dispatch(Action::Conversation(Command::Open(chat.id.clone())), w, c);
            return;
        }
        self.flush_inputs(c);
        if !matches!(self.model.conversation.view, View::Messages)
            && let Err(error) = self.model.perform(Action::Conversation(Command::Back))
        {
            self.error(error, w, c);
            return;
        }
        self.perform(Action::Go(Page::Chat), w, c);
    }

    pub(super) fn confirm_resume(
        &self,
        project: PathBuf,
        id: String,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let detail = format!(
            "会话：{}\n会话 ID：{id}\n项目：{}\n\nPi 可能重新执行中断的请求，当前草稿会保留。",
            self.chat_row_title(&id),
            project.display()
        );
        let choice = w.prompt(
            PromptLevel::Warning,
            "恢复会话？",
            Some(&detail),
            &["取消", "确认恢复"],
            c,
        );
        c.spawn_in(w, async move |weak, c| {
            if matches!(choice.await, Ok(1)) {
                let _ = weak.update_in(c, |this, w, c| {
                    if this.model.library.project() != Some(project.as_path())
                        || !this.model.library.recent().contains(&id)
                    {
                        return this.error(anyhow::anyhow!("项目或会话已更改，请重新选择。"), w, c);
                    }
                    this.dispatch(Action::Resume(id), w, c);
                });
            }
        })
        .detach();
    }

    pub(super) fn sidebar_width(&self, window: &Window) -> f32 {
        (Self::rail_width(window) * self.shell.sidebar_fraction).round()
    }

    fn rail_width(window: &Window) -> f32 {
        if window.viewport_size().width < px(1120.) {
            200.
        } else {
            238.
        }
    }

    pub(super) fn content_width(&self, window: &Window) -> f32 {
        f32::from(window.viewport_size().width) - self.sidebar_width(window)
    }

    pub(super) fn sidebar_open(&self) -> bool {
        if self.palette.experimental {
            self.model.preference(Preference::ExperimentalRail) == 1
        } else {
            !self.model.library.sidebar_hidden()
        }
    }

    pub(super) fn toggle_sidebar(&mut self, w: &mut Window, c: &mut Context<Self>) {
        if self.palette.experimental {
            if let Err(e) = self.model.set_preference(
                Preference::ExperimentalRail,
                usize::from(!self.sidebar_open()),
            ) {
                self.error(e, w, c);
                return;
            }
        } else if let Err(e) = self.model.library.toggle_sidebar() {
            self.error(e, w, c);
            return;
        }
        if !self.sidebar_open() && self.sidebar_input_focused(w, c) {
            w.focus(&self.focus, c);
        }
        c.notify();
    }

    pub(super) fn sidebar_toggle(&self, c: &Context<Self>) -> Stateful<Div> {
        let name = if self.palette.experimental {
            "项目与历史"
        } else if !self.sidebar_open() {
            "显示侧边栏"
        } else {
            "隐藏侧边栏"
        };
        let activate = c.processor(|this, (), w, c| {
            if !w.has_active_prompt() && !this.modal() && this.search.is_none() {
                this.toggle_sidebar(w, c);
            }
        });
        icon_button("side-toggle", "panel-left", self.palette)
            .aria_label(name)
            .aria_expanded(self.sidebar_open())
            .when(self.palette.experimental, |s| {
                s.w_auto()
                    .px_2()
                    .gap_1()
                    .when(self.sidebar_open(), |s| s.bg(self.palette.selected))
                    .child(label("项目", BODY, self.palette.ink).font_weight(FontWeight::BOLD))
            })
            .on_a11y_action(AccessibleAction::Click, move |_, w, c| activate((), w, c))
            .tooltip(move |w, c| gpui_component::tooltip::Tooltip::new(name).build(w, c))
            .on_click(c.listener(|this, _, w, c| this.toggle_sidebar(w, c)))
    }

    pub(super) fn sidebar_input_focused(&self, w: &Window, c: &App) -> bool {
        self.sidebar
            .filter
            .as_ref()
            .is_some_and(|field| field.focus_handle(c).is_focused(w))
            || self
                .sidebar
                .composer
                .as_ref()
                .is_some_and(|topic| topic.input.focus_handle(c).is_focused(w))
    }

    fn protect_topic(&self, w: &mut Window, c: &mut Context<Self>) -> bool {
        if let Some(topic) = &self.sidebar.composer
            && !topic.input.read(c).value().is_empty()
        {
            w.focus(&topic.input.focus_handle(c), c);
            drop(w.prompt(
                PromptLevel::Warning,
                "新主题尚未提交",
                Some("请先继续创建，或取消当前输入。"),
                &["好"],
                c,
            ));
            return true;
        }
        false
    }

    fn cancel_topic(&mut self, w: &mut Window, c: &mut Context<Self>) {
        self.sidebar.picker = None;
        self.sidebar.composer = None;
        let origin = self
            .sidebar
            .topic_origin
            .take()
            .and_then(|focus| focus.upgrade())
            .filter(|focus| focus.is_rendered(w));
        w.focus(origin.as_ref().unwrap_or(&self.focus), c);
        c.notify();
    }

    pub(super) fn take_folder_template(&mut self) -> Option<Template> {
        self.sidebar.folder_template.take()
    }

    pub(super) fn continue_folder_template(
        &mut self,
        template: Template,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        if self.sidebar.composer.is_some() || self.sidebar.picker.is_some() {
            self.protect_topic(w, c);
            return;
        }
        if template.root != self.model.library.root()
            || self.model.library.path_for(&template.key).is_err()
        {
            self.error(anyhow::anyhow!("模板已更改，请重新选择。"), w, c);
            return;
        }
        let projects = self.model.library.projects();
        match projects.as_slice() {
            [target] => self.compose_topic(template, target.clone(), w, c),
            [] => self.error(
                anyhow::anyhow!("项目目录未添加到项目列表，请重新选择。"),
                w,
                c,
            ),
            _ => {
                self.sidebar.topic_origin = w.focused(c).map(|focus| focus.downgrade());
                self.sidebar.picker = Some(template);
                self.sidebar
                    .list_scroll
                    .scroll_to_top_of_item(self.model.background.len());
                self.sidebar
                    .target_focus
                    .resize_with(projects.len(), || c.focus_handle());
                if let Some(focus) = self.sidebar.target_focus.first() {
                    w.focus(focus, c);
                }
                c.notify();
            }
        }
    }

    fn compose_topic(
        &mut self,
        template: Template,
        target: PathBuf,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        if self.protect_topic(w, c) {
            return;
        }
        if template.root != self.model.library.root()
            || !self.model.library.projects().contains(&target)
            || self.model.library.path_for(&template.key).is_err()
        {
            self.error(anyhow::anyhow!("模板或项目已更改，请重新选择。"), w, c);
            return;
        }
        let input = c.new(|c| {
            TextareaState::new(w, c)
                .auto_grow(2, 5)
                .soft_wrap(true)
                .placeholder("输入新主题")
        });
        if self.sidebar.picker.is_none() {
            self.sidebar.topic_origin = w.focused(c).map(|focus| focus.downgrade());
        }
        w.focus(&input.focus_handle(c), c);
        self.sidebar.picker = None;
        self.sidebar.composer = Some(Composer {
            target,
            template,
            input,
        });
        c.notify();
    }
    fn submit_topic(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let Some(topic) = &self.sidebar.composer else {
            return;
        };
        if topic
            .input
            .update(c, |i, c| i.marked_text_range(w, c).is_some())
        {
            return;
        }
        let brief = topic.input.read(c).value();
        let target = topic.target.clone();
        let key = topic.template.key.clone();
        self.flush_inputs(c);
        let previous = self.model.library.project().map(Path::to_owned);
        let prepared = self.model.prepare_topic(target, &key, &brief);
        self.reset_project_views(previous.as_deref());
        if let Err(e) = prepared {
            self.error(e, w, c);
            return;
        }
        self.sidebar.composer = None;
        self.sidebar.filter = None;
        self.perform(Action::Preflight, w, c);
    }
    pub(super) fn sidebar_history(&mut self, only: bool, w: &mut Window, c: &mut Context<Self>) {
        // Go schedules the first page immediately, so set its filter before dispatch.
        let previous = self.model.tracking.attention_only;
        if self.model.busy().is_none() {
            self.model.tracking.attention_only = only;
        }
        self.dispatch(Action::Go(Page::History), w, c);
        if self.model.page != Page::History {
            self.model.tracking.attention_only = previous;
        }
    }

    fn load_chat_activity(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let library = &self.model.library;
        let Some(project) = library
            .project()
            .filter(|path| self.session_index_open() || !library.folded(path))
        else {
            self.sidebar.activity = None;
            return;
        };
        let ids = library.recent();
        if ids.is_empty() {
            self.sidebar.activity = None;
            return;
        }
        let last_message = self
            .model
            .talk
            .as_ref()
            .and_then(|chat| chat.messages.last())
            .and_then(|message| message.message_id.as_deref());
        if self.sidebar.activity.as_ref().is_some_and(|activity| {
            activity.ids == ids && activity.last_message.as_deref() == last_message
        }) {
            return;
        }
        let path = project.to_owned();
        let requested = ids.to_owned();
        let load = c.spawn_in(w, async move |weak, cx| {
            let result = cx
                .background_spawn(async move {
                    orbita_app::engine::sessions::latest_messages(&path, &requested)
                })
                .await;
            let refresh = result.as_ref().is_ok_and(|times| !times.is_empty());
            let _ = weak.update_in(cx, |this, _, cx| {
                if this.sidebar.project.as_deref() != this.model.library.project() {
                    return;
                }
                if let Some(activity) = &mut this.sidebar.activity {
                    activity.times =
                        result.map_err(|e| orbita::pi::sessions::display_text(&format!("{e:#}")));
                    cx.notify();
                }
            });
            // The sidebar owns this task. Closing it or changing projects drops
            // the timer. Only repaint the relative labels, never poll the store.
            if refresh {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(60))
                        .await;
                    if weak.update_in(cx, |_, _, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }
        });
        self.sidebar.activity = Some(ChatActivity {
            ids: ids.to_owned(),
            last_message: last_message.map(str::to_owned),
            times: Ok(HashMap::new()),
            _load: load,
        });
    }

    fn sidebar_projects(&mut self, w: &mut Window, c: &mut Context<Self>) {
        let Some(project) = self
            .model
            .library
            .project()
            .filter(|_| self.model.library.project_root.is_some())
        else {
            self.sidebar.history = None;
            return;
        };
        let run = self.model.run.as_ref().map(|r| r.id.as_str());
        if self
            .sidebar
            .history
            .as_ref()
            .is_some_and(|history| history.project == project && history.run.as_deref() == run)
        {
            return;
        }
        if !self.sidebar_open() && self.search.is_none() {
            self.sidebar.history = None;
            return;
        }
        let path = project.to_owned();
        let task = c.background_spawn(async move {
            if path.canonicalize().ok().as_ref() != Some(&path) {
                anyhow::bail!("项目目录已更改。")
            }
            orbita_app::engine::timeline::history_page(&path, None)
        });
        let load = c.spawn_in(w, async move |weak, c| {
            let result = task.await;
            let _ = weak.update_in(c, |this, _, c| {
                let Some(history) = this.sidebar.history.as_mut() else {
                    return;
                };
                if this.model.library.project() != Some(&history.project) {
                    return;
                }
                history.topics = match result {
                    Ok(page) => Topics::Ready(page.tasks),
                    Err(error) => {
                        Topics::Failed(orbita::pi::sessions::display_text(&format!("{error:#}")))
                    }
                };
                c.notify();
            });
        });
        self.sidebar.history = Some(ProjectHistory {
            project: project.to_owned(),
            run: run.map(str::to_owned),
            topics: Topics::Loading { _task: load },
        });
    }
    pub(super) fn sidebar(&mut self, w: &mut Window, c: &mut Context<Self>) -> Option<Surface> {
        let p = self.palette;
        self.sidebar_projects(w, c);
        let width = self.sidebar_width(w);
        if width > 0. || self.session_index_open() {
            self.load_chat_activity(w, c);
        } else {
            self.sidebar.activity = None;
        }
        if width == 0. {
            return None;
        }
        let search = self.sidebar.filter.get_or_insert_with(|| {
            let field = c.new(|cx| {
                InputState::new(w, cx)
                    .placeholder("搜索项目、工作流与会话")
                    .clean_on_escape()
            });
            c.subscribe(&field, |this, _, event: &InputEvent, c| {
                if matches!(event, InputEvent::Change) {
                    this.sidebar.list_scroll.set_offset(Default::default());
                    this.sidebar.template_scroll.set_offset(Default::default());
                    c.notify()
                }
            })
            .detach();
            field
        });
        let query = search.read(c).value().trim().to_lowercase();
        let filter_focus = search.focus_handle(c);
        let search = super::shell::search_field(search, "搜索项目、工作流与会话", p);
        let matches = |s: &str| query.is_empty() || s.to_lowercase().contains(&query);
        let selected_page = (!self.model.settings_open).then_some(self.model.page);
        let close_filter = p.experimental && self.sidebar.filtering;
        let search_toggle = || {
            let filter_focus = filter_focus.clone();
            let hint = if close_filter {
                "关闭侧边栏搜索"
            } else {
                "搜索侧边栏"
            };
            icon_button("side-search", if close_filter { "x" } else { "search" }, p)
                .aria_label(hint)
                .aria_expanded(self.sidebar.filtering)
                .tooltip(move |w, c| gpui_component::tooltip::Tooltip::new(hint).build(w, c))
                .on_click(c.listener(move |this, _, w, c| {
                    this.sidebar.filtering = !this.sidebar.filtering;
                    if this.sidebar.filtering {
                        w.focus(&filter_focus, c);
                    } else {
                        this.sidebar.filter = None;
                        this.sidebar.list_scroll.set_offset(Default::default());
                        this.sidebar.template_scroll.set_offset(Default::default());
                        w.focus(&this.focus, c);
                    }
                    c.notify();
                }))
        };
        let activity_color = p.ok;
        let nav = |id: &'static str,
                   icon: &str,
                   title: &'static str,
                   active: bool,
                   shortcut: &'static str| {
            let text = if p.experimental && !active {
                p.panel
            } else {
                p.ink
            };
            menu_option(action_row(id), p)
                .aria_label(title)
                .aria_selected(active)
                .gap(px(9.))
                .h(px(32.))
                .when(p.experimental, |s| {
                    s.relative()
                        .rounded(px(0.))
                        .gap(px(5.))
                        .px(px(11.))
                        .font_weight(FontWeight::BLACK)
                        .child(nav_ticket(active, p))
                })
                .when(active && !p.experimental, |s| {
                    s.bg(p.selected).font_weight(FontWeight::SEMIBOLD)
                })
                .child(glyph(
                    icon,
                    16.,
                    if active && !p.experimental {
                        p.accent
                    } else {
                        text
                    },
                ))
                .child(label(title, BODY, text))
                .child(div().flex_1())
                .child(label(
                    shortcut,
                    CAPTION,
                    if p.experimental { text } else { p.muted },
                ))
        };
        let mut rail = self
            .sidebar_surface()
            .role(Role::Navigation)
            .aria_label("侧边栏")
            .radius(0.)
            .outline(false)
            // Slide the whole rail. Its editors, scroll view and previews keep
            // their full layout width while the workspace grows beside them.
            .w(px(Self::rail_width(w)))
            .ml(px(width - Self::rail_width(w)))
            .h_full()
            .min_h_0()
            .flex_none()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(p.line)
            .px(px(10.))
            .pb(px(10.))
            .when(p.experimental, |s| {
                s.relative()
                    .px(px(6.))
                    .border_color(p.panel)
                    .child(div().absolute().inset_0().bg(p.panel))
            })
            .child(
                self.title_region("rail-title", self.header_height(w), c)
                    .pl(px(if w.is_fullscreen() { 2. } else { 80. }))
                    .justify_end()
                    .when(p.experimental, |s| {
                        s.bg(p.panel)
                            .mx(px(-6.))
                            .pr(px(8.))
                            .border_b_2()
                            .border_color(p.ink)
                            .child(heading("项目与历史", p).min_w_0().truncate())
                    })
                    .when(width >= 116. && !p.experimental, |s| {
                        s.when(w.is_fullscreen() || width == Self::rail_width(w), |s| {
                            s.child(orbita_logo())
                        })
                        .child(div().flex_1())
                        .child(self.sidebar_toggle(c))
                    }),
            )
            .when(self.sidebar.filtering, |rail| {
                rail.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex_none()
                        .mb(px(6.))
                        .when(close_filter, |s| {
                            s.flex()
                                .items_center()
                                .mt_1()
                                .border_b_2()
                                .border_color(p.ok)
                        })
                        .child(search.when(close_filter, |s| s.flex_1().min_w_0()))
                        .when(close_filter, |s| s.child(search_toggle())),
                )
            })
            .child(
                nav(
                    "side-new",
                    "square-pen",
                    "新建会话",
                    selected_page == Some(Page::Chat)
                        && self.model.talk.is_none()
                        && matches!(self.model.conversation.view, View::Messages | View::Status),
                    "⌘N",
                )
                .when(!p.experimental, |s| s.border_1().border_color(p.line))
                .when(p.experimental, |s| s.mt(px(6.)))
                .h(px(36.))
                .on_click(Desktop::on_click(c, Action::NewChat)),
            );
        let settings = nav(
            "side-settings",
            "settings",
            "设置",
            self.model.settings_open,
            "⌘,",
        )
        .on_click(c.listener(|this, _, w, c| this.toggle_settings(w, c)));
        let projects = self.model.library.projects();
        if let Some(topic) = &self.sidebar.composer {
            let input = topic.input.clone();
            let composer = col()
                .flex_none()
                .mt_2()
                .gap(px(6.))
                .p(px(8.))
                .bg(p.well)
                .rounded(px(if p.experimental { 0. } else { 10. }))
                .when(p.experimental, |s| {
                    s.border_l_2().border_color(p.accent_fill)
                })
                .child(
                    label(topic.template.title.clone(), BODY, p.ink)
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate(),
                )
                .child(
                    label(project_label(&topic.target, &projects), CAPTION, p.muted)
                        .truncate()
                        .id("side-topic-project")
                        .tooltip({
                            let path = topic.target.display().to_string();
                            move |w, c| {
                                gpui_component::tooltip::Tooltip::new(path.clone()).build(w, c)
                            }
                        }),
                )
                .child(
                    div()
                        .capture_action(c.listener(
                            |this, action: &gpui_component::input::Enter, w, c| {
                                if !action.secondary && !w.modifiers().shift {
                                    c.stop_propagation();
                                    this.submit_topic(w, c);
                                }
                            },
                        ))
                        .capture_action(c.listener(
                            |this, _: &gpui_component::input::Escape, w, c| {
                                c.stop_propagation();
                                if let Some(topic) = &this.sidebar.composer
                                    && topic
                                        .input
                                        .update(c, |i, c| i.marked_text_range(w, c).is_none())
                                {
                                    this.cancel_topic(w, c);
                                }
                            },
                        ))
                        .capture_key_down(c.listener(|this, event: &KeyDownEvent, w, c| {
                            if !matches!(event.keystroke.key.as_str(), "enter" | "escape") {
                                return;
                            }
                            if let Some(topic) = &this.sidebar.composer
                                && topic
                                    .input
                                    .update(c, |i, c| i.marked_text_range(w, c).is_some())
                            {
                                c.stop_propagation();
                                return;
                            }
                            match event.keystroke.key.as_str() {
                                "escape" => {
                                    this.cancel_topic(w, c);
                                }
                                "enter" if event.keystroke.modifiers.shift => {
                                    if let Some(topic) = &this.sidebar.composer {
                                        topic.input.update(c, |i, c| i.insert("\n", w, c));
                                    }
                                }
                                "enter" => this.submit_topic(w, c),
                                _ => return,
                            }
                            c.stop_propagation();
                        }))
                        .child(super::input::standalone(
                            Textarea::new(&input).aria_label("新主题").w_full(),
                            p,
                        )),
                )
                .child(
                    row()
                        .gap_1()
                        .justify_end()
                        .child(
                            button("side-cancel", "取消", p, false)
                                .on_click(c.listener(|this, _, w, c| this.cancel_topic(w, c))),
                        )
                        .child(
                            button("side-submit", "继续", p, true)
                                .on_click(c.listener(|this, _, w, c| this.submit_topic(w, c))),
                        ),
                );
            rail = rail.child(motion::enter(
                composer,
                ("side-topic", input.entity_id()),
                Entrance::Panel,
            ));
        }
        rail = rail.child(self.sidebar_templates(&query, c));
        let mut list = col()
            .id("side-list")
            .w_full()
            .min_w_0()
            .track_scroll(&self.sidebar.list_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1();
        let foreground_stop = self.model.stop_target();
        for (index, entry) in self.model.background.iter().enumerate() {
            let target = entry.target.clone();
            let name = project_label(&target.repo, &projects);
            let mut heading = row()
                .gap_1()
                .child(label(name, 12., p.ink).flex_1().min_w_0().truncate());
            if entry.stoppable() && foreground_stop.as_ref() != Some(&entry.target) {
                heading = heading.child(button(format!("background-stop-{index}"), "全部停止", p, false)
                    .on_click(c.listener(move |_, _, w, c| {
                        let target = target.clone();
                        let detail = format!("项目 {}\n运行 {}\n将停止此运行的所有角色、任务和异步作业。已有消息和成果会保留，停止后无法继续此运行。", target.repo.display(), target.id);
                        let choice = w.prompt(PromptLevel::Warning, "停止此后台运行？", Some(&detail), &["取消", "全部停止"], c);
                        c.spawn_in(w, async move |weak, cx| {
                            if matches!(choice.await, Ok(1)) {
                                let _ = weak.update_in(cx, |this, w, c| match this.model.stop_background(target) {
                                    Ok(()) => c.notify(),
                                    Err(error) => this.error(error, w, c),
                                });
                            }
                        }).detach();
                    })));
            } else if !entry.active() && foreground_stop.as_ref() != Some(&entry.target) {
                heading = heading.child(
                    icon_button(format!("background-dismiss-{index}"), "x", p)
                        .aria_label("关闭后台运行通知")
                        .on_click(c.listener(move |this, _, _, c| {
                            this.model
                                .background
                                .retain(|b| b.active() || b.target != target);
                            c.notify();
                        })),
                );
            }
            list = list.child(
                col()
                    .flex_none()
                    .p(px(8.))
                    .gap_1()
                    .rounded(px(10.))
                    .bg(p.well.opacity(0.58))
                    .when(p.experimental, |s| s.bg(p.panel).rounded(px(0.)))
                    .child(heading)
                    .child(label(entry.title.clone(), BODY, p.ink).truncate())
                    .child(
                        label(
                            orbita::pi::sessions::display_text(&entry.status),
                            CAPTION,
                            if entry.active() && p.experimental {
                                activity_color
                            } else if entry.active() {
                                p.accent
                            } else {
                                p.muted
                            },
                        )
                        .w_full(),
                    ),
            );
        }
        if let Some(template) = self.sidebar.picker.clone() {
            list = list.child(
                row()
                    .flex_none()
                    .pl(px(10.))
                    .when(p.experimental, |s| s.bg(p.panel))
                    .child(label("选择目标项目", BODY, p.accent).flex_1())
                    .child(
                        icon_button("side-close", "x", p)
                            .aria_label("关闭项目选择")
                            .on_click(c.listener(|this, _, w, c| this.cancel_topic(w, c))),
                    ),
            );
            self.sidebar
                .target_focus
                .resize_with(projects.len(), || c.focus_handle());
            for (i, path) in projects.iter().enumerate() {
                let path = path.clone();
                let template = template.clone();
                let keyboard_target = path.clone();
                let keyboard_template = template.clone();
                list = list.child(
                    item(
                        format!("side-target-{i}"),
                        project_label(&path, &projects),
                        Some("folder-open"),
                        false,
                        p,
                    )
                    .when(p.experimental, |s| s.bg(p.panel).rounded(px(0.)))
                    .track_focus(&self.sidebar.target_focus[i])
                    .on_key_down(c.listener(move |this, event: &KeyDownEvent, w, c| {
                        let targets = &this.sidebar.target_focus;
                        match event.keystroke.key.as_str() {
                            "enter" | "space" => this.compose_topic(
                                keyboard_template.clone(),
                                keyboard_target.clone(),
                                w,
                                c,
                            ),
                            "up" | "down" => {
                                let next = if event.keystroke.key == "up" {
                                    i.saturating_sub(1)
                                } else {
                                    (i + 1).min(targets.len() - 1)
                                };
                                w.focus(&targets[next], c);
                                this.sidebar
                                    .list_scroll
                                    .scroll_to_item(this.model.background.len() + 1 + next);
                                c.notify();
                            }
                            "escape" => this.cancel_topic(w, c),
                            _ => return,
                        }
                        c.stop_propagation();
                    }))
                    .on_click(c.listener(move |this, _, w, c| {
                        this.compose_topic(template.clone(), path.clone(), w, c)
                    })),
                );
            }
        }
        list = list.child(
            row()
                .when(p.experimental, |s| index_band(s, "项目", projects.len(), p))
                .when(!p.experimental, |s| {
                    s.flex_none().pl(px(10.)).child(heading("项目", p).flex_1())
                })
                .mt(px(8.))
                .when(!close_filter, |s| s.child(search_toggle()))
                .child(
                    icon_button("side-library", "library-big", p)
                        .aria_label("协作库")
                        .aria_selected(
                            selected_page == Some(Page::Library)
                                && (!p.experimental
                                    || self.collection.tab != super::collection::Tab::Workflows),
                        )
                        .tooltip(|w, c| gpui_component::tooltip::Tooltip::new("协作库").build(w, c))
                        .on_click(Desktop::on_click(c, Action::Collection)),
                )
                .child(
                    icon_button("side-open", "folder-plus", p)
                        .aria_label("打开项目")
                        .tooltip(|w, c| {
                            gpui_component::tooltip::Tooltip::new("打开项目").build(w, c)
                        })
                        .on_click(c.listener(|this, _, w, c| {
                            if !this.protect_topic(w, c) {
                                this.dispatch(Action::ChooseFolder, w, c)
                            }
                        })),
                ),
        );
        let current = self.model.library.project().map(Path::to_owned);
        for (i, path) in projects.iter().enumerate() {
            let active = current.as_ref() == Some(path);
            if !active && !matches(&path.to_string_lossy()) {
                continue;
            }
            let folded = self.model.library.folded(path);
            let target = path.clone();
            let open = path.clone();
            let fold = path.clone();
            let title = project_label(path, &projects);
            list = list.child(
                row()
                    .id(("side-drop", i))
                    .flex_none()
                    .rounded_md()
                    .when(p.experimental, |s| {
                        s.rounded(px(0.)).bg(p.panel).when(active, |s| {
                            s.relative().flex_wrap().justify_end().child(ink::print(
                                move |w, o, width, h| {
                                    ink::polygon(
                                        w,
                                        o,
                                        p.accent_fill,
                                        &[
                                            (0., 0.),
                                            (width, 2.),
                                            (width - 14., h - 33.),
                                            (30., h - 28.),
                                            (0., h),
                                        ],
                                    );
                                },
                            ))
                        })
                    })
                    .drag_over::<Template>(move |s, _, _, _| s.bg(p.selected))
                    .on_drop(c.listener(move |this, template: &Template, w, c| {
                        this.compose_topic(template.clone(), target.clone(), w, c)
                    }))
                    .child(
                        icon_button(
                            format!("side-folder-{i}"),
                            if active && !folded {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            },
                            p,
                        )
                        .aria_label(format!("展开或折叠 {title}"))
                        .aria_expanded(active && !folded)
                        .on_click(c.listener(move |this, _, w, c| {
                            if !active {
                                this.open_sidebar_project(fold.clone(), w, c);
                                return;
                            }
                            if let Err(e) = this.model.library.fold_project(&fold, !folded) {
                                this.error(e, w, c);
                            }
                            c.notify();
                        })),
                    )
                    .child(
                        (if p.experimental {
                            roster::project(i, title, active, p)
                        } else {
                            item(
                                format!("side-project-{i}"),
                                title,
                                Some(if active && !folded {
                                    "folder-open"
                                } else {
                                    "folder"
                                }),
                                active,
                                p,
                            )
                            .w_auto()
                            .flex_1()
                            .px_1()
                            .when(active, |s| {
                                s.bg(transparent_black()).font_weight(FontWeight::SEMIBOLD)
                            })
                        })
                        .on_click(c.listener(move |this, _, w, c| {
                            this.open_sidebar_project(open.clone(), w, c)
                        })),
                    )
                    .when(active, |el| {
                        el.child(
                            icon_button("side-history", "history", p)
                                .when(p.experimental, |s| {
                                    s.w_auto().gap_1().px_1().child(
                                        label("运行历史", CAPTION, activity_color)
                                            .font_weight(FontWeight::BOLD),
                                    )
                                })
                                .aria_label("运行历史")
                                .aria_selected(
                                    !self.model.settings_open
                                        && self.model.page == Page::History
                                        && !self.model.tracking.attention_only,
                                )
                                .tooltip(|w, c| {
                                    gpui_component::tooltip::Tooltip::new("运行历史").build(w, c)
                                })
                                .on_click(
                                    c.listener(|this, _, w, c| this.sidebar_history(false, w, c)),
                                ),
                        )
                        .child(
                            icon_button("side-pending", "inbox", p)
                                .aria_label("待处理")
                                .aria_selected(
                                    !self.model.settings_open
                                        && self.model.page == Page::History
                                        && self.model.tracking.attention_only,
                                )
                                .tooltip(|w, c| {
                                    gpui_component::tooltip::Tooltip::new("待处理").build(w, c)
                                })
                                .on_click(
                                    c.listener(|this, _, w, c| this.sidebar_history(true, w, c)),
                                ),
                        )
                        .child(
                            icon_button("side-chat-new", "plus", p)
                                .aria_label("新建会话")
                                .tooltip(|w, c| {
                                    gpui_component::tooltip::Tooltip::new("新建会话").build(w, c)
                                })
                                .on_click(Desktop::on_click(c, Action::NewChat)),
                        )
                    }),
            );
            if !active || folded {
                continue;
            }
            let mut children = self.project_workflows(path, &query, c);
            match self.sidebar.history.as_ref().map(|h| &h.topics) {
                Some(Topics::Loading { .. }) => {
                    children = children.child(label("读取主题…", CAPTION, p.muted).px_2().py_1());
                }
                Some(Topics::Failed(error)) => {
                    let message = error.clone();
                    children = children.child(
                        menu_option(action_row("side-retry"), p)
                            .aria_label("重试加载主题")
                            .tooltip(move |w, c| {
                                gpui_component::tooltip::Tooltip::new(message.clone()).build(w, c)
                            })
                            .child(label("重试加载主题", BODY, p.ink))
                            .on_click(c.listener(|this, _, _, c| {
                                this.sidebar.history = None;
                                c.notify();
                            })),
                    );
                }
                _ => {}
            }
            let now = orbita::now();
            let activity = self.sidebar.activity.as_ref().map(|a| &a.times);
            if let Some(Err(error)) = activity {
                let message = error.clone();
                children = children.child(
                    menu_option(action_row("side-chat-retry"), p)
                        .child(label("重试读取会话时间", CAPTION, p.muted))
                        .tooltip(move |w, c| {
                            gpui_component::tooltip::Tooltip::new(message.clone()).build(w, c)
                        })
                        .on_click(c.listener(|this, _, _, c| {
                            this.sidebar.activity = None;
                            c.notify();
                        })),
                );
            }
            let mut first_chat = true;
            for (j, id) in self.model.library.recent().iter().enumerate() {
                let title = self.chat_row_title(id);
                if !matches(&title) {
                    continue;
                }
                if first_chat {
                    children = children.child(if p.experimental {
                        index_band(row(), "会话", self.model.library.recent().len(), p)
                    } else {
                        section("会话", p)
                            .border_t_1()
                            .border_color(p.line)
                            .pt(px(8.))
                    });
                    first_chat = false;
                }
                let current_chat = self.model.talk.as_ref().is_some_and(|t| &t.id == id);
                let selected = current_chat && selected_page == Some(Page::Chat);
                let sending = current_chat && self.model.chat_submission().is_some();
                let pending = current_chat && !self.model.pending(Page::Chat).is_empty();
                let age = activity
                    .and_then(|times| times.as_ref().ok())
                    .and_then(|times| times.get(id))
                    .filter(|_| !sending && !pending)
                    .and_then(|at| activity_age(*at, now, width < 220.));
                let project = path.clone();
                let id = id.clone();
                let info_project = project.clone();
                let info_id = id.clone();
                children = children.child(
                    row()
                        .w_full()
                        .flex_none()
                        .group("side-chat")
                        .rounded(px(super::ui::CONTROL_RADIUS))
                        .when(selected && !p.experimental, |s| s.bg(p.selected))
                        .when(p.experimental, |s| {
                            s.rounded(px(0.))
                                .bg(if selected { p.accent_fill } else { p.card })
                        })
                        .when(!selected, |s| s.hover(move |s| s.bg(p.hover)))
                        .child(
                            (if p.experimental {
                                let status = if sending {
                                    Some("工作中".to_owned())
                                } else if pending {
                                    Some("待答复".to_owned())
                                } else {
                                    age
                                };
                                roster::chat(j, &title, selected, status, p)
                            } else {
                                item(format!("side-chat-{j}"), title.clone(), None, selected, p)
                                    .min_h(px(30.))
                                    .when_some(age, |row, age| {
                                        row.child(label(age, CAPTION, p.muted).flex_none())
                                    })
                                    .when(sending, |row| {
                                        row.child(label("工作中", CAPTION, p.accent).flex_none())
                                    })
                            })
                            .when(pending, |row| mark_attention(row, &title, p))
                            .bg(transparent_black())
                            .w_auto()
                            .flex_1()
                            .on_click(c.listener(
                                move |this, _, w, c| {
                                    if this.model.library.project() != Some(project.as_path())
                                        || !this.model.library.recent().contains(&id)
                                    {
                                        return;
                                    }
                                    this.dispatch(
                                        Action::Conversation(Command::Open(id.clone())),
                                        w,
                                        c,
                                    );
                                },
                            )),
                        )
                        .child(
                            icon_button(format!("chat-row-info-{j}"), "info", p)
                                .aria_label(format!("会话信息 · {title}"))
                                .tooltip(|w, c| {
                                    gpui_component::tooltip::Tooltip::new("会话信息").build(w, c)
                                })
                                .when(!p.experimental, |s| s.opacity(0.))
                                .group_hover("side-chat", |s| s.opacity(1.))
                                .focus(|s| s.opacity(1.))
                                .on_click(c.listener(move |this, event, w, c| {
                                    if this.model.library.project() == Some(info_project.as_path())
                                        && this.model.library.recent().contains(&info_id)
                                    {
                                        this.open_chat_info(
                                            Command::Info(info_id.clone()),
                                            event,
                                            w,
                                            c,
                                        );
                                    }
                                })),
                        ),
                );
            }
            if first_chat
                && matches!(
                    self.sidebar.history.as_ref().map(|h| &h.topics),
                    Some(Topics::Ready(_))
                )
            {
                let text = if query.is_empty() {
                    "暂无会话"
                } else {
                    "未找到会话"
                };
                children = children.child(label(text, CAPTION, p.muted).px_2().py_1());
            }
            list = list.child(motion::enter(
                children,
                Arc::<Path>::from(path.as_path()),
                Entrance::Row,
            ));
        }
        Some(
            rail.child(list).child(
                div()
                    .flex_none()
                    .mt_2()
                    .when(p.experimental, |s| {
                        s.pl(px(8.)).border_t_1().border_color(p.line).pt_1()
                    })
                    .child(settings),
            ),
        )
    }

    pub(super) fn project_topics(&self) -> impl Iterator<Item = (&str, &str, Option<&str>)> {
        self.sidebar_topics()
            .map(|(id, title, key, _)| (id, title, key))
    }

    fn sidebar_topics(&self) -> impl Iterator<Item = (&str, &str, Option<&str>, bool)> {
        let current = self
            .model
            .run
            .iter()
            .filter(|r| !r.context.is_subtask)
            .map(|run| {
                (
                    run.id.as_str(),
                    run.title.as_str(),
                    run.context.workflow_key.as_deref(),
                    run.needs_attention,
                )
            });
        // A keyboard search may arrive before the first render after a project switch.
        let cached = match &self.sidebar.history {
            Some(ProjectHistory {
                project,
                topics: Topics::Ready(topics),
                ..
            }) if self.model.library.project() == Some(project.as_path()) => topics.as_slice(),
            _ => &[],
        };
        let history = self
            .model
            .history
            .iter()
            .chain(cached)
            .filter(|run| !run.is_subtask)
            .map(|run| {
                (
                    run.id.as_str(),
                    run.title.as_str(),
                    run.workflow_key.as_deref(),
                    run.needs_attention,
                )
            });
        let mut seen = HashSet::new();
        current
            .chain(history)
            .filter(move |(id, _, _, _)| seen.insert(*id))
    }

    fn project_topic_rows<'a>(
        &'a self,
        project: &Path,
        choices: &[(&str, &str)],
        query: &str,
        c: &Context<Self>,
    ) -> HashMap<Option<&'a str>, Vec<Stateful<Div>>> {
        let p = self.palette;
        let local_keys: HashSet<_> = choices.iter().map(|&(key, _)| key).collect();
        let mut groups: HashMap<Option<&str>, Vec<Stateful<Div>>> = HashMap::new();
        for (id, title, key, pending) in self.sidebar_topics() {
            if !query.is_empty() && !title.to_lowercase().contains(query) {
                continue;
            }
            // Never infer provenance from a matching definition. Edited copies keep
            // their key, while removed copies and legacy runs stay accessible.
            let owner = key.filter(|key| local_keys.contains(*key));
            let active = !self.model.settings_open
                && self.run_page()
                && self.model.run.as_ref().is_some_and(|run| run.id == id);
            let project = project.to_owned();
            let id = id.to_owned();
            groups.entry(owner).or_default().push(
                item(
                    format!("side-run-{id}"),
                    title.replace(['\r', '\n'], " "),
                    None,
                    active,
                    p,
                )
                .min_h(px(28.))
                .pl(px(24.))
                .when(pending, |row| mark_attention(row, title, p))
                .on_click(c.listener(move |this, _, w, c| {
                    if this.model.library.project() == Some(project.as_path()) {
                        this.dispatch(Action::OpenRun(id.clone()), w, c)
                    }
                })),
            );
        }
        groups
    }

    fn project_workflows(&self, project: &Path, query: &str, c: &Context<Self>) -> Div {
        let p = self.palette;
        let choices = self.model.library.choices();
        let mut groups = self.project_topic_rows(project, &choices, query, c);
        let mut list = col()
            .w_full()
            .min_w_0()
            .gap(px(2.))
            .flex_none()
            .when(p.experimental, |s| s.bg(p.panel));
        if !groups.is_empty() {
            list = list.child(section("运行主题", p));
        }
        for (key, title) in choices {
            if let Some(topics) = groups.remove(&Some(key)) {
                list = list.child(section(title.to_owned(), p)).children(topics);
            }
        }
        if let Some(other) = groups.remove(&None) {
            list = list.child(section("其他主题", p)).children(other);
        }
        list
    }

    fn sidebar_templates(&self, query: &str, c: &Context<Self>) -> Stateful<Div> {
        let p = self.palette;
        let library = &self.model.library;
        let choices = library.choices();
        let mut list = col()
            .id("side-workflows")
            .w_full()
            .max_h(relative(if !p.experimental {
                0.48
            } else if self.sidebar.composer.is_some() || self.sidebar.picker.is_some() {
                0.26
            } else {
                0.34
            }))
            .min_h_0()
            .track_scroll(&self.sidebar.template_scroll)
            .overflow_y_scroll()
            .gap_1()
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .when(p.experimental, |s| {
                        index_band(s, "全局工作流", choices.len(), p)
                    })
                    .when(!p.experimental, |s| {
                        s.child(section("全局工作流", p).flex_1())
                    })
                    .child(
                        icon_button("side-create-workflow", "square-pen", p)
                            .aria_label("新建工作流")
                            .tooltip(|w, c| {
                                gpui_component::tooltip::Tooltip::new("新建工作流").build(w, c)
                            })
                            .on_click(Desktop::on_click(
                                c,
                                Action::Studio(crate::model::studio::Command::Home),
                            )),
                    ),
            );
        let mut empty = true;
        for (i, (key, title)) in choices.into_iter().enumerate() {
            if !query.is_empty() && !title.to_lowercase().contains(query) {
                continue;
            }
            empty = false;
            let template = Template {
                key: key.into(),
                title: title.into(),
                root: library.root().into(),
            };
            let selected = !self.model.settings_open
                && self.model.page == Page::Studio
                && self.model.studio.draft.is_some()
                && self.model.studio.key() == Some(key);
            let title_color = match (p.experimental, selected) {
                (true, false) => p.panel,
                (false, true) => p.accent,
                _ => p.ink,
            };
            let draft = self
                .model
                .studio
                .draft
                .as_ref()
                .filter(|_| selected && self.model.studio.dirty());
            let graph = match (&self.sidebar.mini[key], draft) {
                (Ok(_), Some(design)) => Mini::project(design).view(p).into_any_element(),
                (Ok(preview), None) => preview.mini.view(p).into_any_element(),
                (Err(error), _) => label("模板读取失败", CAPTION, p.danger)
                    .id(("side-template-error", i))
                    .tooltip({
                        let message = error.clone();
                        move |w, c| {
                            gpui_component::tooltip::Tooltip::new(message.clone()).build(w, c)
                        }
                    })
                    .into_any_element(),
            };
            list = list.child(
                div()
                    .relative()
                    .w_full()
                    .flex_none()
                    .min_w_0()
                    .when(p.experimental, |s| {
                        s.pl(px(if i % 2 == 0 { 0. } else { 8. }))
                    })
                    .child(
                        menu_option(action_row(format!("side-template-{i}")), p)
                            .aria_label(format!("编辑工作流 {title}"))
                            .aria_selected(selected)
                            .flex_col()
                            .px_0()
                            .rounded(px(if p.experimental { 0. } else { 12. }))
                            .when(selected, |row| row.bg(p.selected))
                            .tooltip({
                                let title = title.to_owned();
                                move |w, c| {
                                    gpui_component::tooltip::Tooltip::new(title.clone()).build(w, c)
                                }
                            })
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex_none()
                                    .rounded(px(if p.experimental { 0. } else { 12. }))
                                    .border_1()
                                    .border_color(if selected { p.accent } else { p.line })
                                    .bg(p.well.opacity(0.78))
                                    .when(p.experimental, |s| {
                                        s.bg(p.panel).border_color(if selected {
                                            p.accent_fill
                                        } else {
                                            p.ink
                                        })
                                    })
                                    .child(graph),
                            )
                            .child(
                                row()
                                    .w_full()
                                    .h(px(32.))
                                    .pl(px(9.))
                                    .gap(px(8.))
                                    .pr(px(28.))
                                    .when(p.experimental, |s| {
                                        s.relative()
                                            .h(px(37.))
                                            .gap(px(6.))
                                            .pr(px(35.))
                                            .child(nav_ticket(selected, p))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .font_weight(FontWeight::BLACK)
                                                    .italic()
                                                    .text_size(px(24.))
                                                    .line_height(px(28.))
                                                    .text_color(if selected {
                                                        p.ink
                                                    } else {
                                                        p.accent_fill
                                                    })
                                                    .child(format!("{:02}", i + 1)),
                                            )
                                    })
                                    .when(!p.experimental, |s| {
                                        s.child(
                                            div()
                                                .size(px(7.))
                                                .flex_none()
                                                .rounded_full()
                                                .bg(if selected { title_color } else { p.muted }),
                                        )
                                    })
                                    .child(
                                        label(title.to_owned(), BODY, title_color)
                                            .font_weight(if p.experimental {
                                                FontWeight::BOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .min_w_0()
                                            .truncate(),
                                    ),
                            )
                            .on_drag(template.clone(), |t, _, _, cx| cx.new(|_| t.clone()))
                            .on_key_down(c.listener({
                                let key = key.to_owned();
                                move |this, event: &KeyDownEvent, w, c| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                        c.stop_propagation();
                                        this.dispatch(Action::Select(key.clone()), w, c);
                                    }
                                }
                            }))
                            .on_click(Desktop::on_click(c, Action::Select(key.to_owned()))),
                    )
                    .child(
                        icon_button(format!("side-plus-{i}"), "plus", p)
                            .absolute()
                            .bottom(px(2.))
                            .right(px(2.))
                            .when(p.experimental, |s| {
                                s.bg(p.panel).rounded(px(0.)).bottom(px(5.)).right(px(5.))
                            })
                            .occlude()
                            .aria_label(format!("使用 {title} 新建主题"))
                            .tooltip(|w, c| {
                                gpui_component::tooltip::Tooltip::new("新建主题").build(w, c)
                            })
                            .on_click(c.listener(move |this, _, w, c| {
                                let projects = this.model.library.projects();
                                if let [target] = projects.as_slice() {
                                    this.compose_topic(template.clone(), target.clone(), w, c);
                                    return;
                                }
                                if projects.is_empty() {
                                    if this.sidebar.composer.is_some()
                                        || this.sidebar.picker.is_some()
                                    {
                                        this.protect_topic(w, c);
                                        return;
                                    }
                                    this.sidebar.folder_template = Some(template.clone());
                                    this.dispatch(Action::ChooseFolder, w, c);
                                    return;
                                }
                                if this.protect_topic(w, c) {
                                    return;
                                }
                                this.sidebar.composer = None;
                                this.sidebar.topic_origin =
                                    w.focused(c).map(|focus| focus.downgrade());
                                this.sidebar.picker = Some(template.clone());
                                this.sidebar
                                    .list_scroll
                                    .scroll_to_top_of_item(this.model.background.len());
                                this.sidebar
                                    .target_focus
                                    .resize_with(projects.len(), || c.focus_handle());
                                if let Some(focus) = this.sidebar.target_focus.first() {
                                    w.focus(focus, c);
                                }
                                c.notify();
                            })),
                    ),
            );
        }
        if empty {
            let message = if query.is_empty() {
                "暂无工作流"
            } else {
                "未找到工作流"
            };
            list = list.child(
                label(message, CAPTION, p.muted)
                    .px_2()
                    .when(p.experimental, |s| s.bg(p.panel).py_1()),
            );
        }
        list
    }

    // Project selection can succeed even when the next page fails to load.
    // Never carry a previous project's inspectors or input undo history across.
    fn reset_project_views(&mut self, previous: Option<&Path>) {
        if self.model.library.project() != previous {
            self.live = Default::default();
            self.work = Default::default();
            self.operations = Default::default();
            self.inputs = Default::default();
        }
    }

    fn open_sidebar_project(&mut self, path: PathBuf, w: &mut Window, c: &mut Context<Self>) {
        if self.protect_topic(w, c) {
            return;
        }
        self.flush_inputs(c);
        if path.canonicalize().ok().as_ref() != Some(&path) {
            self.error(anyhow::anyhow!("项目目录已更改，请重新打开。"), w, c);
            return;
        }
        let previous = self.model.library.project().map(Path::to_owned);
        let selected = self.model.select_folder(path.clone());
        self.reset_project_views(previous.as_deref());
        if let Err(e) = selected {
            self.error(e, w, c);
            return;
        }
        if self.model.library.folded(&path)
            && let Err(e) = self.model.library.fold_project(&path, false)
        {
            self.error(e, w, c);
            return;
        }
        self.sidebar.composer = None;
        self.sidebar.picker = None;
        if previous.as_deref() == Some(path.as_path()) {
            self.dispatch(Action::Go(Page::Chat), w, c);
        } else {
            // select_folder owns the restored view and any recovery notice.
            self.after_update(w, c);
        }
    }
}
