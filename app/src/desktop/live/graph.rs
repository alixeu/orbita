use super::*;

fn fit_line(
    text: &str,
    available: f32,
    preferred: f32,
    minimum: f32,
    measure: impl Fn(&str, f32) -> f32,
) -> (String, f32) {
    let line = text.lines().next().unwrap_or_default();
    let width = measure(line, preferred);
    if width <= available && line == text {
        return (line.to_owned(), preferred);
    }
    let size = (preferred * available / width.max(1.)).clamp(minimum, preferred);
    if line == text && measure(line, size) <= available {
        return (line.to_owned(), size);
    }
    let mut ends: Vec<_> = line.char_indices().map(|(i, _)| i).collect();
    ends.push(line.len());
    let prefix = |n: usize| format!("{}…", line[..n].trim_end());
    let count = ends.partition_point(|&n| measure(&prefix(n), size) <= available);
    if count == 0 {
        (String::new(), size)
    } else {
        (prefix(ends[count - 1]), size)
    }
}

// The angled frame and portrait share the same local bounds as the
// accessible button. Its midpoints are the wire ports.
fn print_frame(p: Palette, lead: bool, active: bool, triggered: bool, tone: Hsla) -> Div {
    ink::print(move |window, o, w, h| {
        let slope = (h * 0.23).min(w * 0.10);
        let unit = (h / 105.).clamp(0.3, 2.5);
        let red = rgb(0xed1028).into();
        let mut layer = |d: f32, dy: f32, color| {
            let d = d * unit;
            let bottom = h - d + dy * unit;
            let top = d + dy * unit;
            ink::polygon(
                window,
                o,
                color,
                &[
                    (slope + d, top + h * 0.065),
                    (w * 0.64, top + h * 0.025),
                    (w * 0.59, top + h * 0.067),
                    (w - d, top),
                    (w - slope * 0.7 - d, h * 0.50),
                    (w - d - slope * 0.23, h * 0.43),
                    (w - slope - d, bottom - h * 0.045),
                    (w * 0.35, bottom - h * 0.02),
                    (w * 0.41, bottom - h * 0.065),
                    (d, bottom),
                    (d + slope * 0.60, h * 0.46),
                    (d + slope * 0.16, h * 0.53),
                ],
            );
        };
        layer(0., 0., if lead { red } else { p.panel });
        layer(2., -1., if active { p.ok } else { p.ink });
        layer(5., -1., p.panel);
        let edge = if lead { red } else { tone };
        ink::polygon(
            window,
            o,
            edge,
            &[
                (slope * 1.22, h * 0.13),
                (w * 0.40, h * 0.09),
                (w * 0.24, h * 0.91),
                (slope * 0.45, h * 0.94),
            ],
        );
        if lead {
            ink::screen(
                window,
                o + point(px(slope * 1.4), px(h * 0.15)),
                w * 0.28,
                h * 0.6,
                p.panel.opacity(0.60),
            );
        }
        if triggered {
            for step in 0..5 {
                let x = w * 0.48 + step as f32 * w * 0.05;
                ink::polygon(
                    window,
                    o,
                    p.accent,
                    &[
                        (x, h * 0.90),
                        (x + 6. * unit, h * 0.86),
                        (x + 10. * unit, h * 0.86),
                        (x + 4. * unit, h * 0.90),
                    ],
                );
            }
        }
    })
}

#[derive(gpui::IntoElement)]
struct CastPortrait {
    face: usize,
    side: f32,
    animate: bool,
    key: SharedString,
    p: Palette,
}

impl RenderOnce for CastPortrait {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            face,
            side,
            animate,
            key,
            p,
        } = self;
        let t = if animate {
            motion::accent(key, 320, window, cx)
        } else {
            1.
        };
        let slide = side * 0.17 * (1. - t).powi(3);
        let art = div().absolute().left(px(-slide)).bottom_0().size(px(side));
        if let Some(bust) = crate::avatars::cast_bust(face) {
            let shadow = crate::avatars::cast_shadow(face).expect("cast bust has a shadow");
            art.child(
                img(shadow)
                    .absolute()
                    .left(px(side * 0.055))
                    .top(px(side * 0.015))
                    .size_full(),
            )
            .child(img(bust).absolute().inset_0().size_full())
        } else {
            art.flex()
                .justify_center()
                .items_center()
                .child(ink::print(move |w, o, x, y| {
                    ink::star(
                        w,
                        o + point(px(x * 0.47), px(y * 0.48)),
                        y * 0.52,
                        -0.7,
                        ink::BLACK,
                    );
                    ink::star(
                        w,
                        o + point(px(x * 0.47), px(y * 0.48)),
                        y * 0.45,
                        -0.7,
                        ink::PAPER,
                    );
                }))
                .child(
                    div()
                        .p(px(side * 0.025))
                        .bg(p.ink)
                        .child(avatar(face, side * 0.55)),
                )
        }
    }
}

pub(super) fn detail_pass(face: usize, title: String, state: &'static str, p: Palette) -> Div {
    row()
        .relative()
        .flex_none()
        .h(px(84.))
        .w_full()
        .child(print_frame(p, true, false, false, p.ok))
        .child(
            div()
                .relative()
                .size(px(84.))
                .flex_none()
                .child(super::super::board::portrait(face, 84.)),
        )
        .child(
            col()
                .min_w_0()
                .flex_1()
                .pr_4()
                .child(
                    label(title, 16., p.ink)
                        .italic()
                        .font_weight(FontWeight::BLACK)
                        .truncate(),
                )
                .child(label(state, 12., p.ok).truncate()),
        )
}

