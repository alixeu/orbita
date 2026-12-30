use super::*;
use crate::test_support::{local_runtime, write_script};
use std::{os::unix::fs::symlink, path::PathBuf, sync::atomic::Ordering};

const TRANSCRIPT: &str = r#"{"type":"session","version":3,"id":"source"}
{"type":"message","id":"s","parentId":null,"message":{"role":"system","timestamp":1,"content":"instructions","toolsAdded":[{"name":"run"}],"toolsRemoved":[]}}
{"type":"message","id":"u","parentId":"s","message":{"role":"user","content":"goal"}}
{"type":"message","id":"a","parentId":"u","message":{"role":"assistant","provider":"fixture","model":"test","api":"openai-completions","usage":{"totalTokens":2},"content":[{"type":"toolCall","name":"update_plan","id":"call","arguments":{}}],"stopReason":"toolUse"}}
{"type":"message","id":"r","parentId":"a","message":{"role":"toolResult","toolCallId":"call","toolName":"update_plan","content":[{"type":"text","text":"plan v2"}],"isError":false}}
"#;
const ANSWER: &str = r#"{"type":"message","id":"b","parentId":"r","message":{"role":"assistant","provider":"fixture","model":"test","api":"openai-completions","usage":{"totalTokens":5},"stopReason":"stop","content":[{"type":"text","text":"new answer"}]}}
"#;

fn setup(dir: &Path) -> Result<(Runtime, PathBuf)> {
    let mut rt = local_runtime(dir, "[pi]\nmodel='fixture/test'\n")?;
    let executable = dir.join("fake-pi.mjs");
    write_script(&executable, include_str!("fake-pi.mjs"), 0o700)?;
    rt.settings.pi_bin = executable.to_string_lossy().into_owned();
    let source = dir.join("source.jsonl");
    fs::write(&source, TRANSCRIPT)?;
    Ok((rt, source))
}

#[test]
fn sample_keeps_the_event_boundary_and_never_starts_an_agent_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (rt, source) = setup(root)?;
    let frozen = snapshot(&source)?;
    let latest = format!("{TRANSCRIPT}{ANSWER}{{\"unfinished\":");
    fs::write(&source, &latest)?;
    let usage = json!({"input": 5,"output": 3,"cacheRead":4,"cost":{"total":0.42}});
    let reply = json!({
        "role":"assistant", "usage":usage, "stopReason":"stop",
        "content":[
            {"type":"thinking","thinking":"private"},
            {"type":"text","text":"  self"},
            {"type":"text","text":"-check  "}
        ]
    });
    fs::write(root.join("reply"), reply.to_string())?;
    assert_eq!(
        sample(&rt, frozen.path(), root, "fixture/test", "/literal @prompt")?,
        json!({"text":"self-check","usage":usage})
    );
    fs::write(
        root.join("reply"),
        r#"{"role":"assistant","content":[],"stopReason":"stop"}"#,
    )?;
    assert_eq!(
        sample_with_settings(Some(&rt.settings), &source, root, "fixture/test", "suggest")?,
        json!({"text":"","usage":null})
    );
    assert_eq!(fs::read_to_string(&source)?, latest);
    let calls = fs::read_to_string(root.join("calls"))?;
    let calls = calls
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(calls.len(), 2);
    for call in &calls {
        assert_eq!(call["model"], json!({"provider":"fixture","id":"test"}));
        assert_eq!(call["options"]["maxRetries"], 0);
        assert!(call["context"].get("tools").is_none());
        let messages = &call["context"]["messages"];
        assert_eq!(
            messages[0],
            json!({"role":"system","timestamp":1,"content":"instructions"})
        );
        assert_eq!(messages[3]["content"][0]["text"], "plan v2");
        for key in ["root", "snapshot"] {
            assert!(!Path::new(call[key].as_str().unwrap()).exists());
        }
    }
    let at_tool = &calls[0]["context"]["messages"];
    assert_eq!(at_tool.as_array().unwrap().len(), 5);
    assert_eq!(at_tool[4]["content"], "/literal @prompt");
    let at_answer = &calls[1]["context"]["messages"];
    assert_eq!(at_answer[4]["content"][0]["text"], "new answer");
    assert_eq!(at_answer[5]["content"], "suggest");
    Ok(())
}

