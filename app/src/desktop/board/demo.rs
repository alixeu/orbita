//! The Nexus walkthrough is a bundled, read-only projection. The Studio board
//! stays parked while the walkthrough is open and is restored on exit.
use super::*;
use anyhow::{Context as _, Result, ensure};
use prism_ui::SegmentedControl;
use serde::Deserialize;
use std::collections::HashSet;

const NEXUS: &str = include_str!("../../../assets/nexus.json");

#[derive(Clone, Debug, Deserialize)]
struct Nexus {
    name: String,
    description: String,
    roles: Vec<NexusRole>,
    hooks: Vec<NexusHook>,
    collaboration_rules: Vec<String>,
    hook_rules: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct NexusRole {
    department: String,
    name: String,
    description: String,
    delegates: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct NexusHook {
    name: String,
    owner: String,
    event: String,
    condition: String,
    action: String,
    target: Option<String>,
    mode: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DemoSection {
    Organization,
    Hooks,
}

pub(in crate::desktop) struct Demo {
    previous: Board,
    nexus: Nexus,
    section: DemoSection,
    selected_role: usize,
    selected_hook: usize,
    inspector_scroll: ScrollHandle,
}

fn load_nexus() -> Result<Nexus> {
    let nexus: Nexus = serde_json::from_str(NEXUS).context("无法读取内置的 Nexus 演示定义。")?;
    let names: HashSet<_> = nexus.roles.iter().map(|role| role.name.as_str()).collect();
    ensure!(
        nexus.roles.len() == 18,
        "Nexus 演示定义必须包含 18 个角色。"
    );
    ensure!(
        departments(&nexus).len() == 6,
        "Nexus 演示定义必须包含 6 个部门。"
    );
    ensure!(
        names.len() == nexus.roles.len(),
        "Nexus 演示定义中的角色名称必须唯一。"
    );
    let manager = nexus
        .roles
        .iter()
        .find(|role| role.name == "总经理")
        .context("Nexus 演示定义缺少总经理角色。")?;
    ensure!(
        manager.delegates.len() == 18,
        "总经理必须能调遣全部 18 个角色。"
    );
    ensure!(
        nexus.hooks.len() == 12,
        "Nexus 演示定义必须包含 12 条 Hook。"
    );
    ensure!(
        nexus
            .hooks
            .iter()
            .filter(|hook| hook.mode == "async")
            .count()
            == 2,
        "Nexus 演示定义必须包含 2 条异步 Hook。"
    );
    for role in &nexus.roles {
        let unique_delegates: HashSet<_> = role.delegates.iter().collect();
        ensure!(
            unique_delegates.len() == role.delegates.len(),
            "角色“{}”的调遣范围包含重复角色。",
            role.name
        );
        ensure!(
            role.delegates.contains(&role.name),
            "角色“{}”的调遣范围必须包含自身。",
            role.name
        );
        ensure!(
            role.delegates
                .iter()
                .all(|name| names.contains(name.as_str())),
            "角色“{}”的调遣范围包含未定义角色。",
            role.name
        );
    }
    ensure!(
        nexus.hooks.iter().any(|hook| hook.name == "自动化检查"),
        "Nexus 演示定义缺少自动化检查 Hook。"
    );
    ensure!(
        nexus.hooks.iter().any(|hook| hook.name == "独立终审"),
        "Nexus 演示定义缺少独立终审 Hook。"
    );
    for hook in &nexus.hooks {
        ensure!(
            hook.owner == "全局" || names.contains(hook.owner.as_str()),
            "Hook“{}”的所有者未定义。",
            hook.name
        );
        ensure!(
            hook.target
                .as_ref()
                .is_none_or(|name| names.contains(name.as_str())),
            "Hook“{}”的目标角色未定义。",
            hook.name
        );
        ensure!(
            matches!(hook.mode.as_str(), "sync" | "async"),
            "Hook“{}”的模式无效。",
            hook.name
        );
    }
    Ok(nexus)
}

fn departments(nexus: &Nexus) -> Vec<(String, Vec<usize>)> {
    let mut result: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, role) in nexus.roles.iter().enumerate() {
        if let Some((_, members)) = result
            .iter_mut()
            .find(|(department, _)| department == &role.department)
        {
            members.push(index);
        } else {
            result.push((role.department.clone(), vec![index]));
        }
    }
    result
}

impl Desktop {
    pub(in crate::desktop) fn demo_available(&self) -> bool {
        self.model.active_work().is_none()
            && !self.quick_pending()
            && !self.collection.compose.is_generating()
    }

    pub(in crate::desktop) fn enter_demo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.model.settings_open || self.demo.is_some() || !self.demo_available() {
            return;
        }
        let nexus = match load_nexus() {
            Ok(nexus) => nexus,
            Err(err) => return self.error(err, w, cx),
        };
        self.cancel_prediction(cx);
        self.tick_timer = None;
        self.demo = Some(Box::new(Demo {
            previous: std::mem::take(&mut self.board),
            nexus,
            section: DemoSection::Organization,
            selected_role: 0,
            selected_hook: 0,
            inspector_scroll: ScrollHandle::new(),
        }));
        w.focus(&self.focus, cx);
        cx.notify();
    }

    pub(in crate::desktop) fn exit_demo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(demo) = self.demo.take() else { return };
        self.board = demo.previous;
        self.model.settings_open = false;
        w.focus(self.default_focus(), cx);
        self.schedule_tick(w, cx);
        cx.notify();
    }

