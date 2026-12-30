//! Candidate worktree checkout: restores prior draft files on open, collects candidate
//! documents directly from disk (explicit paths, restored paths, or default proposal.md),
//! and verifies the submitted files still match their original hashes after review.
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{brainstorming::inspection, settings, string};

pub(in crate::pi) struct Checkout<'a> {
    cwd: &'a Path,
    pub session_dir: PathBuf,
    pub authoring: bool,
    restored_paths: Vec<String>,
    initial_hashes: BTreeMap<String, String>,
    staged: bool,
    staging_root: String,
}

fn sha256_hex(text: &str) -> String {
    sha256_bytes(text.as_bytes())
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn staged_preview(context: &Value) -> bool {
    context["deliverable_intent"]["kind"] != "direct_paths"
}

fn destination(
    cwd: &Path,
    project_path: &str,
    staged: bool,
    staging_root: &str,
) -> Result<PathBuf> {
    ensure!(
        project_path != ".loopllm" && !project_path.starts_with(".loopllm/"),
        "Reserved path: {project_path}"
    );
    let relative = if staged {
        format!("{staging_root}/{project_path}")
    } else {
        project_path.to_owned()
    };
    file(cwd, &relative)
}

fn read_regular(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!("Symlink in candidate path: {}", path.display())
        }
        Ok(meta) if !meta.is_file() => {
            bail!("Candidate path is not a regular file: {}", path.display())
        }
        Ok(_) => Ok(Some(fs::read(path)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn baseline_bytes(cwd: &Path, project_path: &str) -> Option<Vec<u8>> {
    crate::workspace::git_bytes(cwd, &["show", &format!("HEAD:{project_path}")]).ok()
}

/// Author sessions can overwrite ordinary files even when no prior draft was
/// restored. Inspect every staged entry, including unknown extensions.
pub(in crate::pi) fn verify_staging(
    cwd: &Path,
    staging_root: &str,
    managed: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let root = file(cwd, staging_root)?;
    if !root.try_exists()? {
        return Ok(());
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = path.symlink_metadata()?;
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path
                .strip_prefix(&root)?
                .to_str()
                .context("Unsupported staged path. Existing bytes preserved.")?;
            ensure!(
                meta.is_file()
                    && meta.nlink() == 1
                    && managed.get(name).is_some_and(|_| meta.len() <= 1_000_000),
                "Unmanaged staged file at {staging_root}/{name}. Preserving operator edits. Back up this file outside the task worktree and remove it from staging before retrying."
            );
            ensure!(
                managed.get(name) == Some(&sha256_bytes(&fs::read(&path)?)),
                "Staged file {staging_root}/{name} differs from the last managed candidate. Preserving operator edits. Reconcile this file before retrying."
            );
        }
    }
    Ok(())
}

fn staging_project_paths(root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if meta.is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let project = rel.to_string_lossy().replace('\\', "/");
            if settings::clean_path(&project).is_ok()
                && !settings::reserved_git_path(&project)
                && is_deliverable_extension(&project)
            {
                paths.push(project);
            }
        }
    }
    paths.sort();
    paths
}

