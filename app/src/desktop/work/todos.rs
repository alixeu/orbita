use super::*;
use crate::model::todos::todo_rows;
use serde_json::Value;

#[derive(gpui::IntoElement)]
struct TodoActions {
    owner: WeakEntity<Desktop>,
    project: PathBuf,
    thread: String,
    plan: Vec<Value>,
    version: i64,
    palette: Palette,
    busy: bool,
    target: Option<usize>,
}

type Links = Option<Result<Vec<Value>, String>>;

impl RenderOnce for TodoActions {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = self.palette;
        let key = format!(
            "todos-{:?}-{:?}-{}",
            self.project, self.thread, self.version
        );
        let state =
            window.use_keyed_state(SharedString::from(key), cx, |_, cx: &mut Context<Links>| {
                let project = self.project.clone();
                let thread = self.thread.clone();
                let owner = self.owner.clone();
                let plan = self.plan.clone();
                cx.spawn(async move |weak, cx| {
                    loop {
                        let repo = project.clone();
                        let source = thread.clone();
                        let result = cx
                            .background_spawn(async move {
                                orbita_app::engine::sessions::todo_links(&repo, &source)
                                    .map_err(|e| e.to_string())
                            })
                            .await;
                        let active = result
                            .as_ref()
                            .is_ok_and(|links| crate::model::todos::has_active_todos(&plan, links));
                        if weak.upgrade().is_none() {
                            break;
                        }
                        if let Ok(links) = &result {
                            let _ = owner.update(cx, |desktop, cx| {
                                if desktop.model.sync_todos(&project, &thread, &plan, links) {
                                    cx.notify();
                                }
                            });
                        }
                        if weak
                            .update(cx, |current, cx| {
                                if current.as_ref() != Some(&result) {
                                    *current = Some(result);
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                        if !active {
                            break;
                        }
                        cx.background_executor()
                            .timer(std::time::Duration::from_secs(5))
                            .await;
                        if weak.upgrade().is_none() {
                            break;
                        }
                    }
                })
                .detach();
                None
            });
        let mut body = col().min_w_0().gap_2().flex_shrink_0();
        let result = state.read(cx);
        let links = result.as_ref().and_then(|r| r.as_ref().ok());
        if let Some(Err(error)) = result {
            body = body.child(label(format!("任务同步失败 · {error}"), CAPTION, p.danger));
        }
        let ready = links.is_some();
        let links = links.map_or(&[][..], Vec::as_slice);
        if result.is_none() {
            body = body.child(label("正在同步任务…", CAPTION, p.muted));
        }
        let mut rows = todo_rows(&self.plan, links);
        // Pin the matching original item first even in a long, regenerated list.
        rows.sort_by_key(|todo| Some(todo.index) != self.target);
        for todo in rows {
            let focused = Some(todo.index) == self.target;
            let hold = todo.retry_hold.as_deref().map(|reason| match reason {
                "unconfirmed_exit" => "退出待确认",
                "decision" => "等待答复",
                "unavailable" => "记录待核实",
                _ => "暂不可重派",
            });
            let (status, color) = match todo.phase.as_str() {
                "failed" => ("运行失败", p.danger),
                "cancelled" => ("待办 · 已停止", p.warn),
                "blocked" => ("已阻塞", p.warn),
                _ if todo.completed => ("已完成", p.ok),
                "done" if hold.is_some() => ("待核实", p.warn),
                "" if self.plan[todo.index]["status"] == "in_progress" => ("进行中", p.accent),
                "" => ("待办", p.muted),
                phase => (orbita_app::engine::details::phase_name(phase), p.accent),
            };
            let reason = todo.reason.as_deref().filter(|text| !text.is_empty());
            let details = reason
                .into_iter()
                .chain(hold)
                .collect::<Vec<_>>()
                .join(" · ");
            let attempt = todo.task.as_deref().map(crate::desktop::live::compact_id);
            let line = row()
                .w_full()
                .min_w_0()
                .gap_2()
                .flex_none()
                .items_start()
                .child(glyph(
                    if todo.completed {
                        "circle-check"
                    } else {
                        "circle"
                    },
                    15.,
                    color,
                ))
                .when(focused, |r| r.bg(p.selected).rounded(px(6.)).p_1())
                .when(p.experimental, |r| {
                    r.rounded_none().flex_wrap().child(
                        label(format!("{:02}", todo.index + 1), 16., p.ok)
                            .italic()
                            .font_weight(FontWeight::BLACK),
                    )
                })
                .child(
                    label(
                        if p.experimental {
                            todo.step.to_string()
                        } else {
                            format!("{}. {}", todo.index + 1, todo.step)
                        },
                        BODY,
                        p.ink,
                    )
                    .flex_1()
                    .min_w_0()
                    .when(p.experimental, |s| s.min_w(px(112.))),
                )
                .child(if p.experimental {
                    work_ticket(status, CAPTION, color, p)
                } else {
                    label(status, CAPTION, color).flex_none()
                })
                .when_some(attempt, |r, id| {
                    r.child(label(format!("#{id}"), CAPTION, p.muted))
                });
            let line = col()
                .flex_none()
                .gap_1()
                .when(p.experimental, |s| {
                    s.bg(p.panel)
                        .p_2()
                        .border_l(px(3.))
                        .border_color(if focused { p.accent_fill } else { color })
                })
                .child(line)
                .when(!details.is_empty(), |v| {
                    v.child(
                        label(
                            details,
                            CAPTION,
                            if todo.phase == "failed" {
                                p.danger
                            } else {
                                p.warn
                            },
                        )
                        .pl(px(23.))
                        .flex_none(),
                    )
                });
            if !ready || (todo.completed && todo.task.is_none()) {
                body = body.child(line);
                continue;
            }
            let title = if todo.task.is_some() {
                "查看任务"
            } else {
                "转为任务"
            };
            let retryable = todo.retryable();
            let mut actions = row().gap_1().flex_wrap().pl(px(23.));
            for retry in [false, true]
                .into_iter()
                .take(if retryable { 2 } else { 1 })
            {
                let todo = todo.clone();
                let owner = self.owner.clone();
                let project = self.project.clone();
                let thread = self.thread.clone();
                let control = button_enabled(
                    format!(
                        "todo-{}-{}",
                        if retry { "retry" } else { "open" },
                        todo.index
                    ),
                    if retry { "重新派单" } else { title },
                    p,
                    false,
                    !self.busy,
                )
                .px_2()
                .h(px(24.))
                .text_size(rems(CAPTION / BODY));
                actions = actions.child(control.when(!self.busy, |control| {
                    control.on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.flush_inputs(cx);
                            match this.model.open_todo(&project, &thread, &todo, retry) {
                                Ok(()) => this.after_update(window, cx),
                                Err(err) => this.error(err, window, cx),
                            }
                        });
                    })
                }));
            }
            body = body.child(col().flex_none().gap_1().child(line).child(actions));
        }
        body
    }
}

