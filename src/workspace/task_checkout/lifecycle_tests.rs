use super::*;
use std::os::unix::fs::symlink;

fn project() -> Result<(TempDir, Runtime, String)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    crate::test_support::init_repo(root)?;
    fs::write(root.join(".loop.toml"), "[project]\nallowed_paths=['**']\n")?;
    fs::write(root.join("tracked"), "baseline\n")?;
    fs::write(root.join(".gitignore"), "ignored\n")?;
    git_bytes(root, &["add", "tracked", ".gitignore"])?;
    git_bytes(root, &["commit", "-qm", "initial"])?;
    let rt = Runtime::for_test(root)?;
    let base = rt.base()?.context("Missing initial commit.")?;
    Ok((dir, rt, base))
}

fn legacy(rt: &Runtime, title: &str) -> Result<Task> {
    rt.store.write(|db| {
        let task = db.add_description(title)?;
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.workspace_lifecycle') WHERE id=?",
            [&task.id],
        )?;
        db.get(&task.id)
    })
}

#[test]
fn unbound_tasks_cannot_create_or_resume_a_workspace() -> Result<()> {
    let (_tmp, rt, _) = project()?;
    for task in [
        legacy(&rt, "historical task")?,
        rt.store.write(|db| db.add_description("current task"))?,
    ] {
        let unbound = rt.store.write(|db| {
            db.execute(
                "UPDATE tasks SET data=json_remove(data,'$.agent_workflow','$.agent_workflow_digest') WHERE id=?",
                [&task.id],
            )?;
            db.get(&task.id)
        })?;
        assert!(unbound.workflow_definition().is_err());
        crate::test_support::assert_error(rt.continue_workspace(&task.id), "agent_workflow");
        assert!(rt.prepare_task_workspace(&task).is_err());
        assert_eq!(rt.store.get(&task.id)?.data, unbound.data);
        assert!(!record_file(&rt.store.directory, &task.id).exists());
        assert_eq!(registered_worktrees(&rt.root)?.len(), 1);
    }
    Ok(())
}

#[test]
fn incomplete_workspace_record_cannot_authorize_recovery() -> Result<()> {
    let (_tmp, rt, base) = project()?;
    let task = rt.store.write(|db| db.add_description("preserve inputs"))?;
    let path = rt.task_worktree(&task, &base)?.as_ref().to_owned();
    let file = record_file(&rt.store.directory, &task.id);
    let mut record: Value = serde_json::from_slice(&fs::read(&file)?)?;
    record.as_object_mut().unwrap().remove("inputs").unwrap();
    let damaged = serde_json::to_vec(&record)?;
    fs::write(&file, &damaged)?;
    let reopened = Runtime::for_test(&rt.root)?;
    assert!(reopened.workspace_status(&task).is_err());
    assert_eq!(fs::read(file)?, damaged);
    assert_eq!(head_sha(&path, "HEAD")?, Some(base));
    Ok(())
}

#[test]
fn an_invalid_snapshot_preserves_the_rejected_checkout() -> Result<()> {
    let (_tmp, rt, base) = project()?;
    let task = rt
        .store
        .write(|db| db.add_description("preserve checkout"))?;
    let path = rt.task_worktree(&task, &base)?.as_ref().to_owned();
    let rejected = rt.store.write(|db| {
        let rejected = crate::brainstorming::reject_root(
            db,
            &db.get(&task.id)?,
            "stop",
            crate::brainstorming::local_actor()?,
        )?;
        db.execute(
            "UPDATE tasks SET data=json_set(data,'$.agent_workflow_digest','broken') WHERE id=?",
            [&task.id],
        )?;
        Ok(rejected)
    })?;
    assert!(current_root_rejection(&rejected));
    assert!(!rt.cleanup_task_worktree(&rejected)?);
    assert_eq!(rt.cleanup_ended_worktrees()?, 0);
    assert_eq!(head_sha(&path, "HEAD")?, Some(base));
    Ok(())
}

#[test]
fn old_active_roots_are_read_only_without_starving_new_work() -> Result<()> {
    let (_tmp, rt, base) = project()?;
    let old = legacy(&rt, "old task")?;
    let other = rt.store.write(|db| db.add_description("current task"))?;
    assert_eq!(rt.store.read(|db| db.next())?.unwrap().id, other.id);
    assert!(rt.store.write(|db| db.start(&old)).is_err());
    assert!(rt.task_worktree(&old, &base).is_err());
    assert!(!rt.store.task_worktree_directory(&old)?.exists());
    let running = crate::state::runtime_lock(&rt.store.directory)?;
    assert!(rt.continue_workspace(&old.id).is_err());
    drop(running);
    crate::test_support::assert_error(rt.continue_workspace(&old.id), "read-only");
    assert_eq!(rt.store.get(&old.id)?, old);
    assert!(!rt.workspace_status(&old)?.exists);
    assert_eq!(rt.store.read(|db| db.next())?.unwrap().id, other.id);
    assert_ne!(rt.store.meta("scheduler_paused")?, true);
    Ok(())
}

