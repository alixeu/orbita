use std::{env, fs, path::Path, process::Command};

use anyhow::{Context, Result, ensure};
use orbita::{Runtime, export, workspace::git_text};
use serde_json::Value;

#[test]
fn archive_preserves_markdown_and_separates_the_anonymous_summary() -> Result<()> {
    // Isolate Runtime's state directory from the caller and other tests.
    let Some(home) = env::var_os("PI_ARCHIVE_TEST_HOME") else {
        let home = tempfile::tempdir()?;
        let thread = std::thread::current();
        let output = Command::new(env::current_exe()?)
            .args([
                "--exact",
                thread.name().context("test name")?,
                "--nocapture",
            ])
            .env_clear()
            .env("PI_ARCHIVE_TEST_HOME", home.path())
            .env("HOME", home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("PATH", "/usr/bin:/bin")
            .current_dir(home.path())
            .output()?;
        ensure!(
            output.status.success() && home.path().join("repo/.git").is_dir(),
            "{output:?}"
        );
        return Ok(());
    };
    let home = Path::new(&home);
    ensure!(
        env::home_dir().as_deref() == Some(home) && env::current_dir()? == home.canonicalize()?
    );
    let repo = home.join("repo");
    fs::create_dir(&repo)?;
    git_text(&repo, &["init", "-q", "--template="])?;
    fs::write(
        repo.join(".loop.toml"),
        "[project]\nallowed_paths=['src/**']\n[checks.local]\nargv=['/usr/bin/true']\n[pi]\nbinary='/usr/bin/false'\n",
    )?;
    let runtime = Runtime::open(&repo)?;
    let workflow =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflows/development.yaml");
    let objective = "Verify boundaries\n\n```rust\na < b && c > d\n```";
    let task = runtime.start_workflow(&workflow, objective, false)?;
    let report = export::export_markdown(&runtime.store, &task.id, &repo, None)?;
    assert_eq!(report.extension().unwrap(), "md");
    let text = fs::read_to_string(report)?;
    assert!(text.starts_with("# Verify boundaries"));
    assert!(text.contains(&format!("````text\n{objective}\n````")));
    let (_, block) = text
        .split_once("### 任务记录\n\n```json\n")
        .context("task record")?;
    let (record, _) = block
        .split_once("\n```\n")
        .context("closing record fence")?;
    assert_eq!(serde_json::from_str::<Value>(record)?["id"], task.id);
    assert!(text.contains("### 事件时间线\n\n```jsonl\n"));
    let summary = fs::read_to_string(export::summary_markdown(
        &runtime.store,
        &task.id,
        &repo,
        None,
    )?)?;
    assert!(summary.starts_with("# 任务执行摘要"));
    assert!(!summary.contains(&task.id) && !summary.contains("Verify boundaries"));
    Ok(())
}
