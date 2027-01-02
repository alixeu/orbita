use super::*;
use crate::desktop::collection::{AssetLabel, asset_label};
use serde_json::Value;
use std::collections::BTreeSet;

fn welcome_faces() -> [usize; 5] {
    const IDS: [&str; 5] = [
        "portrait-0",
        "portrait-1",
        "portrait-2",
        "portrait-3",
        "portrait-4",
    ];
    let mut used = BTreeSet::new();
    std::array::from_fn(|index| {
        let start = crate::library::Library::fallback_face("orbita-welcome", IDS[index]);
        (0..crate::avatars::COUNT)
            .map(|offset| (start + offset) % crate::avatars::COUNT)
            .find(|face| used.insert(*face))
            .expect("avatar sheet has room for five welcome portraits")
    })
}

fn welcome_orbit(p: Palette) -> Div {
    const PORTRAITS: [(f32, f32, f32); 5] = [
        (28., 27., 27.),
        (69., 41., 32.),
        (110., 23., 40.),
        (151., 40., 32.),
        (192., 22., 27.),
    ];
    const NODES: [(f32, f32, f32); 5] = [
        (2., 36., 4.),
        (68., 8., 3.),
        (110., 56., 3.),
        (151., 9., 3.),
        (218., 31., 4.),
    ];
    let lines = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |x, y| bounds.origin + point(px(x), px(y));
            let mut main = PathBuilder::stroke(px(1.1));
            main.move_to(at(2., 36.));
            main.cubic_bezier_to(at(15., 29.), at(19., 27.), at(28., 27.));
            main.cubic_bezier_to(at(45., 27.), at(53., 41.), at(69., 41.));
            main.cubic_bezier_to(at(85., 41.), at(94., 23.), at(110., 23.));
            main.cubic_bezier_to(at(126., 23.), at(135., 40.), at(151., 40.));
            main.cubic_bezier_to(at(168., 40.), at(179., 22.), at(192., 22.));
            main.line_to(at(218., 31.));
            if let Ok(path) = main.build() {
                window.paint_path(path, p.accent.opacity(0.38));
            }

            let mut upper = PathBuilder::stroke(px(0.9)).dash_array(&[px(2.), px(3.)]);
            upper.move_to(at(28., 27.));
            upper.cubic_bezier_to(at(42., 7.), at(55., 7.), at(69., 8.));
            upper.cubic_bezier_to(at(82., 9.), at(95., 23.), at(110., 23.));
            upper.cubic_bezier_to(at(126., 23.), at(137., 8.), at(151., 9.));
            upper.cubic_bezier_to(at(166., 10.), at(179., 22.), at(192., 22.));
            if let Ok(path) = upper.build() {
                window.paint_path(path, p.accent.opacity(0.16));
            }

            let mut lower = PathBuilder::stroke(px(0.9)).dash_array(&[px(2.), px(3.)]);
            lower.move_to(at(69., 41.));
            lower.cubic_bezier_to(at(82., 49.), at(96., 56.), at(110., 56.));
            lower.cubic_bezier_to(at(125., 56.), at(139., 44.), at(151., 40.));
            if let Ok(path) = lower.build() {
                window.paint_path(path, p.accent.opacity(0.16));
            }
        },
    );
    let mut orbit = div()
        .relative()
        .w(px(220.))
        .h(px(62.))
        .flex_none()
        .child(lines.size_full());
    for (x, y, size) in NODES {
        let diameter = size;
        orbit = orbit.child(
            div()
                .absolute()
                .left(px(x - diameter / 2.))
                .top(px(y - diameter / 2.))
                .size(px(diameter))
                .rounded_full()
                .bg(p.accent.opacity(0.32)),
        );
    }
    for (face, (x, y, size)) in welcome_faces().into_iter().zip(PORTRAITS) {
        orbit = orbit.child(
            div()
                .absolute()
                .left(px(x - (size + 6.) / 2.))
                .top(px(y - (size + 6.) / 2.))
                .rounded_full()
                .border_1()
                .border_color(p.line)
                .p(px(2.))
                .child(avatar(face, size)),
        );
    }
    orbit
}

pub(super) fn member_portrait(face: usize, side: f32) -> Div {
    let portrait = div().flex_none().size(px(side));
    match crate::avatars::cast_bust(face) {
        Some(bust) => portrait.child(img(bust).size_full()),
        None => portrait.child(avatar(face, side)),
    }
}

// Keep text horizontal while the paper shears away at its trailing edge.
pub(super) fn cut_panel(fill: Hsla, shadow: Hsla, blade: f32) -> Div {
    div().absolute().inset_0().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                for (offset, color) in [(5., shadow), (0., fill)] {
                    let mut path = PathBuilder::fill();
                    let at = |x, y| bounds.origin + point(px(x + offset), px(y + offset));
                    path.move_to(at(0., 6.));
                    for (x, y) in [
                        (w - 6., 0.),
                        (w - blade, h * 0.54),
                        (w - blade * 0.35, h * 0.46),
                        (w - blade, h - 7.),
                        (0., h - 5.),
                    ] {
                        path.line_to(at(x, y));
                    }
                    path.close();
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                }
            },
        )
        .size_full(),
    )
}

struct Pass {
    face: usize,
    name: String,
    number: usize,
    checked: bool,
    detail: String,
}

