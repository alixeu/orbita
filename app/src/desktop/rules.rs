//! The catalog edits workflow declarations. Only the engine computes matches.
use super::{Desktop, inspector::folio, ui::*};
use crate::model::{
    Action,
    studio::{
        Command as Studio, Design,
        rules::{self, Command as Cmd, Edit, Filter, Form, Probe, Sheet},
    },
};
use gpui::{prelude::*, *};
use motion::{Entrance, enter};
use orbita_app::engine::workflows::{Event, Hook};
pub(super) use rules::{Group, groups, target};
mod editor;
mod trial;
pub(super) use editor::{fork_settings, thinking_label};

#[derive(Default)]
pub(super) struct Rules {
    data_expanded: bool,
}

pub(super) fn execution_mode(background: bool) -> &'static str {
    if background {
        "后台执行"
    } else {
        "等待结果"
    }
}

pub(super) fn event_name(event: Event) -> &'static str {
    match event {
        Event::BeforeWorkflow => "工作流开始前",
        Event::AfterWorkflow => "工作流结束后",
        Event::BeforeAgent => "角色开始前",
        Event::AfterAgent => "角色返回时",
        Event::BeforeTool => "工具调用前",
        Event::AfterTool => "工具调用后",
    }
}
fn route(d: &Design, h: &Hook, target: Option<&str>) -> String {
    let mut text = if h.event.global() {
        event_name(h.event).into()
    } else {
        format!("{} · {}", d.label(&h.role), event_name(h.event))
    };
    if h.event.tool() {
        text.push_str(&format!(" · {}", rules::tool_label(&h.tool)));
    }
    if let Some(id) = target {
        text.push_str(&format!(" → {}", d.label(id)));
    }
    text
}
fn hook_cover<'a>(d: &'a Design, sheet: &'a Sheet, width: f32, p: Palette) -> Div {
    let current = |edit: &'a Edit| {
        let h = &edit.hook;
        if let Some(id) = h.handler.strip_prefix("agent:") {
            (
                d,
                id,
                if h.asynchronous {
                    "提问对象"
                } else {
                    "复核角色"
                },
                "AGENT",
            )
        } else if h.handler == rules::SEND && !edit.recipient.is_empty() {
            (d, edit.recipient.as_str(), "接收角色", "SEND")
        } else {
            (d, rules::scope(h), event_name(h.event), "HOOK")
        }
    };
    let (design, id, caption, word) = match sheet {
        Sheet::Named(form) => current(form.current()),
        Sheet::Edit(edit) => current(edit),
        Sheet::Preview(probe) => (
            probe.temp.as_deref().unwrap_or(d),
            probe.id.as_str(),
            event_name(probe.event),
            "TEST",
        ),
        Sheet::Agent { base, id, .. } => (base.as_ref(), id.as_str(), "分叉提问", "FORK"),
        Sheet::List(id) => (d, id.as_str(), "触发来源", "HOOK"),
        Sheet::Ledger(_) => (d, "", "工作流规则", "HOOK"),
    };
    let face = (!id.is_empty() && design.role(id).is_object()).then(|| design.face(id));
    let name = if id.is_empty() {
        "整个工作流"
    } else {
        design.label(id)
    };
    let detail = if id.is_empty() {
        caption.to_owned()
    } else {
        format!("{caption}  ·  @{id}")
    };
    folio(width, face, word, name, &detail, p)
}

// A named group can combine declarations. Only feature an identity shared
// by the whole group, never a guessed face for a missing role.
fn overview_portrait(d: &Design, group: &Group, p: Palette) -> Option<Div> {
    let first = group.hooks.first()?;
    let (id, label, word) = if let Some(id) = first.handler.strip_prefix("agent:") {
        if !group
            .hooks
            .iter()
            .all(|h| h.handler == first.handler && h.asynchronous == first.asynchronous)
        {
            return None;
        }
        (
            id,
            if first.asynchronous {
                "提问对象"
            } else {
                "复核角色"
            },
            "AGENT",
        )
    } else if let Some(id) = d.hook_recipient(first) {
        if !group.hooks.iter().all(|h| d.hook_recipient(h) == Some(id)) {
            return None;
        }
        (id, "接收角色", "SEND")
    } else {
        let source = rules::scope(first);
        if source.is_empty() || !group.hooks.iter().all(|h| rules::scope(h) == source) {
            return None;
        }
        (source, "触发来源", "FROM")
    };
    d.role(id).is_object().then(|| {
        folio(
            284.,
            Some(d.face(id)),
            word,
            d.label(id),
            &format!("{label}  ·  @{id}"),
            p,
        )
    })
}

