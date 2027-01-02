use super::{roles::role, *};
use crate::desktop::collection::AssetLabel;
use orbita::workflow::{
    capabilities::OPTIONAL,
    library::{Role, Tool, new_id},
};

fn purpose(name: &str) -> &'static str {
    match name {
        "read" => "读取文件内容，可能包含私密资料",
        "grep" => "搜索文件正文，匹配片段会送给模型",
        "find" => "按名称查找文件，可能暴露路径",
        "ls" => "列出目录内容，可能暴露文件名",
        "write" => "写入文件，可能覆盖已有内容",
        "edit" => "替换文件片段，直接修改本机文件",
        "bash" => "运行命令，可读写本机文件、联网或执行其他程序",
        "delegate_task" => "委派给助手，可能传递资料并产生额外模型费用",
        _ => "使用前请确认工具的访问范围",
    }
}
// Keep the access warning beside the actual tool, even when a saved configuration has a custom name.
fn tool_line(name: &'static str, selected: bool, p: ui::Palette) -> Div {
    row()
        .relative()
        .min_w_0()
        .w_full()
        .flex_none()
        .gap_3()
        .py_1()
        .pr_4()
        .child(ink::print(move |w, o, x, y| {
            if selected {
                ink::polygon(
                    w,
                    o,
                    p.ink,
                    &[(0., 2.), (x, 0.), (x - 13., y), (0., y - 1.)],
                );
            }
            ink::polygon(
                w,
                o,
                if selected { p.ok } else { p.card },
                &[(0., 0.), (150., 1.), (137., y), (2., y)],
            );
        }))
        .child(
            label(
                format!("{} {name}", if selected { "✓" } else { "＋" }),
                15.,
                if selected { p.panel } else { p.ink },
            )
            .w(px(142.))
            .pl_2()
            .flex_none()
            .font_weight(FontWeight::BLACK),
        )
        .child(
            label(
                purpose(name),
                BODY,
                if selected { p.panel } else { p.muted },
            )
            .flex_1()
            .min_w_0(),
        )
}

fn tool<'a>(s: &'a mut Shelf, id: &str) -> &'a mut Tool {
    s.tools.iter_mut().find(|t| t.id == id).unwrap()
}

impl Desktop {
    pub(super) fn tool_fields(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<(&'static str, AnyElement)> {
        let p = self.palette;
        let t = tool(&mut self.collection.working, id).clone();
        let mut form = section("选择实际工具", p).child(label(
            "名称仅用于辨认。工具须在当前会话中可用，使用指引不能授予权限或强制拦截操作。",
            CAPTION,
            p.muted,
        ));
        for &name in OPTIONAL {
            let selected = t.tool == name;
            form = form.child(
                ui::menu_option(ui::action_row(format!("asset-tool-{name}")), p)
                    .aria_label(format!("选择 {name} · {}", purpose(name)))
                    .aria_selected(selected)
                    .bg(ui::row_selection(p, selected))
                    .py_2()
                    .when(p.experimental, |s| {
                        s.rounded(px(0.)).py_0().px_0().bg(p.panel)
                    })
                    .child(if p.experimental {
                        tool_line(name, selected, p)
                    } else {
                        col()
                            .min_w_0()
                            .child(label(
                                format!("{} {name}", if selected { "✓" } else { "○" }),
                                BODY,
                                if selected { p.accent } else { p.ink },
                            ))
                            .child(label(purpose(name), CAPTION, p.muted))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let c = &mut this.collection;
                        tool(&mut c.working, c.selected.as_deref().unwrap()).tool = name.into();
                        cx.notify();
                    })),
            );
        }
        let users = self
            .collection
            .working
            .roles
            .iter()
            .filter(|r| r.tools.contains(&t.id))
            .map(|r| r.label_in(&self.collection.working))
            .collect::<Vec<_>>();
        let usage = if users.is_empty() {
            "还没有角色引用此能力。".into()
        } else {
            format!(
                "{} 正在引用。修改将影响这些角色今后的使用，已保存的工作流副本和已派任务保持原样。",
                users.join("、")
            )
        };
        let guidance = section("使用指引", p).child(self.asset_text(
            "guidance",
            &t.guidance,
            "何时使用、带哪些资料、如何处理结果（可选）",
            true,
            w,
            cx,
            |s, id, v| tool(s, id).guidance = v,
        ));
        let references = section("引用角色", p).child(label(usage, CAPTION, p.muted));
        if !p.experimental {
            return vec![(
                "工具",
                form.child(guidance).child(references).into_any_element(),
            )];
        }
        vec![
            ("工具", form.gap_1().into_any_element()),
            ("指引", guidance.into_any_element()),
            ("引用", references.into_any_element()),
        ]
    }

