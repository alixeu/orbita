//! The top strip is the one fixed registration point when the view changes.
//! Its artwork can move; the four navigation targets stay in place.
use super::*;
use crate::avatars;
use ink::{BLACK, PAPER, RED, polygon};

fn type_line(title: &'static str, size: f32, color: u32) -> Div {
    div()
        .font_family("Avenir Next Condensed")
        .text_size(px(size))
        .line_height(px(size * 1.12))
        .font_weight(FontWeight::BLACK)
        .italic()
        .text_color(rgb(color))
        .whitespace_nowrap()
        .child(title)
}

pub(super) fn tab(
    id: &'static str,
    title: &'static str,
    number: &'static str,
    active: bool,
    narrow: bool,
    progress: f32,
    p: Palette,
) -> Stateful<Div> {
    let plate = ink::print(move |w, o, x, y| {
        if !active {
            polygon(
                w,
                o,
                rgb(BLACK).into(),
                &[(9., 4.), (x, 0.), (x - 8., y - 3.), (0., y)],
            );
            polygon(
                w,
                o,
                rgb(0x766970).into(),
                &[
                    (x - 8., 11.),
                    (x - 6., 7.),
                    (x - 13., y - 8.),
                    (x - 16., y - 6.),
                ],
            );
            return;
        }
        let pop = (1. - progress).powi(3);
        let cut = 8. * pop;
        polygon(
            w,
            o,
            rgb(PAPER).into(),
            &[(13., 6.), (x, 0.), (x - 13., y - 5.), (0., y)],
        );
        polygon(
            w,
            o,
            rgb(RED).into(),
            &[
                (4., 9. + cut),
                (x - 4., 3.),
                (x - 15., y - 8.),
                (1., y - 3.),
                (10., y * 0.46),
            ],
        );
        let center = o + point(px(x * 0.225), px(y * 0.50));
        for (radius, color) in [(0.65, BLACK), (0.59, PAPER)] {
            ink::star(w, center, (radius + pop * 0.25) * y, -1.7 + pop, color);
        }
        // A solid centre under both digits, even while the points rotate.
        let half = x.min(116.) * 0.145;
        polygon(
            w,
            center,
            rgb(PAPER).into(),
            &[
                (-half, -10.),
                (half + 2., -11.),
                (half, 10.),
                (-half - 1., 11.),
            ],
        );
    });
    menu_option(action_row(id).relative().child(plate), p)
        .w(px(if narrow {
            if title.chars().count() == 2 {
                84.
            } else {
                101.
            }
        } else {
            132.
        }))
        .h(px(54.))
        .px_0()
        .gap(px(if narrow { 2. } else { 5. }))
        .aria_label(title)
        .aria_selected(active)
        .child(
            row()
                .w(relative(0.45))
                .justify_center()
                .flex_none()
                .child(type_line(
                    number,
                    if active {
                        if narrow { 20. } else { 23. }
                    } else if narrow {
                        22.
                    } else {
                        27.
                    },
                    if active { BLACK } else { 0xff3856 },
                )),
        )
        .child(
            div()
                .text_size(px(if narrow { 14. } else { 17. }))
                .font_weight(FontWeight::BLACK)
                .italic()
                .whitespace_nowrap()
                .text_color(rgb(PAPER))
                .child(title),
        )
}

#[derive(Clone, Copy)]
pub(super) enum Sleeve {
    Settings,
    Sessions,
    Search,
}

impl Sleeve {
    pub(super) fn width(self) -> f32 {
        match self {
            Self::Settings => 296.,
            Self::Sessions => 230.,
            Self::Search => 202.,
        }
    }

    /// The panel's height is set entirely by the controls. A short result
    /// list reveals just the eyes, a tall sheet reveals the entire portrait.
    pub(super) fn print(self) -> Div {
        let width = self.width();
        let (face, title, color, factor, offset) = match self {
            Self::Settings => (113, "SETUP", RED, 1.85, -0.43),
            Self::Sessions => (46, "CHATS", 0x52f2d5, 1.87, -0.48),
            Self::Search => (247, "FIND", RED, 1.90, -0.44),
        };
        let size = width * factor;
        let top = match self {
            Self::Settings => 50.,
            _ => 7.,
        };
        let layer = |art, shift| {
            img(art)
                .absolute()
                .top(px(top + shift))
                .left(px(width * offset - shift))
                .size(px(size))
        };
        div()
            .absolute()
            .left_0()
            .top_0()
            .bottom_0()
            .w(px(width))
            .overflow_hidden()
            .bg(rgb(color))
            .child(ink::print(move |w, o, x, y| {
                let center = o + point(px(x * 0.19), px(y * 0.39));
                for (r, c) in [
                    (1.52, BLACK),
                    (1.38, PAPER),
                    (1.26, BLACK),
                    (1.12, PAPER),
                    (0.95, BLACK),
                ] {
                    ink::star(w, center, r * x, -1.34, c);
                }
                ink::screen(w, o, x * 1.8, y * 0.78, rgba(0x0b0a0d90).into());
                polygon(
                    w,
                    o,
                    rgb(BLACK).into(),
                    &[(0., y * 0.8), (x, y * 0.42), (x, y), (0., y)],
                );
            }))
            .child(layer(avatars::cast_shadow(face).unwrap(), 10.))
            .child(layer(avatars::cast_bust(face).unwrap(), 0.))
            .child(ink::print(move |w, o, x, y| {
                for (delta, ink) in [(6., PAPER), (0., BLACK)] {
                    polygon(
                        w,
                        o,
                        rgb(ink).into(),
                        &[
                            (x - 5. - delta, 0.),
                            (x, 0.),
                            (x, y),
                            (x - 36. - delta, y),
                            (x - 8. - delta, y * 0.58),
                            (x - 28. - delta, y * 0.66),
                        ],
                    );
                }
                polygon(
                    w,
                    o,
                    rgb(BLACK).into(),
                    &[(0., y - 12.), (x, y - 45.), (x, y), (0., y)],
                );
                polygon(
                    w,
                    o,
                    rgb(color).into(),
                    &[
                        (0., y - 6.),
                        (x * 0.9, y - 33.),
                        (x * 0.52, y - 6.),
                        (0., y),
                    ],
                );
            }))
            .child(
                row()
                    .absolute()
                    .top(px(9.))
                    .left(px(6.))
                    .px_4()
                    .child(ink::ticket(rgb(BLACK).into(), rgb(PAPER).into()))
                    .child(type_line(title, width * 0.185, PAPER)),
            )
    }
}