fn overview_stage(p: Palette) -> Div {
    ink::print(move |w, o, x, y| {
        ink::polygon(w, o, p.panel, &[(0., 0.), (x, 0.), (x, y), (0., y)]);
        ink::polygon(w, o, p.ink, &[(0., 0.), (x * 0.43, 0.), (0., y * 0.24)]);
        ink::screen(w, o, x * 0.36, y * 0.20, p.panel);
        ink::polygon(
            w,
            o,
            p.ink,
            &[
                (0., y),
                (x, y * 0.54),
                (x * 0.76, y * 0.77),
                (x, y * 0.68),
                (x, y),
            ],
        );
        ink::polygon(w, o, p.panel, &[(x * 0.09, y), (x, y * 0.74), (x, y)]);
        ink::polygon(w, o, p.accent_fill, &[(x * 0.49, y), (x, y * 0.83), (x, y)]);
        ink::screen(w, o + point(px(x), px(y)), -x * 0.42, -y * 0.14, p.panel);
    })
}

fn head(text: impl Into<SharedString>, p: Palette) -> Div {
    label(text, BODY, p.ink).font_weight(FontWeight::SEMIBOLD)
}
// The paper strip carries the title. Keep the jagged tail clear of wrapping text.
fn strip(title: impl Into<SharedString>, p: Palette) -> Div {
    row()
        .relative()
        .flex_none()
        .min_h(px(32.))
        .pl(px(12.))
        .pr(px(65.))
        .py(px(6.))
        .child(ink::print(move |w, o, x, y| {
            ink::polygon(
                w,
                o,
                p.accent_fill,
                &[(0., 4.), (x, 0.), (x - 24., y - 3.), (4., y)],
            );
            ink::polygon(
                w,
                o,
                p.ink,
                &[(5., 0.), (x - 25., 2.), (x - 49., y - 4.), (0., y - 1.)],
            );
            ink::screen(
                w,
                o + point(px(x - 48.), px(2.)),
                -74.,
                y - 6.,
                p.panel.alpha(0.14),
            );
            ink::star(w, o + point(px(x - 25.), px(y * 0.5)), 11., 0.3, ink::BLACK);
        }))
        .child(
            label(title, 16., p.panel)
                .min_w_0()
                .font_weight(FontWeight::BLACK)
                .italic(),
        )
}

fn ordinal(i: usize, p: Palette) -> Div {
    row()
        .relative()
        .flex_none()
        .px(px(8.))
        .h(px(24.))
        .child(ink::ticket(p.accent_fill, p.ink))
        .child(
            label(format!("{:02}", i + 1), 14., p.ink)
                .italic()
                .font_weight(FontWeight::BLACK),
        )
}

fn signal(p: Palette, color: Hsla) -> Div {
    section()
        .relative()
        .bg(p.panel)
        .pl(px(18.))
        .pr_2()
        .py_2()
        .child(ink::print(move |w, o, _, y| {
            ink::polygon(w, o, color, &[(0., 0.), (7., 0.), (3., y), (0., y)]);
            ink::polygon(w, o, color, &[(3., 5.), (14., 13.), (3., 21.)]);
        }))
}

