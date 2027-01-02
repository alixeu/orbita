//! The read-only walkthrough keeps the Studio board parked until exit.
use super::*;
use orbita_app::engine::organization::{Organization, bundled, read};
use prism_ui::SegmentedControl;

mod cues;
mod dossier;
mod roster;
mod stage;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Detail {
    Cover,
    Links,
    Guide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DemoSection {
    Organization,
    Hooks,
}

pub(in crate::desktop) struct Demo {
    previous: Board,
    experimental: bool,
    is_bundled: bool,
    detail: Detail,
    org: Organization,
    section: DemoSection,
    selected_role: usize,
    selected_hook: usize,
    organization_scroll: ScrollHandle,
    hooks_scroll: ScrollHandle,
    inspector_scroll: ScrollHandle,
}

impl Demo {
    fn show_detail(&mut self, detail: Detail) {
        self.detail = detail;
        self.inspector_scroll.set_offset(Default::default());
    }

    pub(super) fn face(&self, index: usize) -> usize {
        if !self.is_bundled {
            return index % crate::avatars::COUNT;
        }
        // Only the bundled organization assigns artwork by role ID.
        match self.org.roles[index].id.as_str() {
            "general_manager" => 244, // Makima
            "strategy" => 10,
            "product" => 89,
            "designer" => 46, // Ryo
            "researcher" => crate::avatars::KURISU,
            "intelligence" => 150, // Loid
            "analyst" => 169,
            "architect" => crate::avatars::OKABE,
            "engineer" => 43,
            "senior" => 121,
            "integration" => 42,
            "ops" => 60,
            "tester" => 44,
            "performance" => 148,
            "security" => 151, // Yor
            "critic" => 116,
            "independent_reviewer" => 247, // Aki
            "writer" => 113,               // Frieren
            _ => index % crate::avatars::COUNT,
        }
    }

    fn select_role(&mut self, index: usize, w: &Window) {
        self.show_detail(Detail::Cover);
        self.section = DemoSection::Organization;
        self.selected_role = index;
        if self.experimental {
            self.organization_scroll
                .scroll_to_item(roster::row_index(&self.org, index));
            return;
        }
        let row = departments(&self.org)
            .chunks(organization_columns(w.viewport_size().width.into()))
            .position(|row| row.iter().any(|(_, members)| members.contains(&index)))
            .unwrap();
        // The description precedes the department rows.
        self.organization_scroll.scroll_to_item(row + 1);
    }

    fn select_hook(&mut self, index: usize) {
        self.show_detail(Detail::Cover);
        self.section = DemoSection::Hooks;
        self.selected_hook = index;
        self.hooks_scroll.scroll_to_item(index);
    }
}

fn departments(org: &Organization) -> Vec<(String, Vec<usize>)> {
    let mut result: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, role) in org.roles.iter().enumerate() {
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
        self.show_demo(bundled(), true, w, cx);
    }

