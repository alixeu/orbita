use super::{Role, Workflow};
use anyhow::{Context, Result};
use orbita::{string, workflow::hooks};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    BeforeWorkflow,
    BeforeAgent,
    BeforeTool,
    AfterTool,
    AfterAgent,
    AfterWorkflow,
}

impl Event {
    pub const ALL: [Self; 6] = [
        Self::BeforeWorkflow,
        Self::BeforeAgent,
        Self::BeforeTool,
        Self::AfterTool,
        Self::AfterAgent,
        Self::AfterWorkflow,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::BeforeWorkflow => "before_workflow",
            Self::BeforeAgent => "before_agent",
            Self::BeforeTool => "before_tool",
            Self::AfterTool => "after_tool",
            Self::AfterAgent => "after_agent",
            Self::AfterWorkflow => "after_workflow",
        }
    }

    pub fn global(self) -> bool {
        matches!(self, Self::BeforeWorkflow | Self::AfterWorkflow)
    }

    pub fn tool(self) -> bool {
        matches!(self, Self::BeforeTool | Self::AfterTool)
    }

    pub const TELEGRAM_UNAVAILABLE: &str =
        "当前引擎不支持此事件的 telegram_sync 声明。请在项目中配置并授权 Telegram 渠道。";

    /// Check the linked engine's declaration schema without dispatching a hook
    /// or requiring the surrounding editor draft to be complete.
    pub fn check_telegram_sync(self) -> Result<()> {
        let mut definition = json!({"entry":"entry","roles":{"entry":{}}});
        let scope = if self.global() {
            &mut definition
        } else {
            &mut definition["roles"]["entry"]
        };
        let mut item = json!({"handler":"telegram_sync"});
        let tool = self.tool().then_some("read");
        if let Some(tool) = tool {
            item["tool"] = json!(tool);
        }
        scope["hooks"][self.name()] = json!([item]);
        hooks::handlers(&definition, "entry", self.name(), tool)
            .context(Self::TELEGRAM_UNAVAILABLE)?;
        Ok(())
    }

    pub fn statuses(self) -> &'static [&'static str] {
        match self {
            Self::BeforeWorkflow => &["pending", "running"],
            Self::BeforeAgent | Self::BeforeTool => &["running"],
            Self::AfterTool => &["succeeded", "failed", "cancelled"],
            Self::AfterAgent => &["candidate", "failed", "cancelled"],
            Self::AfterWorkflow => &["completed", "failed", "cancelled"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hook {
    pub role: String,
    pub event: Event,
    /// Zero-based position in this event's declarations, before filtering by tool.
    pub index: usize,
    pub handler: String,
    pub tool: String,
    pub prompt: String,
    pub asynchronous: bool,
}

pub(super) fn project(definition: &Value, roles: &[Role], entry: &str) -> Result<Vec<Hook>> {
    let mut hooks = Vec::new();
    for role in roles {
        for event in Event::ALL {
            let scope = if event.global() {
                if role.id != entry {
                    continue;
                }
                definition
            } else {
                &definition["roles"][&role.id]
            };
            let Some(list) = scope["hooks"][event.name()].as_array() else {
                continue;
            };
            for (index, item) in list.iter().enumerate() {
                hooks.push(Hook {
                    role: role.id.clone(),
                    event,
                    index,
                    handler: string(item, "handler")?.to_owned(),
                    tool: item["tool"].as_str().unwrap_or_default().to_owned(),
                    prompt: item["prompt"].as_str().unwrap_or_default().to_owned(),
                    asynchronous: item["async"] == true,
                });
            }
        }
    }
    Ok(hooks)
}

impl Hook {
    /// Serialize a replacement with the caller's current inputs. An absent
    /// target explicitly clears a previous delegate filter.
    pub fn declaration(&self, previous: &Value, prompt: &str, target: Option<&str>) -> Value {
        let mut step = previous
            .as_object()
            .cloned()
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        let map = step.as_object_mut().unwrap();
        for key in ["tool", "target", "prompt", "async"] {
            map.remove(key);
        }
        if previous["handler"] != self.handler {
            for key in [
                "recipient",
                "message",
                "forward_result",
                "question",
                "model",
                "thinking",
                "additional_info",
            ] {
                map.remove(key);
            }
        }
        step["handler"] = json!(self.handler);
        if self.asynchronous || (previous.get("async").is_some() && self.handler != "offer_handoff")
        {
            step["async"] = json!(self.asynchronous);
        }
        if self.event.tool() {
            step["tool"] = json!(self.tool);
            if self.tool == "delegate_task"
                && let Some(target) = target
            {
                step["target"] = json!(target);
            }
        }
        if self.handler == "sample"
            || (self.asynchronous
                && self.handler.starts_with("agent:")
                && !prompt.trim().is_empty())
        {
            step["prompt"] = json!(prompt);
        }
        step
    }
}

impl Workflow {
    /// Protect the closing review while editing a draft. Admission belongs to the runtime.
    pub fn final_reviewer(&self) -> Option<&str> {
        self.hooks
            .iter()
            .rfind(|hook| hook.role == self.entry && hook.event == Event::AfterAgent)
            .filter(|hook| !hook.asynchronous)?
            .handler
            .strip_prefix("agent:")
            .filter(|id| *id != self.entry)
    }
}
