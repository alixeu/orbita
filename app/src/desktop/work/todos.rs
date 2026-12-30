use super::*;
use crate::model::todos::todo_rows;
use serde_json::Value;

#[derive(gpui::IntoElement)]
struct TodoActions {
    owner: WeakEntity<Desktop>,
    project: PathBuf,
    thread: String,
    plan: Vec<Value>,
    palette: Palette,
    busy: bool,
    run: Option<String>,
    from_history: bool,
}

type Links = Option<Result<Vec<Value>, String>>;

impl RenderOnce for TodoActions {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = self.palette;
        let key = format!("todos-{:?}-{:?}-{:?}", self.project, self.thread, self.run);
        let state =
            window.use_keyed_state(SharedString::from(key), cx, |_, cx: &mut Context<Links>| {
                // A history receipt already supplies the return link for a run
                // without a plan. There are no Todo attempts to synchronize.
                if self.plan.is_empty() {
                    return None;
                }
                let project = self.project.clone();
                let thread = self.thread.clone();
                let owner = self.owner.clone();
                let plan = self.plan.clone();
                let watch = self.run.is_none();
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
                        let active = watch
                            && result.as_ref().is_ok_and(|links| {
                                crate::model::todos::has_active_todos(&plan, links)
                            });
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
        if let Some(id) = self.run {
            if self.from_history || links.iter().any(|link| link["task_id"] == id) {
                let owner = self.owner;
                let thread = self.thread;
                let project = self.project;
                body = body.child(button("todo-return", "返回来源会话", p, false).on_click(
                    move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            if this.model.library.project() == Some(project.as_path())
                                && this
                                    .model
                                    .talk
                                    .as_ref()
                                    .is_some_and(|chat| chat.id == thread)
                                && this.model.run.as_ref().is_some_and(|r| r.id == id)
                            {
                                // The chat scroll handle survives navigation. Suppress the
                                // new-thread auto-scroll when restoring this same source.
                                this.work.last_turn = this.model.talk.as_ref().map(|chat| {
                                    (project.clone(), thread.clone(), chat.messages.len())
                                });
                                this.dispatch(Action::Go(Page::Chat), window, cx);
                            }
                        });
                    },
                ));
            }
            return body;
        }
        if result.is_none() {
            body = body.child(label("正在同步任务…", CAPTION, p.muted));
        }
        for todo in todo_rows(&self.plan, links) {
            let (status, color) = if todo.completed {
                ("已完成", p.ok)
            } else if let Some(reason) = todo.retry_hold.as_deref() {
                let status = match reason {
                    "unconfirmed_exit" => "退出待确认",
                    "decision" => "等待答复",
                    "unavailable" => "记录待核实",
                    _ => "暂不可重派",
                };
                (status, p.warn)
            } else if !todo.phase.is_empty() {
                (
                    orbita_app::engine::details::phase_name(&todo.phase),
                    if todo.retryable() { p.warn } else { p.accent },
                )
            } else if self.plan[todo.index]["status"] == "in_progress" {
                ("进行中", p.accent)
            } else {
                ("待办", p.muted)
            };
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
                .child(label(todo.step.clone(), BODY, p.ink).flex_1().min_w_0())
                .child(label(status, CAPTION, color).flex_none());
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
        let (Some(project), Some(chat)) = (self.model.library.project(), &self.model.talk) else {
            return div();
        };
        let run = self
            .model
            .run
            .as_ref()
            .filter(|_| self.model.page == Page::Run);
        let from_history = run.is_some_and(|r| {
            chat.related_workflows
                .iter()
                .any(|link| link["task_id"] == r.id)
        });
        if chat.plan.is_empty() && !from_history {
            return div();
        }
        div().child(TodoActions {
            owner: cx.weak_entity(),
            project: project.to_owned(),
            thread: chat.id.clone(),
            plan: chat.plan.clone(),
            palette: self.palette,
            busy: self.model.busy().is_some(),
            run: run.map(|r| r.id.clone()),
            from_history,
        })
    }
}
