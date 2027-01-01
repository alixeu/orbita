use super::*;
use crate::desktop::live::{caption, compact_id};
use gpui_component::input::{Textarea, TextareaState};
use orbita_app::chat::TurnWork;
use serde_json::Value;
use std::collections::HashMap;
use std::ops::Range;

fn invitation_policy(msg: &Message, names: &[String]) -> Option<String> {
    if names.len() < 2 {
        return None;
    }
    let writers = msg.shared_workspace_writers.as_ref()?;
    let capacity = msg.invitation_capacity?;
    let exclusive = msg
        .recipients
        .iter()
        .zip(names)
        .filter_map(|(id, name)| writers.contains(id).then_some(name.as_str()))
        .collect::<Vec<_>>();
    let mut policy = Vec::new();
    if exclusive.len() < names.len() {
        let parallel = capacity.min(names.len() - exclusive.len());
        policy.push(if parallel == 1 {
            "只读成员依次执行".to_owned()
        } else {
            format!("连续只读成员最多 {parallel} 人并行")
        });
    }
    if !exclusive.is_empty() {
        policy.push(format!("可写共享目录，单独执行 · {}", exclusive.join("、")));
    }
    Some(policy.join("；"))
}

fn excerpt(editor: &TextareaState, original: &str) -> Option<Range<usize>> {
    // GPUI and str::get both use UTF-8 bytes. Never apply offsets to a
    // different string if the editor normalized the original on load.
    if editor.text() != original || editor.selections().len() != 1 {
        return None;
    }
    let range = editor.selected_range();
    original
        .get(range.clone())
        .filter(|s| !s.trim().is_empty())
        .map(|_| range)
}

// Preserve byte positions in the original reply, including line endings.
// An ASCII period inside a token may belong to a decimal, path or URL.
fn sentences(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        let (start, mut ch) = chars.find(|(_, c)| !c.is_whitespace())?;
        let mut end = start + ch.len_utf8();
        while let Some(&(offset, next)) = chars.peek() {
            let closing = |c| matches!(c, '”' | '’' | '」' | '』' | '）' | ')' | ']' | '"' | '\'');
            let terminal = match ch {
                '。' | '！' | '？' | '…' => true,
                '.' => next.is_whitespace() || closing(next),
                '!' | '?' => next.is_whitespace() || closing(next) || !next.is_ascii(),
                _ => false,
            };
            if terminal {
                while let Some((pos, c)) = chars.next_if(|&(_, c)| {
                    closing(c) || matches!(c, '。' | '！' | '？' | '…' | '!' | '?')
                }) {
                    end = pos + c.len_utf8();
                }
                break;
            }
            if matches!(next, '\n' | '\r') {
                break;
            }
            chars.next();
            ch = next;
            if !ch.is_whitespace() {
                end = offset + ch.len_utf8();
            }
        }
        Some(start..end)
    })
}

pub(super) fn author_icon(icon: &str, tint: Hsla, background: Hsla) -> Div {
    row()
        .flex_none()
        .justify_center()
        .size(px(26.))
        .rounded_full()
        .bg(background)
        .child(glyph(icon, 15., tint))
}

pub(super) struct Origins<'a> {
    assistants: HashMap<&'a str, &'a Value>,
    workflows: HashMap<&'a str, &'a Value>,
}

