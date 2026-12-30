//! A reply shares the local document queue and brief, never its delivery engine.
use crate::{
    Runtime, pi, process,
    settings::Settings,
    store::{Db, StaleTask, Task, TaskMode, private_directory},
    string,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, io::Write, time::Duration};

#[cfg(test)]
mod tests;

pub(super) fn validate(def: &Value) -> Result<()> {
    let entry = string(def, "entry")?;
    let role = &def["roles"][entry];
    ensure!(
        def["outcome"] == "reply",
        "Unsupported workflow outcome. Expected reply."
    );
    ensure!(
        role.get("tools")
            .is_none_or(|v| v.as_object().is_some_and(|tools| tools.is_empty())),
        "A reply runs without tools. Omit roles.{entry}.tools or use an empty object."
    );
    ensure!(
        def["roles"].as_object().is_some_and(|r| r.len() == 1)
            && role.is_object()
            && [def, role]
                .iter()
                .all(|scope| scope.get("hooks").is_none_or(|hooks| hooks
                    .as_object()
                    .is_some_and(|o| o.values().all(|v| v.as_array().is_some_and(Vec::is_empty)))))
            && ["delegates", "wait_for"].iter().all(|k| role
                .get(k)
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)))
            && role["web_search"] != true
            && role.get("self_call_limit").is_none(),
        "A reply requires exactly one role without hooks, delegation, self calls or web search."
    );
    Ok(())
}

impl Task {
    // For exclusion guards only. Admission always checks the full frozen definition.
    pub fn is_workflow_reply(&self) -> bool {
        self.data["agent_workflow"]["definition"]["outcome"] == "reply"
            || self.data["workflow_reply"].is_object()
    }
}

pub(crate) fn check_task(task: &Task) -> Result<&Value> {
    let def = task.workflow_definition()?;
    ensure!(
        def["outcome"] == "reply"
            && task.source == "local"
            && task.parent_id.is_none()
            && task.issue.is_none()
            && task.mode == TaskMode::Brainstorming
            && task.phase == "brainstorm_plan"
            && [
                "require_publication",
                "publication_destination",
                "workflow_source",
                "review_input",
                "workflow_reply",
                "brainstorm_documents",
                "brainstorm_prompt",
                "approval"
            ]
            .iter()
            .all(|key| task.data[*key].is_null()),
        "Reply requires a fresh local root with no delivery or publication."
    );
    task.require_current_workspace()?;
    Ok(def)
}

pub(crate) fn current(rt: &Runtime, db: &Db<'_>, task: &Task, run: &str) -> Result<()> {
    rt.ensure_running()?;
    ensure!(
        db.get(&task.id)? == *task && db.run_is_current(task, run)?,
        StaleTask(task.id.clone())
    );
    let definition = check_task(task)?;
    ensure!(
        db.workflow_origin_matches(task, true)?,
        "Invalid reply task origin or pending delivery."
    );
    let current = Settings::load(&rt.root, &rt.store.directory)?;
    ensure!(
        current.policy == rt.settings.policy,
        "Project policy changed. Reopen the project."
    );
    super::roles::validate_roles(definition, &current)
}

fn verify_model(expected: Option<&str>, model: &str) -> Result<()> {
    if let Some(expected) = expected.filter(|id| id.contains('/')) {
        ensure!(
            model == expected,
            "Pi used {model} instead of the requested {expected}."
        );
    }
    Ok(())
}

