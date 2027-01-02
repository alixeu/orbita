use super::*;
use orbita_app::engine::review::Review;
use prism_ui::{ActivePrism, ToHsla};

fn patch(p: Palette, id: String, diff: &str) -> AnyElement {
    let lines = diff.lines().map(SharedString::new).collect::<Vec<_>>();
    if lines.is_empty() {
        return label("没有可显示的差异", 13., p.muted)
            .m_5()
            .into_any_element();
    }
    let widest = lines
        .iter()
        .enumerate()
        .max_by_key(|(_, line)| line.len())
        .map(|(i, _)| i);
    // Git's --- and +++ paths precede the first hunk. The same prefixes
    // inside a hunk are real source changes and keep their diff colors.
    let first_hunk = lines
        .iter()
        .position(|line| line.starts_with("@@"))
        .unwrap_or(lines.len());
    uniform_list(SharedString::from(id), lines.len(), move |range, _, cx| {
        let colors = cx.prism().colors();
        range
            .map(|i| {
                let line = &lines[i];
                let (color, background) = if line.starts_with("@@") {
                    if p.experimental {
                        (p.panel, Some(p.ink))
                    } else {
                        (p.ink, Some(p.well))
                    }
                } else if i < first_hunk {
                    (p.muted, None)
                } else if line.starts_with('+') {
                    (
                        p.ok,
                        Some(if p.experimental {
                            p.panel.blend(p.ok.alpha(0.12))
                        } else {
                            colors.success.subtle.hsla()
                        }),
                    )
                } else if line.starts_with('-') {
                    (
                        p.danger,
                        Some(if p.experimental {
                            p.panel.blend(p.accent_fill.alpha(0.22))
                        } else {
                            colors.danger.subtle.hsla()
                        }),
                    )
                } else {
                    (p.ink, None)
                };
                row()
                    .h(rems(1.65))
                    .px_3()
                    .gap_3()
                    .font_family("Menlo")
                    .whitespace_nowrap()
                    .when_some(background, |el, bg| el.bg(bg))
                    .child(
                        label((i + 1).to_string(), CAPTION, p.muted)
                            .w(rems(3.5))
                            .flex_none()
                            .text_right()
                            .when(p.experimental, |s| {
                                s.h_full()
                                    .bg(p.card)
                                    .pr_2()
                                    .border_r_2()
                                    .border_color(if background.is_some() { color } else { p.line })
                            }),
                    )
                    .child(label(line.clone(), BODY, color).flex_none())
            })
            .collect()
    })
    .with_width_from_item(widest)
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .size_full()
    .into_any_element()
}

// A historical file selection must never reach Action::File or Action::Repair.
#[derive(Clone, Copy)]
pub(super) enum Scope {
    Live(usize),
    Evidence(usize, Option<usize>),
}

impl Scope {
    fn select(self, i: usize) -> Action {
        match self {
            Self::Live(_) => Action::File(i),
            Self::Evidence(event, _) => doc(Document::File(event, i)),
        }
    }
}

impl Desktop {
    pub(super) fn review_page(&self, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let p = self.palette;
        let root = operations_stage(p, "DIFF", false);
        let mut tools = toolbar(p, "变更审查", Action::Go(Page::Run), cx);
        if m.library.project().is_none() {
            tools = tools.child(command(
                p,
                "review-project",
                "选择项目",
                true,
                Action::ChooseFolder,
                cx,
            ));
        } else {
            let scope = |id: &'static str, title: &'static str, task: bool| {
                let selected = m.review.is_some() && m.task_review == task;
                menu_option(action_row(id), p)
                    .w_auto()
                    .aria_label(title)
                    .aria_selected(selected)
                    .bg(row_selection(p, selected))
                    .when(p.experimental && selected, |s| {
                        s.relative()
                            .child(ink::ticket(p.accent_fill, rgb(ink::BLACK).into()))
                    })
                    .child(
                        label(
                            title,
                            BODY,
                            if selected && p.experimental {
                                rgb(ink::PAPER).into()
                            } else if selected {
                                p.ink
                            } else {
                                p.muted
                            },
                        )
                        .font_weight(FontWeight::MEDIUM),
                    )
                    .on_click(Desktop::on_click(cx, Action::Inspect(task)))
            };
            tools = tools.child(scope("review-local", "工作区变更", false));
            if m.run.is_some() {
                tools = tools.child(scope("review-task", "任务变更", true));
            }
        }
        let root = root.child(tools);
        let Some(review) = m.review.as_ref() else {
            return root.child(
                col()
                    .min_h_0()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(label(
                        if m.busy().is_some() {
                            "正在读取变更…"
                        } else if m.library.project().is_none() {
                            "选择项目后可审查工作区变更。"
                        } else {
                            "请选择要读取的变更"
                        },
                        14.,
                        p.muted,
                    )),
            );
        };
        root.child(self.review_panes(review, Scope::Live(m.file), cx))
    }

