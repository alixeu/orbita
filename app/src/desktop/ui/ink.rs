//! Experimental print treatment. All geometry is paint-only, inside the
//! original controls' layout and hit regions.
use super::*;

pub(crate) const PAPER: u32 = 0xfff9eb;
pub(crate) const BLACK: u32 = 0x0b0a0d;
pub(crate) const RED: u32 = 0xd90d2b;

// Like Prism, the appearance also applies to separately rendered drag
// previews, prompts and avatar elements outside the Desktop render tree.
pub(crate) struct Enabled(pub bool);
impl Global for Enabled {}

pub(crate) fn enabled(cx: &App) -> bool {
    cx.try_global::<Enabled>().is_some_and(|mode| mode.0)
}

pub(super) fn palette(base: Palette, high_contrast: bool) -> Palette {
    let paper = rgb(PAPER).into();
    let black: Hsla = rgb(BLACK).into();
    Palette {
        experimental: true,
        dark: true,
        glass: false,
        native_sheet: false,
        bg: rgb(0x121115).into(),
        panel: black,
        card: rgb(0x211f24).into(),
        ink: paper,
        muted: rgb(if high_contrast { PAPER } else { 0xd1ccd0 }).into(),
        faint: rgb(if high_contrast { 0xe6e2dd } else { 0xbcb7bd }).into(),
        line: rgb(if high_contrast { 0xaaa6a4 } else { 0x514e55 }).into(),
        accent: rgb(0xff9298).into(),
        accent_fill: rgb(RED).into(),
        on_accent: paper,
        soft: rgb(0x3a1c26).into(),
        selected: rgb(0x631429).into(),
        hover: rgba(0xfff9eb1c).into(),
        ok: rgb(0x62efda).into(),
        warn: rgb(0xffd665).into(),
        danger: rgb(0xff9298).into(),
        overlay: rgb(0x19181c).into(),
        scrim: black.alpha(0.75),
        well: black,
        control: rgb(0x302e34).into(),
        pressed: rgba(0xfff9eb35).into(),
        primary_tint: black,
        highlight: paper,
        disabled: rgb(0xa6a0a5).into(),
        popover_radius: 2.,
        focus: rgb(0xf3fc83).into(),
        focus_width: 2.,
        shadow: black,
        ..base
    }
}

