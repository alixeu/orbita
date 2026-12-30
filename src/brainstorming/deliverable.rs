//! Local delivery is separate from archive approval and remote publication.
mod apply;
pub(crate) use apply::take_prior;
mod manifest;
#[cfg(test)]
mod tests;

use super::{authorize, bundle, records, review, version};
use crate::{
    Runtime, now,
    store::{Db, StaleTask, Task},
    string, workspace,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

fn targets(intent: &Value) -> Result<Vec<&str>> {
    let mut targets = Vec::new();
    if let Some(paths) = intent.get("paths") {
        for value in paths.as_array().context("paths must be an array.")? {
            let path = value.as_str().context("Expected a document path.")?;
            bundle::check_single_document_fields(path, "body")?;
            ensure!(
                !path.split('/').any(|p| p.eq_ignore_ascii_case(".loopllm")),
                "Reserved task path {path}."
            );
            targets.push(path);
        }
    }
    bundle::check_path_conflicts(targets.iter().copied())?;
    Ok(targets)
}

pub(super) fn validate_files(intent: &Value, files: &[(&str, &str)]) -> Result<()> {
    if intent.is_null() {
        return Ok(());
    }
    let paths = targets(intent)?;
    if paths.is_empty() && intent["kind"] == "draft_only" {
        return Ok(());
    }
    let expected: BTreeSet<_> = paths.iter().copied().collect();
    let actual: BTreeSet<_> = files.iter().map(|f| f.0).collect();
    ensure!(
        !expected.is_empty() && expected == actual,
        "Deliver exactly the authorized paths. Missing {:?}, unexpected {:?}.",
        expected.difference(&actual),
        actual.difference(&expected)
    );
    for &(path, text) in files {
        if super::inspection::markdown(path) {
            let body = text
                .lines()
                .map(str::trim)
                .filter(|line| {
                    !line.is_empty() && !line.starts_with('#') && !line.starts_with("<!--")
                })
                .collect::<Vec<_>>()
                .join(" ");
            ensure!(
                body.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_inclusive(['.', '!', '?'])
                    .any(|sentence| {
                        let line = sentence
                            .trim_start_matches(|c: char| !c.is_alphanumeric())
                            .to_ascii_lowercase();
                        ![
                            "todo",
                            "tbd",
                            "placeholder",
                            "coming soon",
                            "to be written",
                            "to be determined",
                        ]
                        .iter()
                        .any(|prefix| {
                            line.strip_prefix(prefix)
                                .is_some_and(|suffix| !suffix.starts_with(char::is_alphanumeric))
                        }) && line.chars().filter(|c| c.is_alphanumeric()).take(4).count() >= 4
                    }),
                "Missing document body at {path}."
            );
        }
    }
    Ok(())
}

fn current_request(spec: &Value) -> &Value {
    spec.get("original_request").unwrap_or(&spec["objective"])
}

pub(crate) fn require_current_direct_grant(task: &Task) -> Result<()> {
    let intent = &task.data["deliverable_intent"];
    ensure!(
        intent["kind"] == "direct_paths"
            && intent["scope"] == "task_worktree"
            && intent["revision"] == task.revision
            && intent["spec_digest"] == records::canonical_digest(&task.spec)
            && intent["request"] == *current_request(&task.spec)
            && task.data["deliverable_grant_digest"] == records::canonical_digest(intent)
            && !targets(intent)?.is_empty(),
        "Direct authorization is stale. Record a fresh grant for the current task revision."
    );
    Ok(())
}

impl Db<'_> {
    pub fn record_deliverable_intent(
        &self,
        task: &Task,
        mut intent: Value,
        actor: Value,
    ) -> Result<Task> {
        if actor["channel"] == "telegram" {
            ensure!(
                task.is_local_brainstorming()
                    && task.data["brainstorm_channel"] == "local"
                    && crate::positive_id(&actor["user_id"]).is_some()
                    && actor["chat_id"].is_i64()
                    && actor["update_id"].is_i64(),
                "Missing Telegram operator receipt."
            );
        } else {
            authorize(task, &actor)?;
        }
        let running: bool = self.scalar(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE task_id=? AND revision=? AND status='running')",
            (&task.id, task.revision),
        )?;
        ensure!(
            task.phase == "brainstorm_plan"
                && task.data["research_base"].is_null()
                && task.data["brainstorm_candidate"].is_null()
                && !running,
            "Set the delivery intent before work starts."
        );
        let kind = string(&intent, "kind")?;
        ensure!(
            matches!(kind, "draft_only" | "direct_paths" | "staged_apply"),
            "Expected draft_only, direct_paths or staged_apply."
        );
        let paths = targets(&intent)?;
        ensure!(
            kind == "draft_only" || !paths.is_empty(),
            "Original-path delivery requires an explicit path list."
        );
        let grants = manifest::grants(&intent)?;
        ensure!(
            grants.is_empty() || kind == "staged_apply",
            "Archive migration requires staged_apply."
        );
        ensure!(
            intent["scope"].is_null() || intent["scope"] == "task_worktree",
            "The main checkout cannot be a delivery target. Use the task worktree."
        );
        intent["scope"] = json!("task_worktree");
        let request = current_request(&task.spec);
        ensure!(
            intent["request"].is_null() || intent["request"] == *request,
            "The delivery request must match the current task specification."
        );
        intent["request"] = request.clone();
        intent["revision"] = json!(task.revision);
        intent["spec_digest"] = json!(records::canonical_digest(&task.spec));
        ensure!(
            crate::nonempty_text(&intent["request"]).is_some(),
            "Missing original request."
        );
        let record = json!({"actor":actor,"intent":intent,"version":version(task)?,"at":now()});
        self.patch_task(
            task,
            "brainstorm_plan",
            "deliverable_intent_recorded",
            json!({"deliverable_intent":intent,"deliverable_actor":actor,"deliverable_grant_digest":records::canonical_digest(&intent)}),
            record,
        )
    }
}