#[test]
fn historical_checkout_stays_in_place_even_with_ownership_proof() -> Result<()> {
    let (_tmp, rt, base) = project()?;
    let task = legacy(&rt, "legacy branch")?;
    let path = rt.store.directory.join("worktrees").join(&task.branch);
    private_directory(path.parent().unwrap())?;
    git_bytes(
        &rt.root,
        &[
            "worktree",
            "add",
            "--lock",
            "--reason",
            &format!("task-{}", task.id),
            "-b",
            &task.branch,
            "--",
            path.to_str().unwrap(),
            &base,
        ],
    )?;
    fs::write(path.join("notes"), "operator draft")?;
    assert!(rt.continue_workspace(&task.id).is_err());
    assert!(path.join("notes").exists());
    git_bytes(&rt.root, &["update-ref", &owner_ref(&task), &base])?;
    let before = git_bytes(&rt.root, &["worktree", "list", "--porcelain"])?;
    let reopened = Runtime::for_test(&rt.root)?;
    assert!(reopened.store.read(|db| db.next())?.is_none());
    crate::test_support::assert_error(reopened.continue_workspace(&task.id), "read-only");
    assert!(!reopened.cleanup_task_worktree(&task)?);
    let actual = reopened.store.task_worktree_directory(&task)?;
    assert_eq!(
        actual,
        stable_directory(&reopened.store.directory, &task.id)?
    );
    assert!(!reopened.workspace_status(&task)?.exists);
    assert_eq!(
        before,
        git_bytes(&rt.root, &["worktree", "list", "--porcelain"])?
    );
    assert_eq!(fs::read_to_string(path.join("notes"))?, "operator draft");
    assert_eq!(registered_worktrees(&rt.root)?.len(), 2);
    assert_eq!(
        git_text(&path, &["symbolic-ref", "HEAD"])?,
        branch_ref(&task)?
    );
    Ok(())
}

#[test]
fn unknown_workspace_versions_are_inert_across_restarts() -> Result<()> {
    let (_dir, rt, _) = project()?;
    let future = legacy(&rt, "unknown writer")?;
    rt.store.write(|db| {
        db.execute(
            "UPDATE tasks SET data=json_set(data,'$.workspace_lifecycle',99) WHERE id=?",
            [&future.id],
        )?;
        Ok(())
    })?;
    let reopened = Runtime::for_test(&rt.root)?;
    assert!(reopened.store.read(|db| db.next())?.is_none());
    crate::test_support::assert_error(reopened.continue_workspace(&future.id), "read-only");
    assert_eq!(
        reopened.store.get(&future.id)?.data["workspace_lifecycle"],
        99
    );
    assert_eq!(registered_worktrees(&rt.root)?.len(), 1);
    Ok(())
}

#[test]
fn same_root_allows_readers_and_rejects_writers_until_release() -> Result<()> {
    let (_tmp, rt, base) = project()?;
    let task = rt
        .store
        .write(|db| db.add_description("read concurrently"))?;
    let one = rt.role_workspace(&task, Some(&base), true)?;
    let two = rt.role_workspace(&task, Some(&base), true)?;
    assert_eq!(one.as_ref(), two.as_ref());
    assert!(rt.task_worktree(&task, &base).is_err());
    let path = one.as_ref().to_path_buf();
    drop((one, two));
    let writer = rt.task_worktree(&task, &base)?;
    assert_eq!(writer.as_ref(), path);
    fs::write(path.join("notes"), "keep")?;
    assert!(rt.role_workspace(&task, Some(&base), true).is_err());
    drop(writer);
    let reopened = Runtime::for_test(&rt.root)?;
    let tree = reopened.task_worktree(&task, &base)?;
    assert_eq!(fs::read_to_string(tree.as_ref().join("notes"))?, "keep");
    assert_eq!(registered_worktrees(&rt.root)?.len(), 2);
    Ok(())
}

