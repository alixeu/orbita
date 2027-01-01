//! Only explicitly selected workflows cross this boundary. Recovery never opens the source files.

use std::{collections::HashSet, fs, path::Path, sync::LazyLock};

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

use crate::orchestration::records::canonical_digest;

pub mod organization;
mod parse;
mod prompt;
#[cfg(test)]
mod tests;

/// Resolve both kinds of prompt before freezing the definition. This checks the portable
/// schema. Project-specific model availability and delivery requirements need task settings.
pub fn load(path: &Path) -> Result<Value> {
    let source =
        fs::read_to_string(path).with_context(|| format!("Reading workflow {}", path.display()))?;
    load_source(path, &source, Origin::File)
}

/// External triggers may read only files opened beneath the configured project root.
pub(crate) fn load_bound(path: &Path, root: &Path) -> Result<Value> {
    let relative = path
        .strip_prefix(root)
        .context("Workflow outside project")?
        .components()
        .collect::<std::path::PathBuf>();
    let file = crate::settings::open_workflow_file(
        root,
        relative.to_str().context("Invalid workflow path")?,
    )?;
    let source = std::io::read_to_string(file)
        .with_context(|| format!("Reading workflow {}", path.display()))?;
    load_source(path, &source, Origin::Bound(root))
}

/// Resolve an already-read proposal as it would load at `path`, before replacing any files.
pub(crate) fn load_text(path: &Path, source: &str) -> Result<Value> {
    load_source(path, source, Origin::Proposal)
}

enum Origin<'a> {
    File,
    Bound(&'a Path),
    Proposal,
}

fn load_source(path: &Path, source: &str, origin: Origin<'_>) -> Result<Value> {
    let resolve = || -> Result<Value> {
        let mut definition = parse::decode(path, source, false)?;
        let mut base = path.parent().context("Missing workflow directory")?;
        let mut root = match origin {
            Origin::Bound(root) => Some(root),
            _ => None,
        };
        if definition["kind"] == "organization" {
            base = organization::directory(path)?;
            let boundary = root.unwrap_or(base);
            // An ordinary explicit workflow may follow links. Reopen an organization
            // through the checked reader before trusting any of its file references.
            definition = match origin {
                Origin::File => organization::load(path)?,
                Origin::Bound(_) | Origin::Proposal => {
                    organization::from_source(path, source, boundary)?
                }
            }
            .definition();
            root = Some(boundary);
        }
        match root {
            Some(root) => prompt::expand_bound(&mut definition, base, root)?,
            None => prompt::expand(&mut definition, base)?,
        }
        freeze(definition)
    };
    resolve().map_err(|error| anyhow::anyhow!("Workflow {}: {error:#}", path.display()))
}

pub(super) fn draft_json(source: &str) -> Result<Value> {
    parse::decode(Path::new("draft.json"), source, true)
}

/// Drafts use the file grammar but never read prompts from disk.
pub(super) fn inline(path: &Path, source: &str) -> Result<Value> {
    let mut definition = parse::decode(path, source, true)?;
    prompt::resolve(&mut definition, None)?;
    freeze(definition)
}

fn freeze(mut definition: Value) -> Result<Value> {
    if let Some(object) = definition.as_object_mut() {
        object.entry("hooks").or_insert_with(|| json!({}));
    }
    validate(&definition)?;
    Ok(json!({"version": 1, "digest": canonical_digest(&definition), "definition": definition}))
}

/// Validate the envelope and the resolved schema even when the stored digest matches.
pub fn definition(snapshot: &Value) -> Result<&Value> {
    fields(
        snapshot,
        "agent_workflow",
        &["version", "definition", "digest"],
    )?;
    ensure!(
        snapshot["version"] == 1,
        "Missing or unsupported agent_workflow.version"
    );
    let definition = snapshot
        .get("definition")
        .context("Missing agent_workflow.definition")?;
    ensure!(
        snapshot["digest"] == canonical_digest(definition),
        "Missing or mismatched agent_workflow.digest"
    );
    validate(definition)?;
    Ok(definition)
}

