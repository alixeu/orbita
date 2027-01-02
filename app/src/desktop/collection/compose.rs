use super::Tab;
use crate::desktop::input::standalone;
use crate::desktop::{
    Desktop, Page,
    ui::{BODY, CAPTION, button, button_enabled, col, icon_button, label, row},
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
    Loaded(Result<authoring::Models, String>),
}

struct Exchange {
    kind: Kind,
    request: String,
    model: String,
    progress: String,
    draft: Option<(Proposal, Shelf, String)>,
    goal: String,
    diagnostic: Option<String>,
    opened: bool,
}

impl Exchange {
    fn reply(&self) -> String {
        let Some((proposal, _, _)) = &self.draft else {
            return self.progress.clone();
        };
        match proposal {
            Proposal::Role(role) => format!("{}\n{}\n{}", role.name, role.description, role.prompt),
            Proposal::Team(team, roles) => {
                let mut lines = vec![team.name.clone(), team.description.clone()];
                lines.extend(
                    roles
                        .iter()
                        .map(|role| format!("{} · {}", role.name, role.description)),
                );
                lines.join("\n")
            }
            Proposal::Hook(hook) => {
                use orbita::workflow::library::HookAction;
                match &hook.action {
                    HookAction::Composer { prompt, .. } => format!("{}\n{prompt}", hook.name),
                    HookAction::Workflow { event, rule } => format!(
                        "{} · {event}\n{}",
                        hook.name,
                        rule["prompt"]
                            .as_str()
                            .or_else(|| rule["handler"].as_str())
                            .unwrap_or_default()
                    ),
                }
            }
            Proposal::Workflow(raw) => {
                let mut lines = vec![raw["name"].as_str().unwrap_or_default().to_owned()];
                if let Some(roles) = raw["roles"].as_object() {
                    for (id, role) in roles {
                        let name = role["name"].as_str().unwrap_or(id);
                        let description = role["description"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .or_else(|| role["prompt"].as_str())
                            .unwrap_or_default();
                        lines.push(format!("{name} · {description}"));
                    }
                }
                lines.join("\n")
            }
        }
    }
}

#[derive(Default)]
pub(in crate::desktop) struct Compose {
    model: TextModel,
    choice: Option<(String, String)>,
    choosing: bool,
    history: Vec<Exchange>,
    inputs: Vec<(Kind, Entity<TextareaState>)>,
    pending: Option<Arc<AtomicBool>>,
    error: Option<String>,
}

impl Compose {
    pub(in crate::desktop) fn is_generating(&self) -> bool {
        self.pending.is_some()
    }

    pub(in crate::desktop) fn has_draft(&self, cx: &App) -> bool {
        self.history.iter().any(|e| e.draft.is_some() && !e.opened)
            || self
                .inputs
                .iter()
                .any(|(_, input)| !input.read(cx).value().trim().is_empty())
    }

