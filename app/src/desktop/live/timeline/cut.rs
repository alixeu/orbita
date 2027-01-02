//! A frozen cast member and the real clock frame this section of the run.
use super::*;
use crate::avatars::{KURISU, OKABE};
use gpui::base::A11yDisabledExt;
use ink::{BLACK, PAPER, polygon, screen, star};

const RED: u32 = 0xed1028;

pub(super) fn paper(left: f32) -> Div {
    ink::print(move |w, o, x, y| {
        let at = |u, v| o + point(px(u), px(v));
        // The data field stays light, even under the tips of the lightning bolt.
        let corner = at(x, y);
        let side = (x - left).min(y * 1.45);
        let bolt = |w: &mut Window, ink: u32, offset: f32| {
            polygon(
                w,
                at(x + offset, y),
                rgb(ink).into(),
                &[
                    (0., -y * 0.94),
                    (-side * 0.33, -y * 0.35),
                    (-side * 0.23, -y * 0.41),
                    (-side * 0.72, 0.),
                    (0., 0.),
                ],
            );
        };
        bolt(w, 0xeee5d6, 0.);
        bolt(w, 0xf9eedc, 38.);
        screen(w, corner, -side * 0.93, -y, rgb(BLACK).opacity(0.10).into());
        let center = at(x - 0.08 * side, y - 0.12 * side);
        for (r, color) in [(0.21, 0xe3d8c9), (0.194, PAPER), (0.14, 0xeadacc)] {
            star(w, center, side * r, -1.86, color);
        }
        polygon(
            w,
            o,
            rgb(RED).into(),
            &[(0., 0.), (left, 0.), (left, y), (0., y)],
        );
        screen(w, at(left, y), -left, -y, rgb(BLACK).opacity(0.75).into());
        polygon(
            w,
            o,
            rgb(BLACK).into(),
            &[
                (0., y),
                (left * 0.81, y * 0.48),
                (left * 0.64, y * 0.72),
                (left, y * 0.5),
                (left, y),
            ],
        );
        polygon(
            w,
            o,
            rgb(PAPER).into(),
            &[
                (0., y),
                (left * 0.76, y * 0.59),
                (left * 0.55, y * 0.8),
                (left, y * 0.61),
                (left * 0.45, y * 0.91),
                (left * 0.62, y * 0.73),
            ],
        );
    })
    .bg(rgb(PAPER))
}

// Eye centres in the existing square bust illustrations. Both crops use
// the frozen recording's face, including while the live role is edited.
fn eyes(face: usize) -> (f32, f32) {
    match face {
        OKABE => (0.633, 0.288),
        KURISU => (0.552, 0.415),
        244 => (0.58, 0.255),
        46 => (0.54, 0.35),
        150 => (0.415, 0.265),
        151 => (0.415, 0.312),
        247 => (0.50, 0.36),
        113 => (0.58, 0.23),
        _ => (0.5, 0.5),
    }
}

pub(super) fn strip(face: usize, width: f32, height: f32, hot: bool, p: Palette) -> Div {
    let edge = if hot { p.ink } else { p.panel };
    let keyline = if hot { p.accent_fill } else { p.ok };
    let panel = row()
        .relative()
        .overflow_hidden()
        .flex_none()
        .justify_center()
        .w(px(width))
        .h(px(height))
        .bg(if hot { p.accent_fill } else { p.ink });
    let panel = if let Some(bust) = crate::avatars::cast_bust(face) {
        let (u, v) = eyes(face);
        let size = (width * 1.75).max(height * 1.48);
        panel.child(
            img(bust)
                .absolute()
                .size(px(size))
                .left(px(width * 0.5 - size * u))
                .top(px(height * 0.43 - size * v)),
        )
    } else {
        panel.child(avatar(face, (width - 8.).min(height - 6.)))
    };
    panel.child(ink::print(move |w, o, x, y| {
        let lean = (x * 0.19).min(18.);
        polygon(w, o, edge, &[(0., 0.), (lean, 0.), (0., y)]);
        polygon(w, o, edge, &[(x, 0.), (x, y), (x - lean, y)]);
        polygon(w, o, keyline, &[(x, 0.), (x - lean + 4., y), (x - lean, y)]);
    }))
}

