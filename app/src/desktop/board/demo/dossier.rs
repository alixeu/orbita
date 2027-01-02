use super::*;

pub(super) fn file(demo: &Demo, p: Palette, cx: &Context<Desktop>) -> AnyElement {
    let org = &demo.org;
    let (title, subtitle, body) = match demo.detail {
        Detail::Links => {
            let role = &org.roles[demo.selected_role];
            (
                role.name.clone(),
                role.department.clone(),
                role_inspector(org, demo.selected_role, p, cx),
            )
        }
        Detail::Guide => ("组织说明".to_owned(), org.name.clone(), guide(org, p)),
        Detail::Cover => unreachable!("the cover has no expanded dossier"),
    };
    let full_title = format!("{title} · {subtitle}");
    col()
        .relative()
        .size_full()
        .min_w_0()
        .min_h_0()
        .text_color(p.ink)
        .child(paper(p))
        .child(
            row()
                .flex_none()
                .h(px(54.))
                .pl(px(31.))
                .pr(px(19.))
                .gap(px(38.))
                .child(
                    row()
                        .id("demo-dossier-title")
                        .flex_1()
                        .min_w_0()
                        .gap_3()
                        .tooltip(move |w, cx| {
                            gpui_component::tooltip::Tooltip::new(full_title.clone()).build(w, cx)
                        })
                        .child(
                            label(title, 23., p.panel)
                                .font_weight(FontWeight::BLACK)
                                .max_w(relative(0.65))
                                .truncate(),
                        )
                        .child(
                            label(subtitle, BODY, p.panel)
                                .font_weight(FontWeight::BOLD)
                                .min_w_0()
                                .truncate(),
                        ),
                )
                .child(
                    button("demo-dossier-close", "收起", p, true)
                        .w(px(66.))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(demo) = &mut s.demo {
                                demo.show_detail(Detail::Cover);
                            }
                            cx.notify();
                        })),
                ),
        )
        .child(
            col()
                .id("demo-inspector")
                .flex_1()
                .min_h_0()
                .mx(px(22.))
                .mt(px(5.))
                .mb(px(19.))
                .px(px(6.))
                .py(px(4.))
                .overflow_y_scroll()
                .track_scroll(&demo.inspector_scroll)
                .child(body),
        )
        .into_any_element()
}

fn paper(p: Palette) -> Div {
    ink::print(move |w, o, x, y| {
        // Keep the stepped cuts outside the scrollable text area.
        let outline = |inset: f32| {
            [
                (7. + inset, 26. + inset),
                (x - 5. - inset, 9. + inset),
                (x - 13. - inset, 62. + inset),
                (x - inset, 59. + inset),
                (x - 7. - inset, y - 14. - inset),
                (x * 0.68, y - 10. - inset),
                (x * 0.7, y - inset),
                (10. + inset, y - 6. - inset),
                (15. + inset, y * 0.59),
                (inset, y * 0.61),
            ]
        };
        ink::polygon(w, o, p.ink, &outline(0.));
        ink::polygon(w, o, p.panel, &outline(4.));
        ink::polygon(
            w,
            o,
            p.accent_fill,
            &[(1., 15.), (x - 88., 4.), (x - 113., 49.), (22., 60.)],
        );
        ink::polygon(
            w,
            o,
            p.ink,
            &[
                (7., 8.),
                (x - 98., 0.),
                (x - 111., 25.),
                (x - 98., 23.),
                (x - 122., 46.),
                (16., 54.),
            ],
        );
    })
}

fn guide(org: &Organization, p: Palette) -> Div {
    let mut body = col()
        .flex_none()
        .gap_2()
        .child(label(org.description.clone(), BODY, p.ink));
    for (title, rules) in [
        ("组织协作规则", &org.collaboration_rules),
        ("Hook 规则", &org.hook_rules),
    ] {
        if rules.is_empty() {
            continue;
        }
        body = body.child(label(title, 16., p.ok).font_weight(FontWeight::BLACK));
        for (index, rule) in rules.iter().enumerate() {
            body = body.child(
                row()
                    .items_start()
                    .gap_2()
                    .child(
                        label(format!("{:02}", index + 1), BODY, p.ok)
                            .font_weight(FontWeight::BLACK)
                            .italic()
                            .flex_none(),
                    )
                    .child(label(rule.clone(), BODY, p.ink).flex_1().min_w_0()),
            );
        }
    }
    body.when_some(org.note.as_ref(), |s, note| {
        s.child(
            label(note.clone(), BODY, p.muted)
                .border_l_4()
                .border_color(p.accent_fill)
                .pl_2(),
        )
    })
}
