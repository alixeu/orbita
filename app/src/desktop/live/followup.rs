use super::*;
use crate::desktop::input::standalone;
use gpui_component::input::{Escape, Textarea, TextareaState};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    project: PathBuf,
    root: String,
    task: String,
    revision: i64,
    session: String,
    anchor: i64,
}

impl Desktop {
    fn followup_target(&self, node: &Node, session: &str) -> Option<Target> {
        let run = self.model.run.as_ref()?;
        if self.model.page != Page::Run
            || run.terminal
            || run.context.damaged
            || run.context.read_only
            || session.trim().is_empty()
            || self.live.inspect.as_ref() != Some(&node.id)
            || node.kind != "agent"
            // These three Pi activities refine a running launch in live_view.
            // Target::current reprojects the lifecycle before every send.
            || !matches!(node.status.as_str(), "running" | "thinking" | "replying" | "tool")
            || node.end.is_some()
        {
            return None;
        }
        let (task, id) = node.id.rsplit_once(':')?;
        let anchor = id.parse().ok()?;
        let link = run
            .context
            .links
            .iter()
            .find(|l| l.task == task && l.event == anchor)?;
        let event = link.record.as_ref()?;
        if event.kind != "pi_session"
            || event.id != anchor
            || event.session != session
            || (task == run.id
                && (event.revision != run.context.revision
                    || link.parent_node.is_empty()
                        && link.parent_session.is_empty()
                        && node.parent.is_none()))
        {
            return None;
        }
        Some(Target {
            project: self.model.library.project()?.to_owned(),
            root: run.id.clone(),
            task: task.into(),
            revision: event.revision,
            session: session.into(),
            anchor,
        })
    }

    pub(super) fn followup(
        &self,
        node: &Node,
        session: &str,
        facts: &Records,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(target) = self.followup_target(node, session) else {
            return div().into_any_element();
        };
        let loaded = self
            .model
            .tracking
            .session
            .as_ref()
            .is_some_and(|(root, key, h)| {
                root == &target.root
                    && key == &node.id
                    && h.anchor == target.anchor
                    && h.session == session
            });
        Composer {
            owner: cx.weak_entity(),
            target,
            numbers: (!loaded).then(|| facts.hook_numbers()),
            covered: self.model.source_page().is_some(),
            p: self.palette,
        }
        .into_any_element()
    }
}

impl Target {
    fn current(&self, desktop: &Desktop) -> bool {
        desktop.model.run.as_ref().is_some_and(|run| {
            timeline::executions(run)
                .iter()
                .find(|n| Some(&n.id) == desktop.live.inspect.as_ref())
                .and_then(|node| desktop.followup_target(node, &self.session))
                .as_ref()
                == Some(self)
        })
    }

    fn send(&self, text: &str, request: &str) -> anyhow::Result<&'static str> {
        orbita_app::engine::sessions::send(
            &self.project,
            &self.root,
            &self.task,
            self.revision,
            &self.session,
            text,
            request,
        )
    }
}

#[derive(gpui::IntoElement)]
struct Composer {
    owner: WeakEntity<Desktop>,
    target: Target,
    numbers: Option<std::collections::HashMap<(i64, i64), String>>,
    covered: bool,
    p: Palette,
}

struct Draft {
    input: Entity<TextareaState>,
    covered: Cell<bool>,
    pending: bool,
    feedback: String,
    retry: Option<(String, String)>,
    history: Option<Result<Vec<String>, String>>,
}