fn section_title(title: &'static str, p: Palette) -> Div {
    if p.experimental {
        strip(title, p)
    } else {
        head(title, p)
    }
}
fn wrap() -> Div {
    row().flex_wrap().gap(px(4.)).flex_none()
}
fn section() -> Div {
    col().min_w_0().gap(px(8.)).flex_none()
}
fn act(cx: &Context<Desktop>, el: Stateful<Div>, cmd: Cmd) -> Stateful<Div> {
    el.on_click(Desktop::on_click(cx, Action::Studio(Studio::Rules(cmd))))
}
fn chip(
    cx: &Context<Desktop>,
    p: Palette,
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    active: bool,
    cmd: Cmd,
) -> Stateful<Div> {
    let text = text.into();
    act(
        cx,
        ticket_option(action_row(id), p, active, p.accent_fill, p.ink)
            .when(p.experimental, |s| s.rounded_none())
            .aria_label(text.clone())
            .aria_selected(active)
            .w_auto()
            .max_w_full()
            .gap(px(5.))
            .min_h(px(if p.experimental { 30. } else { 28. }))
            .px(px(if p.experimental { 10. } else { 8. }))
            .py(px(3.))
            .bg(if p.experimental && !active {
                p.control
            } else if active && !p.experimental {
                p.soft
            } else {
                p.well
            })
            .child(
                label(
                    text,
                    BODY,
                    if active && !p.experimental {
                        p.accent
                    } else {
                        p.ink
                    },
                )
                .min_w_0()
                .font_weight(if p.experimental && active {
                    FontWeight::BOLD
                } else {
                    FontWeight::MEDIUM
                }),
            ),
        cmd,
    )
}
fn events(active: Event, global: Option<bool>, p: Palette, cx: &Context<Desktop>) -> Div {
    let visible = |e: &Event| global.is_none_or(|scope| e.global() == scope);
    let option = |e: Event| chip(cx, p, e.name(), event_name(e), active == e, Cmd::Event(e));
    if !p.experimental {
        return wrap().children(Event::ALL.into_iter().filter(visible).map(option));
    }
    let pairs = [
        (Event::BeforeWorkflow, Event::AfterWorkflow),
        (Event::BeforeAgent, Event::AfterAgent),
        (Event::BeforeTool, Event::AfterTool),
    ];
    section()
        .gap_1()
        .children(
            pairs
                .into_iter()
                .filter(|(before, _)| visible(before))
                .map(|(before, after)| {
                    row()
                        .gap_1()
                        .flex_none()
                        .child(option(before).flex_1().min_w_0().justify_center())
                        .child(glyph(
                            "chevron-right",
                            16.,
                            if active == before || active == after {
                                p.accent
                            } else {
                                p.faint
                            },
                        ))
                        .child(option(after).flex_1().min_w_0().justify_center())
                }),
        )
}

fn scroll(key: &'static str) -> Stateful<Div> {
    col()
        .id(key)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(PAGE_PAD))
        .py(px(14.))
        .gap(px(12.))
}
fn choices(d: &Design, active: &str, allow_root: bool, p: Palette, cx: &Context<Desktop>) -> Div {
    let mut out = wrap();
    if allow_root {
        out = out.child(chip(
            cx,
            p,
            "rule-root",
            "整个工作流",
            active.is_empty(),
            Cmd::Scope(String::new()),
        ));
    }
    for id in d.ids() {
        let face = d.face(&id);
        out = out.child(
            chip(
                cx,
                p,
                format!("scope-{id}"),
                d.label(&id).to_owned(),
                active == id,
                Cmd::Scope(id),
            )
            .child(avatar(face, if p.experimental { 24. } else { 18. })),
        );
    }
    out
}
fn field_picker(
    fields: &[rules::FieldChoice],
    p: Palette,
    option: impl Fn(&rules::FieldChoice) -> Stateful<Div>,
) -> Div {
    let mut out = section();
    if p.experimental && fields.is_empty() {
        return signal(p, p.line).child(label("当前没有可选字段。", CAPTION, p.muted));
    }
    for group in fields.chunk_by(|a, b| a.group == b.group) {
        out = out
            .child(if p.experimental {
                row()
                    .gap_2()
                    .child(label(group[0].group, CAPTION, p.accent).font_weight(FontWeight::BOLD))
                    .child(divider(p).flex_1())
            } else {
                label(group[0].group, CAPTION, p.muted)
            })
            .child(wrap().children(group.iter().map(&option)));
    }
    out
}
fn tools(
    d: &Design,
    event: Event,
    tool: &str,
    target: Option<&str>,
    trial: bool,
    p: Palette,
    cx: &Context<Desktop>,
) -> Div {
    let mut out = col().gap_2().flex_none().child(head("触发工具", p)).child(
        wrap().children(
            rules::tools(d)
                .into_iter()
                .filter(|name| rules::trigger_allowed(name, event))
                .map(|name| {
                    chip(
                        cx,
                        p,
                        format!("tool-{name}"),
                        rules::tool_label(&name),
                        name == tool,
                        Cmd::Tool(name),
                    )
                }),
        ),
    );
    if !rules::trigger_allowed(tool, event) {
        out = out.child(label(
            format!("当前使用已有工具 · {}", rules::tool_label(tool)),
            CAPTION,
            p.warn,
        ));
    }
    if tool == "delegate_task" {
        out = out.child(head("委派目标", p)).child(
            wrap()
                .child(chip(
                    cx,
                    p,
                    "target-any",
                    if trial { "未指定" } else { "任意目标" },
                    target.is_none(),
                    Cmd::Target(None),
                ))
                .children(d.ids().into_iter().map(|id| {
                    chip(
                        cx,
                        p,
                        format!("target-role-{id}"),
                        d.label(&id).to_owned(),
                        target == Some(&id),
                        Cmd::Target(Some(id)),
                    )
                })),
        );
    }
    out
}

