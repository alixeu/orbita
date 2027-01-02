use super::{Desktop, ui::*};
use crate::model::{
    Action, Key, Page, conversation,
    studio::{
        self, Command as Edit, Design, Dialog, View, inspector,
        prose::{self, Command as Write, Target},
    },
};
use gpui::{prelude::*, *};

mod dialogs;
mod library;
mod preview;
mod views;

#[derive(Default)]
pub(super) struct Build {
    deleting: Option<String>,
    preview: Option<preview::Example>,
    replace_goal: Option<(String, Edit)>,
}

impl Build {
    pub(super) fn sync_starter(&mut self, model: &crate::model::Model, home_requested: bool) {
        let visible = model.page == Page::Studio && model.studio.draft.is_none();
        if !visible || home_requested {
            self.replace_goal = None;
            self.preview = None;
        }
        if visible {
            let selected = studio::PRESETS
                .iter()
                .position(|&goal| goal == model.value(studio::GOAL));
            if self.preview.as_ref().map(|example| example.index) != selected {
                self.preview = selected.map(preview::Example::new);
            }
        }
    }
}

fn action(cx: &Context<Desktop>, item: Stateful<Div>, action: Action) -> Stateful<Div> {
    item.focusable()
        .tab_stop(true)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.build.deleting = None;
            this.build.replace_goal = None;
            if let Action::Studio(command @ (Edit::Preset(_) | Edit::ClearGoal)) = &action {
                this.flush_inputs(cx);
                let goal = this.model.value(studio::GOAL);
                if !goal.is_empty() && !studio::PRESETS.contains(&goal) {
                    this.build.replace_goal = Some((goal.to_owned(), command.clone()));
                    cx.notify();
                    return;
                }
            }
            this.dispatch(action.clone(), window, cx);
        }))
}

fn edit(cx: &Context<Desktop>, item: Stateful<Div>, command: Edit) -> Stateful<Div> {
    action(cx, item, Action::Studio(command))
}

// Preserve the manuscript's natural line height and wrapping. Only mark the
// editable span while the pointer is over it, including inside a wrapped row.
fn ink_text_action(item: Stateful<Div>, p: Palette) -> Stateful<Div> {
    menu_option(item, p)
        .relative()
        .w_auto()
        .min_h_0()
        .rounded_none()
        .child(
            div()
                .id("manuscript-underline")
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(2.))
                .group_hover("control", move |s| s.bg(p.accent_fill))
                .group_active("control", move |s| s.bg(p.ink)),
        )
}

fn link(
    id: impl Into<SharedString>,
    icon: &str,
    text: impl Into<SharedString>,
    p: Palette,
) -> Stateful<Div> {
    let text = text.into();
    let item = action_row(id).aria_label(text.clone());
    let item = if p.experimental {
        ink_text_action(item, p)
    } else {
        item.role(Role::Button)
            .cursor_pointer()
            .rounded(px(CONTROL_RADIUS))
            .hover(move |s| s.bg(p.hover))
            .focus_visible(move |s| s.bg(p.selected))
            .active(move |s| s.bg(p.selected))
    };
    item.flex_none()
        .h(px(32.))
        .gap_2()
        .px_2()
        .child(glyph(
            icon,
            16.,
            if p.experimental { p.accent } else { p.muted },
        ))
        .child(label(text, 13., p.ink).truncate())
}

fn heading(text: impl Into<SharedString>, size: f32, p: Palette) -> Div {
    label(text, size, p.ink).font_weight(FontWeight::SEMIBOLD)
}

fn starter_title(compact: bool, p: Palette) -> Div {
    let size = if compact { 26. } else { 38. };
    row()
        .flex_none()
        .flex_wrap()
        .child(
            row()
                .relative()
                .px_4()
                .py_1()
                .child(ink::ticket(p.panel, p.ink))
                .child(label("想让团队", size, p.ink).font_weight(FontWeight::BLACK)),
        )
        .child(
            row()
                .relative()
                .mt_3()
                .px_5()
                .py_1()
                .child(ink::ticket(p.ink, p.panel))
                .child(label("完成什么？", size + 5., p.panel).font_weight(FontWeight::BLACK)),
        )
}

fn grow() -> Div {
    div().flex_1()
}

fn scroll(id: &'static str) -> Stateful<Div> {
    col()
        .id(id)
        .w_full()
        .min_w_0()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .gap_3()
}

