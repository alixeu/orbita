//! An organization is a source format only. Snapshots contain the ordinary workflow schema.
use std::{collections::HashSet, io, path::Path};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{fields, identifier, text};
use crate::settings::{clean_path, open_workflow_file, reserved_git_path};

#[derive(Debug, Clone)]
pub struct Organization {
    pub name: String,
    pub description: String,
    pub entry: String,
    pub roles: Vec<Value>,
    pub hooks: Vec<Value>,
    pub collaboration_rules: Vec<String>,
    pub hook_rules: Vec<String>,
    pub note: Option<String>,
}

impl Organization {
    /// Project the ordered source records into runtime scopes, leaving prompts unexpanded.
    pub fn definition(&self) -> Value {
        let mut result = json!({"name":self.name,"entry":self.entry,"roles":{},"hooks":{}});
        for role in &self.roles {
            result["roles"][role["id"].as_str().unwrap()] = without(role, &["id", "department"]);
        }
        for hook in &self.hooks {
            let scope = match hook["owner"].as_str() {
                Some(owner) => &mut result["roles"][owner],
                None => &mut result,
            };
            let event = hook["event"].as_str().unwrap();
            let items = &mut scope["hooks"][event];
            if items.is_null() {
                *items = json!([]);
            }
            items.as_array_mut().unwrap().push(without(
                hook,
                &["id", "owner", "event", "condition", "action", "shortcut"],
            ));
        }
        result
    }
}

fn without(item: &Value, metadata: &[&str]) -> Value {
    let mut object = item.as_object().unwrap().clone();
    for key in metadata {
        object.remove(*key);
    }
    Value::Object(object)
}

pub fn load(path: &Path) -> Result<Organization> {
    let base = directory(path)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("Invalid organization filename")?;
    let source = io::read_to_string(open_workflow_file(base, name)?)?;
    from_source(path, &source, base)
}

pub(super) fn directory(path: &Path) -> Result<&Path> {
    let base = path.parent().context("Missing organization directory")?;
    Ok(if base.as_os_str().is_empty() {
        Path::new(".")
    } else {
        base
    })
}

pub(super) fn from_source(path: &Path, source: &str, root: &Path) -> Result<Organization> {
    let base = directory(path)?
        .strip_prefix(root)
        .context("Organization outside workflow root")?;
    let base = base
        .components()
        .filter(|c| *c != std::path::Component::CurDir)
        .collect::<std::path::PathBuf>();
    let value = super::parse::decode(path, source, true)?;
    assemble(value, |file| {
        let relative = base.join(file);
        let file = open_workflow_file(root, relative.to_str().context("Invalid fragment path")?)?;
        Ok(io::read_to_string(file)?)
    })
}

/// Only the supplied reader can access fragment contents. Prompts remain source text.
pub fn parse(source: &str, read: impl Fn(&str) -> Result<String>) -> Result<Organization> {
    assemble(
        super::parse::decode(Path::new("organization.yaml"), source, true)?,
        read,
    )
}

fn strings(root: &Value, key: &str) -> Result<Vec<String>> {
    root[key]
        .as_array()
        .with_context(|| format!("{key} must be an array"))?
        .iter()
        .enumerate()
        .map(|(i, value)| Ok(text(value, &format!("{key}[{i}]"))?.to_owned()))
        .collect()
}

fn assemble(root: Value, read: impl Fn(&str) -> Result<String>) -> Result<Organization> {
    fields(
        &root,
        "organization",
        &[
            "kind",
            "name",
            "description",
            "entry",
            "role_files",
            "hook_files",
            "roles",
            "hooks",
            "collaboration_rules",
            "hook_rules",
            "note",
        ],
    )?;
    ensure!(root["kind"] == "organization", "Expected kind organization");
    let mut files = HashSet::new();
    let mut records = |key: &str, list: &str| -> Result<Vec<Value>> {
        let mut items = match root.get(key) {
            None => Vec::new(),
            Some(value) => value
                .as_array()
                .with_context(|| format!("{key} must be an array"))?
                .clone(),
        };
        if root.get(list).is_some() {
            for file in strings(&root, list)? {
                clean_path(&file)?;
                ensure!(
                    file.trim() == file
                        && !file.starts_with('~')
                        && !file.contains(':')
                        && !reserved_git_path(&file),
                    "Invalid {list} path {file:?}"
                );
                ensure!(files.insert(file.clone()), "Duplicate fragment {file:?}");
                let source = read(&file).with_context(|| format!("Reading {file}"))?;
                let fragment = super::parse::decode(Path::new(&file), &source, true)
                    .with_context(|| format!("Parsing {file}"))?;
                let Value::Array(fragment) = fragment else {
                    anyhow::bail!("{file} must contain a sequence of {key}")
                };
                items.extend(fragment);
            }
        }
        let mut ids = HashSet::new();
        for (index, item) in items.iter().enumerate() {
            let at = format!("{key}[{index}]");
            let id = text(&item["id"], &format!("{at}.id"))?;
            ensure!(
                identifier(id) && ids.insert(id),
                "Invalid or duplicate {at}.id {id:?}"
            );
            text(&item["name"], &format!("{at}.name"))?;
        }
        Ok(items)
    };
    let result = Organization {
        name: text(&root["name"], "name")?.to_owned(),
        description: text(&root["description"], "description")?.to_owned(),
        entry: text(&root["entry"], "entry")?.to_owned(),
        collaboration_rules: strings(&root, "collaboration_rules")?,
        hook_rules: strings(&root, "hook_rules")?,
        note: root
            .get("note")
            .map(|v| text(v, "note").map(str::to_owned))
            .transpose()?,
        roles: records("roles", "role_files")?,
        hooks: records("hooks", "hook_files")?,
    };
    for role in &result.roles {
        let id = role["id"].as_str().unwrap();
        ensure!(role.get("hooks").is_none(), "Nested hooks in role {id}");
        for key in ["department", "description"] {
            text(&role[key], &format!("roles.{id}.{key}"))?;
        }
    }
    for hook in &result.hooks {
        let id = hook["id"].as_str().unwrap();
        for key in ["event", "condition", "action"] {
            text(&hook[key], &format!("hooks.{id}.{key}"))?;
        }
        if let Some(owner) = hook.get("owner") {
            ensure!(
                result.roles.iter().any(|role| role["id"] == *owner),
                "Unknown hooks.{id}.owner {owner}"
            );
        }
        if let Some(shortcut) = hook.get("shortcut") {
            let at = format!("hooks.{id}.shortcut");
            fields(shortcut, &at, &["name", "description"])?;
            for key in ["name", "description"] {
                text(&shortcut[key], &format!("{at}.{key}"))?;
            }
        }
    }
    super::validate(&result.definition())?;
    Ok(result)
}