pub(in crate::desktop) fn polygon(
    window: &mut Window,
    origin: Point<Pixels>,
    color: Hsla,
    points: &[(f32, f32)],
) {
    let mut path = PathBuilder::fill();
    let at = |(x, y)| origin + point(px(x), px(y));
    path.move_to(at(points[0]));
    for &p in &points[1..] {
        path.line_to(at(p));
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

pub(crate) fn ticket(color: Hsla, shadow: Hsla) -> Div {
    div().absolute().inset_0().child(
        canvas(
            |_, _, _| (),
            move |b, _, window, _| {
                let w = f32::from(b.size.width);
                let h = f32::from(b.size.height);
                let slant = (h * 0.16).min(7.).min(w * 0.1);
                polygon(
                    window,
                    b.origin,
                    shadow,
                    &[(slant, 4.), (w, 1.), (w - slant, h), (2., h - 1.)],
                );
                polygon(
                    window,
                    b.origin,
                    color,
                    &[
                        (slant, 1.),
                        (w - 2., 0.),
                        (w - slant - 2., h - 3.),
                        (0., h - 1.),
                    ],
                );
            },
        )
        .size_full(),
    )
}

pub(crate) fn portrait(okabe: bool, size: f32) -> Div {
    div()
        .size(px(size))
        .flex_none()
        .child(img(avatars::bust(okabe)).size_full())
}

const SCARLET: u32 = 0xed1028;

// Use surface-relative coordinates for paper, but physical points for print
// details so the dot screen and star outlines stay crisp on narrow panels.
pub(in crate::desktop) fn print(
    draw: impl Fn(&mut Window, Point<Pixels>, f32, f32) + 'static,
) -> Div {
    div().absolute().inset_0().overflow_hidden().child(
        canvas(
            |_, _, _| (),
            move |b, _, w, _| draw(w, b.origin, b.size.width.into(), b.size.height.into()),
        )
        .size_full(),
    )
}

pub(in crate::desktop) fn star(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    angle: f32,
    ink: u32,
) {
    let points: [_; 10] = std::array::from_fn(|i| {
        let a = angle + (i as f32) * std::f32::consts::PI / 5.;
        let r = if i % 2 == 0 { radius } else { radius * 0.41 };
        (a.cos() * r, a.sin() * r)
    });
    polygon(window, center, rgb(ink).into(), &points);
}

// One compound path per print screen. Limit the number of dots even for
// very large windows and taper their diameter along the cut.
pub(in crate::desktop) fn screen(
    window: &mut Window,
    origin: Point<Pixels>,
    width: f32,
    height: f32,
    ink: Hsla,
) {
    let pitch = (width.abs() / 40.).max(height.abs() / 32.).max(9.);
    let mut dots = PathBuilder::fill();
    let cols = width.abs() / pitch;
    let rows = height.abs() / pitch;
    for j in 0..rows as usize {
        for i in 0..cols as usize {
            let t = 1. - i as f32 / cols - j as f32 / rows;
            if t < 0.08 {
                break;
            }
            let x = (i as f32 + (j % 2) as f32 * 0.5) * pitch * width.signum();
            let y = j as f32 * pitch * height.signum();
            let r = (pitch * 0.44).min(7.) * t.sqrt();
            let at = |u, v| origin + point(px(x + u), px(y + v));
            dots.move_to(at(-r, 0.));
            dots.curve_to(at(0., -r), at(-r, -r));
            dots.curve_to(at(r, 0.), at(r, -r));
            dots.curve_to(at(0., r), at(r, r));
            dots.curve_to(at(-r, 0.), at(-r, r));
            dots.close();
        }
    }
    if let Ok(path) = dots.build() {
        window.paint_path(path, ink);
    }
}

pub(crate) fn stage(title: &'static str, intense: bool) -> Div {
    backdrop(title, intense, if intense { 213. } else { 240. })
}

/// Cap the lettering to the reserved space above a scrollable sheet.
pub(crate) fn cover_band(title: &'static str, height: f32) -> Div {
    backdrop(title, true, height)
}

fn backdrop(title: &'static str, intense: bool, type_limit: f32) -> Div {
    let base = if intense { SCARLET } else { 0x16151a };
    let pattern = print(move |w, o, x, y| {
        let cut = |w: &mut Window, color: u32, points: &[(f32, f32)]| {
            let edge: Vec<_> = points.iter().map(|(a, b)| (a * x, b * y)).collect();
            polygon(w, o, rgb(color).into(), &edge);
        };
        let tone = if intense { 0xbf0823 } else { 0x201f25 };
        cut(
            w,
            tone,
            &[
                (0., 0.68),
                (0.68, 0.),
                (0.83, 0.),
                (0.12, 0.7),
                (0.46, 0.53),
                (0., 0.98),
            ],
        );
        cut(
            w,
            BLACK,
            &[
                (0., 0.96),
                (0.55, 0.64),
                (0.45, 0.76),
                (1., 0.52),
                (1., 1.),
                (0., 1.),
            ],
        );
        cut(
            w,
            if intense { PAPER } else { 0x39363d },
            &[
                (0.8, 0.),
                (1., 0.),
                (1., 0.66),
                (0.76, 0.75),
                (0.95, 0.48),
                (0.71, 0.53),
                (0.93, 0.16),
                (0.59, 0.33),
            ],
        );
        cut(
            w,
            if intense { BLACK } else { 0x8d0c24 },
            &[
                (0.86, 0.),
                (1., 0.),
                (1., 0.62),
                (0.81, 0.72),
                (0.98, 0.46),
                (0.78, 0.49),
                (0.97, 0.13),
                (0.64, 0.31),
            ],
        );
        cut(
            w,
            if intense { SCARLET } else { 0x241421 },
            &[(1., 0.15), (1., 0.44), (0.84, 0.46)],
        );
        screen(
            w,
            o + point(px(x), px(y)),
            -x * 0.62,
            -y * 0.68,
            rgb(tone).into(),
        );
        screen(w, o, x * 0.58, y * 0.68, rgb(BLACK).opacity(0.36).into());
        let center = o + point(px(x * 0.93), px(y * 0.21));
        let r = (x * 0.19).min(y * 0.37);
        for (scale, color) in [
            (1., BLACK),
            (0.92, if intense { PAPER } else { 0x44353c }),
            (0.8, BLACK),
            (0.5, tone),
        ] {
            star(w, center, r * scale, -1.2, color);
        }
    });
    let art = div()
        .absolute()
        .inset_0()
        .bg(rgb(base))
        .overflow_hidden()
        .child(pattern);
    if title.is_empty() {
        return art;
    }
    art.child(gpui::container_query(move |size, _, _| {
        // Keep the type inside the top-left cut. Wide covers share this
        // edge with the composer, narrow ones with the timeline ruler.
        let width = f32::from(size.width);
        let size = (width * if intense { 0.133 } else { 0.225 })
            .max((width * 0.215).min(74.))
            .min(f32::from(size.height) * 0.34)
            .min(type_limit);
        let layer = |dx: f32, dy: f32, color| {
            div()
                .absolute()
                .left(px(6. + dx))
                .top(px(2. - size * 0.09 + dy))
                .font_family("Avenir Next Condensed")
                .font_weight(FontWeight::BLACK)
                .text_size(px(size))
                .line_height(px(size))
                .italic()
                .text_color(rgb(color))
                .whitespace_nowrap()
                .child(title)
        };
        div()
            .size_full()
            .relative()
            .child(layer(4., 5., BLACK))
            .child(layer(-2., -1., if intense { PAPER } else { 0x443b45 }))
            .child(layer(0., 1., if intense { BLACK } else { 0x211d25 }))
    }))
}

// The cover is anchored to the screen, not to the editor. The right edge
// deliberately crops the portrait, like a cut-in from the next panel.
pub(crate) fn cover(okabe: bool) -> Div {
    let field = print(|w, o, x, y| {
        let at = |u: f32, v: f32| o + point(px(x * u), px(y * v));
        let cut = |w: &mut Window, color: u32, points: &[(f32, f32)]| {
            let coords: Vec<_> = points.iter().map(|(u, v)| (x * u, y * v)).collect();
            polygon(w, o, rgb(color).into(), &coords)
        };
        for i in 0..14 {
            let u = i as f32 * 0.12;
            cut(
                w,
                0xc00923,
                &[(0.71, 0.42), (u - 0.2, -0.06), (u - 0.13, -0.06)],
            );
            cut(
                w,
                0xc00923,
                &[(0.71, 0.42), (u - 0.43, 1.1), (u - 0.38, 1.1)],
            );
        }
        screen(w, o, x * 0.52, y * 0.66, rgb(BLACK).opacity(0.75).into());
        let r = (x * 0.46).min(y * 0.86);
        for (s, c) in [(1., BLACK), (0.96, PAPER), (0.87, BLACK), (0.73, SCARLET)] {
            star(w, at(0.78, 0.49), r * s, -1.82, c);
        }
        cut(
            w,
            PAPER,
            &[
                (0., 0.53),
                (0.49, 0.42),
                (0.33, 0.57),
                (0.69, 0.51),
                (0.37, 1.),
                (0., 1.),
            ],
        );
        cut(
            w,
            BLACK,
            &[
                (0., 0.56),
                (0.45, 0.46),
                (0.29, 0.62),
                (0.67, 0.53),
                (0.53, 0.73),
                (0.73, 0.68),
                (0.51, 1.),
                (0., 1.),
            ],
        );
        screen(w, at(0., 1.), x * 0.5, -y * 0.48, rgb(0x403941).into());
        for (u, v, r) in [
            (0.46, 0.19, 0.085),
            (0.5, 0.09, 0.037),
            (0.045, 0.86, 0.055),
        ] {
            for (s, c) in [(1., BLACK), (0.86, PAPER), (0.66, BLACK)] {
                star(w, at(u, v), r * y * s, -1.11, c);
            }
        }
    });
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .bg(rgb(SCARLET))
        .child(field)
        .child(gpui::container_query(move |size, _, _| {
            let width = f32::from(size.width);
            let height = f32::from(size.height);
            let side = (height * 1.13).min(width * 0.69);
            let right = if okabe { -side * 0.12 } else { -side * 0.087 };
            div()
                .size_full()
                .relative()
                .child(
                    img(avatars::silhouette(okabe))
                        .absolute()
                        .size(px(side))
                        .right(px(right + side * 0.06))
                        .bottom(px(-side * 0.077)),
                )
                .child(
                    portrait(okabe, side)
                        .absolute()
                        .right(px(right))
                        .bottom(px(-side * 0.103)),
                )
        }))
}

pub(crate) fn headline(compact: bool) -> Div {
    let layer = |color, dx, dy| {
        svg()
            .path("ink/call.svg")
            .absolute()
            .left(px(dx))
            .top(px(dy))
            .size_full()
            .text_color(rgb(color))
    };
    div()
        .relative()
        .w_full()
        .max_w(px(if compact { 366. } else { 505. }))
        .h(px(if compact { 146. } else { 204. }))
        .flex_none()
        .child(print(|w, o, x, y| {
            for (n, c) in [(0., PAPER), (0.025, BLACK)] {
                polygon(
                    w,
                    o,
                    rgb(c).into(),
                    &[
                        (0., y * (0.24 + n)),
                        (x * 0.41, y * (0.01 + n)),
                        (x * 0.37, y * (0.11 + n)),
                        (x, y * n),
                        (x * 0.9, y * 0.86),
                        (x * 0.7, y * 0.82),
                        (x * 0.72, y * 0.9),
                        (x * 0.03, y),
                        (x * 0.06, y * 0.66),
                    ],
                );
            }
        }))
        .child(layer(SCARLET, 6., 6.))
        .child(layer(PAPER, 0., 0.))
}

pub(crate) fn chapter(title: &'static str, p: Palette) -> Div {
    row()
        .relative()
        .flex_none()
        .h(px(32.))
        .px(px(14.))
        .child(ticket(p.ink, p.accent_fill))
        .child(
            div()
                .text_size(px(19.))
                .font_weight(FontWeight::BLACK)
                .italic()
                .text_color(p.panel)
                .child(title),
        )
}

// The edge of a strip of printed paper running beneath the window controls.
pub(crate) fn rule() -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(7.))
        .child(
            canvas(
                |_, _, _| (),
                |b, _, w, _| {
                    let width = f32::from(b.size.width);
                    polygon(
                        w,
                        b.origin,
                        rgb(RED).into(),
                        &[(0., 0.), (width * 0.53, 4.), (width * 0.52, 7.), (0., 7.)],
                    );
                    polygon(
                        w,
                        b.origin,
                        rgb(PAPER).into(),
                        &[
                            (width * 0.52, 6.),
                            (width, 1.),
                            (width, 4.),
                            (width * 0.51, 7.),
                        ],
                    );
                },
            )
            .size_full(),
        )
}

