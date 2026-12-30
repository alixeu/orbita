//! Read the committed Markdown baseline for the delivery manifest.

use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, ensure};

use super::repository_path;
use crate::workspace::git_bytes;

// The operator checkout may hold unrelated private or unsaved documents.
// Read only regular Git objects from the exact task baseline, never live files.
pub(in crate::brainstorming) fn baseline_markdown(
    root: &Path,
    base: &str,
) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    if base == crate::settings::UNBORN_BASE {
        return Ok(files);
    }
    ensure!(
        crate::settings::valid_sha(base),
        "Invalid document baseline."
    );
    let listing = git_bytes(root, &["ls-tree", "-rlz", base])?;
    let mut names = Vec::new();
    let mut objects = String::new();
    let mut total = 0usize;
    for raw in listing.split(|b| *b == 0) {
        let Ok(entry) = std::str::from_utf8(raw) else {
            continue;
        };
        let Some((header, path)) = entry.split_once('\t') else {
            continue;
        };
        let fields = header.split_whitespace().collect::<Vec<_>>();
        let ["100644" | "100755", "blob", oid, size] = fields.as_slice() else {
            continue;
        };
        let size: usize = size.parse()?;
        if size > 1_000_000
            || repository_path(path).is_err()
            || !super::super::inspection::markdown(path)
            || path.starts_with(".loopllm/")
        {
            continue;
        }
        objects.push_str(oid);
        objects.push('\n');
        names.push((path, size));
        total = total
            .checked_add(size + 128)
            .context("Publication materials too large.")?;
        ensure!(
            total <= 64_000_000,
            "Publication materials exceed the snapshot budget."
        );
    }
    if names.is_empty() {
        return Ok(files);
    }
    let mut cmd = crate::workspace::git_command(root, &["cat-file", "--batch"]);
    let out = crate::process::run(
        &mut cmd,
        Some(objects.as_bytes()),
        std::time::Duration::from_secs(60),
        total,
        None,
    )?;
    ensure!(
        out.status.success(),
        "Could not read baseline document objects."
    );
    let mut bytes = out.stdout.as_slice();
    for (path, size) in names {
        let start = bytes
            .iter()
            .position(|b| *b == b'\n')
            .context("Missing document object.")?
            + 1;
        let raw = bytes
            .get(start..start + size)
            .context("Incomplete document object.")?;
        if let Ok(text) = std::str::from_utf8(raw)
            && !text.contains('\0')
        {
            files.insert(path.into(), text.into());
        }
        bytes = bytes
            .get(start + size + 1..)
            .context("Incomplete document snapshot.")?;
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::git_text;

    #[test]
    fn publication_reads_only_regular_committed_markdown() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        crate::test_support::init_repo(root)?;
        std::fs::create_dir(root.join("docs"))?;
        std::fs::write(root.join("docs/baseline.md"), "frozen\n")?;
        std::os::unix::fs::symlink("baseline.md", root.join("docs/alias.md"))?;
        git_bytes(root, &["add", "docs"])?;
        git_bytes(root, &["commit", "-qm", "baseline"])?;
        let base = git_text(root, &["rev-parse", "HEAD"])?;
        std::fs::write(root.join("docs/baseline.md"), "private changes")?;
        std::fs::write(root.join("docs/private.md"), "private material")?;
        let files = baseline_markdown(root, &base)?;
        assert_eq!(files.len(), 1);
        assert_eq!(files["docs/baseline.md"], "frozen\n");
        Ok(())
    }
}