    pub(super) fn review_panes(&self, review: &Review, scope: Scope, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let selected = match scope {
            Scope::Live(i) => Some(i),
            Scope::Evidence(_, i) => i,
        };
        let mut side = sidebar(p, format!("变更文件 · {}", review.files.len()), "files");
        for (i, file) in review.files.iter().enumerate() {
            side = side.child(
                item(
                    p,
                    format!("file-{i}"),
                    "file-diff",
                    file.path.clone(),
                    selected == Some(i),
                    scope.select(i),
                    cx,
                )
                .tooltip(thread_tooltip(file.path.clone())),
            );
        }
        let mut body = col().min_h_0().min_w_0().flex_1().overflow_hidden();
        let mut info = scroll(format!("review-info-{}-{}", review.branch, review.base))
            .gap(px(6.))
            .when(p.experimental, |s| s.bg(p.panel))
            .py(px(12.))
            .child(
                row()
                    .w_full()
                    .gap_2()
                    .flex_none()
                    .child(glyph(
                        "git-branch",
                        16.,
                        if p.experimental { p.ok } else { p.muted },
                    ))
                    .child(
                        heading(p, review.branch.clone())
                            .flex_1()
                            .truncate()
                            .id("review-branch")
                            .tooltip(thread_tooltip(review.branch.clone())),
                    )
                    .map(|row| match scope {
                        Scope::Evidence(owner, _) => row.child(command(
                            p,
                            "file-decisions",
                            "决策记录",
                            false,
                            doc(Document::Decisions(owner)),
                            cx,
                        )),
                        Scope::Live(_) => row,
                    }),
            )
            .child(label(format!("基线  {}", review.base), 12., p.muted).flex_none());
        match scope {
            Scope::Evidence(owner, _) => {
                if let Some(e) = self
                    .model
                    .run
                    .as_ref()
                    .and_then(|run| run.events.get(owner))
                {
                    info = info.child(
                        label(
                            format!(
                                "只读 · 事件 {} · 修订 {}  {}",
                                e.id,
                                e.revision,
                                e.head.as_deref().unwrap_or_default()
                            ),
                            12.,
                            p.muted,
                        )
                        .flex_none(),
                    );
                }
            }
            Scope::Live(_) if self.model.task_review => {
                if let Some(run) = &self.model.run {
                    info = info.child(label(format!("任务 {}", run.id), 12., p.muted).flex_none());
                }
            }
            _ => {}
        }
        let file = selected.and_then(|i| review.files.get(i).map(|file| (i, file)));
        if file.is_none() {
            let message = if review.files.is_empty() {
                "没有文件变更"
            } else {
                "选择文件查看差异"
            };
            info = info.child(chapter(p, message).mt(px(10.)).flex_none());
        }
        if !review.evidence.is_empty() {
            info = info.child(source_text(p, "审查依据 · 原文", &review.evidence).mt(px(10.)));
        }
        if let Some((i, file)) = file {
            let mut header = row()
                .flex_none()
                .px(px(PAGE_PAD))
                .py(px(8.))
                .gap_3()
                .bg(p.well)
                .when(p.experimental, |s| {
                    s.relative()
                        .pl_2()
                        .child(ink::ticket(p.ink, p.accent_fill))
                        .child(
                            row()
                                .relative()
                                .flex_none()
                                .px_3()
                                .py_1()
                                .child(ink::ticket(p.panel, p.accent_fill))
                                .child(
                                    label(
                                        format!("{:02}/{:02}", i + 1, review.files.len()),
                                        BODY,
                                        p.ok,
                                    )
                                    .italic()
                                    .font_weight(FontWeight::BLACK),
                                ),
                        )
                })
                .child(
                    label(
                        file.path.clone(),
                        13.,
                        if p.experimental { p.panel } else { p.ink },
                    )
                    .min_w_0()
                    .flex_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .text_ellipsis_start()
                    .id("diff-path")
                    .tooltip(thread_tooltip(file.path.clone())),
                );
            if matches!(scope, Scope::Live(_)) {
                header = if review.selection(i).is_ok() {
                    header.child(command(
                        p,
                        "repair",
                        "交给工作流修复",
                        true,
                        Action::Repair,
                        cx,
                    ))
                } else {
                    header.child(label(
                        "此差异无法用于修复",
                        12.,
                        if p.experimental { p.panel } else { p.muted },
                    ))
                };
            }
            let key = format!("diff-{}-{}-{}", review.branch, review.base, file.path);
            body = body
                .child(info.flex_none().max_h(relative(0.34)))
                .child(header)
                .when(p.experimental, |s| s.bg(p.panel))
                .child(detail(key.clone(), patch(p, key, &file.diff)));
        } else {
            body = body.child(info);
        }
        split(side, body)
    }
}
