//! Bind each direct session to its live grant and authenticated destination bytes.
use super::*;
use crate::settings;
use crate::workspace::{git_bytes, head_sha, regular_or_deleted, retention_for_task};
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn current(root: &Path, name: &str) -> Result<Value> {
    settings::clean_path(name)?;
    ensure!(
        !settings::reserved_git_path(name)
            && !name
                .split('/')
                .any(|part| part.eq_ignore_ascii_case(".loopllm")),
        "Reserved destination: {name}"
    );
    regular_or_deleted(root, name)?;
    let Some(mut file) =
        crate::state::optional_file(crate::state::open_nofollow(&root.join(name)))?
    else {
        return Ok(Value::Null);
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "Unsafe direct destination: {name}"
    );
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    Ok(json!(format!("{:x}", hash.finalize())))
}

fn grant(rt: &Runtime, owner: &Task, root: &Path) -> Result<Value> {
    crate::brainstorming::require_current_direct_grant(owner)?;
    let live = rt.store.get(&owner.id)?;
    crate::brainstorming::require_current_direct_grant(&live)?;
    let intent = &live.data["deliverable_intent"];
    ensure!(
        live.revision == owner.revision
            && live.generation == owner.generation
            && live.spec == owner.spec
            && intent == &owner.data["deliverable_intent"]
            && intent["scope"] == "task_worktree",
        "Direct authorization changed. Review the current request."
    );
    let (event_id, receipt) = rt
        .store
        .read(|db| db.authorization_receipt::<String>(&live, "deliverable_intent_recorded"))?;
    let receipt: Value = serde_json::from_str(&receipt)?;
    ensure!(
        receipt["intent"] == *intent && receipt["actor"] == live.data["deliverable_actor"],
        "Direct authorization does not match its operator receipt."
    );
    let record = retention_for_task(&rt.store.directory, &live)?
        .context("Missing direct workspace identity.")?;
    let head = head_sha(root, "HEAD")?.context("Direct delivery needs a committed baseline.")?;
    ensure!(
        record["available"] == true
            && record["path"] == json!(root)
            && record["head_sha"] == head
            && record["base_sha"] == head
            && live.data["research_base"]
                .as_str()
                .is_none_or(|base| base == head),
        "Direct destination baseline changed. Preserving the workspace."
    );
    crate::workspace::verify_visible_index(root)?;
    ensure!(
        git_bytes(
            root,
            &["diff-index", "--cached", "--raw", "-z", &head, "--"]
        )?
        .is_empty(),
        "Direct workspace has staged changes. Preserving the index."
    );
    let archive = rt
        .store
        .directory
        .join("workspace-artifacts")
        .join(&live.id);
    crate::store::private_directory(&archive)?;
    Ok(json!({
        "task":live.id, "revision":live.revision, "generation":live.generation,
        "spec":live.spec, "intent":intent, "receipt":event_id,
        "digest":live.data["deliverable_grant_digest"], "head":head,
        "db":rt.store.path, "archive":archive
    }))
}

pub(super) fn prepare(rt: &Runtime, task: &Task, root: &Path, docs: &[Value]) -> Result<Value> {
    let mut guard = grant(rt, task, root)?;
    let managed = rt.store.read(|db| {
        candidates::managed_candidate_hashes(db, task, candidates::CandidateUse::Direct)
    })?;
    let mut files = serde_json::Map::new();
    for path in crate::array_items(&guard["intent"]["paths"]) {
        let name = path.as_str().context("Invalid direct destination.")?;
        let actual = current(root, name)?;
        let entry = git_bytes(
            root,
            &[
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                crate::string(&guard, "head")?,
                "--",
                name,
            ],
        )?;
        let baseline = if entry.is_empty() {
            Value::Null
        } else {
            let (meta, raw) = std::str::from_utf8(&entry)?
                .split_once('\t')
                .context("Invalid Git entry.")?;
            ensure!(
                raw.strip_suffix('\0') == Some(name)
                    && (meta.starts_with("100644 blob ") || meta.starts_with("100755 blob ")),
                "Unsafe baseline entry: {name}"
            );
            let oid = meta.split_whitespace().last().context("Missing blob.")?;
            json!(digest(&git_bytes(root, &["cat-file", "blob", oid])?))
        };
        let restored = docs
            .iter()
            .find(|doc| doc["path"] == name)
            .map(|doc| crate::string(doc, "text").map(|text| json!(digest(text.as_bytes()))))
            .transpose()?;
        let known = managed
            .get(name)
            .is_some_and(|hash| actual.as_str() == Some(hash.as_str()));
        ensure!(
            actual == baseline || known || restored.as_ref() == Some(&actual),
            "Direct destination {name} differs from the authorized baseline and saved candidate. Existing edits were preserved. Resolve them before retrying."
        );
        files.insert(name.to_owned(), restored.unwrap_or(actual));
    }
    ensure!(
        !files.is_empty()
            && docs.iter().all(|doc| doc["path"]
                .as_str()
                .is_some_and(|path| files.contains_key(path))),
        "Missing or mismatched direct path grant."
    );
    guard["files"] = Value::Object(files);
    Ok(guard)
}

fn verify_grant(rt: &Runtime, root: &Path, guard: &Value) -> Result<()> {
    let live = rt.store.get(crate::string(guard, "task")?)?;
    let mut expected = grant(rt, &live, root)?;
    expected["files"] = guard["files"].clone();
    ensure!(expected == *guard, "The direct grant changed.");
    Ok(())
}

pub(super) fn verify_settlement(rt: &Runtime, root: &Path, guard: &Value) -> Result<()> {
    verify_grant(rt, root, guard)?;
    // Native tools can replace files. Verify final destination types again
    // before collecting bytes. The delivery manifest checks the exact path set.
    for name in guard["files"]
        .as_object()
        .context("Missing direct destinations.")?
        .keys()
    {
        current(root, name)?;
    }
    Ok(())
}

pub(super) fn verify_launch(rt: &Runtime, root: &Path, guard: &Value) -> Result<()> {
    verify_grant(rt, root, guard)?;
    for (name, hash) in guard["files"]
        .as_object()
        .context("Missing direct destination hashes.")?
    {
        ensure!(
            current(root, name)? == *hash,
            "Direct destination {name} changed before launch. Preserved local edits."
        );
    }
    Ok(())
}
