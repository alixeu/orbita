use super::*;

pub(in crate::desktop) fn thinking_label(level: &str) -> &str {
    match level {
        "off" => "关闭",
        "minimal" => "最低",
        "low" => "低",
        "medium" => "中",
        "high" => "高",
        "xhigh" => "极高",
        _ => level,
    }
}

pub(in crate::desktop) fn fork_settings(
    d: &Design,
    id: &str,
    model: Option<&str>,
    thinking: Option<&str>,
) -> String {
    let role = d.role(id);
    let model = model
        .or_else(|| role["model"].as_str())
        .unwrap_or("默认模型");
    let thinking = thinking
        .or_else(|| role["thinking"].as_str())
        .map(thinking_label)
        .unwrap_or("默认");
    format!("分叉模型 · {model} · 思考强度 {thinking}")
}

fn data(event: Event, handler: &str, asynchronous: bool, p: Palette) -> Div {
    let (available, conditional, excluded) = match event {
        Event::BeforeWorkflow => (
            "任务标识、入口角色与冻结的工作流版本。",
            "任务简报由宿主按处理方式提供。",
            "尚无来源会话，不能采样。没有角色回复或工具结果。",
        ),
        Event::AfterWorkflow => (
            "结束状态、任务版本与交付记录。",
            "成功结束且有来源会话时才能采样。失败或取消只允许通知。",
            "不会自动合并其他会话，不授予发布或启动新任务的权限。",
        ),
        Event::BeforeAgent => (
            "当前角色、事件来源和版本。",
            "角色简报和材料引用。此时还没有可验证的来源会话。",
            "尚未产生的答复、调用或工具结果。",
        ),
        Event::AfterAgent => (
            "本次返回状态、角色和证据版本。",
            "成功返回时有本次候选。失败或取消只允许通知。",
            "等待子任务不算返回，其他实例的结果不能替代本次证据。",
        ),
        Event::BeforeTool => (
            "来源角色、工具名、调用标识及来源版本。",
            "仅能依据来源记录中已有的参数。",
            "调用前还没有输出。由模型服务提供的网页搜索不会触发本地工具事件。",
        ),
        Event::AfterTool => (
            "来源角色、工具名、调用标识、返回或错误状态。",
            "失败时需明确设置「执行结果 是 失败」。分叉提问还需填写问题。",
            "不能使用后续重试或其他调用的结果。取消时不执行分叉或工具动作。",
        ),
    };
    let read = match handler {
        rules::LOCAL => "命中时写入本地通知记录，仅保存到本地文件。",
        rules::SEND => "发送给已选角色的会话，实际投递以宿主回执为准。",
        "sample" => "只读取触发时冻结的来源会话并附加采样指令。单次请求，无工具或递归 Hook。",
        "github_sync" => "命中后登记同步作业。实际发送取决于项目渠道与授权，登记不代表送达。",
        "run_checks" => "需要真实代码候选和已配置的项目检查。模拟匹配无法证明检查通过。",
        "collect_citations" => "核验链接是否来自本次公开搜索。来源是否支持结论仍需判断。",
        "offer_handoff" => "依据有效结束回执提供用户选择，不自动创建新任务。",
        _ if asynchronous && rules::fork_allowed(event) => {
            "沿用触发时的来源和事件摘要，分叉提问一次，不复制整个来源会话。"
        }
        _ => "独立会话按任务要求、候选摘要和材料引用读取证据，不复制整个父会话。",
    };
    let mut details = section();
    for (title, detail, color) in [
        ("已有数据", available, p.ink),
        ("需满足条件", conditional, p.ink),
        ("不可用", excluded, p.warn),
        ("动作可用", read, p.ink),
    ] {
        details = details.child(
            row()
                .items_start()
                .gap_2()
                .child(label(title, 12., color).w(rems(5.5)).flex_none())
                .child(label(detail, 12., p.muted).flex_1()),
        );
    }
    if asynchronous {
        details = details.child(label(
            "后台动作使用触发时的输入与版本，过期结果不能替代新结果。",
            12.,
            p.muted,
        ));
    }
    details
}

