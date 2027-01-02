pub(super) mod ink;
pub(super) mod motion;
use crate::avatars;
use gpui::{base::A11yDisabledExt, prelude::*, *};
use prism_ui::{
    ActivePrism, Material, Placement, Reason, Surface, SurfaceRole, ToHsla, tokens::ensure_contrast,
};
use std::{borrow::Cow, collections::BTreeMap, sync::LazyLock};

pub(crate) struct Assets;

pub(crate) const PAGE_PAD: f32 = 20.;
pub(crate) const SECTION_GAP: f32 = 14.;
pub(crate) const TITLE: f32 = 20.;
pub(crate) const BODY: f32 = 13.;
pub(crate) const CAPTION: f32 = 12.;
pub(crate) const CONTROL_RADIUS: f32 = 9.;
pub(crate) const FIELD_RADIUS: f32 = 10.;

// Only custom artwork and glyphs absent from Kit’s catalog live in the app bundle.
static ICONS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    let paths: BTreeMap<&str, String> =
        serde_json::from_str(include_str!("../../assets/icons/lucide.json"))
            .expect("Invalid bundled Lucide catalog");
    let mut icons: BTreeMap<_, _> = paths.into_iter().map(|(name, body)| {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#);
        (format!("icons/{name}.svg"), svg)
    }).collect();
    icons.insert(
        "icons/orbita-hook.svg".into(),
        include_str!("../../assets/icons/orbita-hook.svg").into(),
    );
    icons.insert(
        "ink/call.svg".into(),
        include_str!("../../assets/ink/call.svg").into(),
    );
    icons
});

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(svg) = ICONS.get(path) {
            return Ok(Some(Cow::Borrowed(svg.as_bytes())));
        }
        assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = assets::AllAssets.list(path)?;
        paths.extend(
            ICONS
                .keys()
                .filter(|p| p.starts_with(path))
                .cloned()
                .map(SharedString::from),
        );
        Ok(paths)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub experimental: bool,
    pub dark: bool,
    pub glass: bool,
    native_sheet: bool,
    pub bg: Hsla,
    pub panel: Hsla,
    pub card: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub faint: Hsla,
    pub line: Hsla,
    /// Text and icons on neutral surfaces.
    pub accent: Hsla,
    /// Solid primary controls paired with on_accent.
    pub accent_fill: Hsla,
    pub on_accent: Hsla,
    pub soft: Hsla,
    pub selected: Hsla,
    pub hover: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub danger: Hsla,
    pub overlay: Hsla,
    pub scrim: Hsla,
    pub reduce_motion: bool,
    pub(super) well: Hsla,
    pub(super) control: Hsla,
    pressed: Hsla,
    primary_tint: Hsla,
    highlight: Hsla,
    control_height: f32,
    row_height: f32,
    popover_radius: f32,
    focus_offset: f32,
    pub(super) disabled: Hsla,
    pub(super) focus: Hsla,
    pub(super) focus_width: f32,
    pub(super) shadow: Hsla,
}

