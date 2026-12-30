use super::*;

fn select(selection: Selection) -> Action {
    Action::DetailsCommand(Detail::Select(selection))
}

fn origin_name(origin: &str) -> &str {
    match origin {
        "独立任务  ·  local" => "独立任务  ·  本地",
        other => other,
    }
}

fn context(p: Palette, run: &Run) -> Div {
    let c = &run.context;
    let mut rows = group().child(heading(p, run.title.clone())).child(fact(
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
        let root = col().size_full();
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
            side = side.child(nav_heading(p, "待办操作").mt(px(SECTION_GAP)));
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
            side = side.child(
                item(
                    p,
                    format!("version-{i}"),
                    "file-check-2",
                    v.title.clone(),
                    selection == target,
                    select(target),
                    cx,
                )
                .tooltip(thread_tooltip(v.title.clone())),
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
        let mut body = scroll(key.clone()).child(context(p, run));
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
                body = body.child(section(p, "当前进展", &run.detail)).when(
                    !run.context.damaged,
                    |el| {
                        el.child(section(p, "任务来源", origin_name(&run.context.origin)))
                            .child(section(p, "任务简报", &run.context.brief))
                    },
                );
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
                            .child(heading(p, "Token 用量与会话 · 含子任务"))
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
                if let Some(v) = results.versions.get(i) {
                    body = body.child(
                        group()
                            .child(
                                label(v.title.clone(), TITLE, p.ink)
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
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
                                    false,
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
                    body = body.child(section(p, &action.label, &action.detail));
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
                                        label(key.to_owned(), CAPTION, p.muted)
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
                        body = body.child(row().flex_none().child(review));
                    }
                }
            }
        }
        root.child(header).child(split(side, detail(key, body)))
    }
}
