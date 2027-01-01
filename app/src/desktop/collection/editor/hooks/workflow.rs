use super::*;
use crate::model::studio::Design;
use orbita::workflow::semantics;

fn update(shelf: &mut Shelf, id: &str, change: impl FnOnce(&mut String, &mut Value)) {
    if let HookAction::Workflow { event, rule } = action(shelf, id) {
        change(event, rule)
    }
}

fn picker(
    key: String,
    caption: String,
    choices: Div,
    p: Palette,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> Div {
    let state = window.use_keyed_state(
        SharedString::from(format!("hook-picker-{key}")),
        cx,
        |_, _| false,
    );
    let open = *state.read(cx);
    let mark = if open { "▾" } else { "▸" };
    let header = button(
        format!("hook-expand-{key}"),
        format!("{mark} {caption}"),
        p,
        false,
    )
    .on_click(move |_, _, cx| {
        state.update(cx, |open, cx| {
            *open = !*open;
            cx.notify();
        })
    });
    stack()
        .child(header)
        .when(open, |panel| panel.child(choices))
}

impl Desktop {
    pub(super) fn workflow_fields(
        &mut self,
        id: &str,
        event: &str,
        rule: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let shelf = &self.collection.working;
        let attached: Vec<_> = shelf
            .roles
            .iter()
            .filter(|r| r.hooks.iter().any(|h| h == id))
            .map(|r| r.label_in(shelf))
            .collect();
        let usage = if attached.is_empty() {
            "保存后，在角色页勾选这条规则。".into()
        } else {
            format!("已绑定到{}。在角色页取消勾选可停用。", attached.join("、"))
        };
        let mut content = stack().child(label(
            format!("{usage}只影响今后从角色生成的工作流。"),
            BODY,
            p.muted,
        ));
        let Some(stage) = Event::ALL.into_iter().find(|e| e.name() == event) else {
            return content.child(label("无法识别触发时机，请检查原规则。", BODY, p.warn));
        };
        let mut roles = json!({});
        for r in &shelf.roles {
            roles[&r.id] = json!({"name":r.label_in(shelf)});
        }
        let design = Design::new(json!({"roles":roles}));
        let handler = rule["handler"].as_str().unwrap_or_default();
        let tool = rule["tool"].as_str().unwrap_or_default();
        let when = match stage {
            Event::BeforeWorkflow => "工作流开始前",
            Event::BeforeAgent => "角色开始前",
            Event::BeforeTool => "调用工具前",
            Event::AfterTool => "调用工具后",
            Event::AfterAgent => "角色提交时",
            Event::AfterWorkflow => "工作流结束后",
        };
        content = content.child(title("触发时机", p));
        let editable = rule["async"] == true
            && (!stage.tool() || rules::trigger_allowed(tool, stage))
            && (matches!(handler, rules::SEND | rules::LOCAL | "sample")
                || handler.starts_with("agent:"));
        if editable && stage.tool() {
            let mut times = options();
            for (next, name) in [
                (Event::BeforeTool, "调用工具前"),
                (Event::AfterTool, "调用工具后"),
            ] {
                times = times.child(self.hook_choice(
                    name,
                    name,
                    next == stage,
                    cx,
                    move |this, id| {
                        update(&mut this.collection.working, id, |event, _| {
                            *event = next.name().into()
                        })
                    },
                ));
            }
            let mut tools = options();
            for name in config::local_tool_names()
                .iter()
                .filter(|name| rules::trigger_allowed(name, stage))
            {
                tools = tools.child(self.hook_choice(
                    name,
                    &rules::tool_label(name),
                    tool == name,
                    cx,
                    move |this, id| {
                        update(&mut this.collection.working, id, |_, rule| {
                            rule["tool"] = json!(name)
                        })
                    },
                ));
            }
            let trigger = picker(
                format!("{id}-trigger"),
                format!("触发工具 · {}", rules::tool_label(tool)),
                tools,
                p,
                window,
                cx,
            );
            content = content.child(times).child(trigger).child(label(
                "只有角色获准并实际调用该工具时才会触发。",
                CAPTION,
                p.muted,
            ));
        } else {
            let trigger = if stage.tool() {
                format!("{when} · {}", rules::tool_label(tool))
            } else {
                when.into()
            };
            content = content.child(label(trigger, BODY, p.ink));
        }
        if let Some(target) = rule["target"].as_str() {
            let name = shelf
                .roles
                .iter()
                .find(|r| r.id == target)
                .map(|r| r.label_in(shelf))
                .unwrap_or_else(|| "角色不可用".into());
            content = content.child(label(format!("仅委派给{name}时触发"), BODY, p.muted));
            if tool != "delegate_task" {
                content = content.child(label(
                    "委派对象限制仅适用于委派任务，请切回委派任务或取消限制。",
                    BODY,
                    p.warn,
                ));
            }
            if editable {
                content = content.child(self.hook_choice(
                    "clear-target",
                    "取消委派对象限制",
                    false,
                    cx,
                    |this, id| {
                        update(&mut this.collection.working, id, |_, rule| {
                            rule.as_object_mut().unwrap().remove("target");
                        })
                    },
                ));
            }
        }
        let fields = rules::fields(stage, tool);
        let conditions = rule["matcher"]["conditions"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        content = content.child(title("匹配条件", p));
        if conditions.is_empty() {
            content = content.child(label("每次触发都执行", BODY, p.muted));
        } else {
            let mut modes = options();
            for (mode, name) in [("all", "满足全部条件"), ("any", "满足任一条件")] {
                let selected = (rule["matcher"]["mode"] == "any") == (mode == "any");
                if editable {
                    modes =
                        modes.child(self.hook_choice(mode, name, selected, cx, move |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                rule["matcher"]["mode"] = json!(mode)
                            })
                        }));
                } else if selected {
                    modes = modes.child(label(name, BODY, p.ink));
                }
            }
            content = content.child(modes);
        }
        for (i, condition) in conditions.iter().enumerate() {
            if !editable {
                content = content.child(label(
                    rules::condition_text(&design, &fields, condition),
                    BODY,
                    p.ink,
                ));
                continue;
            }
            let mut line = stack().p_2().rounded(px(8.)).bg(p.well);
            let remove = self.hook_choice(
                &format!("remove-{i}"),
                "移除条件",
                false,
                cx,
                move |this, id| {
                    update(&mut this.collection.working, id, |_, rule| {
                        let list = rule["matcher"]["conditions"].as_array_mut().unwrap();
                        list.remove(i);
                        if list.is_empty() {
                            rule.as_object_mut().unwrap().remove("matcher");
                        }
                    })
                },
            );
            if let Some(f) = fields.iter().find(|f| condition["field"] == f.key) {
                line = line.child(title(&f.label, p));
                let mut ops = options();
                for op in &f.ops {
                    let value = op.clone();
                    ops = ops.child(self.hook_choice(
                        &format!("op-{i}-{op}"),
                        rules::operator_label(op),
                        condition["op"] == *op,
                        cx,
                        move |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                rule["matcher"]["conditions"][i]["op"] = json!(value)
                            })
                        },
                    ));
                }
                line = line.child(ops);
                let choices = f.options(&design);
                if choices.is_empty() && f.field.editor != semantics::Editor::Role {
                    let value = &condition["value"];
                    let text = value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string());
                    let field = f.field;
                    let mixed = field.has_integer_alternative();
                    if mixed {
                        let mut kinds = options();
                        for (kind, label, next) in [
                            ("text", "按文字", Some(Value::String(text.clone()))),
                            ("integer", "按数字", field.integer_alternative(&text)),
                        ] {
                            let Some(next) = next else { continue };
                            kinds = kinds.child(self.hook_choice(
                                &format!("matcher-kind-{i}-{kind}"),
                                label,
                                value == &next,
                                cx,
                                move |this, id| {
                                    update(&mut this.collection.working, id, |_, rule| {
                                        rule["matcher"]["conditions"][i]["value"] = next.clone();
                                    })
                                },
                            ));
                        }
                        line = line.child(kinds);
                    }
                    let number =
                        matches!(field.schema["type"].as_str(), Some("integer" | "number"));
                    line = line.child(self.asset_text(
                        &format!("matcher-{i}-{}", f.key),
                        &text,
                        "填写比较值",
                        false,
                        window,
                        cx,
                        move |s, id, text| {
                            update(s, id, |_, rule| {
                                let current = &mut rule["matcher"]["conditions"][i]["value"];
                                *current = if mixed && current.is_number() {
                                    field
                                        .integer_alternative(&text)
                                        .unwrap_or(Value::String(text))
                                } else if number {
                                    text.trim()
                                        .parse()
                                        .map(Value::Number)
                                        .unwrap_or(Value::String(text))
                                } else {
                                    Value::String(text)
                                };
                            })
                        },
                    ));
                } else {
                    let mut values = options();
                    for (raw, name) in choices {
                        let Ok(value) = f.parse(&raw) else { continue };
                        values = values.child(self.hook_choice(
                            &format!("value-{i}-{raw}"),
                            &name,
                            condition["value"] == value,
                            cx,
                            move |this, id| {
                                update(&mut this.collection.working, id, |_, rule| {
                                    rule["matcher"]["conditions"][i]["value"] = value.clone()
                                })
                            },
                        ));
                    }
                    line = line.child(values);
                }
                if !f.supports(condition) {
                    line = line.child(label("请检查比较值。", CAPTION, p.warn));
                }
            } else {
                line = line.child(label(
                    "当前工具或时机无法读取此字段，请移除条件或切回原设置。",
                    BODY,
                    p.warn,
                ));
            }
            content = content.child(line.child(remove));
        }
        if editable && stage.tool() && conditions.len() < 16 {
            content = content.child(title("添加条件", p));
            for group in ["上下文", "调用参数", "执行结果"] {
                let mut choices = options();
                let mut available = false;
                for f in fields.iter().filter(|f| f.group == group) {
                    available = true;
                    let value = f
                        .options(&design)
                        .first()
                        .and_then(|(raw, _)| f.parse(raw).ok())
                        .unwrap_or(json!(""));
                    let condition = json!({"field":f.key,"op":f.ops[0],"value":value});
                    choices = choices.child(self.hook_choice(
                        &format!("add-{}", f.key),
                        &f.field.label,
                        false,
                        cx,
                        move |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                if rule.get("matcher").is_none() {
                                    rule["matcher"] = json!({"mode":"all","conditions":[]});
                                }
                                rule["matcher"]["conditions"]
                                    .as_array_mut()
                                    .unwrap()
                                    .push(condition.clone());
                            })
                        },
                    ));
                }
                if available {
                    content = content.child(picker(
                        format!("{id}-conditions-{group}"),
                        group.into(),
                        choices,
                        p,
                        window,
                        cx,
                    ));
                }
            }
        }
        content = content.child(title("执行动作", p));
        if editable {
            let Ok(catalog) = semantics::catalog() else {
                return content.child(label("无法读取工具目录。", BODY, p.warn));
            };
            let preset = semantics::local_notification();
            if handler == "sample"
                || (handler.starts_with("agent:") && rule.get("prompt").is_none())
            {
                content = content.child(label(
                    format!("当前动作 · {}", rules::action(&design, handler)),
                    BODY,
                    p.ink,
                ));
            }
            let mut actions = options();
            for (name, kind, next, caption) in [
                (
                    "thread_send",
                    semantics::Action::ThreadSend,
                    rules::SEND,
                    "发送会话消息",
                ),
                (
                    preset.id,
                    semantics::Action::NotifyLocal,
                    rules::LOCAL,
                    preset.label,
                ),
            ] {
                if catalog.get(name).and_then(|t| t.action) != Some(kind)
                    || (next == rules::SEND && !stage.tool())
                    || (next == rules::LOCAL && !preset.host_events.contains(&event))
                {
                    continue;
                }
                actions = actions.child(self.hook_choice(
                    next,
                    caption,
                    handler == next,
                    cx,
                    move |this, id| {
                        update(&mut this.collection.working, id, |_, rule| {
                            if rule["handler"] != next {
                                set_action(rule, next);
                                rule["recipient"] =
                                    json!(if next == rules::LOCAL { "local" } else { "" });
                                if next == rules::SEND {
                                    rule["message"] = json!("");
                                }
                            }
                        })
                    },
                ));
            }
            content = content.child(actions);
            if rules::fork_allowed(stage) {
                let mut agents = options();
                let mut has_agent = false;
                for r in &self.collection.working.roles {
                    if r.hooks.iter().any(|h| h == id) {
                        continue;
                    }
                    has_agent = true;
                    let next = format!("agent:{}", r.id);
                    agents = agents.child(self.hook_choice(
                        &format!("fork-{}", r.id),
                        &r.label_in(&self.collection.working),
                        handler == next && rule["prompt"].is_string(),
                        cx,
                        move |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                if rule["handler"] != next || rule.get("prompt").is_none() {
                                    let prompt =
                                        rule["prompt"].as_str().unwrap_or_default().to_owned();
                                    set_action(rule, &next);
                                    rule["prompt"] = json!(prompt);
                                }
                            })
                        },
                    ));
                }
                content = content
                    .child(title("或沿用当前上下文，向另一位角色分叉提问", p))
                    .child(agents);
                if !has_agent {
                    content = content.child(label("请先创建另一位角色。", CAPTION, p.muted));
                }
            }
            content = content.child(label(
                "命中后在后台执行一次，不作为批准依据。生成工作流时请选入引用的角色。",
                CAPTION,
                p.muted,
            ));
            if handler == rules::SEND {
                let mut recipients = options();
                for r in &self.collection.working.roles {
                    let rid = r.id.clone();
                    recipients = recipients.child(self.hook_choice(
                        &format!("recipient-{rid}"),
                        &r.label_in(&self.collection.working),
                        rule["recipient"] == rid,
                        cx,
                        move |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                rule["recipient"] = json!(rid)
                            })
                        },
                    ));
                }
                content = content
                    .child(title("接收角色", p))
                    .child(recipients)
                    .child(self.asset_text(
                        "workflow-message",
                        rule["message"].as_str().unwrap_or_default(),
                        "填写消息",
                        true,
                        window,
                        cx,
                        |s, id, text| update(s, id, |_, rule| rule["message"] = json!(text)),
                    ))
                    .child(title("随消息附带字段", p));
                let selected = rule["fields"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                for group in ["上下文", "调用参数", "执行结果"] {
                    let mut attachments = options();
                    let mut available = false;
                    let mut chosen = Vec::new();
                    for f in fields.iter().filter(|f| f.group == group) {
                        available = true;
                        let key = f.key.clone();
                        if selected.iter().any(|v| v == &key) {
                            chosen.push(f.field.label.as_str());
                        }
                        attachments = attachments.child(self.hook_choice(
                            &format!("attach-{key}"),
                            &f.label,
                            selected.iter().any(|v| v == &key),
                            cx,
                            move |this, id| {
                                update(&mut this.collection.working, id, |_, rule| {
                                    if rule.get("fields").is_none() {
                                        rule["fields"] = json!([]);
                                    }
                                    let list = rule["fields"].as_array_mut().unwrap();
                                    if let Some(i) = list.iter().position(|v| v == &key) {
                                        list.remove(i);
                                    } else {
                                        list.push(json!(key));
                                    }
                                    if list.is_empty() {
                                        rule.as_object_mut().unwrap().remove("fields");
                                    }
                                })
                            },
                        ));
                    }
                    if available {
                        content = content.child(picker(
                            format!("{id}-attachments-{group}"),
                            format!("{group} · 已选 {}", chosen.len()),
                            attachments,
                            p,
                            window,
                            cx,
                        ));
                        if !chosen.is_empty() {
                            content = content.child(label(chosen.join("、"), CAPTION, p.muted));
                        }
                    }
                }
                if selected
                    .iter()
                    .any(|key| !fields.iter().any(|f| key == &f.key))
                {
                    content = content.child(self.hook_choice(
                        "clear-fields",
                        "部分字段不可用，清空附带字段",
                        false,
                        cx,
                        |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                rule.as_object_mut().unwrap().remove("fields");
                            })
                        },
                    ));
                }
                let forwarded = rule["forward_result"] == true;
                let can_forward = stage == Event::AfterTool
                    && catalog.get("thread_send").and_then(|t| t.action)
                        == Some(semantics::Action::ThreadSend)
                    && fields.iter().any(rules::FieldChoice::is_result)
                    && self
                        .collection
                        .working
                        .roles
                        .iter()
                        .any(|role| rule["recipient"] == role.id);
                if can_forward || forwarded {
                    let caption = if can_forward {
                        "随附执行结果"
                    } else {
                        "当前无法随附结果，点击取消"
                    };
                    let toggle = self.hook_choice(
                        "forward-result",
                        caption,
                        forwarded,
                        cx,
                        move |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                if forwarded {
                                    rule.as_object_mut().unwrap().remove("forward_result");
                                } else {
                                    rule["forward_result"] = json!(true);
                                }
                            })
                        },
                    );
                    content = content.child(toggle).child(label(
                        "仅附执行状态和经核验的回执字段，可能包含任务或会话编号。不会转发文件内容、命令输出或原始响应。发送前会核验权限与接收会话。",
                        CAPTION,p.muted,
                    ));
                }
                if rule["recipient"] == ""
                    || rule["message"].as_str().is_none_or(|m| m.trim().is_empty())
                {
                    return content.child(label(
                        "请选择接收角色并填写消息。入队后仍需等待对方处理。",
                        BODY,
                        p.warn,
                    ));
                }
            } else if handler == rules::LOCAL {
                content = content.child(label(
                    "内置脚本仅将本地标记和触发时机写入 notification-*.txt，执行状态可在回执中核对。不会弹出系统通知或向外发送消息。",
                    BODY,
                    p.muted,
                ));
            }
        } else {
            content = content
                .child(label(rules::action(&design, handler), BODY, p.ink))
                .child(label(
                    if rule["async"] == true {
                        "沿用已有后台动作，不作为批准依据。"
                    } else {
                        "工作流会等待这项处理完成。请在工作流编辑器中调整检查与复核。"
                    },
                    BODY,
                    p.muted,
                ));
        }
        if let Some(prompt) = rule["prompt"].as_str() {
            content = content
                .child(title(
                    if handler.starts_with("agent:") {
                        "分叉问题"
                    } else {
                        "处理要求"
                    },
                    p,
                ))
                .child(self.asset_text(
                    "workflow-prompt",
                    prompt,
                    "写下希望解决的问题",
                    true,
                    window,
                    cx,
                    |s, id, text| update(s, id, |_, rule| rule["prompt"] = json!(text)),
                ));
            if prompt.trim().is_empty() {
                return content.child(label("请填写处理要求。", CAPTION, p.warn));
            }
        }
        content.child(trial(&self.collection.working, id, stage, rule, p))
    }
}

