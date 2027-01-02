use super::*;
use edit::{DESC, ID, MODEL, NAME, PROMPT, QUERY};

impl Desktop {
    pub(super) fn tool_gaps(tools: &Value) -> Option<String> {
        let custom = tools.as_object()?;
        let mut gaps = Vec::new();
        if !custom.contains_key("bash") {
            if !custom.contains_key("read") {
                gaps.push("查阅候选文件需 read");
            }
            if !custom.contains_key("write") && !custom.contains_key("edit") {
                gaps.push("写入成果需 write 或 edit");
            }
        }
        if !custom.contains_key("delegate_task") {
            gaps.push("主动委派需 delegate_task");
        }
        (!gaps.is_empty()).then(|| gaps.join("，"))
    }

    pub(super) fn role_identity(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let name = self.field(NAME, "角色名称", false, w, cx);
        let desc = self.inspector_field(
            DESC,
            "角色职责",
            "用一句话说明什么时候需要这个角色",
            false,
            w,
            cx,
        );
        let prompt = self.field(PROMPT, "写明任务、边界和交付要求", true, w, cx);
        let s = &self.model.studio.inspector;
        let web = edit::web(&s.role);
        let id = self.model.value(ID).trim().to_owned();
        let fields = col()
            .gap_1()
            .flex_1()
            .min_w_0()
            .when(p.experimental, |v| v.child(heading("角色名称", p)))
            .child(name)
            .when(s.new && !p.experimental, |v| {
                v.child(note(format!("@{id}"), p).truncate())
            });
        let identity = row().gap(px(SECTION_GAP));
        let mut form = col().gap(px(SECTION_GAP));
        if p.experimental {
            form = form.child(fields.flex_none()).child(desc);
        } else {
            let change = click("edit-avatar", p, C::Faces, cx).aria_label("更换角色头像");
            form = form
                .child(
                    identity
                        .child(
                            change
                                .child(avatar(s.face, 54.))
                                .child(glyph("pencil", 13., p.muted)),
                        )
                        .child(fields),
                )
                .child(desc);
        }
        if !web {
            form = form.child(self_calls(&s.role, p, cx));
        }
        let mut title = row().gap_2().child(section("角色提示词", p).flex_1());
        if s.localized() {
            title = title.child(btn("prompt-original", "显示原文", C::Original, p, cx));
        }
        title = title.child(
            button("role-mention", "@ 引用角色", p, false).on_click(cx.listener(
                |this, _, w, cx| {
                    let cmd = this
                        .field_selection(PROMPT, cx)
                        .map_or(C::Mention, |r| C::MentionAt(r.start, r.end));
                    this.dispatch(action(cmd), w, cx);
                },
            )),
        );
        form = form.when(!p.experimental, |v| v.child(divider(p))).child(
            col().gap_1().child(title).child(prompt).child(note(
                if web {
                    "公开检索回合不发起委派。"
                } else if s.role["tools"].is_object()
                    && s.role["tools"].get("delegate_task").is_none()
                {
                    "当前未选 delegate_task，@ 引用不会启用主动委派。"
                } else {
                    "用 @ 引用角色，说明何时委派。"
                },
                p,
            )),
        );
        let references = studio::reference_spans(self.model.value(PROMPT));
        if !references.is_empty() {
            let d = self.model.studio.design().unwrap();
            let mut tokens = row().gap_1().flex_wrap();
            for (offset, target) in references {
                tokens = tokens.child(
                    click(
                        format!("token-{offset}"),
                        p,
                        C::RemoveToken(offset, target.clone()),
                        cx,
                    )
                    .aria_label(format!("移除对 @{target} 的引用"))
                    .bg(p.control)
                    .when(d.role(&target).is_object(), |el| {
                        el.child(avatar(d.face(&target), 18.))
                    })
                    .child(
                        note(format!("@{}", d.label(&target)), p)
                            .min_w_0()
                            .truncate(),
                    )
                    .child(glyph("x", 13., p.muted)),
                );
            }
            form = form.child(tokens);
        }
        form = form.child(
            click("show-prompt", p, C::Full, cx)
                .aria_expanded(s.full)
                .when(p.experimental, |v| {
                    v.bg(if s.full { p.selected } else { p.card })
                })
                .child(glyph(
                    if s.full {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    15.,
                    p.faint,
                ))
                .child(heading("预览完整提示词", p)),
        );
        if s.full {
            form = form.child(enter(
                label(self.model.inspector_prompt(), BODY, p.ink).when(p.experimental, |v| {
                    v.bg(p.well).border_l_2().border_color(p.accent_fill).p_3()
                }),
                "role-prompt-preview",
                Entrance::Row,
            ));
        }
        let d = self.model.studio.design().unwrap();
        let model = self.model.value(MODEL).trim();
        let summary = role_model(model, s.role["thinking"].as_str());
        form = form.child(
            click("role-advanced", p, C::Advanced, cx)
                .w_full()
                .aria_label(format!("{summary} · 设置模型、思考强度、能力与入口"))
                .aria_expanded(s.advanced)
                .when(p.experimental, |v| {
                    v.bg(if s.advanced { p.selected } else { p.control })
                        .border_l_4()
                        .border_color(p.accent_fill)
                })
                .child(glyph("settings", 15., p.muted))
                .child(heading(summary, p).flex_1().min_w_0())
                .child(note("能力与入口", p).flex_none())
                .child(glyph(
                    if s.advanced {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    15.,
                    p.faint,
                )),
        );
        if s.advanced {
            let new = s.new;
            let mut more = block();
            if s.id == d.entry() {
                more = more.child(note("当前入口角色", p));
            } else if s.source.is_empty() && !web {
                more = more.child(choice("as-entry", "设为入口角色", s.entry, C::Entry, p, cx));
            }
            if new {
                more = more.child(self.inspector_field(
                    ID,
                    "角色 ID",
                    "唯一英文标识，可包含下划线和连字符",
                    false,
                    w,
                    cx,
                ));
            }
            more = more
                .child(self.inspector_field(
                    MODEL,
                    "模型",
                    "留空跟随项目，选择模型配置可继承其思考强度",
                    false,
                    w,
                    cx,
                ))
                .child(
                    button("role-models", "读取项目模型", p, false).on_click(cx.listener(
                        |this, _, w, cx| {
                            this.dispatch(
                                Action::Editing(crate::model::editing::Command::Models),
                                w,
                                cx,
                            )
                        },
                    )),
                );
            let level = self.model.studio.inspector.role["thinking"].as_str();
            let levels = self.model.role_thinking_levels();
            let mut options = row().flex_wrap().gap_1().child(choice(
                "thinking-inherit",
                "跟随项目",
                level.is_none(),
                C::Thinking(None),
                p,
                cx,
            ));
            for value in levels {
                options = options.child(choice(
                    format!("thinking-{value}"),
                    value.clone(),
                    level == Some(value.as_str()),
                    C::Thinking(Some(value.clone())),
                    p,
                    cx,
                ));
            }
            more = more.child(section("思考强度", p)).child(options);
            if level.is_none()
                && let Some(warning) = self
                    .model
                    .editing
                    .inheritance_warning(self.model.value(MODEL).trim())
            {
                more = more.child(note(warning, p));
            }
            if let Some(value) = level.filter(|value| !levels.iter().any(|v| v == value)) {
                more = more.child(note(format!("当前值 · {value}（尚未确认模型支持）"), p));
            }
            if self.model.editing.role_catalog().is_none() && self.model.library.project().is_none()
            {
                more = more.child(
                    button("role-discover", "读取 Pi 模型与思考强度", p, false).on_click(
                        Desktop::on_click(
                            cx,
                            Action::Editing(crate::model::editing::Command::Discover),
                        ),
                    ),
                );
            }
            if !self.model.editing.role_status().is_empty() {
                more = more.child(note(self.model.editing.role_status().to_owned(), p));
            }
            if self.model.library.project().is_some() {
                more = more.child(self.model_authorization(cx));
                let selected = self.model.value(MODEL).trim();
                if !selected.is_empty() && !self.model.editing.models.contains_key(selected) {
                    more = more.child(note(
                        "请读取项目模型并授权当前模型，或选择继承项目默认。",
                        p,
                    ));
                }
            }
            more = more.child(choice(
                "role-follow-project",
                "继承项目默认",
                self.model.value(MODEL).is_empty(),
                C::Model(String::new()),
                p,
                cx,
            ));
            if self.model.library.project().is_none()
                && let Some(catalog) = self.model.editing.role_catalog()
            {
                for key in catalog
                    .keys()
                    .filter(|key| !self.model.editing.models.contains_key(*key))
                {
                    more = more.child(choice(
                        format!("model-{key}"),
                        key.clone(),
                        self.model.value(MODEL) == key,
                        C::Model(key.clone()),
                        p,
                        cx,
                    ));
                }
            }
            for (key, model) in &self.model.editing.models {
                let key = key.clone();
                more = more.child(choice(
                    format!("model-{key}"),
                    format!("{key} · {model}"),
                    self.model.value(MODEL) == key,
                    C::Model(key),
                    p,
                    cx,
                ));
            }
            more = more.child(divider(p)).child(self.role_tools(cx));
            form = form.child(enter(more, "role-model-options", Entrance::Row));
        }

        form
    }

    fn role_tools(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let mut form = block().child(section("可选能力", p));
        if self.model.studio.design().unwrap().raw["outcome"] == "reply" {
            return form.child(note("仅回复不使用工具。", p));
        }
        let tools = self.model.studio.inspector.role.get("tools");
        let apply = |next| Desktop::on_click(cx, Action::Studio(Studio::RoleTools(next)));
        let Some(tools) = tools else {
            return form
                .child(note(
                    "沿用当前阶段开放的全部可选工具。改用自定义清单后从空白开始，保存角色后生效。",
                    p,
                ))
                .child(
                    button("custom-tools", "自定义能力清单", p, false)
                        .on_click(apply(Some(serde_json::json!({})))),
                );
        };
        form = form.child(note("只保留选中的可选工具，空清单全部关闭。工具受当前阶段和运行环境限制。bash 可以直接读写本机文件。",p));
        if let Some(gaps) = Self::tool_gaps(tools) {
            form = form.child(note(format!("按职责选择 · {gaps}。"), p));
        }
        let mut choices = row().flex_wrap().gap_1();
        for &name in orbita::workflow::capabilities::OPTIONAL {
            let mut next = tools.clone();
            let selected = tools.get(name).is_some();
            if selected {
                next.as_object_mut().unwrap().remove(name);
            } else {
                next[name] = Value::String(String::new());
            }
            choices = choices.child(
                button(format!("tool-{name}"), name, p, selected)
                    .aria_selected(selected)
                    .when(p.experimental && selected, |v| {
                        v.child(glyph("circle-check", 15., p.on_accent))
                    })
                    .on_click(apply(Some(next))),
            );
        }
        form = form.child(choices);
        for (name, guidance) in tools.as_object().unwrap() {
            if let Some(text) = guidance.as_str().filter(|s| !s.is_empty()) {
                form = form.child(note(format!("{name} · {text}"), p));
            }
        }
        if let Some(error) = &self.collection.load_error {
            form = form.child(note(format!("无法读取协作库 · {error}"), p));
        } else if !self.collection.shelf.tools.is_empty() {
            form = form
                .child(section("复用协作库指引", p))
                .child(note("选择后启用该工具，并替换它在本角色中的指引。", p));
            for item in &self.collection.shelf.tools {
                let mut next = tools.clone();
                next[&item.tool] = Value::String(item.guidance.clone());
                let title = format!("{} · {}", item.name, item.tool);
                form = form.child(
                    menu_option(action_row(format!("reuse-tool-{}", item.id)), p)
                        .aria_label(format!("复用 {title}"))
                        .aria_selected(&next == tools)
                        .when(p.experimental, |v| {
                            v.py_2()
                                .gap_2()
                                .bg(if &next == tools { p.selected } else { p.card })
                                .child(glyph(
                                    if &next == tools {
                                        "circle-check"
                                    } else {
                                        "plus"
                                    },
                                    16.,
                                    p.ink,
                                ))
                        })
                        .child(
                            col()
                                .min_w_0()
                                .flex_1()
                                .child(heading(title, p))
                                .child(note(
                                    if item.guidance.is_empty() {
                                        "无附加指引"
                                    } else {
                                        &item.guidance
                                    }
                                    .to_owned(),
                                    p,
                                )),
                        )
                        .on_click(apply(Some(next))),
                );
            }
        }
        form.child(
            button("inherit-tools", "恢复阶段默认并清除指引", p, false).on_click(apply(None)),
        )
    }

    pub(super) fn role_delegates(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let s = &self.model.studio.inspector;
        let d = self.model.studio.design().unwrap();
        let ids = &s.role["delegates"];
        let current = self.model.value(ID).trim();
        let mut targets = d.ids();
        let mut form = block().child(note(
            "推荐和提示词只提供协作建议。强制等待只在实际委派时生效。",
            p,
        ));
        if s.source.is_empty() {
            let mut incoming = row().flex_wrap().gap_1();
            let mut any = false;
            for from in targets.iter().filter(|id| *id != current && !d.is_web(id)) {
                any = true;
                let selected = d.prefers(from, current) != s.incoming_changes.contains(from);
                incoming = incoming.child(
                    choice(
                        format!("incoming-{from}"),
                        format!("{} · @{from}", d.label(from)),
                        selected,
                        C::Incoming(from.clone()),
                        p,
                        cx,
                    )
                    .child(role_face(d.face(from), 18., p)),
                );
            }
            if any {
                form = form
                    .child(section("由哪些角色优先委派给我", p))
                    .child(incoming);
            }
        }
        let sources = targets
            .iter()
            .filter(|from| {
                *from != current
                    && (studio::reference_spans(
                        d.role(from)["prompt"].as_str().unwrap_or_default(),
                    )
                    .iter()
                    .any(|(_, id)| id == current)
                        || contains(&d.role(from)["wait_for"], current))
            })
            .map(|from| format!("@{from}"))
            .collect::<Vec<_>>();
        if !sources.is_empty() {
            form = form.child(note(
                format!("另有提示词引用或等待设置 · {}", sources.join("、")),
                p,
            ));
        }
        if edit::web(&s.role) {
            return form.child(note("公开检索回合只处理独立公开问题，不发起委派。", p));
        }
        form = form.child(divider(p)).child(section("我委派给谁", p));
        if s.new && !current.is_empty() && !targets.iter().any(|id| id == current) {
            targets.push(current.into());
        }
        // A new role ID may have changed after selecting itself. Keep
        // previously selected IDs visible so the user can deselect them.
        for old in ids
            .as_array()
            .into_iter()
            .flatten()
            .chain(s.role["wait_for"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
        {
            if !targets.iter().any(|id| id == old) {
                targets.push(old.to_owned());
            }
        }
        let prompt = self.model.inspector_prompt();
        let mentions = studio::reference_spans(&prompt);
        for id in targets {
            let same = id == current;
            let text = if same {
                "自身 · 新会话"
            } else {
                d.label(&id)
            };
            let target = format!("{text} (@{id})");
            let mention = mentions.iter().any(|(_, v)| v == &id);
            let line = row()
                .gap_2()
                .flex_1()
                .min_w_0()
                .child(role_face(if same { s.face } else { d.face(&id) }, 29., p))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(heading(text.to_owned(), p).truncate())
                        .child(note(format!("@{id}"), p).truncate()),
                )
                .when(mention, |v| v.child(label("指令已引用", CAPTION, p.muted)));
            form = form.child(
                row()
                    .gap_2()
                    .child(if !s.new && d.role(&id).is_object() {
                        click(
                            format!("edit-call-{id}"),
                            p,
                            C::Call(s.id.clone(), id.clone()),
                            cx,
                        )
                        .aria_label(format!("{target} · 编辑关系"))
                        .when(p.experimental, |v| v.bg(p.card))
                        .flex_1()
                        .min_w_0()
                        .child(line)
                        .child(glyph("chevron-right", 13., p.muted))
                        .into_any_element()
                    } else {
                        line.into_any_element()
                    })
                    .child(
                        choice(
                            format!("prefer-{id}"),
                            "推荐",
                            contains(ids, &id),
                            C::Prefer(id.clone()),
                            p,
                            cx,
                        )
                        .aria_label(format!("{target} · 推荐")),
                    )
                    .child(
                        choice(
                            format!("wait-{id}"),
                            "强制等待",
                            contains(&s.role["wait_for"], &id),
                            C::WaitFor(id),
                            p,
                            cx,
                        )
                        .aria_label(format!("{target} · 强制等待")),
                    ),
            );
        }
        if !s.calls.is_empty() {
            form = form
                .child(divider(p))
                .child(section("提示词中的委派说明", p));
            for (i, call) in s.calls.iter().enumerate() {
                form = form.child(
                    row()
                        .gap_1()
                        .child(
                            note(
                                format!(
                                    "{}，请 {} 返回{}",
                                    studio::directive_label(&call.when),
                                    d.label(&call.id),
                                    studio::directive_label(&call.result)
                                ),
                                p,
                            )
                            .flex_1()
                            .min_w_0(),
                        )
                        .child(
                            icon(
                                format!("remove-call-{i}"),
                                "x",
                                C::RemoveDirective(i),
                                p,
                                cx,
                            )
                            .aria_label(format!("移除对 {} 的这条委派说明", d.label(&call.id))),
                        ),
                );
            }
        }
        form.child(note("自调用会创建新会话，独立复核仍需另一位角色。", p))
    }

    pub(super) fn role_search(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let d = self.model.studio.design().unwrap();
        let s = &self.model.studio.inspector;
        let web = edit::web(&s.role);
        let mut form = col().gap(px(SECTION_GAP));
        if s.entry || edit::hook_target(d, &s.id) {
            form = form.child(block().child(note("入口和规则调用的角色不能兼任公开检索员。", p)));
        } else {
            form = form.child(choice(
                "role-web",
                "启用公开检索 · web_search",
                web,
                C::Web,
                p,
                cx,
            ));
        }
        if web {
            return form
                .child(block().child(note(
                    "仅发送独立公开问题，不附本地资料。公开检索回合不发起委派。",
                    p,
                )))
                .child(choice(
                    "verify-links",
                    "返回前核验引用",
                    edit::cited(&s.role),
                    C::Citations,
                    p,
                    cx,
                ));
        }
        form
    }

    pub(super) fn face_picker(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let mut grid = row().flex_wrap().gap(px(8.));
        let mut count = 0;
        let featured = avatars::CAST;
        let first = featured.into_iter().filter(|_| p.experimental);
        for i in
            first.chain((0..avatars::COUNT).filter(|i| !p.experimental || !featured.contains(i)))
        {
            let name = avatars::name(i);
            if !matches(self.model.value(QUERY), name) {
                continue;
            }
            count += 1;
            let selected = i == self.model.studio.inspector.face;
            let tile = click(format!("face-{i}"), p, C::Face(i), cx)
                .aria_label(name)
                .aria_selected(selected)
                .flex_col()
                .w(px(94.))
                .py(px(8.))
                .bg(row_selection(p, selected));
            grid = grid.child(if p.experimental {
                tile.relative()
                    .w(px(110.))
                    .px(px(5.))
                    .gap_1()
                    .rounded_none()
                    .border_2()
                    .border_color(if selected { p.ink } else { p.line })
                    .bg(if selected { p.accent_fill } else { p.panel })
                    .child(portrait(i, 88.))
                    .child(
                        label(name, CAPTION, p.ink)
                            .font_weight(FontWeight::BOLD)
                            .max_w_full()
                            .truncate(),
                    )
                    .when(selected, |v| {
                        v.child(
                            row()
                                .absolute()
                                .right_0()
                                .top_0()
                                .bg(p.ink)
                                .p_1()
                                .child(glyph("circle-check", 18., p.panel)),
                        )
                    })
            } else {
                tile.child(avatar(i, 54.))
                    .child(label(name, CAPTION, p.ink).max_w_full().truncate())
            });
        }
        col()
            .gap(px(SECTION_GAP))
            .child(if p.experimental {
                row()
                    .gap_2()
                    .child(section("角色头像", p).flex_1())
                    .child(note(format!("{count} 个"), p))
                    .child(btn("face-random", "随机选择", C::Random, p, cx))
                    .into_any_element()
            } else {
                btn("face-random", "随机选择", C::Random, p, cx).into_any_element()
            })
            .when(count == 0, |v| v.child(note("未找到匹配的头像。", p)))
            .child(grid)
    }
}
