use super::heading;
use super::*;
use crate::model::editing::Command as History;
use orbita_app::{
    engine::timeline::{suggestion_label, workflow_evidence},
    engine::workflows::HistoryEvent,
};
use serde_json::Value;

const CALL_EXAMPLE: &str = "只在资料不足时请他";

// Hook feedback can point back to a source event. Bind the button to the
// selected evidence, the same event the engine checks when applying a diff.
fn selected_event(report: &Value) -> &Value {
    if report["evidence"].is_null() {
        &report["source"]
    } else {
        &report["evidence"]
    }
}

fn same_version(report: &Value, events: &[HistoryEvent]) -> bool {
    let event = selected_event(report);
    report["baseline_matches"] == true
        && events
            .iter()
            .any(|e| event["task_id"] == e.task && event["id"] == e.id && e.same_definition)
}

impl Desktop {
    pub(in crate::desktop) fn build_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.model.page != Page::Studio {
            return None;
        }
        let p = self.palette;
        let s = &self.model.studio;
        let (title, width, close, body) = if self.model.editing.open {
            (
                if self.model.editing.report.is_some() {
                    "对比草稿与历史版本"
                } else {
                    "工作流事件记录"
                },
                780.,
                Action::Editing(History::Back),
                self.compare_events(cx),
            )
        } else if s.prose.open() {
            let d = s.draft.clone()?;
            (
                "用一句话修改",
                670.,
                Action::Studio(Edit::Prose(Write::Cancel)),
                self.revision(&d, window, cx),
            )
        } else {
            let mut body = col().gap_3().flex_none();
            let title = match s.dialog {
                Dialog::None => return None,
                Dialog::Kind => {
                    body = body.child(label("这会决定交付前是否需要运行项目检查。", 14., p.muted));
                    for (code, title, description, icon) in [
                        (false, "仅文档", "不添加项目检查", "file-text"),
                        (
                            true,
                            "含代码",
                            "代码与文档一起交付时也选此项，需运行项目检查",
                            "code-xml",
                        ),
                    ] {
                        let item =
                            menu_option(action_row(if code { "kind-code" } else { "kind-doc" }), p)
                                .py(px(10.))
                                .when(p.experimental, |s| {
                                    s.border_l(px(4.)).border_color(p.accent_fill)
                                })
                                .gap(px(12.))
                                .child(glyph(icon, 21., p.accent))
                                .child(
                                    col()
                                        .flex_1()
                                        .gap_1()
                                        .child(heading(title, 16., p))
                                        .child(label(description, BODY, p.muted)),
                                )
                                .child(glyph("chevron-right", 16., p.faint));
                        body = body.child(edit(cx, item, Edit::GenerateKind(code)));
                    }
                    "最终要交付什么？"
                }
                Dialog::Rename => {
                    body = body
                        .child(label("名称", BODY, p.muted))
                        .child(self.field(studio::RENAME, "工作流名称", false, window, cx))
                        .child(divider(p))
                        .child(action(
                            cx,
                            link("name-library", "layers", "工作流库", p),
                            Action::Go(Page::Library),
                        ))
                        .child(edit(
                            cx,
                            link("name-duplicate", "copy", "复制为新草稿", p),
                            Edit::Duplicate,
                        ))
                        .child(edit(
                            cx,
                            link("name-brief", "notebook-text", "本次简报", p),
                            Edit::Brief,
                        ))
                        .child(edit(
                            cx,
                            link("name-trials", "list-checks", "用样例查看分工", p),
                            Edit::Trials,
                        ))
                        .child(footer(cx, p, "应用名称"));
                    "工作流"
                }
                Dialog::Brief => {
                    let original = s.design().ok()?.original.clone();
                    body = body
                        .child(label(
                            "用于新建任务。复用为新草稿时只保留分工和规则。",
                            13.,
                            p.muted,
                        ))
                        .child(self.field(
                            studio::BRIEF,
                            "填写本次要处理的具体问题…",
                            true,
                            window,
                            cx,
                        ));
                    if !original.is_empty() {
                        body = body
                            .child(divider(p))
                            .child(heading("最初的要求", 14., p))
                            .child(label(original, 14., p.muted))
                            .child(edit(
                                cx,
                                link("reset-brief", "rotate-ccw", "用原话替换简报", p),
                                Edit::ResetBrief,
                            ));
                    }
                    body = body.child(footer(cx, p, "保留简报"));
                    "本次简报"
                }
                Dialog::Trials => {
                    let d = s.design().ok()?;
                    body = body
                        .child(label(
                            "这里展示草稿里的协作条件。实际委派由角色根据任务决定。",
                            13.,
                            p.muted,
                        ))
                        .child(
                            row()
                                .gap_2()
                                .child(avatar(
                                    d.face(d.entry()),
                                    if p.experimental { 46. } else { 30. },
                                ))
                                .child(
                                    heading(format!("{} 接收简报", d.label(d.entry())), 15., p)
                                        .flex_1()
                                        .min_w_0(),
                                ),
                        )
                        .child(label(d.prompt_summary(d.entry()).to_owned(), 14., p.ink));
                    for link in d.links().into_iter().filter(|l| l.hook.is_none()) {
                        let when = inspector::call_when(d, &link.from, &link.to);
                        body = body.child(
                            row()
                                .items_start()
                                .gap_3()
                                .flex_none()
                                .child(avatar(
                                    d.face(&link.to),
                                    if p.experimental { 36. } else { 26. },
                                ))
                                .child(
                                    col()
                                        .gap_1()
                                        .min_w_0()
                                        .flex_1()
                                        .child(heading(
                                            format!(
                                                "{} → {}",
                                                d.label(&link.from),
                                                d.label(&link.to)
                                            ),
                                            BODY,
                                            p,
                                        ))
                                        .child(label(
                                            when.as_deref()
                                                .map(studio::directive_label)
                                                .unwrap_or("按需协作")
                                                .to_owned(),
                                            BODY,
                                            p.muted,
                                        )),
                                ),
                        );
                    }
                    body = body
                        .child(divider(p))
                        .child(label(
                            format!(
                                "可模拟 {} 条触发规则的匹配结果，不会执行工具。",
                                d.hooks().len()
                            ),
                            13.,
                            p.muted,
                        ))
                        .child(row().justify_end().child(edit(
                            cx,
                            button("probe-rules", "模拟触发", p, true),
                            Edit::Preview,
                        )));
                    "查看分工"
                }
            };
            (title, 540., Action::Studio(Edit::Dismiss), body)
        };
        let (close_icon, close_label) = if self.model.editing.report.is_some() {
            ("arrow-left", "返回事件记录")
        } else {
            ("x", "关闭")
        };
        let sheet = sheet(p)
            .w(px(width))
            .max_w(relative(0.94))
            .max_h(relative(0.9))
            .p(px(PAGE_PAD))
            .gap(px(SECTION_GAP))
            .child(
                row()
                    .flex_none()
                    .child(if p.experimental {
                        row()
                            .relative()
                            .min_w_0()
                            .px_4()
                            .py_1()
                            .child(ink::ticket(p.ink, p.accent_fill))
                            .child(
                                label(title, 21., p.panel)
                                    .min_w_0()
                                    .font_weight(FontWeight::BLACK),
                            )
                    } else {
                        heading(title, 18., p).min_w_0()
                    })
                    .child(grow())
                    .child(action(
                        cx,
                        icon_button("builder-close", close_icon, p).aria_label(close_label),
                        close.clone(),
                    )),
            )
            .child(
                col()
                    .id(title)
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .p(px(4.))
                    .mx(px(-4.))
                    .child(body),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id("build-scrim")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(p.scrim)
                        .on_click(Desktop::on_click(cx, close)),
                )
                .child(motion::enter(sheet, title, motion::Entrance::Panel))
                .into_any_element(),
        )
    }

    pub(super) fn composer(
        &mut self,
        d: &Design,
        inline: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let mut form = col().flex_none().gap_2();
        let target = &self.model.studio.prose.target;
        let title = scope_name(d, target);
        let mut ideas = row().flex_wrap().gap_2().flex_none();
        let hints: &[&'static str] = match target {
            Target::Workflow => &["加一位调研员", "增加一次采样"],
            Target::Role(_) => &["说明改为 Check the supporting evidence."],
            Target::Call(..) => &[CALL_EXAMPLE],
            Target::Missing => &[],
        };
        for (i, &text) in hints.iter().enumerate() {
            let caption = match target {
                Target::Role(_) => "修改选人说明",
                Target::Call(..) => "仅在资料不足时委派",
                _ => text,
            };
            ideas = ideas.child(edit(
                cx,
                button(format!("idea-{i}"), caption, p, false),
                Edit::Prose(Write::Idea(text)),
            ));
        }
        if !hints.is_empty() {
            form = form.child(ideas);
        }
        form = form.child(self.field(
            prose::INPUT,
            "描述想改的分工、委派时机或规则…",
            true,
            window,
            cx,
        ));
        let mut tools = row()
            .gap_2()
            .when(p.experimental, |s| s.flex_wrap())
            .child(edit(
                cx,
                row()
                    .id("select-scope")
                    .min_w_0()
                    .when(p.experimental, |s| s.min_w(px(126.)))
                    .cursor_pointer()
                    .gap_1()
                    .flex_1()
                    .p_1()
                    .rounded(px(if p.experimental { 0. } else { CONTROL_RADIUS }))
                    .when(p.experimental, |s| {
                        s.border_b_2()
                            .border_color(p.accent_fill)
                            .active(move |s| s.bg(p.accent_fill))
                    })
                    .hover(move |s| s.bg(p.hover))
                    .focus_visible(move |s| s.bg(p.selected))
                    .child(label(title, BODY, p.ink).min_w_0().truncate())
                    .child(glyph("chevron-down", 14., p.muted)),
                Edit::Prose(Write::Pick),
            ));
        if !inline {
            let model = self.chat_model();
            form = form.child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(label(model, BODY, p.ink).flex_1().min_w_0())
                    .child(action(
                        cx,
                        button("revision-model", "模型与思考强度", p, false),
                        Action::Conversation(conversation::Command::Models),
                    )),
            );
            tools = tools.child(edit(
                cx,
                button(
                    "ask-model",
                    if self
                        .model
                        .studio
                        .prose
                        .proposal
                        .as_ref()
                        .is_some_and(|proposal| proposal.online)
                    {
                        "重新生成"
                    } else {
                        "发送给模型"
                    },
                    p,
                    false,
                ),
                Edit::Prose(Write::Ask),
            ));
        }
        form.child(tools.child(edit(
            cx,
            button("local-preview", "本地预览", p, true),
            Edit::Prose(Write::Preview),
        )))
    }

    fn revision(&mut self, d: &Design, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let mut body = col().flex_none().gap_3();
        if self.model.studio.prose.picking {
            body = body
                .gap_1()
                .child(label("选择修改范围。已输入的内容会保留。", BODY, p.muted).mb_2());
            let roles = d.ids().into_iter().map(Target::Role);
            let calls = d
                .links()
                .into_iter()
                .filter(|l| l.hook.is_none())
                .map(|l| Target::Call(l.from, l.to))
                .filter(|t| t.available(d));
            for (i, t) in std::iter::once(Target::Workflow)
                .chain(roles)
                .chain(calls)
                .enumerate()
            {
                let selected = self.model.studio.prose.target == t;
                let icon = if selected { "circle-check" } else { "circle" };
                body = body.child(edit(
                    cx,
                    menu_option(action_row(format!("scope-{i}")), p)
                        .gap_2()
                        .py_2()
                        .bg(row_selection(p, selected))
                        .child(glyph(icon, 16., if selected { p.accent } else { p.muted }))
                        .child(label(scope_name(d, &t), BODY, p.ink).flex_1().min_w_0()),
                    Edit::Prose(Write::Scope(t)),
                ));
            }
            return body;
        }
        if let Some((output, tools)) = self.model.chat_progress() {
            let progress = self.model.busy().unwrap_or("模型回复");
            let mut controls = row()
                .gap_2()
                .child(label(
                    format!("{progress} · 已发起 {tools} 次工具调用"),
                    13.,
                    p.muted,
                ))
                .child(grow());
            if let Some(token) = self.model.chat_stop_token() {
                controls = controls.child(action(
                    cx,
                    button("revision-stop", "停止生成", p, false),
                    Action::Conversation(conversation::Command::StopReply(token.to_owned())),
                ));
            }
            body = body.child(controls).child(label(
                orbita::pi::sessions::display_text(self.model.value(prose::INPUT)),
                BODY,
                p.ink,
            ));
            if let Some(activity) = self.chat_activity_view() {
                body = body.child(activity);
            }
            if !output.is_empty() {
                // The revision contract returns a workflow definition. Show its public
                // milestones while streaming, then let the validated diff drive acceptance.
                let mut progress =
                    vec![format!("正在接收修改建议 · {} 字", output.chars().count())];
                for (field, label) in [
                    ("\"roles\"", "角色配置"),
                    ("\"delegates\"", "委派关系"),
                    ("\"hooks\"", "触发规则"),
                    ("\"prompt\"", "角色指令"),
                ] {
                    if output.contains(field) {
                        progress.push(label.to_owned());
                    }
                }
                body = body.child(label(progress.join(" · "), BODY, p.ink));
            }
            return body;
        }
        body = body.child(self.composer(d, false, window, cx)).child(label(
            "本地预览不会外发。发送给模型会提交当前定义和修改要求，采纳前保留原稿。",
            BODY,
            p.muted,
        ));
        let state = &self.model.studio.prose;
        if let Some(proposal) = state.current(d, self.model.value(prose::INPUT)) {
            let mut result = col().flex_none().gap_3().child(divider(p)).child(heading(
                if proposal.online {
                    "模型建议"
                } else {
                    "本地预览"
                },
                15.,
                p,
            ));
            if let Some((id, count)) = &proposal.source {
                result = result.child(label(format!("来源会话 · {id}"), CAPTION, p.muted));
                if let Some(chat) = self
                    .model
                    .talk
                    .as_ref()
                    .filter(|chat| &chat.id == id && chat.messages.len() >= *count)
                {
                    if let Some(index) = chat.messages[..*count]
                        .iter()
                        .rposition(|message| message.author == "assistant")
                        && let Some(receipt) = chat.work.get(&index)
                        && let Some(model) = &receipt.model
                    {
                        let effort = receipt.thinking.as_deref().unwrap_or("未记录");
                        result = result.child(label(
                            format!("生成模型 · {model} · 思考强度 {effort}"),
                            CAPTION,
                            p.muted,
                        ));
                    }
                    result = result.child(action(
                        cx,
                        link("revision-session", "messages-square", "查看原始会话", p),
                        Action::Go(Page::Chat),
                    ));
                }
            }
            if !proposal.warning.is_empty() {
                result = result.child(label(proposal.warning.clone(), BODY, p.warn));
            }
            for (i, c) in proposal.entries.iter().enumerate() {
                result = result
                    .child(diff(p, c.title.clone(), c.before.clone(), c.after.clone()))
                    .child(
                        row()
                            .gap_2()
                            .child(grow())
                            .child(edit(
                                cx,
                                button(format!("ignore-{i}"), "忽略", p, false),
                                Edit::Prose(Write::Ignore(i)),
                            ))
                            .child(edit(
                                cx,
                                button(format!("accept-{i}"), "采纳此项", p, true),
                                Edit::Prose(Write::Accept(i)),
                            )),
                    );
            }
            body = body.child(motion::enter(
                result,
                "revision-result",
                motion::Entrance::Content,
            ));
        } else if state.proposal.is_some() {
            body = body.child(label("输入或范围已更改，请重新预览。", BODY, p.warn));
        }
        body
    }

    fn compare_events(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let state = &self.model.editing;
        let mut body = col().flex_none().gap_3();
        if let Some(r) = &state.report {
            let event = selected_event(r);
            let changes = r["changes"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            body = body.child(label(
                format!(
                    "任务 {}  ·  事件 #{}  ·  {} 项改动",
                    display(&event["task_id"]),
                    event["id"],
                    changes.len()
                ),
                13.,
                p.muted,
            ));
            let evidence =
                workflow_evidence(event["kind"].as_str().unwrap_or_default(), &event["data"]);
            if !evidence.is_empty() {
                let title = if event["kind"] == "workflow_suggestion" {
                    suggestion_label(
                        state
                            .events
                            .iter()
                            .find(|e| event["task_id"] == e.task && event["id"] == e.id)
                            .and_then(|e| e.suggestion_current),
                    )
                } else {
                    "执行记录"
                };
                body = body
                    .child(heading(title, 14., p))
                    .child(label(evidence, BODY, p.ink).flex_none());
            }
            if !r["evidence"].is_null() {
                body = body.child(label(
                    format!("关联触发事件 #{}", r["source"]["id"]),
                    12.,
                    p.muted,
                ));
            }
            for c in changes {
                body = body.child(diff(
                    p,
                    display(&c["path"]),
                    display(&c["before"]),
                    display(&c["after"]),
                ));
            }
            if r["replay"]["changed"] == true {
                body = body.child(diff(
                    p,
                    "触发结果".into(),
                    display(&r["replay"]["before"]),
                    display(&r["replay"]["after"]),
                ));
            } else if r["replay"]["changed"] == false {
                body = body.child(label("本次事件的触发结果没有变化。", BODY, p.muted));
            }
            if !same_version(r, &state.events) {
                body = body.child(label(
                    "历史版本与当前模板不一致，只能查看对比。",
                    13.,
                    p.warn,
                ));
            } else if !changes.is_empty() {
                body = body
                    .child(label(
                        "应用会更新已保存的工作流定义，供新任务使用。",
                        13.,
                        p.muted,
                    ))
                    .child(row().justify_end().child(action(
                        cx,
                        button("history-apply", "应用到已保存模板", p, true),
                        Action::Editing(History::Apply),
                    )));
            }
        } else {
            body = body.child(label(
                "选择项目事件，查看当前草稿会怎样改变当时的触发结果。",
                13.,
                p.muted,
            ));
            if state.events.is_empty() {
                body = body.child(label("当前项目还没有可对比的工作流事件。", 14., p.ink));
            }
            for (i, e) in state.events.iter().enumerate() {
                let kind = match e.kind.as_str() {
                    "workflow_hook" => "触发规则",
                    "workflow_hook_result" => "执行结果",
                    "workflow_hook_feedback" => "规则反馈",
                    "workflow_suggestion" => suggestion_label(e.suggestion_current),
                    "workflow_engine_handoff" => "任务交接",
                    other => other,
                };
                body = body.child(
                    row()
                        .flex_none()
                        .pb_3()
                        .border_b_1()
                        .border_color(p.line)
                        .gap_3()
                        .child(
                            col()
                                .min_w_0()
                                .flex_1()
                                .child(heading(e.title.clone(), 14., p))
                                .child(label(
                                    format!(
                                        "#{id}  ·  {kind}  ·  {version}",
                                        id = e.id,
                                        version = if e.same_definition {
                                            "当前版本"
                                        } else {
                                            "其他版本"
                                        }
                                    ),
                                    12.,
                                    p.muted,
                                )),
                        )
                        .child(action(
                            cx,
                            button(format!("compare-{i}"), "对比草稿", p, false),
                            Action::Editing(History::Compare(i)),
                        )),
                );
            }
        }
        body
    }
}

