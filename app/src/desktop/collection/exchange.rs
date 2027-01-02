use super::*;
use crate::desktop::input::standalone;
use gpui_component::input::{Textarea, TextareaState};
use orbita_app::engine::collection::exchange::Bundle;

#[derive(Default)]
pub(super) enum Exchange {
    #[default]
    Closed,
    Paste(Entity<TextareaState>),
    Preview {
        bundle: Bundle,
        text: Entity<TextareaState>,
        source: Option<Entity<TextareaState>>,
    },
}

impl Exchange {
    pub(super) fn active(&self) -> bool {
        !matches!(self, Self::Closed)
    }

    pub(super) fn import_source(&self) -> Option<&Entity<TextareaState>> {
        match self {
            Self::Closed => None,
            Self::Paste(input) => Some(input),
            Self::Preview { source, .. } => source.as_ref(),
        }
    }

    pub(super) fn importing(&self) -> bool {
        self.import_source().is_some()
    }

    pub(super) fn invalidate_preview(&mut self) {
        // A preview compares against one shelf revision. Keep the user's
        // original input, but require a new comparison before any import.
        *self = match self.import_source() {
            Some(input) => Self::Paste(input.clone()),
            None => Self::Closed,
        };
    }
}

fn field(value: String, window: &mut Window, cx: &mut Context<Desktop>) -> Entity<TextareaState> {
    cx.new(|cx| {
        TextareaState::new(window, cx)
            .placeholder("在这里粘贴协作库 JSON 副本")
            .soft_wrap(true)
            .auto_grow(8, 16)
            .default_value(value)
    })
}

fn inventory(bundle: &Bundle, local: &Shelf, importing: bool) -> (Tab, Vec<String>) {
    let mut tab = Tab::Roles;
    let mut lines = Vec::new();
    let s = bundle.assets();
    let mut add = |kind: Tab, id: &str, name: &str, reused: bool| {
        let prefix = if id == bundle.root() {
            tab = kind;
            "所选"
        } else if importing && reused {
            "复用本机"
        } else {
            "随附"
        };
        lines.push(format!("{prefix}{} · {name}", kind.label()));
    };
    for team in &s.teams {
        add(Tab::Teams, &team.id, &team.name, local.teams.contains(team));
    }
    for role in &s.roles {
        add(Tab::Roles, &role.id, &role.name, local.roles.contains(role));
    }
    for tool in &s.tools {
        add(
            Tab::Tools,
            &tool.id,
            &format!("{} · {}", tool.name, tool.tool),
            local.tools.contains(tool),
        );
    }
    for hook in &s.hooks {
        let effect = match &hook.action {
            HookAction::Composer { .. } => "输入框 · 停用，无快捷键".into(),
            HookAction::Workflow { event, rule } => {
                let handler = rule["handler"].as_str().unwrap_or_default();
                let effect = match handler {
                    "tool:thread_send" if rule["forward_result"] == true => "向角色转发工具结果",
                    "tool:thread_send" => "向角色发送消息",
                    "tool:notify_local" => "写入本地通知记录",
                    "github_sync" => "同步 GitHub",
                    "run_checks" => "执行项目检查",
                    "sample" => "请求模型",
                    "offer_handoff" => "提供后续工作流选项",
                    "collect_citations" => "收集引用",
                    _ => handler,
                };
                format!("{event} → {effect}")
            }
        };
        add(
            Tab::Hooks,
            &hook.id,
            &format!("{} · {effect}", hook.name),
            local.hooks.contains(hook),
        );
    }
    (tab, lines)
}

impl Desktop {
    fn preview_bundle(
        &mut self,
        result: anyhow::Result<Bundle>,
        source: Option<Entity<TextareaState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = result.and_then(|bundle| {
            if source.is_some() {
                bundle.merge(&self.collection.shelf)?;
            }
            let json = serde_json::to_string_pretty(&bundle)?;
            Ok(Exchange::Preview {
                bundle,
                text: field(json, window, cx),
                source,
            })
        });
        match result {
            Ok(preview) => {
                self.collection.exchange = preview;
                window.focus(&self.focus, cx);
                cx.notify();
            }
            Err(error) => self.error(error, window, cx),
        }
    }

    fn import_bundle(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let c = &mut self.collection;
        let Exchange::Preview {
            bundle,
            source: Some(_),
            ..
        } = &c.exchange
        else {
            return;
        };
        let root = self.model.library.root();
        match collection::exchange::import(root, &c.shelf, bundle) {
            Ok(next) => {
                let id = bundle.root().to_owned();
                c.shelf = next;
                c.switch(tab);
                c.exchange = Exchange::Closed;
                c.search = None;
                c.selected = Some(id);
                self.remember_tab(window, cx);
                self.model.notice = "已导入本机协作库。没有启动任务或启用输入框 Hook。".into();
                window.focus(&self.focus, cx);
                cx.notify();
            }
            Err(error) => {
                c.reload(root);
                self.error(error, window, cx);
            }
        }
    }

