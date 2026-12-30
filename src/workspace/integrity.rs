//! A clean porcelain report can hide index flags, stat-cache hits and clean filters.
use super::*;

pub(crate) fn verify_visible_index(tree: &Path) -> Result<()> {
    for entry in git_bytes(tree, &["ls-files", "-v", "-z"])?
        .split(|b| *b == 0)
        .filter(|v| !v.is_empty())
    {
        ensure!(
            entry[0] == b'H',
            "Workspace preserved. Hidden or unresolved index entry (assume-unchanged or skip-worktree): {}",
            String::from_utf8_lossy(entry.get(2..).unwrap_or_default())
        );
    }
    Ok(())
}

/// Rehash files Git believes unchanged directly from disk. Do not refresh or
/// rewrite the operator's index, and never let attributes hide byte changes.
pub(super) fn verify_unreported(tree: &Path, changed: &BTreeSet<String>) -> Result<()> {
    let output = git_bytes(tree, &["ls-files", "-v", "--stage", "-z"])?;
    let mut batch = Vec::new();
    for row in output.split(|b| *b == 0).filter(|row| !row.is_empty()) {
        let row = std::str::from_utf8(row)?;
        let (meta, name) = row.split_once('\t').context("Invalid index entry.")?;
        let mut fields = meta.split_whitespace();
        ensure!(
            fields.next() == Some("H"),
            "Workspace preserved. Hidden or unresolved index entry (assume-unchanged or skip-worktree): {name}"
        );
        let mode = fields.next().context("Missing file mode.")?;
        let oid = fields.next().context("Missing blob identity.")?;
        ensure!(
            valid_sha(oid) && fields.next() == Some("0"),
            "Unverified index entry: {name}"
        );
        if changed.contains(name) {
            continue;
        }
        clean_path(name)?;
        let path = tree.join(name);
        if mode == "120000" {
            ensure!(
                fs::read_link(&path)?.as_os_str().as_bytes()
                    == git_bytes(tree, &["cat-file", "blob", oid])?,
                "Unreported link change: {name}"
            );
            continue;
        }
        ensure!(
            matches!(mode, "100644" | "100755"),
            "Cannot independently verify nested repository: {name}"
        );
        regular_or_deleted(tree, name)?;
        let file = fs::symlink_metadata(&path)?;
        ensure!(
            file.is_file() && (file.permissions().mode() & 0o111 != 0) == (mode == "100755"),
            "Unreported mode change: {name}"
        );
        batch.push((name, oid));
    }
    for part in batch.chunks(128) {
        let mut cmd = git_command(tree, &["hash-object", "--no-filters", "--"]);
        cmd.args(part.iter().map(|(name, _)| name));
        let hashes = checked(run_git(&mut cmd, None)?, "verify workspace bytes")?;
        let mut rows = std::str::from_utf8(&hashes.stdout)?.lines();
        for &(name, oid) in part {
            ensure!(
                rows.next() == Some(oid),
                "Unreported file change in {name}. Preserving unsaved workspace bytes."
            );
        }
        ensure!(
            rows.next().is_none(),
            "Unexpected workspace verification result."
        );
    }
    Ok(())
}
