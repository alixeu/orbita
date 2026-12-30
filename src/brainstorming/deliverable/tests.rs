use super::super::{document_digest, local_actor, spec_from_text, test_delivery};
use super::*;
use crate::{
    store::TaskMode,
    test_support::{init_repo, local_runtime},
    workspace::{git_bytes, git_text},
};
use std::fs;
use tempfile::TempDir;

fn fixture(kind: &str, archive: bool) -> Result<(TempDir, Runtime, Task, PathBuf, Value)> {
    fixture_with_input(kind, archive, false)
}

fn fixture_with_input(
    kind: &str,
    archive: bool,
    with_input: bool,
) -> Result<(TempDir, Runtime, Task, PathBuf, Value)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    init_repo(&root)?;
    for path in ["docs/design", "docs/grilling/archive/v0", "docs/research"] {
        fs::create_dir_all(root.join(path))?;
    }
    fs::write(root.join("docs/design/README.md"), "Old content\n")?;
    fs::write(root.join("docs/grilling/archive/v0/old.md"), "history\n")?;
    fs::write(root.join("docs/research/source.md"), "unchanged\n")?;
    if archive {
        for i in 0..60 {
            fs::write(
                root.join(format!("docs/design/d{i}.md")),
                format!("Legacy design {i}\n"),
            )?;
        }
        for i in 0..4 {
            fs::write(
                root.join(format!("docs/grilling/g{i}.md")),
                format!("Legacy grilling {i}\n"),
            )?;
        }
        fs::write(root.join("docs/grilling/image.bin"), [0, 1, 255, 4])?;
    }
    git_bytes(&root, &["add", "docs"])?;
    git_bytes(&root, &["commit", "-qm", "initial"])?;
    let base = git_text(&root, &["rev-parse", "HEAD"])?;
    let rt = local_runtime(&root, "[pi]\nmodel='fixture/test'\n")?;
    let paths: Vec<_> = ["README", "charter", "safety", "ledger", "operations"]
        .iter()
        .take(if archive { 5 } else { 1 })
        .map(|name| format!("docs/design/{name}.md"))
        .collect();
    let mut intent = json!({"kind":kind,"paths":paths});
    if archive {
        intent["archive"] = json!([{"from":"docs/design","to":"docs/grilling/archive/v1/design"},{"from":"docs/grilling","to":"docs/grilling/archive/v1/grilling"}]);
    }
    let mut spec = spec_from_text("Write the project guide.")?;
    if with_input {
        fs::write(root.join("user.md"), "Explicit input")?;
        spec["authorized_inputs"] = json!(["user.md"]);
    }
    let task = rt.store.write(|db| {
        let task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
        let task = db.record_deliverable_intent(&task, intent, local_actor()?)?;
        db.patch_task(
            &task,
            "brainstorm_plan",
            "fixture_base",
            json!({"research_base":base}),
            json!({}),
        )
    })?;
    let path = rt.task_worktree(&task, &base)?.as_ref().to_owned();
    let mut docs = Vec::new();
    for p in paths {
        let target = if kind == "direct_paths" {
            path.join(&p)
        } else {
            path.join(".loopllm/candidate-staging").join(&p)
        };
        fs::create_dir_all(target.parent().unwrap())?;
        let text = format!("# Guide\n\nDocument body for {p}.\n");
        fs::write(target, &text)?;
        docs.push(json!({"path":p,"text":text}));
    }
    let documents = bundle::freeze(
        &task,
        &json!({"documents":docs,"summary":"Project guide"}),
        &base,
    )?;
    let prompt = json!({"kind":"final","version":1,"id":"fixture","digest":document_digest(&documents)?,"documents":documents});
    Ok((dir, rt, task, path, prompt))
}

fn confirm(rt: &Runtime, task: &Task) -> Result<Task> {
    let mut actor = local_actor()?;
    actor["preview_digest"] = task.data["apply_preview"]["digest"].clone();
    rt.store.write(|db| confirm_apply(db, task, actor))
}
fn execute(rt: &Runtime, task: &Task) -> Result<Task> {
    let run = rt.store.write(|db| db.start(task))?;
    super::super::run(rt, task, &run)
}

