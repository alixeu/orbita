use super::*;

// Compose before the camera transform so routing, hit testing and dragging
// all see the same paper bounds. Keep the regular lanes for larger casts.
pub(super) fn compose(scene: &mut Scene, all: bool) {
    let count = scene.nodes.len();
    if count > 3 {
        return;
    }
    // The entry anchors the overview even when returning from another
    // role's detail. Changing selection must not move manually placed nodes.
    scene.size = V(820., 492.);
    for (i, n) in scene.nodes.iter_mut().enumerate() {
        let lead = if all { i == 0 } else { i + 1 == count };
        let first_peer = i == usize::from(all);
        n.rect.center = match (count, lead, first_peer) {
            (1, _, _) => V(410., 246.),
            (_, true, _) => V(211., 246.),
            (2, false, _) => V(628., 272.),
            (_, false, true) => V(639., 128.),
            _ => V(615., 363.),
        };
        n.rect.size = match n.key {
            Key::Role(_) if lead => V(374., 398.),
            Key::Role(_) => V(310., 190.),
            Key::Rule(_) if lead => V(374., 150.),
            Key::Rule(_) => V(322., 116.),
            Key::Workflow => n.rect.size,
        };
    }
}

pub(in crate::desktop) fn portrait(face: usize, side: f32) -> AnyElement {
    match crate::avatars::cast_bust(face) {
        Some(bust) => img(bust).size(px(side)).flex_none().into_any_element(),
        None => avatar(face, side),
    }
}

// Leave the middle dark for the connections, including while panning.
pub(super) fn field(p: Palette) -> Div {
    ink::print(move |win, o, w, h| {
        let cut = |win: &mut Window, color, pts: &[(f32, f32)]| {
            let pts = pts.iter().map(|&(x, y)| (x * w, y * h)).collect::<Vec<_>>();
            ink::polygon(win, o, color, &pts);
        };
        cut(win, p.panel, &[(0., 0.), (1., 0.), (1., 1.), (0., 1.)]);
        cut(win, p.ink, &[(0., 0.), (0.43, 0.), (0., 0.71)]);
        ink::screen(win, o, w * 0.44, h * 0.63, p.panel);
        cut(
            win,
            p.panel,
            &[(0., 0.47), (0.31, 0.), (0.37, 0.), (0., 0.59)],
        );
        cut(
            win,
            p.card,
            &[
                (0., 0.92),
                (0.40, 0.45),
                (0.29, 0.65),
                (1., 0.04),
                (1., 0.2),
                (0.46, 0.54),
                (0.63, 0.48),
                (0., 1.),
            ],
        );
        cut(win, p.ink, &[(0.49, 1.), (1., 0.66), (1., 1.)]);
        let pivot = o + point(px(w * 0.96), px(h * 0.94));
        for i in 0..9 {
            ink::star(
                win,
                pivot,
                (0.38 - 0.04 * i as f32) * w.min(h),
                -1.03,
                if i % 2 == 0 { ink::BLACK } else { ink::PAPER },
            );
        }
        cut(
            win,
            p.panel,
            &[
                (0., 1.),
                (0.75, 0.66),
                (0.68, 0.79),
                (1., 0.49),
                (1., 0.71),
                (0.78, 0.74),
                (0.85, 0.77),
                (0.47, 1.),
            ],
        );
        ink::screen(
            win,
            o + point(px(w), px(0.)),
            -w * 0.39,
            h * 0.52,
            p.ink.opacity(0.20),
        );
    })
}

pub(in crate::desktop) fn lettering(text: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .font_family("Avenir Next Condensed")
        .font_weight(FontWeight::BLACK)
        .italic()
        .text_size(px(size))
        .line_height(px(size * 1.12))
        .text_color(color)
        .child(text.into())
}

// Shared by the graph and inspector. Only full-resolution artwork can be
// cropped; small profile images stay inside their original avatar frame.
pub(in crate::desktop) fn cutout(face: usize, side: f32, x: f32, y: f32) -> Option<Div> {
    let bust = crate::avatars::cast_bust(face)?;
    let shadow = crate::avatars::cast_shadow(face)?;
    Some(
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(
                img(shadow)
                    .absolute()
                    .left(px(x - side * 0.035))
                    .top(px(y + side * 0.02))
                    .size(px(side)),
            )
            .child(img(bust).absolute().left(px(x)).top(px(y)).size(px(side))),
    )
}

