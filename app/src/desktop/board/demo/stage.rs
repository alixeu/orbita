//! Keep all hit targets still while the ink and paper around a selection settle.
use super::*;
use crate::avatars;

const RED: u32 = 0xe40e27;

fn headline(title: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .font_family("Avenir Next Condensed")
        .font_weight(FontWeight::BLACK)
        .italic()
        .text_size(px(size))
        .line_height(px(size * 1.13))
        .text_color(color)
        .child(title.into())
}

fn backdrop(t: f32) -> Div {
    ink::print(move |w, o, x, y| {
        let black = rgb(ink::BLACK).into();
        let white = rgb(ink::PAPER).into();
        let red = rgb(RED).into();
        ink::screen(w, o, x * 0.67, y, rgba(0x610314c0).into());
        ink::polygon(
            w,
            o,
            black,
            &[(0., y * 0.75), (x * 0.72, y * 0.30), (x * 0.61, y), (0., y)],
        );
        ink::polygon(
            w,
            o,
            white,
            &[(x * 0.24, y), (x * 0.61, 0.), (x, 0.), (x, y)],
        );
        let center = o + point(px(x * 0.78), px(y * 0.36));
        // Concentric stars form a single off-centre print behind the face.
        let turn = -1.33 + 0.19 * (1. - t).powi(3);
        for i in 0..14 {
            let r = (1.18 - i as f32 * 0.077) * y;
            ink::star(
                w,
                center,
                r,
                turn,
                if i % 2 == 0 { ink::BLACK } else { ink::PAPER },
            );
        }
        ink::polygon(
            w,
            o,
            black,
            &[
                (x * 0.25, 0.),
                (x * 0.59, 0.),
                (x * 0.40, y * 0.56),
                (x * 0.51, y * 0.48),
                (x * 0.31, y),
                (0., y),
            ],
        );
        ink::polygon(
            w,
            o,
            red,
            &[
                (0., 0.),
                (x * 0.55, 0.),
                (x * 0.43, y * 0.40),
                (x * 0.48, y * 0.34),
                (x * 0.38, y * 0.77),
                (0., y * 0.96),
            ],
        );
        ink::screen(w, o, x * 0.51, y, rgba(0x2b0006ae).into());
        ink::polygon(w, o, red, &[(x * 0.29, y), (x, y * 0.55), (x, y)]);
        ink::screen(w, o + point(px(x), px(y)), -x * 0.55, -y * 0.45, black);
        ink::polygon(w, o, black, &[(0., y), (x, y * 0.87), (x, y)]);
    })
}

mod pass;

fn art(d: &Demo, index: usize, width: f32, height: f32, p: Palette, cx: &Context<Desktop>) -> Div {
    let face = d.face(index);
    let side = (width * 0.62).min(height * 0.97);
    let plane = div().absolute().inset_0().overflow_hidden();
    if let Some(bust) = avatars::cast_bust(face) {
        let x = width * 0.714 - side * 0.5;
        let y = (height - side) * 0.23 + 20.;
        plane
            .child(
                img(avatars::cast_shadow(face).unwrap())
                    .absolute()
                    .left(px(x - 19.))
                    .top(px(y + 11.))
                    .size(px(side)),
            )
            .child(img(bust).absolute().left(px(x)).top(px(y)).size(px(side)))
    } else {
        plane.child(pass::print(d, index, width, height, p, cx))
    }
}

impl Demo {
    fn current(&self) -> Option<usize> {
        match self.section {
            DemoSection::Organization => Some(self.selected_role),
            DemoSection::Hooks => {
                let hook = &self.org.hooks[self.selected_hook];
                hook.owner.or(hook.target)
            }
        }
    }

    fn department_bar(&self, p: Palette, cx: &Context<Desktop>) -> AnyElement {
        let mut bar = row()
            .id("cast-departments")
            .flex_none()
            .h(px(45.))
            .gap(px(2.))
            .overflow_x_scroll()
            .px_1();
        for (i, (name, members)) in departments(&self.org).into_iter().enumerate() {
            let selected = members.contains(&self.selected_role);
            let first = members[0];
            let short = name
                .strip_suffix('部')
                .filter(|s| s.chars().count() >= 3)
                .unwrap_or(&name)
                .to_owned();
            bar = bar.child(
                menu_option(action_row(format!("cast-dept-{i}")), p)
                    .aria_label(name)
                    .aria_selected(selected)
                    .relative()
                    .w_auto()
                    .px(px(8.))
                    .h(px(32.))
                    .justify_center()
                    .flex_grow(1.)
                    .child(ink::ticket(
                        if selected { p.accent_fill } else { p.ink },
                        p.panel,
                    ))
                    .child(
                        label(short, CAPTION, if selected { p.ink } else { p.panel })
                            .font_weight(FontWeight::BLACK)
                            .whitespace_nowrap(),
                    )
                    .on_click(cx.listener(move |s, _, w, c| {
                        if let Some(d) = &mut s.demo {
                            d.select_role(first, w);
                        }
                        c.notify();
                    })),
            );
        }
        bar.into_any_element()
    }

