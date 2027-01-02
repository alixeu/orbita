use super::heading;
use super::*;
use crate::model::{editing, studio::rules};
use orbita_app::engine::workflows::{Event, Hook};

fn chapter(number: u8, title: &'static str, p: Palette) -> Div {
    if !p.experimental {
        return heading(title, 16., p);
    }
    row()
        .flex_none()
        .gap_2()
        .child(
            label(format!("{number:02}"), 23., p.accent_fill)
                .font_weight(FontWeight::BLACK)
                .italic(),
        )
        .child(label(title, 17., p.ink).font_weight(FontWeight::BLACK))
}

impl Desktop {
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
        let face_size = if p.experimental {
            38.
        } else if compact {
            26.
        } else {
            30.
        };
        let mut text = scroll("manuscript")
            .gap(px(if compact { 6. } else { 10. }))
            .pt(px(gutter))
            .pb(px(PAGE_PAD));
        let mut title = row()
            .gap_1()
            .flex_none()
            .when(p.experimental, |s| {
                s.child(
                    div()
                        .flex_none()
                        .w(px(8.))
                        .h(px(26.))
                        .mr_1()
                        .bg(p.accent_fill),
                )
            })
            .child(
                heading(d.name().to_owned(), TITLE, p)
                    .when(p.experimental, |s| s.font_weight(FontWeight::BLACK))
                    .min_w_0()
                    .truncate(),
            )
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
        text = text.child(title).child(chapter(1, "调用说明", p));
        let ids = d.ids();
        for id in ids
            .iter()
            .filter(|id| id.as_str() == d.entry())
            .chain(ids.iter().filter(|id| id.as_str() != d.entry()))
        {
            if id != d.entry() && !self.inspector.show_other_duties {
                continue;
            }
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
                        .when(p.experimental && id == d.entry(), |s| {
                            s.relative()
                                .rounded(px(0.))
                                .px_4()
                                .child(ink::ticket(p.selected, p.accent_fill))
                        })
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
                                if id == d.entry() {
                                    if p.experimental { p.ink } else { p.accent }
                                } else {
                                    p.muted
                                },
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
                prose::Constraints::summary(prompt)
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
            if id == d.entry() && ids.len() > 1 {
                let expanded = self.inspector.show_other_duties;
                text = text.child(
                    paragraph("other-duties", p)
                        .aria_expanded(expanded)
                        .child(glyph(
                            if expanded {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            },
                            15.,
                            p.muted,
                        ))
                        .child(label(
                            format!("其他角色职责 · {}", ids.len() - 1),
                            BODY,
                            p.muted,
                        ))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.inspector.show_other_duties = !this.inspector.show_other_duties;
                            cx.notify();
                        })),
                );
            }
        }
        text = text
            .child(divider(p))
            .child(heading("引用文件与交付", 16., p));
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
            .child(chapter(2, "调用条件", p))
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
                    notes.push(format!("链内自调用上限 {} 次", d.self_call_limit(from)));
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
                    .child(chapter(3, "自动操作", p))
                    .child(grow())
                    .child(edit(
                        cx,
                        link("preview-hooks", "scan", "预览匹配", p),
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
                let line = rule_line(d, h, i, p, cx);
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
                    .on_drag(drag.clone(), move |_, _, _, cx| cx.new(|_| DragLabel(p)));
                text = text.child(
                    row()
                        .id(("rule-drop", i))
                        .group("manuscript-row")
                        .flex_none()
                        .gap_1()
                        .child(handle)
                        .child(line.flex_1())
                        .child(order_controls(
                            &format!("hook-{i}"),
                            h.index,
                            group.len(),
                            p,
                            cx,
                            |to| Write::MoveRule(Box::new(drag.clone()), to),
                        ))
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
        let constraints = std::sync::Arc::new(prose::Constraints::read(d));
        let count = constraints.lines.len();
        let constraint =
            |index| Edit::Prose(Write::Edit(Inline::Constraint(constraints.clone(), index)));
        text = text
            .child(divider(p))
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .child(chapter(4, "执行约束", p))
                    .child(grow())
                    .child(edit(
                        cx,
                        link("add-constraint", "plus", "添加约束", p),
                        constraint(count),
                    )),
            )
            .child(label(
                format!(
                    "写入「{}」的角色提示词。工具权限和交付复核仍由工作流控制。",
                    d.label(d.entry())
                ),
                CAPTION,
                p.muted,
            ));
        for (index, line) in constraints.lines.iter().enumerate() {
            let mut item = row()
                .id(("constraint", index))
                .group("manuscript-row")
                .flex_none()
                .gap_1();
            if count > 1 {
                let drag = ConstraintDrag(constraints.clone(), index);
                item = item
                    .child(
                        row()
                            .id(("constraint-grip", index))
                            .aria_label("拖动调整约束顺序")
                            .cursor_grab()
                            .p_1()
                            .opacity(0.)
                            .group_hover("manuscript-row", |s| s.opacity(1.))
                            .child(glyph("grip-vertical", 16., p.muted))
                            .on_drag(drag, move |_, _, _, cx| cx.new(|_| DragLabel(p))),
                    )
                    .on_drop(
                        cx.listener(move |this, source: &ConstraintDrag, window, cx| {
                            if source.1 != index {
                                this.dispatch(
                                    Action::Studio(Edit::Prose(Write::MoveConstraint(
                                        source.0.clone(),
                                        source.1,
                                        index,
                                    ))),
                                    window,
                                    cx,
                                );
                            }
                        }),
                    );
            }
            text = text.child(
                item.child(edit(
                    cx,
                    paragraph(format!("edit-constraint-{index}"), p)
                        .flex_1()
                        .aria_label(format!("编辑第 {} 条约束", index + 1))
                        .child(label(line.clone(), BODY, p.ink).min_w_0().flex_1()),
                    constraint(index),
                ))
                .child(order_controls("constraint", index, count, p, cx, |to| {
                    Write::MoveConstraint(constraints.clone(), index, to)
                })),
            );
            if matches!(&inline, Some(Inline::Constraint(_, i)) if *i == index) {
                text = text.children(editor.take());
            }
        }
        if matches!(&inline, Some(Inline::Constraint(_, i)) if *i == count) {
            text = text.children(editor.take());
        }
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_center()
            .when(p.experimental, |s| {
                let height = if compact { 60. } else { 94. };
                s.relative()
                    .child(ink::cover_band("DRAFT", height))
                    .pt(px(height))
            })
            .child(
                col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(834.))
                    .when(p.experimental, |s| {
                        s.bg(p.panel).border_t_2().border_color(p.ink)
                    })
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
            Inline::Constraint(list, index) => (
                if *index == list.lines.len() {
                    "添加执行约束"
                } else {
                    "编辑执行约束（留空移除）"
                }
                .into(),
                "用一句话说明入口角色应遵守的要求",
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
            .bg(p.panel)
            .when(p.experimental, |s| {
                s.rounded(px(0.))
                    .border_color(p.ink)
                    .border_l(px(5.))
                    .bg(p.card)
            });
        let mut actions = row()
            .when(p.experimental, |s| s.flex_wrap())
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
                        .when(p.experimental, |s| s.bg(p.panel))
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
}

#[derive(Clone)]
struct ConstraintDrag(std::sync::Arc<prose::Constraints>, usize);

fn order_controls(
    key: &str,
    index: usize,
    count: usize,
    p: Palette,
    cx: &Context<Desktop>,
    command: impl Fn(usize) -> Write,
) -> Div {
    let mut controls = row()
        .flex_none()
        .opacity(0.)
        .group_hover("manuscript-row", |s| s.opacity(1.));
    for (icon, title, to) in [
        ("arrow-up", "上移", index.checked_sub(1)),
        ("arrow-down", "下移", Some(index + 1)),
    ] {
        if let Some(to) = to.filter(|to| *to < count) {
            controls = controls.child(edit(
                cx,
                icon_button(format!("order-{key}-{index}-{icon}"), icon, p).aria_label(title),
                Edit::Prose(command(to)),
            ));
        }
    }
    controls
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
    item = item.child(words).child(order_controls(
        &format!("call-{from}"),
        index,
        line.calls.len(),
        p,
        cx,
        |to| Write::MoveCall(line.clone(), to),
    ));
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

struct DragLabel(Palette);
impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        col()
            .rounded(px(if self.0.experimental {
                0.
            } else {
                CONTROL_RADIUS
            }))
            .bg(self.0.overlay)
            .p_2()
            .child(label("调整顺序", 13., self.0.ink))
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
    let item = action_row(id);
    let item = if p.experimental {
        ink_text_action(item, p)
    } else {
        item.rounded(px(CONTROL_RADIUS))
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .focus_visible(move |s| s.bg(p.selected))
    };
    paragraph_layout(item)
}

fn paragraph_layout(item: Stateful<Div>) -> Stateful<Div> {
    item.flex_none()
        .min_w_0()
        .px(px(8.))
        .py(px(7.))
        .gap(px(10.))
}
fn delivery(d: &Design, p: Palette, cx: &Context<Desktop>) -> Stateful<Div> {
    if d.raw["outcome"] == "reply" {
        let note = if p.experimental {
            paragraph_layout(action_row("delivery"))
        } else {
            paragraph("delivery", p).cursor_default()
        };
        return note.child(label("直接回复，无需独立复核。", BODY, p.muted));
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
fn rule_line(d: &Design, h: &Hook, i: usize, p: Palette, cx: &Context<Desktop>) -> Stateful<Div> {
    let mut scope = if h.event.global() {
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
    if let Some(recipient) = d.hook_recipient(h).map(|id| d.label(id)) {
        scope.push_str(&format!("\n发送给 {recipient}"));
        if let Some(message) = declaration["message"].as_str() {
            scope.push_str(&format!("「{message}」"));
        }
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
    let mode = crate::desktop::rules::execution_mode(h.asynchronous);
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
                        .child(label(mode, CAPTION, p.muted).flex_none()),
                )
                .child(label(scope, BODY, p.muted)),
        ),
        Edit::Hook(h.clone()),
    )
}