impl<'a> Origins<'a> {
    pub(super) fn new(thread: &'a Chat) -> Self {
        fn by_id<'a>(rows: &'a [Value], key: &str) -> HashMap<&'a str, &'a Value> {
            let mut index = HashMap::with_capacity(rows.len());
            for row in rows {
                if let Some(id) = row[key].as_str() {
                    index.entry(id).or_insert(row);
                }
            }
            index
        }
        Self {
            assistants: by_id(&thread.tasks, "thread_id"),
            workflows: by_id(&thread.related_workflows, "task_id"),
        }
    }

    pub(super) fn assistant_title(&self, id: &str) -> String {
        let task = self.assistants.get(id);
        let title = task
            .and_then(|task| {
                task["title"]
                    .as_str()
                    .or_else(|| task["role_name"].as_str())
            })
            .unwrap_or("助手");
        format!("{} · #{}", caption(title, 36), compact_id(id))
    }

    fn quote<'b>(
        &self,
        thread: &Chat,
        index: usize,
        msg: &'b Message,
    ) -> Option<(String, &'b str)> {
        let (message, body) = orbita::workflow::chat::workflow_reply_quote(
            &thread.id,
            msg.workflow.is_some(),
            &msg.text,
        )?;
        let reply = thread.messages[..index]
            .iter()
            .find(|m| m.answer_id() == Some(message) && m.text.contains(body))?;
        let sender = if let Some(name) = reply
            .task
            .as_ref()
            .and_then(|task| task.role_name.as_deref())
        {
            caption(name, 26)
        } else if let Some(id) = reply.from.as_deref() {
            self.assistant_title(id)
        } else {
            "助手".to_owned()
        };
        Some((
            format!("引用 {sender} 的回复 · #{}", compact_id(message)),
            body,
        ))
    }

    // Only structured host receipts identify a sender. Display text may itself
    // contain JSON, a task ID, or a quoted message from an unrelated project.
    fn origin(&self, thread: &Chat, msg: &Message) -> Option<(String, Action)> {
        match msg.author.as_str() {
            "agent" => {
                let id = msg.from.as_ref()?;
                let title = if let Some(task) = msg.task.as_ref().filter(|t| t.direct) {
                    let name = task
                        .role_name
                        .as_deref()
                        .or(task.role.as_deref())
                        .unwrap_or("助手");
                    let state = match task.status.as_deref() {
                        Some("completed") => "点名回复",
                        Some("cancelled") => "已取消",
                        Some("failed") => "回复失败",
                        _ => "点名记录",
                    };
                    format!("{name} · {state}")
                } else {
                    self.assistant_title(id)
                };
                Some((title, chat(ChatAction::Source(id.clone()))))
            }
            "workflow" => {
                let receipt = msg.task.as_ref()?;
                if receipt.source_thread.as_deref()? != thread.id {
                    return None;
                }
                let id = &receipt.task_id;
                let link = self.workflows.get(id.as_str())?;
                let name = link["workflow"].as_str().unwrap_or("工作流");
                Some((
                    format!("{} · #{}", caption(name, 36), compact_id(id)),
                    Action::OpenRun(id.clone()),
                ))
            }
            _ => None,
        }
    }
}

impl Desktop {
    pub(super) fn disclosure(
        &self,
        thread: &str,
        part: Disclosure,
        title: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> (bool, Stateful<Div>) {
        let p = self.palette;
        let key = (thread.to_owned(), part);
        let open = self.model.conversation.expanded.contains(&key);
        let title = if open && matches!(part, Disclosure::Incoming(_)) {
            SharedString::from("收起消息")
        } else {
            title.into()
        };
        let button = menu_option(action_row(format!("chat-{thread}-{part:?}")), p)
            .aria_expanded(open)
            .aria_label(title.clone())
            .gap_1()
            .px_1()
            .when(open, |item| item.bg(p.selected))
            .child(glyph(
                if open {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                14.,
                if open { p.accent } else { p.muted },
            ))
            .child(
                label(title, BODY, if open { p.ink } else { p.muted })
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let expanded = &mut this.model.conversation.expanded;
                if !expanded.remove(&key) {
                    expanded.insert(key.clone());
                }
                cx.notify();
            }));
        (open, button)
    }

