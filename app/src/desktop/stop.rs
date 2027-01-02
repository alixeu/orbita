use super::*;

// The platform-independent fallback lets clicks reach the canvas below the
// prompt. Keep the whole window occluded until the user chooses an action.
#[cfg(target_os = "macos")]
pub(super) struct BackgroundPrompt {
    focus: FocusHandle,
    message: String,
    detail: Option<String>,
    actions: Vec<PromptButton>,
}

#[cfg(target_os = "macos")]
impl BackgroundPrompt {
    pub(super) fn new(
        message: &str,
        detail: Option<&str>,
        actions: &[PromptButton],
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus: cx.focus_handle(),
            message: message.into(),
            detail: detail.map(str::to_owned),
            actions: actions.to_vec(),
        }
    }
}

#[cfg(target_os = "macos")]
impl EventEmitter<PromptResponse> for BackgroundPrompt {}

#[cfg(target_os = "macos")]
impl Focusable for BackgroundPrompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[cfg(target_os = "macos")]
impl Render for BackgroundPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(cx);
        let content = ui::col()
            .id("prompt-content")
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(10.))
            .child(
                ui::label(self.message.clone(), 17., p.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(p.experimental, |s| {
                        s.font_weight(FontWeight::BLACK)
                            .relative()
                            .pb(px(12.))
                            .child(ui::ink::rule())
                    })
                    .flex_none(),
            )
            .children(self.detail.clone().map(|detail| {
                ui::label(detail, 14., p.ink)
                    .w_full()
                    .flex_none()
                    .line_height(rems(1.75))
            }));
        let actions = ui::row()
            .justify_end()
            .flex_none()
            .flex_wrap()
            .gap_2()
            .children(self.actions.iter().enumerate().map(|(index, answer)| {
                ui::button(
                    format!("confirm-{index}"),
                    answer.label().clone(),
                    p,
                    matches!(answer, PromptButton::Ok(_)),
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(PromptResponse(index));
                }))
            }));
        let sheet = ui::sheet(p)
            .w(px(480.))
            .max_w_full()
            .max_h(relative(0.85))
            .p_5()
            .gap_5()
            .child(content)
            .child(actions);
        div()
            .id("background-prompt")
            .role(Role::AlertDialog)
            .aria_label(self.message.clone())
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.focus)
            .bg(p.scrim)
            .child(ui::motion::enter(
                sheet,
                "prompt-sheet",
                ui::motion::Entrance::Popover,
            ))
    }
}

impl Desktop {
    pub(super) fn stop_workflow_button(&self, cx: &Context<Self>) -> AnyElement {
        let Some(target) = self.model.stop_target() else {
            return div().into_any_element();
        };
        let background = self
            .model
            .background
            .iter()
            .find(|b| b.target == target && b.active());
        let stopping =
            background.map_or_else(|| self.model.workflow_stopping(), |b| !b.stoppable());
        let enabled = !stopping
            && (background.is_some() || self.model.busy().is_none() || self.model.can_stop());
        let parked = background.is_some();
        let p = self.palette;
        let label = if stopping {
            "停止中"
        } else {
            "全部停止"
        };
        let square = div()
            .size(px(11.))
            .rounded(px(if p.experimental { 0. } else { 2. }))
            .bg(if enabled { p.danger } else { p.disabled });
        let button = if enabled {
            ui::menu_option(ui::action_row("live-stop-workflow"), p)
        } else {
            ui::action_row("live-stop-workflow").role(Role::Button)
        }
        .size(px(30.))
        .rounded(px(if p.experimental { 2. } else { 9. }))
        .when(p.experimental, |s| s.min_h_0().px_0())
        .border_1()
        .border_color(p.danger.opacity(0.32))
        .bg(p.danger.opacity(0.09))
        .flex_none()
        .justify_center()
        .aria_label(label)
        .tooltip(move |w, c| gpui_component::tooltip::Tooltip::new(label).build(w, c))
        .child(square);
        if !enabled {
            use gpui::base::A11yDisabledExt;
            return button.a11y_disabled(true).into_any_element();
        }
        button
            .on_click(cx.listener(move |this, _, window, cx| {
                let target = target.clone();
                if this.model.stop_target().as_ref() != Some(&target) {
                    return this.error(anyhow::anyhow!("运行已变更，请重新确认。"), window, cx);
                }
                let detail = format!(
                    "停止后无法继续此运行。未完成的角色、排队任务、异步作业和等待都将停止。已有消息和成果会保留。\n\n项目  {}\n运行  {}",
                    target.repo.display(),
                    target.id
                );
                let choice = window.prompt(
                    PromptLevel::Warning,
                    "停止当前运行？",
                    Some(&detail),
                    &["取消", "全部停止"],
                    cx,
                );
                cx.spawn_in(window, async move |weak, cx| {
                    if matches!(choice.await, Ok(1)) {
                        let _ = weak.update_in(cx, |this, window, cx| {
                            let result = if this.model.stop_target().as_ref() != Some(&target) {
                                Err(anyhow::anyhow!("运行已变更，请重新确认。"))
                            } else if parked {
                                this.model.stop_background(target)
                            } else if this.model.background.iter().any(|b| b.target == target && b.active()) {
                                Err(anyhow::anyhow!("运行已转入后台，请重新确认。"))
                            } else {
                                this.model.stop_workflow(target)
                            };
                            match result {
                                Ok(()) => this.after_update(window, cx),
                                Err(error) => this.error(error, window, cx),
                            }
                        });
                    }
                })
                .detach();
            }))
            .into_any_element()
    }
}
