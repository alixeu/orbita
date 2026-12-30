//! Editable app copies and frozen task views of orbita workflow definitions.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use orbita::{string, workflow::config};
use serde_json::Value;
use tempfile::{Builder, NamedTempFile};

mod draft;
mod history;
mod hooks;
pub mod recipe;
pub use draft::{delivery_issue, reference_spans};
pub use history::{HistoryEvent, history};
pub use hooks::{Event, Hook};

#[derive(Clone, Debug)]
enum Source {
    Editable(String),
    Import(PathBuf),
    Snapshot,
}

#[derive(Clone, Debug)]
pub struct Workflow {
    pub name: String,
    pub entry: String,
    pub roles: Vec<Role>,
    pub hooks: Vec<Hook>,
    definition: Value,
    source: Source,
}

#[derive(Clone, Debug, Default)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub model: String,
    pub web_search: bool,
}

impl Workflow {
    pub fn is_reply(&self) -> bool {
        self.definition["outcome"] == "reply"
    }

    pub fn from_text(text: &str) -> Result<Self> {
        let snapshot = orbita::workflow::template::parse(text)?;
        Self::editable(&snapshot)
    }

    pub fn definition(&self) -> &Value {
        &self.definition
    }

    /// Import a source file, including its relative role and sample prompts.
    pub fn read(path: &Path) -> Result<Self> {
        let snapshot = config::load(path)?;
        Self::project(
            config::definition(&snapshot)?,
            Source::Import(path.canonicalize()?),
        )
    }

    /// Reopen an app-owned copy that can be saved back to the same path.
    pub fn read_copy(path: &Path) -> Result<Self> {
        let snapshot = config::load(path)?;
        Self::editable(&snapshot)
    }

    fn editable(snapshot: &Value) -> Result<Self> {
        Self::project(
            config::definition(snapshot)?,
            Source::Editable(string(snapshot, "digest")?.to_owned()),
        )
    }

    /// The same canonical definition digest recorded on workflow tasks.
    pub fn copy_digest(&self) -> Option<&str> {
        match &self.source {
            Source::Editable(digest) => Some(digest),
            _ => None,
        }
    }

    /// Frozen prompts are literal text, even when they look like file paths.
    pub fn from_definition(definition: &Value) -> Result<Self> {
        Self::project(definition, Source::Snapshot)
    }

    fn project(definition: &Value, source: Source) -> Result<Self> {
        let name = string(definition, "name")?;
        let entry = string(definition, "entry")?;
        let pool = definition["roles"]
            .as_object()
            .context("Missing workflow roles")?;
        let mut roles = Vec::with_capacity(pool.len());
        for (id, raw) in pool {
            config::validate_role_fields(id, raw)?;
            if let Some(targets) = raw.get("wait_for") {
                orbita::strings(targets)?;
            }
            roles.push(Role {
                id: id.clone(),
                name: raw["name"].as_str().unwrap_or(id).to_owned(),
                description: raw["description"].as_str().unwrap_or_default().to_owned(),
                prompt: string(raw, "prompt")?.to_owned(),
                model: raw["model"].as_str().unwrap_or_default().to_owned(),
                web_search: orbita::workflow::roles::uses_native_search(raw),
            });
        }
        roles.sort_by_key(|role| role.id != entry);
        let hooks = hooks::project(definition, &roles, entry)?;
        Ok(Self {
            name: name.to_owned(),
            entry: entry.to_owned(),
            roles,
            hooks,
            definition: definition.clone(),
            source,
        })
    }

    fn ensure_editable(&self) -> Result<()> {
        ensure!(
            !matches!(self.source, Source::Snapshot),
            "Task workflow snapshots are read-only"
        );
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.ensure_editable()?;
        ensure!(
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json")),
            "Choose a .json file for the workflow copy"
        );
        let directory = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(directory)?;
        if let Source::Import(original) = &self.source
            && path.try_exists()?
        {
            ensure!(
                path.canonicalize()? != *original,
                "Choose a different path for the imported workflow copy"
            );
        }
        let file = checked_file(&self.definition, directory)?;
        file.as_file().sync_all()?;
        file.persist(path)
            .with_context(|| format!("Saving workflow {}", path.display()))?;
        Ok(())
    }
}

// config::load is the public schema validator. Validate the exact bytes that
// will be atomically published and reject any second expansion of frozen text.
fn checked_file(definition: &Value, directory: &Path) -> Result<NamedTempFile> {
    let mut file = Builder::new().suffix(".json").tempfile_in(directory)?;
    serde_json::to_writer_pretty(&mut file, definition)?;
    writeln!(file)?;
    let snapshot = config::load(file.path())?;
    ensure!(
        config::definition(&snapshot)? == definition,
        "The workflow copy must contain inline prompt text"
    );
    Ok(file)
}
