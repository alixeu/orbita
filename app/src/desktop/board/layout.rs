//! Canvas coordinates are in design units. Only the camera maps them to pixels.
use std::f32::consts::TAU;
use std::ops::{Add, Mul, Sub};

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct V(pub f32, pub f32);
impl Add for V {
    type Output = Self;
    fn add(self, b: Self) -> Self {
        Self(self.0 + b.0, self.1 + b.1)
    }
}
impl Sub for V {
    type Output = Self;
    fn sub(self, b: Self) -> Self {
        Self(self.0 - b.0, self.1 - b.1)
    }
}
impl Mul<f32> for V {
    type Output = Self;
    fn mul(self, k: f32) -> Self {
        Self(self.0 * k, self.1 * k)
    }
}
impl V {
    pub fn length(self) -> f32 {
        self.0.hypot(self.1)
    }
    pub fn fit(self, world: V) -> f32 {
        (self.0 / world.0).min(self.1 / world.1).max(0.001)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Camera {
    pub pan: V,
    pub zoom: f32,
}
impl Default for Camera {
    fn default() -> Self {
        Self {
            pan: V::default(),
            zoom: 1.,
        }
    }
}
impl Camera {
    pub fn zoom_by(&mut self, factor: f32, anchor: V) {
        let z = (self.zoom * factor).clamp(0.25, 2.);
        self.pan = anchor + (self.pan - anchor) * (z / self.zoom);
        self.zoom = z;
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Rect {
    pub center: V,
    pub size: V,
}
impl Rect {
    pub fn contains(self, p: V) -> bool {
        let d = p - self.center;
        d.0.abs() <= self.size.0 * 0.5 && d.1.abs() <= self.size.1 * 0.5
    }
    pub fn tip(self, p: V) -> V {
        let d = p - self.center;
        let ratio = (d.0.abs() / self.size.0).max(d.1.abs() / self.size.1);
        if ratio == 0. {
            return self.center;
        }
        self.center + d * (0.5 / ratio)
    }
    fn blocks(self, a: V, b: V, gap: f32) -> bool {
        let (mut lo, mut hi) = (0f32, 1f32);
        for (x, dx, r) in [
            (a.0 - self.center.0, b.0 - a.0, self.size.0 * 0.5 + gap),
            (a.1 - self.center.1, b.1 - a.1, self.size.1 * 0.5 + gap),
        ] {
            if dx.abs() < 0.001 {
                if x.abs() > r {
                    return false;
                }
                continue;
            }
            let (u, v) = ((-r - x) / dx, (r - x) / dx);
            lo = lo.max(u.min(v));
            hi = hi.min(u.max(v));
        }
        lo <= hi
    }
}

/// Keep the six-role composition stable as hooks are added and removed. Other
/// team sizes grow their orbit so neighboring cards keep enough clearance.
pub(super) fn orbit(roles: usize, others: usize, person: bool) -> (V, Vec<V>) {
    if person && roles == 5 && others <= 2 {
        let mut slots = vec![
            V(538., 87.),
            V(836., 218.),
            V(725., 550.),
            V(351., 550.),
            V(240., 218.),
        ];
        slots.extend_from_slice(&[V(161., 401.), V(915., 401.)][..others]);
        return (V(1076., 658.), slots);
    }
    let n = roles + others;
    let mult = (n as f32 / 8.).max(1.);
    let size = V(1076., 658.) * mult;
    let slots = (0..n)
        .map(|i| {
            let angle = TAU * i as f32 / n as f32;
            size * 0.5 + V(389. * angle.sin(), -238. * angle.cos()) * mult
        })
        .collect();
    (size, slots)
}

pub(super) fn grid(n: usize, cell_width: f32) -> (V, Vec<V>) {
    // A third column for five or six cards wastes the lower half of
    // a compact canvas, shrinking labels when the inspector is open.
    let cols = if (5..=6).contains(&n) {
        2
    } else {
        ((n as f32).sqrt().ceil() as usize).max(1)
    };
    let size = V(
        cols as f32 * cell_width,
        n.div_ceil(cols).max(1) as f32 * 156.,
    );
    let slots = (0..n)
        .map(|i| {
            let row = i / cols;
            let col = if row.is_multiple_of(2) {
                i % cols
            } else {
                cols - 1 - i % cols
            };
            V((col as f32 + 0.5) * cell_width, 78. + row as f32 * 156.)
        })
        .collect();
    (size, slots)
}

/// Try a direct line first. For obstructed lines try doglegs along the free
/// lanes outside the two cards. Score by crossings first, distance second.
pub(super) fn route(a: Rect, b: Rect, others: &[Rect], gap: f32) -> Vec<V> {
    let start = a.tip(b.center);
    let end = b.tip(a.center);
    let mut best = vec![start, end];
    let mut hits = others.iter().filter(|r| r.blocks(start, end, gap)).count();
    if hits == 0 {
        // Ease diagonal links into each port along the card's normal.
        // Keep the straight route when the bend would approach another card.
        let delta = end - start;
        if delta.0.abs().min(delta.1.abs()) > gap * 2. {
            let arm = |rect: Rect| {
                if delta.0.abs() * rect.size.1 > delta.1.abs() * rect.size.0 {
                    V(delta.0 * 0.4, 0.)
                } else {
                    V(0., delta.1 * 0.4)
                }
            };
            let bend = [start, start + arm(a), end - arm(b), end];
            if !bend
                .windows(2)
                .any(|pair| others.iter().any(|r| r.blocks(pair[0], pair[1], gap)))
            {
                return bend.to_vec();
            }
        }
        return best;
    }
    let mut cost = f32::INFINITY;
    for swap in [false, true] {
        let flip = |v: V| if swap { V(v.1, v.0) } else { v };
        let (p, q) = (flip(a.center), flip(b.center));
        let (w, h) = (
            flip(a.size).0 * 0.5 + gap * 3.,
            flip(b.size).0 * 0.5 + gap * 3.,
        );
        for x in [(p.0 + q.0) * 0.5, p.0 - w, p.0 + w, q.0 - h, q.0 + h] {
            if (x - p.0).abs() < w - gap || (x - q.0).abs() < h - gap {
                continue;
            }
            let (u, v) = (flip(V(x, p.1)), flip(V(x, q.1)));
            let points = [a.tip(u), u, v, b.tip(v)];
            let mut count = 0;
            let mut len = 0.;
            for s in points.windows(2) {
                len += (s[1] - s[0]).length();
                count += others.iter().filter(|r| r.blocks(s[0], s[1], gap)).count();
            }
            if count < hits || (count == hits && len < cost) {
                best = points.to_vec();
                cost = len;
                hits = count;
            }
        }
    }
    best
}
