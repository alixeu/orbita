//! Read-only projection of a starter, using the same definition as local generation.
use super::*;
use anyhow::{Context, Result};

pub(super) const TITLES: [&str; 3] = ["兼容性报告", "修复登录", "发布说明"];

pub(super) struct Example {
    pub index: usize,
    diagram: Result<Diagram>,
}

impl Example {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            diagram: Diagram::new(studio::PRESETS[index]),
        }
    }

    pub fn view(&self, p: Palette, compact: bool, scale: f32) -> AnyElement {
        let diagram = match &self.diagram {
            Ok(diagram) => diagram.view(p, compact, scale),
            Err(error) => {
                return label(format!("无法预览示例 · {error:#}"), BODY, p.warn).into_any_element();
            }
        };
        motion::enter(
            diagram,
            ("starter-example", self.index),
            motion::Entrance::Content,
        )
    }
}

struct Diagram {
    roles: Vec<(Position, usize, String)>,
    edges: Vec<(Position, Position, bool)>,
    checks: bool,
}

// Horizontal fraction and vertical lane. The two branches share the writer,
// with the independent review below the optional research chain.
type Position = (f32, f32);

impl Diagram {
    fn new(text: &str) -> Result<Self> {
        let (draft, _) = studio::compose(text.into(), None)?.context("示例缺少交付类型")?;
        let branched = draft.role("research").is_object();
        let position = |id: &str| match (branched, id) {
            (true, "research") => (0.36, 0.),
            (true, "web") => (0.64, 0.),
            (true, "review") => (0.91, 1.),
            (true, _) => (0.09, 1.),
            (false, "review") => (0.78, 0.5),
            (false, _) => (0.22, 0.5),
        };
        let roles = draft
            .ids()
            .iter()
            .map(|id| (position(id), draft.face(id), draft.label(id).to_owned()))
            .collect();
        let edges = draft
            .links()
            .into_iter()
            .map(|edge| {
                (
                    position(&edge.from),
                    position(&edge.to),
                    edge.hook.is_some(),
                )
            })
            .collect();
        Ok(Self {
            roles,
            edges,
            checks: draft.code(),
        })
    }

    fn view(&self, p: Palette, compact: bool, scale: f32) -> Div {
        let diameter = if compact { 44. } else { 54. };
        let radius = diameter / 2.;
        let lane = diameter + 8. * scale;
        let center = move |y: f32| radius + 6. + y * lane;
        let edges = self.edges.clone();
        let mut scene = div()
            .relative()
            .flex_none()
            .w(px(560.))
            .max_w_full()
            .h(px(center(1.) + radius + 8. + 20. * scale))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let at = |x, y| bounds.origin + point(bounds.size.width * x, px(center(y)));
                        for ((x, y), (u, v), review) in edges {
                            let ink = if review { p.ok } else { p.accent };
                            let stroke = if p.experimental { 2.75 } else { 1.75 };
                            let mut path = PathBuilder::stroke(px(stroke));
                            if !review {
                                path = path.dash_array(&[px(6.), px(4.)]);
                            }
                            // Both tangents stay horizontal at the portrait rims. The
                            // review arc runs below the research labels.
                            let start = at(x, y);
                            let end = at(u, v) - point(px(radius + 8.), px(0.));
                            let mid = (x + u) / 2.;
                            path.move_to(start);
                            if review {
                                let base = at(mid, v) + point(px(0.), px(30. * scale));
                                let shoulder = bounds.size.width * (u - x) * 0.24;
                                path.cubic_bezier_to(
                                    base,
                                    start + point(shoulder, px(0.)),
                                    base - point(shoulder, px(0.)),
                                );
                                path.cubic_bezier_to(
                                    end,
                                    base + point(shoulder, px(0.)),
                                    end - point(shoulder, px(0.)),
                                );
                            } else {
                                path.cubic_bezier_to(end, at(mid, y), at(mid, v));
                            }
                            window.paint_path(
                                path.build().expect("example connection"),
                                ink.opacity(0.74),
                            );
                            let mut arrow = PathBuilder::stroke(px(stroke));
                            arrow.move_to(end - point(px(5.), px(4.)));
                            arrow.line_to(end);
                            arrow.line_to(end + point(px(-5.), px(4.)));
                            window.paint_path(arrow.build().expect("example arrowhead"), ink);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );
        for &((x, y), (u, v), review) in &self.edges {
            if !review && y != v {
                continue;
            }
            let (caption, color, offset) = if review {
                (
                    if self.checks {
                        "项目检查后"
                    } else {
                        "交付前"
                    },
                    p.ok,
                    5.,
                )
            } else {
                ("按需委派", p.accent, -24.)
            };
            scene = scene.child(
                row()
                    .absolute()
                    .left(relative((x + u) / 2.))
                    .ml(px(-70.))
                    .top(px(center(v) + offset * scale))
                    .w(px(140.))
                    .gap_1()
                    .justify_center()
                    .when(review, |s| s.child(glyph("shield-check", 14., color)))
                    .child(label(caption, CAPTION, p.ink).font_weight(FontWeight::MEDIUM)),
            );
        }
        // Design::ids places the entry first.
        for (i, ((x, y), face, name)) in self.roles.iter().enumerate() {
            let size = if i == 0 { diameter + 10. } else { diameter };
            scene = scene.child(
                col()
                    .absolute()
                    .left(relative(*x))
                    .ml(px(-60.))
                    .top(px(center(*y) - size / 2.))
                    .w(px(120.))
                    .gap(px(6.))
                    .items_center()
                    .child(
                        div()
                            .rounded_full()
                            .shadow(vec![
                                BoxShadow::new(px(0.), px(2.), p.shadow.opacity(0.6))
                                    .blur_radius(px(6.)),
                                BoxShadow::new(px(0.), px(0.), p.ink.opacity(0.24))
                                    .spread_radius(px(1.5)),
                            ])
                            .when(p.experimental, |s| {
                                s.rounded(px(0.)).shadow(vec![BoxShadow::new(
                                    px(3.),
                                    px(3.),
                                    if i == 0 { p.accent_fill } else { p.ink },
                                )])
                            })
                            .child(avatar(*face, size)),
                    )
                    .child(label(name.clone(), BODY, p.ink).font_weight(FontWeight::MEDIUM)),
            );
        }
        col().flex_none().w_full().items_center().child(scene)
    }
}