    pub(in crate::desktop) fn demo_view(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let desktop = cx.entity();
        let demo = self.demo.as_ref().unwrap();
        let p = self.palette;
        let picker = SegmentedControl::new("demo-sections")
            .options(["组织关系", "Hook 规则"])
            .selected(if demo.section == DemoSection::Hooks {
                1
            } else {
                0
            })
            .on_select(move |index, _, c| {
                desktop.update(c, |s, cx| {
                    if let Some(demo) = &mut s.demo {
                        demo.inspector_scroll.set_offset(Default::default());
                        demo.section = if index == 0 {
                            DemoSection::Organization
                        } else {
                            DemoSection::Hooks
                        };
                    }
                    cx.notify();
                })
            });
        let header_height = 58.;
        let header = row()
            .flex_none()
            .h(px(header_height))
            .pl(px(92.))
            .pr_4()
            .gap_3()
            .child(
                self.title_region("demo-title", header_height, cx)
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(heading(demo.nexus.name.clone(), p))
                    .child(label("只读演示", CAPTION, p.muted)),
            )
            .child(picker)
            .child(
                button("exit-demo", "退出演示", p, false)
                    .on_click(cx.listener(|s, _, w, c| s.exit_demo(w, c))),
            );

        let demo = self.demo.as_ref().unwrap();
        let side = if f32::from(w.viewport_size().width) < 1100. {
            280.
        } else {
            320.
        };
        let main = match demo.section {
            DemoSection::Organization => organization(
                &demo.nexus,
                demo.selected_role,
                f32::from(w.viewport_size().width),
                p,
                cx,
            ),
            DemoSection::Hooks => hook_list(
                &demo.nexus,
                demo.selected_hook,
                f32::from(w.viewport_size().width),
                p,
                cx,
            ),
        };
        let inspector = match demo.section {
            DemoSection::Organization => role_inspector(&demo.nexus, demo.selected_role, p, cx),
            DemoSection::Hooks => hook_inspector(&demo.nexus, demo.selected_hook, p, cx),
        };
        col()
            .size_full()
            .bg(p.bg)
            .text_color(p.ink)
            .child(header)
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .overflow_hidden()
                    .bg(p.well)
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .min_h_0()
                            .overflow_hidden()
                            .child(main),
                    )
                    .child(
                        col()
                            .id("demo-inspector")
                            .flex_none()
                            .w(px(side))
                            .h_full()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&demo.inspector_scroll)
                            .border_l_1()
                            .border_color(p.line)
                            .p(px(SECTION_GAP))
                            .child(inspector),
                    ),
            )
            .into_any_element()
    }
}

