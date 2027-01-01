use super::*;
use crate::desktop::collection::AssetLabel;
use crate::model::{Action, editing::Command};
use orbita::workflow::library::{HookAction, Role};
use orbita_app::engine::prediction::LEVELS;

pub(super) fn role<'a>(s: &'a mut Shelf, id: &str) -> &'a mut Role {
    s.roles.iter_mut().find(|r| r.id == id).unwrap()
}

impl Desktop {
    pub(super) fn role_fields(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let r = role(&mut self.collection.working, id).clone();
        col()
            .flex_none()
            .min_w_0()
            .gap_4()
            .child(section("适用场景", p).child(self.asset_text(
                "description",
                &r.description,
                "简要说明什么时候请这个角色帮忙",
                false,
                w,
                cx,
                |s, id, v| role(s, id).description = v,
            )))
            .child(section("工作说明", p).child(self.asset_text(
                "prompt",
                &r.prompt,
                "怎样处理问题、核对证据和交付结果",
                true,
                w,
                cx,
                |s, id, v| role(s, id).prompt = v,
            )))
            .child(self.model_fields(&r, w, cx))
            .child(self.asset_role_tools(&r, w, cx))
            .child(self.role_hooks(&r, cx))
            .into_any_element()
    }

    pub(crate) fn model_authorization(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let editing = &self.model.editing;
        let mut panel = col().min_w_0().gap_2();
        let Some(project) = self.model.library.project() else {
            return panel;
        };
        let name = project
            .file_name()
            .unwrap_or(project.as_os_str())
            .to_string_lossy();
        panel = panel.child(label(
            format!("当前项目 · {}", project.display()),
            CAPTION,
            p.muted,
        ));
        if editing.missing_configuration() {
            return panel.child(
                button(
                    "model-configure",
                    format!("为 {name} 创建 .loop.toml"),
                    p,
                    false,
                )
                .on_click(Desktop::on_click(
                    cx,
                    Action::Editing(Command::ConfigureProject(project.to_path_buf())),
                )),
            );
        }
        let Some(unbound) = editing.unbound_models().filter(|items| !items.is_empty()) else {
            return panel;
        };
        panel = panel.child(label("未授权 · 选择提供商 / 模型", CAPTION, p.muted));
        let providers = unbound
            .keys()
            .filter_map(|id| id.split_once('/').map(|(name, _)| name))
            .collect::<std::collections::BTreeSet<_>>();
        if providers.len() > 1 {
            let mut filters = row().flex_wrap().gap_1();
            for name in providers {
                let selected = editing.provider_filter.as_deref() == Some(name);
                let target = name.to_owned();
                filters = filters.child(
                    button(format!("filter-{name}"), name.to_owned(), p, selected).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.model.editing.provider_filter =
                                (!selected).then(|| target.clone());
                            this.model.editing.pending_model = None;
                            cx.notify();
                        }),
                    ),
                );
            }
            panel = panel.child(filters);
        }
        let mut list = col()
            .id("unbound-models")
            .max_h(px(160.))
            .overflow_y_scroll()
            .flex_none();
        for id in unbound.keys().filter(|id| {
            editing
                .provider_filter
                .as_deref()
                .is_none_or(|provider| id.split_once('/').is_some_and(|(name, _)| name == provider))
        }) {
            let selected = editing.pending_model.as_ref() == Some(id);
            let target = id.clone();
            list = list.child(
                ui::menu_option(ui::action_row(format!("request-{id}")), p)
                    .aria_label(id.clone())
                    .aria_selected(selected)
                    .bg(ui::row_selection(p, selected))
                    .child(label(id.clone(), BODY, p.ink).truncate())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.editing.pending_model = Some(target.clone());
                        cx.notify();
                    })),
            );
        }
        panel = panel.child(list);
        if let Some(command) = editing.binding_command()
            && let Command::Bind { selector: id, .. } = &command
        {
            let description = format!(
                "将 {id} 写入当前项目 .loop.toml，沿用项目的实施阶段思考强度，项目默认模型保持不变。"
            );
            panel = panel.child(label(description, CAPTION, p.muted));
            if let Some(warning) = editing.inheritance_warning(id) {
                panel = panel.child(label(warning, CAPTION, p.ink));
            }
            panel = panel.child(
                button("authorize-model", format!("授权到项目 {name}"), p, true)
                    .on_click(Desktop::on_click(cx, Action::Editing(command))),
            );
        }
        panel
    }

    fn model_fields(&mut self, r: &Role, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let mut model = section("模型", p).child(self.asset_text(
            "model",
            &r.model,
            "提供商/模型 ID 或项目别名 · 留空跟随设置",
            false,
            w,
            cx,
            |s, id, v| role(s, id).model = v,
        ));
        let project = self.model.library.project().is_some();
        let mut actions = row()
            .flex_wrap()
            .gap_2()
            .child(
                button("asset-model-inherit", "继承项目默认", p, r.model.is_empty()).on_click(
                    cx.listener(|this, _, _, cx| {
                        let c = &mut this.collection;
                        role(&mut c.working, c.selected.as_deref().unwrap())
                            .model
                            .clear();
                        cx.notify();
                    }),
                ),
            )
            .child(
                button(
                    "asset-model-refresh",
                    if project {
                        "读取项目模型"
                    } else {
                        "读取本机模型"
                    },
                    p,
                    false,
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.collection.editor.models_open = true;
                    this.dispatch(
                        Action::Editing(if project {
                            Command::Models
                        } else {
                            Command::Discover
                        }),
                        w,
                        cx,
                    );
                })),
            );
        let editing = &self.model.editing;
        let catalog = if project {
            editing.authorized_catalog()
        } else {
            editing.catalog.as_ref()
        };
        let open = self.collection.editor.models_open;
        if catalog.is_some() {
            actions = actions.child(
                button(
                    "asset-models-open",
                    if open { "收起列表" } else { "选择模型" },
                    p,
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.collection.editor.models_open = !open;
                    cx.notify();
                })),
            );
        }
        model = model.child(actions);
        if !r.model.is_empty() && (!project || !editing.models.contains_key(&r.model)) {
            model = model.child(label(
                "指定模型须在目标项目授权。请选择项目后读取项目模型并授权，或继承项目默认。",
                CAPTION,
                p.muted,
            ));
        }
        if open {
            if project {
                model = model
                    .child(label(editing.role_status().to_owned(), CAPTION, p.muted))
                    .child(self.model_authorization(cx));
            } else {
                model = model.child(label(editing.provider_status.clone(), CAPTION, p.muted));
            }
            if let Some(catalog) = catalog {
                let mut choices = col()
                    .id("asset-model-list")
                    .flex_none()
                    .max_h(px(210.))
                    .overflow_y_scroll();
                for key in catalog.keys() {
                    let selected = r.model == *key;
                    let target = key.clone();
                    choices = choices.child(
                        ui::menu_option(ui::action_row(format!("asset-model-{key}")), p)
                            .aria_label(key.clone())
                            .aria_selected(selected)
                            .bg(ui::row_selection(p, selected))
                            .child(
                                label(key.clone(), BODY, if selected { p.accent } else { p.ink })
                                    .truncate(),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let c = &mut this.collection;
                                role(&mut c.working, c.selected.as_deref().unwrap()).model =
                                    target.clone();
                                c.editor.models_open = false;
                                cx.notify();
                            })),
                    );
                }
                model = model.child(choices);
            }
        }
        let levels = catalog.and_then(|c| c.get(&r.model));
        let mut effort = row().flex_wrap().gap_1();
        for (level, title) in std::iter::once(("", "跟随设置")).chain(
            LEVELS
                .into_iter()
                .zip(["关闭", "最低", "低", "中", "高", "极高", "最高"]),
        ) {
            if !level.is_empty() && levels.is_some_and(|list| !list.iter().any(|l| l == level)) {
                continue;
            }
            effort = effort.child(
                button(
                    format!("asset-thinking-{level}"),
                    title,
                    p,
                    r.thinking == level,
                )
                .aria_label(format!("思考强度 · {title}"))
                .aria_selected(r.thinking == level)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let c = &mut this.collection;
                    role(&mut c.working, c.selected.as_deref().unwrap()).thinking = level.into();
                    cx.notify();
                })),
            );
        }
        model = model.child(section("思考强度", p).child(effort));
        if r.thinking.is_empty()
            && let Some(warning) = editing.inheritance_warning(r.model.trim())
        {
            model = model.child(label(warning, CAPTION, p.ink));
        }
        if !r.thinking.is_empty() && levels.is_some_and(|list| !list.contains(&r.thinking)) {
            model = model.child(label(
                format!(
                    "当前模型未列出 {}，请选择支持的强度或跟随设置。",
                    r.thinking
                ),
                CAPTION,
                p.warn,
            ));
        }
        model.child(label(
            "项目可用模型别名。用于输入框 Hook 时，请留空跟随 Pi 默认模型，或填写完整的 provider/model。",
            CAPTION,
            p.muted,
        ))
    }

    fn role_hooks(&self, r: &Role, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let mut list = section(format!("工作流 Hook · 已选 {}", r.hooks.len()), p).child(label(
            "按选择顺序加入工作流草稿。普通聊天不执行这些规则，输入框动作在 Hook 页设置。",
            CAPTION,
            p.muted,
        ));
        let mut any = false;
        let c = &self.collection;
        let saved = c.original.as_ref().unwrap_or(&c.shelf);
        for hook in &c.working.hooks {
            let HookAction::Workflow { event, rule } = &hook.action else {
                continue;
            };
            any = true;
            let target = hook.id.clone();
            let position = r.hooks.iter().position(|id| id == &target);
            let new = !saved.hooks.iter().any(|h| h.id == target);
            let discard_on_remove = new
                && !c
                    .working
                    .roles
                    .iter()
                    .any(|other| other.id != r.id && other.hooks.contains(&target));
            let text = format!(
                "{}  {} · {}",
                position.map_or_else(|| "＋".into(), |i| format!("✓ {}", i + 1)),
                hook.label_in(&c.working),
                match event.as_str() {
                    "before_workflow" => "工作流开始前",
                    "after_workflow" => "工作流结束后",
                    "before_agent" => "角色开始前",
                    "after_agent" => "角色结束后",
                    "before_tool" => "调用工具前",
                    "after_tool" => "调用工具后",
                    _ => event,
                }
            );
            list = list.child(
                ui::menu_option(ui::action_row(format!("asset-hook-{target}")), p)
                    .aria_label(text.clone())
                    .aria_selected(position.is_some())
                    .bg(ui::row_selection(p, position.is_some()))
                    .child(label(text, BODY, p.ink))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let c = &mut this.collection;
                        let hooks = &mut role(&mut c.working, c.selected.as_deref().unwrap()).hooks;
                        if let Some(index) = position {
                            hooks.remove(index);
                            if discard_on_remove {
                                c.working.hooks.retain(|h| h.id != target);
                            }
                        } else {
                            hooks.push(target.clone());
                        }
                        cx.notify();
                    })),
            );
            if new {
                let note = if discard_on_remove && position.is_some() {
                    "新规则将随角色存入 Hook 库。取消勾选会丢弃这份规则草稿。"
                } else {
                    "新规则也被其他角色引用，将一并存入 Hook 库。"
                };
                list = list.child(
                    col()
                        .flex_none()
                        .min_w_0()
                        .gap_1()
                        .rounded_md()
                        .bg(p.card)
                        .p_2()
                        .child(label(note, CAPTION, p.muted))
                        .child(label(
                            serde_json::to_string_pretty(rule).unwrap(),
                            BODY,
                            p.ink,
                        )),
                );
            }
        }
        if !any {
            list = list.child(label(
                "还没有工作流规则。可先保存角色，再到 Hook 页创建。",
                CAPTION,
                p.muted,
            ));
        }
        list
    }
}
