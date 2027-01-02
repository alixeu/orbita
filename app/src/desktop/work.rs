use super::{Desktop, board::lettering as ledger_type, ui::*};
use crate::model::{
    Action, Key, Page,
    conversation::{self, Command as ChatAction, View},
    tracking::{Command as Track, Integration},
};
use gpui::{prelude::*, *};
use std::path::PathBuf;

mod chat;
mod decision;
mod history;
mod launch;
mod models;
mod todos;

#[derive(Default)]
pub(super) struct Work {
    messages: ScrollHandle,
    first_message: usize,
    info_anchor: Point<Pixels>,
    pub(super) composer_menu: Option<Point<Pixels>>,
    team_prompt: Option<String>,
    submission: Option<String>,
    last_turn: Option<(PathBuf, String, usize)>,
}

impl Desktop {
    pub(super) fn work_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.model.page != Page::Chat
            || !matches!(self.model.conversation.view, View::Messages | View::Status)
        {
            self.work.submission = None;
        }
        if !matches!(self.model.conversation.view, View::Team { .. }) {
            self.work.team_prompt = None;
        }
        match self.model.page {
            Page::Chat => self.chat_work(window, cx),
            Page::Launch => self.launch_work(window, cx),
            Page::History => self.history_work(window, cx),
            Page::Decision => self.decision_work(window, cx),
            _ => div().into_any_element(),
        }
    }

    fn work_button(
        &self,
        id: impl Into<SharedString>,
        title: impl Into<SharedString>,
        primary: bool,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.work_control(id, title, primary, Some(action), cx)
    }

    fn work_control(
        &self,
        id: impl Into<SharedString>,
        title: impl Into<SharedString>,
        primary: bool,
        action: Option<Action>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let action = action.filter(|_| self.model.busy().is_none());
        let item = button_enabled(id, title, self.palette, primary, action.is_some());
        if let Some(action) = action {
            item.on_click(Desktop::on_click(cx, action))
        } else {
            item
        }
    }

    fn work_link(
        &self,
        id: &'static str,
        title: impl Into<SharedString>,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.work_button(id, title, false, action, cx)
            .px(px(6.))
            .bg(transparent_black())
            .when(self.model.busy().is_none(), |link| {
                link.text_color(self.palette.accent)
            })
    }

    fn work_header(
        &self,
        name: &str,
        title: &'static str,
        subtitle: impl Into<SharedString>,
    ) -> Div {
        let p = self.palette;
        row()
            .flex_none()
            .px(px(PAGE_PAD))
            .py(px(12.))
            .gap_2()
            .when(p.experimental, |s| {
                s.child(
                    row()
                        .relative()
                        .px_3()
                        .h(px(30.))
                        .gap_1()
                        .child(ink::ticket(p.ink, p.accent_fill))
                        .child(glyph(name, 16., p.panel))
                        .child(section(title, p).text_color(p.panel)),
                )
            })
            .when(!p.experimental, |s| {
                s.child(glyph(name, 16., p.muted)).child(section(title, p))
            })
            .child(
                label(subtitle, CAPTION, p.muted)
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
    }

    fn work_project(&self) -> String {
        self.model
            .library
            .project()
            .map_or_else(|| "尚未选择项目".into(), |path| path.display().to_string())
    }

    fn project_picker(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let project = self.model.library.project();
        let name = project.and_then(|path| path.file_name()).map_or_else(
            || "项目目录".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        col()
            .gap_2()
            .flex_shrink_0()
            .child(
                row()
                    .gap_2()
                    .child(glyph("folder", 15., p.muted))
                    .child(section(name, p).flex_1().min_w_0().truncate())
                    .child(self.work_link(
                        "work-project",
                        if project.is_some() {
                            "更换"
                        } else {
                            "选择目录"
                        },
                        Action::ChooseFolder,
                        cx,
                    )),
            )
            .child(label(self.work_project(), CAPTION, p.muted))
    }
}

fn layout(header: Div, main: impl IntoElement, side: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(col().flex_1().min_w_0().min_h_0().child(header).child(main))
        .child(
            col()
                .w(relative(0.30))
                .min_w(px(238.))
                .max_w(px(320.))
                .flex_none()
                .min_h_0()
                .child(side),
        )
        .into_any_element()
}

fn inspector(id: &'static str, p: Palette) -> Stateful<Div> {
    scroll(id)
        .border_l_1()
        .border_color(p.line)
        .p(px(SECTION_GAP))
        .gap(px(12.))
}

fn scroll(id: impl Into<SharedString>) -> Stateful<Div> {
    col()
        .id(id.into())
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .p(px(PAGE_PAD))
        .gap(px(SECTION_GAP))
}

fn section(title: impl Into<SharedString>, p: Palette) -> Div {
    label(title, BODY, p.ink)
        .font_weight(FontWeight::SEMIBOLD)
        .when(p.experimental, |s| s.font_weight(FontWeight::BLACK))
        .flex_shrink_0()
}

fn work_ticket(text: impl Into<SharedString>, size: f32, paper: Hsla, p: Palette) -> Div {
    div()
        .relative()
        .max_w_full()
        .flex_shrink_0()
        .px_3()
        .py_1()
        .child(ink::ticket(paper, p.accent_fill))
        .child(
            label(text, size, p.panel)
                .font_weight(FontWeight::BLACK)
                .italic(),
        )
}

// Keep the artwork behind the content and independent of its hit regions.
fn ledger_art(p: Palette) -> Div {
    ink::print(move |window, origin, w, h| {
        let mut cut = |color, points: &[(f32, f32)]| {
            let points = points
                .iter()
                .map(|(x, y)| (w * x, h * y))
                .collect::<Vec<_>>();
            ink::polygon(window, origin, color, &points);
        };
        cut(p.panel, &[(0., 0.), (1., 0.), (1., 1.), (0., 1.)]);
        for i in 0..9 {
            let x = 0.32 + i as f32 * 0.094;
            cut(
                p.ink,
                &[
                    (x, 0.),
                    (x + 0.048, 0.),
                    (x - 0.26, 0.54),
                    (x + 0.12, 1.),
                    (x + 0.045, 1.),
                    (x - 0.34, 0.56),
                ],
            );
        }
        cut(
            p.accent_fill,
            &[(0., 0.), (0.53, 0.), (0.39, 0.38), (0.47, 0.34), (0., 1.)],
        );
        cut(p.accent_fill, &[(0.31, 1.), (1., 0.52), (1., 1.)]);
        ink::screen(
            window,
            origin + point(px(w), px(h)),
            -w * 0.54,
            -h * 0.33,
            p.panel,
        );
        ink::star(
            window,
            origin + point(px(w * 0.84), px(h * 0.19)),
            w.min(h) * 0.13,
            -1.2,
            ink::BLACK,
        );
        ink::star(
            window,
            origin + point(px(w * 0.84), px(h * 0.19)),
            w.min(h) * 0.095,
            -1.2,
            0x62efda,
        );
    })
}

fn work_stage(title: &'static str) -> Div {
    col()
        .relative()
        .flex_none()
        .overflow_hidden()
        .child(ink::stage(title, true))
        .child(ink::rule())
}

fn separator(p: Palette) -> Div {
    divider(p)
}

fn footer(p: Palette) -> Div {
    row()
        .gap_2()
        .px(px(PAGE_PAD))
        .py(px(12.))
        .border_t_1()
        .border_color(p.line)
        .flex_shrink_0()
}

fn empty(name: &str, title: &'static str, text: &'static str, p: Palette) -> Div {
    col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .py_6()
        .child(glyph(name, 30., p.faint))
        .child(heading(title, p))
        .child(label(text, BODY, p.muted).text_center())
}

fn choice(id: impl Into<SharedString>, selected: bool, p: Palette) -> Stateful<Div> {
    menu_option(action_row(id), p)
        .gap_2()
        .py(px(6.))
        .bg(row_selection(p, selected))
        .when(p.experimental && selected, |s| {
            s.border_l(px(4.)).border_color(p.accent_fill)
        })
}
