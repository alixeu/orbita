//! Both canvases use the same execution indexes. Tools and receipts remain
//! available as evidence, never as extra role invocations.
use super::*;
mod drawing;
mod history;
use drawing::{Axis, Kind, Wire};
use history::History;
use orbita_app::engine::Event;

/// A mailbox row is a pending execution only until its launch or settlement.
/// Scope the lookup to a frozen task revision and assignment generation.
pub(super) fn executions(run: &orbita_app::engine::Run) -> Vec<Node> {
    use std::collections::{HashMap, HashSet};
    let mut nodes = trace::project(run);
    if run.terminal {
        return nodes;
    }
    let mut pending = HashMap::new();
    let mut launched = HashSet::new();
    let mut parents = HashMap::new();
    for link in run.context.links.iter() {
        let Some(e) = link.record.as_ref() else {
            continue;
        };
        if link.node.is_empty() || (link.task == run.id && run.context.revision != e.revision) {
            continue;
        }
        let scope = (link.task.as_str(), e.revision, link.node.as_str());
        match e.kind.as_str() {
            "orch_node_created" if link.status == "queued" && !link.parent_node.is_empty() => {
                pending.insert(scope, (link, e));
            }
            "orch_node_state" if link.status != "queued" => {
                pending.remove(&scope);
            }
            "pi_session" => {
                launched.insert((scope, link.generation));
                parents.insert(scope, format!("{}:{}", link.task, e.id));
            }
            _ => {}
        }
    }
    let mut queued = pending.into_iter().collect::<Vec<_>>();
    queued.sort_by_key(|(_, (_, e))| e.id);
    for (scope, (link, e)) in queued {
        if launched.contains(&(scope, link.generation))
            || parents.contains_key(&scope) && link.generation.is_none()
        {
            continue;
        }
        let id = format!("{}:{}", link.task, e.id);
        if nodes.iter().any(|n| n.id == id) {
            continue;
        }
        let parent = parents
            .get(&(scope.0, scope.1, link.parent_node.as_str()))
            .cloned();
        nodes.push(Node {
            id,
            parent,
            role: e.role.clone(),
            title: if e.title.is_empty() {
                e.role.clone()
            } else {
                e.title.clone()
            },
            kind: "event".into(),
            status: "queued".into(),
            at: e.at,
            end: None,
            detail: e.detail.clone(),
            event: run.events.iter().position(|item| item.id == e.id),
            attempt: 1,
        });
    }
    nodes
}

/// One geometry entry per live view. No titles, messages, statuses or session
/// identifiers are retained. An index change invalidates the remapped layout.
#[derive(Default)]
pub(super) struct Geometry {
    shape: Vec<(usize, Option<usize>, String)>,
    layout: Option<Rc<layout::Layout>>,
}
impl Geometry {
    fn resolve(
        &mut self,
        nodes: &[Node],
        rows: &[usize],
        parents: &[Option<usize>],
        activated: &[bool],
    ) -> Rc<layout::Layout> {
        let shape = |i: usize| if activated[i] { None } else { parents[i] };
        if let Some(graph) = &self.layout
            && graph.cards.len() == nodes.len()
            && self.shape.len() == rows.len()
            && self
                .shape
                .iter()
                .zip(rows)
                .all(|((index, parent, role), &i)| {
                    *index == i && *parent == shape(i) && *role == nodes[i].role
                })
        {
            return graph.clone();
        }
        let cards = rows
            .iter()
            .map(|&i| {
                let mut card = nodes[i].clone();
                card.parent = shape(i).map(|j| nodes[j].id.clone());
                card
            })
            .collect::<Vec<_>>();
        let compact = layout::Layout::new(&cards);
        let mut graph = layout::Layout {
            cards: vec![Rect::default(); nodes.len()],
            parents: vec![None; nodes.len()],
            w: compact.w,
            h: compact.h,
            ..Default::default()
        };
        for (k, &i) in rows.iter().enumerate() {
            graph.cards[i] = compact.cards[k];
            graph.parents[i] = compact.parents[k].map(|j| rows[j]);
        }
        graph.lanes = compact
            .lanes
            .into_iter()
            .map(|(i, r)| (rows[i], r))
            .collect();
        let graph = Rc::new(graph);
        *self = Self::default();
        if nodes.len() <= 8192 && rows.iter().map(|&i| nodes[i].role.len()).sum::<usize>() <= 262144
        {
            self.shape = rows
                .iter()
                .map(|&i| (i, shape(i), nodes[i].role.clone()))
                .collect();
            self.layout = Some(graph.clone());
        }
        graph
    }
}