pub(crate) fn palette(cx: &App) -> Palette {
    let prism = cx.prism();
    let c = prism.colors();
    let geometry = prism.tokens().geometry;
    let dark = prism.is_dark();
    let high = prism.capabilities().accessibility.increase_contrast;
    let role = SurfaceRole::Popover;
    let material = prism.default_material(role);
    let sheet = prism.resolve_material(material, role, Placement::Floating, None);
    let native_sheet = !high && sheet.in_window_native();
    // Prism also returns a translucent fill when hosting or composition is
    // unavailable. Reserve that fallback for the explicit translucent setting.
    let glass = native_sheet || (!high && sheet.reason == Reason::PerformancePolicy);
    let overlay = if glass {
        c.overlay.with_alpha(0.96)
    } else {
        c.overlay
    };

    // Account for a selected row under the press tint, including the
    // brightest content that can show through a dark sheet.
    let base = if dark {
        overlay.over(prism_ui::Rgba::WHITE)
    } else {
        c.surface_sunken
    };
    let selected = c.accent.with_alpha(if high { 0.30 } else { 0.16 });
    let pressed = c.pressed_layer.with_alpha(c.pressed_layer.a * 0.8);
    let active = pressed.over(selected.over(base));
    let legible = |color| {
        let color = if high {
            ensure_contrast(color, base, 7.)
        } else {
            color
        };
        ensure_contrast(color, active, 4.5).hsla()
    };
    let primary_tint = if c.on_accent.is_dark() {
        c.knob
    } else {
        c.media_scrim
    };
    let base = Palette {
        experimental: false,
        dark,
        glass,
        native_sheet,
        bg: c.background.hsla(),
        panel: c.surface.hsla(),
        card: c.surface_raised.hsla(),
        ink: c.text.hsla(),
        muted: legible(c.text_secondary.mix(c.text, if dark { 0.40 } else { 0.06 })),
        faint: legible(c.text_tertiary),
        line: c.separator.hsla(),
        accent: legible(c.accent_text),
        accent_fill: c.accent.hsla(),
        on_accent: c.on_accent.hsla(),
        soft: c.accent_subtle.hsla(),
        selected: selected.hsla(),
        hover: c.hover_layer.hsla(),
        ok: legible(c.success.text),
        warn: legible(c.warning.text),
        danger: legible(c.danger.text),
        overlay: overlay.hsla(),
        scrim: c.scrim.hsla(),
        reduce_motion: prism.motion().reduce_motion || cx.reduce_motion(),
        well: c.surface_sunken.hsla(),
        control: c.control.hsla(),
        pressed: pressed.hsla(),
        primary_tint: primary_tint.hsla(),
        highlight: c.highlight.hsla(),
        disabled: ensure_contrast(c.text_disabled, c.control, 3.).hsla(),
        control_height: geometry.control_md.min(30.),
        row_height: geometry.row_height.min(30.),
        popover_radius: geometry.popover_radius.max(16.),
        focus: c.focus_ring.with_alpha(1.).hsla(),
        focus_width: geometry.focus_ring_width,
        focus_offset: geometry.focus_ring_offset,
        shadow: c.shadow.hsla(),
    };
    if ink::enabled(cx) {
        ink::palette(base, high)
    } else {
        base
    }
}

pub(crate) fn row() -> Div {
    div().flex().flex_row().items_center()
}

pub(crate) fn col() -> Div {
    div().flex().flex_col()
}

// Kit sets one rem to the scaled Prism body size. Keep canvas geometry in pixels.
fn text_length(design_px: f32) -> Rems {
    rems(design_px / BODY)
}

pub(crate) fn label(text: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    let height = match size {
        TITLE => 28.,
        BODY => 18.,
        CAPTION => 16.,
        _ => (size * 1.4).round(),
    };
    div()
        .text_size(text_length(size))
        .line_height(text_length(height))
        .text_color(color)
        .child(text.into())
}

pub(crate) fn heading(text: impl Into<SharedString>, p: Palette) -> Div {
    label(text, TITLE, p.ink).font_weight(if p.experimental {
        FontWeight::BLACK
    } else {
        FontWeight::SEMIBOLD
    })
}

pub(crate) fn field(p: Palette) -> Div {
    div()
        .min_w_0()
        .rounded(px(if p.experimental { 2. } else { FIELD_RADIUS }))
        .bg(p.well)
}

pub(crate) fn divider(p: Palette) -> Div {
    div().w_full().h(px(1.)).flex_none().bg(p.line)
}

pub(crate) fn row_selection(p: Palette, selected: bool) -> Hsla {
    if selected {
        p.selected
    } else {
        transparent_black()
    }
}