    fn work_receipt(&self, id: &str, i: usize, work: &TurnWork, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let verb = if work.continued {
            "继续工作了"
        } else {
            "工作了"
        };
        let mut summary = format!("{verb} {:.1} 秒", work.elapsed_ms as f64 / 1000.);
        if !work.tools.is_empty() {
            summary.push_str(&format!(" · {} 次工具调用", work.tools.len()));
        }
        let (open, toggle) = self.disclosure(id, Disclosure::Work(i), summary, cx);
        let block = col().min_w_0().flex_none().child(toggle);
        if !open {
            return block;
        }
        let mut detail = col()
            .flex_none()
            .gap_1()
            .ml_2()
            .pl_3()
            .border_l_1()
            .border_color(p.accent.opacity(0.35));
        if !work.progress.is_empty() {
            detail = detail.child(label(work.progress.clone(), BODY, p.muted).flex_none());
        }
        for (j, tool) in work.tools.iter().enumerate() {
            let color = match tool.status.as_deref() {
                Some("error") => p.danger,
                Some("ok") => p.ok,
                _ => p.muted,
            };
            let (expanded, toggle) = self.disclosure(id, Disclosure::Tool(i, j), tool.action(), cx);
            let receipt = if tool.accepted {
                "已收到宿主回执"
            } else {
                "无宿主回执"
            };
            let mut row = col()
                .flex_none()
                .when(tool.nested, |item| item.pl_4())
                .child(toggle.child(label(tool.outcome(), CAPTION, color)));
            if expanded {
                let scope = if tool.nested {
                    "嵌套调用"
                } else {
                    "直接调用"
                };
                row = row.child(enter(
                    label(
                        format!("{} · {scope} · {receipt}", tool.name),
                        CAPTION,
                        p.muted,
                    )
                    .pl_5()
                    .py_1(),
                    format!("tool-detail-{id}-{i}-{j}"),
                    Entrance::Row,
                ));
                if let Some(bytes) = tool.output_bytes {
                    row = row.child(label(format!("返回文本 {bytes} B"), CAPTION, p.muted).pl_5());
                }
                for item in &tool.plan {
                    let Some(step) = item["step"].as_str() else {
                        continue;
                    };
                    let (status, tint) = match item["status"].as_str() {
                        Some("completed") => ("已完成", p.ok),
                        Some("in_progress") => ("进行中", p.accent),
                        _ => ("待办", p.muted),
                    };
                    row = row.child(
                        label(format!("{status} · {step}"), BODY, tint)
                            .pl_5()
                            .flex_none(),
                    );
                }
            }
            detail = detail.child(row);
        }
        if let Some(model) = &work.model {
            let level = work.thinking.as_deref().unwrap_or("未知");
            detail = detail.child(label(
                format!("{model} · 推理强度 {level}"),
                CAPTION,
                p.muted,
            ));
        }
        block.child(enter(
            detail.child(label(Usage(&work.usage).summary(), CAPTION, p.muted).flex_none()),
            format!("work-detail-{id}-{i}"),
            Entrance::Row,
        ))
    }