    pub(super) fn asset_role_tools(
        &mut self,
        r: &Role,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let mut form=section(format!("可选能力 · 已选 {}",r.tools.len()),p)
            .child(label("每种工具可选一份配置。不选则禁用这些可选工具。实际可用范围由运行环境决定，指引只表达偏好。",CAPTION,p.muted));
        for &name in OPTIONAL {
            let c = &self.collection;
            let options = c
                .working
                .tools
                .iter()
                .filter(|t| t.tool == name)
                .collect::<Vec<_>>();
            let selected = options
                .iter()
                .find(|t| r.tools.contains(&t.id))
                .map(|t| (*t).clone());
            let is_new = selected.as_ref().is_some_and(|t| {
                !c.original
                    .as_ref()
                    .unwrap_or(&c.shelf)
                    .tools
                    .iter()
                    .any(|saved| saved.id == t.id)
            });
            let mut group = col()
                .flex_none()
                .min_w_0()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(ui::row_selection(p, selected.is_some()))
                .when(p.experimental, |s| {
                    s.rounded(px(0.))
                        .border_l_4()
                        .border_color(if selected.is_some() { p.ok } else { p.line })
                        .bg(p.panel)
                        .gap_2()
                })
                .child(if p.experimental {
                    tool_line(name, selected.is_some(), p)
                } else {
                    label(
                        format!(
                            "{} {name} · {}",
                            if selected.is_some() { "✓" } else { "○" },
                            purpose(name)
                        ),
                        BODY,
                        p.ink,
                    )
                });
            for option in options {
                let target = option.id.clone();
                let active = r.tools.contains(&target);
                let old = selected.as_ref().map(|t| t.id.clone());
                let caption = format!(
                    "{} {}",
                    if active { "移除" } else { "选用" },
                    option.label_in(&c.working)
                );
                group = group.child(
                    ui::ticket_option(
                        ui::action_row(format!("reuse-{target}")),
                        p,
                        active,
                        p.accent_fill,
                        p.ink,
                    )
                    .when(p.experimental, |s| {
                        s.px_4()
                            .py_1()
                            .rounded(px(0.))
                            .when(!active, |s| s.bg(p.control))
                    })
                    .aria_label(format!("{name} · {caption}"))
                    .aria_selected(active)
                    .child(
                        label(caption, BODY, if p.experimental { p.ink } else { p.accent })
                            .min_w_0()
                            .when(p.experimental, |s| s.flex_1().font_weight(FontWeight::BOLD)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let c = &mut this.collection;
                        let tools = &mut role(&mut c.working, c.selected.as_deref().unwrap()).tools;
                        if let Some(old) = &old {
                            tools.retain(|id| id != old);
                        }
                        if !active {
                            tools.push(target.clone());
                        }
                        if is_new && let Some(old) = &old {
                            c.working.tools.retain(|t| &t.id != old);
                            c.editor.fields.remove(&format!("tool-name-{old}"));
                            c.editor.fields.remove(&format!("tool-guidance-{old}"));
                        }
                        cx.notify();
                    })),
                );
                if !option.guidance.is_empty() && !(active && is_new) {
                    group = group.child(label(option.guidance.clone(), CAPTION, p.muted));
                }
            }
            if is_new {
                let draft = selected.unwrap();
                let id = draft.id.clone();
                group = group
                    .child(label(
                        "新配置将随角色存入能力库，移除会放弃这份配置。",
                        CAPTION,
                        p.muted,
                    ))
                    .child(self.asset_text(
                        &format!("tool-name-{id}"),
                        &draft.name,
                        "能力名称",
                        false,
                        w,
                        cx,
                        move |s, _, v| tool(s, &id).name = v,
                    ))
                    .child(self.asset_text(
                        &format!("tool-guidance-{}", draft.id),
                        &draft.guidance,
                        "使用指引（可选）",
                        true,
                        w,
                        cx,
                        move |s, _, v| tool(s, &draft.id).guidance = v,
                    ));
            } else {
                let caption = if selected.is_some() {
                    "自定义指引副本"
                } else {
                    "＋ 新建配置并选用"
                };
                group = group.child(
                    row().child(
                        button(format!("custom-{name}"), caption, p, false)
                            .when(p.experimental, |s| {
                                s.rounded(px(0.)).border_b_2().border_color(p.accent_fill)
                            })
                            .aria_label(format!("{name} · {caption}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let c = &mut this.collection;
                                let tools =
                                    &mut role(&mut c.working, c.selected.as_deref().unwrap()).tools;
                                let mut t = Tool {
                                    id: new_id(),
                                    name: name.into(),
                                    tool: name.into(),
                                    ..Default::default()
                                };
                                if let Some(prev) = &selected {
                                    tools.retain(|id| id != &prev.id);
                                    t.name = format!("{} 副本", prev.name);
                                    t.guidance = prev.guidance.clone();
                                }
                                tools.push(t.id.clone());
                                c.working.tools.push(t);
                                cx.notify();
                            })),
                    ),
                );
            }
            form = form.child(group);
        }
        form
    }
}
