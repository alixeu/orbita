use super::Tab;
use crate::desktop::{
    Desktop, Page,
    ui::{CAPTION, button, button_enabled, col, icon_button, label, row},
};
use gpui::{prelude::*, *};
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use orbita::workflow::library::Shelf;
use orbita_app::engine::authoring::{self, Kind, Proposal};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const WORKFLOW_GOAL: &str = "描述目标，模型将设计角色和协作关系。原文会带入本次简报。";

#[derive(Default)]
enum TextModel {
    #[default]
    Unloaded,
    Loading,
    Loaded(Result<String, String>),
}

#[derive(Default)]
pub(in crate::desktop) struct Compose {
    model: TextModel,
    inputs: Vec<(Kind, Entity<TextareaState>)>,
    pending: Option<Arc<AtomicBool>>,
    error: Option<String>,
}

impl Compose {
    pub(in crate::desktop) fn has_draft(&self, cx: &App) -> bool {
        self.inputs
            .iter()
            .any(|(_, input)| !input.read(cx).value().trim().is_empty())
    }

    pub(in crate::desktop) fn cancel(&mut self) {
        if let Some(stop) = self.pending.take() {
            stop.store(true, Ordering::Release);
        }
        self.error = None;
    }

    fn input(
        &mut self,
        kind: Kind,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Entity<TextareaState> {
        if let Some((_, input)) = self.inputs.iter().find(|(k, _)| *k == kind) {
            return input.clone();
        }
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(placeholder)
                .auto_grow(1, 4)
                .soft_wrap(true)
        });
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.collection.compose.error = None;
                cx.notify();
            }
        })
        .detach();
        // IME preedit can begin or end without a Change event.
        let mut composing = input.read(cx).is_composing();
        cx.observe_in(&input, window, move |_, input, _, cx| {
            let current = input.read(cx).is_composing();
            if current != composing {
                composing = current;
                cx.notify();
            }
        })
        .detach();
        self.inputs.push((kind, input.clone()));
        input
    }
}

impl Drop for Compose {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Desktop {
    pub(in crate::desktop) fn open_team_designer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .field_selection(crate::model::studio::GOAL, cx)
            .is_none()
        {
            self.model.notice = "请先确认输入法中的文字。".into();
            cx.notify();
            return;
        }
        self.flush_inputs(cx);
        let goal = self.model.value(crate::model::studio::GOAL).to_owned();
        self.open_collection(Tab::Workflows, window, cx);
        if self.model.page != Page::Library
            || self.collection.editing
            || self.collection.load_error.is_some()
            || goal.trim().is_empty()
        {
            return;
        }
        let input = self
            .collection
            .compose
            .input(Kind::Workflow, WORKFLOW_GOAL, window, cx);
        let state = input.read(cx);
        if !state.is_composing() && state.value().is_empty() {
            input.update(cx, |state, cx| state.set_value(goal, window, cx));
        } else if state.is_composing() || state.value() != goal {
            self.model.notice = "已保留工作流起草框中的内容，未替换为首页目标。".into();
        }
        cx.notify();
    }

    pub(in crate::desktop) fn text_model(&self) -> Option<Result<&str, &str>> {
        match &self.collection.compose.model {
            TextModel::Loaded(result) => Some(result.as_deref().map_err(String::as_str)),
            _ => None,
        }
    }

