pub mod actions;
pub mod activity;
pub mod capabilities;
pub mod chat;
pub mod config;
pub(crate) mod continuation;
pub mod decision;
pub mod handoff;
pub mod hook_agent;
pub mod hooks;
pub mod improve;
pub mod library;
pub mod lifecycle;
pub(crate) mod publication;
pub mod repair;
pub(crate) mod reply;
pub mod results;
pub mod roles;
pub mod sample;
pub mod semantics;
pub mod template;
pub mod threads;
pub mod tools;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::settings::Settings;
use crate::store::{Task, TaskMode};
use crate::string;

/// Shared fixtures for unit tests. Production callers supply their own workflow.
#[cfg(test)]
pub(crate) fn builtin(mode: TaskMode) -> Result<Value> {
    use std::{path::Path, sync::LazyLock};

    static DEVELOPMENT: LazyLock<Result<Value>> = LazyLock::new(|| {
        config::load_text(
            Path::new("development.yaml"),
            include_str!("../../tests/fixtures/workflows/development.yaml"),
        )
    });
    static BRAINSTORMING: LazyLock<Result<Value>> = LazyLock::new(|| {
        config::load_text(
            Path::new("brainstorming.yaml"),
            include_str!("../../tests/fixtures/workflows/brainstorming.yaml"),
        )
    });
    match mode {
        TaskMode::Development => &*DEVELOPMENT,
        TaskMode::Brainstorming => &*BRAINSTORMING,
    }
    .as_ref()
    .cloned()
    .map_err(|error| anyhow::anyhow!("{error:#}"))
}

fn has_matching_digest(task: &Task) -> bool {
    let marker = &task.data["agent_workflow_digest"];
    marker.is_string() && marker == &task.data["agent_workflow"]["digest"]
}

pub fn task_definition(task: &Task) -> Result<&Value> {
    let snapshot = task
        .data
        .get("agent_workflow")
        .with_context(|| format!("Task {} is missing its agent_workflow snapshot.", task.id))?;
    ensure!(
        has_matching_digest(task),
        "Task {} agent_workflow_digest is missing or does not match its snapshot.",
        task.id
    );
    config::definition(snapshot)
}

/// A cached handle cannot authorize a new mode, source or snapshot at the same generation.
pub(crate) fn same_binding(saved: &Task, task: &Task) -> bool {
    saved.source != "chat"
        && saved.source == task.source
        && saved.fingerprint == task.fingerprint
        && saved.data["workspace_lifecycle"] == 2
        && saved.mode == task.mode
        && saved.data.get("review_input") == task.data.get("review_input")
        && saved.data.get("workflow_source") == task.data.get("workflow_source")
        && saved.data.get("require_publication") == task.data.get("require_publication")
        && saved.data.get("publication_destination") == task.data.get("publication_destination")
        && has_matching_digest(saved)
        && saved.data["agent_workflow"] == task.data["agent_workflow"]
        && saved.data["agent_workflow_digest"] == task.data["agent_workflow_digest"]
}

pub(crate) fn runs_checks(role: &Value) -> bool {
    crate::array_items(&role["hooks"]["after_agent"]).any(|step| step["handler"] == "run_checks")
}

/// Infer delivery from the entry role of a resolved definition, regardless of display name.
pub fn delivery_mode(definition: &Value) -> Result<TaskMode> {
    let entry = string(definition, "entry")?;
    let role = &definition["roles"][entry];
    ensure!(role.is_object(), "Unknown entry role {entry:?}.");
    if runs_checks(role) {
        Ok(TaskMode::Development)
    } else {
        Ok(TaskMode::Brainstorming)
    }
}

/// Structural validation also accepts drafts. A task must be deliverable by
/// the native engine, which performs the actual checks and independent review.
pub fn validate_for_task(snapshot: &Value, mode: TaskMode, settings: &Settings) -> Result<()> {
    validate_delivery(config::definition(snapshot)?, mode, settings)
}

pub(crate) fn validate_delivery(
    definition: &Value,
    mode: TaskMode,
    settings: &Settings,
) -> Result<()> {
    ensure!(
        validated_delivery_mode(definition, settings)? == mode,
        "Workflow {:?} does not match task mode {}.",
        definition["name"],
        mode.canonical_name()
    );
    Ok(())
}

fn validated_delivery_mode(definition: &Value, settings: &Settings) -> Result<TaskMode> {
    let mode = validate_delivery_structure(definition, Some(settings))?;
    roles::validate_roles(definition, settings)?;
    Ok(mode)
}

/// Drafts can check the delivery sequence before a project is selected. On
/// admission, check project readiness at its original point in that sequence.
fn validate_delivery_structure(definition: &Value, project: Option<&Settings>) -> Result<TaskMode> {
    // All callers supply a resolved, schema-checked definition. Replies have no hooks.
    if definition["outcome"] == "reply" {
        return Ok(TaskMode::Brainstorming);
    }
    let mode = delivery_mode(definition)?;
    for (index, step) in crate::array_items(&definition["hooks"]["before_workflow"]).enumerate() {
        ensure!(
            step["handler"] != "sample",
            "hooks.before_workflow[{index}] cannot run a sample because the source Pi session does not exist yet."
        );
    }
    let entry = string(definition, "entry")?;
    let reviewer = roles::reviewer(definition, mode)?;
    if mode.is_development() {
        if let Some(settings) = project {
            ensure!(
                !settings.brainstorming_only && !settings.checks.is_empty(),
                "Development delivery requires configured project checks."
            );
        }
        ensure!(
            crate::array_items(&definition["roles"][entry]["hooks"]["after_agent"])
                .rev()
                .nth(1)
                .is_some_and(|step| step["handler"] == "run_checks" && step["async"] != true),
            "roles.{entry}.hooks.after_agent requires synchronous run_checks immediately before agent:{reviewer}."
        );
    }
    for (id, role) in definition["roles"]
        .as_object()
        .context("Missing workflow roles.")?
    {
        // Once control passes to the engine, no further handler can run
        // between checks and review, or after the terminal delivery stage.
        let steps = crate::array_items(&role["hooks"]["after_agent"]).as_slice();
        for (index, step) in steps.iter().enumerate() {
            if step["handler"] == "run_checks" {
                let remaining = &steps[index + 1..];
                let review_only = matches!(remaining, [item] if item["async"] != true
                    && item["handler"].as_str().and_then(|handler| handler.strip_prefix("agent:")) == Some(reviewer));
                ensure!(
                    mode.is_development()
                        && step["async"] != true
                        && (remaining.is_empty() || review_only),
                    "roles.{id}.hooks.after_agent[{index}] run_checks must be synchronous and final, or immediately followed by the final agent:{reviewer}."
                );
            }
        }
    }
    Ok(mode)
}