#[derive(gpui::IntoElement)]
struct CloseUp {
    face: usize,
    width: f32,
    height: f32,
    key: SharedString,
    step: usize,
}

impl RenderOnce for CloseUp {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = motion::accent(self.key, 370, window, cx);
        let slide = (1. - t).powi(3);
        let width = self.width;
        let h = self.height;
        let art = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(RED))
            .child(ink::print(move |w, o, x, y| {
                screen(w, o, x, y, rgb(BLACK).opacity(0.62).into());
                for (r, c) in [(1.6, BLACK), (1.34, PAPER), (1.13, BLACK), (0.7, RED)] {
                    star(w, o + point(px(x * 0.7), px(y * 0.55)), y * r, -1.16, c);
                }
            }));
        let art = match crate::avatars::cast_bust(self.face) {
            Some(bust) => {
                let (u, v) = eyes(self.face);
                let zoom = if self.face == OKABE { 1.38 } else { 1.21 };
                let size = (width * zoom).max(h * 2.0);
                art.child(
                    img(bust)
                        .size(px(size))
                        .absolute()
                        .left(px(width * (0.55 + slide * 0.38) - size * u))
                        .top(px(h * 0.51 - size * v)),
                )
            }
            None => {
                let side = (width * 0.46).min(h - 8.);
                art.child(
                    row()
                        .absolute()
                        .right(px(width * (0.09 - slide * 0.5)))
                        .h_full()
                        .gap_1()
                        .when(width > side + 158. && self.step < 1000, |s| {
                            s.child(
                                col()
                                    .relative()
                                    .px_3()
                                    .child(ink::ticket(rgb(BLACK).into(), rgb(PAPER).into()))
                                    .child(
                                        label("STEP", 12., rgb(0x62efda).into())
                                            .font_weight(FontWeight::BLACK),
                                    )
                                    .child(
                                        label(format!("{:02}", self.step), 28., rgb(PAPER).into())
                                            .italic()
                                            .font_weight(FontWeight::BLACK),
                                    ),
                            )
                        })
                        .child(
                            row()
                                .relative()
                                .w(px(side + 8.))
                                .h(px(side + 8.))
                                .justify_center()
                                .child(ink::ticket(rgb(PAPER).into(), rgb(BLACK).into()))
                                .child(avatar(self.face, side)),
                        ),
                )
            }
        };
        art.child(ink::print(move |w, o, x, y| {
            let left = (x * 0.26).min(y * 1.2);
            for (d, c) in [(14., BLACK), (9., PAPER), (1., BLACK)] {
                polygon(
                    w,
                    o,
                    rgb(c).into(),
                    &[(0., 0.), (left + d, 0.), (d, y), (0., y)],
                );
            }
            if crate::avatars::CAST.contains(&self.face) {
                for (i, c) in [BLACK, PAPER, RED, BLACK].into_iter().enumerate() {
                    let v = (0.19 + i as f32 * 0.18) * y;
                    let s = x * (0.14 + slide * 0.4 + 0.042 * i as f32);
                    polygon(
                        w,
                        o,
                        rgb(c).into(),
                        &[(x, v - y * 0.09), (x - s, v + y * 0.09), (x, v)],
                    );
                }
            }
            let pos = o + point(px(left * 0.58), px(y * 0.44));
            for (r, c) in [(0.43, BLACK), (0.36, PAPER), (0.26, RED)] {
                star(w, pos, y * r, -1.74 + 0.35 * slide, c);
            }
        }))
    }
}