/// Keep centered dialogs and their controls on the same GPUI layer. A native
/// backdrop can hide the entire form, including confirmation buttons.
pub(crate) fn sheet(p: Palette) -> Surface {
    named_sheet(p, "sheet")
        .material(Material::Solid)
        .bg(p.overlay)
}

/// Keep scrolling on the inner list. Prism composites the surface's entire
/// subtree above the glass, so a sibling backdrop would cover the controls.
pub(super) fn named_sheet(p: Palette, id: &'static str) -> Surface {
    Surface::new(id, SurfaceRole::Popover)
        .placement(Placement::Floating)
        .material(if p.glass {
            Material::Glass
        } else {
            Material::Solid
        })
        .radius(p.popover_radius)
        .elevation(0)
        .outline(false)
        // The frame occludes clicks through its padding. The controls and
        // scroll views supply their own hitboxes, with no extra native shield.
        .pointer_passthrough()
        .occlude()
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .rounded(px(p.popover_radius))
        .when(p.native_sheet, |s| {
            s.bg(linear_gradient(
                145.,
                linear_color_stop(p.overlay.alpha(0.46), 0.),
                linear_color_stop(p.overlay.alpha(0.66), 1.),
            ))
        })
        .border_1()
        .border_color(if p.glass {
            p.ink.opacity(if p.dark { 0.22 } else { 0.13 })
        } else {
            p.line
        })
        .shadow(vec![
            BoxShadow::new(px(0.), px(12.), p.shadow.opacity(0.8)).blur_radius(px(32.)),
            BoxShadow::new(px(0.), px(2.), p.shadow.opacity(0.45)).blur_radius(px(6.)),
            BoxShadow::new(px(0.), px(1.), p.highlight).inset(),
            BoxShadow::new(px(0.), px(-1.), p.shadow.opacity(0.3)).inset(),
        ])
        .when(p.experimental, |s| {
            s.bg(p.overlay).border_color(p.ink).shadow(vec![
                BoxShadow::new(px(5.), px(5.), p.accent_fill),
                BoxShadow::new(px(9.), px(9.), p.shadow),
            ])
        })
}

pub(crate) fn avatar(index: usize, size: f32) -> AnyElement {
    Avatar { index, size }.into_any_element()
}

#[derive(gpui::IntoElement)]
struct Avatar {
    index: usize,
    size: f32,
}

impl RenderOnce for Avatar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let experimental = ink::enabled(cx);
        let portrait = if experimental {
            avatars::ink_portrait(self.index).or_else(|| avatars::portrait(self.index))
        } else {
            avatars::portrait(self.index)
        };
        let Some(portrait) = portrait else {
            return div().size(px(self.size)).flex_none().into_any_element();
        };
        img(portrait)
            .size(px(self.size))
            .flex_none()
            .rounded_full()
            .when(experimental, |s| {
                s.rounded(px(2.)).border_1().border_color(rgb(ink::PAPER))
            })
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    }
}

pub(crate) fn glyph(name: &str, size: f32, color: Hsla) -> AnyElement {
    svg()
        .path(format!("icons/{name}.svg"))
        .size(px(size))
        .flex_none()
        .text_color(color)
        .into_any_element()
}

pub(super) fn action_row(id: impl Into<SharedString>) -> Stateful<Div> {
    row().id(id.into())
}

fn interactive(element: Stateful<Div>, p: Palette) -> Stateful<Div> {
    let band = |color, spread| BoxShadow::new(px(0.), px(0.), color).spread_radius(px(spread));
    element
        .role(Role::Button)
        .tab_index(0)
        .cursor_pointer()
        .focus_visible(move |s| {
            // Separate the ring from a primary button of the same hue.
            s.shadow(vec![
                band(p.focus, p.focus_width + p.focus_offset),
                band(p.bg, p.focus_offset),
            ])
        })
}