// The titlebar is the tear across the top of every chapter.
pub(crate) fn banner() -> Div {
    print(|w, o, x, y| {
        let tip = (x * 0.34).min(396.);
        polygon(
            w,
            o,
            rgb(PAPER).into(),
            &[(0., 0.), (tip, 0.), (tip - 94., y), (0., y)],
        );
        polygon(
            w,
            o,
            rgb(SCARLET).into(),
            &[
                (tip - 85., 0.),
                (tip + 70., 0.),
                (tip - 84., y),
                (tip - 145., y),
            ],
        );
        polygon(
            w,
            o,
            rgb(BLACK).into(),
            &[(tip - 20., 0.), (tip + 56., 0.), (tip - 115., y)],
        );
        screen(
            w,
            o + point(px(x - 68.), px(y)),
            -x * 0.23,
            -y * 1.12,
            rgb(0x48333b).into(),
        );
        for (u, v, s) in [(x - 95., -3., 37.), (x - 138., y * 0.64, 14.)] {
            let center = o + point(px(u), px(v));
            star(w, center, s, -1.35, SCARLET);
            star(w, center, s * 0.68, -1.35, BLACK);
        }
    })
}

pub(crate) fn nav_plate(active: bool) -> Div {
    print(move |w, o, x, y| {
        let tilt = if active { 5. } else { 2. };
        for (n, c) in [
            (0., if active { PAPER } else { SCARLET }),
            (2., BLACK),
            (4., if active { RED } else { PAPER }),
        ] {
            polygon(
                w,
                o,
                rgb(c).into(),
                &[
                    (9. + n, tilt + n),
                    (x - n, n),
                    (x - 10. - n, y - tilt - n * 0.55),
                    (n, y - n),
                ],
            );
        }
    })
}