pub(super) fn type_mark(text: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .font_family("Avenir Next Condensed")
        .italic()
        .font_weight(FontWeight::BLACK)
        .text_size(px(size))
        .line_height(px(size))
        .text_color(color)
        .child(text.into())
}

pub(super) fn blades(p: Palette) -> Div {
    ink::print(move |w, o, x, y| {
        ink::polygon(w, o, p.ink, &[(0., 0.), (x, 0.), (x, y), (0., y)]);
        for i in 0..7 {
            let t = i as f32 / 7.;
            ink::polygon(
                w,
                o,
                p.panel,
                &[
                    (0., y * (t + 0.22)),
                    (x * 0.64, y * t),
                    (x * 0.53, y * (t + 0.09)),
                    (x, y * (t - 0.12)),
                    (x, y * (t - 0.04)),
                    (x * 0.41, y * (t + 0.21)),
                    (x * 0.51, y * (t + 0.11)),
                    (0., y * (t + 0.3)),
                ],
            );
        }
        ink::polygon(
            w,
            o,
            p.accent_fill,
            &[
                (0., 0.),
                (x * 0.87, 0.),
                (x * 0.19, y * 0.4),
                (x * 0.43, y * 0.34),
                (0., y),
            ],
        );
        ink::screen(w, o, x * 0.86, y * 0.42, p.panel);
    })
}

fn lineup(passes: &[Pass], width: f32, height: f32, p: Palette) -> Div {
    let checked = passes.iter().filter(|r| r.checked).count();
    let visible = passes.iter().filter(|r| checked == 0 || r.checked);
    let hero = visible
        .clone()
        .find(|r| crate::avatars::CAST.contains(&r.face));
    let count = if checked == 0 { passes.len() } else { checked };
    let mut art = col()
        .relative()
        .size_full()
        .overflow_hidden()
        .child(blades(p));
    if let Some(pass) = hero {
        let side = (width * 1.42).min(height * 1.05);
        art = art
            .child(
                member_portrait(pass.face, side)
                    .absolute()
                    .left(px((width - side) / 2.))
                    .bottom(px(-side * 0.06)),
            )
            .child(motion::PortraitCut(("team-cast", pass.face).into()));
    }
    let slots = if hero.is_some() {
        1
    } else {
        ((height - 84.) / 137.).clamp(1., 3.) as usize
    };
    let n = slots.min(count);
    let tile = ((height - 84.) / n as f32 - 36.)
        .min(width * 0.35)
        .clamp(38., 112.);
    let mut prints = col()
        .w_full()
        .px(px(12.))
        .gap_3()
        .when(hero.is_some(), |s| s.absolute().bottom(px(16.)));
    for (i, pass) in hero.into_iter().chain(visible).take(n).enumerate() {
        let offset = (width * 0.05).min(20.);
        prints = prints.child(
            row()
                .relative()
                .min_w_0()
                .gap_2()
                .px(px(14.))
                .py(px(12.))
                .when(i % 2 == 0, |s| s.mr(px(offset)))
                .when(i % 2 == 1, |s| s.ml(px(offset)))
                .child(cut_panel(p.panel, p.ink, 12.))
                .when(hero.is_none(), |s| s.child(avatar(pass.face, tile)))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(type_mark(
                            format!("NO. {:02}", pass.number),
                            (width * 0.11).clamp(20., 49.),
                            p.ok,
                        ))
                        .child(
                            label(pass.name.clone(), (width * 0.056).clamp(16., 26.), p.ink)
                                .font_weight(FontWeight::BLACK)
                                .truncate(),
                        )
                        .child(label(pass.detail.clone(), CAPTION, p.muted).truncate()),
                ),
        );
    }
    art.child(
        row()
            .relative()
            .mt(px(12.))
            .mx(px(10.))
            .h(px(58.))
            .flex_none()
            .px_4()
            .gap_2()
            .child(ink::ticket(p.panel, p.accent_fill))
            .child(type_mark("TEAM", (width * 0.15).clamp(29., 48.), p.ink))
            .child(
                label(if checked == 0 { "可选" } else { "已选" }, BODY, p.ink)
                    .font_weight(FontWeight::BLACK),
            )
            .child(type_mark(format!("{count:02}"), 28., p.ok)),
    )
    .child(col().relative().flex_1().justify_center().child(prints))
}

fn party_stage(body: Stateful<Div>, passes: Vec<Pass>, p: Palette) -> Div {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .child(gpui::container_query(move |size, window, _| {
            let width = f32::from(size.width);
            let height = f32::from(size.height);
            let minimum = 386. + 76. * f32::from(window.rem_size()) / BODY;
            let list = if passes.is_empty() || width < minimum + 222. || height < 240. {
                width
            } else {
                (width * 0.59).max(minimum)
            };
            let space = width - list;
            row()
                .relative()
                .size_full()
                .bg(p.panel)
                .child(
                    col()
                        .relative()
                        .h_full()
                        .w(px(list))
                        .flex_none()
                        .child(body.px(px(17.)).pt_3().pb_4().gap(px(6.))),
                )
                .when(space > 0., |s| {
                    s.child(
                        div()
                            .relative()
                            .w(px(space))
                            .h_full()
                            .child(lineup(&passes, space, height, p)),
                    )
                })
        }))
}

