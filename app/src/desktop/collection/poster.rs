use super::*;
use crate::{
    avatars,
    desktop::board::{cutout, lettering},
};

// The cut between roster and detail is shared by all five library tabs.
pub(super) fn ground(p: Palette) -> Div {
    ink::print(move |w, o, x, y| {
        ink::polygon(
            w,
            o,
            rgb(0xed1028).into(),
            &[(0., 0.), (x, 0.), (x, y), (0., y)],
        );
        ink::screen(w, o, x * 0.48, y, p.panel.alpha(0.63));
        ink::polygon(
            w,
            o,
            p.panel,
            &[
                (x * 0.6, 0.),
                (x, 0.),
                (x, y),
                (x * 0.22, y),
                (x * 0.51, y * 0.55),
                (x * 0.39, y * 0.62),
            ],
        );
        let center = o + point(px(x * 0.79), px(y * 0.36));
        for i in 0..10 {
            ink::star(
                w,
                center,
                x * (0.42 - 0.04 * i as f32),
                -1.13,
                if i % 2 == 0 { ink::PAPER } else { ink::BLACK },
            );
        }
    })
}

// Roles keep the same identity here, in a chat team and in the editor.
// A reusable workflow Hook can have several owners or none.
fn subject<'a>(s: &'a Shelf, tab: Tab, id: &'a str) -> Option<&'a str> {
    match tab {
        Tab::Roles => Some(id),
        Tab::Teams => s
            .teams
            .iter()
            .find(|t| t.id == id)?
            .members
            .first()
            .map(String::as_str),
        Tab::Hooks => match &s.hooks.iter().find(|h| h.id == id)?.action {
            HookAction::Composer { role, .. } => s
                .roles
                .iter()
                .find(|r| r.id == *role)
                .map(|r| r.id.as_str()),
            HookAction::Workflow { .. } => {
                let mut owners = s.roles.iter().filter(|r| r.hooks.iter().any(|h| h == id));
                let first = owners.next()?;
                owners.next().is_none().then_some(first.id.as_str())
            }
        },
        Tab::Tools | Tab::Workflows => None,
    }
}

pub(super) fn face(s: &Shelf, tab: Tab, id: &str) -> Option<usize> {
    subject(s, tab, id).map(|id| crate::library::Library::fallback_face("library", id))
}

fn word(tab: Tab) -> &'static str {
    match tab {
        Tab::Roles => "CAST",
        Tab::Teams => "TEAM",
        Tab::Tools => "KIT",
        Tab::Hooks => "HOOK",
        Tab::Workflows => "FLOW",
    }
}

