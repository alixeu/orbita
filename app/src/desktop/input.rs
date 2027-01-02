//! Native inputs are editing sessions. Model values remain authoritative across
//! navigation, while a redraw must leave selection, undo and marked text alone.
use super::{Desktop, ui};
use crate::model::{
    Key, Model, Page, details,
    studio::{self, inspector, rules},
};
use gpui::base::input::{InputBaseState, InputModeKind};
use gpui::{
    AnyElement, App, Context, Entity, EntityId, FocusHandle, Focusable, Subscription, Window, div,
    prelude::*, px, rems,
};
use gpui_component::Sizable;
use gpui_component::input::{Input, InputEvent, InputState, RopeExt, Textarea, TextareaState};
use std::{collections::HashMap, ops::Range, path::PathBuf};

pub(super) const PAD_X: f32 = 9.;
pub(super) const PAD_Y: f32 = 5.;
const TEMPLATE_PAD_Y: f32 = 12.;
const TEXTAREA_LINE: f32 = 19.;

// Keep the component frame so its focus ring, selection and auto-grow measurements
// stay attached to the native editor, including read-only copy surfaces.
pub(super) fn standalone<T: Styled>(input: T, p: ui::Palette) -> T {
    if !p.experimental {
        return input;
    }
    #[cfg(target_os = "macos")]
    let input = input.font_family("PingFang SC");
    input
        .min_w_0()
        .rounded(px(0.))
        .bg(p.bg)
        .border_1()
        .border_color(p.line)
        .text_color(p.ink)
        .text_size(rems(1.))
}

#[derive(Default)]
pub(super) struct Inputs(HashMap<Key, Editor>);

enum Field {
    Single(Entity<InputState>),
    Multi(Entity<TextareaState>),
}

impl Field {
    fn entity_id(&self) -> EntityId {
        match self {
            Self::Single(state) => state.entity_id(),
            Self::Multi(state) => state.entity_id(),
        }
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Single(state) => state.focus_handle(cx),
            Self::Multi(state) => state.focus_handle(cx),
        }
    }
}

struct Editor {
    state: Field,
    owner: Owner,
    committed: String,
    selection: Option<Range<usize>>,
    placeholder: String,
    _subscriptions: [Subscription; 2],
}

// Equal text (especially an empty string) does not imply equal undo history.
#[derive(PartialEq)]
struct Owner {
    project: Option<PathBuf>,
    document: Document,
}

#[derive(PartialEq)]
enum Document {
    Conversation(Option<String>),
    Question(Page, Option<String>, String),
    Details(Option<String>, details::Selection),
    Brief(Option<String>, orbita_app::engine::Source),
    Rule(Option<String>, Option<usize>),
    Studio(Option<String>, Option<(String, String)>),
    Template,
}

impl Owner {
    fn current(model: &Model, key: Key) -> Option<Self> {
        let thread = || model.talk.as_ref().map(|t| t.id.clone());
        let task = || model.run.as_ref().map(|r| r.id.clone());
        let document = match key {
            Key::Message | Key::ChatField(_) => Document::Conversation(thread()),
            Key::Other(i) => {
                // A different request can have fewer questions. Validate before
                // calling Model::value, which indexes directly into its notes.
                let form = model.form.as_ref()?;
                let decision = &form.requests.get(form.request)?.decision;
                decision.questions.get(i)?;
                let id = if form.source == Page::Chat {
                    thread()
                } else {
                    task()
                };
                Document::Question(form.source, id, decision.id.clone())
            }
            Key::DetailsText => Document::Details(task(), model.details.selection),
            Key::Brief => Document::Brief(
                model.library.active().map(str::to_owned),
                model.launch.source.clone(),
            ),
            rules::SAMPLE
            | rules::NAME
            | rules::MESSAGE
            | rules::VALUE
            | rules::TRIAL
            | rules::AGENT_MODEL => {
                // Each trigger has its own sampling instruction, while the
                // name belongs to the entire rule and survives tab changes.
                let source = match model.studio.rules.sheet()? {
                    rules::Sheet::Named(form) => (key != rules::NAME).then_some(form.selected),
                    rules::Sheet::Edit(_) if key != rules::NAME => None,
                    rules::Sheet::Preview(_) if key == rules::TRIAL => None,
                    rules::Sheet::Agent { .. } if key == rules::AGENT_MODEL => None,
                    _ => return None,
                };
                Document::Rule(model.studio.key().map(str::to_owned), source)
            }
            Key::Studio(_) => {
                let studio = &model.studio;
                let role = &studio.inspector;
                let target = match key {
                    studio::GOAL | studio::RENAME | studio::BRIEF | studio::prose::INPUT => None,
                    _ if role.open() => Some((role.source.clone(), role.id.clone())),
                    _ => return None,
                };
                Document::Studio(studio.key().map(str::to_owned), target)
            }
            _ => Document::Template,
        };
        Some(Self {
            project: model.library.project().map(ToOwned::to_owned),
            document,
        })
    }
}

