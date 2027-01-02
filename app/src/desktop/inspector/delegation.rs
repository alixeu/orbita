use super::*;
use edit::{ID, MATERIAL, NAME, QUERY, RAW, RESULT, WHEN};

fn delta<'a>(before: &'a str, after: &'a str) -> (&'a str, &'a str) {
    let prefix = before
        .split('\n')
        .zip(after.split('\n'))
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len() + 1)
        .sum::<usize>();
    let (before, after) = (
        &before[prefix.min(before.len())..],
        &after[prefix.min(after.len())..],
    );
    let suffix = before
        .rsplit('\n')
        .zip(after.rsplit('\n'))
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len() + 1)
        .sum::<usize>();
    (
        &before[..before.len().saturating_sub(suffix)],
        &after[..after.len().saturating_sub(suffix)],
    )
}

fn diff(before: &str, after: &str, p: Palette) -> Div {
    let (old, new) = delta(before, after);
    let mut v = col()
        .gap_1()
        .flex_none()
        .when(p.experimental, |v| v.bg(p.well).p_2());
    if before == after {
        return v.child(note("指令无变化", p));
    }
    if !old.is_empty() {
        v = v.child(label(format!("−  {old}"), CAPTION, p.danger).py_1());
    }
    if !new.is_empty() {
        v = v.child(label(format!("＋  {new}"), CAPTION, p.ok).py_1());
    }
    v
}
impl Desktop {
    pub(super) fn role_picker(&self, cx: &mut Context<Self>) -> Div {
        let s = &self.model.studio.inspector;
        let p = self.palette;
        let d = self.model.studio.design().unwrap();
        let query = self.model.value(QUERY);
        let mut body = col().gap_2();
        let mut targets = d.ids();
        let current = if s.screen == Screen::Mention {
            self.model.value(ID).trim()
        } else {
            &s.source
        };
        if s.new
            && s.screen == Screen::Mention
            && !current.is_empty()
            && !targets.iter().any(|id| id == current)
        {
            targets.push(current.to_owned());
        }
        match s.screen {
            Screen::Connect => {
                let mut sources = row().gap_1().flex_wrap();
                for from in targets.iter().filter(|id| !d.is_web(id)) {
                    sources = sources.child(
                        choice(
                            format!("source-{from}"),
                            format!("{} · @{from}", d.label(from)),
                            from == current,
                            C::Connect(from.clone()),
                            p,
                            cx,
                        )
                        .when(p.experimental, |v| v.child(portrait(d.face(from), 26.))),
                    );
                }
                body = body
                    .child(section("发起角色", p))
                    .child(sources)
                    .child(note(
                        "委派说明写入来源角色的指令。可按需调用，也可以交给同角色的新会话。",
                        p,
                    ));
                if query.trim().is_empty() {
                    let mut presets = row().gap_2().flex_wrap();
                    for (kind, title) in [
                        ("research", "调研与查证"),
                        ("web", "公开检索与引用核验"),
                        ("review", "独立复核"),
                        ("code", "项目检查与复核"),
                    ] {
                        if kind == "code" && current != d.entry() {
                            continue;
                        }
                        presets = presets.child(btn(
                            format!("bundle-{kind}"),
                            title,
                            C::Bundle(kind),
                            p,
                            cx,
                        ));
                    }
                    body = body
                        .child(block().child(section("常用组合", p)).child(presets))
                        .child(divider(p));
                }
                body = body.child(
                    row()
                        .justify_between()
                        .child(section("接收角色", p))
                        .child(btn("new-connection", "＋ 新建协作角色", C::Custom, p, cx)),
                );
            }
            Screen::Reviewers => {
                body = body
                    .child(note(
                        "仅显示能够独立复核的角色。入口本人、公开检索员和负责项目检查的角色不能复核自己的结果。",
                        p,
                    ))
                    .child(btn("new-review", "新建独立复核人", C::Reviewer(None), p, cx));
            }
            _ => body = body.child(note("在角色指令中插入 @ 引用，说明何时委派。", p)),
        }
        let mut count = 0;
        for id in targets {
            let same = current == id;
            let pending = same && s.screen == Screen::Mention;
            let name = if pending {
                self.model.value(NAME)
            } else {
                d.label(&id)
            };
            let caption = if pending {
                self.model.value(edit::DESC)
            } else {
                d.caption(&id)
            };
            if !matches(query, &format!("{name} {id} {caption}")) {
                continue;
            }
            let cmd = match s.screen {
                Screen::Mention => C::Insert(id.clone()),
                Screen::Reviewers if edit::can_review(d, current, &id) => {
                    C::Reviewer(Some(id.clone()))
                }
                Screen::Connect => C::Call(current.into(), id.clone()),
                _ => continue,
            };
            count += 1;
            let selected =
                s.screen == Screen::Reviewers && s.reviewer.as_deref() == Some(id.as_str());
            let mut line = click(format!("pick-{id}"), p, cmd, cx)
                .aria_selected(selected)
                .aria_label(format!("{name}  @{id}"))
                .bg(row_selection(p, selected))
                .when(p.experimental, |v| {
                    v.bg(if selected { p.selected } else { p.card })
                        .border_l_4()
                        .border_color(if selected { p.ink } else { p.accent_fill })
                })
                .child(role_face(
                    if pending { s.face } else { d.face(&id) },
                    35.,
                    p,
                ))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(heading(format!("{name}  @{id}"), p).truncate())
                        .child(note(caption.to_owned(), p).truncate()),
                );
            if same {
                line = line.child(label("自身 · 新会话", CAPTION, p.muted));
            }
            if s.screen == Screen::Connect {
                if d.prefers(current, &id) {
                    line = line.child(label("已推荐", CAPTION, p.muted));
                } else if studio::reference_spans(
                    d.role(current)["prompt"].as_str().unwrap_or_default(),
                )
                .iter()
                .any(|(_, to)| to == &id)
                {
                    line = line.child(label("已引用", CAPTION, p.muted));
                }
            }
            body = body.child(line.child(glyph(
                if selected && p.experimental {
                    "circle-check"
                } else {
                    "chevron-right"
                },
                14.,
                p.faint,
            )));
        }
        if count == 0 {
            body = body.child(note("没有匹配的角色。", p));
        }
        body
    }

    pub(super) fn delegation_form(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let s = &self.model.studio.inspector;
        let source = s.source.clone();
        let id = s.id.clone();
        let d = self.model.studio.design().unwrap();
        let web = edit::web(&s.role);
        let name = s.role["name"].as_str().unwrap_or(&id);
        let mut form = col().gap(px(SECTION_GAP)).child(if p.experimental {
            row()
                .flex_none()
                .gap_2()
                .child(portrait(d.face(&source), 44.))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(heading(d.label(&source).to_owned(), p).truncate())
                        .child(label(format!("@{source}"), CAPTION, p.ok).truncate()),
                )
                .child(glyph("arrow-right", 20., p.ok))
                .child(paper_title(name.to_owned(), 17., p).flex_1())
        } else {
            row()
                .gap_2()
                .child(avatar(d.face(&source), 30.))
                .child(heading(d.label(&source).to_owned(), p).truncate())
                .child(glyph("arrow-right", 15., p.muted))
                .child(avatar(s.face, 30.))
                .child(heading(format!("{name}  @{id}"), p).truncate())
        });
        if s.new {
            form = form.child(note("采纳时会同时创建该角色并写入委派说明。", p));
        }
        if s.web_bundle {
            form = form.child(note(
                "将启用返回前引用核验。公开检索使用模型服务，受项目检索预算约束。",
                p,
            ));
        }
        if source == id && !s.remove {
            form = form
                .child(self_calls(&s.role, p, cx))
                .child(note("自调用会新建同角色会话，不能替代独立复核。", p));
        }
        if s.localized() && !s.remove {
            form = form.child(btn("call-original", "显示原文", C::Original, p, cx));
        }
        let (remove, handwritten, wait) = (s.remove, s.handwritten, s.wait);
        if handwritten {
            form = form
                .child(label(
                    format!(
                        "原文另有对 @{id} 的手写引用。可保留原文，断开关系时需手动处理该引用。"
                    ),
                    12.,
                    p.warn,
                ))
                .child(self.inspector_field(
                    RAW,
                    "来源指令原文",
                    "保留角色本人的工作指令",
                    true,
                    w,
                    cx,
                ));
        }
        if !remove {
            form = form
                .child(self.inspector_field(
                    WHEN,
                    "什么时候委派",
                    "写明触发协作的条件",
                    false,
                    w,
                    cx,
                ))
                .child(self.inspector_field(
                    RESULT,
                    "希望收到什么",
                    "写明返回内容与验收依据",
                    false,
                    w,
                    cx,
                ));
            if web {
                form = form.child(block().child(note(
                    "只发送独立公开问题，不附本地文件、内部链接或会话历史。",
                    p,
                )));
            } else {
                form = form.child(self.inspector_field(
                    MATERIAL,
                    "提供哪些材料",
                    "只提供完成任务所需的上下文",
                    false,
                    w,
                    cx,
                ));
            }
            form = form
                .child(choice(
                    "wait",
                    "委派给此角色时强制等待",
                    wait,
                    C::Wait,
                    p,
                    cx,
                ))
                .child(note(
                    "此约束只作用于实际发出的委派。交付前必做检查请设置为独立复核。",
                    p,
                ));
        }
        let s = &self.model.studio.inspector;
        let d = self.model.studio.design().unwrap();
        let before = d.role(&source)["prompt"].as_str().unwrap_or_default();
        let proposed = self.model.proposed_prompt();
        let mut preview = block().child(divider(p)).child(
            row()
                .justify_between()
                .child(
                    heading(format!("修改预览 · @{source}"), p)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .child(btn("preview-call", "刷新预览", C::Preview, p, cx)),
        );
        if !remove && contains(&d.role(&source)["wait_for"], &id) != wait {
            preview = preview.child(note(
                if wait {
                    "将开启强制等待"
                } else {
                    "将取消强制等待"
                },
                p,
            ));
        }
        match proposed {
            Ok(after) => {
                if s.preview.as_deref() != Some(&after) {
                    preview =
                        preview.child(label("修改尚未确认，请刷新预览后采纳。", CAPTION, p.warn));
                }
                preview = preview.child(diff(before, &after, p));
            }
            Err(e) => preview = preview.child(label(e.to_string(), CAPTION, p.warn)),
        }
        form = form.child(preview);
        if s.existing || handwritten {
            form = form.child(choice(
                "remove-guidance",
                "移除委派说明，保留推荐与等待设置",
                remove && !s.disconnect,
                C::Remove,
                p,
                cx,
            ));
        }
        if !s.new
            && (d.references(&source).contains(&id) || contains(&d.role(&source)["wait_for"], &id))
        {
            form = form.child(choice(
                "disconnect-call",
                if source == id {
                    "断开自身关系，关闭自调用并清除说明、推荐与等待"
                } else {
                    "断开此方向的关系，清除说明、推荐与等待"
                },
                s.disconnect,
                C::Disconnect,
                p,
                cx,
            ));
        }
        if !s.new && !remove {
            let mut more = row().gap_2().flex_wrap();
            if edit::can_review(d, &source, &id) {
                more = more.child(btn("make-required", "设为独立复核人", C::Required, p, cx));
            }
            if s.existing {
                more = more.child(btn("revise-call", "改写委派说明", C::Revise, p, cx));
            }
            form = form.child(more);
        }
        form
    }

    pub(super) fn delivery_form(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let d = self.model.studio.design().unwrap();
        let s = &self.model.studio.inspector;
        let root = s.source == d.entry();
        let mut form = col().gap_3().child(if p.experimental {
            role_strip(d.face(&s.source), d.label(&s.source), "返回前", p)
        } else {
            heading(format!("{} · 返回前", d.label(&s.source)), p)
        });
        if root {
            form = form.child(
                tabs(p)
                    .child(segment(
                        "deliver-text",
                        "交付内容",
                        !s.code,
                        C::Code(false),
                        p,
                        cx,
                    ))
                    .child(segment(
                        "deliver-code",
                        "交付代码",
                        s.code,
                        C::Code(true),
                        p,
                        cx,
                    )),
            );
        }
        let mut order = block();
        if root && s.code {
            order = order.child(
                row()
                    .gap_2()
                    .child(glyph("terminal", 17., p.muted))
                    .child(heading("先运行项目检查", p)),
            );
        }
        let reviewer = s.reviewer.as_deref();
        order = order.child(
            click("pick-reviewer", p, C::Reviewers, cx)
                .when(p.experimental, |v| {
                    v.bg(p.control).border_l_4().border_color(p.accent_fill)
                })
                .child(match reviewer {
                    Some(id) => role_face(d.face(id), 34., p),
                    None => row()
                        .size(px(34.))
                        .flex_none()
                        .justify_center()
                        .child(glyph("user-plus", 18., p.muted))
                        .into_any_element(),
                })
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            heading(
                                reviewer
                                    .map_or("新建独立复核人", |id| d.label(id))
                                    .to_owned(),
                                p,
                            )
                            .truncate(),
                        )
                        .child(note("独立复核通过后才可交付", p)),
                )
                .child(label("更换", CAPTION, p.muted))
                .child(glyph("chevron-right", 14., p.muted)),
        );
        form = form.child(order).child(note(
            "复核会在返回前自动执行。现有的其他检查和通知将保留。",
            p,
        ));
        let changes = s.delivery_changes(d);
        if !changes.is_empty() {
            let manual = changes.iter().filter(|v| v.manual).count();
            form = form
                .child(
                    click("show-changes", p, C::Profiles, cx)
                        .aria_expanded(s.profiles)
                        .when(p.experimental, |v| {
                            v.bg(if s.profiles { p.selected } else { p.card })
                        })
                        .child(glyph(
                            if s.profiles {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            },
                            14.,
                            p.muted,
                        ))
                        .child(heading(format!("角色模板变更 · {} 项", changes.len()), p)),
                )
                .child(note(
                    format!("默认字段将自动更新。{manual} 项手动修改的内容会保留，勾选后才替换。"),
                    p,
                ));
            if s.profiles {
                for change in changes {
                    let title = format!(
                        "{} · {}",
                        d.label(&change.id),
                        match change.key.as_str() {
                            "name" => "名称",
                            "description" => "擅长的工作",
                            _ => "指令",
                        }
                    );
                    let mut item = block();
                    if change.manual {
                        let on = s
                            .replacements
                            .contains(&(change.id.clone(), change.key.clone()));
                        item = item.child(choice(
                            format!("replace-{}-{}", change.id, change.key),
                            format!("替换 {title}"),
                            on,
                            C::Replace(change.id, change.key),
                            p,
                            cx,
                        ));
                    } else {
                        item = item.child(heading(title, p));
                    }
                    form = form.child(item.child(diff(&change.before, &change.after, p)));
                }
            }
        }
        if let Err(e) = s.projected_delivery(d).and_then(|next| next.validate()) {
            form = form.child(label(e.to_string(), CAPTION, p.danger));
        }
        form
    }
}
