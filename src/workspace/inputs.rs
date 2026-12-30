//! Explicit local inputs are frozen outside the editable tree. Review inputs are
//! already pinned at admission and must never be refreshed from the main checkout.
use super::*;
use crate::workflow::repair::Image;
use rustix::fs::{AtFlags, Mode, OFlags, mkdirat, openat, renameat, unlinkat};
use rustix::io::Errno;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;

fn parent_dir<'a>(root: &Path, name: &'a str, create: bool) -> Result<(File, &'a str)> {
    clean_path(name)?;
    let mut dir = File::open(root)?;
    let mut components = name.split('/');
    let leaf = components.next_back().context("Missing filename.")?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for part in components {
        dir = File::from(match openat(&dir, part, flags, Mode::empty()) {
            Err(Errno::NOENT) if create => {
                mkdirat(&dir, part, Mode::from_raw_mode(0o755))?;
                openat(&dir, part, flags, Mode::empty())?
            }
            result => result?,
        });
    }
    Ok((dir, leaf))
}

fn read_file(root: &Path, name: &str, limit: usize) -> Result<Image> {
    let (dir, leaf) = parent_dir(root, name, false)?;
    let file = File::from(openat(
        dir,
        leaf,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "Expected an ordinary unlinked input file: {name}"
    );
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "Task input exceeds {limit} bytes.");
    Ok(Image {
        bytes,
        executable: meta.mode() & 0o111 != 0,
    })
}

fn current_file(root: &Path, name: &str, limit: usize) -> Result<Option<Image>> {
    match read_file(root, name, limit) {
        Err(err) if err.downcast_ref::<Errno>() == Some(&Errno::NOENT) => Ok(None),
        result => result.map(Some),
    }
}

fn check_visible(root: &Path, name: &str) -> Result<()> {
    ensure!(
        git_raw(root, &["check-ignore", "--no-index", "--", name])?
            .status
            .code()
            == Some(1),
        "Ignored or invalid input: {name}"
    );
    Ok(())
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn persist(dir: &Path, bytes: &[u8]) -> Result<String> {
    let sha = digest(bytes);
    let destination = dir.join(&sha);
    if !destination.try_exists()? {
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(bytes)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o400))?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&destination)?;
    }
    ensure!(
        read_file(dir, &sha, bytes.len())?.bytes == bytes,
        "Frozen input digest mismatch."
    );
    Ok(sha)
}

fn frozen(dir: &Path, sha: &str) -> Result<Vec<u8>> {
    ensure!(
        sha.len() == 64 && crate::lower_hex(sha) && dir.canonicalize()? == dir,
        "Invalid frozen input."
    );
    let bytes = read_file(dir, sha, 1_000_000)?.bytes;
    ensure!(
        digest(&bytes) == sha,
        "Task input changed. Refresh the task revision before using this material."
    );
    Ok(bytes)
}

fn input_dir(rt: &Runtime, task: &Task) -> PathBuf {
    let version = if task.data.get("review_input").is_some() {
        "review".into()
    } else {
        task.revision.to_string()
    };
    rt.store
        .directory
        .join("workspace-inputs")
        .join(&task.id)
        .join(version)
}

impl Runtime {
    pub(crate) fn validate_input_name(name: &str) -> Result<()> {
        clean_path(name)?;
        ensure!(
            !reserved_git_path(name)
                && crate::redact(name) == name
                && !name.split('/').any(|part| {
                    let key = part.to_ascii_lowercase();
                    key.starts_with(".env")
                        || matches!(
                            key.as_str(),
                            ".loopllm"
                                | ".ssh"
                                | ".aws"
                                | ".npmrc"
                                | ".netrc"
                                | ".git-credentials"
                                | "credentials"
                                | "credentials.json"
                                | "id_rsa"
                                | "id_ed25519"
                                | "id_dsa"
                                | "id_ecdsa"
                        )
                        || [".pem", ".key", ".p12", ".pfx"]
                            .iter()
                            .any(|ext| key.ends_with(ext))
                }),
            "Private or reserved task input."
        );
        Ok(())
    }

