use super::*;
use gpui::base::A11yDisabledExt;
#[path = "../provider.rs"]
mod provider;
use chrono::{DateTime, Local};
use orbita::operations::{Health, Operations as Inventory};

fn status_name(status: orbita::store::EditorJobStatus) -> &'static str {
    use orbita::store::EditorJobStatus::*;
    match status {
        Pending => "排队中",
        Collecting => "收集材料",
        Editing => "编辑中",
        Delegating => "委派中",
        Visualizing => "制作图表",
        Publishing => "发布中",
        Verifying => "核验中",
        Published => "已发布",
        Notified => "已通知",
        RetryWait => "等待重试",
        Failed => "失败",
        Superseded => "已被取代",
    }
}

fn time(at: i64) -> String {
    DateTime::from_timestamp(at, 0)
        .map(|d| d.with_timezone(&Local).format("%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "时间未知".into())
}

fn confirm(p: Palette, id: &str, text: &str, action: TaskOperation, cx: &Context<Desktop>) -> Div {
    row().child(
        button(id.to_owned(), text.to_owned(), p, p.experimental).on_click(
            cx.listener(move |this, _, w, cx| this.confirm_controls(Some(action), w, cx)),
        ),
    )
}

impl Desktop {
    pub(super) fn channel_row(
        &self,
        kind: Channel,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = self.palette;
        let selected = self.model.channels.contains(&kind);
        let detail = match kind {
            Channel::Github => "交付与文档推送",
            Channel::GithubEditor => "编辑任务",
            Channel::Telegram => "消息",
        };
        let state = self
            .model
            .operations
            .as_ref()
            .and_then(|inventory| inventory.channels.get(&kind));
        let (status, color) = match state {
            None => ("暂无状态", p.muted),
            Some(c) if !c.configured => ("未配置", p.muted),
            Some(c) => match c.health {
                Health::Unknown => ("暂无记录", p.muted),
                Health::Ok => ("上次正常", p.ok),
                Health::Failed => ("上次失败", p.danger),
                Health::Deferred => ("上次延后", p.warn),
                Health::Unbound => ("尚未绑定", p.warn),
            },
        };
        let mut meta = vec![detail.to_owned()];
        if let Some(c) = state.filter(|c| c.configured) {
            if let Some(repo) = &c.repository {
                meta.push(repo.clone());
            }
            if let Some(at) = c.checked {
                meta.push(format!("检查 {}", time(at)));
            }
            if let Some(at) = c.retry_at {
                meta.push(format!("可重试 {}", time(at)));
            }
        }
        let available = self.model.channel_available(kind) && self.model.busy().is_none();
        let control = action_row(format!("channel-{}", kind.name()));
        let control = if available {
            ticket_option(control, p, selected, p.selected, p.accent_fill)
                .bg(row_selection(p, selected && !p.experimental))
                .on_click(Desktop::on_click(cx, Action::Channel(kind)))
        } else {
            control.flex_none().px(px(ITEM_PAD)).role(Role::Button)
        };
        let meta = meta.join(" · ");
        let control = control
            .aria_label(kind.label())
            .aria_description(format!("{status} · {meta}"))
            .aria_toggled(if selected {
                Toggled::True
            } else {
                Toggled::False
            })
            .gap(px(10.))
            .py(px(6.))
            .child(glyph(
                if selected { "circle-check" } else { "circle" },
                16.,
                if !available {
                    p.disabled
                } else if selected {
                    p.accent
                } else {
                    p.muted
                },
            ))
            .child(
                label(kind.label(), BODY, p.ink)
                    .w(rems(9.))
                    .flex_none()
                    .font_weight(if p.experimental && selected {
                        FontWeight::BLACK
                    } else {
                        FontWeight::MEDIUM
                    }),
            )
            .child(label(meta, CAPTION, p.muted).flex_1().min_w_0())
            .child(label(status, CAPTION, color).flex_none());
        control.a11y_disabled(!available)
    }

    pub(super) fn recovery_section(&self, p: Palette, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let body = group().child(chapter(p, "恢复检查与工作树"));
        if m.run.is_none() {
            return body.child(label(
                "打开任务后可检查本地工作树与发布回执。",
                13.,
                p.muted,
            ));
        }
        let Some(t) = m.operations.as_ref().and_then(|s| s.task.as_ref()) else {
            return body.child(label(
                if m.busy().is_some() {
                    "正在检查…"
                } else {
                    "无法读取任务，记录可能缺失或已损坏。"
                },
                13.,
                if m.busy().is_some() {
                    p.muted
                } else {
                    p.danger
                },
            ));
        };
        let mut body = body;
        if t.read_only {
            body = body.child(label(
                "当前记录仅供查看。请检查任务是否为当前根任务、工作流是否有效，或刷新后重试。",
                13.,
                p.warn,
            ));
        }
        if t.interrupted == RunRecovery::Busy {
            body = body.child(label("项目调度器正在运行，请稍后刷新状态。", 13., p.muted));
        } else if m.busy().is_none() && Request::task(m, TaskOperation::RecoverRun).is_some() {
            body = body.child(confirm(
                p,
                "recover-run",
                "恢复中断执行…",
                TaskOperation::RecoverRun,
                cx,
            ));
        }
        if let Some(r) = &t.recovery {
            let objects = if r.snapshot_changed {
                "检查期间任务已变化，请刷新".into()
            } else if r.git_objects.is_empty() {
                "暂无固定提交".into()
            } else if r.missing_objects.is_empty() {
                format!("{} 个提交均存在", r.git_objects.len())
            } else {
                format!("缺失提交 · {}", r.missing_objects.join("、"))
            };
            body = body
                .child(label(
                    objects,
                    BODY,
                    if r.snapshot_changed || !r.missing_objects.is_empty() {
                        p.warn
                    } else {
                        p.ink
                    },
                ))
                .child(label(
                    format!(
                        "会话启动 {} · 缺少录制 {} · 待确认外部操作 {}",
                        r.session_starts, r.starts_without_recording, r.pending_external_actions
                    ),
                    13.,
                    p.muted,
                ));
        } else {
            body = body.child(label("无法完成恢复检查。", 13., p.warn));
        }
        if let Some(w) = &t.checkout {
            let (state, color) = if w.removed {
                ("工作树已清理", p.ink)
            } else if w.restoring {
                ("恢复未完成", p.warn)
            } else if !w.exists {
                ("工作树目录不存在", p.warn)
            } else if !w.registered {
                ("目录存在但未登记", p.warn)
            } else if w.dirty {
                ("已登记 · 存在本地改动或阻碍", p.warn)
            } else {
                ("已登记 · 工作树干净", p.ok)
            };
            body = body
                .child(label(state, BODY, color))
                .child(fact(
                    p,
                    "HEAD",
                    w.head.clone().unwrap_or_else(|| "—".into()),
                ))
                .child(fact(
                    p,
                    "检查点",
                    w.checkpoint.clone().unwrap_or_else(|| "—".into()),
                ));
        } else {
            body = body.child(label("工作树状态不可用。", 13., p.warn));
        }
        if m.busy().is_none() && Request::task(m, TaskOperation::Restore).is_some() {
            body = body.child(confirm(
                p,
                "restore-workspace",
                "从检查点恢复…",
                TaskOperation::Restore,
                cx,
            ));
        }
        body
    }

    pub(super) fn publication_section(
        &self,
        p: Palette,
        state: &Inventory,
        cx: &Context<Self>,
    ) -> Div {
        let counts = state
            .counts
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(status, n)| format!("{} {n}", status_name(*status)))
            .collect::<Vec<_>>()
            .join(" · ");
        let mut body = group().child(chapter(p, "GitHub Editor · 项目队列"));
        if !counts.is_empty() {
            body = body.child(label(counts, BODY, p.muted));
        }
        if let Some(task) = &state.task {
            body = body.child(chapter(p, "当前任务 · 发布回执").mt(px(SECTION_GAP)));
            if task.receipts.is_empty() {
                body = body.child(label(
                    "暂无发布回执。排队或登记不代表已发布。",
                    13.,
                    p.muted,
                ));
            }
            for r in &task.receipts {
                let verified = r
                    .verified_at
                    .map(|at| format!("已核验 {}", time(at)))
                    .unwrap_or_else(|| "尚未核验".into());
                let number = r.number.map(|n| format!(" #{n}")).unwrap_or_default();
                let scope = if r.current {
                    "当前"
                } else {
                    "历史或未匹配"
                };
                body = body.child(
                    row()
                        .flex_none()
                        .gap(px(12.))
                        .when(p.experimental, |s| {
                            s.bg(p.panel)
                                .py_2()
                                .pr_2()
                                .border_b_1()
                                .border_color(p.line)
                        })
                        .child(if p.experimental {
                            row()
                                .relative()
                                .w(rems(6.))
                                .justify_center()
                                .flex_none()
                                .py_1()
                                .child(ink::ticket(
                                    if r.current { p.ink } else { p.control },
                                    if r.current { p.accent_fill } else { p.line },
                                ))
                                .child(
                                    label(scope, CAPTION, if r.current { p.panel } else { p.ink })
                                        .font_weight(FontWeight::BLACK),
                                )
                        } else {
                            label(scope, CAPTION, p.muted).w(rems(6.)).flex_none()
                        })
                        .child(
                            label(
                                format!(
                                    "{}{number} V{} · 发布 {}",
                                    r.target,
                                    r.version,
                                    time(r.published_at)
                                ),
                                BODY,
                                p.ink,
                            )
                            .flex_1()
                            .min_w_0(),
                        )
                        .child(
                            label(
                                verified,
                                CAPTION,
                                if r.verified_at.is_some() {
                                    p.ok
                                } else {
                                    p.warn
                                },
                            )
                            .flex_none(),
                        ),
                );
            }
        }
        let scope = if state.selected.is_some() {
            "当前任务"
        } else {
            "项目"
        };
        if state.jobs.is_empty() {
            body = body
                .child(label(format!("{scope}暂无作业记录"), BODY, p.muted).mt(px(SECTION_GAP)));
        } else {
            body = body.child(
                label(format!("{scope}最近作业 · 最多 50 条"), BODY, p.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .mt(px(SECTION_GAP)),
            );
        }
        for job in &state.jobs {
            let retry = job
                .retry_at
                .map(|at| format!(" · 可重试 {}", time(at)))
                .unwrap_or_default();
            use orbita::store::EditorJobStatus::*;
            let color = match job.status {
                Failed => p.danger,
                RetryWait => p.warn,
                Published | Notified => p.ok,
                _ => p.muted,
            };
            body = body.child(
                row()
                    .gap(px(12.))
                    .flex_none()
                    .child(
                        label(status_name(job.status), BODY, color)
                            .w(rems(6.))
                            .flex_none(),
                    )
                    .child(
                        label(
                            format!("{} · {} V{}", &job.task[..8], job.target, job.version),
                            BODY,
                            p.ink,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(
                        label(
                            format!("已尝试 {} 次{retry}", job.attempts),
                            CAPTION,
                            p.muted,
                        )
                        .flex_none(),
                    ),
            );
        }
        if state.jobs.iter().any(|j| j.retry_at.is_some()) {
            body = body.child(label(
                "到达重试时间后，选择 Editor 并同步一轮可处理就绪的项目作业。",
                13.,
                p.muted,
            ));
        }
        if self.model.busy().is_none()
            && Request::task(&self.model, TaskOperation::RetryEditor).is_some()
        {
            body = body.child(confirm(
                p,
                "retry-publication",
                "重试当前版本发布…",
                TaskOperation::RetryEditor,
                cx,
            ));
        }

        body
    }
}