    pub(in crate::desktop) fn ensure_text_model(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.collection.compose.model, TextModel::Unloaded) {
            return;
        }
        self.collection.compose.model = TextModel::Loading;
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_spawn(async { authoring::default_model() })
                .await
                .map_err(|error| orbita::pi::sessions::display_text(&format!("{error:#}")));
            let _ = weak.update(cx, |this, cx| {
                this.collection.compose.model = TextModel::Loaded(result);
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::desktop) fn refresh_text_model(&mut self, cx: &mut Context<Self>) {
        if matches!(self.collection.compose.model, TextModel::Loading) {
            return;
        }
        self.collection.compose.model = TextModel::Unloaded;
        self.ensure_text_model(cx);
        cx.notify();
    }

    pub(super) fn compose_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (kind, title, placeholder, example, data) = match self.collection.tab {
            Tab::Roles => (
                Kind::Role,
                "起草角色",
                "需要什么专长？判断标准是什么？",
                "帮我建一位原话核对员，区分访谈原话、作者解释和待证实的推测。",
                "能力名称、标识和工具名",
            ),
            Tab::Teams => (
                Kind::Team,
                "起草团队",
                "想让谁一起做什么？可以直接说分工",
                "组一支访谈分析团队，有人归纳需求，有人核查引文，有人寻找反例。",
                "角色名、标识、说明及能力名、标识、工具名",
            ),
            Tab::Hooks => (
                Kind::Hook,
                "起草 Hook",
                "何时触发？希望它做什么？",
                "工作流结束后，提供启动后续工作流的选项。",
                "角色名称、标识和说明",
            ),
            Tab::Workflows => (
                Kind::Workflow,
                "发送给模型设计团队",
                WORKFLOW_GOAL,
                "整理访谈结论并附原话，交稿前请独立角色复核，缺少原话就退回。",
                "角色名、标识、说明及团队名、说明、成员标识",
            ),
            Tab::Tools => return div().into_any_element(),
        };
        self.ensure_text_model(cx);
        let p = self.palette;
        let input = self.collection.compose.input(kind, placeholder, window, cx);
        let pending = self.collection.compose.pending.is_some();
        let (model, status, color, refresh) = match self.text_model() {
            None => (None, "正在读取本机 Pi 模型配置…".into(), p.muted, None),
            Some(Err(error)) => (
                None,
                format!("无法读取起草模型 · {error}"),
                p.danger,
                Some("重试"),
            ),
            Some(Ok(model)) => (
                Some(model.to_owned()),
                format!("起草模型 · {model}"),
                p.ink,
                Some("刷新模型"),
            ),
        };
        let model_row = row()
            .flex_wrap()
            .gap_1()
            .child(label(status, CAPTION, color).min_w_0())
            .children(refresh.filter(|_| !pending).map(|title| {
                let control = if model.is_some() {
                    icon_button("reload-compose-model", "refresh-cw", p).size(px(26.))
                } else {
                    button("reload-compose-model", title, p, false)
                };
                control
                    .aria_label(format!("{title} · 读取本机 Pi 模型配置"))
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_text_model(cx)))
            }));
        let composing = input.read(cx).is_composing();
        let empty = input.read(cx).value().trim().is_empty();
        let mut actions = row().flex_wrap().gap_2();
        if pending {
            actions = actions.child(label("正在起草…", CAPTION, p.muted)).child(
                button("cancel-compose", "取消起草", p, false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.collection.compose.cancel();
                        cx.notify();
                    },
                )),
            );
        } else {
            let enabled = model.is_some() && !empty && !composing;
            let field = input.clone();
            actions = actions.child(
                button_enabled("start-compose", title, p, true, enabled).when_some(
                    model.filter(|_| enabled),
                    |b, model| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            this.start_compose(kind, field.clone(), &model, window, cx)
                        }))
                    },
                ),
            );
            if composing {
                actions = actions.child(label("请先确认输入法中的文字。", CAPTION, p.warn));
            } else if empty {
                let field = input.clone();
                actions = actions.child(button("example-compose", "填入示例", p, false).on_click(
                    cx.listener(move |this, _, window, cx| {
                        let state = field.read(cx);
                        if state.is_composing() {
                            cx.notify();
                            return;
                        }
                        if state.value().trim().is_empty() {
                            let text = match (kind, this.collection.shelf.roles.first()) {
                                (Kind::Hook, Some(role)) => format!(
                                    "请{}在输入框给出旁注，标出缺少原话支持的推断。",
                                    role.name
                                ),
                                _ => example.to_owned(),
                            };
                            field.update(cx, |state, cx| state.set_value(text, window, cx));
                            cx.notify();
                        }
                    }),
                ));
            }
        }
        col()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(p.card)
            .child(
                Textarea::new(&input)
                    .aria_label(placeholder)
                    .disabled(pending)
                    .w_full()
                    .flex_none(),
            )
            .child(model_row)
            .child(
                row().flex_wrap().gap_2().child(actions).child(
                    label(
                        if kind == Kind::Workflow {
                            format!("发送目标和库中{data}，可能计费。模型不调用工具。目标带入简报，仅生成可编辑工作流，不派单。")
                        } else {
                            format!("向模型发送要求和库中{data}。仅起草，可能计费。")
                        },
                        CAPTION,
                        p.muted,
                    )
                    .flex_1()
                    .min_w(px(180.)),
                ),
            )
            .children(
                self.collection
                    .compose
                    .error
                    .as_ref()
                    .map(|e| label(e.clone(), CAPTION, p.danger)),
            )
            .into_any_element()
    }

    fn start_compose(
        &mut self,
        kind: Kind,
        input: Entity<TextareaState>,
        model: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = input.read(cx);
        if state.is_composing() {
            // A click can arrive before the button and IME hint have redrawn.
            cx.notify();
            return;
        }
        let request = state.value();
        if self.text_model() != Some(Ok(model))
            || self.collection.compose.pending.is_some()
            || self.collection.editing
            || request.trim().is_empty()
        {
            return;
        }
        let model = model.to_owned();
        let tab = self.collection.tab;
        let shelf = self.collection.shelf.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.collection.compose.pending = Some(stop.clone());
        self.collection.compose.error = None;
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let signal = stop.clone();
            let (shelf, request, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = authoring::draft(kind, &request, &shelf, &signal, &model);
                    (shelf, request, result)
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                this.collection.compose.pending = None;
                cx.notify();
                if this.model.page != Page::Library
                    || this.collection.tab != tab
                    || this.collection.editing
                {
                    return;
                }
                if this.collection.shelf != shelf
                    || input.read(cx).is_composing()
                    || input.read(cx).value() != request
                {
                    this.collection.compose.error = Some("要求或协作库已变更，请重新起草。".into());
                    return;
                }
                match result.and_then(|proposal| this.review_composed(proposal, shelf, &request)) {
                    Ok(()) => {
                        this.collection.compose.inputs.retain(|(k, _)| *k != kind);
                        this.model.notice = "草稿待确认，可继续修改。".into();
                        window.focus(&this.focus, cx);
                        this.after_update(window, cx);
                    }
                    Err(error) => {
                        this.collection.compose.error = Some(orbita::pi::sessions::display_text(
                            &format!("起草失败 · {error:#}"),
                        ))
                    }
                }
            });
        })
        .detach();
    }

    fn review_composed(
        &mut self,
        proposal: Proposal,
        mut working: Shelf,
        request: &str,
    ) -> anyhow::Result<()> {
        self.collection.deleting = false;
        let id = match proposal {
            Proposal::Workflow(raw) => {
                self.model.studio_template(raw, request.to_owned())?;
                self.board = Default::default();
                self.build.sync_starter(&self.model, false);
                return Ok(());
            }
            Proposal::Role(role) => {
                let id = role.id.clone();
                working.roles.push(role);
                id
            }
            Proposal::Team(team, roles) => {
                let id = team.id.clone();
                working.roles.extend(roles);
                working.teams.push(team);
                id
            }
            Proposal::Hook(hook) => {
                let id = hook.id.clone();
                working.hooks.push(hook);
                id
            }
        };
        self.reset_asset_editor();
        self.collection.working = working;
        self.collection.selected = Some(id);
        self.collection.editing = true;
        Ok(())
    }
}