fn positioned(rect: Rect) -> Div {
    div()
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(rect.w))
        .h(px(rect.h))
}
impl Live {
    pub(super) fn reset(&mut self) {
        self.pan = (0., 0.);
        self.zoom = 0.;
        self.center_inspected = false;
        self.hover = None;
        self.drag = None;
        self.hook_menu = None;
    }
    fn show_hooks(&mut self, owner: &str) {
        if self.hook_menu.as_deref() != Some(owner) {
            self.hook_index = 0;
            self.hook_scroll.scroll_to_item(0);
            self.hook_menu = Some(owner.to_owned());
        }
    }
    fn effective_zoom(&self) -> f32 {
        if self.zoom == 0. {
            self.fit
        } else {
            self.zoom.max(self.fit.min(1.))
        }
    }
    pub(super) fn zoom_by(&mut self, factor: f32, anchor: Option<Point<Pixels>>) {
        let bounds = self.port.get();
        let old = self.effective_zoom().max(0.0001);
        let new = (old * factor).clamp(self.fit.min(1.), 2.5);
        let center = bounds.center();
        let offset = anchor.unwrap_or(center) - center;
        self.pan.0 = (self.pan.0 - f32::from(offset.x)) * new / old + f32::from(offset.x);
        self.pan.1 = (self.pan.1 - f32::from(offset.y)) * new / old + f32::from(offset.y);
        self.zoom = new;
        if self.fit <= 1. && new == self.fit {
            self.reset()
        }
    }
    fn transform(
        &mut self,
        width: f32,
        height: f32,
        (w, h): (f32, f32),
        focus: Option<Rect>,
    ) -> (f32, (f32, f32)) {
        self.fit = ((w - 10.) / width)
            .min((h - 10.) / height)
            .clamp(0.0001, 1.25);
        if focus.is_some() && self.zoom == 0. {
            self.zoom = 1.18_f32.max(self.fit)
        }
        let z = self.effective_zoom();
        // Keep the inspected node centered in the visible area, even when
        // its lane moves or the viewport becomes wider than the graph.
        if let Some(rect) = focus {
            self.pan = (-rect.cx() * z, -rect.cy() * z);
            return (
                z,
                (
                    w / 2. - (rect.cx() + width / 2.) * z,
                    h / 2. - (rect.cy() + height / 2.) * z,
                ),
            );
        }
        let offset_x = (w - width * z) / 2.;
        let offset_y = (h - height * z) / 2.;
        let limit_x = (-offset_x).max(0.);
        let limit_y = (-offset_y).max(0.);
        self.pan.0 = self.pan.0.clamp(-limit_x, limit_x);
        self.pan.1 = self.pan.1.clamp(-limit_y, limit_y);
        (z, (offset_x + self.pan.0, offset_y + self.pan.1))
    }
    fn focus_branch(&mut self, rect: Rect) {
        self.center_inspected = false;
        self.zoom = 1.18_f32.max(self.fit);
        self.pan = (
            -rect.cx() * self.zoom,
            -rect.cy() * self.zoom + (rect.h * self.zoom * 0.5 + 7.).max(72.)
                - f32::from(self.port.get().size.height) / 2.,
        );
    }
    fn pan_by(&mut self, delta: Point<Pixels>) {
        if delta.x != px(0.) || delta.y != px(0.) {
            self.center_inspected = false;
            self.pan.0 += f32::from(delta.x);
            self.pan.1 += f32::from(delta.y);
        }
    }
}

impl Desktop {
    // A before_agent trigger can precede Pi startup. Inspect the receipt
    // here and let its source/child links open actual launch records.
    fn open_graph_hook(
        &mut self,
        owner: &str,
        target: &str,
        trigger: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.live.hook_menu = None;
        self.live.source = trigger.map(str::to_owned);
        self.open_execution(target.to_owned(), window, cx);
        self.live.hook_origin = Some(owner.to_owned());
    }

