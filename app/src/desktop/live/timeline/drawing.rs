use super::*;

#[derive(Clone, Copy)]
pub(super) struct Axis {
    pub text_scale: f32,
    pub start: i64,
    pub end: i64,
    pub width: f32,
    pub left: f32,
    pub height: f32,
    pub bar: f32,
}

impl Axis {
    pub fn x(self, at: i64) -> f32 {
        let elapsed = at.saturating_sub(self.start) as f64;
        self.width * (elapsed / (self.end - self.start).max(1) as f64).clamp(0., 1.) as f32
    }

    pub fn span(self, start: i64, end: i64) -> Option<(f32, f32)> {
        if start > self.end || end < self.start || end < start {
            return None;
        }
        let left = self.x(start);
        let width = (self.x(end) - left).max(3.).min(self.width);
        Some((left.min(self.width - width), width))
    }

    pub fn rail(self, ticks: &[f32], p: Palette) -> Div {
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .mr(px(12.))
            .map(|rail| {
                if !p.experimental {
                    return rail.children(ticks.iter().map(|&x| {
                        div()
                            .absolute()
                            .left(px(x))
                            .h_full()
                            .w(px(1.))
                            .bg(p.line.opacity(0.55))
                    }));
                }
                let positions = ticks.to_vec();
                rail.child(
                    canvas(
                        |_, _, _| (),
                        move |b, _, window, _| {
                            let mut grid =
                                PathBuilder::stroke(px(1.)).dash_array(&[px(3.), px(5.)]);
                            for &x in &positions {
                                let at = b.origin.x + px(x);
                                grid.move_to(point(at, b.origin.y));
                                grid.line_to(point(at, b.bottom()));
                            }
                            if let Ok(path) = grid.build() {
                                let ink: Hsla = rgb(ink::BLACK).into();
                                window.paint_path(path, ink.opacity(0.18));
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
    }

    pub fn wait(self, track: Div, start: i64, end: i64, color: Hsla) -> Div {
        self.wait_stripes(track, start, end, color, false)
    }

    pub fn wait_band(self, track: Div, start: i64, end: i64, color: Hsla, single: bool) -> Div {
        let track = self.wait_stripes(track, start, end, color, true);
        let Some((x, width)) = self.span(start, end) else {
            return track;
        };
        let caption = format!("等待 {}", score::duration(end.saturating_sub(start)));
        let label_width = (caption.chars().count() as f32 * 8. + 14.) * self.text_scale;
        // Short waits can be adjacent. Never let a caption obscure the next.
        if !single && width < label_width {
            return track;
        }
        let left = x.min((self.width - label_width).max(0.));
        track.child(
            label(caption, 11., color)
                .font_weight(FontWeight::BLACK)
                .bg(rgb(ink::PAPER))
                .absolute()
                .left(px(left))
                .w(px(label_width.min(self.width)))
                .top(px((self.height + self.bar) / 2. + 6. * self.text_scale))
                .truncate(),
        )
    }

    fn wait_stripes(self, track: Div, start: i64, end: i64, color: Hsla, band: bool) -> Div {
        let Some((left, width)) = self.span(start, end) else {
            return track;
        };
        track.child(
            div()
                .absolute()
                .top(px(if band {
                    (self.height + self.bar) / 2.
                } else {
                    (self.height - self.bar) / 2.
                }))
                .left(px(left))
                .w(px(width))
                .h(px(if band { 6. * self.text_scale } else { self.bar }))
                .bg(if band {
                    rgb(0xffcb24).into()
                } else {
                    color.opacity(0.15)
                })
                .when(!band, |s| s.rounded(px(6.)))
                .border_1()
                .border_color(color.opacity(0.7))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |b, _, window, _| {
                            let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
                            let mut stripe = PathBuilder::stroke(px(1.5));
                            let mut x = -h;
                            while x < w {
                                let a = x.max(0.);
                                let z = (x + h).min(w);
                                if a < z {
                                    stripe.move_to(b.origin + point(px(a), px(h + x - a)));
                                    stripe.line_to(b.origin + point(px(z), px(h + x - z)));
                                }
                                x += 7.;
                            }
                            if let Ok(path) = stripe.build() {
                                window.paint_path(
                                    path,
                                    if band { color } else { color.opacity(0.48) },
                                );
                            }
                        },
                    )
                    .size_full(),
                ),
        )
    }

    pub fn wires(
        self,
        wires: Vec<Wire>,
        rows: usize,
        focus: Option<(usize, String)>,
    ) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |b, _, window, cx| {
                let print = ink::enabled(cx);
                // One clock for all branches of the selected handoff. The
                // pulse follows the painted curve, including its last stroke.
                let hot = focus.as_ref().map(|(row, _)| *row);
                let pulse = if print && let Some((_, id)) = &focus {
                    motion::accent(SharedString::from(format!("handoff-{id}")), 510, window, cx)
                } else {
                    1.
                };
                let center = |row: usize| (row as f32 + 0.5) * self.height;
                let pt = |x, y| b.origin + point(px(x), px(y));
                for wire in wires {
                    let Wire {
                        from,
                        to,
                        kind,
                        color,
                    } = wire;
                    let active = hot == Some(from) || hot == Some(to);
                    let distance = from.abs_diff(to) as f32;
                    let alpha = if active {
                        1.
                    } else if hot.is_some() {
                        0.18
                    } else if rows > 16 {
                        (0.8 / distance).max(0.10)
                    } else {
                        0.68
                    };
                    let color = if print {
                        let ink: Hsla =
                            rgb(if active { score::SCARLET } else { ink::BLACK }).into();
                        ink.opacity(if active {
                            1.
                        } else if hot.is_some() {
                            0.31
                        } else {
                            0.88
                        })
                    } else {
                        color.opacity(alpha)
                    };
                    let mut path = PathBuilder::stroke(px(match (print, active) {
                        (true, true) => 4.8,
                        (true, false) => 2.6,
                        (false, true) => 2.2,
                        (false, false) => 1.35,
                    }));
                    let branch = matches!(kind, Kind::Branch);
                    let direction = (center(to) - center(from)).signum();
                    let mut spark = None;
                    let tip = match kind {
                        Kind::Branch => {
                            let rail = 6. + (from % 4) as f32 * 5.;
                            let y = center(from) + direction * (self.height / 2. - 6.);
                            let bend = 10. * direction;
                            path.move_to(pt(34., y));
                            path.curve_to(pt(rail, y + bend), pt(rail, y));
                            path.line_to(pt(rail, center(to) - bend));
                            let tip = pt(34., center(to));
                            path.curve_to(tip, pt(rail, center(to)));
                            tip
                        }
                        Kind::Flow {
                            sent,
                            received,
                            returning,
                        } => {
                            if !(self.start..=self.end).contains(&received) {
                                continue;
                            }
                            let a = self.x(sent);
                            let z = self.x(received);
                            let y = center(from) + direction * self.bar / 2.;
                            let inset = if print {
                                (self.bar * 0.5).max(25.)
                            } else {
                                self.bar * 0.5
                            };
                            let v = center(to) - direction * inset;
                            let (c1, c2) = if (z - a).abs() < 18. {
                                // Keep both ends on the recorded tick even for same-second events.
                                let bow = if a > self.width / 2. { -32. } else { 32. };
                                (
                                    (a + bow).clamp(0., self.width),
                                    (z + bow).clamp(0., self.width),
                                )
                            } else {
                                ((a + z) / 2., (a + z) / 2.)
                            };
                            if returning {
                                path = path.dash_array(&[px(4.), px(3.)]);
                            }
                            let tip = pt(self.left + z, v);
                            path.move_to(pt(self.left + a, y));
                            if print {
                                // Approach vertically so the arrow stays on the received tick.
                                let start = pt(self.left + a, y);
                                let first = pt(self.left + c1, y + 12. * direction);
                                let last = pt(self.left + c2, v - 19. * direction);
                                let end = pt(self.left + z, v - 10. * direction);
                                path.cubic_bezier_to(end, first, last);
                                path.line_to(tip);
                                if active && pulse < 1. {
                                    let lerp = |a: Point<Pixels>, b: Point<Pixels>, t: f32| {
                                        a + (b - a) * t
                                    };
                                    spark = Some(if pulse > 0.9 {
                                        lerp(end, tip, (pulse - 0.9) * 10.)
                                    } else {
                                        let t = pulse / 0.9;
                                        let middle = lerp(first, last, t);
                                        lerp(
                                            lerp(lerp(start, first, t), middle, t),
                                            lerp(middle, lerp(last, end, t), t),
                                            t,
                                        )
                                    });
                                }
                            } else {
                                path.cubic_bezier_to(
                                    tip,
                                    pt(self.left + c1, y),
                                    pt(self.left + c2, v),
                                );
                            }
                            tip
                        }
                    };
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                    if let Some(center) = spark {
                        let scale = (pulse * std::f32::consts::PI).sin();
                        ink::star(window, center, scale * 15., pulse * 2., ink::BLACK);
                        ink::star(window, center, scale * 10., pulse * 2., 0xffd435);
                    }
                    if print {
                        let length = if active { 15. } else { 11. };
                        let at = |back: f32, side: f32| {
                            let (x, y) = if branch {
                                (-back, side)
                            } else {
                                (side, -back * direction)
                            };
                            tip + point(px(length * x), px(length * y))
                        };
                        let mut head = PathBuilder::fill();
                        head.move_to(tip);
                        head.line_to(at(1., -0.53));
                        head.line_to(at(0.76, 0.));
                        head.line_to(at(1., 0.53));
                        head.close();
                        if let Ok(path) = head.build() {
                            window.paint_path(path, color);
                        }
                        continue;
                    }
                    let radius = px(if active { 3.5 } else { 2.5 });
                    window.paint_quad(
                        fill(
                            Bounds::new(
                                tip - point(radius, radius),
                                size(radius * 2., radius * 2.),
                            ),
                            color,
                        )
                        .corner_radii(radius),
                    );
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(rows as f32 * self.height))
    }
}

pub(super) enum Kind {
    Branch,
    Flow {
        sent: i64,
        received: i64,
        returning: bool,
    },
}
pub(super) struct Wire {
    pub from: usize,
    pub to: usize,
    pub kind: Kind,
    pub color: Hsla,
}
