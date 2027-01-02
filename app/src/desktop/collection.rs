use super::{Desktop, shell::search_field, ui::*};
use crate::model::preferences::Preference;
use crate::model::{Action, Page, studio::reference_spans};
use gpui::{prelude::*, *};
use gpui_component::input::{InputEvent, InputState};
use orbita::workflow::library::{Hook, HookAction, Role as LibraryRole, Shelf, Team, Tool, new_id};
use orbita_app::engine::collection;
use std::path::Path;

mod bridge;
mod compose;
mod editor;
mod exchange;
mod poster;

fn unique_name(base: &str, used: impl Fn(&str) -> bool) -> String {
    let mut name = base.to_owned();
    let mut index = 2;
    while used(&name) {
        name = format!("{base} {index}");
        index += 1;
    }
    name
}

/// Display only. Keep the unmodified name and ID in drafts and action payloads.
pub(super) trait AssetLabel {
    fn label_in(&self, shelf: &Shelf) -> String;
}

macro_rules! asset_label {
    ($asset:ty, $items:ident) => {
        impl AssetLabel for $asset {
            fn label_in(&self, shelf: &Shelf) -> String {
                let peers = shelf
                    .$items
                    .iter()
                    .filter(|other| other.id != self.id && other.name.trim() == self.name.trim())
                    .map(|other| other.id.as_str());
                asset_label(&self.name, &self.id, peers)
            }
        }
    };
}

asset_label!(LibraryRole, roles);
asset_label!(Tool, tools);
asset_label!(Hook, hooks);
asset_label!(Team, teams);

pub(super) fn asset_label<'a>(
    name: &str,
    id: &str,
    peers: impl Iterator<Item = &'a str>,
) -> String {
    // Imported IDs can share both a prefix and a suffix. Show enough of the
    // actual ID to distinguish every namesake, independently of list order.
    let width = peers
        .map(|other| {
            id.chars()
                .rev()
                .zip(other.chars().rev())
                .take_while(|(a, b)| a == b)
                .count()
                + 1
        })
        .max();
    let Some(width) = width else {
        return name.to_owned();
    };
    let suffix = orbita::tail(id, width.max(6));
    let marker = if suffix == id { "#" } else { "#…" };
    format!("{name} · {marker}{suffix}")
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Roles,
    Tools,
    Hooks,
    Teams,
    Workflows,
}

impl Tab {
    // Stable order shared by the shelf navigation and its saved preference.
    const ALL: [Self; 5] = [
        Self::Roles,
        Self::Tools,
        Self::Hooks,
        Self::Teams,
        Self::Workflows,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::Roles => "角色",
            Self::Tools => "能力",
            Self::Hooks => "Hook",
            Self::Teams => "团队",
            Self::Workflows => "工作流",
        }
    }
}

#[derive(Default)]
pub(super) struct Collection {
    pub(super) shelf: Shelf,
    pub(super) tab: Tab,
    pub(super) load_error: Option<String>,
    working: Shelf,
    selected: Option<String>,
    editing: bool,
    // Keep the original revision for compare-and-save when another window changes the shelf.
    original: Option<Shelf>,
    editor: editor::Editor,
    exchange: exchange::Exchange,
    pub(super) compose: compose::Compose,
    search: Option<Entity<InputState>>,
    deleting: bool,
}

impl Collection {
    pub(super) fn navigation_key(&self) -> (&'static str, usize) {
        let view = if self.editing {
            "library-editor"
        } else if self.exchange.active() {
            if self.exchange.importing() {
                "library-import"
            } else {
                "library-export"
            }
        } else {
            "library-tab"
        };
        (view, self.tab as usize)
    }

    pub(super) fn load(model: &crate::model::Model) -> Self {
        let mut library = Self::default();
        if model.preference(Preference::Experimental) == 1 {
            library.tab = Tab::ALL[model.preference(Preference::ExperimentalTab)];
        }
        library.reload(model.library.root());
        library
    }
    pub(super) fn has_draft(&self, cx: &App) -> bool {
        (self.editing && self.working != *self.original.as_ref().unwrap_or(&self.shelf))
            || self.compose.has_draft(cx)
            || self
                .exchange
                .import_source()
                .is_some_and(|input| !input.read(cx).value().trim().is_empty())
    }
    pub(super) fn reload(&mut self, root: &Path) {
        match collection::load(root) {
            Ok(shelf) => {
                if self.shelf != shelf {
                    self.compose.cancel();
                    self.deleting = false;
                    self.exchange.invalidate_preview();
                    if self.editing && self.original.is_none() {
                        self.original = Some(std::mem::take(&mut self.shelf));
                    }
                    self.shelf = shelf;
                }
                self.load_error = None;
            }
            Err(err) => {
                self.compose.cancel();
                self.exchange.invalidate_preview();
                // Never run a stale shortcut or offer an outdated roster after a read failure.
                if self.editing && self.original.is_none() {
                    self.original = Some(std::mem::take(&mut self.shelf));
                } else {
                    self.shelf = Shelf::default();
                }
                self.deleting = false;
                self.load_error = Some(orbita::pi::sessions::display_text(&format!("{err:#}")));
            }
        }
    }
}

