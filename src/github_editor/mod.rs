//! Independent `github_editor` role for synthesizing research, design,
//! implementation, and review outputs into readable, visually rich GitHub
//! Discussions and Issues, executed asynchronously in the background.

pub(crate) mod context;
pub(crate) mod contract;
mod delegation;
mod diagnostics;
mod discussion;
mod journal;
mod publication;
pub(crate) mod recovery;
mod remote;
mod scheduler;
mod session;
pub(crate) mod tools;
pub(crate) mod verification;
pub(crate) mod visuals;

pub use context::definition_sync_configured;
pub(crate) use diagnostics::delivery_facts;
pub(crate) use scheduler::{sync_once, sync_task};
pub(crate) use scheduler::{wake_editor, workflow_sync};

/// Read-back reconciliation of an issued mutation grants no write authority.
pub(crate) fn eligible_root(task: &crate::store::Task) -> bool {
    crate::workspace::lifecycle_enabled()
        && !task.is_workflow_reply()
        && task.parent_id.is_none()
        && crate::workspace::root_task_id(task) == task.id
        && !task.historical_workspace()
        && !crate::workspace::current_root_rejection(task)
        && !(task.phase == "blocked" && task.data["block"]["reason"] == "workflow_recovery")
}

pub(crate) fn require_root(task: &crate::store::Task) -> anyhow::Result<()> {
    task.require_current_workspace()?;
    anyhow::ensure!(
        eligible_root(task),
        "GitHub Editor requires an active root delivery with workspace scheduling enabled."
    );
    Ok(())
}

/// Scheduling and each write must use the same live project bindings.
fn require_editor(rt: &crate::Runtime, task: &crate::store::Task) -> anyhow::Result<()> {
    require_root(task)?;
    rt.validate_workflow(task)?;
    crate::workflow::publication::require_destination(rt, task)
}

/// Check the same upstream delivery at every mutation and at receipt commit.
fn require_evidence(db: &crate::store::Db<'_>, task: &crate::store::Task) -> anyhow::Result<()> {
    crate::workflow::continuation::require_source(db, task)?;
    if task.mode.is_brainstorming() {
        crate::brainstorming::review::require_current_evidence(db, task)?;
    }
    Ok(())
}

fn require_source(rt: &crate::Runtime, id: &str, version: i64, digest: &str) -> anyhow::Result<()> {
    rt.store.read(|db| {
        let task = db.get(id)?;
        require_editor(rt, &task)?;
        require_evidence(db, &task)?;
        verification::verify_task_version_current(
            context::current_source_version(&task),
            &context::source(db, &task)?.digest,
            version,
            digest,
        )
    })
}

#[cfg(test)]
pub(crate) fn check_editor_snapshot(
    rt: &crate::Runtime,
    task: &crate::store::Task,
) -> anyhow::Result<()> {
    require_source(
        rt,
        &task.id,
        context::current_source_version(task),
        &rt.store.read(|db| Ok(context::source(db, task)?.digest))?,
    )
}

/// Rejection takes this same task lock. Hold it across the final state check
/// and individual write, leaving model turns and remote reads interruptible.
fn mutation_guard(
    rt: &crate::Runtime,
    id: &str,
    version: i64,
    digest: &str,
) -> anyhow::Result<crate::store::TaskLock> {
    let guard = rt.store.lock(id)?;
    require_source(rt, id, version, digest)?;
    Ok(guard)
}
