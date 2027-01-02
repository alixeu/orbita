//! The board holds presentation state only. Every edit goes through Studio.
use super::{
    Desktop,
    rules::{Group, groups, target},
    ui::*,
};
use crate::model::{
    Action,
    studio::{Command as Studio, Design},
};
use gpui::{prelude::*, *};
use motion::{Entrance, enter};
use orbita_app::engine::workflows::Hook;
use prism_ui::{ActivePrism, components::motion::MotionRole};
use std::{cell::Cell, collections::HashMap, rc::Rc, time::Instant};
mod demo;
pub(super) use demo::Demo;
mod draw;
mod layout;
mod print;
pub(super) use print::{cutout, lettering, portrait};
mod scene;
mod toolbar;
use layout::{Camera, Rect, V, route};
use scene::{Key, Kind, Node, Scene, event_label, mode, stamp};

fn vec2(p: Point<Pixels>) -> V {
    V(p.x.into(), p.y.into())
}

enum Grab {
    Pan,
    Move(Key),
    Connect(String),
}
struct Drag {
    grab: Grab,
    start: V,
    last: V,
    moved: bool,
}
struct Projection {
    draft: Design,
    selected: Key,
    all: bool,
    scene: Scene,
    issue: Option<String>,
}
enum Origin {
    Camera(Camera),
    Selection(V),
}

struct Travel {
    start: Instant,
    from: Origin,
    to: Camera,
}