#[test]
fn rejected_brainstorm_reports_the_obstruction_without_exposing_private_bytes() -> Result<()> {
    let (_dir, rt, base) = project()?;
    let task = rt
        .store
        .write(|db| db.add_topic("Draft a local checklist"))?;
    let path = rt.task_worktree(&task, &base)?.as_ref().to_owned();
    let current = rt.store.get(&task.id)?;
    let rejected = rt.store.write(|db| {
        crate::brainstorming::reject_root(
            db,
            &current,
            "stop",
            crate::brainstorming::local_actor()?,
        )
    })?;
    for (name, expected) in [
        ("operator-note", "Untracked file: operator-note"),
        ("ignored", "Ignored file: ignored"),
        ("private\nname", "Untracked file: [path withheld]"),
        ("tracked", "Uncommitted tracked file: tracked"),
    ] {
        let file = path.join(name);
        fs::write(&file, "private contents")?;
        assert!(!rt.cleanup_task_worktree(&rejected)?);
        let record = load_record(&rt.store.directory, &task.id)?.unwrap();
        let reason = record.cleanup_block.unwrap();
        assert!(reason.contains(expected), "{reason}");
        assert!(!reason.contains("private") && !reason.contains(path.to_str().unwrap()));
        if name != "tracked" {
            assert!(reason.contains("No delivered draft"), "{reason}");
            let mut incomplete = rejected.clone();
            incomplete.data["brainstorm_digest"] = json!("missing-documents");
            let error =
                archive_managed_drafts(&rt.store.directory, &path, &incomplete).unwrap_err();
            assert!(
                error.to_string().contains("Missing draft metadata"),
                "{error}"
            );
        }
        if name == "ignored" {
            let mut delivered = rejected.clone();
            let manifest = json!({"format":1, "base":base, "summary":"Draft",
                "paths":["proposal.md"], "citations":[]});
            let docs =
                json!({"proposal.md":"verified draft", "loop-manifest.json":manifest.to_string()});
            delivered.data["brainstorm_documents"] = docs.clone();
            fs::write(path.join("proposal.md"), "verified draft")?;
            for (digest, reason) in [
                ("invalid".to_owned(), "Invalid draft metadata"),
                (
                    crate::brainstorming::document_digest(&docs)?,
                    "Ignored file: ignored",
                ),
            ] {
                delivered.data["brainstorm_digest"] = json!(digest);
                let error =
                    archive_managed_drafts(&rt.store.directory, &path, &delivered).unwrap_err();
                assert!(error.to_string().contains(reason), "{error}");
                assert_eq!(
                    fs::read_to_string(path.join("proposal.md"))?,
                    "verified draft"
                );
            }
            fs::remove_file(path.join("proposal.md"))?;
        }
        assert_eq!(fs::read_to_string(&file)?, "private contents");
        if name == "tracked" {
            fs::write(file, "baseline\n")?;
        } else {
            fs::remove_file(file)?;
        }
    }
    assert!(rt.cleanup_task_worktree(&rejected)?);
    Ok(())
}

#[test]
fn cleanup_preserves_identical_retired_and_current_drafts() -> Result<()> {
    let (_dir, rt, base) = project()?;
    let mut task = rt
        .store
        .write(|db| db.add_topic("Draft a local checklist"))?;
    let path = rt.task_worktree(&task, &base)?.as_ref().to_owned();
    task.revision = 2;
    task.data["previous_candidate_lineage"] = json!({"preserved_staging":{}});
    let manifest =
        json!({"format":1,"base":base,"summary":"Draft","paths":["proposal.md"],"citations":[]});
    let docs = json!({"proposal.md":"verified draft","loop-manifest.json":manifest.to_string()});
    task.data["brainstorm_digest"] = json!(crate::brainstorming::document_digest(&docs)?);
    task.data["brainstorm_documents"] = docs;
    let drafts = [
        ".loopllm/candidate-staging",
        ".loopllm/candidate-staging-r2",
    ]
    .map(|root| path.join(root).join("proposal.md"));
    for draft in &drafts {
        fs::create_dir_all(draft.parent().unwrap())?;
        fs::write(draft, "verified draft")?;
    }
    assert!(archive_managed_drafts(&rt.store.directory, &path, &task).is_err());
    for draft in drafts {
        assert_eq!(fs::read_to_string(draft)?, "verified draft");
    }
    Ok(())
}

#[test]
fn hidden_index_edits_block_checkpoint_switch_and_rejection() -> Result<()> {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let (_dir, rt, base) = project()?;
        let task = rt
            .store
            .write(|db| db.add_description("preserve hidden change"))?;
        let tree = rt.task_worktree(&task, &base)?;
        let path = tree.as_ref().to_owned();
        git_bytes(&path, &["update-index", flag, "tracked"])?;
        fs::write(path.join("tracked"), "only copy")?;
        assert!(git_bytes(&path, &["status", "--porcelain"])?.is_empty());
        assert!(rt.checkpoint(&path, &base, &[], "hidden").is_err());
        assert!(verify_frozen(&path, &base).is_err());
        drop(tree);
        fs::write(rt.root.join("tracked"), "new baseline")?;
        git_bytes(&rt.root, &["commit", "-qam", "new target"])?;
        assert!(rt.task_worktree(&task, &rt.base()?.unwrap()).is_err());
        let current = rt.store.get(&task.id)?;
        let rejected = rt.store.write(|db| {
            crate::brainstorming::reject_root(
                db,
                &current,
                "stop",
                crate::brainstorming::local_actor()?,
            )
        })?;
        assert!(!rt.cleanup_task_worktree(&rejected)?);
        assert_eq!(fs::read_to_string(path.join("tracked"))?, "only copy");
        assert_eq!(head_sha(&path, "HEAD")?, Some(base));
    }
    Ok(())
}

