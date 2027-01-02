use super::*;

fn action(control: Stateful<Div>, cmd: Studio, cx: &Context<Desktop>) -> Stateful<Div> {
    control.on_click(Desktop::on_click(cx, Action::Studio(cmd)))
}
fn tool(id: &'static str, icon: &'static str, text: &'static str, p: Palette) -> Stateful<Div> {
    icon_button(id, icon, p)
        .w_auto()
        .px_2()
        .gap_1()
        .aria_label(text)
        .child(label(text, BODY, p.ink).whitespace_nowrap())
}

fn control(
    id: &'static str,
    name: &'static str,
    title: impl Into<SharedString>,
    p: Palette,
) -> Stateful<Div> {
    let title = title.into();
    icon_button(id, name, p)
        .aria_label(title.clone())
        .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(title.clone()).build(w, cx))
}

fn separator(p: Palette) -> Div {
    div().h(px(17.)).w(px(1.)).bg(p.line).mx_1()
}
impl Desktop {
    pub(in crate::desktop) fn board_tools(&self, window: &Window, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let width = self.content_width(window);
        use crate::model::studio::View;
        let studio = &self.model.studio;
        let graph = studio.view == View::Graph;
        let show = Metrics::new(width, &self.board).side > 0.;
        let projection = self.board.projection.as_ref().filter(|_| graph);
        let selected = projection.and_then(|board| {
            board
                .scene
                .nodes
                .iter()
                .find(|n| !board.all && n.key == board.selected)
        });
        let ready = studio.key().is_some()
            && !studio.dirty()
            && !studio.overlay()
            && projection.map_or_else(|| studio.issue().is_none(), |b| b.issue.is_none());
        let launch = button_enabled("board-launch", "运行", p, true, ready).aria_label("发起任务");
        let mut views = row()
            .flex_none()
            .gap_1()
            .bg(p.well)
            .rounded(px(FIELD_RADIUS))
            .p(px(2.));
        for (id, icon, title, selected, command) in [
            (
                "board-roles",
                "network",
                "关系画布",
                graph,
                Studio::View(View::Graph),
            ),
            (
                "board-paper",
                "file-pen-line",
                "规则手稿",
                !graph,
                Studio::View(View::Manuscript),
            ),
        ] {
            let tab = if width < 900. {
                control(id, icon, title, p)
            } else {
                button(id, title, p, false)
                    .aria_label(title)
                    .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(title).build(w, cx))
            };
            views = views.child(action(
                tab.aria_selected(selected)
                    .bg(row_selection(p, selected))
                    .when(p.experimental && selected, |s| {
                        s.bg(p.accent_fill).font_weight(FontWeight::BLACK).italic()
                    }),
                command,
                cx,
            ));
        }
        row()
            .gap_1()
            .flex_none()
            .child(views)
            .child(action(
                if width < 900. {
                    control("board-catalog", "zap", "查看与新建 Hook", p)
                } else {
                    tool("board-catalog", "zap", "Hooks", p)
                },
                Studio::Hooks(None),
                cx,
            ))
            .when_some(
                selected.filter(|n| !show || n.key.role().is_some()),
                |bar, n| bar.child(selection(n, show, p, cx)),
            )
            .child(action(
                if width < 1070. {
                    control("board-add", "user-plus", "添加角色", p)
                } else {
                    tool("board-add", "user-plus", "添加角色", p)
                },
                Studio::Add,
                cx,
            ))
            .when(graph, |bar| {
                bar.child(
                    control(
                        "board-panel",
                        "panel-right",
                        if show { "隐藏详情" } else { "显示详情" },
                        p,
                    )
                    .aria_expanded(show)
                    .when(show, |el| el.bg(p.selected))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.board.show = Some(!show);
                        cx.notify();
                    })),
                )
            })
            .child(if ready {
                action(launch, Studio::Launch, cx)
            } else {
                launch
            })
    }
}

pub(super) const ISSUE_HEIGHT: f32 = 40.;

pub(super) fn issue(
    d: &Design,
    issue: Option<String>,
    p: Palette,
    cx: &Context<Desktop>,
) -> Option<Div> {
    let text = issue
        .as_deref()
        .or_else(|| d.external_effects())?
        .to_owned();
    Some(
        row()
            .flex_none()
            .gap_2()
            .px(px(SECTION_GAP))
            .min_h(px(ISSUE_HEIGHT))
            .child(glyph("triangle-alert", 16., p.warn))
            .child(label(text, BODY, p.ink).flex_1().min_w_0())
            .when(issue.is_some(), |row| {
                row.child(action(
                    button("board-issue", "检查交付与复核", p, false).text_color(p.warn),
                    Studio::Delivery,
                    cx,
                ))
            }),
    )
}
// Keep commands at control size even when zoomed out or panning away from the selection.
fn selection(n: &Node, show: bool, p: Palette, cx: &Context<Desktop>) -> Div {
    let mut tools = row().flex_none().gap_1();
    let key = n.key.clone();
    if let Some(id) = key.role() {
        if n.self_call {
            let text = if n.limit > 0 {
                format!("自调用 · {} 次", n.limit)
            } else {
                "自调用已关闭".to_owned()
            };
            tools = tools.child(action(
                control("board-self", "rotate-cw", text, p),
                Studio::Call(id.into(), id.into()),
                cx,
            ));
        }
        tools = tools.child(action(
            control("board-revise", "feather", "用一句话修改角色", p),
            Studio::ReviseRole(id.into()),
            cx,
        ));
        if !show {
            tools = tools.child(
                control("board-associations", "git-branch", "查看关联", p).on_click(cx.listener(
                    |s, _, _, cx| {
                        s.board.show = Some(true);
                        s.inspector.show_associations();
                        cx.notify();
                    },
                )),
            );
        }
    }
    if show {
        return tools;
    }
    tools.child(
        control(
            "board-edit",
            "pencil",
            if key.role().is_some() {
                "编辑角色"
            } else {
                "编辑规则"
            },
            p,
        )
        .on_click(cx.listener(move |s, _, w, cx| s.board_edit(key.clone(), w, cx))),
    )
}

