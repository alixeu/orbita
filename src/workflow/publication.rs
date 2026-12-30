//! A required publication is a wait on an already reviewed local delivery.
//! Only the editor writes to GitHub. Recovery consumes its durable read-backs.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::settings::Settings;
use crate::store::{Db, Task, TaskMode};
use crate::{Runtime, brainstorming, engine, github_editor, workspace};

pub(crate) fn destination(settings: &Settings) -> Value {
    let editor = &settings.github_editor;
    json!({"repository":editor.repository(), "ideas_category_id":editor.ideas_category_id()})
}

/// Editor settings are outside the project policy digest. A live runtime can
/// outlast a change to either the repository or the discussion category.
pub(crate) fn require_destination(rt: &Runtime, task: &Task) -> Result<()> {
    if task.data["require_publication"] != true {
        return Ok(());
    }
    let frozen = &task.data["publication_destination"];
    let current = Settings::load(&rt.root, &rt.store.directory)?;
    ensure!(
        current.github_editor.enabled
            && rt.settings.github_editor.enabled
            && *frozen == destination(&rt.settings)
            && *frozen == destination(&current),
        "Task {} requires its original GitHub Editor destination with github_editor.enabled = true.",
        task.id
    );
    Ok(())
}

fn required(task: &Task) -> bool {
    let data = &task.data;
    task.parent_id.is_none()
        && workspace::root_task_id(task) == task.id
        && data.get("agent_workflow").is_some()
        && data["require_publication"] == true
}

pub(crate) fn waiting(task: &Task) -> bool {
    let data = &task.data;
    task.phase == "waiting" && data["waiting"]["kind"] == "publication" && required(task)
}

#[derive(Debug)]
struct Pending;

impl std::fmt::Display for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Waiting for verified GitHub publication of the current delivery.")
    }
}
impl std::error::Error for Pending {}

/// Enter the wait before checking receipts. The transition that stores the
/// final candidate also appends its delivery event, *after* Db::save.
pub(crate) fn delivery_phase<'a>(
    db: &Db<'_>,
    task: &Task,
    phase: &'a str,
    next: &mut Value,
) -> Result<&'a str> {
    if !required(task) {
        return Ok(phase);
    }
    if phase != "done" {
        if waiting(task) && phase != "waiting" && next["waiting"]["kind"] == "publication" {
            next.as_object_mut().unwrap().remove("waiting");
        }
        return Ok(phase);
    }
    if !waiting(task) || task.data != *next {
        next["waiting"] = json!({"kind":"publication", "resume":"done"});
        return Ok("waiting");
    }
    ensure!(
        github_editor::eligible_root(task) && !db.pending_guidance(task)? && verified(db, task)?,
        Pending
    );
    // The task and the evidence may have diverged even if the editor cursor
    // hasn't advanced (e.g. amended evidence on an approved design).
    if let Err(error) = current_delivery(db, task) {
        if crate::store::is_database_error(&error) {
            return Err(error);
        }
        return Err(error.context(Pending));
    }
    next.as_object_mut().unwrap().remove("waiting");
    Ok("done")
}

pub(crate) fn current_delivery(db: &Db<'_>, task: &Task) -> Result<()> {
    match task.mode {
        TaskMode::Brainstorming => {
            db.require_delivery(task, None)?;
            brainstorming::review::require_current_evidence(db, task)
        }
        TaskMode::Development => {
            engine::review::require_approval(db, task, crate::string(&task.data, "policy")?)
        }
    }
}

fn verified(db: &Db<'_>, task: &Task) -> Result<bool> {
    let facts = github_editor::delivery_facts(db, task)?;
    let verified = &facts["current_verified"];
    if !verified.is_object() || facts["event_id"] != facts["confirmed_event_id"] {
        return Ok(false);
    }
    // A bare verified_at (including at event zero) doesn't certify comments.
    // journal::complete commits the cursor only after checking every reply.
    let target = crate::string(&facts, "target")?;
    let cursor = db.meta(&format!("editor_progress:{}:{target}", task.id))?;
    let journal = db.meta(&format!("editor_journal:{}:{target}", task.id))?;
    let Some(record) = db.verified_publication_exact(
        &task.id,
        target,
        github_editor::context::current_source_version(task),
        crate::string(verified, "source_digest")?,
    )?
    else {
        return Ok(false);
    };
    Ok(cursor == db.meta(&format!("editor_receipt:{}", record.id))?
        && journal["repository"] == record.repository
        && task.data["publication_destination"]["repository"] == record.repository
        && task.data["publication_destination"]["ideas_category_id"].is_string()
        && cursor["revision"] == task.revision
        && cursor["event_id"] == facts["event_id"]
        && cursor["source_version"] == verified["source_version"]
        && cursor["source_digest"] == verified["source_digest"]
        && cursor["publication_digest"] == verified["publication_digest"]
        && journal["complete"] == true
        && journal["source_digest"] == verified["source_digest"]
        && journal["main"] == cursor["main"]
        && journal["main"]["id"] == verified["remote_id"]
        && journal["main"]["verified_at"].is_i64()
        && journal["comments"] == cursor["comments"]
        && journal["comments"]
            .as_object()
            .is_some_and(|comments| comments.values().all(|c| c["verified_at"].is_i64())))
}

impl Runtime {
    /// Works after a crash between editor commit and task settlement. Never
    /// starts an editor, claims a job or executes an external operation.
    pub(crate) fn recover_required_publications(&self) -> Result<bool> {
        if self.settings.github_editor.repository().is_none() || self.stopped() {
            return Ok(false);
        }
        let pending = self.store.read(|db| {
            db.column::<String>(
                "SELECT id FROM tasks WHERE parent_id IS NULL AND phase='waiting'
                 AND json_extract(data,'$.waiting.kind')='publication'
                 AND json_type(data,'$.require_publication')='true'
                 AND EXISTS (SELECT 1 FROM github_publications p WHERE p.task_id=tasks.id
                             AND p.verified_at IS NOT NULL) ORDER BY rowid",
                [],
            )
        })?;
        let mut progressed = false;
        for id in pending {
            if self.stopped() {
                break;
            }
            progressed |= self.recover_required_publication(&id)?;
        }
        Ok(progressed)
    }

    pub(crate) fn recover_required_publication(&self, id: &str) -> Result<bool> {
        let result = self.store.update(id, |db| {
            let task = db.get(id)?;
            let data = &task.data;
            if self.stopped()
                || !waiting(&task)
                || !github_editor::eligible_root(&task)
                || self.validate_workflow(&task).is_err()
                || (task.mode.is_development() && data["policy"] != self.settings.policy)
            {
                return Ok(false);
            }
            let target = github_editor::context::recommended_target(&task).as_str();
            let journal = db.meta(&format!("editor_journal:{id}:{target}"))?;
            if journal["complete"] != true
                || journal["repository"] != data["publication_destination"]["repository"]
                || require_destination(self, &task).is_err()
            {
                return Ok(false);
            }
            let done = db.transition(
                &task,
                "done",
                "publication_verified",
                Value::Null,
                json!({"target":target,"source_digest":journal["source_digest"]}),
                None,
                0,
            )?;
            Ok(done.terminal())
        });
        match result {
            Err(error) if error.is::<Pending>() => Ok(false),
            result => result,
        }
    }
}

#[cfg(test)]
mod tests;
