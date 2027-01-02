use super::*;
use orbita::workflow::library::HookAction;
use orbita_app::engine::workflows::{Event, Hook};
use studio::{Design, rules as catalog};

use super::super::board::{cutout, lettering};

fn role_cover(face: usize, number: Option<usize>, title: &str, meta: Div, p: Palette) -> Div {
    let art = cutout(face, 211., 0., -12.);
    let full = art.is_some();
    let mut cover = col()
        .relative()
        .flex_none()
        .w_full()
        .overflow_hidden()
        .child(ink::print(move |win, o, w, h| {
            ink::polygon(
                win,
                o,
                p.ink,
                &[(0., h * 0.07), (w, 0.), (w, h * 0.87), (0., h)],
            );
            let center = o + point(px(w * 0.75), px(h * 0.42));
            for i in 0..8 {
                ink::star(
                    win,
                    center,
                    h * (1.02 - i as f32 * 0.12),
                    -1.2,
                    if i % 2 == 0 { ink::BLACK } else { ink::PAPER },
                );
            }
            ink::polygon(
                win,
                o,
                p.accent_fill,
                &[
                    (0., 0.),
                    (w * 0.60, 0.),
                    (w * 0.23, h * 0.63),
                    (w * 0.38, h * 0.51),
                    (0., h),
                ],
            );
            ink::screen(win, o, w * 0.44, h, p.panel.opacity(0.55));
        }));
    if let Some(art) = art {
        cover = cover.child(
            div()
                .absolute()
                .right_0()
                .top_0()
                .w(px(211.))
                .h(px(196.))
                .child(art),
        );
    }
    let mut top = row()
        .relative()
        .flex_none()
        .px_2()
        .h(px(if full { 108. } else { 91. }))
        .gap_2()
        .child(
            col()
                .items_start()
                .gap_1()
                .when_some(number, |s, i| {
                    s.child(
                        row()
                            .relative()
                            .px_2()
                            .child(ink::ticket(p.panel, p.ink))
                            .child(lettering(format!("{i:02}"), 46., p.ink)),
                    )
                })
                .child(
                    row()
                        .relative()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .child(ink::ticket(p.ok, p.panel))
                        .child(glyph("pencil", 13., p.panel))
                        .child(label("编辑", CAPTION, p.panel).font_weight(FontWeight::BLACK)),
                ),
        );
    if !full {
        top = top.child(div().flex_1()).child(
            row()
                .relative()
                .p_2()
                .child(ink::ticket(p.panel, p.ink))
                .child(avatar(face, 68.)),
        );
    }
    cover
        .child(top)
        .child(
            row()
                .relative()
                .px_3()
                .py_1()
                .child(ink::ticket(if full { p.ink } else { p.ok }, p.panel))
                .child(
                    lettering(title.to_owned(), if full { 24. } else { 29. }, p.panel)
                        .min_w_0()
                        .text_ellipsis()
                        .line_clamp(2),
                ),
        )
        .child(meta.bg(p.panel).px_2().py(px(2.)))
}

fn trigger(d: &Design, h: &Hook) -> String {
    let event = match h.event {
        Event::BeforeAgent => "角色开始前",
        Event::AfterAgent => "角色返回前",
        Event::BeforeTool => "工具执行前",
        Event::AfterTool => "工具执行后",
        Event::BeforeWorkflow => "工作流开始前",
        Event::AfterWorkflow => "工作流结束后",
    };
    if h.event.global() {
        return event.to_owned();
    }
    let mut text = format!("{} · {event}", d.label(&h.role));
    let target = catalog::target(d, h);
    if !h.tool.is_empty() {
        text.push_str(" · ");
        text.push_str(&catalog::tool_label(&h.tool));
    }
    if let Some(target) = target {
        text.push_str(" → ");
        text.push_str(d.label(target));
    }
    text
}

fn handler_icon(h: &Hook, p: Palette) -> AnyElement {
    let icon = match h.handler.as_str() {
        id if id.starts_with("agent:") => "git-branch",
        "github_sync" => "cloud-upload",
        "run_checks" => "terminal",
        "collect_citations" => "file-check-2",
        "offer_handoff" => "arrow-right",
        "sample" if h.event == Event::AfterTool => "zap",
        "sample" if h.event == Event::BeforeTool => "shield-check",
        _ => "scan",
    };
    glyph(icon, 16., if p.experimental { p.ok } else { p.muted })
}

