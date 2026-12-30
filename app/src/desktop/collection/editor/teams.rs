use super::*;
use crate::desktop::collection::AssetLabel;
use orbita::workflow::library::{Role, Team, new_id};

fn team<'a>(s: &'a mut Shelf, id: &str) -> &'a mut Team {
    s.teams.iter_mut().find(|t| t.id == id).unwrap()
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
            .child(
                section(format!("已选成员 · {}", draft.members.len()), p).child(label(
                    "保存不会派单。起草工作流时，首位成员作为初始入口，可继续调整。",
                    CAPTION,
                    p.muted,
                )),
            );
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
            let mut block = section(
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
            .p_3();
            if new {
                for (key, value, hint, multi, field) in [
                    (
                        "name",
                        &role.name,
                        "角色名称",
                        false,
                        (|r: &mut Role| &mut r.name) as fn(&mut Role) -> &mut String,
                    ),
                    (
                        "description",
                        &role.description,
                        "什么时候请这位角色帮忙",
                        false,
                        |r| &mut r.description,
                    ),
                    (
                        "prompt",
                        &role.prompt,
                        "工作说明 · 如何处理问题、判断结果和交付",
                        true,
                        |r| &mut r.prompt,
                    ),
                ] {
                    let target = member.clone();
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
                        ui::menu_option(ui::action_row(format!("member-{member}-{id}")), p)
                            .w_auto()
                            .max_w_full()
                            .aria_label(text.clone())
                            .aria_selected(selected)
                            .bg(if selected { p.selected } else { p.control })
                            .child(
                                label(text, CAPTION, if selected { p.accent } else { p.ink })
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
            let mut actions = row().flex_wrap().gap_2();
            for (caption, to) in [
                ("上移", index.checked_sub(1)),
                (
                    "下移",
                    (index + 1 < draft.members.len()).then_some(index + 1),
                ),
                ("移除", None),
            ] {
                if to.is_none() && caption != "移除" {
                    continue;
                }
                actions = actions.child(
                    button(format!("{member}-{caption}"), caption, p, false)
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
        let mut add = section("添加成员", p);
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
                    .child(label("＋", BODY, p.accent))
                    .child(label(name, BODY, p.ink).min_w_0())
                    .child(
                        label(r.description.clone(), CAPTION, p.muted)
                            .flex_1()
                            .truncate(),
                    )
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
            button("team-new-role", "＋ 新建角色并加入", p, false).on_click(cx.listener(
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