fn organization(
    nexus: &Nexus,
    selected: usize,
    viewport_width: f32,
    p: Palette,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let columns = if viewport_width >= 1180. { 3 } else { 2 };
    let departments = departments(nexus);
    let selected_role = &nexus.roles[selected];
    let mut content = col()
        .id("demo-organization")
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .overflow_y_scroll()
        .gap(px(12.))
        .p(px(16.))
        .child(label(nexus.description.clone(), BODY, p.muted));

    for department_row in departments.chunks(columns) {
        let mut department_line = row().flex_none().items_start().gap(px(12.));
        for (department, members) in department_row {
            let mut card = col()
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .p(px(10.))
                .rounded(px(CONTROL_RADIUS + 2.))
                .bg(p.card)
                .border_1()
                .border_color(p.line)
                .child(
                    row()
                        .flex_none()
                        .justify_between()
                        .gap_2()
                        .child(
                            label(department.clone(), BODY, p.ink)
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(label(format!("{} 人", members.len()), CAPTION, p.muted)),
                );
            for &index in members {
                let role = &nexus.roles[index];
                let selected_role_row = index == selected;
                let all_delegates = selected_role.delegates.len() == nexus.roles.len();
                let delegate = !all_delegates
                    && selected_role
                        .delegates
                        .iter()
                        .any(|name| name == &role.name);
                let description = if delegate {
                    "在所选角色的日常调遣范围内；包括自身独立实例。"
                } else if all_delegates {
                    "总经理可调遣全部角色，包括自身独立实例。"
                } else {
                    "不在所选角色的日常调遣范围内。"
                };
                card = card.child(
                    menu_option(action_row(format!("demo-role-{index}")), p)
                        .aria_label(role.name.clone())
                        .aria_description(description)
                        .aria_selected(selected_role_row)
                        .h(px(37.))
                        .gap_2()
                        .when(selected_role_row, |row| {
                            row.border_1().border_color(p.accent)
                        })
                        .bg(if selected_role_row {
                            p.selected
                        } else if delegate {
                            p.soft
                        } else {
                            p.panel
                        })
                        .child(avatar(index % crate::avatars::COUNT, 24.))
                        .child(
                            label(role.name.clone(), BODY, p.ink)
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                        )
                        .when(delegate, |row| {
                            row.child(glyph("arrow-up-right", 14., p.accent))
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(demo) = &mut s.demo {
                                demo.inspector_scroll.set_offset(Default::default());
                                demo.section = DemoSection::Organization;
                                demo.selected_role = index;
                            }
                            cx.notify();
                        })),
                );
            }
            department_line = department_line.child(card);
        }
        content = content.child(department_line);
    }
    let mut rules = col()
        .flex_none()
        .gap(px(5.))
        .p(px(10.))
        .rounded(px(CONTROL_RADIUS))
        .bg(p.panel)
        .border_1()
        .border_color(p.line)
        .child(label("组织协作规则", BODY, p.ink).font_weight(FontWeight::SEMIBOLD));
    for rule in &nexus.collaboration_rules {
        rules = rules.child(label(rule.clone(), BODY, p.muted));
    }
    rules = rules.child(label(
        "演示约束 · 同一调用链限一次自调；有祖先时跨角色回返与 Hook 重入拒绝。",
        CAPTION,
        p.muted,
    ));
    content = content.child(rules);
    content.child(label(
        "所选角色的日常调遣范围；Hook 专属目标单独展示。",
        CAPTION,
        p.muted,
    ))
}

fn role_inspector(nexus: &Nexus, selected: usize, p: Palette, cx: &Context<Desktop>) -> Div {
    let role = &nexus.roles[selected];
    let mut body = col()
        .flex_none()
        .gap_3()
        .child(
            row()
                .items_start()
                .gap_3()
                .child(avatar(selected % crate::avatars::COUNT, 42.))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(heading(role.name.clone(), p))
                        .child(label(role.department.clone(), CAPTION, p.muted)),
                ),
        )
        .child(divider(p))
        .child(label(role.description.clone(), BODY, p.ink))
        .child(divider(p))
        .child(label(
            if role.delegates.len() == nexus.roles.len() {
                format!("可调遣范围 · 全部 {} 人 · 含自身", role.delegates.len())
            } else {
                format!("可调遣范围 · {} 人 · 含自身", role.delegates.len())
            },
            BODY,
            p.ink,
        ))
        .child(label("自身调遣会创建同角色的独立实例。", CAPTION, p.muted));
    let mut targets = row().flex_wrap().gap(px(5.));
    for (target_index, target) in role.delegates.iter().enumerate() {
        if let Some(index) = nexus
            .roles
            .iter()
            .position(|candidate| &candidate.name == target)
        {
            targets = targets.child(
                menu_option(
                    action_row(format!("demo-delegate-{selected}-{target_index}")),
                    p,
                )
                .w_auto()
                .max_w(px(126.))
                .min_w_0()
                .flex_none()
                .h(px(28.))
                .px(px(8.))
                .border_1()
                .border_color(if index == selected { p.accent } else { p.line })
                .bg(if index == selected {
                    p.selected
                } else {
                    p.well
                })
                .aria_label(target.clone())
                .aria_selected(index == selected)
                .child(label(target.clone(), CAPTION, p.ink))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(demo) = &mut s.demo {
                        demo.inspector_scroll.set_offset(Default::default());
                        demo.section = DemoSection::Organization;
                        demo.selected_role = index;
                    }
                    cx.notify();
                })),
            );
        }
    }
    body = body.child(targets).child(divider(p));
    let related: Vec<_> = nexus
        .hooks
        .iter()
        .enumerate()
        .filter(|(_, hook)| hook.owner == role.name || hook.target.as_deref() == Some(&role.name))
        .collect();
    body = body.child(label(
        format!("关联 Hook · {} 条", related.len()),
        BODY,
        p.ink,
    ));
    if related.is_empty() {
        body = body.child(label("此角色没有专属 Hook。", CAPTION, p.muted));
    }
    for (index, hook) in related {
        let relationship = if hook.owner == role.name {
            "所有者"
        } else {
            "条件命中时的目标"
        };
        body = body.child(
            menu_option(action_row(format!("demo-related-hook-{index}")), p)
                .h_auto()
                .min_h(px(38.))
                .gap_2()
                .bg(p.well)
                .child(glyph("orbita-hook", 15., p.accent))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(label(hook.name.clone(), BODY, p.ink))
                        .child(label(
                            format!(
                                "{relationship} · {} · {}",
                                event_name(&hook.event),
                                mode_name(&hook.mode)
                            ),
                            CAPTION,
                            p.muted,
                        )),
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(demo) = &mut s.demo {
                        demo.inspector_scroll.set_offset(Default::default());
                        demo.section = DemoSection::Hooks;
                        demo.selected_hook = index;
                    }
                    cx.notify();
                })),
        );
    }
    body.child(divider(p)).child(label(
        "Hook 目标只在各自的触发条件命中时进入，不扩大日常调遣范围。",
        CAPTION,
        p.muted,
    ))
}

