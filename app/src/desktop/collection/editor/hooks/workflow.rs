use super::*;

fn update(shelf: &mut Shelf, id: &str, change: impl FnOnce(&mut String, &mut Value)) {
    if let HookAction::Workflow { event, rule } = action(shelf, id) {
        change(event, rule)
    }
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
            return content.child(label(format!("无法识别触发时机 {event}"), BODY, p.warn));
        };
        let simple = matches!(
            stage,
            Event::AfterAgent | Event::BeforeTool | Event::AfterTool
        ) && rule["handler"] == "sample"
            && rule.get("matcher").is_none();
        if simple {
            let mut times = options();
            for (next, name) in [
                (Event::AfterAgent, "角色提交时"),
                (Event::BeforeTool, "调用工具前"),
                (Event::AfterTool, "调用工具后"),
            ] {
                times = times.child(self.hook_choice(
                    name,
                    name,
                    next == stage,
                    cx,
                    move |this, id| {
                        update(&mut this.collection.working, id, |event, rule| {
                            *event = next.name().into();
                            if next.tool() {
                                if rule.get("tool").is_none() {
                                    rule["tool"] = json!("delegate_task")
                                }
                            } else {
                                let map = rule.as_object_mut().unwrap();
                                map.remove("tool");
                                map.remove("target");
                            }
                        })
                    },
                ));
            }
            content = content.child(title("触发时机", p)).child(times);
            if stage.tool() {
                let mut tools = options();
                for name in config::local_tool_names()
                    .iter()
                    .filter(|name| rules::trigger_allowed(name, stage))
                {
                    tools = tools.child(self.hook_choice(
                        name,
                        &rules::tool_label(name),
                        rule["tool"] == *name,
                        cx,
                        move |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                rule["tool"] = json!(name);
                                if name != "delegate_task" {
                                    rule.as_object_mut().unwrap().remove("target");
                                }
                            })
                        },
                    ));
                }
                let trigger_note = match rule["tool"].as_str() {
                    Some(tool) if orbita::workflow::capabilities::OPTIONAL.contains(&tool) => {
                        format!(
                            "绑定角色还需选用「{}」能力。规则本身不授权。",
                            rules::tool_label(tool)
                        )
                    }
                    _ => "只有当前阶段可用并实际调用的工具才会触发。".into(),
                };
                content = content
                    .child(title("匹配工具", p))
                    .child(tools)
                    .child(label(trigger_note, CAPTION, p.muted));
                if rule["tool"] == "delegate_task" {
                    let mut targets = options().child(self.hook_choice(
                        "target-all",
                        "不限对象",
                        rule.get("target").is_none(),
                        cx,
                        |this, id| {
                            update(&mut this.collection.working, id, |_, rule| {
                                rule.as_object_mut().unwrap().remove("target");
                            })
                        },
                    ));
                    for r in &shelf.roles {
                        let rid = r.id.clone();
                        targets = targets.child(self.hook_choice(
                            &format!("target-{rid}"),
                            &r.label_in(shelf),
                            rule["target"] == rid,
                            cx,
                            move |this, id| {
                                update(&mut this.collection.working, id, |_, rule| {
                                    rule["target"] = json!(rid)
                                })
                            },
                        ));
                    }
                    content = content.child(title("委派给谁时触发", p)).child(targets);
                    if rule.get("target").is_some() {
                        content = content.child(label(
                            "生成工作流时请同时选入受托角色。",
                            CAPTION,
                            p.muted,
                        ));
                    }
                }
            }
            let mut modes = options();
            for (async_mode, name) in [(false, "同步检查"), (true, "后台建议")] {
                modes = modes.child(self.hook_choice(
                    name,
                    name,
                    (rule["async"] == true) == async_mode,
                    cx,
                    move |this, id| {
                        update(&mut this.collection.working, id, |_, rule| {
                            rule["async"] = json!(async_mode)
                        })
                    },
                ));
            }
            let effect = if rule["async"] == true {
                "不等待建议，不作为批准依据。"
            } else {
                match stage {
                    Event::BeforeTool => "等待判断，不通过则阻止本次调用。",
                    Event::AfterTool => "等待判断，无法撤销已经发生的调用。",
                    _ => "等待判断，不通过会退回候选。不能代替独立终审。",
                }
            };
            content = content
                .child(title("沿用当前角色的模型和上下文，不调用工具", p))
                .child(modes)
                .child(label(effect, BODY, p.muted));
        } else {
            content = content
                .child(label(
                    "已有高级规则 · 可在工作流编辑器中调整副本的条件和动作。",
                    BODY,
                    p.muted,
                ))
                .child(label(format!("{event} · {rule}"), CAPTION, p.muted));
        }
        if let Some(prompt) = rule["prompt"].as_str() {
            let editor = self.asset_text(
                "workflow-prompt",
                prompt,
                "写下判断标准或希望获得的建议",
                true,
                window,
                cx,
                |s, id, text| update(s, id, |_, rule| rule["prompt"] = json!(text)),
            );
            content = content.child(title("处理要求", p)).child(editor);
            if prompt.trim().is_empty() {
                return content.child(label("填写要求后自动试算触发条件。", CAPTION, p.muted));
            }
        }
        content.child(trial(&self.collection.working, id, stage, rule, p))
    }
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
            Err(error) => return panel.child(label(format!("无法试算 · {error:#}"), BODY, p.warn)),
        }
    }
    panel
}
