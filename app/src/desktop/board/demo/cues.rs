use super::*;

fn tag(text: impl Into<SharedString>, size: f32, p: Palette) -> Div {
    row()
        .relative()
        .justify_center()
        .px(px(13.))
        .py(px(5.))
        .child(ink::ticket(p.ink, p.panel))
        .child(
            label(text, size, p.panel)
                .italic()
                .font_weight(FontWeight::BLACK),
        )
}

pub(super) fn list(demo: &Demo, p: Palette, cx: &Context<Desktop>) -> AnyElement {
    let org = &demo.org;
    let mut items = col()
        .id("demo-hook-list")
        .track_scroll(&demo.hooks_scroll)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll();
    let mut shortcuts = row()
        .id("demo-shortcuts")
        .flex_none()
        .overflow_x_scroll()
        .gap(px(6.));
    for (index, hook) in org.hooks.iter().enumerate() {
        let selected = index == demo.selected_hook;
        let choose = |id| {
            menu_option(action_row(id), p)
                .rounded_none()
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(demo) = &mut s.demo {
                        demo.select_hook(index);
                    }
                    cx.notify();
                }))
        };
        if let Some((name, description)) = &hook.shortcut {
            shortcuts = shortcuts.child(
                choose(format!("demo-shortcut-{index}"))
                    .w_auto()
                    .flex_grow(1.)
                    .gap(px(4.))
                    .py(px(6.))
                    .child(label("↗", 19., p.ok).font_weight(FontWeight::BLACK))
                    .child(
                        col()
                            .child(label(name.clone(), 14., p.ink).font_weight(FontWeight::BLACK))
                            .child(label(description.clone(), CAPTION, p.muted)),
                    ),
            );
        }
        let owner = hook.owner.map_or("全局", |i| org.roles[i].name.as_str());
        let name = hook.name.clone();
        items = items.child(
            choose(format!("demo-hook-{index}"))
                .tooltip(move |w, cx| {
                    gpui_component::tooltip::Tooltip::new(name.clone()).build(w, cx)
                })
                .relative()
                .min_h(px(53.))
                .py(px(4.))
                .px(px(16.))
                .gap(px(10.))
                .when(selected, |r| {
                    r.child(ink::print(move |w, o, x, y| {
                        ink::polygon(
                            w,
                            o,
                            p.accent_fill,
                            &[
                                (8., 4.),
                                (x, 0.),
                                (x - 14., y * 0.7),
                                (x - 5., y - 4.),
                                (0., y),
                                (14., y * 0.4),
                            ],
                        );
                        ink::polygon(
                            w,
                            o,
                            p.ok,
                            &[(0., 8.), (20., y * 0.5), (1., y - 6.), (6., y * 0.5)],
                        );
                    }))
                })
                .child(
                    label(
                        format!("{:02}", index + 1),
                        25.,
                        if selected { p.ink } else { p.faint },
                    )
                    .w(px(49.))
                    .flex_none()
                    .text_center()
                    .italic()
                    .font_weight(FontWeight::BLACK),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            label(hook.name.clone(), 17., p.ink)
                                .font_weight(FontWeight::BLACK)
                                .truncate(),
                        )
                        .child(
                            label(
                                format!("{owner}  /  {}", event_summary(&hook.event)),
                                CAPTION,
                                if selected { p.ink } else { p.muted },
                            )
                            .truncate(),
                        ),
                )
                .child(
                    label(
                        mode_name(&hook.mode),
                        15.,
                        if !selected && hook.mode == "async" {
                            p.ok
                        } else {
                            p.ink
                        },
                    )
                    .flex_none()
                    .pr(px(7.))
                    .italic()
                    .font_weight(FontWeight::BLACK),
                ),
        );
    }
    col()
        .relative()
        .size_full()
        .min_h_0()
        .overflow_hidden()
        .px(px(14.))
        .pb(px(20.))
        .gap(px(6.))
        .child(ink::print(move |w, o, x, y| {
            ink::polygon(
                w,
                o,
                p.ink,
                &[(1., 36.), (x, 10.), (x - 13., y - 15.), (24., y)],
            );
            ink::polygon(
                w,
                o,
                p.panel,
                &[
                    (0., 28.),
                    (x - 4., 7.),
                    (x - 12., y * 0.62),
                    (x, y * 0.56),
                    (x - 18., y - 18.),
                    (17., y - 3.),
                ],
            );
        }))
        .child(
            row()
                .flex_none()
                .items_end()
                .child(tag("NO.", 18., p))
                .child(tag(format!("HOOK 规则  /  {}", org.hooks.len()), 19., p).flex_1())
                .child(tag("模式", 15., p).mb(px(5.))),
        )
        .child(items)
        .when(
            org.hooks.iter().any(|hook| hook.shortcut.is_some()),
            |body| body.child(shortcuts.border_t_1().border_color(p.line)),
        )
        .into_any_element()
}