    fn cover(&self, p: Palette, cx: &Context<Desktop>, t: f32) -> Div {
        let selected = self.selected_role;
        let role = &self.org.roles[selected];
        let targets = role.delegates.iter().filter(|&&i| i != selected).count();
        let hooks = self
            .org
            .hooks
            .iter()
            .filter(|h| h.owner == Some(selected) || h.target == Some(selected))
            .count();
        let rise = (1. - t).powi(3) * 22.;
        col()
            .size_full()
            .relative()
            .pt(px(15.))
            .pl(px(20.))
            .pr_4()
            .pb_3()
            .gap_1()
            .child(ink::print(move |w, o, x, y| {
                let o = o + point(px(0.), px(rise));
                ink::polygon(
                    w,
                    o,
                    p.ink,
                    &[(0., 27.), (x, 0.), (x - 21., y - 20.), (4., y)],
                );
                ink::polygon(
                    w,
                    o,
                    p.panel,
                    &[(8., 32.), (x - 6., 6.), (x - 12., y), (0., y - 8.)],
                );
                ink::screen(
                    w,
                    o + point(px(x), px(0.)),
                    -x * 0.34,
                    y * 0.85,
                    rgba(0xe8002266).into(),
                );
            }))
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .child(
                        row()
                            .relative()
                            .px_3()
                            .h(px(58.))
                            .flex_none()
                            .child(ink::ticket(p.accent_fill, p.ink))
                            .child(headline(format!("{:02}", selected + 1), 42., p.ink)),
                    )
                    .child(
                        row()
                            .relative()
                            .px_4()
                            .h(px(57.))
                            .min_w_0()
                            .child(ink::ticket(p.ink, p.accent_fill))
                            .child(
                                headline(role.name.clone(), 31., p.panel)
                                    .min_w_0()
                                    .truncate(),
                            ),
                    )
                    .child(
                        col()
                            .min_w_0()
                            .flex_1()
                            .child(
                                label(role.department.clone(), BODY, p.ink)
                                    .font_weight(FontWeight::BLACK)
                                    .truncate(),
                            )
                            .child(
                                label(avatars::name(self.face(selected)), CAPTION, p.ok).truncate(),
                            ),
                    ),
            )
            .child(
                col()
                    .id(("cast-bio", selected))
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .child(label(role.description.clone(), 15., p.ink).flex_none()),
            )
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .child(
                        label(format!("可委派  {targets} 人"), BODY, p.ok)
                            .font_weight(FontWeight::BOLD),
                    )
                    .child(
                        label(format!("Hook  {hooks}"), BODY, rgb(0xff81bd).into())
                            .font_weight(FontWeight::BOLD),
                    )
                    .when(role.delegates.contains(&selected), |s| {
                        s.child(label("可自调", CAPTION, p.muted))
                    })
                    .child(div().flex_1())
                    .child(
                        button("cast-links", "调遣与 Hook  ↗", p, true).on_click(cx.listener(
                            |s, _, _, c| {
                                if let Some(d) = &mut s.demo {
                                    d.show_detail(Detail::Links);
                                }
                                c.notify();
                            },
                        )),
                    ),
            )
    }
}

