//! Project-owned trigger bindings are resolved only when admitting a new task.
use std::{collections::BTreeMap, fs::File, os::unix::fs::MetadataExt, path::Path};

use anyhow::{Context, Result, ensure};
use rustix::fs::{Mode, OFlags, openat};
use serde_json::Value;

use super::{Settings, clean_path, reserved_git_path};
use crate::Runtime;

pub(super) fn validate(bindings: &BTreeMap<String, String>) -> Result<()> {
    for (trigger, relative) in bindings {
        ensure!(
            matches!(
                trigger.as_str(),
                "github_run" | "github_plan" | "telegram_task" | "telegram_brainstorm" | "scout"
            ),
            "Unknown setting workflows.{trigger}."
        );
        validate_path(relative).with_context(|| format!("Invalid workflows.{trigger} path."))?;
    }
    Ok(())
}

fn validate_path(relative: &str) -> Result<()> {
    clean_path(relative)?;
    ensure!(
        relative.trim() == relative
            && !relative.starts_with('~')
            && !relative.contains(':')
            && !reserved_git_path(relative)
            && !relative.split('/').any(|part| {
                let key = part.to_ascii_lowercase();
                matches!(
                    key.as_str(),
                    ".loop.toml"
                        | ".loopllm"
                        | ".ssh"
                        | ".aws"
                        | ".npmrc"
                        | ".netrc"
                        | "id_rsa"
                        | "id_ed25519"
                ) || key.starts_with(".env")
                    || key.contains("credentials")
                    || key.contains("secret")
                    || key.ends_with(".pem")
                    || key.ends_with(".key")
            }),
        "Expected a non-private project-relative workflow path."
    );
    Ok(())
}

/// Open beneath a trusted directory without following links, including in intermediate components.
pub(crate) fn open_workflow_file(root: &Path, relative: &str) -> Result<File> {
    validate_path(relative)?;
    let mut file = crate::state::open_nofollow(root)?;
    for part in relative.split('/') {
        file = File::from(openat(
            &file,
            part,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
    }
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "Expected a regular workflow file without hard links."
    );
    Ok(file)
}

// A negative lookup needs no file reads, but an operator may add a binding while the
// scheduler is running. Check inode replacement and in-place edits without following links.
pub(super) fn operator_stamp(meta: &std::fs::Metadata) -> (u64, u64, i64, i64) {
    (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
}

impl Runtime {
    /// Resolve only an explicitly configured trigger. Recovery uses the saved snapshot directly.
    pub fn bound_workflow(&self, trigger: &str) -> Result<Option<Value>> {
        if !self.settings.workflows.contains_key(trigger)
            && let Some(stamp) = self.settings.operator_stamp
            && operator_stamp(&self.root.join(".loop.toml").symlink_metadata()?) == stamp
        {
            return Ok(None);
        }
        ensure!(
            self.root.canonicalize()? == self.root,
            "The workflow project root cannot traverse a symlink."
        );
        let current = Settings::load(&self.root, &self.store.directory)?;
        let Some(relative) = current.workflows.get(trigger) else {
            return Ok(None);
        };
        self.preflight_bound_workflow(&self.root.join(relative))
            .map(Some)
            .with_context(|| format!("Invalid workflows.{trigger}."))
    }
}

#[cfg(test)]
mod tests;