fn clock(width: f32, h: f32, at: &str, mode: &str, p: Palette) -> Div {
    let size = (width * 1.29 / at.len() as f32).min(h * 0.75);
    let digits = |color| {
        div()
            .line_height(px(size))
            .text_size(px(size))
            .font_family("Avenir Next Condensed")
            .font_weight(FontWeight::BLACK)
            .italic()
            .text_color(color)
            .whitespace_nowrap()
            .child(at.to_owned())
    };
    col()
        .relative()
        .flex_none()
        .justify_center()
        .items_start()
        .w(px(width))
        .h_full()
        .pl_3()
        .child(ink::print(|w, o, x, y| {
            polygon(
                w,
                o,
                rgb(RED).into(),
                &[
                    (0., 0.),
                    (x, 0.),
                    (x * 0.85, y * 0.59),
                    (x * 0.91, y * 0.52),
                    (x * 0.78, y),
                    (0., y),
                ],
            );
            screen(w, o, x, y, rgb(BLACK).opacity(0.66).into());
            polygon(
                w,
                o,
                rgb(PAPER).into(),
                &[(x * 0.84, y), (x, y * 0.34), (x * 0.89, y)],
            );
        }))
        .child(
            row()
                .relative()
                .px_2()
                .child(ink::ticket(p.panel, p.ink))
                .child(
                    label(mode.to_owned(), 11., p.ok)
                        .font_weight(FontWeight::BLACK)
                        .pb_1(),
                ),
        )
        .child(
            div()
                .relative()
                .child(digits(p.panel).absolute().left(px(4.)).top(px(3.)))
                .child(digits(p.ink)),
        )
}

pub(super) struct Feature<'a> {
    pub selected_row: Option<usize>,
    pub rows: &'a [usize],
    pub nodes: &'a [Node],
    pub facts: &'a Records,
    pub height: f32,
}

