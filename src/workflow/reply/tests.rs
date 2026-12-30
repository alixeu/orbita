use crate::Runtime;
use anyhow::Result;
use serde_json::json;
use std::fs;

const SOURCE: &str =
    "name: Answer\noutcome: reply\nentry: writer\nroles:\n  writer:\n    prompt: ReplyMarker\n";

fn fixture() -> Result<(tempfile::TempDir, Runtime)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    crate::test_support::init_repo(&root)?;
    fs::write(
        root.join(".loop.toml"),
        "[pi]\nmodel='fixture/parent'\n[project]\nallowed_paths=['a']\n[checks.unit]\nargv=['/usr/bin/false']\n",
    )?;
    fs::write(root.join("answer.yaml"), SOURCE)?;
    crate::workspace::git_text(&root, &["add", "answer.yaml"])?;
    crate::workspace::git_text(&root, &["commit", "-qm", "fixture"])?;
    Ok((dir, Runtime::for_test(&root)?))
}

#[test]
#[ignore = "requires tests/offline pinned Pi and loopback"]
fn pinned_reply() -> Result<()> {
    if std::env::var_os("ORBITA_REPLY_FIXTURE").is_none() {
        let status = std::process::Command::new("python3")
            .arg("-B")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/workflow/reply/fixture.py"
            ))
            .arg(std::env::current_exe()?)
            .status()?;
        assert!(status.success());
        return Ok(());
    }
    let (_dir, rt) = fixture()?;
    fs::write(rt.root.join("AGENTS.md"), "ProjectSecret")?;
    let task = rt.start_workflow_request(
        &rt.root.join("answer.yaml"),
        "QuestionMarker",
        false,
        "test-request",
    )?;
    assert!(rt.tick()?);
    let reopened = Runtime::for_test(&rt.root)?;
    let saved = reopened.store.get(&task.id)?;
    assert_eq!(saved.phase, "done", "{:?}", saved.data);
    let answer = &saved.data["workflow_reply"];
    assert_eq!(answer["text"], "AnswerMarker");
    assert_eq!(answer["model"], "fixture/parent");
    assert_eq!(answer["usage"]["input"], 8);
    assert_eq!(answer["usage"]["output"], 3);
    assert_eq!(answer["usage"]["totalTokens"], 11);
    assert_eq!(answer["thinking"], "off");
    assert_eq!(
        reopened
            .store
            .read(|db| db.agent_usage(Some(&saved.id)))?
            .totals
            .reported_messages,
        1
    );
    let sessions = reopened.store.pi_sessions(&task.id)?;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["data"]["session_id"], answer["session_id"]);
    assert!(sessions[0]["data"]["session_file"].is_string());
    assert_eq!(
        reopened.store.task_events(&saved, "workflow_reply", 10)?[0]["data"],
        *answer
    );
    assert!(!crate::github_editor::eligible_root(&saved));
    assert!(saved.local_archive().is_none());
    assert_eq!(
        crate::workflow::results::read(&reopened, &saved.id)?["versions"],
        json!([])
    );
    assert!(
        !reopened
            .store
            .read(|db| crate::workflow::continuation::available(&reopened, db, &saved))?
    );
    assert!(
        reopened
            .store
            .read(|db| db.require_delivery(&saved, None))
            .is_err()
    );
    assert!(saved.data["approval"].is_null());
    Ok(())
}

#[test]
fn explicit_model_must_match_pi() {
    assert!(super::verify_model(Some("fixture/parent"), "fixture/parent").is_ok());
    assert!(super::verify_model(Some("fixture/parent"), "other/parent").is_err());
    assert!(super::verify_model(Some("fixture/parent"), "fixture/fallback").is_err());
}

#[test]
fn stale_and_nonlocal_replies_are_rejected() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let original = rt.start_workflow_request(
        &rt.root.join("answer.yaml"),
        "QuestionMarker",
        false,
        "stale-request",
    )?;
    let run = rt.store.write(|db| db.start(&original))?;
    rt.store
        .read(|db| super::current(&rt, db, &original, &run))?;
    let mut changed = original.clone();
    changed.source = "telegram".into();
    assert!(super::check_task(&changed).is_err());
    for key in [
        "require_publication",
        "publication_destination",
        "workflow_reply",
        "approval",
        "workflow_source",
    ] {
        let mut changed = original.clone();
        changed.data[key] = json!(true);
        assert!(super::check_task(&changed).is_err(), "{key}");
    }
    let mut changed = original.clone();
    changed.data["agent_workflow"]["definition"]["roles"]["writer"]["prompt"] = json!("forged");
    assert!(super::check_task(&changed).is_err());
    rt.stop_workflow(&original.id, original.revision)?;
    assert!(
        rt.store
            .read(|db| super::current(&rt, db, &original, &run))
            .is_err()
    );
    let saved = Runtime::for_test(&rt.root)?.store.get(&original.id)?;
    assert_eq!(saved.phase, "cancelled");
    assert!(saved.data["workflow_reply"].is_null());
    assert!(rt.store.pi_sessions(&original.id)?.is_empty());
    Ok(())
}

#[test]
fn explicit_reply_only() -> Result<()> {
    let (_dir, rt) = fixture()?;
    let path = rt.root.join("answer.yaml");
    rt.preflight_workflow(&path, false)?;
    assert!(rt.preflight_workflow(&path, true).is_err());
    fs::write(&path, format!("{SOURCE}    tools: {{}}\n"))?;
    rt.preflight_workflow(&path, false)?;
    for invalid in [
        format!("{SOURCE}    tools: {{read: 'Check the source.'}}\n"),
        SOURCE.replace("outcome: reply\n", ""),
        SOURCE.replace("reply", "null"),
        SOURCE.replace("reply", "unknown"),
        format!("{SOURCE}    delegates: [writer]\n"),
        format!("{SOURCE}  other:\n    prompt: second\n"),
        format!("{SOURCE}    hooks:\n      after_agent:\n        - handler: run_checks\n"),
    ] {
        fs::write(&path, &invalid)?;
        assert!(rt.preflight_workflow(&path, false).is_err(), "{invalid}");
    }
    Ok(())
}