#[test]
fn staged_migration_archives_every_blob_and_applies_one_exact_tree() -> Result<()> {
    let (_dir, rt, task, path, prompt) = fixture("staged_apply", true)?;
    let task = rt.store.write(|db| test_delivery(db, &task, &prompt))?;
    let preview = rt.store.read(|db| preview_apply(db, &task))?["preview"].clone();
    assert_eq!(preview["ready"], true, "{preview}");
    assert_eq!(preview["archive"].as_array().unwrap().len(), 66);
    assert_eq!(preview["totals"]["new"]["documents"], 5);
    assert_eq!(preview["totals"]["old"]["documents"], 65);
    assert!(preview["diff"].as_str().unwrap().contains("-Old content"));
    assert!(!path.join("docs/grilling/archive/v1").exists());
    assert_eq!(
        fs::read_to_string(path.join("docs/design/README.md"))?,
        "Old content\n"
    );
    assert!(
        rt.store
            .write(|db| confirm_apply(db, &task, local_actor()?))
            .is_err()
    );
    let queued = confirm(&rt, &task)?;
    assert!(queued.data["brainstorm_decision"].is_null());
    let done = execute(&rt, &queued)?;
    assert_eq!(done.phase, "done");
    assert_eq!(
        git_text(&path, &["rev-parse", "HEAD^{tree}"])?,
        preview["tree"]
    );
    assert_eq!(
        git_text(&path, &["rev-parse", "HEAD^"])?,
        preview["baseline"]
    );
    assert_eq!(
        git_text(&path, &["rev-parse", "HEAD"])?,
        done.data["files_applied"]["commit"]
    );
    assert_eq!(git_text(&path, &["status", "--porcelain"])?, "");
    assert_eq!(fs::read_dir(path.join("docs/design"))?.count(), 5);
    for row in crate::array_items(&preview["archive"]) {
        assert_eq!(
            fs::read(path.join(string(row, "path")?))?,
            fs::read(rt.root.join(string(row, "source")?))?
        );
    }
    assert_eq!(
        fs::read_to_string(path.join("docs/grilling/archive/v0/old.md"))?,
        "history\n"
    );
    assert_eq!(
        fs::read_to_string(path.join("docs/research/source.md"))?,
        "unchanged\n"
    );
    assert!(!rt.root.join("docs/grilling/archive/v1").exists());
    assert!(done.data["brainstorm_publication"].is_null());
    assert_eq!(rt.store.task_events(&done, "files_applied", 10)?.len(), 1);
    assert_eq!(confirm(&rt, &done)?.generation, done.generation);
    Ok(())
}

#[test]
fn direct_commits_without_confirmation_and_archive_only_cannot_apply() -> Result<()> {
    for kind in ["direct_paths", "draft_only", "staged_apply"] {
        let (_dir, rt, task, path, prompt) = fixture(kind, false)?;
        let delivered = rt.store.write(|db| test_delivery(db, &task, &prompt))?;
        let queued = if kind == "direct_paths" {
            delivered
        } else {
            rt.store.write(|db| {
                db.brainstorm_decide(&delivered, "fixture", "approve", None, None, local_actor()?)
            })?
        };
        let done = execute(&rt, &queued)?;
        if kind == "direct_paths" {
            assert!(done.data["files_applied"]["commit"].is_string());
            assert!(done.data["brainstorm_decision"].is_null());
        } else {
            assert!(done.data["brainstorm_export"].is_string());
            assert!(done.data["files_applied"].is_null());
            assert_eq!(
                git_text(&path, &["rev-parse", "HEAD"])?,
                task.data["research_base"]
            );
            assert_eq!(
                fs::read_to_string(path.join("docs/design/README.md"))?,
                "Old content\n"
            );
        }
        assert_eq!(
            fs::read_to_string(rt.root.join("docs/design/README.md"))?,
            "Old content\n"
        );
    }
    Ok(())
}

#[test]
fn changed_authorized_inputs_or_late_evidence_prevent_writes() -> Result<()> {
    for late_evidence in [false, true] {
        let (_dir, rt, task, path, prompt) = fixture_with_input("staged_apply", false, true)?;
        // Deliberately deliver using the task as read *before* worktree registration.
        assert!(task.data["worktree_retention"]["inputs"].is_null());
        let task = rt.store.write(|db| test_delivery(db, &task, &prompt))?;
        assert_eq!(
            task.data["apply_preview"]["inputs"],
            task.data["worktree_retention"]["inputs"]
        );
        assert_eq!(task.data["apply_preview"]["inputs"][0]["path"], "user.md");
        let queued = confirm(&rt, &task)?;
        let before = git_text(
            &path,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        )?;
        if late_evidence {
            rt.store.write(|db| {
                db.event(
                    "research_report_amendment",
                    json!({"reason":"New source"}),
                    Some(&queued),
                    None,
                )
            })?;
        } else {
            let inputs = rt.workspace_inputs(&queued)?;
            let file = Path::new(string(&inputs[0], "file")?);
            fs::remove_file(file)?;
            fs::write(file, "external change")?;
        }
        let message = if late_evidence {
            "New evidence"
        } else {
            "Frozen workspace input changed"
        };
        let report = rt.store.read(|db| preview_apply(db, &queued))?;
        assert_eq!(report["preview"]["ready"], false);
        assert!(
            report["preview"]["reason"]
                .as_str()
                .unwrap()
                .contains(message),
            "{report}"
        );
        let error = execute(&rt, &queued).unwrap_err();
        assert!(error.to_string().contains(message), "{error:#}");
        assert_eq!(
            git_text(
                &path,
                &["status", "--porcelain=v1", "--untracked-files=all"]
            )?,
            before
        );
        assert_eq!(
            git_text(&path, &["rev-parse", "HEAD"])?,
            queued.data["research_base"]
        );
        assert_eq!(
            fs::read_to_string(path.join("docs/design/README.md"))?,
            "Old content\n"
        );
        assert!(
            rt.store
                .task_events(&queued, "files_applied", 10)?
                .is_empty()
        );
    }
    Ok(())
}