impl Desktop {
    pub(super) fn build_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.model.page {
            Page::Library => {
                let mut library = self.collection_view(window, cx);
                if self.collection.tab == super::collection::Tab::Workflows
                    && (!self.palette.experimental || self.collection.load_error.is_some())
                {
                    library = library.child(
                        col()
                            .flex_1()
                            .min_h_0()
                            .child(self.workflow_library(window, cx)),
                    );
                }
                library
            }
            Page::Pick => self.workflow_library(window, cx),
            Page::Blank | Page::Preview => self.raw_template(window, cx),
            _ => {
                let Some(d) = self.model.studio.draft.clone() else {
                    return self.start_builder(window, cx).into_any_element();
                };
                let content = match self.model.studio.view {
                    View::Manuscript => self.manuscript(&d, window, cx),
                    View::Graph => unreachable!("Desktop::page routes graph drafts to the board"),
                };
                let p = self.palette;
                let mut body = col().size_full().gap_3();
                if let Some(text) = d.external_effects() {
                    body = body.child(
                        row()
                            .flex_none()
                            .border_b_1()
                            .border_color(p.line)
                            .px_4()
                            .py_2()
                            .gap_2()
                            .child(glyph("triangle-alert", 17., p.warn))
                            .child(label(text, 13., p.ink)),
                    );
                }
                body.child(content)
            }
        }
        .into_any_element()
    }

    fn start_builder(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let compact = self.content_height(window) < 676.;
        let goal = self.field(
            studio::GOAL,
            "用一句话描述目标，可补充分工和交付要求…",
            true,
            window,
            cx,
        );
        let preview = self.build.preview.as_ref();
        let mut examples = row()
            .flex_none()
            .rounded_full()
            .bg(if p.glass {
                p.panel.opacity(0.68)
            } else {
                p.panel
            })
            .border_1()
            .border_color(p.ink.opacity(0.16))
            .p(px(3.))
            .when(p.experimental, |s| s.rounded(px(0.)).border_0().gap_1());
        for (i, title) in preview::TITLES.into_iter().enumerate() {
            let active = preview.is_some_and(|example| example.index == i);
            let preset = row()
                .id(("goal-preset", i))
                .role(Role::Button)
                .aria_label(format!("使用{title}示例"))
                .aria_selected(active)
                .cursor_pointer()
                .h(px(28.))
                .px(px(12.))
                .rounded_full()
                .border_1()
                .border_color(transparent_black())
                .when(p.experimental, |s| s.relative().rounded(px(0.)))
                .when(active && p.experimental, |s| {
                    s.child(ink::ticket(p.accent_fill, p.ink))
                })
                .when(active && !p.experimental, |s| s.bg(p.card).shadow_sm())
                .when(!active, |s| s.hover(move |s| s.bg(p.hover)))
                .focus_visible(move |s| s.border_color(p.focus))
                .active(move |s| s.bg(p.selected))
                .child(
                    label(title, BODY, if active { p.ink } else { p.muted })
                        .font_weight(FontWeight::MEDIUM),
                );
            examples = examples.child(edit(cx, preset, Edit::Preset(i)));
        }
        let illustrated = p.experimental && preview.is_none();
        let width = self.content_width(window);
        let intro = if illustrated {
            let scale = f32::from(window.rem_size()) / BODY;
            starter_title(compact || width < 880. * scale, p)
        } else {
            heading("想让团队完成什么？", if compact { 23. } else { 27. }, p).text_center()
        };
        let model = self.chat_model();
        let has_project = self.model.library.project().is_some();
        let actions = row()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(action(
                cx,
                menu_option(action_row("draft-model"), p)
                    .aria_label(if has_project {
                        format!("模型与思考强度 · {model}")
                    } else {
                        "选择项目".into()
                    })
                    .w_auto()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(glyph("cpu", 15., p.ink))
                    .child(
                        label(
                            if has_project {
                                model
                            } else {
                                "选择项目".into()
                            },
                            CAPTION,
                            p.ink,
                        )
                        .min_w_0()
                        .truncate(),
                    )
                    .child(glyph("chevron-down", 13., p.muted)),
                if has_project {
                    Action::Conversation(conversation::Command::Models)
                } else {
                    Action::ChooseFolder
                },
            ))
            .child(edit(
                cx,
                button("generate", "本地生成草稿", p, false),
                Edit::Generate,
            ))
            .child(action(
                cx,
                button("draft-chat", "在会话中起草", p, true)
                    .when(!p.experimental, |s| s.rounded_full())
                    .child(glyph("arrow-right", 15., p.on_accent)),
                Action::Conversation(conversation::Command::BuildStudio),
            ));
        let focused = !self.modal() && self.input_focused(window, cx);
        let mut composer = col()
            .w_full()
            .min_w_0()
            .flex_none()
            .rounded(px(22.))
            .bg(if p.glass {
                p.card.opacity(0.82)
            } else {
                p.card
            })
            .border_1()
            .border_color(if focused {
                p.focus
            } else {
                p.ink.opacity(0.24)
            })
            .shadow(vec![
                BoxShadow::new(px(0.), px(6.), p.shadow.opacity(0.6)).blur_radius(px(18.)),
                BoxShadow::new(px(0.), px(1.), p.ink.opacity(0.07)).inset(),
            ])
            .when(p.experimental, |s| {
                s.rounded(px(0.))
                    .border_2()
                    .border_color(if focused { p.focus } else { p.ink })
                    .shadow(vec![BoxShadow::new(px(6.), px(6.), p.accent_fill)])
            })
            .p(px(if compact { 12. } else { 16. }))
            .gap_2()
            .child(
                row()
                    .w_full()
                    .items_start()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(goal))
                    .child(edit(
                        cx,
                        icon_button("clear-goal", "x", p)
                            .aria_label("清空工作流目标")
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new("清空工作流目标")
                                    .build(window, cx)
                            }),
                        Edit::ClearGoal,
                    )),
            )
            .child(actions);
        if let Some((original, command)) = &self.build.replace_goal
            && self.model.value(studio::GOAL) == original
        {
            composer = composer.child(motion::enter(
                row()
                    .gap_2()
                    .child(label(
                        if matches!(command, Edit::ClearGoal) {
                            "清空当前工作流目标？"
                        } else {
                            "替换当前工作流目标？"
                        },
                        BODY,
                        p.warn,
                    ))
                    .child(grow())
                    .child(button("keep-goal", "保留", p, false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.build.replace_goal = None;
                            cx.notify();
                        },
                    )))
                    .child(
                        button(
                            "replace-goal",
                            if matches!(command, Edit::ClearGoal) {
                                "清空"
                            } else {
                                "替换"
                            },
                            p,
                            true,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.flush_inputs(cx);
                            if let Some((old, command)) = this.build.replace_goal.take()
                                && this.model.value(studio::GOAL) == old
                            {
                                this.dispatch(Action::Studio(command), window, cx);
                            }
                        })),
                    ),
                "replace-goal-prompt",
                motion::Entrance::Row,
            ));
        }
        let mut links = row()
            .gap_1()
            .flex_wrap()
            .child(edit(
                cx,
                link("manual", "plus", "从空白搭建", p),
                Edit::Manual,
            ))
            .child(action(
                cx,
                link("reuse", "copy", "复用工作流", p),
                Action::Go(Page::Library),
            ));
        if !self.collection.shelf.teams.is_empty() {
            links = links.child(self.saved_team_menu(cx));
        }
        links = links.child(
            link("design-team", "users-round", "设计团队", p)
                .focusable()
                .tab_stop(true)
                .on_click(cx.listener(|this, _, window, cx| this.open_team_designer(window, cx))),
        );
        if self.model.studio.can_resume() {
            links = links.child(edit(
                cx,
                link("resume", "history", "继续上次草稿", p),
                Edit::Resume,
            ));
        }
        let center = col()
            .flex_none()
            .w(px(if illustrated {
                (width * 0.6).clamp(530., 760.)
            } else {
                720.
            }))
            .max_w_full()
            .gap(px(if compact { 12. } else { 20. }))
            .children(
                preview
                    .map(|example| example.view(p, compact, f32::from(window.rem_size()) / BODY)),
            )
            .when(p.experimental && preview.is_some(), |s| s.bg(p.panel).p_3())
            .child(intro)
            .child(composer)
            .child(
                row()
                    .when(p.experimental, |s| s.bg(p.panel).p_2())
                    .justify_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        row()
                            .gap_2()
                            .child(label("示例", CAPTION, p.muted))
                            .child(examples),
                    )
                    .child(links),
            );
        let mut page = col()
            .size_full()
            .when(p.experimental && preview.is_some(), |s| {
                s.relative()
                    .child(ink::cover_band("PLAN", if compact { 34. } else { 72. }))
            });
        if illustrated {
            let portrait = (width * 0.57).min(self.content_height(window) * 1.16);
            page = page
                .relative()
                .overflow_hidden()
                .child(ink::cover_band("MAKE", if compact { 78. } else { 132. }))
                .child(
                    div()
                        .absolute()
                        .right(px(-portrait * 0.12))
                        .bottom(px(-portrait * 0.1))
                        .child(ink::portrait(false, portrait)),
                );
        }
        page.child(
            scroll("start-builder")
                .p(px(if compact { SECTION_GAP } else { PAGE_PAD }))
                .when(!illustrated, |s| s.items_center())
                .when(p.experimental && preview.is_some(), |s| {
                    s.pt(px(if compact { 34. } else { 72. }))
                })
                .when(illustrated, |s| {
                    s.items_start()
                        .pl(px(width * 0.045))
                        .pt(px(if compact { 78. } else { 132. }))
                })
                .child(grow())
                .child(center)
                .child(grow().flex_grow(2.)),
        )
    }
}