#[derive(Default)]
pub(super) struct Board {
    selected: Option<Key>,
    all: bool,
    show: Option<bool>,
    sidebar: usize,
    camera: Camera,
    projection: Option<Projection>,
    // Drag deltas are relative to the active scene. Each layout keeps its
    // classic and experimental positions even when the other layout is shown.
    offsets: [HashMap<Key, V>; 2],
    other_offsets: [HashMap<Key, V>; 2],
    drag: Option<Drag>,
    hits: Vec<(Key, Rect)>,
    transition: Option<Travel>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    focus: Option<FocusHandle>,
    world: V,
    scale: f32,
}
impl Board {
    pub(super) fn summary(&self) -> &str {
        &self.projection.as_ref().unwrap().scene.summary
    }
    pub(super) fn role(&self) -> Option<&str> {
        self.selected.as_ref()?.role()
    }
    pub(super) fn focus_role(&mut self, id: String) {
        self.pick(Key::Role(id));
    }
    pub(super) fn focus_hook(&mut self, index: usize) {
        self.pick(Key::Rule(index));
    }
    fn pick(&mut self, key: Key) {
        if self.all {
            self.switch_layout();
        } else if self.selected.as_ref() == Some(&key) {
            return self.travel(Camera::default());
        }
        if self.selected.as_ref() != Some(&key) {
            self.offsets = Default::default();
        }
        self.selected = Some(key);
        self.frame_selection();
    }
    fn frame_selection(&mut self) {
        self.fit();
        self.transition = self
            .hits
            .iter()
            .find(|(k, _)| Some(k) == self.selected.as_ref())
            .map(|(_, r)| Travel {
                start: Instant::now(),
                from: Origin::Selection(r.center),
                to: Camera::default(),
            });
    }
    fn fit(&mut self) {
        self.camera = Camera::default();
        self.drag = None;
        self.transition = None;
    }
    // Repeated commands accumulate at the destination, but always start at the
    // last painted camera. A gesture can take over there without a jump.
    fn zoom(&mut self, factor: f32) {
        let mut to = self.transition.as_ref().map_or(self.camera, |t| t.to);
        to.zoom_by(factor, V::default());
        self.travel(to);
    }
    fn travel(&mut self, to: Camera) {
        self.drag = None;
        self.transition = (self.camera != to).then(|| Travel {
            start: Instant::now(),
            from: Origin::Camera(self.camera),
            to,
        });
    }
    fn advance(
        &mut self,
        scene: &Scene,
        size: V,
        fit: f32,
        w: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> f32 {
        let Some(travel) = &self.transition else {
            return 0.;
        };
        let focusing = matches!(travel.from, Origin::Selection(_));
        let curve = cx.prism().transition(if focusing {
            MotionRole::Navigate
        } else {
            MotionRole::StateChange
        });
        let elapsed = travel.start.elapsed();
        let t = if w.is_window_active()
            && !cx.reduce_motion()
            && curve.spatial
            && elapsed < curve.duration
        {
            curve.sample(elapsed.as_secs_f32() / curve.duration.as_secs_f32())
        } else {
            1.
        };
        if t >= 1. {
            self.camera = travel.to;
            self.transition = None;
            return 0.;
        }
        let from = match travel.from {
            Origin::Camera(camera) => camera,
            Origin::Selection(anchor) => {
                // Move the whole scene toward the new framing. Bound travel
                // when keyboard navigation picks a role outside the viewport.
                let selected = scene
                    .nodes
                    .iter()
                    .find(|n| Some(&n.key) == self.selected.as_ref())
                    .unwrap();
                let destination = size * 0.5 + (selected.rect.center - scene.size * 0.5) * fit;
                let delta = anchor - destination;
                let limit = size.0.min(size.1) * 0.28;
                Camera {
                    pan: delta * (limit / delta.length().max(limit)),
                    zoom: 1.,
                }
            }
        };
        self.camera = Camera {
            pan: from.pan + (travel.to.pan - from.pan) * t,
            zoom: from.zoom + (travel.to.zoom - from.zoom) * t,
        };
        cx.on_next_frame(w, |_, _, cx| cx.notify());
        if focusing { 1. - t } else { 0. }
    }
    fn local(&self, point: Point<Pixels>) -> V {
        vec2(point) - vec2(self.bounds.get().origin)
    }
    fn begin(
        &mut self,
        grab: Grab,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        cx.stop_propagation();
        if let Some(f) = &self.focus {
            f.focus(window, cx);
        }
        self.transition = None;
        let start = self.local(event.position);
        self.drag = Some(Drag {
            grab,
            start,
            last: start,
            moved: false,
        });
        cx.notify();
    }
    fn hit(&self, pos: V) -> Option<&Key> {
        self.hits
            .iter()
            .rev()
            .find(|(_, r)| r.contains(pos))
            .map(|(k, _)| k)
    }
    fn update_drag(&mut self, event: &MouseMoveEvent, experimental: bool) {
        if !event.dragging() {
            self.drag = None;
            return;
        }
        let pos = self.local(event.position);
        let Some(d) = &mut self.drag else {
            return;
        };
        if !d.moved && (d.start - pos).length() < 4. {
            return;
        }
        d.moved = true;
        let delta = pos - d.last;
        match &d.grab {
            Grab::Pan => self.camera.pan = self.camera.pan + delta,
            Grab::Move(key) => {
                if let Some((_, rect)) = self.hits.iter().find(|(k, _)| k == key) {
                    let offsets = &mut self.offsets[usize::from(experimental)];
                    let mut next = rect.center + delta;
                    let origin =
                        rect.center - *offsets.get(key).unwrap_or(&V::default()) * self.scale;
                    let size = self.bounds.get().size;
                    let center = V(size.width.into(), size.height.into()) * 0.5 + self.camera.pan;
                    let extent = (self.world * self.scale - rect.size) * 0.5;
                    next.0 = next.0.clamp(center.0 - extent.0, center.0 + extent.0);
                    next.1 = next.1.clamp(center.1 - extent.1, center.1 + extent.1);
                    if !self.hits.iter().any(|(other, r)| {
                        let distance = next - r.center;
                        let clearance = (rect.size + r.size) * 0.5;
                        other != key
                            && distance.0.abs() < clearance.0 + 6.
                            && distance.1.abs() < clearance.1 + 6.
                    }) {
                        offsets.insert(key.clone(), (next - origin) * (1. / self.scale));
                    } else {
                        return;
                    }
                }
            }
            Grab::Connect(_) => (),
        }
        d.last = pos;
    }
    fn reset_layouts(&mut self) {
        self.all = true;
        self.fit();
        self.offsets = Default::default();
        self.other_offsets = Default::default();
    }
    fn switch_layout(&mut self) {
        std::mem::swap(&mut self.offsets, &mut self.other_offsets);
        self.all = !self.all;
    }
    fn toggle(&mut self) {
        self.switch_layout();
        self.frame_selection();
    }
}

struct Metrics {
    side: f32,
    foot: f32,
    width: f32,
}
impl Metrics {
    fn new(width: f32, board: &Board) -> Self {
        let show = board.show.unwrap_or(match board.sidebar {
            0 => false,
            2 => true,
            _ => width >= 1000.,
        });
        let side = if show {
            (width * 0.30).clamp(288., 358.).round()
        } else {
            0.
        };
        Self {
            side,
            foot: 40.,
            width: width - side,
        }
    }
}
impl Desktop {
    pub(super) fn board_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(d) = self.model.studio.draft.as_ref() else {
            return div().into_any_element();
        };
        let width = self.content_width(window);
        let height = self.content_height(window);
        let groups = groups(d);
        let b = &mut self.board;
        if !b.selected.as_ref().is_some_and(|id| match id {
            Key::Role(id) => d.role(id).is_object(),
            Key::Rule(i) => *i < groups.len(),
            Key::Workflow => false,
        }) {
            b.selected = Some(Key::Role(d.entry().to_owned()));
            b.reset_layouts();
        }
        let key = b.selected.clone().unwrap();
        let preference = self
            .model
            .preference(crate::model::preferences::Preference::Sidebar);
        if b.sidebar != preference {
            b.show = None;
            b.sidebar = preference;
        }
        let metrics = Metrics::new(width, b);
        let show = metrics.side > 0.;
        let side = metrics.side;
        let p = self.palette;