fn set_action(rule: &mut Value, handler: &str) {
    let map = rule.as_object_mut().unwrap();
    for key in [
        "prompt",
        "model",
        "thinking",
        "fields",
        "recipient",
        "message",
        "forward_result",
    ] {
        map.remove(key);
    }
    rule["handler"] = json!(handler);
}

// Test one declaration in isolation, including real role IDs for delegation targets.
fn trial(shelf: &Shelf, id: &str, event: Event, rule: &Value, p: Palette) -> Div {
    let mut panel = stack()
        .bg(p.well)
        .rounded(px(8.))
        .p_2()
        .child(title("单条匹配试算 · 不调用模型或执行工具", p));
    let mut def = json!({"roles":{}});
    for r in &shelf.roles {
        def["roles"][&r.id] = json!({});
    }
    let source = shelf
        .roles
        .iter()
        .find(|r| r.hooks.iter().any(|h| h == id))
        .map_or("preview", |r| r.id.as_str());
    def["entry"] = json!(source);
    if def["roles"][source].is_null() {
        def["roles"][source] = json!({});
    }
    let scope = if event.global() {
        &mut def
    } else {
        &mut def["roles"][source]
    };
    scope["hooks"][event.name()] = json!([rule]);
    let tool = rule["tool"].as_str();
    let target = rule["target"].as_str();
    let mut cases = vec![(event.statuses()[0], target)];
    if target.is_some() {
        cases.push((event.statuses()[0], None));
    }
    if event.statuses().contains(&"failed") {
        cases.push(("failed", target));
    }
    for (status, to) in cases {
        let status_label = match status {
            "candidate" => "提交候选",
            "succeeded" => "调用成功",
            "failed" => "失败",
            "completed" => "完成",
            "pending" => "待启动",
            _ => "执行前",
        };
        let mut name = tool.map_or_else(
            || status_label.into(),
            |name| format!("{} · {status_label}", rules::tool_label(name)),
        );
        if tool == Some("delegate_task") {
            let who = shelf
                .roles
                .iter()
                .find(|r| Some(r.id.as_str()) == to)
                .map_or_else(|| "未指定角色".to_owned(), |r| r.label_in(shelf));
            name.push_str(&format!(" · {who}"));
        }
        match hooks::preview_with_target(&def, source, event.name(), tool, to, status) {
            Ok(report) => {
                let (outcome, color) = if report["matched"] != true {
                    ("跳过", p.muted)
                } else if report["steps"][0]["wait"] == true {
                    ("匹配，等待结果", p.accent)
                } else {
                    ("匹配，后台处理", p.accent)
                };
                panel = panel.child(label(format!("{name} → {outcome}"), BODY, color));
            }
            Err(_) => {
                return panel.child(label(
                    "无法试算，请检查触发工具、条件、动作与角色绑定。",
                    BODY,
                    p.warn,
                ));
            }
        }
    }
    panel
}