impl Desktop {
    fn remember_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.experimental
            && let Err(error) = self
                .model
                .set_preference(Preference::ExperimentalTab, self.collection.tab as usize)
        {
            self.error(error, window, cx);
        }
    }

    pub(super) fn enter_collection(
        &mut self,
        browsing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = &mut self.collection;
        c.reload(self.model.library.root());
        c.deleting = false;
        if !browsing {
            if c.editing {
                self.model.notice = "请先保存或取消当前草稿，再进入工作流库。".into();
            } else if c.exchange.importing() {
                self.model.notice = "请先完成或取消导入，再进入工作流库。".into();
            } else {
                c.switch(Tab::Workflows);
            }
        } else if self.palette.experimental
            && c.tab == Tab::Workflows
            && !c.editing
            && !c.exchange.importing()
        {
            c.switch(Tab::Roles);
        }
        self.remember_tab(window, cx);
    }

    // Only start a new edit or composition if navigation actually succeeded.
    pub(super) fn open_collection(
        &mut self,
        tab: Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.model.page == Page::Library {
            self.collection.reload(self.model.library.root());
        } else {
            self.dispatch(Action::Collection, window, cx);
            if self.model.page != Page::Library {
                return false;
            }
        }
        if self.collection.editing {
            self.model.notice = "请先保存或取消当前协作库草稿。".into();
            cx.notify();
            return false;
        }
        if self.collection.exchange.importing() {
            self.model.notice = "请先完成或取消当前导入。".into();
            cx.notify();
            return false;
        }
        self.collection.switch(tab);
        self.model.notice.clear();
        self.remember_tab(window, cx);
        window.focus(&self.focus, cx);
        cx.notify();
        self.collection.load_error.is_none()
    }

    pub(super) fn select_asset(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.collection.editing {
            return;
        }
        self.collection.compose.cancel();
        self.collection.selected = Some(id);
        self.collection.deleting = false;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn edit_asset(
        &mut self,
        tab: Tab,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open_collection(tab, window, cx) {
            return false;
        }
        let c = &mut self.collection;
        c.working = c.shelf.clone();
        let id = if let Some(id) = id {
            if !c.items().iter().any(|item| item.id == id) {
                self.model.notice = "该条目已被其他窗口删除。".into();
                return false;
            }
            id
        } else {
            let id = new_id();
            match tab {
                Tab::Roles => c.working.roles.push(LibraryRole {
                    id: id.clone(),
                    ..Default::default()
                }),
                Tab::Tools => c.working.tools.push(Tool {
                    id: id.clone(),
                    ..Default::default()
                }),
                Tab::Hooks => c.working.hooks.push(Hook {
                    id: id.clone(),
                    ..Default::default()
                }),
                Tab::Teams => c.working.teams.push(Team {
                    id: id.clone(),
                    ..Default::default()
                }),
                Tab::Workflows => return false,
            }
            id
        };
        c.compose.cancel();
        c.selected = Some(id);
        c.exchange = Default::default();
        c.editing = true;
        c.deleting = false;
        self.reset_asset_editor();
        cx.notify();
        true
    }

    pub(super) fn draft_team(
        &mut self,
        members: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.edit_asset(Tab::Teams, None, window, cx) {
            return;
        }
        let working = &mut self.collection.working;
        // The chat picker may predate a deletion in another window.
        if members
            .iter()
            .any(|id| !working.roles.iter().any(|r| r.id == *id))
        {
            self.finish_asset_edit(window, cx);
            self.error(
                anyhow::anyhow!("部分角色已从协作库移除，请重新选择成员。"),
                window,
                cx,
            );
            return;
        }
        let names = members
            .iter()
            .take(2)
            .map(|id| {
                let role = working.roles.iter().find(|r| r.id == *id).unwrap();
                let mut chars = role.name.trim().chars();
                let mut name: String = chars.by_ref().take(10).collect();
                if chars.next().is_some() {
                    name.push('…');
                }
                name
            })
            .collect::<Vec<_>>()
            .join("、");
        let base = match members.len() {
            1 => format!("{names}团队"),
            2 => names,
            count => format!("{names}等 {count} 人"),
        };
        let (draft, saved) = working.teams.split_last_mut().unwrap();
        draft.name = unique_name(&base, |name| {
            saved.iter().any(|team| team.name.trim() == name)
        });
        draft.members = members;
    }

    fn duplicate_asset(
        &mut self,
        tab: Tab,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.edit_asset(tab, Some(id.clone()), window, cx) {
            return;
        }
        let c = &mut self.collection;
        let new = new_id();
        macro_rules! copy_item {
            ($field:ident) => {{
                let mut item = c
                    .working
                    .$field
                    .iter()
                    .find(|i| i.id == id)
                    .unwrap()
                    .clone();
                item.id = new.clone();
                item.name.push_str(" 副本");
                c.working.$field.push(item);
            }};
        }
        match tab {
            Tab::Roles => copy_item!(roles),
            Tab::Tools => copy_item!(tools),
            Tab::Teams => copy_item!(teams),
            Tab::Hooks => {
                copy_item!(hooks);
                if let HookAction::Composer {
                    enabled, shortcut, ..
                } = &mut c.working.hooks.last_mut().unwrap().action
                {
                    *enabled = false;
                    shortcut.clear();
                }
            }
            Tab::Workflows => unreachable!(),
        }
        c.selected = Some(new);
    }

    pub(super) fn save_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let c = &mut self.collection;
        if !c.editing {
            return;
        }
        if let Some(field) = c.editor.composing_field(window, cx) {
            self.model.notice = "草稿已保留。请先完成中文选词，再保存到协作库。".into();
            window.focus(&field, cx);
            cx.notify();
            return;
        }
        let root = self.model.library.root();
        if let Err(err) =
            collection::save(root, c.original.as_ref().unwrap_or(&c.shelf), &c.working)
        {
            c.reload(root);
            let reason = orbita::pi::sessions::display_text(&err.to_string());
            let detail = format!("{err:#}");
            let summary: &str = if reason.starts_with("请填写")
                || reason.starts_with("快捷键")
                || reason.starts_with("输入框动作「")
                || reason.starts_with("其他窗口正在保存")
            {
                &reason
            } else if c
                .original
                .as_ref()
                .is_some_and(|original| original != &c.shelf)
            {
                "其他窗口已更新协作库。当前草稿仍在，请先保留修改，再打开最新内容。"
            } else if err.downcast_ref::<std::io::Error>().is_some() {
                "无法写入本机协作库，请检查目录权限和可用空间。草稿已保留。"
            } else if detail.contains(".recipient") {
                "请在动作中选择有效的收件角色。草稿已保留。"
            } else if detail.contains(".message") {
                "请填写要发送的消息，移除敏感信息并限制在 2000 字以内。草稿已保留。"
            } else if detail.contains(".matcher") {
                "请检查触发条件中的字段、比较方式和值是否适用于所选工具和时机。草稿已保留。"
            } else if detail.contains(".prompt") {
                "请检查工作指令是否为空，引用的角色和工具是否存在。草稿已保留。"
            } else if detail.contains(".tool requires") {
                "触发工具不在角色的可用工具中，请更换触发工具或取消该绑定。草稿已保留。"
            } else if detail.contains(".handler") {
                "请检查动作类型及目标角色是否适用于当前触发时机。草稿已保留。"
            } else {
                match c.tab {
                    Tab::Hooks => "请检查名称、触发条件、动作及引用的角色。草稿已保留。",
                    Tab::Roles => "请检查角色名称、指令、模型及所选能力。草稿已保留。",
                    Tab::Teams => "请检查团队名称和成员，确保成员存在且没有重复。草稿已保留。",
                    Tab::Tools => "请检查能力名称、对应工具和使用指引。草稿已保留。",
                    Tab::Workflows => "请检查工作流名称、入口和引用的角色。草稿已保留。",
                }
            };
            let choice = window.prompt(
                PromptLevel::Warning,
                "未能保存到协作库",
                Some(summary),
                &["继续编辑", "查看详细原因"],
                cx,
            );
            cx.spawn_in(window, async move |weak, cx| {
                if matches!(choice.await, Ok(1)) {
                    let _ = weak.update_in(cx, |this, w, cx| this.error(err, w, cx));
                }
            })
            .detach();
            cx.notify();
            return;
        }
        c.shelf = std::mem::take(&mut c.working);
        c.search = None;
        self.finish_asset_edit(window, cx);
        self.model.notice = "已保存到本机协作库。已有会话和工作流副本保持不变。".into();
    }

    fn finish_asset_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_asset_editor();
        let c = &mut self.collection;
        c.editing = false;
        c.original = None;
        c.working = Shelf::default();
        c.reload(self.model.library.root());
        self.model.notice.clear();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn cancel_collection_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let c = &self.collection;
        let composing = c.editor.composing_field(window, cx).is_some();
        if !composing && c.working == *c.original.as_ref().unwrap_or(&c.shelf) {
            self.finish_asset_edit(window, cx);
            return;
        }
        let choice = window.prompt(
            PromptLevel::Warning,
            "放弃这份协作库草稿？",
            Some(if composing {
                "还有文字正在选词。放弃草稿会一并丢弃这些文字，已保存的内容不会改变。"
            } else {
                "已保存的内容不会改变。"
            }),
            &["继续编辑", "放弃草稿"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            if matches!(choice.await, Ok(1)) {
                let _ = weak.update_in(cx, |this, w, c| this.finish_asset_edit(w, c));
            }
        })
        .detach();
    }
}

