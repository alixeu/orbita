//! A durable intent records the exact commit before the first file mutation.
//! Only the final branch/ownership-ref compare-and-swap makes it reachable.
use super::manifest::{self, current, matches, safe, sha};
use crate::{
    Runtime,
    store::{Task, private_directory},
    string,
    workspace::{git_bytes, git_text},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, io::Write, os::unix::fs::PermissionsExt, path::Path};

fn record(path: &Path, value: &Value) -> Result<()> {
    let dir = path.parent().context("Missing journal directory.")?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

// Keep displaced inodes under the private journal, outside the project tree.
// This also preserves late writes from a descriptor opened before the move.
pub(crate) fn take_prior(
    root: &Path,
    path: &str,
    backup: &Path,
    expected: &Value,
    before_move: impl FnOnce(),
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let dest = safe(root, path)?;
    let initial = dest.symlink_metadata()?;
    ensure!(
        initial.is_file() && matches(&current(root, path)?, expected),
        "Unexpected bytes at {path}."
    );
    before_move();
    super::super::publish_directory(&dest, backup)?;
    let verified = (|| -> Result<()> {
        let actual = backup.symlink_metadata()?;
        ensure!(
            actual.is_file()
                && actual.dev() == initial.dev()
                && actual.ino() == initial.ino()
                && sha(&fs::read(backup)?) == expected["sha256"]
                && (actual.mode() & 0o111 != 0) == (expected["mode"] == "100755"),
            "Concurrent save at {path}."
        );
        fs::File::open(backup.parent().unwrap())?.sync_all()?;
        fs::File::open(dest.parent().unwrap())?.sync_all()?;
        Ok(())
    })();
    if let Err(error) = verified {
        super::super::publish_directory(backup, &dest).with_context(|| {
            format!(
                "Concurrent edit preserved at {}. Destination also changed: {path}.",
                backup.display()
            )
        })?;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn concurrent_save_at_rename_never_discards_the_prior_inode() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = "draft.md";
    let dest = root.join(path);
    let backup = root.join("backup");
    for edit in ["manual save", "baseline"] {
        fs::write(&dest, "baseline")?;
        let expected = current(root, path)?;
        let save = root.join("editor-temp");
        fs::write(&save, edit)?;
        let error = take_prior(root, path, &backup, &expected, || {
            fs::rename(&save, &dest).unwrap()
        })
        .unwrap_err();
        assert!(error.to_string().contains("Concurrent save"));
        assert_eq!(fs::read_to_string(&dest)?, edit);
        assert!(!backup.exists());
    }
    // An in-place write through an already opened descriptor survives a completed move.
    let mut writer = fs::OpenOptions::new().write(true).open(&dest)?;
    take_prior(root, path, &backup, &current(root, path)?, || {})?;
    writer.write_all(b"late user edit")?;
    assert_eq!(fs::read_to_string(backup)?, "late user edit");
    Ok(())
}

fn replace(root: &Path, prior: &Path, path: &str, before: &Value, after: &Value) -> Result<()> {
    let actual = current(root, path)?;
    if matches(&actual, after) {
        return Ok(());
    }
    ensure!(
        matches(&actual, before),
        "Foreign content preserved at {path}."
    );
    let dest = safe(root, path)?;
    let parent = dest.parent().context("Missing destination parent.")?;
    let mut replacement = None;
    if !after.is_null() {
        let bytes = git_bytes(root, &["cat-file", "blob", string(after, "blob")?])?;
        ensure!(
            sha(&bytes) == after["sha256"],
            "Blob integrity failure at {path}."
        );
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&bytes)?;
        file.as_file().set_permissions(fs::Permissions::from_mode(
            if after["mode"] == "100755" {
                0o755
            } else {
                0o644
            },
        ))?;
        file.as_file().sync_all()?;
        replacement = Some(file);
    }
    if !before.is_null() {
        let backup = prior.join(sha(path.as_bytes()));
        if backup.try_exists()? {
            super::super::publish_directory(&backup, &prior.join(crate::id()))?;
        }
        take_prior(root, path, &backup, before, || {})?;
    }
    if let Some(file) = replacement {
        file.persist_noclobber(&dest).with_context(|| {
            format!(
                "Concurrent edit at {path}. Earlier versions preserved in {}.",
                prior.display()
            )
        })?;
    }
    fs::File::open(parent)?.sync_all()?;
    ensure!(
        matches(&current(root, path)?, after),
        "File verification failed at {path}."
    );
    Ok(())
}

fn install(root: &Path, prior: &Path, preview: &Value, archive: bool) -> Result<()> {
    for row in
        crate::array_items(&preview["paths"]).filter(|row| (row["action"] == "archive") == archive)
    {
        replace(
            root,
            prior,
            string(row, "path")?,
            &row["before"],
            &row["after"],
        )?;
    }
    Ok(())
}

fn rollback(root: &Path, prior: &Path, preview: &Value, journal: &Value) -> Result<()> {
    // Restore sources before removing copies. Refuse to discard any foreign edit.
    let mut blocked = Vec::new();
    for archive in [false, true] {
        for row in crate::array_items(&preview["paths"])
            .filter(|row| (row["action"] == "archive") == archive)
        {
            let path = string(row, "path")?;
            if journal["preexisting"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(|p| p == path))
            {
                continue;
            }
            let actual = current(root, path)?;
            let expected = if actual.is_null()
                && !row["before"].is_null()
                && !row["after"].is_null()
                && prior.join(sha(path.as_bytes())).exists()
            {
                &Value::Null
            } else {
                &row["after"]
            };
            if let Err(err) = replace(root, prior, path, expected, &row["before"]) {
                blocked.push(format!("{path}: {err:#}"));
            }
        }
        if !blocked.is_empty() {
            break;
        }
    }
    let idx = git_text(root, &["write-tree"])?;
    if idx == preview["tree"] {
        git_bytes(root, &["read-tree", string(preview, "base_tree")?])?;
    }
    ensure!(
        blocked.is_empty(),
        "Recovery paused to preserve foreign edits: {blocked:?}"
    );
    Ok(())
}

fn verify_commit(root: &Path, preview: &Value, commit: &str) -> Result<()> {
    ensure!(
        crate::settings::valid_sha(commit)
            && git_text(root, &["show", "-s", "--format=%T %P", commit])?
                == format!(
                    "{} {}",
                    string(preview, "tree")?,
                    string(preview, "baseline")?
                ),
        "The task commit differs from the approved preview."
    );
    Ok(())
}

pub(super) fn execute(rt: &Runtime, task: &Task, root: &Path, preview: &Value) -> Result<String> {
    let base = string(preview, "baseline")?;
    let tree = string(preview, "tree")?;
    let digest = string(preview, "digest")?;
    let dir = rt.store.directory.join("deliverable").join(&task.id);
    private_directory(&dir)?;
    let prior = dir.join(format!("{digest}-prior"));
    private_directory(&prior)?;
    let log = dir.join(format!("{}-{digest}.json", super::version(task)?));
    let head = git_text(root, &["rev-parse", "HEAD"])?;
    let mut journal = if log.try_exists()? {
        ensure!(log.symlink_metadata()?.is_file(), "Unsafe apply journal.");
        let saved: Value = serde_json::from_slice(&fs::read(&log)?)?;
        ensure!(
            saved["digest"] == digest && saved["baseline"] == base && saved["tree"] == tree,
            "Recovery journal mismatch."
        );
        saved
    } else {
        manifest::check_scene(root, preview, false, false)?;
        let mut preexisting = Vec::new();
        for row in crate::array_items(&preview["paths"]) {
            let path = string(row, "path")?;
            if matches(&current(root, path)?, &row["after"]) {
                preexisting.push(path)
            }
        }
        let msg = format!(
            "Apply reviewed documents\n\norbita-Task: {}\norbita-Preview: {digest}",
            task.id
        );
        let commit = git_text(root, &["commit-tree", tree, "-p", base, "-m", &msg])?;
        let start = json!({"digest":digest,"baseline":base,"tree":tree,"commit":commit,"stage":"prepared","preexisting":preexisting});
        record(&log, &start)?;
        start
    };
    let commit = string(&journal, "commit")?.to_owned();
    verify_commit(root, preview, &commit)?;
    ensure!(
        head == base || head == commit,
        "Task branch advanced after preview."
    );
    if head == base {
        // Resume only a journaled rename interrupted before no-clobber install.
        for row in crate::array_items(&preview["paths"]) {
            let path = string(row, "path")?;
            let backup = prior.join(sha(path.as_bytes()));
            if !row["before"].is_null()
                && !row["after"].is_null()
                && backup.try_exists()?
                && current(root, path)?.is_null()
            {
                super::super::publish_directory(&backup, &safe(root, path)?)?;
            }
        }
        manifest::check_scene(root, preview, true, false)?;
        let result = (|| -> Result<()> {
            install(root, &prior, preview, true)?;
            journal["stage"] = json!("archives_verified");
            record(&log, &journal)?;
            install(root, &prior, preview, false)?;
            manifest::check_scene(root, preview, true, true)?;
            git_bytes(root, &["read-tree", tree])?;
            ensure!(
                git_text(root, &["write-tree"])? == tree,
                "Index verification failed."
            );
            manifest::check_scene(root, preview, true, true)?;
            rt.ensure_running()?;
            rt.advance_workspace(task, root, base, &commit)?;
            Ok(())
        })();
        if let Err(error) = result {
            if git_text(root, &["rev-parse", "HEAD"])? == base {
                rollback(root, &prior, preview, &journal)
                    .with_context(|| format!("Apply failed: {error:#}"))?;
                journal["stage"] = json!("rolled_back");
                record(&log, &journal)?;
            }
            return Err(error);
        }
    }
    ensure!(
        git_text(root, &["rev-parse", "HEAD"])? == commit
            && git_text(root, &["write-tree"])? == tree,
        "Unexpected task tip after apply."
    );
    manifest::check_scene(root, preview, true, true)?;
    journal["stage"] = json!("committed");
    record(&log, &journal)?;
    if preview["intent"]["kind"] == "staged_apply" {
        let staging = manifest::staging_prefix(preview)?;
        for row in crate::array_items(&preview["paths"])
            .filter(|r| matches!(r["action"].as_str(), Some("replace" | "add" | "retain")))
        {
            let path = format!("{staging}{}", string(row, "path")?);
            let actual = current(root, &path)?;
            if actual["sha256"] == row["sha256"] {
                replace(root, &prior, &path, &actual, &Value::Null)?;
            }
        }
    }
    Ok(commit)
}