fn fields(value: &Value, at: &str, allowed: &[&str]) -> Result<()> {
    let object = value
        .as_object()
        .with_context(|| format!("{at} must be an object"))?;
    for key in object.keys() {
        ensure!(allowed.contains(&key.as_str()), "Unknown field {at}.{key}");
    }
    Ok(())
}

fn text<'a>(value: &'a Value, at: &str) -> Result<&'a str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .with_context(|| format!("{at} must be a nonempty string"))
}

fn model_selector(item: &Value, at: &str) -> Result<()> {
    if let Some(value) = item.get("model") {
        let model = text(value, &format!("{at}.model"))?;
        ensure!(
            !model.starts_with('-')
                && !model.chars().any(|c| c.is_whitespace() || c.is_control())
                && model.split('/').all(|part| !part.is_empty()),
            "Invalid {at}.model selector {model:?}"
        );
    }
    Ok(())
}

/// Check role keys even in Studio drafts with incomplete prompts or references.
pub fn validate_role_fields(id: &str, role: &Value) -> Result<()> {
    let at = format!("roles.{id}");
    fields(
        role,
        &at,
        &[
            "name",
            "description",
            "prompt",
            "model",
            "thinking",
            "web_search",
            "tools",
            "delegates",
            "wait_for",
            "self_call_limit",
            "hooks",
        ],
    )?;
    if let Some(tools) = role.get("tools") {
        super::capabilities::validate(tools).with_context(|| format!("Invalid {at}.tools"))?;
    }
    super::roles::self_call_limit(id, role)?;
    super::roles::thinking_override(&at, role)?;
    ensure!(
        role.get("web_search").is_none_or(Value::is_boolean),
        "roles.{id}.web_search must be a boolean"
    );
    Ok(())
}

#[test]
fn frozen_role_thinking_schema() {
    for level in crate::settings::agents::THINKING {
        validate_role_fields("worker", &serde_json::json!({"thinking":level})).unwrap();
    }
    for invalid in [
        "null", "false", "42", "[]", "{}", "\"HIGH\"", "\" low\"", "\"\"",
    ] {
        let value: Value = serde_json::from_str(invalid).unwrap();
        let error =
            validate_role_fields("worker", &serde_json::json!({"thinking":value})).unwrap_err();
        assert!(error.to_string().contains("roles.worker.thinking"));
    }
}

#[test]
fn question_forks_require_a_recorded_source_on_first_launch() -> Result<()> {
    let agent = json!({"handler":"agent:peer","async":true});
    let question = crate::patch(&agent, json!({"prompt":"Check the source"}));
    let tool = crate::patch(&question, json!({"tool":"read"}));
    let draft = json!({
        "name":"Review", "entry":"lead",
        "hooks":{"before_workflow":[agent],"after_workflow":[question]},
        "roles":{
            "lead":{"prompt":"Write","hooks":{
                "before_agent":[agent], "before_tool":[tool], "after_tool":[tool],
                "after_agent":[question,{"handler":"agent:reviewer"}]
            }},
            "peer":{"prompt":"Check"}, "reviewer":{"prompt":"Review"}
        }
    });
    freeze(draft.clone())?;
    for (pointer, location) in [
        ("/hooks/before_workflow/0", "hooks.before_workflow[0]"),
        (
            "/roles/lead/hooks/before_agent/0",
            "roles.lead.hooks.before_agent[0]",
        ),
    ] {
        let mut invalid = draft.clone();
        *invalid.pointer_mut(pointer).unwrap() = question.clone();
        let error = freeze(invalid).unwrap_err().to_string();
        assert!(
            error.contains(location) && error.contains("source Pi session"),
            "{error}"
        );
    }
    Ok(())
}

