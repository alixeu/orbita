use super::*;
use gpui::base::A11yDisabledExt;
use gpui_component::{
    Icon,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
};
use motion::{Entrance, enter};
mod attachment;
mod info;
mod team;
mod transcript;

use conversation::Disclosure;
use orbita_app::chat::{Chat, Message, Usage};

const CHAT_WIDTH: f32 = 800.;
const HISTORY_BATCH: usize = 60;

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

    pub(in crate::desktop) fn chat_header(&self, cx: &Context<Self>) -> Div {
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
        let mut header = row().min_w_0().gap_1().child(
            label(title.to_owned(), 16., p.ink)
                .font_weight(FontWeight::SEMIBOLD)
                .min_w_0()
                .truncate(),
        );
        let messages = matches!(model.conversation.view, View::Messages | View::Status);
        if messages {
            header = header.child(
                icon_button("chat-details", "info", p)
                    .aria_label("会话信息与操作")
                    .tooltip(|w, c| Tooltip::new("会话信息与操作 · 团队、任务与工作流").build(w, c))
                    .when(model.busy().is_none(), |button| {
                        button.on_click(cx.listener(|this, event, window, cx| {
                            this.open_chat_info(ChatAction::Status, event, window, cx)
                        }))
                    })
                    .when(model.busy().is_some(), |button| {
                        button.tab_stop(false).cursor_default().opacity(0.5)
                    })
                    .a11y_disabled(model.busy().is_some()),
            );
            if let Some((team, roles)) = self.saved_team() {
                let selected = &model.conversation.recipients.ids;
                let recipients = if selected.is_empty() {
                    "助手协调".to_owned()
                } else {
                    selected
                        .iter()
                        .map(|id| {
                            let name = roles
                                .iter()
                                .find(|r| r["id"] == id.as_str())
                                .and_then(|r| r["name"].as_str());
                            team::member_name(id, name)
                        })
                        .collect::<Vec<_>>()
                        .join("、")
                };
                let hint = format!("{team} · {recipients}");
                header = header.child(
                    label(
                        if selected.is_empty() {
                            hint.clone()
                        } else {
                            format!("{team} · 点名 {} 人", selected.len())
                        },
                        CAPTION,
                        if model.recipients_current() {
                            p.muted
                        } else {
                            p.warn
                        },
                    )
                    .min_w_0()
                    .truncate()
                    .id("chat-address")
                    .tooltip(move |w, c| Tooltip::new(hint.clone()).build(w, c)),
                );
            }
        } else {
            let idle = model.busy().is_none();
            header = header.child(
                button_enabled("chat-back", "返回", p, false, idle).when(idle, |b| {
                    b.on_click(Desktop::on_click(cx, chat(ChatAction::Back)))
                }),
            );
        }
        header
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
        let messages = matches!(model.conversation.view, View::Messages | View::Status);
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
        if model.chat_progress().is_some() && !messages {
            let mut progress = row().px_5().py_2().flex_none().justify_end();
            if let Some(token) = model.chat_stop_token() {
                let token = token.to_owned();
                progress = progress.child(
                    button_enabled("chat-stop", "停止生成", p, true, true).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.dispatch(chat(ChatAction::StopReply(token.clone())), window, cx);
                        },
                    )),
                );
            }
            main = main.child(enter(progress, "chat-progress", Entrance::Row));
            if let Some(activity) = self.chat_activity_view() {
                main = main.child(
                    scroll("generating-preview")
                        .max_h(px(210.))
                        .px_5()
                        .child(activity),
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
                    .when(starter, |view| view.child(div().flex_1().min_h_0()))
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
        format!("{} · 默认思考强度", self.chat_model_selector())
    }

    fn chat_model_selector(&self) -> &str {
        self.model
            .conversation
            .model
            .as_deref()
            .or_else(|| self.model.talk.as_ref()?.model.as_deref())
            .unwrap_or("项目默认模型")
    }

    pub(in crate::desktop) fn chat_activity_view(&self) -> Option<Div> {
        let batch = self.model.chat_activity()?;
        // A decision can resume a structured response on the ordinary chat page.
        // Render the validated draft in its destination, never partial definition JSON.
        let structured = self.model.structured_chat_reply()
            || self.model.page == Page::Studio
            || matches!(
                self.model.conversation.view,
                View::Studio | View::Template { .. }
            );
        if batch.assistants.is_empty() {
            return Some(self.chat_batch_view(batch, None, structured));
        }
        let mut replies = col().w_full().min_w_0().flex_none().gap_3();
        for assistant in &batch.assistants {
            let title = team::member_name(&assistant.role, Some(&assistant.name));
            replies =
                replies.child(self.chat_batch_view(&assistant.batch, Some(title), structured));
        }
        if !batch.text.is_empty()
            || batch.progress.as_ref().is_some_and(|s| !s.is_empty())
            || batch.tools.as_ref().is_some_and(|tools| !tools.is_empty())
            || batch.thinking == Some(true)
        {
            replies = replies.child(self.chat_batch_view(batch, None, structured));
        }
        Some(replies)
    }

    fn chat_batch_view(
        &self,
        batch: &orbita::workflow::chat::ChatBatch,
        sender: Option<String>,
        structured: bool,
    ) -> Div {
        let p = self.palette;
        let tools = batch.tools.as_deref().unwrap_or_default();
        let phase = if let Some(state) = batch.phase.as_deref() {
            match state {
                "completed" => "已完成",
                "waiting" => "等待答复",
                "failed" => "回复失败",
                "cancelled" => "已停止",
                _ => "等待结果",
            }
        } else if self.model.chat_stop_token().is_none() {
            "正在停止…"
        } else if tools.iter().any(|t| t.status == "running") {
            "正在调用工具…"
        } else if batch.thinking == Some(true) {
            "正在思考…"
        } else if batch.text.is_empty() {
            "等待回复…"
        } else if structured {
            "正在生成草稿…"
        } else {
            "正在回复…"
        };
        let mut view = col().min_w_0().w_full().flex_none().gap_2().child(
            row()
                .gap_2()
                .child(transcript::author_icon("bot", p.accent, p.soft))
                .child(
                    label(sender.as_deref().unwrap_or(phase).to_owned(), BODY, p.ink)
                        .min_w_0()
                        .truncate(),
                )
                .child(
                    label(
                        if sender.is_some() {
                            phase.to_owned()
                        } else {
                            self.chat_model()
                        },
                        CAPTION,
                        p.muted,
                    )
                    .min_w_0()
                    .truncate(),
                ),
        );
        if let Some(text) = batch.progress.as_ref().filter(|s| !s.is_empty()) {
            view = view.child(label(text.clone(), BODY, p.muted).flex_none());
        }
        for tool in tools.iter().skip(tools.len().saturating_sub(6)) {
            let (state, tint) = match tool.status {
                "running" => ("执行中", p.accent),
                "ok" => ("成功", p.ok),
                "error" => ("失败", p.danger),
                _ => ("结果未知", p.muted),
            };
            view = view.child(
                row()
                    .gap_2()
                    .flex_none()
                    .when(tool.nested, |r| r.pl_4())
                    .child(glyph("wrench", 14., tint))
                    .child(label(
                        orbita_app::chat::ToolReceipt::label(&tool.name).to_owned(),
                        BODY,
                        p.ink,
                    ))
                    .child(label(state, CAPTION, tint))
                    .when_some(tool.output_bytes, |r, bytes| {
                        r.child(label(format!("文本 {bytes} B"), CAPTION, p.muted))
                    }),
            );
        }
        view.when(!structured && !batch.text.is_empty(), |v| {
            v.child(transcript_text(batch.text.clone(), p))
        })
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
        // Retain the handle across overlays and linked runs, but never reuse
        // another project's or thread's viewport for a newly opened chat.
        fn identity(turn: &Option<(PathBuf, String, usize)>) -> Option<(&PathBuf, &str)> {
            turn.as_ref().map(|(repo, id, _)| (repo, id.as_str()))
        }
        let switched = identity(&self.work.last_turn) != identity(&turn);
        if switched && self.work.submission.is_none() {
            self.work.messages = ScrollHandle::new();
            self.work.first_message = turn
                .as_ref()
                .map_or(0, |(_, _, count)| count.saturating_sub(HISTORY_BATCH));
        }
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
            if matches!(self.model.conversation.view, View::Status)
                && let Some(task) = self.model.conversation.returning_task.as_deref()
            {
                // If the chat was still mounted, retain the exact reading position.
                // A cold return has no viewport to restore, so locate the receipt.
                if switched
                    && let Some(index) = self.model.talk.as_ref().and_then(|chat| {
                        chat.messages.iter().rposition(|message| {
                            message.author == "workflow"
                                && message.task.as_ref().is_some_and(|receipt| {
                                    receipt.task_id == task
                                        && receipt.source_thread.as_deref()
                                            == Some(chat.id.as_str())
                                })
                        })
                    })
                {
                    self.work.first_message = self.work.first_message.min(index);
                    let first = self.work.first_message;
                    messages.scroll_to_item(index - first + usize::from(first > 0));
                }
            } else {
                messages.scroll_to_bottom();
            }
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
                        size.height >= px(76. + 68. * scale) && size.width >= px(285. * scale);
                    div().size_full().when(fits, |v| {
                        v.child(enter(intro, "chat-intro", Entrance::Content))
                    })
                },
            ));
        }
        let pending = submission.map(|(_, message)| message);
        let origins = transcript::Origins::new(thread);
        let first = self.work.first_message.min(thread.messages.len());
        if first > 0 {
            stream = stream.child(
                menu_option(action_row("chat-earlier"), p)
                    .justify_center()
                    .gap_1()
                    .child(glyph("chevron-up", 14., p.muted))
                    .child(label("显示更早消息", CAPTION, p.muted))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let start = first.saturating_sub(HISTORY_BATCH);
                        this.work.first_message = start;
                        // Keep the previously first message at the reading boundary.
                        // The leading button disappears when the oldest batch loads.
                        this.work
                            .messages
                            .scroll_to_top_of_item(first - start + usize::from(start > 0));
                        cx.notify();
                    })),
            );
        }
        for (offset, msg) in thread.messages[first..].iter().chain(pending).enumerate() {
            // Disclosures, excerpts and receipts retain their absolute history index.
            let i = first + offset;
            let mut item = self.chat_message(thread, i, msg, Some(&origins), cx);
            if let Some(id) = msg.answer_id() {
                item = item.child(self.answer_actions(&thread.id, i, id, &msg.text, window, cx));
            }
            stream = stream.child(item);
        }
        if let Some(activity) = self.chat_activity_view() {
            stream = stream.child(activity);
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
        let branch = self.composer_branch(cx);
        let p = self.palette;
        let has_project = self.model.library.project().is_some();
        let ready = available
            && !self.model.conversation.draft_conflict
            && self.model.recipients_current()
            && !self.quick_pending()
            && !self.modal()
            && !self.model.value(Key::Message).trim().is_empty();
        let (prediction_enabled, prediction_running, can_predict_draft) =
            self.prediction_menu_state(cx);
        let prediction_hint = self.prediction_hint(cx);
        let model = self.chat_model();
        let model_label = self.composer_model_label();
        let model_tip = if self.saved_team().is_some() {
            format!("会话模型与思考强度 · {model}。点名时，角色指定的模型或思考强度优先。")
        } else {
            format!("模型与思考强度 · {model}")
        };
        let can_choose = has_project && self.model.busy().is_none();
        let model_picker = menu_option(action_row("choose-model"), p)
            .aria_label(model_tip.clone())
            .w_auto()
            .max_w(relative(0.68))
            .h(px(32.))
            .gap_1()
            .px_2()
            .bg(transparent_black())
            .child(
                label(model_label, CAPTION, p.ink)
                    .min_w_0()
                    .max_w(relative(1.))
                    .truncate(),
            )
            .tooltip(move |w, c| Tooltip::new(model_tip.clone()).build(w, c));
        let model_picker = if can_choose {
            model_picker.on_click(Desktop::on_click(cx, chat(ChatAction::Models)))
        } else {
            model_picker.tab_stop(false).cursor_default().opacity(0.55)
        }
        .a11y_disabled(!can_choose);
        let stop = self.model.chat_stop_token().map(str::to_owned);
        let generating = self.model.chat_progress().is_some();
        let send_enabled = has_project && ready && self.model.busy().is_none();
        let send_tip = if has_project {
            "发送消息"
        } else {
            "选择项目后可发送"
        };
        let send = if let Some(token) = stop {
            icon_button("send-chat-stop", "square", p)
                .size(px(32.))
                .aria_label("停止回复")
                .tooltip(|w, c| Tooltip::new("停止回复").build(w, c))
                .bg(p.control)
                .text_color(p.ink)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dispatch(chat(ChatAction::StopReply(token.clone())), window, cx);
                }))
                .into_any_element()
        } else if generating {
            icon_button("send-chat-stopping", "square", p)
                .size(px(32.))
                .aria_label("正在停止回复")
                .bg(p.control)
                .text_color(p.disabled)
                .opacity(0.52)
                .tab_stop(false)
                .cursor_default()
                .a11y_disabled(true)
                .into_any_element()
        } else {
            let button = icon_button("send-chat", "arrow-up", p)
                .size(px(32.))
                .aria_label(send_tip)
                .tooltip(move |w, c| Tooltip::new(send_tip).build(w, c));
            if send_enabled {
                button
                    .bg(p.control)
                    .text_color(p.ink)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.dispatch(Action::Send, window, cx);
                    }))
                    .into_any_element()
            } else {
                button
                    .bg(p.control)
                    .text_color(p.disabled)
                    .opacity(0.52)
                    .tab_stop(false)
                    .cursor_default()
                    .a11y_disabled(true)
                    .into_any_element()
            }
        };
        let sending = self.model.chat_submission().is_some();
        let placeholder = if self.saved_team().is_some() {
            "想问什么都可以。可点名团队成员"
        } else {
            "想问什么都可以。用回形针添加文件"
        };
        let message = self.field(Key::Message, placeholder, true, window, cx);
        let add_attachment = std::rc::Rc::new(
            cx.listener(|this, event, window, cx| this.attach_text(event, window, cx)),
        );
        let open_quick =
            std::rc::Rc::new(cx.listener(|this, _, window, cx| this.open_quick_menu(window, cx)));
        let open_prediction = std::rc::Rc::new(
            cx.listener(|this, _, window, cx| this.open_prediction_settings(window, cx)),
        );
        let predict_draft = std::rc::Rc::new(
            cx.listener(|this, _, window, cx| this.predict_current_draft(window, cx)),
        );
        let quick_disabled = self.model.busy().is_some() || self.quick_pending();
        let attachment_disabled = self.model.busy().is_some();
        let prediction_label = if prediction_enabled && prediction_running {
            "输入预测 · 开 · 预测中".to_owned()
        } else if prediction_enabled {
            "输入预测 · 开".to_owned()
        } else {
            "输入预测 · 关".to_owned()
        };
        let attachment_button = Button::new("composer-actions")
            .ghost()
            .size(px(16. / 0.75))
            .w(px(30.))
            .h(px(30.))
            .rounded(px(15.))
            .icon(Icon::empty().path("icons/paperclip.svg").text_color(p.ink))
            .accessibility_label("附件与输入处理")
            .tooltip("附件与输入处理")
            .dropdown_menu(move |menu, _, _| {
                let attach = add_attachment.clone();
                let menu = menu
                    .item(
                        PopupMenuItem::new("附加 UTF-8 文本文件 · 最大 128 KiB")
                            .disabled(attachment_disabled)
                            .on_click(move |event, window, cx| {
                                attach(event, window, cx);
                            }),
                    )
                    .item(PopupMenuItem::separator())
                    .item({
                        let open = open_quick.clone();
                        PopupMenuItem::new("输入处理 · 改写与旁注")
                            .disabled(quick_disabled)
                            .on_click(move |event, window, cx| open(event, window, cx))
                    })
                    .item({
                        let open = open_prediction.clone();
                        PopupMenuItem::new(prediction_label.clone())
                            .checked(prediction_enabled)
                            .on_click(move |event, window, cx| open(event, window, cx))
                    });
                if can_predict_draft {
                    let predict = predict_draft.clone();
                    menu.item(
                        PopupMenuItem::new("预测草稿")
                            .on_click(move |event, window, cx| predict(event, window, cx)),
                    )
                } else {
                    menu
                }
            });
        let composer = col()
            .w_full()
            .min_w_0()
            .p(px(8.))
            .rounded(px(16.))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .gap(px(if starter { 6. } else { 4. }))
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
                                    .filter(|_| !sending)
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
                            .when(!sending, |body| body.child(self.quick_panel(cx))),
                    ),
            )
            .child(message)
            .child(prediction_hint)
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .child(attachment_button)
                    .child(div().flex_1().min_w_0())
                    .child(model_picker)
                    .child(send),
            );
        let project_name = self.model.library.project().map(|path| {
            path.file_name().map_or_else(
                || "项目目录".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
        });
        let mut project_status = row()
            .min_w_0()
            .flex_none()
            .items_center()
            .gap_1()
            .child(glyph("laptop", 13., p.muted))
            .child(label("本机", CAPTION, p.muted))
            .child(div().w(px(1.)).h(px(13.)).bg(p.line))
            .child(glyph("folder", 13., p.muted));
        if let Some(name) = project_name {
            project_status = project_status.child(
                label(name, CAPTION, p.muted)
                    .min_w_0()
                    .max_w(relative(0.55))
                    .truncate(),
            );
        } else {
            project_status = project_status.child(
                self.work_button(
                    "composer-project",
                    "选择项目",
                    false,
                    Action::ChooseFolder,
                    cx,
                )
                .h(px(22.))
                .px_1()
                .text_size(rems(CAPTION / BODY))
                .bg(transparent_black())
                .text_color(p.accent),
            );
        }
        let footer = row()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(project_status)
            .when_some(branch, |footer, branch| {
                footer.child(div().flex_1().min_w_0()).child(
                    row()
                        .min_w_0()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .child(glyph("git-branch", 13., p.muted))
                        .child(
                            label(branch, CAPTION, p.muted)
                                .min_w_0()
                                .max_w(relative(0.55))
                                .truncate(),
                        ),
                )
            });
        col()
            .mx(px(PAGE_PAD))
            .mt_2()
            .mb_3()
            .gap_1()
            .child(composer)
            .child(footer)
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
                    self.chat_model(),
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
        body = body.child(actions);
        if let View::Template {
            current: Some(value),
            ..
        } = &self.model.conversation.view
        {
            body = body.child(separator(p));
            match orbita_app::engine::workflows::Workflow::from_definition(value) {
                Ok(flow) => {
                    body = body.child(section(
                        format!(
                            "随需求发送 · {} · {} 个角色 · {} 条规则",
                            flow.name,
                            flow.roles.len(),
                            flow.hooks.len()
                        ),
                        p,
                    ));
                    for role in flow.roles {
                        let name = if role.id == flow.entry {
                            format!("入口 · {}", role.name)
                        } else {
                            role.name
                        };
                        body = body
                            .child(label(name, BODY, p.ink).flex_none())
                            .child(label(role.prompt, CAPTION, p.muted).flex_none());
                    }
                }
                Err(error) => {
                    body = body.child(label(format!("无法读取当前定义 · {error}"), BODY, p.danger))
                }
            }
        }
        body
    }
}
