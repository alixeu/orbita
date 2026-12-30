//! Restore a vanished directory without pruning, unlocking or replacing its Git registration.
use super::*;
use crate::orchestration::{records, workflow};
use std::io::Write;

fn restore_registered(
    rt: &Runtime,
    r: &WorkspaceRecord,
    path: &Path,
    entry: &RegisteredWorktree,
) -> Result<()> {
    let common = repository_common(&rt.root)?;
    let branch = format!("refs/heads/{}", r.branch);
    ensure!(
        entry.branch.as_ref() == Some(&branch)
            && entry.head.as_ref() == Some(&r.head)
            && entry.locked_reason.as_ref() == Some(&marker_for(&r.root_task_id))
            && !entry.prunable,
        "The missing directory has an unexpected registration. Retaining its Git metadata."
    );
    let mut links = Vec::new();
    for admin in fs::read_dir(common.join("worktrees"))? {
        let admin = admin?;
        if !admin.file_type()?.is_dir() {
            continue;
        }
        let dir = admin.path();
        let file = dir.join("gitdir");
        if file.symlink_metadata().is_ok_and(|m| m.is_file())
            && Path::new(fs::read_to_string(&file)?.trim_end()) == path.join(".git")
        {
            links.push(dir);
        }
    }
    ensure!(
        links.len() == 1,
        "Cannot identify the original worktree registration."
    );
    let admin = &links[0];
    for name in ["HEAD", "index", "commondir", "locked"] {
        ensure!(
            admin.join(name).symlink_metadata()?.is_file(),
            "Invalid worktree metadata: {name}"
        );
    }
    ensure!(
        admin
            .join(fs::read_to_string(admin.join("commondir"))?.trim())
            .canonicalize()?
            == common,
        "Worktree no longer points to the original repository."
    );
    let git_dir = admin.to_str().context("Unsupported metadata path.")?;
    // checkout-index requires a live --work-tree directory even with --prefix.
    let parent = path.parent().context("Missing worktree group.")?;
    private_directory(parent)?;
    let tmp = tempfile::Builder::new()
        .prefix("restore-")
        .tempdir_in(parent)?;
    let work = tmp.path().to_str().context("Unsupported workspace path.")?;
    let read = |args: &[&str]| -> Result<Vec<u8>> {
        let mut command = git_command(&rt.root, &["--git-dir", git_dir, "--work-tree", work]);
        Ok(checked(
            run_git(command.args(args), None)?,
            "inspect missing workspace",
        )?
        .stdout)
    };
    ensure!(
        read(&["ls-files", "-v", "-z"])?
            .split(|b| *b == 0)
            .all(|row| row.is_empty() || row.starts_with(b"H "))
            && read(&["diff-index", "--cached", "--raw", "-z", &r.head, "--"])?.is_empty(),
        "The retained index has hidden or staged edits. Preserving its metadata."
    );
    read(&["checkout-index", "--all"])?;
    let mut link = File::create_new(tmp.path().join(".git"))?;
    writeln!(link, "gitdir: {git_dir}")?;
    link.sync_all()?;
    ensure!(!path.try_exists()?, "Workspace reappeared during recovery.");
    fs::rename(tmp.path(), path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn returned(rt: &Runtime, task: &Task) -> Result<Option<records::Record>> {
    if task.mode != TaskMode::Brainstorming {
        return Ok(None);
    }
    let state = workflow::State::load(&task.data)?;
    let scope = state.scope(task)?;
    let record = rt.store.read(|db| {
        if state.candidate_id.is_some() {
            crate::brainstorming::candidate::current(db, task, &scope)
        } else {
            crate::brainstorming::candidate::retained(db, task, &scope)
        }
    })?;
    let Some(record) = record else {
        ensure!(
            state.candidate_id.is_none()
                && task.data["brainstorm_candidate"]["candidate_id"].is_null(),
            "Missing the requested candidate record."
        );
        return Ok(None);
    };
    let exact = state
        .candidate_id
        .as_deref()
        .or_else(|| task.data["brainstorm_candidate"]["candidate_id"].as_str());
    ensure!(
        record.kind == records::RecordKind::Candidate
            && exact == Some(record.id.as_str())
            && record.scope.task_id == task.id
            && record.scope.revision == task.revision
            && record.body["documents"].is_array()
            && crate::brainstorming::candidate::digest(&record.body) == record.input_digest,
        "Missing or inconsistent returned candidate. Recovery stopped."
    );
    Ok(Some(record))
}

pub(super) fn restore_candidate(rt: &Runtime, task: &Task, path: &Path) -> Result<()> {
    let Some(record) = returned(rt, task)? else {
        return Ok(());
    };
    let mut files = Vec::new();
    for row in crate::array_items(&record.body["documents"]) {
        let name = clean_path(string(row, "path")?)?;
        ensure!(
            !reserved_git_path(name)
                && !name.split('/').any(|s| s.eq_ignore_ascii_case(".loopllm")),
            "Unsafe candidate path."
        );
        let relative = format!(
            "{}/{name}",
            crate::brainstorming::staging_root(crate::brainstorming::staging_revision(task))
        );
        regular_or_deleted(path, &relative)?;
        let dest = path.join(relative);
        let bytes = string(row, "text")?.as_bytes();
        ensure!(
            !dest.try_exists()? || fs::read(&dest)? == bytes,
            "A recovered file changed. Keeping its current bytes."
        );
        files.push((dest, bytes));
    }
    for (dest, bytes) in files {
        if !dest.try_exists()? {
            let dir = dest.parent().context("Missing draft directory.")?;
            fs::create_dir_all(dir)?;
            let mut f = tempfile::NamedTempFile::new_in(dir)?;
            f.write_all(bytes)?;
            f.as_file().sync_all()?;
            f.persist_noclobber(&dest)?;
        }
        ensure!(fs::read(&dest)? == bytes, "Restored document mismatch.");
    }
    rt.store.event("workspace_candidate_restored",json!({"candidate_id":record.id,"digest":record.input_digest,"version":record.scope.version,"unsaved_edits":"unavailable"}),Some(task),None)?;
    Ok(())
}

pub(super) fn resume(rt: &Runtime, task: &Task) -> Result<Task> {
    let state = &rt.store.directory;
    let mut r = load_record(state, &task.id)?.context("Missing durable workspace identity.")?;
    let path = PathBuf::from(&r.path);
    ensure!(
        r.registered
            && r.removal.is_none()
            && managed_path(state, &path)
            && r.branch == task.branch
            && Path::new(&r.repository_root) == repository_common(&rt.root)?,
        "Workspace is not recoverable from this registration."
    );
    if path.try_exists()? && r.retention != "restoring" {
        validate_scene(&rt.root, state, &r, false)?;
        return rt.store.get(&task.id);
    }
    let _lease = try_lease(state, &task.id)?.context("The workspace is in use.")?;
    ensure!(
        valid_sha(&r.head)
            && head_sha(&rt.root, &owner_ref(task))?.as_deref() == Some(&r.head)
            && head_sha(&rt.root, &branch_ref(task)?)?.as_deref() == Some(&r.head)
            && task.data["worktree_retention"]["head_sha"] == r.head,
        "Missing workspace has no verified owned checkpoint."
    );
    returned(rt, task)?;
    r.retention = "restoring".into();
    r.retention_reason =
        "Restoring the verified checkpoint. Missing uncommitted edits cannot be recovered.".into();
    save_record(state, &r)?;
    if !path.try_exists()? {
        if let Some(entry) = registered_worktrees(&rt.root)?
            .into_iter()
            .find(|e| e.path == path)
        {
            restore_registered(rt, &r, &path, &entry)?;
        } else {
            private_directory(path.parent().context("Missing task group.")?)?;
            let mut add = git_command(
                &rt.root,
                &[
                    "worktree",
                    "add",
                    "--lock",
                    "--reason",
                    &marker_for(&task.id),
                    "--",
                ],
            );
            checked(
                run_git(add.arg(&path).arg(&r.branch), None)?,
                "restore owned worktree",
            )?;
        }
    }
    validate_scene(&rt.root, state, &r, false)?;
    verify_visible_index(&path)?;
    restore_candidate(rt, task, &path)?;
    r.retention = "retained".into();
    r.restored = true;
    r.retention_reason="Restored verified checkpoint and submitted files. Missing uncommitted edits cannot be recovered.".into();
    save_record(state, &r)?;
    rt.store
        .event("workspace_restored", retention_value(&r), Some(task), None)?;
    rt.store.get(&task.id)
}
