use super::heading;
use super::*;
use crate::model::{editing, studio::rules};
use orbita_app::engine::workflows::{Event, Hook};
use std::{collections::HashSet, f32::consts::TAU};

impl Desktop {
    fn draft_bar(&self, d: &Design, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let mut bar = row()
            .flex_none()
            .justify_center()
            .border_t_1()
            .border_color(p.line)
            .py(px(7.))
            .px(px(SECTION_GAP))
            .gap_1()
            .flex_wrap()
            .child(edit(
                cx,
                link("team-call", "user-round-plus", "添加协作", p),
                Edit::Connect(d.entry().into()),
            ))
            .child(edit(
                cx,
                link("team-hooks", "zap", "触发规则", p),
                Edit::Hooks(None),
            ))
            .child(edit(
                cx,
                link("team-revise", "feather", "用一句话修改", p),
                Edit::Revise,
            ));
        if self.model.studio.key().is_some() {
            bar = bar.child(action(
                cx,
                link("compare-workflow", "file-diff", "历史对比", p),
                Action::Editing(editing::Command::History),
            ));
        }
        bar
    }

    pub(super) fn manuscript(
        &mut self,
        d: &Design,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use prose::{FileKind, Inline};
        let p = self.palette;
        let inline = self.model.studio.prose.inline.clone();
        let mut editor = inline
            .as_ref()
            .map(|field| self.inline_form(d, field, window, cx));
        let compact = self.content_height(window) < 676. || self.content_width(window) < 900.;
        let gutter = if compact { SECTION_GAP } else { PAGE_PAD };
        let face_size = if compact { 26. } else { 30. };
        let mut text = scroll("manuscript")
            .gap(px(if compact { 6. } else { 10. }))
            .pt(px(gutter))
            .pb(px(PAGE_PAD));
        let mut title = row()
            .gap_1()
            .flex_none()
            .child(heading(d.name().to_owned(), TITLE, p).min_w_0().truncate())
            .child(edit(
                cx,
                icon_button("paper-title", "pencil", p).aria_label("重命名工作流"),
                Edit::Rename,
            ))
            .child(grow())
            .child(edit(
                cx,
                link("paper-revise", "feather", "用一句话修改", p),
                Edit::Revise,
            ));
        if self.model.studio.key().is_some() {
            title = title.child(action(
                cx,
                icon_button("paper-history", "file-diff", p).aria_label("历史对比"),
                Action::Editing(editing::Command::History),
            ));
        }
        text = text
            .child(title)
            .child(heading("本次简报", 16., p))
            .child(edit(
                cx,
                paragraph("paper-brief", p)
                    .child(
                        label(
                            if d.brief.is_empty() {
                                "填写本次简报".to_owned()
                            } else {
                                d.brief.clone()
                            },
                            14.,
                            p.ink,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(glyph("pencil", 14., p.muted)),
                Edit::Brief,
            ));
        let ids = d.ids();
        text = text.child(divider(p)).child(heading("角色与分工", 16., p));
        for id in &ids {
            let role = d.role(id);
            let mut who = row()
                .gap_1()
                .flex_wrap()
                .child(edit(
                    cx,
                    paragraph(format!("person-{id}"), p)
                        .max_w_full()
                        .py_1()
                        .aria_label(format!("编辑角色 {} @{id}", d.label(id)))
                        .child(avatar(d.face(id), face_size))
                        .child(heading(d.label(id).to_owned(), 15., p).min_w_0().truncate())
                        .child(
                            label(
                                if id == d.entry() {
                                    format!("入口 · @{id}")
                                } else {
                                    format!("@{id}")
                                },
                                CAPTION,
                                if id == d.entry() { p.accent } else { p.muted },
                            )
                            .min_w_0()
                            .truncate(),
                        ),
                    Edit::Role(id.clone()),
                ))
                .child(edit(
                    cx,
                    icon_button(format!("revise-{id}"), "feather", p)
                        .aria_label(format!("用一句话修改 {}", d.label(id))),
                    Edit::ReviseRole(id.clone()),
                ));
            if d.is_web(id) {
                let caption = if inspector::cited(role) {
                    "公开检索 · 核验引用"
                } else {
                    "公开检索"
                };
                who = who.child(edit(
                    cx,
                    link(format!("web-{id}"), "search", caption, p),
                    Edit::Search(id.clone()),
                ));
            }
            let desc = role["description"].as_str().unwrap_or_default();
            let duty = Inline::Duty(id.clone(), desc.to_owned());
            let mut person = col().flex_none().gap(px(2.)).child(who).child(edit(
                cx,
                paragraph(format!("duty-{id}"), p)
                    .ml(px(face_size + 10.))
                    .py_1()
                    .aria_label(format!("编辑 {} 的职责", d.label(id)))
                    .child(
                        label(
                            if desc.is_empty() {
                                "补充角色职责"
                            } else {
                                d.caption(id)
                            }
                            .to_owned(),
                            14.,
                            p.ink,
                        )
                        .flex_1()
                        .min_w_0(),
                    ),
                Edit::Prose(Write::Edit(duty)),
            ));
            if matches!(&inline,Some(Inline::Duty(editing,_)) if editing == id) {
                person = person.children(editor.take());
            }
            let prompt = d.prompt_summary(id);
            let summary = if id == d.entry() {
                FileKind::without_paths(prompt)
            } else {
                prompt
            };
            person = person.child(edit(
                cx,
                paragraph(format!("instruction-{id}"), p)
                    .ml(px(face_size + 10.))
                    .py_1()
                    .aria_label(format!("编辑 {} 的角色提示词", d.label(id)))
                    .child(label(summary.to_owned(), BODY, p.muted).flex_1().min_w_0()),
                Edit::Role(id.clone()),
            ));
            text = text.child(person);
        }
        text = text.child(divider(p)).child(heading("文件与交付", 16., p));
        for (id, kind) in [
            ("input-file", FileKind::Reference),
            ("delivery-file", FileKind::Deliverable),
        ] {
            let value = kind.value(d);
            let name = if value.is_empty() {
                "添加路径"
            } else {
                value
            };
            text = text.child(edit(
                cx,
                paragraph(id, p)
                    .child(glyph("file-text", 16., p.muted))
                    .child(
                        label(format!("{} · {name}", kind.label()), BODY, p.accent)
                            .flex_1()
                            .min_w_0(),
                    ),
                Edit::Prose(Write::Edit(Inline::File(
                    kind,
                    d.entry().to_owned(),
                    value.to_owned(),
                ))),
            ));
            if matches!(&inline,Some(Inline::File(selected,..)) if *selected == kind) {
                text = text.children(editor.take());
            }
        }
        let relations = row()
            .flex_none()
            .gap_2()
            .child(heading("调用条件", 16., p))
            .child(grow())
            .child(edit(
                cx,
                link("team-call", "plus", "添加关系", p),
                Edit::Connect(d.entry().into()),
            ));
        text = text
            .child(delivery(d, p, cx))
            .child(divider(p))
            .child(relations)
            .child(label(
                "点击角色、条件或执行内容即可修改。拖动同一发起角色的说明调整顺序。",
                CAPTION,
                p.muted,
            ));
        for from in ids.iter().filter(|id| !d.is_web(id)) {
            let calls = std::sync::Arc::new(d.directives(from));
            for index in 0..calls.len() {
                let line = prose::CallLine {
                    from: from.clone(),
                    index,
                    calls: calls.clone(),
                };
                text = text.child(call_sentence(d, &line, p, cx));
                if matches!(&inline,Some(Inline::Call(editing,_)) if editing.from == *from && editing.index == index)
                {
                    text = text.children(editor.take());
                }
            }
            let waits = &d.role(from)["wait_for"];
            let handwritten = studio::reference_spans(
                inspector::split_prompt(d.role(from)["prompt"].as_str().unwrap_or_default()).0,
            );
            for to in d.related_targets(from) {
                let mut notes = Vec::new();
                if d.prefers(from, &to) {
                    notes.push("优先推荐".to_owned());
                }
                if handwritten.iter().any(|(_, id)| id == &to) {
                    notes.push("提示词中引用".into());
                }
                if waits
                    .as_array()
                    .is_some_and(|list| list.iter().any(|v| v == &to))
                {
                    notes.push("委派后强制等待".into());
                }
                if to == *from {
                    notes.push(format!("连续自调用上限 {} 次", d.self_call_limit(from)));
                }
                if !notes.is_empty() {
                    text = text.child(edit(
                        cx,
                        paragraph(format!("references-{from}:{to}"), p).child(
                            label(
                                format!(
                                    "{} → {} · {}",
                                    d.label(from),
                                    d.label(&to),
                                    notes.join("、")
                                ),
                                BODY,
                                p.muted,
                            )
                            .flex_1()
                            .min_w_0(),
                        ),
                        Edit::Call(from.clone(), to),
                    ));
                }
            }
        }
        text = text
            .child(divider(p))
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .child(heading("自动操作", 16., p))
                    .child(grow())
                    .child(edit(
                        cx,
                        link("preview-hooks", "scan", "模拟触发", p),
                        Edit::Preview,
                    ))
                    .child(edit(
                        cx,
                        link("add-hook", "plus", "新建 Hook", p),
                        Edit::Rules(rules::Command::Create(None)),
                    )),
            )
            .child(label(
                "同一角色、同一事件下的规则按声明顺序触发，拖动可调整顺序。",
                CAPTION,
                p.muted,
            ));
        let hooks = d.hooks();
        let mut index = 0;
        for group in hooks.chunk_by(|a, b| a.role == b.role && a.event == b.event) {
            let first = &group[0];
            let owner = if first.event.global() {
                &d.raw
            } else {
                d.role(&first.role)
            };
            let declarations = std::sync::Arc::new(owner["hooks"][first.event.name()].clone());
            for h in group {
                let i = index;
                index += 1;
                let line = rule_line(d, h, i, View::Manuscript, p, cx);
                if group.len() < 2 {
                    text = text.child(line);
                    continue;
                }
                let target = h.clone();
                let drag = prose::RuleMove {
                    role: h.role.clone(),
                    event: h.event,
                    index: h.index,
                    declarations: declarations.clone(),
                };
                let handle = row()
                    .id(("rule-grip", i))
                    .aria_label("拖动调整规则顺序")
                    .cursor_grab()
                    .opacity(0.)
                    .group_hover("manuscript-row", |s| s.opacity(1.))
                    .p_2()
                    .child(glyph("grip-vertical", 16., p.muted))
                    .on_drag(drag, move |_, _, _, cx| cx.new(|_| DragLabel(p)));
                text = text.child(
                    row()
                        .id(("rule-drop", i))
                        .group("manuscript-row")
                        .flex_none()
                        .gap_1()
                        .child(handle)
                        .child(line.flex_1())
                        .on_drop(
                            cx.listener(move |this, source: &prose::RuleMove, window, cx| {
                                if source.role == target.role
                                    && source.event == target.event
                                    && source.index != target.index
                                {
                                    this.dispatch(
                                        Action::Studio(Edit::Prose(Write::MoveRule(
                                            Box::new(source.clone()),
                                            target.index,
                                        ))),
                                        window,
                                        cx,
                                    );
                                }
                            }),
                        ),
                );
            }
        }
        col().flex_1().min_h_0().min_w_0().items_center().child(
            col()
                .flex_1()
                .min_h_0()
                .w_full()
                .max_w(px(834.))
                .px(px(gutter))
                .children(editor)
                .child(text),
        )
    }

    fn inline_form(
        &mut self,
        d: &Design,
        inline: &prose::Inline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use prose::{CallField, Inline};
        let p = self.palette;
        let (title, hint) = match inline {
            Inline::Call(line, field) => (
                format!("@{} → @{} · {}", line.from, line.call().id, field.label()),
                field.label(),
            ),
            Inline::Duty(id, _) => (format!("@{id} · 职责（留空移除）"), "角色职责"),
            Inline::File(kind, id, _) => (
                format!("@{id} · {}（留空移除）", kind.label()),
                "输入项目内的文件路径",
            ),
        };
        let mut form = col()
            .flex_none()
            .gap_2()
            .p_3()
            .rounded(px(12.))
            .border_1()
            .border_color(p.line)
            .bg(p.panel);
        let mut actions = row()
            .gap_1()
            .flex_none()
            .child(heading(title, BODY, p).min_w_0().truncate())
            .child(grow())
            .child(edit(
                cx,
                button("cancel-inline", "取消", p, false),
                Edit::Prose(Write::CancelEdit),
            ));
        if let Inline::Call(line, field @ (CallField::Source | CallField::Target)) = inline {
            let source = *field == CallField::Source;
            let current = if source { &line.from } else { &line.call().id };
            actions = actions.child(edit(
                cx,
                button("modify-role", "编辑当前角色", p, false),
                Edit::Role(current.clone()),
            ));
            let mut options = row().flex_wrap().gap_1();
            for id in d
                .ids()
                .into_iter()
                .filter(|id| id != current && (!source || !d.is_web(id)))
            {
                let name = if d.is_web(&id) && line.call().material != inspector::PUBLIC {
                    format!("{} · @{id}（共享材料改为仅限独立公开问题）", d.label(&id))
                } else {
                    format!("{} · @{id}", d.label(&id))
                };
                options = options.child(edit(
                    cx,
                    paragraph(format!("assign-{id}"), p)
                        .max_w_full()
                        .child(avatar(d.face(&id), 24.))
                        .child(label(name, BODY, p.ink).min_w_0()),
                    Edit::Prose(Write::Assign(id)),
                ));
            }
            form = form
                .child(actions)
                .child(label(
                    "只更换这条说明的角色。推荐、等待、自调用上限和手写引用保留在原处。",
                    CAPTION,
                    p.muted,
                ))
                .child(options);
        } else {
            form = form
                .child(actions.child(edit(
                    cx,
                    button("apply-inline", "应用", p, true),
                    Edit::Prose(Write::Apply),
                )))
                .child(self.field(
                    prose::INPUT,
                    hint,
                    matches!(inline, Inline::Duty(..)),
                    window,
                    cx,
                ));
        }
        form
    }

    pub(super) fn lanes(&self, d: &Design, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let hooks = d.hooks();
        let event_width = rems(11.);
        let mut stages = scroll("workflow-stages").gap_0();
        for (n, event) in Event::ALL.into_iter().enumerate() {
            let mut block = div()
                .flex()
                .flex_none()
                .border_b_1()
                .border_color(p.line)
                .child(
                    row()
                        .items_start()
                        .pt(px(15.))
                        .gap_2()
                        .w(event_width)
                        .flex_none()
                        .child(label(format!("{:02}", n + 1), CAPTION, p.muted))
                        .child(heading(timing(event), BODY, p)),
                );
            for asynchronous in [false, true] {
                let mut track = col()
                    .min_w_0()
                    .flex_1()
                    .border_l_1()
                    .border_color(p.line)
                    .p(px(5.))
                    .gap_1();
                let mut empty = true;
                for (i, h) in hooks
                    .iter()
                    .enumerate()
                    .filter(|(_, h)| h.event == event && h.asynchronous == asynchronous)
                {
                    empty = false;
                    track = track.child(rule_line(d, h, i, View::Lanes, p, cx));
                }
                if empty {
                    track = track.child(label("—", BODY, p.faint).px(px(9.)).py(px(10.)));
                }
                block = block.child(track);
            }
            stages = stages.child(block);
        }
        col()
            .min_h_0()
            .flex_1()
            .child(
                col()
                    .flex_1()
                    .min_h_0()
                    .px(px(PAGE_PAD))
                    .pt(px(SECTION_GAP))
                    .child(
                        row()
                            .gap_3()
                            .flex_none()
                            .pb(px(SECTION_GAP))
                            .child(
                                col()
                                    .min_w_0()
                                    .gap_1()
                                    .child(heading("规则触发时机", TITLE, p))
                                    .child(label("实际执行顺序以任务记录为准", BODY, p.muted)),
                            )
                            .child(grow())
                            .child(edit(
                                cx,
                                button("test-rules", "模拟触发", p, false),
                                Edit::Preview,
                            ))
                            .child(action(
                                cx,
                                button("project-history", "查看任务历史", p, true),
                                Action::Go(Page::History),
                            )),
                    )
                    .child(
                        row()
                            .flex_none()
                            .py_2()
                            .border_b_1()
                            .border_color(p.line)
                            .child(heading("触发点", BODY, p).w(event_width).flex_none())
                            .child(lane_title("同步", "等待结果", p.ok, p))
                            .child(lane_title("异步", "不阻塞当前步骤", p.ink, p)),
                    )
                    .child(stages),
            )
            .child(self.draft_bar(d, cx))
    }

    pub(super) fn roundtable(
        &mut self,
        d: &Design,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let brief_width = (self.content_width(window) * 0.38).clamp(312., 420.);
        let mut log = scroll("roundtable-brief").gap(px(12.)).pr_1();
        if !d.original.is_empty() {
            log = log.child(
                col()
                    .gap_2()
                    .flex_none()
                    .child(heading("最初的要求", BODY, p))
                    .child(
                        label(d.original.clone(), 14., p.ink)
                            .border_l_2()
                            .border_color(p.line)
                            .pl_3(),
                    ),
            );
        }
        let links = d.links();
        let count = links.iter().filter(|l| l.hook.is_none()).count();
        log = log
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .child(avatar(d.face(d.entry()), 34.))
                    .child(heading("当前分工", 15., p)),
            )
            .child(
                label(
                    format!(
                        "由{}接收简报，当前有 {count} 条按需委派关系。",
                        d.label(d.entry())
                    ),
                    14.,
                    p.ink,
                )
                .flex_none(),
            );
        for id in d.ids().into_iter().filter(|id| d.is_web(id)) {
            log = log.child(edit(
                cx,
                link(
                    format!("search-{id}"),
                    "search",
                    format!("{} · web_search", d.label(&id)),
                    p,
                ),
                Edit::Search(id),
            ));
        }
        if d.github() {
            log = log.child(edit(
                cx,
                link("github-rules", "git-branch", "GitHub 登记规则", p),
                Edit::Hooks(None),
            ));
        }
        log = log.child(delivery(d, p, cx));
        let mut left = col()
            .min_h_0()
            .w(px(brief_width))
            .flex_none()
            .border_r_1()
            .border_color(p.line)
            .gap(px(12.))
            .p(px(SECTION_GAP))
            .child(
                row()
                    .gap_2()
                    .flex_none()
                    .child(heading("起草工作流", 18., p))
                    .child(grow())
                    .child(edit(
                        cx,
                        link("round-brief", "notebook-text", "简报", p),
                        Edit::Brief,
                    )),
            )
            .child(log);
        // The native input entity must have exactly one mounted editor.
        if !self.model.studio.prose.open() && self.model.studio.prose.inline.is_none() {
            left = left
                .child(divider(p))
                .child(self.composer(d, true, window, cx));
        }
        let mut filters = row().flex_wrap().gap_2().flex_none();
        let filter = self.model.studio.prose.filter;
        for (kind, title) in [
            (Filter::All, "全部"),
            (Filter::Sync, "同步"),
            (Filter::Async, "异步"),
            (Filter::Web, "公开检索"),
        ] {
            filters = filters.child(edit(
                cx,
                tab(format!("filter-{title}"), title, p, filter == kind),
                Edit::Prose(Write::Filter(kind)),
            ));
        }
        let right = col()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .gap_2()
            .p(px(SECTION_GAP))
            .child(filters.justify_center())
            .child(seating(d, p, filter, cx));
        col()
            .flex_1()
            .min_h_0()
            .child(div().flex().flex_1().min_h_0().child(left).child(right))
            .child(self.draft_bar(d, cx))
    }
}