    pub(super) fn trace_graph(
        &mut self,
        lanes: &timeline::Lanes,
        nodes: &[Node],
        facts: &Records,
        available: (f32, f32),
        window: &Window,
        cx: &Context<Self>,
    ) -> (AnyElement, AnyElement, Option<AnyElement>) {
        let graph = &lanes.graph;
        let p = self.palette;
        let ended = self.model.run.as_ref().is_some_and(|run| run.terminal);
        let size = self.live.port.get().size;
        let (w, h) = if size.width > px(0.) && size.height > px(0.) {
            (f32::from(size.width), f32::from(size.height))
        } else {
            available
        };
        let text_scale = f32::from(window.rem_size()) / BODY;
        let projection = if p.experimental {
            graph.print_bounds(&lanes.rows)
        } else {
            (1., 1.)
        };
        let width = graph.w * projection.0;
        let height = graph.h * projection.1;
        let relative_card = |i: usize| {
            let r = graph.cards[i].scaled(projection);
            Rect {
                x: r.x - width / 2.,
                y: r.y - height / 2.,
                ..r
            }
        };
        let inspected = self
            .live
            .inspect
            .as_ref()
            .and_then(|id| nodes.iter().position(|n| &n.id == id));
        let hover = self
            .live
            .hover
            .as_ref()
            .filter(|_| self.live.inspect.is_none())
            .and_then(|id| nodes.iter().position(|n| &n.id == id));
        let owner =
            inspected.and_then(|i| lanes.execution_for(nodes, i, self.live.hook_origin.as_deref()));
        let focus = if p.experimental { owner } else { inspected }
            .filter(|_| self.live.center_inspected)
            .filter(|&i| graph.cards[i].w > 0.)
            .map(relative_card);
        let (z, origin) = self.live.transform(width, height, (w, h), focus);
        let scale = |r: Rect| {
            let r = r.scaled(projection);
            Rect {
                x: r.x * z + origin.0,
                y: r.y * z + origin.1,
                w: r.w * z,
                h: r.h * z,
            }
        };
        let mut jumps = row()
            .id("branch-focus")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap(px(3.));
        for &(i, _) in &graph.lanes {
            let rect = relative_card(i);
            jumps = jumps.child(
                row()
                    .id(("branch", i))
                    .role(Role::Button)
                    .aria_label(format!("定位分支 {}", nodes[i].title))
                    .px(px(6.))
                    .h(px(26.))
                    .rounded(px(if p.experimental { 2. } else { CONTROL_RADIUS }))
                    .when(p.experimental, |s| {
                        s.relative()
                            .tab_index(0)
                            .focus_visible(move |s| {
                                s.shadow(vec![
                                    BoxShadow::new(px(0.), px(0.), p.focus)
                                        .spread_radius(px(p.focus_width)),
                                ])
                            })
                            .child(ink::ticket(p.control.opacity(0.75), p.accent_fill))
                    })
                    .gap(px(5.))
                    .flex_none()
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .child(if p.experimental && nodes[i].kind != "agent" {
                        glyph("clock-3", 17., p.ok)
                    } else {
                        avatar(self.model.recording_face(&nodes[i].role), 17.)
                    })
                    .child(
                        label(
                            self.execution_title(&nodes[i], &facts.ids[i]),
                            CAPTION,
                            p.ink,
                        )
                        .max_w(px(74.))
                        .truncate(),
                    )
                    .on_click(cx.listener(move |d, _, _, c| {
                        d.live.focus_branch(rect);
                        d.live.hover = None;
                        c.notify()
                    })),
            );
        }
        let mut tools = row().flex_1().min_w_0().child(jumps);
        for (key, icon, title) in [
            ("-", "minus", "缩小关系图"),
            ("1", "", "恢复原始大小"),
            ("+", "plus", "放大关系图"),
            ("0", "focus", "显示完整关系图"),
        ] {
            let item = if key == "1" {
                let percent = format!("{:.0}%", z * 100.);
                button("trace-100", percent.clone(), p, false)
                    .aria_label(format!("当前缩放 {percent}，{title}（100%）"))
                    .tooltip(timeline::tooltip(title.to_owned()))
                    .w(rems(3.6))
                    .px(px(5.))
                    .border_0()
                    .text_color(p.ink)
                    .bg(transparent_black())
            } else {
                live_icon(format!("trace-{key}"), icon, title, p)
            };
            tools = tools.child(item.on_click(cx.listener(move |d, _, w, c| {
                if key == "1" {
                    d.live.zoom_by(1. / z, None);
                    c.notify()
                } else {
                    d.live_key(key, w, c);
                }
            })));
        }
        let lead = hover
            .or(owner)
            .or_else(|| {
                lanes
                    .rows
                    .iter()
                    .copied()
                    .find(|&i| !ended && timeline::working(&nodes[i]))
            })
            .or_else(|| graph.lanes.first().and_then(|&(i, _)| graph.parents[i]))
            .or_else(|| lanes.rows.first().copied());
        let path = hover
            .or(if p.experimental { owner } else { inspected })
            .map(|i| graph.path(i))
            .unwrap_or_default();
        let trail = hover.or(owner.filter(|_| p.experimental)).map(|i| {
            let mut text = String::new();
            for &j in &path {
                if let Some(parent) = graph.parents[j] {
                    text.push_str(if facts.ids[j].engine_review() {
                        " → 复核 → "
                    } else if nodes[j].role == nodes[parent].role && nodes[j].kind == "agent" {
                        " ↻ "
                    } else {
                        " → "
                    });
                }
                text.push_str(&self.execution_title(&nodes[j], &facts.ids[j]));
            }
            label(
                format!(
                    "{} · {} · {}",
                    status(&nodes[i].status, p).0,
                    compact_id(facts.id(i, &nodes[i])),
                    text
                ),
                CAPTION,
                p.muted,
            )
            .flex_1()
            .min_w_0()
            .truncate()
            .into_any_element()
        });
        let mut wires = vec![];

        let mut is_lane = vec![false; nodes.len()];
        let mut upstream = vec![false; nodes.len()];
        for &i in &path {
            upstream[i] = true;
        }
        let mut branches = vec![false; nodes.len()];
        for &parent in graph.parents.iter().flatten() {
            branches[parent] = true;
        }
        let mut bands = div().absolute().size_full();
        for &(i, band) in &graph.lanes {
            is_lane[i] = true;
            if !branches[i] {
                continue;
            }
            bands = bands.child(
                positioned(scale(band))
                    .when(!p.experimental, |s| s.rounded(px(16. * z)))
                    .bg(p.well.opacity(if p.experimental { 0.73 } else { 0.42 }))
                    .border_1()
                    .border_color(if upstream[i] {
                        p.accent.opacity(0.45)
                    } else {
                        p.line
                    }),
            );
        }
        if window.last_input_was_keyboard()
            && self.live.inspect.is_none()
            && let Some(&i) = lanes.rows.iter().find(|&&i| {
                self.live.focus[&nodes[i].id]
                    .1
                    .as_ref()
                    .is_some_and(|h| h.is_focused(window))
            })
        {
            self.live.show_hooks(&nodes[i].id);
        }
        let dark = p.experimental || cx.prism().is_dark();
        let mut cards = div().absolute().size_full();
        let mut menu_anchor = None;
        let mut portraits = std::collections::HashMap::new();
        for &i in &lanes.rows {
            let n = &nodes[i];
            let r = scale(graph.cards[i]);
            let dim = hover.is_some() && !upstream[i];
            let arrival = self.live.arrival(&n.id);
            if let Some(j) = graph.parents[i] {
                let parent = scale(graph.cards[j]);
                let color = if p.experimental && (upstream[i] || timeline::working(n)) {
                    p.ok
                } else if p.experimental {
                    p.ink
                } else if upstream[i] {
                    p.accent
                } else if !ended && matches!(n.status.as_str(), "done" | "failed" | "waiting") {
                    status(&n.status, p).2
                } else {
                    p.muted
                };
                let lane = is_lane[i];
                wires.push(Wire {
                    from: parent,
                    to: r,
                    color: color.opacity(arrival).opacity(if dim {
                        if dark { 0.50 } else { 0.16 }
                    } else if upstream[i] {
                        1.
                    } else if dark {
                        0.72
                    } else {
                        0.64
                    }),
                    lane,
                });
            }
            if r.x + r.w < 0. || r.x > w || r.y + r.h < 0. || r.y > h {
                continue;
            }
            let root = graph.parents[i].is_none();
            let featured = lead == Some(i);
            let selected = inspected == Some(i);
            let selected_hook =
                inspected.filter(|j| owner == Some(i) && lanes.hooks[i].contains(j));
            let focus = hover == Some(i)
                || selected
                || selected_hook.is_some()
                || self.live.hook_menu.as_ref() == Some(&n.id);
            let face = *portraits
                .entry(n.role.as_str())
                .or_insert_with(|| self.model.recording_face(&n.role));
            let edge = if focus {
                p.focus
            } else if lanes.activated[i] {
                p.accent
            } else if !ended
                && matches!(
                    n.status.as_str(),
                    "failed" | "interrupted" | "waiting" | "error" | "done"
                )
            {
                status(&n.status, p)
                    .2
                    .opacity(if n.status == "done" { 0.50 } else { 0.9 })
            } else if root {
                p.accent.opacity(0.36)
            } else {
                p.line
            };
            let id = n.id.clone();
            let border = if focus { p.focus_width } else { 1. };
            let (padding, gap, portrait) = if r.w < 135. || graph.cards[i].w < 200. {
                (5. * z, 4. * z, 24. * z)
            } else {
                (10. * z, 8. * z, 33. * z)
            };
            let hooks = &lanes.hooks[i];
            let marker_side = (24. * z).max(18.).min(r.h * 0.5);
            let show_status = records::status_icon_visible(n, ended);
            let controls = if !hooks.is_empty() {
                marker_side
            } else if show_status {
                16. * z
            } else {
                0.
            };
            let inner = (r.w - 2. * (padding + border)).max(1.);
            let available =
                (inner - portrait - gap - controls - if controls > 0. { gap } else { 0. }).max(1.);
            let measure = |text: &str, size: f32| {
                let mut style = window.text_style();
                style.font_weight = FontWeight::SEMIBOLD;
                f32::from(
                    window
                        .text_system()
                        .layout_line(
                            text,
                            window.rem_size() * (size / BODY),
                            &[style.to_run(text.len())],
                            None,
                        )
                        .width,
                )
            };
            let mut card = positioned(r)
                .id(SharedString::from(format!("trace-{}", n.id)))
                .role(Role::Button)
                .opacity(0.55 + 0.45 * arrival)
                .track_focus(&self.live.focus[&n.id].0)
                .when(!p.experimental, |s| {
                    s.focus(move |s| s.border_color(p.focus).bg(p.selected))
                })
                .when(p.experimental, |s| {
                    s.focus_visible(move |s| {
                        s.shadow(vec![
                            BoxShadow::new(px(0.), px(0.), p.focus).spread_radius(px(2.)),
                        ])
                    })
                })
                .on_key_down(cx.listener({
                    let key = n.id.clone();
                    move |d, event: &KeyDownEvent, w, c| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            c.stop_propagation();
                            d.live.hook_menu = None;
                            d.open_execution(key.clone(), w, c);
                        }
                    }
                }))
                .flex()
                .flex_col()
                .justify_center()
                .overflow_hidden()
                .when(!p.experimental, |s| {
                    s.px(px(padding))
                        .rounded(px(18. * z))
                        .bg(if focus {
                            p.card.blend(p.accent_fill.opacity(0.10))
                        } else if dim {
                            p.bg
                        } else {
                            p.card
                        })
                        .when(!dim && z >= 0.45, |s| {
                            let tint = if focus {
                                p.accent_fill.opacity(0.22)
                            } else {
                                p.shadow.opacity(0.52)
                            };
                            s.shadow(vec![
                                BoxShadow::new(px(0.), px(1.), p.ink.opacity(0.10)).inset(),
                                BoxShadow::new(px(0.), px(3. * z), tint).blur_radius(px(10. * z)),
                            ])
                        })
                        .border(px(border))
                        .border_color(edge)
                        .when(lanes.activated[i], |s| s.border_dashed())
                        .when(self.live.inspect.is_some() && !focus, |s| {
                            s.hover(move |s| s.bg(p.hover))
                        })
                })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_hover(cx.listener(move |d, inside: &bool, _, cx| {
                    if *inside {
                        d.live.hover = Some(id.clone())
                    } else if d.live.hover.as_ref() == Some(&id) {
                        d.live.hover = None
                    }
                    cx.notify()
                }));
            let id = n.id.clone();
            card = card.on_click(cx.listener(move |d, _, w, c| {
                d.live.hook_menu = None;
                d.open_execution(id.clone(), w, c);
            }));

