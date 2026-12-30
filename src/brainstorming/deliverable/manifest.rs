//! Freeze source membership before mapping any archive destinations. Build the
//! exact proposed tree in a private Git index, leaving HEAD and the real index alone.
use super::super::{
    inspection,
    publication::{git_hash_blob, repository_path},
    records, version,
};
use crate::{
    store::Task,
    string,
    workspace::{git_bytes, git_text},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(super) fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn beneath(path: &str, dir: &str) -> bool {
    Path::new(path).starts_with(dir)
}
fn active(path: &str, dir: &str) -> bool {
    beneath(path, dir) && !path.split('/').any(|s| s.eq_ignore_ascii_case("archive"))
}

pub(super) fn grants(intent: &Value) -> Result<Vec<(&str, &str)>> {
    let Some(value) = intent.get("archive") else {
        return Ok(Vec::new());
    };
    let mut pairs = Vec::new();
    let mut names = BTreeSet::new();
    let mut nested_version = None;
    for item in value
        .as_array()
        .context("archive requires a list of {from,to} pairs.")?
    {
        let from = repository_path(string(item, "from")?)?;
        let to = repository_path(string(item, "to")?)?;
        for dir in [from, to] {
            ensure!(
                !dir.split('/').any(|s| s.eq_ignore_ascii_case(".loopllm"))
                    && names.insert(dir.to_lowercase()),
                "Duplicate or reserved archive path {dir}."
            );
        }
        ensure!(
            !from.split('/').any(|s| s.eq_ignore_ascii_case("archive")),
            "Historical archives are read-only."
        );
        pairs.push((from, to));
    }
    for &(from, to) in &pairs {
        for &(other, dest) in &pairs {
            if other != from {
                ensure!(
                    !beneath(&from.to_lowercase(), &other.to_lowercase())
                        && !beneath(&to.to_lowercase(), &dest.to_lowercase()),
                    "Overlapping archive directories."
                );
            }
            ensure!(
                !beneath(&other.to_lowercase(), &to.to_lowercase()),
                "Archive cycle or overlap at {to}."
            );
            if beneath(&to.to_lowercase(), &other.to_lowercase()) {
                let parts: Vec<_> = to.split('/').collect();
                ensure!(
                    other == "docs/grilling"
                        && matches!(from, "docs/design" | "docs/grilling")
                        && parts.len() == 5
                        && to.starts_with("docs/grilling/archive/")
                        && parts[4] == from.trim_start_matches("docs/")
                        && nested_version.is_none_or(|v| v == parts[3]),
                    "Only one-way versioned design/grilling archival may be nested."
                );
                nested_version = Some(parts[3]);
            }
        }
        for path in super::targets(intent)? {
            ensure!(
                !beneath(&path.to_lowercase(), &to.to_lowercase())
                    && !beneath(&to.to_lowercase(), &path.to_lowercase())
                    && !path.split('/').any(|s| s.eq_ignore_ascii_case("archive")),
                "Output overlaps an archive at {path}."
            );
        }
    }
    Ok(pairs)
}

pub(super) fn safe(root: &Path, path: &str) -> Result<PathBuf> {
    repository_path(path)?;
    let mut dest = root.to_owned();
    for part in path.split('/') {
        dest.push(part);
        match dest.symlink_metadata() {
            Ok(meta) => ensure!(
                !meta.is_symlink(),
                "Symlink is not safe to migrate: {path}."
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(root.join(path))
}

pub(super) fn current(root: &Path, path: &str) -> Result<Value> {
    let dest = safe(root, path)?;
    match fs::symlink_metadata(&dest) {
        Ok(meta) => {
            ensure!(meta.is_file(), "Expected a regular file at {path}.");
            Ok(
                json!({"sha256":sha(&fs::read(&dest)?),"mode":if meta.permissions().mode()&0o111!=0 {"100755"}else{"100644"}}),
            )
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(e.into()),
    }
}

fn index(root: &Path, index: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<String> {
    let mut cmd = crate::workspace::git_command(root, args);
    cmd.env("GIT_INDEX_FILE", index);
    let out = crate::process::run(
        &mut cmd,
        stdin,
        std::time::Duration::from_secs(60),
        16_000_000,
        None,
    )?;
    ensure!(
        out.status.success(),
        "Git index operation failed: {}",
        crate::process::diagnostic(&out)
    );
    Ok(String::from_utf8(out.stdout)?
        .trim_end_matches('\n')
        .to_owned())
}

fn snapshot(root: &Path, base: &str) -> Result<BTreeMap<String, (String, String)>> {
    let mut files = BTreeMap::new();
    for item in git_text(root, &["ls-tree", "-rz", base])?.split_terminator('\0') {
        let (header, path) = item.split_once('\t').context("Malformed tree entry.")?;
        let mut fields = header.split_whitespace();
        let mode = fields.next().context("Missing file mode.")?;
        let oid = fields.nth(1).context("Missing file object.")?;
        files.insert(path.to_owned(), (mode.into(), oid.into()));
    }
    Ok(files)
}

fn binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

pub(super) fn preview(root: &Path, task: &Task, evidence: &str) -> Result<Value> {
    let data = &task.data;
    let intent = &data["deliverable_intent"];
    let base = string(data, "research_base")?;
    ensure!(
        crate::settings::valid_sha(base) && git_text(root, &["rev-parse", "HEAD"])? == base,
        "Task baseline has changed."
    );
    let files = task.brainstorm_documents()?;
    super::validate_files(intent, &files)?;
    let originals = snapshot(root, base)?;
    let mut writes = BTreeMap::new();
    let mut archive = Vec::new();
    let mut old_han = 0;
    let mut old_docs = 0;
    let mut sources = BTreeSet::new();
    let mut links = BTreeMap::new();
    let grants = grants(intent)?;
    let mut excluded = Vec::new();
    for &(from, to) in &grants {
        ensure!(
            safe(root, to)?.symlink_metadata().is_err(),
            "Archive destination already exists: {to}."
        );
        let mut count = 0;
        for (source, (mode, blob)) in &originals {
            if !beneath(source, from) {
                continue;
            }
            if !active(source, from) {
                excluded.push(source);
                continue;
            }
            let suffix = source
                .strip_prefix(&format!("{from}/"))
                .context("Archive source must be a directory.")?;
            let target = format!("{to}/{suffix}");
            ensure!(
                matches!(mode.as_str(), "100644" | "100755"),
                "Unsupported archive source {source} (mode {mode})."
            );
            let bytes = fs::read(safe(root, source)?)
                .with_context(|| format!("Unreadable source {source}."))?;
            ensure!(
                git_hash_blob(root, &bytes, false)? == *blob,
                "Source changed: {source}."
            );
            ensure!(
                current(root, &target)?.is_null(),
                "Archive collision at {target}."
            );
            let hash = sha(&bytes);
            let entry = json!({"mode":mode,"sha256":hash,"blob":blob});
            ensure!(writes.insert(target.clone(),json!({"action":"archive","source":source,"after":entry,"binary":binary(&bytes)})).is_none(),"Duplicate archive destination.");
            archive.push(json!({"source":source,"path":target,"sha256":hash,"bytes":bytes.len(),"binary":binary(&bytes)}));
            if inspection::markdown(source) && !binary(&bytes) {
                old_docs += 1;
                old_han += inspection::count_han(std::str::from_utf8(&bytes)?);
            }
            sources.insert(source.clone());
            count += 1;
        }
        ensure!(count > 0, "No tracked archive sources under {from}.");
    }
    for source in &sources {
        writes.insert(source.clone(), json!({"action":"delete","after":null}));
    }
    let mut docs = Vec::new();
    let mut new_han = 0;
    let mut new_docs = 0;
    for (path, text) in files {
        let blob = git_hash_blob(root, text.as_bytes(), true)?;
        let mode = originals.get(path).map_or("100644", |e| e.0.as_str());
        ensure!(
            mode == "100644" || mode == "100755",
            "Unsupported original file at {path}."
        );
        let action = match originals.get(path) {
            None => "add",
            Some((_, prior)) if prior == &blob => "retain",
            _ => "replace",
        };
        let hash = sha(text.as_bytes());
        writes.insert(
            path.into(),
            json!({"action":action,"after":{"mode":mode,"blob":blob,"sha256":hash}}),
        );
        if inspection::markdown(path) {
            new_docs += 1;
            new_han += inspection::count_han(text);
        }
        docs.push(json!({"path":path,"text":text}));
    }
    super::super::bundle::check_path_conflicts(writes.keys().map(String::as_str))?;
    let mut operations = String::new();
    let mut paths = Vec::new();
    for (path, mut row) in writes {
        repository_path(&path)?;
        if let Some((mode, oid)) = originals.get(&path) {
            let bytes = git_bytes(root, &["cat-file", "blob", oid])?;
            row["before"] = json!({"mode":mode,"blob":oid,"sha256":sha(&bytes)});
            row["before_sha256"] = row["before"]["sha256"].clone();
            if grants.is_empty() && inspection::markdown(&path) && !binary(&bytes) {
                old_docs += 1;
                old_han += inspection::count_han(std::str::from_utf8(&bytes)?);
            }
        }
        row["path"] = json!(path);
        if intent["kind"] == "direct_paths" {
            let initial = current(root, &path)?;
            ensure!(
                matches(&initial, &row["before"]) || matches(&initial, &row["after"]),
                "Unexpected direct file bytes at {path}."
            );
            row["initial"] = initial;
        }
        if row["after"].is_null() {
            operations.push_str(&format!("0 {}\t{path}\0", "0".repeat(base.len())))
        } else {
            row["sha256"] = row["after"]["sha256"].clone();
            operations.push_str(&format!(
                "{} {}\t{path}\0",
                string(&row["after"], "mode")?,
                string(&row["after"], "blob")?
            ));
        }
        paths.push(row);
    }
    let tmp = tempfile::tempdir()?;
    let idx = tmp.path().join("index");
    index(root, &idx, &["read-tree", base], None)?;
    index(
        root,
        &idx,
        &["update-index", "-z", "--index-info"],
        Some(operations.as_bytes()),
    )?;
    let tree = index(root, &idx, &["write-tree"], None)?;
    let base_tree = git_text(root, &["rev-parse", &format!("{base}^{{tree}}")])?;
    ensure!(base_tree != tree, "There are no project changes to apply.");
    let diff = git_bytes(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            base,
            &tree,
            "--",
        ],
    )?;
    let anchors = inspection::anchor_targets(&docs);
    for (path, (mode, blob)) in snapshot(root, &tree)? {
        if mode == "120000" || mode == "160000" {
            continue;
        }
        let text = if anchors.contains(&path) {
            String::from_utf8(git_bytes(root, &["cat-file", "blob", &blob])?).unwrap_or_default()
        } else {
            String::new()
        };
        links.insert(path, text);
    }
    let mut report = inspection::inspect(&docs, &links);
    let mut baseline = super::super::publication::baseline_markdown(root, base)?;
    for (path, (mode, _)) in &originals {
        if !matches!(mode.as_str(), "100644" | "100755") {
            continue;
        }
        ensure!(
            !inspection::markdown(path) || baseline.contains_key(path),
            "Cannot verify inbound links from {path}."
        );
        baseline.entry(path.clone()).or_default();
    }
    let (count, inbound) = inspection::migration_inbound(&baseline, &links, &docs);
    ensure!(
        count == 0,
        "Migration breaks {count} inbound links from preserved files: {}",
        json!(inbound)
    );
    report["broken_inbound_count"] = json!(count);
    report["broken_inbound_links"] = json!(inbound);
    ensure!(
        report["broken_link_count"] == 0,
        "Broken links in final tree: {}",
        report["broken_links"]
    );
    let mut value = json!({"ready":true,"task_id":task.id,"revision":task.revision,"inputs":data["worktree_retention"]["inputs"],"version":version(task)?,"baseline":base,"base_tree":base_tree,"tree":tree,"intent":intent,"evidence":evidence,"candidate_id":data["work_state"]["candidate_id"],"candidate_digest":data["brainstorm_digest"],"paths":paths,"archive":archive,"preserved":excluded,"missing":[],"diff":String::from_utf8_lossy(&diff),"checks":report,"totals":{"scope":"Active Markdown documents and this migration's archived Markdown documents. Han counts use Unicode Han characters.","old":{"documents":old_docs,"han":old_han},"new":{"documents":new_docs,"han":new_han},"including_archive":{"documents":new_docs+if grants.is_empty(){0}else{old_docs},"han":new_han+if grants.is_empty(){0}else{old_han}}}});
    // Preserve only receipt-backed drafts. Legacy direct previews use names relative to the shared staging root.
    if data["previous_candidate_lineage"]["preserved_staging"].is_object() {
        value["preserved_staging"] =
            data["previous_candidate_lineage"]["preserved_staging"].clone();
    } else if intent["kind"] == "direct_paths"
        && data["previous_candidate_lineage"]["staged"].is_object()
    {
        value["retired_staging"] = data["previous_candidate_lineage"]["staged"].clone();
    }
    check_scene(root, &value, false, false)?;
    value["digest"] = json!(records::canonical_digest(&value));
    Ok(value)
}

pub(super) fn matches(current: &Value, entry: &Value) -> bool {
    current.is_null() == entry.is_null()
        && current["sha256"] == entry["sha256"]
        && current["mode"] == entry["mode"]
}

pub(super) fn staging_prefix(preview: &Value) -> Result<String> {
    let revision = if preview["preserved_staging"].is_object() {
        Some(
            preview["revision"]
                .as_i64()
                .context("Invalid staging revision.")?,
        )
    } else {
        None
    };
    Ok(format!("{}/", crate::brainstorming::staging_root(revision)))
}

pub(super) fn check_scene(
    root: &Path,
    preview: &Value,
    resuming: bool,
    finished: bool,
) -> Result<()> {
    let branch = format!("refs/heads/loop-task/{}", string(preview, "task_id")?);
    ensure!(
        git_text(root, &["symbolic-ref", "HEAD"])? == branch,
        "Unexpected task branch."
    );
    if !resuming {
        ensure!(
            preview["baseline"] == git_text(root, &["rev-parse", "HEAD"])?,
            "Stale task baseline."
        );
    }
    // write-tree may refresh the real index. Preview and confirmation must be read-only.
    let clean_index = |tree: &str| {
        git_bytes(
            root,
            &[
                "diff-index",
                "--cached",
                "--quiet",
                "--no-ext-diff",
                tree,
                "--",
            ],
        )
        .is_ok()
    };
    ensure!(
        clean_index(string(preview, "base_tree")?)
            || (resuming && clean_index(string(preview, "tree")?)),
        "Task index contains foreign edits."
    );
    let staging = staging_prefix(preview)?;
    let mut allowed = BTreeSet::new();
    let direct = preview["intent"]["kind"] == "direct_paths";
    let mut changed = Vec::new();
    for row in crate::array_items(&preview["paths"]) {
        let path = string(row, "path")?;
        allowed.insert(path);
        let actual = current(root, path)?;
        let before = matches(&actual, &row["before"]);
        let after = matches(&actual, &row["after"]);
        if !(if finished {
            after
        } else if resuming {
            before || after
        } else if direct {
            matches(&actual, &row["initial"])
        } else {
            before
        }) {
            changed.push(path.to_owned())
        }
        if !direct && matches!(row["action"].as_str(), Some("replace" | "add" | "retain")) {
            let staged = format!("{staging}{path}");
            let file = current(root, &staged)?;
            if (!finished || !file.is_null()) && file["sha256"] != row["sha256"] {
                changed.push(staged)
            }
        }
    }
    let status = git_text(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignored",
            "--no-renames",
        ],
    )?;
    for entry in status.split_terminator('\0') {
        let path = entry.get(3..).context("Malformed Git status.")?;
        if let Some(expected) = preview["preserved_staging"][path].as_str()
            && (entry.starts_with("?? ") || entry.starts_with("!! "))
        {
            let meta = safe(root, path)?.symlink_metadata()?;
            if meta.is_file()
                && meta.nlink() == 1
                && meta.len() <= 1_000_000
                && current(root, path)?["sha256"] == expected
            {
                continue;
            }
        }
        if direct
            && let Some(name) = path.strip_prefix(&staging)
            && let Some(expected) = preview["retired_staging"][name].as_str()
            && current(root, path)?["sha256"] == expected
        {
            continue;
        }
        if !allowed.contains(path)
            && !path
                .strip_prefix(&staging)
                .is_some_and(|p| !direct && allowed.contains(p))
        {
            changed.push(path.to_owned())
        }
    }
    if !changed.is_empty() {
        bail!("Worktree changed since preview. Preserved changed_paths: {changed:?}");
    }
    Ok(())
}