pub(super) fn validate(definition: &Value) -> Result<()> {
    fields(
        definition,
        "definition",
        &["name", "entry", "roles", "hooks", "outcome"],
    )?;
    if definition.get("outcome").is_some() {
        super::reply::validate(definition)?;
    }
    text(&definition["name"], "name")?;
    let roles = definition["roles"]
        .as_object()
        .context("roles must be an object")?;
    let entry = text(&definition["entry"], "entry")?;
    ensure!(roles.contains_key(entry), "Unknown entry role {entry:?}");
    ensure!(
        !super::roles::uses_native_search(&roles[entry]),
        "roles.{entry} cannot enable native web search on the entry role. Delegate a public research assignment instead."
    );
    hooks(definition, "hooks", roles, true)?;
    for (id, role) in roles {
        let at = format!("roles.{id}");
        ensure!(identifier(id), "Invalid role ID {id:?} in roles");
        validate_role_fields(id, role)?;
        for key in ["name", "description"] {
            if let Some(value) = role.get(key) {
                text(value, &format!("{at}.{key}"))?;
            }
        }
        model_selector(role, &at)?;
        for field in ["delegates", "wait_for"] {
            let Some(ids) = role.get(field) else { continue };
            let ids = ids
                .as_array()
                .with_context(|| format!("{at}.{field} must be an array"))?;
            ensure!(
                ids.is_empty() || super::capabilities::allowed(role.get("tools"), "delegate_task"),
                "{at}.{field} requires delegate_task in {at}.tools"
            );
            let mut seen = HashSet::new();
            for (i, value) in ids.iter().enumerate() {
                let key = format!("{at}.{field}[{i}]");
                let id = text(value, &key)?;
                ensure!(roles.contains_key(id), "Unknown {key} role {id:?}");
                ensure!(seen.insert(id), "Duplicate {key} role {id:?}");
            }
        }
        let field = format!("{at}.prompt");
        prompt::references(text(&role["prompt"], &field)?, &field, roles)?;
        hooks(role, &format!("{at}.hooks"), roles, false)?;
    }
    Ok(())
}

fn hooks(scope: &Value, at: &str, roles: &Map<String, Value>, global: bool) -> Result<()> {
    let Some(hooks) = scope.get("hooks") else {
        return Ok(());
    };
    let events = hooks
        .as_object()
        .with_context(|| format!("{at} must be an object"))?;
    for (event, declarations) in events {
        let tool_event = matches!(event.as_str(), "before_tool" | "after_tool");
        let valid = if global {
            matches!(event.as_str(), "before_workflow" | "after_workflow")
        } else {
            tool_event || matches!(event.as_str(), "before_agent" | "after_agent")
        };
        ensure!(valid, "Unknown or misplaced {at}.{event}");
        let declarations = declarations
            .as_array()
            .with_context(|| format!("{at}.{event} must be an array"))?;
        for (index, item) in declarations.iter().enumerate() {
            let key = format!("{at}.{event}[{index}]");
            hook(item, &key, event, roles)?;
            if tool_event && let Some(tool) = item["tool"].as_str() {
                ensure!(
                    super::capabilities::allowed(scope.get("tools"), tool),
                    "{key}.tool requires {tool} in the role's tools"
                );
            }
        }
    }
    Ok(())
}

