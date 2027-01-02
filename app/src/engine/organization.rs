//! Read-only organization view. Only explicitly imported workflows enter the library.
use anyhow::{Context, Result};
use orbita::workflow::config::organization;
use std::{collections::HashMap, path::Path};

#[derive(rust_embed::Embed)]
#[folder = "assets/nexus/"]
struct Example;

pub struct Organization {
    pub name: String,
    pub description: String,
    pub entry: usize,
    pub roles: Vec<Role>,
    pub hooks: Vec<Hook>,
    pub collaboration_rules: Vec<String>,
    pub hook_rules: Vec<String>,
    pub note: Option<String>,
}

pub struct Role {
    pub id: String,
    pub name: String,
    pub department: String,
    pub description: String,
    pub delegates: Vec<usize>,
}

pub struct Hook {
    pub name: String,
    pub owner: Option<usize>,
    pub event: String,
    pub condition: String,
    pub action: String,
    pub target: Option<usize>,
    pub mode: String,
    pub shortcut: Option<(String, String)>,
}

pub fn bundled() -> Result<Organization> {
    let file = |name: &str| {
        let asset = Example::get(name).with_context(|| format!("未找到演示文件 {name}"))?;
        Ok(String::from_utf8(asset.data.into_owned())?)
    };
    let source = organization::parse(&file("organization.yaml")?, file)?;
    Ok(project(source))
}

pub fn read(path: &Path) -> Result<Organization> {
    organization::load(path).map(project)
}

// Resolve the validated IDs once. The view never looks up a display name or reads a file.
fn project(source: organization::Organization) -> Organization {
    let indices: HashMap<_, _> = source
        .roles
        .iter()
        .enumerate()
        .map(|(i, r)| (r["id"].as_str().unwrap(), i))
        .collect();
    let index = |id: &str| indices[id];
    let roles = source
        .roles
        .iter()
        .map(|role| Role {
            id: role["id"].as_str().unwrap().into(),
            name: role["name"].as_str().unwrap().into(),
            department: role["department"].as_str().unwrap().into(),
            description: role["description"].as_str().unwrap().into(),
            delegates: role["delegates"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|id| index(id.as_str().unwrap()))
                .collect(),
        })
        .collect();
    let hooks = source
        .hooks
        .iter()
        .map(|hook| Hook {
            name: hook["name"].as_str().unwrap().into(),
            owner: hook["owner"].as_str().map(index),
            event: hook["event"].as_str().unwrap().into(),
            condition: hook["condition"].as_str().unwrap().into(),
            action: hook["action"].as_str().unwrap().into(),
            target: hook["handler"]
                .as_str()
                .unwrap()
                .strip_prefix("agent:")
                .map(index),
            mode: if hook["async"] == true {
                "async"
            } else {
                "sync"
            }
            .into(),
            shortcut: hook.get("shortcut").map(|s| {
                (
                    s["name"].as_str().unwrap().into(),
                    s["description"].as_str().unwrap().into(),
                )
            }),
        })
        .collect();
    Organization {
        name: source.name,
        description: source.description,
        entry: index(&source.entry),
        roles,
        hooks,
        collaboration_rules: source.collaboration_rules,
        hook_rules: source.hook_rules,
        note: source.note,
    }
}
