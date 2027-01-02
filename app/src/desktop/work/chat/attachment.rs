use super::*;

impl Desktop {
    pub(in crate::desktop) fn close_composer_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.work.composer_menu = None;
        if let Some(editor) = self.message_editor() {
            window.focus(&editor.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(in crate::desktop) fn composer_menu(
        &self,
        anchor: Point<Pixels>,
        cx: &Context<Self>,
    ) -> Div {
        let p = self.palette;
        let (enabled, can_predict) = self.prediction_menu_state(cx);
        let idle = self.model.busy().is_none();
        let item = |id: &'static str,
                    icon: &'static str,
                    title: &'static str,
                    enabled: bool,
                    action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let row = menu_option(action_row(id), p)
                .aria_label(title)
                .gap_2()
                .when(p.experimental, |r| r.py_2().gap_3())
                .child(glyph(
                    icon,
                    16.,
                    if p.experimental {
                        rgb(MINT).into()
                    } else {
                        p.muted
                    },
                ))
                .child(label(title, BODY, p.ink).when(p.experimental, |s| {
                    s.min_w_0().flex_1().font_weight(FontWeight::BOLD)
                }));
            if enabled {
                row.on_click(cx.listener(move |this, _, w, c| {
                    this.close_composer_menu(w, c);
                    action(this, w, c);
                }))
            } else {
                row.tab_stop(false).cursor_default().opacity(0.5)
            }
            .a11y_disabled(!enabled)
        };
        let menu = named_sheet(p, "composer-menu-frame")
            .w(px(if p.experimental { 330. } else { 290. }))
            .p_1()
            .when(p.experimental, |menu| {
                menu.bg(p.panel).child(
                    work_stage("INPUT")
                        .h(px(76.))
                        .items_end()
                        .justify_end()
                        .pr_2()
                        .pb_2()
                        .child(work_ticket("附件与输入处理", BODY, p.ink, p)),
                )
            })
            .child(item(
                "attach-file",
                "file-text",
                "附加 UTF-8 文本文件 · 最大 128 KiB",
                idle,
                Self::attach_text,
            ))
            .child(item(
                "quick-menu",
                "pencil",
                "输入处理 · 改写与旁注",
                idle && !self.quick_pending(),
                Self::open_quick_menu,
            ))
            .child(item(
                "prediction-settings",
                "settings",
                if enabled {
                    "输入预测 · 开"
                } else {
                    "输入预测 · 关"
                },
                true,
                Self::open_prediction_settings,
            ))
            .when(can_predict, |menu| {
                menu.child(item(
                    "predict-draft",
                    "sparkles",
                    "预测当前草稿",
                    true,
                    Self::predict_current_draft,
                ))
            });
        div()
            .absolute()
            .inset_0()
            .occlude()
            .child(
                div()
                    .id("dismiss-composer-menu")
                    .absolute()
                    .inset_0()
                    .on_click(cx.listener(|this, _, w, c| this.close_composer_menu(w, c))),
            )
            .child(
                anchored()
                    .anchor(Anchor::BottomLeft)
                    .position(anchor)
                    .snap_to_window_with_margin(px(10.))
                    .child(menu),
            )
    }

    fn attach_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.busy().is_some() {
            return;
        }
        let project = self.model.library.project().map(ToOwned::to_owned);
        let thread = self.model.talk.as_ref().map(|chat| chat.id.clone());
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("附加 UTF-8 文本 · 最大 128 KiB".into()),
        });
        cx.spawn_in(window, async move |desktop, cx| {
            let selection = match picker.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Ok(None)) => return,
                _ => {
                    let _ = desktop.update_in(cx, |this, window, cx| {
                        this.error(anyhow::anyhow!("无法打开文件选择器。"), window, cx)
                    });
                    return;
                }
            };
            let Some(path) = selection else { return };
            let result = cx
                .background_executor()
                .spawn(async move { conversation::Attachment::load(&path) })
                .await;
            let _ = desktop.update_in(cx, |this, window, cx| {
                if this.model.page != Page::Chat
                    || !matches!(this.model.conversation.view, View::Messages)
                    || this.model.busy().is_some()
                    || this.model.library.project() != project.as_deref()
                    || this.model.talk.as_ref().map(|chat| &chat.id) != thread.as_ref()
                {
                    return;
                }
                match result {
                    Ok(file) => {
                        this.model.conversation.attachment = Some(file);
                        cx.notify();
                    }
                    Err(error) => this.error(error, window, cx),
                }
            });
        })
        .detach();
    }
}