pub(super) fn hook(item: &Value, key: &str, event: &str, roles: &Map<String, Value>) -> Result<()> {
    if let Some(name) = item.get("name") {
        text(name, &format!("{key}.name"))?;
    }
    if let Some(target) = item.get("target") {
        ensure!(
            matches!(event, "before_tool" | "after_tool") && item["tool"] == "delegate_task",
            "{key}.target requires a delegate_task tool hook"
        );
        let id = text(target, &format!("{key}.target"))?;
        ensure!(roles.contains_key(id), "Unknown {key}.target role {id:?}");
    }
    if item["handler"] == "offer_handoff" {
        ensure!(
            event == "after_workflow",
            "Unexpected {key}.handler offer_handoff outside after_workflow"
        );
        return fields(item, key, &["handler", "name"]);
    }
    if item["handler"] == "tool:notify_local" {
        fields(
            item,
            key,
            &[
                "handler",
                "async",
                "tool",
                "name",
                "target",
                "matcher",
                "recipient",
            ],
        )?;
        ensure!(
            item["async"] == true
                && super::semantics::local_notification()
                    .host_events
                    .contains(&event)
                && item["recipient"]
                    .as_str()
                    .is_some_and(super::lifecycle::external::valid_target),
            "Invalid local notification at {key}"
        );
    } else if item["handler"] == "tool:thread_send" {
        fields(
            item,
            key,
            &[
                "handler",
                "async",
                "tool",
                "name",
                "target",
                "matcher",
                "recipient",
                "message",
                "forward_result",
                "fields",
            ],
        )?;
        let recipient = text(&item["recipient"], &format!("{key}.recipient"))?;
        ensure!(
            roles
                .get(recipient)
                .is_some_and(|role| role.is_object() && !super::roles::uses_native_search(role)),
            "Invalid {key}.recipient"
        );
        let message = text(&item["message"], &format!("{key}.message"))?;
        ensure!(
            message.chars().count() <= 2000 && crate::redact(message) == message,
            "Unsafe or oversized {key}.message"
        );
        ensure!(
            item["async"] == true && matches!(event, "before_tool" | "after_tool"),
            "{key} requires an asynchronous tool event"
        );
        ensure!(
            item.get("forward_result").is_none_or(Value::is_boolean)
                && (item["forward_result"] != true || event == "after_tool"),
            "Invalid {key}.forward_result"
        );
        if let Some(selected) = item.get("fields") {
            message_fields(item, selected, key, event)?;
        }
    } else {
        fields(
            item,
            key,
            &[
                "handler", "async", "tool", "prompt", "name", "target", "matcher", "model",
                "thinking",
            ],
        )?;
    }
    if item.get("matcher").is_some()
        || item["handler"] == "tool:thread_send"
        || (item["handler"] == "tool:notify_local" && matches!(event, "before_tool" | "after_tool"))
    {
        ensure!(
            matches!(event, "before_tool" | "after_tool"),
            "{key}.matcher requires a tool event"
        );
        super::hooks::matcher::validate(item, event).with_context(|| format!("Invalid {key}"))?;
    }
    ensure!(
        item.get("async").is_none_or(Value::is_boolean),
        "{key}.async must be a boolean"
    );
    if matches!(event, "before_tool" | "after_tool") {
        let tool = text(&item["tool"], &format!("{key}.tool"))?;
        ensure!(
            tool != "web_search",
            "{key}.tool cannot target provider-managed web_search. Use after_agent collect_citations to verify sources."
        );
        ensure!(known_tool(tool), "Unknown {key}.tool {tool:?}");
    } else {
        ensure!(
            item.get("tool").is_none(),
            "Unexpected {key}.tool outside a tool hook"
        );
    }
    let handler = text(&item["handler"], &format!("{key}.handler"))?;
    if handler.starts_with("agent:") && item["async"] == true && item.get("prompt").is_some() {
        ensure!(
            !matches!(event, "before_agent" | "before_workflow"),
            "{key}.prompt cannot fork a question before the source Pi session is recorded. Use before_tool, after_tool, after_agent or after_workflow."
        );
        model_selector(item, key)?;
        super::roles::thinking_override(key, item)?;
        let prompt = text(&item["prompt"], &format!("{key}.prompt"))?;
        ensure!(
            prompt.len() <= 8192 && crate::redact(prompt) == prompt,
            "Unsafe or oversized {key}.prompt"
        );
    } else {
        for option in ["model", "thinking"] {
            ensure!(
                item.get(option).is_none(),
                "{key}.{option} requires an asynchronous agent with a prompt"
            );
        }
        if handler == "sample" {
            text(&item["prompt"], &format!("{key}.prompt"))?;
            return Ok(());
        }
        ensure!(
            item.get("prompt").is_none(),
            "Unexpected {key}.prompt for {handler:?}"
        );
    }
    if matches!(handler, "run_checks" | "collect_citations") {
        ensure!(
            item["async"] != true,
            "{key}.async must be false for {handler}"
        );
    }
    let valid_handler = match handler {
        "github_sync" | "tool:thread_send" | "tool:notify_local" => true,
        "run_checks" | "collect_citations" => event == "after_agent",
        _ => {
            let target = handler.strip_prefix("agent:").and_then(|id| roles.get(id));
            ensure!(
                !target.is_some_and(super::roles::uses_native_search),
                "{key}.handler {handler} cannot invoke a web search role. Delegate a public research assignment instead."
            );
            target.is_some_and(Value::is_object)
        }
    };
    ensure!(
        valid_handler,
        "Unknown or misplaced {key}.handler {handler:?}"
    );
    Ok(())
}