fn member_choice(
    id: String,
    face: usize,
    number: usize,
    checked: bool,
    p: Palette,
) -> Stateful<Div> {
    let option = if p.experimental {
        let ink = if checked { p.panel } else { p.ink };
        menu_option(
            action_row(id)
                .relative()
                .child(ink::print(move |w, o, x, y| {
                    if checked {
                        ink::polygon(
                            w,
                            o,
                            p.accent_fill,
                            &[(14., 6.), (x, 0.), (x - 9., y), (4., y)],
                        );
                        ink::polygon(
                            w,
                            o,
                            p.ink,
                            &[(18., 3.), (x - 5., 0.), (x - 18., y - 6.), (4., y - 3.)],
                        );
                        ink::polygon(
                            w,
                            o,
                            p.ok,
                            &[
                                (0., y * 0.21),
                                (24., y * 0.5),
                                (0., y * 0.79),
                                (6., y * 0.5),
                            ],
                        );
                    } else {
                        ink::polygon(
                            w,
                            o,
                            p.line,
                            &[(14., y - 1.), (x, y - 3.), (x - 10., y), (14., y)],
                        );
                    }
                })),
            p,
        )
        .gap_2()
        .pl(px(23.))
        .pr(px(22.))
        .py(px(9.))
        .child(avatar(face, 46.))
        .child(
            col()
                .items_center()
                .flex_none()
                .child(type_mark(format!("{number:02}"), 23., ink))
                .child(glyph(
                    if checked { "check" } else { "plus" },
                    16.,
                    if checked { p.accent_fill } else { p.ok },
                )),
        )
    } else {
        choice(id, checked, p)
            .child(glyph(
                if checked { "square-check" } else { "square" },
                17.,
                if checked { p.accent } else { p.muted },
            ))
            .child(avatar(face, 28.))
    };
    option.aria_selected(checked)
}

fn member_text(p: Palette, checked: bool) -> (Hsla, Hsla) {
    if p.experimental && checked {
        (p.panel, rgb(0x484147).into())
    } else {
        (p.ink, p.muted)
    }
}

pub(super) fn recipient_access(role: &Value) -> &'static str {
    match role["access"].as_str() {
        Some("shell") => "可写 · Shell",
        Some("write") => "可写",
        Some("read_only") => "只读",
        Some("reply") => "仅回复",
        _ => "权限未知",
    }
}

pub(super) fn member_name(id: &str, name: Option<&str>) -> String {
    match name {
        Some(name) if name != id => format!("{name} · @{id}"),
        _ => format!("@{id}"),
    }
}

fn roster_name(id: &str, name: &str, roles: &[Value]) -> String {
    let peers = roles.iter().filter_map(|role| {
        let other = role["id"].as_str()?;
        let label = role["name"].as_str().unwrap_or(other);
        (other != id && label.trim() == name.trim()).then_some(other)
    });
    asset_label(name, id, peers)
}

impl Desktop {
    pub(in crate::desktop) fn use_roster(
        &mut self,
        name: String,
        members: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(error) = &self.collection.load_error {
            self.error(anyhow::anyhow!("无法读取协作库。{error}"), window, cx);
            return;
        }
        if self.model.library.project().is_none() {
            let id = self
                .collection
                .shelf
                .teams
                .iter()
                .find(|team| team.name == name && team.members == members)
                .map(|t| t.id.clone());
            self.dispatch(chat(ChatAction::PickRoster(id, members)), window, cx);
            return;
        }
        match self.collection.shelf.chat_snapshot(&name, &members) {
            Ok(snapshot) => {
                self.dispatch(chat(ChatAction::LibraryTeam(snapshot, members)), window, cx)
            }
            Err(error) => self.error(error, window, cx),
        }
    }

    pub(super) fn saved_team(&self) -> Option<(&str, &[Value])> {
        let team = self.model.talk.as_ref()?.team.as_ref()?;
        Some((team["name"].as_str()?, team["roles"].as_array()?))
    }

