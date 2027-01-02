use super::*;
use gpui::base::A11yDisabledExt;

impl Desktop {
    // Keep the print behind the heading so the trailing controls remain interactive.
    pub(in crate::desktop) fn model_banner(&self, word: &'static str, title: &'static str) -> Div {
        let p = self.palette;
        row()
            .relative()
            .flex_none()
            .gap_3()
            .px_3()
            .h(px(56.))
            .bg(p.panel)
            .child(ink::print(move |window, origin, w, h| {
                for i in 0..6 {
                    let x = w - 54. - i as f32 * 24.;
                    ink::polygon(
                        window,
                        origin,
                        p.ink,
                        &[
                            (x, 0.),
                            (x + 12., 0.),
                            (x - 11., h * 0.55),
                            (x + 3., h),
                            (x - 10., h),
                            (x - 25., h * 0.55),
                        ],
                    );
                }
                ink::polygon(
                    window,
                    origin,
                    p.accent_fill,
                    &[
                        (0., 0.),
                        (w - 154., 0.),
                        (w - 212., h * 0.62),
                        (w - 182., h * 0.52),
                        (w - 250., h),
                        (0., h),
                    ],
                );
                ink::screen(window, origin, w * 0.65, h, p.panel.opacity(0.28));
                ink::polygon(
                    window,
                    origin,
                    p.panel,
                    &[(0., 0.), (w * 0.33, 0.), (w * 0.27, h), (0., h)],
                );
            }))
            .child(
                div()
                    .text_size(px(31.))
                    .font_weight(FontWeight::BLACK)
                    .italic()
                    .text_color(p.ink)
                    .child(word),
            )
            .child(work_ticket(title, 16., p.ink, p))
            .child(div().flex_1())
    }

    pub(in crate::desktop) fn model_number(&self, index: usize, selected: bool) -> Div {
        let p = self.palette;
        row()
            .flex_none()
            .relative()
            .px_2()
            .py_1()
            .child(ink::ticket(
                if selected { p.accent_fill } else { p.panel },
                if selected { p.panel } else { p.line },
            ))
            .child(
                label(
                    format!("{:02}", index + 1),
                    BODY,
                    if selected { p.ink } else { p.ok },
                )
                .italic()
                .font_weight(FontWeight::BLACK),
            )
    }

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
            .when(p.experimental, |s| s.bg(p.panel))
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
            .w(px(if p.experimental { 640. } else { 560. }))
            .max_w_full()
            .max_h(px(490.).min(window.viewport_size().height - px(48.)))
            .p_4()
            .gap_2()
            .child(
                if p.experimental {
                    self.model_banner("MODEL", "模型与思考强度")
                } else {
                    row()
                        .flex_none()
                        .gap_2()
                        .child(glyph("cpu", 17., p.accent))
                        .child(
                            label("模型与思考强度", 16., p.ink)
                                .font_weight(FontWeight::SEMIBOLD)
                                .flex_1(),
                        )
                }
                .child(close),
            )
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .when(p.experimental, |s| {
                        s.child(work_ticket("当前选择", 12., p.ok, p))
                    })
                    .child(
                        label(
                            if p.experimental {
                                self.chat_model()
                            } else {
                                format!("当前选择 · {}", self.chat_model())
                            },
                            CAPTION,
                            p.muted,
                        )
                        .when(p.experimental, |s| {
                            s.text_color(p.ink).font_weight(FontWeight::BOLD)
                        })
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
        let mut previous_provider = None;
        for (position, (i, (id, levels))) in matches.enumerate() {
            let selected = current == Some(id);
            if p.experimental && !selected {
                let provider = id.split_once('/').map(|(name, _)| name);
                if provider != previous_provider
                    && let Some(name) = provider
                {
                    body = body.child(
                        row()
                            .flex_none()
                            .gap_2()
                            .child(
                                label(name.to_owned(), CAPTION, p.ok)
                                    .font_weight(FontWeight::BOLD)
                                    .min_w_0()
                                    .truncate(),
                            )
                            .child(div().flex_1().h(px(1.)).bg(p.line)),
                    );
                }
                previous_provider = provider;
            }
            let off_only = matches!(levels.as_slice(), [level] if level == "off");
            let enabled = self.model.busy().is_none();
            let pick = match &state.thinking {
                Some(level) if levels.contains(level) => {
                    ChatAction::Thinking(id.clone(), level.clone())
                }
                _ => ChatAction::Select(Some(id.clone())),
            };
            let paper = p.experimental && selected;
            let meta = if paper { p.panel } else { p.muted };
            let model = choice(format!("profile-{i}"), false, p)
                .when(paper, |s| {
                    s.relative().child(ink::ticket(p.ink, p.accent_fill))
                })
                .when(p.experimental, |s| {
                    s.child(self.model_number(position, selected))
                })
                .aria_label(id.clone())
                .aria_selected(selected)
                .py_1()
                .child(
                    label(id.clone(), BODY, if paper { p.panel } else { p.ink })
                        .font_weight(if p.experimental {
                            FontWeight::BOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .flex_1()
                        .min_w_0(),
                )
                .when(
                    !off_only && state.thinking.is_some() && matches!(pick, ChatAction::Select(_)),
                    |item| item.child(label("使用默认强度", CAPTION, meta)),
                )
                .when(off_only, |item| {
                    item.child(label("此模型仅支持关闭思考", CAPTION, meta))
                })
                .when(selected, |item| {
                    item.child(glyph("check", 15., if paper { p.panel } else { p.accent }))
                });
            let mut entry = col()
                .w_full()
                .flex_none()
                .gap_1()
                .when(selected && !p.experimental, |item| {
                    item.bg(p.soft).rounded(px(10.))
                })
                .when(p.experimental, |item| {
                    item.rounded_none()
                        .bg(if selected { p.panel } else { p.bg })
                        .border_l(px(if selected { 6. } else { 2. }))
                        .border_color(if selected { p.accent_fill } else { p.line })
                        .py_1()
                })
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
                    if p.experimental && selected {
                        p.ok
                    } else {
                        p.muted
                    },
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
                            .when(!p.experimental, |item| {
                                item.rounded_full().overflow_hidden()
                            })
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
