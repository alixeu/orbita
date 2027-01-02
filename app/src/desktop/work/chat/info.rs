use super::*;
use crate::desktop::live::{caption, compact_id};

fn assistant_task(task: &serde_json::Value, p: Palette) -> Div {
    let member = match task["role"].as_str() {
        Some(id) => team::member_name(id, task["role_name"].as_str()),
        None => "通用助手".to_owned(),
    };
    let member = if task["direct"] == true {
        format!("点名 · {member}")
    } else {
        member
    };
    let reason = task["reason"].as_str();
    let phase = task["status"].as_str();
    let state = match (phase, reason) {
        (Some("pending"), _) => "待执行",
        (Some("running"), _) => "执行中",
        (Some("waiting"), Some("decision")) => "等待回答",
        (Some("waiting"), Some("children")) => "等待子任务",
        (Some("waiting"), _) => "等待中",
        (Some("completed"), _) => "已完成",
        (Some("failed"), _) => "失败",
        (Some("cancelled"), _) => "已取消",
        _ => "状态未知",
    };
    let title = task["title"].as_str().unwrap_or("助手任务");
    let mut item = col().w_full().flex_none().gap_1().py_1().child(
        row()
            .gap_2()
            .child(
                section(member, p)
                    .flex_1()
                    .min_w_0()
                    .when(p.experimental, |s| s.text_color(p.ok)),
            )
            .child(
                label(
                    state,
                    CAPTION,
                    match phase {
                        Some("failed") => p.danger,
                        Some("waiting") => p.warn,
                        Some("running") if p.experimental => rgb(0x68f4ed).into(),
                        Some("running") => p.accent,
                        Some("completed") => p.ok,
                        _ => p.muted,
                    },
                )
                .flex_none(),
            ),
    );
    if let Some(id) = task["task_id"].as_str() {
        item = item.child(label(
            format!("#{} · {}", compact_id(id), caption(title.trim(), 140)),
            BODY,
            p.ink,
        ));
    }
    if let Some(detail) = match phase {
        Some("failed" | "cancelled") => reason.map(|text| format!("原因 · {text}")),
        Some("completed") => task["result"]["text"]
            .as_str()
            .map(|text| format!("结果 · {}", caption(text.trim(), 240))),
        _ => None,
    } {
        item = item.child(label(detail, CAPTION, p.muted));
    }
    item
}

impl Desktop {
    pub(in crate::desktop) fn open_chat_info(
        &mut self,
        command: ChatAction,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pos = event.position();
        // Reopening a linked chat refreshes the project task receipts asynchronously.
        if !matches!(command, ChatAction::ReturnToSource(_)) {
            self.chat_info_previous = window.focused(cx).map(|handle| handle.downgrade());
        }
        self.work.info_anchor = if matches!(command, ChatAction::ReturnToSource(_)) {
            point(
                window.viewport_size().width - px(self.content_width(window)) + px(8.),
                px(52.),
            )
        } else if matches!(command, ChatAction::Info(_)) {
            point(
                window.viewport_size().width - px(self.content_width(window)) + px(8.),
                pos.y - px(12.),
            )
        } else {
            point(pos.x, pos.y + px(20.))
        };
        self.dispatch(chat(command), window, cx);
    }