fn scope_name(d: &Design, target: &Target) -> String {
    match target {
        Target::Workflow => "整个工作流".into(),
        Target::Role(id) => format!("{}  ·  @{id}", d.label(id)),
        Target::Call(a, b) => format!("{} → {}  ·  委派时机", d.label(a), d.label(b)),
        Target::Missing => "原范围已失效，请重新选择".into(),
    }
}
fn footer(cx: &Context<Desktop>, p: Palette, title: &'static str) -> Div {
    row()
        .pt_3()
        .border_t_1()
        .border_color(p.line)
        .gap_2()
        .child(grow())
        .child(edit(
            cx,
            button("builder-cancel", "取消", p, false),
            Edit::Dismiss,
        ))
        .child(edit(
            cx,
            button("builder-apply", title, p, true),
            Edit::Apply,
        ))
}
fn display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}
fn diff(p: Palette, title: String, before: String, after: String) -> Div {
    let mut change = col()
        .gap_2()
        .flex_none()
        .pt_3()
        .border_t_1()
        .border_color(p.line)
        .child(heading(title, 14., p));
    for (prefix, value, color) in [("−", before, p.danger), ("+", after, p.ok)] {
        if !value.is_empty() {
            change = change.child(
                row()
                    .items_start()
                    .gap_2()
                    .flex_none()
                    .when(p.experimental, |s| {
                        s.border_l_2().border_color(color).py_1()
                    })
                    .child(
                        label(prefix, BODY, color)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_center()
                            .w(px(18.))
                            .flex_none(),
                    )
                    .child(label(value, BODY, p.ink).flex_1().min_w_0()),
            );
        }
    }
    change
}