impl Editor {
    fn current(&self, model: &Model, key: Key) -> bool {
        Owner::current(model, key).as_ref() == Some(&self.owner)
            && self.committed == model.editor_value(key)
    }

    fn commit(&mut self, model: &mut Model, key: Key, changed: bool, cx: &App) -> bool {
        if model.input_disabled(key) || self.selection.is_none() || !self.current(model, key) {
            return false;
        }
        let text = match &self.state {
            Field::Single(state) => state.read(cx).text(),
            Field::Multi(state) => state.read(cx).text(),
        };
        let different = text != self.committed.as_str();
        if different {
            self.committed = text.to_string();
            model.set_input(key, self.committed.clone());
        }
        // Pasting identical text still makes a translated instruction literal.
        if changed || different {
            model.studio.inspector.user_edited(key);
        }
        changed || different
    }
}

fn rows(key: Key) -> (usize, usize) {
    match key {
        studio::GOAL => (3, 5),
        inspector::PROMPT => (5, 10),
        inspector::RAW => (8, 16),
        // GPUI measures default text after layout. Reserve both the quote header and its first line.
        Key::Message => (2, 5),
        _ => (3, 7),
    }
}

pub(super) fn selection<M: InputModeKind>(
    state: &Entity<InputBaseState<M>>,
    cx: &App,
) -> Option<Range<usize>> {
    let input = state.read(cx);
    (!input.is_composing()).then(|| input.selected_range())
}