#[test]
fn stale_edits_and_source_collisions_block_without_overwriting() -> Result<()> {
    let (_dir, rt, task, path, prompt) = fixture("staged_apply", false)?;
    let task = rt.store.write(|db| test_delivery(db, &task, &prompt))?;
    let dest = path.join("docs/design/README.md");
    fs::write(&dest, "foreign")?;
    assert!(confirm(&rt, &task).is_err());
    fs::write(&dest, "Old content\n")?;
    let queued = confirm(&rt, &task)?;
    fs::write(&dest, "newer")?;
    let error = execute(&rt, &queued).unwrap_err();
    assert!(error.to_string().contains("changed_paths"), "{error:#}");
    assert_eq!(fs::read_to_string(&dest)?, "newer");
    assert_eq!(
        git_text(&path, &["rev-parse", "HEAD"])?,
        task.data["research_base"]
    );
    assert!(rt.store.task_events(&task, "files_applied", 10)?.is_empty());
    Ok(())
}

#[test]
fn missing_apply_receipt_stays_recoverable_without_spending_a_retry() -> Result<()> {
    let (_dir, rt, task, path, prompt) = fixture("staged_apply", false)?;
    let delivered = rt.store.write(|db| test_delivery(db, &task, &prompt))?;
    let queued = confirm(&rt, &delivered)?;
    rt.store.write(|db| {
        assert_eq!(
            db.execute(
                "DELETE FROM events WHERE task_id=? AND kind='apply_authorized'",
                [&task.id]
            )?,
            1
        );
        Ok(())
    })?;
    let error = rt.tick().unwrap_err();
    assert!(error.is::<rusqlite::Error>(), "{error:#}");
    assert_eq!(rt.store.get(&task.id)?, queued);
    assert_eq!(rt.store.read(|db| db.active_runs())?.len(), 1);
    assert_eq!(
        fs::read_to_string(path.join("docs/design/README.md"))?,
        "Old content\n"
    );
    Ok(())
}

#[test]
fn branch_failure_rolls_back_then_restart_reconciles_lost_receipt() -> Result<()> {
    let (_dir, rt, task, path, prompt) = fixture("staged_apply", false)?;
    let delivered = rt.store.write(|db| test_delivery(db, &task, &prompt))?;
    let queued = confirm(&rt, &delivered)?;
    let run = rt.store.write(|db| db.start(&queued))?;
    let lock = rt
        .root
        .join(format!(".git/refs/heads/loop-task/{}.lock", task.id));
    fs::write(&lock, "simulated busy ref")?;
    let error = super::super::run(&rt, &queued, &run).unwrap_err();
    assert!(error.to_string().contains("lock"), "{error:#}");
    assert_eq!(
        git_text(&path, &["rev-parse", "HEAD"])?,
        queued.data["research_base"]
    );
    assert_eq!(
        git_text(&path, &["write-tree"])?,
        queued.data["apply_preview"]["base_tree"]
    );
    assert_eq!(
        fs::read_to_string(path.join("docs/design/README.md"))?,
        "Old content\n"
    );
    fs::remove_file(lock)?;

    // Stop after the ref transaction without completing the SQLite transition.
    let head = {
        let checkout = rt.task_worktree(&queued, string(&queued.data, "research_base")?)?;
        apply::execute(
            &rt,
            &queued,
            checkout.as_ref(),
            &queued.data["apply_preview"],
        )?
    };
    assert!(rt.store.get(&task.id)?.data["files_applied"].is_null());
    let done = super::super::run(&rt, &queued, &run)?;
    assert_eq!(done.data["files_applied"]["commit"], head);
    assert_eq!(
        git_text(&path, &["rev-parse", "HEAD^"])?,
        queued.data["research_base"]
    );
    assert_eq!(rt.store.task_events(&done, "files_applied", 10)?.len(), 1);
    Ok(())
}

