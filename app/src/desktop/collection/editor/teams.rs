use super::*;
use crate::desktop::{
    collection::{AssetLabel, library_avatar},
    ui::ink,
};
use orbita::workflow::library::{Role, Team, new_id};

fn team<'a>(s: &'a mut Shelf, id: &str) -> &'a mut Team {
    s.teams.iter_mut().find(|t| t.id == id).unwrap()
}

fn lineup(member: &str, name: &str, index: usize, new: bool, p: ui::Palette) -> Div {
    let first = index == 0;
    let paper = if first { p.ink } else { p.card };
    let text = if first { p.panel } else { p.ink };
    let header = row()
        .relative()
        .flex_none()
        .min_w_0()
        .gap_3()
        .py_2()
        .pl_3()
        .pr_6()
        .child(ink::print(move |w, o, x, y| {
            ink::polygon(
                w,
                o,
                paper,
                &[(2., 3.), (x, 0.), (x - 16., y - 3.), (0., y)],
            );
            ink::polygon(
                w,
                o,
                if first { p.accent_fill } else { p.ink },
                &[(0., 0.), (66., 2.), (48., y), (1., y - 1.)],
            );
            ink::screen(
                w,
                o + point(px(x - 14.), px(2.)),
                -x * 0.2,
                y,
                text.alpha(0.15),
            );
        }))
        .child(
            label(
                format!("{:02}", index + 1),
                25.,
                if first { p.ink } else { p.panel },
            )
            .w(px(42.))
            .italic()
            .font_weight(FontWeight::BLACK)
            .flex_none(),
        )
        .when(!first, |s| s.child(library_avatar(member, 38.)))
        .child(
            col()
                .flex_1()
                .min_w_0()
                .child(label(name.to_owned(), 18., text).font_weight(FontWeight::BLACK))
                .when(new, |s| {
                    s.child(label("新角色 · 随团队存入角色库", CAPTION, text))
                }),
        )
        .when(first, |s| {
            s.child(
                row()
                    .relative()
                    .px_3()
                    .py_1()
                    .flex_none()
                    .child(ink::ticket(p.ok, p.panel))
                    .child(
                        label("工作流初始入口", CAPTION, p.panel).font_weight(FontWeight::BLACK),
                    ),
            )
        });
    col()
        .w_full()
        .min_w_0()
        .flex_none()
        .gap_2()
        .pb_2()
        .border_b_1()
        .border_color(p.line)
        .child(header)
}