fn message_fields(item: &Value, selected: &Value, key: &str, event: &str) -> Result<()> {
    let (tool, stage) = super::hooks::matcher::trigger(item, event)?;
    let selected = selected
        .as_array()
        .with_context(|| format!("{key}.fields must be an array"))?;
    let mut seen = HashSet::new();
    for (i, name) in selected.iter().enumerate() {
        let at = format!("{key}.fields[{i}]");
        let name = text(name, &at)?;
        ensure!(seen.insert(name), "Duplicate {at} field {name:?}");
        let (source, field) = name
            .split_once('.')
            .with_context(|| format!("Invalid {at}"))?;
        let source =
            serde_json::from_value(json!(source)).with_context(|| format!("Invalid {at}"))?;
        ensure!(
            tool.field(stage, source, field)
                .is_some_and(|field| !field.operators().is_empty()
                    && !matches!(field.schema["type"].as_str(), Some("array" | "object"))),
            "Unknown or unavailable {at} field {name:?}"
        );
    }
    Ok(())
}

fn identifier(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

// Prompts can reference provider search, which has no local hook events.
fn known_tool(name: &str) -> bool {
    name == "web_search"
        || local_tool_names()
            .binary_search_by_key(&name, String::as_str)
            .is_ok()
}

/// Sorted local names accepted in prompt references and tool hooks.
pub fn local_tool_names() -> &'static [String] {
    static REGISTERED: LazyLock<Vec<String>> = LazyLock::new(|| {
        let mut schemas = super::tools::chat_schemas();
        let research = json!({"available_analysts":["analyst"], "allowed_record_ids":[]});
        for phase in [
            "brainstorm_overall",
            "brainstorm_synthesize",
            "brainstorm_verify",
            "research_analyze",
        ] {
            schemas.extend(crate::brainstorming::tools(phase, true, &research));
        }
        // Include conditional schemas such as resolving an earlier finding.
        // These inputs are used only to collect names, never for dispatch.
        let development = json!({
            "needs_branch_slug":true, "regression_checks":["check"], "can_replan":true,
            "structured_review":true, "complex_review":true, "acceptance_items":[{"id":1}],
            "untrusted_review_findings":[{"receipt_id":"finding"}], "test_risks":[{}],
            "anchor_count":1, "open_problems":[{"id":1}]
        });
        for phase in ["plan", "implement", "review", "pr_review"] {
            schemas.extend(crate::pi::development_tools(phase, &development));
        }
        let mut names: Vec<_> = schemas
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .chain(
                crate::github_editor::tools::EDITOR_TOOL_NAMES
                    .iter()
                    .copied(),
            )
            .chain(crate::pi::NATIVE_TOOLS)
            // Session-specific extensions outside phase schemas.
            .chain([
                "list_files",
                "read_input",
                "search_evidence",
                "read_evidence",
                "inspect_candidate",
                "remember_decision",
                "probe_check",
            ])
            .filter(|name| !matches!(*name, "web_search" | "codemode"))
            .map(str::to_owned)
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    });
    &REGISTERED
}