struct Item<'a> {
    id: &'a str,
    name: String,
    summary: String,
    members: &'a [String],
}

pub(super) fn library_empty(title: String, hint: &'static str, compact: bool, p: Palette) -> Div {
    col()
        .flex_none()
        .w_full()
        .gap_2()
        .p_4()
        .bg(p.panel)
        .child(label(title, if compact { 18. } else { 25. }, p.ink).font_weight(FontWeight::BLACK))
        .child(label(hint, BODY, p.muted))
}

fn library_avatar(id: &str, size: f32) -> AnyElement {
    avatar(crate::library::Library::fallback_face("library", id), size)
}

impl Item<'_> {
    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || self.name.to_lowercase().contains(query)
            || self.summary.to_lowercase().contains(query)
    }
}

impl Collection {
    fn switch(&mut self, tab: Tab) {
        if self.tab != tab {
            self.compose.cancel();
            self.exchange = Default::default();
            self.tab = tab;
            self.selected = None;
            self.search = None;
            self.deleting = false;
        }
    }

    fn items(&self) -> Vec<Item<'_>> {
        let s = &self.shelf;
        match self.tab {
            Tab::Roles => s
                .roles
                .iter()
                .map(|r| Item {
                    id: &r.id,
                    name: r.label_in(s),
                    members: &[],
                    summary: if r.description.is_empty() {
                        format!("{} 项能力 · {} 条 Hook", r.tools.len(), r.hooks.len())
                    } else {
                        r.description.clone()
                    },
                })
                .collect(),
            Tab::Tools => s
                .tools
                .iter()
                .map(|t| Item {
                    id: &t.id,
                    name: t.label_in(s),
                    summary: t.tool.clone(),
                    members: &[],
                })
                .collect(),
            Tab::Teams => s
                .teams
                .iter()
                .map(|t| Item {
                    id: &t.id,
                    name: t.label_in(s),
                    summary: format!("{} 位成员 · {}", t.members.len(), role_names(s, &t.members)),
                    members: &t.members,
                })
                .collect(),
            Tab::Hooks => s
                .hooks
                .iter()
                .map(|h| Item {
                    id: &h.id,
                    name: h.label_in(s),
                    members: &[],
                    summary: match &h.action {
                        HookAction::Composer {
                            enabled, shortcut, ..
                        } => {
                            if !enabled {
                                "输入框 · 已停用".into()
                            } else if shortcut.is_empty() {
                                "输入框 · 已启用".into()
                            } else {
                                format!("输入框 · ⌥⌘{}", shortcut.to_ascii_uppercase())
                            }
                        }
                        HookAction::Workflow { event, .. } => format!("工作流 · {event}"),
                    },
                })
                .collect(),
            Tab::Workflows => Vec::new(),
        }
    }

    fn references(&self, id: &str) -> Vec<String> {
        let s = &self.shelf;
        let mut refs = Vec::new();
        match self.tab {
            Tab::Roles => {
                for role in &s.roles {
                    if role.id != id
                        && reference_spans(&role.prompt)
                            .iter()
                            .any(|(_, target)| target == id)
                    {
                        refs.push(format!("角色「{}」的工作说明", role.label_in(s)));
                    }
                }
                for team in &s.teams {
                    if team.members.iter().any(|i| i == id) {
                        refs.push(format!("团队「{}」", team.label_in(s)));
                    }
                }
                for hook in &s.hooks {
                    if hook.role_dependencies().contains(&id) {
                        refs.push(format!("Hook「{}」", hook.label_in(s)));
                    }
                }
            }
            Tab::Tools | Tab::Hooks => {
                for r in &s.roles {
                    if r.tools.iter().chain(&r.hooks).any(|i| i == id) {
                        refs.push(format!("角色「{}」", r.label_in(s)));
                    }
                }
            }
            _ => {}
        }
        refs
    }

    fn details(&self, item: &Item<'_>) -> Vec<(&'static str, String)> {
        let id = item.id;
        let s = &self.shelf;
        let inherit = |value: &str| {
            if value.is_empty() {
                "跟随使用场景".to_string()
            } else {
                value.to_owned()
            }
        };
        match self.tab {
            Tab::Roles => {
                let r = s.roles.iter().find(|r| r.id == id).unwrap();
                let tools = r
                    .tools
                    .iter()
                    .filter_map(|i| s.tools.iter().find(|t| t.id == *i))
                    .map(|t| format!("{} · {}", t.label_in(s), t.tool))
                    .collect::<Vec<_>>();
                let hooks = r
                    .hooks
                    .iter()
                    .filter_map(|i| s.hooks.iter().find(|h| h.id == *i))
                    .map(|h| h.label_in(s))
                    .collect::<Vec<_>>();
                let mut details = vec![
                    ("适用场景", r.description.clone()),
                    ("工作说明", r.prompt.clone()),
                ];
                if r.model.is_empty() && r.thinking.is_empty() {
                    details.push(("运行设置", "模型与思考强度均跟随使用场景".into()));
                } else {
                    details.push(("模型", inherit(&r.model)));
                    details.push(("思考强度", inherit(&r.thinking)));
                }
                details.extend([
                    (
                        "可选能力",
                        if tools.is_empty() {
                            "未选择".into()
                        } else {
                            tools.join("、")
                        },
                    ),
                    ("工作流 Hook", hooks.join("、")),
                ]);
                details
            }
            Tab::Tools => {
                let t = s.tools.iter().find(|t| t.id == id).unwrap();
                vec![
                    ("工具", t.tool.clone()),
                    ("使用指引", t.guidance.clone()),
                    (
                        "授权",
                        "指引只说明使用方法。实际可用范围由运行环境和权限决定。".into(),
                    ),
                ]
            }
            Tab::Teams => {
                let t = s.teams.iter().find(|t| t.id == id).unwrap();
                vec![("团队说明", t.description.clone())]
            }
            Tab::Hooks => {
                let h = s.hooks.iter().find(|h| h.id == id).unwrap();
                match &h.action {
                    HookAction::Composer {
                        role, prompt, note, ..
                    } => vec![
                        ("使用位置与状态", item.summary.clone()),
                        ("处理角色", role_names(s, std::slice::from_ref(role))),
                        (
                            "处理方式",
                            if *note {
                                "仅旁注".into()
                            } else {
                                "预览后选择是否采用".into()
                            },
                        ),
                        ("处理指令", prompt.clone()),
                    ],
                    HookAction::Workflow { event, rule } => {
                        vec![("工作流事件", event.clone()), ("规则", format!("{rule:#}"))]
                    }
                }
            }
            Tab::Workflows => unreachable!(),
        }
    }
}