    pub(super) fn chat_identity(&self, compact: bool, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let mut identity = row()
            .flex_none()
            .justify_center()
            .gap_2()
            .when(p.experimental, |s| s.w_full().min_w_0());
        let saved = self.model.talk.as_ref().and_then(|chat| {
            let team = chat.team.as_ref()?;
            Some((&chat.id, team, team["roles"].as_array()?))
        });
        let Some((thread, team, roles)) = saved else {
            let library = &self.model.library;
            let (Some(key), Some(flow)) = (library.active(), library.workflow.as_ref()) else {
                return identity.child(if p.experimental {
                    ink::headline(compact)
                } else {
                    welcome_orbit(p)
                });
            };
            // This is a shortcut to the picker. No template roles are available
            // for delegation until the operator applies a roster.
            let title = format!("从「{}」选择团队成员", flow.name);
            let mut preview = menu_option(action_row("starter-team"), p)
                .w_auto()
                .max_w_full()
                .py_1()
                .gap_2()
                .aria_label(title.clone());
            for role in flow.roles.iter().take(5) {
                preview = preview.child(avatar(
                    library.face(&role.id),
                    if p.experimental { 20. } else { 34. },
                ));
            }
            preview = preview
                .child(label(title, BODY, p.ink).min_w_0().truncate())
                .child(glyph("chevron-right", 14., p.muted));
            let idle = self.model.busy().is_none();
            let preview = if idle {
                preview.on_click(Desktop::on_click(
                    cx,
                    chat(ChatAction::TeamTemplate(key.to_owned())),
                ))
            } else {
                preview.tab_stop(false).cursor_default().opacity(0.5)
            };
            let preview = preview
                .when(p.experimental, |s| s.py_0().h(px(34.)).px_4().gap_1())
                .a11y_disabled(!idle);
            if p.experimental {
                return col()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .flex_none()
                    .child(ink::headline(compact).h(px(if compact { 110. } else { 168. })))
                    .child(
                        row()
                            .relative()
                            .max_w_full()
                            .child(ink::ticket(p.panel, p.accent_fill))
                            .child(preview),
                    );
            }
            return identity.max_w_full().child(preview);
        };
        for (index, role) in roles.iter().take(5).enumerate() {
            let Some(id) = role["id"].as_str() else {
                continue;
            };
            let title = member_name(id, role["name"].as_str());
            let face = self.model.library.team_face(thread, team, id);
            if p.experimental {
                let solo = roles.len() == 1;
                let side = if compact { 98. } else { 148. };
                let name = roster_name(id, role["name"].as_str().unwrap_or(id), roles);
                let addressed = self.model.recipients_current()
                    && self
                        .model
                        .conversation
                        .recipients
                        .ids
                        .iter()
                        .any(|r| r == id);
                let art = crate::avatars::CAST.contains(&face);
                identity = identity.child(
                    col()
                        .id(format!("chat-face-{id}"))
                        .relative()
                        .items_center()
                        .min_w_0()
                        .w(px(if solo { 362. } else { 190. }))
                        .child(
                            row()
                                .relative()
                                .justify_center()
                                .overflow_hidden()
                                .w_full()
                                .h(px(side))
                                .flex_none()
                                .child(blades(p))
                                .child(member_portrait(
                                    face,
                                    if art { side } else { (side * 0.78).min(108.) },
                                ))
                                .child(
                                    row()
                                        .absolute()
                                        .left_0()
                                        .bottom_0()
                                        .px_2()
                                        .py_1()
                                        .child(ink::ticket(p.panel, p.accent_fill))
                                        .child(type_mark(format!("{:02}", index + 1), 21., p.ok)),
                                ),
                        )
                        .child(
                            row()
                                .relative()
                                .w_full()
                                .px_2()
                                .h(px(if compact { 34. } else { 42. }))
                                .justify_center()
                                .child(ink::ticket(
                                    if addressed { p.ok } else { p.ink },
                                    p.accent_fill,
                                ))
                                .child(
                                    label(name, if solo { 18. } else { BODY }, p.panel)
                                        .font_weight(FontWeight::BLACK)
                                        .min_w_0()
                                        .truncate(),
                                ),
                        )
                        .tooltip(move |w, c| Tooltip::new(title.clone()).build(w, c)),
                );
                continue;
            }
            identity = identity.child(
                div()
                    .id(format!("chat-face-{id}"))
                    .rounded_full()
                    .border_1()
                    .border_color(p.line)
                    .p(px(2.))
                    .child(avatar(face, 40.))
                    .tooltip(move |w, c| Tooltip::new(title.clone()).build(w, c)),
            );
        }
        if roles.len() > 5 {
            identity = identity.child(section(format!("+{}", roles.len() - 5), p));
        }
        identity
    }

    pub(super) fn recipient_model(&self, role: &Value) -> String {
        let model = match role["model"].as_str() {
            Some(alias) if !alias.contains('/') => format!("旧名单别名 {alias}，请重新应用团队"),
            Some(selector) => format!("角色已指定 {selector}"),
            None => format!("跟随会话 {}", self.chat_model_selector()),
        };
        let thinking = match (
            role["thinking"].as_str(),
            self.model.conversation.thinking.as_deref(),
        ) {
            (Some(level), _) => format!("角色指定 {level}"),
            (None, Some(level)) => format!("跟随会话 {level}"),
            (None, None) => "默认".to_owned(),
        };
        format!("{model} · 思考强度 {thinking}")
    }

