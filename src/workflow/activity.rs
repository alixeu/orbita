//! Read-only desktop projection of the current scheduler tree and its mailboxes.
//! A task can exist before its first tool call. Never create a node to display it.
use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Map, Value, json};

use super::threads::{history, sessions};
use crate::orchestration::{
    assignments::implementation,
    dag,
    model::{WorkNode, WorkState},
};
use crate::store::{Db, Task};
use crate::{Runtime, array_items, pi::sessions::display_text, string};

mod executions;
use executions::current_executions;
pub use executions::executions;
mod messages;
#[cfg(test)]
mod tests;

const MAX_THREADS: usize = 256;

fn preview(text: &str, limit: usize) -> String {
    display_text(text.trim()).chars().take(limit).collect()
}

/// The display ID is also the endpoint for every projected edge. A scheduler
/// task, its local mailbox root and a researcher's request can all alias it.
#[derive(Default)]
struct Activity {
    threads: Vec<Value>,
    tasks: Map<String, Value>,
    nodes: Map<String, Value>,
}

pub fn read(rt: &Runtime, id: &str) -> Result<Value> {
    rt.store.read(|db| {
        let selected = db.get(id)?;
        if selected.source == "chat" {
            return Ok(json!({"threads":[],"messages":[]}));
        }
        let mut activity = Activity::default();
        let root = match db.root_task(&selected) {
            Ok(root) => root,
            Err(error) if crate::store::is_database_error(&error) => return Err(error),
            Err(_) => return Ok(archived(&selected)),
        };
        if root.parent_id.is_none()
            && root.workflow_definition().is_ok()
            && root.phase != "cancelled"
        {
            activity.append(db, &root, None)?;
            if root.mode.is_development() && root.data["children"].is_array() {
                // Only the ordered, revision-checked plan authorizes traversal.
                // A historical parent_id alone cannot connect two tasks.
                let plan = match db.development_tree(&root) {
                    Ok(plan) => plan,
                    Err(error) if crate::store::is_database_error(&error) => return Err(error),
                    Err(_) => return Ok(archived(&selected)),
                };
                for row in plan.iter().skip(1) {
                    if activity.threads.len() == MAX_THREADS {
                        break;
                    }
                    let node = &row["node"];
                    let parent = string(node, "parent_id")?;
                    if node["phase"] == "cancelled" || !activity.tasks.contains_key(parent) {
                        continue;
                    }
                    let child = db.get(string(node, "node_id")?)?;
                    if child.data["agent_workflow"] == root.data["agent_workflow"]
                        && child.data["agent_workflow_digest"] == root.data["agent_workflow_digest"]
                    {
                        activity.append(db, &child, Some(&db.get(parent)?))?;
                    }
                }
            }
        }
        // An archived plan or retired selection has no provable live family.
        if !activity.tasks.contains_key(&selected.id) {
            return Ok(archived(&selected));
        }
        sessions::unique(&activity.threads, "id")?;
        let messages = activity.messages(db)?;
        Ok(json!({"threads":activity.threads,"messages":messages}))
    })
}

fn archived(task: &Task) -> Value {
    json!({"threads":[task_row(task,&task.id,None)],"messages":[]})
}

fn task_row(task: &Task, id: &str, parent: Option<&str>) -> Value {
    let role = task.data["workflow_role"].as_str().or_else(|| {
        if task.parent_id.is_some() {
            task.data["implementation_role"].as_str()
        } else {
            task.data["agent_workflow"]["definition"]["entry"].as_str()
        }
    });
    let summary = if task.phase == "done" {
        task.data["review"]["summary"]
            .as_str()
            .or_else(|| task.data["summary"].as_str())
    } else {
        None
    };
    json!({"id":id,"task_id":task.id,"parent":parent,"generation":task.generation,"status":task.phase,
        "role":preview(role.unwrap_or_default(),80),"title":preview(task.spec["title"].as_str().unwrap_or_default(),160),
        "result":preview(summary.unwrap_or_default(),320)})
}

impl Activity {
    fn bind(&mut self, node: &WorkNode, id: &str) {
        self.nodes.insert(
            node.node_id.clone(),
            json!({"id":id,"task":node.root_task_id,"generation":node.generation}),
        );
    }

