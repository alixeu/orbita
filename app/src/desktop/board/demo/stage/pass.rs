//! Roles with a small atlas portrait get a typographic pass at native scale.
use super::*;

fn lettering(d: &Demo, index: usize) -> (&'static str, &'static str, u32) {
    let red = 0xf31932;
    let mint = 0x46ffe3;
    let gold = 0xffd643;
    if d.is_bundled {
        match d.org.roles[index].id.as_str() {
            "strategy" => ("STRATEGY", "ADVISOR", gold),
            "product" => ("PRODUCT", "MANAGER", mint),
            "analyst" => ("DATA", "ANALYST", mint),
            "engineer" => ("SOFTWARE", "ENGINEER", red),
            "senior" => ("SENIOR", "ENGINEER", gold),
            "integration" => ("SYSTEMS", "INTEGRATOR", mint),
            "ops" => ("IT", "OPERATIONS", gold),
            "tester" => ("QUALITY", "TESTER", red),
            "performance" => ("PERFORMANCE", "SPECIALIST", mint),
            "critic" => ("CRITICAL", "ADVISOR", gold),
            _ => ("TEAM", "MEMBER", red),
        }
    } else {
        ("TEAM", "MEMBER", red)
    }
}

pub(super) fn print(
    d: &Demo,
    index: usize,
    width: f32,
    height: f32,
    p: Palette,
    cx: &Context<Desktop>,
) -> Div {
    let member = &d.org.roles[index];
    let face = d.face(index);
    let (a, b, spot) = lettering(d, index);
    let compact = d.section == DemoSection::Hooks || d.detail != Detail::Cover;
    let span = (width * 0.53).min(750.);
    let tall = (if compact {
        height * 0.30
    } else {
        height * 0.46
    })
    .min(410.);
    let size = (span * 0.19).min(112.).min(tall * 0.42);
    let y = if compact {
        86.
    } else {
        (height * 0.76 - tall) * 0.5 + 19.
    };
    let type_size = ((span - size - 90.) / (a.len().max(b.len()) as f32 * 0.58))
        .min(tall * 0.25)
        .min(100.);
    let ink = if spot == 0xf31932 { p.ink } else { p.panel };
    let title = col()
        .flex_1()
        .min_w_0()
        .child(headline(a, type_size, p.ink))
        .child(
            row()
                .relative()
                .pl_4()
                .pr_2()
                .ml_3()
                .mr_3()
                .child(ink::ticket(rgb(spot).into(), p.ink))
                .child(headline(b, type_size * 0.88, ink)),
        );
    let picture = col()
        .flex_none()
        .items_center()
        .gap_1()
        .child(
            div()
                .relative()
                .size(px(size + 14.))
                .p(px(7.))
                .bg(p.ink)
                .child(avatar(face, size)),
        )
        .child(label(avatars::name(face), BODY, p.ink).font_weight(FontWeight::BOLD));
    let mut pass = col()
        .absolute()
        .top(px(y))
        .left(px(width * 0.72 - span * 0.5))
        .w(px(span))
        .h(px(tall))
        .justify_center()
        .px(px(31.))
        .gap_3()
        .child(ink::print(move |w, o, x, y| {
            ink::polygon(
                w,
                o,
                p.ink,
                &[(4., y * 0.17), (x, 0.), (x * 0.97, y * 0.87), (0., y)],
            );
            ink::polygon(
                w,
                o,
                p.panel,
                &[
                    (10., y * 0.18),
                    (x - 6., 6.),
                    (x - 25., y * 0.67),
                    (x, y * 0.62),
                    (x - 15., y * 0.92),
                    (5., y - 9.),
                    (17., y * 0.28),
                ],
            );
            ink::screen(
                w,
                o + point(px(x), px(0.)),
                -x * 0.66,
                y * 0.59,
                rgba(0xffffff5a).into(),
            );
            ink::star(
                w,
                o + point(px(25.), px(y * 0.24)),
                y * 0.21,
                -1.22,
                ink::BLACK,
            );
            ink::star(w, o + point(px(25.), px(y * 0.24)), y * 0.18, -1.22, spot);
        }))
        .child(
            row()
                .flex_none()
                .gap_4()
                .mt(px(8.))
                .child(picture)
                .child(title),
        );
    if !compact {
        let mut links = row().flex_none().gap_1().justify_center().min_w_0().child(
            label("可委派", CAPTION, p.ink)
                .flex_none()
                .font_weight(FontWeight::BOLD),
        );
        for &target in &member.delegates {
            if target == index {
                continue;
            }
            let name = d.org.roles[target].name.clone();
            links = links.child(
                menu_option(action_row(format!("pass-link-{target}")), p)
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .justify_center()
                    .max_w(px(108.))
                    .h(px(32.))
                    .px_2()
                    .aria_label(name.clone())
                    .child(ink::ticket(p.ink, p.accent_fill))
                    .child(
                        label(name, CAPTION, p.panel)
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::BLACK),
                    )
                    .on_click(cx.listener(move |s, _, w, c| {
                        if let Some(d) = &mut s.demo {
                            d.select_role(target, w);
                        }
                        c.notify();
                    })),
            );
        }
        if !member.delegates.iter().any(|&j| j != index) {
            links = links.child(label(
                if member.delegates.contains(&index) {
                    "仅可创建自己的独立实例"
                } else {
                    "无其他角色"
                },
                BODY,
                p.ok,
            ));
        }
        pass = pass.child(links);
    }
    pass
}