pub(super) fn foot(b: &Board, scene: &Scene, width: f32, p: Palette, cx: &Context<Desktop>) -> Div {
    let small = width < 875.;
    let legend = row()
        .gap_3()
        .when(small, |row| row.gap_2())
        .flex_none()
        .children(
            [
                (Kind::Message, "发送消息"),
                (Kind::Wait, "等待约束"),
                (Kind::Filter, "目标筛选"),
                (Kind::Call, "推荐委派"),
                (Kind::Hint, "提示词引用"),
                (Kind::Agent, "角色事件"),
                (Kind::Before, "工具前"),
                (Kind::After, "工具后"),
                (Kind::Activate, "激活角色"),
                (Kind::Workflow, "工作流"),
            ]
            .into_iter()
            .filter(|(kind, _)| scene.edges.iter().any(|e| e.kind == *kind))
            .map(|(kind, text)| draw::legend(kind, text, p, small)),
        )
        .when(
            scene.nodes.iter().any(|n| n.self_call || n.limit > 0),
            |legend| {
                legend.child(
                    row()
                        .gap_1()
                        .child(glyph("rotate-cw", BODY, p.accent))
                        .child(label("自调用", CAPTION, p.muted).whitespace_nowrap()),
                )
            },
        );
    let zoom = |id, name, title, factor| {
        control(id, name, title, p).on_click(cx.listener(move |s, _, _, cx| {
            s.board.zoom(factor);
            cx.notify();
        }))
    };
    row()
        .flex_none()
        .px(px(if small { 10. } else { SECTION_GAP }))
        .gap_1()
        .border_t_1()
        .border_color(p.line)
        .bg(p.panel)
        .child(
            row()
                .id("board-legend")
                .flex_1()
                .min_w_0()
                .overflow_x_scroll()
                .child(legend),
        )
        .child(
            {
                let title = if b.all {
                    "聚焦选中项"
                } else {
                    "返回全图"
                };
                if width < 625. {
                    control("board-overview", "network", title, p)
                } else {
                    tool("board-overview", "network", title, p).when(p.experimental, |s| {
                        s.bg(p.card).rounded_none().border_b_2().border_color(p.ok)
                    })
                }
            }
            .on_click(cx.listener(|s, _, _, cx| {
                s.board.toggle();
                cx.notify();
            })),
        )
        .when(!b.offsets[usize::from(p.experimental)].is_empty(), |el| {
            el.child(
                control("board-reset", "rotate-cw", "重置布局", p).on_click(cx.listener(
                    |s, _, _, cx| {
                        s.board.offsets[usize::from(s.palette.experimental)].clear();
                        s.board.fit();
                        cx.notify();
                    },
                )),
            )
        })
        .child(separator(p))
        .child(zoom("board-less", "minus", "缩小", 1. / 1.2))
        .child(
            label(format!("{:.0}%", b.camera.zoom * 100.), BODY, p.ink)
                .when(p.experimental, |s| {
                    s.text_color(p.ok).font_weight(FontWeight::BLACK)
                })
                .w(px(42.))
                .text_center()
                .flex_none(),
        )
        .child(zoom("board-more", "plus", "放大", 1.2))
        .child(
            control("board-fit", "focus", "适应画布", p).on_click(cx.listener(|s, _, _, cx| {
                s.board.travel(Camera::default());
                cx.notify();
            })),
        )
}