fn pane_action(
    id: &'static str,
    icon: &'static str,
    title: &'static str,
    p: Palette,
) -> Stateful<Div> {
    menu_option(action_row(id), p)
        .gap(px(8.))
        .aria_label(title)
        .when(p.experimental, |v| {
            v.relative().rounded_none().py_1().child(ink::ticket(
                p.card,
                if id == "add-call" { p.ok } else { p.line },
            ))
        })
        .child(glyph(
            icon,
            16.,
            if p.experimental { p.ok } else { p.muted },
        ))
        .child(
            label(title, BODY, p.ink)
                .flex_1()
                .min_w_0()
                .when(p.experimental, |s| s.font_weight(FontWeight::BOLD)),
        )
        .child(glyph("chevron-right", 13., p.faint))
}

fn disclosure(id: &'static str, title: &'static str, collapsed: bool, p: Palette) -> Stateful<Div> {
    menu_option(action_row(id), p)
        .flex_1()
        .aria_expanded(!collapsed)
        .aria_label(format!(
            "{}{title}",
            if collapsed { "展开" } else { "收起" }
        ))
        .gap(px(4.))
        .px_0()
        .child(glyph(
            if collapsed {
                "chevron-right"
            } else {
                "chevron-down"
            },
            14.,
            if p.experimental && !collapsed {
                p.ok
            } else {
                p.muted
            },
        ))
        .child(if p.experimental && !collapsed {
            paper_title(title, 15., p)
        } else {
            heading(title, p)
        })
}

