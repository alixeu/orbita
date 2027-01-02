use super::*;

const CYAN: u32 = 0x45ffe7;
const PINK: u32 = 0xff7bcc;

// Each item is a direct child of the scroll handle, including department cuts.
enum Item {
    Department(String, usize),
    Member(usize),
}

fn items(org: &Organization) -> impl Iterator<Item = Item> {
    departments(org).into_iter().flat_map(|(name, members)| {
        std::iter::once(Item::Department(name, members.len()))
            .chain(members.into_iter().map(Item::Member))
    })
}

pub(super) fn member_order(org: &Organization) -> Vec<usize> {
    items(org)
        .filter_map(|item| match item {
            Item::Department(..) => None,
            Item::Member(index) => Some(index),
        })
        .collect()
}

pub(super) fn row_index(org: &Organization, role: usize) -> usize {
    items(org)
        .position(|item| matches!(item, Item::Member(index) if index == role))
        .expect("every organization role belongs to a department")
}

pub(super) fn list(demo: &Demo, p: Palette, cx: &Context<Desktop>) -> AnyElement {
    let mut list = col()
        .id("demo-organization")
        .size_full()
        .min_h_0()
        .track_scroll(&demo.organization_scroll)
        .overflow_y_scroll();
    for item in items(&demo.org) {
        list = match item {
            Item::Department(name, count) => list.child(department(name, count, p)),
            Item::Member(index) => list.child(member(demo, index, p, cx)),
        };
    }
    list.into_any_element()
}

fn department(name: String, count: usize, p: Palette) -> Div {
    row()
        .relative()
        .flex_none()
        .h(px(28.))
        .pl(px(9.))
        .gap_2()
        .child(ink::print(|w, o, x, y| {
            ink::polygon(
                w,
                o,
                rgb(ink::BLACK).into(),
                &[
                    (24., 0.),
                    (x - 22., 0.),
                    (x * 0.68, 8.),
                    (x * 0.77, 11.),
                    (x * 0.5, 17.),
                    (x - 4., 13.),
                    (x - 22., y),
                    (24., y),
                    (0., 7.),
                ],
            );
        }))
        .child(
            row()
                .relative()
                .max_w(relative(0.8))
                .min_w_0()
                .px_3()
                .child(ink::ticket(p.ink, p.accent_fill))
                .child(
                    label(name, 14., p.panel)
                        .font_weight(FontWeight::BLACK)
                        .truncate(),
                ),
        )
        .child(
            label(format!("{count} 人"), CAPTION, p.ink)
                .bg(p.panel)
                .flex_none()
                .font_weight(FontWeight::BOLD),
        )
}

fn slab(index: usize, selected: bool) -> Div {
    ink::print(move |w, o, x, y| {
        let edge = [4., 16., 1., 10.][index % 4];
        ink::polygon(
            w,
            o,
            rgb(ink::BLACK).into(),
            &[
                (24., 0.),
                (x - 22., 0.),
                (x - edge, y * 0.72),
                (x - 22., y),
                (24., y),
                (edge, y * 0.35),
                (23., y * 0.47),
            ],
        );
        if selected {
            ink::polygon(
                w,
                o,
                rgb(ink::RED).into(),
                &[(44., 6.), (x, 0.), (x - 14., y - 8.), (x - 2., y), (12., y)],
            );
            ink::polygon(
                w,
                o,
                rgb(ink::PAPER).into(),
                &[(26., 3.), (x - 9., 0.), (x - 25., y - 6.), (12., y - 1.)],
            );
            ink::polygon(
                w,
                o,
                rgb(ink::BLACK).into(),
                &[(0., 0.), (37., y * 0.5), (1., y), (8., y * 0.5)],
            );
            ink::polygon(
                w,
                o,
                rgb(CYAN).into(),
                &[(3., 4.), (31., y * 0.5), (5., y - 4.), (12., y * 0.5)],
            );
        }
    })
}

fn digits(value: usize, size: f32, color: Hsla) -> Div {
    div()
        .font_family("Avenir Next Condensed")
        .italic()
        .font_weight(FontWeight::BLACK)
        .text_size(px(size))
        .line_height(px(size))
        .text_color(color)
        .child(format!("{value:02}"))
}

fn stat(title: &'static str, count: usize, color: Hsla) -> Div {
    row()
        .flex_none()
        .min_w(px(55.))
        .justify_between()
        .gap_1()
        .border_b_2()
        .border_color(color)
        .child(label(title, 11., color).font_weight(FontWeight::BOLD))
        .child(digits(count, 19., color))
}

fn member(demo: &Demo, index: usize, p: Palette, cx: &Context<Desktop>) -> Div {
    let org = &demo.org;
    let role = &org.roles[index];
    let selected = index == demo.selected_role;
    let target = org.roles[demo.selected_role].delegates.contains(&index);
    let delegates = role.delegates.iter().filter(|&&i| i != index).count();
    let hooks = org
        .hooks
        .iter()
        .filter(|h| h.owner == Some(index) || h.target == Some(index))
        .count();
    let relation = match (selected, target) {
        (true, true) => "可自调",
        (false, true) => "所选角色可委派给此角色",
        (_, false) => "不在所选角色的委派范围内",
    };
    let entry = index == org.entry;
    let fg = if selected { p.panel } else { p.ink };
    let mint = rgb(if selected { 0x006557 } else { CYAN }).into();
    let pink = rgb(if selected { 0xa60959 } else { PINK }).into();
    div()
        .relative()
        .flex_none()
        .h(px(36.))
        .child(slab(index, selected))
        .child(
            menu_option(action_row(format!("demo-role-{index}")), p)
                .aria_label(role.name.clone())
                .aria_selected(selected)
                .when(selected, |s| s.active(|s| s.bg(rgba(0x45ffe744))))
                .aria_description(format!(
                    "{}，{}{relation}，可委派 {delegates} 人，关联 Hook {hooks} 条",
                    role.department,
                    if entry { "入口，" } else { "" }
                ))
                .min_h_0()
                .h_full()
                .pl(px(34.))
                .pr(px(30.))
                .gap(px(7.))
                .child(avatar(demo.face(index), 28.))
                .child(
                    label(role.name.clone(), 16., fg)
                        .font_weight(FontWeight::BLACK)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .when(entry, |s| {
                    s.child(
                        label("入口", CAPTION, pink)
                            .font_weight(FontWeight::BOLD)
                            .flex_none(),
                    )
                })
                .when(selected && target, |s| {
                    s.child(
                        label("自调", CAPTION, mint)
                            .font_weight(FontWeight::BOLD)
                            .flex_none(),
                    )
                })
                .when(!selected && target, |s| {
                    s.child(glyph("arrow-up-right", 15., mint))
                })
                .child(
                    digits(index + 1, 26., fg)
                        .flex_none()
                        .min_w(px(33.))
                        .text_right(),
                )
                .child(stat("委派", delegates, mint))
                .child(stat("Hook", hooks, pink))
                .on_click(cx.listener(move |s, _, w, cx| {
                    if let Some(demo) = &mut s.demo {
                        demo.select_role(index, w);
                    }
                    cx.notify();
                })),
        )
}