pub(crate) fn run(rt: &Runtime, task: &Task, run: &str) -> Result<Value> {
    rt.store.read(|db| current(rt, db, task, run))?;
    let def = task.workflow_definition()?;
    let entry = string(def, "entry")?;
    let role = &def["roles"][entry];
    let profile = super::roles::model_profile(&rt.settings, role["model"].as_str())?;
    let agent = super::roles::role_agent(&rt.settings, &profile, Some(entry), role)?;
    let brief = task.spec["original_request"]
        .as_str()
        .unwrap_or(string(&task.spec, "objective")?);
    // Older CLIs may ignore unsupported isolation switches. Fail before sending the brief.
    ensure!(
        rt.pi_version()? == "1.12.0",
        "A tool-free reply requires Pi 1.12.0."
    );
    let scratch = tempfile::Builder::new().prefix("orbita-reply-").tempdir()?;
    let system = scratch.path().join("system.md");
    let append = scratch.path().join("append.md");
    fs::write(&system, string(role, "prompt")?)?;
    fs::write(&append, "")?;
    let sessions = rt.store.directory.join("sessions");
    private_directory(&sessions)?;
    let session = crate::id();
    let file = sessions.join(format!("{session}.jsonl"));
    let mut header = tempfile::NamedTempFile::new_in(&sessions)?;
    writeln!(
        header,
        "{}",
        json!({"type":"session","version":3,"id":session,"cwd":rt.root,"timestamp":chrono::Utc::now().to_rfc3339()})
    )?;
    header.persist_noclobber(&file)?;
    let mut cmd = pi::pi_command(
        Some(&rt.settings),
        scratch.path(),
        &scratch.path().join("unused"),
    )?;
    cmd.env_remove("ORBITA_CONTEXT")
        .env("TMPDIR", scratch.path())
        .args([
            "--mode",
            "json",
            "--print",
            "--no-approve",
            "--no-tools",
            "--no-extensions",
            "--no-mcp",
            "--no-context-files",
            "--no-skills",
            "--no-themes",
            "--no-prompt-templates",
            "--offline",
            "--session",
        ])
        .arg(&file)
        .arg("--system-prompt")
        .arg(system)
        .arg("--append-system-prompt")
        .arg(append);
    if let Some(model) = &agent.model {
        cmd.arg("--model").arg(model);
    }
    if let Some(level) = &agent.thinking {
        cmd.arg("--thinking").arg(level);
    }
    {
        let _lock = rt.store.lock(&task.id)?;
        rt.record_pi_session(
            json!({
                "session_id":session,"session_file":file,"phase":"workflow_reply",
                "role":entry,"role_id":entry,"model":agent.model,"thinking":agent.thinking,
                "input_chars":brief.chars().count()
            }),
            Some(task),
            Some(run),
        )?;
    }
    let seconds = [rt.settings.timeout, rt.settings.pi_idle_timeout]
        .into_iter()
        .filter(|s| *s > 0)
        .min()
        .unwrap_or(300);
    let output = process::run(
        &mut cmd,
        Some(brief.as_bytes()),
        Duration::from_secs(seconds as u64),
        16 * 1024 * 1024,
        Some(&rt.stop),
    )?;
    ensure!(
        output.status.success(),
        "Pi reply exited with {}",
        output.status
    );
    let mut frames = serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Value>();
    let first = frames.next().context("Missing Pi session")??;
    ensure!(
        first["type"] == "session" && first["id"] == session,
        "Unexpected Pi session"
    );
    let mut answer = None;
    for event in frames {
        let event = event?;
        ensure!(
            !matches!(
                event["type"].as_str(),
                Some("tool_execution_start" | "tool_execution_end" | "extension_error")
            ),
            "Unexpected Pi tool or extension event"
        );
        if event["type"] == "message_end" && event["message"]["role"] == "assistant" {
            ensure!(answer.is_none(), "Unexpected additional reply");
            answer = Some(event["message"].clone());
        }
    }
    let message = answer.context("Missing Pi assistant reply")?;
    ensure!(message["stopReason"] == "stop", "Incomplete Pi reply");
    let mut text = String::new();
    for part in crate::array_items(&message["content"]) {
        match part["type"].as_str() {
            Some("text") => text.push_str(string(part, "text")?),
            Some("thinking") => (),
            _ => anyhow::bail!("Unexpected reply content"),
        }
    }
    ensure!(!text.trim().is_empty(), "Empty Pi reply");
    let model = format!(
        "{}/{}",
        string(&message, "provider")?,
        string(&message, "model")?
    );
    verify_model(agent.model.as_deref(), &model)?;
    let recording = fs::read_to_string(file)?;
    let last: Value =
        serde_json::from_str(recording.lines().last().context("Empty Pi recording")?)?;
    ensure!(last["message"] == message, "Missing recorded Pi reply");
    Ok(json!({
        "session_id":session,"text":text,"model":model,
        "usage":message["usage"], "thinking":message["thinkingLevel"]
    }))
}
