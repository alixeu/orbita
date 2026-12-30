//! Author-chosen documents and the metadata frozen alongside them.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::body;
use crate::settings::{clean_path, reserved_git_path};
use crate::store::Task;
use crate::{redact, string};

pub(super) const MAX_FILES: usize = 256;
pub(crate) const MAX_BYTES: usize = 1_000_000;
pub(crate) const DEFAULT_DOCUMENT: &str = "proposal.md";
const MANIFEST: &str = "loop-manifest.json";
const FORMAT_VERSION: u8 = 1;

#[derive(Deserialize, Serialize)]
pub(crate) struct Manifest {
    format: u8,
    pub(crate) base: String,
    pub(crate) summary: String,
    pub(crate) paths: Vec<String>,
    pub(crate) citations: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) implementation_acceptance: Option<Vec<String>>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) parameters: Vec<Value>,
}

pub(super) fn validate_draft(result: &Value, context: &Value) -> Result<()> {
    let fields = result.as_object().context("Expected a draft object.")?;
    for key in fields.keys() {
        let allowed = matches!(
            key.as_str(),
            "status"
                | "summary"
                | "documents"
                | "revision_notes"
                | "review_required"
                | "implementation_acceptance"
        );
        ensure!(allowed, "Unexpected {key} for research topic.");
    }
    body(&result["summary"], "reply")?;
    if let Some(flag) = result.get("review_required") {
        ensure!(flag.is_boolean(), "review_required must be a boolean.");
    }
    validate(result, context)?;
    super::deliverable::validate_files(&context["deliverable_intent"], &submitted(result)?)?;
    if let Some(items) = result.get("implementation_acceptance") {
        let items = items
            .as_array()
            .context("implementation_acceptance must be a list of strings.")?;
        for item in items {
            let text = item
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .context("implementation_acceptance entries must be non-empty strings.")?;
            ensure!(
                redact(text) == text,
                "implementation_acceptance entries must omit credential-like strings."
            );
        }
    }
    Ok(())
}

pub(super) fn check_single_document_fields(path: &str, text: &str) -> Result<()> {
    clean_path(path).with_context(|| {
        format!(
            "Invalid candidate document path: {path:?}. Use a clean repository-relative path like \"proposal.md\" or \"docs/design/overview.md\" (no leading \"./\" or \"/\")."
        )
    })?;
    ensure!(
        !reserved_git_path(path)
            && !path.contains([':', '`'])
            && !path.chars().any(char::is_control)
            && path.split('/').all(|part| part.len() <= 255)
            && matches!(
                path.rsplit_once('.')
                    .map(|(_, extension)| extension.to_ascii_lowercase())
                    .as_deref(),
                Some("md" | "markdown" | "txt" | "csv" | "tsv" | "json" | "yaml" | "yml")
            ),
        "Expected a relative document path, got {path:?}."
    );
    let first = path.split('/').next().unwrap().to_ascii_lowercase();
    ensure!(
        !matches!(first.as_str(), MANIFEST | "decision.md"),
        "{path:?} conflicts with a file managed by Loop."
    );
    ensure!(
        !text.trim().is_empty() && !text.contains('\0'),
        "Empty or invalid document {path:?}."
    );
    Ok(())
}

pub(super) fn check_path_conflicts<'a>(paths: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut entries = HashMap::new();
    for path in paths {
        let mut entry = path;
        let mut file = true;
        loop {
            if let Some((previous, was_file)) = entries.insert(entry.to_lowercase(), (entry, file))
            {
                ensure!(
                    previous == entry && !file && !was_file,
                    "Document paths {previous:?} and {entry:?} conflict."
                );
            }
            let Some((parent, _)) = entry.rsplit_once('/') else {
                break;
            };
            entry = parent;
            file = false;
        }
    }
    Ok(())
}

