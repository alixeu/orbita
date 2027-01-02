//! A composer Hook edits one version of one native input. It never submits a turn.
use super::{
    Desktop,
    collection::{AssetLabel, Tab},
    input,
    ui::*,
};
use crate::model::{Key, Page, conversation::View};
use gpui::{base::A11yDisabledExt, prelude::*, *};
use gpui_component::{input::TextareaState, tooltip::Tooltip};
use orbita::workflow::library::{Hook, HookAction};
use orbita_app::engine::authoring;
use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
pub(super) struct Quick {
    phase: Phase,
}

impl Quick {
    pub(super) fn menu_open(&self) -> bool {
        matches!(self.phase, Phase::Menu)
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Menu,
    Running(Edit, Request),
    Preview(Edit, String),
    Applied(Edit),
    Error(String),
}

struct Edit {
    editor: Entity<TextareaState>,
    draft: String,
    range: Range<usize>,
    title: String,
    instruction: String,
    note: bool,
}

struct Request {
    stop: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Desktop {
    pub(in crate::desktop) fn quick_pending(&self) -> bool {
        matches!(self.quick.phase, Phase::Running(..) | Phase::Preview(..))
    }

    fn quick_available(&self) -> bool {
        self.model.page == Page::Chat
            && matches!(self.model.conversation.view, View::Messages)
            && self.model.chat_submission().is_none()
            && !self.model.input_disabled(Key::Message)
            && self.search.is_none()
            && !self.modal()
    }

    pub(super) fn check_quick(&mut self, cx: &mut Context<Self>) {
        if matches!(self.quick.phase, Phase::Idle) {
            return;
        }
        let current = (self.quick_available() || self.work.composer_menu.is_some())
            && match &self.quick.phase {
                Phase::Running(edit, _) | Phase::Preview(edit, _) | Phase::Applied(edit) => {
                    self.message_editor() == Some(&edit.editor)
                        && self.model.value(Key::Message) == edit.draft
                        && edit.editor.read(cx).text() == edit.draft.as_str()
                        && !edit.editor.read(cx).is_composing()
                }
                _ => true,
            };
        if !current {
            self.quick.phase = Phase::Idle;
            cx.notify();
        }
    }

    fn dismiss_quick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restore_focus = !self.quick.menu_open();
        self.quick.phase = Phase::Idle;
        if restore_focus && let Some(editor) = self.message_editor() {
            window.focus(&editor.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(in crate::desktop) fn quick_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &event.keystroke;
        if !self.quick_available()
            || !self.message_focused(window, cx)
            || self
                .message_editor()
                .is_none_or(|e| e.read(cx).is_composing())
        {
            return false;
        }
        if key.key == "escape" && key.modifiers == Modifiers::default() {
            return self.escape_quick(window, cx);
        }
        let chord = Modifiers {
            platform: true,
            alt: true,
            ..Default::default()
        };
        if key.modifiers != chord {
            return false;
        }
        let Some(hook) = self.collection.shelf.hooks.iter().find(|h| {
            matches!(&h.action, HookAction::Composer { enabled: true, shortcut, .. }
                if !shortcut.is_empty() && shortcut == &key.key)
        }) else {
            return false;
        };
        if !event.is_held
            && !self.quick_pending()
            && !self.start_quick(hook.clone(), None, window, cx)
        {
            return false;
        }
        cx.stop_propagation();
        window.prevent_default();
        true
    }

    fn quick_source(&self, cx: &App) -> Option<(Range<usize>, &'static str)> {
        let editor = self.message_editor()?;
        let draft = self.model.value(Key::Message);
        let range = input::selection(editor, cx)?;
        if editor.read(cx).selections().len() != 1 || editor.read(cx).text() != draft {
            return None;
        }
        let (range, scope) = if range.is_empty() {
            (0..draft.len(), "全文")
        } else {
            (range, "选区")
        };
        (!draft[range.clone()].trim().is_empty()).then_some((range, scope))
    }

    fn start_quick(
        &mut self,
        hook: Hook,
        displayed_model: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.quick_available() || self.quick_pending() {
            return false;
        }
        let Some((range, scope)) = self.quick_source(cx) else {
            return false;
        };
        let HookAction::Composer {
            role,
            prompt,
            note,
            enabled: true,
            ..
        } = &hook.action
        else {
            return false;
        };
        let Some(previous) = self
            .collection
            .shelf
            .roles
            .iter()
            .find(|r| &r.id == role)
            .cloned()
        else {
            return false;
        };
        self.cancel_prediction(cx);
        // Another window may have changed which role receives this text.
        self.collection.reload(self.model.library.root());
        if self.collection.load_error.is_some()
            || !self.collection.shelf.hooks.contains(&hook)
            || !self.collection.shelf.roles.contains(&previous)
        {
            self.quick.phase =
                Phase::Error("协作库已更改或无法读取，请重新打开 Hook 菜单确认。".into());
            cx.notify();
            return true;
        }
        let mut role = previous;
        self.ensure_text_model(cx);
        // Resolving a shortcut never queues work while the picker is loading.
        let Some(Ok((model, thinking))) = self.quick_model(&role) else {
            self.quick.phase = Phase::Menu;
            cx.notify();
            return true;
        };
        let selected = format!("{model} · 思考强度 {thinking}");
        if displayed_model.is_some_and(|shown| shown != selected) {
            self.quick.phase =
                Phase::Error("模型或思考强度已更改，请重新打开 Hook 菜单确认。".into());
            cx.notify();
            return true;
        }
        role.model = model;
        role.thinking = thinking;
        let editor = self.message_editor().unwrap().clone();
        let draft = self.model.value(Key::Message);
        let selection = draft[range.clone()].to_owned();
        let note = *note;
        let prompt = prompt.clone();
        let edit = Edit {
            editor,
            draft: draft.to_owned(),
            instruction: orbita::pi::sessions::display_text(&prompt),
            range,
            title: format!(
                "{} · {} · {scope} · {}",
                hook.label_in(&self.collection.shelf),
                role.label_in(&self.collection.shelf),
                selected
            ),
            note,
        };
        let instruction = if note {
            format!("Return a separate note only.\n{prompt}")
        } else {
            prompt
        };
        let stop = Arc::new(AtomicBool::new(false));
        let token = stop.clone();
        let task = cx.spawn_in(window, async move |weak, cx| {
            let cancel = token.clone();
            let result = cx
                .background_executor()
                .spawn(async move { authoring::rewrite(&role, &instruction, &selection, &cancel) })
                .await;
            let _ = weak.update_in(cx, |this, _, cx| {
                this.check_quick(cx);
                let Phase::Running(_, request) = &this.quick.phase else {
                    return;
                };
                if !Arc::ptr_eq(&request.stop, &token) {
                    return;
                }
                let Phase::Running(edit, _) = std::mem::take(&mut this.quick.phase) else {
                    unreachable!()
                };
                this.quick.phase = match result {
                    Ok(text) => Phase::Preview(edit, text),
                    Err(error) => {
                        Phase::Error(orbita::pi::sessions::display_text(&error.to_string()))
                    }
                };
                cx.notify();
            });
        });
        self.quick.phase = Phase::Running(edit, Request { stop, _task: task });
        cx.notify();
        true
    }

    fn apply_quick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.check_quick(cx);
        let Phase::Preview(mut edit, result) = std::mem::take(&mut self.quick.phase) else {
            return;
        };
        if edit.note {
            return;
        }
        window.focus(&edit.editor.focus_handle(cx), cx);
        edit.editor.update(cx, |state, cx| {
            state.set_selected_range(edit.range.clone(), cx);
            state.replace(result, window, cx);
        });
        // Commit before the queued Change event, so applying never requests a prediction.
        self.flush_inputs(cx);
        if self.model.value(Key::Message) != edit.draft {
            edit.draft = self.model.value(Key::Message).to_owned();
            self.quick.phase = Phase::Applied(edit);
        }
        cx.notify();
    }

    pub(super) fn escape_quick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if matches!(self.quick.phase, Phase::Idle)
            || self
                .message_editor()
                .is_none_or(|e| e.read(cx).is_composing())
        {
            return false;
        }
        self.dismiss_quick(window, cx);
        cx.stop_propagation();
        window.prevent_default();
        true
    }

