//! Manual JSON exchange uses the same compare-and-save path as the library editor.
use anyhow::Result;
pub use orbita::workflow::library::Bundle;
use orbita::workflow::library::Shelf;
use std::path::Path;

pub fn import(root: &Path, current: &Shelf, bundle: &Bundle) -> Result<Shelf> {
    let next = bundle.merge(current)?;
    super::save(root, current, &next)?;
    Ok(next)
}
