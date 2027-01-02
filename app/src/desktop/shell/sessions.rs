//! A project-scoped, read-only index. Opening a chat is deliberately
//! separate from resuming an interrupted turn, which requires confirmation.
use super::*;
use crate::desktop::{
    live::compact_id,
    sidebar::{project_label, roster},
};

impl Desktop {
    pub(in crate::desktop) fn session_index_open(&self) -> bool {
        self.search.is_some() && self.shell.sessions
    }

    pub(super) fn session_switch(&self, cx: &Context<Self>) -> Stateful<Div> {
        let p = self.palette;
        let count = self.model.library.recent().len();
        if let Some(busy) = self.model.busy() {
            return button_enabled("strip-sessions", "切换会话", p, false, false).tooltip(
                move |w, c| {
                    gpui_component::tooltip::Tooltip::new(format!("{busy}，完成后可切换会话"))
                        .build(w, c)
                },
            );
        }
        let open = self.session_index_open();
        let face = if open { p.ink } else { p.ok };
        menu_option(
            action_row("strip-sessions")
                .relative()
                .child(ink::ticket(face, p.panel)),
            p,
        )
        .aria_label("切换会话")
        .aria_expanded(open)
        .w_auto()
        .h(px(34.))
        .px_3()
        .gap_1()
        .child(glyph("message-circle", 16., p.panel))
        .child(label("切换会话", BODY, p.panel).font_weight(FontWeight::BLACK))
        .when(count > 0, |s| {
            s.child(label(count.to_string(), BODY, p.panel).font_weight(FontWeight::BLACK))
        })
        .child(glyph(
            if open { "chevron-up" } else { "chevron-down" },
            13.,
            p.panel,
        ))
        .tooltip(|w, c| {
            gpui_component::tooltip::Tooltip::new("查看与切换当前项目的会话").build(w, c)
        })
        .on_click(cx.listener(|this, _, w, cx| this.open_search(true, w, cx)))
    }

    pub(super) fn session_header(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let library = &self.model.library;
        let project = library
            .project()
            .map(|path| project_label(path, &library.projects()));
        let count = library.recent().len();
        let title = project.clone().unwrap_or_else(|| "未选择项目".into());
        row()
            .relative()
            .w_full()
            .min_h(px(76.))
            .flex_none()
            .overflow_hidden()
            .px(px(12.))
            .py(px(8.))
            .gap(px(12.))
            .bg(p.panel)
            .child(ink::print(move |w, o, width, h| {
                ink::polygon(
                    w,
                    o,
                    p.accent_fill,
                    &[(0., 0.), (105., 0.), (61., h), (0., h)],
                );
                ink::polygon(w, o, p.ink, &[(0., 0.), (88., 0.), (52., h - 5.), (0., h)]);
                ink::screen(
                    w,
                    o + point(px(width), px(0.)),
                    -190.,
                    h,
                    p.ink.opacity(0.24),
                );
            }))
            .child(match &project {
                Some(name) => roster::project_pass(name, 52., p),
                None => row()
                    .w(px(58.))
                    .justify_center()
                    .child(glyph("folder", 30., p.panel)),
            })
            .child(
                col()
                    .pl(px(16.))
                    .flex_1()
                    .min_w_0()
                    .child(
                        label(
                            format!("切换会话    /    最近 {count} 个会话"),
                            CAPTION,
                            p.ok,
                        )
                        .font_weight(FontWeight::BOLD),
                    )
                    .child(
                        label(title.clone(), 21., p.ink)
                            .font_weight(FontWeight::BLACK)
                            .line_clamp(2)
                            .id("session-project-title")
                            .tooltip(move |w, c| {
                                gpui_component::tooltip::Tooltip::new(title.clone()).build(w, c)
                            }),
                    ),
            )
            .child(
                menu_option(
                    action_row("switch-new")
                        .relative()
                        .child(ink::ticket(p.ok, p.ink)),
                    p,
                )
                .aria_label("新建会话")
                .w_auto()
                .h(px(36.))
                .gap_1()
                .px(px(14.))
                .child(glyph("plus", 16., p.panel))
                .child(label("新建会话", BODY, p.panel).font_weight(FontWeight::BLACK))
                .on_click(Desktop::on_click(cx, Action::NewChat)),
            )
    }

    pub(super) fn session_row(
        &self,
        i: usize,
        id: &str,
        title: String,
        selected: bool,
    ) -> Stateful<Div> {
        let p = self.palette;
        let current = self.model.talk.as_ref().is_some_and(|chat| chat.id == id);
        let status = if current && self.model.chat_submission().is_some() {
            Some("工作中".to_owned())
        } else if current && !self.model.pending(Page::Chat).is_empty() {
            Some("待答复".to_owned())
        } else {
            self.sidebar.chat_age(id)
        };
        let text = if selected { p.panel } else { p.ink };
        let meta = if selected { rgb(0x006455).into() } else { p.ok };
        let hint = format!("{title}\n{id}");
        menu_option(
            row()
                .id(("session-row", i))
                .relative()
                .child(roster::blade(selected, p)),
            p,
        )
        .aria_label(if current {
            format!("当前会话 · {title}")
        } else {
            title.clone()
        })
        .aria_selected(selected)
        .tooltip(move |w, c| gpui_component::tooltip::Tooltip::new(hint.clone()).build(w, c))
        .min_h(px(64.))
        .py(px(8.))
        .gap(px(12.))
        .pl(px(26.))
        .pr(px(22.))
        .rounded(px(0.))
        .child(roster::serial(
            i,
            33.,
            if selected { p.accent_fill } else { p.ink },
        ))
        .child(
            col()
                .flex_1()
                .min_w_0()
                .child(
                    label(title, 15., text)
                        .font_weight(FontWeight::BLACK)
                        .line_clamp(2),
                )
                .child(
                    row()
                        .gap_2()
                        .when(current, |s| {
                            s.child(
                                label("当前", CAPTION, p.panel)
                                    .font_weight(FontWeight::BLACK)
                                    .bg(p.ok)
                                    .px_1()
                                    .flex_none(),
                            )
                        })
                        .child(
                            label(format!("#{}", compact_id(id)), CAPTION, text)
                                .min_w_0()
                                .truncate(),
                        )
                        .when_some(status, |s, status| {
                            s.child(
                                label(status, CAPTION, meta)
                                    .font_weight(FontWeight::BOLD)
                                    .flex_none(),
                            )
                        }),
                ),
        )
        .child(glyph(
            if selected {
                "corner-down-left"
            } else {
                "chevron-right"
            },
            18.,
            text,
        ))
    }

    pub(super) fn session_footer(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        row()
            .gap_2()
            .w_full()
            .flex_none()
            .border_t_1()
            .border_color(p.line)
            .pt_2()
            .child(glyph("folder-open", 16., p.ok))
            .child(label("其他项目的会话", CAPTION, p.ink).flex_1())
            .child(
                button("switch-projects", "项目与历史", p, false)
                    .bg(p.panel)
                    .text_color(p.ok)
                    .child(glyph("chevron-right", 14., p.ok))
                    .on_click(cx.listener(|this, _, w, c| {
                        this.close_menu(w, c);
                        if !this.sidebar_open() {
                            this.toggle_sidebar(w, c);
                        }
                    })),
            )
    }
}
