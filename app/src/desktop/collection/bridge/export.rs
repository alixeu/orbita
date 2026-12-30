use super::super::unique_name;
use super::*;
use crate::model::studio::{Design, inspector, reference_spans};
use orbita::workflow::library::{Hook, HookAction, Role as LibraryRole, Shelf, Tool, new_id};

impl Desktop {
    pub(in crate::desktop) fn collect_studio_role(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_inputs(cx);
        if self.collection.has_draft(cx) {
            return self.error(
                anyhow::anyhow!("请先保存或取消协作库中的草稿。"),
                window,
                cx,
            );
        }
        if !self.edit_asset(Tab::Roles, None, window, cx) {
            return;
        }
        let design = self.model.studio.design().unwrap();
        let mut notes = Vec::new();
        let shelf = &mut self.collection.working;
        let mut role = shelf.roles.pop().unwrap();
        let raw = design.role(id);
        let text = |key: &str| raw[key].as_str().unwrap_or_default().to_owned();
        role.name = unique_name(design.label(id), |name| {
            shelf.roles.iter().any(|r| r.name == name)
        });
        role.description = text("description");
        role.model = text("model");
        role.thinking = text("thinking");
        role.prompt = inspector::split_prompt(raw["prompt"].as_str().unwrap_or_default())
            .0
            .to_owned();
        if !reference_spans(&role.prompt).is_empty() {
            notes.push("请核对正文中的 @ 引用，保存时会检查库中角色。".into());
        }
        if let Some(tools) = raw["tools"].as_object() {
            for (tool, guidance) in tools {
                let asset = shelf
                    .tools
                    .iter()
                    .find(|t| t.tool == *tool && guidance == &t.guidance);
                let key = match asset {
                    Some(asset) => asset.id.clone(),
                    None => {
                        let key = new_id();
                        shelf.tools.push(Tool {
                            id: key.clone(),
                            name: format!("{} · {tool}", role.name),
                            tool: tool.clone(),
                            guidance: guidance.as_str().unwrap().to_owned(),
                        });
                        key
                    }
                };
                role.tools.push(key);
            }
        } else {
            notes.push("原角色没有自定义能力清单，请按需选择。".into());
        }
        collect_rules(shelf, &mut role, design, id, &mut notes);
        shelf.roles.push(role);
        self.reset_asset_editor();
        self.model.notice = if notes.is_empty() {
            "新角色待确认，原工作流保持不变。".into()
        } else {
            notes.join(" ")
        };
        cx.notify();
    }
}

fn collect_rules(
    shelf: &mut Shelf,
    role: &mut LibraryRole,
    design: &Design,
    id: &str,
    notes: &mut Vec<String>,
) {
    for hook in design
        .hooks()
        .into_iter()
        .filter(|h| !h.event.global() && h.role == id)
    {
        let mut rule = crate::model::studio::rules::raw(design, &hook).clone();
        let name = rule["name"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{} · {} {}", role.name, hook.event.name(), hook.index + 1));
        // Workflow-local identifiers must never silently retarget a saved rule.
        if hook.handler.starts_with("agent:")
            || hook.handler == "tool:thread_send"
            || design.hook_filters(&hook).next().is_some()
            || hook.handler == "collect_citations"
        {
            notes.push(format!("「{name}」依赖原角色或公开检索，未带入。"));
            continue;
        }
        rule.as_object_mut().unwrap().remove("name");
        let action = HookAction::Workflow {
            event: hook.event.name().into(),
            rule,
        };
        let existing = shelf
            .hooks
            .iter()
            .find(|h| h.name == name && h.action == action && !role.hooks.contains(&h.id));
        if let Some(existing) = existing {
            role.hooks.push(existing.id.clone());
        } else {
            let id = new_id();
            role.hooks.push(id.clone());
            let name = unique_name(&name, |name| shelf.hooks.iter().any(|h| h.name == name));
            shelf.hooks.push(Hook { id, name, action });
        }
    }
}
