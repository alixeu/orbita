use super::{review::Scope, *};
use orbita::pi::sessions::display_text;
use orbita_app::engine::Event;

fn role_pass(p: Palette, face: usize, name: String, id: String) -> Div {
    let bust = crate::avatars::cast_bust(face);
    let width = if bust.is_some() { 225. } else { 100. };
    let height = if bust.is_some() { 194. } else { 116. };
    let art = div()
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(height))
        .child(ink::print(move |win, o, w, h| {
            ink::polygon(
                win,
                o,
                p.ink,
                &[(0., 0.), (w, 0.), (w, h), (w * 0.25, h), (w * 0.4, h * 0.4)],
            );
            ink::polygon(win, o, p.accent_fill, &[(0., h), (w, h * 0.12), (w, h)]);
            ink::screen(win, o + point(px(w), px(h)), -w * 0.76, -h * 0.67, p.panel);
        }));
    let art = if let Some(bust) = bust {
        art.child(
            img(bust)
                .absolute()
                .top(px(-5.))
                .right(px(-12.))
                .size(px(251.)),
        )
    } else {
        art.child(
            div()
                .absolute()
                .top(px(21.))
                .right(px(14.))
                .bg(p.ink)
                .p_1()
                .child(avatar(face, 64.)),
        )
    };
    row()
        .relative()
        .overflow_hidden()
        .bg(p.panel)
        .flex_none()
        .min_w_0()
        .child(
            col()
                .min_w_0()
                .flex_1()
                .gap_2()
                .pl_3()
                .py_3()
                .child(
                    label("ROLE", 16., p.ok)
                        .italic()
                        .font_weight(FontWeight::BLACK),
                )
                .child(
                    label(name, 32., p.ink)
                        .line_height(rems(2.7))
                        .font_weight(FontWeight::BLACK)
                        .italic(),
                )
                .child(
                    row().child(
                        row()
                            .relative()
                            .min_w_0()
                            .px_3()
                            .py_1()
                            .child(ink::ticket(p.ok, p.ink))
                            .child(
                                label(format!("@{id}"), BODY, p.panel)
                                    .min_w_0()
                                    .font_weight(FontWeight::BOLD),
                            ),
                    ),
                ),
        )
        .child(art)
        .child(ink::rule())
}

fn event_date(event: &Event) -> String {
    chrono::DateTime::from_timestamp(event.at, 0)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| event.at.to_string())
}

fn stamp(event: &Event) -> String {
    let date = event_date(event);
    let version = event
        .version
        .map(|n| format!(" · V{n}"))
        .unwrap_or_default();
    format!("{date} · 修订 {}{version} · {}", event.revision, event.kind)
}

fn event_entry(
    p: Palette,
    event: &Event,
    metadata: String,
    projection: Option<&String>,
    actions: Option<Div>,
) -> Div {
    let mut content = if p.experimental {
        timeline_entry(p, format!("#{}", event.id), event.title.clone(), metadata)
    } else {
        group().child(heading(p, event.title.clone())).child(label(
            format!("事件 {} · {metadata}", event.id),
            CAPTION,
            p.muted,
        ))
    }
    .children(actions);
    let detail = projection.unwrap_or(&event.detail);
    if !detail.is_empty() {
        content = content.child(prose(p, detail.clone()));
    }
    if !event.evidence.is_empty() {
        content = content
            .child(
                label("执行依据", CAPTION, p.muted)
                    .font_weight(FontWeight::SEMIBOLD)
                    .mt(px(4.)),
            )
            .child(prose(p, event.evidence.clone()));
    }
    content
}

fn is_decision(kind: &str) -> bool {
    kind.starts_with("decision_")
        || matches!(
            kind,
            "review_rejected" | "candidate_approved" | "brainstorm_review"
        )
}

