use super::super::ui::{
    BODY, CAPTION, action_row, button, col, glyph, ink, label,
    motion::{Entrance, enter},
    row, row_selection, sheet, ticket_option,
};
use super::{CancelOnDrop, Config, Desktop, Prediction};
use crate::desktop::input::standalone;
use gpui::{prelude::*, *};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use orbita_app::engine::{
    prediction::LEVELS,
    provider::{self, Catalog},
};
use std::path::PathBuf;

fn levels(catalog: Option<&Catalog>, model: &str) -> Vec<&'static str> {
    let available = catalog.and_then(|models| models.get(model));
    LEVELS
        .into_iter()
        .filter(|level| {
            model.is_empty()
                || available.is_some_and(|choices| choices.iter().any(|choice| choice == level))
        })
        .collect()
}

pub(super) struct Form {
    previous: Option<FocusHandle>,
    enabled: bool,
    thinking: String,
    model: Entity<InputState>,
    prompt: Entity<TextareaState>,
    tips: Entity<TextareaState>,
    imported: Option<PathBuf>,
    import: Option<Task<()>>,
    catalog: Option<Catalog>,
    discovery: Option<(CancelOnDrop, Task<()>)>,
    catalog_status: SharedString,
    _model_changes: Subscription,
}
impl Form {
    fn new(
        config: Config,
        previous: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        let model = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("provider/model · 留空使用 Pi 默认模型")
                .default_value(config.model)
        });
        let changes = cx.subscribe(&model, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let mut input = |value: String, placeholder: &'static str, rows| {
            cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder(placeholder)
                    .auto_grow(rows, rows)
                    .soft_wrap(true)
                    .default_value(value)
            })
        };
        Self {
            previous,
            enabled: config.enabled,
            thinking: config.thinking,
            model,
            prompt: input(config.prompt, "自定义提示词", 2),
            tips: input(config.tips, "tips.md", 9),
            imported: None,
            import: None,
            catalog: None,
            discovery: None,
            catalog_status: "".into(),
            _model_changes: changes,
        }
    }
    fn config(&self, cx: &App) -> Config {
        Config {
            enabled: self.enabled,
            thinking: self.thinking.clone(),
            model: self.model.read(cx).value().trim().into(),
            prompt: self.prompt.read(cx).value().to_string(),
            tips: self.tips.read(cx).value().to_string(),
        }
    }
}

