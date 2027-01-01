use super::{Command, Design, Event, Hook};
use anyhow::{Context, Result, ensure};
use orbita::workflow::{
    hooks,
    semantics::{self, Action},
    template,
};
use serde_json::{Value, json};

/// The empty ID denotes the root in the picker. At runtime global events
/// use the entry role, even if there is also a role literally named "all".
pub fn scope(h: &Hook) -> &str {
    if h.event.global() { "" } else { &h.role }
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub fn tools(_d: &Design) -> Vec<String> {
    orbita::workflow::config::local_tool_names().to_vec()
}

fn has_check(d: &Design, id: &str) -> bool {
    array(&d.role(id)["hooks"]["after_agent"])
        .iter()
        .any(|step| step["handler"] == "run_checks")
}

fn can_review(d: &Design, id: &str, target: &str) -> bool {
    id != target && d.role(target).is_object() && !d.is_web(target) && !has_check(d, target)
}

pub fn delivery_issue(d: &Design) -> Option<String> {
    use orbita_app::engine::workflows;
    match workflows::Workflow::from_text(&d.raw.to_string()) {
        Ok(flow) => workflows::delivery_issue(&flow),
        Err(_) => Some("请先修正定义结构。".into()),
    }
}

pub(super) fn list<'a>(d: &'a mut Design, h: &Hook) -> Result<&'a mut Vec<Value>> {
    let owner = if h.event.global() {
        &mut d.raw
    } else {
        d.raw["roles"]
            .get_mut(&h.role)
            .context("找不到声明角色。")?
    };
    let entries = &mut owner["hooks"][h.event.name()];
    if entries.is_null() {
        *entries = json!([]);
    }
    entries.as_array_mut().context("事件声明必须为数组。")
}

pub(super) fn reorder(d: &Design, h: &Hook, down: bool) -> Result<Design> {
    ensure!(d.hooks().contains(h), "此规则已更改，请重新打开。");
    let mut next = d.clone();
    let siblings = list(&mut next, h)?;
    let at = if down {
        h.index.checked_add(1)
    } else {
        h.index.checked_sub(1)
    }
    .filter(|i| *i < siblings.len())
    .context("该事件内没有更多规则。")?;
    siblings.swap(h.index, at);
    Ok(next)
}

#[derive(Clone)]
pub struct Edit {
    pub original: Option<Hook>,
    pub id: String,
    pub hook: Hook,
    pub target: Option<String>,
    pub position: Option<usize>,
    pub message: String,
    pub recipient: String,
    pub forward: bool,
    pub attachments: Vec<String>,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub any: bool,
    pub conditions: Vec<Value>,
    pub field: String,
    pub op: String,
    pub value: String,
}

impl Edit {
    pub(super) fn new(d: &Design, id: String, original: Option<Hook>) -> Result<Self> {
        ensure!(id.is_empty() || d.role(&id).is_object(), "找不到声明角色。");
        if let Some(h) = &original {
            ensure!(
                scope(h) == id && d.hooks().contains(h),
                "此规则已更改，请重新打开。"
            );
        }
        let hook = original.clone().unwrap_or_else(|| Hook {
            role: if id.is_empty() {
                d.entry().to_owned()
            } else {
                id.clone()
            },
            handler: super::LOCAL.into(),
            event: if id.is_empty() {
                Event::AfterWorkflow
            } else {
                Event::AfterTool
            },
            tool: "delegate_task".into(),
            asynchronous: true,
            index: 0,
            prompt: String::new(),
        });
        let item = original
            .as_ref()
            .map(|old| super::raw(d, old))
            .unwrap_or(&Value::Null);
        Ok(Self {
            message: item["message"].as_str().unwrap_or_default().into(),
            recipient: original
                .as_ref()
                .and_then(|hook| d.hook_recipient(hook))
                .unwrap_or_default()
                .into(),
            forward: item["forward_result"] == true,
            attachments: item
                .get("fields")
                .map(|fields| serde_json::from_value(fields.clone()))
                .transpose()
                .context("请检查消息附带信息。")?
                .unwrap_or_default(),
            model: item["model"].as_str().map(str::to_owned),
            thinking: item["thinking"].as_str().map(str::to_owned),
            any: item["matcher"]["mode"] == "any",
            conditions: array(&item["matcher"]["conditions"]).to_vec(),
            field: String::new(),
            op: "equals".into(),
            value: String::new(),
            id,
            target: original
                .as_ref()
                .and_then(|h| super::target(d, h))
                .map(str::to_owned),
            original,
            hook,
            position: None,
        })
    }