    // Keep exactly one scroll child per message so source links can reveal
    // the original row regardless of how many receipts are expanded.
    pub(super) fn answer_actions(
        &self,
        thread: &str,
        i: usize,
        message: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let (open, picker) = self.disclosure(thread, Disclosure::Excerpt(i), "选取原文", cx);
        let editor = open.then(|| {
            window.use_keyed_state(
                SharedString::from(format!("excerpt-{thread}-{message}")),
                cx,
                |w, cx: &mut Context<TextareaState>| {
                    TextareaState::new(w, cx)
                        .soft_wrap(true)
                        .auto_grow(3, 8)
                        .default_value(text.to_owned())
                },
            )
        });
        let selection = editor
            .as_ref()
            .and_then(|state| excerpt(state.read(cx), text));
        let button = |workflow: bool, title: &'static str| {
            let thread = thread.to_owned();
            let message = message.to_owned();
            let editor = editor.clone();
            let selection = selection.clone();
            let enabled = self.model.busy().is_none() && (!open || selection.is_some());
            button_enabled(
                format!("quote-{message}-{workflow}"),
                title,
                p,
                false,
                enabled,
            )
            .when(enabled, |b| {
                b.on_click(cx.listener(move |this, _, w, cx| {
                    let range = if let Some(editor) = &editor {
                        let current = this
                            .model
                            .talk
                            .as_ref()
                            .filter(|t| t.id == thread)
                            .and_then(|t| {
                                t.messages
                                    .iter()
                                    .find(|m| m.answer_id() == Some(message.as_str()))
                            })
                            .and_then(|m| excerpt(editor.read(cx), &m.text));
                        if current.is_none() || current != selection {
                            this.error(
                                anyhow::anyhow!("选段已更改，请重新确认选中的文字。"),
                                w,
                                cx,
                            );
                            return;
                        }
                        current
                    } else {
                        None
                    };
                    this.dispatch(
                        chat(ChatAction::Quote {
                            thread: thread.clone(),
                            message: message.clone(),
                            range,
                            workflow,
                        }),
                        w,
                        cx,
                    );
                }))
            })
        };
        col()
            .gap_1()
            .min_w_0()
            .when_some(editor.as_ref(), |body, state| {
                let hint = match selection.as_ref() {
                    Some(range) => {
                        let selected = &text[range.clone()];
                        format!(
                            "已选 {} 字 · {}",
                            selected.chars().count(),
                            caption(selected.trim(), 58)
                        )
                    }
                    None => "拖选原文或点击「选首句」，确认选段后再引用。".to_owned(),
                };
                body.child(
                    label(
                        hint,
                        CAPTION,
                        if selection.is_some() {
                            p.accent
                        } else {
                            p.muted
                        },
                    )
                    .w_full()
                    .truncate(),
                )
                .child(Textarea::new(state).readonly(true).w_full().min_w_0())
            })
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(picker.w(rems(100. / BODY)))
                    .when_some(editor.as_ref(), |bar, state| {
                        let select = |title: &'static str, range: Option<Range<usize>>| {
                            let state = state.clone();
                            let enabled = range.is_some() && state.read(cx).text() == text;
                            button_enabled(
                                format!("sentence-{message}-{title}"),
                                title,
                                p,
                                false,
                                enabled,
                            )
                            .px_2()
                            .when_some(
                                range.filter(|_| enabled),
                                |b, range| {
                                    b.on_click(cx.listener(move |_, _, _, cx| {
                                        state.update(cx, |field, cx| {
                                            field.set_selected_range(range.clone(), cx)
                                        });
                                    }))
                                },
                            )
                        };
                        let mut parts = sentences(text);
                        let Some(selected) = &selection else {
                            return bar.child(select("选首句", parts.next()));
                        };
                        let mut previous = None;
                        let mut next = None;
                        for part in parts {
                            if part.end <= selected.start {
                                previous = Some(part);
                            } else if part.start >= selected.end {
                                next = Some(part);
                                break;
                            }
                        }
                        bar.child(select("上一句", previous))
                            .child(select("下一句", next))
                    })
                    .child(button(
                        false,
                        if open {
                            "选段加入草稿"
                        } else {
                            "引用到草稿"
                        },
                    ))
                    .child(button(
                        true,
                        if open {
                            "选段交给工作流"
                        } else {
                            "交给工作流"
                        },
                    )),
            )
    }

    pub(super) fn chat_message(
        &self,
        thread: &Chat,
        i: usize,
        msg: &Message,
        origins: Option<&Origins<'_>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let text = msg.display_text();
        let direct = msg.task.as_ref().is_some_and(|task| task.direct);
        let copy = icon_button(format!("copy-message-{}-{i}", thread.id), "copy", p)
            .aria_label("复制消息")
            .tooltip(|w, c| Tooltip::new("复制消息").build(w, c))
            .on_click(cx.listener({
                let text = text.clone();
                move |_, _, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
            }));
        let mut body = col().w_full().min_w_0().flex_none().gap_1();
        if let Some(work) = thread.work.get(&i) {
            body = body.child(self.work_receipt(&thread.id, i, work, cx));
        }
        let receipt = if msg.author == "agent"
            && let Some(task) = &msg.task
            && task.status.as_deref() == Some("completed")
            && task.source_thread.as_deref() == Some(thread.id.as_str())
            && task.thread_id.is_some()
            && task.thread_id == msg.from
            && let Some(run) = task.result["run_id"].as_str()
        {
            Some(format!(
                "宿主已收到助手结果 · 轮次 #{} · 任务 #{}",
                compact_id(run),
                compact_id(&task.task_id)
            ))
        } else {
            None
        };
        if let Some((title, action)) = origins.and_then(|links| links.origin(thread, msg)) {
            // Returning directly from a finished run can leave the chat mounted
            // with its earlier queue snapshot. Keep copying the original text.
            let text = if let Action::OpenRun(id) = &action {
                let phase = orbita_app::engine::details::phase_name;
                let current = self
                    .model
                    .run
                    .as_ref()
                    .filter(|run| {
                        run.terminal
                            && run.id == *id
                            && run.context.source_thread.as_deref() == Some(thread.id.as_str())
                    })
                    .map(|run| run.phase.as_str())
                    .or_else(|| origins?.workflows.get(id.as_str())?["phase"].as_str());
                let mut summary = match current {
                    Some(value) => format!("当前 · {}", phase(value)),
                    None => "当前状态待核实".to_owned(),
                };
                if let Ok(receipt) = serde_json::from_str::<Value>(&msg.text) {
                    if let Some(value) = receipt["phase"].as_str() {
                        summary.push_str(&format!("    当时 · {}", phase(value)));
                    }
                    for detail in ["reason", "recovery_error"] {
                        if let Some(value) = receipt[detail].as_str() {
                            summary.push_str(&format!("\n当时记录 · {value}"));
                        }
                    }
                }
                summary
            } else {
                text
            };
            let (open, preview) =
                self.disclosure(&thread.id, Disclosure::Incoming(i), caption(&text, 128), cx);
            let link = menu_option(action_row(format!("origin-{i}")), p)
                .w_auto()
                .flex_1()
                .gap_2()
                .child(glyph(
                    if msg.author == "workflow" {
                        "workflow"
                    } else {
                        "messages-square"
                    },
                    15.,
                    p.accent,
                ))
                .child(label(title, BODY, p.accent).min_w_0().truncate())
                .child(glyph("chevron-right", 14., p.accent))
                .when_some(receipt, |link, detail| {
                    link.tooltip(move |w, c| Tooltip::new(detail.clone()).build(w, c))
                });
            let link = if self.model.busy().is_none() {
                link.on_click(cx.listener(move |this, _, window, cx| {
                    if matches!(action, Action::Conversation(_)) {
                        this.chat_info_previous =
                            window.focused(cx).map(|handle| handle.downgrade());
                    }
                    this.dispatch(action.clone(), window, cx)
                }))
            } else {
                link.tab_stop(false).cursor_default().opacity(0.5)
            };
            return body
                .bg(p.card)
                .rounded(px(12.))
                .border_1()
                .border_color(p.line)
                .p_2()
                .child(row().child(link).child(copy))
                .when(!direct, |block| block.child(preview))
                .when(open || direct, |block| {
                    block.child(enter(
                        transcript_text(text, p).px_2().pb_2(),
                        ("incoming-message", i),
                        Entrance::Row,
                    ))
                });
        }
        let user = msg.author == "user";
        let (author, icon) = match msg.author.as_str() {
            "user" if msg.request_id.is_some() => ("问题答复", "user-round"),
            "user" if msg.workflow.is_some() => ("工作流简报", "workflow"),
            "user" => ("我", "user-round"),
            "workflow" => ("工作流", "workflow"),
            "assistant" => ("助手回复", "bot"),
            "agent" => ("收到消息", "messages-square"),
            "task" => ("委派任务", "messages-square"),
            "interrupted" => ("助手 · 已停止回复", "bot"),
            other => (other, "message-circle"),
        };
        let color = match msg.author.as_str() {
            "user" => p.accent,
            "interrupted" => p.warn,
            _ => p.ink,
        };
        let heading = row()
            .gap_2()
            .when(user, |h| h.child(glyph(icon, 15., color)))
            .when(!user, |h| {
                h.child(author_icon(
                    icon,
                    if msg.author == "interrupted" {
                        p.warn
                    } else {
                        p.accent
                    },
                    p.soft,
                ))
            })
            .child(label(author.to_owned(), BODY, color).font_weight(FontWeight::SEMIBOLD))
            .when_some(msg.from.as_deref(), |row, id| {
                row.child(label(format!("#{}", compact_id(id)), CAPTION, p.muted))
            })
            .when_some(
                msg.run_id.as_deref().filter(|_| origins.is_none()),
                |row, run| {
                    row.child(label(
                        format!("轮次 #{}", compact_id(run)),
                        CAPTION,
                        p.muted,
                    ))
                },
            )
            .child(div().flex_1())
            .child(copy);
        if user {
            let quote = origins.and_then(|links| links.quote(thread, i, msg));
            let text = quote.as_ref().map_or(text, |(_, body)| (*body).to_owned());
            return body.items_end().child(
                col()
                    .max_w(relative(0.86))
                    .min_w_0()
                    .flex_none()
                    .rounded(px(16.))
                    .rounded_tr(px(5.))
                    .bg(p.soft)
                    .px_4()
                    .py_2()
                    .child(heading)
                    .when_some(quote, |b, (source, _)| {
                        b.child(label(source, CAPTION, p.muted).min_w_0().truncate())
                    })
                    .when(!msg.recipients.is_empty(), |b| {
                        let names = if msg.recipient_names.len() == msg.recipients.len() {
                            &msg.recipient_names
                        } else {
                            &msg.recipients
                        };
                        let bubble = b.child(label(
                            format!("点名 · {}", names.join("、")),
                            CAPTION,
                            p.accent,
                        ));
                        bubble.when_some(invitation_policy(msg, names), |b, policy| {
                            b.child(label(policy, CAPTION, p.muted))
                        })
                    })
                    .child(transcript_text(text, p)),
            );
        }
        body.child(heading).child(transcript_text(text, p))
    }
}
