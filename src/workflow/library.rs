//! Personal collaboration library. References are resolved before a workflow or chat is saved.
use std::{collections::HashSet, path::Path};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{capabilities, config};

pub mod exchange;
mod storage;
pub use exchange::Bundle;
pub use storage::{load, save};

pub fn new_id() -> String {
    format!("r_{}", uuid::Uuid::new_v4().simple())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Shelf {
    pub roles: Vec<Role>,
    pub tools: Vec<Tool>,
    pub hooks: Vec<Hook>,
    pub teams: Vec<Team>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub model: String,
    pub thinking: String,
    pub tools: Vec<String>,
    pub hooks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub tool: String,
    pub guidance: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub description: String,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Hook {
    pub id: String,
    pub name: String,
    pub action: HookAction,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HookAction {
    Composer {
        role: String,
        prompt: String,
        shortcut: String,
        enabled: bool,
        note: bool,
    },
    Workflow {
        event: String,
        rule: Value,
    },
}

impl Default for HookAction {
    fn default() -> Self {
        Self::Composer {
            role: String::new(),
            prompt: String::new(),
            shortcut: String::new(),
            enabled: false,
            note: false,
        }
    }
}

impl Shelf {
    pub fn validate(&self) -> Result<()> {
        let mut ids = HashSet::new();
        let mut register = |id: &str, name: &str, label: &str| -> Result<()> {
            ensure!(
                !id.trim().is_empty() && !id.contains('\0'),
                "协作库 ID 无效。"
            );
            ensure!(ids.insert(id.to_owned()), "协作库 ID 重复 {id:?}");
            ensure!(
                !name.trim().is_empty() && !name.contains('\0'),
                "请填写{label}。"
            );
            Ok(())
        };
        for tool in &self.tools {
            register(&tool.id, &tool.name, "能力名称")?;
            capabilities::validate(&json!({(tool.tool.clone()): tool.guidance}))?;
        }
        let mut roles = json!({});
        let mut global = json!({});
        let mut attached = HashSet::new();
        for role in &self.roles {
            register(&role.id, &role.name, "角色名称")?;
            roles[&role.id] = self.expand_role(role, true, &mut global, &mut attached)?;
        }
        for team in &self.teams {
            register(&team.id, &team.name, "团队名称")?;
            self.members(&team.members)
                .map_err(|error| anyhow::anyhow!("团队「{}」成员有误，{error:#}", team.name))?;
        }
        let mut shortcuts = HashSet::new();
        let mut standalone = json!({});
        for hook in &self.hooks {
            register(&hook.id, &hook.name, " Hook 名称")?;
            match &hook.action {
                HookAction::Composer {
                    role,
                    prompt,
                    shortcut,
                    enabled,
                    ..
                } => {
                    let processor = roles
                        .get(role)
                        .with_context(|| format!("「{}」引用了不存在的角色 {role}", hook.name))?;
                    if *enabled && let Some(model) = processor["model"].as_str() {
                        // Composer uses the personal Pi catalog, outside project alias resolution.
                        ensure!(
                            model.contains('/'),
                            "输入框动作「{}」无法使用项目模型别名「{model}」。请将处理角色的模型留空以跟随 Pi 默认值，或填写完整的 provider/model。也可以先停用此动作再保存。",
                            hook.name
                        );
                    }
                    ensure!(
                        !prompt.trim().is_empty() && !prompt.contains('\0'),
                        "请填写「{}」的处理指令。",
                        hook.name
                    );
                    ensure!(
                        shortcut.is_empty()
                            || (shortcut.len() == 1 && shortcut.as_bytes()[0].is_ascii_lowercase()),
                        "快捷键须为空或单个小写英文字母。"
                    );
                    if *enabled && !shortcut.is_empty() {
                        // ToggleSidebar and ToggleAppearance in the desktop shell.
                        ensure!(
                            !matches!(shortcut.as_str(), "s" | "t"),
                            "快捷键 ⌥⌘{} 已由 Orbita 使用。",
                            shortcut.to_uppercase()
                        );
                        ensure!(
                            shortcuts.insert(shortcut),
                            "快捷键 ⌥⌘{} 已被占用。",
                            shortcut.to_uppercase()
                        );
                    }
                }
                HookAction::Workflow { .. } if !attached.contains(&hook.id) => {
                    hook.append(&mut global, &mut standalone)?
                }
                HookAction::Workflow { .. } => {}
            }
        }
        // Standalone rules use the inline grammar too, without borrowing an unrelated
        // member's tools or making a workflow file a prerequisite for saving a rule.
        if self.roles.is_empty() && standalone == json!({}) && global == json!({}) {
            return Ok(());
        }
        let entry = if standalone != json!({}) || self.roles.is_empty() {
            let id = new_id();
            roles[&id] = json!({"prompt":"Validate standalone rules.", "hooks":standalone});
            id
        } else {
            self.roles[0].id.clone()
        };
        freeze(json!({"name":"Library","entry":entry,"roles":roles,"hooks":global}))?;
        Ok(())
    }

    /// For Studio insertion only. References may resolve to existing roles in the
    /// destination. Reject ID collisions and validate the merged draft before use.
    pub fn fragment(&self, name: &str, members: &[String]) -> Result<Value> {
        self.expand(name, members, true)
    }

    pub fn definition(&self, name: &str, members: &[String]) -> Result<Value> {
        let mut snapshot = self.snapshot(name, members, true)?;
        Ok(snapshot["definition"].take())
    }

    pub fn chat_snapshot(&self, name: &str, members: &[String]) -> Result<Value> {
        self.snapshot(name, members, false)
    }

    fn snapshot(&self, name: &str, members: &[String], workflow: bool) -> Result<Value> {
        freeze(self.expand(name, members, workflow)?).map_err(|error| {
            anyhow::anyhow!("「{name}」无法使用所选成员，请检查角色引用。{error:#}")
        })
    }

    fn expand(&self, name: &str, members: &[String], workflow: bool) -> Result<Value> {
        self.validate()?;
        let mut roles = json!({});
        let mut global = json!({});
        let mut seen = HashSet::new();
        for role in self.members(members)? {
            roles[&role.id] = self.expand_role(role, workflow, &mut global, &mut seen)?;
        }
        Ok(json!({"name":name,"entry":members[0],"roles":roles,"hooks":global}))
    }

    fn members(&self, ids: &[String]) -> Result<Vec<&Role>> {
        ensure!(!ids.is_empty(), "请至少选择一位角色。");
        let mut seen = HashSet::new();
        ids.iter()
            .map(|id| {
                ensure!(seen.insert(id), "角色重复 {id}");
                self.roles
                    .iter()
                    .find(|role| role.id == *id)
                    .with_context(|| format!("找不到角色 {id}"))
            })
            .collect()
    }

    fn workflow_hook(&self, id: &str) -> Result<&Hook> {
        let hook = self
            .hooks
            .iter()
            .find(|hook| hook.id == id)
            .with_context(|| format!("找不到 Hook {id}"))?;
        ensure!(
            matches!(hook.action, HookAction::Workflow { .. }),
            "输入框 Hook「{}」不能绑定到工作流角色。",
            hook.name
        );
        Ok(hook)
    }

    fn expand_role<'a>(
        &self,
        role: &'a Role,
        workflow: bool,
        global: &mut Value,
        attached: &mut HashSet<&'a String>,
    ) -> Result<Value> {
        let mut tools = json!({});
        for id in &role.tools {
            let tool = self
                .tools
                .iter()
                .find(|tool| tool.id == *id)
                .with_context(|| format!("角色「{}」引用了不存在的能力 {id}", role.name))?;
            ensure!(
                tools.get(&tool.tool).is_none(),
                "角色「{}」重复选择了工具 {}",
                role.name,
                tool.tool
            );
            tools[&tool.tool] = json!(tool.guidance);
        }
        let mut value = json!({"name":role.name,"prompt":role.prompt,"tools":tools});
        if workflow {
            let mut local = json!({});
            let mut seen = HashSet::new();
            for id in &role.hooks {
                let hook = self.workflow_hook(id).map_err(|error| {
                    anyhow::anyhow!("角色「{}」的 Hook 无效，{error:#}", role.name)
                })?;
                ensure!(seen.insert(id), "角色「{}」重复选择了 Hook {id}", role.name);
                if let HookAction::Workflow { rule, event } = &hook.action {
                    ensure!(
                        rule["handler"] != "collect_citations",
                        "「{}」需要在工作流中为角色启用原生搜索。",
                        hook.name
                    );
                    ensure!(
                        event != "before_workflow" || rule["handler"] != "sample",
                        "「{}」在工作流开始前没有可用的会话，无法调用 sample。",
                        hook.name
                    );
                    if let Some(tool) = rule["tool"].as_str() {
                        ensure!(
                            capabilities::allowed(Some(&value["tools"]), tool),
                            "角色「{}」的 Hook「{}」需要先选择工具 {tool}。",
                            role.name,
                            hook.name
                        );
                    }
                }
                if attached.insert(id) || !hook.global() {
                    hook.append(global, &mut local)?;
                }
            }
            if local != json!({}) {
                value["hooks"] = local;
            }
        }
        for (field, text) in [
            ("description", &role.description),
            ("model", &role.model),
            ("thinking", &role.thinking),
        ] {
            if !text.is_empty() {
                value[field] = json!(text);
            }
        }
        Ok(value)
    }
}

impl Hook {
    fn global(&self) -> bool {
        matches!(&self.action, HookAction::Workflow {event,..} if matches!(event.as_str(), "before_workflow" | "after_workflow"))
    }

    fn append(&self, global: &mut Value, local: &mut Value) -> Result<()> {
        let HookAction::Workflow { event, rule } = &self.action else {
            anyhow::bail!("输入框 Hook 不能用于工作流。")
        };
        ensure!(rule.is_object(), "「{}」的规则必须是对象。", self.name);
        let mut step = rule.clone();
        step["name"] = json!(self.name);
        let target = if self.global() { global } else { local };
        let list = &mut target[event];
        if list.is_null() {
            *list = json!([]);
        }
        list.as_array_mut().unwrap().push(step);
        Ok(())
    }
}

fn freeze(definition: Value) -> Result<Value> {
    config::inline(
        Path::new("collection.json"),
        &serde_json::to_string(&definition)?,
    )
}

#[cfg(test)]
mod tests;
