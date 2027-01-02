//! Paint inside the time scale. The outer tips of a cut always land on
//! the measured start and end, even when zoom clips part of the interval.
use super::*;
use gpui::base::A11yDisabledExt;

impl Desktop {
    pub(super) fn score_controls(&self, axis: Axis, history: &History, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let elapsed = history.last.saturating_sub(history.first);
        let duration = elapsed.max(1);
        let span = axis.end - axis.start;
        let offset = axis.start - history.first;
        let limit = duration - span;
        let mut tools = row()
            .flex_none()
            .gap_1()
            .w_full()
            .h(px(34. * axis.text_scale))
            .pr_2();
        if axis.left >= (if limit > 0 { 240. } else { 158. }) * axis.text_scale {
            tools = tools.child(
                label(
                    format!("{} 倍", 1usize << self.live.time_zoom),
                    CAPTION,
                    p.ok,
                )
                .font_weight(FontWeight::BOLD)
                .truncate()
                .min_w_0()
                .id("timeline-range")
                .tooltip(tooltip("时间轴缩放倍数".into())),
            );
        }
        if limit > 0 && axis.left >= 326. * axis.text_scale {
            tools = tools.child(
                div()
                    .relative()
                    .w(px(62. * axis.text_scale))
                    .h(px(6.))
                    .bg(p.line)
                    .child(
                        div()
                            .absolute()
                            .h_full()
                            .bg(p.ok)
                            .left(relative(offset as f32 / duration as f32))
                            .w(relative(span as f32 / duration as f32)),
                    ),
            );
        }
        if limit > 0 && axis.left >= 198. * axis.text_scale {
            for (id, icon, title, step) in [
                ("time-earlier", "chevron-left", "上一段", -span),
                ("time-later", "chevron-right", "下一段", span),
            ] {
                let target = offset.saturating_add(step).clamp(0, limit);
                tools = tools.child(
                    live_icon(id, icon, title, p)
                        .when(target == offset, |s| s.opacity(0.4))
                        .when(target != offset, |s| {
                            s.on_click(cx.listener(move |d, _, _, cx| {
                                if let Some(r) = &mut d.live.replay {
                                    r.playing = false;
                                }
                                d.live.time_offset = target as f64;
                                cx.notify();
                            }))
                        })
                        .a11y_disabled(target == offset),
                );
            }
        }
        tools.child(self.timeline_controls(cx))
    }
}

