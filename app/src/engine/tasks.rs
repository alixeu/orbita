use anyhow::Result;
use orbita::{Runtime, pi::sessions::display_text, workflow::activity};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

pub fn stop(repo: &Path, id: &str, revision: i64) -> Result<Value> {
    Runtime::open(repo)?.stop_workflow(id, revision)
}

pub fn activity(repo: &Path, id: &str) -> Result<Activity> {
    let data = activity::read(&Runtime::open(repo)?, id)?;
    Ok(serde_json::from_value(data)?)
}

pub fn integrate(repo: &Path, ids: &[String]) -> Result<String> {
    let result = Runtime::open(repo)?.integrate_tasks(ids)?;
    Ok(report(&result))
}

fn report(result: &Value) -> String {
    let mut lines = vec![if result["passed"] == true {
        "组合检查通过".to_owned()
    } else {
        "组合检查未通过".to_owned()
    }];
    for (label, key) in [("基线", "base"), ("组合提交", "combined")] {
        if let Some(sha) = result[key].as_str() {
            lines.push(format!("{label}  {sha}"));
        }
    }
    for (name, check) in result["checks"].as_object().into_iter().flatten() {
        if let Some(exit) = check["exit"].as_i64() {
            lines.push(format!("{name}  ·  exit {exit}"));
        }
    }
    for failure in result["failures"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(failure.to_owned());
    }
    display_text(&lines.join("\n"))
}

#[derive(Default, Deserialize)]
pub struct Activity {
    pub threads: Vec<Thread>,
    pub messages: Vec<Message>,
}

#[derive(Deserialize)]
pub struct Thread {
    pub id: String,
    pub task_id: String,
    pub parent: Option<String>,
    pub role: String,
    pub generation: i64,
    pub status: String,
    pub title: String,
    pub result: String,
}

#[derive(Deserialize)]
pub struct Message {
    pub id: String,
    pub sender: String,
    pub recipient: String,
    pub status: String,
    pub summary: String,
}

impl Activity {
    // Mailbox nodes and scheduler tasks can share a role and a task ID.
    // Only the projected thread ID identifies a parent or message endpoint.
    pub fn tree(&self) -> Vec<(usize, usize)> {
        let mut rows = Vec::new();
        let mut stack = self
            .threads
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, t)| t.parent.is_none())
            .map(|(index, _)| (index, 0))
            .collect::<Vec<_>>();
        while let Some((index, depth)) = stack.pop() {
            rows.push((index, depth));
            let parent = &self.threads[index].id;
            for (i, child) in self.threads.iter().enumerate().rev() {
                if child.parent.as_ref() == Some(parent) {
                    stack.push((i, depth + 1));
                }
            }
        }
        rows
    }

    pub fn messages_for(&self, selected: Option<&Thread>) -> String {
        self.messages
            .iter()
            .filter(|message| {
                selected.is_none_or(|t| t.id == message.sender || t.id == message.recipient)
            })
            .map(|message| {
                format!(
                    "{}  →  {}\n{}  ·  {}\n{}",
                    message.sender, message.recipient, message.id, message.status, message.summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}
