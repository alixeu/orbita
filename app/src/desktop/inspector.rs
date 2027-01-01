use super::{Desktop, ui::*};
use crate::{
    avatars,
    model::{
        Action, Key,
        studio::{
            self, Command as Studio,
            inspector::{self as edit, Command as C, Screen},
        },
    },
};
use edit::matches;
use gpui::{prelude::*, *};
use motion::{Entrance, enter};
use serde_json::Value;

mod delegation;
mod role;
mod sidebar;

#[derive(Default)]
pub(super) struct Inspector {
    pub(super) show_other_duties: bool,
    side_role: String,
    side_scroll: ScrollHandle,
    scroll: ScrollHandle,
    page: String,
    delegates_collapsed: bool,
    hooks_collapsed: bool,
}

impl Inspector {
    pub(super) fn show_associations(&mut self) {
        self.delegates_collapsed = false;
        self.hooks_collapsed = false;
        self.side_scroll = ScrollHandle::new();
    }
}

fn action(cmd: C) -> Action {
    Action::Studio(Studio::Inspector(cmd))
}
fn heading(text: impl Into<SharedString>, p: Palette) -> Div {
    label(text, BODY, p.ink).font_weight(FontWeight::SEMIBOLD)
}
fn note(text: impl Into<SharedString>, p: Palette) -> Div {
    label(text, CAPTION, p.muted)
}
fn block() -> Div {
    col().gap(px(8.)).min_w_0().flex_none()
}
fn contains(values: &Value, item: &str) -> bool {
    values
        .as_array()
        .is_some_and(|ids| ids.iter().any(|v| v == item))
}
fn click(
    id: impl Into<SharedString>,
    p: Palette,
    cmd: C,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    menu_option(action_row(id), p)
        .w_auto()
        .max_w_full()
        .gap(px(8.))
        .py(px(5.))
        .on_click(Desktop::on_click(cx, action(cmd)))
}
fn choice(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    on: bool,
    cmd: C,
    p: Palette,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    let text = text.into();
    click(id, p, cmd, cx)
        .aria_label(text.clone())
        .aria_selected(on)
        .bg(row_selection(p, on))
        .child(glyph(
            if on { "circle-check" } else { "circle" },
            16.,
            if on { p.ink } else { p.faint },
        ))
        .child(label(text, BODY, p.ink).min_w_0())
}
fn role_model(model: &str, thinking: Option<&str>) -> String {
    let model = if model.is_empty() {
        "项目模型"
    } else {
        model
    };
    format!("{model} · {}", thinking.unwrap_or("继承思考强度"))
}

fn self_calls(role: &Value, p: Palette, cx: &mut Context<Desktop>) -> Div {
    let limit = role["self_call_limit"].as_u64().unwrap_or_default();
    let mut controls = row().gap_1().flex_wrap().child(choice(
        "self-call-toggle",
        "允许自调用",
        limit > 0,
        C::SelfCall(if limit == 0 { 1 } else { 0 }),
        p,
        cx,
    ));
    if limit > 0 {
        for n in 1..=3 {
            controls = controls.child(choice(
                format!("self-call-{n}"),
                format!("{n} 次"),
                limit == u64::from(n),
                C::SelfCall(n),
                p,
                cx,
            ));
        }
    }
    col().gap_1().child(controls).child(note(
        if limit == 0 {
            "已关闭。引用自身不会开启自调用。".to_owned()
        } else {
            format!("同一条委派链最多再次调用本角色 {limit} 次。经其他角色转交也计入，平行分支分别计数。")
        },
        p,
    ))
}

fn btn(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    cmd: C,
    p: Palette,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    button(id, text, p, false).on_click(Desktop::on_click(cx, action(cmd)))
}
fn icon(
    id: impl Into<SharedString>,
    name: &str,
    cmd: C,
    p: Palette,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    icon_button(id, name, p).on_click(Desktop::on_click(cx, action(cmd)))
}
fn segment(
    id: impl Into<SharedString>,
    text: &'static str,
    selected: bool,
    cmd: C,
    p: Palette,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    click(id, p, cmd, cx)
        .aria_label(text)
        .aria_selected(selected)
        .justify_center()
        .flex_1()
        .bg(row_selection(p, selected))
        .child(
            label(text, BODY, if selected { p.ink } else { p.muted })
                .font_weight(FontWeight::MEDIUM),
        )
}
fn tabs(p: Palette) -> Div {
    row()
        .gap(px(2.))
        .bg(p.well)
        .p(px(3.))
        .rounded(px(FIELD_RADIUS))
        .flex_none()
}