pub(super) fn details(demo: &Demo, p: Palette, cx: &Context<Desktop>) -> AnyElement {
    let index = demo.selected_hook;
    let hook = &demo.org.hooks[index];
    let link = |id: &'static str, role: usize| {
        menu_option(action_row(id), p)
            .w_auto()
            .flex_initial()
            .gap(px(6.))
            .px(px(4.))
            .child(avatar(demo.face(role), 30.))
            .child(
                label(demo.org.roles[role].name.clone(), 15., p.ink)
                    .min_w_0()
                    .font_weight(FontWeight::BLACK),
            )
            .child(label("↗", 16., p.ok).flex_none())
            .on_click(cx.listener(move |s, _, w, cx| {
                if let Some(demo) = &mut s.demo {
                    demo.select_role(role, w);
                }
                cx.notify();
            }))
    };
    let field = |title, value: &str| {
        row()
            .flex_none()
            .items_start()
            .gap(px(12.))
            .child(tag(title, 13., p).flex_none())
            .child(
                label(value.to_owned(), 15., p.ink)
                    .min_w_0()
                    .flex_1()
                    .pt(px(3.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
    };
    col()
        .relative()
        .size_full()
        .min_h_0()
        .overflow_hidden()
        .px(px(24.))
        .pb(px(18.))
        .gap(px(5.))
        .child(ink::print(move |w, o, x, y| {
            ink::polygon(
                w,
                o,
                p.ink,
                &[
                    (0., 12.),
                    (x * 0.54, 0.),
                    (x * 0.59, 20.),
                    (x, 9.),
                    (x - 12., y),
                    (13., y - 10.),
                ],
            );
            ink::polygon(
                w,
                o,
                p.panel,
                &[
                    (4., 15.),
                    (x * 0.53, 3.),
                    (x * 0.58, 24.),
                    (x - 3., 13.),
                    (x - 16., y - 5.),
                    (15., y - 7.),
                ],
            );
        }))
        .child(
            row()
                .flex_none()
                .gap(px(8.))
                .pt(px(7.))
                .child(
                    row()
                        .relative()
                        .px(px(14.))
                        .py(px(4.))
                        .child(ink::ticket(p.accent_fill, p.panel))
                        .child(
                            label(format!("#{:02}", index + 1), 20., p.ink)
                                .italic()
                                .font_weight(FontWeight::BLACK),
                        ),
                )
                .child(
                    label(hook.name.clone(), 21., p.ink)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::BLACK),
                )
                .child(
                    label(mode_name(&hook.mode), 15., p.ok)
                        .flex_none()
                        .mt(px(9.))
                        .font_weight(FontWeight::BLACK),
                ),
        )
        .child(
            col()
                .id("demo-hook-details")
                .track_scroll(&demo.inspector_scroll)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap(px(5.))
                .child(
                    row()
                        .flex_none()
                        .gap(px(8.))
                        .border_b_1()
                        .border_color(p.line)
                        .pb(px(4.))
                        .child(label("所有者", CAPTION, p.muted).flex_none())
                        .child(match hook.owner {
                            Some(role) => link("demo-hook-owner", role).into_any_element(),
                            None => label("全局", 15., p.ink)
                                .font_weight(FontWeight::BLACK)
                                .into_any_element(),
                        })
                        .when_some(hook.target, |r, role| {
                            r.child(label("→  执行角色", CAPTION, p.muted).flex_none())
                                .child(link("demo-hook-target", role))
                        }),
                )
                .child(field("条件", &hook.condition))
                .child(field("动作", &hook.action))
                .child(
                    label(
                        format!("触发时机  /  {}", event_name(&hook.event)),
                        BODY,
                        p.ok,
                    )
                    .flex_none(),
                )
                .child(
                    label(
                        "同步规则会等待处理结果；异步规则不阻塞原任务。演示中不会执行动作。",
                        CAPTION,
                        p.muted,
                    )
                    .flex_none(),
                ),
        )
        .into_any_element()
}