fn team_roster(shelf: &Shelf, members: &[String], p: Palette) -> Div {
    let mut roster = col()
        .w_full()
        .min_w_0()
        .flex_none()
        .gap_1()
        .child(label("成员顺序 · 起草工作流时首位为入口", CAPTION, p.muted).flex_none());
    if !p.experimental {
        return roster.child(
            label(role_names(shelf, members), BODY, p.ink)
                .w_full()
                .min_w_0()
                .flex_none(),
        );
    }
    for (index, id) in members.iter().enumerate() {
        let role = shelf.roles.iter().find(|r| r.id == *id).unwrap();
        let fill = if index == 0 { p.accent_fill } else { p.panel };
        let number = row()
            .relative()
            .flex_none()
            .justify_center()
            .min_w(px(40.))
            .px_3()
            .py_1()
            .child(ink::ticket(fill, p.ink))
            .child(label(format!("{:02}", index + 1), BODY, p.ink).font_weight(FontWeight::BLACK));
        roster = roster.child(
            row()
                .flex_none()
                .gap_2()
                .py_1()
                .child(number)
                .child(library_avatar(id, 36.))
                .child(
                    label(role.label_in(shelf), BODY, p.ink)
                        .font_weight(FontWeight::BOLD)
                        .min_w_0()
                        .flex_1(),
                ),
        );
    }
    roster
}

