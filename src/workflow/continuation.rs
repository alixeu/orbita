//! An after_workflow offer lets the local operator choose a new workflow. The
//! offer grants neither publication nor writes to the source checkout.
use std::{cell::RefCell, collections::HashSet, path::Path};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{lifecycle, publication};
use crate::brainstorming::{handoff, local_actor};
use crate::settings::{Settings, commit_sha, digest};
use crate::store::{Db, Task, TaskMode};
use crate::{Runtime, state, string, workspace};

#[cfg(test)]
mod tests;

const PREFIX: &str = "workflow-continuation:";

fn local_root(db: &Db<'_>, task: &Task, require_settled: bool) -> Result<()> {
    task.require_current_workspace()?;
    let data = &task.data;
    ensure!(
        task.source == "local"
            && task.parent_id.is_none()
            && db.workflow_origin_matches(task, require_settled)?,
        if require_settled {
            "Expected a local workflow root without unconfirmed remote writes."
        } else {
            "Expected a local workflow root."
        }
    );
    ensure!(
        workspace::root_task_id(task) == task.id
            || (task.mode.is_development()
                && data["workspace_root_id"] == data["workflow_source"]["task_id"]
                && data["workspace_root_id"] == data["approved_design"]["task_id"]),
        "The retained checkout belongs to another workflow."
    );
    if task.mode.is_brainstorming() {
        ensure!(
            data["brainstorm_channel"] == "local"
                && data["brainstorm_owner"] == local_actor()?["user_id"],
            "Only the recorded local owner may continue this workflow."
        );
    }
    Ok(())
}

fn project(db: &Db<'_>) -> Result<std::path::PathBuf> {
    let root = db.meta("project_root")?;
    let path = Path::new(root.as_str().context("Missing workflow project.")?);
    let (current, git_dir) = workspace::main_checkout(path)?;
    let id = state::directory_id(db.directory)?.context("Missing workflow project ID.")?;
    ensure!(
        current == path && state::directory_id(&git_dir)?.as_ref() == Some(&id),
        "Workflow checkout identity changed."
    );
    Ok(current)
}

struct Input {
    reference: Value,
    design: Option<Value>,
}

// Code approval checks integrated child receipts, which in turn re-enter
// require_source for the same root. Its own upstream has already been checked
// in this read transaction. Never cache a result across calls or databases.
thread_local! {
    static REVIEWING: RefCell<Option<(usize, String)>> = const { RefCell::new(None) };
}

struct ReviewScope;
impl Drop for ReviewScope {
    fn drop(&mut self) {
        REVIEWING.set(None);
    }
}

fn input(db: &Db<'_>, source: &Task) -> Result<Input> {
    local_root(db, source, true)?;
    ensure!(
        source.phase == "done" && !db.pending_guidance(source)? && db.step_available(source)?,
        "The source workflow is not complete."
    );
    let data = &source.data;
    let mut reference = json!({
        "task_id":source.id, "revision":source.revision, "generation":source.generation,
        "workflow_digest":data["agent_workflow_digest"], "actor":local_actor()?,
        "project_id":state::directory_id(db.directory)?.context("Missing workflow project ID.")?,
    });
    let design = if source.mode.is_brainstorming() {
        let design = handoff::approved(db, source)?;
        for key in [
            "version",
            "candidate_id",
            "delivery_id",
            "digest",
            "evidence_digest",
            "base",
        ] {
            reference[key] = design[key].clone();
        }
        Some(design)
    } else {
        let root = project(db)?;
        let current = Settings::load(&root, db.directory)?;
        ensure!(
            data["policy"] == current.policy,
            "The approved code policy changed."
        );
        for key in ["base", "candidate"] {
            let sha = commit_sha(&data[key]).context("Missing approved code commit.")?;
            ensure!(
                workspace::git_text(
                    &root,
                    &[
                        "--no-lazy-fetch",
                        "--no-replace-objects",
                        "cat-file",
                        "-t",
                        sha
                    ]
                )? == "commit",
                "Expected a local code commit."
            );
            reference[key] = json!(sha);
        }
        reference["branch"] = json!(source.branch);
        reference["evidence_digest"] = data["review"]["evidence_digest"].clone();
        reference["review_digest"] = data["review"]["review_digest"].clone();
        None
    };
    // handoff_offered checks the exact successful boundary and current_delivery,
    // including engine::review::require_approval for code, in this transaction.
    let _scope = ReviewScope;
    REVIEWING.set(Some((std::ptr::from_ref(db).addr(), source.id.clone())));
    ensure!(
        lifecycle::handoff_offered(db, source)?,
        "Missing current workflow handoff offer."
    );
    Ok(Input { reference, design })
}

fn receipt(target: &Task) -> Value {
    let data = &target.data;
    json!({"source":data["workflow_source"], "workflow_digest":data["agent_workflow_digest"],
        "fingerprint":target.fingerprint, "workspace_root_id":data["workspace_root_id"],
        "design_digest":digest(&data["approved_design"])})
}

fn require_independent(task: &Task) -> Result<()> {
    ensure!(
        task.data.get("approved_design").is_none()
            && !task
                .fingerprint
                .as_deref()
                .is_some_and(|s| s.starts_with(PREFIX)),
        "Missing workflow source."
    );
    Ok(())
}