    pub(crate) fn validate_input_text(bytes: &[u8]) -> Result<()> {
        static CREDENTIAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(concat!(
                r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|",
                r#"(?im)^\s*(?:export\s+)?["']?(?:\w+_)?(?:api_?key|(?:access_)?token|password|(?:client_)?secret|secret_access_key)["']?\s*[:=]\s*["']?[a-z0-9_./+=-]{8,}"#
            )).unwrap()
        });
        let text = std::str::from_utf8(bytes)?;
        ensure!(
            !text.contains('\0')
                && crate::redact(text) == text
                && !text.contains("PRIVATE KEY-----")
                && !CREDENTIAL.is_match(text),
            "Unsupported or credential-like input."
        );
        Ok(())
    }

    pub(crate) fn review_file(&self, name: &str, limit: usize) -> Result<Option<Image>> {
        check_visible(&self.root, name)?;
        let image = current_file(&self.root, name, limit)?;
        if let Some(file) = &image {
            Self::validate_input_text(&file.bytes)?;
        }
        Ok(image)
    }

    pub(crate) fn freeze_review_input(
        &self,
        task: &Task,
        diff: &[u8],
        after: Option<&Image>,
    ) -> Result<()> {
        let input = &task.data["review_input"];
        let dir = input_dir(self, task);
        private_directory(&dir)?;
        ensure!(
            persist(&dir, diff)? == input["diff_sha256"],
            "Review patch digest mismatch."
        );
        if let Some(image) = after {
            ensure!(
                persist(&dir, &image.bytes)? == input["sha256"],
                "Review file digest mismatch."
            );
        }
        Ok(())
    }

    pub(super) fn freeze_workspace_inputs(&self, task: &Task) -> Result<Value> {
        let dir = input_dir(self, task);
        let mut manifest = Vec::new();
        if let Some(review) = task.data.get("review_input") {
            ensure!(
                task.source == "local"
                    && task.parent_id.is_none()
                    && task.spec.get("authorized_inputs").is_none(),
                "Expected one independent review input."
            );
            let name = string(review, "path")?;
            Self::validate_input_name(name)?;
            let mut add = |path: &str, key| -> Result<()> {
                let sha = string(review, key)?;
                let bytes = frozen(&dir, sha)?;
                manifest.push(
                    json!({"path":path,"sha256":sha,"bytes":bytes.len(),"revision":task.revision}),
                );
                Ok(())
            };
            if !review["sha256"].is_null() {
                add(name, "sha256")?;
            }
            add(&format!("{name}.diff"), "diff_sha256")?;
        } else if let Some(entries) = task.spec["authorized_inputs"].as_array() {
            ensure!(
                task.source == "local" && task.parent_id.is_none() && entries.len() <= 64,
                "Expected up to 64 explicit local task inputs."
            );
            private_directory(&dir)?;
            for entry in entries {
                let name = entry.as_str().context("Expected a relative input path.")?;
                Self::validate_input_name(name)?;
                check_visible(&self.root, name)?;
                let bytes = read_file(&self.root, name, 1_000_000)?.bytes;
                Self::validate_input_text(&bytes)?;
                let sha = persist(&dir, &bytes)?;
                manifest.push(
                    json!({"path":name,"sha256":sha,"bytes":bytes.len(),"revision":task.revision}),
                );
            }
        }
        Ok(json!(manifest))
    }

    pub(crate) fn workspace_inputs(&self, task: &Task) -> Result<Vec<Value>> {
        let owner = self.store.get(task_checkout::root_task_id(task))?;
        let dir = input_dir(self, &owner);
        let mut inputs = Vec::new();
        for entry in crate::array_items(&owner.data["worktree_retention"]["inputs"]) {
            let sha = string(entry, "sha256")?;
            ensure!(
                entry["revision"] == owner.revision,
                "Unverified task input."
            );
            frozen(&dir, sha)?;
            inputs.push(json!({"path":entry["path"],"sha256":sha,"file":dir.join(sha)}));
        }
        Ok(inputs)
    }

    /// Called only with the exclusive task checkout lease, after resolving stage-specific scope.
    pub(crate) fn apply_review_input(
        &self,
        task: &Task,
        tree: &Path,
        editable: &[String],
    ) -> Result<()> {
        let root_id = task_checkout::root_task_id(task);
        if root_id == task.id && task.data.get("review_input").is_none() {
            return Ok(());
        }
        let root = self.store.get(root_id)?;
        let Some(input) = root.data.get("review_input") else {
            return Ok(());
        };
        let path = string(input, "path")?;
        Self::validate_input_name(path)?;
        // The receipt belongs to the root, across plan revisions and all descendants.
        let checkpoint = string(&task.data, "checkpoint")?;
        let prior = self.store.read(|db| {
            Ok(db
                .events(Some(root_id), 1, None, Some("review_input_applied"))?
                .pop())
        })?;
        if let Some(event) = prior {
            // After a crash the recorded write may have been lost with an unsaved checkout.
            // Never overwrite a later edit or claim a pristine, restored baseline is repaired.
            if event["data"]["checkpoint"] == checkpoint && event["data"]["worker"] == task.id {
                let current = current_file(tree, path, 1_000_000)?;
                ensure!(
                    !matches_baseline(current.as_ref(), input),
                    "The applied review change is missing from the checkout. Inspect the workspace before continuing."
                );
            }
            return Ok(());
        }
        let data = &task.data;
        let selected = BTreeSet::from([path.to_owned()]);
        if !editable.iter().any(|p| p == path)
            && (root_id != task.id
                || (data["regression"]["test_first"] == true
                    && !data["regression_red"].is_object()))
        {
            // Another child or the later implementation step owns this file.
            return Ok(());
        }
        // An omitted local file list permits the whole checkout. An empty list
        // after filtering out tests must never widen an explicit plan or a child grant.
        authorize(&selected, &crate::strings(&data["allowed"])?)?;
        authorize(&selected, editable)?;
        if let Some(grant) = data.get("implementation_paths") {
            ensure!(
                crate::array_items(grant).any(|entry| entry == path),
                "File outside the delegated scope."
            );
        }
        ensure!(
            task.phase == "implement"
                && root.source == "local"
                && root.parent_id.is_none()
                && self.store.task_worktree_directory(&root)? == tree
                && tree.canonicalize()? == tree
                && task.implementation_paths()? == editable,
            "Invalid review input checkout or scope."
        );
        task.verify_regression_edits(&selected)?;
        check_visible(tree, path)?;
        let dir = input_dir(self, &root);
        frozen(&dir, string(input, "diff_sha256")?)?;
        let image = match &input["sha256"] {
            Value::Null => None,
            _ => Some(Image {
                bytes: frozen(&dir, string(input, "sha256")?)?,
                executable: input["executable"]
                    .as_bool()
                    .context("Missing review file mode.")?,
            }),
        };
        let current = current_file(tree, path, 1_000_000)?;
        // A crash between the file operation and the SQLite commit leaves no receipt.
        // Recover only the precise postimage with no other edits or staged changes.
        let recovered = current == image;
        if recovered {
            ensure!(
                head_sha(tree, "HEAD")?.as_deref() == Some(checkpoint)
                    && git_raw(tree, &["diff", "--cached", "--quiet", "--no-ext-diff"])?
                        .status
                        .success()
                    && changed_paths(tree)? == selected,
                "Cannot verify an interrupted review input. Preserving checkout edits."
            );
        } else {
            verify_frozen(tree, checkpoint)?;
            ensure!(
                matches_baseline(current.as_ref(), input),
                "The selected file diverged from the reviewed baseline. Preserving checkout edits."
            );
        }
        self.store.write(|db| {
            let live = db.get(&task.id)?;
            let owner = db.get(root_id)?;
            db.require_runnable(&live)?;
            ensure!(
                live.generation == task.generation
                    && live.phase == task.phase
                    && crate::workflow::same_binding(&live, task)
                    && task_checkout::root_task_id(&live) == root_id
                    && live.data["checkpoint"] == checkpoint
                    && live.implementation_paths()? == editable
                    && live.data["allowed"] == data["allowed"]
                    && live.data["implementation_paths"] == data["implementation_paths"]
                    && owner.generation == root.generation
                    && crate::workflow::same_binding(&owner, &root)
                    && owner.source == "local"
                    && owner.parent_id.is_none()
                    && !owner.terminal()
                    && owner.data["review_input"] == *input,
                "Task changed before applying the review input."
            );
            live.verify_regression_edits(&selected)?;
            if !recovered {
                install(tree, path, current.as_ref(), image.as_ref())?;
            }
            ensure!(
                current_file(tree, path, 1_000_000)? == image,
                "The reviewed file changed before recording the write."
            );
            db.event(
                "review_input_applied",
                json!({"path":path,"checkpoint":checkpoint,"worker":task.id,
                    "diff_sha256":input["diff_sha256"],"recovered":recovered}),
                Some(&root),
                None,
            )?;
            Ok(())
        })
    }
}

