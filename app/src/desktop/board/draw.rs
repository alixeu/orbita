use super::*;

fn point_at(v: V) -> Point<Pixels> {
    point(px(v.0), px(v.1))
}
fn stroke(w: &mut Window, points: &[V], color: Hsla, width: f32, dash: Option<(f32, f32)>) {
    if points.len() < 2 || points.windows(2).all(|a| (a[1] - a[0]).length() < 0.1) {
        return;
    }
    let mut path = PathBuilder::stroke(px(width));
    if let Some((a, b)) = dash {
        path = path.dash_array(&[px(a), px(b)]);
    }
    path.move_to(point_at(points[0]));
    for triple in points.windows(3) {
        let [a, b, c] = [triple[0], triple[1], triple[2]];
        if points.len() == 3 {
            path.line_to(point_at(b));
            continue;
        }
        let approach = |v: V| b + (v - b) * (42. / (v - b).length().max(1.)).min(0.48);
        path.line_to(point_at(approach(a)));
        path.curve_to(point_at(approach(c)), point_at(b));
    }
    path.line_to(point_at(points[points.len() - 1]));
    if let Ok(path) = path.build() {
        w.paint_path(path, color);
    }
}
fn arrow(w: &mut Window, a: V, b: V, ink: Hsla, z: f32, p: Palette) {
    let d = b - a;
    if d.length() < 1. {
        return;
    }
    let unit = d * (z / d.length());
    if p.experimental {
        let side = V(-unit.1, unit.0) * 6.;
        let base = b - unit * 11.;
        let points = [base + side, b, base - side];
        stroke(w, &points, p.panel, 7. * z, None);
        stroke(w, &points, ink, 3.5 * z, None);
        return;
    }
    let side = V(-unit.1, unit.0) * 4.;
    let back = b - unit * 8.;
    stroke(w, &[back + side, b, back - side], ink, 1.8 * z, None);
}

pub(super) struct Drawing {
    pub paths: Vec<(Vec<V>, Kind, bool, bool)>,
    pub scale: f32,
    pub emphasis: f32,
}
impl Drawing {
    pub fn paint(self, b: Bounds<Pixels>, p: Palette, w: &mut Window) {
        let origin = vec2(b.origin);
        let z = self.scale.clamp(0.72, 1.55);
        for (mut pts, kind, both, hot) in self.paths {
            for pt in &mut pts {
                *pt = *pt + origin;
            }
            let (opacity, width) = match (p.experimental, hot) {
                (true, true) => (1., 3.5),
                (true, false) => (0.85, 2.5),
                (false, true) => (1. - self.emphasis * 0.52, 2. - self.emphasis * 0.65),
                (false, false) => (0.64, 1.4),
            };
            let ink = kind.color(p).opacity(opacity);
            if p.experimental {
                stroke(w, &pts, p.panel, 7. * z, None);
            }
            stroke(
                w,
                &pts,
                ink,
                width * z,
                kind.dash().map(|(a, b)| (a * z, b * z)),
            );
            let end = pts.len() - 1;
            if both {
                arrow(w, pts[1], pts[0], ink, z, p);
            }
            arrow(w, pts[end - 1], pts[end], ink, z, p);
        }
    }
}

pub(super) fn legend(kind: Kind, text: &'static str, p: Palette, small: bool) -> Div {
    let len = if small { 18. } else { 24. };
    row()
        .gap(px(5.))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, w, _| {
                    let a = vec2(bounds.origin) + V(0., 4.);
                    stroke(
                        w,
                        &[a, a + V(len, 0.)],
                        kind.color(p),
                        2.,
                        kind.dash().map(|(a, b)| (a * 0.7, b * 0.7)),
                    );
                },
            )
            .w(px(len))
            .h(px(8.)),
        )
        .child(label(text, CAPTION, p.muted).whitespace_nowrap())
}

pub(super) fn badge(icon: &str, ink: Hsla, side: f32) -> Div {
    row()
        .size(px(side))
        .flex_none()
        .justify_center()
        .child(glyph(icon, side * 0.56, ink))
}