pub(super) fn menu_option(element: Stateful<Div>, p: Palette) -> Stateful<Div> {
    motion::feedback(interactive(element, p), p.hover, p.pressed)
        .w_full()
        .min_w_0()
        .flex_none()
        .min_h(px(p.row_height))
        .rounded(px(if p.experimental { 2. } else { CONTROL_RADIUS }))
        .px(px(10.))
        .active(move |s| s.bg(p.selected))
}

// Selected tickets sit underneath the control's hover and press layer.
pub(super) fn ticket_option(
    element: Stateful<Div>,
    p: Palette,
    selected: bool,
    fill: Hsla,
    shadow: Hsla,
) -> Stateful<Div> {
    menu_option(
        element.when(p.experimental && selected, |s| {
            s.relative().child(ink::ticket(fill, shadow))
        }),
        p,
    )
}

pub(crate) fn button(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    p: Palette,
    primary: bool,
) -> Stateful<Div> {
    button_enabled(id, text, p, primary, true)
}

pub(super) fn button_enabled(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    p: Palette,
    primary: bool,
    enabled: bool,
) -> Stateful<Div> {
    let text = text.into();
    let button = action_row(id)
        .flex_none()
        .justify_center()
        .h(px(p.control_height))
        .rounded(px(if p.experimental { 2. } else { CONTROL_RADIUS }))
        .px(px(10.))
        .gap(px(5.))
        .whitespace_nowrap()
        .text_size(text_length(BODY))
        .line_height(text_length(18.))
        .font_weight(if p.experimental {
            FontWeight::BOLD
        } else {
            FontWeight::MEDIUM
        });
    if !enabled {
        // Keep the outer builder available to callers. Only the label exposes
        // a button node, with Kit's disabled flag and no focus stop.
        let label = div()
            .id("disabled-label")
            .role(Role::Button)
            .aria_label(text.clone())
            .child(text)
            .a11y_disabled(true);
        return button
            .bg(p.control)
            .text_color(p.disabled)
            .cursor_default()
            .child(label);
    }
    let button = interactive(button, p).aria_label(text.clone());
    let button = if primary && p.experimental {
        motion::feedback(
            button.relative().child(ink::ticket(p.accent_fill, p.ink)),
            p.primary_tint.alpha(0.12),
            p.primary_tint.alpha(0.23),
        )
        .text_color(p.on_accent)
    } else if primary {
        // Darken behind a light label and brighten behind a dark one.
        // Prism's accent hover can otherwise erase the resting contrast.
        let hover = p.primary_tint.alpha(0.08);
        let pressed = p.primary_tint.alpha(0.16);
        motion::feedback(button, hover, pressed)
            .bg(p.accent_fill)
            .text_color(p.on_accent)
            .shadow(vec![
                BoxShadow::new(px(0.), px(1.), p.shadow.opacity(0.55)).blur_radius(px(2.)),
                BoxShadow::new(px(0.), px(1.), p.highlight.alpha(0.2)).inset(),
            ])
            .active(move |s| s.bg(p.accent_fill.blend(hover)))
    } else {
        motion::feedback(button, p.hover, p.pressed)
            .bg(p.control)
            .text_color(p.ink)
            .when(p.glass, |s| {
                s.shadow(vec![
                    BoxShadow::new(px(0.), px(1.), p.highlight.alpha(0.13)).inset(),
                    BoxShadow::new(px(0.), px(-1.), p.shadow.opacity(0.3)).inset(),
                ])
            })
            .active(move |s| s.bg(p.control.blend(p.hover)))
    };
    button.child(text)
}

pub(crate) fn icon_button(id: impl Into<SharedString>, name: &str, p: Palette) -> Stateful<Div> {
    motion::feedback(interactive(action_row(id), p), p.hover, p.pressed)
        .size(px(p.control_height))
        .flex_none()
        .justify_center()
        .rounded_full()
        .when(p.experimental, |s| s.rounded(px(2.)))
        .active(move |s| s.bg(p.selected))
        .child(glyph(name, 16., p.ink))
}
