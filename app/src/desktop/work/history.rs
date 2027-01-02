use super::*;
use crate::desktop::live::{availability_hint, compact_id};
use chrono::{DateTime, Local};
use gpui::base::A11yDisabledExt;
use motion::Entrance;

fn timestamp(at: i64) -> String {
    DateTime::from_timestamp(at, 0)
        .map(|time| {
            time.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| at.to_string())
}

impl Desktop {
    pub(super) fn history_work(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette;
        let m = &self.model;
        let tracking = &m.tracking;
        let project = m.library.project();
        let project_name = project
            .and_then(|path| path.file_name())
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let wide = self.content_width(window) >= 990. * f32::from(window.rem_size()) / BODY;
        let header = self
            .work_header("history", "运行历史", project_name)
            .px(px(SECTION_GAP))
            .border_b_1()
            .border_color(p.line)
            .child(self.work_control(
                "reload-history",
                "刷新",
                false,
                project.is_some().then_some(Action::Go(Page::History)),
                cx,
            ))
            .child(self.work_button("new-run", "新建任务", true, Action::Prepare(false), cx));
        let mut filters = row().flex_none().gap_1().px_3().py_2();
        for (id, title, only) in [
            ("history-all", "全部", false),
            ("history-attention", "需关注", true),
        ] {
            let selected = tracking.attention_only == only;
            filters = filters.child(
                self.work_control(
                    id,
                    title,
                    false,
                    project
                        .is_some()
                        .then_some(Action::Tracking(Track::AttentionOnly(only))),
                    cx,
                )
                .aria_selected(selected)
                .when(p.experimental && selected, |tab| {
                    tab.bg(p.accent_fill)
                        .text_color(p.ink)
                        .border_b_2()
                        .border_color(p.ok)
                })
                .when(selected && !p.experimental, |tab| {
                    tab.bg(p.soft)
                        .text_color(p.accent)
                        .child(glyph("check", 14., p.accent))
                }),
            );
        }
        if wide && project.is_some() {
            filters = filters.child(
                label(
                    format!(
                        "当前项目 · 每页最多 {} 条",
                        orbita_app::engine::timeline::PAGE_SIZE
                    ),
                    CAPTION,
                    p.muted,
                )
                .ml_2(),
            );
        }
        let mut list = scroll(format!(
            "history-page-{}-{}",
            tracking.attention_only, tracking.page
        ))
        .py(px(8.))
        .px(px(10.))
        .gap(px(3.))
        .when(p.experimental && m.history_items().is_empty(), |s| s.p_0());
        if p.experimental && !m.history_items().is_empty() {
            filters = filters
                .child(div().flex_1())
                .child(ledger_type("RUN LOG", 22., p.ink));
        }
        let active = m.run.as_ref().map(|r| &r.id);
        if m.history_items().is_empty() {
            let (icon, title, hint, action) = if project.is_none() {
                (
                    "folder-open",
                    "选择一个项目",
                    "任务记录按项目目录分别保存。",
                    Some(("选择目录", Action::ChooseFolder)),
                )
            } else if m.loading_history() {
                ("loader-circle", "正在读取任务记录", "", None)
            } else if !tracking.history_loaded {
                (
                    "history",
                    "未能读取运行历史",
                    "请刷新后再试。",
                    Some(("刷新", Action::Go(Page::History))),
                )
            } else if tracking.attention_only {
                (
                    "check",
                    "当前项目暂无需关注的任务",
                    "选择「全部」查看其他运行记录。",
                    Some(("全部", Action::Tracking(Track::AttentionOnly(false)))),
                )
            } else {
                (
                    "history",
                    "暂无任务记录",
                    "可以从已保存的工作流新建任务。",
                    Some(("新建任务", Action::Prepare(false))),
                )
            };
            list = list.child(if p.experimental {
                let size = if wide { 86. } else { 58. };
                col()
                    .relative()
                    .flex_grow(1.)
                    .flex_shrink_0()
                    .justify_center()
                    .px_4()
                    .py_6()
                    .child(ledger_art(p))
                    .child(div().absolute().inset_0().overflow_hidden().child(
                        gpui::container_query(|bounds, _, _| {
                            let w = f32::from(bounds.width);
                            let h = f32::from(bounds.height);
                            let side = (w * 0.69).min(h * 1.28);
                            div()
                                .relative()
                                .size_full()
                                .children(crate::desktop::board::cutout(
                                    150,
                                    side,
                                    w * 0.8 - side * 0.52,
                                    (h - side) * 0.25,
                                ))
                        }),
                    ))
                    .child(
                        col()
                            .relative()
                            .flex_none()
                            .w(relative(0.60))
                            .items_start()
                            .px_4()
                            .py_4()
                            .child(ink::ticket(p.panel, p.ink))
                            .child(ledger_type("RUN LOG", size, p.ink).max_w_full())
                            .child(work_ticket(title, if wide { 24. } else { 19. }, p.ok, p))
                            .when(!hint.is_empty(), |s| {
                                s.child(label(hint, BODY, p.ink).mt_2())
                            })
                            .when_some(action, |s, (caption, action)| {
                                s.child(
                                    self.work_button("history-start", caption, true, action, cx)
                                        .mt_3(),
                                )
                            }),
                    )
            } else {
                empty(icon, title, hint, p)
            });
        }
        for (index, run) in m.history_items().iter().enumerate() {
            let current = active == Some(&run.id);
            let selected = tracking.selected.iter().any(|s| s.id == run.id);
            let tint = if run.read_only || matches!(run.phase.as_str(), "failed" | "blocked") {
                p.danger
            } else if run.needs_attention {
                p.warn
            } else {
                match run.phase.as_str() {
                    "done" => p.ok,
                    "waiting" | "approve" | "revise" | "brainstorm_wait" => p.warn,
                    "queued" | "cancelled" => p.muted,
                    _ => p.accent,
                }
            };
            let can_select = selected || (!run.read_only && tracking.selected.len() < 8);
            let title = if run.title.trim().is_empty() {
                run.id.clone()
            } else {
                run.title.clone()
            };
            let toggle = if can_select && m.busy().is_none() {
                icon_button(
                    format!("history-select-{index}"),
                    if selected { "check" } else { "square" },
                    p,
                )
                .aria_label(format!(
                    "{}组合检查 · {title}",
                    if selected { "移出" } else { "加入" }
                ))
                .aria_selected(selected)
                .when(selected, |b| b.bg(p.soft))
                .on_click(Desktop::on_click(
                    cx,
                    Action::Tracking(Track::Toggle(run.id.clone())),
                ))
                .into_any_element()
            } else {
                row()
                    .flex_none()
                    .size(px(28.))
                    .justify_center()
                    .child(glyph(
                        if selected { "check" } else { "square" },
                        16.,
                        p.disabled,
                    ))
                    .into_any_element()
            };
            let created = timestamp(run.created_at);
            let number = format!("#{}", compact_id(&run.id));
            let timing = run
                .available_at
                .filter(|_| run.needs_attention)
                .map(availability_hint);
            let details = col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    row()
                        .gap_2()
                        .child(
                            label(title.clone(), if p.experimental { 16. } else { 14. }, p.ink)
                                .font_weight(if p.experimental {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .flex_1()
                                .min_w_0()
                                .line_clamp(2),
                        )
                        .when(current, |bar| {
                            bar.child(label("当前", CAPTION, p.accent).flex_none())
                        }),
                )
                .child(
                    row()
                        .flex_wrap()
                        .gap_x_2()
                        .when(run.is_subtask, |r| {
                            r.child(glyph("git-branch", 13., p.muted))
                        })
                        .when(p.experimental && !wide, |bar| {
                            bar.child(
                                label(format!("{:02} /", index + 1), CAPTION, p.ink)
                                    .italic()
                                    .font_weight(FontWeight::BLACK),
                            )
                        })
                        .child(
                            label(number, CAPTION, if p.experimental { p.ok } else { p.muted })
                                .min_w_0(),
                        )
                        .when(!wide, |bar| {
                            bar.child(label(created.clone(), CAPTION, p.muted).flex_none())
                        }),
                )
                .when_some(timing.clone(), |column, time| {
                    column.child(label(time, CAPTION, p.warn))
                });
            let mut status = run.status_label.clone();
            if let Some(time) = timing {
                status.push_str(&format!(" · {time}"));
            }
            let tooltip = format!("{title}\n{}\n{status} · {created}", run.id);
            let open = action_row(format!("history-open-{index}"))
                .role(Role::Button)
                .aria_label(format!("查看任务 · {title} · {status} · {}", run.id))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
                .flex_1()
                .min_w_0()
                .gap(px(10.))
                .py(px(10.))
                .px(px(8.))
                .rounded(px(if p.experimental { 2. } else { CONTROL_RADIUS }))
                .when(m.busy().is_none(), |button| {
                    button
                        .tab_index(0)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .focus_visible(move |s| {
                            if p.experimental {
                                s.shadow(vec![
                                    BoxShadow::new(px(0.), px(0.), p.focus)
                                        .spread_radius(px(p.focus_width))
                                        .inset(),
                                ])
                                .bg(p.selected)
                            } else {
                                s.bg(p.soft)
                            }
                        })
                        .active(move |s| s.bg(p.selected))
                        .on_click(Desktop::on_click(cx, Action::OpenRun(run.id.clone())))
                })
                .child(details)
                .when(wide, |r| {
                    r.child(label(created, CAPTION, p.muted).w(rems(10.)).flex_none())
                })
                .child(
                    row()
                        .max_w(px(if wide { 158. } else { 116. }))
                        .flex_none()
                        .rounded(px(8.))
                        .bg(tint.opacity(0.09))
                        .when(p.experimental, |s| {
                            s.rounded_none()
                                .relative()
                                .child(ink::ticket(tint, p.panel))
                        })
                        .px(px(8.))
                        .py(px(3.))
                        .gap(px(5.))
                        .when(run.read_only, |s| {
                            s.child(glyph(
                                "lock",
                                12.,
                                if p.experimental { p.panel } else { tint },
                            ))
                        })
                        .child(
                            label(
                                run.status_label.clone(),
                                CAPTION,
                                if p.experimental { p.panel } else { tint },
                            )
                            .font_weight(if p.experimental {
                                FontWeight::BLACK
                            } else {
                                FontWeight::MEDIUM
                            })
                            .min_w_0(),
                        ),
                )
                .child(glyph("chevron-right", 14., p.faint))
                .a11y_disabled(m.busy().is_some());
            list = list.child(
                row()
                    .id(SharedString::from(format!("history-row-{}", run.id)))
                    .relative()
                    .flex_none()
                    .pl(px(5.))
                    .rounded(px(10.))
                    .bg(if selected {
                        p.soft
                    } else if p.experimental && !current {
                        p.panel.opacity(0.92)
                    } else {
                        row_selection(p, current)
                    })
                    .when(selected && !p.experimental, |s| {
                        s.child(motion::SelectionMark(p.focus))
                    })
                    .when(p.experimental, |r| {
                        r.rounded_none().border_b_1().border_color(p.line).when(
                            selected || current,
                            |s| {
                                s.child(ink::ticket(
                                    if selected { p.card } else { p.panel },
                                    if selected { p.ok } else { p.accent_fill },
                                ))
                            },
                        )
                    })
                    .child(toggle)
                    .when(p.experimental && wide, |r| {
                        r.child(work_ticket(
                            format!("{:02}", index + 1),
                            20.,
                            if selected { p.ok } else { p.ink },
                            p,
                        ))
                    })
                    .child(open),
            );
        }
        let page_hint = if m.loading_history() {
            if tracking.history_loaded {
                "正在读取下一页…"
            } else {
                "正在读取…"
            }
            .to_owned()
        } else if tracking.history_loaded {
            format!(
                "第 {} 页 · 本页 {} 条",
                tracking.page + 1,
                m.history_items().len()
            )
        } else {
            String::new()
        };
        let main = col()
            .flex_1()
            .min_h_0()
            .when(p.experimental, |s| {
                s.relative().child(ink::stage("", false))
            })
            .child(filters.when(p.experimental, |s| s.bg(p.panel)))
            .child(motion::enter(
                col().flex_1().min_h_0().child(list),
                ("history-list", tracking.page),
                Entrance::Content,
            ))
            .child(
                footer(p)
                    .child(label(page_hint, 12., p.muted).flex_1().min_w_0())
                    .child(self.work_control(
                        "history-newer",
                        "上一页",
                        false,
                        (tracking.page > 0).then_some(Action::Tracking(Track::NewerHistory)),
                        cx,
                    ))
                    .child(
                        self.work_control(
                            "history-older",
                            "下一页",
                            false,
                            m.has_older_history()
                                .then_some(Action::Tracking(Track::OlderHistory)),
                            cx,
                        ),
                    ),
            );
        let count = tracking.selected.len();
        let mut info = match &tracking.integration {
            Some(Integration::Report(report)) => inspector("history-report", p)
                .child(section("组合检查报告", p))
                .child(label(report.clone(), BODY, p.ink).flex_none())
                .child(separator(p)),
            _ => inspector("history-info", p),
        }
        .child(self.project_picker(cx));
        if let Some(run) = &m.run {
            info = info.child(separator(p)).child(
                col()
                    .gap_2()
                    .flex_shrink_0()
                    .child(if p.experimental {
                        row().child(ink::chapter("当前任务", p))
                    } else {
                        section("当前任务", p)
                    })
                    .when(p.experimental, |card| {
                        let entry = m
                            .snapshot
                            .as_ref()
                            .and_then(|flow| flow.roles.iter().find(|r| r.id == flow.entry));
                        card.when_some(entry, |card, role| {
                            let face = m.recording_face(&role.id);
                            let size = if crate::avatars::cast_bust(face).is_some() {
                                92.
                            } else {
                                54.
                            };
                            card.child(
                                row()
                                    .relative()
                                    .flex_none()
                                    .gap_1()
                                    .p_2()
                                    .child(ledger_art(p))
                                    .child(crate::desktop::board::portrait(face, size))
                                    .child(
                                        col()
                                            .flex_1()
                                            .min_w_0()
                                            .bg(p.panel)
                                            .p_1()
                                            .child(label("入口", CAPTION, p.ok))
                                            .child(
                                                label(role.name.clone(), BODY, p.ink)
                                                    .font_weight(FontWeight::BLACK),
                                            )
                                            .child(label(
                                                format!("@{}", role.id),
                                                CAPTION,
                                                p.muted,
                                            )),
                                    ),
                            )
                        })
                        .child(label(
                            timestamp(run.created_at),
                            CAPTION,
                            p.ok,
                        ))
                    })
                    .child(label(run.title.clone(), BODY, p.ink))
                    .child(label(run.id.clone(), 11., p.muted))
                    .child(row().child(self.work_button(
                        "history-details",
                        "查看交付记录与操作",
                        false,
                        Action::Go(Page::Details),
                        cx,
                    ))),
            );
        }
        info = info
            .child(separator(p))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .flex_none()
                    .child(if p.experimental {
                        row().gap_1().child(ink::chapter("组合检查", p)).child(
                            label(format!("{count} / 8"), 16., p.ok).font_weight(FontWeight::BLACK),
                        )
                    } else {
                        section(format!("组合检查 · {count} / 8"), p).flex_grow(1.)
                    })
                    .when(count > 0, |r| {
                        r.child(self.work_button(
                            "clear-selection",
                            "清空",
                            false,
                            Action::Tracking(Track::Clear),
                            cx,
                        ))
                    }),
            )
            .child(label(
                "选择 2 至 8 个基线相同、已通过复核的独立开发任务。",
                12.,
                p.muted,
            ));
        for (i, run) in tracking.selected.iter().enumerate() {
            info = info.child(motion::enter(
                row()
                    .gap_2()
                    .flex_none()
                    .child(
                        label((i + 1).to_string(), CAPTION, p.accent)
                            .flex_none()
                            .w(px(22.))
                            .text_center()
                            .py(px(2.))
                            .rounded_full()
                            .bg(p.soft),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(label(run.title.clone(), BODY, p.ink))
                            .child(label(run.id.clone(), 11., p.muted)),
                    ),
                SharedString::from(format!("history-check-{}", run.id)),
                Entrance::Row,
            ));
        }
        let actions = col()
            .flex_none()
            .gap_2()
            .px(px(SECTION_GAP))
            .py(px(12.))
            .border_l_1()
            .border_t_1()
            .border_color(p.line);
        let actions = match &tracking.integration {
            Some(Integration::Confirm) => actions
                .child(label(
                    "将在临时工作树合并候选提交并运行项目配置的检查命令。请确认项目可信。",
                    BODY,
                    p.warn,
                ))
                .child(
                    row()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .child(self.work_button(
                            "cancel-check",
                            "取消",
                            false,
                            Action::Tracking(Track::Cancel),
                            cx,
                        ))
                        .child(self.work_button(
                            "confirm-check",
                            "确认运行",
                            true,
                            Action::Tracking(Track::Integrate),
                            cx,
                        )),
                ),
            Some(Integration::Report(_)) => {
                actions.child(row().justify_end().child(self.work_button(
                    "close-report",
                    "关闭报告",
                    false,
                    Action::Tracking(Track::Cancel),
                    cx,
                )))
            }
            None => actions.child(
                row().justify_end().child(
                    self.work_control(
                        "review-tasks",
                        "核对所选任务",
                        false,
                        (2..=8)
                            .contains(&count)
                            .then_some(Action::Tracking(Track::ReviewSelection)),
                        cx,
                    ),
                ),
            ),
        };
        layout(
            header,
            main,
            col().size_full().bg(p.panel).child(info).child(actions),
        )
    }
}