    pub(in crate::desktop) fn cancel(&mut self) {
        if let Some(stop) = self.pending.take() {
            stop.store(true, Ordering::Release);
            if let Some(last) = self.history.last_mut() {
                last.progress = "已停止生成，要求已保留。".into();
            }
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
        if !self.open_collection(Tab::Workflows, window, cx) || goal.trim().is_empty() {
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

    pub(in crate::desktop) fn quick_model(
        &self,
        role: &orbita::workflow::library::Role,
    ) -> Option<Result<(String, String), &str>> {
        let catalog = match &self.collection.compose.model {
            TextModel::Loaded(Ok(catalog)) => catalog,
            TextModel::Loaded(Err(error)) => return Some(Err(error)),
            _ => return None,
        };
        let selector = if role.model.is_empty() {
            catalog.selected.as_deref()
        } else {
            Some(role.model.as_str())
        };
        let Some(choice) = catalog
            .models
            .iter()
            .find(|model| Some(model.id.as_str()) == selector)
        else {
            return Some(Err("请在本机 Pi 配置中确认角色模型或默认模型。"));
        };
        let level = if role.thinking.is_empty() {
            &choice.thinking
        } else {
            &role.thinking
        };
        if !choice.levels.contains(level) {
            return Some(Err("该模型不支持角色指定的思考强度。"));
        }
        Some(Ok((choice.id.clone(), level.clone())))
    }

    pub(in crate::desktop) fn ensure_text_model(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.collection.compose.model, TextModel::Unloaded) {
            return;
        }
        self.collection.compose.model = TextModel::Loading;
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_spawn(async { authoring::models() })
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

    fn compose_selection(&self) -> Option<(&str, &str)> {
        let compose = &self.collection.compose;
        let TextModel::Loaded(Ok(catalog)) = &compose.model else {
            return None;
        };
        if let Some((model, level)) = &compose.choice {
            return catalog
                .models
                .iter()
                .any(|m| &m.id == model && m.levels.contains(level))
                .then_some((model, level));
        }
        let model = catalog
            .models
            .iter()
            .find(|m| Some(&m.id) == catalog.selected.as_ref())?;
        Some((&model.id, &model.thinking))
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
                "生成工作流",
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
        let selection = self
            .compose_selection()
            .map(|(id, level)| (id.to_owned(), level.to_owned()));
        let compose = &self.collection.compose;
        let status = match (&compose.model, &selection) {
            (_, Some((model, level))) => format!("{model} · 思考强度 {level}"),
            (TextModel::Loaded(Err(error)), _) => format!("无法读取起草模型 · {error}"),
            (TextModel::Loaded(Ok(catalog)), _) if catalog.models.is_empty() => {
                "本机 Pi 暂无可用模型，请在 Pi 中登录后刷新。".into()
            }
            (TextModel::Loaded(Ok(_)), _) => "请选择可用的 Pi 模型和思考强度".into(),
            _ => "正在读取本机 Pi 模型配置…".into(),
        };
        let mut model_row = row()
            .flex_wrap()
            .gap_1()
            .child(label(status, CAPTION, if p.experimental { p.ok } else { p.ink }).min_w_0());
        let mut choices = col().gap_1();
        if !pending {
            model_row = model_row.child(
                icon_button("reload-compose-model", "refresh-cw", p)
                    .size(px(26.))
                    .aria_label("刷新 Pi 模型")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_text_model(cx))),
            );
            if let TextModel::Loaded(Ok(catalog)) = &compose.model
                && !catalog.models.is_empty()
            {
                model_row = model_row.child(
                    button(
                        "choose-compose-model",
                        "模型与思考强度",
                        p,
                        compose.choosing,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let compose = &mut this.collection.compose;
                        compose.choosing = !compose.choosing;
                        cx.notify();
                    })),
                );
                if compose.choosing {
                    for model in &catalog.models {
                        let mut options = row().flex_wrap().gap_1().child(label(
                            model.id.clone(),
                            CAPTION,
                            p.ink,
                        ));
                        for level in &model.levels {
                            let target = (model.id.clone(), level.clone());
                            options = options.child(
                                button(
                                    format!("compose-{}-{level}", model.id),
                                    level.clone(),
                                    p,
                                    selection.as_ref() == Some(&target),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.collection.compose.choice = Some(target.clone());
                                        this.collection.compose.choosing = false;
                                        cx.notify();
                                    },
                                )),
                            );
                        }
                        choices = choices.child(options);
                    }
                }
            }
        }
        let composing = input.read(cx).is_composing();
        let empty = input.read(cx).value().trim().is_empty();
        let mut actions = row().flex_wrap().gap_2();
        if pending {
            let stage = self
                .collection
                .compose
                .history
                .last()
                .unwrap()
                .progress
                .clone();
            actions = actions.child(label(stage, CAPTION, p.muted)).child(
                button("cancel-compose", "停止生成", p, false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.collection.compose.cancel();
                        cx.notify();
                    },
                )),
            );
        } else {
            let enabled = selection.is_some() && !empty && !composing;
            let field = input.clone();
            actions = actions.child(
                button_enabled("start-compose", title, p, true, enabled).when_some(
                    selection.filter(|_| enabled),
                    |b, (model, level)| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            this.start_compose(
                                kind,
                                field.clone(),
                                (model.as_str(), level.as_str()),
                                None,
                                window,
                                cx,
                            )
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
        let mut history = col().gap_2().flex_none();
        let mut can_revise = false;
        for (index, exchange) in self
            .collection
            .compose
            .history
            .iter()
            .enumerate()
            .rev()
            .filter(|(index, e)| {
                e.kind == kind && (!pending || index + 1 != self.collection.compose.history.len())
            })
        {
            let mut entry = col()
                .gap_1()
                .when(p.experimental, |s| {
                    s.flex_none()
                        .min_w_0()
                        .border_l_2()
                        .border_color(if exchange.draft.is_some() {
                            p.ink
                        } else {
                            p.accent_fill
                        })
                        .pl_3()
                        .py_1()
                })
                .child(label(
                    format!(
                        "你 · {}",
                        orbita::pi::sessions::display_text(&exchange.request)
                    ),
                    CAPTION,
                    p.ink,
                ))
                .child(label(exchange.model.clone(), CAPTION, p.muted));
            if let Some((_, shelf, _)) = &exchange.draft {
                if shelf == &self.collection.shelf && !pending {
                    let field = input.clone();
                    let revise = button_enabled(
                        format!("compose-follow-{index}"),
                        "按输入补充修改",
                        p,
                        false,
                        !empty && !composing,
                    );
                    let mut controls = row().gap_2().flex_wrap().child(
                        button(format!("compose-open-{index}"), "打开草稿", p, true).on_click(
                            cx.listener(move |this, _, w, cx| this.open_composed(index, w, cx)),
                        ),
                    );
                    if let Some((model, level)) = self
                        .compose_selection()
                        .map(|(m, l)| (m.to_owned(), l.to_owned()))
                    {
                        can_revise = true;
                        controls =
                            controls.child(revise.on_click(cx.listener(move |this, _, w, cx| {
                                this.start_compose(
                                    kind,
                                    field.clone(),
                                    (model.as_str(), level.as_str()),
                                    Some(index),
                                    w,
                                    cx,
                                );
                            })));
                    }
                    entry = entry.child(controls);
                } else if shelf != &self.collection.shelf {
                    entry = entry.child(label("协作库已变化，请重新生成。", CAPTION, p.warn));
                }
            }
            if let Some(detail) = &exchange.diagnostic {
                let detail = detail.clone();
                entry = entry.child(
                    button(format!("compose-reason-{index}"), "查看详细原因", p, false).on_click(
                        cx.listener(move |_, _, w, cx| {
                            drop(w.prompt(
                                PromptLevel::Warning,
                                "起草失败",
                                Some(&detail),
                                &["好"],
                                cx,
                            ));
                        }),
                    ),
                );
            }
            history = history.child(entry.child(label(
                orbita::pi::sessions::display_text(&exchange.reply()),
                if p.experimental { BODY } else { CAPTION },
                p.ink,
            )));
        }
        col()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(p.card)
            .when(p.experimental, |s| s.rounded(px(0.)).bg(p.panel)
                .gap_1().px_1().py_2())
            .child(
                standalone(Textarea::new(&input)
                    .aria_label(placeholder)
                    .disabled(pending)
                    .w_full()
                    .flex_none(), p),
            )
            .child(model_row)
            .child(choices)
            .child(
                row().flex_wrap().gap_2().child(actions).child(
                    label(
                        format!("本机 Pi 将收到要求及库中{data}。可能计费，不调用工具或派单。记录仅在本窗保留。"),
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
            .when(can_revise, |view| view.child(label("补充修改时会附上原始要求和所选草稿。", CAPTION, p.muted)))
            .child(history)
            .into_any_element()
    }

    fn start_compose(
        &mut self,
        kind: Kind,
        input: Entity<TextareaState>,
        selection: (&str, &str),
        previous: Option<usize>,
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
        let (model, level) = selection;
        if self.compose_selection() != Some((model, level))
            || self.collection.compose.pending.is_some()
            || self.collection.editing
            || request.trim().is_empty()
        {
            return;
        }
        let Ok(progress) = authoring::DraftProgress::new() else {
            self.collection.compose.error = Some("无法创建起草进度记录，请检查临时目录。".into());
            cx.notify();
            return;
        };
        let progress = Arc::new(progress);
        let model = model.to_owned();
        let level = level.to_owned();
        let tab = self.collection.tab;
        let shelf = self.collection.shelf.clone();
        let previous = if let Some(i) = previous {
            let exchange = &self.collection.compose.history[i];
            let Some((_, base, output)) = &exchange.draft else {
                return;
            };
            if exchange.kind != kind || base != &shelf {
                return;
            }
            Some((exchange.goal.clone(), output.clone()))
        } else {
            None
        };
        let goal = previous
            .as_ref()
            .map_or_else(|| request.to_string(), |(goal, _)| goal.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let compose = &mut self.collection.compose;
        let index = compose.history.len();
        compose.history.push(Exchange {
            kind,
            request: request.to_string(),
            goal,
            model: format!("{model} · 思考强度 {level}"),
            progress: "正在等待 Pi 返回…".into(),
            draft: None,
            diagnostic: None,
            opened: false,
        });
        compose.pending = Some(stop.clone());
        compose.error = None;
        compose.choosing = false;
        cx.notify();
        let observer = progress.clone();
        let active = stop.clone();
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let observer = observer.clone();
                let status = cx.background_spawn(async move { observer.status() }).await;
                if !weak
                    .update(cx, |this, cx| {
                        let compose = &mut this.collection.compose;
                        if !compose
                            .pending
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &active))
                        {
                            return false;
                        }
                        let exchange = &mut compose.history[index];
                        match status {
                            Ok(Some(text)) if text != exchange.progress => {
                                exchange.progress = text;
                                cx.notify();
                            }
                            Err(error) => {
                                exchange.progress = format!("无法读取进度 · {error}");
                                cx.notify();
                                return false;
                            }
                            _ => {}
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |weak, cx| {
            let signal = stop.clone();
            let (shelf, request, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = authoring::draft(
                        kind,
                        &request,
                        &shelf,
                        authoring::DraftContext {
                            stop: &signal,
                            model: &model,
                            thinking: &level,
                            progress: &progress,
                            previous: previous
                                .as_ref()
                                .map(|(goal, output)| (goal.as_str(), output.as_str())),
                        },
                    );
                    (shelf, request, result)
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                this.collection.compose.pending = None;
                cx.notify();
                let exchange = &mut this.collection.compose.history[index];
                if this.model.page != Page::Library
                    || this.collection.tab != tab
                    || this.collection.editing
                    || this.collection.shelf != shelf
                    || input.read(cx).is_composing()
                    || input.read(cx).value() != request
                {
                    exchange.progress = "页面、要求或协作库已变更，请重新起草。".into();
                    return;
                }
                match result {
                    Ok((proposal, output)) => {
                        exchange.draft = Some((proposal, shelf, output));
                        input.update(cx, |state, cx| state.set_value("", window, cx));
                    }
                    Err(error) => {
                        exchange.progress = format!("起草失败 · {error}");
                        if error.chain().len() > 1 {
                            exchange.diagnostic =
                                Some(orbita::pi::sessions::display_text(&format!("{error:#}")));
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn open_composed(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.collection.reload(self.model.library.root());
        let compose = &self.collection.compose;
        if compose.pending.is_some()
            || self.collection.editing
            || self.collection.load_error.is_some()
        {
            return;
        }
        let exchange = &compose.history[index];
        let Some((proposal, shelf, _)) = &exchange.draft else {
            return;
        };
        if shelf != &self.collection.shelf {
            cx.notify();
            return;
        }
        let goal = exchange.goal.clone();
        match self.review_composed(proposal.clone(), shelf.clone(), &goal) {
            Ok(()) => {
                self.collection.compose.history[index].opened = true;
                self.model.notice = "草稿待确认，可继续修改。".into();
                window.focus(&self.focus, cx);
                self.after_update(window, cx);
            }
            Err(error) => {
                self.collection.compose.error = Some(orbita::pi::sessions::display_text(&format!(
                    "打开草稿失败 · {error:#}"
                )))
            }
        }
        cx.notify();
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