fn subscriptions<M: InputModeKind>(
    key: Key,
    state: &Entity<InputBaseState<M>>,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> [Subscription; 2] {
    let events = cx.subscribe_in(
        state,
        window,
        move |this, state, event: &InputEvent, window, cx| {
            let Some(editor) = this
                .inputs
                .0
                .get_mut(&key)
                .filter(|e| e.state.entity_id() == state.entity_id())
            else {
                return;
            };
            if matches!(event, InputEvent::Focus | InputEvent::Blur) {
                if key == Key::Message && matches!(event, InputEvent::Blur) {
                    this.cancel_prediction(cx);
                }
                cx.notify();
            } else if matches!(event, InputEvent::Change) {
                editor.selection = selection(state, cx);
                let predict = key == Key::Message
                    && editor.selection.is_some()
                    && state.read(cx).text() != editor.committed.as_str();
                if editor.commit(&mut this.model, key, true, cx) {
                    if predict && let Field::Multi(input) = &editor.state {
                        let input = input.clone();
                        this.schedule_prediction(&input, window, cx);
                    }
                    cx.notify();
                }
            }
        },
    );
    // Mouse drags, keyboard selection and IME preedit notify without
    // emitting Change. Keep a byte range even after focus moves away.
    let observer = cx.observe_in(state, window, move |this, state, _, cx| {
        if let Some(editor) = this
            .inputs
            .0
            .get_mut(&key)
            .filter(|e| e.state.entity_id() == state.entity_id())
        {
            let previous = editor.selection.clone();
            editor.selection = selection(&state, cx);
            if key == Key::Message {
                let refresh = previous != editor.selection;
                if state.read(cx).selections().len() != 1
                    || !super::prediction::eligible(&editor.committed, editor.selection.clone())
                {
                    this.cancel_prediction(cx);
                }
                this.check_quick(cx);
                if refresh && this.quick.menu_open() {
                    cx.notify();
                }
            }
        }
    });
    [events, observer]
}

impl Desktop {
    pub(super) fn field_selection(&self, key: Key, _cx: &App) -> Option<Range<usize>> {
        let editor = self.inputs.0.get(&key)?;
        if !editor.current(&self.model, key) {
            return None;
        }
        editor.selection.clone()
    }

    pub(super) fn predict_current_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .inputs
            .0
            .get(&Key::Message)
            .filter(|e| e.current(&self.model, Key::Message))
        else {
            return;
        };
        let Field::Multi(state) = &editor.state else {
            return;
        };
        let state = state.clone();
        let Some(range) = selection(&state, cx) else {
            return;
        };
        if !range.is_empty() {
            return;
        }
        state.update(cx, |input, cx| {
            let end = input.text().offset_to_position(input.text().len());
            input.set_cursor_position(end, window, cx);
        });
        self.schedule_prediction(&state, window, cx);
        cx.notify();
    }

    pub(super) fn message_editor(&self) -> Option<&Entity<TextareaState>> {
        let editor = self.inputs.0.get(&Key::Message)?;
        match &editor.state {
            Field::Multi(state) if editor.current(&self.model, Key::Message) => Some(state),
            _ => None,
        }
    }

    pub(super) fn input_focused(&self, window: &Window, cx: &App) -> bool {
        self.inputs
            .0
            .values()
            .any(|e| e.state.focus_handle(cx).is_focused(window))
    }

    pub(super) fn message_focused(&self, window: &Window, cx: &App) -> bool {
        !self.model.input_disabled(Key::Message)
            && self
                .inputs
                .0
                .get(&Key::Message)
                .is_some_and(|editor| editor.state.focus_handle(cx).is_focused(window))
    }

    pub(super) fn flush_inputs(&mut self, cx: &mut Context<Self>) {
        for (&key, editor) in &mut self.inputs.0 {
            editor.commit(&mut self.model, key, false, cx);
        }
    }

    pub(super) fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.check_quick(cx);
        self.check_prediction(window, cx);
        self.inputs.0.retain(|&key, editor| {
            let keep = editor.current(&self.model, key);
            if !keep && editor.state.focus_handle(cx).is_focused(window) {
                window.blur(cx);
            }
            keep
        });
    }

    fn template_height(&self, key: Key, window: &Window) -> Option<f32> {
        let scale = f32::from(window.rem_size()) / ui::BODY;
        let label = |size: f32| (size * 1.45 * scale).round();
        let fields = match key {
            Key::TemplateText => label(13.),
            // Two labels, their gaps and the single-line identity inputs.
            Key::EntryPrompt => 2. * (label(ui::BODY) + f32::from(window.rem_size()) / 4.) + 32.,
            _ => return None,
        };
        // Four form gaps, divider, footer and the field's outer border.
        let available = self.content_height(window)
            - 2. * ui::PAGE_PAD
            - 4. * ui::SECTION_GAP
            - label(ui::TITLE)
            - fields
            - 1.
            - 32.
            - 2.;
        let line = (TEXTAREA_LINE * scale).round();
        let padding = 2. * TEMPLATE_PAD_Y;
        let rows = ((available - padding) / line).floor().max(5.);
        Some(rows * line + padding)
    }

    pub(super) fn field(
        &mut self,
        key: Key,
        placeholder: &str,
        multiline: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(owner) = Owner::current(&self.model, key) else {
            return div().into_any_element();
        };
        let template_height = self.template_height(key, window);
        let value = self.model.editor_value(key);
        if !self.inputs.0.get(&key).is_some_and(|e| {
            e.owner == owner
                && e.committed == value
                && matches!(e.state, Field::Multi(_)) == multiline
        }) {
            let (state, subscriptions) = if multiline {
                let state = cx.new(|cx| {
                    let state = TextareaState::new(window, cx);
                    let state = if template_height.is_some() {
                        state
                    } else {
                        let (min, max) = rows(key);
                        state.auto_grow(min, max)
                    };
                    state
                        .placeholder(placeholder.to_owned())
                        .soft_wrap(true)
                        .default_value(value.to_owned())
                });
                let subscriptions = subscriptions(key, &state, window, cx);
                (Field::Multi(state), subscriptions)
            } else {
                let state = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder.to_owned())
                        .default_value(value.to_owned())
                });
                let subscriptions = subscriptions(key, &state, window, cx);
                (Field::Single(state), subscriptions)
            };
            self.inputs.0.insert(
                key,
                Editor {
                    state,
                    owner,
                    committed: value.to_owned(),
                    selection: Some(0..0),
                    placeholder: placeholder.into(),
                    _subscriptions: subscriptions,
                },
            );
        }
        let predict = key == Key::Message;
        let ghost = if predict
            && self.check_prediction(window, cx)
            && let Field::Multi(state) = &self.inputs.0[&key].state
        {
            self.ghost(state, window, cx)
        } else {
            None
        };
        let editor = self.inputs.0.get_mut(&key).unwrap();
        if editor.placeholder != placeholder {
            editor.placeholder = placeholder.into();
            match &editor.state {
                Field::Single(state) => state.update(cx, |state, cx| {
                    state.set_placeholder(placeholder.to_owned(), window, cx)
                }),
                Field::Multi(state) => state.update(cx, |state, cx| {
                    state.set_placeholder(placeholder.to_owned(), window, cx)
                }),
            }
        }
        let p = self.palette;
        let disabled = self.model.input_disabled(key);
        if key == Key::Message && std::mem::take(&mut self.model.conversation.focus_composer) {
            let handle = editor.state.focus_handle(cx);
            cx.on_next_frame(window, move |this, window, cx| {
                if handle.is_rendered(window) && !this.modal() && !this.model.input_disabled(key) {
                    window.focus(&handle, cx);
                }
            });
        }
        let focused = editor.state.focus_handle(cx).is_focused(window) && !disabled;
        let goal = key == studio::GOAL;
        let color = if disabled { p.disabled } else { p.ink };
        let input = match &editor.state {
            Field::Single(state) => Input::new(state)
                .appearance(false)
                .disabled(disabled)
                .w_full()
                .min_w_0()
                .flex_none()
                .text_color(color)
                .text_size(rems(1.))
                .line_height(rems(18. / ui::BODY))
                .px(px(PAD_X))
                .py(px(PAD_Y))
                .h(px(30.))
                .into_any_element(),
            Field::Multi(state) => Textarea::new(state)
                .appearance(false)
                .disabled(disabled)
                .w_full()
                .min_w_0()
                .flex_none()
                .text_color(color)
                // Keep wrapping and painted CJK punctuation on the same face.
                .when(cfg!(target_os = "macos"), |input| {
                    input.font_family("PingFang SC")
                })
                .text_size(rems(if goal { 15. / ui::BODY } else { 1. }))
                .line_height(rems(if goal { 22. } else { TEXTAREA_LINE } / ui::BODY))
                .when(goal, |input| input.px_1().py_1())
                .when(!goal, |input| input.px(px(PAD_X)).py(px(PAD_Y)))
                // XSmall removes internal vertical padding, so the scroll mask
                // ends at the last whole line. Keep the inset outside that mask.
                .when_some(template_height, |input, height| {
                    input
                        .xsmall()
                        .h(px(height))
                        .px(px(15.))
                        .py(px(TEMPLATE_PAD_Y))
                })
                .into_any_element(),
        };
        // The composer draws the message field's surface and focus ring.
        let framed = !goal && !predict;
        let field = if framed { ui::field(p) } else { div() }
            .id(("field", editor.state.entity_id()))
            .w_full()
            .min_w_0()
            .flex_none()
            .when(framed, |container| {
                container
                    .border_1()
                    .border_color(if focused { p.focus } else { p.line })
                    .when(p.experimental, |s| {
                        s.rounded(px(0.))
                            .bg(p.bg)
                            .border_b_2()
                            .border_color(if focused { p.focus } else { p.line })
                    })
                    .when(!disabled && !focused, |container| {
                        container.hover(move |s| s.border_color(p.focus.opacity(0.45)))
                    })
            })
            .when(predict, |field| {
                field
                    .relative()
                    .overflow_hidden()
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::IndentInline, window, cx| {
                            this.prediction_key(true, window, cx)
                        },
                    ))
                    .capture_action(cx.listener(
                        |this, _: &gpui_component::input::Escape, window, cx| {
                            if !this.escape_quick(window, cx) {
                                this.prediction_key(false, window, cx)
                            }
                        },
                    ))
            })
            .child(input)
            .children(ghost);
        field.into_any_element()
    }
}