#[test]
fn revised_delivery_retains_exact_candidate_and_discards_apply_authority() -> Result<()> {
    let (_dir, rt, task, _path, prompt) = fixture("staged_apply", false)?;
    let delivered = rt.store.write(|db| test_delivery(db, &task, &prompt))?;
    let revised = rt.store.write(|db| {
        db.brainstorm_decide(
            &delivered,
            "fixture",
            "revise",
            None,
            Some("Revise the example."),
            local_actor()?,
        )
    })?;
    assert_eq!(revised.data["work_version"], 2);
    assert!(revised.data["apply_preview"].is_null());
    assert!(revised.data["apply_authorization"].is_null());
    let last = rt
        .store
        .read(|db| {
            super::super::candidate::retained(db, &revised, &super::super::scope_of(&revised)?)
        })?
        .unwrap();
    assert_eq!(last.id, delivered.data["work_state"]["candidate_id"]);
    assert_eq!(
        last.body["documents"][0]["text"],
        prompt["documents"]["docs/design/README.md"]
    );
    Ok(())
}

#[test]
fn collisions_and_symlink_sources_are_reported_without_deletion() -> Result<()> {
    let (_dir, rt, task, path, prompt) = fixture("staged_apply", true)?;
    let dest = path.join("docs/grilling/archive/v1/design");
    fs::create_dir_all(&dest)?;
    let mut draft = task.clone();
    draft.data["brainstorm_documents"] = prompt["documents"].clone();
    let err = manifest::preview(&path, &draft, "evidence").unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err:#}");
    fs::remove_dir(&dest)?;
    let source = path.join("docs/design/README.md");
    fs::remove_file(&source)?;
    std::os::unix::fs::symlink(rt.root.join("docs/design/README.md"), &source)?;
    let err = manifest::preview(&path, &draft, "evidence").unwrap_err();
    assert!(err.to_string().contains("Symlink"), "{err:#}");
    assert!(source.symlink_metadata()?.is_symlink());
    Ok(())
}

#[test]
fn hollow_migration_bodies_are_not_apply_ready() {
    let intent = json!({"kind":"staged_apply","paths":["a.md"]});
    for body in [
        "# Title\n\nTODO: write this later",
        "# Title\n\nx",
        "TBD - future content",
        "<!-- comment -->",
        "...",
    ] {
        assert!(
            validate_files(&intent, &[("a.md", body)]).is_err(),
            "{body}"
        );
    }
}

#[test]
fn preserved_inbound_links_block_deleted_targets() -> Result<()> {
    let (_dir, rt, mut task, path, prompt) = fixture("staged_apply", true)?;
    let index = path.join("docs/research/index.md");
    let body = "[Old](../design/d0.md)\n";
    fs::write(&index, body)?;
    git_bytes(&path, &["add", "docs/research/index.md"])?;
    git_bytes(&path, &["commit", "-qm", "Preserved research"])?;
    task.data["research_base"] = json!(git_text(&path, &["rev-parse", "HEAD"])?);
    task.data["brainstorm_documents"] = prompt["documents"].clone();
    let result = manifest::preview(&path, &task, "evidence");
    assert!(
        result.is_err(),
        "Approved a migration with a broken inbound link"
    );
    let message = result.unwrap_err().to_string();
    assert!(
        message.contains("docs/research/index.md") && message.contains("d0.md"),
        "{message}"
    );
    assert_eq!(fs::read_to_string(index)?, body);
    assert!(!path.join("docs/grilling/archive/v1").exists());
    assert!(!rt.root.join("docs/research/index.md").exists());
    Ok(())
}

#[test]
fn direct_grant_rejects_request_revision_and_scope_drift() -> Result<()> {
    let (_dir, _rt, original, _tree, _prompt) = fixture("direct_paths", false)?;
    require_current_direct_grant(&original)?;
    let mut changed = original.clone();
    changed.revision += 1;
    assert!(require_current_direct_grant(&changed).is_err());
    let mut changed = original.clone();
    changed.spec["objective"] = json!("Draft a different document.");
    assert!(require_current_direct_grant(&changed).is_err());
    let mut changed = original;
    changed.data["deliverable_intent"]["paths"] = json!(["other.md"]);
    assert!(require_current_direct_grant(&changed).is_err());
    Ok(())
}

#[test]
fn unsafe_mappings_shells_and_incomplete_paths_fail_closed() -> Result<()> {
    for (from, to) in [
        ("docs", "docs/archive"),
        ("docs/design", "docs"),
        ("docs/grilling", "docs/grilling/archive/grilling"),
        ("docs/grilling", "docs/grilling/archive/v1/design"),
        ("docs/grilling", "../foreign"),
    ] {
        assert!(manifest::grants(&json!({"archive":[{"from":from,"to":to}]})).is_err());
    }
    let intent = json!({"kind":"staged_apply","paths":["a.md","b.md"]});
    assert!(validate_files(&intent, &[("a.md", "Body")]).is_err());
    assert!(validate_files(&intent, &[("a.md", "# Heading\nTODO"), ("b.md", "Body")]).is_err());
    Ok(())
}