impl Desktop {
    fn library_rules(&self, d: &Design, id: &str, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let open = self.model.studio.show_library_hooks;
        let mut view = block().child(
            disclosure("role-library-hooks", "复用协作库 Hook", !open, p).on_click(cx.listener(
                |this, _, _, cx| {
                    this.model.studio.show_library_hooks = !this.model.studio.show_library_hooks;
                    cx.notify();
                },
            )),
        );
        if !open {
            return view;
        }
        if let Some(error) = &self.collection.load_error {
            return view.child(note(format!("无法读取协作库 · {error}"), p));
        }
        let mut found = false;
        for item in &self.collection.shelf.hooks {
            let HookAction::Workflow { event, rule } = &item.action else {
                continue;
            };
            if !found {
                view = view.child(note(
                    "点击追加到同一事件末尾。保存前请核对依赖、外发范围与终审顺序。",
                    p,
                ));
                found = true;
            }
            let scope = if matches!(event.as_str(), "before_workflow" | "after_workflow") {
                "整个工作流"
            } else {
                "当前角色"
            };
            let target = id.to_owned();
            let hook = item.clone();
            let title = format!("{} · {scope}", item.name);
            let mut details = vec![
                Event::ALL
                    .into_iter()
                    .find(|e| e.name() == event)
                    .map(crate::desktop::rules::event_name)
                    .unwrap_or("未知事件")
                    .to_owned(),
            ];
            if let Some(tool) = rule["tool"].as_str() {
                details.push(catalog::tool_label(tool));
            }
            if let Some(handler) = rule["handler"].as_str() {
                details.push(catalog::action(d, handler));
            }
            if let Some(role) = rule["target"].as_str() {
                details.push(format!("委派给 {}", d.label(role)));
            }
            if rule["handler"] == catalog::SEND
                && let Some(role) = rule["recipient"].as_str()
            {
                details.push(format!("发送给 {}", d.label(role)));
            }
            details.push(crate::desktop::rules::execution_mode(rule["async"] == true).into());
            view = view.child(
                menu_option(action_row(format!("reuse-hook-{}", item.id)), p)
                    .aria_label(format!("追加 {title}"))
                    .when(p.experimental, |v| v.bg(p.card).py_2().gap_1())
                    .child(
                        col()
                            .min_w_0()
                            .flex_1()
                            .child(heading(title, p))
                            .child(note(details.join(" · "), p)),
                    )
                    .child(glyph("plus", 14., p.muted))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.reuse_library_hook(target.clone(), hook.clone(), w, cx);
                    })),
            );
        }
        if !found {
            view = view.child(note("协作库中还没有工作流 Hook。", p));
        }
        view
    }

    pub(in crate::desktop) fn inspector(
        &mut self,
        show_delivery: bool,
        number: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let Ok(d) = self.model.studio.design() else {
            return div().into_any_element();
        };
        let id = self
            .board
            .role()
            .filter(|id| d.role(id).is_object())
            .unwrap_or_else(|| d.entry())
            .to_owned();
        if self.inspector.side_role != id {
            self.inspector.side_role.clone_from(&id);
            self.inspector.side_scroll = ScrollHandle::new();
        }
        let role = d.role(&id);
        let export_id = id.clone();
        let web = d.is_web(&id);
        let mut meta = row().gap(px(5.));
        if web || id == d.entry() {
            meta = meta.child(
                note(
                    if web {
                        "公开检索 ·"
                    } else {
                        "入口角色 ·"
                    },
                    p,
                )
                .flex_none(),
            );
        }
        let mut identity = click("role-edit", p, C::Role(id.clone()), cx)
            .aria_label(format!("编辑角色 {}", d.label(&id)))
            .flex_col()
            .w_full()
            .items_start()
            .px(px(4.))
            .when(p.experimental, |v| v.px_0().gap(px(4.)))
            .child(if p.experimental {
                role_cover(
                    d.face(&id),
                    number,
                    d.label(&id),
                    meta.child(
                        note(format!("@{id}"), p)
                            .min_w_0()
                            .truncate()
                            .text_color(p.ok),
                    ),
                    p,
                )
            } else {
                row()
                    .w_full()
                    .gap(px(10.))
                    .child(avatar(d.face(&id), 40.))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                label(d.label(&id).to_owned(), 16., p.ink)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate(),
                            )
                            .child(meta.child(note(format!("@{id}"), p).min_w_0().truncate())),
                    )
                    .child(glyph("pencil", 15., p.muted))
            })
            .child(note(d.caption(&id).to_owned(), p));
        identity = identity.child(note(
            role_model(
                role["model"].as_str().unwrap_or_default(),
                role["thinking"].as_str(),
            ),
            p,
        ));
        let reply = d.raw["outcome"] == "reply";
        let summary = if reply {
            "仅回复 · 不使用工具".into()
        } else if let Some(tools) = role["tools"].as_object() {
            if tools.is_empty() {
                "自定义清单 · 已关闭可选工具".into()
            } else {
                format!(
                    "自定义清单 · {}",
                    tools.keys().cloned().collect::<Vec<_>>().join("、")
                )
            }
        } else {
            "能力 · 随阶段开放".into()
        };
        identity = identity.child(note(summary, p));
        if !web
            && !reply
            && let Some(gaps) = Self::tool_gaps(&role["tools"])
        {
            identity = identity.child(note(format!("{gaps}。点击角色，在能力设置中调整。"), p));
        }
        let export = block().child(pane_action("collect-role", "plus", "另存到协作库", p)
            .on_click(cx.listener(move |this, _, w, cx| this.collect_studio_role(&export_id,w,cx))))
            .child(note("先预览角色副本。自定义能力和独立规则会一并入库。委派设置、原生检索及依赖原角色的规则留在工作流。",p));
        let mut targets = block().gap(px(4.)).child(
            row()
                .gap_1()
                .child(
                    disclosure(
                        "toggle-delegates",
                        "委派设置",
                        self.inspector.delegates_collapsed,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.inspector.delegates_collapsed = !this.inspector.delegates_collapsed;
                        cx.notify();
                    })),
                )
                .child(
                    icon("delegate-edit", "pencil", C::Delegates(id.clone()), p, cx)
                        .aria_label("编辑委派设置")
                        .tooltip(|w, c| {
                            gpui_component::tooltip::Tooltip::new("查看关联与编辑委派设置")
                                .build(w, c)
                        }),
                ),
        );
        if !self.inspector.delegates_collapsed {
            let mut peers = block().gap(px(4.));
            let ids = d.related_targets(&id);
            let incoming = d
                .ids()
                .into_iter()
                .filter(|from| *from != id && d.related_targets(from).contains(&id));
            for (target, inbound) in ids
                .iter()
                .cloned()
                .map(|to| (to, false))
                .chain(incoming.map(|from| (from, true)))
            {
                let target = &target;
                let (from, recipient) = if inbound {
                    (target, &id)
                } else {
                    (&id, target)
                };
                let to = target.clone();
                let same = target == &id;
                let name = if same {
                    "自身 · 新会话".to_owned()
                } else {
                    d.label(target).to_owned()
                };
                peers = peers.child(
                    menu_option(action_row(format!("focus-{inbound}-{target}")), p)
                        .aria_label(format!("{} → {}", d.label(from), d.label(recipient)))
                        .gap(px(6.))
                        .when(p.experimental, |v| v.bg(p.card).px_1())
                        .py(px(3.))
                        .when(!same, |el| {
                            el.child(glyph(
                                if inbound { "arrow-left" } else { "arrow-right" },
                                14.,
                                p.muted,
                            ))
                        })
                        .child(if same {
                            glyph("rotate-cw", 18., p.muted)
                        } else {
                            role_face(d.face(target), 20., p)
                        })
                        .child(label(name, BODY, p.ink).min_w_0().flex_1().truncate())
                        .when(contains(&d.role(from)["wait_for"], recipient), |v| {
                            v.child(note("强制等待", p).flex_none().when(p.experimental, |v| {
                                v.bg(p.selected).text_color(p.ink).px_1()
                            }))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.board.focus_role(to.clone());
                            cx.notify();
                        })),
                );
            }
            peers = peers.child(
                note(
                    if web {
                        "公开检索回合只处理独立公开问题，不发起委派。"
                    } else if reply
                        || (role["tools"].is_object()
                            && role["tools"].get("delegate_task").is_none())
                    {
                        "当前角色未启用主动委派。"
                    } else if ids.is_empty() {
                        "尚未指定下游角色。可按需委派。"
                    } else {
                        "推荐、引用和强制等待均不限制委派目标。"
                    },
                    p,
                )
                .pl(px(18.)),
            );
            targets = targets.child(enter(peers, "role-peers", Entrance::Row));
        }
        if !web {
            targets = targets.child(
                pane_action("add-call", "plus", "添加委派说明", p)
                    .on_click(Desktop::on_click(cx, action(C::Connect(id.clone())))),
            );
        }
        let mut hooks = block().gap(px(4.)).child(
            row().gap_1().child(
                disclosure(
                    "toggle-hooks",
                    "关联 Hook",
                    self.inspector.hooks_collapsed,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.inspector.hooks_collapsed = !this.inspector.hooks_collapsed;
                    cx.notify();
                })),
            ),
        );
        if !self.inspector.hooks_collapsed {
            let mut related_hooks = block().gap(px(4.));
            let mut found = false;
            for (index, group) in catalog::groups(d).into_iter().enumerate() {
                let mut related = group
                    .hooks
                    .iter()
                    .filter(|h| {
                        (!h.event.global() && h.role == id)
                            || h.handler.strip_prefix("agent:") == Some(id.as_str())
                            || d.hook_recipient(h) == Some(id.as_str())
                            || d.hook_filters(h).any(|peer| peer == id)
                    })
                    .peekable();
                let Some(&h) = related.peek() else {
                    continue;
                };
                found = true;
                let descriptions = related.map(|source| note(trigger(d, source), p));
                related_hooks = related_hooks.child(
                    menu_option(row().id(("role-hook", index)), p)
                        .aria_label(format!("查看关联 Hook {}", group.name))
                        .when(p.experimental, |v| {
                            v.bg(p.card).px_1().border_l_2().border_color(p.ok)
                        })
                        .gap(px(6.))
                        .py(px(5.))
                        .items_start()
                        .child(handler_icon(h, p))
                        .child(
                            col()
                                .min_w_0()
                                .flex_1()
                                .gap(px(2.))
                                .child(
                                    row()
                                        .gap_1()
                                        .child(heading(group.name, p).min_w_0().flex_1().truncate())
                                        .child(
                                            note(
                                                crate::desktop::rules::execution_mode(
                                                    h.asynchronous,
                                                ),
                                                p,
                                            )
                                            .flex_none(),
                                        ),
                                )
                                .children(descriptions),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.board.focus_hook(index);
                            cx.notify();
                        })),
                );
            }
            if !found {
                related_hooks = related_hooks.child(note("此角色暂无关联规则。", p).pl(px(18.)));
            }
            hooks = hooks.child(enter(related_hooks, "role-hooks", Entrance::Row));
        }
        col()
            .id(SharedString::from(format!("role-side-{id}")))
            .track_scroll(&self.inspector.side_scroll)
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(if p.experimental { 10. } else { SECTION_GAP }))
            .gap(px(if p.experimental { 7. } else { 10. }))
            .child(identity)
            .child(divider(p))
            .child(targets)
            .child(divider(p))
            .child(hooks)
            .when(!reply, |panel| panel.child(self.library_rules(d, &id, cx)))
            .child(divider(p))
            .child(export)
            .when(show_delivery, |panel| {
                panel.child(divider(p)).child(
                    pane_action("delivery", "shield-check", "交付与独立复核", p)
                        .on_click(Desktop::on_click(cx, action(C::Delivery))),
                )
            })
            .into_any_element()
    }
}