pub(super) struct Lanes {
    pub rows: Vec<usize>,
    pub hooks: Vec<Vec<usize>>,
    pub activated: Vec<bool>,
    pub graph: Rc<layout::Layout>,
}
impl Lanes {
    pub fn cached(nodes: &[Node], facts: &Records, cache: &mut Geometry) -> Self {
        let rows: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                (n.kind == "agent" || (n.kind == "event" && n.status == "queued")).then_some(i)
            })
            .collect();
        let mut hooks = vec![vec![]; nodes.len()];
        let mut activated = vec![false; nodes.len()];
        let mut parents = facts.parent.clone();
        for &i in &rows {
            activated[i] = facts.ids[i].execution()["hook_only"] == true;
            if let Some(j) = facts.parent[i].filter(|&j| nodes[j].kind == "hook") {
                // A verified candidate review is work requested by the writer.
                // Keep the Hook as evidence. Plain Hook agents remain independent.
                let writer = facts.parent[j].filter(|&source| {
                    !activated[i]
                        && facts.ids[i].engine_review()
                        && facts.ids[i].receipt == facts.ids[j].receipt
                        && nodes[source].kind == "agent"
                        && !facts.ids[source].session.is_empty()
                        && facts.ids[source].session != facts.ids[i].session
                        && !facts.ids[i].session.is_empty()
                });
                activated[i] = writer.is_none();
                parents[i] = writer;
                hooks[i].push(j);
            } else if facts.ids[i].engine_review() {
                // A source session alone cannot establish a writer edge when
                // the matching review Hook is outside the loaded projection.
                activated[i] = true;
            }
        }
        for (j, _) in nodes.iter().enumerate().filter(|(_, n)| n.kind == "hook") {
            let mut owner = facts.parent[j];
            for _ in 0..nodes.len() {
                let Some(i) = owner else { break };
                if nodes[i].kind == "agent" {
                    hooks[i].push(j);
                    break;
                }
                owner = facts.parent[i];
            }
        }
        let triggers: std::collections::HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.kind == "hook")
            .map(|(i, n)| (facts.ids[i].trigger.as_deref().unwrap_or(n.id.as_str()), i))
            .collect();
        for &i in &rows {
            if let Some((task, _)) = nodes[i].id.rsplit_once(':') {
                for hook in facts.ids[i].execution()["hooks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let Some(id) = hook["id"].as_i64()
                        && let Some(&j) = triggers.get(format!("{task}:{id}").as_str())
                    {
                        hooks[i].push(j);
                    }
                }
            }
        }
        for list in &mut hooks {
            list.sort_by_key(|&j| (nodes[j].at, j));
            list.dedup();
        }
        let graph = cache.resolve(nodes, &rows, &parents, &activated);
        Self {
            rows,
            hooks,
            activated,
            graph,
        }
    }
}

pub(super) fn tooltip(text: String) -> impl Fn(&mut Window, &mut App) -> AnyView {
    move |window, cx| gpui_component::tooltip::Tooltip::new(text.clone()).build(window, cx)
}

pub(super) fn working(n: &Node) -> bool {
    matches!(
        n.status.as_str(),
        "running" | "tool" | "thinking" | "replying"
    )
}

pub(super) fn activity_icon(n: &Node, size: f32, p: Palette) -> AnyElement {
    let (state, icon, color) = status(&n.status, p);
    motion::ActivityIcon {
        state,
        icon,
        size,
        color,
    }
    .into_any_element()
}

pub(super) fn todo_fill(n: &Node, done: usize, total: usize, p: Palette) -> AnyElement {
    let fraction = done as f32 / total as f32;
    let fill = div().h_full().rounded_full().bg(p.ok);
    if working(n) {
        motion::TodoFill { fill, fraction }.into_any_element()
    } else {
        fill.w(relative(fraction)).into_any_element()
    }
}

