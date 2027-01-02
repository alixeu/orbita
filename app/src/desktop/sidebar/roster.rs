//! Shared print geometry for the project rail and its conversation switcher.
use super::*;

// Project names are available for saved conversations even when no role is loaded.
pub(in crate::desktop) fn project_pass(title: &str, size: f32, p: Palette) -> Div {
    let initial = title.trim().chars().next().map(|c| c.to_ascii_uppercase());
    row()
        .relative()
        .flex_none()
        .w(px(size + 6.))
        .h(px(size))
        .justify_center()
        .child(ink::ticket(p.panel, p.ok))
        .text_color(p.ink)
        .font_weight(FontWeight::BLACK)
        .italic()
        .text_size(px(size * 0.66))
        .line_height(px(size * 0.84))
        .when_some(initial, |s, c| s.child(c.to_string()))
}

// All notches stay outside the text inset. Painting beneath menu_option keeps
// GPUI's press feedback and the whole rectangular keyboard target intact.
pub(in crate::desktop) fn blade(selected: bool, p: Palette) -> Div {
    ink::print(move |w, o, width, h| {
        if selected {
            ink::polygon(
                w,
                o,
                p.accent_fill,
                &[
                    (1., 3.),
                    (width, 0.),
                    (width - 9., h - 13.),
                    (width, h - 3.),
                    (2., h),
                ],
            );
            ink::polygon(
                w,
                o,
                p.ink,
                &[
                    (4., 2.),
                    (width - 2., 0.),
                    (width - 15., h - 4.),
                    (7., h - 3.),
                    (13., h * 0.5),
                ],
            );
            ink::polygon(
                w,
                o,
                p.panel,
                &[(0., 6.), (21., h * 0.5), (0., h - 7.), (5., h * 0.5)],
            );
            ink::polygon(
                w,
                o,
                p.ok,
                &[(0., 10.), (17., h * 0.5), (0., h - 11.), (6., h * 0.5)],
            );
        } else {
            ink::polygon(
                w,
                o,
                p.panel,
                &[
                    (0., 0.),
                    (width - 2., 0.),
                    (width - 12., h * 0.64),
                    (width, h - 2.),
                    (7., h),
                ],
            );
            ink::polygon(
                w,
                o,
                p.line,
                &[(20., h), (width - 17., h - 2.), (width - 24., h)],
            );
        }
    })
}

pub(in crate::desktop) fn serial(index: usize, size: f32, color: Hsla) -> Div {
    div()
        .flex_none()
        .text_size(px(size))
        .line_height(px(size + 2.))
        .font_family("Avenir Next Condensed")
        .font_weight(FontWeight::BLACK)
        .italic()
        .text_color(color)
        .child(format!("{:02}", index + 1))
}

pub(super) fn project(i: usize, title: String, active: bool, p: Palette) -> Stateful<Div> {
    let text = if active { p.panel } else { p.ink };
    let id = format!("side-project-{i}");
    menu_option(
        action_row(id)
            .relative()
            .when(active, |s| s.child(ink::ticket(p.ink, p.accent_fill))),
        p,
    )
    .aria_label(title.clone())
    .aria_selected(active)
    .w_auto()
    .flex_1()
    .min_w_0()
    .gap(px(6.))
    .py(px(6.))
    .px(px(8.))
    .rounded(px(0.))
    .when(active, |s| {
        s.flex_basis(relative(0.8))
            .child(project_pass(&title, 34., p))
    })
    .when(!active, |s| s.child(glyph("folder", 16., p.muted)))
    .child(
        label(title.clone(), if active { 15. } else { BODY }, text)
            .font_weight(FontWeight::BLACK)
            .flex_1()
            .min_w_0()
            .line_clamp(2),
    )
    .tooltip(move |w, c| gpui_component::tooltip::Tooltip::new(title.clone()).build(w, c))
}

pub(super) fn chat(
    j: usize,
    title: &str,
    selected: bool,
    status: Option<String>,
    p: Palette,
) -> Stateful<Div> {
    let text = if selected { p.panel } else { p.ink };
    let meta = if selected { rgb(0x006455).into() } else { p.ok };
    let hint = title.to_owned();
    menu_option(
        action_row(format!("side-chat-{j}"))
            .relative()
            .child(blade(selected, p)),
        p,
    )
    .aria_label(title.to_owned())
    .aria_selected(selected)
    .tooltip(move |w, c| gpui_component::tooltip::Tooltip::new(hint.clone()).build(w, c))
    .rounded(px(0.))
    .pl(px(21.))
    .pr(px(15.))
    .py(px(7.))
    .child(
        col()
            .flex_1()
            .min_w_0()
            .child(
                label(title.to_owned(), BODY, text)
                    .font_weight(FontWeight::BOLD)
                    .line_clamp(2),
            )
            .child(
                row()
                    .gap_2()
                    .child(serial(
                        j,
                        15.,
                        if selected { p.accent_fill } else { p.muted },
                    ))
                    .when_some(status, |s, status| {
                        s.child(
                            label(status, CAPTION, meta)
                                .font_weight(FontWeight::BOLD)
                                .truncate(),
                        )
                    }),
            ),
    )
}