fn role_names(s: &Shelf, ids: &[String]) -> String {
    ids.iter()
        .filter_map(|i| s.roles.iter().find(|r| r.id == *i))
        .map(|r| r.label_in(s))
        .collect::<Vec<_>>()
        .join("、")
}

impl Desktop {
    fn delete_asset(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let c = &mut self.collection;
        if !c.deleting || c.editing || c.selected.as_deref() != Some(id) {
            return;
        }
        c.deleting = false;
        let mut next = c.shelf.clone();
        match c.tab {
            Tab::Roles => next.roles.retain(|i| i.id != id),
            Tab::Teams => next.teams.retain(|i| i.id != id),
            Tab::Tools => next.tools.retain(|i| i.id != id),
            Tab::Hooks => next.hooks.retain(|i| i.id != id),
            Tab::Workflows => return,
        }
        if let Err(err) = collection::save(self.model.library.root(), &c.shelf, &next) {
            c.reload(self.model.library.root());
            self.error(err, window, cx);
            return;
        }
        c.compose.cancel();
        c.shelf = next;
        c.selected = None;
        self.model.notice = "已删除，已派出的工作和已保存的副本不受影响。".into();
        cx.notify();
    }

    pub(super) fn library_sheet(&self, title: &'static str, content: Div, window: &Window) -> Div {
        let width = (self.content_width(window) * 0.25).min(320.);
        row()
            .size_full()
            .items_stretch()
            .child(
                col()
                    .relative()
                    .flex_none()
                    .w(px(width))
                    .justify_end()
                    .overflow_hidden()
                    .child(ink::stage(title, true))
                    .child(ink::portrait(true, width)),
            )
            .child(content.flex_1().min_h_0().min_w_0().bg(self.palette.panel))
    }