fn jacket(selected: bool, target: bool, p: Palette) -> Div {
    ink::print(move |win, o, w, h| {
        let red = rgb(0xed1028).into();
        let edge = if target { p.focus } else { p.ink };
        ink::polygon(
            win,
            o,
            edge,
            &[(0., h * 0.07), (w, 0.), (w * 0.94, h * 0.95), (0., h)],
        );
        ink::polygon(
            win,
            o,
            p.panel,
            &[
                (w * 0.012, h * 0.081),
                (w * 0.987, h * 0.012),
                (w * 0.927, h * 0.94),
                (w * 0.015, h * 0.984),
            ],
        );
        let center = o + point(px(w * 0.58), px(h * 0.41));
        for i in 0..9 {
            ink::star(
                win,
                center,
                w * (0.54 - i as f32 * 0.054),
                -1.26,
                if i % 2 == 0 { ink::PAPER } else { ink::BLACK },
            );
        }
        let fill = if target {
            p.focus
        } else if selected {
            red
        } else {
            p.card
        };
        ink::polygon(
            win,
            o,
            fill,
            &[
                (0., 0.),
                (w * 0.69, 0.),
                (w * 0.33, h * 0.43),
                (w * 0.47, h * 0.36),
                (0., h * 0.91),
            ],
        );
        ink::screen(win, o, w * 0.58, h * 0.8, p.panel.opacity(0.65));
        ink::polygon(
            win,
            o,
            fill,
            &[
                (0., h * 0.9),
                (w, h * 0.51),
                (w * 0.94, h * 0.92),
                (w * 0.13, h * 0.99),
            ],
        );
        ink::screen(
            win,
            o + point(px(w), px(h * 0.93)),
            -w * 0.48,
            -h * 0.38,
            p.panel,
        );
    })
}

fn lead(n: &Node, face: usize, selected: bool, target: bool, all: bool, z: f32, p: Palette) -> Div {
    let V(w, h) = n.rect.size;
    let cut = cutout(face, w * 1.13, -w * 0.066, -h * 0.04);
    let full = cut.is_some();
    let mut view = col()
        .relative()
        .size_full()
        .overflow_hidden()
        .child(jacket(selected, target, p));
    if let Some(cut) = cut {
        view = view.child(cut);
    } else {
        let side = (90. * z).min(96.);
        view = view.child(
            row()
                .absolute()
                .left(px(w * 0.07))
                .right(px(w * 0.035))
                .top(px(h * 0.26))
                .py(px(16. * z))
                .px(px(14. * z))
                .gap(px(10. * z))
                .child(ink::ticket(p.panel, p.ink))
                .child(avatar(face, side))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4. * z))
                        .child(lettering(
                            if n.entry { "ENTRY" } else { "ROLE" },
                            43. * z,
                            p.ink,
                        ))
                        .child(
                            lettering(crate::avatars::name(face), 17. * z, p.panel)
                                .bg(p.ok)
                                .px(px(5. * z))
                                .truncate(),
                        ),
                ),
        );
    }
    let cue = if all { "聚焦角色" } else { "编辑角色" };
    let subtitle = if all && n.entry {
        format!("入口  {}", n.subtitle)
    } else {
        n.subtitle.clone()
    };
    view.child(motion::PortraitCut(("lead-cast", face).into()))
        .when_some(n.number, |v, i| {
            v.child(
                row()
                    .absolute()
                    .top(px(7. * z))
                    .left_0()
                    .px(px(10. * z))
                    .child(ink::ticket(p.panel, if target { p.focus } else { p.ink }))
                    .child(lettering(format!("{i:02}"), 55. * z, p.ink)),
            )
        })
        .child(
            col()
                .absolute()
                .bottom(px(4. * z))
                .left(px(5. * z))
                .right(px(7. * z))
                .gap(px(3. * z))
                .child(
                    row()
                        .relative()
                        .px(px(16. * z))
                        .py(px(6. * z))
                        .child(ink::ticket(if full { p.ink } else { p.ok }, p.panel))
                        .child(
                            lettering(
                                n.title.clone(),
                                if full { 34. * z } else { 40. * z },
                                p.panel,
                            )
                            .min_w_0()
                            .text_ellipsis()
                            .line_clamp(2),
                        ),
                )
                .child(
                    row()
                        .relative()
                        .gap(px(5. * z))
                        .px(px(11. * z))
                        .py(px(7. * z))
                        .child(ink::ticket(p.panel, if target { p.focus } else { p.ink }))
                        .when(all && n.limit > 0, |s| {
                            s.child(glyph("rotate-cw", 14. * z, p.ink))
                        })
                        .child(
                            label(subtitle, 14. * z, p.ink)
                                .font_weight(FontWeight::BOLD)
                                .min_w_0()
                                .flex_1()
                                .truncate(),
                        )
                        .child(
                            row()
                                .flex_none()
                                .gap(px(3. * z))
                                .child(label(cue, 13. * z, p.ok).font_weight(FontWeight::BLACK))
                                .child(glyph(
                                    if all { "arrow-up-right" } else { "pencil" },
                                    15. * z,
                                    p.ok,
                                )),
                        ),
                ),
        )
}