impl Desktop {
    pub(super) fn team_fields(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let draft = team(&mut self.collection.working, id).clone();
        let members = if p.experimental {
            col()
                .flex_none()
                .gap_1()
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(ink::chapter("已选成员", p))
                        .child(
                            label(format!("{:02}", draft.members.len()), 22., p.ok)
                                .italic()
                                .font_weight(FontWeight::BLACK),
                        ),
                )
                .child(label(
                    if draft.members.is_empty() {
                        "从角色库选人，或新建角色加入团队。"
                    } else {
                        "保存不会派单。起草工作流时，首位成员作为初始入口，可继续调整。"
                    },
                    CAPTION,
                    p.muted,
                ))
        } else {
            section(format!("已选成员 · {}", draft.members.len()), p).child(label(
                "保存不会派单。起草工作流时，首位成员作为初始入口，可继续调整。",
                CAPTION,
                p.muted,
            ))
        };
        let mut form = col()
            .flex_none()
            .min_w_0()
            .gap_4()
            .child(section("团队分工", p).child(self.asset_text(
                "division",
                &draft.description,
                "什么时候找谁，成员怎样配合",
                true,
                w,
                cx,
                |s, id, v| team(s, id).description = v,
            )))
            .child(members);
        for (index, member) in draft.members.iter().enumerate() {
            let c = &self.collection;
            let role = c
                .working
                .roles
                .iter()
                .find(|r| r.id == *member)
                .unwrap()
                .clone();
            let new = !c
                .original
                .as_ref()
                .unwrap_or(&c.shelf)
                .roles
                .iter()
                .any(|r| r.id == *member);
            let member_label = role.label_in(&c.working);
            let mut block = if p.experimental {
                lineup(member, &member_label, index, new, p)
            } else {
                section(
                    format!(
                        "{} · {}",
                        index + 1,
                        if new {
                            "新角色 · 随团队存入角色库"
                        } else {
                            &member_label
                        }
                    ),
                    p,
                )
                .bg(p.card)
                .rounded_md()
                .p_3()
            };
            if new {
                for (key, caption, value, hint, multi, field) in [
                    (
                        "name",
                        "角色名称",
                        &role.name,
                        "角色名称",
                        false,
                        (|r: &mut Role| &mut r.name) as fn(&mut Role) -> &mut String,
                    ),
                    (
                        "description",
                        "适用场景",
                        &role.description,
                        "什么时候请这位角色帮忙",
                        false,
                        |r| &mut r.description,
                    ),
                    (
                        "prompt",
                        "工作说明",
                        &role.prompt,
                        "工作说明 · 如何处理问题、判断结果和交付",
                        true,
                        |r| &mut r.prompt,
                    ),
                ] {
                    let target = member.clone();
                    if p.experimental {
                        block =
                            block.child(label(caption, BODY, p.ink).font_weight(FontWeight::BOLD));
                    }
                    block = block.child(self.asset_text(
                        &format!("{member}-{key}"),
                        value,
                        hint,
                        multi,
                        w,
                        cx,
                        move |s, _, v| {
                            *field(s.roles.iter_mut().find(|r| r.id == target).unwrap()) = v
                        },
                    ));
                }
                let mut choices = row().flex_wrap().gap_1();
                for option in &self.collection.working.tools {
                    let target = member.clone();
                    let selected = role.tools.contains(&option.id);
                    let id = option.id.clone();
                    let name = option.tool.clone();
                    let text = format!(
                        "{}{} · {}",
                        if selected { "✓ " } else { "" },
                        option.label_in(&self.collection.working),
                        name
                    );
                    choices = choices.child(
                        ui::ticket_option(
                            ui::action_row(format!("member-{member}-{id}")),
                            p,
                            selected,
                            p.accent_fill,
                            p.ink,
                        )
                        .w_auto()
                        .max_w_full()
                        .aria_label(text.clone())
                        .aria_selected(selected)
                        .when(!p.experimental || !selected, |s| {
                            s.bg(if selected { p.selected } else { p.control })
                        })
                        .when(p.experimental, |s| {
                            s.min_h(px(33.)).px(px(13.)).font_weight(FontWeight::BOLD)
                        })
                        .child(
                            label(
                                text,
                                CAPTION,
                                if selected && !p.experimental {
                                    p.accent
                                } else {
                                    p.ink
                                },
                            )
                            .min_w_0(),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let s = &mut this.collection.working;
                            let refs =
                                &mut s.roles.iter_mut().find(|r| r.id == target).unwrap().tools;
                            refs.retain(|key| {
                                !s.tools.iter().any(|t| t.id == *key && t.tool == name)
                            });
                            if !selected {
                                refs.push(id.clone());
                            }
                            cx.notify();
                        })),
                    );
                }
                if self.collection.working.tools.is_empty() {
                    block = block.child(label(
                        "尚无可选能力。保存后可以在角色页添加。",
                        CAPTION,
                        p.muted,
                    ));
                } else {
                    block = block
                        .child(label(
                            format!("可选能力 · 已选 {}，每种工具限一份配置", role.tools.len()),
                            CAPTION,
                            p.muted,
                        ))
                        .child(choices);
                }
            } else if !role.description.is_empty() {
                block = block.child(label(role.description, CAPTION, p.muted));
            }
            let mut actions = row()
                .flex_wrap()
                .gap_2()
                .when(p.experimental, |s| s.justify_end());
            for (caption, ticket, to) in [
                ("上移", "↑ 上移", index.checked_sub(1)),
                (
                    "下移",
                    "↓ 下移",
                    (index + 1 < draft.members.len()).then_some(index + 1),
                ),
                ("移除", "× 移除", None),
            ] {
                if to.is_none() && caption != "移除" {
                    continue;
                }
                actions = actions.child(
                    button(
                        format!("{member}-{caption}"),
                        if p.experimental { ticket } else { caption },
                        p,
                        false,
                    )
                    .aria_label(format!("{caption}第 {} 位成员 {}", index + 1, member_label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let c = &mut this.collection;
                        let members =
                            &mut team(&mut c.working, c.selected.as_deref().unwrap()).members;
                        if let Some(to) = to {
                            members.swap(index, to)
                        } else {
                            let removed = members.remove(index);
                            if new {
                                c.working.roles.retain(|r| r.id != removed);
                                for key in ["name", "description", "prompt"] {
                                    c.editor.fields.remove(&format!("{removed}-{key}"));
                                }
                            }
                        }
                        cx.notify();
                    })),
                );
            }
            form = form.child(block.child(actions));
        }
        let mut add = if p.experimental {
            col()
                .w_full()
                .min_w_0()
                .flex_none()
                .gap_2()
                .child(row().child(ink::chapter("添加成员", p)))
        } else {
            section("添加成员", p)
        };
        for r in self
            .collection
            .working
            .roles
            .iter()
            .filter(|r| !draft.members.contains(&r.id))
        {
            let target = r.id.clone();
            let name = r.label_in(&self.collection.working);
            add = add.child(
                ui::menu_option(ui::action_row(format!("add-{target}")), p)
                    .aria_label(format!("添加 {name}"))
                    .gap_2()
                    .map(|s| {
                        if p.experimental {
                            s.bg(p.card)
                                .py_1()
                                .border_l_2()
                                .border_color(p.ink)
                                .child(library_avatar(&r.id, 40.))
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            label(name, 15., p.ink).font_weight(FontWeight::BLACK),
                                        )
                                        .when(!r.description.is_empty(), |s| {
                                            s.child(
                                                label(r.description.clone(), CAPTION, p.muted)
                                                    .truncate(),
                                            )
                                        }),
                                )
                                .child(
                                    row()
                                        .relative()
                                        .flex_none()
                                        .px_3()
                                        .py_1()
                                        .child(ink::ticket(p.ok, p.ink))
                                        .child(
                                            label("＋ 加入", BODY, p.panel)
                                                .font_weight(FontWeight::BLACK),
                                        ),
                                )
                        } else {
                            s.child(label("＋", BODY, p.accent))
                                .child(label(name, BODY, p.ink).min_w_0())
                                .child(
                                    label(r.description.clone(), CAPTION, p.muted)
                                        .flex_1()
                                        .truncate(),
                                )
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let c = &mut this.collection;
                        team(&mut c.working, c.selected.as_deref().unwrap())
                            .members
                            .push(target.clone());
                        cx.notify();
                    })),
            );
        }
        form.child(add.child(row().child(
            button("team-new-role", "＋ 新建角色并加入", p, p.experimental).on_click(cx.listener(
                |this, _, _, cx| {
                    let c = &mut this.collection;
                    let id = new_id();
                    team(&mut c.working, c.selected.as_deref().unwrap())
                        .members
                        .push(id.clone());
                    c.working.roles.push(Role {
                        id,
                        ..Default::default()
                    });
                    cx.notify();
                },
            )),
        )))
        .into_any_element()
    }
}