    pub fn locked(&self) -> bool {
        matches!(
            self.hook.handler.as_str(),
            "collect_citations" | "run_checks" | "offer_handoff"
        )
    }

    pub fn inherits_agent(&self) -> bool {
        self.model.is_none()
            && self.thinking.is_none()
            && self.original.as_ref().is_some_and(|old| {
                old.handler == self.hook.handler && old.asynchronous && old.prompt.is_empty()
            })
    }

    pub fn choices(&self, d: &Design) -> Vec<String> {
        let h = &self.hook;
        let mut names = vec![];
        let registered = super::semantics::registered(&h.tool, h.event);
        if !d.is_web(&h.role) {
            if registered && super::semantics::declared("thread_send", Action::ThreadSend) {
                names.push(super::SEND.into());
            }
            let preset = semantics::local_notification();
            if (!h.event.tool() || registered)
                && preset.host_events.contains(&h.event.name())
                && super::semantics::declared(preset.id, Action::NotifyLocal)
            {
                names.push(super::LOCAL.into());
            }
        }
        if h.event == Event::AfterWorkflow {
            names.push("offer_handoff".into());
        }
        if h.event != Event::BeforeWorkflow {
            names.push("sample".into());
        }
        names.push("github_sync".into());
        if h.event == Event::AfterAgent {
            if d.is_web(&h.role) {
                names.push("collect_citations".into());
            } else if !d
                .hooks()
                .iter()
                .any(|s| s.handler.strip_prefix("agent:") == Some(&h.role))
            {
                names.push("run_checks".into());
            }
        }
        if !h.asynchronous || super::fork_allowed(h.event) {
            names.extend(
                d.ids()
                    .into_iter()
                    .filter(|id| can_review(d, &h.role, id))
                    .map(|id| format!("agent:{id}")),
            );
        } else if self.inherits_agent()
            && let Some(id) = h.handler.strip_prefix("agent:")
            && can_review(d, &h.role, id)
        {
            // Preserve an existing independent role action without offering a new fork.
            names.push(h.handler.clone());
        }
        names
    }