impl RenderOnce for Composer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            owner,
            target,
            numbers,
            covered,
            p,
        } = self;
        let loaded = numbers.is_none();
        let state = window.use_keyed_state(
            SharedString::from(format!("followup-{target:?}")),
            cx,
            |window, cx: &mut Context<Draft>| {
                // During an active scheduler job the regular tracking job cannot run.
                // Read the same verified history without interrupting the scheduler.
                if let Some(numbers) = numbers {
                    let scope = target.clone();
                    cx.spawn(async move |weak, cx| {
                        let result = cx
                            .background_spawn(async move {
                                let history = orbita_app::engine::details::session_history(
                                    &scope.project,
                                    &scope.task,
                                    scope.revision,
                                    scope.anchor,
                                )
                                .map_err(|_| "无法核对会话记录，请重新打开。".to_owned())?;
                                if history.session != scope.session {
                                    return Err("会话已切换，请重新打开。".to_owned());
                                }
                                Ok(history
                                    .events
                                    .iter()
                                    .map(|event| {
                                        let trigger = history.hooks.get(&event.id).unwrap_or(event);
                                        let detail = history
                                            .sent_projections
                                            .get(&event.id)
                                            .unwrap_or(&event.detail);
                                        let line = format!("{}  {}", event.title, detail);
                                        match numbers.get(&(event.revision, event.id)).or_else(
                                            || numbers.get(&(trigger.revision, trigger.id)),
                                        ) {
                                            Some(number) => format!("{number} · {line}"),
                                            None => line,
                                        }
                                    })
                                    .collect())
                            })
                            .await;
                        let _ = weak.update(cx, |draft, cx| {
                            draft.history = Some(result);
                            cx.notify();
                        });
                    })
                    .detach();
                }
                Draft {
                    input: cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .placeholder("向此子会话追问")
                            .auto_grow(2, 5)
                            .soft_wrap(true)
                    }),
                    covered: Cell::new(false),
                    pending: false,
                    feedback: String::new(),
                    retry: None,
                    history: None,
                }
            },
        );
        let draft = state.read(cx);
        let mut body = col()
            .flex_none()
            .gap(px(8.))
            .mt(px(12.))
            .pt(px(12.))
            .border_t_1()
            .border_color(p.line)
            .when(p.experimental, |s| {
                s.border_t_0()
                    .pt_0()
                    .child(div().relative().h(px(7.)).child(ink::rule()))
            });
        if !loaded {
            match &draft.history {
                None => return body.child(label("正在核对会话记录…", 12., p.muted)),
                Some(Err(error)) => return body.child(label(error.clone(), 12., p.danger)),
                Some(Ok(_)) => (),
            }
        }
        let pending = draft.pending;
        // The history panel occludes the mounted editor. Resume an unsent
        // draft only after returning through the last level of this session.
        if draft.covered.replace(covered)
            && !covered
            && !pending
            && !draft.input.read(cx).value().is_empty()
        {
            let focus = draft.input.focus_handle(cx);
            let scope = target.clone();
            let owner = owner.clone();
            window.on_next_frame(move |window, cx| {
                if let Some(owner) = owner.upgrade() {
                    let desktop = owner.read(cx);
                    if desktop.model.source_page().is_none() && scope.current(desktop) {
                        window.focus(&focus, cx);
                    }
                }
            });
        }
        let handle = state.clone();
        let editor_owner = owner.clone();
        let composing = Rc::new(Cell::new(false));
        body = body
            .child(
                action_row("live-followup-input")
                    .w_full()
                    .when(p.experimental, |s| {
                        s.border_l_4()
                            .border_color(if pending { p.disabled } else { p.accent_fill })
                            .pl_1()
                            .bg(p.panel)
                    })
                    // Textarea unmarks composition before bubbling Escape. Observe
                    // it on the way in, leaving the editor first chance to act.
                    .capture_action({
                        let input = draft.input.clone();
                        let composing = composing.clone();
                        move |_: &Escape, _, cx| composing.set(input.read(cx).is_composing())
                    })
                    .on_action(move |_: &Escape, window, cx| {
                        if composing.get() {
                            return;
                        }
                        let Some(owner) = editor_owner.upgrade() else {
                            return;
                        };
                        let desktop = owner.read(cx);
                        if desktop.modal() || desktop.search.is_some() {
                            cx.propagate();
                        } else if desktop.model.source_page().is_none() {
                            // Leave the editor without unmounting its unsent draft.
                            window.focus(&desktop.focus.clone(), cx);
                        }
                    })
                    .on_key_down(|_, _, cx| cx.stop_propagation())
                    .child(standalone(Textarea::new(&draft.input).disabled(pending), p)),
            )
            .child(
                row().justify_end().child(
                    button_enabled(
                        "live-followup-send",
                        if pending {
                            "提交中…"
                        } else {
                            "发送追问"
                        },
                        p,
                        true,
                        !pending,
                    )
                    .when(!pending, |btn| {
                        btn.on_click(move |_, window, cx| {
                            let Some(owner) = owner.upgrade() else { return };
                            let current = target.current(owner.read(cx));
                            handle.update(cx, |draft, cx| {
                                if draft.pending {
                                    return;
                                }
                                cx.notify();
                                if !current {
                                    draft.feedback = "会话已切换，请重新打开。".into();
                                    return;
                                }
                                let text = draft.input.read(cx).value().to_string();
                                if text.trim().is_empty() {
                                    draft.feedback = "请输入追问内容。".into();
                                    return;
                                }
                                let request = draft
                                    .retry
                                    .as_ref()
                                    .filter(|(prior, _)| prior == &text)
                                    .map(|(_, id)| id.clone())
                                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                                draft.retry = Some((text.clone(), request.clone()));
                                draft.pending = true;
                                draft.feedback.clear();
                                let scope = target.clone();
                                let task =
                                    cx.background_spawn(async move { scope.send(&text, &request) });
                                cx.spawn_in(window, async move |weak, cx| {
                                    let result = task.await;
                                    let _ = weak.update_in(cx, |draft, window, cx| {
                                        draft.pending = false;
                                        draft.feedback = match result {
                                            Ok(status) => {
                                                draft.retry = None;
                                                draft.input.update(cx, |input, cx| {
                                                    input.set_value("", window, cx)
                                                });
                                                status.into()
                                            }
                                            Err(error) => format!("追问未确认 · {error}"),
                                        };
                                        cx.notify();
                                    });
                                })
                                .detach();
                            });
                        })
                    }),
                ),
            );
        if !draft.feedback.is_empty() {
            body = body.child(label(draft.feedback.clone(), 12., p.ink));
        }
        if !loaded && let Some(Ok(events)) = &draft.history {
            body = body
                .child(
                    label("会话历史", CAPTION, p.muted)
                        .mt(px(10.))
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .children(events.iter().map(|line| {
                    label(line.clone(), CAPTION, p.ink)
                        .pb(px(8.))
                        .border_b_1()
                        .border_color(p.line)
                }));
        }
        body
    }
}