fn hook_list(
    nexus: &Nexus,
    selected: usize,
    viewport_width: f32,
    p: Palette,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let code_hook = nexus
        .hooks
        .iter()
        .position(|hook| hook.name == "自动化检查")
        .expect("自动化检查 Hook 已在 Nexus 加载时校验");
    let review_hook = nexus
        .hooks
        .iter()
        .position(|hook| hook.name == "独立终审")
        .expect("独立终审 Hook 已在 Nexus 加载时校验");
    let code = menu_option(action_row("demo-code-delivery"), p)
        .flex_1()
        .min_w_0()
        .h_auto()
        .items_start()
        .gap_2()
        .p(px(10.))
        .bg(if selected == code_hook {
            p.selected
        } else {
            p.card
        })
        .border_1()
        .border_color(p.line)
        .child(glyph("shield-check", 16., p.accent))
        .child(
            col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(label("代码交付", BODY, p.ink).font_weight(FontWeight::SEMIBOLD))
                .child(label("run_checks → 独立终审", CAPTION, p.muted)),
        )
        .on_click(cx.listener(move |s, _, _, cx| {
            if let Some(demo) = &mut s.demo {
                demo.inspector_scroll.set_offset(Default::default());
                demo.section = DemoSection::Hooks;
                demo.selected_hook = code_hook;
            }
            cx.notify();
        }));
    let document = menu_option(action_row("demo-document-delivery"), p)
        .flex_1()
        .min_w_0()
        .h_auto()
        .items_start()
        .gap_2()
        .p(px(10.))
        .bg(if selected == review_hook {
            p.selected
        } else {
            p.card
        })
        .border_1()
        .border_color(p.line)
        .child(glyph("file-check-2", 16., p.accent))
        .child(
            col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(label("文档交付", BODY, p.ink).font_weight(FontWeight::SEMIBOLD))
                .child(label("仅独立终审", CAPTION, p.muted)),
        )
        .on_click(cx.listener(move |s, _, _, cx| {
            if let Some(demo) = &mut s.demo {
                demo.inspector_scroll.set_offset(Default::default());
                demo.section = DemoSection::Hooks;
                demo.selected_hook = review_hook;
            }
            cx.notify();
        }));
    let mut content = col()
        .id("demo-hooks")
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .overflow_hidden()
        .gap(px(10.))
        .p(px(16.))
        .child(heading("Hook 规则", p))
        .child(label(
            "只读浏览 12 条 Hook 声明，按数据顺序列出。",
            BODY,
            p.muted,
        ))
        .child(row().flex_none().gap(px(8.)).child(code).child(document));

    let meta_width = if viewport_width >= 1180. { 210. } else { 160. };
    let mut items = col()
        .id("demo-hook-list")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll();
    for (index, hook) in nexus.hooks.iter().enumerate() {
        let meta = col()
            .w(px(meta_width))
            .flex_none()
            .min_w_0()
            .gap_1()
            .child(label(hook.name.clone(), BODY, p.ink).font_weight(FontWeight::MEDIUM))
            .child(
                row()
                    .flex_wrap()
                    .gap_1()
                    .child(label(hook.owner.clone(), CAPTION, p.muted))
                    .child(label(event_summary(&hook.event), CAPTION, p.muted))
                    .child(label(
                        mode_name(&hook.mode),
                        CAPTION,
                        mode_color(&hook.mode, p),
                    )),
            );
        let item = menu_option(action_row(format!("demo-hook-{index}")), p)
            .h_auto()
            .items_start()
            .gap(px(12.))
            .px(px(8.))
            .py(px(7.))
            .border_b_1()
            .border_color(p.line)
            .bg(if index == selected {
                p.selected
            } else {
                p.well
            })
            .child(meta)
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(label(format!("条件 · {}", hook.condition), BODY, p.ink))
                    .child(label(format!("动作 · {}", hook.action), BODY, p.muted)),
            )
            .on_click(cx.listener(move |s, _, _, cx| {
                if let Some(demo) = &mut s.demo {
                    demo.inspector_scroll.set_offset(Default::default());
                    demo.section = DemoSection::Hooks;
                    demo.selected_hook = index;
                }
                cx.notify();
            }));
        items = items.child(item);
    }
    let mut rules = col()
        .flex_none()
        .gap(px(5.))
        .p(px(10.))
        .rounded(px(CONTROL_RADIUS))
        .bg(p.card)
        .border_1()
        .border_color(p.line)
        .child(label("Hook 约束", BODY, p.ink).font_weight(FontWeight::SEMIBOLD));
    for rule in &nexus.hook_rules {
        rules = rules.child(label(rule.clone(), BODY, p.muted));
    }
    items = items.child(rules);
    content = content.child(items);
    content
}

