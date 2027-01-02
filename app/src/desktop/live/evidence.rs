use super::*;

fn failure_summary(detail: &str) -> String {
    let Some((_, response)) = detail.split_once("Pi provider failed: ") else {
        return detail.to_owned();
    };
    let Some((status, body)) = response.split_once(' ') else {
        return detail.to_owned();
    };
    if !body.trim_start().starts_with('<') {
        return detail.to_owned();
    }
    let advice = match status {
        "400" | "422" => "请检查模型名称、请求内容和工具支持。",
        "401" | "403" => "请在设置中重新登录并检测可用模型。",
        "404" => "请检查服务地址和模型名称。",
        "429" => "请求过于频繁或额度不足，请检查用量后重试。",
        _ => "请查看原始事件，核对服务地址后重试。",
    };
    format!("模型服务返回 HTTP {status}。{advice}")
}

impl Desktop {
    fn trace_avatar(&self, n: &Node, size: f32) -> AnyElement {
        if n.kind != "agent" {
            return glyph(
                if n.kind == "hook" { "zap" } else { "activity" },
                size.min(24.),
                self.palette.muted,
            );
        }
        let face = self.model.recording_face(&n.role);
        avatar(face, size)
    }
    fn evidence_link(
        &self,
        group: &str,
        i: usize,
        relation: &str,
        nodes: &[Node],
        facts: &Records,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette;
        let n = &nodes[i];
        let id = n.id.clone();
        let title = if n.kind == "hook" {
            hook_labels(n, &n.role, &facts.ids[i]).1
        } else {
            n.title.clone()
        };
        let session = n.kind == "agent";
        let settled = session
            && n.status == "done"
            && self.model.run.as_ref().is_some_and(|run| run.terminal);
        let (name, icon, color) = status(&n.status, p);
        row()
            .id(SharedString::from(format!("{group}-{i}")))
            .role(Role::Button)
            .tab_index(0)
            .aria_label(format!("{title} · {} · {relation}", facts.id(i, n)))
            .focus_visible(move |s| s.bg(p.selected))
            .min_h(px(46.))
            .py(px(5.))
            .flex_none()
            .gap(px(8.))
            .px(px(6.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .child(self.trace_avatar(n, 26.))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        label(title, BODY, p.ink)
                            .truncate()
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(
                        label(
                            format!("{} · {}", compact_id(facts.id(i, n)), relation),
                            CAPTION,
                            p.muted,
                        )
                        .truncate(),
                    ),
            )
            .when(!settled, |s| {
                s.child(glyph(icon, 12., color))
                    .child(label(name, 11., color).whitespace_nowrap())
            })
            .child(glyph("chevron-right", 13., p.faint))
            .on_click(cx.listener(move |d, _, w, cx| {
                d.open_execution(id.clone(), w, cx);
            }))
    }
    pub(super) fn evidence(
        &self,
        nodes: &[Node],
        facts: &Records,
        lanes: &timeline::Lanes,
        width: f32,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let id = self.live.inspect.as_deref()?;
        let i = nodes.iter().position(|n| n.id == id)?;
        let n = &nodes[i];
        let p = self.palette;
        let run = self.model.run.as_ref()?;
        let identity = &facts.ids[i];
        let number = compact_id(facts.id(i, n));
        let session = n.kind == "agent";
        let settled = session && run.terminal && n.status == "done";
        let (state, icon, color) = status(&n.status, p);
        let role = self
            .model
            .snapshot
            .as_ref()
            .and_then(|s| s.roles.iter().enumerate().find(|(_, r)| r.id == n.role));
        let role_name = role.map_or(n.role.as_str(), |(_, role)| role.name.as_str());
        let hook = n.kind == "hook";
        let expanded = self.live.expanded_receipt.as_deref() == Some(id);
        let detail = if hook {
            hook_result(n, identity)
        } else {
            &n.detail
        };
        let (title, subtitle) = if hook {
            let (stage, action) = hook_labels(n, role_name, identity);
            (action, stage)
        } else if p.experimental && session {
            let title = self.execution_title(n, identity);
            let subtitle = if identity.engine_review() {
                role_name.to_owned()
            } else {
                n.title.clone()
            };
            (title, subtitle)
        } else {
            (n.title.clone(), role_name.to_owned())
        };
        let relative_time = |at: i64| stamp(at.saturating_sub(facts.start));
        let heading = |title: String| {
            label(title, 12., p.muted)
                .font_weight(FontWeight::SEMIBOLD)
                .mt(px(18.))
                .mb(px(7.))
                .flex_none()
        };
        let close = cx.listener(|d, _: &ClickEvent, w, c| d.close_evidence(w, c));
        let mut drawer = col()
            .relative()
            .min_h_0()
            .w(px(width))
            .bg(p.panel)
            .flex_none()
            .border_l_1()
            .border_color(p.line)
            .overflow_hidden()
            .child(
                row()
                    .h(px(46.))
                    .when(p.experimental, |s| {
                        s.relative().child(ink::ticket(p.accent_fill, p.ink))
                    })
                    .px(px(14.))
                    .gap_2()
                    .child(glyph(
                        match n.kind.as_str() {
                            "hook" => "zap",
                            "tool" => "wrench",
                            "agent" => "message-square",
                            _ => "list",
                        },
                        16.,
                        if p.experimental { p.ink } else { p.accent },
                    ))
                    .flex_none()
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        label(
                            match n.kind.as_str() {
                                "hook" => format!("Hook 回执 · {number}"),
                                "tool" => format!("工具调用 · {number}"),
                                "agent" if identity.session.is_empty() => "尚无会话编号".into(),
                                "agent" => format!("会话编号 · {number}"),
                                _ => format!("事件证据 · {number}"),
                            },
                            14.,
                            p.ink,
                        )
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .flex_1(),
                    )
                    .child(live_icon("trace-close", "x", "关闭证据", p).on_click(close)),
            );
        let mut trail = vec![i];
        let mut cursor = facts.parent[i];
        while let Some(j) = cursor {
            if trail.contains(&j) {
                break;
            }
            trail.push(j);
            cursor = facts.parent[j]
        }
        trail.reverse();
        let mut crumbs = row()
            .id("trace-ancestry")
            .w_full()
            .flex_wrap()
            .gap_1()
            .flex_none()
            .mb(px(15.));
        for (k, &j) in trail.iter().enumerate() {
            let mut entry = row().gap_1().flex_none().max_w_full();
            if k > 0 {
                entry = entry.child(glyph("chevron-right", 11., p.faint));
            }
            let target = nodes[j].id.clone();
            let number = compact_id(facts.id(j, &nodes[j]));
            let (crumb, accessible) = match nodes[j].kind.as_str() {
                "hook" => (
                    number.clone(),
                    format!(
                        "查看 Hook 回执 · {number} · {}",
                        hook_action(&nodes[j], &facts.ids[j])
                    ),
                ),
                "agent" => (
                    self.execution_title(&nodes[j], &facts.ids[j]),
                    format!("查看会话 · {} · {number}", nodes[j].title),
                ),
                _ => (
                    nodes[j].title.clone(),
                    format!("查看证据 · {} · {number}", nodes[j].title),
                ),
            };
            crumbs = crumbs.child(
                entry.child(
                    label(crumb, 11., if i == j { p.ink } else { p.muted })
                        .id(("ancestor", j))
                        .role(Role::Button)
                        .aria_label(accessible)
                        .tab_index(0)
                        .when(p.experimental, |s| {
                            s.px_1()
                                .bg(if i == j { p.selected } else { p.panel })
                                .border_b_2()
                                .border_color(if i == j { p.accent_fill } else { p.line })
                        })
                        .focus_visible(move |s| s.bg(p.selected).border_color(p.focus))
                        .cursor_pointer()
                        .min_w_0()
                        .truncate()
                        .hover(move |s| s.text_color(p.accent))
                        .on_click(cx.listener(move |d, _, w, c| {
                            d.open_execution(target.clone(), w, c);
                        })),
                ),
            );
        }
        let mut intro = col()
            .flex_none()
            .when(!p.experimental || trail.len() > 1, |s| s.child(crumbs))
            .child(
                row()
                    .flex_none()
                    .gap_3()
                    .child(self.trace_avatar(n, if p.experimental { 46. } else { 36. }))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                label(title.clone(), 16., p.ink).font_weight(FontWeight::SEMIBOLD),
                            )
                            .when(!subtitle.is_empty() && subtitle != title, |s| {
                                s.child(label(subtitle, CAPTION, p.muted))
                            })
                            .when(session && (!settled || p.experimental), |s| {
                                s.child(label(state, CAPTION, color))
                            }),
                    ),
            )
            .when(!session, |s| {
                s.child(
                    row()
                        .flex_none()
                        .mt(px(10.))
                        .mb(px(8.))
                        .pb(px(10.))
                        .border_b_1()
                        .border_color(p.line)
                        .flex_wrap()
                        .gap_1()
                        .child(glyph(icon, 13., color))
                        .child(label(state, 12., color))
                        .child(div().flex_1())
                        .child(label(
                            if n.kind == "hook" {
                                format!("相对首条记录 · {}", hook_times(n, facts.start))
                            } else {
                                format!(
                                    "{} 创建{}",
                                    relative_time(n.at),
                                    n.end
                                        .map(|at| format!("  ·  {} 结束", relative_time(at)))
                                        .unwrap_or_default()
                                )
                            },
                            11.,
                            p.muted,
                        )),
                )
            });
        if session {
            let info = identity.execution();
            let partial_usage = info["partial"].as_bool() == Some(true);
            let reported_tokens = info["tokens"].as_u64().is_some();
            let usage_status = if partial_usage {
                Some("仅统计已上报用量")
            } else if !reported_tokens {
                Some("尚无 Token 用量上报")
            } else {
                None
            };
            let metric_row = |title: &str, value: String| {
                row()
                    .flex_none()
                    .py(px(2.))
                    .gap(px(8.))
                    .child(label(title, CAPTION, p.muted).flex_none())
                    .child(
                        label(value, CAPTION, p.ink)
                            .text_right()
                            .min_w_0()
                            .flex_1()
                            .whitespace_normal(),
                    )
            };
            let mut metrics = col()
                .flex_none()
                .mt_3()
                .px_3()
                .py_2()
                .rounded(px(10.))
                .bg(p.well);
            if let Some(result) = &identity.review_result {
                intro = intro
                    .child(heading("宿主核验回执".into()))
                    .child(label(result.clone(), 13., p.ink).flex_none());
            }
            intro = intro.child(heading("本次执行用量".into()));
            if let Some(status) = usage_status {
                metrics = metrics.child(metric_row("用量", status.into()));
            }
            if let Some(model) = info["model"].as_str() {
                metrics = metrics.child(metric_row("模型", model.to_owned()));
            }
            if let Some(level) = identity.thinking() {
                metrics = metrics.child(metric_row("思考强度", level.to_owned()));
            }
            if let Some(tokens) = info["last_request_tokens"].as_u64() {
                metrics = metrics.child(metric_row("上次请求 Token", tokens.to_string()));
            }
            // Partial projections fold omitted counters to zero; don't present those as reported values.
            let mut token_values = Vec::new();
            for (title, key) in [("总", "tokens"), ("输入", "input"), ("输出", "output")] {
                if let Some(value) = info[key].as_u64()
                    && (!partial_usage || value > 0)
                {
                    token_values.push(format!("{title} {value}"));
                }
            }
            if !token_values.is_empty() {
                metrics = metrics.child(metric_row("Token", token_values.join(" · ")));
            }
            let mut cache_values = Vec::new();
            for (title, key) in [("读取", "cache_read"), ("写入", "cache_write")] {
                if let Some(value) = info[key].as_u64()
                    && (!partial_usage || value > 0)
                {
                    cache_values.push(format!("{title} {value}"));
                }
            }
            if let Some(rate) = info["cache_hit_rate"].as_f64() {
                cache_values.push(format!("命中率 {:.0}%", rate * 100.));
            } else if reported_tokens {
                cache_values.push("命中率暂无法计算".into());
            }
            if !cache_values.is_empty() {
                metrics = metrics.child(metric_row("缓存", cache_values.join(" · ")));
            }
            let context = match (
                info["context_tokens"].as_u64(),
                info["context_window"].as_u64(),
            ) {
                (Some(used), Some(window)) => Some((
                    "上下文",
                    identity.context_fraction().map_or_else(
                        || format!("{used} / {window}"),
                        |fraction| format!("{used} / {window} · {:.0}%", fraction * 100.),
                    ),
                )),
                (Some(used), None) => Some(("上下文 Token", used.to_string())),
                (None, Some(window)) => Some(("上下文上限", window.to_string())),
                (None, None) => None,
            };
            if let Some((title, value)) = context {
                metrics = metrics.child(metric_row(title, value));
            }
            intro = intro.child(metrics);
            if let Some((done, total)) = identity.plan_progress() {
                intro = intro.child(heading(format!("本次执行记录的计划 · {done}/{total}")));
            }
            for todo in info["todos"].as_array().into_iter().flatten() {
                let mark = records::plan_state(todo["status"].as_str(), run.terminal);
                if let Some(text) = todo["text"].as_str() {
                    intro = intro.child(label(format!("{mark} {text}"), 12., p.ink).flex_none());
                }
            }
            intro = intro.child(self.followup(n, &identity.session, facts, cx));
        }
        let history = self
            .model
            .tracking
            .session
            .as_ref()
            .filter(|(owner, key, history)| {
                owner == &run.id
                    && ((session && key == id && history.session == identity.session)
                        || (hook
                            && identity.trigger.as_ref() == Some(key)
                            && identity.trigger_session.as_ref() == Some(&history.session)))
            });
        let anchor_index = history.and_then(|(_, _, history)| {
            history
                .events
                .iter()
                .position(|e| e.id == history.anchor)
                .map(|index| index + 1)
        });
        if history.is_some() {
            intro = intro.child(heading("会话历史".into()));
        }
        let mut body = col()
            .id(SharedString::from(format!("evidence-{id}")))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(16.))
            .py(px(12.))
            .child(intro);
        if let Some((_, key, history)) = history {
            let scroll = &self.live.history_scroll;
            body = body.track_scroll(scroll);
            // Open an execution at its overview. Only a Hook jumps directly to its trigger.
            if hook
                && scroll.bounds_for_item(0).is_none()
                && let Some(index) = anchor_index
            {
                // The intro is one child regardless of how many metrics and tasks
                // it contains. Wait for layout and preserve scroll on return.
                let scroll = scroll.clone();
                drawer = drawer.on_children_prepainted(move |_, window, _| {
                    scroll.scroll_to_top_of_item(index);
                    window.request_animation_frame();
                });
            }
            let mut deliveries = std::collections::HashMap::<_, Vec<_>>::new();
            for incoming in &history.incoming {
                deliveries
                    .entry(incoming.delivery)
                    .or_default()
                    .push(incoming);
            }
            for event in &history.events {
                let mut item = col()
                    .py(px(8.))
                    .px(px(6.))
                    .border_b_1()
                    .border_color(p.line)
                    .flex_none()
                    .bg(row_selection(p, event.id == history.anchor))
                    .when(event.id == history.anchor, |s| {
                        s.border_l_2().border_color(p.accent)
                    })
                    .child(if p.experimental {
                        row()
                            .gap_2()
                            .items_start()
                            .child(
                                label(relative_time(event.at), CAPTION, p.ok)
                                    .font_weight(FontWeight::BLACK)
                                    .flex_none(),
                            )
                            .child(
                                label(event.title.clone(), BODY, p.ink)
                                    .font_weight(FontWeight::BOLD)
                                    .min_w_0()
                                    .flex_1(),
                            )
                    } else {
                        label(
                            format!("{}  {}", relative_time(event.at), event.title),
                            12.,
                            p.ink,
                        )
                    });
                let trigger = history.hooks.get(&event.id).unwrap_or(event);
                if let Some(&j) = facts
                    .hook_events
                    .get(&(event.revision, event.id))
                    .or_else(|| facts.hook_events.get(&(trigger.revision, trigger.id)))
                {
                    item = item.child(
                        self.evidence_link("history-hook", j, "查看触发记录", nodes, facts, cx)
                            .id(SharedString::from(format!("history-hook-{}", event.id))),
                    );
                }
                for &incoming in deliveries.get(&event.id).into_iter().flatten() {
                    item = item.child(self.incoming_bubble(
                        incoming,
                        self.model.child_expanded(key, incoming.receipt),
                        Some((key, history.anchor)),
                        cx,
                    ));
                }
                let detail = history
                    .sent_projections
                    .get(&event.id)
                    .unwrap_or(&event.detail);
                for value in [detail, &event.evidence] {
                    if !value.is_empty() {
                        item = item.child(label(value.clone(), 12., p.muted));
                    }
                }
                body = body.child(item);
            }
        }
        if n.status == "failed" || n.attempt > 1 || facts.next[i].is_some() {
            body = body.child(
                label(format!("第 {} 次尝试 · {state}", n.attempt), 12., color)
                    .mt_3()
                    .flex_none(),
            );
            if n.status == "failed" && !detail.is_empty() {
                body = body.child(
                    label(failure_summary(detail), 13., p.ink)
                        .flex_none()
                        .pl(px(10.))
                        .mt(px(6.))
                        .border_l_2()
                        .border_color(p.danger),
                )
            }
            if let Some(old) = facts.previous[i] {
                body = body.child(self.evidence_link("prior", old, "上次尝试", nodes, facts, cx));
            }
            if let Some(next) = facts.next[i] {
                body = body.child(self.evidence_link("next", next, "后续重试", nodes, facts, cx));
            }
        }
        let task = if session
            && n.title == role_name
            && let Some((_, r)) = role.filter(|(_, r)| !r.description.is_empty())
        {
            r.description.as_str()
        } else if facts.parent[i].is_none() && !run.context.brief.is_empty() {
            run.context.brief.as_str()
        } else {
            n.title.as_str()
        };
        let show_summary = task == n.title
            && n.status == "done"
            && !detail.is_empty()
            && detail.chars().count() <= 140;
        let review_reply = session && identity.engine_review();
        if hook {
            if !detail.is_empty() && n.status != "failed" {
                body = body
                    .child(heading("执行结果".into()))
                    .child(label(detail.to_owned(), 13., p.ink).flex_none());
            }
            if task != n.title {
                body = body
                    .child(heading("本次任务".into()))
                    .child(label(task.to_owned(), 13., p.ink).flex_none());
            }
        } else {
            body = body
                .child(heading(
                    if show_summary && review_reply {
                        "模型复核意见（以宿主回执为准）"
                    } else if show_summary {
                        "本次返回"
                    } else {
                        "本次任务"
                    }
                    .into(),
                ))
                .child(
                    label(
                        if show_summary { detail } else { task }.to_owned(),
                        13.,
                        p.ink,
                    )
                    .flex_none(),
                );
        }
        if let Some(j) = facts.parent[i] {
            body = body
                .child(heading("由谁发起".into()))
                .child(self.evidence_link(
                    "source",
                    j,
                    if nodes[j].kind == "hook" {
                        "激活"
                    } else if n.kind == "hook" && nodes[j].kind == "agent" {
                        "来源会话"
                    } else {
                        "上级"
                    },
                    nodes,
                    facts,
                    cx,
                ));
        }
        let children = facts.downstream(i, nodes);
        if !children.is_empty() {
            body = body.child(heading(format!("下级会话 · {} 项", children.len())));
            for j in children {
                let via = if facts.parent[j].is_some_and(|k| nodes[k].kind == "hook") {
                    "Hook 激活"
                } else if !n.role.is_empty() && nodes[j].role == n.role {
                    "自调用"
                } else {
                    "委派"
                };
                body = body.child(self.evidence_link("child", j, via, nodes, facts, cx));
            }
        }
        let tools = facts.children[i]
            .iter()
            .copied()
            .filter(|&j| nodes[j].kind == "tool")
            .collect::<Vec<_>>();
        if !tools.is_empty() {
            body = body.child(heading(format!("工具调用 · {} 项", tools.len())));
            for j in tools {
                body = body.child(self.evidence_link("tool", j, "调用", nodes, facts, cx));
            }
        }
        // Include tool-triggered receipts from the card. The launching Hook is already above.
        let hooks: Vec<_> = if session {
            &lanes.hooks[i]
        } else {
            &facts.children[i]
        }
        .iter()
        .copied()
        .filter(|&j| nodes[j].kind == "hook" && facts.parent[i] != Some(j))
        .collect();
        if !hooks.is_empty() {
            body = body.child(heading(format!("Hook 回执 · {} 项", hooks.len())));
            for j in hooks {
                body = body.child(self.evidence_link(
                    "receipt",
                    j,
                    &hook_time_summary(&nodes[j], relative_time(nodes[j].at)),
                    nodes,
                    facts,
                    cx,
                ));
            }
        }
        if !hook && !show_summary && n.status != "failed" && !n.detail.is_empty() {
            body = body
                .child(heading(
                    if review_reply {
                        "模型复核意见（以宿主回执为准）"
                    } else {
                        "返回记录"
                    }
                    .into(),
                ))
                .child(label(n.detail.clone(), 13., p.ink).flex_none())
        }
        if hook {
            let key = n.id.clone();
            let caption = if expanded {
                "收起技术详情"
            } else {
                "查看技术详情"
            };
            body = body.child(
                menu_option(action_row("receipt-technical"), p)
                    .mt(px(16.))
                    .gap_1()
                    .px(px(6.))
                    .aria_expanded(expanded)
                    .aria_label(format!("{caption} · {number}"))
                    .child(glyph(
                        if expanded {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        13.,
                        p.muted,
                    ))
                    .child(label(caption, CAPTION, p.ink))
                    .child(div().flex_1())
                    .child(label(
                        format!("事件 {}", compact_id(&identity.event)),
                        CAPTION,
                        p.muted,
                    ))
                    .on_click(cx.listener(move |d, _, _, cx| {
                        d.live.expanded_receipt = (!expanded).then(|| key.clone());
                        cx.notify();
                    })),
            );
            if expanded {
                body = body
                    .child(heading("回执原文".into()))
                    .child(label(n.title.clone(), CAPTION, p.ink).flex_none());
                if !n.detail.is_empty() {
                    body = body.child(label(n.detail.clone(), CAPTION, p.ink).flex_none());
                }
                if let Some(event) = n.event.and_then(|index| run.events.get(index))
                    && !event.evidence.is_empty()
                {
                    body = body.child(label(event.evidence.clone(), CAPTION, p.ink).flex_none());
                }
            }
        }
        if session && !identity.session.is_empty() {
            body = body.child(heading("会话编号".into())).child(label(
                identity.session.clone(),
                CAPTION,
                p.muted,
            ));
        } else if !session && (!hook || expanded) {
            body = body.child(heading("关联记录".into()));
            for (key, value) in [
                ("角色", n.role.as_str()),
                ("会话", identity.session.as_str()),
                ("事件", &identity.event),
                ("触发事件", identity.trigger.as_deref().unwrap_or_default()),
                (
                    "来源会话",
                    identity.trigger_session.as_deref().unwrap_or_default(),
                ),
                ("上级任务", identity.origin.as_str()),
                ("处理器", &identity.handler),
                ("工具调用", &identity.call),
                ("Codemode 调用", &identity.parent_call),
                (
                    "回执",
                    &orbita::pi::sessions::display_text(&identity.receipt),
                ),
            ] {
                if !value.is_empty() {
                    body = body.child(
                        label(format!("{key}  {value}"), 12., p.muted)
                            .flex_none()
                            .mb_1(),
                    );
                }
            }
        }
        let mut footer = row()
            .flex_none()
            .min_h(px(48.))
            .py(px(8.))
            .flex_wrap()
            .px(px(12.))
            .gap(px(4.))
            .border_t_1()
            .border_color(p.line);
        if let Some((index, _)) = role {
            footer = footer.child(control(
                "trace-role",
                "角色定义",
                view_doc(Document::Role(index)),
                false,
                p,
                cx,
            ))
        }
        if let Some(index) = anchor_index {
            let scroll = self.live.history_scroll.clone();
            footer = footer.child(button("trace-locate", "定位原消息", p, false).on_click(
                cx.listener(move |_, _, _, cx| {
                    scroll.scroll_to_top_of_item(index);
                    cx.notify();
                }),
            ));
        } else if let Some(trigger) = &identity.trigger
            && identity.trigger_session.is_some()
            && (self.model.busy().is_none() || self.model.can_background())
        {
            let target = trigger.clone();
            footer = footer.child(
                button("trace-hook-source", "定位来源会话", p, true).on_click(
                    cx.listener(move |d, _, w, cx| d.open_recorded_session(target.clone(), w, cx)),
                ),
            );
        }
        if let Some(trigger) = &identity.trigger
            && let Some(event) = run.context.links.iter().find_map(|link| {
                let e = link.record.as_ref()?;
                (link.task == run.id
                    && e.kind == "workflow_hook"
                    && format!("{}:{}", link.task, e.id) == *trigger)
                    .then_some(e)
            })
            && n.event
                .and_then(|index| run.events.get(index))
                .is_none_or(|e| e.id != event.id)
        {
            footer = footer.child(control(
                "trace-trigger",
                "触发原文",
                Action::Tracking(Command::OpenEvent {
                    task: run.id.clone(),
                    revision: event.revision,
                    event: event.id,
                }),
                false,
                p,
                cx,
            ));
        }
        if let Some(index) = n.event {
            footer = footer.child(control(
                "trace-original",
                "原始事件",
                view_doc(Document::Event(index)),
                false,
                p,
                cx,
            ))
        }
        drawer = drawer.child(body).child(
            footer.child(div().flex_1()).child(
                button("trace-return", "返回运行", p, false)
                    .on_click(cx.listener(|d, _, w, c| d.close_evidence(w, c))),
            ),
        );
        // Leave the original drawer mounted so returning keeps its exact scroll
        // offset, selection and expanded messages, including nested receipts.
        if history.is_some()
            && let Some(page) = self.model.source_page()
        {
            drawer = drawer.child(motion::enter(
                col()
                    .min_h_0()
                    .min_w_0()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(p.bg)
                    .child(self.source_panel(page, cx)),
                "evidence-source",
                Entrance::Panel,
            ));
        }
        Some(motion::enter(
            drawer,
            SharedString::from(format!("evidence-panel-{id}")),
            Entrance::Panel,
        ))
    }
}