// The new selection is already mounted on the first frame. Start fully
// masked and uncover it once, from the roster towards the right edge.
pub(in crate::desktop) fn portrait_cut(t: f32) -> Div {
    const SCARLET: u32 = 0xe40e27;
    print(move |w, o, x, y| {
        let cut = (1. - (1. - t).powi(2)) * 1.54 - 0.09;
        for (delay, color) in [(0., PAPER), (0.035, BLACK), (0.13, SCARLET), (0.25, BLACK)] {
            let edge = x * (cut + delay);
            polygon(
                w,
                o,
                rgb(color).into(),
                &[
                    (edge, 0.),
                    (x * 2., 0.),
                    (x * 2., y),
                    (edge - x * 0.37, y),
                    (edge - x * 0.13, y * 0.42),
                    (edge - x * 0.22, y * 0.49),
                ],
            );
        }
        if t < 0.75 {
            let stamp = o + point(px(x * (0.38 + cut)), px(y * 0.36));
            for (scale, color) in [(0.42, PAPER), (0.38, BLACK), (0.29, SCARLET)] {
                star(w, stamp, x.min(y) * scale, -1.45, color);
            }
        }
    })
}

// A fast paper shutter recedes across the whole canvas. All geometry is
// paint-only so route changes and edits remain immediately interruptible.
pub(in crate::desktop) fn wipe(t: f32) -> Div {
    print(move |w, o, x, y| {
        let unit = y.min(x * 0.78);
        let slant = 0.43 * unit;
        // A brief recoil before the two halves tear apart. The black leaf
        // clears first, followed by the star band and three torn edges.
        let depart = |delay: f32, end: f32| {
            let p = ((t - delay) / (end - delay)).clamp(0., 1.);
            p * p * (3. - 2. * p) - 0.4 * p * (1. - p).powi(4)
        };
        let seam = 0.53 * x + slant * 0.5;
        let left = seam * (1. - depart(0., 0.62));
        let band = seam + (x - seam + slant) * depart(0.08, 0.81);
        // Coordinates follow the cut, with horizontal offsets in sheet units.
        let at = |edge: f32, dx: f32, row: f32| (edge + dx * unit - slant * row, y * row);
        let mut cut = |color, points: &[_]| polygon(w, o, rgb(color).into(), points);
        if left > 0. {
            cut(BLACK, &[(-x, 0.), (left, 0.), (left - slant, y), (-x, y)]);
            cut(
                RED,
                &[
                    at(left, -0.63, 0.),
                    at(left, -0.05, 0.),
                    at(left, -0.18, 0.26),
                    at(left, -0.14, 0.17),
                ],
            );
            cut(
                PAPER,
                &[
                    at(left, -0.74, 0.86),
                    at(left, 0., 0.66),
                    at(left, 0., 0.69),
                ],
            );
        }
        for (delay, end, row, length, color) in [
            (0.14, 1., 0.32, 0.44, SCARLET),
            (0.11, 0.94, 0.36, 0.31, BLACK),
            (0.16, 0.98, 0.79, 0.41, PAPER),
        ] {
            let tip = seam + (x - seam + slant * row + length * unit) * depart(delay, end);
            cut(
                color,
                &[
                    at(tip, -length, row),
                    at(tip, 0.16, row - 0.14),
                    at(tip, 0.13, row - 0.06),
                ],
            );
        }
        if band - slant >= x {
            return;
        }
        cut(
            SCARLET,
            &[(band, 0.), (2. * x, 0.), (2. * x, y), (band - slant, y)],
        );
        cut(
            BLACK,
            &[
                at(band, 0.28, 0.),
                (2. * x, 0.),
                (2. * x, y),
                at(band, 0.45, 1.),
                at(band, 0.62, 0.63),
                at(band, 0.39, 0.7),
            ],
        );
        cut(
            PAPER,
            &[
                at(band, 0.012, 0.),
                at(band, 0.24, 0.),
                at(band, 0.35, 1.),
                at(band, 0.028, 1.),
            ],
        );
        cut(
            BLACK,
            &[
                at(band, 0.04, 0.),
                at(band, 0.23, 0.),
                at(band, 0.29, 1.),
                at(band, 0.06, 1.),
            ],
        );

        // Vary scale and registration like a run of stamped stars. The large
        // mark breaks across the stripe and pulls the eye along the cut.
        for (row, offset, radius) in [
            (0.04, 0.13, 0.083),
            (0.2, 0.15, 0.067),
            (0.31, 0.12, 0.035),
            (0.49, 0.075, 0.196),
            (0.69, 0.21, 0.055),
            (0.82, 0.16, 0.091),
            (0.97, 0.21, 0.056),
        ] {
            let (sx, sy) = at(band, offset, row - t * 0.095);
            let center = o + point(px(sx), px(sy));
            let angle = -1.9 + row * 0.63 + t * 0.52;
            for (scale, color) in [
                (1., BLACK),
                (0.92, 0xffffff),
                (0.72, BLACK),
                (0.39, SCARLET),
            ] {
                star(w, center, radius * unit * scale, angle, color);
            }
        }
    })
}

pub(super) fn entry_cut(t: f32, popover: bool) -> Div {
    print(move |w, o, x, y| {
        let h = y.min(if popover { 5. } else { 8. });
        let along = |u: f32| if popover { x * (1. - u) } else { x * u };
        for (delay, color) in [(0., SCARLET), (0.12, PAPER)] {
            let p = ((t - delay) / 0.88).clamp(0., 1.);
            let head = along(1. - (1. - p).powi(3));
            let tail = along(p * p);
            polygon(
                w,
                o,
                rgb(color).into(),
                &[(tail, 0.), (head, 0.), (tail, h * (1. - p))],
            );
        }
    })
}
