use super::{
    Desktop,
    board::{cutout, lettering, portrait},
    ui::*,
};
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
    label(text, BODY, p.ink).font_weight(if p.experimental {
        FontWeight::BOLD
    } else {
        FontWeight::SEMIBOLD
    })
}
fn paper_title(title: impl Into<SharedString>, size: f32, p: Palette) -> Div {
    row()
        .relative()
        .min_w_0()
        .px_3()
        .py_1()
        .child(ink::ticket(p.ink, p.accent_fill))
        .child(
            label(title, size, p.panel)
                .italic()
                .font_weight(FontWeight::BLACK)
                .min_w_0()
                .truncate(),
        )
}
// Keep the role visible when a long form scrolls. Atlas faces are 128 px
// squares; only the matching cutout may be enlarged into the full bleed.
pub(super) fn folio(
    width: f32,
    face: Option<usize>,
    word: &'static str,
    name: &str,
    detail: &str,
    p: Palette,
) -> Div {
    let mut art = col()
        .relative()
        .min_h_0()
        .flex_1()
        .overflow_hidden()
        .justify_center()
        .items_center()
        .child(ink::print(move |w, o, x, y| {
            let center = o + point(px(x * 0.53), px(y * 0.46));
            for i in (1..=11).rev() {
                ink::star(
                    w,
                    center,
                    x * i as f32 * 0.23,
                    -0.32,
                    if i % 2 == 1 { ink::PAPER } else { ink::BLACK },
                );
            }
            ink::polygon(
                w,
                o,
                p.accent_fill,
                &[
                    (0., 0.),
                    (x * 0.86, 0.),
                    (x * 0.22, y * 0.14),
                    (x * 0.39, y * 0.12),
                    (0., y * 0.43),
                ],
            );
            ink::screen(w, o, x * 0.72, y * 0.25, p.panel.alpha(0.65));
        }));
    let side = width * 1.25;
    if let Some(cut) = face.and_then(|index| cutout(index, side, 0., 0.)) {
        art = art
            .justify_end()
            .child(div().relative().flex_none().size(px(side)).child(cut));
    } else {
        let mut pass = col()
            .relative()
            .w_full()
            .flex_none()
            .items_center()
            .gap_2()
            .py(px(28.))
            .child(ink::print(move |w, o, x, y| {
                ink::polygon(w, o, p.ink, &[(0., 20.), (x, 0.), (x, y - 14.), (0., y)]);
                ink::polygon(
                    w,
                    o,
                    p.panel,
                    &[(0., 25.), (x, 4.), (x, y - 19.), (0., y - 4.)],
                );
                ink::screen(
                    w,
                    o + point(px(x), px(14.)),
                    -x * 0.57,
                    y * 0.59,
                    p.ink.alpha(0.28),
                );
                ink::star(
                    w,
                    o + point(px(x * 0.24), px(y * 0.31)),
                    38.,
                    -0.2,
                    0x00f5d6,
                );
            }));
        if let Some(index) = face {
            pass = pass.child(div().p_1().bg(p.ink).child(avatar(index, 104.)));
        }
        art = art.child(
            pass.child(lettering(word, width * 0.22, p.ink)).child(
                row()
                    .relative()
                    .max_w_full()
                    .px_3()
                    .py_1()
                    .child(ink::ticket(p.ok, p.ink))
                    .child(
                        label(face.map_or("WORKFLOW", avatars::name), 16., p.panel)
                            .font_weight(FontWeight::BLACK)
                            .min_w_0()
                            .truncate(),
                    ),
            ),
        );
    }
    col()
        .w(px(width))
        .h_full()
        .flex_none()
        .bg(p.panel)
        .overflow_hidden()
        .child(art.child(ink::print(move |w, o, x, y| {
            ink::polygon(
                w,
                o,
                p.accent_fill,
                &[
                    (0., y),
                    (x, y * 0.73),
                    (x * 0.74, y * 0.86),
                    (x, y * 0.81),
                    (x, y),
                ],
            );
            ink::screen(w, o + point(px(x), px(y)), -x * 0.62, -y * 0.19, p.panel);
            ink::polygon(w, o, p.ink, &[(0., y - 6.), (x, y - 24.), (x, y), (0., y)]);
            ink::polygon(
                w,
                o,
                p.panel,
                &[(0., y - 1.), (x, y - 18.), (x, y), (0., y)],
            );
        })))
        .child(
            col()
                .flex_none()
                .gap_1()
                .px_3()
                .py_2()
                .child(paper_title(name.to_owned(), 23., p))
                .child(
                    label(detail.to_owned(), BODY, p.ok)
                        .font_weight(FontWeight::BOLD)
                        .truncate(),
                ),
        )
}