// Keep the silhouette and the pass inside the measured art area. Label and
// action heights are independent of this crop, including at large text sizes.
fn portrait(tab: Tab, face: Option<usize>, p: Palette) -> Div {
    div()
        .relative()
        .min_h_0()
        .overflow_hidden()
        .child(ink::print(move |w, o, x, y| {
            if tab != Tab::Workflows {
                let center = o + point(px(x * 0.61), px(y * 0.22));
                for i in 0..8 {
                    ink::star(
                        w,
                        center,
                        x * (0.74 - i as f32 * 0.08),
                        -1.3,
                        if i % 2 == 0 { ink::PAPER } else { ink::BLACK },
                    );
                }
            }
            ink::polygon(
                w,
                o,
                p.panel,
                &[
                    (x * 0.04, y * 0.18),
                    (x, y * 0.03),
                    (x * 0.92, y * 0.84),
                    (0., y * 0.95),
                ],
            );
            ink::screen(w, o + point(px(x), px(0.)), -x * 0.62, y, p.ink.alpha(0.34));
            ink::polygon(
                w,
                o,
                p.accent_fill,
                &[
                    (0., y * 0.7),
                    (x * 0.81, y * 0.52),
                    (x * 0.59, y * 0.67),
                    (x, y * 0.63),
                    (0., y * 0.92),
                ],
            );
            ink::star(
                w,
                o + point(px(x * 0.14), px(y * 0.26)),
                x.min(y) * 0.23,
                -1.28,
                0x04f7d8,
            );
        }))
        .child(gpui::container_query(move |bounds, _, _| {
            let x = f32::from(bounds.width);
            let y = f32::from(bounds.height);
            let tall = y > x;
            let side = (y * 1.47).min(x * if tall { 1.72 } else { 0.9 });
            let left = if tall {
                (x - side) * 0.5
            } else {
                x - side * 0.89
            };
            let top = if tall {
                (y - side * 0.88).max(y * 0.15)
            } else {
                -side * 0.045
            };
            let mut field = div().relative().size_full();
            if let Some(art) = face.and_then(|i| cutout(i, side, left, top)) {
                field = field.child(art);
            } else {
                let size = (x * if tall { 0.52 } else { 0.23 })
                    .min(y * 0.57)
                    .clamp(16., 132.);
                let badge = row()
                    .flex_none()
                    .size(px(size))
                    .justify_center()
                    .bg(p.ink)
                    .p(px(5.))
                    .shadow(vec![BoxShadow::new(px(6.), px(6.), p.panel)])
                    .child(match face {
                        Some(i) => avatar(i, size - 10.),
                        None => glyph(
                            match tab {
                                Tab::Roles => "user-round",
                                Tab::Teams => "users-round",
                                Tab::Hooks => "zap",
                                Tab::Tools => "wrench",
                                Tab::Workflows => "workflow",
                            },
                            size * 0.62,
                            p.panel,
                        ),
                    });
                field = field.child(
                    div()
                        .absolute()
                        .right(px(x * if tall { 0.24 } else { 0.12 }))
                        .top(px(if tall { y * 0.48 } else { (y - size) * 0.47 }))
                        .child(badge),
                );
            }
            let size = (x * if tall { 0.253 } else { 0.167 }).min(y * 0.46);
            field.child(
                div()
                    .absolute()
                    .left(px(x * 0.055))
                    .top(px(y * if tall { 0.04 } else { 0.26 }))
                    .when(tall, |s| s.px_4().pb_1().child(ink::ticket(p.panel, p.ink)))
                    .child(lettering(word(tab), size, p.ink).whitespace_nowrap()),
            )
        }))
}

pub(super) fn empty_cover(tab: Tab, compact: bool, p: Palette) -> Div {
    portrait(tab, None, p)
        .w_full()
        .h(px(if compact { 150. } else { 210. }))
        .flex_none()
}

pub(super) fn asset_cover(item: &Item<'_>, c: &Collection, height: f32, p: Palette) -> AnyElement {
    let face = face(&c.shelf, c.tab, item.id);
    let caption = match c.tab {
        Tab::Roles => {
            let r = c.shelf.roles.iter().find(|r| r.id == item.id).unwrap();
            format!("能力 {:02}    Hook {:02}", r.tools.len(), r.hooks.len())
        }
        Tab::Teams => format!(
            "成员 {:02}    入口 · {}",
            item.members.len(),
            role_names(&c.shelf, &item.members[..item.members.len().min(1)])
        ),
        _ => item.summary.clone(),
    };
    let banner = portrait(c.tab, face, p).h(px(height)).flex_none();
    let meta = row()
        .absolute()
        .left_2()
        .right_2()
        .bottom_1()
        .gap_1()
        .when(c.tab == Tab::Teams, |s| {
            s.children(
                item.members
                    .iter()
                    .take(4)
                    .map(|id| library_avatar(id, 32.)),
            )
        })
        .child(div().flex_1())
        .child(
            row()
                .relative()
                .min_w_0()
                .px_3()
                .py_1()
                .child(ink::ticket(p.ok, p.panel))
                .child(
                    label(caption, CAPTION, p.panel)
                        .font_weight(FontWeight::BLACK)
                        .min_w_0()
                        .truncate(),
                ),
        );
    banner
        .child(motion::PortraitCut(
            SharedString::from(format!("library-cover-{}", item.id)).into(),
        ))
        .child(meta)
        .into_any_element()
}

impl Desktop {
    pub(super) fn workflow_cover(&self, p: Palette) -> Div {
        let library = &self.model.library;
        let flow = library.workflow.as_ref();
        let entry = flow.map(|f| library.face(&f.entry));
        // With no loaded copy, this is the illustration for the generator.
        let mut art = portrait(Tab::Workflows, Some(entry.unwrap_or(avatars::KURISU)), p).flex_1();
        if let Some(flow) = flow {
            let mut members = row()
                .absolute()
                .bottom_1()
                .left_2()
                .right_2()
                .gap_1()
                .child(
                    row()
                        .relative()
                        .min_w_0()
                        .px_3()
                        .py_1()
                        .child(ink::ticket(p.ok, p.panel))
                        .child(
                            label(format!("当前模板 · {}", flow.name), BODY, p.panel)
                                .font_weight(FontWeight::BLACK)
                                .min_w_0()
                                .truncate(),
                        ),
                );
            for role in flow.roles.iter().take(5) {
                members = members.child(avatar(library.face(&role.id), 34.));
            }
            art = art.child(members);
        }
        art
    }
}

