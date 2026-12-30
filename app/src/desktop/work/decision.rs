use super::*;
use crate::desktop::live::compact_id;
use gpui_component::tooltip::Tooltip;

impl Desktop {
    pub(super) fn decision_work(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let Some(form) = self.model.form.as_ref() else {
            return col()
                .size_full()
                .child(empty(
                    "circle-check",
                    "没有待答问题",
                    "从会话或当前任务重新打开问题。",
                    p,
                ))
                .into_any_element();
        };
        let source = form.source;
        let chat = source == Page::Chat;
        let owner = if chat {
            self.model
                .talk
                .as_ref()
                .map(|c| ("会话", c.id.as_str(), ""))
        } else {
            self.model
                .run
                .as_ref()
                .map(|r| ("任务", r.id.as_str(), r.title.as_str()))
        };
        let mut context = col().id("decision-owner").flex_1().min_w_0();
        if let Some((kind, id, title)) = owner {
            let identity = format!("{kind} · {id}");
            let full = if title.is_empty() {
                identity
            } else {
                context = context.child(section(title.to_owned(), p).line_clamp(2));
                format!("{title}\n{identity}")
            };
            context = context
                .role(Role::Label)
                .aria_label(full.clone())
                .tooltip(move |w, c| Tooltip::new(full.clone()).build(w, c))
                .child(label(
                    format!("请求来源 · {kind} · {}", compact_id(id)),
                    CAPTION,
                    p.muted,
                ));
        } else {
            context = context.child(section("请求来源", p));
        }
        let header = row()
            .flex_none()
            .px(px(PAGE_PAD))
            .py(px(12.))
            .gap_2()
            .child(glyph("circle-help", 16., p.muted))
            .child(context)
            .child(self.work_button(
                "answer-back",
                if chat { "返回会话" } else { "返回任务" },
                false,
                Action::Go(source),
                cx,
            ));
        let mut requests = inspector("requests", p)
            .gap(px(6.))
            .child(section(format!("待答请求 · {}", form.requests.len()), p).mb_2());
        for (i, draft) in form.requests.iter().enumerate() {
            let id = draft.decision.id.clone();
            let title = draft
                .decision
                .questions
                .first()
                .map(|q| q.header.clone())
                .unwrap_or_default();
            let short_id = compact_id(&id);
            requests = requests.child(
                choice(format!("request-{i}"), i == form.request, p)
                    .aria_label(format!("{title} · {id}"))
                    .aria_selected(i == form.request)
                    .when(i == form.request, |item| {
                        item.child(motion::SelectionMark(p.accent))
                    })
                    .tooltip(move |w, c| Tooltip::new(id.clone()).build(w, c))
                    .child(
                        col()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(section(title, p))
                            .child(label(short_id, 11., p.muted)),
                    )
                    .child(glyph("chevron-right", 14., p.faint))
                    .on_click(Desktop::on_click(cx, Action::Request(i))),
            );
        }
        let decision = form.current().decision.clone();
        let selected = form.current().selections.clone();
        if !self.model.pending(source).contains(&decision) {
            return layout(
                header,
                col().flex_1().min_h_0().child(empty(
                    "circle-alert",
                    "问题已更新",
                    "请返回并重新打开待答请求。",
                    p,
                )),
                requests,
            );
        }
        let mut questions = scroll(format!("answers-{}", decision.id)).pt(px(8.));
        for (q, question) in decision.questions.iter().enumerate() {
            let mut item = col()
                .gap(px(6.))
                .flex_shrink_0()
                .child(
                    row()
                        .gap_2()
                        .child(
                            label(
                                format!("{} / {}", q + 1, decision.questions.len()),
                                CAPTION,
                                p.muted,
                            )
                            .flex_none(),
                        )
                        .child(section(question.header.clone(), p).flex_1().min_w_0())
                        .child(label(
                            if question.multiple {
                                "多选"
                            } else {
                                "单选"
                            },
                            12.,
                            p.muted,
                        )),
                )
                .child(
                    label(question.text.clone(), 16., p.ink)
                        .font_weight(FontWeight::MEDIUM)
                        .mb_1(),
                );
            for (i, option) in question.options.iter().enumerate() {
                let checked = selected[q].contains(option);
                let icon = match (checked, question.multiple) {
                    (true, true) => "square-check",
                    (true, false) => "circle-dot",
                    (false, true) => "square",
                    (false, false) => "circle",
                };
                item = item.child(
                    choice(format!("option-{q}-{i}"), checked, p)
                        .aria_selected(checked)
                        .items_start()
                        .child(glyph(icon, 17., if checked { p.accent } else { p.faint }))
                        .child(
                            col()
                                .gap_1()
                                .flex_1()
                                .min_w_0()
                                .child(label(option.clone(), BODY, p.ink))
                                .when_some(question.description(option), |d, desc| {
                                    d.child(label(desc.to_owned(), CAPTION, p.muted))
                                }),
                        )
                        .on_click(Desktop::on_click(cx, Action::Toggle(q, i))),
                );
            }
            if question.free_text {
                let placeholder = if question.multiple {
                    "其他回答或补充说明"
                } else if question.options.is_empty() {
                    "输入回答"
                } else {
                    "或输入其他回答，将替代上面的选择"
                };
                item = item.child(self.field(Key::Other(q), placeholder, false, window, cx));
            }
            questions = questions.when(q > 0, |s| s.child(separator(p))).child(item);
        }
        let main = col().flex_1().min_h_0().child(questions).child(
            footer(p)
                .child(
                    label(
                        "仅提交本次请求中已回答的问题，留空的问题将继续等待。",
                        12.,
                        p.muted,
                    )
                    .flex_1()
                    .min_w_0(),
                )
                .child(self.work_control(
                    "submit-answers",
                    if chat {
                        "提交并继续对话"
                    } else {
                        "提交回答"
                    },
                    true,
                    self.model.decision_ready().then_some(Action::Submit),
                    cx,
                )),
        );
        layout(
            header,
            motion::enter(
                main,
                format!("decision-{}", decision.id),
                motion::Entrance::Content,
            ),
            requests,
        )
    }
}