fn call_sentence(
    d: &Design,
    line: &prose::CallLine,
    p: Palette,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    use prose::{CallField::*, Inline};
    let call = line.call();
    let index = line.index;
    let from = &line.from;
    let to = &call.id;
    let key = format!("{from}-{index}");
    let part = |field: prose::CallField, text: &str, role: Option<&str>| {
        edit(
            cx,
            paragraph(format!("part-{key}-{field:?}"), p)
                .py_1()
                .px_1()
                .max_w_full()
                .aria_label(format!("修改{} · {text}", field.label()))
                .when_some(role, |el, id| el.child(avatar(d.face(id), 22.)))
                .child(label(text.to_owned(), 14., p.accent).min_w_0()),
            Edit::Prose(Write::Edit(Inline::Call(line.clone(), field))),
        )
    };
    let when = studio::directive_label(&call.when);
    let ending = if when.ends_with(['时', '前', '后']) {
        "，"
    } else if when.ends_with(['，', '。', '；']) {
        ""
    } else {
        "时，"
    };
    let mut words = row()
        .flex_wrap()
        .flex_1()
        .min_w_0()
        .child(part(When, when, None))
        .child(label(ending, BODY, p.ink))
        .child(part(Source, d.label(from), Some(from)))
        .child(label("可请", BODY, p.ink))
        .child(part(
            Target,
            if from == to {
                "自身的新会话"
            } else {
                d.label(to)
            },
            Some(to),
        ))
        .child(label("返回", BODY, p.ink))
        .child(part(Result, studio::directive_label(&call.result), None))
        .child(label("，仅共享", BODY, p.ink));
    words = if d.is_web(to) {
        words.child(label(
            studio::directive_label(&call.material).to_owned(),
            BODY,
            p.muted,
        ))
    } else {
        words.child(part(
            Material,
            studio::directive_label(&call.material),
            None,
        ))
    };
    let mut item = row()
        .id(SharedString::from(format!("call-{key}")))
        .group("manuscript-row")
        .gap_1()
        .flex_none()
        .py_1();
    if line.calls.len() > 1 {
        let owner = from.clone();
        item = item
            .child(
                row()
                    .id(SharedString::from(format!("grip-{key}")))
                    .aria_label("拖动调整委派说明顺序")
                    .cursor_grab()
                    .p_1()
                    .opacity(0.)
                    .group_hover("manuscript-row", |s| s.opacity(1.))
                    .child(glyph("grip-vertical", 16., p.muted))
                    .on_drag(line.clone(), move |_, _, _, cx| cx.new(|_| DragLabel(p))),
            )
            .on_drop(
                cx.listener(move |this: &mut Desktop, src: &prose::CallLine, w, cx| {
                    if src.from == owner && src.index != index {
                        this.dispatch(
                            Action::Studio(Edit::Prose(Write::MoveCall(src.clone(), index))),
                            w,
                            cx,
                        );
                    }
                }),
            );
    }
    item = item.child(words);
    if line.calls.iter().filter(|c| c.id == *to).count() == 1 {
        item = item
            .child(edit(
                cx,
                icon_button(format!("timing-{key}"), "feather", p).aria_label("用一句话改时机"),
                Edit::ReviseCall(from.clone(), to.clone()),
            ))
            .child(edit(
                cx,
                icon_button(format!("edit-{key}"), "pencil", p)
                    .aria_label("编辑委派说明与等待设置"),
                Edit::Call(from.clone(), to.clone()),
            ));
    }
    item
}

