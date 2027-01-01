//! The catalog edits workflow declarations. Only the engine computes matches.
use super::{Desktop, ui::*};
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
fn head(text: impl Into<SharedString>, p: Palette) -> Div {
    label(text, BODY, p.ink).font_weight(FontWeight::SEMIBOLD)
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
        menu_option(action_row(id), p)
            .aria_label(text.clone())
            .aria_selected(active)
            .w_auto()
            .max_w_full()
            .gap(px(5.))
            .min_h(px(28.))
            .px(px(8.))
            .py(px(3.))
            .bg(if active { p.soft } else { p.well })
            .child(
                label(text, BODY, if active { p.accent } else { p.ink })
                    .min_w_0()
                    .font_weight(FontWeight::MEDIUM),
            ),
        cmd,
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
            .child(avatar(face, 18.)),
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
    for group in fields.chunk_by(|a, b| a.group == b.group) {
        out = out
            .child(label(group[0].group, CAPTION, p.muted))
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
            .when(back, |el| {
                el.child(act(
                    cx,
                    icon_button("rule-back", "arrow-left", p).aria_label("返回"),
                    Cmd::Back,
                ))
            })
            .child(label(title, 17., p.ink).font_weight(FontWeight::SEMIBOLD))
            .child(div().flex_1())
            .child(act(
                cx,
                icon_button("close-rules", "x", p).aria_label("关闭"),
                Cmd::Close,
            ));
        let modal = sheet(p)
            .w(px(width))
            .max_w(relative(0.96))
            .when(width > 460., |el| {
                let el = el.h(relative(0.94));
                if catalog {
                    el.max_h(rems(26.))
                } else {
                    el.max_h(px(790.))
                }
            })
            .overflow_hidden()
            .child(top)
            .child(body)
            .child(footer);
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
        let mut list = scroll("rules-catalog");
        if let Some(id) = scope {
            let source = if id.is_empty() {
                "整个工作流"
            } else {
                d.label(id)
            };
            list = list.child(head(format!("触发来源 · {source}"), p));
        }
        let mut count = 0;
        for (i, g) in items.into_iter().enumerate() {
            if !g
                .hooks
                .iter()
                .any(|h| filter.matches(d, h) && scope.is_none_or(|id| rules::scope(h) == id))
            {
                continue;
            }
            count += 1;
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
            let header = row()
                .gap_3()
                .child(
                    row()
                        .size(px(30.))
                        .flex_none()
                        .justify_center()
                        .rounded(px(FIELD_RADIUS))
                        .bg(p.well)
                        .child(glyph(icon, 16., p.accent)),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(head(g.name, p).truncate())
                        .child(label(subtitle, 12., p.muted).truncate()),
                )
                .child(label(execution_mode(h.asynchronous), 12., p.muted))
                .child(act(
                    cx,
                    button(format!("clone-rule-{i}"), "复制", p, false),
                    Cmd::Duplicate(i),
                ))
                .child(act(
                    cx,
                    button(format!("edit-rule-{i}"), "编辑", p, false),
                    Cmd::Named(Some(i)),
                ));
            if count > 1 {
                list = list.child(divider(p));
            }
            let mut group = section().child(header);
            for (j, h) in g.hooks.iter().enumerate() {
                let key = format!("route-{i}-{j}");
                let mut line = row().pl(px(6.)).gap_2().child(
                    label(format!("{:02}", h.index + 1), 12., p.muted)
                        .w(px(24.))
                        .flex_none(),
                );
                if !h.event.global() {
                    line = line.child(avatar(d.face(&h.role), 22.));
                }
                line = line.child(
                    label(route(d, h, target(d, h)), CAPTION, p.ink)
                        .flex_1()
                        .min_w_0(),
                );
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
                    button(key, "预览匹配", p, false),
                    Cmd::Try(h.clone()),
                )));
            }
            list = list.child(group);
        }
        if count == 0 {
            list = list.child(label("没有符合条件的规则。", 13., p.muted));
        }
        col()
            .flex_1()
            .min_h_0()
            .child(
                col()
                    .px(px(PAGE_PAD))
                    .pt(px(SECTION_GAP))
                    .flex_none()
                    .gap_2()
                    .child(label(
                        "按来源和事件自动触发。序号表示同一来源、同一事件内的声明顺序。",
                        13.,
                        p.muted,
                    ))
                    .child(
                        wrap().children(
                            [
                                (Filter::All, "全部"),
                                (Filter::Sync, "等待结果"),
                                (Filter::Async, "后台执行"),
                                (Filter::Global, "工作流事件"),
                                (Filter::Web, "联网角色"),
                            ]
                            .into_iter()
                            .map(|(f, name)| {
                                chip(
                                    cx,
                                    p,
                                    format!("filter-{name}"),
                                    name,
                                    f == filter && scope.is_none(),
                                    Cmd::Filter(f),
                                )
                            }),
                        ),
                    ),
            )
            .child(enter(
                col().flex_1().min_h_0().child(list),
                ("catalog-filter", filter as usize),
                Entrance::Content,
            ))
    }
}