impl Desktop {
    // Looking up prediction capabilities must not take the chat worker or
    // replace a project's role catalog. Closing the form drops the lookup.
    fn load_prediction_models(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &mut self.prediction.form else {
            return;
        };
        if form.discovery.is_some() {
            return;
        }
        form.catalog = None;
        form.catalog_status = "正在读取本机 Pi 模型…".into();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel = CancelOnDrop(stop.clone());
        let task = cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { provider::prediction_catalog(&stop) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let Some(form) = &mut this.prediction.form else {
                    return;
                };
                form.discovery = None;
                form.catalog_status = match result {
                    Ok(models) if models.is_empty() => {
                        "未找到可用模型，请在 Pi 中运行 /login 后重新读取。".into()
                    }
                    Ok(models) => {
                        let status = format!("本机 Pi · {} 个可用模型", models.len());
                        form.catalog = Some(models);
                        status.into()
                    }
                    Err(error) => error.to_string().into(),
                };
                cx.notify();
            });
        });
        form.discovery = Some((cancel, task));
        cx.notify();
    }

    pub(in crate::desktop) fn ensure_prediction_config(&mut self) {
        let root = self.model.library.root();
        if self.prediction.root.as_deref() == Some(root) {
            return;
        }
        let mut prediction = Prediction {
            root: Some(root.to_owned()),
            ..Default::default()
        };
        match Config::load(root) {
            Ok(config) => prediction.config = config,
            Err(_) => prediction.status = "读取失败，预测已关闭".into(),
        }
        self.prediction = prediction;
    }

    pub(in crate::desktop) fn prediction_menu_state(&self, cx: &Context<Self>) -> (bool, bool) {
        let can_run = self.prediction.request.is_none()
            && self.prediction_available()
            // Manual completion moves the caret to the end, including on restored drafts.
            && super::completable(self.model.value(super::Key::Message))
            && self.field_selection(super::Key::Message, cx).is_some_and(|range| range.is_empty());
        (self.prediction.config.enabled, can_run)
    }

    pub(in crate::desktop) fn open_prediction_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_prediction(cx);
        self.prediction.form = Some(Form::new(
            self.prediction.config.clone(),
            window.focused(cx),
            window,
            cx,
        ));
        self.load_prediction_models(cx);
        window.focus(&self.popup, cx);
        cx.notify();
    }

    pub(in crate::desktop) fn prediction_hint(&self, cx: &Context<Self>) -> AnyElement {
        let Some(request) = self.prediction.request.as_ref() else {
            return if self.prediction.status.is_empty() {
                div().hidden().into_any_element()
            } else {
                label(self.prediction.status.clone(), CAPTION, self.palette.muted)
                    .into_any_element()
            };
        };
        let Some(suffix) = request.suffix.as_ref() else {
            return label("预测中…", CAPTION, self.palette.muted).into_any_element();
        };
        let p = self.palette;
        let preview = suffix.clone();
        enter(
            row()
                .flex_none()
                .gap_1()
                .child(
                    button("accept-prediction", "Tab 接受", p, p.experimental)
                        .h(px(24.))
                        .px(px(6.))
                        .text_size(rems(CAPTION / BODY))
                        .bg(transparent_black())
                        .text_color(if p.experimental { p.ink } else { p.muted })
                        .aria_label(format!("接受预测 · {preview}"))
                        .tooltip(move |w, c| {
                            gpui_component::tooltip::Tooltip::new(preview.clone()).build(w, c)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, w, c| this.prediction_key(true, w, c)),
                        ),
                )
                .child(
                    button("dismiss-prediction", "Esc 取消", p, false)
                        .h(px(24.))
                        .px(px(6.))
                        .text_size(rems(CAPTION / BODY))
                        .bg(transparent_black())
                        .text_color(if p.experimental { p.ok } else { p.muted })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, w, c| this.prediction_key(false, w, c)),
                        ),
                ),
            "prediction-hint",
            Entrance::Row,
        )
        .into_any_element()
    }

    pub(in crate::desktop) fn prediction_form_open(&self) -> bool {
        self.prediction.form.is_some()
    }

    pub(in crate::desktop) fn close_prediction_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.prediction.form.take().and_then(|form| form.previous);
        self.prediction.status = "".into();
        window.focus(previous.as_ref().unwrap_or(&self.focus), cx);
        cx.notify();
    }

    pub(in crate::desktop) fn prediction_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        let form = self.prediction.form.as_ref()?;
        let p = self.palette;
        let section = |number: &'static str, title: &'static str| {
            if p.experimental {
                row()
                    .gap_1()
                    .child(
                        row()
                            .relative()
                            .px_2()
                            .py_1()
                            .child(ink::ticket(p.accent_fill, p.ink))
                            .child(
                                label(number, BODY, p.ink)
                                    .italic()
                                    .font_weight(FontWeight::BLACK),
                            ),
                    )
                    .child(
                        row()
                            .relative()
                            .px_3()
                            .py_1()
                            .child(ink::ticket(p.ink, p.panel))
                            .child(label(title, BODY, p.panel).font_weight(FontWeight::BLACK)),
                    )
            } else {
                label(title, BODY, p.ink).font_weight(FontWeight::MEDIUM)
            }
        };
        let control = |id, title| {
            button(id, title, p, false)
                .h(px(26.))
                .px_2()
                .text_size(rems(CAPTION / BODY))
        };
        let catalog = form.catalog.as_ref();
        let model = form.model.read(cx).value();
        let selected = model.trim();
        let mut effort = row().flex_none().flex_wrap().gap_1().child(label(
            "思考强度",
            CAPTION,
            if p.experimental { p.ok } else { p.muted },
        ));
        let supported = levels(catalog, selected);
        let fixed = supported == ["off"];
        for level in supported {
            let active = level == form.thinking;
            effort = effort.child(
                button(
                    format!("prediction-level-{level}"),
                    if fixed {
                        "仅支持关闭"
                    } else if level == "off" {
                        "关闭"
                    } else {
                        level
                    },
                    p,
                    active,
                )
                .h(px(24.))
                .px_2()
                .text_size(rems(CAPTION / BODY))
                .aria_selected(active)
                .when(!p.experimental, |s| s.rounded_full())
                .overflow_hidden()
                .when(!active, |b| b.bg(transparent_black()).text_color(p.muted))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = &mut this.prediction.form {
                        form.thinking = level.into();
                        cx.notify();
                    }
                })),
            );
        }
        let choices = catalog.filter(|models| !models.is_empty()).map(|models| {
            let mut list = col()
                .id("prediction-models")
                .flex_none()
                .max_h(px(128.))
                .overflow_y_scroll();
            for (index, id) in models.keys().enumerate() {
                let active = selected == id;
                let id = id.clone();
                list = list.child(
                    ticket_option(
                        action_row(format!("prediction-model-{index}")),
                        p,
                        active,
                        p.ink,
                        p.accent_fill,
                    )
                    .aria_label(id.clone())
                    .when(p.experimental, |s| {
                        let full_id = id.clone();
                        s.tooltip(move |w, c| {
                            gpui_component::tooltip::Tooltip::new(full_id.clone()).build(w, c)
                        })
                    })
                    .bg(row_selection(p, active))
                    .aria_selected(active)
                    .when(p.experimental, |s| {
                        s.gap_2().child(self.model_number(index, active))
                    })
                    .child(
                        label(
                            id.clone(),
                            CAPTION,
                            if active && p.experimental {
                                p.panel
                            } else {
                                p.ink
                            },
                        )
                        .when(active && p.experimental, |s| {
                            s.font_weight(FontWeight::BLACK)
                        })
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                    )
                    .when(active, |item| {
                        item.child(glyph(
                            "check",
                            15.,
                            if p.experimental { p.panel } else { p.accent },
                        ))
                    })
                    .on_click(cx.listener(move |this, _, w, c| {
                        if let Some(form) = &mut this.prediction.form {
                            form.model
                                .update(c, |state, c| state.set_value(id.clone(), w, c));
                            let options = levels(form.catalog.as_ref(), &id);
                            if !options.contains(&form.thinking.as_str())
                                && let Some(first) = options.first()
                            {
                                form.thinking = (*first).into();
                            }
                            c.notify();
                        }
                    })),
                );
            }
            enter(
                col().flex_none().child(list),
                "prediction-catalog",
                Entrance::Row,
            )
        });
        let fields = col()
            .id("prediction-form")
            .when(p.experimental, |s| s.bg(p.bg))
            .w_full()
            .min_h_0()
            .flex_auto()
            .overflow_y_scroll()
            .gap_3()
            .px_5()
            .py_3()
            .child(
                row()
                    .flex_none()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        control(
                            "prediction-toggle",
                            if form.enabled {
                                "已开启"
                            } else {
                                "已关闭"
                            },
                        )
                        .aria_selected(form.enabled)
                        .when(form.enabled, |b| if p.experimental {b.bg(p.ink).text_color(p.panel)} else {b.bg(p.soft).text_color(p.accent)})
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(form) = &mut this.prediction.form {
                                form.enabled = !form.enabled;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        control("prediction-discover", "重新读取").on_click(cx.listener(
                            |this, _, _, c| this.load_prediction_models(c),
                        )),
                    ),
            )
            .child(label(form.catalog_status.clone(), CAPTION, p.muted).flex_none())
            .child(label(
                "开启后会把草稿、上一条对话、自定义提示词和帮助文件发送给 Pi 模型，可能产生费用。",
                CAPTION,
                p.muted,
            ).flex_none())
            .child(row().flex_none().gap_2()
                .child(section("01","预测模型").flex_1())
                .when(!selected.is_empty(), |row| row.child(
                    control("prediction-use-default", "沿用 Pi 默认模型").on_click(cx.listener(|this, _, w, c| {
                        if let Some(form) = &this.prediction.form {
                            form.model.update(c, |state, c| state.set_value("", w, c));
                        }
                    }))
                )))
            .child(standalone(Input::new(&form.model).w_full().flex_none(), p))
            .children(choices)
            .child(effort)
            .when(!selected.is_empty() && catalog.is_some_and(|models| !models.contains_key(selected)), |pane| {
                pane.child(label("未找到该模型，请选择列表中的模型或重新读取。", CAPTION, p.danger).flex_none())
            })
            .when(selected.is_empty(), |pane| {
                pane.child(label("留空时由 Pi 选择默认模型，并按模型能力调整思考强度。", CAPTION, p.muted).flex_none())
            })
            .child(section("02","自定义提示词").flex_none())
            .child(standalone(Textarea::new(&form.prompt).w_full().flex_none(), p))
            .child(
                row()
                    .flex_none()
                    .gap_1()
                    .flex_wrap()
                    .child(section("03","tips.md"))
                    .child(
                        control("prediction-import", "导入 Markdown")
                            .on_click(cx.listener(|this, _, w, c| this.import_tips(None, w, c))),
                    )
                    .when_some(
                        self.model.library.project().map(|p| p.join("tips.md")),
                        |row, path| {
                            row.child(
                                control("prediction-import-project", "导入项目 tips.md").on_click(
                                    cx.listener(move |this, _, w, c| {
                                        if this.model.library.project() == path.parent() {
                                            this.import_tips(Some(path.clone()), w, c);
                                        }
                                    }),
                                ),
                            )
                        },
                    )
                    .child(
                        control("prediction-reload", "重载已保存内容").on_click(cx.listener(
                            |this, _, w, c| match Config::load(this.model.library.root()) {
                                Ok(config) => this.replace_tips(config.tips, w, c),
                                Err(_) => {
                                    this.prediction.status = "读取失败".into();
                                    c.notify();
                                }
                            },
                        )),
                    )
                    .child(
                        control("prediction-reset-file", "恢复内置 tips.md").on_click(cx.listener(
                            |this, _, w, c| this.replace_tips(Config::default().tips, w, c),
                        )),
                    ),
            )
            .when_some(form.imported.clone(), |pane, path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                pane.child(row().flex_none().gap_2()
                    .child(label(name, CAPTION, p.muted).flex_1().min_w_0().truncate())
                    .child(control("prediction-refresh", "重新导入原文件")
                        .on_click(cx.listener(move |this, _, w, c| this.import_tips(Some(path.clone()), w, c)))))
            })
            .child(label("保存的是 Markdown 内容副本，原文件不会被修改。", CAPTION, p.muted).flex_none())
            .child(standalone(Textarea::new(&form.tips).w_full().flex_none(), p));
        let footer = row()
            .when(p.experimental, |s| {
                s.bg(p.panel).border_t_2().border_color(p.ink).pt_3()
            })
            .flex_none()
            .px_5()
            .pb_4()
            .gap_2()
            .flex_wrap()
            .child(
                control("prediction-default", "恢复默认配置").on_click(cx.listener(
                    |this, _, w, c| {
                        let previous = this.prediction.form.take().and_then(|form| form.previous);
                        this.prediction.form = Some(Form::new(Config::default(), previous, w, c));
                        this.load_prediction_models(c);
                        this.prediction.status = "待保存".into();
                        c.notify();
                    },
                )),
            )
            .child(div().flex_1())
            .child(
                control("prediction-close", "取消").on_click(cx.listener(|this, _, w, c| {
                    this.close_prediction_form(w, c);
                })),
            )
            .child(
                button("prediction-save", "保存", p, true)
                    .h(px(24.))
                    .on_click(cx.listener(|this, _, w, c| {
                        let Some(form) = &this.prediction.form else {
                            return;
                        };
                        if form.import.is_some() {
                            this.prediction.status = "正在导入 Markdown，请稍候。".into();
                            c.notify();
                            return;
                        }
                        let config = form.config(c);
                        if config.enabled && !config.model.is_empty() && form.discovery.is_some() {
                            this.prediction.status = "正在核对预测模型，请稍候。".into();
                            c.notify();
                            return;
                        }
                        if config.enabled
                            && !config.model.is_empty()
                            && form
                                .catalog
                                .as_ref()
                                .is_none_or(|models| !models.contains_key(&config.model))
                        {
                            this.prediction.status = "预测模型不可用，请重新读取模型。".into();
                            c.notify();
                            return;
                        }
                        if config.enabled
                            && !levels(form.catalog.as_ref(), &config.model)
                                .contains(&config.thinking.as_str())
                        {
                            this.prediction.status = "该模型不支持当前思考强度".into();
                            c.notify();
                            return;
                        }
                        if this.prediction.root.as_deref() != Some(this.model.library.root()) {
                            this.prediction.status = "当前工作流库已更改，请重新打开设置。".into();
                        } else if let Err(error) = config.save(this.model.library.root()) {
                            this.prediction.status = format!("保存失败 · {error}").into();
                        } else {
                            this.prediction.config = config;
                            this.close_prediction_form(w, c);
                            this.prediction.status = "已保存".into();
                        }
                        c.notify();
                    })),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(p.scrim)
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .child(enter(
                    sheet(p)
                        .w(px(if p.experimental { 640. } else { 560. }))
                        .max_w_full()
                        .max_h(px(576.))
                        .child(if p.experimental {
                            self.model_banner("PREDICT", "输入预测")
                        } else {
                            row()
                                .gap_2()
                                .px_5()
                                .pt_4()
                                .flex_none()
                                .child(glyph("keyboard", 18., p.accent))
                                .child(
                                    label("输入预测", 16., p.ink).font_weight(FontWeight::SEMIBOLD),
                                )
                        })
                        .child(fields)
                        .when(!self.prediction.status.is_empty(), |s| {
                            s.child(
                                label(self.prediction.status.clone(), CAPTION, p.muted)
                                    .px_5()
                                    .pb_2()
                                    .flex_none(),
                            )
                        })
                        .child(footer),
                    "prediction-sheet",
                    Entrance::Popover,
                )),
        )
    }

    fn replace_tips(&mut self, text: String, w: &mut Window, c: &mut Context<Self>) {
        if let Some(form) = &mut self.prediction.form {
            form.import = None;
            form.imported = None;
            form.tips.update(c, |state, c| state.set_value(text, w, c));
            self.prediction.status = "待保存".into();
            c.notify();
        }
    }

    fn import_tips(&mut self, file: Option<PathBuf>, w: &mut Window, c: &mut Context<Self>) {
        let Some(form) = &mut self.prediction.form else {
            return;
        };
        let previous = form.tips.read(c).value();
        let picker = file.is_none().then(|| {
            c.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("导入 Markdown 帮助文件".into()),
            })
        });
        // Replacing the form or starting another import cancels this task.
        form.import = Some(c.spawn_in(w, async move |weak, c| {
            let selected = match picker {
                None => Ok(file),
                Some(picker) => match picker.await {
                    Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                    _ => Err("无法打开文件选择器。".to_owned()),
                },
            };
            let result = match selected {
                Ok(Some(path)) => {
                    c.background_executor()
                        .spawn(async move {
                            let text = Config::import(&path)
                                .map_err(|error| format!("导入失败 · {error}"))?;
                            Ok(Some((path, text)))
                        })
                        .await
                }
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            let _ = weak.update_in(c, |this, w, c| {
                let Some(form) = &mut this.prediction.form else {
                    return;
                };
                form.import = None;
                match result {
                    Ok(Some((path, text))) => {
                        if form.tips.read(c).value() != previous || form.tips.read(c).is_composing()
                        {
                            this.prediction.status = "内容已更改，请重新导入。".into();
                        } else {
                            form.tips.update(c, |state, c| state.set_value(text, w, c));
                            form.imported = Some(path);
                            this.prediction.status = "已导入，保存后生效。".into();
                        }
                    }
                    Ok(None) => {}
                    Err(message) => this.prediction.status = message.into(),
                }
                c.notify();
            });
        }));
    }
}