impl Desktop {
    fn condition_editor(
        &mut self,
        d: &Design,
        edit: &Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let fields = edit.fields();
        let mut body = col().gap_2().child(wrap().children(
            [(false, "全部满足"), (true, "任一满足")].map(|(v, t)| {
                chip(
                    cx,
                    p,
                    format!("matcher-{v}"),
                    t,
                    v == edit.any,
                    Cmd::MatchAny(v),
                )
            }),
        ));
        if edit.hook.event == Event::BeforeTool {
            body = body.child(label("调用前只能匹配上下文和调用参数。", 12., p.muted));
        }
        for (i, c) in edit.conditions.iter().enumerate() {
            let field = fields.iter().find(|f| f.supports(c));
            let title = rules::condition_text(d, &fields, c);
            body = body.child(enter(
                row()
                    .gap_2()
                    .pl_2()
                    .rounded(px(CONTROL_RADIUS))
                    .bg(p.well)
                    .when(p.experimental, |s| s.rounded_none().py_1())
                    .child(if p.experimental {
                        ordinal(i, p)
                    } else {
                        label(format!("{:02}", i + 1), CAPTION, p.muted)
                    })
                    .child(
                        label(title, BODY, if field.is_some() { p.ink } else { p.danger })
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(act(
                        cx,
                        icon_button(format!("remove-condition-{i}"), "x", p).aria_label("移除条件"),
                        Cmd::RemoveCondition(i),
                    )),
                ("rule-condition", i),
                Entrance::Row,
            ));
        }
        if edit.conditions.is_empty() {
            body = body.child(
                label("不加条件时，按来源与时机匹配。", CAPTION, p.muted)
                    .when(p.experimental, |s| s.bg(p.panel).p_2()),
            );
        }
        body = body.child(field_picker(&fields, p, |f| {
            chip(
                cx,
                p,
                format!("match-{}", f.key),
                f.field.label.clone(),
                edit.field == f.key,
                Cmd::PickField(f.key.clone()),
            )
        }));
        if let Some(f) = fields.iter().find(|f| f.key == edit.field) {
            let mut compare = if p.experimental {
                signal(p, p.accent_fill).child(head(f.field.label.clone(), p))
            } else {
                section()
            }
            .child(wrap().children(f.ops.iter().map(|op| {
                chip(
                    cx,
                    p,
                    format!("compare-{op}"),
                    rules::operator_label(op),
                    *op == edit.op,
                    Cmd::Compare(op.clone()),
                )
            })));
            let options = f.options(d);
            if options.is_empty() {
                compare = compare.child(self.field(rules::VALUE, "填写比较值", false, window, cx));
            } else {
                compare = compare.child(wrap().children(options.into_iter().map(|(v, t)| {
                    chip(
                        cx,
                        p,
                        format!("compare-value-{v}"),
                        t,
                        edit.value == v,
                        Cmd::SetValue(v),
                    )
                })));
            }
            let mixed = f.field.has_integer_alternative();
            let mut actions = wrap().child(act(
                cx,
                button(
                    "add-condition",
                    if mixed {
                        "按文字添加"
                    } else {
                        "添加条件"
                    },
                    p,
                    false,
                ),
                Cmd::AddCondition { as_integer: false },
            ));
            if mixed {
                actions = actions.child(act(
                    cx,
                    button("add-integer-condition", "按数字添加", p, false),
                    Cmd::AddCondition { as_integer: true },
                ));
            }
            compare = compare.child(actions.child(act(
                cx,
                button("cancel-condition", "取消", p, false),
                Cmd::PickField(String::new()),
            )));
            body = body.child(enter(
                compare,
                SharedString::from(format!("rule-compare-{}", f.key)),
                Entrance::Content,
            ));
        }
        body
    }

    pub(super) fn agent_settings(
        &mut self,
        d: &Design,
        id: &str,
        thinking: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let role = d.role(id);
        let inherited_model = role["model"].as_str().unwrap_or_default();
        let inherited_thinking = role["thinking"]
            .as_str()
            .map(thinking_label)
            .unwrap_or("默认");
        let mut body = scroll("agent-settings-body")
            .child(if p.experimental {
                strip(format!("{} · 模型", d.label(id)), p)
            } else {
                head(format!("{} · 模型", d.label(id)), p)
            })
            .child(label(
                "只用于这条规则的分叉提问。未指定的设置沿用提问对象的角色设置。",
                12.,
                p.muted,
            ))
            .child(self.field(rules::AGENT_MODEL, "留空沿用角色模型", false, window, cx));
        let selected = self.model.value(rules::AGENT_MODEL).trim();
        let editing = &self.model.editing;
        let mut choices = wrap().child(chip(
            cx,
            p,
            "agent-inherit",
            format!(
                "沿用角色 · {}",
                if inherited_model.is_empty() {
                    "默认模型"
                } else {
                    inherited_model
                }
            ),
            selected.is_empty(),
            Cmd::AgentModel(String::new()),
        ));
        for key in editing
            .models
            .keys()
            .chain(
                editing
                    .role_catalog()
                    .into_iter()
                    .flat_map(|c| c.keys())
                    .filter(|k| !editing.models.contains_key(*k)),
            )
            .filter(|key| !key.is_empty())
        {
            choices = choices.child(chip(
                cx,
                p,
                format!("agent-model-{key}"),
                key.clone(),
                selected == key,
                Cmd::AgentModel(key.clone()),
            ));
        }
        let mut levels = wrap().child(chip(
            cx,
            p,
            "agent-default-thinking",
            format!("沿用角色 · {inherited_thinking}"),
            thinking.is_none(),
            Cmd::AgentThinking(None),
        ));
        let options = editing.role_levels(if selected.is_empty() {
            inherited_model
        } else {
            selected
        });
        for level in options {
            levels = levels.child(chip(
                cx,
                p,
                format!("agent-thinking-{level}"),
                thinking_label(level).to_owned(),
                thinking == Some(level.as_str()),
                Cmd::AgentThinking(Some(level.clone())),
            ));
        }
        body = body
            .child(
                wrap()
                    .child(
                        button("agent-load-models", "读取项目模型", p, false).on_click(
                            Desktop::on_click(
                                cx,
                                Action::Editing(crate::model::editing::Command::Models),
                            ),
                        ),
                    )
                    .child(
                        button("agent-capabilities", "读取 Pi 模型与思考强度", p, false).on_click(
                            Desktop::on_click(
                                cx,
                                Action::Editing(crate::model::editing::Command::Discover),
                            ),
                        ),
                    ),
            )
            .child(choices)
            .child(section_title("思考强度", p))
            .child(levels);
        if let Some(t) = thinking.filter(|t| !options.iter().any(|v| v == t)) {
            body = body.child(label(
                format!("当前值 · {t}（尚未确认模型支持）"),
                12.,
                p.warn,
            ));
        }
        if !editing.role_status().is_empty() {
            body = body.child(label(editing.role_status().to_owned(), 12., p.muted));
        }
        div().flex().flex_1().min_h_0().child(body)
    }

    pub(super) fn rule_editor(
        &mut self,
        d: &Design,
        form: Option<&Form>,
        edit: &Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let h = &edit.hook;
        let mut left = scroll("rule-sources").when(p.experimental, |v| v.bg(p.bg).px_3().gap_2());
        if let Some(f) = form {
            left = left
                .child(section_title("Hook 名称 · 全局唯一", p))
                .child(self.field(rules::NAME, "填写规则名称", false, window, cx));
            let mut list = col().gap_1().flex_none().child(
                row()
                    .justify_between()
                    .child(head(format!("触发来源 · {}", f.sources.len()), p))
                    .child(act(
                        cx,
                        button("add-source", "＋ 添加来源", p, false),
                        Cmd::AddSource,
                    )),
            );
            for (i, s) in f.sources.iter().enumerate() {
                let summary = route(d, &s.hook, s.target.as_deref());
                let selected = f.selected == i;
                let mut line = row().gap_1().child(act(
                    cx,
                    ticket_option(row().id(("source", i)), p, selected, p.accent_fill, p.ink)
                        .flex_1()
                        .gap(px(8.))
                        .py(px(6.))
                        .aria_selected(selected)
                        .bg(row_selection(p, selected))
                        .when(p.experimental && !selected, |s| s.bg(p.control))
                        .when(
                            p.experimental
                                && !s.hook.event.global()
                                && d.role(&s.hook.role).is_object(),
                            |v| v.child(avatar(d.face(&s.hook.role), 26.)),
                        )
                        .when(selected && !p.experimental, |row| {
                            row.child(motion::SelectionMark(p.accent))
                        })
                        .child(label(
                            format!("{:02}", i + 1),
                            CAPTION,
                            if selected && p.experimental {
                                p.ink
                            } else {
                                p.muted
                            },
                        ))
                        .child(
                            label(summary, BODY, p.ink)
                                .flex_1()
                                .min_w_0()
                                .when(p.experimental && selected, |v| {
                                    v.font_weight(FontWeight::BOLD)
                                }),
                        ),
                    Cmd::SelectSource(i),
                ));
                if selected && f.sources.len() > 1 {
                    line = line.child(act(
                        cx,
                        icon_button("remove-source", "x", p).aria_label("移除来源"),
                        Cmd::RemoveSource,
                    ));
                }
                list = list.child(line);
            }
            left = left.child(list).child(divider(p));
        }
        let mut trigger = section()
            .child(section_title("01　触发时机", p))
            .child(events(h.event, None, p, cx));
        if !h.event.global() {
            trigger = trigger
                .child(head("来源角色", p))
                .child(choices(d, &edit.id, false, p, cx));
        }
        if h.event.tool() {
            trigger = trigger.child(tools(
                d,
                h.event,
                &h.tool,
                edit.target.as_deref(),
                false,
                p,
                cx,
            ));
        }
        let (siblings, at) = edit.order(d);
        let mut order = row()
            .when(p.experimental, |s| s.bg(p.panel).px_2().min_h(px(32.)))
            .gap_2()
            .child(head("事件内顺序", p))
            .child(div().flex_1());
        if at > 0 {
            order = order.child(act(
                cx,
                icon_button("earlier", "arrow-up", p).aria_label("提前匹配"),
                Cmd::Position(at - 1),
            ));
        }
        order = order.child(label(
            format!("{} / {}", at + 1, siblings.len() + 1),
            13.,
            p.ink,
        ));
        if at < siblings.len() {
            order = order.child(act(
                cx,
                icon_button("later", "arrow-down", p).aria_label("延后匹配"),
                Cmd::Position(at + 1),
            ));
        }
        trigger = trigger.child(order);
        if let Some(next) = siblings.get(at) {
            trigger = trigger.child(label(
                format!("在「{}」之前匹配", rules::action(d, &next.handler)),
                12.,
                p.muted,
            ));
        }
        left = left.child(trigger);
        let mut condition = section()
            .when(!p.experimental, |s| s.child(divider(p)))
            .child(section_title("02　匹配条件", p));
        if h.event.tool() || !edit.conditions.is_empty() {
            condition = condition.child(self.condition_editor(d, edit, window, cx));
        } else {
            condition = condition.child(label("按所选来源与时机匹配。", 12., p.muted));
        }
        left = left.child(enter(
            condition,
            SharedString::from(format!("rule-conditions-{}-{}", h.event.name(), h.tool)),
            Entrance::Content,
        ));
        let fields = edit.fields();
        let mut summary = route(d, h, edit.target.as_deref());
        if !edit.conditions.is_empty() {
            let join = if edit.any { "，或" } else { "，且" };
            let conditions = edit
                .conditions
                .iter()
                .map(|condition| rules::condition_text(d, &fields, condition))
                .collect::<Vec<_>>()
                .join(join);
            summary.push_str(&format!("，当{conditions}时"));
        }
        let action = match h.handler.strip_prefix("agent:") {
            Some(id) if h.asynchronous && rules::fork_allowed(h.event) => {
                format!("向「{}」分叉提问一次", d.label(id))
            }
            Some(id) if !h.asynchronous => format!("等待「{}」独立复核", d.label(id)),
            _ if h.handler == rules::SEND && !edit.recipient.is_empty() => {
                format!("向「{}」发送会话消息", d.label(&edit.recipient))
            }
            _ => rules::action(d, &h.handler),
        };
        let path = if p.experimental {
            signal(p, p.ok)
                .bg(p.bg)
                .child(
                    row()
                        .gap_2()
                        .child(glyph("zap", 16., p.accent))
                        .child(label(summary, BODY, p.ink).flex_1().min_w_0()),
                )
                .child(
                    row()
                        .gap_2()
                        .child(glyph("arrow-down", 16., p.ok))
                        .child(head(action, p).flex_1().min_w_0())
                        .child(
                            label(execution_mode(h.asynchronous), CAPTION, p.ok)
                                .flex_none()
                                .font_weight(FontWeight::BOLD),
                        ),
                )
        } else {
            section()
                .bg(p.well)
                .rounded(px(FIELD_RADIUS))
                .p_3()
                .child(head("当前来源", p))
                .child(label(format!("{summary} → {action}"), BODY, p.ink))
        };
        let mut right = scroll("rule-handler")
            .when(p.experimental, |v| v.px_3().gap_2())
            .border_l_1()
            .border_color(p.line)
            .child(path);
        if let Some(f) = form
            && f.sources.len() > 1
        {
            right = right.child(label(
                if f.compatible() {
                    "所有触发来源共享下方处理方式，修改会同时生效。"
                } else {
                    "同名声明内容不一致。选择一个来源后，可用它的动作、采样指令和执行方式统一整组。"
                },
                12.,
                if f.compatible() { p.muted } else { p.danger },
            ));
        }
        if form.is_some_and(|f| !f.compatible()) {
            right = right.child(act(
                cx,
                button("unify-rule", "按当前来源统一处理方式", p, false),
                Cmd::Unify,
            ));
        }
        let mut modes = edit.choices(d);
        if let Some(f) = form {
            for s in &f.sources {
                let choices = s.choices(d);
                modes.retain(|m| choices.contains(m));
            }
        }
        let mut actions = section().child(section_title("03　执行动作", p));
        let agent = h.handler.strip_prefix("agent:");
        let automatic = h.asynchronous
            && (agent.is_some() || matches!(h.handler.as_str(), rules::SEND | rules::LOCAL));
        let can_fork = rules::fork_allowed(h.event)
            && form.is_none_or(|f| f.sources.iter().all(|s| rules::fork_allowed(s.hook.event)));
        let blocked_question = h.asynchronous
            && agent.is_some()
            && !can_fork
            && !(edit.inherits_agent() && self.model.value(rules::SAMPLE).trim().is_empty());
        let targets = modes
            .iter()
            .filter(|_| !h.asynchronous || can_fork)
            .filter_map(|name| name.strip_prefix("agent:"))
            .collect::<Vec<_>>();
        if automatic {
            let mut kinds = wrap();
            if let Some(&id) = targets.first() {
                kinds = kinds.child(chip(
                    cx,
                    p,
                    "ask-agent",
                    "分叉提问",
                    agent.is_some(),
                    Cmd::Ask(
                        agent
                            .filter(|key| targets.contains(key))
                            .unwrap_or(id)
                            .into(),
                    ),
                ));
            }
            for name in modes
                .iter()
                .filter(|name| matches!(name.as_str(), rules::SEND | rules::LOCAL))
            {
                kinds = kinds.child(chip(
                    cx,
                    p,
                    format!("handler-{name}"),
                    rules::action(d, name),
                    *name == h.handler,
                    Cmd::Handler(name.clone()),
                ));
            }
            actions = actions.child(kinds);
            if !can_fork {
                actions = actions.child(label(
                    rules::FORK_UNAVAILABLE,
                    CAPTION,
                    if blocked_question { p.danger } else { p.warn },
                ));
            }
        } else {
            // A saved check keeps its wait contract, including when retargeting a reviewer.
            actions = actions.child(
                head(rules::action(d, &h.handler), p)
                    .when(p.experimental, |s| s.bg(p.panel).p_2().text_color(p.ok)),
            );
        }
        if agent.is_some() && !targets.is_empty() {
            actions = actions
                .child(head(
                    if h.asynchronous {
                        "提问对象"
                    } else {
                        "复核角色"
                    },
                    p,
                ))
                .child(wrap().children(targets.into_iter().map(|id| {
                    chip(
                        cx,
                        p,
                        format!("ask-{id}"),
                        d.label(id).to_owned(),
                        agent == Some(id),
                        if h.asynchronous {
                            Cmd::Ask(id.into())
                        } else {
                            Cmd::Handler(format!("agent:{id}"))
                        },
                    )
                    .child(avatar(d.face(id), if p.experimental { 26. } else { 18. }))
                })));
        }
        if blocked_question {
            actions = actions.child(label(
                "请调整触发时机或改选其他动作，再模拟或保存。",
                CAPTION,
                p.danger,
            ));
        } else if !modes.contains(&h.handler) {
            actions = actions.child(label(
                "当前动作不适用于全部触发来源，请重新选择。",
                12.,
                p.danger,
            ));
            if automatic {
                actions = actions.child(label(rules::action(d, &h.handler), CAPTION, p.muted));
            }
        } else if h.handler == rules::LOCAL {
            actions = actions
                .child(
                    head("写入本地通知记录", p)
                        .when(p.experimental, |s| s.bg(p.panel).p_2().text_color(p.ok)),
                )
                .child(label(
                    "内置 Bash 脚本只写入本地文件。预览匹配时不会运行脚本。",
                    12.,
                    p.muted,
                ))
                .child(label(
                    "执行后可查看写入结果、审计编号和触发事件。",
                    12.,
                    p.muted,
                ));
        } else if h.handler == rules::SEND {
            actions = actions
                .child(head("接收角色", p))
                .child(
                    wrap().children(d.ids().into_iter().filter(|id| !d.is_web(id)).map(|id| {
                        chip(
                            cx,
                            p,
                            format!("recipient-{id}"),
                            d.label(&id).to_owned(),
                            edit.recipient == id,
                            Cmd::Recipient(id.clone()),
                        )
                        .child(avatar(d.face(&id), if p.experimental { 26. } else { 18. }))
                    })),
                )
                .child(head("消息内容", p))
                .child(self.field(rules::MESSAGE, "填写要发送的消息", true, window, cx));
            let mut fields = fields;
            if let Some(form) = form {
                for source in &form.sources {
                    let available = source.fields();
                    fields.retain(|f| available.iter().any(|other| other.key == f.key));
                }
            }
            actions = actions
                .child(if p.experimental {
                    strip(format!("附带信息 · 已选 {}", edit.attachments.len()), p)
                } else {
                    head("附带信息", p)
                })
                .child(label(
                    "选择要随消息发送的信息。调用时缺失的内容会省略。",
                    CAPTION,
                    p.muted,
                ))
                .child(field_picker(&fields, p, |field| {
                    let active = edit.attachments.contains(&field.key);
                    chip(
                        cx,
                        p,
                        format!("attach-{}", field.key),
                        field.field.label.clone(),
                        active,
                        Cmd::Attach(field.key.clone(), !active),
                    )
                }));
            for (i, key) in edit.attachments.iter().enumerate() {
                if !fields.iter().any(|field| field.key == *key) {
                    actions = actions.child(act(
                        cx,
                        button(
                            format!("remove-unavailable-{i}"),
                            "移除当前不可用的附带信息",
                            p,
                            false,
                        )
                        .text_color(p.danger),
                        Cmd::Attach(key.clone(), false),
                    ));
                }
            }
            if h.event == Event::AfterTool
                && form.is_none_or(|f| f.sources.iter().all(|s| s.hook.event == Event::AfterTool))
            {
                actions = actions.child(chip(
                    cx,
                    p,
                    "forward-result",
                    "附上全部可用结果",
                    edit.forward,
                    Cmd::Forward(!edit.forward),
                ));
            }
            if edit.forward {
                let attached = fields
                    .iter()
                    .filter(|f| f.is_result())
                    .map(|f| f.field.label.as_str())
                    .collect::<Vec<_>>()
                    .join("、");
                if !attached.is_empty() {
                    actions = actions.child(label(
                        format!("附带本次可用的{attached}。"),
                        CAPTION,
                        p.muted,
                    ));
                }
            }
            actions = actions.child(label(
                "接收角色须有唯一可用的其他会话。入队后仍需等待对方处理。",
                CAPTION,
                p.muted,
            ));
        } else if h.asynchronous && agent.is_some() && !can_fork {
            actions = actions.child(head(rules::action(d, &h.handler), p));
        } else if h.asynchronous && h.handler.starts_with("agent:") {
            actions = actions
                .child(label(
                    fork_settings(
                        d,
                        h.handler.trim_start_matches("agent:"),
                        edit.model.as_deref(),
                        edit.thinking.as_deref(),
                    ),
                    12.,
                    p.muted,
                ))
                .child(act(
                    cx,
                    button("agent-settings", "设置分叉模型与思考强度", p, false),
                    Cmd::AgentSettings,
                ))
                .child(section_title("沿用触发上下文，单次提问", p))
                .child(self.field(
                    rules::SAMPLE,
                    if edit.inherits_agent() {
                        "留空沿用已有角色指令"
                    } else {
                        "填写要向该角色提出的问题"
                    },
                    true,
                    window,
                    cx,
                ));
        } else if h.handler == "sample" {
            actions = actions
                .child(section_title("采样指令", p))
                .child(self.field(rules::SAMPLE, "填写检查要求", true, window, cx));
        }
        let execution = if automatic && (agent.is_none() || can_fork) {
            "命中后在后台执行一次，不会再次触发规则。交付检查仍须通过。"
        } else if h.asynchronous {
            "在后台执行，当前步骤可继续。"
        } else {
            "当前步骤须等待处理结果。"
        };
        if !blocked_question {
            actions = actions.child(
                label(execution, CAPTION, p.muted).when(p.experimental, |s| {
                    s.bg(p.panel).p_2().border_l_2().border_color(p.ok)
                }),
            );
        }
        let toggle = menu_option(action_row("expand-data"), p)
            .when(p.experimental, |s| s.bg(p.control).rounded_none())
            .aria_expanded(self.rules.data_expanded)
            .gap(px(6.))
            .child(glyph(
                if self.rules.data_expanded {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                14.,
                p.muted,
            ))
            .child(head("可用数据与限制", p))
            .on_click(cx.listener(|this, _, _, cx| {
                this.rules.data_expanded = !this.rules.data_expanded;
                cx.notify();
            }));
        right = right
            .child(enter(
                actions,
                SharedString::from(format!("rule-action-{}", h.handler)),
                Entrance::Content,
            ))
            .child(divider(p))
            .child(toggle);
        if self.rules.data_expanded {
            right = right.child(enter(
                data(h.event, &h.handler, h.asynchronous, p),
                "rule-data",
                Entrance::Row,
            ));
        }
        if let Some(issue) = rules::delivery_issue(d) {
            right = right.child(label(format!("当前草稿 · {issue}"), 12., p.warn));
        }
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .child(left.min_w_0())
            .child(right.min_w_0())
    }
}
