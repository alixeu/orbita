//! A portable selection is closed over its own references before it can touch a local shelf.
use super::{HookAction, Shelf};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Serialize)]
pub struct Bundle {
    root: String,
    assets: Shelf,
}

impl super::Hook {
    pub fn role_dependencies(&self) -> Vec<&str> {
        match &self.action {
            HookAction::Composer { role, .. } => vec![role],
            HookAction::Workflow { event, rule } => {
                let mut roles = Vec::new();
                roles.extend(rule["target"].as_str());
                if rule["handler"] == "tool:thread_send" {
                    roles.extend(rule["recipient"].as_str());
                }
                roles.extend(
                    rule["handler"]
                        .as_str()
                        .and_then(|h| h.strip_prefix("agent:")),
                );
                if let Some(conditions) = rule["matcher"]["conditions"].as_array()
                    && let Ok((tool, stage)) = super::super::hooks::matcher::trigger(rule, event)
                {
                    roles.extend(conditions.iter().filter_map(|condition| {
                        let (source, key) = condition["field"].as_str()?.split_once('.')?;
                        let source = serde_json::from_value(source.into()).ok()?;
                        let field = tool.field(stage, source, key)?;
                        if field.editor != crate::workflow::semantics::Editor::Role {
                            return None;
                        }
                        field.reference(&condition["value"])?.as_str()
                    }));
                }
                roles
            }
        }
    }
}

impl Bundle {
    pub fn export(shelf: &Shelf, root: &str) -> Result<Self> {
        let mut seen = HashSet::new();
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            if let Some(team) = shelf.teams.iter().find(|t| t.id == id) {
                pending.extend(team.members.iter().map(String::as_str));
            } else if let Some(role) = shelf.roles.iter().find(|r| r.id == id) {
                pending.extend(role.tools.iter().chain(&role.hooks).map(String::as_str));
            } else if let Some(hook) = shelf.hooks.iter().find(|h| h.id == id) {
                for role in hook.role_dependencies() {
                    ensure!(
                        shelf.roles.iter().any(|r| r.id == role),
                        "副本缺少规则引用的角色。"
                    );
                    pending.push(role);
                }
            } else {
                ensure!(
                    shelf.tools.iter().any(|t| t.id == id),
                    "副本缺少所需条目 {id:?}。"
                );
            }
        }
        let mut assets = shelf.clone();
        assets.teams.retain(|v| seen.contains(v.id.as_str()));
        assets.roles.retain(|v| seen.contains(v.id.as_str()));
        assets.tools.retain(|v| seen.contains(v.id.as_str()));
        assets.hooks.retain(|v| seen.contains(v.id.as_str()));
        for hook in &mut assets.hooks {
            if let HookAction::Composer {
                shortcut, enabled, ..
            } = &mut hook.action
            {
                shortcut.clear();
                *enabled = false;
            }
        }
        assets
            .validate()
            .context("副本无法独立使用。若指令中有 @角色 引用，请分享包含相关角色的团队。")?;
        let bundle = Self {
            root: root.into(),
            assets,
        };
        ensure!(
            !contains_credentials(&serde_json::to_value(&bundle)?),
            "副本疑似包含凭据，请移除后再试。"
        );
        Ok(bundle)
    }

    pub fn parse(json: &str) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            root: String,
            assets: Shelf,
        }
        let value = super::config::draft_json(json).context("请粘贴完整的协作库 JSON 副本")?;
        let raw: Input = serde_json::from_value(value).context("协作库副本格式无效")?;
        let bundle = Self::export(&raw.assets, &raw.root)?;
        ensure!(
            count(&bundle.assets) == count(&raw.assets),
            "副本夹带了无关条目，请仅保留所选项及其依赖。"
        );
        Ok(bundle)
    }

    pub fn root(&self) -> &str {
        &self.root
    }
    pub fn assets(&self) -> &Shelf {
        &self.assets
    }

    /// Reuse only identical dependencies. Never bind to a local asset by name.
    pub fn merge(&self, current: &Shelf) -> Result<Shelf> {
        let mut next = current.clone();
        macro_rules! append {
            ($field:ident) => {
                for asset in &self.assets.$field {
                    if asset.id != self.root && current.$field.contains(asset) {
                        continue;
                    }
                    ensure!(
                        !current
                            .$field
                            .iter()
                            .any(|v| v.name.trim() == asset.name.trim()),
                        "已有同名条目「{}」，请修改名称后再导入。",
                        asset.name
                    );
                    next.$field.push(asset.clone());
                }
            };
        }
        append!(teams);
        append!(roles);
        append!(tools);
        append!(hooks);
        next.validate()
            .context("无法合并副本，请检查 ID 和规则冲突")?;
        Ok(next)
    }
}