fn masthead(screen: Screen, p: Palette) -> Div {
    let chapter = match screen {
        Screen::Faces => "CAST",
        Screen::Mention | Screen::Connect => "LINK",
        Screen::ConfirmWeb => "WEB",
        Screen::Delete => "CUT",
        Screen::Call => "CALL",
        Screen::Delivery | Screen::Reviewers => "REVIEW",
        Screen::Role | Screen::None => "ROLE",
    };
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .bg(p.panel)
        .child(ink::print(move |w, o, x, h| {
            ink::polygon(
                w,
                o,
                p.accent_fill,
                &[(0., 0.), (x * 0.55, 0.), (x * 0.35, h), (0., h)],
            );
            ink::screen(w, o, x * 0.43, h, p.panel.alpha(0.45));
            ink::polygon(
                w,
                o,
                p.ink,
                &[(x * 0.57, 0.), (x * 0.61, 0.), (x * 0.31, h)],
            );
            ink::screen(w, o + point(px(x), px(h)), -x * 0.5, -h, p.accent_fill);
        }))
        .child(
            label(chapter, 40., p.ink.alpha(0.15))
                .absolute()
                .left(relative(0.56))
                .top(px(-3.))
                .italic()
                .font_weight(FontWeight::BLACK),
        )
        .child(ink::rule())
}

fn section(title: &'static str, p: Palette) -> Div {
    if !p.experimental {
        return heading(title, p);
    }
    row()
        .gap_2()
        .flex_none()
        .child(paper_title(title, 15., p).flex_none())
        .child(divider(p).w_auto().flex_1())
}

fn role_strip(face: usize, name: &str, title: &'static str, p: Palette) -> Div {
    row()
        .relative()
        .flex_none()
        .min_w_0()
        .gap_2()
        .px_3()
        .py_1()
        .child(ink::stage("", true))
        .child(portrait(face, 72.))
        .child(
            col()
                .min_w_0()
                .flex_1()
                .items_start()
                .gap_1()
                .child(
                    label(title, CAPTION, p.ink)
                        .bg(p.panel)
                        .px_2()
                        .font_weight(FontWeight::BOLD),
                )
                .when(!name.trim().is_empty(), |v| {
                    v.child(paper_title(name.to_owned(), 18., p).max_w_full())
                }),
        )
}