fn file(root: &Path, path: &str) -> Result<PathBuf> {
    settings::clean_path(path)?;
    ensure!(
        !settings::reserved_git_path(path) && !path.starts_with(['@', '~']),
        "Reserved path: {path}"
    );
    let mut dest = root.to_owned();
    for part in path.split('/') {
        dest.push(part);
        match dest.symlink_metadata() {
            Ok(meta) => ensure!(!meta.is_symlink(), "Symlink in candidate path: {path}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(root.join(path))
}

pub(super) fn explicit_paths(args: &Value) -> Result<Option<Vec<String>>> {
    let Some(value) = args.get("paths") else {
        return Ok(None);
    };
    let arr = value
        .as_array()
        .context("paths must be an array of strings.")?;
    let paths = arr
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .context("paths entries must be non-empty strings.")
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(paths))
}

fn is_deliverable_extension(path: &str) -> bool {
    matches!(
        path.rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .as_deref(),
        Some("md" | "markdown" | "txt" | "csv" | "tsv" | "json" | "yaml" | "yml")
    )
}

pub(in crate::pi) fn has_deliverable((cwd, staged): (&Path, bool)) -> bool {
    if staged {
        return !staging_project_paths(cwd).is_empty();
    }
    changed_doc_paths(cwd).is_some_and(|paths| !paths.is_empty())
        || cwd
            .join(crate::brainstorming::bundle::DEFAULT_DOCUMENT)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
}

fn changed_doc_paths(cwd: &Path) -> Option<Vec<String>> {
    let bytes = crate::workspace::git_bytes(
        cwd,
        &[
            "status",
            "--porcelain=v1",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            "--untracked-files=all",
        ],
    )
    .ok()?;
    let mut paths = Vec::new();
    for entry in bytes.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        if entry.len() < 4 || entry[2] != b' ' || entry[0] == b'D' || entry[1] == b'D' {
            continue;
        }
        let Ok(raw) = std::str::from_utf8(&entry[3..]) else {
            continue;
        };
        if settings::clean_path(raw).is_err()
            || settings::reserved_git_path(raw)
            || raw == ".loopllm"
            || raw.starts_with(".loopllm/")
            || raw.starts_with(['@', '~'])
            || !is_deliverable_extension(raw)
        {
            continue;
        }
        let first = raw
            .split('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(first.as_str(), "loop-manifest.json" | "decision.md") {
            continue;
        }
        if cwd.join(raw).symlink_metadata().is_ok_and(|m| m.is_file()) {
            paths.push(raw.to_owned());
        }
    }
    paths.sort();
    Some(paths)
}

impl<'a> Checkout<'a> {
    pub fn open(
        cwd: &'a Path,
        revision: Option<i64>,
        authoring: bool,
        docs: &[Value],
        context: &Value,
    ) -> Result<Self> {
        let staged = staged_preview(context);
        let staging_root = crate::brainstorming::staging_root(revision);
        let session_dir = if staged {
            let dir = file(cwd, &staging_root)?;
            fs::create_dir_all(&dir)?;
            dir
        } else {
            cwd.to_owned()
        };
        if !docs.is_empty() {
            inspection::validate_documents(&json!({"documents":docs}), context)?;
        }
        // Classify every path before writing so an ambiguous file keeps the tree intact.
        let mut plans = Vec::new();
        for doc in docs {
            let path = string(doc, "path")?;
            let text = string(doc, "text")?;
            if !staged {
                ensure!(
                    crate::array_items(&context["deliverable_intent"]["paths"])
                        .any(|allowed| allowed == path),
                    "No direct write grant for {path}."
                );
            }
            let dest = destination(cwd, path, staged, &staging_root)?;
            let expected = sha256_hex(text);
            let mut prior = None;
            let write = match read_regular(&dest)? {
                None => true,
                Some(bytes) if sha256_bytes(&bytes) == expected => false,
                Some(bytes)
                    if !staged && baseline_bytes(cwd, path).is_some_and(|blob| blob == bytes) =>
                {
                    use std::os::unix::fs::MetadataExt;
                    let meta = dest.symlink_metadata()?;
                    ensure!(
                        meta.is_file() && meta.nlink() == 1,
                        "Unsafe direct restoration target: {path}."
                    );
                    prior = Some(
                        json!({"sha256":sha256_bytes(&bytes),"mode":if meta.mode()&0o111!=0 {"100755"}else{"100644"}}),
                    );
                    true
                }
                Some(bytes) => bail!(
                    "Candidate file {path} differs from the restored candidate (expected {expected}, found {}). No candidate file was written and the existing bytes were left unchanged.",
                    sha256_bytes(&bytes)
                ),
            };
            plans.push((
                path.to_owned(),
                text.to_owned(),
                dest,
                write,
                expected,
                prior,
            ));
        }
        let mut restored_paths = Vec::new();
        let mut initial_hashes = BTreeMap::new();
        for (path, text, dest, write, expected, prior) in plans {
            if write {
                let parent = dest.parent().context("Missing candidate directory")?;
                fs::create_dir_all(parent)?;
                let temp = tempfile::NamedTempFile::new_in(parent)?;
                fs::write(temp.path(), &text)?;
                temp.as_file().sync_all()?;
                if let Some(prior) = prior {
                    let archive = Path::new(string(context, "direct_archive")?);
                    crate::store::private_directory(archive)?;
                    let backup =
                        archive.join(format!("restore-{}-{}", sha256_hex(&path), crate::id()));
                    crate::brainstorming::take_prior(cwd, &path, &backup, &prior, || {})?;
                    temp.persist_noclobber(&dest).with_context(|| {
                        format!(
                            "Direct restoration stopped at {path}. Prior bytes retained at {}.",
                            backup.display()
                        )
                    })?;
                } else {
                    temp.persist_noclobber(&dest)?;
                }
            }
            restored_paths.push(path.clone());
            initial_hashes.insert(path, expected);
        }
        Ok(Self {
            cwd,
            session_dir,
            authoring,
            restored_paths,
            initial_hashes,
            staged,
            staging_root,
        })
    }

    fn location(&self, project_path: &str) -> Result<PathBuf> {
        destination(self.cwd, project_path, self.staged, &self.staging_root)
    }

    fn discovered_paths(&self) -> Option<Vec<String>> {
        if self.staged {
            let paths = staging_project_paths(&self.session_dir);
            return (!paths.is_empty()).then_some(paths);
        }
        changed_doc_paths(self.cwd)
    }

    pub fn dispatch_docs(&self) -> Result<Vec<Value>> {
        let Some(changed) = self.discovered_paths().filter(|paths| !paths.is_empty()) else {
            return Ok(Vec::new());
        };
        let mut paths = self.restored_paths.clone();
        paths.extend(changed);
        let docs = self.collect_docs(Some(&paths))?;
        if docs.iter().all(|op| {
            let doc = &op["args"];
            doc["path"]
                .as_str()
                .and_then(|p| self.initial_hashes.get(p))
                .is_some_and(|hash| {
                    doc["text"]
                        .as_str()
                        .is_some_and(|text| sha256_hex(text) == *hash)
                })
        }) {
            return Ok(Vec::new());
        }
        Ok(docs)
    }

    pub fn collect_docs(&self, explicit_paths: Option<&[String]>) -> Result<Vec<Value>> {
        let raw_paths: Vec<String> = if let Some(paths) = explicit_paths.filter(|p| !p.is_empty()) {
            paths.to_vec()
        } else if !self.restored_paths.is_empty() {
            self.restored_paths.clone()
        } else if let Some(changed) = self.discovered_paths().filter(|p| !p.is_empty()) {
            changed
        } else if !self.staged
            && self
                .cwd
                .join(crate::brainstorming::bundle::DEFAULT_DOCUMENT)
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file())
        {
            vec![crate::brainstorming::bundle::DEFAULT_DOCUMENT.to_owned()]
        } else {
            return Ok(Vec::new());
        };
        let mut seen = HashSet::new();
        let mut unique = Vec::new();
        for path in raw_paths {
            if seen.insert(path.clone()) {
                unique.push(path);
            }
        }
        let (max_files, max_bytes) = inspection::bundle_limits();
        ensure!(
            unique.len() <= max_files,
            "Candidate bundle exceeds {max_files}-file limit ({} files).",
            unique.len()
        );
        let mut result = Vec::with_capacity(unique.len());
        let mut remaining = max_bytes as u64;
        for path in unique {
            let dest = self.location(&path)?;
            let meta = dest
                .symlink_metadata()
                .with_context(|| format!("Missing candidate file {path}"))?;
            ensure!(meta.is_file(), "Invalid candidate file {path}");
            ensure!(
                meta.len() <= remaining,
                "Candidate files exceed {max_bytes}-byte bundle limit at {path}."
            );
            remaining -= meta.len();
            let text = fs::read_to_string(&dest)
                .with_context(|| format!("Candidate file {path} is not valid UTF-8."))?;
            result.push(json!({"name":"document","args":{"path":path,"text":text}}));
        }
        Ok(result)
    }

    /// Collect candidate document bytes from disk and place them before metadata operations.
    pub fn collect(&self, actions: &mut Vec<Value>) -> Result<()> {
        let mut metadata = Vec::new();
        let mut paths: Option<Vec<String>> = None;
        for op in actions.iter() {
            match op["name"].as_str() {
                Some("document") => continue,
                Some("request_review") => {
                    if let Some(parsed) = explicit_paths(&op["args"])? {
                        paths = Some(parsed);
                    }
                    metadata.push(op.clone());
                }
                _ => metadata.push(op.clone()),
            }
        }
        // A decision or follow-up pauses the current draft. Its existing
        // files must not turn an otherwise standalone question into a submission.
        let question = matches!(metadata.as_slice(), [op] if matches!(
            op["name"].as_str(), Some("request_decision" | "follow_up")
        ));
        let mut result = if question || metadata.iter().any(|op| op["name"] == "delegate_task") {
            Vec::new()
        } else {
            self.collect_docs(paths.as_deref())?
        };
        result.extend(metadata);
        *actions = result;
        Ok(())
    }

    pub fn verify_unmodified(&self) -> Result<()> {
        for (path, expected_hash) in &self.initial_hashes {
            let dest = self.location(path)?;
            let meta = dest.symlink_metadata().with_context(|| {
                format!(
                    "Candidate file {path} is missing; reviewers must not modify candidate files in the review worktree."
                )
            })?;
            ensure!(
                meta.is_file(),
                "Candidate file {path} is no longer a regular file; reviewers must not modify candidate files in the review worktree."
            );
            let text = fs::read_to_string(&dest).with_context(|| {
                format!(
                    "Candidate file {path} could not be read as UTF-8; reviewers must not modify candidate files in the review worktree."
                )
            })?;
            ensure!(
                sha256_hex(&text) == *expected_hash,
                "Candidate file {path} was modified; reviewers must not modify candidate files in the review worktree."
            );
        }
        Ok(())
    }
}