impl Collection {
    fn draft_summary(&self) -> (&'static str, String, String) {
        let id = self.selected.as_deref().unwrap();
        let shelf = &self.working;
        match self.tab {
            Tab::Roles => {
                let role = shelf.roles.iter().find(|r| r.id == id).unwrap();
                let teams = shelf
                    .teams
                    .iter()
                    .filter(|t| t.members.contains(&role.id))
                    .count();
                let tools = role
                    .tools
                    .iter()
                    .filter_map(|key| shelf.tools.iter().find(|t| t.id == *key))
                    .map(|t| t.tool.as_str())
                    .collect::<Vec<_>>();
                (
                    "角色档案",
                    format!("加入 {teams} 个团队"),
                    if tools.is_empty() {
                        "未选择工具".into()
                    } else {
                        tools.join(" / ")
                    },
                )
            }
            Tab::Tools => {
                let tool = shelf.tools.iter().find(|t| t.id == id).unwrap();
                let action = if tool.tool.is_empty() {
                    "尚未选择".into()
                } else {
                    tool.tool.clone()
                };
                (
                    "实际工具",
                    action,
                    if tool.guidance.trim().is_empty() {
                        "未填写使用指引"
                    } else {
                        "已填写使用指引"
                    }
                    .into(),
                )
            }
            Tab::Teams => {
                let team = shelf.teams.iter().find(|t| t.id == id).unwrap();
                let lead = team
                    .members
                    .first()
                    .map(|key| format!("入口 · {}", role_names(shelf, std::slice::from_ref(key))))
                    .unwrap_or_else(|| "尚未选择入口".into());
                ("团队名单", format!("{} 位成员", team.members.len()), lead)
            }
            Tab::Hooks => match &shelf.hooks.iter().find(|h| h.id == id).unwrap().action {
                HookAction::Workflow { event, rule } => {
                    let mode = if rule["async"].as_bool() == Some(true) {
                        "异步通知"
                    } else {
                        "同步执行"
                    };
                    ("工作流触发", event.clone(), mode.into())
                }
                HookAction::Composer {
                    role,
                    enabled,
                    shortcut,
                    ..
                } => {
                    let binding = if role.is_empty() {
                        "未绑定角色".into()
                    } else {
                        role_names(shelf, std::slice::from_ref(role))
                    };
                    let mode = if !enabled {
                        "已停用".into()
                    } else if shortcut.is_empty() {
                        "已启用".into()
                    } else {
                        format!("⌥⌘{}", shortcut.to_ascii_uppercase())
                    };
                    ("输入框动作", binding, mode)
                }
            },
            Tab::Workflows => unreachable!(),
        }
    }

    pub(super) fn editor_sheet(&self, content: Div, width: f32, p: Palette) -> Div {
        // Leave enough room for the pinned section links and save controls with projects open.
        let rail = (width * 0.26).min(width - 580.).min(340.);
        if rail < 174. {
            return content.size_full();
        }
        let (kind, headline, detail) = self.draft_summary();
        let face = face(&self.working, self.tab, self.selected.as_deref().unwrap());
        let art = portrait(self.tab, face, p)
            .flex_1()
            .bg(p.accent_fill)
            .when_some(face, |a, id| {
                a.child(motion::PortraitCut(("editor-cast", id).into()))
            });
        let caption = col()
            .flex_none()
            .gap_1()
            .px_3()
            .pb_4()
            .child(row().child(ink::chapter(kind, p)))
            .child(
                label(headline, 20., p.ink)
                    .font_weight(FontWeight::BLACK)
                    .truncate(),
            )
            .child(label(detail, BODY, p.ok).truncate());
        row()
            .size_full()
            .items_stretch()
            .child(
                col()
                    .w(px(rail))
                    .flex_none()
                    .bg(p.panel)
                    .child(art)
                    .child(caption),
            )
            .child(content.flex_1().min_w_0().min_h_0())
    }
}