fn lane_title(title: &'static str, detail: &'static str, color: Hsla, p: Palette) -> Div {
    row()
        .flex_1()
        .min_w_0()
        .pl(px(14.))
        .gap_2()
        .child(
            label(title, BODY, color)
                .font_weight(FontWeight::SEMIBOLD)
                .flex_none(),
        )
        .child(label(detail, CAPTION, p.muted))
}

fn tab(
    id: impl Into<SharedString>,
    title: &'static str,
    p: Palette,
    selected: bool,
) -> Stateful<Div> {
    action_row(id)
        .flex_none()
        .h(px(28.))
        .px(px(10.))
        .rounded(px(CONTROL_RADIUS))
        .cursor_pointer()
        .bg(row_selection(p, selected))
        .hover(move |s| s.bg(p.hover))
        .focus_visible(move |s| s.bg(p.soft))
        .child(
            label(title, BODY, if selected { p.ink } else { p.muted })
                .font_weight(FontWeight::MEDIUM),
        )
}

struct DragLabel(Palette);
impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        col()
            .rounded(px(CONTROL_RADIUS))
            .bg(self.0.overlay)
            .p_2()
            .child(label("移动规则", 13., self.0.ink))
    }
}

fn timing(e: Event) -> &'static str {
    match e {
        Event::BeforeWorkflow => "工作流开始前",
        Event::AfterWorkflow => "工作流结束后",
        Event::BeforeAgent => "角色开始前",
        Event::AfterAgent => "角色返回时",
        Event::BeforeTool => "工具执行前",
        Event::AfterTool => "工具执行后",
    }
}
fn paragraph(id: impl Into<SharedString>, p: Palette) -> Stateful<Div> {
    row()
        .id(id.into())
        .flex_none()
        .min_w_0()
        .px(px(8.))
        .py(px(7.))
        .gap(px(10.))
        .rounded(px(CONTROL_RADIUS))
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover))
        .focus_visible(move |s| s.bg(p.selected))
}
fn delivery(d: &Design, p: Palette, cx: &Context<Desktop>) -> Stateful<Div> {
    if d.raw["outcome"] == "reply" {
        return paragraph("delivery", p).cursor_default().child(label(
            "直接回复本次简报，无需独立复核。",
            BODY,
            p.muted,
        ));
    }
    let review = d
        .validate()
        .ok()
        .and_then(|w| w.final_reviewer().map(|id| d.label(id).to_owned()));
    let text = review.map_or_else(
        || "指定独立复核人".into(),
        |name| {
            format!(
                "交付前{}请{name}把关",
                if d.code() {
                    "先做项目检查，再"
                } else {
                    ""
                }
            )
        },
    );
    edit(
        cx,
        paragraph("delivery", p)
            .child(glyph("shield-check", 17., p.ok))
            .child(label(text, 14., p.ink).flex_1()),
        Edit::Delivery,
    )
}
fn rule_line(
    d: &Design,
    h: &Hook,
    i: usize,
    view: View,
    p: Palette,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let mut scope = if matches!(view, View::Lanes) {
        if h.event.global() {
            "工作流".into()
        } else {
            d.label(&h.role).to_owned()
        }
    } else if h.event.global() {
        timing(h.event).into()
    } else {
        format!("{} · {}", d.label(&h.role), timing(h.event))
    };
    if h.event.tool() {
        scope.push_str(&format!(" · {}", rules::tool_label(&h.tool)));
    }
    if let Some(id) = rules::target(d, h) {
        scope.push_str(&format!(" → {}", d.label(id)));
    }
    let declaration = rules::raw(d, h);
    if let Some(status) = declaration["status"].as_str() {
        let status = match status {
            "pending" => "待开始",
            "running" => "进行中",
            "completed" => "已完成",
            "succeeded" => "成功",
            "candidate" => "已返回候选",
            "failed" => "失败",
            "cancelled" => "已取消",
            s => s,
        };
        scope.push_str(&format!(" · 状态为 {status} 时"));
    }
    let fields = rules::fields(h.event, &h.tool);
    if let Some(conditions) = declaration["matcher"]["conditions"].as_array() {
        let join = if declaration["matcher"]["mode"] == "any" {
            "，或"
        } else {
            "，且"
        };
        let clauses = conditions
            .iter()
            .map(|condition| rules::condition_text(d, &fields, condition))
            .collect::<Vec<_>>();
        scope.push_str(&format!("\n当{}时触发。", clauses.join(join)));
    }
    let recipient = if h.handler == rules::LOCAL {
        Some("本机")
    } else {
        declaration["recipient"].as_str().map(|id| d.label(id))
    };
    if let Some(recipient) = recipient {
        scope.push_str(&format!("\n发送给 {recipient}"));
        if let Some(message) = declaration["message"].as_str() {
            scope.push_str(&format!("「{message}」"));
        }
        if h.handler == rules::SEND {
            if let Some(selected) = declaration["fields"].as_array()
                && !selected.is_empty()
            {
                let names = selected
                    .iter()
                    .map(|key| {
                        fields
                            .iter()
                            .find(|field| *key == field.key)
                            .map_or("当前不可用的字段", |field| field.label.as_str())
                    })
                    .collect::<Vec<_>>();
                scope.push_str(&format!("，附上本次可用的{}", names.join("、")));
            }
            if declaration["forward_result"] == true {
                scope.push_str("，并转发全部可用的工具结果");
            }
        }
    }
    let fork = h
        .handler
        .strip_prefix("agent:")
        .filter(|_| h.asynchronous && rules::fork_allowed(h.event));
    if let Some(id) = fork {
        let model = declaration["model"].as_str();
        let thinking = declaration["thinking"].as_str();
        if model.is_some() || thinking.is_some() {
            scope.push('\n');
            scope.push_str(&crate::desktop::rules::fork_settings(
                d, id, model, thinking,
            ));
        }
    }
    if !h.prompt.is_empty() {
        scope.push_str(&format!("\n{}", h.prompt));
    }
    let action = match fork {
        Some(id) => format!("向 {} 分叉提问一次", d.label(id)),
        None => rules::action(d, &h.handler),
    };
    let title = declaration["name"]
        .as_str()
        .filter(|name| !name.is_empty() && *name != action)
        .map_or_else(|| action.clone(), |name| format!("{name} · {action}"));
    let (mode, color) = if h.asynchronous {
        ("异步", p.muted)
    } else {
        ("同步", p.ok)
    };
    edit(
        cx,
        paragraph(format!("timing-{i}"), p).items_start().child(
            col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    row()
                        .items_start()
                        .gap_2()
                        .child(heading(title, 14., p).flex_1().min_w_0())
                        .when(matches!(view, View::Manuscript), |line| {
                            line.child(label(mode, CAPTION, color).flex_none())
                        }),
                )
                .child(label(scope, BODY, p.muted)),
        ),
        Edit::Hook(h.clone()),
    )
}

