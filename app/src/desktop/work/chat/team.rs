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

fn recipient_access(role: &Value) -> &'static str {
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

    pub(super) fn chat_identity(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let mut identity = row().flex_none().justify_center().gap_2();
        let saved = self.model.talk.as_ref().and_then(|chat| {
            let team = chat.team.as_ref()?;
            Some((&chat.id, team, team["roles"].as_array()?))
        });
        let Some((thread, team, roles)) = saved else {
            let library = &self.model.library;
            let (Some(key), Some(flow)) = (library.active(), library.workflow.as_ref()) else {
                return identity.child(welcome_orbit(p));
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
                preview = preview.child(avatar(library.face(&role.id), 34.));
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
            return identity.max_w_full().child(preview.a11y_disabled(!idle));
        };
        for role in roles.iter().take(5) {
            let Some(id) = role["id"].as_str() else {
                continue;
            };
            let title = member_name(id, role["name"].as_str());
            identity = identity.child(
                div()
                    .id(format!("chat-face-{id}"))
                    .rounded_full()
                    .border_1()
                    .border_color(p.line)
                    .p(px(2.))
                    .child(avatar(self.model.library.team_face(thread, team, id), 40.))
                    .tooltip(move |w, c| Tooltip::new(title.clone()).build(w, c)),
            );
        }
        if roles.len() > 5 {
            identity = identity.child(section(format!("+{}", roles.len() - 5), p));
        }
        identity
    }

    fn recipient_model(&self, role: &Value) -> String {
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
                .when(selected.is_empty(), |b| b.bg(p.soft).text_color(p.accent)),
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
            let short = crate::desktop::live::caption(name.trim(), 16);
            let peers = roles.iter().filter_map(|role| {
                let other = role["id"].as_str()?;
                let label = role["name"].as_str().unwrap_or(other);
                (other != id && crate::desktop::live::caption(label.trim(), 16) == short)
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
                        .child(glyph("check", 13., p.accent))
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
                        .child(section(format!("待应用 · {name}"), p).flex_1().min_w_0())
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
            for (id, role) in roles {
                let checked = selected.contains(id);
                let open = self.work.team_prompt.as_ref() == Some(id);
                let name_label = role["name"].as_str().unwrap_or(id);
                let peers = roles.iter().filter_map(|(key, other)| {
                    let label = other["name"].as_str().unwrap_or(key);
                    (key != id && label.trim() == name_label.trim()).then_some(key.as_str())
                });
                let mut summary = col().min_w_0().flex_1().gap_1().child(
                    label(asset_label(name_label, id, peers), BODY, p.ink)
                        .font_weight(FontWeight::MEDIUM),
                );
                if let Some(description) = role["description"].as_str() {
                    summary = summary.child(label(description.to_owned(), CAPTION, p.muted));
                }
                if definition["outcome"] == "reply" {
                    summary = summary.child(label("仅回复 · 不使用可选工具", CAPTION, p.muted));
                } else if let Some(tools) = role["tools"].as_object() {
                    summary = summary.child(label(
                        format!("{} 项可选工具", tools.len()),
                        CAPTION,
                        p.muted,
                    ));
                }
                let member = choice(format!("team-member-{id}"), checked, p)
                    .aria_selected(checked)
                    .flex_1()
                    .w_auto()
                    .child(glyph(
                        if checked { "square-check" } else { "square" },
                        17.,
                        if checked { p.accent } else { p.muted },
                    ))
                    .child(avatar(self.model.library.copy_face(key, id), 28.))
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
            body = body.child(section("协作库 · 本次选人", p))
                .child(label("选团队后可临时增减成员。应用时使用库中当前版本，单人自动点名，多人默认由助手协调。", CAPTION, p.muted).flex_none());
            for team in &shelf.teams {
                let checked = preset.is_some_and(|t| t.id == team.id);
                let name = team.label_in(shelf);
                let title = format!("{name} · {} 人", team.members.len());
                let option = choice(format!("chat-roster-{}", team.id), checked, p)
                    .aria_label(format!("选择团队 {title}"))
                    .aria_selected(checked)
                    .child(glyph("users-round", 16., p.accent))
                    .child(label(title, BODY, p.ink).flex_1().min_w_0())
                    .when(!team.description.is_empty(), |r| {
                        r.child(
                            label(team.description.clone(), CAPTION, p.muted)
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
            for role in &shelf.roles {
                let id = &role.id;
                let checked = selected.contains(id);
                let title = role.label_in(shelf);
                let mut summary =
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(label(title.clone(), BODY, p.ink));
                if !role.description.is_empty() {
                    summary = summary.child(label(role.description.clone(), CAPTION, p.muted));
                }
                let model = if role.model.is_empty() {
                    "跟随会话"
                } else {
                    &role.model
                };
                summary = summary.child(label(
                    format!("{model} · {} 项可选工具", role.tools.len()),
                    CAPTION,
                    p.muted,
                ));
                let option = choice(format!("library-member-{id}"), checked, p)
                    .aria_label(format!("选择角色 {title}"))
                    .aria_selected(checked)
                    .child(glyph(
                        if checked { "square-check" } else { "square" },
                        17.,
                        if checked { p.accent } else { p.muted },
                    ))
                    .child(avatar(
                        crate::library::Library::fallback_face("library", id),
                        28.,
                    ))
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
            .child(body)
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