fn check_paths<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<()> {
    let mut paths = Vec::new();
    let mut count = 0;
    let mut bytes = 0;
    for (path, text) in files {
        check_single_document_fields(path, text)?;
        count += 1;
        bytes += path.len() + text.len();
        ensure!(
            count <= MAX_FILES && bytes <= MAX_BYTES,
            "Draft exceeds the document bundle size limit."
        );
        paths.push(path);
    }
    ensure!(count > 0, "Expected at least one document.");
    check_path_conflicts(paths)
}

fn submitted(result: &Value) -> Result<Vec<(&str, &str)>> {
    let files = result["documents"]
        .as_array()
        .context("Missing draft documents.")?;
    let files: Vec<_> = files
        .iter()
        .map(|file| {
            ensure!(
                file.as_object().is_some_and(|fields| fields.len() == 2),
                "Each document needs a path and text."
            );
            Ok((string(file, "path")?, string(file, "text")?))
        })
        .collect::<Result<_>>()?;
    check_paths(files.iter().copied())?;
    Ok(files)
}

// Only check new submissions. Historical bundles must remain readable verbatim.
fn check_version_copies_paths<'a>(
    file_paths: impl IntoIterator<Item = &'a str>,
    context: &Value,
) -> Result<()> {
    static SUFFIX: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)[-_]v[0-9]+(\.[^./]+)?$").unwrap());
    let paths: std::collections::BTreeSet<_> = file_paths
        .into_iter()
        .flat_map(|path| {
            std::iter::successors(Some(path), |p| p.rsplit_once('/').map(|(parent, _)| parent))
        })
        .collect();
    let mut versions = HashMap::new();
    let requested = [
        &context["spec"],
        &context["operator_constraints"],
        &context["operator_guidance"],
    ]
    .map(Value::to_string)
    .join("\n");
    let named = |path: &str| {
        let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        requested.match_indices(path).any(|(start, _)| {
            !requested[..start].ends_with(word)
                && !requested[start + path.len()..].starts_with(word)
        })
    };
    for &path in &paths {
        let Some(suffix) = SUFFIX.captures(path) else {
            continue;
        };
        let base = format!(
            "{}{}",
            &path[..suffix.get(0).unwrap().start()],
            suffix.get(1).map_or("", |ext| ext.as_str())
        );
        let previous = versions.insert(base.clone(), path);
        if named(path) && previous.is_none_or(named) {
            continue;
        }
        ensure!(
            previous.is_none() && !paths.contains(base.as_str()) && !named(&base),
            "Delivery path {path} duplicates {}. Reuse the specified path and merge into one document set instead of creating another version.",
            previous.unwrap_or(&base)
        );
    }
    Ok(())
}

fn check_version_copies(files: &[(&str, &str)], context: &Value) -> Result<()> {
    check_version_copies_paths(files.iter().map(|&(path, _)| path), context)
}

pub(super) fn validate(result: &Value, context: &Value) -> Result<()> {
    let files = submitted(result)?;
    check_version_copies(&files, context)?;
    ensure!(
        files
            .iter()
            .all(|&(path, text)| redact(path) == path && redact(text) == text),
        "Draft documents must omit credential-like strings."
    );
    Ok(())
}

fn json_text(value: &impl Serialize) -> Result<Value> {
    Ok(json!(format!("{}\n", serde_json::to_string_pretty(value)?)))
}

pub(super) fn freeze(task: &Task, result: &Value, base: &str) -> Result<Value> {
    let files = submitted(result)?;
    super::deliverable::validate_files(&task.data["deliverable_intent"], &files)?;
    let metadata = Manifest {
        format: FORMAT_VERSION,
        base: base.into(),
        summary: string(result, "summary")?.into(),
        paths: files.iter().map(|&(path, _)| path.into()).collect(),
        citations: result["citations"].as_array().cloned().unwrap_or_default(),
        implementation_acceptance: result
            .get("implementation_acceptance")
            .filter(|value| !value.is_null())
            .cloned()
            .map(serde_json::from_value)
            .transpose()?,

        parameters: result["parameters"].as_array().cloned().unwrap_or_default(),
    };
    let mut documents: Map<_, _> = files
        .into_iter()
        .map(|(path, text)| (path.into(), json!(text)))
        .collect();
    documents.insert(MANIFEST.into(), json_text(&metadata)?);
    Ok(Value::Object(documents))
}

