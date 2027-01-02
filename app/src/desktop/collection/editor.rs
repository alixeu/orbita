mod hooks;
mod roles;
mod teams;
mod tools;

use super::Tab;
use crate::desktop::{
    Desktop,
    ui::{self, BODY, CAPTION, button, col, ink, label, row},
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
    scroll: ScrollHandle,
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
    let block = col().w_full().min_w_0().flex_none().gap_2();
    if !p.experimental {
        return block.child(label(title, BODY, p.ink).font_weight(FontWeight::SEMIBOLD));
    }
    block.child(rail(title, p))
}

fn rail(title: impl Into<SharedString>, p: ui::Palette) -> Div {
    row()
        .flex_none()
        .min_w_0()
        .child(
            row()
                .relative()
                .pl_3()
                .pr_5()
                .py(px(2.))
                .min_w_0()
                .child(ink::print(move |w, o, x, y| {
                    ink::polygon(
                        w,
                        o,
                        p.ink,
                        &[(4., 2.), (x, 0.), (x - 14., y - 1.), (0., y)],
                    );
                }))
                .child(
                    label(title, 15., p.panel)
                        .font_weight(FontWeight::BLACK)
                        .min_w_0(),
                ),
        )
        .child(
            div()
                .flex_1()
                .relative()
                .h(px(24.))
                .child(ink::print(move |w, o, x, y| {
                    ink::polygon(
                        w,
                        o,
                        p.line,
                        &[(0., y * 0.48), (x, y * 0.5), (0., y * 0.58)],
                    );
                    for n in [0., 8., 16.] {
                        ink::polygon(
                            w,
                            o,
                            p.ink,
                            &[
                                (n + 6., 4.),
                                (n + 10., 4.),
                                (n + 3., y - 5.),
                                (n - 1., y - 5.),
                            ],
                        );
                    }
                })),
        )
}

fn identity(
    face: Option<usize>,
    title: &'static str,
    name: AnyElement,
    status: Option<String>,
    p: ui::Palette,
) -> Div {
    if !p.experimental {
        return section(title, p).child(name);
    }
    let stamp = match face {
        Some(index) => ui::avatar(index, 48.),
        None => crate::desktop::board::lettering("NAME", 38., p.ink).into_any_element(),
    };
    row()
        .relative()
        .w_full()
        .flex_none()
        .items_stretch()
        .min_h(px(82.))
        .child(ink::print(move |w, o, x, y| {
            ink::polygon(
                w,
                o,
                p.ink,
                &[(14., 4.), (x, 0.), (x - 18., y - 6.), (1., y)],
            );
            ink::polygon(
                w,
                o,
                p.accent_fill,
                &[(0., 0.), (161., 3.), (132., y - 3.), (0., y)],
            );
            ink::polygon(
                w,
                o,
                p.panel,
                &[(151., 0.), (162., 0.), (138., y), (126., y)],
            );
            ink::screen(w, o, 103., y * 0.6, p.panel.alpha(0.55));
        }))
        .child(
            col()
                .w(px(154.))
                .flex_none()
                .justify_center()
                .pl_3()
                .child(stamp)
                .child(label(title, BODY, p.ink).font_weight(FontWeight::BLACK)),
        )
        .child(
            col()
                .flex_1()
                .min_w_0()
                .pl_3()
                .pr_7()
                .py_3()
                .justify_center()
                .gap_1()
                .child(name)
                .when_some(status, |s, text| {
                    s.child(
                        label(text, CAPTION, p.panel)
                            .font_weight(FontWeight::BOLD)
                            .truncate(),
                    )
                }),
        )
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
        let p = self.palette;
        let control = match &fields[key].control {
            Control::Single(state) => {
                crate::desktop::input::standalone(Input::new(state).w_full().min_w_0(), p)
                    .when(p.experimental && key == "name", |s| {
                        s.h(px(46.))
                            .text_size(px(23.))
                            .line_height(px(30.))
                            .font_weight(FontWeight::BLACK)
                            .bg(p.panel)
                            .text_color(p.ink)
                    })
                    .into_any_element()
            }
            Control::Multi(state) => {
                crate::desktop::input::standalone(Textarea::new(state).w_full().min_w_0(), p)
                    .into_any_element()
            }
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
        let mut status = None;
        let (title, name) = match tab {
            Tab::Roles => {
                let role = shelf.roles.iter().find(|r| r.id == id).unwrap();
                if p.experimental {
                    let model = if role.model.is_empty() {
                        "继承项目默认"
                    } else {
                        &role.model
                    };
                    status = Some(format!(
                        "能力  {:02}   /   Hook  {:02}   /   模型  {model}",
                        role.tools.len(),
                        role.hooks.len()
                    ));
                }
                ("角色名称", &role.name)
            }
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
        // The poster owns the portrait while there is room for its 174 px rail and 580 px form.
        let face = if p.experimental
            && (self.content_width(window) < 754. || self.collection.load_error.is_some())
        {
            super::poster::face(&self.collection.working, tab, &id)
        } else {
            None
        };
        let mut pages = vec![(
            "档案",
            identity(face, title, name, status, p).into_any_element(),
        )];
        match tab {
            Tab::Roles => pages.extend(self.role_fields(&id, window, cx)),
            Tab::Teams => pages.push(("团队", self.team_fields(&id, window, cx))),
            Tab::Tools => pages.extend(self.tool_fields(&id, window, cx)),
            Tab::Hooks => pages.push(("Hook", self.hook_fields(&id, window, cx))),
            Tab::Workflows => unreachable!(),
        }
        let indexed = p.experimental && matches!(tab, Tab::Roles | Tab::Tools);
        let mut footer = row().flex_none().p_2().flex_wrap().gap_2().justify_end();
        if indexed {
            for (i, (title, _)) in pages.iter().enumerate() {
                footer = footer.child(
                    ui::menu_option(ui::action_row(format!("asset-jump-{i}")), p)
                        .aria_label(format!("跳转到{title}"))
                        .w_auto()
                        .px_2()
                        .gap(px(3.))
                        .relative()
                        .child(ink::ticket(p.ink, p.line))
                        .child(
                            label(format!("{:02}", i + 1), CAPTION, p.panel)
                                .italic()
                                .font_weight(FontWeight::BLACK),
                        )
                        .child(label(*title, BODY, p.panel).font_weight(FontWeight::BLACK))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.collection.editor.scroll.scroll_to_top_of_item(i);
                            cx.notify();
                        })),
                );
            }
            footer = footer.child(div().flex_1());
        }
        let content = col()
            .id(format!("asset-scroll-{id}"))
            .w_full()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .p_3()
            .gap_4()
            .when(indexed, |s| s.track_scroll(&self.collection.editor.scroll))
            .when(p.experimental, |s| s.gap_3())
            .children(pages.into_iter().map(|(_, page)| page));
        col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .child(content)
            .when(!p.experimental, |s| s.child(ui::divider(p)))
            .child(
                footer
                    .when(p.experimental, |s| {
                        s.border_t_2().border_color(p.ink).gap_1().px_2()
                    })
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
