use super::{AssetLabel, Tab};
use crate::{
    desktop::{Desktop, ui::*},
    model::{Action, studio::Command},
};
use gpui::{prelude::*, *};
use orbita::workflow::library::{HookAction, Shelf};
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod export;

// Show the referenced people before a user decides between a standalone
// workflow and a draft that may already contain these roles.
fn rule_dependencies(rule: &Value, required: &mut BTreeSet<String>) {
    if let Some(id) = rule["handler"]
        .as_str()
        .and_then(|h| h.strip_prefix("agent:"))
    {
        required.insert(id.into());
    }
    if rule["handler"] == "tool:thread_send"
        && let Some(id) = rule["recipient"].as_str()
    {
        required.insert(id.into());
    }
    if let Some(id) = rule["target"].as_str() {
        required.insert(id.into());
    }
}

fn dependencies(shelf: &Shelf, members: &[String]) -> Vec<String> {
    let mut required = BTreeSet::new();
    for role in shelf.roles.iter().filter(|role| members.contains(&role.id)) {
        required.extend(
            crate::model::studio::reference_spans(&role.prompt)
                .into_iter()
                .map(|(_, id)| id),
        );
        for hook in shelf.hooks.iter().filter(|h| role.hooks.contains(&h.id)) {
            let HookAction::Workflow { rule, .. } = &hook.action else {
                continue;
            };
            rule_dependencies(rule, &mut required);
        }
    }
    required
        .into_iter()
        .filter(|id| !members.contains(id))
        .collect()
}

