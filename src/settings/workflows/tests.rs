use std::{fs, os::unix::fs::symlink};

use anyhow::Result;
use serde_json::{Value, json};

use crate::{settings::project_edit::ConfigEdit, test_support::local_runtime, workflow::config};

const PROJECT: &str = "[pi]\nbinary='must-not-start'\n";
const BOUND: &str = "[workflows]\nscout='flows/selected.json'\n";

fn workflow(name: &str) -> Value {
    json!({
        "name":name, "entry":"author", "roles":{
            "author":{"prompt":"Write", "hooks":{"after_agent":[{"handler":"agent:critic"}]}},
            "critic":{"prompt":"Review"}
        }
    })
}

#[test]
fn unbound_requests_do_not_discover_templates_or_start_tasks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(dir.path(), PROJECT)?;
    fs::create_dir(rt.root.join("workflows"))?;
    fs::write(
        rt.root.join("workflows/scout.json"),
        workflow("Unused").to_string(),
    )?;
    let local = rt.store.directory.join("telegram.toml");
    fs::write(&local, "invalid")?;
    for trigger in [
        "github_run",
        "github_plan",
        "telegram_task",
        "telegram_brainstorm",
        "scout",
        "workflows/scout.json",
    ] {
        assert!(rt.bound_workflow(trigger)?.is_none());
    }
    fs::remove_file(local)?;
    fs::write(
        rt.root.join("new.toml"),
        format!("{PROJECT}[workflows]\nscout='workflows/scout.json'\n"),
    )?;
    fs::rename(rt.root.join("new.toml"), rt.root.join(".loop.toml"))?;
    assert_eq!(
        rt.bound_workflow("scout")?.unwrap()["definition"]["name"],
        "Unused"
    );
    assert!(rt.store.read(|db| db.all(false))?.is_empty());
    Ok(())
}

#[test]
fn each_request_freezes_the_current_selection_without_changing_older_snapshots() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = local_runtime(
        dir.path(),
        &format!("{PROJECT}{BOUND}github_plan='unused.yaml'\n"),
    )?;
    let path = rt.root.join("flows/selected.json");
    let config = rt.root.join(".loop.toml");
    assert!(rt.bound_workflow("telegram_task")?.is_none());
    assert!(rt.bound_workflow("scout").is_err());
    fs::create_dir(rt.root.join("flows"))?;
    let mut unreviewed = workflow("Missing reviewer");
    unreviewed["roles"]["author"]
        .as_object_mut()
        .unwrap()
        .remove("hooks");
    fs::write(&path, unreviewed.to_string())?;
    assert!(rt.bound_workflow("scout").is_err());
    let mut definition = workflow("First");
    definition["roles"]["author"]["prompt"] = json!("./instructions.md");
    fs::write(&path, definition.to_string())?;
    fs::write(rt.root.join("flows/instructions.md"), "Write the report")?;
    let snapshot = rt.bound_workflow("scout")?.unwrap();
    assert_eq!(snapshot, rt.preflight_workflow(&path, false)?);
    assert!(!snapshot.to_string().contains("selected.json"));
    assert_eq!(
        snapshot["definition"]["roles"]["author"]["prompt"],
        "Write the report"
    );
    fs::write(&path, workflow("Revised").to_string())?;
    let revised = rt.bound_workflow("scout")?.unwrap();
    assert_eq!(revised["definition"]["name"], "Revised");
    assert_ne!(snapshot["digest"], revised["digest"]);
    fs::remove_dir_all(rt.root.join("flows"))?;
    fs::write(rt.root.join("next.json"), workflow("Next").to_string())?;
    fs::write(
        &config,
        format!("{PROJECT}[workflows]\nscout='next.json'\n"),
    )?;
    assert_eq!(
        rt.bound_workflow("scout")?.unwrap()["definition"]["name"],
        "Next"
    );
    fs::write(&config, PROJECT)?;
    assert!(rt.bound_workflow("scout")?.is_none());
    rt.guard()?;
    assert_eq!(config::definition(&snapshot)?["name"], "First");
    assert!(rt.store.read(|db| db.all(false))?.is_empty());
    Ok(())
}

#[test]
fn bound_sources_must_be_regular_files_beneath_the_project() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    fs::create_dir(&root)?;
    let rt = local_runtime(&root, &format!("{PROJECT}{BOUND}"))?;
    let external = dir.path().join("selected.json");
    fs::write(&external, workflow("Outside").to_string())?;
    let flows = root.join("flows");
    let selected = flows.join("selected.json");
    symlink(dir.path(), &flows)?;
    assert!(rt.bound_workflow("scout").is_err());
    fs::remove_file(&flows)?;
    fs::create_dir(&flows)?;
    symlink(&external, &selected)?;
    assert!(rt.bound_workflow("scout").is_err());
    fs::remove_file(&selected)?;
    fs::hard_link(&external, &selected)?;
    assert!(rt.bound_workflow("scout").is_err());
    fs::remove_file(&selected)?;
    fs::create_dir(&selected)?;
    assert!(rt.bound_workflow("scout").is_err());
    fs::remove_dir(&selected)?;
    fs::write(&selected, workflow("Safe").to_string())?;
    assert!(rt.bound_workflow("scout")?.is_some());
    let renamed = dir.path().join("renamed");
    fs::rename(&root, &renamed)?;
    symlink(&renamed, &root)?;
    assert!(rt.bound_workflow("scout").is_err());
    Ok(())
}

#[test]
fn bound_roles_and_samples_cannot_import_private_or_external_prompts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    let flows = root.join("flows");
    fs::create_dir_all(&flows)?;
    let rt = local_runtime(&root, &format!("{PROJECT}{BOUND}"))?;
    let external = dir.path().join("outside.md");
    fs::write(&external, "Outside")?;
    fs::write(flows.join(".env.local"), "Private")?;
    fs::write(flows.join("ok.md"), "Safe")?;
    symlink(&external, flows.join("link.md"))?;
    for prompt in ["../../outside.md", "./link.md", "./.env.local", "./ok.md"] {
        for sample in [false, true] {
            let mut definition = workflow("Custom");
            if sample {
                definition["hooks"] =
                    json!({"after_workflow":[{"handler":"sample", "prompt":prompt}]});
            } else {
                definition["roles"]["critic"]["prompt"] = json!(prompt);
            }
            fs::write(flows.join("selected.json"), definition.to_string())?;
            assert_eq!(
                rt.bound_workflow("scout").is_ok(),
                prompt == "./ok.md",
                "{sample} {prompt}"
            );
        }
    }
    Ok(())
}

#[test]
fn remote_config_edits_preserve_local_workflow_selection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let config = root.join(".loop.toml");
    fs::write(&config, format!("{PROJECT}{BOUND}"))?;
    assert!(ConfigEdit::preview(root, root, "workflows scout other.json").is_err());
    let (edit, _) = ConfigEdit::preview(root, root, "run poll_interval 10")?;
    edit.save(root, root)?;
    assert!(fs::read_to_string(&config)?.contains(BOUND));
    let (stale, _) = ConfigEdit::preview(root, root, "model default fixture/offline")?;
    fs::write(&config, PROJECT)?;
    assert!(stale.save(root, root).is_err());
    assert_eq!(fs::read_to_string(config)?, PROJECT);
    Ok(())
}