/// Validate each upstream root exactly once, oldest first. Collecting the
/// chain before review also rejects cycles without recursing through Git or SQL.
pub(crate) fn require_source(db: &Db<'_>, task: &Task) -> Result<()> {
    if task.parent_id.is_none() && task.data.get("workflow_source").is_none() {
        return require_independent(task);
    }
    if task.data.get("workflow_source").is_some() {
        let saved = db.get(&task.id)?;
        ensure!(
            saved.revision == task.revision
                && saved.parent_id == task.parent_id
                && super::same_binding(&saved, task)
                && receipt(&saved) == receipt(task),
            "The current workflow binding no longer matches this task."
        );
    }
    let mut current = task.clone();
    let mut seen = HashSet::new();
    while let Some(id) = &current.parent_id {
        ensure!(
            seen.len() < crate::store::MAX_IMPLEMENTATION_DEPTH
                && seen.insert(current.id.clone())
                && current.data.get("workflow_source").is_none()
                && current.data.get("approved_design").is_none(),
            "Invalid workflow child source."
        );
        let parent = db.get(id)?;
        ensure!(parent.id == *id, "Invalid workflow parent.");
        current = parent;
    }
    if let Some((database, id)) = REVIEWING.with_borrow(Clone::clone) {
        ensure!(
            database == std::ptr::from_ref(db).addr()
                && current.id == id
                && db.get(&id)? == current,
            "Unexpected workflow approval ancestry."
        );
        return Ok(());
    }
    let mut chain = vec![];
    while let Some(origin) = current.data.get("workflow_source") {
        local_root(db, &current, false)?;
        ensure!(
            [
                "review_input",
                "workflow_source_thread",
                "require_publication",
                "publication_destination"
            ]
            .iter()
            .all(|key| current.data.get(key).is_none()),
            "Unexpected permissions on a workflow continuation."
        );
        ensure!(seen.insert(current.id.clone()), "Cyclic workflow source.");
        let saved = db.event_bodies(&current.id, None, "workflow_continued", 2)?;
        ensure!(
            saved == [receipt(&current)],
            "The workflow continuation binding changed."
        );
        let id = string(origin, "task_id")?;
        let source = db.get(id)?;
        ensure!(
            source.id == id && !seen.contains(id),
            "Invalid workflow source."
        );
        chain.push(current);
        current = source;
    }
    require_independent(&current)?;
    for target in chain.into_iter().rev() {
        let approved = input(db, &current)?;
        ensure!(
            target.data["workflow_source"] == approved.reference,
            "The approved workflow source has changed."
        );
        if let Some(design) = approved.design {
            let origin = &target.data["approved_design"];
            ensure!(
                design
                    .as_object()
                    .unwrap()
                    .iter()
                    .all(|(k, v)| origin.get(k) == Some(v)),
                "The approved source differs from the workflow handoff."
            );
        }
        current = target;
    }
    Ok(())
}

fn checked(rt: &Runtime, db: &Db<'_>, source: &Task) -> Result<Input> {
    ensure!(
        source.phase == "done"
            && source.parent_id.is_none()
            && source.source == "local"
            && db.get(&source.id)? == *source,
        "Stale workflow source."
    );
    rt.validate_workflow(source)?;
    publication::require_destination(rt, source)?;
    ensure!(
        db.directory == rt.store.directory
            && state::directory_id(db.directory)?.as_ref() == Some(&rt.project_id)
            && project(db)? == rt.root,
        "Workflow project changed."
    );
    require_source(db, source)?;
    input(db, source)
}

pub(crate) fn available(rt: &Runtime, db: &Db<'_>, task: &Task) -> Result<bool> {
    match checked(rt, db, task) {
        Ok(_) => Ok(true),
        Err(error) if crate::store::optional_read_failed(&error) => Err(error),
        Err(_) => Ok(false),
    }
}

pub(crate) fn start(rt: &Runtime, source: &Task, path: &Path, brief: &str) -> Result<Task> {
    let (snapshot, mode) = rt.freeze_workflow(path, false)?;
    ensure!(
        !source.is_workflow_reply() && snapshot["definition"]["outcome"] != "reply",
        "A reply cannot participate in a delivery handoff."
    );
    let spec = mode.spec_from_text(brief)?;
    let (task, created) = rt.store.write(|db| {
        let approved = checked(rt, db, source)?;
        admit(db, approved, source, snapshot, mode, spec)
    })?;
    rt.prepare_new_root(task, created)
}

fn admit(
    db: &Db<'_>,
    approved: Input,
    source: &Task,
    snapshot: Value,
    mode: TaskMode,
    mut spec: Value,
) -> Result<(Task, bool)> {
    // A retry of the same selection must compare the original evidence and
    // snapshots. Including mutable digests in the key would silently fork it.
    let key = format!(
        "{PREFIX}{}",
        digest(&json!([
            source.id,
            source.revision,
            approved.reference["version"],
            approved.reference["candidate"],
            snapshot["definition"]["name"],
            spec["objective"]
        ]))
    );
    let mut data = json!({"agent_workflow":snapshot,"workflow_source":approved.reference});
    if let Some(mut design) = approved.design {
        if mode.is_development() {
            handoff::bind_scope(source, &mut spec, &mut design)?;
            data["acceptance_items"] = design["acceptance_items"].clone();
        }
        data["approved_design"] = design;
    }
    // Admission checks the fingerprint and all frozen inputs in this transaction.
    let (target, created) = if mode.is_development() && data["approved_design"].is_object() {
        db.add_design_handoff(&spec, data, mode, &key)?
    } else {
        db.add_workflow_followup(&spec, data, mode, &key)?
    };
    ensure!(
        target.spec == spec && target.revision == 1 && target.phase != "cancelled",
        "The selected workflow or its frozen input has changed."
    );
    if created {
        local_root(db, &target, false)?;
        db.event("workflow_continued", receipt(&target), Some(&target), None)?;
    } else {
        require_source(db, &target)?;
    }
    Ok((target, created))
}
