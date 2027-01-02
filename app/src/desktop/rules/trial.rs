use super::*;

fn status_name(status: &str) -> &str {
    match status {
        "pending" => "待开始",
        "running" => "进行中",
        "completed" => "已完成",
        "succeeded" => "成功",
        "candidate" => "已返回候选",
        "failed" => "失败",
        "cancelled" => "已取消",
        _ => status,
    }
}

fn event_summary(d: &Design, probe: &Probe) -> String {
    let mut parts = vec![event_name(probe.event).to_owned()];
    if !probe.id.is_empty() {
        parts.push(d.label(&probe.id).to_owned());
    }
    if probe.event.tool() {
        parts.push(rules::tool_label(&probe.tool));
        if let Some(target) = &probe.target {
            parts.push(format!("委派给 {}", d.label(target)));
        }
    }
    parts.push(status_name(probe.status).into());
    parts.join(" · ")
}

fn action_preview(d: &Design, h: &Hook, probe: &Probe) -> String {
    let item = rules::raw(d, h);
    if h.handler == rules::SEND {
        let recipient = item["recipient"].as_str().unwrap_or_default();
        let message = item["message"].as_str().unwrap_or_default();
        let mut preview = format!("发送给 {}\n{message}", d.label(recipient));
        let fields = rules::fields(h.event, &h.tool);
        for key in item["fields"].as_array().into_iter().flatten() {
            if let Some(field) = fields.iter().find(|field| *key == field.key)
                && let Some(value) = probe.actual(&field.key)
            {
                preview.push_str(&format!("\n{} · {}", field.label, field.display(d, &value)));
            }
        }
        if item["forward_result"] == true {
            for field in fields {
                if field.is_result()
                    && let Some(value) = probe.actual(&field.key)
                {
                    preview.push_str(&format!("\n{} · {}", field.label, field.display(d, &value)));
                }
            }
        }
        return preview;
    }
    if let Some(id) = h.handler.strip_prefix("agent:")
        && h.asynchronous
        && rules::fork_allowed(h.event)
    {
        let question = if h.prompt.is_empty() {
            "沿用角色指令"
        } else {
            &h.prompt
        };
        let settings =
            editor::fork_settings(d, id, item["model"].as_str(), item["thinking"].as_str());
        return format!("向 {} 分叉提问一次\n{settings}\n{question}", d.label(id));
    }
    rules::action(d, &h.handler)
}