pub(super) fn ruler(ticks: &[f32], scale: f32, color: Hsla) -> impl IntoElement + use<> {
    let ticks = ticks.to_vec();
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let y = b.origin.y + px(22. * scale);
            let mut path = PathBuilder::stroke(px(1.5));
            let mut mark = |x: f32, length: f32| {
                let x = b.origin.x + px(x);
                path.move_to(point(x, y));
                path.line_to(point(x, y + px(length * scale)));
            };
            for (i, &x) in ticks.iter().enumerate() {
                mark(x, 10.);
                if let Some(&next) = ticks.get(i + 1) {
                    for j in 1..8 {
                        mark(x + (next - x) * j as f32 / 8., if j == 4 { 7. } else { 3. });
                    }
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .absolute()
    .inset_0()
}

pub(super) fn duration(seconds: i64) -> String {
    match seconds {
        0 => "<1s".into(),
        1..60 => format!("{seconds}s"),
        _ => stamp(seconds),
    }
}

pub(super) fn caption(n: &Node, finish: Option<i64>, state: &str) -> String {
    let Some(end) = finish.filter(|&at| at >= n.at) else {
        return state.to_owned();
    };
    let duration = duration(end.saturating_sub(n.at));
    if matches!(n.status.as_str(), "waiting" | "stopped") {
        format!("执行 {duration}")
    } else {
        format!("{state} · 执行 {duration}")
    }
}

pub(super) const SCARLET: u32 = 0xed1028;

fn cut(window: &mut Window, o: Point<Pixels>, color: Hsla, points: &[(f32, f32)]) {
    let mut path = PathBuilder::fill();
    let at = |(x, y)| o + point(px(x), px(y));
    path.move_to(at(points[0]));
    for &xy in &points[1..] {
        path.line_to(at(xy));
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

// The registration brackets close on the measured interval. Only the
// margin moves; the notches stay aligned with the ruler throughout.
pub(super) fn registration(x: f32, width: f32, axis: Axis, p: Palette) -> impl IntoElement {
    canvas(
        |_, window, cx| motion::accent("time-register", 330, window, cx),
        move |b, t, w, _| {
            let y = axis.height * 0.5;
            let h = axis.bar * 0.5 + 3.;
            let margin = 4. + 38. * (1. - t).powi(3);
            let rail = axis.width;
            let start = (x - margin).max(0.);
            let end = (x + width + margin).min(rail);
            let at = |u, v| b.origin + point(px(u), px(v));
            for (u, sign) in [(start, 1.), (end, -1.)] {
                for side in [-1., 1.] {
                    let length = ((end - start) * 0.38).min(14.) * sign;
                    cut(
                        w,
                        at(u, y + side * h),
                        p.accent_fill,
                        &[
                            (0., 0.),
                            (length, 0.),
                            (length * 0.6, -side * 2.),
                            (sign * 2., -side * 2.),
                            (0., -side * 10.),
                        ],
                    );
                }
            }
            // A hard pointer from the cast edge and a return cut at the far edge.
            for (u, sign) in [(0., 1.), (rail, -1.)] {
                for (d, color) in [(0., p.panel), (4., p.ok)] {
                    let a = (16. - d + 14. * (1. - t).powi(2)) * sign;
                    cut(
                        w,
                        at(u, y),
                        color,
                        &[(0., -16. + d), (a, 0.), (0., 16. - d), (a * 0.24, 0.)],
                    );
                }
            }
        },
    )
    .absolute()
    .inset_0()
}

pub(super) fn blade(hot: bool, alternate: bool, p: Palette) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
            let lean = (h * 0.32).min(w * 0.13);
            let rise = if alternate { 0.075 * h } else { 0.035 * h };
            let red = rgb(SCARLET).into();
            let mut layer = |y: f32, d: f32, color| {
                cut(
                    window,
                    b.origin,
                    color,
                    &[
                        (lean, rise + y + d),
                        (w - d, y + d),
                        (w - lean * 0.68 - d, h * 0.51 + y),
                        (w - lean * 0.25 - d, h * 0.43 + y),
                        (w - lean * 1.18 - d, h - rise - d + y),
                        (0., h - d + y),
                    ],
                );
            };
            layer(0., 0., p.panel);
            layer(-2., 2., if hot { red } else { p.ink });
            layer(-2., 4., if hot { p.ink } else { p.panel });
        },
    )
    .absolute()
    .inset_0()
}

pub(super) fn number(index: usize, hot: bool, p: Palette) -> Div {
    let size = if index >= 100 { 21. } else { 29. };
    let text = format!("{index:02}");
    let digits = |color| {
        label(text.clone(), size, color)
            .font_family("Avenir Next Condensed")
            .italic()
            .font_weight(FontWeight::BLACK)
            .whitespace_nowrap()
    };
    div()
        .relative()
        .flex_none()
        .px_1()
        .child(ink::ticket(
            if hot { p.accent_fill } else { p.panel },
            if hot { p.panel } else { p.ok },
        ))
        .child(digits(p.ink).pb_1())
}

fn ticket(text: String, tone: Hsla, hot: bool, p: Palette) -> Div {
    row()
        .relative()
        .px(px(15.))
        .pt(px(4.))
        .pb(px(7.))
        .min_w_0()
        .child(
            canvas(
                |_, _, _| (),
                move |b, _, w, _| {
                    let (x, y) = (f32::from(b.size.width), f32::from(b.size.height));
                    let notch = (y * 0.43).min(x * 0.20);
                    cut(
                        w,
                        b.origin,
                        if hot { p.accent_fill } else { tone },
                        &[(notch, 6.), (x, 1.), (x - notch * 0.85, y), (3., y - 1.)],
                    );
                    cut(
                        w,
                        b.origin,
                        if hot { p.selected } else { p.panel },
                        &[
                            (notch * 0.7, 3.),
                            (x - 2., 0.),
                            (x - notch, y - 6.),
                            (0., y - 2.),
                        ],
                    );
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            label(text, BODY, p.ink)
                .font_weight(FontWeight::BLACK)
                .italic()
                .min_w_0()
                .truncate(),
        )
}

#[derive(Clone, Copy)]
pub(super) enum Mark {
    Failure,
    Complete,
    Pause,
    Action,
}

impl Mark {
    pub fn of(status: &str) -> Self {
        match status {
            "error" | "failed" | "interrupted" | "timeout" => Self::Failure,
            "done" => Self::Complete,
            "running" | "thinking" | "replying" | "tool" => Self::Action,
            _ => Self::Pause,
        }
    }

    pub fn color(self) -> Hsla {
        rgb(match self {
            Self::Failure => SCARLET,
            Self::Complete => 0x16efc2,
            Self::Pause => 0xffcb24,
            Self::Action => 0x40eaff,
        })
        .into()
    }
}

// The post is fixed at the true tick. Its crest leans inward at the viewport
// edges, leaving the full silhouette visible even at the last second.
pub(super) struct EventMark {
    pub mark: Mark,
    pub icon: &'static str,
    pub hot: bool,
    pub arrival: f32,
    pub order: usize,
    pub has_wait: bool,
    pub clipped: bool,
    pub key: SharedString,
}

impl EventMark {
    // Stagger the opening group. Later rows reuse the live stream's arrival
    // clock, so a long history never schedules a cascade down the entire list.
    fn impact(&self, window: &mut Window, cx: &App) -> f32 {
        let mut t = self.arrival;
        if self.order < 8 {
            let delay = self.order as u64 * 54;
            let total = delay + 320;
            let phase = motion::accent(self.key.clone(), total, window, cx);
            t = t.min(((phase * total as f32 - delay as f32) / 320.).clamp(0., 1.));
        }
        if self.hot {
            let id = SharedString::from(format!("focus-{}", self.key));
            t = t.min(motion::accent(id, 360, window, cx));
        }
        t
    }

    pub fn paint(
        self,
        mut track: Div,
        axis: Axis,
        x: f32,
        width: f32,
        text: String,
        p: Palette,
    ) -> Div {
        let color = self.mark.color();
        let hot = self.hot;
        let scale = axis.text_scale;
        let inside = width >= 202. * scale;
        let mut left = x;
        let mut right = x + width;
        if self.clipped && width < 3. {
            // Even a zero-width intersection can be a long run touching the
            // viewport. Keep the measured sliver and point out of frame.
            let earlier = x == 0.;
            let arrow = (22. * scale).min(axis.width);
            if width > 0. {
                track = track.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .w(px(width))
                        .top(px((axis.height - axis.bar) * 0.5))
                        .h(px(axis.bar))
                        .bg(p.panel),
                );
            }
            track = track.child(
                row()
                    .absolute()
                    .w(px(arrow))
                    .h(px(arrow))
                    .top(px((axis.height - arrow) * 0.5))
                    .when(earlier, |s| s.left_0())
                    .when(!earlier, |s| s.right_0())
                    .child(glyph(
                        if earlier { "arrow-left" } else { "arrow-right" },
                        arrow,
                        p.panel,
                    )),
            );
            if earlier {
                right = arrow;
            } else {
                left = axis.width - arrow;
            }
        } else if width < 3. {
            let size = (if hot { 45_f32 } else { 41. })
                .min(if self.has_wait || axis.width < 360. * scale {
                    axis.bar
                } else {
                    axis.height * 0.74
                })
                .min(axis.width * 0.38);
            left = (x - size * 0.5).clamp(0., (axis.width - size).max(0.));
            right = left + size;
            // A fine post extends past the badge at the precise timestamp.
            track = track
                .child(
                    div()
                        .absolute()
                        .left(px((x - 1.5).clamp(0., (axis.width - 3.).max(0.))))
                        .top(px((axis.height - size - 8.) / 2.))
                        .w(px(3.))
                        .h(px(size + 8.))
                        .bg(if hot { rgb(SCARLET).into() } else { p.panel }),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px((axis.height - size) / 2.))
                        .size(px(size))
                        .child(self.pin(p)),
                );
        } else {
            track = track.child(
                row()
                    .absolute()
                    .left(px(x))
                    .top(px((axis.height - axis.bar) * 0.5))
                    .h(px(axis.bar))
                    .w(px(width))
                    .child(interval(color, self, p))
                    .when(inside, |s| {
                        s.child(
                            // Keep the animated highlight and status color off the text.
                            label(text.clone(), BODY, p.ink)
                                .font_weight(FontWeight::BLACK)
                                .italic()
                                .ml(px(axis.bar * 0.55 + 20.))
                                .mr(px(axis.bar * 0.52))
                                .mb(px(3.))
                                .px_1()
                                .bg(if hot { p.selected } else { p.panel })
                                .min_w_0()
                                .truncate(),
                        )
                    }),
            );
        }
        if !inside {
            let after = axis.width - right >= left;
            let space = left.max(axis.width - right);
            // At narrow zoom levels put the caption above the interval rather
            // than covering its start or end. The lower strip belongs to waits.
            if space < 156. * scale {
                // Keep the duration suffix visible on narrow split views.
                track = track.child(
                    label(text, 11., p.panel)
                        .bg(p.ink)
                        .font_weight(FontWeight::BLACK)
                        .absolute()
                        .top_0()
                        .left(px((axis.width * 0.5 - 68. * scale).max(0.)))
                        .w(px(axis.width.min(136. * scale)))
                        .text_center()
                        .truncate()
                        .text_ellipsis_middle(),
                );
            } else {
                track = track.child(
                    ticket(text, color, hot, p)
                        .absolute()
                        .top(px((axis.height - 28. * scale) * 0.5))
                        .max_w(px(space))
                        .when(after, |s| s.left(px(right)))
                        .when(!after, |s| s.right(px(axis.width - left))),
                );
            }
        }
        track
    }

    fn pin(self, p: Palette) -> Div {
        let Self {
            mark, icon, hot, ..
        } = self;
        let color = mark.color();
        row()
            .relative()
            .size_full()
            .justify_center()
            .child(
                canvas(
                    move |_, window, cx| self.impact(window, cx),
                    move |b, t, window, _| {
                        let impact = (t * std::f32::consts::PI).sin().max(0.);
                        if impact > 0.01 {
                            for i in 0..8 {
                                let angle = i as f32 * std::f32::consts::FRAC_PI_4 + 0.3;
                                let (sin, cos) = angle.sin_cos();
                                let ray = |r: f32, width: f32| {
                                    (cos * r - sin * width, sin * r + cos * width)
                                };
                                cut(
                                    window,
                                    b.center(),
                                    p.panel,
                                    &[
                                        ray(21., 0.),
                                        ray(27., 3. * impact),
                                        ray(24. + 22. * impact, 0.),
                                        ray(27., -2. * impact),
                                    ],
                                );
                            }
                        }
                        let radius = f32::from(b.size.width) * (0.46 + 0.08 * impact);
                        let (count, ratio, phase) = match mark {
                            Mark::Failure => (11, 0.62, -0.17),
                            Mark::Complete => (6, 0.84, 0.13),
                            Mark::Pause => (4, 0.69, -0.03),
                            Mark::Action => (8, 0.67, 0.24),
                        };
                        let mut path = Vec::with_capacity(count * 2);
                        let mut burst = |scale: f32, dx, dy, fill| {
                            path.clear();
                            for i in 0..count * 2 {
                                let r = radius * scale * if i % 2 == 0 { 1. } else { ratio };
                                let angle = phase
                                    + impact * 0.22
                                    + std::f32::consts::PI * i as f32 / count as f32;
                                let (sin, cos) = angle.sin_cos();
                                path.push((r * cos, r * sin));
                            }
                            cut(window, b.center() + point(px(dx), px(dy)), fill, &path);
                        };
                        burst(
                            1.05,
                            2.,
                            3.,
                            if hot { rgb(SCARLET).into() } else { p.panel },
                        );
                        burst(1.04, 0., 0., p.panel);
                        burst(0.87, 0., 0., color);
                        if matches!(mark, Mark::Failure) {
                            burst(0.72, 0., 0., p.selected);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(glyph(
                icon,
                19.,
                if matches!(mark, Mark::Failure) {
                    p.ink
                } else {
                    p.panel
                },
            ))
    }
}

fn interval(tone: Hsla, event: EventMark, p: Palette) -> impl IntoElement {
    let hot = event.hot;
    canvas(
        move |_, window, cx| event.impact(window, cx),
        move |b, t, window, _| {
            let w = f32::from(b.size.width);
            let h = f32::from(b.size.height);
            let skew = (h * 0.52).min(w * 0.25);
            let mut slash = |d: f32, bottom: f32, color| {
                let edge = d.min(w * 0.14);
                cut(
                    window,
                    b.origin,
                    color,
                    &[
                        (skew + edge, d),
                        (w - edge, d),
                        (w - skew - edge, h - bottom),
                        (edge, h - bottom),
                    ],
                );
            };
            slash(0., 0., p.panel);
            slash(2., 5., if hot { rgb(SCARLET).into() } else { tone });
            if w > 60. {
                if t < 1. {
                    let x = 3. + (w - skew - 21.) * t;
                    cut(
                        window,
                        b.origin,
                        p.ink.opacity(0.65),
                        &[
                            (x + skew, 2.),
                            (x + skew + 15., 2.),
                            (x + 15., h - 5.),
                            (x, h - 5.),
                        ],
                    );
                }
                for offset in [6., 13.] {
                    cut(
                        window,
                        b.origin,
                        p.panel,
                        &[
                            (offset + skew, 2.),
                            (offset + skew + 4., 2.),
                            (offset + 4., h - 5.),
                            (offset, h - 5.),
                        ],
                    );
                }
            }
        },
    )
    .absolute()
    .inset_0()
}
