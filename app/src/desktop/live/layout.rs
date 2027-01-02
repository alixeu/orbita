//! A forest of recorded invocations. Layout never infers edges from role names.
use crate::trace::Node;
use std::collections::HashMap;

#[derive(Default, Clone, Copy, Debug)]
pub(super) struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Rect {
    pub fn cx(self) -> f32 {
        self.x + self.w / 2.
    }
    pub fn cy(self) -> f32 {
        self.y + self.h / 2.
    }
    pub fn scaled(self, (x, y): (f32, f32)) -> Self {
        Self {
            x: self.x * x,
            y: self.y * y,
            w: self.w * x,
            h: self.h * y,
        }
    }

    fn bottom(self) -> f32 {
        self.y + self.h
    }
}
#[derive(Default)]
pub(super) struct Layout {
    pub cards: Vec<Rect>,
    pub lanes: Vec<(usize, Rect)>,
    pub parents: Vec<Option<usize>>,
    pub w: f32,
    pub h: f32,
}
const LANE: f32 = 392.;
const STEP: f32 = 184.;

struct Forest<'a> {
    nodes: &'a [Node],
    children: Vec<Vec<usize>>,
    graph: Layout,
}

impl Layout {
    pub fn new(nodes: &[Node]) -> Self {
        let by_id: HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), i))
            .collect();
        let mut parents: Vec<_> = nodes
            .iter()
            .map(|n| n.parent.as_deref().and_then(|id| by_id.get(id).copied()))
            .collect();
        // Break malformed cycles rather than hiding the entire component.
        let mut seen = vec![None; nodes.len()];
        for i in 0..nodes.len() {
            let mut cursor = Some(i);
            while let Some(j) = cursor {
                if seen[j] == Some(i) {
                    parents[j] = None;
                    break;
                }
                if seen[j].is_some() {
                    break;
                }
                seen[j] = Some(i);
                cursor = parents[j];
            }
        }
        let mut children = vec![vec![]; nodes.len()];
        let mut roots = vec![];
        for (i, p) in parents.iter().enumerate() {
            if let Some(j) = *p {
                children[j].push(i)
            } else {
                roots.push(i)
            }
        }
        let mut forest = Forest {
            nodes,
            children,
            graph: Layout {
                cards: vec![Rect::default(); nodes.len()],
                parents,
                ..Default::default()
            },
        };
        let mut singles = Vec::new();
        for root in roots {
            if forest.children[root].is_empty() {
                singles.push(root)
            } else {
                forest.tree(root)
            }
        }
        if !singles.is_empty() {
            let columns = ((singles.len() as f32 * 0.8).sqrt().ceil() as usize).clamp(1, 10);
            forest.graph.w = forest.graph.w.max(columns as f32 * 260.);
            for line in singles.chunks(columns) {
                for (i, &root) in line.iter().enumerate() {
                    forest.place(
                        root,
                        forest.graph.w / 2. + 260. * (i as f32 + 0.5 - line.len() as f32 / 2.),
                        forest.graph.h + 52.,
                        232.,
                        80.,
                    );
                }
                forest.graph.h += 104.;
            }
        }
        forest.graph
    }
    // Project the cached forest once for both the camera and its contents.
    // Sparse graphs have room for a full portrait. In a dense lane, keep
    // every side rail in its existing gutter and preserve the sibling gaps.
    pub fn print_bounds(&self, rows: &[usize]) -> (f32, f32) {
        match rows.len() {
            1 => (2.3, 2.95),
            2 if self.h > self.w * 0.6 => (1.76, 1.96),
            _ if self.w <= 560. && self.h <= 340. => (1.46, 1.72),
            _ => (1.15, 1.36),
        }
    }

    pub fn path(&self, i: usize) -> Vec<usize> {
        let mut path = Vec::new();
        let mut next = Some(i);
        while let Some(j) = next {
            path.push(j);
            next = self.parents[j]
        }
        path.reverse();
        path
    }
}
impl Forest<'_> {
    fn place(&mut self, i: usize, cx: f32, cy: f32, w: f32, h: f32) {
        self.graph.cards[i] = Rect {
            x: cx - w / 2.,
            y: cy - h / 2.,
            w,
            h,
        };
    }
    fn tree(&mut self, root: usize) {
        // Geometry supplies only sessions and queued assignments. Hook receipts
        // share their owner's marker and never take a slot in the tree.
        let mut lanes = self.children[root].clone();
        // A short, unbranched chain reads left to right.
        let mut chain = vec![root];
        let mut cursor = root;
        while let [next] = self.children[cursor].as_slice() {
            if chain.len() == 3 {
                break;
            }
            chain.push(*next);
            cursor = *next;
        }
        if chain.len() > 1 && self.children[cursor].is_empty() {
            let width = chain.len() as f32 * 334.;
            let y = self.graph.h + 60.;
            for (k, index) in chain.into_iter().enumerate() {
                self.place(index, 167. + 334. * k as f32, y, 276., 78.);
            }
            self.graph.w = self.graph.w.max(width);
            self.graph.h = y + 59.;
            return;
        }
        // Keep a short linear spur beside the root, leaving room for parallel work.
        let mut left = vec![];
        if lanes.len() >= 4 {
            lanes.retain(|&i| {
                if !left.is_empty() || self.nodes[i].role == self.nodes[root].role {
                    return true;
                }
                let mut cursor = i;
                loop {
                    left.push(cursor);
                    match self.children[cursor].as_slice() {
                        [] => return false,
                        [next] if left.len() < 4 => cursor = *next,
                        _ => {
                            left.clear();
                            return true;
                        }
                    }
                }
            });
        }
        // A two-level branch only needs one column. Deeper branches may
        // place a delegated leaf alongside its caller.
        let lane_width = if lanes.iter().all(|&i| {
            self.children[i]
                .iter()
                .all(|&j| self.children[j].is_empty())
        }) {
            276.
        } else {
            LANE
        };
        let width = (lane_width * lanes.len().max(1) as f32).max(292. + left.len() as f32 * 534.);
        let x = width / 2.;
        let y = self.graph.h + 60.;
        self.place(root, x, y, 246., 80.);
        let mut bottom = self.graph.cards[root].bottom();
        for (j, i) in left.into_iter().enumerate() {
            self.place(i, x - (j + 1) as f32 * 267., y, 196., 76.);
        }
        let start = bottom + 52.;
        for (k, &i) in lanes.iter().enumerate() {
            let center = x + (k as f32 + 0.5 - lanes.len() as f32 / 2.) * lane_width;
            self.place(i, center, start + 52., 240., 80.);
            let mut floor = self.graph.cards[i].bottom();
            let mut stack = self.children[i].clone();
            stack.reverse();
            while let Some(next) = stack.pop() {
                let mut children = self.children[next].clone();
                let peer = children
                    .iter()
                    .position(|&j| {
                        self.children[j].is_empty() && self.nodes[j].role != self.nodes[next].role
                    })
                    .map(|pos| children.remove(pos));
                let cy = floor + 54.;
                if let Some(j) = peer {
                    self.place(next, center - 85., cy, 168., 76.);
                    self.place(j, center - 85. + STEP, cy, 168., 76.);
                } else {
                    // Align left edges with paired rows to keep the side rail
                    // outside every intervening card in a mixed branch.
                    let width = if lane_width == LANE { 338. } else { 232. };
                    self.place(next, center, cy, width, 76.);
                }
                floor = self.graph.cards[next].bottom();
                stack.extend(children.into_iter().rev());
            }
            let band = Rect {
                x: center - lane_width / 2. + 6.,
                y: start,
                w: lane_width - 12.,
                h: floor - start + 24.,
            };
            bottom = bottom.max(band.bottom());
            self.graph.lanes.push((i, band));
        }
        self.graph.w = self.graph.w.max(width);
        self.graph.h = bottom + 20.;
    }
}