    pub(in crate::desktop) fn open_demo_yaml(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_enter_demo() {
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("打开组织 YAML".into()),
        });
        cx.spawn_in(w, async move |weak, cx| {
            let result = match picker.await {
                Ok(Ok(Some(paths))) => {
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    cx.background_executor()
                        .spawn(async move { read(&path) })
                        .await
                }
                Ok(Ok(None)) => return,
                Ok(Err(err)) => Err(err),
                Err(_) => Err(anyhow::anyhow!("文件选择器意外关闭。")),
            };
            let _ = weak.update_in(cx, |this, w, cx| this.show_demo(result, false, w, cx));
        })
        .detach();
    }

    fn can_enter_demo(&self) -> bool {
        self.model.settings_open && self.demo.is_none() && self.demo_available()
    }

    fn show_demo(
        &mut self,
        result: anyhow::Result<Organization>,
        is_bundled: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_enter_demo() {
            return;
        }
        let org = match result {
            Ok(org) => org,
            Err(err) => return self.error(err, w, cx),
        };
        self.cancel_prediction(cx);
        self.tick_timer = None;
        let mut demo = Demo {
            experimental: self.palette.experimental,
            is_bundled,
            detail: Detail::Cover,
            previous: std::mem::take(&mut self.board),
            selected_role: org.entry,
            org,
            section: DemoSection::Organization,
            selected_hook: 0,
            organization_scroll: ScrollHandle::new(),
            hooks_scroll: ScrollHandle::new(),
            inspector_scroll: ScrollHandle::new(),
        };
        demo.select_role(demo.selected_role, w);
        self.demo = Some(Box::new(demo));
        w.focus(&self.focus, cx);
        cx.notify();
    }

    pub(in crate::desktop) fn demo_key(
        &mut self,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let Some(demo) = &mut self.demo else { return };
        let down = match event.keystroke.key.as_str() {
            "up" => false,
            "down" => true,
            _ => return,
        };
        let next = |index: usize, count: usize| {
            if down {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            }
        };
        match demo.section {
            DemoSection::Organization => {
                let roles = roster::member_order(&demo.org);
                let position = roles
                    .iter()
                    .position(|&role| role == demo.selected_role)
                    .unwrap();
                demo.select_role(roles[next(position, roles.len())], w);
            }
            DemoSection::Hooks => demo.select_hook(next(demo.selected_hook, demo.org.hooks.len())),
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(in crate::desktop) fn dismiss_demo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(demo) = &mut self.demo
            && demo.experimental
            && demo.detail != Detail::Cover
        {
            demo.show_detail(Detail::Cover);
            cx.notify();
            return;
        }
        self.exit_demo(w, cx);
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
        if self.palette.experimental {
            return self.nexus_stage(w, cx);
        }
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
                    .child(heading(demo.org.name.clone(), p).min_w_0().truncate())
                    .child(label("只读演示", CAPTION, p.muted)),
            )
            .when(!demo.org.hooks.is_empty(), |header| header.child(picker))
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
                &demo.org,
                demo.selected_role,
                &demo.organization_scroll,
                f32::from(w.viewport_size().width),
                p,
                cx,
            ),
            DemoSection::Hooks => hook_list(
                &demo.org,
                demo.selected_hook,
                &demo.hooks_scroll,
                f32::from(w.viewport_size().width),
                p,
                cx,
            ),
        };
        let inspector = match demo.section {
            DemoSection::Organization => role_inspector(&demo.org, demo.selected_role, p, cx),
            DemoSection::Hooks => hook_inspector(&demo.org, demo.selected_hook, p, cx),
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

fn organization_columns(viewport_width: f32) -> usize {
    if viewport_width >= 1180. { 3 } else { 2 }
}

fn organization(
    org: &Organization,
    selected: usize,
    scroll: &ScrollHandle,
    viewport_width: f32,
    p: Palette,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let columns = organization_columns(viewport_width);
    let departments = departments(org);
    let selected_role = &org.roles[selected];
    let mut content = col()
        .id("demo-organization")
        .track_scroll(scroll)
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .overflow_y_scroll()
        .gap(px(12.))
        .p(px(16.))
        .child(
            col()
                .flex_none()
                .gap_1()
                .child(label(
                    format!(
                        "{} 个部门 · {} 个角色 · {} 条 Hook",
                        departments.len(),
                        org.roles.len(),
                        org.hooks.len()
                    ),
                    BODY,
                    p.ink,
                ))
                .child(label(org.description.clone(), BODY, p.muted)),
        );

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
                let role = &org.roles[index];
                let selected_role_row = index == selected;
                let delegate = selected_role.delegates.contains(&index);
                let description = if delegate && selected_role_row {
                    "所选角色可自调。"
                } else if delegate {
                    "所选角色可委派给此角色。"
                } else {
                    "不在所选角色的委派范围内。"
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
                        .when(index == org.entry, |row| {
                            row.child(label("入口", CAPTION, p.muted))
                        })
                        .when(delegate && selected_role_row, |row| {
                            row.child(label("自调", CAPTION, p.accent))
                        })
                        .when(delegate && !selected_role_row, |row| {
                            row.child(glyph("arrow-up-right", 14., p.accent))
                        })
                        .on_click(cx.listener(move |s, _, w, cx| {
                            if let Some(demo) = &mut s.demo {
                                demo.select_role(index, w);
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
    for rule in &org.collaboration_rules {
        rules = rules.child(label(rule.clone(), BODY, p.muted));
    }
    if let Some(note) = &org.note {
        rules = rules.child(label(note.clone(), CAPTION, p.muted));
    }
    content
        .when(
            !org.collaboration_rules.is_empty() || org.note.is_some(),
            |content| content.child(rules),
        )
        .when(
            org.hooks.is_empty() && !org.hook_rules.is_empty(),
            |content| content.child(hook_rules(org, p)),
        )
}

fn role_inspector(org: &Organization, selected: usize, p: Palette, cx: &Context<Desktop>) -> Div {
    let role = &org.roles[selected];
    let mut body = col()
        .flex_none()
        .gap_3()
        .when(!p.experimental, |s| {
            s.child(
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
        })
        .child(label(role.description.clone(), BODY, p.ink))
        .child(divider(p))
        .child(label(
            format!(
                "可委派给其他角色 · {} 人",
                role.delegates
                    .iter()
                    .filter(|&&index| index != selected)
                    .count()
            ),
            BODY,
            p.ink,
        ));
    let mut targets = row().flex_wrap().gap(px(5.));
    for &index in &role.delegates {
        if index == selected {
            continue;
        }
        let target = &org.roles[index].name;
        targets = targets.child(
            menu_option(action_row(format!("demo-delegate-{selected}-{index}")), p)
                .w_auto()
                .max_w(px(126.))
                .min_w_0()
                .flex_none()
                .h(px(28.))
                .px(px(8.))
                .border_1()
                .border_color(p.line)
                .bg(p.well)
                .when(p.experimental, |s| {
                    s.relative()
                        .border_0()
                        .child(ink::ticket(p.card, p.accent_fill))
                })
                .aria_label(target.clone())
                .child(label(target.clone(), CAPTION, p.ink).truncate())
                .on_click(cx.listener(move |s, _, w, cx| {
                    if let Some(demo) = &mut s.demo {
                        demo.select_role(index, w);
                    }
                    cx.notify();
                })),
        );
    }
    body = body.child(targets);
    if role.delegates.contains(&selected) {
        body = body.child(label("可自调 · 创建同角色的独立实例。", CAPTION, p.muted));
    }
    if org.hooks.is_empty() {
        return body;
    }
    body = body.child(divider(p));
    let related: Vec<_> = org
        .hooks
        .iter()
        .enumerate()
        .filter(|(_, hook)| hook.owner == Some(selected) || hook.target == Some(selected))
        .collect();
    body = body.child(label(
        format!("关联 Hook · {} 条", related.len()),
        BODY,
        p.ink,
    ));
    if related.is_empty() {
        body = body.child(label("此角色没有关联 Hook。", CAPTION, p.muted));
    }
    for (index, hook) in related {
        let relationship = if hook.owner != Some(selected) {
            "执行角色"
        } else if hook.target == Some(selected) {
            "所有者和执行角色"
        } else {
            "所有者"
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
                        demo.select_hook(index);
                    }
                    cx.notify();
                })),
        );
    }
    body
}

fn hook_list(
    org: &Organization,
    selected: usize,
    scroll: &ScrollHandle,
    viewport_width: f32,
    p: Palette,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let mut content = col()
        .id("demo-hooks")
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .overflow_hidden()
        .gap(px(10.))
        .p(px(16.))
        .child(heading(format!("Hook 规则 · {} 条", org.hooks.len()), p));
    let mut shortcuts = row()
        .id("demo-shortcuts")
        .flex_none()
        .overflow_x_scroll()
        .gap(px(8.));
    for (index, hook) in org.hooks.iter().enumerate() {
        let Some((name, description)) = &hook.shortcut else {
            continue;
        };
        shortcuts = shortcuts.child(
            menu_option(action_row(format!("demo-shortcut-{index}")), p)
                .flex_grow(1.)
                .w_auto()
                .min_w(px(185.))
                .h_auto()
                .items_start()
                .gap_2()
                .p(px(10.))
                .bg(if selected == index {
                    p.selected
                } else {
                    p.card
                })
                .border_1()
                .border_color(p.line)
                .child(glyph("orbita-hook", 16., p.accent))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(label(name.clone(), BODY, p.ink).font_weight(FontWeight::SEMIBOLD))
                        .child(label(description.clone(), CAPTION, p.muted)),
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(demo) = &mut s.demo {
                        demo.select_hook(index);
                    }
                    cx.notify();
                })),
        );
    }
    if org.hooks.iter().any(|hook| hook.shortcut.is_some()) {
        content = content.child(shortcuts);
    }

    let meta_width = if viewport_width >= 1180. { 210. } else { 160. };
    let mut items = col()
        .id("demo-hook-list")
        .track_scroll(scroll)
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll();
    for (index, hook) in org.hooks.iter().enumerate() {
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
                    .child(label(
                        hook.owner
                            .map(|index| org.roles[index].name.clone())
                            .unwrap_or_else(|| "全局".into()),
                        CAPTION,
                        p.muted,
                    ))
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
                    demo.select_hook(index);
                }
                cx.notify();
            }));
        items = items.child(item);
    }
    content.child(items.when(!org.hook_rules.is_empty(), |items| {
        items.child(hook_rules(org, p))
    }))
}