fn role_face(face: usize, size: f32, p: Palette) -> AnyElement {
    if p.experimental {
        portrait(face, size * 1.25)
    } else {
        avatar(face, size)
    }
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
        .when(p.experimental, |v| {
            v.rounded_none()
                .border_l_2()
                .border_color(if on { p.ink } else { p.line })
        })
        .aria_label(text.clone())
        .aria_selected(on)
        .bg(if p.experimental && !on {
            p.card
        } else {
            row_selection(p, on)
        })
        .child(glyph(
            if on { "circle-check" } else { "circle" },
            16.,
            if on { p.ink } else { p.faint },
        ))
        .child(
            label(text, BODY, p.ink)
                .min_w_0()
                .when(p.experimental && on, |v| v.font_weight(FontWeight::BOLD)),
        )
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
    ticket_option(action_row(id), p, selected, p.ink, p.accent_fill)
        .w_auto()
        .py(px(5.))
        .gap(px(8.))
        .on_click(Desktop::on_click(cx, action(cmd)))
        .aria_label(text)
        .aria_selected(selected)
        .justify_center()
        .flex_1()
        .bg(row_selection(p, selected))
        .when(p.experimental, |s| s.rounded_none().min_h(px(36.)))
        .child(
            label(
                text,
                BODY,
                if selected && p.experimental {
                    p.panel
                } else if selected {
                    p.ink
                } else {
                    p.muted
                },
            )
            .font_weight(if p.experimental {
                FontWeight::BLACK
            } else {
                FontWeight::MEDIUM
            })
            .when(p.experimental, |v| v.italic().text_size(rems(15. / BODY))),
        )
}
fn tabs(p: Palette) -> Div {
    row()
        .gap(px(2.))
        .bg(p.well)
        .p(px(3.))
        .rounded(px(if p.experimental { 0. } else { FIELD_RADIUS }))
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
        let cover = if p.experimental
            && !fit_content
            && (matches!(
                screen,
                Screen::Role | Screen::Faces | Screen::Mention | Screen::Call
            ) || self.model.studio.design().ok()?.role(&s.source).is_object())
        {
            let width = (f32::from(w.viewport_size().width) * 0.325).clamp(242., 368.);
            let d = self.model.studio.design().ok()?;
            let pending = self.model.value(edit::NAME).trim();
            let (face, name, detail, word) = match screen {
                Screen::Role | Screen::Faces | Screen::Mention => (
                    s.face,
                    if pending.is_empty() { title } else { pending },
                    self.model.value(edit::ID).trim(),
                    "ROLE",
                ),
                Screen::Call => (
                    s.face,
                    s.role["name"].as_str().unwrap_or(&s.id),
                    s.id.as_str(),
                    "CALL",
                ),
                _ => (
                    d.face(&s.source),
                    d.label(&s.source),
                    s.source.as_str(),
                    "FROM",
                ),
            };
            let identity = if detail.is_empty() {
                avatars::name(face).to_owned()
            } else {
                format!("@{detail}")
            };
            let cover = folio(width, Some(face), word, name, &identity, p);
            Some(if screen == Screen::Role && s.tab == 0 {
                click("edit-avatar", p, C::Faces, cx)
                    .aria_label("更换角色头像")
                    .focus_visible(move |s| s.border_2().border_color(p.focus))
                    .relative()
                    .p_0()
                    .w(px(width))
                    .h_full()
                    .rounded_none()
                    .child(cover)
                    .child(
                        row()
                            .absolute()
                            .top(px(12.))
                            .left(px(12.))
                            .bg(p.panel)
                            .px_2()
                            .py_1()
                            .gap_1()
                            .child(glyph("pencil", 14., p.ok))
                            .child(heading("更换头像", p).text_color(p.ok)),
                    )
                    .into_any_element()
            } else {
                cover.into_any_element()
            })
        } else {
            None
        };
        let mut head = row()
            .px(px(PAGE_PAD))
            .gap_2()
            .pt(px(SECTION_GAP))
            .when(p.experimental, |v| {
                v.relative()
                    .py(px(10.))
                    .pb(px(14.))
                    .when(cover.is_none(), |v| v.child(masthead(screen, p)))
                    .when(cover.is_some(), |v| v.bg(p.panel).child(ink::rule()))
            })
            .flex_none();
        if back {
            head = head.child(
                icon("inspector-back", "arrow-left", C::Back, p, cx)
                    .when(p.experimental, |v| v.bg(p.panel))
                    .aria_label("返回"),
            );
        }
        head = head
            .child(if p.experimental {
                paper_title(title, 21., p).flex_none()
            } else {
                label(title, 17., p.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_none()
            })
            .child(div().flex_1())
            .when(
                cover.is_none()
                    && !s.new
                    && matches!(
                        screen,
                        Screen::Role | Screen::Mention | Screen::Faces | Screen::ConfirmWeb
                    ),
                |v| {
                    v.child(
                        note(format!("@{}", s.id), p)
                            .when(p.experimental, |v| v.bg(p.panel).px_1().text_color(p.ink))
                            .min_w_0()
                            .truncate(),
                    )
                },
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
                .when(p.experimental, |v| v.bg(p.panel))
                .aria_label("关闭"),
            );
        let mut foot = row()
            .gap_2()
            .px(px(PAGE_PAD))
            .flex_none()
            .pt(px(10.))
            .pb(px(SECTION_GAP))
            .when(p.experimental, |v| {
                v.bg(p.panel).border_t_2().border_color(p.ink).pb(px(10.))
            });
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
                block()
                    .when(p.experimental, |v| {
                        v.child(role_strip(
                            s.face,
                            self.model.value(edit::NAME),
                            "公开检索",
                            p,
                        ))
                    })
                    .child(note(message, p))
            }
            Screen::Delete => block()
                .child(
                    row()
                        .gap_3()
                        .child(role_face(s.face, 44., p))
                        .child(heading(
                            format!("{}  @{}", self.model.value(edit::NAME), s.id),
                            p,
                        )),
                )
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
            .w(px(if cover.is_some() {
                1010.
            } else if compact {
                460.
            } else if screen == Screen::Faces {
                668.
            } else if p.experimental {
                686.
            } else {
                620.
            }))
            .max_w(relative(0.96))
            .overflow_hidden()
            .when(fit_content, |v| v.max_h(relative(0.94)))
            .when(!fit_content, |v| {
                let v = v.h(relative(0.94));
                if screen == Screen::Connect && !p.experimental {
                    v.max_h(rems(31.))
                } else {
                    v.max_h(px(790.))
                }
            });
        let scroll = col()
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
            ));
        sheet = if let Some(cover) = cover {
            sheet.bg(p.panel).child(
                div()
                    .flex()
                    .flex_row()
                    .min_h_0()
                    .flex_1()
                    .child(cover)
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .border_l_2()
                            .border_color(p.ink)
                            .child(head)
                            .child(fixed)
                            .child(scroll),
                    ),
            )
        } else {
            sheet.child(head).child(fixed).child(scroll)
        };
        if !error.is_empty() {
            sheet = sheet.child(
                div()
                    .id("inspector-error")
                    .max_h(px(75.))
                    .overflow_y_scroll()
                    .px(px(PAGE_PAD))
                    .py_2()
                    .flex_none()
                    .when(p.experimental, |v| {
                        v.bg(p.soft).border_l_4().border_color(p.danger)
                    })
                    .child(label(error, CAPTION, p.danger)),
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