fn matches_baseline(current: Option<&Image>, input: &Value) -> bool {
    json!(current.map(|f| digest(&f.bytes))) == input["before_sha256"]
        && json!(current.map(|f| f.executable)) == input["before_executable"]
}

// Walk relative to directory descriptors so a substituted parent symlink cannot redirect a write.
fn install(tree: &Path, path: &str, before: Option<&Image>, content: Option<&Image>) -> Result<()> {
    let (dir, leaf) = parent_dir(tree, path, content.is_some())?;
    ensure!(
        current_file(tree, path, 1_000_000)?.as_ref() == before,
        "Review target changed. Preserving edits."
    );
    let Some(image) = content else {
        unlinkat(&dir, leaf, AtFlags::empty())?;
        return Ok(());
    };
    let temporary = format!(".pi-review-{}", crate::id());
    let target = if before.is_some() {
        temporary.as_str()
    } else {
        leaf
    };
    let mut file = File::from(openat(
        &dir,
        target,
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::from_raw_mode(if image.executable { 0o755 } else { 0o644 }),
    )?);
    let result = (|| -> Result<()> {
        file.write_all(&image.bytes)?;
        file.sync_all()?;
        if before.is_some() {
            ensure!(
                current_file(tree, path, 1_000_000)?.as_ref() == before,
                "Review target changed. Preserving edits."
            );
            renameat(&dir, target, &dir, leaf)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(&dir, target, AtFlags::empty());
    }
    result
}
