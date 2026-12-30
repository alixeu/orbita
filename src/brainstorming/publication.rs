//! An operator may authorize publication of the exact version they approve.

mod snapshot;

pub(super) use snapshot::baseline_markdown;
use std::path::Path;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::{bundle, export_files, version};
use crate::settings::{Settings, clean_path, reserved_git_path};
use crate::store::{StaleTask, Task};
use crate::workspace::DocumentOrigin;
use crate::{Runtime, string};

pub struct PublishTarget {
    directory: String,
    origin: String,
}

pub(super) fn repository_path(path: &str) -> Result<&str> {
    clean_path(path)?;
    ensure!(
        !reserved_git_path(path)
            && !path.contains([':', '`'])
            && !path.chars().any(char::is_control)
            && path.split('/').all(|part| part.len() <= 255),
        "Choose an ordinary document path inside the repository."
    );
    Ok(path)
}

fn destination(directory: &str, path: &str) -> Result<String> {
    let path = if directory == "." {
        path.to_owned()
    } else {
        format!("{directory}/{path}")
    };
    repository_path(&path)?;
    Ok(path)
}

impl PublishTarget {
    pub fn new(root: &Path, settings: &Settings, task: &Task, directory: &str) -> Result<Self> {
        let directory = if directory.trim() == "." {
            ".".to_owned()
        } else {
            repository_path(directory.trim().trim_end_matches('/'))?.to_owned()
        };
        let documents = bundle::Files::read(&task.data["brainstorm_documents"])?;
        for path in documents
            .entries
            .iter()
            .map(|(path, _)| *path)
            .chain(["decision.md"])
        {
            destination(&directory, path)?;
        }
        let origin = DocumentOrigin::load(root, settings.github.as_ref())?.identity;
        Ok(Self { directory, origin })
    }

    pub(super) fn request(self, task: &Task, digest: &str) -> Result<Value> {
        let version = version(task)?;
        let branch = format!("brainstorm/{}/{version}", task.id);
        Ok(
            json!({"directory":self.directory,"origin":self.origin,"branch":branch,
            "version":version,"digest":digest,"materials":[]}),
        )
    }
}

pub(super) fn git_hash_blob(root: &Path, bytes: &[u8], persist: bool) -> Result<String> {
    let mut command = crate::workspace::git_command(root, &["hash-object"]);
    if persist {
        command.arg("-w");
    }
    command.arg("--stdin");
    let output = crate::process::run(
        &mut command,
        Some(bytes),
        std::time::Duration::from_secs(60),
        4_000_000,
        None,
    )?;
    ensure!(
        output.status.success(),
        "Git hash-object failed: {}",
        crate::tail(&crate::process::diagnostic(&output), 2000)
    );
    let sha = std::str::from_utf8(&output.stdout)?.trim().to_owned();
    ensure!(
        crate::settings::valid_sha(&sha),
        "Invalid material blob SHA."
    );
    Ok(sha)
}

pub(super) fn run(rt: &Runtime, task: &Task, run_id: &str) -> Result<Task> {
    // Hold the task lock through the Git operations, outside a SQLite write transaction.
    let _guard = rt.store.lock(&task.id)?;
    rt.guard()?;
    ensure!(
        rt.store.read(|db| db.run_is_current(task, run_id))?,
        StaleTask(task.id.clone())
    );
    rt.store.read(|db| {
        super::review::require_current_evidence(db, task)?;
        db.brainstorm_approved_version(task, version(task)?)
    })?;
    let request = &task.data["brainstorm_publication"];
    let decision = &task.data["brainstorm_decision"];
    ensure!(
        decision["publication"] == *request
            && decision["version"] == request["version"]
            && decision["digest"] == request["digest"],
        "The document publication no longer matches the approved version."
    );
    let directory = string(request, "directory")?;
    if directory != "." {
        repository_path(directory)?;
    }
    let branch = string(request, "branch")?;
    let digest = string(request, "digest")?;
    let origin = DocumentOrigin::load(&rt.root, rt.settings.github.as_ref())?;
    ensure!(
        request["origin"] == origin.identity,
        "Origin or its document baseline setting changed since approval. Restore it before retrying."
    );
    let files = export_files(task, true)?
        .files
        .into_iter()
        .map(|(path, contents)| Ok((destination(directory, path)?, contents)))
        .collect::<Result<Vec<_>>>()?;
    let version = version(task)?;
    let message = format!(
        "Publish brainstorming\n\norbita-Task: {}\norbita-Brainstorm-Version: {version}\norbita-Brainstorm-Digest: {digest}",
        task.id
    );
    let mut checkout = task.clone();
    // The approved publication branch is separate from the task worktree.
    checkout.branch = branch.to_owned();
    let commit = rt.publish_documents(&origin, &checkout, &files, &message)?;
    let mut data = task.data.clone();
    data["brainstorm_publication"]["commit"] = json!(commit);
    data["action_error"] = Value::Null;
    let receipt = json!({"version":version,"branch":branch,"directory":directory,"commit":commit,"digest":digest});
    let done = rt.store.write(|db| {
        db.transition(
            task,
            "done",
            "brainstorm_published",
            data,
            receipt,
            Some(run_id),
            0,
        )
    })?;
    let _ = rt.cleanup_task_worktree(&done);
    Ok(done)
}
