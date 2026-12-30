//! Publish one reviewed document bundle without staging files in the operator's checkout.

use crate::{
    settings::{clean_path, reserved_git_path},
    store::Task,
    string,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use super::{
    Runtime, authorize, checked, diff_paths, git_bytes, git_command, git_text, head_sha,
    remote_git, remote_ref, run_git, safe_ref, task_checkout, verify_origin,
};
use crate::github::Github;
use crate::settings::{GitHubSettings, digest, valid_sha};
use anyhow::{Context, Result, ensure};
use serde_json::json;

pub(crate) struct DocumentOrigin {
    read_url: String,
    push_url: String,
    base_ref: String,
    pub(crate) identity: String,
}

impl DocumentOrigin {
    pub(crate) fn load(root: &std::path::Path, github: Option<&GitHubSettings>) -> Result<Self> {
        let url = |args: &[&str]| -> Result<String> {
            let url = git_text(root, args)
                .context("Configure an origin remote for document publication.")?;
            ensure!(
                !url.is_empty() && !url.starts_with('-') && !url.chars().any(char::is_control),
                "Document publication expects a single origin URL."
            );
            Ok(url)
        };
        let push_url = url(&["remote", "get-url", "--all", "--push", "origin"])?;
        let (read_url, base_ref) = if let Some(github) = github {
            verify_origin(root, &github.repository)?;
            let base_ref = format!("refs/heads/{}", github.branch);
            safe_ref(&base_ref)?;
            (url(&["remote", "get-url", "--all", "origin"])?, base_ref)
        } else {
            // Read from the repository we are pushing to, even when origin has a pushurl.
            (push_url.clone(), "HEAD".into())
        };
        let identity = digest(&json!([
            read_url,
            push_url,
            base_ref,
            github.map(|settings| (&settings.repository, settings.require_app_writes))
        ]));
        Ok(Self {
            read_url,
            push_url,
            base_ref,
            identity,
        })
    }
}

impl Runtime {
    pub(crate) fn publish_documents(
        &self,
        origin: &DocumentOrigin,
        task: &Task,
        files: &[(String, String)],
        message: &str,
    ) -> Result<String> {
        let branch = &task.branch;
        let reference = format!("refs/heads/{branch}");
        safe_ref(&reference)?;
        let observed = || remote_ref(&self.root, &origin.read_url, &reference);
        let saved = format!("refs/pi-loop/documents/{branch}");
        let commit_ref = format!("{saved}/commit");
        let base_ref = format!("{saved}/base");
        safe_ref(&commit_ref)?;
        let existing = observed()?;
        let checkout;
        let head = match head_sha(&self.root, &commit_ref)? {
            Some(head) => {
                // Older checkpoints may have no local branch.
                checkout = self.task_worktree(task, &head)?;
                verify_publication(checkout.as_ref(), &head, files)?;
                head
            }
            None => {
                ensure!(
                    existing.is_none(),
                    "The document branch {branch} already exists on origin."
                );
                if head_sha(&self.root, &base_ref)?.is_none() {
                    let refspec = format!("{}:{base_ref}", origin.base_ref);
                    remote_git(
                        &self.root,
                        &[
                            "fetch",
                            "--no-tags",
                            "--no-recurse-submodules",
                            "--no-write-fetch-head",
                            &origin.read_url,
                            &refspec,
                        ],
                        60,
                    )?;
                }
                let base = head_sha(&self.root, &base_ref)?
                    .context("Missing the remote document baseline.")?;
                ensure!(
                    head_sha(&self.root, &reference)?.is_none(),
                    "The document publication ref is already in use."
                );
                // The remote publication baseline can differ from the research
                // checkout. Build the document commit against the remote tree,
                // then advance only from the exact recorded local research tip.
                let prior = crate::string(&task.data, "research_base")?;
                checkout = self.task_worktree(task, prior)?;
                let work = checkout.as_ref();
                let head = Self::commit_documents(work, task, &base, files, message)?;
                task_checkout::archive_managed_drafts(&self.store.directory, work, task)?;
                super::verify_frozen(work, prior)
                    .context("Research checkout changed before publication")?;
                git_bytes(work, &["read-tree", "-m", "-u", prior, &head])?;
                task_checkout::move_attached_tip(
                    task,
                    work,
                    prior,
                    &head,
                    &format!("create {commit_ref} {head}\ncreate {reference} {head}\n"),
                )?;
                self.record_workspace_head(task, &head)?;
                verify_publication(work, &head, files)?;
                head
            }
        };
        if existing.as_deref() == Some(head.as_str()) {
            return Ok(head);
        }
        ensure!(
            existing.is_none(),
            "The document branch {branch} now points to a different commit."
        );
        self.guard()?;
        let pushed = match self.settings.github.as_ref() {
            Some(settings) if settings.require_app_writes => {
                let token = Github::new(self)?.contents_write_token()?;
                self.push_as_app(&settings.repository, branch, &head, None, &token)
            }
            _ => self.push_to(&origin.push_url, branch, &head, None, None),
        };
        // A server can accept the push before the client receives its reply.
        if observed()?.as_deref() == Some(head.as_str()) {
            return Ok(head);
        }
        pushed?;
        anyhow::bail!("Could not verify the pushed document branch {branch}.")
    }

    fn commit_documents(
        work: &std::path::Path,
        task: &Task,
        base: &str,
        files: &[(String, String)],
        message: &str,
    ) -> Result<String> {
        // Build the publication away from the live index. Validation failures
        // leave the reviewed files and index byte-for-byte unchanged.
        let stage = tempfile::tempdir()?;
        let command = |args: &[&str]| {
            let mut cmd = git_command(work, args);
            cmd.env("GIT_INDEX_FILE", stage.path().join("index"));
            cmd
        };
        checked(
            run_git(&mut command(&["read-tree", base]), None)?,
            "read publication baseline",
        )?;
        let mut entries = String::new();
        let mut paths: Vec<_> = files.iter().map(|(p, _)| p.clone()).collect();
        let mut deleted = BTreeSet::new();
        let materials = task.data["brainstorm_publication"]["materials"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        if !materials.is_empty() {
            let mut args = vec!["--literal-pathspecs", "ls-tree", "-rz", base, "--"];
            for item in materials {
                args.extend([string(item, "source")?, string(item, "path")?]);
            }
            let tree = git_bytes(work, &args)?;
            let mut current = BTreeMap::new();
            for entry in std::str::from_utf8(&tree)?.split_terminator('\0') {
                let (meta, path) = entry.split_once('\t').context("Malformed tree entry.")?;
                current.insert(path, meta);
            }
            for material in materials {
                let src = clean_path(string(material, "source")?)?;
                let dest = clean_path(string(material, "path")?)?;
                let blob = string(material, "blob")?;
                ensure!(
                    valid_sha(blob)
                        && !reserved_git_path(src)
                        && !reserved_git_path(dest)
                        && !paths.iter().any(|p| p == dest),
                    "Invalid approved material."
                );
                if let Some(meta) = current.get(src) {
                    ensure!(
                        *meta == format!("100644 blob {blob}"),
                        "Remote document {src} differs from the research snapshot; publication stopped."
                    );
                    if src != dest && !paths.iter().any(|p| p == src) {
                        write!(entries, "0 {}\t{src}\0", "0".repeat(blob.len()))?;
                        paths.push(src.to_owned());
                        deleted.insert(src);
                    }
                }
                if src != dest {
                    ensure!(
                        !current.contains_key(dest),
                        "Archive target already exists: {dest}"
                    );
                }
                paths.push(dest.to_owned());
                write!(entries, "100644 {blob}\t{dest}\0")?;
            }
        }
        for (path, text) in files {
            // Hash the submitted bytes directly, without checkout attributes or clean filters.
            let blob = checked(
                run_git(
                    &mut command(&["hash-object", "-w", "--stdin"]),
                    Some(text.as_bytes()),
                )?,
                "hash-object",
            )?;
            let blob = std::str::from_utf8(&blob.stdout)?.trim();
            ensure!(valid_sha(blob), "Invalid document blob SHA.");
            write!(entries, "100644 {blob}\t{path}\0")?;
        }
        checked(
            run_git(
                &mut command(&["update-index", "--add", "-z", "--index-info"]),
                Some(entries.as_bytes()),
            )?,
            "update-index",
        )?;
        let tree = checked(run_git(&mut command(&["write-tree"]), None)?, "write-tree")?;
        let tree = std::str::from_utf8(&tree.stdout)?.trim();
        ensure!(valid_sha(tree), "Invalid document tree SHA.");
        let head = git_text(work, &["commit-tree", tree, "-p", base, "-m", message])?;
        authorize(&diff_paths(work, &[base, &head])?, &paths)?;
        let removals = git_bytes(
            work,
            &[
                "diff",
                "--no-renames",
                "--ignore-submodules=none",
                "--name-only",
                "--diff-filter=DT",
                "-z",
                base,
                &head,
                "--",
            ],
        )?;
        for path in std::str::from_utf8(&removals)?.split_terminator('\0') {
            ensure!(
                deleted.contains(path),
                "The document destination would remove a path or replace a non-regular file: {path}"
            );
        }
        Ok(head)
    }
}

// Git can report a byte-exact CRLF document as modified under "text eol=lf".
// Accept only the actual approved bytes, regular mode and unchanged index.
fn verify_publication(
    work: &std::path::Path,
    head: &str,
    files: &[(String, String)],
) -> Result<()> {
    ensure!(
        head_sha(work, "HEAD")?.as_deref() == Some(head)
            && git_text(work, &["write-tree"])?
                == git_text(work, &["rev-parse", &format!("{head}^{{tree}}")])?,
        "Document branch or index changed before publication."
    );
    for name in super::changed_paths(work)? {
        super::regular_or_deleted(work, &name)?;
        let bytes = std::fs::read(work.join(&name))?;
        let expected = files
            .iter()
            .find(|(path, _)| path == &name)
            .with_context(|| format!("Unreviewed document workspace change: {name}"))?;
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            bytes == expected.1.as_bytes()
                && std::fs::metadata(work.join(&name))?.permissions().mode() & 0o111 == 0
                && bytes == git_bytes(work, &["cat-file", "blob", &format!("{head}:{name}")])?,
            "Document changed after submission: {name}"
        );
    }
    Ok(())
}
