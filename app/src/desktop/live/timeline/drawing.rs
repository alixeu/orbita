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
            .children(ticks.iter().map(|&x| {
                div()
                    .absolute()
                    .left(px(x))
                    .h_full()
                    .w(px(1.))
                    .bg(p.line.opacity(0.55))
            }))
    }

    pub fn wait(self, track: Div, start: i64, end: i64, color: Hsla) -> Div {
        let Some((left, width)) = self.span(start, end) else {
            return track;
        };
        track.child(
            div()
                .absolute()
                .top(px((self.height - self.bar) / 2.))
                .left(px(left))
                .w(px(width))
                .h(px(self.bar))
                .bg(color.opacity(0.15))
                .rounded(px(6.))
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
                                window.paint_path(path, color.opacity(0.48));
                            }
                        },
                    )
                    .size_full(),
                ),
        )
    }

    pub fn wires(self, wires: Vec<Wire>, rows: usize, hot: Option<usize>) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |b, _, window, _| {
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
                    let color = color.opacity(alpha);
                    let mut path = PathBuilder::stroke(px(if active { 2.2 } else { 1.35 }));
                    let direction = (center(to) - center(from)).signum();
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
                            let v = center(to) - direction * self.bar / 2.;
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
                            path.cubic_bezier_to(tip, pt(self.left + c1, y), pt(self.left + c2, v));
                            tip
                        }
                    };
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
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