fn event_summary(event: &str) -> &str {
    match event {
        "after_agent" => "角色完成后",
        "before_tool" => "工具调用前",
        "after_tool" => "工具调用后",
        "after_workflow" => "工作流结束后",
        _ => event,
    }
}

fn hook_inspector(nexus: &Nexus, selected: usize, p: Palette, cx: &Context<Desktop>) -> Div {
    let hook = &nexus.hooks[selected];
    let mut body = col()
        .flex_none()
        .gap_3()
        .child(
            row()
                .gap_2()
                .child(glyph("orbita-hook", 18., p.accent))
                .child(heading(hook.name.clone(), p)),
        )
        .child(divider(p))
        .child(label("所有者", CAPTION, p.muted))
        .child(label(hook.owner.clone(), BODY, p.ink))
        .child(label("触发时机", CAPTION, p.muted))
        .child(label(event_name(&hook.event), BODY, p.ink))
        .child(label("触发条件", CAPTION, p.muted))
        .child(label(hook.condition.clone(), BODY, p.ink))
        .child(label("执行动作", CAPTION, p.muted))
        .child(label(hook.action.clone(), BODY, p.ink))
        .child(label("模式", CAPTION, p.muted))
        .child(label(
            mode_name(&hook.mode),
            BODY,
            mode_color(&hook.mode, p),
        ))
        .child(label("动作目标", CAPTION, p.muted));
    if let Some(target) = &hook.target {
        if let Some(index) = nexus.roles.iter().position(|role| &role.name == target) {
            body = body.child(
                menu_option(action_row("demo-hook-target"), p)
                    .h(px(32.))
                    .bg(p.soft)
                    .child(label(target.clone(), BODY, p.ink))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(demo) = &mut s.demo {
                            demo.inspector_scroll.set_offset(Default::default());
                            demo.section = DemoSection::Organization;
                            demo.selected_role = index;
                        }
                        cx.notify();
                    })),
            );
        }
    } else {
        body = body.child(label("工具动作 · 只读展示", BODY, p.muted));
    }
    body.child(divider(p)).child(label(
        "同步规则会等待处理结果；异步规则不阻塞原任务。演示中不会执行动作。",
        CAPTION,
        p.muted,
    ))
}

fn event_name(event: &str) -> String {
    match event {
        "after_agent" => "after_agent · 角色完成后".into(),
        "before_tool" => "before_tool · 工具调用前".into(),
        "after_tool" => "after_tool · 工具调用后".into(),
        "after_workflow" => "after_workflow · 工作流结束后".into(),
        _ => event.to_owned(),
    }
}

fn mode_name(mode: &str) -> &'static str {
    match mode {
        "async" => "异步",
        _ => "同步",
    }
}

fn mode_color(mode: &str, p: Palette) -> Hsla {
    if mode == "async" { p.warn } else { p.accent }
}