    pub(super) fn change(&mut self, d: &Design, cmd: Command) -> Result<()> {
        match cmd {
            Command::Scope(id) if id == self.id => (),
            Command::Event(event)
                if event == self.hook.event && event.global() == self.id.is_empty() => {}
            Command::Scope(id) => {
                ensure!(id.is_empty() || d.role(&id).is_object(), "找不到声明角色。");
                self.hook.role = if id.is_empty() {
                    d.entry().into()
                } else {
                    id.clone()
                };
                self.id = id;
                self.position = None;
            }
            Command::Event(event) => {
                if event.global() != self.id.is_empty() {
                    self.change(
                        d,
                        Command::Scope(if event.global() {
                            String::new()
                        } else {
                            d.entry().into()
                        }),
                    )?;
                }
                self.hook.event = event;
                self.field.clear();
                if event != Event::AfterTool {
                    self.forward = false;
                }
                if !event.tool() {
                    self.target = None;
                }
                if event.tool() && self.hook.tool.is_empty() {
                    self.hook.tool = "delegate_task".into();
                }
                self.position = None;
            }
            Command::Ask(id) => {
                ensure!(
                    super::fork_allowed(self.hook.event),
                    super::FORK_UNAVAILABLE
                );
                self.change(d, Command::Handler(format!("agent:{id}")))?;
                self.hook.asynchronous = true;
            }
            Command::Handler(handler) => {
                if handler == "telegram_sync" {
                    self.hook.event.check_telegram_sync()?;
                }
                ensure!(
                    self.choices(d).contains(&handler),
                    "处理方式与声明位置或事件不兼容，请重新选择。"
                );
                self.hook.handler = handler;
                if matches!(self.hook.handler.as_str(), super::SEND | super::LOCAL) {
                    self.hook.asynchronous = true;
                }
                if self.locked() {
                    self.hook.asynchronous = false;
                }
            }
            Command::Tool(tool) if super::trigger_allowed(&tool, self.hook.event) => {
                if tool != "delegate_task" {
                    self.target = None;
                }
                self.field.clear();
                self.hook.tool = tool;
            }
            Command::Target(id)
                if self.hook.event.tool()
                    && self.hook.tool == "delegate_task"
                    && id.as_ref().is_none_or(|id| d.role(id).is_object()) =>
            {
                self.target = id
            }
            Command::Recipient(id)
                if self.hook.handler == super::SEND
                    && d.role(&id).is_object()
                    && !d.is_web(&id) =>
            {
                self.recipient = id
            }
            Command::Attach(key, add) if self.hook.handler == super::SEND => {
                if add {
                    ensure!(
                        self.fields().iter().any(|field| field.key == key),
                        "当前来源无法提供该信息。"
                    );
                    if !self.attachments.contains(&key) {
                        self.attachments.push(key);
                    }
                } else {
                    self.attachments.retain(|field| field != &key);
                }
            }
            Command::Forward(v)
                if self.hook.handler == super::SEND
                    && (!v || self.hook.event == Event::AfterTool) =>
            {
                self.forward = v
            }
            Command::MatchAny(v) => self.any = v,
            Command::SetValue(v) => self.value = v,
            Command::PickField(name) if name.is_empty() => {
                self.field.clear();
                self.value.clear();
            }
            Command::PickField(name) => {
                let field = self
                    .fields()
                    .into_iter()
                    .find(|f| f.key == name)
                    .context("请选择当前事件可读的条件。")?;
                self.field = name;
                self.op = field.ops[0].clone();
                self.value.clear();
            }
            Command::Compare(op)
                if self
                    .fields()
                    .iter()
                    .any(|f| f.key == self.field && f.ops.contains(&op)) =>
            {
                self.op = op
            }
            Command::AddCondition { as_integer } => {
                let field = self
                    .fields()
                    .into_iter()
                    .find(|f| f.key == self.field && f.ops.contains(&self.op))
                    .context("请选择可比较的条件。")?;
                let value = if as_integer {
                    field.parse_integer_id(&self.value)?
                } else {
                    field.parse(&self.value)?
                };
                let condition = json!({"field":self.field,"op":self.op,"value":value});
                ensure!(!self.conditions.contains(&condition), "已有相同条件。");
                ensure!(
                    self.conditions.len() < 16,
                    "每个触发来源最多可设置 16 个条件。"
                );
                self.conditions.push(condition);
                self.value.clear();
                self.field.clear();
            }
            Command::RemoveCondition(i) if i < self.conditions.len() => {
                self.conditions.remove(i);
            }
            Command::Position(index) => self.position = Some(index),
            _ => anyhow::bail!("该规则不支持此修改。"),
        }
        Ok(())
    }

