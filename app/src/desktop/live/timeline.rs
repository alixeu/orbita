//! Both canvases use the same execution indexes. Tools and receipts remain
//! available as evidence, never as extra role invocations.
use super::*;
mod cut;
mod drawing;
mod history;
mod score;
use drawing::{Axis, Kind, Wire};
use history::History;
use orbita_app::engine::Event;

struct TrackHeader<'a> {
    hooks: &'a [usize],
    inspected: Option<usize>,
    track: usize,
    selected: bool,
}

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
    pending.retain(|scope, (link, _)| {
        !launched.contains(&(*scope, link.generation))
            && (link.generation.is_some() || !parents.contains_key(scope))
    });
    if pending.is_empty() {
        return nodes;
    }

    // Borrow projected IDs only for this snapshot. The journal page belongs
    // to the selected task and the first matching entry takes precedence.
    let projected: HashSet<_> = nodes.iter().map(|n| n.id.as_str()).collect();
    let mut page = HashMap::new();
    for (i, e) in run.events.iter().enumerate() {
        page.entry((run.id.as_str(), e.revision, e.id)).or_insert(i);
    }
    let mut queued = pending.into_iter().collect::<Vec<_>>();
    queued.sort_by_key(|(_, (_, e))| e.id);
    let mut additions = Vec::with_capacity(queued.len());
    let mut seen = HashSet::new();
    for (scope, (link, e)) in queued {
        let id = format!("{}:{}", link.task, e.id);
        if projected.contains(id.as_str()) || !seen.insert((scope.0, e.id)) {
            continue;
        }
        let parent = parents
            .get(&(scope.0, scope.1, link.parent_node.as_str()))
            .cloned();
        additions.push(Node {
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
            event: page.get(&(scope.0, scope.1, e.id)).copied(),
            attempt: 1,
        });
    }
    nodes.extend(additions);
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
    initiators: std::collections::HashMap<usize, usize>,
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
        let mut initiators = std::collections::HashMap::new();
        for (j, _) in nodes.iter().enumerate().filter(|(_, n)| n.kind == "hook") {
            let mut owner = facts.parent[j];
            for _ in 0..nodes.len() {
                let Some(i) = owner else { break };
                if nodes[i].kind == "agent" {
                    hooks[i].push(j);
                    initiators.insert(j, i);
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
            // Use the creation event, even when Node.event points at a later receipt.
            list.sort_by_key(|&j| {
                let n = &nodes[j];
                let event =
                    n.id.rsplit_once(':')
                        .filter(|(task, _)| !task.ends_with(":local"))
                        .and_then(|(_, id)| id.parse::<i64>().ok());
                (n.at, event, j)
            });
            list.dedup();
        }
        let graph = cache.resolve(nodes, &rows, &parents, &activated);
        Self {
            rows,
            hooks,
            initiators,
            activated,
            graph,
        }
    }
}

impl Lanes {
    // Receipt membership is many-to-many. A row chosen in the graph takes
    // precedence over the recorded initiator, regardless of timeline sorting.
    pub(super) fn execution_for(
        &self,
        nodes: &[Node],
        node: usize,
        origin: Option<&str>,
    ) -> Option<usize> {
        if nodes[node].kind != "hook" {
            return self.rows.contains(&node).then_some(node);
        }
        if let Some(id) = origin
            && let Some(&i) = self
                .rows
                .iter()
                .find(|&&i| nodes[i].id == id && self.hooks[i].contains(&node))
        {
            return Some(i);
        }
        if let Some(&i) = self.initiators.get(&node) {
            return Some(i);
        }
        let mut linked = self
            .rows
            .iter()
            .copied()
            .filter(|&i| self.hooks[i].contains(&node));
        let only = linked.next()?;
        linked.next().is_none().then_some(only)
    }

    pub(super) fn selected_row(
        &self,
        rows: &[usize],
        nodes: &[Node],
        selected: Option<(&str, Option<&str>)>,
    ) -> Option<usize> {
        let (id, origin) = selected?;
        let node = nodes.iter().position(|n| n.id == id)?;
        let execution = self.execution_for(nodes, node, origin)?;
        rows.iter().position(|&i| i == execution)
    }
}

fn cast_width(workspace: f32, scale: f32) -> f32 {
    (workspace * 0.31)
        .clamp(290. * scale, 344. * scale)
        .min(workspace * 0.44)
}