    pub(super) fn recipient_picker(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let selected = &self.model.conversation.recipients.ids;
        let stale = !self.model.recipients_current();
        let roles = self.saved_team().map_or(&[][..], |(_, roles)| roles);
        let mut options = row()
            .id("chat-recipients")
            .w_full()
            .gap_1()
            .flex_wrap()
            .max_h(px(76.))
            .overflow_y_scroll()
            .child(
                self.work_button(
                    "coordinate",
                    "助手协调",
                    false,
                    chat(ChatAction::Address(None)),
                    cx,
                )
                .aria_label("取消点名，由助手协调")
                .aria_selected(selected.is_empty())
                .when(selected.is_empty(), |b| b.bg(p.soft).text_color(p.accent))
                .when(
                    p.experimental && selected.is_empty() && self.model.busy().is_none(),
                    |b| b.bg(p.ok).text_color(p.panel).active(move |s| s.bg(p.ink)),
                ),
            );
        for role in roles {
            let Some(id) = role["id"].as_str() else {
                continue;
            };
            let name = role["name"].as_str().unwrap_or(id);
            let access = recipient_access(role);
            let title = format!(
                "{} · {access} · {}",
                member_name(id, Some(name)),
                self.recipient_model(role)
            );
            let checked = !stale && selected.iter().any(|r| r == id);
            let limit = if p.experimental && roles.len() == 1 {
                28
            } else {
                16
            };
            let short = crate::desktop::live::caption(name.trim(), limit);
            let peers = roles.iter().filter_map(|role| {
                let other = role["id"].as_str()?;
                let label = role["name"].as_str().unwrap_or(other);
                (other != id && crate::desktop::live::caption(label.trim(), limit) == short)
                    .then_some(other)
            });
            let short = asset_label(&short, id, peers);
            options = options.child(
                self.work_button(
                    format!("recipient-{id}"),
                    if checked {
                        format!("@{short} · {access}")
                    } else {
                        format!("@{short}")
                    },
                    false,
                    chat(ChatAction::Address(Some(id.to_owned()))),
                    cx,
                )
                .aria_selected(checked)
                .aria_label(format!("点名 {title}"))
                .tooltip(move |w, c| Tooltip::new(title.clone()).build(w, c))
                .when(checked, |b| {
                    b.bg(p.soft)
                        .text_color(p.accent)
                        .child(glyph(
                            "check",
                            13.,
                            if p.experimental && self.model.busy().is_none() {
                                p.panel
                            } else {
                                p.accent
                            },
                        ))
                        .when(p.experimental && self.model.busy().is_none(), |s| {
                            s.bg(p.ok).text_color(p.panel).active(move |s| s.bg(p.ink))
                        })
                }),
            );
        }
        let hint = if stale {
            "原团队或角色已更改，请重新点名或选择助手协调。".to_owned()
        } else if selected.is_empty() {
            "助手按需委派。点名后只发给选中成员。".to_owned()
        } else {
            let scope = match selected.len() {
                1 => {
                    let name = roles
                        .iter()
                        .find(|r| r["id"] == selected[0])
                        .and_then(|r| r["name"].as_str())
                        .unwrap_or(&selected[0]);
                    format!("仅发给 {}", roster_name(&selected[0], name, roles))
                }
                n => format!("仅发给选中的 {n} 人，分别回答"),
            };
            format!("{scope} · 不附带聊天历史，可加载项目上下文。")
        };
        let mut picker = col()
            .gap_1()
            .min_w_0()
            .when_some(self.saved_team(), |v, (name, roles)| {
                v.child(
                    self.chat_shortcut(
                        "change-chat-team",
                        format!("{name} · {} 人", roles.len()),
                        chat(ChatAction::Team),
                        cx,
                    )
                    .child(glyph("users-round", 14., p.accent)),
                )
            })
            .child(options);
        let mut line = row().gap_1().child(
            label(hint, CAPTION, if stale { p.warn } else { p.muted })
                .min_w_0()
                .flex_1(),
        );
        if !stale
            && !selected.is_empty()
            && let Some(thread) = &self.model.talk
        {
            let (open, toggle) =
                self.disclosure(&thread.id, Disclosure::RecipientModels, "成员模型", cx);
            line = line.child(toggle.w(rems(100. / BODY)).flex_none());
            if open {
                let mut details = col()
                    .id("recipient-models")
                    .gap_1()
                    .min_w_0()
                    .max_h(px(94.))
                    .overflow_y_scroll()
                    .child(
                        label(
                            "应用名单时解析并固定角色模型，未指定的成员跟随会话。",
                            CAPTION,
                            p.muted,
                        )
                        .flex_none(),
                    );
                for id in selected {
                    if let Some(role) = roles.iter().find(|r| r["id"] == id.as_str()) {
                        let name = roster_name(id, role["name"].as_str().unwrap_or(id), roles);
                        details = details.child(
                            label(
                                format!("{name} · {}", self.recipient_model(role)),
                                CAPTION,
                                p.ink,
                            )
                            .flex_none(),
                        );
                    }
                }
                picker = picker.child(details);
            }
        }
        picker.child(line)
    }