    // Positions are raw indices, including sibling declarations for other tools.
    pub fn order(&self, d: &Design) -> (Vec<Hook>, usize) {
        let h = &self.hook;
        let same = |o: &Hook| o.event == h.event && scope(o) == self.id;
        let replace = self.original.as_ref().filter(|o| same(o));
        let siblings: Vec<_> = d
            .hooks()
            .into_iter()
            .filter(|s| same(s) && Some(s) != replace)
            .collect();
        let at = self
            .position
            .or_else(|| replace.map(|s| s.index))
            .unwrap_or_else(|| {
                let mut end = siblings.len();
                if h.event == Event::AfterAgent {
                    if h.role == d.entry()
                        && siblings.last().is_some_and(|s| {
                            !s.asynchronous
                                && s.handler
                                    .strip_prefix("agent:")
                                    .is_some_and(|target| can_review(d, &h.role, target))
                        })
                    {
                        end -= 1;
                    }
                    if h.handler != "run_checks"
                        && end > 0
                        && siblings[end - 1].handler == "run_checks"
                    {
                        end -= 1;
                    }
                }
                end
            });
        (siblings, at)
    }

    pub fn apply(&self, d: &Design, prompt: &str, delete: bool) -> Result<Design> {
        let mut next = d.clone();
        if let Some(old) = &self.original {
            ensure!(d.hooks().contains(old), "此规则已更改，请重新打开。");
            let source = list(&mut next, old)?;
            source.remove(old.index);
        }
        if delete {
            return Ok(next);
        }
        let item = self.declaration(d, &next, prompt)?;
        let h = &self.hook;
        let (_, at) = self.order(d);
        let siblings = list(&mut next, h)?;
        ensure!(at <= siblings.len(), "请重新选择事件内的顺序。");
        siblings.insert(at, item);
        self.probe(&next).report(&next)?;
        if let Err(error) = template::parse(&next.raw.to_string())
            && template::parse(&d.raw.to_string()).is_ok()
        {
            anyhow::bail!("定义结构不合法 · {error:#}");
        }
        Ok(next)
    }

    pub(super) fn probe(&self, d: &Design) -> Probe {
        let mut probe = Probe::new(d, &self.id, Some(&self.hook));
        // The raw index may belong to a different sibling after a move.
        probe.target.clone_from(&self.target);
        probe
    }