pub(super) fn score_tools_fit(workspace: f32, scale: f32) -> bool {
    cast_width(workspace, scale) >= 135. * scale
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

pub(super) fn todo_fill(n: &Node, fraction: f32, p: Palette) -> AnyElement {
    let fill = div().h_full().rounded_full().bg(p.ok);
    if working(n) {
        motion::TodoFill { fill, fraction }.into_any_element()
    } else {
        fill.w(relative(fraction)).into_any_element()
    }
}

fn timeline_metrics(identity: &records::Identity, print: bool) -> (Option<String>, Option<String>) {
    identity
        .card_metrics(print)
        .map(|(tokens, context)| (Some(tokens), context))
        .unwrap_or_default()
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
        if let Some(model) = data["model"].as_str() {
            lines.push(format!("模型 {model}"));
        }
        if let Some(level) = identity.thinking() {
            lines.push(format!("思考强度 {level}"));
        }
        let metrics = identity.metrics();
        if !metrics.is_empty() {
            lines.push(metrics);
        }
        let ended = self.model.run.as_ref().is_some_and(|r| r.terminal);
        if let Some((done, total)) = identity.plan_progress() {
            lines.push(format!("本次执行记录的计划 · {done}/{total}"));
        }
        for t in data["todos"].as_array().into_iter().flatten() {
            if let Some(text) = t["text"].as_str() {
                let state = records::plan_state(t["status"].as_str(), ended);
                lines.push(format!("{state}  {text}"));
            }
        }
        lines.join("\n")
    }

    pub(super) fn center_time(&mut self, lanes: &Lanes, nodes: &[Node], at: i64) {
        let history = History::new(
            self.model.run.as_ref().unwrap(),
            lanes,
            nodes,
            !self.model.pending(Page::Run).is_empty(),
        );
        let duration = history.last.saturating_sub(history.first).max(1);
        let span = (duration >> self.live.time_zoom).max(1);
        let time = at.saturating_sub(history.first);
        self.live.time_offset = (time - span / 2).clamp(0, duration - span) as f64;
    }

    pub(super) fn zoom_time(&mut self, key: &str) {
        let zoom = match key {
            "0" => 0,
            "-" => self.live.time_zoom.saturating_sub(1),
            _ => (self.live.time_zoom + 1).min(8),
        };
        let mut offset = 0;
        if self.palette.experimental
            && zoom > 0
            && let Some(run) = &self.model.run
        {
            let nodes = executions(run);
            let facts = Records::new(run, &nodes, None);
            let lanes = Lanes::cached(&nodes, &facts, &mut self.live.geometry);
            let history = History::new(
                run,
                &lanes,
                &nodes,
                !self.model.pending(Page::Run).is_empty(),
            );
            let duration = history.last.saturating_sub(history.first).max(1);
            let span = (duration >> zoom).max(1);
            let previous = (duration >> self.live.time_zoom).max(1);
            let start = (self.live.time_offset.round() as i64).clamp(0, duration - previous);
            let selected = self.live.time_selection();
            let focus = lanes
                .selected_row(&lanes.rows, &nodes, selected)
                .map(|k| nodes[lanes.rows[k]].at.saturating_sub(history.first))
                .filter(|at| (start..=start + previous).contains(at))
                .unwrap_or(start + previous / 2);
            offset = (focus - span / 2).clamp(0, duration - span);
        }
        if let Some(r) = &mut self.live.replay {
            r.playing = false;
        }
        self.live.time_zoom = zoom;
        self.live.time_offset = offset as f64;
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
        header: TrackHeader<'_>,
        axis: Axis,
        child: bool,
        activated: bool,
    ) -> Div {
        let TrackHeader {
            hooks,
            inspected,
            track,
            selected,
        } = header;
        let p = self.palette;
        let run = self.model.run.as_ref().unwrap();
        let Axis {
            left, text_scale, ..
        } = axis;
        let title = if p.experimental {
            self.execution_title(n, identity)
        } else if n.title.is_empty() {
            self.model
                .snapshot
                .as_ref()
                .and_then(|s| s.roles.iter().find(|r| r.id == n.role))
                .map(|r| &r.name)
                .filter(|s| !s.is_empty())
                .unwrap_or(&n.role)
                .clone()
        } else {
            n.title.clone()
        };
        let metrics = timeline_metrics(identity, p.experimental);
        let inset = if child { 34. } else { 9. };
        let hot = p.experimental
            && (selected || self.live.replay.is_none() && self.live.hover.as_ref() == Some(&n.id));
        let ink = if hot { p.panel } else { p.ink };
        let muted = if hot { p.panel } else { p.muted };
        let width = (left - inset - 10.).max(1.);
        let roomy = p.experimental && width >= 202. * text_scale;
        let side = (width - 173. * text_scale).clamp(40., 108. * text_scale);
        let number = roomy && track < 1000;
        let mut card = row()
            .relative()
            .gap(px(6.))
            .w(px(width))
            .when(!p.experimental, |s| {
                s.px(px(7.))
                    .h(px(axis.height - if run.terminal { 6. } else { 10. }))
                    .rounded(px(11.))
                    .border_1()
                    .when(activated, |s| s.border_dashed())
                    .border_color(if selected { p.focus } else { p.line })
                    .bg(if selected {
                        p.card.blend(p.soft)
                    } else {
                        p.card
                    })
                    .overflow_hidden()
                    .when(selected, |s| s.child(motion::SelectionMark(p.focus)))
                    .child(avatar(self.model.recording_face(&n.role), 26. * text_scale))
            })
            .when(p.experimental, |s| {
                let gutter = if number { 22. * text_scale } else { 8. };
                s.h(px(axis.height - 2.))
                    .pl(px(gutter))
                    .pr(px((width * 0.10).min(27.)))
                    .child(score::blade(hot, track % 2 == 0, p))
                    .when(activated, |s| {
                        s.child(
                            div()
                                .absolute()
                                .left(px(18.))
                                .right(px(24.))
                                .bottom(px(6.))
                                .border_b_2()
                                .border_dashed()
                                .border_color(ink),
                        )
                    })
                    .when(width > 115. * text_scale, |s| {
                        s.child(cut::strip(
                            self.model.recording_face(&n.role),
                            side,
                            axis.height - 12.,
                            hot,
                            p,
                        ))
                    })
                    .when(number, |s| {
                        s.child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(if track % 2 == 0 { 5. } else { 0. }))
                                .child(score::number(track, hot, p)),
                        )
                    })
            })
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        row()
                            .gap(px(4.))
                            .child(
                                label(
                                    title,
                                    if roomy && width >= 285. * text_scale {
                                        16.
                                    } else {
                                        BODY
                                    },
                                    ink,
                                )
                                .when(p.experimental, |s| s.italic())
                                .font_weight(if p.experimental {
                                    FontWeight::BLACK
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                            )
                            .when(!hooks.is_empty(), |s| {
                                let side = 16. * text_scale;
                                let icon = div().size(px(side)).flex_none().child(glyph(
                                    "orbita-hook",
                                    side,
                                    muted,
                                ));
                                if let Some(j) = inspected.filter(|j| hooks.contains(j)) {
                                    s.child(motion::enter(
                                        icon.rounded(px(5.)).bg(if hot {
                                            p.accent
                                        } else {
                                            p.soft
                                        }),
                                        ("inspected-hook", j),
                                        Entrance::Row,
                                    ))
                                } else {
                                    s.child(icon)
                                }
                            })
                            .when(
                                p.experimental || records::status_icon_visible(n, run.terminal),
                                |s| {
                                    if hot {
                                        s.child(row().bg(p.panel).child(activity_icon(
                                            n,
                                            14. * text_scale,
                                            p,
                                        )))
                                    } else {
                                        s.child(activity_icon(n, 14. * text_scale, p))
                                    }
                                },
                            ),
                    )
                    .when(
                        p.experimental && !identity.session.is_empty() && metrics.1.is_none(),
                        |s| {
                            s.child(
                                label(format!("#{}", compact_id(&identity.session)), 11., muted)
                                    .truncate(),
                            )
                        },
                    )
                    .when_some(metrics.0.clone(), |s, tokens| {
                        s.child(
                            label(
                                tokens,
                                if p.experimental {
                                    11.
                                } else {
                                    10. * text_scale
                                },
                                muted,
                            )
                            .truncate(),
                        )
                    })
                    .when_some(metrics.1.clone(), |s, context| {
                        s.child(
                            label(
                                context,
                                if p.experimental {
                                    11.
                                } else {
                                    10. * text_scale
                                },
                                muted,
                            )
                            .truncate(),
                        )
                    }),
            );
        if !run.terminal
            && let Some(fraction) = identity.progress_fraction(n)
        {
            card = card.child(
                div()
                    .absolute()
                    .bottom(px(2.))
                    .left(px(if roomy { side + 28. * text_scale } else { 12. }))
                    .right(px(if p.experimental { 30. } else { 12. }))
                    .h(px(3.))
                    .rounded_full()
                    .bg(p.line)
                    .child(todo_fill(n, fraction, p)),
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
                .when(p.experimental, |s| s.rounded(px(2.)).bg(p.panel))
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
                                        .when(!p.experimental, |s| s.rounded(px(2.)).bg(*color))
                                        .when(p.experimental, |s| {
                                            s.child(ink::ticket(*color, p.ink))
                                        }),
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
                            .when(!p.experimental, |s| s.bg(p.soft))
                            .child(if p.experimental {
                                row()
                                    .relative()
                                    .w(px(width))
                                    .justify_center()
                                    .child(ink::ticket(p.ink, p.accent_fill))
                                    .child(
                                        label(count, 10., p.panel).font_weight(FontWeight::BLACK),
                                    )
                            } else {
                                label(count, 10., p.accent)
                            })
                            .dropdown_menu(move |menu, _, _| {
                                let mut menu = menu.scrollable(true);
                                for (index, (name, action)) in choices.iter().enumerate() {
                                    let dispatch = dispatch.clone();
                                    let action = action.clone();
                                    let item = if p.experimental {
                                        let title = name.clone();
                                        PopupMenuItem::element(move |_, _| {
                                            row()
                                                .w_full()
                                                .min_w_0()
                                                .gap_2()
                                                .border_l_2()
                                                .border_color(p.accent_fill)
                                                .pl_1()
                                                .child(
                                                    row()
                                                        .relative()
                                                        .flex_none()
                                                        .px_2()
                                                        .py_1()
                                                        .child(ink::ticket(p.ink, p.accent_fill))
                                                        .child(
                                                            label(
                                                                format!("{:02}", index + 1),
                                                                CAPTION,
                                                                p.panel,
                                                            )
                                                            .font_weight(FontWeight::BLACK),
                                                        ),
                                                )
                                                .child(
                                                    label(title.clone(), BODY, p.ink)
                                                        .min_w_0()
                                                        .truncate(),
                                                )
                                        })
                                        .accessibility_label(name.clone())
                                    } else {
                                        PopupMenuItem::new(name.clone())
                                    };
                                    menu = menu.item(
                                        item.on_click(move |_, w, c| dispatch(&action, w, c)),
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
        focus: Option<(i64, i64)>,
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
                    label(
                        elapsed(at),
                        CAPTION,
                        if p.experimental { p.ink } else { p.muted },
                    )
                    .when(p.experimental, |s| s.font_weight(FontWeight::BOLD))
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
        if p.experimental {
            ticks = ticks.child(score::ruler(&grid, text_scale, p.ok));
            // Use the gap between the major ticks and the event markers.
            if let Some((from, to)) =
                focus.filter(|&(from, to)| from <= axis.end && to >= start && to >= from)
            {
                let x = axis.x(from);
                let width = axis.x(to) - x;
                ticks = ticks.child(ink::print(move |w, o, _, _| {
                    let origin = o + point(px(x), px(32. * text_scale));
                    if width > 0. {
                        ink::polygon(
                            w,
                            origin,
                            p.ok,
                            &[(0., 0.), (width, 0.), (width, 3.), (0., 3.)],
                        );
                    }
                    if from >= start {
                        ink::polygon(
                            w,
                            origin,
                            rgb(score::SCARLET).into(),
                            &[(-6., -8.), (6., -8.), (0., 4.)],
                        );
                    }
                }));
            }
        }
        let ticks = self.timeline_markers(ticks, axis, history, cx);
        if p.experimental {
            let legend = history.stopped.map_or_else(
                || "连线表示依赖 · 斜纹表示等待".into(),
                |at| format!("调度已取消 · {}", elapsed(at)),
            );
            let scale = row().id("timeline-scale")
                .flex_none().bg(p.panel).h(px(54. * text_scale))
                .border_b_2().border_color(p.accent_fill)
                .child(col().w(px(left)).px_1().flex_none()
                    .when(score_tools_fit(axis.width + left + 12., text_scale),|s| s.child(self.score_controls(axis,history,cx)))
                    .child(label(legend,11.,p.muted).px_2().truncate()
                        .id("score-legend").tooltip(tooltip("连线表示依赖，斜纹表示等待。放大后可横向滚动或按住 Shift 滚动。".into()))))
                .child(ticks);
            return (scale, grid);
        }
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
                            || "角色与任务 · 连线表示依赖".to_owned(),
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
        let pending = self.model.pending(Page::Run);
        let history = History::new(run, lanes, nodes, !pending.is_empty());
        let duration = history.last.saturating_sub(history.first).max(1);
        let span = (duration >> self.live.time_zoom).max(1);
        let limit = duration - span;
        let start = history
            .first
            .saturating_add((self.live.time_offset.round() as i64).min(limit));
        let left = if p.experimental {
            cast_width(workspace, text_scale)
        } else {
            (workspace * 0.27)
                .clamp(226. * text_scale, 272. * text_scale)
                .min(workspace * 0.48)
        };
        let axis = Axis {
            text_scale,
            start,
            end: start.saturating_add(span),
            left,
            width: (workspace - left - 12.).max(1.),
            height: (if p.experimental {
                if workspace < 1020. { 78. } else { 82. }
            } else if run.terminal {
                52.
            } else {
                64.
            } * text_scale)
                .ceil(),
            bar: (if p.experimental { 34. } else { 26. } * text_scale).ceil(),
        };
        let elapsed = |at: i64| stamp(at.saturating_sub(history.first));
        let mut rows = lanes.rows.clone();
        rows.sort_by_key(|&i| nodes[i].at);
        let selected_row = lanes.selected_row(&rows, nodes, self.live.time_selection());
        let banner = p.experimental.then(|| {
            self.time_banner(
                axis,
                &history,
                cut::Feature {
                    selected_row,
                    rows: &rows,
                    nodes,
                    facts,
                    height: if workspace < 1020. { 82. } else { 106. },
                },
                cx,
            )
        });
        let hovering = self
            .live
            .hover
            .as_ref()
            .filter(|_| self.live.replay.is_none());
        let hot = if p.experimental && hovering.is_none() {
            selected_row
        } else {
            hovering
                .or(self.live.inspect.as_ref())
                .and_then(|id| rows.iter().position(|&i| nodes[i].id == *id))
        };
        let focus = hot.map(|k| {
            let i = rows[k];
            (
                nodes[i].at,
                history.activity[i].finish.unwrap_or(nodes[i].at),
            )
        });
        let (scale, grid) = self.timeline_scale(axis, &history, focus, cx);
        let view = cx.entity_id();
        let scale = scale.when(history.ticking, |scale| {
            // A parked task may have no scheduler wakeup. Retain one redraw
            // timer only while this ruler is mounted, without polling the store.
            scale.child(
                canvas(
                    move |_, window, cx| {
                        window.with_global_id("timeline-clock".into(), |id, window| {
                            window.with_element_state(id, |previous, window| {
                                let subscription = previous.unwrap_or_else(|| {
                                    let start = move |cx: &App| {
                                        cx.spawn(async move |cx| {
                                            loop {
                                                cx.background_executor()
                                                    .timer(std::time::Duration::from_secs(1))
                                                    .await;
                                                cx.update(|cx| cx.notify(view));
                                            }
                                        })
                                    };
                                    let mut timer = window.is_visible().then(|| start(cx));
                                    window.observe_window_visibility(move |_, window, cx| {
                                        if window.is_visible() {
                                            timer.get_or_insert_with(|| start(cx));
                                            cx.notify(view);
                                        } else {
                                            timer = None;
                                        }
                                    })
                                });
                                ((), subscription)
                            })
                        })
                    },
                    |_, _, _, _| (),
                )
                .absolute(),
            )
        });

        let list = col()
            .id("timeline-rows")
            .relative()
            .track_scroll(&self.live.timeline_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let mut positions = vec![0; nodes.len()];
        for (k, &i) in rows.iter().enumerate() {
            positions[i] = k;
        }
        let mut items = Vec::with_capacity(rows.len() + history.decisions.len());
        let mut wires = Vec::new();
        let inspected = nodes
            .iter()
            .position(|n| self.live.inspect.as_ref() == Some(&n.id));
        for (k, &i) in rows.iter().enumerate() {
            let n = &nodes[i];
            let id = n.id.clone();
            let identity = &facts.ids[i];
            let activity = &history.activity[i];
            let (state, icon, tone) = status(&n.status, p);
            let selected = if p.experimental {
                selected_row == Some(k)
            } else {
                self.live.inspect.as_ref() == Some(&id)
            };
            let color = if p.experimental
                && (working(n) || n.status == "waiting" && activity.finish.is_some())
            {
                rgb(0x44edff).into()
            } else if !p.experimental && (run.terminal || n.status == "done") {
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
            let timing = match activity.finish {
                Some(end) if end >= n.at => {
                    let elapsed_seconds = end.saturating_sub(n.at);
                    let duration = if p.experimental {
                        score::duration(elapsed_seconds)
                    } else {
                        stamp(elapsed_seconds)
                    };
                    if n.end.is_none() && working(n) && !run.terminal {
                        format!("开始 {} · 已运行 {duration}", elapsed(n.at))
                    } else if p.experimental {
                        format!("执行 {} – {} · {duration}", elapsed(n.at), elapsed(end))
                    } else {
                        format!(
                            "开始 {} · 结束 {} · 时长 {duration}",
                            elapsed(n.at),
                            elapsed(end)
                        )
                    }
                }
                _ => format!("记录时间 {} · 暂无结束时间", elapsed(n.at)),
            };
            let relation = parent.map_or_else(
                || "无上游连线".to_owned(),
                |j| format!("依赖于 {} · {}", nodes[j].role, nodes[j].title),
            );
            let mut summary = format!(
                "{timing}\n{relation}\n{}",
                self.session_summary(n, facts, i)
            );
            // On the score, waits have their own stripe below the solid ink.
            // Classic keeps them behind the translucent interval.
            let end = activity.finish.unwrap_or(n.at);
            let interval = (n.at <= axis.end && end >= axis.start && end >= n.at)
                .then(|| (axis.x(n.at), axis.x(end) - axis.x(n.at)));
            let short = interval
                .filter(|&(_, width)| !p.experimental && width < 8. * text_scale)
                .map(|_| axis.x(if end <= axis.end { end } else { n.at }));
            let base = p.bg.alpha(1.);
            if let Some((x, width)) = interval.filter(|&(_, width)| !p.experimental && width > 0.) {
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
                if !p.experimental {
                    track = axis.wait(track, from, to, p.warn);
                }
                summary.push_str(&format!("\n等待  {} – {}", elapsed(from), elapsed(to)));
                if p.experimental && to >= from {
                    summary.push_str(&format!(" · {}", score::duration(to.saturating_sub(from))));
                }
            }
            if let Some((x, width)) = interval.filter(|_| !p.experimental) {
                let inside = width > 68. * text_scale;
                let caption = n
                    .title
                    .rsplit_once(" · ")
                    .filter(|(_, suffix)| suffix.starts_with("第 ") && suffix.ends_with(" 次"))
                    .map_or(n.title.as_str(), |(_, suffix)| suffix);
                if width > 0. {
                    track = track.child(
                        row()
                            .id(SharedString::from(format!("interval-{id}")))
                            .absolute()
                            .top(px((axis.height - axis.bar) / 2.))
                            .left(px(x))
                            .w(px(width))
                            .h(px(axis.bar))
                            .rounded(px(8.))
                            .when(width >= 2., |s| s.border_1())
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
                }
                if !inside {
                    // Only classic shares the caption line with wait stripes.
                    let mut before = x;
                    let mut after = axis.width - x - width;
                    for &(start, end) in &activity.waits {
                        if let Some((left, span)) = axis.span(start, end) {
                            if left < x {
                                before = before.min((x - left - span).max(0.));
                            }
                            if left + span > x + width {
                                after = after.min((left - x - width).max(0.));
                            }
                        }
                    }
                    let available = before.max(after) - 8.;
                    if available >= 24. * text_scale {
                        track = track.child(
                            label(caption.to_owned(), CAPTION, p.ink)
                                .bg(base)
                                .rounded(px(4.))
                                .px(px(2.))
                                .absolute()
                                .top(px((axis.height - CAPTION * 1.45 * text_scale) / 2.))
                                .max_w(px(available))
                                .truncate()
                                .when(after >= before, |s| s.left(px(x + width + 6.)))
                                .when(after < before, |s| s.right(px(axis.width - x + 6.))),
                        );
                    }
                }
            }
            if p.experimental {
                if let Some((x, width)) = interval {
                    let focused = hot == Some(k);
                    if focused {
                        track = track.child(score::registration(x, width, axis, p));
                    }
                    // The lower strip belongs to waits whenever this launch has one.
                    if activity.waits.is_empty() {
                        let range = match activity.finish {
                            Some(at)
                                if at >= n.at && n.end.is_none() && working(n) && !run.terminal =>
                            {
                                format!("{}  →  运行中", elapsed(n.at))
                            }
                            Some(at) if at >= n.at => {
                                format!("{}  →  {}", elapsed(n.at), elapsed(at))
                            }
                            _ if n.status == "queued" => format!("入队 {}", elapsed(n.at)),
                            _ => elapsed(n.at),
                        };
                        let size = (range.chars().count() as f32 * 7.5 + 16.) * text_scale;
                        // Leave the arrowheads at the ends of a handoff visible.
                        let origin = if axis.width - x - width >= size + 12.
                            && axis.width - x - width >= x
                        {
                            x + width + 12.
                        } else if x >= size + 12. {
                            x - size - 12.
                        } else {
                            (x + (width - size) * 0.5).clamp(0., (axis.width - size).max(0.))
                        };
                        track = track.child(
                            label(range, 11., if focused { p.ok } else { p.panel })
                                .absolute()
                                .left(px(origin))
                                .bottom_0()
                                .w(px(size.min(axis.width)))
                                .text_center()
                                .bg(if focused { p.panel } else { p.ink })
                                .font_weight(FontWeight::BOLD)
                                .truncate()
                                .text_ellipsis_middle(),
                        );
                    }
                    let mark = if n.status == "waiting" && activity.finish.is_some() {
                        score::Mark::Action
                    } else {
                        score::Mark::of(&n.status)
                    };
                    let event = score::EventMark {
                        mark,
                        icon,
                        hot: selected || focused,
                        arrival,
                        order: k,
                        has_wait: !activity.waits.is_empty(),
                        clipped: n.at < axis.start || end > axis.end,
                        key: SharedString::from(format!("timeline-post-{id}")),
                    };
                    track = event.paint(
                        track,
                        axis,
                        x,
                        width,
                        score::caption(n, activity.finish, state),
                        p,
                    );
                }
                // Keep off-screen attempts locatable after a zoom or horizontal pan.
                if end < axis.start || n.at > axis.end {
                    let earlier = end < axis.start;
                    let at = elapsed(if earlier { end } else { n.at });
                    let text = if earlier {
                        format!("← {at}  {state}")
                    } else {
                        format!("{state}  {at} →")
                    };
                    track = track.child(
                        label(text, CAPTION, p.panel)
                            .font_weight(FontWeight::BOLD)
                            .absolute()
                            .top(px((axis.height - CAPTION * 1.45 * text_scale) / 2.))
                            .max_w_full()
                            .truncate()
                            .bg(p.ink)
                            .px_1()
                            .when(earlier, |s| s.left_0())
                            .when(!earlier, |s| s.right_0()),
                    );
                }
                for &(from, to) in &activity.waits {
                    track = axis.wait_band(track, from, to, p.panel, activity.waits.len() == 1);
                }
            }
            for &j in &lanes.hooks[i] {
                summary.push('\n');
                summary.push_str(&facts.hook_summary(j, nodes));
            }
            let card = self.timeline_role(
                n,
                identity,
                TrackHeader {
                    hooks: &lanes.hooks[i],
                    inspected: inspected.filter(|_| selected_row == Some(k)),
                    track: k + 1,
                    selected,
                },
                axis,
                parent.is_some(),
                lanes.activated[i],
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
                    .focus(move |s| {
                        if p.experimental {
                            s.bg(p.accent_fill.opacity(0.12))
                        } else {
                            s.border_color(p.focus).bg(p.selected)
                        }
                    })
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
                    .when(!p.experimental, |s| {
                        s.bg(row_selection(p, selected))
                            .hover(move |s| s.bg(if selected { p.selected } else { p.hover }))
                    })
                    .when(p.experimental && (selected || hovering == Some(&id)), |s| {
                        s.bg(p.accent_fill.opacity(if selected { 0.13 } else { 0.06 }))
                    })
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
                    .relative()
                    .child(card)
                    .child(track)
                    .when_some(short, |lane, x| {
                        // The entire lane remains the single click and focus target.
                        // Center the pin on the real tick, outside the rail's clip.
                        lane.child(
                            row()
                                .absolute()
                                .top(px((axis.height - 32.) / 2.))
                                .left(px(axis.left + x - 12.))
                                .w(px(24.))
                                .h(px(32.))
                                .justify_center()
                                .child(
                                    div()
                                        .size(px(11.))
                                        .rounded_full()
                                        .border(px(2.))
                                        .border_color(base)
                                        .bg(color),
                                ),
                        )
                    }),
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
            if p.experimental {
                if duration > 0 {
                    track = axis.wait_band(track, request.at, at, p.panel, true);
                }
                if (start..=axis.end).contains(&at) {
                    let mark = score::EventMark {
                        mark: if answer.is_some() {
                            score::Mark::Complete
                        } else {
                            score::Mark::Pause
                        },
                        icon: if answer.is_some() { "check" } else { "clock-3" },
                        hot: open,
                        arrival: 1.,
                        order: rows.len() + k,
                        has_wait: duration > 0,
                        clipped: false,
                        key: SharedString::from(format!("decision-post-{}", request.id)),
                    };
                    track = mark.paint(track, axis, axis.x(at), 0., state.to_owned(), p);
                }
            } else if duration > 0 {
                track = axis.wait(track, request.at, at, color);
            }
            if !p.experimental && (start..=axis.end).contains(&at) {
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
                    .hover(move |s| {
                        s.bg(if p.experimental {
                            p.accent_fill.opacity(0.08)
                        } else {
                            p.hover
                        })
                    })
                    .focus(move |s| {
                        s.bg(if p.experimental {
                            p.accent_fill.opacity(0.15)
                        } else {
                            p.selected
                        })
                    })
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
                            .when(p.experimental, |s| {
                                s.relative().h(px(axis.height - 6.)).child(score::blade(
                                    open,
                                    k % 2 == 0,
                                    p,
                                ))
                            })
                            .child(label(
                                "◆",
                                16.,
                                if p.experimental && open {
                                    p.accent_fill
                                } else {
                                    color
                                },
                            ))
                            .child(
                                col()
                                    .min_w_0()
                                    .child(
                                        label(
                                            "用户决策",
                                            BODY,
                                            if p.experimental && open {
                                                p.panel
                                            } else {
                                                p.ink
                                            },
                                        )
                                        .when(p.experimental, |s| s.font_weight(FontWeight::BLACK))
                                        .truncate(),
                                    )
                                    .child(
                                        label(
                                            compact_id(&request.call),
                                            11.,
                                            if p.experimental && open {
                                                p.panel
                                            } else {
                                                p.muted
                                            },
                                        )
                                        .truncate(),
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
            .child(axis.wires(
                wires,
                items.len(),
                hot.map(|k| (k, nodes[rows[k]].id.clone())),
            ))
            .children(items);
        // Keep the ruler out of the vertically scrolling list. Horizontal pan
        // updates the one time range used by the ruler, bars and both wire ends.
        col()
            .id("timeline")
            .flex_1()
            .min_h_0()
            .children(banner)
            .child(scale)
            .child(if p.experimental {
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(cut::paper(left))
                    .when_some(
                        hot.map(|k| &nodes[rows[k]])
                            .filter(|n| (axis.start..=axis.end).contains(&n.at)),
                        |s, n| {
                            s.child(cut::Needle {
                                x: left + axis.x(n.at),
                                key: SharedString::from(format!("start-tick-{}", n.id)),
                            })
                        },
                    )
                    .child(list)
                    .child(cut::Sweep {
                        left,
                        zoom: self.live.time_zoom,
                    })
                    .into_any_element()
            } else {
                list.into_any_element()
            })
            .on_scroll(cx.listener(move |d, e: &ScrollEvent, _, cx| {
                let delta = e.delta.pixel_delta(px(22.));
                let dx = f32::from(if e.modifiers.shift && delta.x == px(0.) {
                    delta.y
                } else {
                    delta.x
                });
                if let Some(r) = &mut d.live.replay
                    && r.playing
                {
                    r.playing = false;
                    cx.notify();
                }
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