impl Desktop {
    pub(super) fn session_summary(&self, n: &Node, facts: &Records, i: usize) -> String {
        let identity = &facts.ids[i];
        let data = identity.execution();
        let mut lines = vec![
            format!(
                "{} · {} · {}",
                n.role,
                n.title,
                status(&n.status, self.palette).0
            ),
            format!(
                "会话 {} · {} – {}",
                facts.id(i, n),
                stamp(n.at.saturating_sub(facts.start)),
                n.end
                    .map(|at| stamp(at.saturating_sub(facts.start)))
                    .unwrap_or_else(|| "…".into())
            ),
        ];
        for (name, key) in [("模型", "model"), ("思考", "thinking")] {
            if let Some(v) = data[key].as_str() {
                lines.push(format!("{name} {v}"));
            }
        }
        let metrics = identity.metrics();
        if !metrics.is_empty() {
            lines.push(metrics);
        }
        let ended = self.model.run.as_ref().is_some_and(|r| r.terminal);
        if let Some((done, total)) = identity.plan_progress() {
            lines.push(if ended {
                "任务清单".into()
            } else {
                format!("任务清单 · {done}/{total}")
            });
        }
        for t in data["todos"].as_array().into_iter().flatten() {
            if let Some(text) = t["text"].as_str() {
                let state = match t["status"].as_str() {
                    Some("completed") if ended => "已完成",
                    Some("completed") => "✓ 已完成",
                    Some("in_progress") => "◉ 进行中",
                    _ => "○ 待办",
                };
                lines.push(format!("{state}  {text}"));
            }
        }
        lines.join("\n")
    }

