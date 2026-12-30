use super::*;
use crate::model::studio::{Design, rules};
use std::collections::HashMap;

#[derive(Clone, Copy)]
enum Node {
    Role(usize),
    Trigger(bool),
}
type Wire = ((f32, f32), (f32, f32), bool);

#[derive(Default, Clone)]
pub(super) struct Mini {
    nodes: Vec<(Node, f32, f32, usize)>,
    wires: Vec<Wire>,
    height: f32,
}
impl Mini {
    pub(super) fn project(d: &Design) -> Self {
        let ids = d.ids();
        let mut nodes: Vec<_> = ids.iter().map(|id| Node::Role(d.face(id))).collect();
        let index: HashMap<_, _> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        let Some(&root) = index.get(d.entry()) else {
            return Self::default();
        };
        let mut edges = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            for target in d.related_targets(id) {
                if let Some(&j) = index.get(target.as_str()) {
                    edges.push((i, j, false));
                }
            }
        }
        for h in d.hooks() {
            if rules::raw(d, &h)["enabled"] == false {
                continue;
            }
            let Some(&from) = index.get(h.role.as_str()) else {
                continue;
            };
            let next = nodes.len();
            let agent = h.handler.strip_prefix("agent:");
            nodes.push(Node::Trigger(agent.is_some()));
            edges.push((from, next, true));
            if let Some(&to) = agent.and_then(|id| index.get(id)) {
                edges.push((next, to, true))
            }
        }
        let mut degree = vec![0; nodes.len()];
        for &(i, j, _) in &edges {
            degree[i] += 1;
            degree[j] += 1;
        }
        // Bound the thumbnail independently of the size of the editor graph.
        // Prefer direct descendants while keeping both roles and Hooks visible.
        let mut columns = vec![vec![root]];
        let mut used = vec![false; nodes.len()];
        used[root] = true;
        while columns.len() < 5 {
            let prev = columns.last().unwrap();
            let mut candidates: Vec<_> = (0..nodes.len()).filter(|&i| !used[i]).collect();
            if candidates.is_empty() {
                break;
            }
            let mut priority = vec![0; nodes.len()];
            for &(i, j, _) in &edges {
                if used[i] {
                    priority[j] = priority[j].max(if prev.contains(&i) { 2 } else { 1 });
                }
            }
            candidates.sort_by_key(|&i| std::cmp::Reverse((priority[i], degree[i])));
            if candidates.iter().any(|&i| priority[i] > 0) {
                candidates.retain(|&i| priority[i] > 0);
            }
            let first_is_role = candidates[0] < ids.len();
            if let Some(pos) = candidates
                .iter()
                .position(|&i| (i < ids.len()) != first_is_role)
                && pos >= 3
            {
                candidates.swap(2, pos);
            }
            candidates.truncate(3);
            for &i in &candidates {
                used[i] = true;
            }
            columns.push(candidates);
        }
        let mut extra = [0, 0];
        for (i, taken) in used.iter().enumerate() {
            if !taken {
                extra[usize::from(i >= ids.len())] += 1;
            }
        }
        let mut positions = HashMap::new();
        let rows = columns.iter().map(Vec::len).max().unwrap();
        let height = 38. + 24. * (rows - 1) as f32;
        let mut mini = Self {
            height,
            ..Default::default()
        };
        for (x, group) in columns.iter().enumerate() {
            for (y, &i) in group.iter().enumerate() {
                let u = 0.5
                    + (x as f32 - (columns.len() - 1) as f32 / 2.)
                        * (0.76 / (columns.len() - 1).max(1) as f32).min(0.35);
                let v = height / 2. + (y as f32 - (group.len() - 1) as f32 / 2.) * 24.;
                positions.insert(i, (u, v));
                mini.nodes.push((
                    nodes[i],
                    u,
                    v,
                    std::mem::take(&mut extra[usize::from(i >= ids.len())]),
                ));
            }
        }
        for (i, j, hook) in edges {
            if let (Some(&a), Some(&b)) = (positions.get(&i), positions.get(&j)) {
                mini.wires.push((a, b, hook));
            }
        }
        mini
    }
    pub(super) fn view(&self, p: Palette) -> Div {
        let wires = self.wires.clone();
        let height = self.height;
        let mut view = div().relative().w_full().flex_none().h(px(height)).child(
            canvas(
                |_, _, _| (),
                move |bounds, _, w, _| {
                    let point_at =
                        |(u, v): (f32, f32)| bounds.origin + point(bounds.size.width * u, px(v));
                    for (a, b, hook) in wires {
                        let mut path = PathBuilder::stroke(px(1.5));
                        if hook {
                            path = path.dash_array(&[px(3.), px(2.)]);
                        }
                        path.move_to(point_at(a));
                        if a == b {
                            let center = point_at(a);
                            path.cubic_bezier_to(
                                center,
                                center + point(px(23.), px(-4.)),
                                center + point(px(3.), px(-23.)),
                            );
                        } else if a.0 == b.0 {
                            // Route same-column Hook links around the portraits.
                            let offset = point(px(21.), px(0.));
                            path.cubic_bezier_to(
                                point_at(b),
                                point_at(a) + offset,
                                point_at(b) + offset,
                            );
                        } else if (b.0 - a.0).abs() > 0.36 || b.0 < a.0 {
                            let y = if a.1 + b.1 > height { height - 3. } else { 3. };
                            let turn = if b.0 > a.0 { 0.08 } else { -0.08 };
                            path.line_to(point_at((a.0 + turn, y)));
                            path.line_to(point_at((b.0 - turn, y)));
                            path.line_to(point_at(b));
                        } else {
                            let mid = (a.0 + b.0) / 2.;
                            path.cubic_bezier_to(
                                point_at(b),
                                point_at((mid, a.1)),
                                point_at((mid, b.1)),
                            );
                        }
                        if let Ok(path) = path.build() {
                            w.paint_path(path, if hook { p.warn } else { p.accent.opacity(0.8) });
                        }
                    }
                },
            )
            .size_full(),
        );
        for &(node, x, y, extra) in &self.nodes {
            let icon = match node {
                Node::Role(face) => avatar(face, 20.),
                Node::Trigger(agent) => glyph(if agent { "zap" } else { "diamond" }, 14., p.warn),
            };
            view = view.child(
                row()
                    .absolute()
                    .left(relative(x))
                    .ml(px(-10.))
                    .top(px(y - 10.))
                    .size(px(20.))
                    .justify_center()
                    .rounded_full()
                    .bg(p.card)
                    .child(icon)
                    .when(extra > 0, |el| {
                        el.child(
                            label(
                                if extra > 99 {
                                    "+…".into()
                                } else {
                                    format!("+{extra}")
                                },
                                10.,
                                p.ink,
                            )
                            .absolute()
                            .left(px(if x > 0.75 { -12. } else { 12. }))
                            .top(px(-4.))
                            .bg(p.panel)
                            .rounded_sm(),
                        )
                    }),
            );
        }
        view
    }
}