impl Desktop {
    fn inspector_field(
        &mut self,
        key: Key,
        title: &str,
        hint: &str,
        multi: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        col()
            .gap_1()
            .flex_none()
            .child(heading(title.to_owned(), self.palette))
            .child(self.field(key, hint, multi, w, cx))
    }
    pub(super) fn inspector_overlay(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = self.palette;
        let s = &self.model.studio.inspector;
        let screen = s.screen;
        let web = edit::web(&s.role);
        let (title, save, back) = match screen {
            Screen::None => {
                self.inspector.page.clear();
                return None;
            }
            Screen::Role => (
                if s.new {
                    "添加角色"
                } else {
                    "编辑角色"
                },
                Some((
                    if s.new && !s.source.is_empty() {
                        "下一步 · 委派条件"
                    } else if s.new {
                        "添加角色"
                    } else {
                        "完成"
                    },
                    C::Save,
                )),
                false,
            ),
            Screen::Faces => ("选择头像", None, true),
            Screen::Mention => ("引用角色", None, true),
            Screen::ConfirmWeb => (
                if web {
                    "关闭公开检索？"
                } else {
                    "切换为公开检索员？"
                },
                Some((
                    if web {
                        "关闭公开检索"
                    } else {
                        "启用公开检索"
                    },
                    C::ConfirmWeb,
                )),
                true,
            ),
            Screen::Delete => ("从角色池移除？", Some(("确认移除", C::ConfirmDelete)), true),
            Screen::Connect => ("添加关系", None, false),
            Screen::Call => (
                "按需委派",
                Some((
                    if s.disconnect {
                        "断开关系"
                    } else if s.remove {
                        "移除说明"
                    } else if self.model.proposed_prompt().ok() != s.preview {
                        "刷新预览"
                    } else {
                        "采纳修改"
                    },
                    C::Save,
                )),
                true,
            ),
            Screen::Delivery => ("交付规则", Some(("应用规则", C::Save)), false),
            Screen::Reviewers => ("选择独立复核人", None, true),
        };
        let compact = matches!(screen, Screen::ConfirmWeb | Screen::Delete);
        let fit_content = compact || screen == Screen::Delivery;
        let mut head = row()
            .px(px(PAGE_PAD))
            .gap_2()
            .pt(px(SECTION_GAP))
            .flex_none();
        if back {
            head =
                head.child(icon("inspector-back", "arrow-left", C::Back, p, cx).aria_label("返回"));
        }
        head = head
            .child(
                label(title, 17., p.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_none(),
            )
            .child(div().flex_1())
            .when(
                !s.new
                    && matches!(
                        screen,
                        Screen::Role | Screen::Mention | Screen::Faces | Screen::ConfirmWeb
                    ),
                |v| v.child(note(format!("@{}", s.id), p).min_w_0().truncate()),
            )
            .child(
                icon(
                    "inspector-close",
                    "x",
                    if back && screen != Screen::Call {
                        C::Back
                    } else {
                        C::Close
                    },
                    p,
                    cx,
                )
                .aria_label("关闭"),
            );
        let mut foot = row()
            .gap_2()
            .px(px(PAGE_PAD))
            .flex_none()
            .pt(px(10.))
            .pb(px(SECTION_GAP));
        if screen == Screen::Role && !s.new && s.id != self.model.studio.design().ok()?.entry() {
            foot =
                foot.child(btn("remove-role", "移除角色", C::Delete, p, cx).text_color(p.danger));
        }
        foot = foot.child(div().flex_1()).child(btn(
            "inspector-cancel",
            "取消",
            if back && screen != Screen::Call {
                C::Back
            } else {
                C::Close
            },
            p,
            cx,
        ));
        let has_footer = save.is_some();
        if let Some((caption, cmd)) = save {
            foot = foot.child(
                button("inspector-submit", caption, p, screen != Screen::Delete)
                    .when(screen == Screen::Delete, |v| {
                        v.text_color(p.danger).font_weight(FontWeight::SEMIBOLD)
                    })
                    .on_click(Desktop::on_click(cx, action(cmd))),
            );
        }
        let error = s.error.clone();
        let key = format!("inspector-{screen:?}-{}-{}-{}", s.id, s.tab, s.source);
        if key != self.inspector.page {
            self.inspector.page = key.clone();
            self.inspector.scroll = ScrollHandle::new();
        }
        let mut fixed = col().flex_none().gap_2().px(px(PAGE_PAD));
        let content = match screen {
            Screen::Role => {
                let tab = s.tab;
                fixed = fixed.pt(px(12.)).child(
                    tabs(p).children(
                        ["角色", "公开检索", "协作关系"]
                            .into_iter()
                            .enumerate()
                            .map(|(i, t)| {
                                segment(format!("role-tab-{i}"), t, i == tab, C::Tab(i), p, cx)
                            }),
                    ),
                );
                match tab {
                    1 => self.role_search(cx),
                    2 => self.role_delegates(cx),
                    _ => self.role_identity(w, cx),
                }
            }
            Screen::ConfirmWeb => {
                let message = if web {
                    "将移除 web_search 和返回前的引用核验。请同时核对角色说明与委派条件。"
                } else {
                    "只接收独立公开问题，不传项目文件、代码或内部链接。公开检索回合不发起委派，启用后会清除自调用上限。"
                };
                block().child(note(message, p))
            }
            Screen::Delete => block()
                .child(row().gap_3().child(avatar(s.face, 44.)).child(heading(
                    format!("{}  @{}", self.model.value(edit::NAME), s.id),
                    p,
                )))
                .child(note(
                    "会一起移除该角色的指令、检索配置和所属规则。可在画布上撤销。",
                    p,
                )),
            Screen::Call => self.delegation_form(w, cx),
            Screen::Delivery => self.delivery_form(cx),
            Screen::Connect | Screen::Mention | Screen::Faces | Screen::Reviewers => {
                let hint = if screen == Screen::Faces {
                    "搜索头像名称"
                } else {
                    "搜索角色名称、ID 或擅长的工作"
                };
                fixed = fixed
                    .pt(px(12.))
                    .child(self.field(edit::QUERY, hint, false, w, cx));
                if screen == Screen::Faces {
                    self.face_picker(cx)
                } else {
                    self.role_picker(cx)
                }
            }
            Screen::None => return None,
        };
        let mut sheet = sheet(p)
            .w(px(if compact {
                460.
            } else if screen == Screen::Faces {
                668.
            } else {
                620.
            }))
            .max_w(relative(0.96))
            .overflow_hidden()
            .when(fit_content, |v| v.max_h(relative(0.94)))
            .when(!fit_content, |v| {
                let v = v.h(relative(0.94));
                if screen == Screen::Connect {
                    v.max_h(rems(31.))
                } else {
                    v.max_h(px(790.))
                }
            })
            .child(head)
            .child(fixed)
            .child(
                col()
                    .id(SharedString::from(key))
                    .track_scroll(&self.inspector.scroll)
                    .min_h_0()
                    .when(!fit_content, |v| v.flex_1())
                    .overflow_y_scroll()
                    .px(px(PAGE_PAD))
                    .py(px(SECTION_GAP))
                    .child(enter(
                        content.flex_none(),
                        "inspector-content",
                        Entrance::Content,
                    )),
            );
        if !error.is_empty() {
            sheet = sheet.child(
                div()
                    .id("inspector-error")
                    .max_h(px(75.))
                    .overflow_y_scroll()
                    .px(px(PAGE_PAD))
                    .py_2()
                    .flex_none()
                    .child(label(error, 12., p.danger)),
            );
        }
        if has_footer {
            sheet = sheet.child(foot);
        }
        Some(
            row()
                .absolute()
                .inset_0()
                .size_full()
                .occlude()
                .justify_center()
                .bg(p.scrim)
                .child(enter(sheet, "inspector-sheet", Entrance::Popover))
                .into_any_element(),
        )
    }
}
