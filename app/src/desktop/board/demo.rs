//! Only the visible canvas changes. The real Studio and its input owners stay parked.
use super::*;
use crate::model::studio::{demo_designs, rules};
use prism_ui::SegmentedControl;

pub(in crate::desktop) struct Demo {
    previous: Board,
    examples: [(Design, Vec<Group>); 2],
    index: usize,
}

fn overview(d: &Design) -> Board {
    Board {
        selected: Some(Key::Role(d.entry().to_owned())),
        all: true,
        ..Default::default()
    }
}

impl Desktop {
    pub(in crate::desktop) fn enter_demo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.model.active_work().is_some() || self.demo.is_some() {
            return;
        }
        let examples = match demo_designs() {
            Ok(examples) => examples,
            Err(err) => return self.error(err, w, cx),
        };
        self.cancel_prediction(cx);
        self.tick_timer = None;
        self.demo = Some(Box::new(Demo {
            previous: std::mem::replace(&mut self.board, overview(&examples[0])),
            examples: examples.map(|d| {
                let rules = groups(&d);
                (d, rules)
            }),
            index: 0,
        }));
        w.focus(&self.focus, cx);
        cx.notify();
    }

    pub(in crate::desktop) fn exit_demo(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(demo) = self.demo.take() else { return };
        self.board = demo.previous;
        self.model.settings_open = false;
        w.focus(self.default_focus(), cx);
        self.schedule_tick(w, cx);
        cx.notify();
    }

    pub(in crate::desktop) fn demo_view(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let demo = self.demo.as_ref().unwrap();
        let (d, groups) = &demo.examples[demo.index];
        let p = self.palette;
        let desktop = cx.entity();
        let picker = SegmentedControl::new("demo-examples")
            .options(["兼容性报告", "登录修复"])
            .selected(demo.index)
            .on_select(move |index, _, c| {
                desktop.update(c, |s, cx| {
                    if let Some(demo) = &mut s.demo {
                        demo.index = index;
                        s.board = overview(&demo.examples[index].0);
                        cx.notify();
                    }
                })
            });
        let header_height = 52.;
        let footer_height = 40.;
        let header = row()
            .flex_none()
            .h(px(header_height))
            .pl(px(92.))
            .pr_4()
            .gap_3()
            .child(
                self.title_region("demo-title", header_height, cx)
                    .flex_1()
                    .gap_2()
                    .child(heading("演示模式", p))
                    .child(label(
                        "只读示例 · 不执行任务，不访问网络或 GitHub",
                        CAPTION,
                        p.muted,
                    )),
            )
            .child(picker)
            .child(
                button("exit-demo", "退出演示", p, false)
                    .on_click(cx.listener(|s, _, w, c| s.exit_demo(w, c))),
            );
        let b = &mut self.board;
        let key = b.selected.clone().unwrap();
        // Switching examples replaces the entire board, including its projection.
        if b.projection
            .as_ref()
            .is_none_or(|cache| cache.selected != key || cache.all != b.all)
        {
            let mut scene = Scene::new(d, groups, &key, b.all);
            for node in &mut scene.nodes {
                node.can_connect = false;
            }
            b.projection = Some(Projection {
                draft: d.clone(),
                selected: key.clone(),
                all: b.all,
                scene,
                issue: None,
            });
        }
        let mut scene = b.projection.as_ref().unwrap().scene.clone();
        let side = 300.;
        let space = V(
            f32::from(w.viewport_size().width) - side,
            f32::from(w.viewport_size().height) - header_height - footer_height,
        );
        let viewport = b.viewport(&mut scene, key.clone(), space, p, w, cx);
        let footer = toolbar::foot(b, &scene, space.0, p, cx).h(px(footer_height));
        let details = details(d, groups, &key, p);
        col()
            .size_full()
            .bg(p.bg)
            .text_color(p.ink)
            .child(header)
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .bg(p.well)
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .child(viewport)
                            .child(footer),
                    )
                    .child(
                        col()
                            .id("demo-details")
                            .flex_none()
                            .w(px(side))
                            .h_full()
                            .overflow_y_scroll()
                            .bg(p.panel)
                            .border_l_1()
                            .border_color(p.line)
                            .p(px(SECTION_GAP))
                            .child(enter(
                                details,
                                SharedString::from(format!("demo-{}-{key:?}", demo.index)),
                                Entrance::Content,
                            )),
                    ),
            )
            .into_any_element()
    }
}

fn details(d: &Design, groups: &[Group], key: &Key, p: Palette) -> Div {
    let mut body = col()
        .flex_none()
        .gap_3()
        .child(label("示例简报", CAPTION, p.muted))
        .child(label(d.brief.clone(), BODY, p.ink))
        .child(divider(p));
    match key {
        Key::Role(id) => {
            body = body
                .child(
                    row()
                        .gap_2()
                        .child(avatar(d.face(id), 38.))
                        .child(heading(d.label(id).to_owned(), p)),
                )
                .child(label(d.caption(id).to_owned(), BODY, p.ink))
                .child(label(d.prompt_summary(id).to_owned(), BODY, p.muted));
        }
        Key::Rule(i) => {
            let group = &groups[*i];
            body = body.child(heading(group.name.clone(), p));
            for hook in &group.hooks {
                let source = if hook.event.global() {
                    "整个工作流"
                } else {
                    d.label(&hook.role)
                };
                let tool = if hook.tool.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", hook.tool)
                };
                let action = rules::action(d, &hook.handler);
                body = body
                    .when(action != group.name, |body| {
                        body.child(label(action, BODY, p.ink))
                    })
                    .child(label(
                        format!(
                            "{source} · {}{tool} · {}",
                            event_label(hook.event),
                            mode(hook)
                        ),
                        BODY,
                        p.muted,
                    ))
                    .child(label(
                        if hook.asynchronous {
                            "触发后继续执行，无需等待结果。"
                        } else {
                            "等待处理结果后再继续。"
                        },
                        BODY,
                        p.muted,
                    ));
            }
        }
        Key::Workflow => body = body.child(heading(d.name().to_owned(), p)),
    }
    body.child(divider(p)).child(label(
        "选择角色或 Hook 查看关联，拖动画布平移，使用下方按钮缩放。",
        CAPTION,
        p.muted,
    ))
}