    fn quick_menu(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let source = self.quick_source(cx).map(|(_, scope)| scope);
        let mut list = col()
            .id("quick-options")
            .max_h(px(104.))
            .overflow_y_scroll();
        let mut count = 0;
        let mut default_error = None;
        let shelf = &self.collection.shelf;
        for hook in &shelf.hooks {
            let HookAction::Composer {
                role,
                shortcut,
                note,
                prompt,
                enabled: true,
            } = &hook.action
            else {
                continue;
            };
            let Some(role) = self.collection.shelf.roles.iter().find(|r| r.id == *role) else {
                continue;
            };
            let (model, ready) = match self.quick_model(role) {
                Some(Ok((id, level))) => (format!("{id} · 思考强度 {level}"), true),
                Some(Err(error)) => {
                    default_error = Some(error);
                    ("模型或思考强度不可用".to_owned(), false)
                }
                None => ("正在读取本机 Pi 模型…".to_owned(), false),
            };
            let kind = if *note { "旁注" } else { "改写" };
            let key = if shortcut.is_empty() {
                String::new()
            } else {
                format!("⌥⌘{}", shortcut.to_ascii_uppercase())
            };
            let role_name = role.label_in(shelf);
            let action = format!("{} · {kind} · {role_name}", hook.label_in(shelf));
            let safe = orbita::pi::sessions::display_text(prompt);
            let line = safe.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut chars = line.chars();
            let mut summary: String = chars.by_ref().take(72).collect();
            if chars.next().is_some() {
                summary.push('…');
            }
            let title = format!("{action} · {model}\n处理要求　{summary}");
            let option = menu_option(action_row(format!("quick-{}", hook.id)), p)
                .aria_label(format!("{title} {key}"))
                .when(p.experimental, |s| {
                    let initial = role_name.trim().chars().take(1).collect::<String>();
                    s.bg(p.bg).child(
                        row()
                            .relative()
                            .flex_none()
                            .size(px(34.))
                            .justify_center()
                            .child(ink::ticket(p.ink, p.accent_fill))
                            .child(
                                label(initial, 17., p.panel)
                                    .font_weight(FontWeight::BLACK)
                                    .italic(),
                            ),
                    )
                })
                .gap_2()
                .py_1()
                .child(
                    col()
                        .min_w_0()
                        .flex_1()
                        .child(
                            label(action, BODY, p.ink)
                                .when(p.experimental, |s| s.font_weight(FontWeight::BOLD))
                                .truncate(),
                        )
                        .child(
                            label(
                                model.to_owned(),
                                CAPTION,
                                if p.experimental && ready {
                                    p.ok
                                } else {
                                    p.muted
                                },
                            )
                            .truncate(),
                        ),
                )
                .tooltip(move |w, c| Tooltip::new(title.clone()).build(w, c))
                .child(if p.experimental && !key.is_empty() {
                    row()
                        .relative()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .child(ink::ticket(p.ink, p.accent_fill))
                        .child(label(key, CAPTION, p.panel).font_weight(FontWeight::BOLD))
                } else {
                    label(key, CAPTION, p.accent)
                });
            let enabled = source.is_some() && ready;
            let option = if enabled {
                let hook = hook.clone();
                let displayed = model.to_owned();
                option.on_click(cx.listener(move |this, _, w, c| {
                    if !matches!(this.quick.phase, Phase::Menu) {
                        return;
                    }
                    if !this.start_quick(hook.clone(), Some(&displayed), w, c) {
                        this.quick.phase = Phase::Error("草稿已变化，请重新选择文字。".into());
                        c.notify();
                    }
                }))
            } else {
                option.opacity(0.5).tab_stop(false).cursor_default()
            };
            list = list.child(option.a11y_disabled(!enabled));
            count += 1;
        }
        let hint = match (count, source) {
            (0, _) => "还没有启用的输入框 Hook。新建后可指定角色和快捷键。".to_owned(),
            (_, None) => "请先输入文字。模型将收到处理要求、角色指令和选区或全文，可能外发并计费。"
                .to_owned(),
            (_, Some(scope)) => {
                format!(
                    "点击 Hook 或按快捷键，向所示模型发送处理要求、角色指令和{scope}，可能外发并计费。不附带会话记录或附件。"
                )
            }
        };
        col()
            .w_full()
            .min_w_0()
            .gap_1()
            .rounded(px(10.))
            .bg(p.well)
            .p_2()
            .when(p.experimental, |s| {
                s.rounded_none()
                    .border_1()
                    .border_color(p.ink)
                    .relative()
                    .pb(px(12.))
                    .child(ink::rule())
            })
            .child(if p.experimental {
                row()
                    .gap_2()
                    .child(
                        row()
                            .relative()
                            .flex_none()
                            .px_3()
                            .py_1()
                            .child(ink::ticket(p.accent_fill, p.ink))
                            .child(
                                label("HOOK", BODY, p.ink)
                                    .font_weight(FontWeight::BLACK)
                                    .italic(),
                            ),
                    )
                    .child(label(hint, CAPTION, p.muted).min_w_0().flex_1())
            } else {
                label(hint, CAPTION, p.muted)
            })
            .when(count > 0, |v| v.child(list))
            .when_some(default_error, |v, error| {
                v.child(
                    row()
                        .gap_2()
                        .child(
                            label(error.to_owned(), CAPTION, p.danger)
                                .min_w_0()
                                .flex_1(),
                        )
                        .child(
                            button("quick-model-refresh", "重试", p, false)
                                .h(px(26.))
                                .px_2()
                                .on_click(cx.listener(|this, _, _, c| this.refresh_text_model(c))),
                        ),
                )
            })
            .child(
                row()
                    .gap_2()
                    .child(
                        button("quick-new", "新建 Hook", p, p.experimental)
                            .h(px(26.))
                            .px_2()
                            .on_click(cx.listener(|this, _, w, c| {
                                this.quick.phase = Phase::Idle;
                                this.edit_asset(Tab::Hooks, None, w, c);
                            })),
                    )
                    .child(
                        button("quick-library", "管理", p, false)
                            .h(px(26.))
                            .px_2()
                            .on_click(cx.listener(|this, _, w, c| {
                                this.quick.phase = Phase::Idle;
                                this.open_collection(Tab::Hooks, w, c);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        button("quick-collapse", "收起", p, false)
                            .h(px(26.))
                            .px_2()
                            .on_click(cx.listener(|this, _, w, c| this.dismiss_quick(w, c))),
                    ),
            )
    }

    pub(in crate::desktop) fn open_quick_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quick_available() || self.quick_pending() {
            return;
        }
        if matches!(self.quick.phase, Phase::Menu) {
            self.dismiss_quick(window, cx);
            return;
        }
        self.cancel_prediction(cx);
        self.collection.reload(self.model.library.root());
        if let Some(error) = &self.collection.load_error {
            self.quick.phase = Phase::Error(error.clone());
            cx.notify();
            return;
        }
        self.ensure_text_model(cx);
        self.quick.phase = Phase::Menu;
        cx.notify();
    }

    pub(in crate::desktop) fn quick_panel(&self, cx: &Context<Self>) -> AnyElement {
        let p = self.palette;
        let close = |title| {
            button("quick-close", title, p, false)
                .h(px(26.))
                .px_2()
                .on_click(cx.listener(|this, _, w, c| this.dismiss_quick(w, c)))
        };
        let header = |title: String| {
            row()
                .gap_2()
                .min_w_0()
                .when(p.experimental, |s| {
                    s.child(
                        row()
                            .relative()
                            .flex_none()
                            .px_3()
                            .py_1()
                            .child(ink::ticket(p.ink, p.accent_fill))
                            .child(
                                label("HOOK", BODY, p.panel)
                                    .font_weight(FontWeight::BLACK)
                                    .italic(),
                            ),
                    )
                })
                .child(
                    label(title.clone(), CAPTION, p.muted)
                        .when(p.experimental, |s| {
                            s.font_weight(FontWeight::BOLD).text_color(p.ink)
                        })
                        .id("quick-result-title")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .tooltip(move |w, c| Tooltip::new(title.clone()).build(w, c)),
                )
        };
        let panel = col()
            .w_full()
            .min_w_0()
            .gap_1()
            .rounded(px(10.))
            .bg(p.well)
            .when(p.experimental, |s| {
                s.rounded_none().border_l_4().border_color(p.accent_fill)
            })
            .p_2();
        match &self.quick.phase {
            Phase::Idle => return div().hidden().into_any_element(),
            Phase::Menu => self.quick_menu(cx),
            Phase::Running(edit, _) => panel
                .child(header(format!("{} · 处理中…", edit.title)).child(close("取消")))
                .child(label(format!("要求　{}", edit.instruction), CAPTION, p.muted).truncate()),
            Phase::Preview(edit, text) => {
                let original = &edit.draft[edit.range.clone()];
                let action = header(edit.title.clone())
                    .child(close(if edit.note { "关闭" } else { "放弃" }))
                    .when(!edit.note && original != text, |bar| {
                        bar.child(
                            button("quick-apply", "采用", p, true)
                                .h(px(26.))
                                .px_2()
                                .on_click(cx.listener(|this, _, w, c| this.apply_quick(w, c))),
                        )
                    });
                panel.child(action).child(
                    col()
                        .id("quick-comparison")
                        .max_h(px(126.))
                        .overflow_y_scroll()
                        .gap_1()
                        .child(label(
                            format!("要求　{}", edit.instruction),
                            CAPTION,
                            p.muted,
                        ))
                        .child(label(
                            format!("原文　{}", orbita::pi::sessions::display_text(original)),
                            BODY,
                            p.muted,
                        ))
                        .child(label(
                            if edit.note {
                                "旁注"
                            } else if original == text {
                                "原文无需修改"
                            } else {
                                "建议"
                            },
                            CAPTION,
                            p.accent,
                        ))
                        .child(
                            label(orbita::pi::sessions::display_text(text), BODY, p.ink)
                                .when(p.experimental, |s| {
                                    s.bg(p.bg).border_l_2().border_color(p.ok).pl_2()
                                }),
                        ),
                )
            }
            Phase::Applied(edit) => panel.child(
                header(format!("已采用 · 尚未发送 · {}", edit.title))
                    .child(
                        button("quick-undo", "撤销", p, false)
                            .h(px(26.))
                            .px_2()
                            .on_click(cx.listener(|this, _, w, c| {
                                this.check_quick(c);
                                if matches!(this.quick.phase, Phase::Applied(_)) {
                                    this.dismiss_quick(w, c);
                                    w.dispatch_action(Box::new(gpui_component::input::Undo), c);
                                }
                            })),
                    )
                    .child(close("完成")),
            ),
            Phase::Error(message) => panel.child(
                row()
                    .gap_2()
                    .child(label(message.clone(), CAPTION, p.danger).flex_1())
                    .child(close("关闭")),
            ),
        }
        .into_any_element()
    }
}