    fn chat_relations(&self, thread: &Chat, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let mut seen = std::collections::HashSet::new();
        let senders = thread
            .messages
            .iter()
            .rev()
            .filter(|msg| msg.author == "agent")
            .filter_map(|msg| Some((msg.from.as_deref()?, None)));
        let sources = thread
            .decision_sources()
            .map(|(id, header)| (id, Some(header)))
            .chain(senders)
            .filter(|(id, _)| seen.insert(*id))
            .collect::<Vec<_>>();
        let mut section_body = col().min_w_0().flex_none().gap_1();
        if sources.is_empty() && thread.tasks.is_empty() && thread.related_workflows.is_empty() {
            return section_body.child(label("暂无来源会话", BODY, p.muted));
        }
        let (open, button) = self.disclosure(
            &thread.id,
            Disclosure::Relations,
            format!(
                "来源会话 {} · 助手任务 {} · 关联工作流 {}",
                sources.len(),
                thread.tasks.len(),
                thread.related_workflows.len()
            ),
            cx,
        );
        section_body = section_body.child(button);
        if !open {
            return section_body;
        }
        let mut details = col().min_w_0().flex_none().gap_1();
        let source_link = |item: Stateful<Div>, id: &str| {
            if self.model.busy().is_some() {
                return item.tab_stop(false).cursor_default().opacity(0.5);
            }
            let id = id.to_owned();
            item.on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch(chat(ChatAction::Source(id.clone())), window, cx);
            }))
        };
        let origins = transcript::Origins::new(thread);
        for (id, question) in sources {
            let (icon, title) = match question {
                Some(header) => (
                    "circle-help",
                    format!("待答 · {} · #{}", caption(&header, 32), compact_id(id)),
                ),
                None => ("messages-square", origins.assistant_title(id)),
            };
            let link = menu_option(action_row(format!("chat-source-{id}")), p)
                .gap_2()
                .child(glyph(icon, 15., p.accent))
                .child(label(title, BODY, p.accent).flex_1().min_w_0().truncate())
                .child(glyph("chevron-right", 14., p.muted));
            details = details.child(source_link(link, id));
        }
        if !thread.tasks.is_empty() {
            details = details.child(section("助手任务", p));
        }
        for task in &thread.tasks {
            // A waiting assistant can have a session before its first message.
            // Use the runtime's delegation receipt, never the queue task ID.
            let detail = assistant_task(task, p).when(p.experimental, |item| {
                item.border_l_4()
                    .border_color(p.accent_fill)
                    .pl_2()
                    .bg(p.panel)
            });
            let Some(id) = task["thread_id"].as_str() else {
                details = details.child(detail);
                continue;
            };
            let item = menu_option(action_row(format!("chat-assistant-{id}")), p)
                .gap_2()
                .child(div().flex_1().min_w_0().child(detail))
                .child(glyph("chevron-right", 14., p.accent))
                .tooltip(|w, c| Tooltip::new("只读查看助手会话").build(w, c));
            details = details.child(source_link(item, id));
        }
        if !thread.related_workflows.is_empty() {
            details = details.child(section("关联工作流", p));
        }
        let returning = self.model.conversation.returning_task.as_deref();
        let mut workflows = thread.related_workflows.iter().collect::<Vec<_>>();
        if let Some(task) = returning {
            workflows.sort_by_key(|update| update["task_id"] != task);
        }
        for update in workflows {
            if let Some(id) = update["task_id"].as_str() {
                let name = update["workflow"].as_str().unwrap_or("工作流");
                let phase = update["phase"].as_str().unwrap_or("未知");
                let state = orbita_app::engine::details::phase_name(phase);
                let short = compact_id(id);
                let item = menu_option(action_row(format!("chat-task-{id}")), p)
                    .when(returning == Some(id), |item| item.bg(p.selected))
                    .gap_2()
                    .child(
                        label(caption(name, 30), BODY, p.ink)
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(label(format!("{state} · #{short}"), CAPTION, p.muted))
                    .child(glyph("chevron-right", 14., p.muted));
                details = details.child(if self.model.busy().is_none() {
                    item.on_click(Desktop::on_click(cx, Action::OpenRun(id.into())))
                } else {
                    item.tab_stop(false).cursor_default().opacity(0.5)
                });
            }
        }
        section_body.child(enter(details, "chat-relation-details", Entrance::Row))
    }

    fn chat_usage(&self, thread: &Chat, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let usage = Usage(&thread.usage);
        let model = thread.reported_model.as_deref().unwrap_or("未报告");
        let level = thread.thinking.as_deref().unwrap_or("未报告");
        let (open, toggle) = self.disclosure(
            &thread.id,
            Disclosure::Usage,
            format!("Token  {}", usage.total()),
            cx,
        );
        let metrics = col()
            .gap_1()
            .flex_none()
            .child(
                section("模型与用量 · 最近一次运行", p).when(p.experimental, |s| {
                    s.text_size(rems(15. / BODY)).line_height(rems(21. / BODY))
                }),
            )
            .child(
                row()
                    .gap_2()
                    .child(label(model.to_owned(), BODY, p.ink).flex_1().min_w_0())
                    .child(label(format!("推理强度 · {level}"), CAPTION, p.muted)),
            )
            .child(toggle.child(label(
                format!("缓存命中率  {}", usage.cache_rate()),
                CAPTION,
                p.muted,
            )))
            .when(open, |v| {
                v.child(enter(
                    label(usage.details(), CAPTION, p.muted).pl_5().py_1(),
                    "usage-details",
                    Entrance::Row,
                ))
            });
        metrics.child(
            row()
                .gap_2()
                .child(label("上下文", CAPTION, p.muted))
                .when_some(usage.context_fraction(), |row, fraction| {
                    row.child(
                        div().flex_1().h(px(5.)).rounded_full().bg(p.line).child(
                            div()
                                .h_full()
                                .w(relative(fraction.min(1.)))
                                .rounded_full()
                                .bg(p.accent_fill)
                                .when(p.experimental, |bar| bar.bg(rgb(0x68f4ed))),
                        ),
                    )
                })
                .child(label(usage.context_summary(), CAPTION, p.muted)),
        )
    }

    pub(in crate::desktop) fn chat_info_overlay(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let layer = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .occlude()
            .child(
                div()
                    .id("dismiss-chat-info")
                    .absolute()
                    .inset_0()
                    .on_click(Desktop::on_click(cx, chat(ChatAction::Back))),
            );
        if let Some(source) = self.model.conversation.source.as_deref() {
            let has_message = self.model.talk.as_ref().is_some_and(|thread| {
                thread
                    .messages
                    .iter()
                    .any(|msg| msg.from.as_ref() == Some(&source.id))
            });
            let mut transcript = scroll(format!("source-session-{}", source.id)).gap_3();
            for (index, message) in source.messages.iter().enumerate() {
                transcript = transcript.child(self.chat_message(source, index, message, None, cx));
            }
            return layer.bg(p.scrim).child(
                sheet(p)
                    .w(px(CHAT_WIDTH))
                    .max_w_full()
                    .h_full()
                    .when(p.experimental, |panel| {
                        panel.bg(p.panel).child(
                            row()
                                .relative()
                                .flex_none()
                                .h(px(54.))
                                .px_4()
                                .child(team::blades(p))
                                .child(
                                    row()
                                        .relative()
                                        .gap_3()
                                        .px_4()
                                        .py_1()
                                        .child(ink::ticket(p.panel, p.ink))
                                        .child(team::type_mark("SOURCE", 31., p.ink))
                                        .child(
                                            label("只读", BODY, p.ok)
                                                .font_weight(FontWeight::BLACK),
                                        ),
                                ),
                        )
                    })
                    .child(
                        row()
                            .flex_none()
                            .px_5()
                            .pt_4()
                            .when(p.experimental, |header| header.py_2().bg(p.card))
                            .gap_2()
                            .child(
                                section(
                                    source.title.as_deref().map_or_else(
                                        || "来源会话 · 只读".to_owned(),
                                        |title| format!("{} · 只读", caption(title, 44)),
                                    ),
                                    p,
                                )
                                .min_w_0()
                                .truncate(),
                            )
                            .child(
                                label(source.id.clone(), CAPTION, p.muted)
                                    .flex_1()
                                    .min_w_0(),
                            )
                            .child(self.work_button(
                                "source-return",
                                if has_message {
                                    "返回原消息"
                                } else {
                                    "返回原会话"
                                },
                                false,
                                chat(ChatAction::Back),
                                cx,
                            )),
                    )
                    .child(transcript),
            );
        }
        let empty = Chat::default();
        let thread = self.model.talk.as_ref().unwrap_or(&empty);
        let (done, total) = thread.plan_progress().unwrap_or_default();
        let (open, toggle) = self.disclosure(
            &thread.id,
            Disclosure::Tasks,
            format!("任务  {done} / {total}"),
            cx,
        );
        let session_id = thread.id.clone();
        let mut info = scroll("chat-status")
            .flex_auto()
            .gap_2()
            .p_3()
            .child(
                row()
                    .gap_2()
                    .flex_none()
                    .when(!p.experimental, |r| {
                        r.child(glyph("messages-square", 16., p.accent))
                            .child(section("会话关系", p))
                    })
                    .when(p.experimental, |r| {
                        r.child(work_ticket("会话关系", 15., p.ink, p))
                    })
                    .child(
                        label(thread.id.clone(), CAPTION, p.muted)
                            .id("chat-session-id")
                            .tooltip(move |w, c| Tooltip::new(session_id.clone()).build(w, c))
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(
                        icon_button("close-chat-info", "x", p)
                            .aria_label("关闭会话详情")
                            .on_click(Desktop::on_click(cx, chat(ChatAction::Back))),
                    ),
            )
            .child(self.chat_relations(thread, cx))
            .child(separator(p))
            .child(toggle)
            .when(open, |view| {
                let tasks = if total == 0 {
                    label("暂无任务", BODY, p.muted).pl_5()
                } else {
                    self.todo_actions(cx)
                };
                view.child(enter(tasks.flex_none(), "chat-task-details", Entrance::Row))
            })
            .child(separator(p));
        if self.model.talk.is_some() {
            info = info.child(self.chat_usage(thread, cx));
        } else {
            info = info
                .child(section("模型与用量", p))
                .child(label(self.chat_model(), BODY, p.ink))
                .child(label("尚无运行记录", CAPTION, p.muted));
        }
        let team = self.saved_team().map_or_else(
            || "会话团队".to_owned(),
            |(_, roles)| format!("团队 · {} 人", roles.len()),
        );
        info = info.child(separator(p)).child(
            row()
                .flex_none()
                .flex_wrap()
                .gap_1()
                .child(self.chat_shortcut("chat-team", team, chat(ChatAction::Team), cx))
                .child(
                    self.chat_shortcut(
                        "suggestions",
                        if self.model.conversation.suggest {
                            "追问 · 开"
                        } else {
                            "追问 · 关"
                        },
                        chat(ChatAction::Suggestions),
                        cx,
                    )
                    .aria_selected(self.model.conversation.suggest),
                )
                .child(self.chat_shortcut("chat-template", "创建模板", chat(ChatAction::Build), cx))
                .child(self.chat_shortcut(
                    "chat-draft",
                    "起草工作流",
                    chat(ChatAction::BuildStudio),
                    cx,
                ))
                .when(self.model.talk.is_some(), |r| {
                    r.child(self.chat_shortcut(
                        "chat-handoff",
                        "交给工作流",
                        Action::Prepare(true),
                        cx,
                    ))
                }),
        );
        if p.experimental
            && let Some(saved) = thread.team.as_ref()
            && let Some((name, roles)) = self.saved_team()
        {
            let current = self.model.recipients_current();
            info = info.child(
                row()
                    .flex_none()
                    .child(work_ticket(name.to_owned(), 15., p.ink, p)),
            );
            for role in roles {
                let Some(id) = role["id"].as_str() else {
                    continue;
                };
                let face = self.model.library.team_face(&thread.id, saved, id);
                let addressed = current
                    && self
                        .model
                        .conversation
                        .recipients
                        .ids
                        .iter()
                        .any(|r| r == id);
                let title = team::member_name(id, role["name"].as_str());
                info = info.child(
                    row().flex_none().gap_2().child(avatar(face, 38.)).child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                row()
                                    .gap_1()
                                    .child(section(title, p).flex_1().min_w_0())
                                    .when(addressed, |s| {
                                        s.child(
                                            label("点名", CAPTION, p.panel)
                                                .bg(p.ok)
                                                .px_1()
                                                .flex_none(),
                                        )
                                    })
                                    .child(
                                        label(team::recipient_access(role), CAPTION, p.ok)
                                            .flex_none(),
                                    ),
                            )
                            .child(label(self.recipient_model(role), CAPTION, p.muted)),
                    ),
                );
            }
        }
        layer.child(
            anchored()
                .position(self.work.info_anchor)
                .snap_to_window_with_margin(px(10.))
                .child(enter(
                    named_sheet(p, "chat-info-frame")
                        .w(px(396.))
                        .max_h(px(490.))
                        .when(p.experimental, |panel| {
                            let mut header = row()
                                .relative()
                                .flex_none()
                                .h(px(78.))
                                .overflow_hidden()
                                .px_3()
                                .gap_2()
                                .child(team::blades(p));
                            let mut title = "会话详情".to_owned();
                            if let Some(saved) = thread.team.as_ref()
                                && let Some((name, roles)) = self.saved_team()
                            {
                                title = format!("{name} · {} 人", roles.len());
                                let recipients = &self.model.conversation.recipients.ids;
                                let direct =
                                    self.model.recipients_current() && !recipients.is_empty();
                                let faces = roles
                                    .iter()
                                    .filter_map(|r| r["id"].as_str())
                                    .filter(|id| !direct || recipients.iter().any(|r| r == id))
                                    .map(|id| self.model.library.team_face(&thread.id, saved, id));
                                if let Some(face) = faces
                                    .clone()
                                    .find(|face| crate::avatars::CAST.contains(face))
                                    .or_else(|| faces.into_iter().next())
                                {
                                    header = header.child(team::member_portrait(face, 74.));
                                }
                            }
                            panel.bg(p.panel).child(
                                header.child(
                                    row()
                                        .relative()
                                        .flex_1()
                                        .min_w_0()
                                        .px_3()
                                        .py_2()
                                        .gap_2()
                                        .child(team::cut_panel(p.panel, p.ink, 10.))
                                        .child(team::type_mark("INFO", 32., p.ok))
                                        .child(
                                            label(title, 16., p.ink)
                                                .font_weight(FontWeight::BLACK)
                                                .flex_1()
                                                .min_w_0()
                                                .truncate(),
                                        ),
                                ),
                            )
                        })
                        .child(info),
                    "chat-info-sheet",
                    Entrance::Popover,
                )),
        )
    }
}