impl Desktop {
    pub(in crate::desktop) fn incoming_bubble(
        &self,
        incoming: &orbita_app::engine::details::Incoming,
        expanded: bool,
        child: Option<(&str, i64)>,
        cx: &Context<Self>,
    ) -> Div {
        let p = self.palette;
        let mut entry = group();
        let action = |expand| match child {
            Some((key, anchor)) => Detail::ChildReceipt {
                key: key.to_owned(),
                anchor,
                receipt: incoming.receipt,
                expand,
            },
            None if expand => Detail::ExpandReceipt(incoming.receipt),
            None => Detail::Source(incoming.receipt),
        };
        let id = incoming.receipt;

        let mut bubble = row().gap_2().items_center().flex_wrap().flex_none();
        if let Some(sender) = &incoming.sender {
            bubble = bubble.child(
                command(
                    p,
                    &format!("source-receipt-{id}"),
                    &format!("来自 {sender}"),
                    false,
                    Action::DetailsCommand(action(false)),
                    cx,
                )
                .aria_description(format!("打开来源会话 · 回执 {id}"))
                .max_w_full()
                .truncate()
                .text_ellipsis_middle()
                .tooltip(thread_tooltip(sender.clone())),
            );
        } else {
            bubble = bubble.child(label("来源会话不可用", 12., p.muted));
        }
        let toggle = match (incoming.projection.is_some(), expanded) {
            (true, true) => "收起原文",
            (true, false) => "查看原文",
            (false, true) => "收起消息",
            (false, false) => "查看消息",
        };
        bubble = bubble.child(
            command(
                p,
                &format!("expand-receipt-{id}"),
                toggle,
                false,
                Action::DetailsCommand(action(true)),
                cx,
            )
            .aria_expanded(expanded)
            .aria_description(format!("回执 {id}")),
        );
        entry = entry.child(bubble.child(label(format!("回执 {id}"), CAPTION, p.muted)));
        if expanded {
            entry.child(motion::enter(
                prose(p, incoming.body.clone()),
                SharedString::from(format!("receipt-body-{id}")),
                motion::Entrance::Row,
            ))
        } else if let Some(text) = &incoming.projection {
            entry.child(prose(p, text.clone()))
        } else {
            let summary = incoming
                .body
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let mut preview = summary
                .chars()
                .take(if child.is_some() { 16 } else { 48 })
                .collect::<String>();
            if preview.len() < summary.len() {
                preview.push('…');
            }
            entry.child(label(preview, BODY, p.muted))
        }
    }

