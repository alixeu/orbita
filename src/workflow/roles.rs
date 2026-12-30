//! Bind workflow roles only at actual agent boundaries. A Pi session id (for
//! example `analyst-1`) and a project model profile are not workflow role ids.

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::settings::Settings;
use crate::store::{Task, TaskMode};
use crate::string;

use super::task_definition;

#[cfg(test)]
mod tests;

pub(super) fn self_call_limit(id: &str, role: &Value) -> Result<u64> {
    match role.get("self_call_limit") {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .filter(|limit| *limit <= 3)
            .with_context(|| format!("roles.{id}.self_call_limit must be an integer from 0 to 3.")),
    }
}

/// Check a proposed edge and return the remaining self-calls after admission.
/// Caller authorization is required first. Pass None only for a task
/// planner. Nested Pi calls use the same caller as direct calls. No mutable
/// counter is consumed by reservations, siblings or retries. An unbound helper
/// cannot reset the chain. Only a different bound role starts a new chain.
pub(crate) fn check_self_call(
    db: &crate::store::Db<'_>,
    task: &Task,
    caller: Option<&crate::orchestration::model::WorkNode>,
    target: &str,
) -> Result<u64> {
    use crate::orchestration::{assignments::implementation, dag, model::WorkState, workflow};
    let definition = task_definition(task)?;
    let role = definition["roles"]
        .get(target)
        .context("Unknown delegation target.")?;
    let limit = self_call_limit(target, role)?;
    let live = db.get(&task.id)?;
    ensure!(
        live.revision == task.revision
            && live.generation == task.generation
            && live.data["agent_workflow"] == task.data["agent_workflow"],
        "Stale delegation task."
    );
    let parents = db.development_ancestors(&live, false)?;
    let mut node = caller
        .map(|source| dag::get_node(db, &source.node_id))
        .transpose()?;
    if let (Some(expected), Some(current)) = (caller, node.as_ref()) {
        ensure!(
            expected.generation == current.generation,
            "Stale delegation caller."
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut count = 0;
    let mut continues = |id: Option<&str>| -> Result<bool> {
        let Some(id) = id else { return Ok(true) };
        ensure!(
            definition["roles"][id].is_object(),
            "Unknown role in delegation chain."
        );
        if id != target {
            return Ok(false);
        }
        count += 1;
        ensure!(
            count <= limit,
            "Role {target:?} reached self_call_limit={limit}. Choose a different role."
        );
        Ok(true)
    };
    for (index, owner) in std::iter::once(&live).chain(&parents).enumerate() {
        while let Some(current) = node.take() {
            let version =
                if owner.mode.is_development() && !owner.data["research_frame"].is_object() {
                    owner.revision
                } else {
                    workflow::version(owner)?
                };
            ensure!(
                current.root_task_id == owner.id
                    && current.task_revision == owner.revision
                    && current.plan_version == version
                    && current.work_state != WorkState::Cancelled
                    && seen.insert(current.node_id.clone()),
                "Stale or cyclic delegation chain."
            );
            let Some(parent) = current.parent_id.as_deref() else {
                break;
            };
            if !continues(super::threads::workflow_role(db, owner, &current)?.as_deref())? {
                return Ok(limit - count);
            }
            node = Some(dag::get_node(db, parent)?);
        }
        let binding = if owner.parent_id.is_none() {
            Some(string(definition, "entry")?)
        } else {
            owner.data["workflow_role"].as_str()
        };
        if !continues(binding)? {
            return Ok(limit - count);
        }
        if let Some(parent) = parents.get(index) {
            node = implementation::requester(db, parent, owner)?;
        }
    }
    Ok(limit - count)
}

/// Whether the role handles delegated public research through provider search.
pub fn uses_native_search(role: &Value) -> bool {
    role["web_search"] == true
}

/// Return a project profile that can safely be passed to Settings::agent.
/// A workflow can refer to a configured selector but cannot invent a profile.
pub fn model_profile(settings: &Settings, model: Option<&str>) -> Result<String> {
    let model = model.unwrap_or("default");
    let profiles = settings.agents();
    if profiles.get(model).is_some() {
        return Ok(model.to_owned());
    }
    // An inherited model may appear in many profiles with different effort.
    if profiles["default"]["model"] == model {
        return Ok("default".into());
    }
    profiles
        .as_object()
        .and_then(|items| {
            items
                .iter()
                .find(|(_, value)| value["model"] == model)
                .map(|(id, _)| id.clone())
        })
        .with_context(|| format!("Unknown project model or alias {model:?}."))
}

pub(crate) fn role_agent(
    settings: &Settings,
    profile: &str,
    id: Option<&str>,
    role: &Value,
) -> Result<crate::settings::AgentConfig> {
    let mut agent = settings.agent(profile);
    if let Some(id) = id
        && let Some(level) = thinking_override(&format!("roles.{id}"), role)?
    {
        agent.thinking = Some(level.to_owned());
    }
    Ok(agent)
}

#[test]
fn frozen_role_thinking_overrides_only_this_invocation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let settings = Settings::from_project_text(
        dir.path(),
        "[pi.agents.researcher]\nmodel='fixture/base'\nthinking='high'",
        dir.path(),
    )?;
    let resolve = |role: Value| role_agent(&settings, "researcher", Some("worker"), &role);
    let selected = resolve(serde_json::json!({"thinking":"off"}))?;
    assert_eq!(selected.model.as_deref(), Some("fixture/base"));
    assert_eq!(selected.thinking.as_deref(), Some("off"));
    assert!(resolve(serde_json::json!({"thinking":"auto"})).is_err());
    let inherited = resolve(serde_json::json!({}))?;
    assert_eq!(inherited.thinking.as_deref(), Some("high"));
    Ok(())
}

/// Only omission inherits the project profile. Explicit "off" is a Pi level.
pub(super) fn thinking_override<'a>(at: &str, role: &'a Value) -> Result<Option<&'a str>> {
    let Some(value) = role.get("thinking") else {
        return Ok(None);
    };
    let levels = crate::settings::agents::THINKING;
    let level = value
        .as_str()
        .filter(|level| levels.contains(level))
        .with_context(|| format!("{at}.thinking must be one of {}", levels.join(", ")))?;
    Ok(Some(level))
}

