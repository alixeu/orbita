//! Nonblocking, bounded NDJSON exchange. Keep draining stderr even if stdin
//! stalls, and leave the process group under its RAII guard on every exit.
use std::io::Write;
use std::process::Child;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::{LIMIT, turn::Turn};
use crate::process::{self, Deadline};

pub(super) fn enqueue(buffer: &mut Vec<u8>, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *buffer, value)?;
    buffer.push(b'\n');
    ensure!(buffer.len() <= LIMIT, "Excessive pending Pi RPC input.");
    Ok(())
}

fn progress(frame: &Value) -> bool {
    match frame["type"].as_str() {
        Some("message_update") => {
            crate::nonempty_text(&frame["assistantMessageEvent"]["delta"]).is_some()
        }
        Some("tool_execution_update") => {
            let result = &frame["partialResult"];
            result["content"].as_array().is_some_and(|a| !a.is_empty())
                || result["details"].as_object().is_some_and(|d| !d.is_empty())
        }
        Some(
            "response"
            | "message_end"
            | "tool_execution_start"
            | "tool_execution_end"
            | "compaction_end"
            | "agent_settled",
        ) => true,
        _ => false,
    }
}

pub(super) fn exchange(
    child: &mut Child,
    turn: &mut Turn<'_>,
    prompt: &str,
    deadline: &Deadline<'_>,
    idle: Duration,
    chat: bool,
) -> Result<Value> {
    let mut diagnostics = Vec::new();
    let registration = process::monitor::register(child);
    let result = pump(child, turn, prompt, deadline, idle, chat, &mut diagnostics);
    drop(registration);
    let result = result.and_then(|reply| {
        if reply["waiting"] != true {
            // Pi normally exits after stdin EOF. Detect an immediate crash
            // after the last record, without waiting forever on a stuck peer.
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(500) {
                deadline.check_stop()?;
                if let Some(status) = child.try_wait()? {
                    ensure!(
                        status.success(),
                        "Pi exited abnormally after settlement: {status}"
                    );
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        deadline.check_stop()?;
        Ok(reply)
    });
    result.map_err(|err| {
        let detail = process::text(&diagnostics);
        if detail.is_empty() {
            err
        } else {
            let message = format!("{err} ({})", crate::tail(&detail, 700));
            err.context(message)
        }
    })
}

fn pump(
    child: &mut Child,
    turn: &mut Turn<'_>,
    prompt: &str,
    deadline: &Deadline<'_>,
    idle: Duration,
    chat: bool,
    diagnostics: &mut Vec<u8>,
) -> Result<Value> {
    let mut stdin = child.stdin.take().context("Missing Pi stdin.")?;
    process::nonblocking(&stdin)?;
    process::nonblocking(child.stdout.as_ref().context("Missing Pi stdout.")?)?;
    process::nonblocking(child.stderr.as_ref().context("Missing Pi stderr.")?)?;
    let mut stdout = process::Capture::new(usize::MAX, "Pi chat");
    let mut stderr = process::Capture::new(LIMIT, "Pi chat");
    let mut output = Vec::new();
    for id in ["get_state", "get_commands"] {
        enqueue(&mut output, &json!({"type":id, "id":id}))?;
    }
    let mut writing_prompt = false;
    let mut partial = Vec::new();
    let mut last = Instant::now();
    let mut settled = None;
    loop {
        // Some RPC peers exit at settlement. Context is optional and cannot
        // hold a completed reply for the normal model idle timeout. exchange
        // still checks for an abnormal exit after we close stdin.
        if let Some(reply) = settled
            .take_if(|_| child.stdout.is_none() || last.elapsed() >= Duration::from_millis(500))
        {
            return Ok(reply);
        }
        ensure!(
            child.stdout.is_some(),
            "Pi exited without settling the prompt."
        );
        let remaining = idle.saturating_sub(last.elapsed());
        ensure!(!remaining.is_zero(), "Pi chat exceeded its idle timeout.");
        if turn.ready() && !turn.sent && output.is_empty() {
            enqueue(
                &mut output,
                &json!({"id":"prompt", "type":"prompt", "message":prompt}),
            )?;
            writing_prompt = true;
        }
        let mut fds = [
            process::poll_fd(child.stderr.as_ref(), libc::POLLIN),
            process::poll_fd(child.stdout.as_ref(), libc::POLLIN),
            process::poll_fd((!output.is_empty()).then_some(&stdin), libc::POLLOUT),
        ];
        process::poll(
            &mut fds,
            remaining
                .min(deadline.remaining()?)
                .min(Duration::from_millis(100)),
        )?;
        diagnostics.extend_from_slice(stderr.read(&mut child.stderr, fds[0])?);
        diagnostics.drain(..diagnostics.len().saturating_sub(8000));
        for chunk in stdout
            .read(&mut child.stdout, fds[1])?
            .split_inclusive(|b| *b == b'\n')
        {
            ensure!(
                partial.len() + chunk.len() <= LIMIT,
                "Oversized Pi RPC record."
            );
            partial.extend_from_slice(chunk);
            if !chunk.ends_with(b"\n") {
                continue;
            }
            if partial.iter().all(u8::is_ascii_whitespace) {
                partial.clear();
                continue;
            }
            let frame: Value =
                serde_json::from_slice(&partial).context("Invalid Pi RPC record.")?;
            partial.clear();
            deadline.remaining()?;
            if let Some(mut reply) = settled.take() {
                if frame["type"] == "response" {
                    ensure!(output.is_empty(), "Unsolicited Pi session stats.");
                    turn.apply_context(&mut reply, &frame)?;
                    return Ok(reply);
                }
                settled = Some(reply);
                continue;
            }
            if let Some(reply) = turn.record(&frame, &mut output)? {
                if !chat || reply["waiting"] == true {
                    return Ok(reply);
                }
                enqueue(
                    &mut output,
                    &json!({"id":"get_session_stats","type":"get_session_stats"}),
                )?;
                settled = Some(reply);
            }
            if progress(&frame) {
                last = Instant::now();
                process::monitor::progress();
            }
        }
        if fds[2].revents != 0 {
            match stdin.write(&output[..output.len().min(process::PIPE_CHUNK)]) {
                Ok(0) => bail!("Pi closed RPC stdin."),
                Ok(n) => {
                    output.drain(..n);
                    last = Instant::now();
                    if writing_prompt && output.is_empty() {
                        turn.sent = true;
                        writing_prompt = false;
                    }
                }
                Err(err) if process::retry_io(&err) => (),
                Err(err) => {
                    if err.kind() == std::io::ErrorKind::BrokenPipe
                        && let Some(reply) = settled
                    {
                        return Ok(reply);
                    }
                    return Err(err).context("Writing to Pi RPC stdin");
                }
            }
        }
    }
}