        // Panning and focus animation must not revalidate the workflow on every frame.
        if b.projection
            .as_ref()
            .is_none_or(|cache| cache.draft != *d || cache.selected != key || cache.all != b.all)
        {
            if let Some(cache) = &b.projection
                && cache.draft != *d
                && (cache.draft.ids() != d.ids()
                    || cache.draft.hooks() != d.hooks()
                    || d.ids()
                        .iter()
                        .any(|id| cache.draft.related_targets(id) != d.related_targets(id)))
            {
                b.reset_layouts();
            }
            let mut scene = Scene::new(d, &groups, &key, b.all);
            if !b.all
                && key.role().is_some()
                && let Some(node) = scene.nodes.iter_mut().find(|node| node.key == key)
            {
                node.detail.push_str("\n再次点击编辑角色");
            }
            b.projection = Some(Projection {
                draft: d.clone(),
                selected: key.clone(),
                all: b.all,
                scene,
                issue: d.issue(),
            });
        }
        let projection = b.projection.as_ref().unwrap();
        let show_delivery = projection.issue.is_none() && key.role() == Some(d.entry());
        let mut scene = projection.scene.clone();
        if p.experimental {
            print::compose(&mut scene, b.all);
        }
        let issue = toolbar::issue(d, projection.issue.clone(), p, cx);
        let space = V(
            metrics.width,
            height
                - metrics.foot
                - if issue.is_some() {
                    toolbar::ISSUE_HEIGHT
                } else {
                    0.
                },
        );
        let viewport = b.viewport(&mut scene, key.clone(), space, p, window, cx);
        let actions = toolbar::foot(b, &scene, space.0, p, cx).h(px(metrics.foot));
        let inspector = if show {
            Some(match key {
                Key::Rule(i) => toolbar::hook_details(d, &groups[i], i, p, cx),
                _ => {
                    let number = scene
                        .nodes
                        .iter()
                        .find(|node| node.key == key)
                        .and_then(|n| n.number);
                    self.inspector(show_delivery, number, cx)
                }
            })
        } else {
            None
        };
        col()
            .size_full()
            .min_h_0()
            .children(issue)
            .child(
                row()
                    .min_h_0()
                    .flex_1()
                    .child(
                        col()
                            .h_full()
                            .min_w_0()
                            .flex_1()
                            .overflow_hidden()
                            .child(viewport)
                            .child(actions),
                    )
                    .children(inspector.map(|side_panel| {
                        div()
                            .h_full()
                            .w(px(side))
                            .flex_none()
                            .bg(p.panel)
                            .border_l_1()
                            .border_color(p.line)
                            .when(p.experimental, |s| {
                                s.border_l(px(3.)).border_color(p.accent_fill)
                            })
                            .overflow_hidden()
                            .child(enter(
                                div().size_full().child(side_panel),
                                SharedString::from(format!("board-inspector-{key:?}")),
                                Entrance::Panel,
                            ))
                    })),
            )
            .into_any_element()
    }
    fn board_edit(&mut self, key: Key, w: &mut Window, cx: &mut Context<Self>) {
        if self.demo.is_some() {
            return;
        }
        match key {
            Key::Rule(i) => self.open_rules(Some(i), w, cx),
            Key::Role(id) => self.dispatch(Action::Studio(Studio::Role(id)), w, cx),
            Key::Workflow => self.dispatch(Action::Studio(Studio::Hooks(None)), w, cx),
        }
    }
    fn board_activate(&mut self, key: Key, w: &mut Window, cx: &mut Context<Self>) {
        let b = &mut self.board;
        if key == Key::Workflow || (!b.all && b.selected.as_ref() == Some(&key)) {
            self.board_edit(key, w, cx);
        } else {
            b.pick(key);
        }
        cx.notify();
    }
    fn board_drop(&mut self, e: &MouseUpEvent, w: &mut Window, cx: &mut Context<Self>) {
        let b = &mut self.board;
        let Some(d) = b.drag.take() else {
            return;
        };
        let pos = b.local(e.position);
        let click = !d.moved && (pos - d.start).length() < 5.;
        match d.grab {
            Grab::Move(key) if click => return self.board_activate(key, w, cx),
            Grab::Pan if click && !b.all => b.toggle(),
            Grab::Connect(from) => {
                if self
                    .model
                    .studio
                    .draft
                    .as_ref()
                    .is_none_or(|d| !d.role(&from).is_object() || d.is_web(&from))
                {
                    cx.notify();
                    return;
                }
                let to = b.hit(pos).and_then(Key::role).map(str::to_owned);
                if click {
                    self.dispatch(Action::Studio(Studio::Connect(from)), w, cx);
                } else if let Some(to) = to {
                    self.dispatch(Action::Studio(Studio::Call(from, to)), w, cx);
                }
            }
            _ => (),
        }
        cx.notify();
    }
    fn board_keys(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let b = &mut self.board;
        let key = e.keystroke.key.as_str();
        match key {
            "+" | "=" => b.zoom(1.2),
            "-" => b.zoom(1. / 1.2),
            "0" => b.travel(Camera::default()),
            "escape" => {
                if b.drag.take().is_none() {
                    if b.all {
                        b.travel(Camera::default());
                    } else {
                        b.toggle();
                    }
                }
            }
            "space" => b.toggle(),
            "enter" => {
                if let Some(key) = b.selected.clone() {
                    self.board_edit(key, w, cx);
                }
            }
            "left" | "right" | "up" | "down" => {
                let mut ids = b
                    .hits
                    .iter()
                    .map(|(k, _)| k)
                    .filter(|k| **k != Key::Workflow)
                    .cloned()
                    .collect::<Vec<_>>();
                ids.sort_by_key(|k| match k {
                    Key::Role(id) => format!("0{id}"),
                    Key::Rule(i) => format!("1{i:06}"),
                    Key::Workflow => String::new(),
                });
                if let Some(i) = ids.iter().position(|k| Some(k) == b.selected.as_ref()) {
                    let step = if matches!(key, "left" | "up") {
                        ids.len() - 1
                    } else {
                        1
                    };
                    b.pick(ids[(i + step) % ids.len()].clone());
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Board {
    fn viewport(
        &mut self,
        scene: &mut Scene,
        key: Key,
        fallback: V,
        p: Palette,
        w: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> AnyElement {
        let dim = self.bounds.get().size;
        let size = if dim.width > px(1.) && dim.height > px(1.) {
            V(dim.width.into(), dim.height.into())
        } else {
            fallback
        };
        let all = self.all;
        self.world = scene.size;
        // A sparse overview should not inflate a single portrait to fill the window.
        let fit = size.fit(scene.size).min(1.25);
        let offsets = &self.offsets[usize::from(p.experimental)];
        for node in &mut scene.nodes {
            if let Some(delta) = offsets.get(&node.key) {
                node.rect.center = node.rect.center + *delta;
            }
        }
        let emphasis = self.advance(scene, size, fit, w, cx);
        self.scale = fit * self.camera.zoom;
        // Preserve the overview's manual positions when focusing any node.
        let limit = (scene.size * self.scale + size) * 0.5 * 0.82;
        let clamp_pan = move |pan: V| {
            V(
                pan.0.clamp(-limit.0, limit.0),
                pan.1.clamp(-limit.1, limit.1),
            )
        };
        self.camera.pan = clamp_pan(self.camera.pan);
        let z = self.scale;
        let center = size * 0.5 + self.camera.pan;
        let mut drawing = draw::Drawing {
            paths: vec![],
            scale: z,
            emphasis,
        };
        self.hits.clear();
        for n in &mut scene.nodes {
            let r = &mut n.rect;
            r.center = center + (r.center - scene.size * 0.5) * z;
            r.size = r.size * z;
            self.hits.push((n.key.clone(), n.rect));
        }
        let lookup = |k: &Key| self.hits.iter().find(|(id, _)| id == k).map(|(_, r)| *r);
        for e in &scene.edges {
            let (Some(a), Some(b)) = (lookup(&e.from), lookup(&e.to)) else {
                continue;
            };
            let others: Vec<_> = self
                .hits
                .iter()
                .filter(|(k, _)| !e.touches(k))
                .map(|(_, r)| *r)
                .collect();
            // Different actions can travel in opposite directions between the
            // same cards. Leave both arrowheads and stroke styles visible.
            let mut path = route(a, b, &others, 7. * z);
            if !e.both
                && scene
                    .edges
                    .iter()
                    .any(|other| other.from == e.to && other.to == e.from)
            {
                let delta = b.center - a.center;
                let offset = V(-delta.1, delta.0) * (4. * z / delta.length().max(1.));
                for point in &mut path {
                    *point = *point + offset;
                }
            }
            drawing
                .paths
                .push((path, e.kind, e.both, !all || e.touches(&key)));
        }
        let mut target = None;
        if let Some(Drag {
            grab: Grab::Connect(from),
            last,
            ..
        }) = &self.drag
            && let Some(a) = lookup(&Key::Role(from.clone()))
        {
            target = self.hit(*last).filter(|k| k.role().is_some()).cloned();
            let port = a.center + V(a.size.0 * 0.5, 0.);
            let pts = if target.as_ref().and_then(Key::role) == Some(from) {
                let y = a.center.1 - a.size.1 * 0.5;
                vec![
                    port,
                    port + V(35., 0.),
                    V(port.0 + 35., y - 30.),
                    V(a.center.0, y - 30.),
                    V(a.center.0, y),
                ]
            } else {
                vec![port, *last]
            };
            drawing.paths.push((pts, Kind::Call, false, true));
        }
        let bounds = self.bounds.clone();
        let owner = cx.entity_id();
        let handle = self.focus.get_or_insert_with(|| cx.focus_handle());
        let mut viewport = div()
            .id("board-viewport")
            .relative()
            .min_h_0()
            .flex_1()
            .overflow_hidden()
            .track_focus(handle)
            .focus_visible(move |s| s.border_color(p.focus).border(px(p.focus_width)))
            .tab_stop(true)
            .cursor_grab()
            .on_key_down(cx.listener(Desktop::board_keys))
            .on_scroll(cx.listener(move |s, e: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                let b = &mut s.board;
                let delta = vec2(e.delta.pixel_delta(px(18.)));
                let mut next = b.camera;
                let changed = if !e.delta.precise() || e.modifiers.platform || e.modifiers.control {
                    let anchor = vec2(e.position) - vec2(b.bounds.get().center());
                    next.zoom_by((delta.1 * 0.012).exp(), anchor);
                    // At the zoom limit, anchor arithmetic alone can round the pan.
                    next.zoom != b.camera.zoom
                } else {
                    next.pan = clamp_pan(next.pan + delta);
                    next.pan != b.camera.pan
                };
                if changed {
                    b.transition = None;
                    b.camera = next;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e, w, cx| s.board.begin(Grab::Pan, e, w, cx)),
            )
            .on_mouse_move(cx.listener(|s, e, _, cx| {
                if s.board.drag.is_some() {
                    s.board.update_drag(e, s.palette.experimental);
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Desktop::board_drop))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    if s.board.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .when(p.experimental, |v| v.child(print::field(p)))
            .child(
                canvas(
                    move |b, _, app| {
                        if bounds.replace(b).size != b.size {
                            // The first layout may include a project rail or an inspector.
                            // Recompute the transform on Desktop before the next input.
                            app.defer(move |app| app.notify(owner));
                        }
                    },
                    move |b, _, w, _| drawing.paint(b, p, w),
                )
                .absolute()
                .size_full(),
            );
        for (i, n) in scene.nodes.iter().enumerate() {
            viewport = viewport.child(draw::card(
                n,
                (i, z),
                (n.key == key).then_some(emphasis),
                all,
                target.as_ref() == Some(&n.key),
                p,
                cx,
            ));
        }
        viewport
            .when(
                matches!(
                    self.drag,
                    Some(Drag {
                        grab: Grab::Connect(_),
                        ..
                    })
                ),
                |el| {
                    el.child(
                        label(
                            "拖到角色设置委派，拖回自身设置链内自调用上限",
                            CAPTION,
                            p.accent,
                        )
                        .absolute()
                        .bottom_3()
                        .left_4()
                        .rounded(px(CONTROL_RADIUS))
                        .px_3()
                        .py_1()
                        .bg(p.card),
                    )
                },
            )
            .into_any_element()
    }
}
