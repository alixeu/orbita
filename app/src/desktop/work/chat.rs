use super::*;
use gpui::base::A11yDisabledExt;
use gpui_component::tooltip::Tooltip;
use motion::{Entrance, enter};
mod attachment;
mod info;
mod team;
mod transcript;

use conversation::Disclosure;
use orbita_app::chat::{Chat, Message, Usage};

const CHAT_WIDTH: f32 = 800.;

fn chat(command: ChatAction) -> Action {
    Action::Conversation(command)
}

fn transcript_text(text: String, p: Palette) -> Div {
    // Resolve the line width before GPUI measures the scroll extent.
    label(text, 15., p.ink)
        .w_full()
        .flex_none()
        .line_height(rems(25. / BODY))
}

impl Desktop {
    fn chat_shortcut(
        &self,
        id: &'static str,
        title: impl Into<SharedString>,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette;
        self.work_button(id, title, false, action, cx)
            .bg(transparent_black())
            .text_size(rems(CAPTION / BODY))
            .text_color(if self.model.busy().is_some() {
                p.disabled
            } else {
                p.muted
            })
            .px(px(7.))
    }

    pub(super) fn chat_work(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let draft_error = match self.model.schedule_chat_draft() {
            Ok(Some(token)) => {
                cx.spawn_in(window, async move |desktop, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(350))
                        .await;
                    let _ = desktop.update_in(cx, |this, window, cx| {
                        if let Err(err) = this.model.flush_chat_draft(&token) {
                            this.error(err, window, cx);
                        }
                    });
                })
                .detach();
                None
            }
            Ok(None) => None,
            Err(error) => Some(error),
        };
        let p = self.palette;
        let model = &self.model;
        let title = match &model.conversation.view {
            View::Messages | View::Status => model.talk.as_ref().map_or("新会话", |t| {
                model.library.chat_title(&t.id).unwrap_or(&t.id)
            }),
            View::Team { .. } => "会话团队",
            View::Studio => "起草工作流",
            View::Template {
                current: Some(_), ..
            } => "调整模板",
            View::Template { .. } => "创建模板",
        };
        let mut header = row()
            .flex_wrap()
            .flex_none()
            .px(px(PAGE_PAD))
            .py(px(12.))
            .gap_1()
            .child(
                label(title.to_owned(), 16., p.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            );
        let messages = matches!(model.conversation.view, View::Messages | View::Status);
        if messages {
            let team = self.saved_team().map_or_else(
                || "团队".to_owned(),
                |(_, roles)| format!("团队 · {} 人", roles.len()),
            );
            header = header
                .child(
                    icon_button("chat-details", "info", p)
                        .aria_label("会话信息")
                        .tooltip(|w, c| Tooltip::new("会话信息 · 操作详情").build(w, c))
                        .when(model.busy().is_none(), |button| {
                            button.on_click(cx.listener(|this, event, window, cx| {
                                this.open_chat_info(ChatAction::Status, event, window, cx)
                            }))
                        })
                        .when(model.busy().is_some(), |button| {
                            button.tab_stop(false).cursor_default().opacity(0.5)
                        })
                        .a11y_disabled(model.busy().is_some()),
                )
                .child(
                    self.chat_shortcut("chat-team", team, chat(ChatAction::Team), cx)
                        .flex_row_reverse()
                        .when(self.saved_team().is_some() && model.busy().is_none(), |b| {
                            b.bg(p.soft).text_color(p.accent)
                        })
                        .child(glyph(
                            "users-round",
                            15.,
                            if model.busy().is_some() {
                                p.disabled
                            } else {
                                p.muted
                            },
                        )),
                )
                .child(self.chat_shortcut(
                    "chat-draft",
                    "起草工作流",
                    chat(ChatAction::BuildStudio),
                    cx,
                ))
                .when(model.talk.is_some(), |r| {
                    r.child(self.chat_shortcut(
                        "chat-handoff",
                        "交给工作流",
                        Action::Prepare(true),
                        cx,
                    ))
                });
        } else {
            header =
                header.child(self.chat_shortcut("chat-back", "返回", chat(ChatAction::Back), cx));
        }
        let pending = model.pending(Page::Chat);
        let mut main = col()
            .w_full()
            .max_w(px(CHAT_WIDTH))
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden();
        if model.conversation.draft_conflict {
            main = main.child(row().flex_wrap().flex_none().px(px(PAGE_PAD)).gap_2()
                .child(label("其他窗口已修改草稿，自动保存暂停。本机 JSON 备份包含正文、收件人及已有附件。", CAPTION, p.warn).min_w_0().flex_1())
                .child(self.work_button("recover-chat-draft", "备份本稿并载入磁盘稿", false,
                    chat(ChatAction::RecoverDraft), cx).aria_label("将当前草稿和附件备份到本机，再载入磁盘上的草稿")));
        }
        if let Some(err) = draft_error {
            main = main.child(label(format!("草稿未保存 · {err:#}"), 12., p.danger));
        }
        if !pending.is_empty() {
            main = main.child(
                row()
                    .bg(p.soft)
                    .gap_3()
                    .py_3()
                    .px_5()
                    .flex_shrink_0()
                    .child(glyph("circle-help", 17., p.accent))
                    .child(label(format!("{} 个请求等待回答", pending.len()), 13., p.ink).flex_1())
                    .child(self.work_button(
                        "chat-questions",
                        "回答问题",
                        true,
                        Action::Go(Page::Decision),
                        cx,
                    )),
            );
        }
        if let Some((text, tools)) = model.chat_progress() {
            let mut progress = row()
                .gap_2()
                .px_5()
                .py_2()
                .flex_shrink_0()
                .child(glyph("bot", 16., p.accent))
                .child(
                    label(
                        format!(
                            "{} · 已调用工具 {tools} 次",
                            model.busy().unwrap_or_default()
                        ),
                        13.,
                        p.muted,
                    )
                    .flex_1(),
                );
            if let Some(token) = model.chat_stop_token() {
                let token = token.to_owned();
                progress = progress.child(
                    button_enabled(
                        "chat-stop",
                        if messages {
                            "停止回复"
                        } else {
                            "停止生成"
                        },
                        p,
                        true,
                        true,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dispatch(chat(ChatAction::StopReply(token.clone())), window, cx);
                    })),
                );
            }
            main = main.child(enter(progress, "chat-progress", Entrance::Row));
            if !messages && !text.is_empty() {
                main = main.child(
                    scroll("generating-preview")
                        .max_h(px(160.))
                        .px_5()
                        .child(label(text.to_owned(), 14., p.ink)),
                );
            }
        }
        main = match &self.model.conversation.view {
            View::Messages | View::Status => {
                let starter = self
                    .model
                    .talk
                    .as_ref()
                    .is_none_or(|thread| thread.messages.is_empty())
                    && self.model.chat_progress().is_none();
                main.child(self.chat_stream(starter, window, cx))
                    .child(self.chat_composer(starter, pending.is_empty(), window, cx))
                    // Keep the field in place when the first character hides suggestions.
                    .when(starter, |view| {
                        view.child(col().flex_1().min_h_0().when(
                            self.model.value(Key::Message).is_empty()
                                && self.model.busy().is_none(),
                            |area| {
                                let starters = self.chat_starters(cx);
                                area.child(gpui::container_query(move |size, window, _| {
                                    let scale = f32::from(window.rem_size()) / BODY;
                                    div().size_full().when(
                                        size.height >= px(82. * scale)
                                            && size.width >= px(400. * scale),
                                        |v| v.child(starters),
                                    )
                                }))
                            },
                        ))
                    })
            }
            View::Team {
                snapshot,
                selected,
                roster,
            } => main.child(enter(
                self.chat_team(snapshot.as_ref(), selected, roster.as_ref(), cx),
                if snapshot.is_some() {
                    "team-roster"
                } else {
                    "team-catalog"
                },
                Entrance::Content,
            )),
            View::Studio | View::Template { .. } => {
                main.child(self.chat_request(pending.is_empty(), window, cx))
            }
        };
        col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .items_center()
            .child(header.w_full())
            .child(main)
            .into_any_element()
    }

    pub(in crate::desktop) fn chat_model(&self) -> String {
        if let (Some(id), Some(level)) = (
            &self.model.conversation.model,
            &self.model.conversation.thinking,
        ) {
            return format!("{id} · {level}");
        }
        self.chat_model_selector().to_owned()
    }

    fn chat_model_selector(&self) -> &str {
        self.model
            .conversation
            .model
            .as_deref()
            .or_else(|| self.model.talk.as_ref()?.model.as_deref())
            .unwrap_or("项目默认模型")
    }

    fn chat_starters(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let prompts = if self.work.alternate_prompts {
            [
                (
                    "database",
                    "设计离线队列",
                    "Design storage and retries for an offline queue.",
                ),
                (
                    "pen-line",
                    "起草方案",
                    "Outline a sync design and its deliverables.",
                ),
                (
                    "shield-check",
                    "评估同步风险",
                    "Assess data loss risks when syncing devices.",
                ),
            ]
        } else {
            [
                (
                    "cloud-sync",
                    "梳理多端同步",
                    "Outline a sync design for merging conflicting edits across devices.",
                ),
                (
                    "git-merge",
                    "分析冲突场景",
                    "How should two devices reconcile offline edits to the same field?",
                ),
                (
                    "list-checks",
                    "拟定验收标准",
                    "Draft acceptance criteria for offline queues and retries.",
                ),
            ]
        };
        let mut starters = row().flex_wrap().justify_center().gap_2();
        for (index, (icon, title, prompt)) in prompts.into_iter().enumerate() {
            starters = starters.child(
                button(format!("chat-starter-{index}"), title, p, false)
                    .rounded_full()
                    .overflow_hidden()
                    .h(px(34.))
                    .px_3()
                    .bg(transparent_black())
                    .border_1()
                    .border_color(p.line)
                    .flex_row_reverse()
                    .child(glyph(icon, 15., p.accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.flush_inputs(cx);
                        if this.model.value(Key::Message).is_empty() {
                            this.model.set_input(Key::Message, prompt.into());
                            this.model.conversation.focus_composer = true;
                            this.after_update(window, cx);
                        }
                    })),
            );
        }
        row()
            .w_full()
            .justify_center()
            .gap_2()
            .px_3()
            .child(enter(
                starters.min_w_0(),
                ("chat-prompts", self.work.alternate_prompts as usize),
                Entrance::Row,
            ))
            .child(
                button("chat-shuffle", "换一组", p, false)
                    .bg(transparent_black())
                    .text_color(p.muted)
                    .text_size(rems(CAPTION / BODY))
                    .flex_row_reverse()
                    .child(glyph("refresh-cw", 13., p.muted))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.work.alternate_prompts = !this.work.alternate_prompts;
                        cx.notify();
                    })),
            )
    }

    fn chat_stream(
        &mut self,
        starter: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette;
        let turn = self.model.talk.as_ref().and_then(|c| {
            Some((
                self.model.library.project()?.to_owned(),
                c.id.clone(),
                c.messages.len(),
            ))
        });
        let submission = self.model.chat_submission();
        let generation = submission.map(|(id, _)| id);
        let messages = &self.work.messages;
        // GPUI reports the previous layout here. Follow new content only if
        // the reader was at the tail, except when they explicitly send.
        let at_tail = messages.max_offset().y + messages.offset().y <= px(2.);
        let sending = generation.is_some() && generation != self.work.submission.as_deref();
        let streaming = generation.is_some() || self.work.submission.is_some();
        let follow = if streaming {
            sending || at_tail
        } else {
            self.work.last_turn != turn
        };
        if follow {
            messages.scroll_to_bottom();
        }
        self.work.submission = generation.map(str::to_owned);
        self.work.last_turn = turn;
        let mut stream = scroll("chat-messages")
            .track_scroll(&self.work.messages)
            .px(px(PAGE_PAD))
            .py_3()
            .gap(px(20.));
        let empty_thread = orbita_app::chat::Chat::default();
        let thread = self.model.talk.as_ref().unwrap_or(&empty_thread);
        if starter {
            let intro = col()
                .size_full()
                .items_center()
                .justify_end()
                .gap_4()
                .pb_2()
                .child(self.chat_identity(cx))
                .child(
                    label("今天想一起做什么？", 27., p.ink)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_center(),
                );
            // Let the composer finish sizing first. A partially visible title
            // is especially distracting when both tool panels are expanded.
            return stream.overflow_hidden().child(gpui::container_query(
                move |size, window, _| {
                    let scale = f32::from(window.rem_size()) / BODY;
                    let fits =
                        size.height >= px(50. + 68. * scale) && size.width >= px(285. * scale);
                    div().size_full().when(fits, |v| {
                        v.child(enter(intro, "chat-intro", Entrance::Content))
                    })
                },
            ));
        }
        let pending = submission.map(|(_, message)| message);
        let origins = transcript::Origins::new(thread);
        for (i, msg) in thread.messages.iter().chain(pending).enumerate() {
            let mut item = self.chat_message(thread, i, msg, Some(&origins), cx);
            if let Some(id) = msg.answer_id() {
                item = item.child(self.answer_actions(&thread.id, i, id, &msg.text, window, cx));
            }
            stream = stream.child(item);
        }
        if let Some((text, _)) = self.model.chat_progress()
            && !text.is_empty()
        {
            stream = stream.child(
                col()
                    .w_full()
                    .flex_none()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .child(transcript::author_icon("bot", p.accent, p.soft))
                            .child(label("助手", BODY, p.ink).font_weight(FontWeight::SEMIBOLD))
                            .child(label("正在回复…", CAPTION, p.muted)),
                    )
                    .child(transcript_text(text.to_owned(), p)),
            );
        }
        if let Some(error) = &thread.workflow_error {
            stream = stream.child(label(error.clone(), 13., p.danger).flex_shrink_0());
        }
        if let Some((token, suggestion)) = self.model.chat_suggestion() {
            stream = stream.child(enter(
                row()
                    .flex_none()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(px(12.))
                    .bg(p.card)
                    .child(glyph("lightbulb", 16., p.warn))
                    .child(
                        label(suggestion.to_owned(), 13., p.muted)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(self.work_button(
                        "insert-suggestion",
                        "插入追问",
                        false,
                        chat(ChatAction::InsertSuggestion(token.to_owned())),
                        cx,
                    )),
                "chat-suggestion",
                Entrance::Row,
            ));
        }
        stream
    }

    fn chat_composer(
        &mut self,
        starter: bool,
        available: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let has_project = self.model.library.project().is_some();
        let ready = available
            && !self.model.conversation.draft_conflict
            && self.model.recipients_current()
            && !self.quick_pending()
            && !self.modal()
            && !self.model.value(Key::Message).trim().is_empty();
        let suggest = self.model.conversation.suggest;
        let prediction = self.prediction_settings(window, cx);
        let scale = f32::from(window.rem_size()) / BODY;
        // Leave room for both Tab and Esc hints, or give prediction its own line.
        let inset = 12.;
        let inline = self.content_width(window).min(CHAT_WIDTH) - 2. * (PAGE_PAD + inset + 1.)
            >= 720. * scale;
        let model = self.chat_model();
        let can_choose = has_project && self.model.busy().is_none();
        let (model_label, model_tip) = if self.saved_team().is_some() {
            (
                format!("会话 · {model}"),
                format!("会话模型与思考强度 · {model}。点名时，角色指定的模型或思考强度优先。"),
            )
        } else {
            (model.clone(), format!("模型与思考强度 · {model}"))
        };
        let model_picker = menu_option(action_row("choose-model"), p)
            .aria_label(model_tip.clone())
            .w_auto()
            .flex_1()
            .min_w_0()
            .gap_1()
            .px_2()
            .child(glyph("cpu", 15., p.ink))
            .child(
                label(model_label, CAPTION, p.ink)
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .tooltip(move |w, c| Tooltip::new(model_tip.clone()).build(w, c))
            .child(glyph("chevron-down", 13., p.ink));
        let model_picker = if can_choose {
            model_picker.on_click(Desktop::on_click(cx, chat(ChatAction::Models)))
        } else {
            model_picker.tab_stop(false).cursor_default().opacity(0.55)
        }
        .a11y_disabled(!can_choose);
        let recipients = &self.model.conversation.recipients.ids;
        let send_title = match recipients.len() {
            0 => "发送".to_owned(),
            1 => "点名发送".to_owned(),
            n => format!("分发给 {n} 人"),
        };
        let send = if has_project {
            self.work_control(
                "send-chat",
                send_title,
                true,
                ready.then_some(Action::Send),
                cx,
            )
            .rounded_full()
            .overflow_hidden()
            .h(px(30.))
            .child(glyph(
                "arrow-up",
                15.,
                if ready && self.model.busy().is_none() {
                    p.on_accent
                } else {
                    p.disabled
                },
            ))
        } else {
            self.work_button(
                "composer-project",
                "选择项目",
                true,
                Action::ChooseFolder,
                cx,
            )
        };
        let message = self.field(Key::Message, "输入消息…", true, window, cx);
        let focused = self.message_focused(window, cx);
        let surface = if p.glass && starter {
            let tint = p.accent_fill.alpha(if p.dark { 0.14 } else { 0.045 });
            linear_gradient(
                115.,
                linear_color_stop(p.card.alpha(0.80), 0.),
                linear_color_stop(p.card.blend(tint).alpha(0.66), 1.),
            )
        } else {
            p.card.into()
        };
        col()
            .mx(px(PAGE_PAD))
            .mt_2()
            .mb_4()
            .p(px(inset))
            .rounded(px(21.))
            .bg(surface)
            .shadow(vec![
                BoxShadow::new(px(0.), px(5.), p.shadow.opacity(0.45)).blur_radius(px(16.)),
            ])
            .border_1()
            .border_color(if focused {
                p.focus
            } else {
                p.ink.opacity(0.24)
            })
            .when(
                !focused && !self.model.input_disabled(Key::Message),
                |body| body.hover(move |s| s.border_color(p.focus.opacity(0.55))),
            )
            .min_w_0()
            .gap_2()
            .when(
                starter && !self.quick.menu_open() && !self.quick_pending(),
                |body| body.gap_4(),
            )
            .flex_none()
            .child(
                col()
                    .id("chat-composer-options")
                    .min_h_0()
                    // Scroll auxiliary panels together, leaving the message field and send controls outside.
                    .max_h(px(self.content_height(window) * 0.46))
                    .overflow_y_scroll()
                    .child(
                        col()
                            .flex_none()
                            .gap_2()
                            .when_some(
                                self.model
                                    .conversation
                                    .attachment
                                    .as_ref()
                                    .map(|file| file.name.clone()),
                                |body, name| {
                                    body.child(enter(
                                        row()
                                            .gap_2()
                                            .pl_3()
                                            .rounded(px(FIELD_RADIUS))
                                            .bg(p.soft)
                                            .child(glyph("file-text", 15., p.accent))
                                            .child(
                                                label(name, CAPTION, p.ink)
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate(),
                                            )
                                            .child(
                                                icon_button("remove-attachment", "x", p)
                                                    .aria_label("移除附件")
                                                    .tooltip(|w, c| {
                                                        Tooltip::new("移除附件").build(w, c)
                                                    })
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if this.model.busy().is_none() {
                                                            this.model.conversation.attachment =
                                                                None;
                                                            cx.notify();
                                                        }
                                                    })),
                                            ),
                                        "chat-attachment",
                                        Entrance::Row,
                                    ))
                                },
                            )
                            .when(
                                self.saved_team().is_some()
                                    || !self.model.conversation.recipients.ids.is_empty(),
                                |body| body.child(self.recipient_picker(cx)),
                            )
                            .child(self.quick_panel(cx)),
                    ),
            )
            .child(message)
            .child(
                row()
                    .w_full()
                    .when(!inline, |toolbar| toolbar.flex_col().items_start())
                    .gap_1()
                    .child(
                        row()
                            .flex_none()
                            .gap_1()
                            .when(!inline, |v| v.w_full())
                            .child(
                                icon_button("attach-text", "paperclip", p)
                                    .aria_label("附加文本文件")
                                    .tooltip(|w, c| {
                                        Tooltip::new("附加 UTF-8 文本文件 · 最大 128 KiB")
                                            .build(w, c)
                                    })
                                    .when(self.model.busy().is_some(), |b| {
                                        b.opacity(0.45).tab_stop(false).cursor_default()
                                    })
                                    .on_click(cx.listener(Self::attach_text)),
                            )
                            .child(self.quick_button(cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .when(inline, |v| v.w(rems(265. / BODY)))
                                    .when(!inline, |v| v.flex_1())
                                    .child(prediction),
                            ),
                    )
                    .child(
                        row()
                            .min_w_0()
                            .flex_wrap()
                            .gap_1()
                            .when(inline, |v| v.flex_1())
                            .when(!inline, |v| v.w_full())
                            .child(model_picker)
                            .child(
                                self.chat_shortcut(
                                    "suggestions",
                                    if suggest {
                                        "追问 · 开"
                                    } else {
                                        "追问 · 关"
                                    },
                                    chat(ChatAction::Suggestions),
                                    cx,
                                )
                                .aria_selected(suggest)
                                .when(suggest && self.model.busy().is_none(), |b| {
                                    b.bg(p.soft).text_color(p.accent)
                                }),
                            )
                            .child(self.chat_shortcut(
                                "chat-template",
                                "模板需求",
                                chat(ChatAction::Build),
                                cx,
                            ))
                            .child(send),
                    ),
            )
    }

    fn chat_request(
        &mut self,
        available: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette;
        let studio = matches!(self.model.conversation.view, View::Studio);
        let key = if studio {
            conversation::GOAL
        } else {
            conversation::REQUEST
        };
        let ready = !self.model.value(key).trim().is_empty();
        let mut body = scroll("chat-request")
            .p_6()
            .child(section(
                if studio {
                    "工作流目标"
                } else {
                    "模板需求"
                },
                p,
            ))
            .child(self.field(key, "描述期望的结果、参与角色和验收条件…", true, window, cx));
        let mut actions = row()
            .flex_wrap()
            .gap_2()
            .justify_end()
            .flex_shrink_0()
            .child(
                self.work_control(
                    "generation-model",
                    "模型与思考强度",
                    false,
                    self.model
                        .library
                        .project()
                        .is_some()
                        .then_some(chat(ChatAction::Models)),
                    cx,
                ),
            );
        if studio {
            actions = actions.child(self.work_control(
                "local-studio",
                "本地起草",
                false,
                ready.then_some(chat(ChatAction::LocalStudio)),
                cx,
            ));
        }
        let project = self.model.library.project().is_some();
        actions = actions.child(self.work_control(
            "generate-template",
            "生成工作流",
            true,
            (ready && available && project).then_some(chat(ChatAction::Generate)),
            cx,
        ));
        body = body.child(label(
            if project {
                "生成结果将作为草稿打开，保存和派单需另行确认。"
            } else {
                "请先选择项目目录，再发送给模型。"
            },
            13.,
            p.muted,
        ));
        body = body
            .child(label(self.chat_model(), CAPTION, p.muted))
            .child(actions);
        if let View::Template {
            current: Some(value),
            ..
        } = &self.model.conversation.view
        {
            body = body
                .child(separator(p))
                .child(section("随需求发送的当前定义", p))
                .child(
                    label(
                        serde_json::to_string_pretty(value).unwrap_or_default(),
                        13.,
                        p.muted,
                    )
                    .flex_shrink_0(),
                );
        }
        body
    }
}