    pub(super) fn declaration(&self, d: &Design, next: &Design, prompt: &str) -> Result<Value> {
        let h = &self.hook;
        ensure!(
            h.event.global() == self.id.is_empty(),
            "声明位置已变更，请重新选择兼容的事件。"
        );
        ensure!(
            !h.event.tool() || tools(d).contains(&h.tool),
            "请选择有效的本地工具。"
        );
        ensure!(
            h.handler != "sample" || h.event != Event::BeforeWorkflow,
            "工作流开始前还没有会话，不能采样。"
        );
        ensure!(
            h.handler != "sample" || !prompt.trim().is_empty(),
            "采样指令不能为空，请填写具体的检查要求。"
        );
        ensure!(
            h.handler != "collect_citations" || d.is_web(&h.role),
            "核验引用需要该角色启用公开检索。"
        );
        if h.asynchronous && h.handler.starts_with("agent:") {
            let inherited = self.inherits_agent() && prompt.trim().is_empty();
            ensure!(
                inherited || super::fork_allowed(h.event),
                super::FORK_UNAVAILABLE
            );
            ensure!(
                inherited || !prompt.trim().is_empty(),
                "请填写分叉提问的问题。"
            );
        }
        ensure!(
            self.choices(next).contains(&h.handler),
            "处理方式与声明位置或事件不兼容，请重新选择。"
        );
        ensure!(
            !self.locked() || !h.asynchronous,
            "此处理方式必须同步执行。"
        );
        super::catalog::check_activation(next, h)?;
        let previous = self
            .original
            .as_ref()
            .map(|old| super::raw(d, old))
            .unwrap_or(&Value::Null);
        if let Some(target) = &self.target {
            ensure!(
                h.event.tool() && h.tool == "delegate_task" && d.role(target).is_object(),
                "请选择有效的委派目标。"
            );
        }
        let mut step = h.declaration(previous, prompt, self.target.as_deref());
        let map = step.as_object_mut().unwrap();
        for key in ["matcher", "fields", "model", "thinking"] {
            map.remove(key);
        }
        if h.asynchronous && h.handler.starts_with("agent:") {
            if let Some(model) = &self.model {
                step["model"] = json!(model);
            }
            if let Some(thinking) = &self.thinking {
                step["thinking"] = json!(thinking);
            }
        }
        ensure!(self.field.is_empty(), "请添加或取消正在编辑的条件。");
        if !self.conditions.is_empty() {
            let fields = self.fields();
            ensure!(
                self.conditions
                    .iter()
                    .all(|c| fields.iter().any(|f| f.supports(c))),
                "当前事件无法读取原条件，请移除不适用的条件。"
            );
            step["matcher"] =
                json!({"mode":if self.any {"any"} else {"all"},"conditions":self.conditions});
        }
        if h.handler == super::LOCAL {
            step["recipient"] = json!("local");
        }
        if h.handler == super::SEND {
            ensure!(
                d.role(&self.recipient).is_object() && !d.is_web(&self.recipient),
                "请选择接收消息的角色。"
            );
            ensure!(!self.message.trim().is_empty(), "请填写消息。");
            ensure!(
                self.message.chars().count() <= 2000,
                "消息不能超过 2000 个字符。"
            );
            ensure!(
                !self.forward || h.event == Event::AfterTool,
                "执行前无法转发结果。"
            );
            step["recipient"] = json!(self.recipient);
            step["message"] = json!(self.message);
            if !self.attachments.is_empty() {
                let fields = self.fields();
                ensure!(
                    self.attachments
                        .iter()
                        .all(|key| fields.iter().any(|field| field.key == *key)),
                    "当前来源无法提供部分附带信息，请移除不适用的选项。"
                );
                step["fields"] = json!(self.attachments);
            }
            if self.forward {
                step["forward_result"] = json!(true);
            } else {
                step.as_object_mut().unwrap().remove("forward_result");
            }
        }
        Ok(step)
    }
}

#[derive(Clone)]
pub struct Probe {
    pub target: Option<String>,
    pub id: String,
    pub event: Event,
    pub tool: String,
    pub status: &'static str,
    pub temp: Option<Box<Design>>,
    pub field: String,
    pub samples: std::collections::BTreeMap<String, Value>,
    pub history: Vec<String>,
}

