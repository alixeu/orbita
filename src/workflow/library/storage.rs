use std::{fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};

use super::Shelf;

const FILE: &str = "collection.json";

pub fn load(root: &Path) -> Result<Shelf> {
    let path = root.join(FILE);
    let source = match fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Shelf::default()),
        Err(error) => return Err(error.into()),
    };
    let value = super::config::draft_json(&source)
        .with_context(|| format!("无法解析协作库 {}", path.display()))?;
    let shelf: Shelf = serde_json::from_value(value).context("协作库格式无效。")?;
    shelf.validate()?;
    Ok(shelf)
}

pub fn save(root: &Path, previous: &Shelf, next: &Shelf) -> Result<()> {
    next.validate()?;
    fs::create_dir_all(root)?;
    // The collection file itself is replaced on each save. Lock the stable directory.
    let directory = fs::File::open(root)?;
    directory
        .try_lock()
        .context("其他窗口正在保存，请稍后重试。")?;
    ensure!(
        load(root)? == *previous,
        "协作库已更改，请重新加载后再保存。"
    );
    let mut draft = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer_pretty(&mut draft, next)?;
    draft.as_file().sync_all()?;
    draft.persist(root.join(FILE))?;
    directory.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[test]
fn reopens_rejects_stale_saves_and_preserves_invalid_data() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let initial = load(root)?;
    let next = super::tests::shelf();
    save(root, &initial, &next)?;
    assert_eq!(load(root)?, next);
    assert!(save(root, &initial, &initial).is_err());
    assert_eq!(load(root)?, next);
    let duplicate = serde_json::to_string(&next)?.replacen(
        "\"handler\":",
        "\"handler\":\"run_checks\",\"handler\":",
        1,
    );
    fs::write(root.join(FILE), &duplicate)?;
    assert!(load(root).is_err());
    assert!(save(root, &next, &initial).is_err());
    assert_eq!(fs::read_to_string(root.join(FILE))?, duplicate);
    fs::write(root.join(FILE), b"{}")?;
    assert!(load(root).is_err());
    assert!(save(root, &initial, &next).is_err());
    assert_eq!(fs::read(root.join(FILE))?, b"{}");
    Ok(())
}