pub(super) fn hook_details(
    d: &Design,
    g: &Group,
    i: usize,
    p: Palette,
    cx: &Context<Desktop>,
) -> AnyElement {
    let Some(h) = g.hooks.first() else {
        return div().into_any_element();
    };
    let (icon, kind) = stamp(h);
    let heading = |title: &'static str| label(title, BODY, p.ink).font_weight(FontWeight::SEMIBOLD);
    let section = || col().flex_none().gap_2();
    let step = |idx: usize, role: Option<&str>, detail: String| {
        let mut step = row()
            .id(("board-path", idx))
            .gap_2()
            .px_1()
            .py_1()
            .when(!p.experimental, |s| s.rounded(px(CONTROL_RADIUS)))
            .flex_none();
        if let Some(id) = role {
            let id = id.to_owned();
            step = if p.experimental {
                menu_option(step, p)
                    .rounded_none()
                    .px_1()
                    .min_h_0()
                    .aria_label(format!("定位角色 {}", d.label(&id)))
            } else {
                step.cursor_pointer()
                    .tab_index(0)
                    .focus_visible(move |s| s.bg(p.selected))
                    .hover(move |s| s.bg(p.hover))
            }
            .child(avatar(d.face(&id), 26.))
            .child(
                label(d.label(&id).to_owned(), BODY, p.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .min_w_0(),
            )
            .on_click(cx.listener(move |s, _, _, cx| {
                s.board.focus_role(id.clone());
                cx.notify();
            }));
        } else {
            step = step.child(heading("整个工作流"));
        }
        step.child(div().flex_1())
            .child(label(detail, CAPTION, p.muted).min_w_0().text_right())
    };
    let mut path = section().child(heading("触发来源"));
    for (j, trigger) in g.hooks.iter().enumerate() {
        let mut details = event_label(trigger.event).to_owned();
        if !trigger.tool.is_empty() {
            details.push_str(&format!(
                " · {}",
                crate::model::studio::rules::tool_label(&trigger.tool)
            ));
        }
        if let Some(target) = target(d, trigger) {
            details.push_str(&format!(" → {}", d.label(target)));
        }
        path = path.child(step(
            j,
            (!trigger.event.global()).then_some(trigger.role.as_str()),
            details,
        ));
    }
    let handler = h.handler.strip_prefix("agent:");
    if let Some(recipient) = d.hook_recipient(h) {
        path = path.child(heading("发送消息")).child(step(
            g.hooks.len(),
            Some(recipient),
            "接收角色".into(),
        ));
    } else if let Some(id) = handler {
        path = path.child(heading("激活角色")).child(step(
            g.hooks.len(),
            Some(id),
            "新建独立会话".into(),
        ));
    } else {
        path = path.child(heading("执行动作")).child(label(
            crate::model::studio::rules::action(d, &h.handler),
            BODY,
            p.ink,
        ));
    }
    if !h.prompt.is_empty() {
        path = path.child(label(h.prompt.clone(), BODY, p.muted));
    }
    let data = match h.handler.as_str() {
        "sample" => "使用事件发生时的来源会话，后续消息不参与本次采样。",
        "run_checks" => "读取当前代码候选、项目检查配置和证据版本。",
        "collect_citations" => "核对本次返回的文本和检索所得的来源。",
        "offer_handoff" => "读取本次交付和有效回执，由用户决定是否继续。",
        _ if handler.is_some() => {
            "接收任务简报、来源和版本。候选内容、工具结果和历史消息按引用读取。"
        }
        _ => "使用事件对应的任务标识和状态。",
    };
    col()
        .size_full()
        .overflow_hidden()
        .child(
            col()
                .id(("board-hook-detail", i))
                .size_full()
                .overflow_y_scroll()
                .p(px(SECTION_GAP))
                .child(
                    col()
                        .flex_none()
                        .gap_3()
                        .child(
                            row()
                                .gap_2()
                                .child(glyph("zap", 15., p.muted))
                                .child(
                                    label(
                                        if h.event.global() {
                                            "工作流 Hook"
                                        } else {
                                            "角色 Hook"
                                        },
                                        CAPTION,
                                        p.muted,
                                    )
                                    .flex_1(),
                                )
                                .child(label(mode(h), CAPTION, p.muted)),
                        )
                        .child(
                            row()
                                .gap_3()
                                .child(
                                    draw::badge(icon, kind.color(p), 36.)
                                        .rounded(px(FIELD_RADIUS))
                                        .bg(kind.color(p).opacity(0.075)),
                                )
                                .child(
                                    label(g.name.clone(), 16., p.ink)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .when(p.experimental, |s| {
                                            s.italic()
                                                .font_weight(FontWeight::BLACK)
                                                .bg(p.accent_fill)
                                                .px_2()
                                                .py_1()
                                        })
                                        .min_w_0()
                                        .flex_1(),
                                )
                                .child(
                                    control("board-hook-edit", "pencil", "编辑规则", p).on_click(
                                        cx.listener(move |s, _, w, cx| {
                                            s.open_rules(Some(i), w, cx)
                                        }),
                                    ),
                                ),
                        )
                        .child(label(
                            if h.asynchronous {
                                "登记后继续执行，结果单独记录。"
                            } else {
                                "触发后等待处理结果，再继续执行。"
                            },
                            BODY,
                            p.muted,
                        ))
                        .child(divider(p))
                        .child(path)
                        .child(divider(p))
                        .child(
                            section()
                                .child(
                                    row()
                                        .gap_2()
                                        .child(glyph("database", 15., p.muted))
                                        .child(heading("可用数据")),
                                )
                                .child(label(data, BODY, p.muted)),
                        ),
                ),
        )
        .into_any_element()
}