impl Desktop {
    pub(crate) fn todo_actions(&self, cx: &Context<Self>) -> Div {
        if self.model.page == Page::Run {
            let Some(run) = self.model.run.as_ref().filter(|run| {
                !run.context.read_only
                    && !run.context.damaged
                    && run.context.source_thread.is_some()
            }) else {
                return div();
            };
            let id = run.id.clone();
            let busy = self.model.busy().is_some();
            return div().child(
                button_enabled("todo-return", "返回来源会话", self.palette, false, !busy).when(
                    !busy,
                    |b| {
                        b.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            this.close_live_menu(window, cx);
                            this.open_chat_info(
                                ChatAction::ReturnToSource(id.clone()),
                                event,
                                window,
                                cx,
                            );
                        }))
                    },
                ),
            );
        }
        let (Some(project), Some(chat)) = (self.model.library.project(), &self.model.talk) else {
            return div();
        };
        if chat.plan.is_empty() {
            return div();
        }
        div().child(TodoActions {
            owner: cx.weak_entity(),
            project: project.to_owned(),
            thread: chat.id.clone(),
            plan: chat.plan.clone(),
            version: chat.version,
            palette: self.palette,
            busy: self.model.busy().is_some(),
            target: self
                .model
                .conversation
                .returning_task
                .as_deref()
                .and_then(|id| chat.workflow_item(id)),
        })
    }
}
