use super::*;
use orbita_app::engine::Source;

impl Desktop {
    pub(super) fn launch_work(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let height = self.content_height(window);
        let compact = height < 676. || (p.experimental && self.content_width(window) < 990.);
        let model = &self.model;
        let source = match &model.launch.source {
            Source::Todo { thread, step, .. } => format!("会话事项 · {step} · {thread}"),
            Source::Chat(_) if model.launch.answer_linked() == Some(false) => {
                "独立任务 · 仅传简报".into()
            }
            Source::Chat(id) => format!("来自会话 · {id}"),
            Source::Review(_) => format!("差异修复 · {}", model.launch.file().unwrap_or_default()),
            Source::New => "独立任务".into(),
        };
        let header = row()
            .flex_none()
            .px(px(PAGE_PAD - 6.))
            .py(px(12.))
            .gap_2()
            .child(
                self.work_link(
                    "launch-return",
                    "返回",
                    Action::Go(model.launch.origin_page()),
                    cx,
                )
                .flex_row_reverse()
                .child(glyph(
                    "arrow-left",
                    15.,
                    if model.busy().is_some() {
                        p.disabled
                    } else {
                        p.accent
                    },
                )),
            )
            .child(label(source, CAPTION, p.muted).min_w_0().truncate())
            .when(p.experimental && model.library.workflow.is_some(), |r| {
                r.child(div().flex_1()).child(self.work_link(
                    "launch-pick",
                    "更换模板",
                    Action::Go(Page::Pick),
                    cx,
                ))
            });
        let checked = model.preflight_valid();
        let publish = model.launch.publish;
        let has_project = model.library.project().is_some();
        let (restored, count) = model.brief_choices();
        let Some(flow) = &model.library.workflow else {
            return layout(
                header,
                col()
                    .flex_1()
                    .min_h_0()
                    .when(p.experimental, |s| s.child(work_stage("BRIEF").h(px(130.))))
                    .child(empty(
                        "workflow",
                        "请选择工作流",
                        "任务需要已保存的工作流模板。",
                        p,
                    ))
                    .child(footer(p).justify_end().child(self.work_button(
                        "launch-pick",
                        "选择模板",
                        true,
                        Action::Go(Page::Pick),
                        cx,
                    ))),
                inspector("launch-info", p).child(self.project_picker(cx)),
            );
        };
        let unsaved = model.studio.dirty() && model.studio.key() == model.library.active();
        let mut side = inspector("launch-info", p)
            .when(p.experimental, |s| {
                s.bg(p.panel).border_color(p.accent_fill).border_l(px(3.))
            })
            .child(self.project_picker(cx));
        if has_project {
            side = side.child(
                col()
                    .flex_none()
                    .gap_2()
                    .items_start()
                    .child(label(
                        "首次使用受信任的 Git 项目时可创建配置，已有文件会保留。",
                        12.,
                        p.muted,
                    ))
                    .child(self.work_link("configure", "创建 .loop.toml", Action::Configure, cx)),
            );
        }
        side = side.child(separator(p)).child(if p.experimental {
            row()
                .flex_none()
                .flex_wrap()
                .child(ink::chapter("CREW", p))
                .gap_2()
                .child(section(format!("协作角色 · {}", flow.roles.len()), p))
        } else {
            section(format!("协作角色 · {}", flow.roles.len()), p)
        });
        for role in &flow.roles {
            let tag = if role.id == flow.entry {
                "入口"
            } else if flow.final_reviewer() == Some(role.id.as_str()) {
                "终审"
            } else {
                ""
            };
            if p.experimental {
                let face = model.library.face(&role.id);
                let size = if crate::avatars::cast_bust(face).is_none() {
                    46.
                } else if compact {
                    64.
                } else {
                    84.
                };
                side = side.child(
                    row()
                        .relative()
                        .flex_none()
                        .gap_1()
                        .pr_2()
                        .py_1()
                        .child(ink::ticket(
                            if role.id == flow.entry {
                                p.accent_fill
                            } else {
                                p.card
                            },
                            p.ink,
                        ))
                        .child(crate::desktop::board::portrait(face, size))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .py_1()
                                .child(work_ticket(role.name.clone(), 16., p.ink, p))
                                .child(
                                    label(format!("{tag} @{}", role.id), CAPTION, p.ok)
                                        .bg(p.panel)
                                        .px_1(),
                                ),
                        ),
                );
                continue;
            }
            side = side.child(
                row()
                    .gap_2()
                    .flex_shrink_0()
                    .child(avatar(model.library.face(&role.id), 28.))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(label(role.name.clone(), BODY, p.ink).truncate())
                            .child(label(format!("@{}", role.id), 11., p.muted).truncate()),
                    )
                    .child(label(tag, CAPTION, p.muted).flex_none()),
            );
        }
        let mut form = scroll("launch-form")
            .pt(px(8.))
            .gap(px(if compact { 12. } else { SECTION_GAP }))
            .when(p.experimental, |s| s.bg(p.panel.opacity(0.38)))
            .when(p.experimental, |s| {
                let size = if compact {
                    150.
                } else {
                    (height * 0.36).clamp(230., 340.)
                };
                let face = model.library.face(&flow.entry);
                let portrait =
                    crate::desktop::board::cutout(face, size * 1.16, -size * 0.08, -size * 0.025);
                let size = if portrait.is_some() {
                    size
                } else if compact {
                    116.
                } else {
                    158.
                };
                s.child(
                    col()
                        .relative()
                        .flex_none()
                        .overflow_hidden()
                        .child(ledger_art(p))
                        .min_h(px(size))
                        .pt_2()
                        .pb_3()
                        .pl_3()
                        .pr(px(size))
                        .justify_end()
                        .child(div().absolute().right_0().bottom_0().child(
                            if let Some(portrait) = portrait {
                                div()
                                    .relative()
                                    .size(px(size))
                                    .child(portrait)
                                    .into_any_element()
                            } else {
                                col()
                                    .relative()
                                    .w(px(size))
                                    .p_2()
                                    .items_center()
                                    .child(ink::ticket(p.panel, p.ink))
                                    .child(avatar(face, if compact { 48. } else { 68. }))
                                    .child(ledger_type(
                                        "ENTRY",
                                        if compact { 22. } else { 30. },
                                        p.ok,
                                    ))
                                    .into_any_element()
                            },
                        ))
                        .child(
                            col()
                                .flex_none()
                                .items_start()
                                .child(
                                    ledger_type(
                                        if checked { "READY" } else { "BRIEF" },
                                        if compact { 32. } else { 52. },
                                        p.ink,
                                    )
                                    .bg(p.panel)
                                    .px_2(),
                                )
                                .child(work_ticket(
                                    flow.name.clone(),
                                    if compact { 24. } else { 32. },
                                    if checked { p.ok } else { p.ink },
                                    p,
                                ))
                                .child(
                                    label(
                                        format!("已保存的工作流 · 入口 @{}", flow.entry),
                                        BODY,
                                        p.ink,
                                    )
                                    .max_w_full()
                                    .bg(p.panel)
                                    .px_2()
                                    .py_1(),
                                ),
                        ),
                )
            })
            .when(!p.experimental, |s| {
                s.child(
                    row()
                        .gap_3()
                        .flex_shrink_0()
                        .child(
                            col()
                                .min_w_0()
                                .flex_1()
                                .child(heading(flow.name.clone(), p))
                                .child(label(
                                    format!("已保存的工作流 · 入口 @{}", flow.entry),
                                    12.,
                                    p.muted,
                                )),
                        )
                        .child(self.work_link(
                            "launch-pick",
                            "更换模板",
                            Action::Go(Page::Pick),
                            cx,
                        )),
                )
            })
            .when(unsaved, |body| {
                body.child(
                    label(
                        "此模板有未保存的修改。本次派单只使用已保存的定义。",
                        13.,
                        p.warn,
                    )
                    .flex_shrink_0(),
                )
            })
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .flex_shrink_0()
                    .child(if p.experimental {
                        row()
                            .flex_grow(1.)
                            .child(work_ticket("本次简报", 16., p.ink, p))
                    } else {
                        section("本次简报", p).flex_grow(1.)
                    })
                    .when(restored, |r| {
                        r.child(label("已恢复暂存内容", 12., p.accent))
                    })
                    .when(count > 0, |r| {
                        r.child(self.work_link(
                            "brief-next",
                            format!("切换暂存稿 · {count}"),
                            Action::SwitchBrief(1),
                            cx,
                        ))
                    })
                    .child(self.work_link(
                        "brief-original",
                        "恢复原文",
                        Action::SwitchBrief(0),
                        cx,
                    )),
            );
        if let Some(linked) = model.launch.answer_linked() {
            let idle = model.busy().is_none();
            form = form.child(choice("link-quoted-answer", linked, p)
                .aria_label("关联原会话，允许工作流回读完整会话并回传进展")
                .aria_selected(linked)
                .items_start()
                .child(glyph(if linked { "square-check" } else { "square" },17.,p.accent))
                .child(col().flex_1().min_w_0().gap_1()
                    .child(section("关联原会话", p))
                    .child(label(if linked {
                        "工作流可按需读取整个原会话，进展和结果会回传。取消关联后需重新预检。"
                    } else {
                        "仅传本次简报。关联后，工作流可按需读取整个原会话并回传进展和结果。"
                    }, CAPTION, if linked { p.warn } else { p.muted })))
                .when(idle, |item| item.on_click(cx.listener(|this, _, _, cx| {
                    this.flush_inputs(cx);
                    this.model.launch.toggle_answer_link();
                    cx.notify();
                })))
                .when(!idle, |item| item.tab_stop(false).cursor_default().opacity(0.55)));
        } else if matches!(model.launch.source, Source::Chat(_) | Source::Todo { .. }) {
            form = form.child(
                label(
                    "已关联原会话。工作流可按需读取完整会话，并回传进展和结果。",
                    CAPTION,
                    p.muted,
                )
                .flex_none(),
            );
        }
        let reply = flow.is_reply();
        let github = !reply && model.github_sync_declared();
        let destination = model.checked_destination();
        let brief_ok = !model.value(Key::Brief).trim().is_empty();
        form = form.child(
            col()
                .flex_none()
                .gap(px(6.))
                .child({
                    let field =
                        self.field(Key::Brief, "写明目标、范围与验收标准…", true, window, cx);
                    if p.experimental {
                        div()
                            .border_2()
                            .border_color(p.ink)
                            .child(field)
                            .into_any_element()
                    } else {
                        field
                    }
                })
                .child(label(
                    if reply {
                        "仅在本主题内回复，不执行命令、不写入文件、不发布，也不产生正式交付。"
                    } else {
                        "切换模板时会暂存本次编辑。修改简报或发布要求后，需要重新预检。"
                    },
                    12.,
                    p.muted,
                )),
        );
        if github {
            let policy = if publish {
                "任务必须发布到预检确认的目标。"
            } else {
                "工作流仍可能按 GitHub 同步规则对外发布，目标以执行时为准。"
            };
            let details = col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(section("要求发布到 GitHub", p))
                .child(label(policy, CAPTION, p.muted))
                .when_some(destination, |c, target| {
                    c.child(motion::enter(
                        label(format!("预检目标 · {target}"), BODY, p.accent),
                        "publication-target",
                        motion::Entrance::Row,
                    ))
                });
            form = form.child(
                choice("launch-publish", publish, p)
                    .aria_selected(publish)
                    .items_start()
                    .child(glyph(
                        if publish { "square-check" } else { "square" },
                        17.,
                        p.accent,
                    ))
                    .child(details)
                    .on_click(Desktop::on_click(cx, Action::Publish)),
            );
        }
        let (hint, tint) = if checked && reply {
            ("预检通过。确认后将在目标项目中启动单角色回复。", p.ok)
        } else if checked && github && !publish {
            ("预检通过。同步规则仍可能向 GitHub 发布。", p.warn)
        } else if checked && publish {
            ("预检通过。本次交付必须发布到 GitHub。", p.ok)
        } else if checked {
            ("预检通过，确认后将冻结定义并派单。", p.ok)
        } else if !has_project {
            ("请选择项目目录。", p.warn)
        } else if !brief_ok {
            ("请填写本次简报。", p.muted)
        } else {
            ("预检只核对配置和工作流，不会创建任务。", p.muted)
        };
        let action = if checked {
            self.work_button(
                "confirm-start",
                if reply {
                    "确认启动回复"
                } else {
                    "确认派单"
                },
                true,
                Action::Start,
                cx,
            )
        } else {
            self.work_control(
                "preflight",
                "运行预检",
                true,
                (has_project && brief_ok).then_some(Action::Preflight),
                cx,
            )
        };
        let controls = footer(p)
            .when(checked, |bar| bar.bg(tint.opacity(0.07)))
            .when(p.experimental, |bar| {
                bar.bg(p.panel).border_t(px(3.)).border_color(if checked {
                    tint
                } else {
                    p.accent_fill
                })
            })
            .child(glyph(
                if checked {
                    "circle-check"
                } else {
                    "shield-check"
                },
                16.,
                tint,
            ))
            .child(label(hint, BODY, tint).flex_1().min_w_0())
            .child(action);
        let main = col()
            .flex_1()
            .min_h_0()
            .when(p.experimental, |s| {
                s.relative().child(ink::stage("", false))
            })
            .child(form)
            .child(if checked {
                motion::enter(controls, "preflight-result", motion::Entrance::Row)
            } else {
                controls.into_any_element()
            });
        layout(header, main, side)
    }
}
