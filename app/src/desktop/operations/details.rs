use super::*;
use orbita_app::engine::details::{DocumentDelivery, Version};

fn select(selection: Selection) -> Action {
    Action::DetailsCommand(Detail::Select(selection))
}

fn origin_name(origin: &str) -> &str {
    match origin {
        "独立任务  ·  local" => "独立任务  ·  本地",
        other => other,
    }
}

fn delivery_title(v: &Version) -> String {
    match &v.delivery {
        Some(d) => format!(
            "第 {} 版 · {}",
            v.version,
            if d.delivered {
                "已交付"
            } else {
                "候选稿"
            }
        ),
        None => v.title.clone(),
    }
}

fn delivery_headline(p: Palette, v: &Version) -> Div {
    let title = delivery_title(v);
    if !p.experimental {
        return heading(p, title);
    }
    let stamp = if v.delivery.is_some() {
        "DOC".into()
    } else {
        format!("V{}", v.version)
    };
    record_title(p, stamp, title)
}

// Keep document text inert. Only style heading lines, leaving links, images,
// code and any other markup as literal text. Batch adjacent lines for layout.
fn document_text(p: Palette, path: &str, text: &str) -> Div {
    let mut page = group()
        .border_l_2()
        .border_color(p.line)
        .pl_3()
        .when(p.experimental, |page| {
            page.bg(p.panel).border_1().border_color(p.ink).p_3()
        })
        .child(if p.experimental {
            row()
                .gap_2()
                .border_b_1()
                .border_color(p.line)
                .pb_2()
                .child(glyph("file-text", 18., p.ink))
                .child(
                    label(path.to_owned(), 17., p.ink)
                        .flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::BOLD),
                )
        } else {
            label(path.to_owned(), CAPTION, p.muted)
        });
    let markdown = path.ends_with(".md") || path.ends_with(".markdown");
    let mut fence = None;
    let mut paragraph = String::new();
    for line in text.lines() {
        if markdown
            && let Some(marker) = ["```", "~~~"]
                .into_iter()
                .find(|m| line.trim_start().starts_with(*m))
        {
            if fence == Some(marker) {
                fence = None;
            } else if fence.is_none() {
                fence = Some(marker);
            }
        }
        if markdown
            && fence.is_none()
            && let Some((level, title)) = line.split_once(' ')
            && (1..=6).contains(&level.len())
            && level.bytes().all(|c| c == b'#')
            && !title.trim().is_empty()
        {
            if !paragraph.trim().is_empty() {
                page = page.child(prose(p, paragraph.trim_end_matches('\n').to_owned()));
            }
            paragraph.clear();
            page = page.child(heading(p, title.to_owned()).mt_1());
        } else if !paragraph.is_empty() || !line.is_empty() {
            paragraph.push_str(line);
            paragraph.push('\n');
        }
    }
    if !paragraph.is_empty() {
        page = page.child(prose(p, paragraph.trim_end_matches('\n').to_owned()));
    }
    page
}

fn evidence(p: Palette, delivery: &DocumentDelivery) -> Div {
    let Some(review) = &delivery.evaluation else {
        return group()
            .child(chapter(p, "独立复核"))
            .child(prose(p, "暂无与此候选稿匹配的复核回执。"));
    };
    let mut observations = group().child(chapter(p, "宿主观察"));
    for (name, count) in [("读取文件", &review.reads), ("列出文件", &review.listings)] {
        if count.total > 0 {
            observations = observations.child(fact(
                p,
                name,
                format!("成功 {} 次，共 {} 次", count.succeeded, count.total),
            ));
        }
    }
    let checks = &review.commands;
    observations = observations.child(fact(
        p,
        "Bash 命令",
        if checks.total == 0 {
            "未记录命令校验".into()
        } else {
            format!("成功 {} 次，共 {} 次", checks.succeeded, checks.total)
        },
    ));
    group()
        .child(divider(p))
        .child(chapter(
            p,
            if review.verified {
                "独立复核 · 通过"
            } else {
                "独立复核 · 需修改"
            },
        ))
        .child(prose(p, "这是复核者的判断。复核说明见下方原始记录。"))
        .child(observations.mt_2())
        .child(label(
            "工具执行成功仅说明操作完成。宿主未核实操作与结论的相关性，也未验证文档中的陈述。",
            BODY,
            p.muted,
        ))
}