            let mut summary = self.session_summary(n, facts, i);
            if let Some(j) = graph.parents[i] {
                let relation = if facts.ids[i].engine_review() {
                    "复核"
                } else if !n.role.is_empty() && nodes[j].role == n.role {
                    "自调用"
                } else {
                    "委派"
                };
                summary.push_str(&format!("\n{relation} · 来自 {}", nodes[j].title));
            }
            if n.attempt > 1 {
                summary.push_str(&format!("\n第{}次", n.attempt));
            }
            for &j in hooks {
                summary.push('\n');
                summary.push_str(&facts.hook_summary(j, nodes));
            }
            let detail = (p.experimental && n.kind == "agent").then(|| {
                (
                    self.execution_title(n, &facts.ids[i]),
                    status(&n.status, p).0,
                )
            });
            card = card
                .aria_label(summary.clone())
                .when(self.live.hook_menu.is_none(), |s| {
                    s.hoverable_tooltip(move |window, cx| {
                        let summary = summary.clone();
                        let detail = detail.clone();
                        gpui_component::tooltip::Tooltip::element(move |window, _| {
                            let viewport = window.viewport_size();
                            col()
                                .id("execution-hover-summary")
                                .w(px(328.).min(viewport.width * 0.75))
                                .max_h(px(360.).min(viewport.height * 0.7))
                                .overflow_y_scroll()
                                .py_2()
                                .when_some(detail.clone(), |s, (title, state)| {
                                    s.child(detail_pass(face, title, state, p))
                                })
                                .child(label(summary.clone(), CAPTION, p.ink).flex_none())
                        })
                        .build(window, cx)
                    })
                });

