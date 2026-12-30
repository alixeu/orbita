use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::Value;

use super::{Db, StaleTask, Task};
use crate::{redact, string};

/// Titles already written in English can be named at admission. Other languages
/// are translated by the planner before the first task checkout.
fn english_slug(text: &str) -> Option<String> {
    if !text.is_ascii() {
        return None;
    }
    let words = redact(text)
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join("-");
    let slug = words
        .split('-')
        .filter(|s| *s != "orbita")
        .collect::<Vec<_>>()
        .join("-");
    let slug = slug[..slug.len().min(48)].trim_end_matches('-');
    (!slug.is_empty()).then(|| slug.to_owned())
}

pub(crate) fn valid_branch_slug(slug: &str) -> bool {
    (1..=48).contains(&slug.len())
        && !slug.split('-').any(|word| word == "orbita")
        && slug
            .split('-')
            .all(|w| !w.is_empty() && w.bytes().all(|c| c.is_ascii_lowercase()))
}

impl Db<'_> {
    pub(super) fn new_branch(
        &self,
        spec: &Value,
        parent: Option<&str>,
        suggestion: Option<&str>,
    ) -> Result<String> {
        let parent_prefix = if let Some(id) = parent {
            let branch = self.root_task(&self.get(id)?)?.branch;
            if branch.is_empty() {
                return Ok(String::new());
            }
            Some(
                branch
                    .strip_suffix("/main")
                    .context("Missing parent branch group")?
                    .to_owned(),
            )
        } else {
            None
        };
        let topic = if let Some(slug) = suggestion {
            ensure!(
                valid_branch_slug(slug),
                "Expected a short lowercase English branch slug."
            );
            slug.to_owned()
        } else if let Some(slug) = english_slug(string(spec, "title")?) {
            slug
        } else {
            return Ok(String::new());
        };
        let name = |topic: &str| match &parent_prefix {
            Some(group) => format!("{group}/{topic}"),
            None => format!("{topic}/main"),
        };
        let available = |branch: &str| -> Result<bool> {
            Ok(!self.scalar::<bool>(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE branch=?)",
                [branch],
            )?)
        };
        let branch = name(&topic);
        if available(&branch)? {
            return Ok(branch);
        }
        if let Some(objective) = english_slug(string(spec, "objective")?) {
            let detail = objective
                .strip_prefix(&topic)
                .unwrap_or(&objective)
                .trim_matches('-');
            if !detail.is_empty() {
                let branch = name(&format!("{topic}-{detail}"));
                if available(&branch)? {
                    return Ok(branch);
                }
            }
        }
        let mut followup = format!("{topic}-follow-up");
        loop {
            let branch = name(&followup);
            if available(&branch)? {
                return Ok(branch);
            }
            const WORDS: [&str; 8] = [
                "maple", "birch", "cedar", "elm", "pine", "oak", "ash", "willow",
            ];
            followup.push('-');
            followup.push_str(WORDS[usize::from(uuid::Uuid::new_v4().as_bytes()[0]) % WORDS.len()]);
        }
    }

    pub(crate) fn name_branch(&self, task: &Task, slug: &str) -> Result<String> {
        let branch = self.new_branch(&task.spec, task.parent_id.as_deref(), Some(slug))?;
        ensure!(!branch.is_empty(), "Name the parent branch first.");
        ensure!(
            self.execute(
                "UPDATE tasks SET branch=? WHERE id=? AND generation=? AND branch=''",
                params![branch, task.id, task.generation]
            )? == 1,
            StaleTask(task.id.clone())
        );
        Ok(branch)
    }

    /// Ensure a task has a valid Git branch name without requiring an LLM `name_branch` call.
    /// Uses an explicit slug if supplied, else derives from ASCII title, else deterministic `work-<alpha>`.
    pub(crate) fn ensure_task_branch(
        &self,
        task: &Task,
        suggestion: Option<&str>,
    ) -> Result<String> {
        if !task.branch.is_empty() {
            return Ok(task.branch.clone());
        }
        let slug = match suggestion.filter(|s| valid_branch_slug(s)) {
            Some(s) => s.to_owned(),
            None => {
                english_slug(string(&task.spec, "title").unwrap_or_default()).unwrap_or_else(|| {
                    // Map hex task ID prefix to lowercase ASCII letters so it satisfies `valid_branch_slug`.
                    let alpha: String = task
                        .id
                        .bytes()
                        .take(8)
                        .map(|b| match b {
                            b'0'..=b'9' => (b'a' + (b - b'0')) as char,
                            b'a'..=b'f' => (b'k' + (b - b'a')) as char,
                            _ => 'x',
                        })
                        .collect();
                    format!("work-{alpha}")
                })
            }
        };
        self.name_branch(task, &slug)
    }
}