/// Search needs a public question. Checks need an implementation candidate.
/// Independent review and other agent hooks receive neither.
pub(super) fn validate_roles(definition: &Value, settings: &Settings) -> Result<()> {
    let roles = definition["roles"]
        .as_object()
        .context("Missing workflow roles.")?;
    for (id, role) in roles {
        if let Some(model) = role["model"].as_str() {
            model_profile(settings, Some(model))
                .with_context(|| format!("Unknown roles.{id}.model {model:?}."))?;
        }
        let search = uses_native_search(role);
        for step in crate::array_items(&role["hooks"]["after_agent"]) {
            ensure!(
                search || step["handler"] != "collect_citations",
                "roles.{id}.hooks.after_agent collect_citations requires roles.{id}.web_search to be true."
            );
            ensure!(
                !search || step["handler"] != "run_checks",
                "roles.{id}.hooks.after_agent run_checks cannot run in a public web search assignment."
            );
        }
    }
    for scope in std::iter::once(definition).chain(roles.values()) {
        for step in scope["hooks"]
            .as_object()
            .into_iter()
            .flat_map(|hooks| hooks.values())
            .flat_map(crate::array_items)
        {
            if let Some(target) = step["handler"]
                .as_str()
                .and_then(|name| name.strip_prefix("agent:"))
            {
                if let Some(model) = step["model"].as_str() {
                    model_profile(settings, Some(model))
                        .with_context(|| format!("Unknown agent:{target} hook.model {model:?}."))?;
                }
                let role = &definition["roles"][target];
                ensure!(
                    !super::runs_checks(role),
                    "agent:{target} cannot run implementation checks. Use run_checks only on implementation assignments."
                );
            }
        }
    }
    Ok(())
}

/// The final synchronous agent is the engine's independent reviewer. Other
/// roles may run earlier, but cannot also be the reviewer of the same delivery.
pub(super) fn reviewer(definition: &Value, mode: TaskMode) -> Result<&str> {
    let entry = string(definition, "entry")?;
    let handlers =
        crate::array_items(&definition["roles"][entry]["hooks"]["after_agent"]).as_slice();
    let reviewer = handlers.last()
        .filter(|item| item["async"] != true)
        .and_then(|item| item["handler"].as_str()?.strip_prefix("agent:"))
        .filter(|role| *role != entry && definition["roles"][*role].is_object())
        .with_context(|| format!("roles.{entry}.hooks.after_agent must end with an independent synchronous agent:<role> reviewer for {} delivery.", mode.canonical_name()))?;
    ensure!(
        !handlers[..handlers.len() - 1]
            .iter()
            .any(|item| item["handler"]
                .as_str()
                .and_then(|name| name.strip_prefix("agent:"))
                == Some(reviewer)),
        "Duplicate agent:{reviewer} in roles.{entry}.hooks.after_agent."
    );
    Ok(reviewer)
}

fn delegated(definition: &Value, role: &Value) -> Result<Option<String>> {
    if role.is_null() {
        return Ok(None);
    }
    let id = role.as_str().context("Expected a workflow role id.")?;
    ensure!(
        definition["roles"][id].is_object(),
        "Unknown workflow role {id:?}."
    );
    Ok(Some(id.to_owned()))
}

pub fn resolve(task: &Task, phase: &str, context: &Value) -> Result<Option<String>> {
    resolve_in(task_definition(task)?, task, phase, context)
}

pub(crate) fn resolve_in(
    definition: &Value,
    task: &Task,
    phase: &str,
    context: &Value,
) -> Result<Option<String>> {
    let entry = string(definition, "entry")?;
    let assigned = |role: &Value| delegated(definition, role);
    let binding = match phase {
        "brainstorm_verify" | "review" | "pr_review" => {
            Some(reviewer(definition, task.mode)?.to_owned())
        }
        "brainstorm_overall" | "brainstorm_synthesize" => Some(entry.to_owned()),
        "plan" | "implement" if task.parent_id.is_none() => Some(entry.to_owned()),
        // The durable assignment (including an explicit null for a general
        // assistant) takes precedence over model and session display metadata.
        "plan" | "implement" => assigned(
            task.data
                .get("workflow_role")
                .unwrap_or(&context["workflow_role"]),
        )?,
        "research_analyze" => {
            let assignment = &context["assignment"];
            assigned(
                assignment
                    .get("workflow_role")
                    .or_else(|| context.get("workflow_role"))
                    .unwrap_or(&assignment["role"]),
            )?
        }
        "hook_agent" | "web_research" | "web_researcher" | "github_editor" => {
            assigned(&context["workflow_role"])?
        }
        _ => None,
    };
    Ok(binding)
}
