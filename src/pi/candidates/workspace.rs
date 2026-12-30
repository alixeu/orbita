//! A virtual delivery tree over the live project snapshot for candidate inspection.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::brainstorming::inspection;

pub(in crate::pi) struct Workspace<'a> {
    pub(super) tree: &'a Path,
    roots: BTreeSet<String>,
    validation: Value,
}

fn walk_tree(tree: &Path, mut on_dir: impl FnMut(&str), mut on_file: impl FnMut(String)) {
    let mut stack = vec![String::new()];
    while let Some(prefix) = stack.pop() {
        let abs = if prefix.is_empty() {
            tree.to_owned()
        } else {
            tree.join(&prefix)
        };
        let Ok(entries) = std::fs::read_dir(&abs) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name == ".git" || name == ".loopllm" {
                continue;
            }
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_symlink() {
                continue;
            }
            if meta.is_dir() {
                on_dir(&rel);
                stack.push(rel);
            } else if meta.is_file() && crate::settings::clean_path(&rel).is_ok() {
                on_file(rel);
            }
        }
    }
}

impl<'a> Workspace<'a> {
    pub(in crate::pi) fn new(tree: &'a Path, ctx: &Value) -> Self {
        let mut roots = BTreeSet::new();
        walk_tree(
            tree,
            |dir| {
                roots.insert(dir.to_owned());
            },
            |_| {},
        );
        Self {
            tree,
            roots,
            validation: json!({"version":ctx["version"],"spec":ctx["spec"],"operator_constraints":ctx["operator_constraints"],"operator_guidance":ctx["operator_guidance"]}),
        }
    }

    fn check_path(&self, path: &str) -> Result<()> {
        // A leading scratch directory can otherwise hide a whole frozen subtree.
        // Match complete path components, even when the draft has a new filename.
        let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
        if !self.roots.contains(parent) {
            for suffix in path.match_indices('/').map(|(i, _)| &path[i + 1..]) {
                if let Some((a, b)) = suffix.split_once('/')
                    && let Some((b, _)) = b.split_once('/')
                    && self.roots.contains(format!("{a}/{b}").as_str())
                {
                    bail!(
                        "{path} has an extra directory prefix and cannot be compared against the frozen baseline. Use {suffix}."
                    );
                }
            }
        }
        Ok(())
    }

    pub(super) fn validate(&self, data: &Value) -> Result<()> {
        inspection::validate_documents(data, &self.validation)?;
        for doc in data["documents"].as_array().unwrap() {
            self.check_path(crate::string(doc, "path")?)?;
        }
        Ok(())
    }

    fn scan(&self, docs: &[Value], page: Option<(&str, usize)>) -> Value {
        let submitted: BTreeSet<_> = docs.iter().filter_map(|d| d["path"].as_str()).collect();
        let anchors = inspection::anchor_targets(docs);
        let roots: BTreeSet<&str> = submitted
            .iter()
            .filter_map(|path| path.split_once('/').map(|(root, _)| root))
            .collect();
        let check_inbound = submitted.iter().any(|p| {
            crate::settings::clean_path(p).is_ok()
                && self
                    .tree
                    .join(p)
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.is_file())
        });
        let mut original = BTreeMap::new();
        let mut unread = BTreeSet::new();
        let mut queue = Vec::new();
        walk_tree(
            self.tree,
            |_| {},
            |path| {
                original.insert(path.clone(), String::new());
                if !inspection::markdown(&path) {
                    return;
                }
                let primary = submitted.contains(path.as_str());
                let related = path
                    .split_once('/')
                    .is_some_and(|(root, _)| roots.contains(root));
                if primary || related || anchors.contains(&path) || check_inbound {
                    queue.push((
                        if primary {
                            0
                        } else if anchors.contains(&path) {
                            1
                        } else if related {
                            2
                        } else {
                            3
                        },
                        path,
                    ));
                }
            },
        );
        queue.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut remaining = 32 * 1024 * 1024u64;
        for (_, path) in queue {
            let file = self.tree.join(&path);
            if let Ok(meta) = file.symlink_metadata()
                && meta.is_file()
                && meta.len() <= remaining
                && let Ok(body) = std::fs::read_to_string(file)
            {
                remaining = remaining.saturating_sub(body.len() as u64);
                original.insert(path, body);
            } else {
                unread.insert(path);
            }
        }
        let snapshot = inspection::Snapshot {
            original: &original,
            unread: &unread,
        };
        let mut report = match page {
            Some((kind, offset)) => snapshot.links_page(docs, kind, offset),
            None => snapshot.inspect(docs),
        };
        if check_inbound && !unread.is_empty() && page.is_none_or(|(kind, _)| kind == "inbound") {
            report["inbound_incomplete"] = json!(unread.len());
        }
        report
    }

    pub(super) fn inspect_links_page(&self, docs: &[Value], kind: &str, offset: usize) -> Value {
        self.scan(docs, Some((kind, offset)))
    }

    pub(super) fn inspect(&self, docs: &[Value]) -> Value {
        let mut problems = Vec::new();
        let mut report = self.scan(docs, None);
        if let Some(paths) = report["incomplete_baselines"].as_array() {
            problems.push(format!(
                "{} source file(s) could not be measured; see incomplete_baselines for paths",
                paths.len()
            ));
        }
        let errors: Vec<_> = docs
            .iter()
            .filter_map(|doc| {
                self.check_path(doc["path"].as_str()?)
                    .err()
                    .map(|e| e.to_string())
            })
            .collect();
        if !errors.is_empty() {
            problems.extend(errors.iter().cloned());
            report["path_errors"] = json!(errors);
        }
        if !problems.is_empty() {
            report["baseline_incomplete"] = json!(format!(
                "{}. Baseline is incomplete; do not assume size targets are met.",
                problems.join("; ")
            ));
        }
        report
    }
}
