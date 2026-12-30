mod hooks;
mod roles;
mod teams;
mod tools;

use super::Tab;
use crate::desktop::{
    Desktop,
    ui::{self, BODY, CAPTION, button, col, label, row},
};
use gpui::{
    base::input::{InputBaseState, InputModeKind},
    prelude::*,
    *,
};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use orbita::workflow::library::Shelf;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Editor {
    fields: HashMap<String, Field>,
    models_open: bool,
    alternate_hook: Option<orbita::workflow::library::HookAction>,
}

impl Editor {
    pub(super) fn composing_field(&self, window: &Window, cx: &App) -> Option<FocusHandle> {
        // A hidden Hook variant may still have a cached input and undo history.
        self.fields.values().find_map(|field| {
            let focus = match &field.control {
                Control::Single(input) if input.read(cx).is_composing() => input.focus_handle(cx),
                Control::Multi(input) if input.read(cx).is_composing() => input.focus_handle(cx),
                _ => return None,
            };
            focus.is_rendered(window).then_some(focus)
        })
    }
}

enum Control {
    Single(Entity<InputState>),
    Multi(Entity<TextareaState>),
}

struct Field {
    control: Control,
    committed: String,
    _subscription: Subscription,
}

fn changes<M: InputModeKind>(
    state: &Entity<InputBaseState<M>>,
    key: String,
    cx: &mut Context<Desktop>,
    changed: impl Fn(&mut Shelf, &str, String) + 'static,
) -> Subscription {
    cx.subscribe(state, move |this, state, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) && !state.read(cx).is_composing() {
            let c = &mut this.collection;
            let Some(field) = c.editor.fields.get_mut(&key) else {
                return;
            };
            field.committed = state.read(cx).value().to_string();
            changed(
                &mut c.working,
                c.selected.as_deref().unwrap(),
                field.committed.clone(),
            );
            cx.notify();
        }
    })
}

fn section(title: impl Into<SharedString>, p: ui::Palette) -> Div {
    col()
        .w_full()
        .min_w_0()
        .flex_none()
        .gap_2()
        .child(label(title, BODY, p.ink).font_weight(FontWeight::SEMIBOLD))
}

impl Desktop {
    pub(super) fn reset_asset_editor(&mut self) {
        self.collection.editor = Editor::default();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn asset_text(
        &mut self,
        key: &str,
        value: &str,
        placeholder: &str,
        multiline: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        changed: impl Fn(&mut Shelf, &str, String) + 'static,
    ) -> AnyElement {
        let fields = &mut self.collection.editor.fields;
        // Rebuild only on an external change, preserving selection, IME and undo while typing.
        if !fields.get(key).is_some_and(|f| {
            f.committed == value && matches!(f.control, Control::Multi(_)) == multiline
        }) {
            let (control, subscription) = if multiline {
                let state = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .placeholder(placeholder.to_owned())
                        .soft_wrap(true)
                        .auto_grow(3, 10)
                        .default_value(value.to_owned())
                });
                let sub = changes(&state, key.into(), cx, changed);
                (Control::Multi(state), sub)
            } else {
                let state = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder.to_owned())
                        .default_value(value.to_owned())
                });
                let sub = changes(&state, key.into(), cx, changed);
                (Control::Single(state), sub)
            };
            fields.insert(
                key.into(),
                Field {
                    control,
                    committed: value.into(),
                    _subscription: subscription,
                },
            );
        }
        let control = match &fields[key].control {
            Control::Single(state) => Input::new(state).w_full().min_w_0().into_any_element(),
            Control::Multi(state) => Textarea::new(state).w_full().min_w_0().into_any_element(),
        };
        div()
            .id(format!("asset-input-{key}"))
            .aria_label(placeholder.to_owned())
            .w_full()
            .min_w_0()
            .flex_none()
            .child(control)
            .into_any_element()
    }

    pub(super) fn asset_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let id = self.collection.selected.clone().unwrap();
        let shelf = &self.collection.working;
        let tab = self.collection.tab;
        let (title, name) = match tab {
            Tab::Roles => (
                "角色名称",
                &shelf.roles.iter().find(|r| r.id == id).unwrap().name,
            ),
            Tab::Tools => (
                "能力名称",
                &shelf.tools.iter().find(|r| r.id == id).unwrap().name,
            ),
            Tab::Teams => (
                "团队名称",
                &shelf.teams.iter().find(|r| r.id == id).unwrap().name,
            ),
            Tab::Hooks => (
                "Hook 名称",
                &shelf.hooks.iter().find(|r| r.id == id).unwrap().name,
            ),
            Tab::Workflows => unreachable!(),
        };
        let name = self.asset_text(
            "name",
            &name.clone(),
            title,
            false,
            window,
            cx,
            move |s, id, v| match tab {
                Tab::Roles => s.roles.iter_mut().find(|r| r.id == id).unwrap().name = v,
                Tab::Teams => s.teams.iter_mut().find(|r| r.id == id).unwrap().name = v,
                Tab::Tools => s.tools.iter_mut().find(|r| r.id == id).unwrap().name = v,
                Tab::Hooks => s.hooks.iter_mut().find(|r| r.id == id).unwrap().name = v,
                Tab::Workflows => unreachable!(),
            },
        );
        let form = match tab {
            Tab::Roles => self.role_fields(&id, window, cx),
            Tab::Teams => self.team_fields(&id, window, cx),
            Tab::Tools => self.tool_fields(&id, window, cx),
            Tab::Hooks => self.hook_fields(&id, window, cx),
            Tab::Workflows => unreachable!(),
        };
        let content = col()
            .id(format!("asset-scroll-{id}"))
            .w_full()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .p_3()
            .gap_4()
            .child(section(title, p).child(name))
            .child(form);
        col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .child(content)
            .child(ui::divider(p))
            .child(
                row()
                    .flex_none()
                    .p_2()
                    .flex_wrap()
                    .gap_2()
                    .justify_end()
                    .child(
                        button("asset-cancel", "取消", p, false).on_click(
                            cx.listener(|this, _, w, cx| this.cancel_collection_edit(w, cx)),
                        ),
                    )
                    .child(
                        button("asset-save", "保存到协作库", p, true)
                            .on_click(cx.listener(|this, _, w, cx| this.save_collection(w, cx))),
                    ),
            )
            .into_any_element()
    }
}