fn hook_rules(org: &Organization, p: Palette) -> Div {
    let mut rules = col()
        .flex_none()
        .gap(px(5.))
        .p(px(10.))
        .rounded(px(CONTROL_RADIUS))
        .bg(p.card)
        .border_1()
        .border_color(p.line)
        .child(label("Hook 约束", BODY, p.ink).font_weight(FontWeight::SEMIBOLD));
    for rule in &org.hook_rules {
        rules = rules.child(label(rule.clone(), BODY, p.muted));
    }
    rules
}

fn event_summary(event: &str) -> &str {
    match event {
        "before_workflow" => "工作流开始前",
        "before_agent" => "角色开始前",
        "after_agent" => "角色完成后",
        "before_tool" => "工具调用前",
        "after_tool" => "工具调用后",
        "after_workflow" => "工作流结束后",
        _ => event,
    }
}

fn hook_inspector(org: &Organization, selected: usize, p: Palette, cx: &Context<Desktop>) -> Div {
    let hook = &org.hooks[selected];
    let role_link = |id: &'static str, index: usize| {
        menu_option(action_row(id), p)
            .h_auto()
            .min_h(px(32.))
            .bg(p.soft)
            .child(label(org.roles[index].name.clone(), BODY, p.ink))
            .on_click(cx.listener(move |s, _, w, cx| {
                if let Some(demo) = &mut s.demo {
                    demo.select_role(index, w);
                }
                cx.notify();
            }))
    };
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
        .child(match hook.owner {
            Some(index) => role_link("demo-hook-owner", index).into_any_element(),
            None => label("全局", BODY, p.ink).into_any_element(),
        })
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
        ));
    if let Some(index) = hook.target {
        body = body
            .child(label("执行角色", CAPTION, p.muted))
            .child(role_link("demo-hook-target", index));
    }
    body.child(divider(p)).child(label(
        "同步规则会等待处理结果；异步规则不阻塞原任务。演示中不会执行动作。",
        CAPTION,
        p.muted,
    ))
}

fn event_name(event: &str) -> String {
    format!("{event} · {}", event_summary(event))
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