impl Desktop {
    pub(super) fn open_rules(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rules.data_expanded = false;
        self.dispatch(
            Action::Studio(Studio::Rules(
                index.map_or(Cmd::Create(None), |i| Cmd::Named(Some(i))),
            )),
            window,
            cx,
        );
    }
    pub(super) fn rules_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = &self.model.studio.rules;
        let current = state.sheet()?;
        let d = self.model.studio.draft.clone()?;
        let p = self.palette;
        let back = state.back();
        let catalog = matches!(current, Sheet::Ledger(_) | Sheet::List(_));
        let viewport = f32::from(window.viewport_size().width);
        let side = (viewport * 0.30)
            .min(viewport * 0.96 - 688.)
            .clamp(230., 346.);
        let cover =
            (p.experimental && !state.confirming_delete && !matches!(current, Sheet::Ledger(_)))
                .then(|| hook_cover(&d, current, side, p));
        let mut footer = row()
            .gap_2()
            .flex_none()
            .px(px(PAGE_PAD))
            .pt(px(10.))
            .pb(px(SECTION_GAP));
        let (title, body, width) = if state.confirming_delete {
            footer = footer
                .child(div().flex_1())
                .child(act(cx, button("cancel-rule", "取消", p, false), Cmd::Back))
                .child(act(
                    cx,
                    button("confirm-rule", "确认删除", p, false)
                        .text_color(p.danger)
                        .font_weight(FontWeight::SEMIBOLD),
                    Cmd::Confirm,
                ));
            let consequence = if matches!(current, Sheet::Named(_)) {
                "该规则的所有触发条件将一并删除。你可以在草稿中撤销。"
            } else {
                "仅删除当前触发来源的声明。你可以在草稿中撤销。"
            };
            (
                "删除规则？",
                col()
                    .px(px(PAGE_PAD))
                    .py(px(SECTION_GAP))
                    .child(label(consequence, 14., p.ink)),
                460.,
            )
        } else {
            match current {
                Sheet::Ledger(_) | Sheet::List(_) => {
                    let (filter, scope) = match current {
                        Sheet::Ledger(f) => (*f, None),
                        Sheet::List(id) => (Filter::All, Some(id.as_str())),
                        _ => unreachable!(),
                    };
                    let items = groups(&d);
                    if rules::delivery_issue(&d).is_some() {
                        footer = footer.child(act(
                            cx,
                            button("rule-delivery", "检查交付与复核", p, false),
                            Cmd::Delivery,
                        ));
                    }
                    footer = footer
                        .child(div().flex_1())
                        .child(act(
                            cx,
                            button("trial-rules", "预览匹配", p, false),
                            Cmd::Preview,
                        ))
                        .child(act(
                            cx,
                            button("create-rule", "新建 Hook", p, true),
                            Cmd::Create(scope.map(str::to_owned)),
                        ));
                    ("Hooks", self.catalog(&d, items, filter, scope, cx), 760.)
                }
                Sheet::Agent { id, thinking, .. } => {
                    footer = footer
                        .child(div().flex_1())
                        .child(act(
                            cx,
                            button("agent-settings-cancel", "取消", p, false),
                            Cmd::Back,
                        ))
                        .child(act(
                            cx,
                            button("agent-settings-save", "应用到分叉并返回", p, true),
                            Cmd::SaveAgent,
                        ));
                    let (id, thinking) = (id.clone(), thinking.clone());
                    (
                        "分叉模型与思考强度",
                        self.agent_settings(&d, &id, thinking.as_deref(), window, cx),
                        580.,
                    )
                }
                Sheet::Preview(probe) => {
                    footer = footer
                        .child(glyph("shield-check", 16., p.ok))
                        .child(label(
                            "只读匹配，不运行角色、工具或外部同步。",
                            12.,
                            p.muted,
                        ))
                        .child(div().flex_1())
                        .child(act(
                            cx,
                            button("trial-done", if back { "返回" } else { "完成" }, p, true),
                            Cmd::Back,
                        ));
                    ("预览匹配", self.trial(&d, &probe.clone(), window, cx), 800.)
                }
                Sheet::Named(_) | Sheet::Edit(_) => {
                    let (form, edit, existing) = match current {
                        Sheet::Named(f) => {
                            (Some(f.as_ref().clone()), f.current().clone(), f.existing())
                        }
                        Sheet::Edit(e) => (None, e.as_ref().clone(), e.original.is_some()),
                        _ => unreachable!(),
                    };
                    if existing {
                        footer = footer.child(act(
                            cx,
                            button("remove-rule", "删除规则", p, false).text_color(p.danger),
                            Cmd::Delete,
                        ));
                    }
                    footer = footer
                        .child(div().flex_1())
                        .child(act(
                            cx,
                            button("draft-test", "预览匹配", p, false),
                            Cmd::Preview,
                        ))
                        .child(act(
                            cx,
                            button("save-rule", "应用到草稿", p, true),
                            Cmd::Save,
                        ));
                    (
                        if existing {
                            "编辑 Hook"
                        } else {
                            "新建 Hook"
                        },
                        self.rule_editor(&d, form.as_ref(), &edit, window, cx),
                        900.,
                    )
                }
            }
        };
        let top = row()
            .px(px(PAGE_PAD))
            .pt(px(SECTION_GAP))
            .gap_2()
            .flex_none()
            .when(p.experimental, |s| {
                s.relative()
                    .bg(p.panel)
                    .pt_2()
                    .pb(px(12.))
                    .child(ink::rule())
            })
            .when(back, |el| {
                el.child(act(
                    cx,
                    icon_button("rule-back", "arrow-left", p).aria_label("返回"),
                    Cmd::Back,
                ))
            })
            .child(if p.experimental {
                ink::chapter(title, p)
            } else {
                label(title, 17., p.ink).font_weight(FontWeight::SEMIBOLD)
            })
            .child(div().flex_1())
            .child(act(
                cx,
                icon_button("close-rules", "x", p).aria_label("关闭"),
                Cmd::Close,
            ));
        let width = if cover.is_some() {
            width + side
        } else if p.experimental && catalog && width > 460. {
            984.
        } else {
            width
        };
        let modal = sheet(p)
            .when(p.experimental, |s| s.bg(p.panel))
            .w(px(width))
            .max_w(relative(0.96))
            .when(width > 460., |el| {
                let el = el.h(relative(0.94));
                if catalog && !p.experimental {
                    el.max_h(rems(26.))
                } else {
                    el.max_h(px(790.))
                }
            })
            .overflow_hidden()
            .map(|modal| {
                if let Some(cover) = cover {
                    modal.child(
                        div()
                            .flex()
                            .flex_row()
                            .min_h_0()
                            .flex_1()
                            .child(cover)
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .border_l_2()
                                    .border_color(p.ink)
                                    .child(top)
                                    .child(body),
                            ),
                    )
                } else {
                    modal.child(top).child(body)
                }
            })
            .child(footer.when(p.experimental, |s| {
                s.bg(p.panel).border_t_2().border_color(p.accent_fill)
            }));
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .justify_center()
                .items_center()
                .size_full()
                .bg(p.scrim)
                .child(enter(modal, title, Entrance::Popover))
                .into_any_element(),
        )
    }

    fn catalog(
        &self,
        d: &Design,
        items: Vec<Group>,
        filter: Filter,
        scope: Option<&str>,
        cx: &Context<Self>,
    ) -> Div {
        let p = self.palette;
        let ledger = p.experimental && scope.is_none();
        let mut list = scroll("rules-catalog").when(ledger, |v| v.px_3().py_4().gap_3());
        if let Some(id) = scope {
            let source = if id.is_empty() {
                "整个工作流"
            } else {
                d.label(id)
            };
            list = list.child(head(format!("触发来源 · {source}"), p));
        }
        let visible = items
            .iter()
            .enumerate()
            .filter(|(_, g)| {
                g.hooks
                    .iter()
                    .any(|h| filter.matches(d, h) && scope.is_none_or(|id| rules::scope(h) == id))
            })
            .collect::<Vec<_>>();
        let count = visible.len();
        let portrait = if ledger && count == 1 {
            overview_portrait(d, visible[0].1, p)
        } else {
            None
        };
        let solo = ledger && count == 1;
        for (position, (i, g)) in visible.into_iter().enumerate() {
            let h = &g.hooks[0];

            let icon = if h.handler.starts_with("agent:") {
                "git-branch"
            } else if h.asynchronous {
                "zap"
            } else {
                "shield-check"
            };
            let action = rules::action(d, &h.handler);
            let subtitle = if action == g.name {
                match h.handler.strip_prefix("agent:") {
                    Some(id) => format!("独立会话 · {}", d.label(id)),
                    None => route(d, h, target(d, h)),
                }
            } else {
                action
            };
            let clone = act(
                cx,
                button(format!("clone-rule-{i}"), "复制", p, false),
                Cmd::Duplicate(i),
            );
            let edit = act(
                cx,
                button(format!("edit-rule-{i}"), "编辑", p, ledger),
                Cmd::Named(Some(i)),
            );
            let mixed = ledger
                && g.hooks.iter().any(|source| {
                    source.asynchronous != h.asynchronous
                        || source.handler != h.handler
                        || d.hook_recipient(source) != d.hook_recipient(h)
                });
            let header = if ledger {
                let title = row()
                    .relative()
                    .min_w_0()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .child(ink::ticket(p.ink, p.accent_fill))
                    .child(glyph(
                        if mixed { "git-branch" } else { icon },
                        if solo { 24. } else { 19. },
                        p.panel,
                    ))
                    .child(
                        label(g.name.clone(), if solo { 23. } else { 18. }, p.panel)
                            .italic()
                            .font_weight(FontWeight::BLACK)
                            .min_w_0()
                            .flex_1(),
                    );
                let bar = row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        label(
                            if mixed {
                                "多种处理方式"
                            } else {
                                execution_mode(h.asynchronous)
                            },
                            BODY,
                            p.panel,
                        )
                        .bg(p.ok)
                        .px_2()
                        .py_1()
                        .font_weight(FontWeight::BLACK),
                    )
                    .child(div().flex_1())
                    .child(clone)
                    .child(edit);
                section()
                    .gap_2()
                    .child(title)
                    .when(!mixed, |v| {
                        v.child(
                            label(subtitle, if solo { 16. } else { BODY }, p.ok)
                                .font_weight(FontWeight::BOLD),
                        )
                    })
                    .child(bar)
                    .when(solo && !mixed, |v| {
                        v.child(label(
                            if h.asynchronous {
                                "命中后在后台执行，当前步骤可继续。"
                            } else {
                                "命中后，当前步骤须等待处理结果。"
                            },
                            BODY,
                            p.ink,
                        ))
                    })
                    .child(
                        row()
                            .gap_2()
                            .child(
                                head(format!("触发来源  /  {:02}", g.hooks.len()), p).flex_none(),
                            )
                            .child(divider(p).w_auto().flex_1()),
                    )
            } else {
                row()
                    .gap_3()
                    .child(
                        row()
                            .size(px(30.))
                            .flex_none()
                            .justify_center()
                            .rounded(px(FIELD_RADIUS))
                            .bg(p.well)
                            .when(p.experimental, |s| {
                                s.relative().child(ink::ticket(p.ink, p.accent_fill))
                            })
                            .child(glyph(
                                icon,
                                16.,
                                if p.experimental { p.panel } else { p.accent },
                            )),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                head(g.name.clone(), p)
                                    .when(p.experimental, |v| {
                                        v.font_weight(FontWeight::BLACK).text_size(rems(16. / BODY))
                                    })
                                    .truncate(),
                            )
                            .child(
                                label(
                                    subtitle,
                                    CAPTION,
                                    if p.experimental { p.ok } else { p.muted },
                                )
                                .truncate(),
                            ),
                    )
                    .child(if p.experimental {
                        row()
                            .relative()
                            .flex_none()
                            .px_3()
                            .py_1()
                            .child(ink::ticket(
                                if h.asynchronous { p.ink } else { p.ok },
                                p.accent_fill,
                            ))
                            .child(
                                label(execution_mode(h.asynchronous), CAPTION, p.panel)
                                    .font_weight(FontWeight::BLACK),
                            )
                    } else {
                        label(execution_mode(h.asynchronous), 12., p.muted)
                    })
                    .child(clone)
                    .child(edit)
            };
            if position > 0 && !p.experimental {
                list = list.child(divider(p));
            }
            let mut group = if ledger {
                section()
                    .relative()
                    .bg(p.panel)
                    .gap(px(if solo { 16. } else { 8. }))
                    .px_4()
                    .py_4()
                    .border_l_4()
                    .border_color(p.accent_fill)
                    .child(ink::print(move |w, o, x, y| {
                        ink::polygon(w, o, p.ink, &[(0., y - 3.), (x, y - 1.), (0., y)]);
                        ink::screen(
                            w,
                            o + point(px(x), px(0.)),
                            -x * 0.35,
                            60.,
                            p.ink.alpha(0.17),
                        );
                    }))
            } else if p.experimental {
                signal(p, p.accent_fill)
                    .bg(p.bg)
                    .border_b_1()
                    .border_color(p.line)
            } else {
                section()
            }
            .child(header);
            for (j, h) in g.hooks.iter().enumerate() {
                let key = format!("route-{i}-{j}");
                let mut line = row()
                    .pl(px(6.))
                    .gap_2()
                    .when(ledger, |v| v.bg(p.bg).py_2().pr_1().flex_none())
                    .child(if p.experimental {
                        ordinal(h.index, p)
                    } else {
                        label(format!("{:02}", h.index + 1), 12., p.muted)
                            .w(px(24.))
                            .flex_none()
                    });
                if !h.event.global() && (!ledger || d.role(&h.role).is_object()) {
                    line = line.child(avatar(
                        d.face(&h.role),
                        if solo {
                            44.
                        } else if ledger {
                            32.
                        } else {
                            22.
                        },
                    ));
                }
                let source = label(
                    route(d, h, target(d, h)),
                    if ledger { 14. } else { CAPTION },
                    p.ink,
                )
                .when(ledger, |v| v.font_weight(FontWeight::BOLD))
                .min_w_0();
                line = if mixed || solo {
                    line.child(
                        col()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(source)
                            .when(solo && !h.event.global(), |v| {
                                v.child(label(format!("@{}", h.role), CAPTION, p.ok))
                            })
                            .when(mixed, |v| {
                                let action = match d.hook_recipient(h) {
                                    Some(id) => format!("发送给 @{id}"),
                                    None => rules::action(d, &h.handler),
                                };
                                v.child(label(
                                    format!("{} · {action}", execution_mode(h.asynchronous)),
                                    CAPTION,
                                    p.ok,
                                ))
                            }),
                    )
                } else {
                    line.child(source.flex_1())
                };
                let owner = if h.event.global() {
                    &d.raw
                } else {
                    d.role(&h.role)
                };
                let len = owner["hooks"][h.event.name()]
                    .as_array()
                    .map_or(0, Vec::len);
                for (down, icon, enabled) in [
                    (false, "arrow-up", h.index > 0),
                    (true, "arrow-down", h.index + 1 < len),
                ] {
                    if enabled {
                        line = line.child(act(
                            cx,
                            icon_button(format!("{key}-{icon}"), icon, p).aria_label(if down {
                                "下移"
                            } else {
                                "上移"
                            }),
                            Cmd::Reorder(h.clone(), down),
                        ));
                    }
                }
                group = group.child(line.child(act(
                    cx,
                    button(key, "预览匹配", p, false).when(ledger, |v| v.text_color(p.ok)),
                    Cmd::Try(h.clone()),
                )));
            }
            list = list.child(group);
        }
        if count == 0 {
            list = list.child(if p.experimental {
                signal(p, p.accent_fill)
                    .child(strip("没有符合条件的规则", p))
                    .child(label(
                        "切换筛选条件，或新建 Hook 并选择触发来源。",
                        BODY,
                        p.ink,
                    ))
            } else {
                label("没有符合条件的规则。", 13., p.muted)
            });
        }
        let filters = [
            (Filter::All, "全部"),
            (Filter::Sync, "等待结果"),
            (Filter::Async, "后台执行"),
            (Filter::Global, "工作流事件"),
            (Filter::Web, "联网角色"),
        ]
        .into_iter()
        .map(|(f, name)| {
            let active = f == filter && scope.is_none();
            chip(
                cx,
                p,
                format!("filter-{name}"),
                name,
                active,
                Cmd::Filter(f),
            )
            .when(ledger, |v| {
                v.w_full()
                    .min_h(px(40.))
                    .bg(p.panel)
                    .justify_between()
                    .child(div().flex_1())
                    .child(super::board::lettering(
                        format!(
                            "{:02}",
                            items
                                .iter()
                                .filter(|g| g.hooks.iter().any(|h| f.matches(d, h)))
                                .count()
                        ),
                        21.,
                        if active { p.ink } else { p.ok },
                    ))
                    .when(active, |v| v.child(glyph("arrow-right", 18., p.ink)))
            })
        });
        let note = label(
            "按来源和事件自动触发。序号表示同一来源、同一事件内的声明顺序。",
            BODY,
            p.muted,
        );
        let rows = enter(
            col().flex_1().min_h_0().min_w_0().child(list),
            ("catalog-filter", filter as usize),
            Entrance::Content,
        );
        if ledger {
            let rail = col()
                .id("rule-filters")
                .min_h_0()
                .overflow_y_scroll()
                .flex_none()
                .w(px(210.))
                .bg(p.panel)
                .gap_2()
                .px_3()
                .pb_3()
                .child(
                    col()
                        .relative()
                        .flex_none()
                        .py_3()
                        .px_3()
                        .child(ink::print(move |w, o, x, y| {
                            ink::polygon(
                                w,
                                o,
                                p.accent_fill,
                                &[
                                    (0., 2.),
                                    (x, 0.),
                                    (x * 0.88, y * 0.75),
                                    (x, y * 0.69),
                                    (0., y),
                                ],
                            );
                            ink::screen(
                                w,
                                o + point(px(x), px(0.)),
                                -x * 0.58,
                                y,
                                p.panel.alpha(0.65),
                            );
                        }))
                        .child(super::board::lettering("RULES", 47., p.ink))
                        .child(
                            row()
                                .gap_1()
                                .bg(p.panel)
                                .px_2()
                                .child(
                                    label(format!("{count:02}"), 22., p.ok)
                                        .italic()
                                        .font_weight(FontWeight::BLACK),
                                )
                                .child(head("组规则", p)),
                        ),
                )
                .children(filters)
                .child(note.mt_2());
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .bg(p.panel)
                .child(rail)
                .child(
                    col()
                        .min_h_0()
                        .min_w_0()
                        .flex_1()
                        .relative()
                        .child(overview_stage(p))
                        .child(rows),
                )
                .children(portrait)
        } else {
            col()
                .flex_1()
                .min_h_0()
                .child(
                    col()
                        .px(px(PAGE_PAD))
                        .pt(px(SECTION_GAP))
                        .flex_none()
                        .gap_2()
                        .child(note)
                        .child(wrap().children(filters)),
                )
                .child(rows)
        }
    }
}
