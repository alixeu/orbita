use super::field;
use crate::store::TaskMode;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum RowId {
    Task(String),
    Group(String),
    Role { task_id: String, role_id: String },
}

pub(crate) struct Row<'a> {
    pub id: RowId,
    pub depth: usize,
    title: &'a str,
}

impl Row<'_> {
    pub(crate) fn title(&self) -> &str {
        self.title
    }
}

pub(crate) struct Tree<'a> {
    pub rows: Vec<Row<'a>>,
}

impl<'a> Tree<'a> {
    pub(crate) fn expanded(summaries: &'a [Value], mode: TaskMode) -> Self {
        let mut rows = Vec::new();
        // The runtime emits each root followed by all of its descendants in execution order.
        for section in summaries.chunk_by(|_, next| next["parent_id"].is_string()) {
            let (root, children) = section.split_first().unwrap();
            if (mode == TaskMode::Brainstorming) != (root["mode"] == "brainstorming") {
                continue;
            }
            let id = field(root, "id");
            rows.push(Row {
                id: RowId::Task(id.into()),
                depth: 0,
                title: field(root, "title"),
            });
            let mut depths = HashMap::new();
            for role in crate::array_items(&root["brainstorm_roles"]) {
                let key = field(role, "id");
                let depth = role["parent"]
                    .as_str()
                    .and_then(|p| depths.get(p))
                    .copied()
                    .unwrap_or(0)
                    + 1;
                depths.insert(key, depth);
                rows.push(Row {
                    id: RowId::Role {
                        task_id: id.into(),
                        role_id: key.into(),
                    },
                    depth,
                    title: field(role, "role"),
                });
            }
            // The runtime already traversed each subtree. Keep the previous sibling
            // per parent so a nested child does not split a plan group.
            let mut parents = HashMap::from([(id, (0, None))]);
            for task in children {
                let Some((parent_depth, previous)) = parents.get_mut(field(task, "parent_id"))
                else {
                    continue;
                };
                let mut depth = *parent_depth + 1;
                let id = field(task, "id");
                if let Some(title) = task["plan_group"].as_str() {
                    if !previous.is_some_and(|prev| same_group(prev, task)) {
                        rows.push(Row {
                            id: RowId::Group(id.into()),
                            depth,
                            title,
                        });
                    }
                    depth += 1;
                }
                *previous = Some(task);
                parents.insert(id, (depth, None));
                rows.push(Row {
                    id: RowId::Task(id.into()),
                    depth,
                    title: field(task, "title"),
                });
            }
        }
        Self { rows }
    }
}

fn same_group(first: &Value, second: &Value) -> bool {
    first["plan_group"].is_string()
        && first["plan_group"] == second["plan_group"]
        && first["previous_plan"] == second["previous_plan"]
        && first["parent_revision"] == second["parent_revision"]
        && first["position"]
            .as_u64()
            .is_some_and(|position| position.checked_add(1) == second["position"].as_u64())
}