/// cargo test --offline --lib pi_cli_uses_one_loopback_request -- --ignored
#[test]
#[ignore = "requires the Pi CLI on PATH and a loopback socket"]
fn pi_cli_uses_one_loopback_request() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (rt, source) = setup(root)?;
    let transcript = format!("{TRANSCRIPT}{ANSWER}");
    fs::write(&source, &transcript)?;
    write_script(
        Path::new(&rt.settings.pi_bin),
        include_str!("loopback-pi.mjs"),
        0o700,
    )?;
    let out = sample(&rt, &source, root, "fixture/test", "verify")?;
    assert_eq!(out["text"], "checked");
    assert_eq!(out["usage"]["totalTokens"], 3);
    assert_eq!(fs::read_to_string(source)?, transcript);
    Ok(())
}

#[test]
fn rejects_model_fallback_malformed_results_and_tool_requests() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (rt, source) = setup(root)?;
    for model in [
        "",
        "/test",
        "fixture/",
        "test",
        "fixture/other",
        "other/test",
    ] {
        assert!(sample(&rt, &source, root, model, "check").is_err());
    }
    assert!(!root.join("calls").exists());
    for (stop, content) in [
        ("length", json!([{"type":"text","text":"truncated"}])),
        ("error", json!([])),
        ("stop", json!([{"type":"toolCall","name":"delegate_task"}])),
        ("stop", json!([{"type":"text"}])),
    ] {
        fs::write(
            root.join("reply"),
            json!({"role":"assistant","stopReason":stop,"content":content}).to_string(),
        )?;
        assert!(sample(&rt, &source, root, "fixture/test", "check").is_err());
    }
    assert_eq!(fs::read_to_string(root.join("calls"))?.lines().count(), 4);
    Ok(())
}

#[test]
fn older_pi_and_unexpected_rpc_requests_fail_without_a_second_attempt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (rt, source) = setup(root)?;
    let run = || sample(&rt, &source, root, "fixture/astra", "check").unwrap_err();
    assert!(run().to_string().contains("streamSimple"));
    assert!(!root.join("calls").exists());

    let valid =
        r#"{"type":"orbita_sample","model":"fixture/astra","stopReason":"stop","text":"ok"}"#;
    for script in [
        "echo 'Unknown option --no-tools' >&2; exit 2",
        "echo 'Unknown model fixture/astra' >&2; exit 1",
        r#"echo '{"type":"extension_ui_request","method":"confirm"}'"#,
        r#"echo '{"type":"tool_execution_start","toolName":"bash"}'"#,
        &format!("echo '{valid}'; echo '{valid}'"),
        &format!(r#"echo '{{"type":"tool_execution_start","toolName":"bash"}}'; echo '{valid}'"#),
    ] {
        write_script(
            Path::new(&rt.settings.pi_bin),
            format!("#!/bin/sh\necho attempt >> launches\n{script}\n"),
            0o700,
        )?;
        run();
        assert_eq!(fs::read_to_string(root.join("launches"))?, "attempt\n");
        fs::remove_file(root.join("launches"))?;
    }
    assert_eq!(fs::read_to_string(source)?, TRANSCRIPT);
    Ok(())
}

#[test]
fn snapshots_reject_broken_chains_and_torn_headers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source");
    for invalid in [
        "",
        r#"{"type":"session","id":"x"}"#,
        "{}\n",
        &format!("{TRANSCRIPT}invalid\n"),
        &format!("{TRANSCRIPT}{ANSWER}{ANSWER}"),
        &format!("{TRANSCRIPT}{}", ANSWER.replace("\"r\"", "\"absent\"")),
    ] {
        fs::write(&path, invalid)?;
        assert!(snapshot(&path).is_err());
    }
    fs::write(&path, TRANSCRIPT)?;
    let link = dir.path().join("alias");
    symlink(&path, &link)?;
    assert!(snapshot(&link).is_err());
    Ok(())
}

#[test]
fn deadline_and_cancellation_remove_temporary_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (mut rt, source) = setup(root)?;
    rt.settings.timeout = 1;
    write_script(
        Path::new(&rt.settings.pi_bin),
        "#!/bin/sh\nprintf '%s' \"$ORBITA_CONTEXT\" > pending\nexec sleep 30\n",
        0o700,
    )?;
    let run = || sample(&rt, &source, root, "fixture/test", "check").unwrap_err();
    rt.stop.store(true, Ordering::Relaxed);
    assert!(format!("{:#}", run()).contains("interrupted"));
    assert!(!root.join("pending").exists());
    rt.stop.store(false, Ordering::Relaxed);
    assert!(format!("{:#}", run()).contains("deadline"));
    let pending = fs::read_to_string(root.join("pending"))?;
    assert!(!Path::new(&pending).parent().unwrap().exists());
    assert_eq!(fs::read_to_string(source)?, TRANSCRIPT);
    Ok(())
}