#[test]
fn clean_filter_and_ignored_edits_are_retained_on_rejection() -> Result<()> {
    for ignored in [true, false] {
        let (_dir, rt, base) = project()?;
        let task = rt
            .store
            .write(|db| db.add_description("retain unsaved files"))?;
        let tree = rt.task_worktree(&task, &base)?;
        let path = tree.as_ref().to_owned();
        let name = if ignored { "ignored" } else { "tracked" };
        if !ignored {
            let info = repository_common(&rt.root)?.join("info");
            fs::create_dir_all(&info)?;
            fs::write(info.join("attributes"), "tracked text\n")?;
        }
        let body = b"baseline\r\n";
        fs::write(path.join(name), body)?;
        if !ignored {
            // Record the CRLF size in Git's stat cache. The clean filter keeps
            // the same LF blob in the index and HEAD.
            git_bytes(&path, &["add", "--", name])?;
        }
        assert!(git_bytes(&path, &["status", "--porcelain"])?.is_empty());
        assert!(!matches!(obstruction(&path), Ok(None)));
        drop(tree);
        let current = rt.store.get(&task.id)?;
        let rejected = rt.store.write(|db| {
            crate::brainstorming::reject_root(
                db,
                &current,
                "stop",
                crate::brainstorming::local_actor()?,
            )
        })?;
        assert!(!rt.cleanup_task_worktree(&rejected)?);
        assert_eq!(fs::read(path.join(name))?, body);
    }
    Ok(())
}

#[test]
fn missing_directory_preserves_registration_and_rejects_staged_recovery() -> Result<()> {
    for staged in [false, true] {
        let (dir, rt, base) = project()?;
        let task = rt
            .store
            .write(|db| db.add_description("recover a missing directory"))?;
        let tree = rt.task_worktree(&task, &base)?;
        let path = tree.as_ref().to_owned();
        let link = fs::read(path.join(".git"))?;
        if staged {
            fs::write(path.join("tracked"), "staged edit")?;
            git_bytes(&path, &["add", "tracked"])?;
        }
        drop(tree);
        let before = git_bytes(&rt.root, &["worktree", "list", "--porcelain"])?;
        fs::rename(&path, dir.path().join("missing"))?;
        assert!(rt.task_worktree(&task, &base).is_err());
        assert!(!path.exists());
        let restored = rt.continue_workspace(&task.id);
        if staged {
            assert!(restored.is_err());
            assert!(!path.exists());
        } else {
            let restored = restored?;
            assert_eq!(restored.data["worktree_retention"]["restored"], true);
            assert_eq!(fs::read(path.join(".git"))?, link);
            assert_eq!(fs::read_to_string(path.join("tracked"))?, "baseline\n");
            verify_frozen(&path, &base)?;
        }
        assert_eq!(
            git_bytes(&rt.root, &["worktree", "list", "--porcelain"])?,
            before
        );
    }
    Ok(())
}

#[test]
fn explicit_inputs_freeze_relative_regular_files_only() -> Result<()> {
    let (_tmp, rt, _base) = project()?;
    fs::write(rt.root.join("local"), "original")?;
    fs::write(rt.root.join("ignored"), "must stay local")?;
    symlink("local", rt.root.join("linked"))?;
    for name in [
        "../escape",
        "/etc/passwd",
        ".git/config",
        "linked",
        "ignored",
        "local",
    ] {
        let mut spec = crate::settings::spec_from_text("inspect local input")?;
        spec["authorized_inputs"] = json!([name]);
        let task = rt.store.write(|db| db.add_local(&spec, json!({})))?;
        let result = rt.prepare_task_workspace(&task);
        if name != "local" {
            assert!(result.is_err(), "{name}");
            continue;
        }
        let task = result?;
        fs::write(rt.root.join(name), "changed")?;
        let inputs = rt.workspace_inputs(&task)?;
        assert_eq!(inputs.len(), 1);
        assert_eq!(fs::read_to_string(string(&inputs[0], "file")?)?, "original");
        assert!(!rt.store.task_worktree_directory(&task)?.join(name).exists());
    }
    Ok(())
}