    fn append(&mut self, db: &Db<'_>, task: &Task, owner: Option<&Task>) -> Result<()> {
        let version = dag::plan_version(task);
        let mut launches = current_executions(db, task)?;
        let mut by_session = std::collections::HashMap::new();
        for (&event, info) in &launches {
            let key = string(info, "session_id")?.to_owned();
            let latest = by_session.entry(key).or_insert(event);
            *latest = event.max(*latest);
        }
        let mut enrich = |row: &mut Value, session: Option<&str>, node: Option<&WorkNode>| {
            row["session_id"] = json!(session);
            if let Some(info) = session
                .and_then(|s| by_session.get(s))
                .and_then(|id| launches.remove(id))
                && info["version"].as_i64().is_none_or(|v| v == version)
                && (node.is_none_or(|n| n.parent_id.is_none()) && info["node_id"] == task.id
                    || node.is_some_and(|n| {
                        info["node_id"] == n.node_id
                            && (info["generation"] == n.generation
                                || n.parent_id.is_none() && info["generation"].is_null())
                    }))
            {
                if info["hook_only"] == true {
                    row["parent"] = Value::Null;
                }
                if info["title"].as_str().is_some_and(|s| !s.is_empty()) {
                    row["title"] = info["title"].clone();
                }
                row["execution"] = info;
            }
        };
        let root = dag::find_root_node(db, &task.id, task.revision, version)?
            .filter(|n| n.work_state != WorkState::Cancelled);
        let session = sessions::latest(db, task, root.as_ref())?;
        let mut id = session
            .as_deref()
            .unwrap_or_else(|| root.as_ref().map_or(task.id.as_str(), |n| &n.node_id));
        let parent = owner.and_then(|t| self.tasks[&t.id]["id"].as_str());
        let mut row = task_row(task, id, parent);
        if let Some(owner) = owner {
            match implementation::requester(db, owner, task) {
                Ok(None) => (),
                Err(error) if crate::store::is_database_error(&error) => return Err(error),
                Err(_) => return Ok(()), // A retired request cannot revert to a planner-owned child.
                Ok(Some(requester)) => {
                    if !self.nodes.contains_key(&requester.node_id) {
                        return Ok(());
                    }
                    let handle = string(
                        task.data.get("delegation").context("Missing delegation.")?,
                        "thread_id",
                    )?;
                    let request = dag::get_node(db, handle)?;
                    id = session.as_deref().unwrap_or(handle);
                    if request.work_state == WorkState::Completed {
                        if !matches!(implementation::report(db, owner, &request), Ok(Some(_))) {
                            return Ok(());
                        }
                        row["result"] = json!(result(db, &request)?);
                    }
                    self.bind(&request, id);
                    row["id"] = json!(id);
                    row["parent"] = self.nodes[&requester.node_id]["id"].clone();
                    row["generation"] = json!(request.generation);
                }
            }
        }
        self.tasks.insert(task.id.clone(), json!({"id":id,"revision":task.revision,"version":version,"generation":root.as_ref().map(|n|n.generation)}));
        if let Some(root) = &root {
            self.bind(root, id);
            if row["result"] == "" && root.result.is_some() {
                row["result"] = json!(result(db, root)?);
            }
        }
        enrich(&mut row, session.as_deref(), root.as_ref());
        self.threads.push(row);
        if root.is_none() || self.threads.len() == MAX_THREADS {
            return Ok(());
        }
        // Visit parents first so descendants of retired assignments are skipped.
        let nodes = db.rows(
            "SELECT * FROM work_nodes WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
                AND parent_id IS NOT NULL AND domain='research' AND work_state NOT IN ('cancelled','staged')
             ORDER BY depth,rowid LIMIT ?4",
            params![task.id, task.revision, version, MAX_THREADS],
            |row| Ok((WorkNode::from_row(row)?, row.get::<_, Value>("context_spec_json")?)),
        )?;
        for (node, nested) in nodes {
            if self.threads.len() == MAX_THREADS {
                break;
            }
            // The verified scheduler task below owns the request's single row.
            if array_items(&task.data["research_implementations"]).any(|v| v == &node.node_id) {
                continue;
            }
            let Some(parent) = node.parent_id.as_ref().and_then(|p| self.nodes.get(p)) else {
                continue;
            };
            if parent["task"] != task.id || !current_assignment(task, &node, parent, &nested) {
                continue;
            }
            let role = history::role(db, task, &node, Some(&nested))?;
            let session = sessions::latest(db, task, Some(&node))?;
            let id = session.as_deref().unwrap_or(&node.node_id);
            let mut row = json!({"id":id,"task_id":task.id,"parent":parent["id"],
                "generation":node.generation,"status":node.work_state.as_str(),"role":preview(role.as_deref().unwrap_or_default(),80),
                "title":preview(&node.title,160),"result":result(db,&node)?});
            enrich(&mut row, session.as_deref(), Some(&node));
            self.threads.push(row);
            self.bind(&node, id);
        }
        Ok(())
    }
}

fn current_assignment(task: &Task, node: &WorkNode, parent: &Value, nested: &Value) -> bool {
    let assignment = if let Some(analyst) = history::analyst(task, node) {
        analyst
    } else {
        if nested
            .get("epoch")
            .is_some_and(|epoch| *epoch != task.data["work_state"]["epoch"])
        {
            return false;
        }
        // Nested assignments inherit the requester's generation. Hook agents
        // have their own generation and no assignment envelope.
        if nested["assignment"].is_object() && parent["generation"] != node.generation {
            return false;
        }
        &nested["assignment"]
    };
    assignment["cancelled"] != true
        && assignment
            .get("assignment_generation")
            .is_none_or(|g| *g == node.generation)
        && assignment["delegation"]
            .get("thread_id")
            .is_none_or(|id| *id == node.node_id)
}

fn result(db: &Db<'_>, node: &WorkNode) -> Result<String> {
    if let Some(result) = &node.result {
        for key in ["summary", "summary_preview", "feedback"] {
            if let Some(text) = result[key].as_str() {
                return Ok(preview(text, 320));
            }
        }
    }
    let receipt = history::result_event(db, node, None, None)?.unwrap_or_default();
    Ok(preview(
        receipt["summary"].as_str().unwrap_or_default(),
        320,
    ))
}