pub(super) fn card(
    n: &Node,
    (index, scale): (usize, f32),
    selection: Option<f32>,
    all: bool,
    target: bool,
    p: Palette,
    cx: &mut Context<Desktop>,
) -> AnyElement {
    let selected = selection.is_some();
    let role = n.face.is_some();
    let main = selected && !all;
    let vertical = !all && (selected || role);
    let inactive = !all && !n.active;
    let Rect {
        center,
        size: V(w, h),
    } = n.rect;
    let name = match &n.key {
        Key::Role(id) => {
            let kind = if n.entry { "入口角色" } else { "角色" };
            format!("{kind} {} · @{id}", n.title)
        }
        Key::Rule(_) => format!("Hook {}", n.title),
        Key::Workflow => n.title.clone(),
    };
    let group = SharedString::from(format!("board-node-{index}"));
    let key = n.key.clone();
    let ax_key = n.key.clone();
    let activate = cx.processor(Desktop::board_activate);
    let card = if vertical {
        col().items_center()
    } else {
        row()
    };
    let detail = n.detail.clone();
    let mut card = card
        .id(("board-card", index))
        .role(Role::Button)
        .aria_label(name)
        .aria_selected(selected)
        .on_a11y_action(AccessibleAction::Click, move |_, w, cx| {
            activate(ax_key.clone(), w, cx)
        })
        .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(detail.clone()).build(w, cx))
        .group(group.clone())
        .absolute()
        .left(px(center.0 - w * 0.5))
        .top(px(center.1 - h * 0.5))
        .w(px(w))
        .h(px(h))
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, e, w, cx| {
                s.board.begin(Grab::Move(key.clone()), e, w, cx);
            }),
        );
    let z = if p.experimental {
        card = card.child(
            print::content(n, selected, target, all, scale, p)
                .when(inactive && !target, |s| s.opacity(0.7))
                .group_hover(group.clone(), |s| s.bg(p.hover))
                .when(w >= 300. * scale, |s| {
                    s.child(
                        row()
                            .absolute()
                            .top_0()
                            .right_0()
                            .justify_center()
                            .size(px(26. * scale))
                            .opacity(0.)
                            .group_hover(group.clone(), |s| s.opacity(1.))
                            .child(ink::ticket(p.ok, p.panel))
                            .child(glyph(
                                if main { "pencil" } else { "arrow-up-right" },
                                16. * scale,
                                p.panel,
                            )),
                    )
                }),
        );
        scale
    } else {
        let z = h / if role {
            if main {
                158.
            } else if all {
                76.
            } else {
                111.
            }
        } else if main {
            116.
        } else if n.key == Key::Workflow {
            48.
        } else if all {
            68.
        } else {
            74.
        };
        let frame = if target || selected { p.accent } else { p.line };
        let shadows = {
            let mut shadows = vec![
                BoxShadow::new(
                    px(0.),
                    px(if selected { 4. } else { 2. }),
                    p.shadow.opacity(if selected { 0.7 } else { 0.38 }),
                )
                .blur_radius(px(if selected { 12. } else { 6. })),
            ];
            if let Some(emphasis) = selection {
                shadows.push(
                    BoxShadow::new(px(0.), px(0.), p.accent.opacity(0.14 + 0.1 * emphasis))
                        .spread_radius(px((3. + emphasis * 4.) * z.min(1.))),
                );
            }
            shadows
        };
        let surface = if target {
            p.card.blend(p.soft)
        } else if p.glass {
            p.card
                .blend(p.accent.opacity(if selected { 0.10 } else { 0.045 }))
        } else {
            p.card
        };
        // Reserve two title lines and one caption line even at compact fit.
        let text_scale = z.max(0.9).min(z * 1.25);
        let title_size = (if main { BODY + 2. } else { BODY }) * text_scale;
        let foreground = p.ink;
        let accent = p.accent;
        let title = label(n.title.clone(), title_size, foreground)
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(rems(title_size * 1.25 / BODY))
            .w_full()
            .when(vertical, |t| t.text_center())
            .text_ellipsis()
            .line_clamp(2);
        let caption = label(n.subtitle.clone(), CAPTION * text_scale, p.muted)
            .line_height(rems(CAPTION * text_scale * 1.25 / BODY))
            .truncate()
            .max_w_full();
        let show_entry = all && n.entry;
        let caption = if show_entry {
            row()
                .gap(px(5. * z))
                .child(label("入口", CAPTION * text_scale, accent).flex_none())
                .child(caption.flex_1().min_w_0())
        } else {
            caption
        };

        card = card
            .justify_center()
            .gap(px(if vertical { 4. * z } else { 8. * z }))
            .px(px(if vertical { 9. * z } else { 10. * z }))
            .rounded(px(FIELD_RADIUS * (1.5 * z).min(2.)))
            .border(px(if selected || target {
                (p.focus_width * z).clamp(1., p.focus_width)
            } else {
                1.
            }))
            .border_color(frame)
            .shadow(shadows)
            .bg(surface)
            .when(inactive && !target, |s| s.border_dashed().bg(p.panel))
            .hover(move |style| style.border_color(p.accent));
        if let Some(face) = n.face {
            let side = (if main {
                60.
            } else if all {
                42.
            } else {
                36.
            }) * z;
            card = card.child(if main {
                let ring = 4. * z;
                let frame = row()
                    .size(px(side + ring * 2.))
                    .flex_none()
                    .justify_center();
                frame
                    .rounded_full()
                    .border(px(z))
                    .border_color(p.accent.opacity(0.65))
                    .bg(p.soft)
                    .child(avatar(face, side))
                    .into_any_element()
            } else {
                avatar(face, side)
            });
        } else if let Some((icon, kind)) = n.stamp {
            let ink = kind.color(p);
            card = card.child(
                badge(icon, ink, (if main { 30. } else { 28. }) * z)
                    .rounded(px(CONTROL_RADIUS * z))
                    .bg(ink.opacity(0.075)),
            );
        }
        if vertical {
            card = card.child(title).child(caption);
        } else {
            card = card.child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3. * z))
                    .child(title)
                    .when(show_entry || !n.subtitle.is_empty(), |s| s.child(caption)),
            );
        }
        if all && n.limit > 0 {
            card = card.child(
                div()
                    .absolute()
                    .right(px(6. * z))
                    .bottom(px(5. * z))
                    .child(glyph("rotate-cw", 13. * z, accent)),
            );
        }

        z
    };
    if let Some(id) = n.key.role().filter(|_| n.can_connect) {
        let id = id.to_string();
        let side = (25. * z).clamp(19., 32.);
        card = card.child(
            row()
                .id(("call-port", index))
                .aria_label(format!("设置 {} 的委派", n.title))
                .absolute()
                .right(px(-side * 0.43))
                .top(px((h - side) * 0.5))
                .size(px(side))
                .when(!p.experimental, |s| s.rounded_full())
                .when(p.experimental, |s| {
                    s.border_2()
                        .border_color(p.panel)
                        .shadow(vec![BoxShadow::new(px(2.), px(2.), p.panel)])
                })
                .bg(if p.experimental { p.ok } else { p.accent_fill })
                .justify_center()
                .cursor_crosshair()
                .opacity(if p.experimental && (selected || w > 260. * z) {
                    1.
                } else {
                    0.
                })
                .group_hover(group, |style| style.opacity(1.))
                .when(p.experimental, |s| {
                    s.hover(|s| s.bg(p.ink)).tooltip(|w, cx| {
                        gpui_component::tooltip::Tooltip::new("点击设置委派，或拖到目标角色")
                            .build(w, cx)
                    })
                })
                .child(glyph(
                    "plus",
                    side * 0.7,
                    if p.experimental { p.panel } else { p.on_accent },
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, e, w, cx| {
                        s.board.begin(Grab::Connect(id.clone()), e, w, cx)
                    }),
                ),
        );
    }
    card.into_any_element()
}