    pub(super) fn chat_team(
        &self,
        snapshot: Option<&(String, Value)>,
        selected: &BTreeSet<String>,
        roster: Option<&(String, Vec<String>)>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let saved = self.saved_team();
        let shelf = &self.collection.shelf;
        let preset = roster.and_then(|(id, members)| {
            shelf.teams.iter().find(|team| {
                team.id == *id
                    && team.members == *members
                    && members.len() == selected.len()
                    && members.iter().all(|member| selected.contains(member))
            })
        });
        let changed = roster.is_some() && preset.is_none();
        let idle = self.model.busy().is_none();
        let mut passes = Vec::new();
        let mut body = scroll(if snapshot.is_some() {
            "chat-team-members"
        } else {
            "chat-team-picker"
        })
        .gap_2()
        .pt_1();
        if self.model.library.project().is_none() {
            body = body.child(self.project_picker(cx));
        }
        if let Some((name, roles)) = saved {
            let names = roles
                .iter()
                .filter_map(|role| {
                    let id = role["id"].as_str()?;
                    Some(roster_name(id, role["name"].as_str().unwrap_or(id), roles))
                })
                .collect::<Vec<_>>();
            body = body
                .child(
                    row()
                        .gap_2()
                        .flex_none()
                        .child(glyph("users-round", 16., p.accent))
                        .child(section(format!("当前团队 · {name}"), p).flex_1().min_w_0())
                        .child(label(format!("{} 人", roles.len()), CAPTION, p.muted).flex_none())
                        .child(self.work_link(
                            "refresh-chat-team",
                            "刷新会话",
                            chat(ChatAction::RefreshTeam),
                            cx,
                        )),
                )
                .child(label(names.join("、"), BODY, p.ink).flex_none());
        } else {
            body = body.child(
                row()
                    .gap_2()
                    .flex_none()
                    .child(glyph("bot", 16., p.accent))
                    .child(section("当前仅使用通用助手", p)),
            );
        }
        body = body
            .child(label("应用名单不会发送消息。替换或清空只影响新派单，已有助手保留原角色。", CAPTION, p.muted).flex_none())
            .child(row().items_start().gap_2().flex_none().child(glyph("shield-check", 15., p.muted))
                .child(label("协作库成员沿用角色模型和工具设置。模板成员使用会话模型。「仅回复」模板禁用可选工具，其他模板遵循显式工具限制，未设置则沿用普通工具。工具可访问本机文件。组队不会启动工作流或继承审批。", CAPTION, p.muted).flex_1().min_w_0()))
            .child(separator(p));
        if let Some((key, snapshot)) = snapshot {
            let definition = &snapshot["definition"];
            let name = definition["name"].as_str().unwrap();
            body = body
                .child(
                    row()
                        .flex_none()
                        .gap_2()
                        .child(if p.experimental {
                            row().flex_1().min_w_0().child(work_ticket(
                                format!("待应用 · {name}"),
                                16.,
                                p.ink,
                                p,
                            ))
                        } else {
                            section(format!("待应用 · {name}"), p).flex_1().min_w_0()
                        })
                        .child(self.work_link(
                            "team-change",
                            "更换模板",
                            chat(ChatAction::Team),
                            cx,
                        )),
                )
                .child(
                    label(
                        "默认全选。点击角色切换选择，应用前请核对指令。",
                        CAPTION,
                        p.muted,
                    )
                    .flex_none(),
                );
            let roles = definition["roles"].as_object().unwrap();
            for (index, (id, role)) in roles.iter().enumerate() {
                let checked = selected.contains(id);
                let face = self.model.library.copy_face(key, id);
                let open = self.work.team_prompt.as_ref() == Some(id);
                let name_label = role["name"].as_str().unwrap_or(id);
                let peers = roles.iter().filter_map(|(key, other)| {
                    let label = other["name"].as_str().unwrap_or(key);
                    (key != id && label.trim() == name_label.trim()).then_some(key.as_str())
                });
                let title = asset_label(name_label, id, peers);
                let tools = if definition["outcome"] == "reply" {
                    Some("仅回复 · 不使用可选工具".to_owned())
                } else {
                    role["tools"]
                        .as_object()
                        .map(|tools| format!("{} 项可选工具", tools.len()))
                };
                if p.experimental {
                    passes.push(Pass {
                        detail: tools.clone().unwrap_or_else(|| "会话模型".to_owned()),
                        face,
                        name: title.clone(),
                        number: index + 1,
                        checked,
                    });
                }
                let (ink, detail) = member_text(p, checked);
                let mut summary = col().min_w_0().flex_1().gap_1().child(
                    label(title, if p.experimental { 18. } else { BODY }, ink).font_weight(
                        if p.experimental {
                            FontWeight::BLACK
                        } else {
                            FontWeight::MEDIUM
                        },
                    ),
                );
                if let Some(description) = role["description"].as_str() {
                    summary = summary.child(label(description.to_owned(), CAPTION, detail));
                }
                if let Some(tools) = tools {
                    summary = summary.child(
                        label(tools, CAPTION, detail)
                            .when(p.experimental && !checked, |s| s.text_color(p.ok)),
                    );
                }
                let member =
                    member_choice(format!("team-member-{id}"), face, index + 1, checked, p)
                        .flex_1()
                        .w_auto()
                        .child(summary);
                let member = if idle {
                    member.on_click(Desktop::on_click(
                        cx,
                        chat(ChatAction::ToggleMember(id.clone())),
                    ))
                } else {
                    member.tab_stop(false).cursor_default().opacity(0.5)
                };
                let member_id = id.clone();
                let preview = button(
                    format!("team-instructions-{id}"),
                    if open { "收起指令" } else { "查看指令" },
                    p,
                    false,
                )
                .aria_expanded(open)
                .text_size(rems(CAPTION / BODY))
                .bg(transparent_black())
                .text_color(if open { p.accent } else { p.muted })
                .child(glyph(
                    if open {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    13.,
                    p.muted,
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.work.team_prompt = (!open).then(|| member_id.clone());
                    cx.notify();
                }));
                body = body.child(
                    row()
                        .w_full()
                        .flex_none()
                        .gap_2()
                        .child(member.a11y_disabled(!idle))
                        .child(preview),
                );
                if open {
                    body = body.child(enter(
                        transcript_text(role["prompt"].as_str().unwrap().to_owned(), p)
                            .bg(p.well)
                            .rounded(px(FIELD_RADIUS))
                            .p_3(),
                        format!("team-prompt-{id}"),
                        Entrance::Row,
                    ));
                }
            }
        } else {
            body = body.child(if p.experimental {
                row().flex_none().gap_2().child(work_ticket("协作库 · 本次选人", 16., p.ink, p))
                    .child(label(format!("已选 {} 人",selected.len()),BODY,p.ok).font_weight(FontWeight::BLACK))
            } else {section("协作库 · 本次选人", p)})
                .child(label("选团队后可临时增减成员。应用时使用库中当前版本，单人自动点名，多人默认由助手协调。", CAPTION, p.muted).flex_none());
            for team in &shelf.teams {
                let checked = preset.is_some_and(|t| t.id == team.id);
                let name = team.label_in(shelf);
                let title = format!("{name} · {} 人", team.members.len());
                let option = choice(format!("chat-roster-{}", team.id), checked, p)
                    .when(p.experimental, |r| {
                        r.relative()
                            .border_0()
                            .bg(transparent_black())
                            .child(ink::ticket(
                                if checked { p.accent_fill } else { p.card },
                                if checked { p.ink } else { p.line },
                            ))
                            .px_4()
                            .py_2()
                    })
                    .aria_label(format!("选择团队 {title}"))
                    .aria_selected(checked)
                    .child(glyph(
                        "users-round",
                        16.,
                        if p.experimental {
                            if checked { p.ink } else { p.ok }
                        } else {
                            p.accent
                        },
                    ))
                    .child(
                        label(title, BODY, p.ink)
                            .flex_1()
                            .min_w_0()
                            .when(p.experimental, |s| s.font_weight(FontWeight::BLACK)),
                    )
                    .when(!team.description.is_empty(), |r| {
                        r.child(
                            label(
                                team.description.clone(),
                                CAPTION,
                                if p.experimental && checked {
                                    p.ink
                                } else {
                                    p.muted
                                },
                            )
                            .flex_1()
                            .min_w_0(),
                        )
                    });
                body = body.child(
                    option
                        .when(idle, |b| {
                            b.on_click(Desktop::on_click(
                                cx,
                                chat(ChatAction::PickRoster(
                                    Some(team.id.clone()),
                                    team.members.clone(),
                                )),
                            ))
                        })
                        .a11y_disabled(!idle),
                );
            }
            for missing in selected
                .iter()
                .filter(|id| !shelf.roles.iter().any(|role| role.id == **id))
            {
                body = body.child(self.work_button(
                    format!("remove-missing-{missing}"),
                    format!(
                        "移除已离库成员 · {}",
                        crate::desktop::live::compact_id(missing)
                    ),
                    false,
                    chat(ChatAction::ToggleMember(missing.clone())),
                    cx,
                ));
            }
            for (index, role) in shelf.roles.iter().enumerate() {
                let id = &role.id;
                let face = crate::library::Library::fallback_face("library", id);
                let checked = selected.contains(id);
                let title = role.label_in(shelf);
                let model = if role.model.is_empty() {
                    "跟随会话"
                } else {
                    &role.model
                };

                let tools = format!("{model} · {} 项可选工具", role.tools.len());
                if p.experimental {
                    passes.push(Pass {
                        detail: tools.clone(),
                        face,
                        name: title.clone(),
                        number: index + 1,
                        checked,
                    });
                }
                let (ink, detail) = member_text(p, checked);
                let mut summary = col().flex_1().min_w_0().gap_1().child(
                    label(title.clone(), if p.experimental { 18. } else { BODY }, ink)
                        .when(p.experimental, |s| s.font_weight(FontWeight::BLACK)),
                );
                if !role.description.is_empty() {
                    summary = summary.child(label(role.description.clone(), CAPTION, detail));
                }
                summary = summary.child(
                    label(tools, CAPTION, detail)
                        .when(p.experimental && !checked, |s| s.text_color(p.ok)),
                );
                let option =
                    member_choice(format!("library-member-{id}"), face, index + 1, checked, p)
                        .aria_label(format!("选择角色 {title}"))
                        .child(summary);
                body = body.child(
                    option
                        .when(idle, |b| {
                            b.on_click(Desktop::on_click(
                                cx,
                                chat(ChatAction::ToggleMember(id.clone())),
                            ))
                        })
                        .a11y_disabled(!idle),
                );
                if checked {
                    body = body.child(
                        transcript_text(role.prompt.clone(), p)
                            .bg(p.well)
                            .rounded(px(FIELD_RADIUS))
                            .p_3(),
                    );
                }
            }
            if shelf.roles.is_empty() {
                body = body.child(
                    button_enabled("open-role-library", "前往协作库创建角色", p, false, idle)
                        .aria_label("打开协作库角色列表")
                        .when(idle, |b| {
                            b.on_click(cx.listener(|this, _, w, cx| {
                                this.open_collection(crate::desktop::collection::Tab::Roles, w, cx);
                            }))
                        }),
                );
            }
            body = body
                .child(separator(p))
                .child(section("从已保存的模板选择成员", p));
            let templates = self.model.library.choices();
            if templates.is_empty() {
                body = body
                    .child(
                        label(
                            "模板库为空。导入可信模板，或起草并保存工作流后再来选人。",
                            BODY,
                            p.ink,
                        )
                        .flex_none(),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .flex_none()
                            .gap_2()
                            .child(self.work_button(
                                "team-import",
                                "导入模板",
                                false,
                                Action::Import,
                                cx,
                            ))
                            .child(self.work_button(
                                "team-draft",
                                "起草工作流",
                                false,
                                chat(ChatAction::BuildStudio),
                                cx,
                            )),
                    );
            }
            for (key, title) in templates {
                let option = choice(format!("team-template-{key}"), false, p)
                    .when(p.experimental, |r| {
                        r.relative()
                            .px_4()
                            .py_2()
                            .child(ink::ticket(p.card, p.line))
                    })
                    .child(glyph("workflow", 16., p.accent))
                    .child(label(title.to_owned(), BODY, p.ink).min_w_0().flex_1())
                    .child(glyph("chevron-right", 14., p.muted));
                let key = key.to_owned();
                body = body.child(
                    if idle {
                        option.on_click(cx.listener(move |this, _, window, cx| {
                            this.work.team_prompt = None;
                            this.dispatch(chat(ChatAction::TeamTemplate(key.clone())), window, cx);
                        }))
                    } else {
                        option.tab_stop(false).cursor_default().opacity(0.5)
                    }
                    .a11y_disabled(!idle),
                );
            }
        }
        let actions = footer(p)
            .flex_wrap()
            .justify_end()
            .when(saved.is_some(), |bar| {
                bar.child(self.work_button(
                    "team-clear",
                    "清空当前团队",
                    false,
                    chat(ChatAction::ClearTeam),
                    cx,
                ))
            })
            .child(self.work_button("team-cancel", "取消", false, chat(ChatAction::Back), cx))
            .when(snapshot.is_none() && !selected.is_empty(), |bar| {
                let (name, members) = if let Some(team) = preset {
                    (team.name.clone(), team.members.clone())
                } else {
                    let members = shelf
                        .roles
                        .iter()
                        .filter(|r| selected.contains(&r.id))
                        .map(|r| r.id.clone())
                        .collect::<Vec<_>>();
                    let name = shelf
                        .roles
                        .iter()
                        .find(|r| members.len() == 1 && r.id == members[0])
                        .map_or_else(|| "临时团队".to_owned(), |r| r.name.clone());
                    (name, members)
                };
                let valid = !changed
                    && members.len() == selected.len()
                    && self.collection.load_error.is_none();
                let enabled = idle && valid && self.model.library.project().is_some();
                if changed {
                    return bar.child(self.work_button(
                        "confirm-previous-members",
                        "保留勾选，改为临时团队",
                        false,
                        chat(ChatAction::PickRoster(
                            None,
                            selected.iter().cloned().collect(),
                        )),
                        cx,
                    ));
                }
                let preset_id = preset.map(|t| t.id.clone());
                let bar = bar.when(preset.is_none(), |bar| {
                    let members = members.clone();
                    bar.child(
                        button_enabled("save-chat-roster", "另存为团队", p, false, idle && valid)
                            .aria_label("用已选成员新建团队草稿")
                            .when(idle && valid, |b| {
                                b.on_click(cx.listener(move |this, _, w, c| {
                                    this.flush_inputs(c);
                                    if let Err(err) = this.model.sync_chat_draft() {
                                        this.error(err, w, c);
                                        return;
                                    }
                                    this.draft_team(members.clone(), w, c);
                                }))
                            }),
                    )
                });
                bar.child(
                    button_enabled(
                        "apply-library",
                        format!("应用名单 · {} 人", members.len()),
                        p,
                        true,
                        enabled,
                    )
                    .aria_label("应用协作库成员")
                    .when(enabled, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(id) = &preset_id
                                && !this
                                    .collection
                                    .shelf
                                    .teams
                                    .iter()
                                    .any(|t| &t.id == id && t.members == members)
                            {
                                this.error(
                                    anyhow::anyhow!("团队已更改，请重新选择成员。"),
                                    window,
                                    cx,
                                );
                                return;
                            }
                            this.use_roster(name.clone(), members.clone(), window, cx);
                        }))
                    }),
                )
            })
            .when(snapshot.is_some(), |bar| {
                bar.child(
                    self.work_control(
                        "team-apply",
                        format!("应用团队 · {} 人", selected.len()),
                        true,
                        (!selected.is_empty() && self.model.library.project().is_some())
                            .then_some(chat(ChatAction::ApplyTeam)),
                        cx,
                    ),
                )
            });
        col()
            .flex_1()
            .min_h_0()
            .when(p.experimental, |s| s.bg(p.panel))
            .child(if p.experimental {
                party_stage(body, passes, p).into_any_element()
            } else {
                body.into_any_element()
            })
            .when(changed, |page| {
                page.child(
                    label(
                        "团队成员或顺序已更改。请重新选团队，或确认保留原勾选。",
                        CAPTION,
                        p.warn,
                    )
                    .flex_none()
                    .px(px(PAGE_PAD))
                    .py_2(),
                )
            })
            .when_some(
                self.collection
                    .load_error
                    .clone()
                    .filter(|_| snapshot.is_none()),
                |page, error| {
                    page.child(
                        label(format!("无法读取协作库 · {error}"), CAPTION, p.danger)
                            .flex_none()
                            .px(px(PAGE_PAD))
                            .py_2(),
                    )
                },
            )
            .when(
                !changed && self.model.talk.is_none() && !selected.is_empty(),
                |page| {
                    page.child(
                        label("应用团队会保存一个空会话，不会发送消息。", CAPTION, p.muted)
                            .flex_none()
                            .px(px(PAGE_PAD))
                            .py_2(),
                    )
                },
            )
            .child(actions)
    }
}
