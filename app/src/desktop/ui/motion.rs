use gpui::{
    AnyElement, App, Div, ElementId, Hsla, Position, Stateful, Window, canvas, div, fill,
    prelude::*, px, relative,
};
use prism_ui::{
    ActivePrism,
    components::motion::{Animated, CubicBezier, MotionRole, Transition, animated_value},
};

// Match the desktop's hover, selection and insertion timings using
// Prism's standard easing and interruptible value interpolation.
const FEEDBACK_MS: u64 = 160;

fn enabled(window: &Window, cx: &App) -> bool {
    window.is_window_active() && !cx.reduce_motion() && !cx.prism().motion().reduce_motion
}

#[derive(gpui::IntoElement)]
pub(crate) struct ActivityIcon {
    pub state: &'static str,
    pub icon: &'static str,
    pub size: f32,
    pub color: Hsla,
}

impl RenderOnce for ActivityIcon {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if !enabled(window, cx) {
            return super::glyph(self.icon, self.size, self.color);
        }
        // A newly visible role has no prior state to transition from.
        let alpha = window.with_global_id("activity".into(), |id, window| {
            window.with_element_state(id, |previous, window| {
                let (state, mut opacity) =
                    previous.unwrap_or_else(|| (self.state, Animated::new(1.)));
                let now = std::time::Instant::now();
                if state != self.state {
                    opacity.set(0.55);
                    opacity.animate_to(1., cx.prism().transition(MotionRole::StateChange), now);
                }
                if !opacity.is_settled(now) {
                    window.request_animation_frame();
                }
                (opacity.value(now).clamp(0., 1.), (self.state, opacity))
            })
        });
        super::glyph(self.icon, self.size, self.color.opacity(alpha))
    }
}

// The enclosing card or lane supplies the launch ID. Prism starts at the
// observed fraction, including when a card comes back into the viewport.
#[derive(gpui::IntoElement)]
pub(crate) struct TodoFill {
    pub fill: Div,
    pub fraction: f32,
}

impl RenderOnce for TodoFill {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fraction = if enabled(window, cx) {
            animated_value(
                window,
                cx,
                "todo-fill",
                self.fraction,
                MotionRole::StateChange,
            )
        } else {
            self.fraction
        };
        self.fill.w(relative(fraction.clamp(0., 1.)))
    }
}

#[derive(gpui::IntoElement)]
pub(crate) struct SelectionMark(pub Hsla);

impl RenderOnce for SelectionMark {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = progress(
            window,
            "selection".into(),
            FEEDBACK_MS,
            1.,
            enabled(window, cx),
        );
        let inset = relative(0.25 + 0.2 * (1. - t));
        div()
            .absolute()
            .left_0()
            .top(inset)
            .bottom(inset)
            .w(px(2.))
            .rounded_full()
            .bg(self.0)
    }
}

// Keep the settled value mounted even when the window is inactive. Returning
// to the window or disabling Reduce Motion must not replay the entrance.
fn progress(
    window: &mut Window,
    key: ElementId,
    duration_ms: u64,
    target: f32,
    animate: bool,
) -> f32 {
    window.with_global_id(key, |id, window| {
        window.with_element_state(id, |previous, window| {
            let mut value = previous.unwrap_or_else(|| Animated::new(0.));
            let now = std::time::Instant::now();
            if animate {
                value.animate_to(
                    target,
                    Transition::bezier(duration_ms, CubicBezier::STANDARD),
                    now,
                );
            } else {
                value.set(target);
            }
            if !value.is_settled(now) {
                window.request_animation_frame();
            }
            (value.value(now).clamp(0., 1.), value)
        })
    })
}

pub(crate) enum Entrance {
    Panel,
    Popover,
    Row,
    Content,
}

#[derive(gpui::IntoElement)]
struct Enter<E: Styled + IntoElement + 'static> {
    element: E,
    id: ElementId,
    kind: Entrance,
    reduce: bool,
}

impl<E: Styled + IntoElement + 'static> RenderOnce for Enter<E> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (duration_ms, travel, fade) = match self.kind {
            Entrance::Panel => (240, 0.8, 0.65),
            Entrance::Popover => (180, -0.5, 0.8),
            Entrance::Row => (FEEDBACK_MS, 0.3, 0.45),
            Entrance::Content => (240, 0.45, 0.36),
        };
        let scheme = cx.prism().motion();
        let remaining = 1.
            - progress(
                window,
                self.id,
                duration_ms,
                1.,
                !self.reduce && enabled(window, cx),
            );
        let mut element = self.element;
        if remaining == 0. {
            return element;
        }

        // Only nudge in-flow content. Never overwrite an anchor or change
        // the size of a measured row, a scroll viewport or an absolute layer.
        let style = element.style();
        let opacity = style.opacity.unwrap_or(1.);
        if style.position != Some(Position::Absolute)
            && style.inset.top.is_none()
            && style.inset.bottom.is_none()
        {
            element = element.top(px(travel * scheme.enter_offset() * remaining));
        }
        element.opacity(opacity * (1. - fade * remaining))
    }
}

/// Key by the inserted surface or record, never its changing text.
pub(crate) fn enter(
    element: impl Styled + IntoElement + 'static,
    id: impl Into<ElementId>,
    kind: Entrance,
) -> AnyElement {
    Enter {
        element,
        id: id.into(),
        kind,
        reduce: false,
    }
    .into_any_element()
}

pub(crate) fn reveal(
    element: Div,
    id: impl Into<ElementId>,
    reduce: bool,
    _cx: &App,
) -> AnyElement {
    Enter {
        element,
        id: id.into(),
        kind: Entrance::Content,
        reduce,
    }
    .into_any_element()
}

// The state layer inherits its tint from GPUI's hover and active styles.
// It has no role, focus stop or action. The control keeps its ID, layout,
// keyboard feedback and click handling, including release outside the button.
pub(super) fn feedback(control: Stateful<Div>, hover: Hsla, pressed: Hsla) -> Stateful<Div> {
    let layer = div()
        .id("control-tint")
        .absolute()
        .inset_0()
        .text_color(hover.alpha(0.))
        .group_hover("control", move |s| s.text_color(hover))
        .group_active("control", move |s| s.text_color(pressed))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let tint = window.text_style().color;
                    let alpha = progress(
                        window,
                        "opacity".into(),
                        FEEDBACK_MS,
                        tint.a,
                        enabled(window, cx),
                    );
                    if alpha > 0. {
                        window.paint_quad(fill(bounds, tint.alpha(alpha)));
                    }
                },
            )
            .size_full(),
        );
    // Clip to the caller's final corner style, including capsule overrides.
    control.group("control").overflow_hidden().child(layer)
}