pub(crate) fn metadata(documents: &Value) -> Result<Option<Manifest>> {
    let Some(value) = documents.get(MANIFEST) else {
        return Ok(None);
    };
    let raw = value.as_str().context("Missing document manifest text.")?;
    let metadata: Manifest = serde_json::from_str(raw)?;
    ensure!(
        metadata.format == FORMAT_VERSION,
        "Unsupported document bundle format."
    );
    Ok(Some(metadata))
}

pub(super) struct Files<'a> {
    pub(super) entries: Vec<(&'a str, &'a str)>,
    pub(super) metadata: Option<Manifest>,
    visible_len: usize,
}

impl<'a> Files<'a> {
    pub(super) fn read(documents: &'a Value) -> Result<Self> {
        let metadata = metadata(documents)?;
        let map = documents
            .as_object()
            .context("Missing brainstorming documents.")?;
        let get = |key: &str| -> Result<_> {
            let (path, body) = map
                .get_key_value(key)
                .with_context(|| format!("Missing draft file {key:?}."))?;
            Ok((
                path.as_str(),
                body.as_str().context("Missing draft file text.")?,
            ))
        };
        let mut entries;
        let visible_len;
        if let Some(metadata) = &metadata {
            entries = metadata
                .paths
                .iter()
                .map(|path| get(path))
                .collect::<Result<Vec<_>>>()?;
            check_paths(entries.iter().copied())?;
            visible_len = entries.len();
            entries.push(get(MANIFEST)?);
            ensure!(
                entries.len() == map.len(),
                "Unexpected files in a document bundle."
            );
        } else {
            anyhow::bail!("Missing loop-manifest.json in brainstorming document bundle.");
        }
        Ok(Self {
            entries,
            metadata,
            visible_len,
        })
    }

    /// Machine-readable decisions also control follow-up work and must be shown for approval.
    pub(super) fn review_files(&self) -> &[(&'a str, &'a str)] {
        &self.entries[..self.entries.len() - usize::from(self.metadata.is_some())]
    }

    pub(super) fn visible(&self) -> &[(&'a str, &'a str)] {
        &self.entries[..self.visible_len]
    }
}

// Parent paths sort before their children. This supports checking and syncing
// every directory without following an unexpected symlink on repeat exports.
pub(super) fn directories<'a>(
    paths: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<&'a str, usize> {
    let mut dirs = BTreeMap::from([("", 0)]);
    for path in paths {
        let mut parent = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        loop {
            match dirs.entry(parent) {
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    *entry.get_mut() += 1;
                    break;
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(1);
                    parent = parent.rsplit_once('/').map_or("", |(dir, _)| dir);
                }
            }
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_escaping_reserved_and_conflicting_paths() {
        for path in [
            "../proposal.md",
            "/tmp/proposal.md",
            "plans/../../proposal.md",
            ".git/notes.md",
            "Decision.md",
            "loop-manifest.json/archive.txt",
            "unsafe.sh",
            "x\\y.md",
        ] {
            assert!(check_paths([(path, "content")]).is_err(), "{path}");
        }
        for (first, second) in [
            ("same.md", "same.md"),
            ("A.md", "a.md"),
            ("design.md", "design.md/flow.md"),
            ("Docs/one.md", "docs/two.csv"),
        ] {
            assert!(
                check_paths([(first, "one"), (second, "two")]).is_err(),
                "{first} and {second}"
            );
        }
        assert!(
            check_paths([
                ("交付/技术方案.md", "一个范围。"),
                ("交付/明细/复评.csv", "序号,结果")
            ])
            .is_ok()
        );
    }
}