impl Desktop {
    pub(super) fn nexus_stage(&self, w: &mut Window, cx: &Context<Self>) -> AnyElement {
        let d = self.demo.as_ref().unwrap();
        let p = self.palette;
        let org = &d.org;
        let hooks = d.section == DemoSection::Hooks;
        let width = f32::from(w.viewport_size().width);
        let height = f32::from(w.viewport_size().height);
        let list_width = (width * 0.41).min(650.);
        let id = if hooks {
            ("nexus-cue", d.selected_hook)
        } else {
            ("nexus-person", d.selected_role)
        };
        let t = motion::accent(id, 320, w, cx);
        let intro = motion::accent("nexus-enter", 445, w, cx);
        let entrance = motion::accent(("nexus-detail", d.detail as usize), 245, w, cx);
        let tab = |id: &'static str, title: &'static str, section: DemoSection| {
            let selected = d.section == section && d.detail != Detail::Guide;
            menu_option(action_row(id), p)
                .relative()
                .w_auto()
                .px_4()
                .h(px(41.))
                .aria_label(title)
                .aria_selected(selected)
                .child(ink::nav_plate(selected))
                .child(
                    label(title, 16., if selected { p.ink } else { p.panel })
                        .font_weight(FontWeight::BLACK)
                        .italic(),
                )
                .on_click(cx.listener(move |s, _, w, c| {
                    if let Some(d) = &mut s.demo {
                        match section {
                            DemoSection::Organization => d.select_role(d.selected_role, w),
                            DemoSection::Hooks => d.select_hook(d.selected_hook),
                        }
                    }
                    c.notify();
                }))
        };
        let header = row()
            .w_full()
            .h(px(62.))
            .pl(px(87.))
            .pr_3()
            .gap_2()
            .relative()
            .child(ink::print(move |w, o, x, y| {
                ink::polygon(
                    w,
                    o,
                    p.panel,
                    &[
                        (0., 0.),
                        (x, 0.),
                        (x, y * 0.84),
                        (x * 0.62, y),
                        (0., y * 0.82),
                    ],
                );
                ink::polygon(
                    w,
                    o,
                    p.ink,
                    &[(0., 0.), (214., 0.), (186., y), (0., y * 0.91)],
                );
            }))
            .child(
                self.title_region("nexus-title", 60., cx)
                    .min_w_0()
                    .flex_1()
                    .gap(px(54.))
                    .child(headline("DEMO", 31., p.panel).flex_none())
                    .child(
                        label(org.name.clone(), 20., p.ink)
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::BLACK)
                            .italic(),
                    ),
            )
            .child(tab("cast-members", "组织关系", DemoSection::Organization))
            .when(!org.hooks.is_empty(), |s| {
                s.child(tab("cast-events", "Hook 规则", DemoSection::Hooks))
            })
            .child(
                button("cast-guide", "组织说明", p, d.detail == Detail::Guide).on_click(
                    cx.listener(|s, _, _, c| {
                        if let Some(d) = &mut s.demo {
                            d.show_detail(if d.detail == Detail::Guide {
                                Detail::Cover
                            } else {
                                Detail::Guide
                            });
                        }
                        c.notify();
                    }),
                ),
            )
            .child(
                button("exit-demo", "退出演示", p, false)
                    .on_click(cx.listener(|s, _, w, c| s.exit_demo(w, c))),
            );
        let roster = col()
            .absolute()
            .top(px(67.))
            .left(px(12.))
            .bottom(px(5.))
            .w(px(list_width))
            .child(if hooks {
                cues::list(d, p, cx)
            } else {
                roster::list(d, p, cx)
            })
            .when(!hooks, |s| s.child(d.department_bar(p, cx)));
        let space = (height - 90.).min(610.);
        let (sheet, h) = match d.detail {
            Detail::Links | Detail::Guide => (
                dossier::file(d, p, cx),
                if d.detail == Detail::Guide {
                    space
                } else {
                    height * 0.46
                },
            ),
            Detail::Cover if hooks => (cues::details(d, p, cx), (height * 0.385).clamp(238., 340.)),
            Detail::Cover => (
                d.cover(p, cx, t).into_any_element(),
                (height * 0.215).clamp(166., 182.),
            ),
        };
        let panel = div()
            .absolute()
            .left(px(list_width + 38.))
            .right(px(18.))
            .bottom(px(13.))
            .h(px(h))
            .overflow_hidden()
            .child(sheet)
            .when(entrance < 1., |s| s.child(ink::portrait_cut(entrance)));
        let mut stage = div()
            .id("nexus")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(RED))
            .text_color(p.ink)
            .child(backdrop(t))
            .when_some(d.current(), |s, i| s.child(art(d, i, width, height, p, cx)))
            .when(t < 1., |s| {
                s.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(list_width))
                        .right_0()
                        .child(ink::portrait_cut(t)),
                )
            })
            .child(roster)
            .child(panel)
            .child(header);
        let count = if hooks {
            org.hooks.len()
        } else {
            org.roles.len()
        };
        let current = if hooks {
            d.selected_hook
        } else {
            d.selected_role
        };
        if d.detail != Detail::Guide {
            stage = stage.child(
                row()
                    .absolute()
                    .right(px(13.))
                    .top(px(73.))
                    .gap_1()
                    .h(px(37.))
                    .px_3()
                    .child(ink::ticket(p.panel, p.ink))
                    .child(headline(if hooks { "HOOK" } else { "CAST" }, 19., p.ink))
                    .child(headline(format!("{:02}", current + 1), 26., p.ok))
                    .child(headline(format!("/ {count:02}"), 16., p.ink))
                    .child(label("只读", CAPTION, p.ink)),
            );
        }
        stage
            .when(intro < 1., |s| s.child(ink::wipe(intro)))
            .into_any_element()
    }
}