fn paper(p: Palette, selected: bool, target: bool) -> Div {
    ink::print(move |win, o, w, h| {
        let edge = if target {
            p.focus
        } else if selected {
            p.accent_fill
        } else {
            p.ink
        };
        ink::polygon(
            win,
            o,
            edge,
            &[
                (0., h * 0.08),
                (w, 0.),
                (w * 0.93, h * 0.58),
                (w, h * 0.48),
                (w * 0.94, h * 0.94),
                (0., h),
                (w * 0.04, h * 0.37),
            ],
        );
        ink::polygon(
            win,
            o,
            p.panel,
            &[
                (w * 0.018, h * 0.11),
                (w * 0.98, h * 0.038),
                (w * 0.89, h * 0.64),
                (w * 0.978, h * 0.55),
                (w * 0.92, h * 0.91),
                (w * 0.022, h * 0.961),
                (w * 0.056, h * 0.32),
            ],
        );
        ink::screen(
            win,
            o + point(px(w * 0.9), px(h * 0.89)),
            -w * 0.62,
            -h * 0.63,
            p.ink.opacity(0.19),
        );
    })
}

pub(super) fn content(
    n: &Node,
    selected: bool,
    target: bool,
    all: bool,
    z: f32,
    p: Palette,
) -> Div {
    let V(w, h) = n.rect.size;
    if let Some(face) = n.face
        && h > w
    {
        return lead(n, face, selected, target, all, z, p);
    }
    let role = n.face.is_some();
    let wide = w >= 300. * z;
    let large = role && wide;
    let stacked = role && !all && !large;
    let mut side = if stacked {
        h * if selected { 0.54 } else { 0.43 }
    } else if role {
        h * 0.86
    } else {
        h * 0.52
    };
    if let Some(face) = n.face
        && crate::avatars::cast_bust(face).is_none()
    {
        side = side.min(76. * z).min(86.);
    } else if role && wide {
        side = side.min(w * 0.40);
    }
    let bright = selected || target;
    let (front, back) = if bright {
        (p.panel, p.ink)
    } else {
        (p.ink, p.panel)
    };
    let title = if large {
        22.
    } else if wide {
        19.
    } else if role {
        16.
    } else {
        15.
    };
    let scale = z.max(0.87).min(z * 1.1);
    let mut text = col()
        .min_w_0()
        .gap(px(2. * z))
        .when(stacked, |s| s.w_full().items_center())
        .when(!stacked, |s| s.flex_1())
        .child(
            row()
                .relative()
                .w_full()
                .px(px(10. * z))
                .py(px(4. * z))
                .child(ink::ticket(
                    back,
                    if bright { p.accent_fill } else { p.ink },
                ))
                .child(
                    lettering(n.title.clone(), title * scale, front)
                        .line_height(px(title * scale * 1.08))
                        .w_full()
                        .text_ellipsis()
                        .line_clamp(2)
                        .when(stacked, |s| s.text_center()),
                ),
        );
    if !n.subtitle.is_empty() {
        let caption = if all && n.entry {
            format!("入口  {}", n.subtitle)
        } else {
            n.subtitle.clone()
        };
        text = text.child(
            row()
                .max_w_full()
                .gap(px(3. * z))
                .px(px(7. * z))
                .bg(p.panel)
                .when(all && n.limit > 0, |s| {
                    s.child(glyph("rotate-cw", 12. * z, p.ink))
                })
                .child(
                    label(
                        caption,
                        if wide { 13. * scale } else { CAPTION * scale },
                        p.ok,
                    )
                    .line_height(px(16. * scale))
                    .min_w_0()
                    .truncate(),
                ),
        );
    }
    let art = if let Some(face) = n.face {
        row()
            .relative()
            .flex_none()
            .size(px(side))
            .justify_center()
            .child(ink::ticket(
                if bright { p.accent_fill } else { p.card },
                p.ink,
            ))
            .child(portrait(face, side * 0.94))
    } else {
        row()
            .relative()
            .flex_none()
            .size(px(side))
            .justify_center()
            .child(ink::ticket(p.panel, p.ok))
            .when_some(n.stamp, |s, (icon, kind)| {
                s.child(glyph(icon, side * 0.62, kind.color(p)))
            })
    };
    let layout = if stacked { col().items_center() } else { row() };
    layout
        .relative()
        .size_full()
        .justify_center()
        .px(px(w * 0.055))
        .child(if bright && role {
            jacket(selected, target, p)
        } else {
            paper(p, selected, target)
        })
        .child(art)
        .child(text)
        .when(wide && matches!(n.key, Key::Rule(_)), |s| {
            s.child(
                row()
                    .absolute()
                    .left_0()
                    .top_0()
                    .px(px(9. * z))
                    .child(ink::ticket(
                        if bright { p.accent_fill } else { p.ink },
                        p.panel,
                    ))
                    .child(
                        label("HOOK", 14. * z, if bright { p.ink } else { p.panel })
                            .italic()
                            .font_weight(FontWeight::BLACK),
                    ),
            )
        })
        .when_some(n.number, |s, number| {
            s.child(
                row()
                    .absolute()
                    .left_0()
                    .top_0()
                    .px(px(7. * z))
                    .child(ink::ticket(
                        if bright { p.accent_fill } else { p.panel },
                        p.ink,
                    ))
                    .child(
                        label(
                            format!("{number:02}"),
                            if large { 24. * z } else { 17. * z },
                            p.ink,
                        )
                        .italic()
                        .font_weight(FontWeight::BLACK),
                    ),
            )
        })
}
