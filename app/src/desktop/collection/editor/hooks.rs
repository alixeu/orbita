//! Edit reusable hooks. Only the workflow matcher runs during preview.
use crate::desktop::collection::AssetLabel;
use crate::{
    desktop::{Desktop, ui::*},
    model::studio::rules,
};
use gpui::{prelude::*, *};
use orbita::workflow::{
    config, hooks,
    library::{HookAction, Shelf},
};
use orbita_app::engine::workflows::Event;
use serde_json::{Value, json};

mod workflow;

fn action<'a>(shelf: &'a mut Shelf, id: &str) -> &'a mut HookAction {
    &mut shelf
        .hooks
        .iter_mut()
        .find(|h| h.id == id)
        .expect("selected hook")
        .action
}

fn options() -> Div {
    row().flex_wrap().gap(px(5.)).flex_none()
}
fn stack() -> Div {
    col().min_w_0().flex_none().gap(px(8.))
}
fn title(text: &str, p: Palette) -> Div {
    label(text.to_owned(), BODY, p.ink).font_weight(FontWeight::MEDIUM)
}

impl Desktop {
    fn hook_choice(
        &self,
        key: &str,
        text: &str,
        active: bool,
        cx: &Context<Self>,
        change: impl Fn(&mut Self, &str) + 'static,
    ) -> Stateful<Div> {
        let p = self.palette;
        menu_option(action_row(format!("hook-{key}")), p)
            .aria_label(text.to_owned())
            .aria_selected(active)
            .w_auto()
            .max_w_full()
            .min_h(px(29.))
            .px(px(9.))
            .py(px(4.))
            .bg(if active { p.soft } else { p.well })
            .child(label(text.to_owned(), BODY, if active { p.accent } else { p.ink }).min_w_0())
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(id) = this.collection.selected.clone() {
                    change(this, &id);
                    cx.notify();
                }
            }))
    }

    pub(super) fn hook_fields(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let current = action(&mut self.collection.working, id).clone();
        let composer = matches!(current, HookAction::Composer { .. });
        let mut locations = options();
        let bound = self
            .collection
            .working
            .roles
            .iter()
            .any(|r| r.hooks.iter().any(|h| h == id));
        for (input, name) in [(true, "聊天输入框"), (false, "工作流")] {
            if input && bound {
                continue;
            }
            locations = locations.child(self.hook_choice(
                name,
                name,
                input == composer,
                cx,
                move |this, id| {
                    let current = action(&mut this.collection.working, id);
                    if input != matches!(current, HookAction::Composer { .. }) {
                        let other =
                            this.collection
                                .editor
                                .alternate_hook
                                .take()
                                .unwrap_or_else(|| {
                                    if input {
                                        HookAction::default()
                                    } else {
                                        HookAction::Workflow {
                                            event: "after_tool".into(),
                                            rule: json!({"tool":"delegate_task","handler":rules::SEND,"async":true,"message":"","recipient":""}),
                                        }
                                    }
                                });
                        this.collection.editor.alternate_hook =
                            Some(std::mem::replace(current, other));
                    }
                },
            ));
        }
        let fields = match current {
            HookAction::Composer {
                role,
                prompt,
                shortcut,
                enabled,
                note,
            } => {
                let mut picker = options();
                for r in &self.collection.working.roles {
                    let rid = r.id.clone();
                    picker = picker.child(self.hook_choice(
                        &format!("role-{rid}"),
                        &r.label_in(&self.collection.working),
                        rid == role,
                        cx,
                        move |this, id| {
                            if let HookAction::Composer { role, .. } =
                                action(&mut this.collection.working, id)
                            {
                                role.clone_from(&rid)
                            }
                        },
                    ));
                }
                let mut content = stack()
                    .child(title("处理角色", p))
                    .child(picker)
                    .child(label(
                        "启用时只能使用 Pi 默认模型或完整的 provider/model，不能用项目别名。",
                        CAPTION,
                        p.muted,
                    ));
                let selected = self.collection.working.roles.iter().find(|r| r.id == role);
                let processor = selected.map(|r| r.label_in(&self.collection.working));
                let alias = selected.is_some_and(|r| !r.model.is_empty() && !r.model.contains('/'));
                if let Some(r) = selected {
                    let model = if r.model.is_empty() {
                        "Pi 默认模型"
                    } else {
                        &r.model
                    };
                    content = content.child(label(
                        format!("{} · {model}", r.label_in(&self.collection.working)),
                        BODY,
                        if alias { p.warn } else { p.muted },
                    ));
                }
                if self.collection.working.roles.is_empty() {
                    content = content.child(label("请先到角色页创建一位处理者。", BODY, p.warn));
                }
                let instructions = self.asset_text(
                    "composer-prompt",
                    &prompt,
                    "希望角色怎样处理选区或草稿？",
                    true,
                    window,
                    cx,
                    |s, id, value| {
                        if let HookAction::Composer { prompt, .. } = action(s, id) {
                            *prompt = value
                        }
                    },
                );
                let key = self.asset_text(
                    "composer-shortcut",
                    &shortcut,
                    "填一个小写英文字母，留空仅用菜单",
                    false,
                    window,
                    cx,
                    |s, id, value| {
                        if let HookAction::Composer { shortcut, .. } = action(s, id) {
                            *shortcut = value
                        }
                    },
                );
                let mut result = options();
                let mut state = options();
                for (value, mode, status) in
                    [(false, "预览后替换", "暂停"), (true, "仅旁注", "启用")]
                {
                    result = result.child(self.hook_choice(
                        mode,
                        mode,
                        note == value,
                        cx,
                        move |this, id| {
                            if let HookAction::Composer { note, .. } =
                                action(&mut this.collection.working, id)
                            {
                                *note = value
                            }
                        },
                    ));
                    state = state.child(self.hook_choice(
                        status,
                        status,
                        enabled == value,
                        cx,
                        move |this, id| {
                            if let HookAction::Composer { enabled, .. } =
                                action(&mut this.collection.working, id)
                            {
                                *enabled = value
                            }
                        },
                    ));
                }
                content = content
                    .child(title("处理要求", p))
                    .child(instructions)
                    .child(result)
                    .child(title("快捷键 · ⌥⌘ + 字母", p))
                    .child(key);
                let issue = shortcut_issue(&self.collection.working, id, &shortcut);
                if let Some(message) = &issue {
                    content = content.child(label(message.clone(), BODY, p.warn));
                }
                content = content.child(title("保存后的状态", p)).child(state);
                if let Some(processor) = processor {
                    let trigger = if !enabled {
                        "暂停时没有菜单入口，快捷键也不生效。".to_owned()
                    } else if alias {
                        "当前模型是项目别名，请更换角色或先暂停保存。".to_owned()
                    } else if issue.is_some() {
                        "请先修改快捷键再启用。".to_owned()
                    } else if shortcut.is_empty() {
                        "从输入框菜单触发。".to_owned()
                    } else {
                        format!(
                            "从输入框菜单或按 ⌥⌘{} 触发。",
                            shortcut.to_ascii_uppercase()
                        )
                    };
                    let output = if note {
                        "只显示旁注，保留原文"
                    } else {
                        "确认采用才会替换原文"
                    };
                    let summary = format!(
                        "{trigger}触发后，{processor}处理选区。没有选区时处理整段草稿。{output}，不会自动发送。"
                    );
                    content = content.child(label(summary, BODY, p.muted));
                }
                content.child(label(
                    "只提交角色指令、处理要求和文字，不调用工具。模型请求可能外发并计费。",
                    CAPTION,
                    p.muted,
                ))
            }
            HookAction::Workflow { event, rule } => {
                self.workflow_fields(id, &event, &rule, window, cx)
            }
        };
        stack()
            .child(title("使用位置", p))
            .child(locations)
            .when(bound, |view| {
                view.child(label(
                    "如需改为输入框动作，请先在角色页解除绑定。",
                    CAPTION,
                    p.muted,
                ))
            })
            .child(fields)
            .into_any_element()
    }
}

fn shortcut_issue(shelf: &Shelf, id: &str, key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    if key.len() != 1 || !key.as_bytes()[0].is_ascii_lowercase() {
        return Some("请填写单个小写英文字母。".into());
    }
    let owner = match key {
        "s" => "切换侧栏".to_owned(),
        "t" => "Orbita 保留快捷键".to_owned(),
        _ => shelf.hooks.iter().find(|h| {
            h.id != id && matches!(&h.action, HookAction::Composer {shortcut, enabled: true, ..} if shortcut == key)
        })?.label_in(shelf),
    };
    Some(format!(
        "⌥⌘{} 已用于「{owner}」，请换一个字母或留空。",
        key.to_ascii_uppercase()
    ))
}
