//! A sample is a single provider call over a frozen Pi transcript. It has no
//! scheduler identity. The caller records the usage against the source event.
use crate::{Runtime, pi, process, settings::Settings};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::atomic::AtomicBool,
    time::Duration,
};
use tempfile::NamedTempFile;

#[cfg(test)]
mod tests;

const MAX_RECORDING: u64 = 64 * 1024 * 1024;
const MAX_OUTPUT: usize = 2_000_000;

/// Call at the *event*, before queueing background work. Move the guard into
/// the worker and pass its path to `sample`. A durable queue can persist the
/// guard in its private directory and remove it when retiring the event.
/// Unlike a delegation fork, this includes the current answer or tool result.
pub fn snapshot(session_file: &Path) -> Result<NamedTempFile> {
    let source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(session_file)
        .context("Cannot open the source Pi session for sampling")?;
    let meta = source.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_RECORDING,
        "Invalid or oversized Pi session for sampling"
    );
    let mut reader = BufReader::new(source.take(meta.len()));
    let mut frozen = tempfile::Builder::new()
        .prefix("orbita-sample-")
        .suffix(".jsonl")
        .tempfile()?;
    let mut ids = HashSet::new();
    let mut line = Vec::new();
    let mut header = false;
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let entry: Value =
            serde_json::from_slice(&line).context("Invalid complete Pi session record")?;
        let id = entry["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("Missing Pi session record ID")?;
        if !header {
            ensure!(entry["type"] == "session", "Missing Pi session header");
            header = true;
        } else {
            // Pi walks parentId from the leaf. Reject broken chains and cycles
            // instead of silently giving the model a partial conversation.
            ensure!(
                entry["type"].is_string()
                    && entry["type"] != "session"
                    && (entry["parentId"].is_null()
                        || entry["parentId"]
                            .as_str()
                            .is_some_and(|parent| ids.contains(parent)))
                    && ids.insert(id.to_owned()),
                "Invalid Pi session entry chain"
            );
        }
        frozen.write_all(&line)?;
    }
    ensure!(
        reader.into_inner().limit() == 0,
        "Source Pi session was truncated while sampling"
    );
    ensure!(header, "Missing complete Pi session header");
    frozen.rewind()?;
    Ok(frozen)
}

pub fn sample(
    rt: &Runtime,
    session_file: &Path,
    cwd: &Path,
    model: &str,
    prompt: &str,
) -> Result<Value> {
    run(
        Some(&rt.settings),
        Some(&rt.stop),
        session_file,
        cwd,
        model,
        prompt,
    )
}

/// Plain chat can sample without a project configuration or a task store.
pub fn sample_with_settings(
    settings: Option<&Settings>,
    session_file: &Path,
    cwd: &Path,
    model: &str,
    prompt: &str,
) -> Result<Value> {
    run(settings, None, session_file, cwd, model, prompt)
}

fn run(
    settings: Option<&Settings>,
    stop: Option<&AtomicBool>,
    session_file: &Path,
    cwd: &Path,
    model: &str,
    prompt: &str,
) -> Result<Value> {
    ensure!(
        model
            .split_once('/')
            .is_some_and(|(provider, id)| !provider.trim().is_empty() && !id.trim().is_empty())
            && !model.starts_with('-')
            && !model.chars().any(char::is_control),
        "Pi sample requires the source provider/model ID"
    );
    ensure!(!prompt.trim().is_empty(), "Missing Pi sample prompt");
    let frozen = snapshot(session_file)?;
    let scratch = tempfile::Builder::new()
        .prefix("orbita-sample-")
        .tempdir()?;
    let extension = scratch.path().join("sample.js");
    let context = scratch.path().join("request.json");
    fs::write(&extension, include_str!("sample/extension.js"))?;
    fs::write(
        &context,
        serde_json::to_vec(&json!({
            "model": model, "session_file": frozen.path(), "prompt": prompt
        }))?,
    )?;
    // No RPC prompt or agent turn. Only our explicit startup extension runs.
    let mut cmd = pi::pi_command(settings, cwd, &context)?;
    cmd.args([
        "--mode",
        "rpc",
        "--no-session",
        "--no-approve",
        "--no-tools",
        "--no-extensions",
        "--no-mcp",
        "--no-context-files",
        "--no-skills",
        "--no-themes",
        "--no-prompt-templates",
        "--offline",
        "--model",
        model,
        "--extension",
    ])
    .arg(extension)
    .env("TMPDIR", scratch.path());
    let seconds = settings.map_or(60, |cfg| {
        [cfg.timeout, cfg.pi_idle_timeout, 60]
            .into_iter()
            .filter(|s| *s > 0)
            .min()
            .unwrap_or(60)
    });
    let output = process::run(
        &mut cmd,
        None,
        Duration::from_secs(seconds as u64),
        MAX_OUTPUT,
        stop,
    )
    .map_err(|err| anyhow::anyhow!("Pi sample failed: {err}"))?;
    ensure!(
        output.status.success(),
        "Pi sample exited with {}. Check Pi CLI and source model support.",
        output.status
    );
    let reply: Value =
        serde_json::from_slice(&output.stdout).context("Invalid Pi sample response")?;
    ensure!(
        reply["type"] != "extension_error" && reply["stopReason"] != "unsupported",
        "Pi sample requires the Pi session context and modelRegistry.streamSimple extension APIs"
    );
    ensure!(
        reply["type"] == "orbita_sample",
        "Unexpected Pi sample event"
    );
    ensure!(
        reply["model"] == model,
        "Pi sample did not use the source model"
    );
    ensure!(
        reply["stopReason"] == "stop",
        "Pi sample did not finish normally"
    );
    let text = reply["text"]
        .as_str()
        .context("Missing Pi sample text")?
        .trim();
    ensure!(
        reply["usage"].is_null() || reply["usage"].is_object(),
        "Invalid Pi sample usage"
    );
    Ok(json!({"text":text,"usage":reply["usage"]}))
}