impl Desktop {
    pub(super) fn time_banner(
        &self,
        axis: Axis,
        history: &History,
        feature: Feature<'_>,
        cx: &Context<Self>,
    ) -> Div {
        let Feature {
            selected_row,
            rows,
            nodes,
            facts,
            height,
        } = feature;
        let p = self.palette;
        // The time view is only mounted with non-empty execution lanes.
        let k = selected_row
            .or_else(|| rows.iter().rposition(|&i| working(&nodes[i])))
            .unwrap_or(rows.len() - 1);
        let i = rows[k];
        let n = &nodes[i];
        let (state, _, color) = status(&n.status, p);
        let title = self.execution_title(n, &facts.ids[i]);
        let width = axis.width + axis.left + 12.;
        let logo = if width >= 570. {
            (width * 0.235).min(height * 2.72)
        } else {
            0.
        };
        let review = self.model.run.as_ref().unwrap().terminal
            && rows.len() > 1
            && self.live.inspect.is_none();
        let controls = if review { 328. } else { 258. };
        let face_width = (width * 0.45).min((width - logo - controls * axis.text_scale).max(0.));
        let face = self.model.recording_face(&n.role);
        let at = stamp(n.at.saturating_sub(history.first));
        let total = stamp(history.last.saturating_sub(history.first));
        let mode = if n.status == "queued" {
            "入队"
        } else if let Some(r) = &self.live.replay {
            if r.playing {
                "回放 · 起点"
            } else {
                "暂停 · 起点"
            }
        } else {
            "开始"
        };
        let span = axis.end - axis.start;
        let limit = history
            .last
            .saturating_sub(history.first)
            .saturating_sub(span)
            .max(0);
        let offset = |j: usize| {
            nodes[rows[j]]
                .at
                .saturating_sub(history.first)
                .saturating_sub(span / 2)
                .clamp(0, limit) as f64
        };
        let step = |back: bool| {
            let next = if back {
                k.checked_sub(1)
            } else {
                (k + 1 < rows.len()).then_some(k + 1)
            };
            let (id, icon, label) = if back {
                ("time-prev", "chevron-left", "上一步")
            } else {
                ("time-next", "chevron-right", "下一步")
            };
            let target = next.map(|j| (j, nodes[rows[j]].id.clone(), offset(j)));
            live_icon(id, icon, label, p)
                .bg(p.control)
                .when(target.is_none(), |s| s.opacity(0.4))
                .when_some(target, |s, (j, id, time)| {
                    s.on_click(cx.listener(move |d, _, w, c| {
                        d.live.select_evidence(id.clone());
                        d.live.timeline_scroll.scroll_to_item(j + 1);
                        d.live.time_offset = time;
                        d.remember_live_location(w, c);
                        c.notify();
                    }))
                })
                .a11y_disabled(next.is_none())
        };
        row()
            .relative()
            .bg(p.panel)
            .flex_none()
            .w_full()
            .h(px(height))
            .overflow_hidden()
            .when(logo > 0., |s| s.child(clock(logo, height, &at, mode, p)))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .gap_1()
                    .child(
                        row()
                            .min_w_0()
                            .gap_2()
                            .child(
                                row()
                                    .relative()
                                    .min_w_0()
                                    .px_3()
                                    .child(ink::ticket(p.ink, p.accent_fill))
                                    .child(
                                        label(title, if height > 90. { 22. } else { 17. }, p.panel)
                                            .font_weight(FontWeight::BLACK)
                                            .italic()
                                            .pb_1()
                                            .min_w_0()
                                            .truncate(),
                                    ),
                            )
                            .child(
                                label(state, BODY, color)
                                    .font_weight(FontWeight::BOLD)
                                    .flex_none(),
                            ),
                    )
                    .child(
                        row()
                            .min_w_0()
                            .gap_1()
                            .child(step(true))
                            .child(
                                label(format!("{:02} / {:02}", k + 1, rows.len()), BODY, p.ink)
                                    .font_weight(FontWeight::BOLD)
                                    .flex_none(),
                            )
                            .child(step(false))
                            .when(review, |s| {
                                let first = nodes[rows[0]].id.clone();
                                let first_offset = offset(0);
                                let action = match &self.live.replay {
                                    Some(r) if r.playing => "暂停",
                                    Some(_) => "继续",
                                    None => "回放",
                                };
                                s.child(
                                    button("time-replay", action, p, true)
                                        .px_2()
                                        .ml_1()
                                        .flex_none()
                                        .tooltip(tooltip(
                                            "按执行顺序回看各步，不会重新运行任务".into(),
                                        ))
                                        .on_click(cx.listener(move |d, _, _, cx| {
                                            if let Some(r) = &mut d.live.replay {
                                                r.playing = !r.playing;
                                            } else {
                                                d.live.timeline_scroll.scroll_to_item(1);
                                                d.live.time_offset = first_offset;
                                                d.live.replay = Some(Replay {
                                                    id: first.clone(),
                                                    playing: true,
                                                });
                                            }
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                label(
                                    if logo > 0. {
                                        format!("全程 {total}")
                                    } else {
                                        format!("{at} / {total}")
                                    },
                                    CAPTION,
                                    p.ok,
                                )
                                .font_weight(FontWeight::BOLD)
                                .ml_1()
                                .min_w_0()
                                .truncate()
                                .id("time-start")
                                .tooltip(tooltip(
                                    if logo > 0. {
                                        "全程时长"
                                    } else if n.status == "queued" {
                                        "本步入队时间 / 全程时长"
                                    } else {
                                        "本步开始时间 / 全程时长"
                                    }
                                    .into(),
                                )),
                            ),
                    ),
            )
            .when(
                review && self.live.replay.as_ref().is_some_and(|r| r.playing),
                |s| {
                    let next = rows
                        .get(k + 1)
                        .map(|&i| (nodes[i].id.clone(), offset(k + 1)));
                    s.child(advance(cx.entity().downgrade(), n.id.clone(), k, next))
                },
            )
            .when(face_width > 110., |s| {
                s.child(div().w(px(face_width)).h_full().flex_none().child(CloseUp {
                    face,
                    width: face_width,
                    height,
                    key: SharedString::from(format!("time-cast-{}", n.id)),
                    step: k + 1,
                }))
            })
    }
}

// The scheduled step lives exactly as long as its playhead. Pausing, opening
// evidence or navigating away drops the element and cancels the pending tick.
fn advance(
    desktop: WeakEntity<Desktop>,
    id: String,
    k: usize,
    next: Option<(String, f64)>,
) -> impl IntoElement {
    canvas(
        move |_, window, cx| {
            let key = SharedString::from(format!("replay-{id}"));
            window.with_global_id(key.into(), |key, window| {
                window.with_element_state(key, |previous, _| {
                    let timer = previous.unwrap_or_else(|| {
                        cx.spawn(async move |cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(1650))
                                .await;
                            let _ = desktop.update(cx, |d, cx| {
                                if !d
                                    .live
                                    .replay
                                    .as_ref()
                                    .is_some_and(|r| r.playing && r.id == id)
                                {
                                    return;
                                }
                                d.live.replay = next.map(|(id, offset)| {
                                    d.live.timeline_scroll.scroll_to_item(k + 2);
                                    d.live.time_offset = offset;
                                    Replay { id, playing: true }
                                });
                                cx.notify();
                            });
                        })
                    });
                    ((), timer)
                })
            })
        },
        |_, _, _, _| (),
    )
    .absolute()
}

// Keep the needle at the recorded start, including while its paper tail
// unfurls. It sits under every interval, label and hit target.
#[derive(gpui::IntoElement)]
pub(super) struct Needle {
    pub x: f32,
    pub key: SharedString,
}

impl RenderOnce for Needle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = motion::accent(self.key, 380, window, cx);
        ink::print(move |w, o, _, y| {
            let anchor = o + point(px(self.x), px(0.));
            let travel = (1. - t).powi(3);
            let drop = y * (1. - travel);
            let flare = 1.25 + 6. * travel;
            polygon(
                w,
                anchor,
                rgb(PAPER).into(),
                &[(-3., 0.), (3., 0.), (3., drop), (-3., drop)],
            );
            polygon(
                w,
                anchor,
                rgb(RED).into(),
                &[(-flare, 0.), (flare, 0.), (1., drop), (-1., drop)],
            );
            // The two outer jaws slide in, never displacing the datum itself.
            for sign in [-1., 1.] {
                let dx = sign * (7. + 44. * travel);
                polygon(
                    w,
                    anchor,
                    rgb(BLACK).into(),
                    &[(dx, 0.), (dx + sign * 16., 0.), (dx, 15.)],
                );
                polygon(
                    w,
                    anchor,
                    rgb(0x62efda).into(),
                    &[(dx, 2.), (dx + sign * 10., 2.), (dx, 11.)],
                );
            }
            for (r, color) in [(9., BLACK), (6., RED)] {
                polygon(
                    w,
                    anchor,
                    rgb(color).into(),
                    &[(-r, 0.), (r, 0.), (0., r * 2.)],
                );
            }
        })
    }
}