    pub(super) fn collection_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let tab = self.collection.tab;
        let cover = p.experimental && self.collection.load_error.is_none();
        let browsing = cover && !self.collection.editing && !self.collection.exchange.active();
        let mut body = col()
            .min_w_0()
            .gap_2()
            .when(!cover, |s| s.size_full().p_3())
            .when(cover && !browsing, |s| s.flex_1().bg(p.panel).p_2())
            .when(browsing, |s| {
                s.size_full()
                    .relative()
                    .bg(p.panel)
                    .child(poster::ground(p))
            });
        let mut browser = None;
        let mut nav = row()
            .w_full()
            .flex_wrap()
            .flex_none()
            .gap_1()
            .when(browsing, |s| {
                s.bg(p.panel).px_3().py_1().border_b_2().border_color(p.ink)
            })
            .when(!cover || self.collection.editing, |s| {
                s.child(heading("协作库", p).mr_2())
            });
        if self.collection.editing {
            nav = nav.child(label(
                format!("{}草稿 · 尚未保存", tab.label()),
                BODY,
                p.muted,
            ));
        } else {
            for target in Tab::ALL {
                let id = format!("collection-{target:?}");
                let active = tab == target;
                let control = if p.experimental {
                    ticket_option(action_row(id), p, active, p.accent_fill, p.ink)
                        .w_auto()
                        .rounded(px(0.))
                        .px(px(13.))
                        .justify_center()
                        .aria_label(target.label())
                        .aria_selected(active)
                        .child(label(target.label(), BODY, p.ink).font_weight(FontWeight::BLACK))
                } else {
                    button(id, target.label(), p, active)
                };
                nav = nav.child(control.on_click(cx.listener(move |this, _, w, cx| {
                    this.open_collection(target, w, cx);
                })));
            }
            if tab != Tab::Workflows && self.collection.load_error.is_none() {
                if self.collection.exchange.active() {
                    let exchange = body.child(nav).child(
                        col()
                            .min_h_0()
                            .flex_1()
                            .child(self.exchange_bar(window, cx)),
                    );
                    return if cover {
                        let title = if self.collection.exchange.importing() {
                            "IN"
                        } else {
                            "OUT"
                        };
                        self.library_sheet(title, exchange, window)
                    } else {
                        exchange
                    };
                }
                browser = Some(self.asset_browser(window, cx));
                nav = nav
                    .child(div().flex_1())
                    .child(self.exchange_bar(window, cx))
                    .child(
                        button("asset-new", format!("新建{}", tab.label()), p, true).on_click(
                            cx.listener(move |this, _, w, cx| {
                                this.edit_asset(tab, None, w, cx);
                            }),
                        ),
                    );
            }
        }
        body = body.child(nav);
        if let Some(err) = &self.collection.load_error {
            body = body.child(
                row()
                    .gap_2()
                    .flex_none()
                    .child(
                        label(format!("无法读取协作库 · {err}"), BODY, p.danger)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        button("asset-reload", "重新加载", p, false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.collection.reload(this.model.library.root());
                                cx.notify();
                            },
                        )),
                    ),
            );
            if !self.collection.editing {
                return body;
            }
        }
        if self.collection.editing {
            if self
                .collection
                .original
                .as_ref()
                .is_some_and(|s| s != &self.collection.shelf)
            {
                body = body.child(label(
                    "其他窗口已更新协作库。草稿仍在，请保留修改后取消编辑，重新打开最新内容。",
                    BODY,
                    p.warn,
                ));
            }
            let editor = body.child(self.asset_editor(window, cx));
            if !cover {
                return editor;
            }
            return self
                .collection
                .editor_sheet(editor, self.content_width(window), p);
        }
        if cover && tab == Tab::Workflows {
            let width = self.content_width(window);
            let generator = col()
                .min_w_0()
                .min_h_0()
                .flex_1()
                .child(self.workflow_cover(p))
                .child(self.library_generator(window, cx));
            let copies = col()
                .w(px((width * 0.49).min(730.)))
                .h_full()
                .min_w_0()
                .flex_none()
                .child(self.workflow_library(window, cx));
            return body.child(
                row()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .gap_2()
                    .child(copies)
                    .child(generator),
            );
        }
        if !cover && tab != Tab::Tools {
            body = body.child(
                col()
                    .id("compose-area")
                    .when(tab == Tab::Workflows, |area| area.flex_1().min_h_0())
                    .when(tab != Tab::Workflows, |area| {
                        area.flex_none()
                            .max_h(px((self.content_height(window) * 0.5).max(160.)))
                    })
                    .overflow_y_scroll()
                    .child(self.compose_bar(window, cx)),
            );
        }
        if let Some(browser) = browser {
            let notice = label(
                "本机各项目共用 · 只保存做法，请勿填入凭据或私密资料。选择不会启动任务。",
                CAPTION,
                p.muted,
            )
            .flex_none();
            body = if cover {
                body.child(browser).child(notice.bg(p.panel).px_3().py_1())
            } else {
                body.child(notice).child(browser)
            };
        }
        body
    }

    fn library_generator(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let flow = self.collection.tab == Tab::Workflows;
        let max_height = self.content_height(window) * if flow { 0.49 } else { 0.34 };
        col()
            .relative()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_3()
            .pb_2()
            .pt_3()
            .child(ink::ticket(p.panel, p.ink))
            .child(
                row()
                    .gap_2()
                    .flex_none()
                    .px_1()
                    .child(
                        label(format!("起草{}", self.collection.tab.label()), 16., p.ink)
                            .font_weight(FontWeight::BLACK),
                    )
                    .child(div().h(px(3.)).flex_1().bg(p.ok))
                    .child(glyph("feather", 17., p.ok)),
            )
            .child(
                col()
                    .id("compose-area")
                    .flex_none()
                    .max_h(px(max_height))
                    .overflow_y_scroll()
                    .child(self.compose_bar(window, cx)),
            )
    }

    fn asset_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let tab = self.collection.tab;
        let p = self.palette;
        let search = self
            .collection
            .search
            .get_or_insert_with(|| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx).placeholder(format!("搜索{}", tab.label()))
                });
                cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.collection.deleting = false;
                        this.collection.compose.cancel();
                        cx.notify();
                    }
                })
                .detach();
                input
            })
            .clone();
        let query = search.read(cx).value().trim().to_lowercase();
        let c = &self.collection;
        let mut items = c.items();
        items.retain(|item| item.matches(&query));
        let selected = items
            .iter()
            .find(|item| Some(item.id) == c.selected.as_deref())
            .or_else(|| items.first());
        let mut list = col()
            .id(format!("assets-{tab:?}"))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1();
        for (index, item) in items.iter().enumerate() {
            let id = item.id.to_owned();
            let active = selected.is_some_and(|s| s.id == id);
            let title = item.name.clone();
            let ticket = p.experimental && active;
            let title_color = if ticket {
                rgb(ink::BLACK).into()
            } else {
                p.ink
            };
            list = list.child(
                ticket_option(
                    action_row(format!("asset-{id}")).when(p.experimental && !active, |s| {
                        s.relative().child(ink::ticket(p.panel, p.panel))
                    }),
                    p,
                    active,
                    p.ink,
                    p.accent_fill,
                )
                .bg(row_selection(p, active && !p.experimental))
                .when(p.experimental, |s| {
                    s.relative()
                        .rounded(px(0.))
                        .px(px(14.))
                        .gap_2()
                        .aria_selected(active)
                        .when(active, |s| s.child(glyph("chevron-right", 17., p.panel)))
                        .when_some(poster::face(&c.shelf, tab, item.id), |s, face| {
                            s.child(avatar(face, if active { 44. } else { 35. }))
                        })
                })
                .py_2()
                .aria_label(item.name.clone())
                .tooltip(move |w, c| {
                    gpui_component::tooltip::Tooltip::new(title.clone()).build(w, c)
                })
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            label(item.name.to_owned(), BODY, title_color)
                                .when(p.experimental, |s| s.font_weight(FontWeight::BOLD))
                                .flex_none()
                                .truncate(),
                        )
                        .child(
                            label(
                                item.summary.lines().next().unwrap_or_default().to_owned(),
                                CAPTION,
                                if ticket { title_color } else { p.muted },
                            )
                            .truncate(),
                        ),
                )
                .when(p.experimental, |s| {
                    s.child(
                        label(
                            format!("{:02}", index + 1),
                            19.,
                            if active { p.panel } else { p.ok },
                        )
                        .font_weight(FontWeight::BLACK)
                        .italic()
                        .flex_none(),
                    )
                })
                .on_click(cx.listener(move |this, _, w, cx| this.select_asset(id.clone(), w, cx))),
            );
        }
        let mut left = col()
            .w(px(if p.experimental {
                (self.content_width(window) * 0.405).clamp(290., 560.)
            } else {
                (self.content_width(window) * 0.29).clamp(160., 270.)
            }))
            .when(p.experimental, |s| s.pl_3())
            .h_full()
            .flex_none()
            .gap_2()
            .when(p.experimental, |s| {
                s.child(
                    row()
                        .relative()
                        .flex_none()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .child(ink::ticket(p.panel, p.ink))
                        .child(label(tab.label(), 16., p.ink).font_weight(FontWeight::BLACK))
                        .child(
                            label(format!("{:02}", items.len()), 18., p.ok)
                                .italic()
                                .font_weight(FontWeight::BLACK),
                        )
                        .child(div().flex_1().h(px(2.)).bg(p.line)),
                )
            })
            .child(search_field(&search, "搜索协作库", p))
            .child(list);
        let right = if let Some(item) = selected {
            self.asset_details(item, window, cx)
        } else {
            let title = if query.is_empty() {
                format!("还没有{}", tab.label())
            } else {
                "没有匹配的条目".into()
            };
            let hint = if !query.is_empty() {
                "试试其他名称或清空搜索。"
            } else {
                match tab {
                    Tab::Roles => "从工作说明开始，保存后即可用于聊天。",
                    Tab::Tools => "选择实际工具，为角色写下使用指引。",
                    Tab::Hooks => "为输入框指定处理角色，或定义工作流规则。",
                    Tab::Teams => "组合已有角色，也可以用一句话起草新成员。",
                    _ => unreachable!(),
                }
            };
            let empty = col().flex_1().min_w_0().items_center();
            if p.experimental && query.is_empty() {
                let compact =
                    self.content_height(window) < 676. || self.content_width(window) < 950.;
                empty
                    .id("empty-shelf")
                    .h_full()
                    .overflow_y_scroll()
                    .child(div().flex_1())
                    .child(poster::empty_cover(tab, compact, p))
                    .child(library_empty(title, hint, compact, p))
                    .child(div().flex_1().flex_grow(2.))
                    .into_any_element()
            } else {
                empty
                    .when(p.experimental, |s| s.bg(p.panel).p_3())
                    .justify_center()
                    .gap_2()
                    .child(label(title, BODY, p.ink))
                    .child(label(hint, BODY, p.muted))
                    .into_any_element()
            }
        };
        // Sharing and deletion must refer to the detail currently visible after filtering.
        self.collection.selected = selected.map(|item| item.id.to_owned());
        if p.experimental && tab != Tab::Tools {
            left = left.child(self.library_generator(window, cx));
        }
        row()
            .items_start()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(if self.content_width(window) < 800. {
                8.
            } else {
                14.
            }))
            .child(left)
            .when(!p.experimental, |s| {
                s.child(div().flex_none().w(px(1.)).h_full().bg(p.line))
            })
            .child(right)
    }

    fn asset_details(&self, item: &Item<'_>, window: &Window, cx: &Context<Self>) -> AnyElement {
        let p = self.palette;
        let c = &self.collection;
        let tab = c.tab;
        let id = item.id.to_owned();
        let mut content = col()
            .id(format!("asset-detail-{id}"))
            .h_full()
            .min_w_0()
            .flex_1()
            .overflow_y_scroll()
            .gap_3()
            .pr_2()
            .pb_4()
            .when(p.experimental, |s| {
                let height = (self.content_height(window) * 0.39).clamp(168., 340.);
                s.bg(p.panel)
                    .px_3()
                    .border_l_2()
                    .border_color(p.ink)
                    .when(!c.deleting, |s| {
                        s.child(poster::asset_cover(item, c, height, p))
                    })
                    .when(c.deleting, |s| s.pt_2())
            });
        let edit = id.clone();
        let duplicate = id.clone();
        content = content.child(
            row()
                .flex_none()
                .flex_wrap()
                .gap_2()
                .when(p.experimental, |s| {
                    s.bg(p.panel).pb_2().border_b_2().border_color(p.ink)
                })
                .child(
                    heading(item.name.to_owned(), p)
                        .when(p.experimental, |s| {
                            s.text_size(px(26.)).line_height(px(32.)).italic().px_1()
                        })
                        .min_w(px(90.))
                        .flex_1()
                        .truncate(),
                )
                .child(
                    button("asset-edit", "编辑", p, p.experimental).on_click(cx.listener(
                        move |this, _, w, cx| {
                            this.edit_asset(tab, Some(edit.clone()), w, cx);
                        },
                    )),
                )
                .child(button("asset-copy", "复制", p, false).on_click(cx.listener(
                    move |this, _, w, cx| this.duplicate_asset(tab, duplicate.clone(), w, cx),
                )))
                .child(
                    icon_button("asset-remove", "trash-2", p)
                        .when(p.experimental, |s| {
                            s.bg(p.selected)
                                .rounded(px(0.))
                                .border_b_2()
                                .border_color(p.accent)
                        })
                        .aria_label(format!("删除{}", item.name))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.select_asset(id.clone(), w, cx);
                            this.collection.deleting = true;
                        })),
                ),
        );
        let refs = c.references(item.id);
        if c.deleting && c.selected.as_deref() == Some(item.id) {
            let id = item.id.to_owned();
            let message = if refs.is_empty() {
                format!("确认从协作库删除「{}」？已保存的副本保留。", item.name)
            } else {
                format!("请先在{}中移除引用，再删除。", refs.join("、"))
            };
            content =
                content.child(
                    row()
                        .flex_none()
                        .flex_wrap()
                        .gap_2()
                        .when(p.experimental, |s| {
                            let title = if refs.is_empty() {
                                "删除确认"
                            } else {
                                "引用中，无法删除"
                            };
                            s.bg(p.soft)
                                .p_3()
                                .border_l_4()
                                .border_color(p.accent_fill)
                                .child(row().w_full().child(ink::chapter(title, p)))
                        })
                        .child(
                            label(message, BODY, p.danger)
                                .flex_1()
                                .min_w_0()
                                .when(p.experimental, |s| s.w_full().flex_none().text_color(p.ink)),
                        )
                        .child(button("asset-keep", "取消", p, false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.collection.deleting = false;
                                cx.notify();
                            },
                        )))
                        .when(refs.is_empty(), |r| {
                            r.child(
                                button("asset-delete", "确认删除", p, p.experimental)
                                    .when(!p.experimental, |s| s.text_color(p.danger))
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.delete_asset(&id, w, cx)
                                    })),
                            )
                        }),
                );
        }
        if matches!(tab, Tab::Roles | Tab::Teams) {
            content = content.child(
                col()
                    .flex_none()
                    .child(self.asset_actions(tab, item.id, cx)),
            );
        }
        let mut details = c.details(item);
        if !refs.is_empty()
            && !(p.experimental && c.deleting && c.selected.as_deref() == Some(item.id))
        {
            details.push(("使用位置", refs.join("、")));
        }
        for (title, text) in details {
            if !text.is_empty() {
                content = content.child(
                    col()
                        .w_full()
                        .min_w_0()
                        .flex_none()
                        .gap_1()
                        .child(if p.experimental {
                            row()
                                .flex_none()
                                .gap_2()
                                .child(
                                    row()
                                        .relative()
                                        .px_3()
                                        .py_1()
                                        .child(ink::ticket(p.ink, p.accent_fill))
                                        .child(
                                            label(title, BODY, p.panel)
                                                .font_weight(FontWeight::BLACK),
                                        ),
                                )
                                .child(div().flex_1().h(px(2.)).bg(p.line))
                        } else {
                            label(title, CAPTION, p.muted).flex_none()
                        })
                        .child(
                            label(text, BODY, p.ink)
                                .w_full()
                                .min_w_0()
                                .flex_none()
                                .when(p.experimental, |s| s.pl_2().py_1()),
                        ),
                );
            }
        }
        if tab == Tab::Teams {
            content = content.child(team_roster(&c.shelf, item.members, p));
        }
        content.into_any_element()
    }
}