fn active_roles(d: &Design, filter: Filter) -> HashSet<String> {
    let ids = d.ids();
    if filter == Filter::All {
        return ids.into_iter().collect();
    }
    let mut active = HashSet::new();
    if filter == Filter::Web {
        active.extend(ids.iter().filter(|id| d.is_web(id)).cloned());
        let links = d.links();
        loop {
            let before = active.len();
            for l in &links {
                if l.hook.is_none() && active.contains(&l.to) {
                    active.insert(l.from.clone());
                }
            }
            if active.len() == before {
                break;
            }
        }
    } else {
        for h in d
            .hooks()
            .into_iter()
            .filter(|h| h.asynchronous == (filter == Filter::Async))
        {
            active.insert(h.role);
            if let Some(id) = h.handler.strip_prefix("agent:") {
                active.insert(id.into());
            }
        }
    }
    active
}

fn seating(d: &Design, p: Palette, filter: Filter, cx: &Context<Desktop>) -> Stateful<Div> {
    let ids = d.ids();
    let active = active_roles(d, filter);
    let mut seats = scroll("team-orbit").items_center();
    let orbit = ids.len() <= 9;
    let mut area = div().relative().w_full().flex_none().flex_grow(1.);
    if !orbit {
        area = area.flex().flex_wrap().justify_center().gap_3();
    }
    let mut centers = Vec::new();
    let seat_width = if ids.len() <= 2 { 208. } else { 108. };
    for (i, id) in ids.iter().enumerate() {
        let lead = id == d.entry();
        let size = if lead {
            72.
        } else if ids.len() > 6 {
            46.
        } else {
            58.
        };
        let mut seat = col()
            .id(SharedString::from(format!("seat-{id}")))
            .items_center()
            .w(px(seat_width))
            .flex_none()
            .gap_1()
            .cursor_pointer()
            .rounded(px(CONTROL_RADIUS))
            .hover(move |s| s.bg(p.hover))
            .focus_visible(move |s| s.bg(p.selected))
            .opacity(if active.contains(id) { 1. } else { 0.36 })
            .child(
                div()
                    .rounded_full()
                    .p(px(3.))
                    .border_1()
                    .border_color(if lead { p.accent } else { transparent_black() })
                    .child(avatar(d.face(id), size)),
            )
            .child(
                heading(d.label(id).to_owned(), 13., p)
                    .w(px(seat_width))
                    .text_center()
                    .truncate(),
            );
        if lead {
            seat = seat.child(label("入口", CAPTION, p.muted));
        }
        if orbit {
            let angle =
                (i as f32 - 1.) * TAU / (ids.len().saturating_sub(1).max(1) as f32) - TAU / 4.;
            let (x, y) = if ids.len() == 2 {
                (if lead { 0.25 } else { 0.75 }, 0.46)
            } else if lead {
                (0.5, 0.46)
            } else {
                (0.5 + 0.37 * angle.cos(), 0.46 + 0.34 * angle.sin())
            };
            centers.push((x, y));
            seat = seat
                .absolute()
                .left(relative(x))
                .top(relative(y))
                .ml(px(-seat_width / 2.))
                .mt(px(-size / 2. - 5.));
        }
        area = area.child(edit(cx, seat, Edit::Role(id.clone())));
    }
    if orbit {
        let mut paths = Vec::new();
        for l in d.links() {
            let Some(a) = ids.iter().position(|id| *id == l.from) else {
                continue;
            };
            let Some(b) = ids.iter().position(|id| *id == l.to) else {
                continue;
            };
            if a == b {
                continue;
            }
            let color = if l.hook.is_some() { p.ok } else { p.accent };
            let alpha = if active.contains(&l.from) && active.contains(&l.to) {
                0.55
            } else {
                0.09
            };
            paths.push((
                centers[a],
                centers[b],
                color.opacity(alpha),
                l.hook.is_none(),
            ));
        }
        if !paths.is_empty() {
            seats = seats.child(
                row()
                    .justify_center()
                    .gap_4()
                    .flex_none()
                    .when(paths.iter().any(|path| path.3), |legend| {
                        legend.child(label("虚线 · 按需委派", CAPTION, p.muted))
                    })
                    .when(paths.iter().any(|path| !path.3), |legend| {
                        legend.child(label("实线 · 触发规则", CAPTION, p.ok))
                    }),
            );
        }
        let wires = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let map = |(x, y): (f32, f32)| {
                    bounds.origin + point(bounds.size.width * x, bounds.size.height * y)
                };
                for (a, b, color, dashed) in paths {
                    let mut path = PathBuilder::stroke(px(1.5));
                    if dashed {
                        path = path.dash_array(&[px(5.), px(5.)]);
                    }
                    let from = map(a);
                    let to = map(b);
                    path.move_to(from);
                    // Route steep links around the caption under the upper portrait.
                    if (from.x - to.x).abs() < (from.y - to.y).abs() * 1.1 {
                        let (upper, lower) = if from.y < to.y {
                            (from, to)
                        } else {
                            (to, from)
                        };
                        let bend = if (upper.x - lower.x).abs() < px(60.) {
                            if a.0 + b.0 >= 1. { px(-100.) } else { px(100.) }
                        } else if lower.x > upper.x {
                            px(100.)
                        } else {
                            px(-100.)
                        };
                        let upper_control = point(upper.x + bend, upper.y);
                        let lower_control =
                            point(lower.x + bend * 0.45, lower.y - (lower.y - upper.y) * 0.28);
                        let (first, second) = if from.y < to.y {
                            (upper_control, lower_control)
                        } else {
                            (lower_control, upper_control)
                        };
                        path.cubic_bezier_to(to, first, second);
                    } else {
                        path.line_to(to);
                    }
                    if let Ok(line) = path.build() {
                        window.paint_path(line, color);
                    }
                }
            },
        )
        .absolute()
        .inset_0();
        area = div()
            .relative()
            .w_full()
            .min_h(match ids.len() {
                0..=2 => rems(16.),
                3..=6 => rems(33.),
                _ => rems(37.),
            })
            .flex_1()
            .child(wires)
            .child(area.absolute().inset_0());
    }
    if active.is_empty() {
        seats = seats.child(label("当前筛选没有匹配角色", BODY, p.muted));
    }
    seats.child(area)
}