fn contains_credentials(value: &serde_json::Value) -> bool {
    use crate::pi::sessions::contains_credential;
    use serde_json::Value;
    match value {
        Value::String(text) => contains_credential(text),
        Value::Array(items) => items.iter().any(contains_credentials),
        Value::Object(map) => map
            .iter()
            .any(|(key, item)| contains_credential(key) || contains_credentials(item)),
        _ => false,
    }
}

fn count(s: &Shelf) -> usize {
    s.roles.len() + s.tools.len() + s.hooks.len() + s.teams.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::library::{Hook, load, save, tests::shelf};
    use serde_json::json;

    #[test]
    fn shares_only_transitive_references_and_reuses_identical_dependencies() -> Result<()> {
        let s = shelf();
        let source = Bundle::export(&s, "source")?;
        assert_eq!(count(source.assets()), 1);
        let check = Bundle::export(&s, "check")?;
        assert_eq!(count(check.assets()), 3);
        assert_eq!(check.assets.roles[0].id, "peer");
        let team = Bundle::export(&s, "pair")?;
        let copy = Bundle::parse(&serde_json::to_string(&team)?)?;
        let local = source.merge(&Shelf::default())?;
        let dir = tempfile::tempdir()?;
        save(dir.path(), &Shelf::default(), &local)?;
        save(dir.path(), &local, &copy.merge(&local)?)?;
        assert_eq!(load(dir.path())?, s);
        assert!(copy.merge(&s).is_err());
        let mut collision = local.clone();
        collision.tools[0].name = "Other".into();
        assert!(copy.merge(&collision).is_err());
        collision.tools[0].name.clone_from(&local.tools[0].name);
        collision.tools[0].id = "other".into();
        assert!(copy.merge(&collision).is_err());
        Ok(())
    }

    #[test]
    fn same_named_tools_keep_their_distinct_guidance_and_role_bindings() -> Result<()> {
        let mut source = shelf();
        source.tools[0].name = "read".into();
        let mut other = source.tools[0].clone();
        other.id = "other".into();
        other.guidance = "Compare notes.".into();
        source.roles[0].tools.push(other.id.clone());
        source.tools.push(other);
        let team = Bundle::export(&source, "pair")?;
        let copy = Bundle::parse(&serde_json::to_string(&team)?)?;
        assert_eq!(copy.merge(&Shelf::default())?, source);
        Ok(())
    }

    #[test]
    fn rejects_credentials_in_decoded_guidance() -> Result<()> {
        let mut s = shelf();
        s.tools[0].guidance = "Check token: report expired credentials.".into();
        let mut bundle = json!(Bundle::export(&s, "source")?);
        Bundle::parse(&bundle.to_string())?;
        for guidance in [
            r#"{"secret":"phrase with private tail"}"#,
            "token='private value'",
            "API_KEY=fixture",
            "Authorization: Basic fixture==",
            "accessToken=fixture",
            r#"{"refreshToken":"private tail"}"#,
            "clientSecret='private value'",
        ] {
            s.tools[0].guidance = guidance.into();
            assert!(Bundle::export(&s, "source").is_err());
            bundle["assets"]["tools"][0]["guidance"] = json!(guidance);
            assert!(Bundle::parse(&bundle.to_string()).is_err());
        }
        s.tools[0].guidance = r#"{"token":"","wordToken":"visible"}"#.into();
        Bundle::parse(&serde_json::to_string(&Bundle::export(&s, "source")?)?)?;
        Ok(())
    }

    #[test]
    fn composer_cannot_transfer_bindings_in_either_direction() -> Result<()> {
        let mut s = shelf();
        s.hooks.push(Hook {
            id: "draft".into(),
            name: "Edit".into(),
            action: HookAction::Composer {
                role: "peer".into(),
                prompt: "Edit text.".into(),
                shortcut: "a".into(),
                enabled: true,
                note: true,
            },
        });
        let bundle = Bundle::export(&s, "draft")?;
        let mut value = json!(bundle);
        let action = &mut value["assets"]["hooks"][1]["action"];
        assert_eq!(action["enabled"], false);
        assert_eq!(action["shortcut"], "");
        action["enabled"] = json!(true);
        action["shortcut"] = json!("x");
        assert_eq!(
            Bundle::parse(&value.to_string())?.merge(&Shelf::default())?,
            bundle.assets
        );
        Ok(())
    }

    #[test]
    fn hook_role_references_stay_local_and_duplicate_rule_keys_are_rejected() -> Result<()> {
        let mut s = shelf();
        let role = &mut s.roles[1];
        role.hooks.clear();
        let target = role.id.clone();
        role.prompt = "Ask @peer.".into();
        assert!(Bundle::export(&s, &target).is_err());
        s.hooks.push(Hook { id: "forward".into(), name: "Forward".into(), action: HookAction::Workflow {
            event:"before_tool".into(), rule:json!({"handler":"tool:thread_send", "recipient":"peer", "target":target, "async":true,"message":"Update","tool":"delegate_task","fields":["context.role"]})
        }});
        let bundle = Bundle::export(&s, "forward")?;
        assert_eq!(bundle.assets.roles.len(), 2);
        let text = serde_json::to_string(&bundle)?;
        let duplicate = text.replace("\"recipient\":", "\"recipient\":\"other\",\"recipient\":");
        assert!(Bundle::parse(&duplicate).is_err());
        Ok(())
    }

    #[test]
    fn exports_only_role_typed_matcher_references() -> Result<()> {
        let mut s = shelf();
        s.hooks.push(Hook {
            id: "filter".into(),
            name: "Filter".into(),
            action: HookAction::Workflow {
                event: "after_tool".into(),
                rule: json!({"handler":"sample","prompt":"Check the delegation.","tool":"delegate_task",
                    "matcher":{"mode":"all","conditions":[
                        {"field":"input.role","op":"equals","value":"peer"},
                        {"field":"receipt.task_id","op":"equals","value":s.roles[1].id}
                    ]}}),
            },
        });
        let bundle = Bundle::export(&s, "filter")?;
        assert_eq!(bundle.assets.roles, s.roles[..1]);
        let HookAction::Workflow { rule, .. } = &mut s.hooks.last_mut().unwrap().action else {
            unreachable!()
        };
        rule["matcher"]["conditions"][0]["value"] = json!("source");
        assert!(Bundle::export(&s, "filter").is_err());
        Ok(())
    }

    #[test]
    fn rejects_unrelated_or_missing_entries_and_invalid_tools() -> Result<()> {
        let mut value = json!({"root":"source", "assets":shelf()});
        assert!(Bundle::parse(&value.to_string()).is_err());
        value["root"] = json!("pair");
        value["assets"]["tools"][0]["tool"] = json!("unavailable");
        assert!(Bundle::parse(&value.to_string()).is_err());
        value["assets"]["tools"] = json!([]);
        assert!(Bundle::parse(&value.to_string()).is_err());
        Ok(())
    }
}
