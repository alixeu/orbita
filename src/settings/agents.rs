use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{PiConfig, Settings};

// Project profiles select Pi models and effort. Workflow roles control delegation.
const PROFILES: [&str; 10] = [
    "scout",
    "task_planner",
    "implement",
    "review",
    "research_lead",
    "researcher",
    "research_designer",
    "research_review",
    "web_researcher",
    "github_editor",
];
pub(crate) const THINKING: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    pub model: Option<String>,
    pub thinking: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Profile {
    extends: Option<String>,
    description: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
}

fn validate_model(model: &mut Option<String>, thinking: Option<&str>) -> Result<()> {
    if let Some(selector) = model {
        ensure!(
            !selector.trim().is_empty()
                && !selector.trim().starts_with('-')
                && !selector.chars().any(char::is_control),
            "Expected a nonempty Pi model selector on one line."
        );
        *selector = selector.trim().to_owned();
    }
    if let Some(level) = thinking {
        ensure!(
            THINKING.contains(&level),
            "Invalid Pi thinking level {level:?}. Expected {}.",
            THINKING.join(", ")
        );
    }
    Ok(())
}

impl PiConfig {
    pub(super) fn validate_profiles(&mut self) -> Result<()> {
        validate_model(&mut self.model, self.thinking.as_deref())
            .context("Invalid [pi] configuration")?;
        for (name, profile) in &mut self.agents {
            profile
                .validate(name)
                .with_context(|| format!("Invalid [pi.agents.{name}] configuration"))?;
        }
        Ok(())
    }
}

impl Profile {
    fn validate(&mut self, name: &str) -> Result<()> {
        if let Some(base) = self.extends.as_deref() {
            ensure!(
                matches!(
                    base,
                    "researcher"
                        | "research_designer"
                        | "implement"
                        | "github_editor"
                        | "web_researcher"
                ),
                "Unknown base profile {base:?}."
            );
            ensure!(
                !PROFILES.contains(&name)
                    && public_role(name) == name
                    && !matches!(name, "doctor" | "default" | "native_search")
                    && name.starts_with(|c: char| c.is_ascii_lowercase())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                    && self.description.is_some(),
                "Custom profile {name:?} needs a distinct lowercase identifier and description."
            );
        } else {
            ensure!(
                PROFILES.contains(&name),
                "Unknown Pi profile {name:?}. Expected {} or a custom profile with extends.",
                PROFILES.join(", ")
            );
        }
        validate_model(&mut self.model, self.thinking.as_deref())?;
        if let Some(description) = &self.description {
            ensure!(
                !description.trim().is_empty() && !description.chars().any(char::is_control),
                "Expected a nonempty profile description on one line."
            );
        }
        Ok(())
    }
}

fn canonical_role(role: &str) -> &str {
    match role {
        "task_planner" => "plan",
        "researcher" => "analyst",
        _ => role,
    }
}

pub(crate) fn public_role(role: &str) -> &str {
    match role {
        "plan" => "task_planner",
        "analyst" => "researcher",
        _ => role,
    }
}

// Keep persisted scheduler addresses distinct from public role names.
pub(crate) fn public_routes(data: &mut Value) {
    for field in ["sender", "recipient"] {
        if let Some(id) = data[field].as_str() {
            data[field] = json!(public_role_id(id));
        }
    }
    if let Some(targets) = data.get_mut("targets").and_then(Value::as_array_mut) {
        for target in targets {
            if let Some(id) = target["recipient"].as_str() {
                target["recipient"] = json!(public_role_id(id));
            }
        }
    }
}

pub(crate) fn public_role_id(id: &str) -> String {
    if id.starts_with("analyst-") || id.starts_with("topic-") && id.contains("-analyst-") {
        id.replacen("analyst-", "researcher-", 1)
    } else {
        public_role(id).to_owned()
    }
}

pub(crate) fn internal_role_id(id: &str) -> String {
    match id {
        _ if id.starts_with("researcher-")
            || id.starts_with("topic-") && id.contains("-researcher-") =>
        {
            id.replacen("researcher-", "analyst-", 1)
        }
        _ => canonical_role(id).to_owned(),
    }
}

fn inherited_profile(profile: &str) -> Option<&'static str> {
    match profile {
        "research_lead" | "researcher" => Some("task_planner"),
        "research_designer" => Some("researcher"),
        "research_review" => Some("review"),
        _ => None,
    }
}

impl Settings {
    /// Resolve model and thinking level independently through the profile's base.
    pub fn agent(&self, role: &str) -> AgentConfig {
        let name = public_role(role);
        let local = self.agent_overrides.get(name);
        assert!(
            name == "default" || PROFILES.contains(&name) || local.is_some(),
            "Unknown Pi profile {name:?}"
        );
        let parent = local
            .and_then(|profile| profile.extends.as_deref())
            .or_else(|| inherited_profile(name));
        let mut config = parent.map_or_else(
            || AgentConfig {
                model: (!self.model.is_empty()).then(|| self.model.clone()),
                thinking: self.thinking.clone(),
            },
            |base| self.agent(base),
        );
        if let Some(profile) = local {
            if let Some(model) = &profile.model {
                config.model = Some(model.clone());
            }
            if let Some(level) = &profile.thinking {
                config.thinking = Some(level.clone());
            }
        }
        config
    }

    pub fn agents(&self) -> Value {
        std::iter::once("default")
            .chain(PROFILES)
            .chain(
                self.agent_overrides
                    .iter()
                    .filter(|(_, cfg)| cfg.extends.is_some())
                    .map(|(key, _)| key.as_str()),
            )
            .map(|name| {
                let mut entry = json!(self.agent(name));
                if let Some(local) = self.agent_overrides.get(name) {
                    if let Some(base) = &local.extends {
                        entry["extends"] = json!(base);
                    }
                    if let Some(desc) = &local.description {
                        entry["description"] = json!(desc);
                    }
                }
                (name, entry)
            })
            .collect()
    }
}

#[test]
fn custom_profiles_inherit_models_and_validate_pinned_effort() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let load = |config: &str| Settings::from_project_text(dir.path(), config, dir.path());
    let settings = load(
        "[pi.agents.researcher]\nmodel='fixture/base'\n[pi.agents.design]\nextends='research_designer'\ndescription='Compare designs.'\n",
    )?;
    assert_eq!(settings.agents()["design"]["model"], "fixture/base");
    let pinned = load(
        "[pi.agents.researcher]\nmodel='fixture/r:high'\nthinking='low'\n[pi.agents.research_designer]\nmodel='fixture/r:high'\n",
    )?;
    for role in ["researcher", "research_designer"] {
        assert_eq!(
            json!(pinned.agent(role)),
            json!({"model":"fixture/r:high","thinking":"low"})
        );
    }
    for (name, base) in [
        ("expert", "research_review"),
        ("expert", "task_planner"),
        ("review", "implement"),
        ("plan", "researcher"),
        ("expert", "expert"),
        ("native_search", "web_researcher"),
    ] {
        assert!(
            load(&format!(
                "[pi.agents.{name}]\nextends='{base}'\ndescription='Test.'"
            ))
            .is_err()
        );
    }
    Ok(())
}