fn retention(db: &Db<'_>, task: &Task) -> Result<Value> {
    let value = workspace::retention_for_task(db.directory, task)?
        .context("Missing task workspace identity.")?;
    ensure!(
        value["root_task_id"] == task.id && value["registered"] == true && value["removed"] != true,
        "Delivery requires the current registered root workspace."
    );
    ensure!(
        value["inputs"].is_array(),
        "Missing workspace input manifest."
    );
    Ok(value)
}

fn path(db: &Db<'_>, task: &Task) -> Result<PathBuf> {
    let path = PathBuf::from(string(&retention(db, task)?, "path")?);
    ensure!(
        path.join(".git").symlink_metadata()?.is_file()
            && path.canonicalize()? == path
            && path.starts_with(db.directory.canonicalize()?.join("worktrees")),
        "Untrusted task worktree."
    );
    Ok(path)
}

pub(super) fn prepare(db: &Db<'_>, task: &Task, data: &mut Value) -> Result<&'static str> {
    let kind = data["deliverable_intent"]["kind"].clone();
    if !matches!(kind.as_str(), Some("direct_paths" | "staged_apply")) {
        return Ok("done");
    }
    if kind == "direct_paths" {
        require_current_direct_grant(task)?;
    }
    let mut delivered = task.clone();
    delivered.data = data.clone();
    // Db::save refreshes this same record at transition time. The caller's
    // snapshot can predate workspace registration on the first delivery.
    delivered.data["worktree_retention"] = retention(db, task)?;
    let preview = path(db, task)
        .and_then(|root| manifest::preview(&root, &delivered, &review::evidence_digest(db, task)?));
    data["apply_preview"] = match preview {
        Ok(value) => value,
        Err(err) if kind == "staged_apply" => {
            json!({"ready":false,"version":version(task)?,"candidate_id":data["work_state"]["candidate_id"],"missing":[format!("{err:#}")]})
        }
        Err(err) => return Err(err),
    };
    if kind == "direct_paths" {
        data["apply_authorization"] = authorization(
            &data["apply_preview"],
            "direct_paths",
            &data["deliverable_actor"],
        );
        db.event(
            "apply_authorized",
            data["apply_authorization"].clone(),
            Some(task),
            None,
        )?;
        return Ok("brainstorm_export");
    }
    Ok("done")
}

fn authorization(preview: &Value, action: &str, actor: &Value) -> Value {
    json!({"action":action,"scope":"task_worktree","version":preview["version"],"digest":preview["digest"],"candidate_id":preview["candidate_id"],"actor":actor,"at":now()})
}

pub fn preview_apply(db: &Db<'_>, task: &Task) -> Result<Value> {
    let mut preview = task.data["apply_preview"].clone();
    if preview.is_null() {
        preview = json!({"ready":false,"reason":"No local apply preview."})
    }
    if preview["ready"] == true
        && task.data["files_applied"].is_null()
        && let Err(err) = validate(db, task)
            .and_then(|()| manifest::check_scene(&path(db, task)?, &preview, false, false))
    {
        preview["ready"] = json!(false);
        preview["reason"] = json!(format!("{err:#}"));
    }
    Ok(
        json!({"preview":preview,"authorization":task.data["apply_authorization"],"files_applied":task.data["files_applied"],"note":"Archive approval never writes project paths. Confirm the preview digest to apply only in the task worktree."}),
    )
}

fn validate(db: &Db<'_>, task: &Task) -> Result<()> {
    super::verify_lineage(db, task)?;
    let data = &task.data;
    if data["deliverable_intent"]["kind"] == "direct_paths" {
        require_current_direct_grant(task)?;
    }
    let preview = &data["apply_preview"];
    ensure!(preview["ready"] == true, "The apply preview is not ready.");
    ensure!(
        preview["task_id"] == task.id && preview["revision"] == task.revision,
        "The preview belongs to a different task revision."
    );
    ensure!(
        preview["preserved_staging"] == data["previous_candidate_lineage"]["preserved_staging"],
        "The staging scope changed."
    );
    ensure!(
        preview["version"] == version(task)?,
        "Stale delivery version."
    );
    ensure!(
        preview["candidate_id"] == data["work_state"]["candidate_id"]
            && preview["candidate_digest"] == data["brainstorm_digest"],
        "The reviewed candidate changed."
    );
    ensure!(
        preview["intent"] == data["deliverable_intent"],
        "The delivery scope changed."
    );
    ensure!(
        preview["baseline"] == data["research_base"],
        "The delivery baseline changed."
    );
    ensure!(
        preview["inputs"] == data["worktree_retention"]["inputs"]
            && preview["inputs"] == retention(db, task)?["inputs"],
        "The authorized workspace inputs changed."
    );
    for input in crate::array_items(&preview["inputs"]) {
        let sha = string(input, "sha256")?;
        ensure!(
            sha.len() == 64 && crate::lower_hex(sha) && input["revision"] == task.revision,
            "Invalid authorized input identity."
        );
        let path = format!("workspace-inputs/{}/{}/{sha}", task.id, task.revision);
        let actual = manifest::current(db.directory, &path)?;
        ensure!(
            actual["sha256"] == sha,
            "Frozen workspace input changed: {}.",
            string(input, "path")?
        );
    }
    ensure!(
        preview["evidence"] == review::evidence_digest(db, task)?,
        "New evidence arrived after the preview."
    );
    ensure!(!db.pending_guidance(task)?, "Operator guidance is pending.");
    ensure!(
        data["brainstorm_publication"].is_null(),
        "Remote publication cannot authorize local apply."
    );
    ensure!(
        !workspace::current_root_rejection(task),
        "The root task was rejected."
    );
    let mut unsigned = preview.clone();
    unsigned.as_object_mut().unwrap().remove("digest");
    ensure!(
        preview["digest"] == records::canonical_digest(&unsigned),
        "Invalid apply preview digest."
    );
    db.require_delivery(task, None)?;
    review::require_current_evidence(db, task)?;
    validate_files(&data["deliverable_intent"], &task.brainstorm_documents()?)?;
    Ok(())
}

pub fn confirm_apply(db: &Db<'_>, task: &Task, actor: Value) -> Result<Task> {
    let current = db.get(&task.id)?;
    ensure!(
        current.generation == task.generation && current.revision == task.revision,
        StaleTask(task.id.clone())
    );
    current.require_current_workspace()?;
    let task = &current;
    if actor["channel"] == "telegram" {
        ensure!(
            task.is_local_brainstorming()
                && task.data["brainstorm_channel"] == "local"
                && crate::positive_id(&actor["user_id"]).is_some()
                && actor["chat_id"].is_i64()
                && actor["update_id"].is_i64(),
            "Missing Telegram operator."
        );
    } else {
        authorize(task, &actor)?;
    }
    let preview = &task.data["apply_preview"];
    ensure!(
        task.data["deliverable_intent"]["kind"] == "staged_apply"
            && actor["preview_digest"].is_string()
            && actor["preview_digest"] == preview["digest"],
        "Confirm the current staged preview digest."
    );
    if task.data["apply_authorization"]["digest"] == preview["digest"] {
        return Ok(task.clone());
    }
    ensure!(
        task.phase == "done" && task.data["brainstorm_decision"]["action"] != "reject",
        "No staged delivery awaiting confirmation."
    );
    validate(db, task)?;
    manifest::check_scene(&path(db, task)?, preview, false, false)?;
    let auth = authorization(preview, "confirm_apply", &actor);
    db.patch_task(
        task,
        "brainstorm_export",
        "apply_authorized",
        json!({"apply_authorization":auth}),
        auth,
    )
}

pub(super) fn run(rt: &Runtime, task: &Task, run: &str) -> Result<Task> {
    let _lock = rt.store.lock(&task.id)?;
    rt.ensure_running()?;
    let preview = &task.data["apply_preview"];
    let auth = &task.data["apply_authorization"];
    let root = rt.store.task_worktree_directory(task)?;
    let head = workspace::head_sha(&root, "HEAD")?.context("Missing task head.")?;
    let checkout = rt.task_worktree(task, &head)?;
    let dir: &Path = checkout.as_ref();
    ensure!(dir == root, "Unexpected delivery worktree.");
    rt.store.write(|db| {
        ensure!(db.run_is_current(task, run)?, StaleTask(task.id.clone()));
        validate(db, task)?;
        let (_, recorded) = db
            .authorization_receipt::<Value>(task, "apply_authorized")
            .context("Missing delivery authorization.")?;
        let action = match preview["intent"]["kind"].as_str() {
            Some("direct_paths") => "direct_paths",
            Some("staged_apply") => "confirm_apply",
            _ => bail!("Invalid delivery intent."),
        };
        ensure!(
            recorded == *auth
                && auth["action"] == action
                && auth["digest"] == preview["digest"]
                && auth["candidate_id"] == preview["candidate_id"]
                && auth["version"] == preview["version"],
            "Missing current apply authorization."
        );
        let commit = apply::execute(rt, task, dir, preview)?;
        let receipt = json!({
            "commit":commit, "tree":preview["tree"], "candidate_id":preview["candidate_id"],
            "digest":preview["digest"], "version":preview["version"],
            "candidate_digest":preview["candidate_digest"], "baseline":preview["baseline"],
            "action":action, "at":now()
        });
        let mut data = task.data.clone();
        data["files_applied"] = receipt.clone();
        data["candidate"] = json!(commit);
        data["brainstorm_prompt"] = Value::Null;
        data["action_error"] = Value::Null;
        db.transition(task, "done", "files_applied", data, receipt, Some(run), 0)
    })
}