// Reveal the printed rows in time order. The blade never changes a track's
// coordinates. Ordinary panning and each new clock tick leave it at rest.
#[derive(gpui::IntoElement)]
pub(super) struct Sweep {
    pub left: f32,
    pub zoom: usize,
}

impl RenderOnce for Sweep {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = motion::accent(
            ("time-range", self.zoom),
            if self.zoom == 0 { 445 } else { 290 },
            w,
            cx,
        );
        let left = self.left;
        div().absolute().inset_0().when(t < 1., |s| {
            s.child(ink::print(move |w, o, x, y| {
                let progress = t * t * (3. - 2. * t);
                let end = left + progress * (x - left + 0.22 * y + 60.);
                for (dx, color) in [
                    (0., BLACK),
                    (8., PAPER),
                    (15., RED),
                    (66., BLACK),
                    (72., PAPER),
                ] {
                    let k = end + dx;
                    if k < x + y * 0.22 {
                        polygon(
                            w,
                            o,
                            rgb(color).into(),
                            &[
                                (k, 0.),
                                (x + y * 0.22, 0.),
                                (x + y * 0.22, y),
                                (k - 0.22 * y, y),
                                (k - 0.073 * y, 0.46 * y),
                                (k - 0.134 * y, 0.56 * y),
                            ],
                        );
                    }
                }
                let center = o + point(px(end + 38. - 0.075 * y), px(y * 0.34));
                let r = (y * 0.14).min(72.);
                for (ratio, color) in [(1., BLACK), (0.89, PAPER), (0.73, BLACK), (0.51, RED)] {
                    star(w, center, r * ratio, -1.92 + t * 0.8, color);
                }
            }))
        })
    }
}