impl Desktop {
    pub(super) fn trial(
        &mut self,
        d: &Design,
        probe: &Probe,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let d = probe.temp.as_deref().unwrap_or(d);
        let p = self.palette;
        let mut input = scroll("trial-input")
            .when(p.experimental, |v| v.bg(p.bg).px_3())
            .min_w_0()
            .gap(px(8.))
            .child(section_title("事件来源", p))
            .child(choices(d, &probe.id, true, p, cx))
            .child(head("触发时机", p).mt(px(8.)))
            .child(events(probe.event, Some(probe.id.is_empty()), p, cx));
        input = input
            .child(
                head(
                    if probe.event == Event::AfterTool {
                        "执行结果"
                    } else {
                        "事件状态"
                    },
                    p,
                )
                .mt(px(8.)),
            )
            .child(wrap().children(probe.event.statuses().iter().map(|&s| {
                chip(
                    cx,
                    p,
                    s,
                    status_name(s).to_owned(),
                    s == probe.status,
                    Cmd::Status(s),
                )
            })));
        if probe.event.tool() {
            input = input.child(tools(
                d,
                probe.event,
                &probe.tool,
                probe.target.as_deref(),
                true,
                p,
                cx,
            ));
            let fields = probe.fields();
            input = input
                .child(section_title("模拟数据", p).mt(px(8.)))
                .child(label(
                    if probe.event == Event::AfterTool && probe.status != "succeeded" {
                        "失败或取消时没有成功回执。未填写的字段视为缺失。"
                    } else {
                        "未填写的字段视为缺失。"
                    },
                    CAPTION,
                    p.muted,
                ))
                .child(field_picker(&fields, p, |field| {
                    let mut text = field.field.label.clone();
                    if let Some(value) = probe.samples.get(&field.key) {
                        text.push_str(&format!(" · {}", field.display(d, value)));
                    }
                    chip(
                        cx,
                        p,
                        format!("trial-{}", field.key),
                        text,
                        probe.field == field.key,
                        Cmd::TrialField(field.key.clone()),
                    )
                }));
            if let Some(f) = fields.iter().find(|f| f.key == probe.field) {
                if p.experimental {
                    input = input.child(
                        head(f.field.label.clone(), p)
                            .bg(p.panel)
                            .p_2()
                            .border_l_4()
                            .border_color(p.accent_fill),
                    );
                }
                let options = f.options(d);
                if options.is_empty() {
                    let mixed = f.field.has_integer_alternative();
                    input = input
                        .child(self.field(rules::TRIAL, "输入预览值", false, window, cx))
                        .child(act(
                            cx,
                            button(
                                "trial-apply",
                                if mixed {
                                    "按文字预览"
                                } else {
                                    "应用预览值"
                                },
                                p,
                                false,
                            ),
                            Cmd::TrialApply { as_integer: false },
                        ));
                    if mixed {
                        input = input.child(act(
                            cx,
                            button("trial-apply-integer", "按数字预览", p, false),
                            Cmd::TrialApply { as_integer: true },
                        ));
                    }
                } else {
                    let selected = probe.samples.get(&f.key).map(|value| {
                        value
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| value.to_string())
                    });
                    input = input.child(wrap().children(options.into_iter().map(|(v, t)| {
                        chip(
                            cx,
                            p,
                            format!("trial-value-{v}"),
                            t,
                            selected.as_ref() == Some(&v),
                            Cmd::TrialSet(v),
                        )
                    })));
                }
                input = input.child(act(
                    cx,
                    button("trial-clear", "清除此值", p, false),
                    Cmd::TrialSet(String::new()),
                ));
            }
        }
        let mut result = scroll("trial-result")
            .when(p.experimental, |v| v.px_3())
            .min_w_0()
            .gap(px(8.))
            .border_l_1()
            .border_color(p.line)
            .child(section_title(
                if probe.temp.is_some() {
                    "匹配结果 · 含未应用修改"
                } else {
                    "匹配结果 · 当前草稿"
                },
                p,
            ));
        match probe.report(d) {
            Err(error) => {
                result = result.child(
                    label(format!("{error:#}"), 13., p.danger)
                        .when(p.experimental, |s| s.bg(p.soft).p_2().flex_none()),
                )
            }
            Ok(report) => {
                let steps = report["steps"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let hits = steps.iter().filter(|s| s["matched"] == true).count();
                let mut record = vec![event_summary(d, probe)];
                for field in probe.fields() {
                    if let Some(value) = probe.samples.get(&field.key) {
                        record.push(format!("{} · {}", field.label, field.display(d, value)));
                    }
                }
                let skipped = steps.len() - hits;
                result = result.child(if p.experimental {
                    signal(p, if hits > 0 { p.ok } else { p.line })
                        .child(
                            wrap()
                                .gap_3()
                                .child(
                                    label(format!("{hits} 条命中"), 18., p.ok)
                                        .italic()
                                        .font_weight(FontWeight::BLACK),
                                )
                                .child(head(format!("{skipped} 条跳过"), p)),
                        )
                        .child(label(record[0].clone(), CAPTION, p.muted))
                } else {
                    label(format!("{hits} 条命中 · {skipped} 条跳过"), 14., p.ink)
                });
                if steps.is_empty() {
                    record.push("没有声明规则".into());
                    result = result.child(label(
                        "该来源和时机没有声明规则。角色之间不会继承规则。",
                        13.,
                        p.muted,
                    ));
                }
                let catalog = groups(d);
                for step in steps {
                    let matched = step["matched"] == true;
                    let index = step["index"].as_u64().unwrap_or_default() as usize;
                    let found = catalog.iter().find_map(|g| {
                        g.hooks
                            .iter()
                            .find(|h| {
                                rules::scope(h) == probe.id
                                    && h.event == probe.event
                                    && h.index == index
                            })
                            .map(|h| (g, h))
                    });
                    let name = found.map(|(g, _)| g.name.as_str()).unwrap_or_default();
                    let handler = step["handler"].as_str().unwrap_or_default();
                    let reason = if matched {
                        format!(
                            "命中 · 顺序 {} · {}",
                            step["order"],
                            execution_mode(step["wait"] == false)
                        )
                    } else if let Some((_, h)) = found
                        && h.event.tool()
                        && h.tool != probe.tool
                    {
                        format!("跳过 · 仅匹配 {}", rules::tool_label(&h.tool))
                    } else if let Some((_, h)) = found
                        && let Some(id) = target(d, h)
                        && Some(id) != probe.target.as_deref()
                    {
                        format!("跳过 · 仅委派给 {} 时触发", d.label(id))
                    } else if probe.status == "cancelled" {
                        "跳过 · 取消时不执行此动作".into()
                    } else if probe.status == "failed" && probe.event == Event::AfterTool {
                        if step["async"] == true
                            && handler.starts_with("agent:")
                            && found.is_some_and(|(_, h)| h.prompt.is_empty())
                        {
                            "跳过 · 失败时分叉提问需要明确填写问题".into()
                        } else if step["async"] == true
                            && (handler.starts_with("agent:")
                                || matches!(handler, rules::SEND | rules::LOCAL))
                        {
                            "跳过 · 需要明确匹配失败并满足其他条件".into()
                        } else {
                            "跳过 · 调用失败时不执行此检查".into()
                        }
                    } else if probe.status == "failed" {
                        "跳过 · 失败时不执行此动作".into()
                    } else {
                        "跳过 · 条件未满足或预览数据缺失".into()
                    };
                    record.push(format!("{name} · {reason}"));
                    let mut detail = if p.experimental {
                        signal(p, if matched { p.ok } else { p.line })
                    } else {
                        section().child(divider(p))
                    }
                    .child(
                        row()
                            .gap_2()
                            .child(glyph(
                                if matched {
                                    "circle-check"
                                } else {
                                    "circle-dashed"
                                },
                                16.,
                                if matched { p.ok } else { p.muted },
                            ))
                            .when(p.experimental, |s| s.child(ordinal(index, p)))
                            .child(head(name.to_owned(), p).flex_1().min_w_0()),
                    )
                    .child(label(
                        reason,
                        12.,
                        if matched { p.ok } else { p.muted },
                    ));
                    if let Some((_, h)) = found {
                        if h.tool == probe.tool && h.event.tool() {
                            let fields = rules::fields(h.event, &h.tool);
                            let matcher = &rules::raw(d, h)["matcher"];
                            if let Some(conditions) = matcher["conditions"].as_array() {
                                detail = detail.child(label(
                                    if matcher["mode"] == "any" {
                                        "任一满足"
                                    } else {
                                        "全部满足"
                                    },
                                    CAPTION,
                                    p.muted,
                                ));
                                for condition in conditions {
                                    let text = rules::condition_text(d, &fields, condition);
                                    let actual = fields
                                        .iter()
                                        .find(|field| field.supports(condition))
                                        .and_then(|field| {
                                            probe.actual(&field.key).map(|v| field.display(d, &v))
                                        })
                                        .unwrap_or_else(|| "未提供".into());
                                    detail = detail.child(label(
                                        format!("{text}，实际为{actual}"),
                                        CAPTION,
                                        p.ink,
                                    ));
                                }
                            }
                        }
                        let action = if matched {
                            action_preview(d, h, probe)
                        } else {
                            rules::action(d, handler)
                        };
                        detail =
                            detail
                                .child(label(action, CAPTION, p.muted).when(p.experimental, |s| {
                                    s.bg(p.card).p_2().text_color(p.ink)
                                }));
                    }
                    result = result.child(enter(
                        detail,
                        (
                            if matched {
                                "trial-hit"
                            } else {
                                "trial-skipped"
                            },
                            index,
                        ),
                        Entrance::Row,
                    ));
                }
                if probe.field.is_empty() {
                    result = result.child(act(
                        cx,
                        button("record-trial", "记录本次模拟", p, false),
                        Cmd::RecordTrial(record.join("\n")),
                    ));
                }
                if hits > 0 {
                    result = result.child(label(
                        "按声明顺序匹配。实际执行时，需要等待结果的检查可能阻止后续动作或要求修改。",
                        12.,
                        p.muted,
                    ));
                }
            }
        }
        if !probe.history.is_empty() {
            result = result
                .child(divider(p))
                .child(section_title("模拟记录 · 仅本次窗口", p));
            for summary in &probe.history {
                result = result
                    .child(label(summary.clone(), CAPTION, p.ink))
                    .child(divider(p));
            }
        }
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .child(input)
            .child(result)
    }
}
