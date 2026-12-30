//! Only the Pi RPC peer is simulated. Authoring starts outside any Git project.
mod support;

use std::{fs, path::Path, process::Command};

use anyhow::{Result, ensure};
use orbita::{
    Runtime, string,
    workflow::{chat, config, hooks, template},
};
use serde_json::{Value, json};

#[test]
fn author_revise_preview_then_explicitly_save_and_enqueue() -> Result<()> {
    support::isolated("scratch", "/usr/bin:/bin", |home| {
        fs::write(
            home.join("pi"),
            include_str!("fixtures/template-authoring/pi.py"),
        )?;
        let snapshot = author(&home.join("scratch"), home)?;
        save_and_enqueue(&home.join("project"), &snapshot)
    })
}

fn author(scratch: &Path, home: &Path) -> Result<Value> {
    let assert_draft_only = || -> Result<()> {
        assert_eq!(fs::read_dir(scratch)?.count(), 0);
        assert!(!home.join(".loopllm/projects").exists());
        Ok(())
    };
    assert_draft_only()?;
    let request = template::prompt(
        "创建潮汐观察日志，由 observer 整理，cartographer 独立核验。",
        None,
    )?;
    let first = chat::turn(
        scratch,
        None,
        Some("fixture/offline"),
        Some(&request),
        None,
        false,
    )?;
    assert_eq!(first["tasks"], json!([]));
    let draft = template::parse(string(&first, "text")?)?;
    let preview = |definition: &Value| {
        hooks::preview(definition, "observer", "after_agent", None, "candidate")
    };
    let original = config::definition(&draft)?;
    assert_eq!(
        preview(original)?["steps"][0]["handler"],
        "agent:cartographer"
    );
    assert_draft_only()?;

    let thread = string(&first, "thread_id")?;
    let feedback = template::prompt(
        "把审核人换成 tide_auditor，独立核验潮位和时间。",
        Some(original),
    )?;
    let second = chat::turn(scratch, Some(thread), None, Some(&feedback), None, false)?;
    assert_eq!(second["thread_id"], thread);
    assert_ne!(second["run_id"], first["run_id"]);
    assert_eq!(second["tasks"], json!([]));
    let revised = template::parse(string(&second, "text")?)?;
    assert_ne!(draft["digest"], revised["digest"]);
    let definition = config::definition(&revised)?;
    assert_eq!(definition["name"], "潮汐观察日志");
    assert_eq!(definition["entry"], "observer");
    assert!(definition["roles"].get("cartographer").is_none());
    assert_eq!(
        definition["roles"]["tide_auditor"]["prompt"],
        "独立核验潮位和时间。"
    );
    let plan = preview(definition)?;
    assert_eq!(plan["steps"][0]["handler"], "agent:tide_auditor");
    assert_eq!(plan["steps"][0]["matched"], true);
    assert_eq!(plan["steps"][0]["wait"], true);

    // A real readable file outside the draft directory prevents a missing-file
    // error from masquerading as rejection of a model-supplied reference.
    fs::write(home.join("private.md"), "private observation")?;
    let mut unsafe_role = definition.clone();
    unsafe_role["roles"]["observer"]["prompt"] = json!("../private.md");
    let mut unsafe_hook = definition.clone();
    unsafe_hook["hooks"]["after_workflow"] =
        json!([{"handler":"sample", "prompt":"../private.md"}]);
    for (reply, field) in [
        (unsafe_role, "roles.observer.prompt"),
        (unsafe_hook, "hooks.after_workflow[0].prompt"),
    ] {
        let error = template::parse(&reply.to_string()).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains(field) && message.contains("inline"),
            "{message}"
        );
        assert!(!message.contains("private observation"));
    }
    assert_draft_only()?;
    Ok(revised)
}

fn save_and_enqueue(project: &Path, approved: &Value) -> Result<()> {
    fs::create_dir(project)?;
    let init = Command::new("git")
        .current_dir(project)
        .args(["init", "-q", "--template="])
        .output()?;
    ensure!(init.status.success(), "{init:?}");
    fs::write(
        project.join(".loop.toml"),
        "[pi]\nbinary='/usr/bin/false'\n[checks.local]\nargv=['/usr/bin/true']\n",
    )?;
    let rt = Runtime::open(project)?;
    let path = project.join("tides.json");
    fs::write(&path, serde_json::to_vec(config::definition(approved)?)?)?;
    assert_eq!(&rt.preflight_workflow(&path, false)?, approved);
    assert!(rt.store.read(|db| db.all(false))?.is_empty());

    let task = rt.start_workflow(&path, "整理本周观测记录", false)?;
    let saved = Runtime::open(project)?.store.get(&task.id)?;
    assert_eq!(&saved.data["agent_workflow"], approved);
    assert_eq!(saved.data["agent_workflow_digest"], approved["digest"]);
    assert_eq!(saved.workflow_definition()?, config::definition(approved)?);
    assert_eq!(rt.store.read(|db| db.all(false))?, [saved]);
    Ok(())
}