    pub(super) fn timeline_controls(&self, cx: &Context<Self>) -> AnyElement {
        let mut tools = row().flex_1().justify_end().gap(px(2.));
        for (key, delta, icon) in [("-", -1, "minus"), ("0", 0, ""), ("+", 1, "plus")] {
            let id = format!("timeline-zoom-{delta}");
            let control = if delta == 0 {
                button(id, "全程", self.palette, false)
                    .px(px(6.))
                    .bg(transparent_black())
            } else {
                live_icon(
                    id,
                    icon,
                    if delta < 0 {
                        "缩小时间轴"
                    } else {
                        "放大时间轴"
                    },
                    self.palette,
                )
            };
            tools = tools.child(control.on_click(cx.listener(move |d, _, window, cx| {
                d.live_key(key, window, cx);
            })));
        }
        tools.into_any_element()
    }
    fn timeline_role(
        &self,
        n: &Node,
        identity: &records::Identity,
        hooks: &[usize],
        inspected: Option<usize>,
        axis: Axis,
        child: bool,
    ) -> Div {
        let p = self.palette;
        let run = self.model.run.as_ref().unwrap();
        let selected = self.live.inspect.as_ref() == Some(&n.id);
        let Axis {
            left, text_scale, ..
        } = axis;
        let role = self
            .model
            .snapshot
            .as_ref()
            .and_then(|s| s.roles.iter().find(|r| r.id == n.role))
            .map(|r| &r.name)
            .filter(|s| !s.is_empty())
            .unwrap_or(&n.role);
        // The compact lane leaves little room once the avatar and hook badge
        // are present. Distinguish repeated roles by their assigned task.
        let compact = left < 250. * text_scale && role.chars().count() > 11 && !n.title.is_empty();
        let title = if compact && n.title != *role {
            format!("{} · {role}", n.title)
        } else if role.is_empty() {
            n.title.clone()
        } else {
            role.clone()
        };
        let metrics = identity.metrics();
        let subtitle = if metrics.is_empty() {
            compact_id(&identity.session)
        } else {
            metrics
        };
        let inset = if child { 34. } else { 9. };
        let mut card = row()
            .relative()
            .gap(px(6.))
            .px(px(7.))
            .w(px((left - inset - 10.).max(1.)))
            .h(px(axis.height - 10.))
            .rounded(px(11.))
            .border_1()
            .border_color(if selected { p.focus } else { p.line })
            .bg(if selected {
                p.card.blend(p.soft)
            } else {
                p.card
            })
            .overflow_hidden()
            .when(selected, |s| s.child(motion::SelectionMark(p.focus)))
            .child(avatar(self.model.recording_face(&n.role), 26. * text_scale))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        row()
                            .gap(px(4.))
                            .child(
                                label(title, BODY, p.ink)
                                    .font_weight(FontWeight::MEDIUM)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate(),
                            )
                            .when(!hooks.is_empty(), |s| {
                                let icon = label("🎣", CAPTION, p.muted).flex_none();
                                if let Some(j) = inspected.filter(|j| hooks.contains(j)) {
                                    s.child(motion::enter(
                                        icon.rounded(px(5.)).bg(p.soft),
                                        ("inspected-hook", j),
                                        Entrance::Row,
                                    ))
                                } else {
                                    s.child(icon)
                                }
                            })
                            .when(!run.terminal, |s| {
                                s.child(activity_icon(n, 14. * text_scale, p))
                            }),
                    )
                    .when(!subtitle.is_empty(), |s| {
                        s.child(label(subtitle, 11., p.muted).truncate())
                    }),
            );
        if !run.terminal
            && let Some((done, total)) = identity.plan_progress()
        {
            card = card.child(
                div()
                    .absolute()
                    .bottom(px(2.))
                    .left(px(12.))
                    .right(px(12.))
                    .h(px(3.))
                    .rounded_full()
                    .bg(p.line)
                    .child(todo_fill(n, done, total, p)),
            );
        }

        row()
            .w(px(left))
            .pl(px(inset))
            .flex_none()
            .child(if selected {
                motion::enter(card, "selected-role", Entrance::Row)
            } else {
                card.into_any_element()
            })
    }

    fn timeline_event(&self, event: &Event) -> Action {
        Action::Tracking(Command::OpenEvent {
            task: self.model.run.as_ref().unwrap().id.clone(),
            revision: event.revision,
            event: event.id,
        })
    }

    fn timeline_markers(
        &self,
        mut ticks: Div,
        axis: Axis,
        history: &History,
        cx: &Context<Self>,
    ) -> Div {
        use gpui_component::{
            Sizable,
            button::{Button, ButtonVariants},
            menu::{DropdownMenu, PopupMenuItem},
        };
        let p = self.palette;
        // Group by actual hit boxes after clamping at the viewport edges.
        // The menu preserves each event's exact time and journal identity.
        let width = (26. * axis.text_scale).min(axis.width);
        let left = |e: &Event| (axis.x(e.at) - width / 2.).clamp(0., axis.width - width);
        let run = self.model.run.as_ref().unwrap();
        let mut markers = run
            .context
            .links
            .iter()
            .filter(|link| link.task == run.id)
            .filter_map(|link| link.record.as_ref())
            .filter(|event| (axis.start..=axis.end).contains(&event.at))
            .filter_map(|event| {
                let (name, color) = match event.kind.as_str() {
                    "orch_message_delivery" => ("消息投递", p.accent),
                    "agent_reply" => ("会话回复", p.accent),
                    "workflow_result_returned" | "subtask_accepted" => ("结果回传", p.ok),
                    "decision_partial" => ("部分答复", p.warn),
                    "workflow_stopped" => ("调度已取消", p.muted),
                    _ => return None,
                };
                let at = stamp(event.at.saturating_sub(history.first));
                let mut text = format!("#{} · {at} · {name}", event.id);
                if !event.session.is_empty() {
                    text.push_str(&format!(" · {}", compact_id(&event.session)));
                }
                Some((event, text, color))
            })
            .collect::<Vec<_>>();
        markers.sort_by_key(|(e, ..)| (e.at, e.id));
        let mut remaining = markers.as_slice();
        while let Some((first, title, color)) = remaining.first() {
            let x = left(first);
            let count = remaining.partition_point(|(e, ..)| left(e) < x + width);
            let group = &remaining[..count];
            remaining = &remaining[count..];
            let anchor = div().absolute().left(px(x)).bottom_0().w(px(width));
            let button = Button::new(("timeline-event", first.id as u64))
                .ghost()
                .xsmall()
                .p_0()
                .w(px(width))
                .h(px(17. * axis.text_scale));
            if group.len() == 1 {
                let offset = (axis.x(first.at) - x - 3.).clamp(0., (width - 6.).max(0.));
                ticks = ticks.child(
                    anchor.child(
                        button
                            .accessibility_label(title.clone())
                            .tooltip(title.clone())
                            .child(
                                div().relative().w(px(width)).h(px(8.)).child(
                                    div()
                                        .absolute()
                                        .left(px(offset))
                                        .w(px(6.))
                                        .h_full()
                                        .rounded(px(2.))
                                        .bg(*color),
                                ),
                            )
                            .on_click(Desktop::on_click(cx, self.timeline_event(first))),
                    ),
                );
            } else {
                let title = format!("查看 {} 条事件", group.len());
                let count = if group.len() > 99 {
                    "99+".to_owned()
                } else {
                    group.len().to_string()
                };
                let choices: Vec<_> = group
                    .iter()
                    .map(|(event, name, _)| (name.clone(), self.timeline_event(event)))
                    .collect();
                let dispatch = Rc::new(
                    cx.listener(|d, action: &Action, w, c| d.dispatch(action.clone(), w, c)),
                );
                ticks = ticks.child(
                    anchor.child(
                        button
                            .accessibility_label(title.clone())
                            .tooltip(title)
                            .bg(p.soft)
                            .child(label(count, 10., p.accent))
                            .dropdown_menu(move |menu, _, _| {
                                let mut menu = menu.scrollable(true);
                                for (name, action) in &choices {
                                    let dispatch = dispatch.clone();
                                    let action = action.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(name.clone())
                                            .on_click(move |_, w, c| dispatch(&action, w, c)),
                                    );
                                }
                                menu
                            }),
                    ),
                );
            }
        }
        ticks
    }

    fn timeline_scale(
        &self,
        axis: Axis,
        history: &History,
        cx: &Context<Self>,
    ) -> (Stateful<Div>, Vec<f32>) {
        let p = self.palette;
        let Axis {
            start,
            left,
            text_scale,
            ..
        } = axis;
        let span = (axis.end - start).max(1);
        let duration = history.last.saturating_sub(history.first);
        let elapsed = |at: i64| stamp(at.saturating_sub(history.first));
        let label_width = (stamp(duration).len() as f32 * 8. + 34.) * text_scale;
        let count = span.min(((axis.width / label_width) as i64 - 1).clamp(1, 12));
        let mut grid = Vec::new();
        let mut ticks = div()
            .relative()
            .flex_1()
            .h_full()
            .mr(px(12.))
            .overflow_hidden();
        for k in 0..=count {
            if k > 0 && history.first == history.last {
                break;
            }
            let t = (span / count) * k + (span % count) * k / count;
            let at = start.saturating_add(t);
            let x = axis.x(at);
            grid.push(x);
            if k == 0 || axis.width >= 2. * label_width {
                ticks = ticks.child(
                    label(elapsed(at), CAPTION, p.muted)
                        .absolute()
                        .top(px(4.))
                        .whitespace_nowrap()
                        .when(k == 0, |s| s.left_0())
                        .when(k > 0 && k < count, |s| {
                            s.left(px(x - label_width / 2.))
                                .w(px(label_width))
                                .text_center()
                        })
                        .when(k == count, |s| s.right_0()),
                );
            }
        }
        let ticks = self.timeline_markers(ticks, axis, history, cx);
        let scale = row()
            .id("timeline-scale")
            .h(px(30. * text_scale + 12.))
            .bg(p.panel)
            .flex_none()
            .border_b_1()
            .border_color(p.line)
            .child(
                row().w(px(left)).flex_none().pl_3().pr_2().gap_2().child(
                    label(
                        history.stopped.map_or_else(
                            || "角色与任务".to_owned(),
                            |at| format!("调度已取消 · {}", elapsed(at)),
                        ),
                        CAPTION,
                        p.muted,
                    )
                    .font_weight(FontWeight::MEDIUM)
                    .truncate(),
                ),
            )
            .child(ticks);

        (scale, grid)
    }

    pub(super) fn timeline(
        &self,
        lanes: &Lanes,
        nodes: &[Node],
        facts: &Records,
        workspace: f32,
        text_scale: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let run = self.model.run.as_ref().unwrap();
        let history = History::new(run, lanes, nodes);
        let duration = history.last.saturating_sub(history.first).max(1);
        let span = (duration >> self.live.time_zoom).max(1);
        let limit = duration - span;
        let start = history
            .first
            .saturating_add((self.live.time_offset.round() as i64).min(limit));
        let left = (workspace * 0.27)
            .clamp(226. * text_scale, 272. * text_scale)
            .min(workspace * 0.48);
        let axis = Axis {
            text_scale,
            start,
            end: start.saturating_add(span),
            left,
            width: (workspace - left - 12.).max(1.),
            height: (64. * text_scale).ceil(),
            bar: (26. * text_scale).ceil(),
        };
        let elapsed = |at: i64| stamp(at.saturating_sub(history.first));
        let (scale, grid) = self.timeline_scale(axis, &history, cx);

        let list = col()
            .id("timeline-rows")
            .relative()
            .track_scroll(&self.live.timeline_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let mut rows = lanes.rows.clone();
        rows.sort_by_key(|&i| nodes[i].at);
        let mut positions = vec![0; nodes.len()];
        for (k, &i) in rows.iter().enumerate() {
            positions[i] = k;
        }
        let mut items = Vec::with_capacity(rows.len() + history.decisions.len());
        let mut wires = Vec::new();
        let inspected = nodes
            .iter()
            .position(|n| self.live.inspect.as_ref() == Some(&n.id));
        let mut hot = None;
        for (k, &i) in rows.iter().enumerate() {
            let n = &nodes[i];
            let id = n.id.clone();
            let identity = &facts.ids[i];
            let activity = &history.activity[i];
            let (_, _, tone) = status(&n.status, p);
            let selected = self.live.inspect.as_ref() == Some(&id);
            if self.live.hover.as_ref().or(self.live.inspect.as_ref()) == Some(&id) {
                hot = Some(k)
            }
            let color = if run.terminal || n.status == "done" {
                p.accent
            } else {
                tone
            };
            let parent = lanes.graph.parents[i];
            let arrival = self.live.arrival(&id);
            if let Some(j) = parent {
                let color = color.opacity(arrival);
                let from = positions[j];
                wires.push(Wire {
                    from,
                    to: k,
                    kind: Kind::Branch,
                    color,
                });
                let sent = history.activity[j].finish.unwrap_or(n.at).min(n.at);
                wires.push(Wire {
                    from,
                    to: k,
                    kind: Kind::Flow {
                        sent,
                        received: n.at,
                        returning: false,
                    },
                    color,
                });
            }

            let mut track = axis.rail(&grid, p);
            let mut summary = self.session_summary(n, facts, i);
            // Mask the dependency layer, then paint recorded wait stripes
            // and the translucent interval above it in their original order.
            let interval = axis.span(n.at, activity.finish.unwrap_or(n.at));
            let base = p.bg.alpha(1.);
            if let Some((x, width)) = interval {
                track = track.child(
                    div()
                        .absolute()
                        .top(px((axis.height - axis.bar) / 2.))
                        .left(px(x))
                        .w(px(width))
                        .h(px(axis.bar))
                        .rounded(px(8.))
                        .bg(base),
                );
            }
            for &(from, to) in &activity.waits {
                track = axis.wait(track, from, to, p.warn);
                summary.push_str(&format!("\n等待  {} – {}", elapsed(from), elapsed(to)));
            }
            if let Some((x, width)) = interval {
                let inside = width > 68. * text_scale;
                let caption = n
                    .title
                    .rsplit_once(" · ")
                    .filter(|(_, suffix)| suffix.starts_with("第 ") && suffix.ends_with(" 次"))
                    .map_or(n.title.as_str(), |(_, suffix)| suffix);
                track = track.child(
                    row()
                        .id(SharedString::from(format!("interval-{id}")))
                        .absolute()
                        .top(px((axis.height - axis.bar) / 2.))
                        .left(px(x))
                        .w(px(width))
                        .h(px(axis.bar))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if selected {
                            p.focus
                        } else {
                            color.opacity(0.55)
                        })
                        .bg(if width < 8. {
                            Background::from(color.opacity(0.78))
                        } else {
                            linear_gradient(
                                90.,
                                linear_color_stop(
                                    color.opacity(if selected { 0.30 } else { 0.20 }),
                                    0.,
                                ),
                                linear_color_stop(color.opacity(0.10), 1.),
                            )
                        })
                        .overflow_hidden()
                        .when(inside, |s| {
                            s.child(
                                label(caption.to_owned(), CAPTION, p.ink)
                                    .px(px(7.))
                                    .truncate(),
                            )
                        }),
                );
                if !inside {
                    let after = axis.width - x - width;
                    track = track.child(
                        label(n.title.clone(), CAPTION, p.ink)
                            .bg(base)
                            .rounded(px(4.))
                            .px(px(2.))
                            .absolute()
                            .top(px((axis.height - CAPTION * 1.45 * text_scale) / 2.))
                            .max_w(px((after.max(x) - 8.).max(0.)))
                            .truncate()
                            .when(after >= x, |s| s.left(px(x + width + 6.)))
                            .when(after < x, |s| s.right(px(axis.width - x + 6.))),
                    );
                }
            }
            for &j in &lanes.hooks[i] {
                summary.push('\n');
                summary.push_str(&facts.hook_summary(j, nodes));
            }
            let card = self.timeline_role(
                n,
                identity,
                &lanes.hooks[i],
                inspected,
                axis,
                parent.is_some(),
            );
            let key = id.clone();
            let hover = id.clone();
            items.push(
                row()
                    .id(SharedString::from(format!("lane-{id}")))
                    .opacity(0.55 + 0.45 * arrival)
                    .role(Role::Button)
                    .aria_label(summary.clone())
                    .track_focus(&self.live.focus[&id].0)
                    .focus(move |s| s.border_color(p.focus).bg(p.selected))
                    .on_key_down(cx.listener(move |d, event: &KeyDownEvent, w, c| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            c.stop_propagation();
                            d.open_execution(key.clone(), w, c);
                        }
                    }))
                    .w_full()
                    .h(px(axis.height))
                    .flex_none()
                    .cursor_pointer()
                    .bg(row_selection(p, selected))
                    .hover(move |s| s.bg(if selected { p.selected } else { p.hover }))
                    .on_hover(cx.listener(move |d, inside: &bool, _, c| {
                        if *inside {
                            d.live.hover = Some(hover.clone())
                        } else if d.live.hover.as_ref() == Some(&hover) {
                            d.live.hover = None
                        }
                        c.notify();
                    }))
                    .tooltip(tooltip(summary))
                    .on_click(cx.listener(move |d, _, w, c| d.open_execution(id.clone(), w, c)))
                    .child(card)
                    .child(track),
            );
        }
        for &(child, parent, received) in &history.returns {
            let sent = history.activity[child]
                .finish
                .unwrap_or(received)
                .min(received);
            wires.push(Wire {
                from: positions[child],
                to: positions[parent],
                kind: Kind::Flow {
                    sent,
                    received,
                    returning: true,
                },
                color: p.ok,
            });
        }
        let pending = self.model.pending(Page::Run);
        for (k, decision) in history.decisions.iter().enumerate() {
            let request = decision.request;
            let answer = decision.answer;
            let receipt = answer.unwrap_or(request);
            let current = request.revision == run.context.revision;
            let open = current
                && !run.terminal
                && history.stopped.is_none()
                && answer.is_none()
                && pending.iter().any(|r| r.id == request.call);
            let stopped = history
                .stopped
                .filter(|&at| current && at >= request.at && answer.is_none());
            let at = answer.map(|e| e.at).or(stopped).unwrap_or(if open {
                history.last
            } else {
                request.at
            });
            let state = if answer.is_some() {
                "已答复"
            } else if stopped.is_some() {
                "已停止"
            } else if open {
                "等待决策"
            } else {
                "决策请求"
            };
            let color = if stopped.is_some() { p.muted } else { p.warn };
            let duration = at.saturating_sub(request.at);
            let text = if duration > 0 {
                format!("{state} · {}", stamp(duration))
            } else {
                state.to_owned()
            };
            let detail = run
                .events
                .iter()
                .find(|e| e.id == receipt.id && e.revision == receipt.revision)
                .map(|e| e.detail.as_str())
                .unwrap_or(&request.detail);
            let title = format!(
                "用户决策 · {text} · {} · #{}\n{}",
                elapsed(at),
                receipt.id,
                detail
            );
            let mut track = axis.rail(&grid, p);
            if duration > 0 {
                track = axis.wait(track, request.at, at, color);
            }
            if (start..=axis.end).contains(&at) {
                let x = axis.x(at);
                let before = x > axis.width / 2.;
                track = track
                    .child(
                        label("◆", 16., color)
                            .absolute()
                            .top(px((axis.height - 23. * text_scale) / 2.))
                            .left(px((x - 8. * text_scale)
                                .clamp(0., (axis.width - 16. * text_scale).max(0.)))),
                    )
                    .child(
                        label(text, 12., color)
                            .absolute()
                            .top(px((axis.height - 24. * text_scale) / 2.))
                            .rounded(px(7.))
                            .bg(p.card)
                            .px_2()
                            .py(px(3. * text_scale))
                            .max_w(px((x.max(axis.width - x) - 13. * text_scale).max(1.)))
                            .truncate()
                            .when(before, |s| s.right(px(axis.width - x + 12. * text_scale)))
                            .when(!before, |s| s.left(px(x + 12. * text_scale))),
                    );
            }
            if let Some(i) = decision.owner {
                let from = positions[i];
                let to = rows.len() + k;
                wires.push(Wire {
                    from,
                    to,
                    kind: Kind::Branch,
                    color,
                });
                wires.push(Wire {
                    from,
                    to,
                    kind: Kind::Flow {
                        sent: request.at,
                        received: request.at,
                        returning: false,
                    },
                    color,
                });
                if answer.is_some() {
                    wires.push(Wire {
                        from: to,
                        to: from,
                        kind: Kind::Flow {
                            sent: at,
                            received: at,
                            returning: true,
                        },
                        color,
                    });
                }
            }
            let action = self.timeline_event(receipt);
            let task = run.id.clone();
            let revision = request.revision;
            let call = request.call.clone();
            let activate = move |d: &mut Desktop, w: &mut Window, c: &mut Context<Desktop>| {
                // A pending request may be older than the loaded journal. Re-resolve
                // its exact ID against the current form, independent of event paging.
                if open
                    && d.model.run.as_ref().is_some_and(|r| {
                        r.id == task
                            && !r.terminal
                            && !r.context.read_only
                            && r.context.revision == revision
                    })
                    && d.model.busy().is_none()
                    && let Some(i) = d.model.pending(Page::Run).iter().position(|r| r.id == call)
                {
                    d.dispatch(Action::Go(Page::Decision), w, c);
                    if i != 0 && d.model.page == Page::Decision {
                        d.dispatch(Action::Request(i), w, c);
                    }
                } else {
                    d.dispatch(action.clone(), w, c);
                }
            };
            let key = activate.clone();
            items.push(
                row()
                    .id(("timeline-decision", request.id as u64))
                    .role(Role::Button)
                    .focusable()
                    .tab_stop(true)
                    .aria_label(title.clone())
                    .tooltip(tooltip(title))
                    .w_full()
                    .h(px(axis.height))
                    .flex_none()
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .focus(move |s| s.bg(p.selected))
                    .on_key_down(cx.listener(move |d, e: &KeyDownEvent, w, c| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                            c.stop_propagation();
                            key(d, w, c);
                        }
                    }))
                    .on_click(cx.listener(move |d, _, w, c| activate(d, w, c)))
                    .child(
                        row()
                            .w(px(left))
                            .flex_none()
                            .pl(px(34.))
                            .pr_2()
                            .gap_2()
                            .child(label("◆", 16., color))
                            .child(
                                col()
                                    .min_w_0()
                                    .child(label("用户决策", BODY, p.ink).truncate())
                                    .child(
                                        label(compact_id(&request.call), 11., p.muted).truncate(),
                                    ),
                            ),
                    )
                    .child(track),
            );
        }
        // Paint dependencies first so neither curves nor return strokes can
        // cross the opaque interval captions. Keep child zero even without wires
        // so keyboard navigation always targets the same scroll indices.
        let list = list
            .child(axis.wires(wires, items.len(), hot))
            .children(items);
        // Keep the ruler out of the vertically scrolling list. Horizontal pan
        // updates the one time range used by the ruler, bars and both wire ends.
        col()
            .id("timeline")
            .flex_1()
            .min_h_0()
            .child(scale)
            .child(list)
            .on_scroll(cx.listener(move |d, e: &ScrollEvent, _, cx| {
                let delta = e.delta.pixel_delta(px(22.));
                let dx = f32::from(if e.modifiers.shift && delta.x == px(0.) {
                    delta.y
                } else {
                    delta.x
                });
                if dx != 0. && limit > 0 {
                    d.live.time_offset = (d.live.time_offset
                        - f64::from(dx) * span as f64 / f64::from(axis.width))
                    .clamp(0., limit as f64);
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }
}
