use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use orbita::{
    pi::sessions::display_text,
    settings,
    store::{Store, Task},
    workflow::{repair, results},
};

use super::{Git, MAX_DIFF, Review, read_regular};

pub(super) fn inspect(
    git: &Git<'_>,
    id: &str,
    catalog: &Path,
    candidate: Option<(i64, &str)>,
) -> Result<Review> {
    ensure!(valid_id(id), "Select a full task ID.");
    let task = load_task(git, id, catalog).context("Cannot read the selected task.")?;
    let (branch_ref, owner_ref, base) = repair::review_binding(&task)?;
    if let Some((revision, head)) = candidate {
        ensure!(
            task.revision == revision
                && task
                    .data
                    .get("candidate")
                    .and_then(serde_json::Value::as_str)
                    == Some(head),
            "该历史提交没有可核对的当前分支绑定。"
        );
    }
    let branch = branch_ref
        .strip_prefix("refs/heads/")
        .context("Invalid task branch ref.")?
        .to_owned();
    let head = git
        .reference(&branch_ref)
        .context("The task branch is unavailable locally.")?;
    ensure!(
        candidate.is_none_or(|(_, expected)| head == expected),
        "工作分支已变更，不能作为此版本的证据。"
    );
    let owner = git
        .reference(&owner_ref)
        .context("The task has no local ownership checkpoint.")?;
    ensure!(
        head == owner,
        "The task branch has moved outside the runtime."
    );
    git.text(&["merge-base", "--is-ancestor", &base, &head])
        .context("The saved baseline is unavailable or unrelated to the task branch.")?;
    Ok(Review {
        task_id: Some(id.to_owned()),
        branch,
        files: git.diff(&[&base, &head])?,
        evidence: evidence(&task, &base, &head)?,
        base,
    })
}

impl Git<'_> {
    fn reference(&self, reference: &str) -> Result<String> {
        let sha = self.text(&["show-ref", "--verify", "--hash", reference])?;
        ensure!(settings::valid_sha(&sha), "Invalid local checkpoint.");
        Ok(sha)
    }
}

fn valid_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

// Runtime::open and Store::open initialize state. Resolve only existing
// checkout markers, then use Store's read-only SQLite transaction.
fn load_task(git: &Git<'_>, id: &str, catalog: &Path) -> Result<Task> {
    let git_dir = git.text(&["rev-parse", "--absolute-git-dir"])?;
    let common = git.text(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    ensure!(git_dir == common, "Task review requires the main checkout.");
    let marker = String::from_utf8(read_regular(&Path::new(&git_dir).join("pi-loop-id"), 32)?)?;
    ensure!(valid_id(&marker), "Invalid project marker.");
    ensure!(
        catalog.canonicalize()? == catalog,
        "Invalid project catalog."
    );
    let mut found = None;
    for entry in fs::read_dir(catalog)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let directory = entry.path();
        let path = directory.join("pi-loop-id");
        if path.try_exists()? && read_regular(&path, 32)? == marker.as_bytes() {
            ensure!(found.is_none(), "Duplicate project marker.");
            found = Some(directory);
        }
    }
    let directory = found.context("No existing task store for this repository.")?;
    let path = directory.join("state.sqlite3");
    ensure!(path.symlink_metadata()?.is_file(), "Invalid task database.");
    for name in [
        "state.sqlite3-wal",
        "state.sqlite3-shm",
        "state.sqlite3-journal",
    ] {
        let sidecar = directory.join(name);
        if let Ok(metadata) = sidecar.symlink_metadata() {
            ensure!(metadata.is_file(), "Invalid task database sidecar.");
        }
    }
    Store { directory, path }.read(|db| {
        ensure!(
            db.meta("project_root")?.as_str().map(Path::new) == Some(git.root),
            "The task store belongs to another checkout."
        );
        let bytes: i64 = db.query_row(
            "SELECT length(CAST(data AS BLOB)) + length(CAST(spec AS BLOB)) FROM tasks WHERE id=?",
            [id],
            |row| row.get(0),
        ).context("Missing task in this project.")?;
        ensure!(bytes <= 16 * 1024 * 1024, "Task snapshot is too large.");
        db.get(id)
    })
}

fn evidence(task: &Task, base: &str, head: &str) -> Result<String> {
    let data = &task.data;
    let mut text = format!("Revision {} · {head}", task.revision);
    if let Some(objective) = task.spec["objective"].as_str() {
        text.push_str(&format!("\n\n{objective}"));
    }
    let draft = results::review_evidence(task)?;
    if !draft.is_empty() {
        text.push_str("\n\n");
        text.push_str(&draft);
    }
    for key in ["review", "validation"] {
        let receipt = &data[key];
        if receipt["revision"] != task.revision
            || receipt["base"] != base
            || receipt["head"] != head
        {
            continue;
        }
        if let Some(summary) = receipt["summary"].as_str() {
            text.push_str(&format!("\n\n{key}\n{summary}"));
        }
        if let Some(checks) = receipt["checks"].as_object() {
            for (name, check) in checks {
                if let Some(exit) = check["exit"].as_i64() {
                    text.push_str(&format!("\n{name} · exit {exit}"));
                }
            }
        }
    }
    let mut text = display_text(&text);
    if text.len() > MAX_DIFF {
        text.truncate(text.floor_char_boundary(MAX_DIFF - 32));
        text.push_str("\n[Evidence truncated]");
    }
    Ok(text)
}
