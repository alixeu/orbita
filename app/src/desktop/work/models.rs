use super::*;
use gpui::base::A11yDisabledExt;

impl Desktop {
    pub(in crate::desktop) fn composer_model_label(&self) -> String {
        let talk = self.model.talk.as_ref();
        let selected = self.model.conversation.model.as_deref();
        let model = selected
            .or_else(|| talk.and_then(|chat| chat.model.as_deref()))
            .unwrap_or("项目默认模型");
        let short_model = model.rsplit('/').next().unwrap_or(model);
        let strength = match (selected, self.model.conversation.thinking.as_deref()) {
            (Some(_), Some("off")) => "思考关闭",
            (Some(_), Some(level)) => level,
            _ => "默认强度",
        };
        format!("{short_model} · {strength}")
    }

    pub(in crate::desktop) fn chat_model_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let enabled = self.model.busy().is_none();
        let back = Action::Conversation(ChatAction::Back);
        let dismiss = div()
            .id("dismiss-chat-models")
            .absolute()
            .inset_0()
            .when(enabled, |d| d.on_click(Desktop::on_click(cx, back.clone())));
        let close = icon_button("close-chat-models", "x", p)
            .aria_label("关闭模型选择")
            .when(enabled, |b| b.on_click(Desktop::on_click(cx, back)))
            .when(!enabled, |b| {
                b.tab_stop(false).cursor_default().opacity(0.5)
            })
            .a11y_disabled(!enabled);
        let selector = self.field(
            conversation::SELECTOR,
            "搜索模型或输入 provider/model",
            false,
            window,
            cx,
        );
        let action = Action::Conversation;
        let panel = sheet(p)
            .w(px(560.))
            .max_w_full()
            .max_h(px(490.).min(window.viewport_size().height - px(48.)))
            .p_4()
            .gap_2()
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .child(glyph("cpu", 17., p.accent))
                    .child(
                        label("模型与思考强度", 16., p.ink)
                            .font_weight(FontWeight::SEMIBOLD)
                            .flex_1(),
                    )
                    .child(close),
            )
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .child(
                        label(
                            format!("当前选择 · {}", self.chat_model()),
                            CAPTION,
                            p.muted,
                        )
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                    )
                    .child(self.work_link(
                        "reset-model",
                        "沿用会话或项目默认值",
                        action(ChatAction::Select(None)),
                        cx,
                    )),
            )
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(selector))
                    .child(
                        self.work_control(
                            "custom-model",
                            "使用此模型",
                            true,
                            (!self.model.value(conversation::SELECTOR).trim().is_empty())
                                .then_some(action(ChatAction::Custom)),
                            cx,
                        ),
                    )
                    .child(self.work_button(
                        "retry-models",
                        "重新读取",
                        false,
                        action(ChatAction::Models),
                        cx,
                    )),
            )
            .child(separator(p))
            .child(self.chat_model_results(cx));
        row()
            .absolute()
            .inset_0()
            .occlude()
            .justify_center()
            .bg(p.scrim)
            .child(dismiss)
            .child(motion::enter(
                panel,
                "chat-model-picker",
                motion::Entrance::Popover,
            ))
            .into_any_element()
    }

    fn chat_model_results(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = self.palette;
        let action = Action::Conversation;
        let mut body = scroll("chat-models").flex_auto().p_1().gap_2();
        let state = &self.model.conversation;
        let Some(conversation::ModelPicker::Loaded(profiles)) = &state.model_picker else {
            return body.child(label("正在读取 Pi 模型…", BODY, p.muted));
        };
        let catalog = match profiles {
            Err(error) => {
                return body.child(label(format!("读取模型失败 · {error:#}"), 13., p.danger));
            }
            Ok(items) if items.is_empty() => {
                return body.child(label(
                    "未找到可用模型，请在 Pi 中运行 /login 后重新读取。",
                    13.,
                    p.muted,
                ));
            }
            Ok(items) => items,
        };
        let current = state
            .model
            .as_ref()
            .or_else(|| self.model.talk.as_ref()?.model.as_ref());
        if current.is_some_and(|id| !catalog.contains_key(id)) {
            body = body.child(label("当前模型已不可用，请重新选择。", BODY, p.danger).flex_none());
        } else if let (Some(id), Some(level)) = (current, state.thinking.as_ref())
            && !catalog[id].contains(level)
        {
            body = body.child(
                label("当前模型不支持已选的思考强度，请重新选择。", 13., p.danger).flex_none(),
            );
        }
        body = body.child(
            label(
                "切换模型会保留兼容的思考强度。也可直接点选强度，凭据将在请求时验证。",
                CAPTION,
                p.muted,
            )
            .flex_none(),
        );
        // Keep the current model's effort controls reachable in long catalogs.
        let ordered = catalog
            .iter()
            .filter(|(id, _)| current == Some(*id))
            .chain(catalog.iter().filter(|(id, _)| current != Some(*id)));
        let query = self
            .model
            .value(conversation::SELECTOR)
            .trim()
            .to_lowercase();
        let mut matches = ordered
            .enumerate()
            .filter(|(_, (id, _))| query.is_empty() || id.to_lowercase().contains(&query))
            .peekable();
        if matches.peek().is_none() {
            return body.child(label("没有匹配的模型。", BODY, p.muted));
        }
        for (i, (id, levels)) in matches {
            let selected = current == Some(id);
            let off_only = matches!(levels.as_slice(), [level] if level == "off");
            let enabled = self.model.busy().is_none();
            let pick = match &state.thinking {
                Some(level) if levels.contains(level) => {
                    ChatAction::Thinking(id.clone(), level.clone())
                }
                _ => ChatAction::Select(Some(id.clone())),
            };
            let model = choice(format!("profile-{i}"), false, p)
                .aria_label(id.clone())
                .aria_selected(selected)
                .py_1()
                .child(
                    label(id.clone(), BODY, p.ink)
                        .font_weight(FontWeight::MEDIUM)
                        .flex_1()
                        .min_w_0(),
                )
                .when(
                    !off_only && state.thinking.is_some() && matches!(pick, ChatAction::Select(_)),
                    |item| item.child(label("使用默认强度", CAPTION, p.muted)),
                )
                .when(off_only, |item| {
                    item.child(label("此模型仅支持关闭思考", CAPTION, p.muted))
                })
                .when(selected, |item| item.child(glyph("check", 15., p.accent)));
            let mut entry = col()
                .w_full()
                .flex_none()
                .gap_1()
                .when(selected, |item| item.bg(p.soft).rounded(px(10.)))
                .child(
                    if enabled {
                        model.on_click(Desktop::on_click(cx, action(pick)))
                    } else {
                        model.tab_stop(false).cursor_default().opacity(0.5)
                    }
                    .a11y_disabled(!enabled),
                );
            if off_only && selected {
                let (description, title, command) = match state.thinking.as_deref() {
                    None => (
                        "沿用默认设置，当前模型不启用思考。",
                        "固定为关闭",
                        ChatAction::Thinking(id.clone(), "off".into()),
                    ),
                    Some("off") => (
                        "已固定关闭，每次发送时校验。",
                        "恢复继承",
                        ChatAction::Select(Some(id.clone())),
                    ),
                    Some(_) => (
                        "已选强度不受支持，请改为关闭。",
                        "改为关闭",
                        ChatAction::Thinking(id.clone(), "off".into()),
                    ),
                };
                entry = entry.child(
                    row()
                        .gap_2()
                        .px_2()
                        .pb_1()
                        .child(label(description, CAPTION, p.muted).flex_1().min_w_0())
                        .child(
                            self.work_button(
                                format!("effort-binding-{i}"),
                                title,
                                false,
                                action(command),
                                cx,
                            )
                            .h(px(24.))
                            .px_2()
                            .text_size(rems(CAPTION / BODY)),
                        ),
                );
            } else if !off_only && !levels.is_empty() {
                let mut options = row().flex_wrap().gap_1().px_2().pb_1().child(label(
                    "思考强度",
                    CAPTION,
                    p.muted,
                ));
                let efforts = std::iter::once(None).chain(levels.iter().map(Some));
                for (j, level) in efforts.enumerate() {
                    let active = selected && state.thinking.as_ref() == level;
                    let (key, title, command) = match level {
                        None => (
                            format!("effort-default-{i}"),
                            "默认",
                            ChatAction::Select(Some(id.clone())),
                        ),
                        Some(level) => (
                            format!("effort-{i}-{}", j - 1),
                            if level == "off" {
                                "关闭"
                            } else {
                                level.as_str()
                            },
                            ChatAction::Thinking(id.clone(), level.clone()),
                        ),
                    };
                    options = options.child(
                        self.work_button(key, title.to_owned(), active, action(command), cx)
                            .aria_label(format!("{id} · 思考强度 {title}"))
                            .aria_selected(active)
                            .rounded_full()
                            .overflow_hidden()
                            .h(px(24.))
                            .px_2()
                            .text_size(rems(CAPTION / BODY))
                            .when(!active, |item| {
                                item.bg(transparent_black()).text_color(if enabled {
                                    p.muted
                                } else {
                                    p.disabled
                                })
                            }),
                    );
                }
                entry = entry.child(options);
            }
            body = body.child(entry);
        }
        body
    }
}