impl Desktop {
    pub(in crate::desktop) fn saved_team_menu(&self, cx: &Context<Self>) -> AnyElement {
        use gpui_component::{
            Sizable,
            button::{Button, ButtonVariants},
            menu::{DropdownMenu, PopupMenuItem},
        };
        let shelf = &self.collection.shelf;
        let choices: Vec<_> = shelf
            .teams
            .iter()
            .map(|team| {
                let title = format!("{} · {} 人", team.label_in(shelf), team.members.len());
                (title, team.id.clone())
            })
            .collect();
        let snapshot = shelf.clone();
        let select = std::rc::Rc::new(cx.listener(
            move |this, (id, code): &(String, bool), w, cx| {
                if this
                    .field_selection(crate::model::studio::GOAL, cx)
                    .is_none()
                {
                    this.model.notice = "请先确认输入法中的文字。".into();
                    cx.notify();
                    return;
                }
                this.collection.reload(this.model.library.root());
                let library = &this.collection;
                if let Some(error) = &library.load_error {
                    return this.error(anyhow::anyhow!("{error}"), w, cx);
                }
                if library.shelf != snapshot {
                    return this.error(anyhow::anyhow!("协作库已更新，请重新选择团队。"), w, cx);
                }
                let Some(team) = library.shelf.teams.iter().find(|team| team.id == *id) else {
                    return this.error(anyhow::anyhow!("团队已移除，请重新选择。"), w, cx);
                };
                let raw = match library.shelf.definition(&team.name, &team.members) {
                    Ok(raw) => raw,
                    Err(error) => {
                        return this.error(
                            error.context("请在协作库核对团队成员、提示词和 Hook 引用。"),
                            w,
                            cx,
                        );
                    }
                };
                this.dispatch(
                    Action::Studio(Command::TeamGoal {
                        raw,
                        source: format!("{} · {}", team.name, team.id),
                        code: *code,
                    }),
                    w,
                    cx,
                );
                if let Some(draft) = &this.model.studio.draft {
                    this.board = Default::default();
                    this.board.focus_role(draft.entry().to_owned());
                }
            },
        ));
        let p = self.palette;
        Button::new("saved-team-goal")
            .ghost()
            .small()
            .when(!p.experimental, |s| s.label("用已有团队起草 ▾"))
            .when(p.experimental, |s| {
                s.rounded(px(2.))
                    .bg(p.panel)
                    .accessibility_label("用已有团队起草 ▾")
                    .child(
                        row()
                            .relative()
                            .px_2()
                            .py_1()
                            .child(ink::ticket(p.ink, p.accent_fill))
                            .child(
                                label("用已有团队起草 ▾", CAPTION, p.panel)
                                    .font_weight(FontWeight::BLACK),
                            ),
                    )
            })
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.scrollable(true);
                for (title, id) in &choices {
                    for (kind, code) in [("含代码", true), ("仅文档", false)] {
                        let select = select.clone();
                        let choice = (id.clone(), code);
                        let name = format!("{kind} · {title}");
                        let item = if p.experimental {
                            let title = title.clone();
                            PopupMenuItem::element(move |_, _| {
                                row()
                                    .min_w_0()
                                    .w_full()
                                    .border_l_2()
                                    .border_color(p.accent_fill)
                                    .pl_1()
                                    .gap_2()
                                    .child(
                                        row()
                                            .relative()
                                            .flex_none()
                                            .px_2()
                                            .py_1()
                                            .child(ink::ticket(
                                                if code { p.accent_fill } else { p.ink },
                                                p.panel,
                                            ))
                                            .child(
                                                label(
                                                    kind,
                                                    CAPTION,
                                                    if code { p.ink } else { p.panel },
                                                )
                                                .font_weight(FontWeight::BOLD),
                                            ),
                                    )
                                    .child(label(title.clone(), BODY, p.ink).min_w_0().truncate())
                            })
                            .accessibility_label(name)
                        } else {
                            PopupMenuItem::new(name)
                        };
                        menu = menu.item(item.on_click(move |_, w, cx| select(&choice, w, cx)));
                    }
                }
                menu
            })
            .into_any_element()
    }

    fn check_dependencies(&self, ids: &[String]) -> anyhow::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let draft = self.model.studio.design()?;
        let expected = self.collection.shelf.fragment(draft.name(), ids)?;
        for id in ids {
            let role = &expected["roles"][id];
            let name = role["name"].as_str().unwrap_or(id);
            anyhow::ensure!(
                draft.role(id).is_object(),
                "草稿缺少「{name}」@{id}，请先加入该角色，或将相关角色组成团队一起加入。"
            );
            anyhow::ensure!(
                draft.role(id) == role,
                "草稿中的「{}」@{id} 与库中的「{name}」配置不同，请先核对角色或另起工作流。",
                draft.label(id)
            );
        }
        Ok(())
    }

    pub(in crate::desktop) fn reuse_library_hook(
        &mut self,
        role: String,
        hook: orbita::workflow::library::Hook,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let HookAction::Workflow { rule, .. } = &hook.action {
            let mut ids = BTreeSet::new();
            rule_dependencies(rule, &mut ids);
            if let Err(error) = self.check_dependencies(&ids.into_iter().collect::<Vec<_>>()) {
                return self.error(error, window, cx);
            }
        }
        self.dispatch(
            Action::Studio(Command::ReuseHook { role, hook }),
            window,
            cx,
        );
    }

    pub(super) fn asset_actions(&self, tab: Tab, id: &str, cx: &Context<Self>) -> AnyElement {
        let p = self.palette;
        let shelf = &self.collection.shelf;
        let selection = match tab {
            Tab::Roles => shelf
                .roles
                .iter()
                .find(|r| r.id == id)
                .map(|r| (r.name.clone(), vec![r.id.clone()])),
            Tab::Teams => shelf
                .teams
                .iter()
                .find(|t| t.id == id)
                .map(|t| (t.name.clone(), t.members.clone())),
            _ => None,
        };
        let Some((name, members)) = selection else {
            return div().into_any_element();
        };
        let chat = {
            let (name, members) = (name.clone(), members.clone());
            button("asset-chat", "用于当前聊天", p, true).on_click(cx.listener(
                move |this, _, w, cx| {
                    this.use_roster(name.clone(), members.clone(), w, cx);
                },
            ))
        };
        let mut buttons = row().flex_wrap().gap_2().child(chat);
        let single = members.len() == 1;
        let mut options = vec![("asset-create", "起草工作流", false, false)];
        if single {
            options.push(("asset-reply", "仅回复", true, false));
        }
        if self.model.studio.draft.is_some() {
            options.push(("asset-add", "加入当前草稿", false, true));
        }
        for (key, title, reply, append) in options {
            let (name, members) = (name.clone(), members.clone());
            let action = button(key, title, p, false)
                .when(p.experimental, |s| s.border_l_4().border_color(p.ink));
            buttons = buttons.child(action.on_click(cx.listener(move |this, _, w, cx| {
                let shelf = &this.collection.shelf;
                let definition = if reply {
                    shelf
                        .chat_snapshot(&name, &members)
                        .map(|mut snapshot| snapshot["definition"].take())
                } else if append {
                    if let Err(error) = this.check_dependencies(&dependencies(shelf, &members)) {
                        return this.error(error, w, cx);
                    }
                    shelf.fragment(&name, &members)
                } else {
                    shelf.definition(&name, &members)
                };
                let mut raw = match definition {
                    Ok(raw) => raw,
                    Err(error) => {
                        return this.error(
                            error.context("请核对提示词和 Hook 引用的角色是否都已加入团队。"),
                            w,
                            cx,
                        );
                    }
                };
                if reply {
                    raw["outcome"] = json!("reply");
                    raw["roles"][&members[0]]["tools"] = json!({});
                }
                this.dispatch(Action::Studio(Command::LibraryDraft { raw, append }), w, cx);
                if this.model.page == crate::model::Page::Studio {
                    this.board = Default::default();
                    this.board.focus_role(members[0].clone());
                }
            })));
        }
        let mut section = col().min_w_0().gap_2().child(buttons).child(label(
            if tab == Tab::Teams {
                "聊天只选人，不开工。工作流复制能力和 Hook，首位成员为入口。正式交付需独立复核。"
            } else {
                "聊天只选人，不开工。工作流复制能力和 Hook，正式交付需独立复核。"
            },
            CAPTION,
            p.muted,
        ));
        if single {
            section = section.child(label(
                "仅回复沿用指令和模型，不用工具、委派或 Hook。",
                CAPTION,
                p.muted,
            ));
        }
        let required = dependencies(shelf, &members);
        if !required.is_empty() {
            let names = shelf
                .roles
                .iter()
                .filter(|r| required.contains(&r.id))
                .map(|r| format!("{} · @{}", r.name, r.id))
                .collect::<Vec<_>>();
            section = section.child(label(
                format!(
                    "工作流还需 {}。请将其加入团队，或追加到已有这些角色的草稿。",
                    names.join("、")
                ),
                CAPTION,
                p.muted,
            ));
        }
        if let Some(draft) = &self.model.studio.draft {
            section = section.child(label(
                format!("当前草稿「{}」 · 加入后保留原入口，可撤销。", draft.name()),
                CAPTION,
                p.muted,
            ));
        }
        section.into_any_element()
    }
}
