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
                .when(selected, |tab| {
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
        .gap(px(3.));
        let active = m.run.as_ref().map(|r| &r.id);
        if m.history_items().is_empty() {
            list = list.child(if project.is_none() {
                empty(
                    "folder-open",
                    "选择一个项目",
                    "任务记录按项目目录分别保存。",
                    p,
                )
            } else if m.loading_history() {
                empty("loader-circle", "正在读取任务记录", "", p)
            } else if !tracking.history_loaded {
                empty("history", "未能读取运行历史", "请刷新后再试。", p)
            } else if tracking.attention_only {
                empty(
                    "check",
                    "当前项目暂无需关注的任务",
                    "选择「全部」查看其他运行记录。",
                    p,
                )
            } else {
                empty(
                    "history",
                    "暂无任务记录",
                    "可以从已保存的工作流新建任务。",
                    p,
                )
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
                            label(title.clone(), 14., p.ink)
                                .font_weight(FontWeight::MEDIUM)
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
                        .child(label(number, CAPTION, p.muted).min_w_0())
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
                .rounded(px(CONTROL_RADIUS))
                .when(m.busy().is_none(), |button| {
                    button
                        .tab_index(0)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .focus_visible(move |s| s.bg(p.soft))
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
                        .px(px(8.))
                        .py(px(3.))
                        .gap(px(5.))
                        .when(run.read_only, |s| s.child(glyph("lock", 12., tint)))
                        .child(
                            label(run.status_label.clone(), CAPTION, tint)
                                .font_weight(FontWeight::MEDIUM)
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
                    } else {
                        row_selection(p, current)
                    })
                    .when(selected, |s| s.child(motion::SelectionMark(p.focus)))
                    .child(toggle)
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
            .child(filters)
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
                    .child(section("当前任务", p))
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
                    .child(section(format!("组合检查 · {count} / 8"), p).flex_grow(1.))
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