            let usage =
                facts.ids[i]
                    .card_metrics(p.experimental)
                    .map(|(tokens, rest)| match rest {
                        Some(rest) => format!("{tokens} · {rest}"),
                        None => tokens,
                    });
            if p.experimental {
                let (state, _, tone) = status(&n.status, p);
                let hero = featured && n.kind == "agent";
                let room = r.w - 2. * padding;
                let side = (r.h * if hero { 1. } else { 0.95 }).min(room * 0.43);
                let start = (side * 0.96).max(r.w * 0.38);
                let right = (r.h * 0.20).min(r.w * 0.09);
                let text_width = (r.w - start - right).max(1.);
                let unit = (r.h / 108.).min(1.65 * z);
                let font = |size: f32| size * unit * text_scale.min(1.10) / text_scale;
                let preferred = font(if featured { 24. } else { 20. });
                let (title, size) = fit_line(
                    &self.execution_title(n, &facts.ids[i]),
                    (text_width - 20. * unit).max(1.),
                    preferred,
                    font(13.),
                    measure,
                );
                let session = &facts.ids[i].session;
                let summary = row()
                    .when(
                        !hooks.is_empty() && (usage.is_none() || marker_side > r.h * 0.29),
                        |s| s.pr(px(marker_side)),
                    )
                    .overflow_hidden()
                    .gap(px(4. * unit))
                    .child(timeline::activity_icon(n, 13. * unit, p))
                    .child(
                        label(state, font(12.), tone)
                            .font_weight(FontWeight::BOLD)
                            .flex_none(),
                    )
                    .when(!session.is_empty(), |s| {
                        s.child(
                            label(format!("#{}", compact_id(session)), font(11.), p.ink)
                                .min_w_0()
                                .truncate(),
                        )
                    });
                let copy = col()
                    .absolute()
                    .left(px(start))
                    .right(px(right))
                    .top(px(r.h * 0.10))
                    .bottom(px(r.h * if usage.is_some() { 0.29 } else { 0.11 }))
                    .justify_center()
                    .child(
                        row()
                            .relative()
                            .px(px(10. * unit))
                            .py(px(3. * unit))
                            .child(ink::ticket(
                                if featured { p.ink } else { p.control },
                                if featured { p.accent_fill } else { p.panel },
                            ))
                            .child(
                                label(title, size, if featured { p.panel } else { p.ink })
                                    .italic()
                                    .font_weight(FontWeight::BLACK)
                                    .min_w_0()
                                    .truncate(),
                            ),
                    )
                    .child(summary);
                card = card
                    .child(print_frame(
                        p,
                        featured,
                        focus,
                        lanes.activated[i],
                        if dim { p.line } else { tone },
                    ))
                    .when(n.kind == "agent", |s| {
                        s.child(CastPortrait {
                            face,
                            side,
                            animate: hero,
                            key: SharedString::from(format!("live-portrait-{}", n.id)),
                            p,
                        })
                    })
                    .when(n.kind != "agent", |s| {
                        s.child(
                            row()
                                .absolute()
                                .left_0()
                                .w(px(side))
                                .justify_center()
                                .child(glyph("clock-3", side * 0.42, p.panel)),
                        )
                    })
                    .child(copy);
                if let Some(usage) = usage {
                    // A full metrics line may need the space below the bust.
                    let end = r.w - right - if hooks.is_empty() { 0. } else { marker_side };
                    let left = if measure(&usage, font(11.5)) > end - start {
                        right
                    } else {
                        start
                    };
                    let width = (end - left).max(1.);
                    let (usage, fs) = fit_line(&usage, width, font(11.5), font(9.), measure);
                    card = card.child(
                        label(usage, fs, p.muted)
                            .absolute()
                            .left(px(left))
                            .bottom(px(r.h * 0.115))
                            .w(px(width))
                            .bg(p.panel)
                            .truncate(),
                    );
                }
            } else {
                let unit = z.max(0.8 / text_scale);
                let preferred = (12. * unit).min(14. * z / text_scale);
                let usage_room = (inner - if hooks.is_empty() { 0. } else { marker_side }).max(1.);
                let usage = usage
                    .filter(|_| preferred * text_scale >= 8.5)
                    .map(|text| {
                        fit_line(
                            &text,
                            usage_room,
                            preferred,
                            (8.5 / text_scale).min(preferred),
                            measure,
                        )
                    })
                    .filter(|(text, _)| !text.is_empty() && text != "…");
                let usage_height = usage
                    .as_ref()
                    .map_or(0., |(_, size)| size * text_scale * 1.45);
                let capacity =
                    (r.h - 2. * border - 8. * z - usage_height).max(z) / (1.45 * text_scale);
                let session = &facts.ids[i].session;
                let subtitle = format!("#{}", compact_id(session));
                let preferred_id = (12. * unit).min(capacity * 0.45);
                let id_size =
                    preferred_id * (available / measure(&subtitle, preferred_id).max(1.)).min(1.);
                let show_session = !session.is_empty() && id_size * text_scale >= 9.;
                let title_room = if show_session {
                    capacity - id_size
                } else {
                    capacity
                };
                let (title, fs) = fit_line(
                    &self.execution_title(n, &facts.ids[i]),
                    available,
                    (15. * unit).min(title_room),
                    (11. * unit).min(title_room),
                    measure,
                );
                let mut identity = row()
                    .w_full()
                    .gap(px(gap))
                    .child(avatar(face, portrait))
                    .child(
                        col()
                            .min_w_0()
                            .flex_1()
                            .child(
                                label(title, fs, p.ink)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate(),
                            )
                            .when(show_session, |s| {
                                s.child(label(subtitle, id_size, p.muted).truncate())
                            }),
                    );
                if controls > 0. {
                    identity = identity.child(
                        col()
                            .flex_none()
                            .w(px(controls))
                            .items_center()
                            .when(show_status, |s| {
                                s.child(timeline::activity_icon(n, 16. * z, p))
                            })
                            .when(!hooks.is_empty(), |s| s.child(div().h(px(marker_side)))),
                    );
                }
                card = card
                    .when(selected, |s| s.child(motion::SelectionMark(p.focus)))
                    .child(if selected {
                        motion::enter(identity, "selected-execution", Entrance::Row)
                    } else {
                        identity.into_any_element()
                    })
                    .when_some(usage, |s, (usage, usage_size)| {
                        let line = row()
                            .w(px(usage_room))
                            .h(px(usage_height))
                            .justify_center()
                            .child(
                                label(usage, usage_size, p.muted)
                                    .text_center()
                                    .whitespace_nowrap(),
                            );
                        s.child(line)
                    });
            }
            if !ended && let Some(fraction) = facts.ids[i].progress_fraction(n) {
                let inset = px(15. * z);
                card = card.child(
                    div()
                        .absolute()
                        .bottom(px(2. * z))
                        .left(inset)
                        .right(inset)
                        .h(px((2. * z).max(1.)))
                        .rounded_full()
                        .bg(p.line)
                        .child(timeline::todo_fill(n, fraction, p)),
                );
            }
            cards = cards.child(card);
            if let Some(handle) = &self.live.focus[&n.id].1 {
                let owner = n.id.clone();
                let trigger = owner.clone();
                let expanded = self.live.hook_menu.as_ref() == Some(&n.id);
                // A sibling button keeps the session and Hook independent AX
                // targets and prevents a marker click from opening the session.
                let anchor = Rect {
                    x: r.x + r.w - padding - border - marker_side,
                    y: r.y + r.h - marker_side - if p.experimental { 9. * z } else { 5. * z },
                    w: marker_side,
                    h: marker_side,
                };
                if expanded {
                    menu_anchor = Some((i, anchor));
                }
                let marker = positioned(anchor)
                    .id(("hook-mark", i))
                    .opacity(0.55 + 0.45 * arrival)
                    .role(Role::Button)
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(CONTROL_RADIUS * z))
                    .bg(if p.experimental {
                        if expanded || selected_hook.is_some() {
                            p.accent_fill
                        } else {
                            p.panel
                        }
                    } else if expanded || selected_hook.is_some() {
                        p.soft
                    } else {
                        transparent_black()
                    })
                    .child({
                        let side = marker_side * (16. / 24.);
                        let icon = div().size(px(side)).flex_none().child(glyph(
                            "orbita-hook",
                            side,
                            if p.experimental && !expanded && selected_hook.is_none() {
                                p.ok
                            } else {
                                p.ink
                            },
                        ));
                        if let Some(j) = selected_hook {
                            motion::enter(
                                icon,
                                SharedString::from(format!("chosen-{}", nodes[j].id)),
                                Entrance::Row,
                            )
                        } else {
                            icon.into_any_element()
                        }
                    })
                    .aria_label(format!("查看 {} 的 {} 条 Hook 回执", n.title, hooks.len()))
                    .aria_expanded(expanded)
                    .track_focus(handle)
                    .focus(move |s| s.border_1().border_color(p.accent))
                    .on_key_down(cx.listener({
                        let owner = n.id.clone();
                        let targets = hooks
                            .iter()
                            .map(|&j| (nodes[j].id.clone(), facts.ids[j].trigger.clone()))
                            .collect::<Vec<_>>();
                        move |d, event: &KeyDownEvent, w, c| {
                            let key = event.keystroke.key.as_str();
                            let open = d.live.hook_menu.as_ref() == Some(&owner);
                            match key {
                                "escape" if open => {
                                    d.live.hook_menu = None;
                                    w.focus(&d.live.focus[&owner].0, c);
                                }
                                "tab" if open => {
                                    d.live.hook_menu = None;
                                    c.notify();
                                    return;
                                }
                                "enter" | "space" if open => {
                                    let (target, trigger) =
                                        &targets[d.live.hook_index.min(targets.len() - 1)];
                                    d.open_graph_hook(&owner, target, trigger.as_deref(), w, c);
                                }
                                "down" | "up" if open => {
                                    d.live.hook_index = if key == "up" {
                                        d.live.hook_index.saturating_sub(1)
                                    } else {
                                        (d.live.hook_index + 1).min(targets.len() - 1)
                                    };
                                }
                                "enter" | "space" | "down" => {
                                    d.live.show_hooks(&owner);
                                }
                                _ => return,
                            }
                            if d.live.hook_menu.is_some() {
                                d.live.hook_scroll.scroll_to_item(d.live.hook_index);
                            }
                            c.stop_propagation();
                            c.notify();
                        }
                    }))
                    .hover(move |s| s.bg(p.hover))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_move(|e, _, cx| {
                        if !e.dragging() {
                            cx.stop_propagation();
                        }
                    })
                    .on_hover(cx.listener(move |d, inside: &bool, _, c| {
                        if *inside {
                            d.live.show_hooks(&owner);
                            c.notify();
                        }
                    }))
                    .on_click(cx.listener(move |d, _, _, c| {
                        c.stop_propagation();
                        d.live.show_hooks(&trigger);
                        c.notify();
                    }));
                cards = cards.child(marker);
            }
        }
        if let Some((i, anchor)) = menu_anchor {
            let menu_width = (344. * text_scale).min(w);
            let below = h - anchor.y - anchor.h;
            let above = anchor.y;
            let menu_height = (280. * text_scale).min(below.max(above)).min(h);
            let anchor = div()
                .absolute()
                .left(px((anchor.cx() - menu_width / 2.).clamp(0., w - menu_width)))
                .when(below >= menu_height, |s| {
                    s.top(px((anchor.y + anchor.h).max(0.)))
                })
                .when(below < menu_height, |s| {
                    s.bottom(px((h - anchor.y).max(0.)))
                });
            // Keep the material and border outside the indexed receipt list.
            // The whole frame must intercept pointer movement, including its edge.
            let frame = named_sheet(p, "hook-events-frame")
                .w(px(menu_width))
                .max_h(px(menu_height))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_move(|_, _, cx| cx.stop_propagation());
            let mut menu = col()
                .id("hook-events")
                .aria_label("Hook 触发记录")
                .min_h_0()
                .w_full()
                .track_scroll(&self.live.hook_scroll)
                .overflow_y_scroll()
                .p(px(5.));
            for (position, &j) in lanes.hooks[i].iter().enumerate() {
                let owner = nodes[i].id.clone();
                let target = nodes[j].id.clone();
                let trigger = facts.ids[j].trigger.clone();
                let number = facts.id(j, &nodes[j]);
                let relation = if facts.parent[i] == Some(j) {
                    "启动本会话"
                } else if facts.parent[j] == Some(i) {
                    "本会话触发"
                } else {
                    "关联回执"
                };
                let time =
                    hook_time_summary(&nodes[j], stamp(nodes[j].at.saturating_sub(facts.start)));
                let summary = facts.hook_summary(j, nodes);
                let role = self
                    .model
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.roles.iter().find(|role| role.id == nodes[j].role))
                    .map_or(nodes[j].role.as_str(), |role| role.name.as_str());
                let (state, _, color) = status(&nodes[j].status, p);
                let (stage, handler) = hook_labels(&nodes[j], role, &facts.ids[j]);
                menu = menu.child(
                    menu_option(action_row(format!("trigger-{target}")), p)
                        .aria_label(format!("Hook 回执 {summary} · {relation}"))
                        .tooltip(timeline::tooltip(summary))
                        .relative()
                        .bg(row_selection(p, position == self.live.hook_index))
                        .when(position == self.live.hook_index, |s| {
                            s.child(motion::SelectionMark(p.focus))
                        })
                        .py(px(7.))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    row()
                                        .gap(px(7.))
                                        .child(
                                            label(number.to_owned(), CAPTION, p.accent)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .flex_none(),
                                        )
                                        .child(label(time, CAPTION, p.muted).truncate())
                                        .child(div().flex_1())
                                        .child(label(relation, CAPTION, p.muted).flex_none()),
                                )
                                .child(label(stage, BODY, p.ink).truncate())
                                .child(
                                    row()
                                        .gap_2()
                                        .child(
                                            label(handler, CAPTION, p.muted)
                                                .min_w_0()
                                                .flex_1()
                                                .truncate(),
                                        )
                                        .child(label(state, CAPTION, color).flex_none()),
                                ),
                        )
                        .on_click(cx.listener(move |d, _, window, cx| {
                            cx.stop_propagation();
                            d.open_graph_hook(&owner, &target, trigger.as_deref(), window, cx);
                        })),
                );
            }
            cards = cards.child(motion::enter(
                anchor.overflow_hidden().child(frame.child(menu)),
                SharedString::from(format!("hook-menu-{}", nodes[i].id)),
                Entrance::Popover,
            ));
        }
        let wires = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for wire in wires {
                    wire.paint(bounds.origin, z, p.experimental, window)
                }
            },
        )
        .absolute()
        .size_full();
        let port = div()
            .id("trace-port")
            .relative()
            .min_h_0()
            .flex_1()
            .overflow_hidden()
            .cursor(CursorStyle::OpenHand)
            .when(p.experimental, |s| {
                s.bg(p.panel)
                    .child(ink::print(move |window, o, width, height| {
                        let cut = width.min(height * 1.4);
                        ink::polygon(
                            window,
                            o,
                            p.card,
                            &[
                                (0., 0.),
                                (cut * 0.67, 0.),
                                (cut * 0.20, height * 0.57),
                                (cut * 0.33, height * 0.46),
                                (0., height),
                            ],
                        );
                        ink::screen(window, o, cut * 0.48, height * 0.63, p.panel);
                        ink::polygon(
                            window,
                            o,
                            p.ink,
                            &[
                                (width, height * 0.60),
                                (width, height),
                                (width - cut * 0.29, height),
                                (width - cut * 0.10, height * 0.85),
                                (width - cut * 0.18, height * 0.88),
                            ],
                        );
                        ink::screen(
                            window,
                            o + point(px(width), px(height)),
                            -cut * 0.22,
                            -height * 0.36,
                            p.panel,
                        );
                    }))
            })
            .child(measured(self.live.port.clone(), cx))
            .child(bands)
            .child(wires)
            .child(cards)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|d, e: &MouseDownEvent, _, c| {
                    if e.click_count == 2 {
                        if d.live.zoom > d.live.fit {
                            d.live.reset()
                        } else {
                            d.live
                                .zoom_by((1.1 / d.live.fit).max(1.6), Some(e.position))
                        }
                    } else {
                        d.live.hook_menu = None;
                        d.live.drag = Some(e.position)
                    }
                    c.notify()
                }),
            )
            .on_mouse_move(cx.listener(|d, e: &MouseMoveEvent, _, c| {
                if d.live.hook_menu.take().is_some() {
                    c.notify();
                }
                if e.dragging()
                    && let Some(last) = d.live.drag
                {
                    d.live.drag = Some(e.position);
                    d.live.pan_by(e.position - last);
                    d.live.hover = None;
                    c.notify()
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|d, _, _, _| d.live.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|d, _, _, _| d.live.drag = None),
            )
            .on_scroll(cx.listener(|d, e: &ScrollEvent, _, c| {
                d.live.hook_menu = None;
                let delta = e.delta.pixel_delta(px(22.));
                if e.modifiers.control || e.modifiers.platform {
                    d.live
                        .zoom_by((f32::from(delta.y) * 0.009).exp(), Some(e.position))
                } else {
                    d.live.pan_by(delta)
                }
                c.notify();
                c.stop_propagation()
            }));
        (tools.into_any_element(), port.into_any_element(), trail)
    }
}