    pub(in crate::desktop) fn source_panel(
        &self,
        page: &crate::model::details::SourcePage,
        cx: &Context<Self>,
    ) -> Div {
        let m = &self.model;
        let p = self.palette;
        let history = &page.history;
        let numbers = m
            .run
            .as_ref()
            .map(crate::desktop::live::hook_numbers)
            .unwrap_or_default();
        let metadata = |event: &Event| {
            let date = event_date(event);
            match numbers.get(&(event.revision, event.id)) {
                Some(number) => format!("{number} · {date}"),
                None => date,
            }
        };
        let anchor = history.events.iter().position(|e| e.id == history.anchor);
        let header = toolbar(
            p,
            &format!("会话编号 · {}", history.session),
            Action::DetailsCommand(Detail::ReturnSource),
            cx,
        )
        .when_some(anchor, |bar, index| {
            let scroll = page.scroll.clone();
            bar.child(
                button("locate-message", "定位原消息", p, false)
                    .aria_description(format!("事件 {}", history.anchor))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        scroll.scroll_to_top_of_item(index);
                        cx.notify();
                    })),
            )
        });
        let root = operations_stage(p, "LOG", true).child(header);
        let mut body = scroll(format!(
            "source-{}-{}",
            history.anchor, page.history.session
        ))
        .track_scroll(&page.scroll);
        for event in &history.events {
            let mut entry = group().when(p.experimental, |s| {
                s.max_w(px(840.))
                    .bg(p.panel)
                    .border_t_2()
                    .border_color(p.ink)
                    .px_3()
                    .py_2()
            });
            if event.id == history.anchor {
                entry = entry
                    .border_l_2()
                    .border_color(p.accent)
                    .when(p.experimental, |s| {
                        s.border_l_4().border_color(p.accent_fill)
                    })
                    .pl(px(12.))
                    .child(label("定位到的消息", CAPTION, p.accent));
            }
            let expanded = page.expanded.contains(&event.id);
            let projection = history.sent_projections.get(&event.id);
            if let Some(trigger) = history.hooks.get(&event.id) {
                let action = if expanded { "收起" } else { "查看" };
                let number = numbers
                    .get(&(trigger.revision, trigger.id))
                    .map_or("", String::as_str);
                let subject = if projection.is_some() {
                    "原文和 Hook"
                } else {
                    "Hook 触发记录"
                };
                entry = entry.child(
                    row().child(
                        command(
                            p,
                            &format!("source-hook-{}", event.id),
                            &format!("{action} {subject} {number}"),
                            false,
                            Action::DetailsCommand(Detail::ExpandReceipt(event.id)),
                            cx,
                        )
                        .aria_expanded(expanded)
                        .aria_description(format!("事件 {}", event.id)),
                    ),
                );
                if expanded {
                    entry = entry
                        .child(event_entry(p, trigger, metadata(trigger), None, None))
                        .child(label("历史回执 · 此处无法打开当前规则", 12., p.muted));
                }
            } else if matches!(
                event.kind.as_str(),
                "workflow_hook_result" | "workflow_hook_feedback" | "workflow_suggestion"
            ) {
                entry = entry.child(label("Hook 来源不可用 · 已保留历史回执", 12., p.muted));
            }
            for incoming in history.incoming.iter().filter(|m| m.delivery == event.id) {
                entry = entry.child(self.incoming_bubble(
                    incoming,
                    page.expanded.contains(&incoming.receipt),
                    None,
                    cx,
                ));
            }
            entry = entry.child(event_entry(
                p,
                event,
                metadata(event),
                projection.filter(|_| !expanded),
                None,
            ));
            if event.kind == "decision_requested" && m.source_question(event.id).is_some() {
                entry = entry.child(row().child(command(
                    p,
                    &format!("source-answer-{}", event.id),
                    "填写答复",
                    true,
                    Action::DetailsCommand(Detail::AnswerSource(event.id)),
                    cx,
                )));
            }
            body = body.child(entry);
        }

        // GPUI applies a pending scroll before storing the viewport origin.
        // Wait until the first prepaint so the header doesn't cover the anchor.
        // Returning to a measured page keeps its existing offset.
        let anchor = anchor.filter(|_| page.scroll.bounds_for_item(0).is_none());
        root.child(
            col()
                .min_h_0()
                .min_w_0()
                .flex_1()
                .when_some(anchor, |panel, index| {
                    let scroll = page.scroll.clone();
                    panel.on_children_prepainted(move |_, window, _| {
                        scroll.scroll_to_top_of_item(index);
                        window.request_animation_frame();
                    })
                })
                .child(body),
        )
    }

    pub(super) fn document_page(&self, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let p = self.palette;
        if let Some(page) = m.source_page() {
            return self.source_panel(page, cx);
        }
        let viewer = m.viewer();
        let document = viewer
            .and_then(|v| v.documents.last())
            .cloned()
            .unwrap_or(Document::Role(m.agent));
        let back = if viewer.is_some() {
            Action::Tracking(Track::Back)
        } else {
            Action::CloseAgent
        };
        let title = match document {
            Document::Snapshot => "工作流快照",
            Document::Brief => "任务简报",
            Document::Role(_) => "角色快照",
            Document::Event(_) => "事件详情",
            Document::Decisions(_) => "决策记录",
            Document::Files(_) | Document::File(_, _) => "候选变更",
        };
        let root = frame(p, title, back, cx);
        let unavailable = || {
            col()
                .min_h_0()
                .min_w_0()
                .flex_1()
                .items_center()
                .justify_center()
                .child(label("这条记录暂不可用", 14., p.muted))
        };
        let Some(run) = &m.run else {
            return root.child(unavailable());
        };
        let key = format!("document-{}-{document:?}", run.id);
        let mut body = scroll(key.clone())
            .when(p.experimental, |s| s.bg(p.panel))
            .child(
                row()
                    .gap_2()
                    .flex_none()
                    .child(glyph("lock-keyhole", 14., p.muted))
                    .child(
                        label(format!("只读 · {} · {}", run.id, run.title), 12., p.muted)
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .id("document-owner")
                            .tooltip(thread_tooltip(format!("{} · {}", run.id, run.title))),
                    )
                    .when(viewer.is_some_and(|v| v.documents.len() > 1), |el| {
                        el.child(command(
                            p,
                            "close-document",
                            "关闭记录",
                            false,
                            Action::CloseAgent,
                            cx,
                        ))
                    }),
            );
        match document {
            Document::Files(i) | Document::File(i, _) => {
                let Some((_, review)) = viewer
                    .and_then(|v| v.files.as_ref())
                    .filter(|(owner, _)| *owner == i)
                else {
                    return root.child(unavailable());
                };
                let selected = if let Document::File(_, index) = document {
                    Some(index)
                } else {
                    None
                };
                return root.child(self.review_panes(review, Scope::Evidence(i, selected), cx));
            }
            Document::Snapshot => {
                if let Some(flow) = &m.snapshot {
                    let mut roles = group().child(heading(p, flow.name.clone())).child(label(
                        format!(
                            "{} 个角色 · {} 条规则 · 入口 @{}",
                            flow.roles.len(),
                            flow.hooks.len(),
                            flow.entry
                        ),
                        12.,
                        p.muted,
                    ));
                    for (i, role) in flow.roles.iter().enumerate() {
                        let title = format!("{}   @{}", role.name, role.id);
                        roles = roles.child(
                            item(
                                p,
                                format!("role-snapshot-{i}"),
                                "user-round",
                                title.clone(),
                                false,
                                doc(Document::Role(i)),
                                cx,
                            )
                            .tooltip(thread_tooltip(title)),
                        );
                    }
                    body = body.child(roles);
                }
                body = body.child(row().flex_none().child(command(
                    p,
                    "snapshot-brief",
                    "查看任务简报",
                    false,
                    doc(Document::Brief),
                    cx,
                )));
                if !run.context.digest.is_empty() {
                    body = body.child(section(p, "定义摘要", &run.context.digest));
                }
                let definition = serde_json::to_string_pretty(&run.definition).unwrap_or_default();
                body = body.child(source_text(p, "运行时定义", &display_text(&definition)));
            }
            Document::Brief => {
                body = body
                    .child(section(p, "原始简报", &run.context.brief))
                    .child(section(p, "来源", &run.context.origin));
            }
            Document::Role(i) => {
                let Some(role) = m.snapshot.as_ref().and_then(|flow| flow.roles.get(i)) else {
                    return root.child(unavailable());
                };
                body = body.child(
                    group()
                        .child(if p.experimental {
                            role_pass(
                                p,
                                m.recording_face(&role.id),
                                role.name.clone(),
                                role.id.clone(),
                            )
                        } else {
                            row()
                                .flex_none()
                                .gap_3()
                                .child(avatar(m.recording_face(&role.id), 42.))
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(heading(p, role.name.clone()))
                                        .child(label(format!("@{}", role.id), CAPTION, p.muted)),
                                )
                        })
                        .child(prose(p, display_text(&role.description))),
                );
                if !role.model.is_empty() {
                    body = body.child(fact(p, "模型", role.model.clone()));
                }
                if role.web_search {
                    body = body.child(fact(p, "公开检索", "web_search"));
                }
                body = body.child(section(p, "角色指令", &display_text(&role.prompt)));
            }
            Document::Event(i) => {
                let Some(e) = run.events.get(i) else {
                    return root.child(unavailable());
                };
                let mut meta = stamp(e);
                if e.kind.starts_with("workflow_hook")
                    && let Some(number) =
                        crate::desktop::live::hook_numbers(run).get(&(e.revision, e.id))
                {
                    meta = format!("{number} · {meta}");
                }
                let mut actions = row().gap_2().flex_wrap().flex_none().child(command(
                    p,
                    "decisions",
                    "决策记录",
                    false,
                    doc(Document::Decisions(i)),
                    cx,
                ));
                // A Hook can be recorded before the source launch or even
                // prevent it. The trigger by itself is not a history anchor.
                let has_launch = !e.kind.starts_with("workflow_hook")
                    || run.context.links.iter().any(|link| {
                        link.task == run.id
                            && link.record.as_ref().is_some_and(|launch| {
                                launch.kind == "pi_session"
                                    && launch.revision == e.revision
                                    && launch.session == e.session
                                    && launch.id <= e.id
                            })
                    });
                if !e.session.is_empty() && !run.context.damaged && has_launch {
                    actions = actions.child(command(
                        p,
                        "event-session",
                        "查看会话历史",
                        false,
                        Action::DetailsCommand(Detail::Source(e.id)),
                        cx,
                    ));
                }
                if e.head.is_some() {
                    actions = actions.child(command(
                        p,
                        "event-files",
                        "候选差异",
                        false,
                        doc(Document::Files(i)),
                        cx,
                    ));
                }
                if let Some(index) = m
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.roles.iter().position(|r| r.id == e.role))
                {
                    actions = actions.child(command(
                        p,
                        "event-role",
                        "角色快照",
                        false,
                        doc(Document::Role(index)),
                        cx,
                    ));
                }
                actions = actions.child(command(
                    p,
                    "event-snapshot",
                    "工作流快照",
                    false,
                    doc(Document::Snapshot),
                    cx,
                ));
                body = body.child(event_entry(p, e, meta, None, Some(actions.my_1())));
                let mut ids =
                    group()
                        .child(heading(p, "关联记录"))
                        .child(fact(p, "事件", e.id.to_string()));
                for (name, value) in [
                    ("角色", e.role.as_str()),
                    ("会话", &e.session),
                    ("运行", &e.run_id),
                    ("工具", &e.tool),
                    ("调用", &e.call),
                    ("提交", e.head.as_deref().unwrap_or_default()),
                ] {
                    if !value.is_empty() {
                        ids = ids.child(fact(p, name, value.to_owned()));
                    }
                }
                body = body.child(ids);
            }
            Document::Decisions(i) => {
                let Some(event) = run.events.get(i) else {
                    return root.child(unavailable());
                };
                body = body.child(
                    label(
                        format!("截至事件 {} · {}", event.id, stamp(event)),
                        12.,
                        p.muted,
                    )
                    .flex_none(),
                );
                let mut count = 0;
                for (index, e) in run.events[..=i]
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, e)| is_decision(&e.kind))
                {
                    count += 1;
                    let source = command(
                        p,
                        &format!("decision-event-{}", e.id),
                        "查看事件",
                        false,
                        doc(Document::Event(index)),
                        cx,
                    )
                    .aria_description(format!("事件 {} · {}", e.id, e.title));
                    body = body.child(event_entry(p, e, stamp(e), None, Some(row().child(source))));
                }
                if count == 0 {
                    body = body.child(label("已加载的事件中没有更早的决策记录。", 13., p.muted));
                }
                if run.older_events.is_some() {
                    body =
                        body.child(label("可返回时间线加载更早记录。", 12., p.muted).flex_none());
                }
            }
        }
        root.child(detail(key, body))
    }
}
