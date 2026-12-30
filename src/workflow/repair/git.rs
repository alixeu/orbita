//! Match the inspector's literal, read-only Git queries. Only the selected file is read.
use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};

use super::{Image, LIMIT, Selection};
use crate::{Runtime, process, settings::valid_sha};

pub(super) struct Verified {
    pub before: Option<Image>,
    pub after: Option<Image>,
    pub head: Option<String>,
    pub diff: String,
}

struct Git<'a> {
    root: &'a Path,
    started: Instant,
}

impl Git<'_> {
    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut cmd = Command::new("/usr/bin/git");
        cmd.current_dir(self.root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .args([
                "--no-pager",
                "--literal-pathspecs",
                "--no-replace-objects",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.bigFileThreshold=2m",
                "-c",
                "diff.autoRefreshIndex=false",
                "-c",
                "submodule.recurse=false",
            ])
            .args(args);
        let timeout = Duration::from_secs(15).saturating_sub(self.started.elapsed());
        let output = process::run(&mut cmd, None, timeout, LIMIT, None)?;
        ensure!(
            output.status.success(),
            "Cannot verify review with git {}.",
            args[0]
        );
        Ok(output.stdout)
    }

    fn text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8(self.run(args)?)?
            .trim_end_matches('\n')
            .to_owned())
    }

    fn reference(&self, name: &str) -> Result<String> {
        let sha = self.text(&["show-ref", "--verify", "--hash", name])?;
        ensure!(valid_sha(&sha), "Invalid checkpoint.");
        Ok(sha)
    }

    fn source(&self, rt: &Runtime, selection: &Selection<'_>) -> Result<Option<String>> {
        let base = selection.base;
        let Some(id) = selection.task_id else {
            ensure!(
                self.text(&["rev-parse", "--verify", "HEAD"])? == base,
                "HEAD changed."
            );
            return Ok(None);
        };
        ensure!(crate::valid_id(id), "Expected a full task ID.");
        let task = rt.store.get(id)?;
        let (branch, owner, saved) = super::review_binding(&task)?;
        ensure!(saved == base, "The saved baseline changed.");
        let head = self.reference(&branch)?;
        ensure!(
            self.reference(&owner)? == head,
            "Task branch ownership changed."
        );
        self.run(&["merge-base", "--is-ancestor", base, &head])?;
        Ok(Some(head))
    }

    fn image(&self, rev: &str, path: &str) -> Result<Option<Image>> {
        let entry = String::from_utf8(self.run(&["ls-tree", "-z", rev, "--", path])?)?;
        if entry.is_empty() {
            return Ok(None);
        }
        let (meta, name) = entry.split_once('\t').context("Invalid Git entry.")?;
        let mut fields = meta.split_whitespace();
        let mode = fields.next();
        ensure!(
            name.strip_suffix('\0') == Some(path)
                && matches!(mode, Some("100644" | "100755"))
                && fields.next() == Some("blob"),
            "Expected a regular Git file."
        );
        let oid = fields
            .next()
            .filter(|id| valid_sha(id))
            .context("Invalid blob.")?;
        let bytes = self.run(&["cat-file", "blob", oid])?;
        Runtime::validate_input_text(&bytes)?;
        Ok(Some(Image {
            bytes,
            executable: mode == Some("100755"),
        }))
    }

    fn diff(&self, base: &str, head: Option<&str>, path: &str) -> Result<String> {
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-color",
            "--ignore-submodules=dirty",
            "--submodule=short",
            "--no-relative",
            base,
        ];
        args.extend(head);
        args.extend(["--patch", "--", path]);
        Ok(String::from_utf8(self.run(&args)?)?)
    }
}

// Keep the exact header, line endings and final-newline marker of review::Git::addition.
fn addition(path: &str, bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() {
        return Ok("New empty file.".into());
    }
    let text = std::str::from_utf8(bytes)?;
    let mut diff = format!(
        "--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        text.lines().count()
    );
    for line in text.split_inclusive('\n') {
        diff.push('+');
        diff.push_str(line);
    }
    if !text.ends_with('\n') {
        diff.push_str("\n\\ No newline at end of file\n");
    }
    Ok(diff)
}

pub(super) fn verify(rt: &Runtime, selection: &Selection<'_>) -> Result<Verified> {
    let path = selection.path;
    Runtime::validate_input_name(path)?;
    ensure!(
        valid_sha(selection.base) && !selection.diff.is_empty() && selection.diff.len() <= LIMIT,
        "Expected a full baseline and a bounded, nonempty patch."
    );
    let git = Git {
        root: &rt.root,
        started: Instant::now(),
    };
    ensure!(
        !rt.root.join(".git").symlink_metadata()?.is_symlink(),
        "Invalid Git metadata."
    );
    // Even a read-only diff or preparing a checkout may run repository-defined filters.
    let keys = git.run(&["config", "--null", "--name-only", "--list"])?;
    let has_filter = std::str::from_utf8(&keys)?.split_terminator('\0').any(|key| {
        matches!(key.rsplit_once('.'), Some((driver, "clean" | "smudge" | "process")) if driver.starts_with("filter."))
    });
    ensure!(
        !has_filter,
        "Cannot freeze input with repository-defined Git filters."
    );
    let head = git.source(rt, selection)?;
    let before = git.image(selection.base, path)?;
    let after = if let Some(head) = &head {
        git.image(head, path)?
    } else {
        rt.review_file(path, LIMIT)?
    };
    ensure!(before != after, "No change to the selected file.");
    let patch = git.diff(selection.base, head.as_deref(), path)?;
    let diff = if head.is_none() && patch.is_empty() && before.is_none() {
        let other = git.run(&[
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--",
            path,
        ])?;
        ensure!(
            other.strip_suffix(&[0]) == Some(path.as_bytes()),
            "Not an untracked file."
        );
        addition(path, &after.as_ref().context("Missing file.")?.bytes)?
    } else {
        // A staged deletion can also leave a new, untracked file at the same path.
        // Never attach that unrelated file as the postimage of the deletion.
        if head.is_none() && after.is_some() {
            let tracked = git.run(&["ls-files", "-z", "--cached", "--", path])?;
            ensure!(
                tracked.strip_suffix(&[0]) == Some(path.as_bytes()),
                "The selection is not a single tracked change."
            );
        }
        ensure!(
            !patch.lines().any(|line| line.starts_with("Binary files ")),
            "Binary diff."
        );
        patch
    };
    ensure!(diff == selection.diff, "The selected diff changed.");
    ensure!(
        git.source(rt, selection)? == head
            && (head.is_some() || rt.review_file(path, LIMIT)? == after),
        "The source changed while reading the file."
    );
    Ok(Verified {
        before,
        after,
        head,
        diff,
    })
}
