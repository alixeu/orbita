//! Studio rule navigation. Only explicit commits can mutate the shared draft.
use super::{Design, Key, Model, inspector};
use anyhow::{Context, Result, ensure};
use orbita_app::engine::workflows::{Event, Hook};

mod catalog;
pub(crate) use catalog::check_activation;
pub use catalog::{Form, Group, action, groups, raw, target};
mod semantics;
pub use semantics::{
    FieldChoice, condition_text, fields, operator_label, tool_label, trigger_allowed,
};
mod declaration;
pub use declaration::{Edit, Probe, delivery_issue, scope, tools};

pub const AGENT_MODEL: Key = Key::Studio(45);
pub const TRIAL: Key = Key::Studio(44);
pub const MESSAGE: Key = Key::Studio(42);
pub const VALUE: Key = Key::Studio(43);
pub const LOCAL: &str = "tool:notify_local";
pub const SEND: &str = "tool:thread_send";
pub const NAME: Key = Key::Studio(41);
pub const SAMPLE: Key = Key::Studio(40);
pub const FORK_UNAVAILABLE: &str = "工作流或角色开始前还没有可验证的来源会话。要分叉提问，请选择工具调用前后、角色返回时或工作流结束后。";

pub fn fork_allowed(event: Event) -> bool {
    matches!(
        event,
        Event::BeforeTool | Event::AfterTool | Event::AfterAgent | Event::AfterWorkflow
    )
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Filter {
    #[default]
    All,
    Sync,
    Async,
    Global,
    Web,
}

impl Filter {
    pub fn matches(self, d: &Design, h: &Hook) -> bool {
        match self {
            Self::All => true,
            Self::Sync => !h.asynchronous,
            Self::Async => h.asynchronous,
            Self::Global => h.event.global(),
            Self::Web => !h.event.global() && d.is_web(&h.role),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    Create(Option<String>),
    Named(Option<usize>),
    AddSource,
    Unify,
    RemoveSource,
    SelectSource(usize),
    Target(Option<String>),
    Hooks(Option<String>),
    Hook(Hook),
    Preview,
    Duplicate(usize),
    Try(Hook),
    TrialField(String),
    TrialSet(String),
    TrialApply { as_integer: bool },
    RecordTrial(String),
    Filter(Filter),
    Reorder(Hook, bool),
    Scope(String),
    Event(Event),
    Handler(String),
    Recipient(String),
    Forward(bool),
    Attach(String, bool),
    MatchAny(bool),
    PickField(String),
    Compare(String),
    SetValue(String),
    Ask(String),
    AgentSettings,
    AgentModel(String),
    AgentThinking(Option<String>),
    SaveAgent,
    AddCondition { as_integer: bool },
    RemoveCondition(usize),
    Tool(String),
    Status(&'static str),
    Position(usize),
    Save,
    Delete,
    Confirm,
    Delivery,
    Back,
    Close,
}

pub enum Sheet {
    Named(Box<Form>),
    Ledger(Filter),
    List(String),
    Edit(Box<Edit>),
    Preview(Probe),
    Agent {
        base: Box<Design>,
        id: String,
        thinking: Option<String>,
    },
}

#[derive(Default)]
pub struct State {
    stack: Vec<Sheet>,
    pub confirming_delete: bool,
}

impl State {
    pub fn open(&self) -> bool {
        !self.stack.is_empty()
    }
    pub fn sheet(&self) -> Option<&Sheet> {
        self.stack.last()
    }
    pub fn back(&self) -> bool {
        self.stack.len() > 1
    }
    fn pop(&mut self) {
        self.stack.pop();
        self.confirming_delete = false;
    }
}

impl Model {
    fn open_rule_edit(&mut self, edit: Edit) {
        let prompt = edit.hook.prompt.clone();
        self.inputs.insert(MESSAGE, edit.message.clone());
        self.inputs.remove(&VALUE);
        self.studio.rules.stack.push(Sheet::Edit(Box::new(edit)));
        self.set_input(SAMPLE, prompt);
    }

    pub(crate) fn rules_command(&mut self, cmd: Command) -> Result<()> {
        use Command::*;
        let cmd = match cmd {
            Named(None) => Create(None),
            other => other,
        };
        let draft = self.studio.draft.as_ref().context("请先打开一份草稿。")?;
        let rules = &mut self.studio.rules;
        if rules.confirming_delete && !matches!(cmd, Confirm | Back | Close) {
            anyhow::bail!("请确认或取消当前操作。");
        }
        let message = self.inputs.get(&MESSAGE).cloned().unwrap_or_default();
        let value = self.inputs.get(&VALUE).cloned().unwrap_or_default();
        match rules.stack.last_mut() {
            Some(Sheet::Named(f)) => {
                if f.compatible() {
                    for s in &mut f.sources {
                        s.message.clone_from(&message);
                    }
                } else {
                    f.sources[f.selected].message = message;
                }
                f.sources[f.selected].value = value;
            }
            Some(Sheet::Edit(e)) => {
                e.message = message;
                e.value = value;
            }
            _ => {}
        }
        match cmd {
            AgentSettings => {
                let edit = match rules.sheet() {
                    Some(Sheet::Named(f)) if f.base.as_ref() == draft => f.current(),
                    Some(Sheet::Edit(e)) => e,
                    _ => anyhow::bail!("草稿已更改，请重新打开规则。"),
                };
                ensure!(fork_allowed(edit.hook.event), FORK_UNAVAILABLE);
                let id = edit
                    .hook
                    .handler
                    .strip_prefix("agent:")
                    .filter(|id| edit.hook.asynchronous && draft.role(id).is_object())
                    .context("请先选择异步询问角色。")?
                    .to_owned();
                self.inputs
                    .insert(AGENT_MODEL, edit.model.clone().unwrap_or_default());
                let thinking = edit.thinking.clone();
                rules.stack.push(Sheet::Agent {
                    base: Box::new(draft.clone()),
                    id,
                    thinking,
                });
            }
            AgentModel(_) | AgentThinking(_) | SaveAgent => {
                let Some((Sheet::Agent { base, id, thinking }, stack)) =
                    rules.stack.split_last_mut()
                else {
                    anyhow::bail!("请重新打开分叉设置。")
                };
                ensure!(base.as_ref() == draft, "草稿已更改，请重新选择角色。");
                let model = self
                    .inputs
                    .get(&AGENT_MODEL)
                    .map_or("", String::as_str)
                    .trim();
                let effective = if model.is_empty() {
                    draft.role(id)["model"].as_str().unwrap_or_default()
                } else {
                    model
                };
                let supported = |level: &str| {
                    self.editing
                        .role_levels(effective)
                        .iter()
                        .any(|v| v == level)
                };
                match cmd {
                    AgentModel(name) => {
                        if name != model {
                            *thinking = None;
                        }
                        self.inputs.insert(AGENT_MODEL, name);
                    }
                    AgentThinking(level) => {
                        ensure!(
                            level.as_deref().is_none_or(supported),
                            "所选模型不支持此思考强度。"
                        );
                        *thinking = level;
                    }
                    SaveAgent => {
                        let sources: &mut [Edit] = match stack.last_mut() {
                            Some(Sheet::Named(form)) => {
                                if form.compatible() {
                                    &mut form.sources
                                } else {
                                    std::slice::from_mut(&mut form.sources[form.selected])
                                }
                            }
                            Some(Sheet::Edit(edit)) => std::slice::from_mut(edit.as_mut()),
                            _ => anyhow::bail!("请重新打开规则。"),
                        };
                        let selected = (!model.is_empty()).then(|| model.to_owned());
                        if let Some(level) = thinking.as_deref() {
                            ensure!(
                                (sources[0].model == selected
                                    && sources[0].thinking.as_deref() == Some(level))
                                    || supported(level),
                                "请为所选模型重新选择思考强度。"
                            );
                        }
                        for source in sources {
                            source.model.clone_from(&selected);
                            source.thinking.clone_from(thinking);
                        }
                        rules.pop();
                    }
                    _ => unreachable!(),
                }
            }
            Create(scope) => {
                let (mut form, _) = Form::new(draft, None)?;
                let source = &mut form.sources[0];
                if let Some(id) = scope {
                    if id.is_empty() {
                        source.change(
                            draft,
                            Event(orbita_app::engine::workflows::Event::AfterWorkflow),
                        )?;
                    } else {
                        source.change(draft, Scope(id))?;
                    }
                }
                let choices = source.choices(draft);
                if let Some(id) = choices.iter().find_map(|s| s.strip_prefix("agent:")) {
                    source.change(draft, Ask(id.into()))?;
                } else if !choices.iter().any(|name| name == LOCAL) {
                    anyhow::bail!("当前来源没有可用动作，请先配置可提问的角色。");
                }
                rules.stack.push(Sheet::Named(Box::new(form)));
                for key in [NAME, SAMPLE, MESSAGE, VALUE] {
                    self.inputs.remove(&key);
                }
            }
            Named(_) | Duplicate(_) => {
                let (form, name) = match cmd {
                    Named(index) => Form::new(draft, index)?,
                    Duplicate(index) => Form::duplicate(draft, index)?,
                    _ => unreachable!(),
                };
                let prompt = form.current().hook.prompt.clone();
                self.inputs.insert(MESSAGE, form.current().message.clone());
                self.inputs.remove(&VALUE);
                rules.stack.push(Sheet::Named(Box::new(form)));
                self.set_input(NAME, name);
                self.set_input(SAMPLE, prompt);
            }
            Save | Delete | Confirm | Preview if matches!(rules.sheet(), Some(Sheet::Named(_))) => {
                let Some(Sheet::Named(form)) = rules.sheet() else {
                    unreachable!()
                };
                if matches!(cmd, Delete) {
                    ensure!(form.existing(), "请先选择已有规则。");
                    rules.confirming_delete = true;
                    return Ok(());
                }
                let delete = matches!(cmd, Confirm);
                ensure!(!delete || rules.confirming_delete, "没有待确认的修改。");
                let next = form.apply(
                    draft,
                    self.inputs.get(&NAME).map_or("", String::as_str),
                    self.inputs.get(&SAMPLE).map_or("", String::as_str),
                    delete,
                )?;
                if matches!(cmd, Preview) {
                    let probe = form.current().probe(&next);
                    self.inputs.remove(&TRIAL);
                    rules.stack.push(Sheet::Preview(probe.temporary(next)));
                } else {
                    rules.pop();
                    self.studio.commit(next);
                }
            }
            Close => *rules = State::default(),
            Back => {
                if !std::mem::take(&mut rules.confirming_delete) {
                    rules.pop();
                }
            }
            Delivery => {
                *rules = State::default();
                self.inspector_command(inspector::Command::Delivery)?;
            }
            Hooks(id) => {
                if let Some(id) = id {
                    ensure!(
                        id.is_empty() || draft.role(&id).is_object(),
                        "找不到指定角色。"
                    );
                    if matches!(rules.sheet(), Some(Sheet::List(_))) {
                        rules.pop();
                    }
                    rules.stack.push(Sheet::List(id));
                } else {
                    if matches!(rules.sheet(), Some(Sheet::List(_))) {
                        rules.pop();
                    }
                    if !matches!(rules.sheet(), Some(Sheet::Ledger(_))) {
                        rules.stack.push(Sheet::Ledger(self::Filter::All));
                    }
                }
            }
            Filter(f) => match rules.stack.last_mut() {
                Some(Sheet::Ledger(old)) => *old = f,
                _ => rules.stack.push(Sheet::Ledger(f)),
            },
            Hook(h) if raw(draft, &h)["name"].is_string() => {
                let (index, selected) = groups(draft)
                    .iter()
                    .enumerate()
                    .find_map(|(index, group)| {
                        group
                            .hooks
                            .iter()
                            .position(|source| source == &h)
                            .map(|selected| (index, selected))
                    })
                    .context("规则已更改，请重新打开。")?;
                self.rules_command(Named(Some(index)))?;
                self.rules_command(SelectSource(selected))?;
            }
            Hook(h) => self.open_rule_edit(Edit::new(draft, scope(&h).to_owned(), Some(h))?),
            Reorder(h, down) => {
                let next = declaration::reorder(draft, &h, down)?;
                if &next != draft {
                    self.studio.commit(next);
                }
            }
            Preview | Try(_) => {
                let probe = match (&cmd, rules.sheet()) {
                    (_, Some(Sheet::Edit(e))) => {
                        let next = e.apply(
                            draft,
                            self.inputs.get(&SAMPLE).map_or("", String::as_str),
                            false,
                        )?;
                        e.probe(&next).temporary(next)
                    }
                    (Try(h), _) => Probe::new(draft, scope(h), Some(h)),
                    (_, Some(Sheet::List(id))) => Probe::new(draft, id, None),
                    _ => Probe::new(draft, draft.entry(), None),
                };
                self.inputs.remove(&TRIAL);
                rules.stack.push(Sheet::Preview(probe));
            }
            Save | Delete | Confirm => {
                let Some(Sheet::Edit(edit)) = rules.sheet() else {
                    anyhow::bail!("请重新打开要修改的规则。")
                };
                if matches!(cmd, Delete) {
                    ensure!(edit.original.is_some(), "请先选择已有规则。");
                    rules.confirming_delete = true;
                    return Ok(());
                }
                let delete = matches!(cmd, Confirm);
                ensure!(!delete || rules.confirming_delete, "没有待确认的修改。");
                let next = edit.apply(
                    draft,
                    self.inputs.get(&SAMPLE).map_or("", String::as_str),
                    delete,
                )?;
                rules.pop();
                self.studio.commit(next);
            }
            _ => match rules.stack.last_mut() {
                Some(Sheet::Named(form)) => {
                    let refresh =
                        !form.compatible() && matches!(cmd, SelectSource(_) | RemoveSource);
                    form.change(
                        draft,
                        cmd,
                        self.inputs.get(&SAMPLE).map_or("", String::as_str),
                    )?;
                    self.inputs.insert(VALUE, form.current().value.clone());
                    if refresh {
                        self.inputs.insert(MESSAGE, form.current().message.clone());
                        self.inputs
                            .insert(SAMPLE, form.current().hook.prompt.clone());
                    }
                }
                Some(Sheet::Preview(p)) => {
                    if let TrialApply { as_integer } = cmd {
                        p.sample(
                            self.inputs.get(&TRIAL).map_or("", String::as_str),
                            as_integer,
                        )?;
                    } else {
                        p.change(draft, cmd)?;
                    }
                    self.inputs.remove(&TRIAL);
                }
                Some(Sheet::List(id)) => {
                    let Scope(next) = cmd else {
                        anyhow::bail!("请先选择规则。")
                    };
                    ensure!(
                        next.is_empty() || draft.role(&next).is_object(),
                        "找不到指定角色。"
                    );
                    *id = next;
                }
                Some(Sheet::Edit(e)) => {
                    e.change(draft, cmd)?;
                    self.inputs.insert(VALUE, e.value.clone());
                }
                _ => anyhow::bail!("请先选择规则。"),
            },
        }
        Ok(())
    }
}