    pub(super) fn exchange_bar(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let c = &self.collection;
        let mut actions = row().flex_none().gap_1().flex_wrap();
        let mut content = col()
            .id("bundle-inspect")
            .min_w_0()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .when(p.experimental, |s| s.p_3().gap_3())
            .when(!p.experimental, |s| s.gap_2());
        match &c.exchange {
            Exchange::Closed => {
                return actions
                    .child(
                        button("bundle-paste", "导入副本", p, false)
                            .px_2()
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.collection.compose.cancel();
                                this.collection.deleting = false;
                                let input = field(String::new(), w, cx);
                                w.focus(&input.focus_handle(cx), cx);
                                this.collection.exchange = Exchange::Paste(input);
                                cx.notify();
                            })),
                    )
                    .child(
                        button_enabled("bundle-export", "分享副本", p, false, c.selected.is_some())
                            .px_2()
                            .when_some(c.selected.clone(), |b, id| {
                                b.on_click(cx.listener(move |this, _, w, cx| {
                                    this.collection.compose.cancel();
                                    this.collection.deleting = false;
                                    this.preview_bundle(
                                        Bundle::export(&this.collection.shelf, &id),
                                        None,
                                        w,
                                        cx,
                                    );
                                }))
                            }),
                    )
                    .into_any_element();
            }
            Exchange::Paste(input) => {
                content = content
                    .child(heading("导入副本", p))
                    .child(label(
                        "粘贴后先检查内容和依赖，确认前不会写入本机协作库。",
                        BODY,
                        p.muted,
                    ))
                    .child(standalone(
                        Textarea::new(input)
                            .aria_label("协作库 JSON 副本")
                            .w_full()
                            .flex_none(),
                        p,
                    ));
                let input = input.clone();
                actions = actions.child(button("bundle-check", "检查副本", p, true).on_click(
                    cx.listener(move |this, _, w, cx| {
                        if input.read(cx).is_composing() {
                            return;
                        }
                        let parsed = Bundle::parse(&input.read(cx).value());
                        this.preview_bundle(parsed, Some(input.clone()), w, cx);
                    }),
                ));
            }
            Exchange::Preview {
                bundle,
                text,
                source,
            } => {
                let (tab, lines) = inventory(bundle, &c.shelf, source.is_some());
                let (title, hint) = if let Some(input) = source {
                    let input = input.clone();
                    actions =
                        actions
                            .child(button("bundle-confirm", "确认导入", p, true).on_click(
                                cx.listener(move |this, _, w, cx| this.import_bundle(tab, w, cx)),
                            ))
                            .child(button("bundle-back", "返回修改", p, false).on_click(
                                cx.listener(move |this, _, w, cx| {
                                    this.collection.exchange = Exchange::Paste(input.clone());
                                    w.focus(&input.focus_handle(cx), cx);
                                    cx.notify();
                                }),
                            ));
                    (
                        "检查导入内容",
                        "仅添加到本机库，不覆盖已有条目。请核对指令、模型和规则，确认来源可信。",
                    )
                } else {
                    (
                        "分享副本",
                        "请检查是否含有私密资料或凭据。点击下方文本，按 ⌘A、⌘C 手动复制。Orbita 不会发送。",
                    )
                };
                content = content.child(heading(title, p)).child(label(hint, BODY, p.ink))
                    .child(label("副本不含会话历史、审批或快捷键。工具仍受运行权限限制。工作流 Hook 仅在使用该规则的工作流中执行。", CAPTION, p.warn))
                    .children(lines.into_iter().map(|line| label(line, BODY, p.ink).flex_none()))
                    .child(standalone(Textarea::new(text).aria_label("副本完整 JSON").readonly(true).w_full().flex_none(), p));
            }
        }
        let close = if matches!(c.exchange, Exchange::Preview { source: None, .. }) {
            "完成"
        } else {
            "取消"
        };
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_2()
            .child(content)
            .child(
                actions
                    .when(p.experimental, |s| {
                        s.p_3()
                            .justify_end()
                            .gap_2()
                            .border_t_2()
                            .border_color(p.ink)
                    })
                    .child(
                        button("bundle-close", close, p, false).on_click(cx.listener(
                            |this, _, w, cx| {
                                this.collection.exchange = Exchange::Closed;
                                w.focus(&this.focus, cx);
                                cx.notify();
                            },
                        )),
                    ),
            )
            .into_any_element()
    }
}