struct Wire {
    from: Rect,
    to: Rect,
    color: Hsla,
    lane: bool,
}
impl Wire {
    fn paint(self, origin: Point<Pixels>, z: f32, print: bool, window: &mut Window) {
        let (a, b) = (self.from, self.to);
        let mut builder = PathBuilder::stroke(px(if print {
            (4.6 * z).clamp(2., 6.)
        } else {
            (1.4 * z).clamp(1., 2.)
        }));
        let pt = |x: f32, y: f32| origin + point(px(x), px(y));
        let (tip, dx, dy) = if (a.cy() - b.cy()).abs() < 0.01 {
            let sign = (b.cx() - a.cx()).signum();
            let inset = |r: Rect| {
                if print {
                    (r.h * 0.23).min(r.w * 0.10) * 0.53
                } else {
                    0.
                }
            };
            builder.move_to(pt(a.cx() + sign * (a.w / 2. - inset(a)), a.cy()));
            (pt(b.cx() - sign * (b.w / 2. - inset(b)), b.cy()), sign, 0.)
        } else if self.lane {
            let y = (b.y + a.y + a.h) / 2.;
            builder.move_to(pt(a.cx(), a.y + a.h * if print { 0.95 } else { 1. }));
            if print {
                builder.line_to(pt(a.cx(), y - 9. * z));
                builder.line_to(pt(b.cx(), y + 9. * z));
            } else {
                builder.cubic_bezier_to(pt(b.cx(), b.y - 9. * z), pt(a.cx(), y), pt(b.cx(), y));
            }
            (
                pt(b.cx(), b.y + if print { b.h * 0.04 } else { 0. }),
                0.,
                1.,
            )
        } else if b.x >= a.x - 0.01
            && b.x + b.w <= a.x + a.w + 0.01
            && b.y - a.y - a.h <= if print { 0.23 * b.h } else { 17. * z }
        {
            builder.move_to(pt(b.cx(), a.y + a.h * if print { 0.95 } else { 1. }));
            (
                pt(b.cx(), b.y + if print { b.h * 0.04 } else { 0. }),
                0.,
                1.,
            )
        } else {
            let rail = a.x.min(b.x) - 14. * z;
            let inset = |r: Rect| {
                if print {
                    (r.h * 0.23).min(r.w * 0.10) * 0.53
                } else {
                    0.
                }
            };
            builder.move_to(pt(a.x + inset(a), a.cy()));
            let bend = 8. * z;
            builder.curve_to(pt(rail, a.cy() + bend), pt(rail, a.cy()));
            builder.line_to(pt(rail, b.cy() - bend));
            builder.curve_to(pt(rail + bend, b.cy()), pt(rail, b.cy()));
            (pt(b.x + inset(b), b.cy()), 1., 0.)
        };
        builder.line_to(tip);
        if let Ok(path) = builder.build() {
            window.paint_path(path, self.color)
        }
        let mut arrow = if print {
            PathBuilder::fill()
        } else {
            PathBuilder::stroke(px((1.7 * z).max(0.8)))
        };
        let length = (if print { 14. } else { 6. } * z).max(2.5);
        let wing = |sign: f32| {
            tip + point(
                px((-dx + dy * sign * 0.48) * length),
                px((-dy + dx * sign * 0.48) * length),
            )
        };
        arrow.move_to(wing(1.));
        arrow.line_to(tip);
        arrow.line_to(wing(-1.));
        if print {
            arrow.close();
        }
        if let Ok(path) = arrow.build() {
            window.paint_path(path, self.color)
        }
    }
}