fn context(p: Palette, run: &Run, overview: bool) -> Div {
    let c = &run.context;
    let mut rows = group()
        .child(if p.experimental && overview {
            record_title(p, "RUN".into(), run.title.clone())
        } else {
            heading(p, run.title.clone())
        })
        .child(fact(
            p,
            "当前任务",
            format!(
                "{}  ·  修订 {}  ·  {}",
                run.id,
                c.revision,
                run.status_label()
            ),
        ));
    for (key, value) in [
        ("分支", run.branch.as_str()),
        ("候选提交", c.candidate.as_deref().unwrap_or_default()),
        ("发布目标", &c.destination),
    ] {
        if !value.is_empty() {
            rows = rows.child(fact(p, key, value.to_owned()));
        }
    }
    if c.publication {
        rows = rows.child(label("本任务要求发布", BODY, p.warn));
    }
    rows
}

impl Desktop {
    pub(super) fn task_details(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let root = operations_stage(p, "TASK", false);
        let header = toolbar(p, "任务详情", Action::Go(Page::Run), cx);
        // Resolve the shortcut against the freshly loaded cards, never a saved row index.
        if self.model.busy().is_none()
            && let Some((project, task, token)) = self.live.requested_action.take()
            && self.model.notice.is_empty()
            && self.model.library.project() == Some(project.as_path())
            && self
                .model
                .run
                .as_ref()
                .is_some_and(|run| run.id == task && !run.context.read_only)
            && let Some(index) = self
                .model
                .details
                .cards
                .iter()
                .position(|card| card.token == token)
            && self.model.details.selection != Selection::Action(index)
            && let Err(error) = self.model.perform(select(Selection::Action(index)))
        {
            self.error(error, window, cx);
        }
        let m = &self.model;
        let (Some(run), Some(results)) = (&m.run, &m.details.results) else {
            return root.child(header).child(
                col()
                    .min_h_0()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(if m.busy().is_some() {
                        label("正在读取任务详情…", BODY, p.muted)
                    } else {
                        label("未读取到任务详情", BODY, p.warn)
                    })
                    .when(m.busy().is_none(), |el| {
                        el.child(command(
                            p,
                            "details-reload",
                            "重新读取",
                            false,
                            Action::Go(Page::Details),
                            cx,
                        ))
                    }),
            );
        };
        let selection = m.details.selection;
        let mut side = sidebar(p, "任务", "tasks-nav").child(item(
            p,
            "overview",
            "clipboard-list",
            "任务概览",
            selection == Selection::Overview,
            select(Selection::Overview),
            cx,
        ));
        side = side.child(item(
            p,
            "task-controls",
            "settings",
            "运行控制与诊断",
            false,
            Action::Go(Page::Controls),
            cx,
        ));
        if !run.context.damaged {
            side = side
                .child(item(
                    p,
                    "task-brief",
                    "file-text",
                    "原始简报",
                    false,
                    doc(Document::Brief),
                    cx,
                ))
                .child(item(
                    p,
                    "task-flow",
                    "workflow",
                    "工作流快照",
                    false,
                    doc(Document::Snapshot),
                    cx,
                ))
                .child(item(
                    p,
                    "task-activity",
                    "messages-square",
                    "线程与消息",
                    false,
                    Action::Tracking(Track::Activity),
                    cx,
                ))
                .child(item(
                    p,
                    "task-diff",
                    "git-branch",
                    "任务变更",
                    false,
                    Action::Inspect(true),
                    cx,
                ));
        }
        if let Some(source) = &run.context.source_task {
            side = side.child(
                item(
                    p,
                    "task-source",
                    "arrow-up-right",
                    format!("来源任务 · {source}"),
                    false,
                    Action::OpenRun(source.clone()),
                    cx,
                )
                .tooltip(thread_tooltip(source.clone())),
            );
        }
        if !m.pending(Page::Details).is_empty() {
            side = side.child(
                item(
                    p,
                    "task-answer",
                    "circle-help",
                    "回答待决问题",
                    false,
                    Action::Go(Page::Decision),
                    cx,
                )
                .child(glyph("circle-dot", 12., p.warn)),
            );
        }
        if m.has_rejected_draft() {
            side = side.child(item(
                p,
                "task-unsent",
                "file-text",
                "未提交草稿",
                selection == Selection::Unsent,
                select(Selection::Unsent),
                cx,
            ));
        }
        if !m.details.cards.is_empty() {
            side = side.child(
                nav_heading(p, crate::desktop::live::action_heading(run)).mt(px(SECTION_GAP)),
            );
        }
        for (i, action) in m.details.cards.iter().enumerate() {
            let target = Selection::Action(i);
            side = side.child(
                item(
                    p,
                    format!("action-{i}"),
                    "circle-dot",
                    action.label.clone(),
                    selection == target,
                    select(target),
                    cx,
                )
                .tooltip(thread_tooltip(action.label.clone())),
            );
        }
        if !results.versions.is_empty() {
            side = side.child(nav_heading(p, "交付记录").mt(px(SECTION_GAP)));
        }
        for (i, v) in results.versions.iter().enumerate() {
            let target = Selection::Version(i);
            let title = delivery_title(v);
            side = side.child(
                item(
                    p,
                    format!("version-{i}"),
                    "file-check-2",
                    title.clone(),
                    selection == target,
                    select(target),
                    cx,
                )
                .tooltip(thread_tooltip(title)),
            );
        }
        if !results.comparison.is_empty() {
            side = side.child(item(
                p,
                "compare",
                "git-compare",
                "交付对比",
                selection == Selection::Compare,
                select(Selection::Compare),
                cx,
            ));
        }
        if !run.context.damaged {
            let mut seen = BTreeSet::new();
            for (index, event) in run.events.iter().enumerate().rev() {
                if event.kind != "pi_session"
                    || event.session.is_empty()
                    || !seen.insert((event.revision, &event.session))
                {
                    continue;
                }
                if seen.len() == 1 {
                    side = side.child(nav_heading(p, "已加载的会话").mt(px(SECTION_GAP)));
                }
                let purpose = run
                    .context
                    .links
                    .iter()
                    .find(|link| link.task == run.id && link.event == event.id)
                    .and_then(|link| link.record.as_ref())
                    .map(|record| record.title.as_str())
                    .filter(|title| !title.is_empty())
                    .unwrap_or(&event.role);
                let name = if purpose.is_empty() {
                    "会话"
                } else {
                    purpose
                };
                let mut tooltip = name.to_owned();
                if !event.role.is_empty() && event.role != name {
                    tooltip.push_str(&format!(" · {}", event.role));
                }
                tooltip.push_str(&format!("\n修订 {}\n{}", event.revision, event.session));
                side = side.child(
                    item(
                        p,
                        format!("task-session-{}", event.id),
                        "messages-square",
                        name.to_owned(),
                        false,
                        Action::DetailsCommand(Detail::OpenSession {
                            task: run.id.clone(),
                            revision: event.revision,
                            event: event.id,
                            index,
                        }),
                        cx,
                    )
                    .child(
                        label(
                            crate::desktop::live::compact_id(&event.session),
                            CAPTION,
                            p.muted,
                        )
                        .flex_none(),
                    )
                    .aria_description(tooltip.clone())
                    .tooltip(thread_tooltip(tooltip)),
                );
            }
        }
        let header = header
            .when(!run.context.damaged, |el| {
                el.child(command(
                    p,
                    "export-summary",
                    "导出脱敏摘要",
                    false,
                    Action::ExportSummary,
                    cx,
                ))
                .child(command(
                    p,
                    "export-task",
                    "导出记录",
                    false,
                    Action::ExportTask,
                    cx,
                ))
            })
            .child(command(
                p,
                "refresh-task",
                "刷新",
                false,
                Action::Go(Page::Details),
                cx,
            ));
        let key = format!(
            "details-{}-{selection:?}-{}",
            run.id,
            m.details.confirmation.is_some()
        );
        let mut body = scroll(key.clone()).when(p.experimental, |s| s.bg(p.panel));
        if let Selection::Version(i) = selection
            && results
                .versions
                .get(i)
                .is_some_and(|v| v.delivery.is_some())
        {
            body = body.bg(p.panel);
        } else {
            body = body.child(context(p, run, selection == Selection::Overview));
        }
        match selection {
            Selection::Overview => {
                if let Some(i) = run.events.len().checked_sub(1) {
                    body = body.child(
                        row()
                            .flex_none()
                            .gap_2()
                            .child(command(
                                p,
                                "last-event",
                                "最近事件",
                                false,
                                doc(Document::Event(i)),
                                cx,
                            ))
                            .child(command(
                                p,
                                "decision-history",
                                "决策记录",
                                false,
                                doc(Document::Decisions(i)),
                                cx,
                            )),
                    );
                }
                body = body
                    .child(section(
                        p,
                        "当前进展",
                        crate::desktop::live::progress_detail(run),
                    ))
                    .when(!run.context.damaged, |el| {
                        el.child(section(p, "任务来源", origin_name(&run.context.origin)))
                            .child(section(p, "任务简报", &run.context.brief))
                    });
                let usage = &results.usage;
                let mut lines = vec![];
                for (group, fields) in [
                    (
                        "totals",
                        &[
                            ("total", "总计"),
                            ("input", "输入"),
                            ("output", "输出"),
                            ("cache_read", "缓存读取"),
                            ("cache_write", "缓存写入"),
                            ("reported_messages", "完整上报消息"),
                            ("partial_messages", "部分上报消息"),
                            ("unreported_messages", "未上报消息"),
                        ][..],
                    ),
                    (
                        "sessions",
                        &[
                            ("starts", "启动次数"),
                            ("physical_sessions", "实际会话"),
                            ("reported_starts", "已上报启动"),
                            ("unreported_starts", "未上报启动"),
                            ("pending_starts", "等待上报"),
                        ][..],
                    ),
                ] {
                    for (key, title) in fields {
                        if let Some(n) = usage[group][*key].as_u64() {
                            lines.push(fact(p, title, n.to_string()));
                        }
                    }
                }
                if !lines.is_empty() {
                    body = body.child(
                        group()
                            .child(chapter(p, "Token 用量与会话 · 含子任务"))
                            .children(lines),
                    );
                }
            }
            Selection::Unsent => {
                body = body
                    .child(section(
                        p,
                        "未提交草稿",
                        "原操作已失效或无法核验。可复制内容到新操作，清空后离开即可删除草稿。",
                    ))
                    .child(div().flex_none().child(self.field(
                        Key::DetailsText,
                        "未提交内容",
                        true,
                        window,
                        cx,
                    )));
            }
            Selection::Version(i) => {
                if let Some(v) = results.versions.get(i)
                    && let Some(delivery) = &v.delivery
                {
                    let expanded = window.use_keyed_state(
                        SharedString::from(format!(
                            "delivery-source-{}-{}",
                            run.id, delivery.candidate
                        )),
                        cx,
                        |_, _| false,
                    );
                    let open = *expanded.read(cx);
                    let toggle = button(
                        "delivery-original",
                        if open {
                            "收起原始记录"
                        } else {
                            "查看复核记录与文件原文"
                        },
                        p,
                        false,
                    )
                    .on_click(move |_, _, cx| {
                        expanded.update(cx, |open, cx| {
                            *open = !*open;
                            cx.notify();
                        })
                    });
                    body = body.child(
                        group()
                            .child(delivery_headline(p, v))
                            .when(!v.summary.is_empty(), |el| {
                                el.child(prose(p, v.summary.clone()))
                            }),
                    );
                    for file in &delivery.files {
                        body = body.child(document_text(p, &file.path, &file.content));
                    }
                    if delivery.truncated {
                        body = body.child(label(
                            "文档预览达到显示上限，部分内容未显示。",
                            BODY,
                            p.warn,
                        ));
                    }
                    body = body.child(evidence(p, delivery))
                        .child(group()
                            .child(fact(p, "候选编号", delivery.candidate.clone()))
                            .child(row().child(toggle))
                            .when(open, |el| el
                                .child(label("原始记录中的命令校验合计包含文件操作。下文按记录原样显示，已脱敏，长内容可能截断。", BODY, p.muted))
                                .child(source_text(p, "复核原始记录与文件原文", &v.body))))
                        .child(divider(p))
                        .child(context(p, run, false));
                } else if let Some(v) = results.versions.get(i) {
                    body = body.child(
                        group()
                            .child(if p.experimental {
                                delivery_headline(p, v)
                            } else {
                                label(v.title.clone(), TITLE, p.ink)
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!v.summary.is_empty(), |el| {
                                el.child(prose(p, v.summary.clone()))
                            }),
                    );
                    // Production review requires the task's exact current
                    // revision and head. Older results retain their receipts.
                    if let Some((index, event)) =
                        run.events.iter().enumerate().rev().find(|(_, e)| {
                            e.version == Some(v.version)
                                && e.revision == run.context.revision
                                && e.head.is_some()
                                && e.head == run.context.candidate
                        })
                    {
                        body = body.child(
                            row()
                                .gap_2()
                                .flex_none()
                                .child(command(
                                    p,
                                    "version-diff",
                                    "查看候选差异",
                                    p.experimental,
                                    doc(Document::Files(index)),
                                    cx,
                                ))
                                .child(
                                    label(event.head.clone().unwrap_or_default(), CAPTION, p.muted)
                                        .min_w_0()
                                        .flex_1(),
                                ),
                        );
                    }
                    body = body.child(source_text(p, "交付内容与回执 · 原文", &v.body));
                }
            }
            Selection::Compare => body = body.child(section(p, "交付对比", &results.comparison)),
            Selection::Action(i) => {
                if let Some(action) = m.details.cards.get(i) {
                    let kind = action.input;
                    let needs_review = action.confirm || kind == Input::Workflow;
                    body = body.child(if p.experimental {
                        group()
                            .child(record_title(
                                p,
                                format!("{:02}", i + 1),
                                action.label.clone(),
                            ))
                            .child(prose(p, action.detail.clone()))
                    } else {
                        section(p, &action.label, &action.detail)
                    });
                    if let Some(input) = &m.details.confirmation {
                        body = body.child(
                            row()
                                .items_start()
                                .gap_2()
                                .flex_none()
                                .child(glyph("triangle-alert", 16., p.warn))
                                .child(
                                    label("请核对任务和提交内容，确认后将立即执行。", BODY, p.warn)
                                        .flex_1()
                                        .min_w_0(),
                                ),
                        );
                        for (key, title) in [("workflow", "目标工作流"), ("text", "提交内容")]
                        {
                            if let Some(value) = input[key].as_str() {
                                body = body.child(section(p, title, value));
                            }
                        }
                        body = body.child(
                            row()
                                .gap_2()
                                .flex_none()
                                .child(command(
                                    p,
                                    "edit-action",
                                    "返回修改",
                                    false,
                                    Action::DetailsCommand(Detail::Edit),
                                    cx,
                                ))
                                .child(command(
                                    p,
                                    "apply-action",
                                    "确认执行",
                                    true,
                                    Action::DetailsCommand(Detail::Confirm),
                                    cx,
                                )),
                        );
                    } else {
                        if kind == Input::Workflow {
                            let mut choices = group().gap(px(2.)).child(
                                label("选择交接工作流", BODY, p.ink)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .mb_1(),
                            );
                            let workflows = m.library.choices();
                            if workflows.is_empty() {
                                choices = choices.child(label(
                                    "请先在工作流库保存并确认模板。",
                                    13.,
                                    p.muted,
                                ));
                            }
                            for (j, (key, title)) in workflows.into_iter().enumerate() {
                                let selected = m.details.workflow.as_deref() == Some(key);
                                choices = choices.child(
                                    item(
                                        p,
                                        format!("target-{j}"),
                                        if selected { "circle-check" } else { "circle" },
                                        title.to_owned(),
                                        selected,
                                        Action::DetailsCommand(Detail::Workflow(key.into())),
                                        cx,
                                    )
                                    .child(
                                        label(
                                            key.to_owned(),
                                            CAPTION,
                                            if selected && p.experimental {
                                                p.panel
                                            } else {
                                                p.muted
                                            },
                                        )
                                        .max_w(relative(0.5))
                                        .truncate()
                                        .text_ellipsis_middle(),
                                    )
                                    .aria_description(key.to_owned())
                                    .tooltip(thread_tooltip(format!("{title} · {key}"))),
                                );
                            }
                            body = body.child(choices);
                        }
                        if kind != Input::None {
                            let prompt = match kind {
                                Input::Workflow => "填写交接任务简报",
                                Input::OptionalText => "补充说明（可选）",
                                _ => "填写操作说明",
                            };
                            body = body.child(div().flex_none().child(self.field(
                                Key::DetailsText,
                                prompt,
                                true,
                                window,
                                cx,
                            )));
                        }
                        let review = if needs_review {
                            command(
                                p,
                                "review-action",
                                "核对操作",
                                true,
                                Action::DetailsCommand(Detail::Submit),
                                cx,
                            )
                        } else {
                            button("review-action", "核对操作", p, true).on_click(
                                cx.listener(|this, _, w, cx| this.confirm_operation(w, cx)),
                            )
                        };
                        body = body.child(
                            row()
                                .flex_none()
                                .when(p.experimental, |s| {
                                    s.justify_end().border_t_1().border_color(p.line).pt_2()
                                })
                                .child(review),
                        );
                    }
                }
            }
        }
        root.child(header).child(split(side, detail(key, body)))
    }
}