impl Probe {
    pub(super) fn new(d: &Design, id: &str, selected: Option<&Hook>) -> Self {
        let hooks = d.hooks();
        let fallback = if id.is_empty() {
            Event::AfterWorkflow
        } else {
            Event::AfterAgent
        };
        let selected = selected.or_else(|| {
            hooks.iter().find(|h| {
                scope(h) == id && (id != d.entry() && !id.is_empty() || h.event == fallback)
            })
        });
        let event = selected.map_or(fallback, |h| h.event);
        Self {
            target: selected
                .and_then(|h| super::target(d, h))
                .map(str::to_owned),
            id: id.into(),
            event,
            status: event.statuses()[0],
            tool: selected
                .map(|h| h.tool.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "delegate_task".into()),
            temp: None,
            field: String::new(),
            samples: Default::default(),
            history: Vec::new(),
        }
    }
    pub(super) fn temporary(mut self, d: Design) -> Self {
        self.temp = Some(Box::new(d));
        self
    }
    pub(super) fn change(&mut self, d: &Design, cmd: Command) -> Result<()> {
        let d = self.temp.as_deref().unwrap_or(d);
        let previous = (self.id.clone(), self.event, self.tool.clone());
        match cmd {
            Command::RecordTrial(summary) => {
                self.history.insert(0, summary);
                self.history.truncate(30);
            }
            Command::TrialField(name) if self.fields().iter().any(|f| f.key == name) => {
                self.field = name
            }
            Command::TrialSet(value) => self.sample(&value, false)?,
            Command::Scope(id) if id == self.id => (),
            Command::Event(event) if event == self.event => (),
            Command::Tool(tool) if tool == self.tool => (),
            Command::Scope(id) => {
                ensure!(id.is_empty() || d.role(&id).is_object(), "找不到声明角色。");
                if id.is_empty() != self.event.global() {
                    self.event = if id.is_empty() {
                        Event::AfterWorkflow
                    } else {
                        Event::AfterAgent
                    };
                    self.status = self.event.statuses()[0];
                }
                self.id = id;
                self.target = None;
            }
            Command::Event(event) if event.global() == self.id.is_empty() => {
                self.target = None;
                self.event = event;
                self.status = event.statuses()[0];
                if let Some(h) = d
                    .hooks()
                    .iter()
                    .find(|h| scope(h) == self.id && h.event == event && event.tool())
                {
                    self.tool.clone_from(&h.tool);
                }
            }
            Command::Tool(tool) if super::trigger_allowed(&tool, self.event) => {
                self.tool = tool;
                self.target = None;
            }
            Command::Target(id)
                if self.event.tool()
                    && self.tool == "delegate_task"
                    && id.as_ref().is_none_or(|id| d.role(id).is_object()) =>
            {
                self.target = id
            }
            Command::Status(status) if self.event.statuses().contains(&status) => {
                if status != self.status {
                    self.samples.retain(|key, _| !key.starts_with("receipt."));
                    self.field.clear();
                    self.status = status;
                }
            }
            _ => anyhow::bail!("请选择有效的事件参数。"),
        }
        if previous != (self.id.clone(), self.event, self.tool.clone()) {
            self.samples.clear();
            self.field.clear();
        }
        Ok(())
    }
    pub fn fields(&self) -> Vec<super::FieldChoice> {
        super::fields(self.event, &self.tool)
            .into_iter()
            .filter(|f| {
                !f.key.starts_with("outcome.")
                    && (self.status == "succeeded" || !f.key.starts_with("receipt."))
                    && f.key != "context.role"
                    && !(self.tool == "delegate_task" && f.key == "input.role")
            })
            .collect()
    }
    pub fn sample(&mut self, text: &str, as_integer: bool) -> Result<()> {
        let field = self
            .fields()
            .into_iter()
            .find(|f| f.key == self.field)
            .context("请先选择预览字段。")?;
        if text.is_empty() {
            self.samples.remove(&self.field);
        } else {
            let value = if as_integer {
                field.parse_integer_id(text)?
            } else {
                field.parse(text)?
            };
            self.samples.insert(self.field.clone(), value);
        }
        self.field.clear();
        Ok(())
    }
    pub fn actual(&self, key: &str) -> Option<Value> {
        match key {
            "outcome.status" => Some(json!(self.status)),
            "context.role" => Some(json!(self.id)),
            "input.role" if self.tool == "delegate_task" => {
                self.target.as_ref().map(|id| json!(id))
            }
            _ => self.samples.get(key).cloned(),
        }
    }
    pub fn report(&self, d: &Design) -> Result<Value> {
        let d = self.temp.as_deref().unwrap_or(d);
        let role = if self.id.is_empty() {
            d.entry()
        } else {
            &self.id
        };
        let mut context = json!({"role":role});
        for (name, value) in &self.samples {
            let (source, key) = name.split_once('.').context("无效预览字段。")?;
            let target = match source {
                "context" => &mut context,
                "input" => &mut context["tool_args"],
                "receipt" => &mut context["tool_result"]["details"]["operation"]["result"],
                _ => anyhow::bail!("该字段在当前阶段不可用。"),
            };
            target[key] = value.clone();
        }
        hooks::preview_with_context(
            &d.raw,
            role,
            self.event.name(),
            self.event.tool().then_some(self.tool.as_str()),
            self.target.as_deref(),
            self.status,
            &context,
        )
    }
}
