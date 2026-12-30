use super::super::ui::heading;
use super::*;

impl Desktop {
    pub(super) fn workflow_library(&self, window: &Window, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let m = &self.model;
        let pick = m.page == Page::Pick;
        let compact = self.content_width(window) < 900. || self.content_height(window) < 676.;
        let title = row()
            .gap_2()
            .flex_none()
            .child(action(
                cx,
                icon_button("library-back", "arrow-left", p).aria_label("返回"),
                Action::Go(if pick && m.launch.has_source() {
                    m.launch.origin_page()
                } else {
                    Page::Studio
                }),
            ))
            .child(heading(
                if pick {
                    "选择任务工作流"
                } else {
                    "工作流库"
                },
                p,
            ));
        let mut tools = row()
            .flex_wrap()
            .gap_2()
            .child(action(
                cx,
                link("import", "folder-open", "导入", p),
                Action::Import,
            ))
            .child(action(
                cx,
                link("new-raw", "file-code-2", "手写模板", p),
                Action::Go(Page::Blank),
            ));
        tools = if pick {
            tools.child(action(
                cx,
                button("new-from-model", "会话起草模板", p, true),
                Action::Conversation(conversation::Command::Build),
            ))
        } else {
            tools
                .child(edit(
                    cx,
                    button("new-reply", "单角色回复", p, false),
                    Edit::NewReply,
                ))
                .child(edit(
                    cx,
                    button("new-flow", "新建工作流", p, true),
                    Edit::Home,
                ))
        };
        let top = row()
            .flex_none()
            .justify_between()
            .flex_wrap()
            .gap_2()
            .child(title)
            .child(tools);
        let mut list = scroll(if pick {
            "choose-workflow"
        } else {
            "workflow-copies"
        })
        .gap(px(if compact { 2. } else { 4. }));
        let row_item = |icon: &str, title: String, detail: String| {
            row()
                .w_full()
                .flex_none()
                .gap_3()
                .px_3()
                .py(px(if compact { 8. } else { 11. }))
                .rounded(px(CONTROL_RADIUS))
                .child(glyph(icon, 20., p.muted))
                .child(
                    col()
                        .min_w_0()
                        .flex_1()
                        .gap(px(2.))
                        .child(
                            label(title, 14., p.ink)
                                .font_weight(FontWeight::MEDIUM)
                                .truncate(),
                        )
                        .child(label(detail, CAPTION, p.muted).truncate()),
                )
        };
        if !pick {
            if let Some(d) = &m.studio.draft
                && (m.studio.dirty() || m.studio.overlay() || m.studio.prose.inline.is_some())
            {
                list = list.child(
                    row_item("pencil-line", d.name().into(), "正在编辑".into()).child(action(
                        cx,
                        button("return-studio", "继续编辑", p, false),
                        Action::Go(Page::Studio),
                    )),
                );
            }
            for (index, name) in m.studio.parked() {
                list = list.child(
                    row_item("archive-restore", name, "未完成的草稿".into()).child(edit(
                        cx,
                        button(format!("restore-{index}"), "恢复草稿", p, false),
                        Edit::Restore(index),
                    )),
                );
            }
            if m.has_template_preview() {
                list = list.child(
                    row_item(
                        "file-code-2",
                        "原始模板".into(),
                        "保留上次编辑的 JSON".into(),
                    )
                    .child(action(
                        cx,
                        button("open-preview", "继续编辑", p, false),
                        Action::Go(Page::Preview),
                    )),
                );
            }
            for (uid, title) in m.parked_templates() {
                list = list.child(row_item("file-code-2", title, "未保存的模板".into()).child(
                    action(
                        cx,
                        button(format!("restore-preview-{uid}"), "恢复模板", p, false),
                        Action::RestoreTemplate(uid),
                    ),
                ));
            }
        }
        let copies = m.library.choices();
        list = list
            .child(
                row()
                    .flex_none()
                    .gap_2()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .child(label("已保存的工作流", BODY, p.ink).font_weight(FontWeight::SEMIBOLD))
                    .child(label(copies.len().to_string(), BODY, p.muted)),
            )
            .child(divider(p));
        if copies.is_empty() {
            list = list.child(
                col()
                    .flex_none()
                    .items_center()
                    .py_8()
                    .gap_3()
                    .child(glyph("layers", 32., p.faint))
                    .child(
                        label("还没有已保存的工作流", BODY, p.ink)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(label(
                        "可以导入已有定义，也可以新建一份工作流。",
                        13.,
                        p.muted,
                    )),
            );
        }
        for (key, name) in copies {
            let active = m.library.active() == Some(key);
            let description = if active && let Some(w) = &m.library.workflow {
                format!(
                    "当前模板  ·  {} 位角色  ·  {} 条规则",
                    w.roles.len(),
                    w.hooks.len()
                )
            } else {
                format!("全局模板  ·  {}", key.chars().take(8).collect::<String>())
            };
            let mut item = row_item("workflow", name.into(), description);
            if pick {
                item = item.child(action(
                    cx,
                    button(format!("choose-{key}"), "使用此模板", p, active),
                    Action::ChooseWorkflow(key.into()),
                ));
            } else if self.build.deleting.as_deref() == Some(key) {
                item = item
                    .child(label("永久删除此模板？", 13., p.danger))
                    .child(
                        button("cancel-delete", "取消", p, false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.build.deleting = None;
                                cx.notify();
                            },
                        )),
                    )
                    .child(action(
                        cx,
                        button("delete-copy", "确认删除", p, false).text_color(p.danger),
                        Action::DeleteCopy(key.into()),
                    ));
            } else {
                // Keep the open target separate from the other actions in this row.
                let open = item
                    .w_auto()
                    .min_w_0()
                    .flex_1()
                    .id(SharedString::from(format!("open-{key}")))
                    .role(Role::Button)
                    .aria_label(format!("打开工作流 {name}"))
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .border_1()
                    .border_color(transparent_black())
                    .focus_visible(move |s| s.border_color(p.focus))
                    .tooltip(|window, cx| {
                        gpui_component::tooltip::Tooltip::new("打开工作流").build(window, cx)
                    });
                item = row()
                    .group("saved-workflow")
                    .flex_none()
                    .w_full()
                    .pr_2()
                    .gap_1()
                    .rounded(px(CONTROL_RADIUS))
                    .child(edit(cx, open, Edit::Open(key.into())));
                if active {
                    item = item.child(action(
                        cx,
                        link("export-active", "download", "导出已保存版本", p),
                        Action::Export,
                    ));
                }
                let id = key.to_owned();
                item = item
                    .child(edit(
                        cx,
                        link(format!("reuse-{key}"), "copy", "复用为新草稿", p)
                            .aria_label(format!("复用 {name} 为新草稿")),
                        Edit::Copy(key.into()),
                    ))
                    .child(
                        icon_button(format!("remove-{key}"), "trash-2", p)
                            .aria_label(format!("删除工作流 {name}"))
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new("删除工作流…")
                                    .build(window, cx)
                            })
                            .opacity(0.)
                            .group_hover("saved-workflow", |s| s.opacity(1.))
                            .focus(|s| s.opacity(1.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.build.deleting = Some(id.clone());
                                cx.notify();
                            })),
                    );
            }
            list = list.child(item.bg(row_selection(p, active)));
        }
        let content = col()
            .size_full()
            .max_w(px(1000.))
            .when(pick, |body| {
                body.p(px(if compact { SECTION_GAP } else { PAGE_PAD }))
            })
            .gap(px(if compact { 10. } else { SECTION_GAP }))
            .child(top)
            .child(label(
                if pick {
                    "选择模板，填写本次简报并核对目标项目。"
                } else {
                    "复用时保留角色、分工和规则。请为新草稿填写简报并确认外发范围。"
                },
                13.,
                p.muted,
            ))
            .child(list);
        col().size_full().items_center().child(content)
    }

    pub(super) fn raw_template(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let preview = self.model.page == Page::Preview;
        let mut form = col()
            .w(px(760.))
            .max_w_full()
            .flex_none()
            .gap(px(SECTION_GAP));
        let mut footer = row().gap_2().w_full().flex_wrap();
        if preview {
            form = form
                .child(heading("检查工作流定义", p))
                .child(label(
                    "编辑 JSON 后可先校验。保存会创建独立模板。",
                    13.,
                    p.muted,
                ))
                .child(self.field(Key::TemplateText, "JSON", true, window, cx));
            footer = footer
                .child(action(
                    cx,
                    link("preview-back", "arrow-left", "返回", p),
                    Action::Go(self.model.preview_source),
                ))
                .child(action(
                    cx,
                    link("adjust-json", "messages-square", "会话调整", p),
                    Action::Conversation(conversation::Command::Adjust),
                ))
                .child(grow())
                .child(action(
                    cx,
                    button("validate-json", "校验定义", p, false),
                    Action::ValidateTemplate,
                ))
                .child(action(
                    cx,
                    button("save-json", "保存模板", p, true),
                    Action::SaveTemplate,
                ));
        } else {
            form = form.child(heading("手写工作流模板", p));
            let mut identity = row().w_full().gap(px(SECTION_GAP));
            for (key, title, hint) in [
                (Key::TemplateName, "工作流名称", "填写模板名称"),
                (Key::EntryId, "入口角色 ID", "例如 writer"),
            ] {
                identity = identity.child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(label(title, BODY, p.ink))
                        .child(self.field(key, hint, false, window, cx)),
                );
            }
            form = form.child(identity).child(
                col()
                    .gap_1()
                    .child(label("角色指令", BODY, p.ink))
                    .child(self.field(
                        Key::EntryPrompt,
                        "说明角色职责、工作方式和交付标准…",
                        true,
                        window,
                        cx,
                    )),
            );
            footer = footer
                .child(action(
                    cx,
                    link("blank-back", "arrow-left", "返回", p),
                    Action::Go(if self.model.launch.has_source() {
                        Page::Pick
                    } else {
                        Page::Library
                    }),
                ))
                .child(grow())
                .child(action(
                    cx,
                    button("blank-preview", "预览定义", p, true),
                    Action::BlankPreview,
                ));
        }
        col().size_full().p(px(PAGE_PAD)).child(
            scroll("template-form")
                .items_center()
                .child(form.child(divider(p)).child(footer)),
        )
    }
}
