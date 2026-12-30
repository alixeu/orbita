use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};

use super::{Admission, Db, StaleTask, Task, TaskMode};
use crate::{now, patch, string, strings};

pub(crate) const MAX_IMPLEMENTATION_DEPTH: usize = 3;
pub(crate) const MAX_IMPLEMENTATION_FANOUT: usize = 8;
const MAX_DESCENDANTS: usize = 32;

fn validate_delegation(spec: &Value) -> Result<bool> {
    if spec.get("delegation_risk").is_none() && spec.get("delegation_reason").is_none() {
        return Ok(false);
    }
    ensure!(
        matches!(
            spec["delegation_risk"].as_str(),
            Some("cross_domain" | "independent_check" | "critical_assumption")
        ) && !string(spec, "delegation_reason")?.trim().is_empty()
            && !strings(&spec["paths"])?.is_empty(),
        "A nested implementation needs a concrete decision risk, a reason, and exact paths."
    );
    Ok(true)
}

fn objective(spec: &Value) -> Result<String> {
    Ok(string(spec, "objective")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', '!', '?'])
        .to_lowercase())
}

impl Db<'_> {
    /// Immediate parent first. Do not trust a cached depth or workspace owner
    /// as authority to publish, change scope or start work.
    pub(crate) fn development_ancestors(&self, child: &Task, active: bool) -> Result<Vec<Task>> {
        let mut seen = BTreeSet::from([child.id.clone()]);
        let mut parents = Vec::new();
        let mut current = child;
        while let Some(id) = &current.parent_id {
            ensure!(
                seen.insert(id.clone()) && parents.len() < MAX_IMPLEMENTATION_DEPTH,
                "Cyclic or over-depth implementation ancestry."
            );
            let parent = self.get(id)?;
            ensure!(
                parent.id == *id && parent.mode.is_development() && current.mode.is_development(),
                "Invalid implementation parent."
            );
            ensure!(
                current.data.get("agent_workflow") == parent.data.get("agent_workflow")
                    && current.data.get("agent_workflow_digest")
                        == parent.data.get("agent_workflow_digest"),
                "Subtask workflow snapshot differs from its parent."
            );
            if current.data["implementation_depth"].is_number() {
                ensure!(
                    current.data["workspace_root_id"] == crate::workspace::root_task_id(&parent)
                        && current.data["implementation_depth"].as_u64()
                            == parent.data["implementation_depth"]
                                .as_u64()
                                .unwrap_or(0)
                                .checked_add(1),
                    "Subtask workspace or depth changed."
                );
                if let Some(paths) = parent.data.get("implementation_paths") {
                    let scope = strings(paths)?;
                    let assigned = strings(&current.data["implementation_paths"])?;
                    ensure!(
                        !assigned.is_empty() && assigned.iter().all(|p| scope.contains(p)),
                        "Subtask paths exceed ancestor scope."
                    );
                }
            }
            if active {
                ensure!(
                    parent.source != "chat"
                        && parent.data["workspace_lifecycle"] == 2
                        && parent.phase == "children"
                        && parent.data["active_child"] == current.id
                        && current
                            .data
                            .get("parent_revision")
                            .is_none_or(|rev| *rev == parent.revision)
                        && current.data.get("assigned_base").is_none_or(
                            |base| base.is_string() && parent.data["checkpoint"] == *base
                        ),
                    StaleTask(child.id.clone())
                );
            }
            parents.push(parent);
            current = parents.last().unwrap();
        }
        Ok(parents)
    }

    pub(crate) fn active_parent(&self, child: &Task) -> Result<Option<Task>> {
        Ok(self.development_ancestors(child, true)?.into_iter().next())
    }

    pub(crate) fn root_task(&self, task: &Task) -> Result<Task> {
        Ok(self
            .development_ancestors(task, false)?
            .pop()
            .unwrap_or_else(|| task.clone()))
    }

    pub(crate) fn outdated_parent(&self, base: Option<&str>, policy: &str) -> Result<Option<Task>> {
        self.first_runnable(
            "SELECT * FROM tasks WHERE parent_id IS NULL AND phase='children'
            AND json_type(data,'$.agent_workflow')='object'
            AND json_extract(data,'$.workspace_lifecycle')=2
            AND json_extract(data,'$.root_rejection.terminates_delivery') IS NOT 1
            AND (json_extract(data,'$.base') IS NOT ? OR json_extract(data,'$.policy') IS NOT ?)
            ORDER BY ready_at,rowid",
            params![base, policy],
        )
    }

    // Preflight all implementation requests in the dispatch transaction,
    // then repeat under the scheduler's current run before releasing work.
    pub(crate) fn validate_split(&self, parent: &Task, specs: &[Value]) -> Result<usize> {
        let ancestors = self.development_ancestors(parent, true)?;
        let depth = ancestors.len();
        let root = ancestors.last().unwrap_or(parent);
        ensure!(
            parent.can_delegate()
                && depth < MAX_IMPLEMENTATION_DEPTH
                && depth == parent.data["implementation_depth"].as_u64().unwrap_or(0) as usize,
            "Implementation delegation is unavailable at this depth."
        );
        ensure!(
            (1..=MAX_IMPLEMENTATION_FANOUT).contains(&specs.len()),
            "Implementation batch exceeds the child limit."
        );
        let existing: usize = self.scalar(
            "WITH RECURSIVE family(id) AS (SELECT id FROM tasks WHERE parent_id=?1 AND json_extract(data,'$.parent_revision')=?2
              UNION SELECT t.id FROM tasks t JOIN family f ON t.parent_id=f.id)
             SELECT count(*) FROM family",params![root.id,root.revision])?;
        ensure!(
            existing + specs.len() <= MAX_DESCENDANTS,
            "Implementation task family budget exhausted. Keep unresolved work open."
        );
        let mut scopes = BTreeSet::from([objective(&root.spec)?]);
        for task in &ancestors {
            scopes.insert(objective(&task.spec)?);
        }
        scopes.insert(objective(&parent.spec)?);
        for spec in self.column::<Value>("WITH RECURSIVE active(id) AS (SELECT ?1 UNION SELECT c.value FROM active a JOIN tasks t ON t.id=a.id JOIN json_each(t.data,'$.children') c) SELECT spec FROM tasks WHERE id IN (SELECT id FROM active)",[&root.id])? {
            scopes.insert(objective(&spec)?);
        }
        let inherited = parent
            .data
            .get("implementation_paths")
            .map(strings)
            .transpose()?;
        let mut context = json!({});
        crate::orchestration::delegation::configure_workflow(parent, &mut context)?;
        let mut keys = BTreeSet::new();
        let mut reserved = BTreeSet::new();
        for (index, spec) in specs.iter().enumerate() {
            if let Some(thread) = spec["delegation"]["thread_id"]
                .as_str()
                .filter(|id| id.starts_with("n_"))
            {
                crate::orchestration::assignments::implementation::validate_request(
                    self, parent, &context, thread, spec,
                )?;
            } else {
                crate::orchestration::delegation::validate_workflow_assignment(&context, spec)?;
            }
            if let Some(receipt) = spec.get("delegation") {
                let id = string(receipt, "task_id")?;
                ensure!(
                    crate::valid_id(id)
                        && reserved.insert(id)
                        && !self.scalar::<bool>(
                            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
                            [id]
                        )?
                        && !crate::orchestration::delegation::is_research(
                            &context,
                            string(spec, "role")?
                        ),
                    "Invalid or duplicate implementation reservation."
                );
            }
            ensure!(
                scopes.insert(objective(spec)?),
                "An implementation objective repeats an existing scope."
            );
            ensure!(
                !validate_delegation(spec)? || depth + 1 < MAX_IMPLEMENTATION_DEPTH,
                "The last implementation level must execute directly."
            );
            if let Some(paths) = spec.get("paths") {
                let paths = strings(paths)?;
                ensure!(!paths.is_empty(), "Empty delegated path scope.");
                for path in paths {
                    crate::settings::clean_path(&path)?;
                    ensure!(
                        inherited
                            .as_ref()
                            .is_none_or(|allowed| allowed.contains(&path)),
                        "Delegation cannot expand the parent's paths."
                    );
                }
            }
            for dep in crate::array_items(&spec["depends_on"]) {
                let dep = dep.as_str().context("Invalid subtask dependency.")?;
                ensure!(
                    keys.contains(dep)
                        || dep
                            .strip_prefix("step-")
                            .and_then(|n| n.parse::<usize>().ok())
                            .is_some_and(|n| (1..=index).contains(&n)),
                    "Dependencies must point to earlier siblings."
                );
            }
            if let Some(key) = spec["key"].as_str() {
                ensure!(keys.insert(key), "Duplicate subtask key.");
            }
        }
        Ok(depth)
    }

    pub(crate) fn split_task(
        &self,
        parent: &Task,
        specs: &[Value],
        fields: Value,
        receipt: Value,
        run: &str,
    ) -> Result<Task> {
        ensure!(
            self.run_is_current(parent, run)?,
            StaleTask(parent.id.clone())
        );
        let depth = self.validate_split(parent, specs)?;
        let base = string(&fields, "base")?;
        ensure!(
            depth == 0 || parent.data["assigned_base"] == base,
            "Nested split must start from its assigned checkpoint."
        );
        // Further batches requested by a resumed researcher extend the
        // already reviewed chain. Keep every member for integration checks.
        let append = parent.data["research_implementations"].is_array();
        let mut ids = if append {
            strings(&parent.data["children"])?
        } else {
            Vec::new()
        };
        let prior = ids.len();
        let checkpoint = if append {
            ensure!(
                fields["research_implementations"].is_array()
                    && parent.data["base"] == base
                    && parent.data["completed_children"] == prior
                    && parent.data["candidate"] == parent.data["checkpoint"]
                    && prior + specs.len() <= MAX_IMPLEMENTATION_FANOUT,
                "Invalid implementation continuation."
            );
            string(&parent.data, "checkpoint")?
        } else {
            base
        };
        for (index, spec) in specs.iter().enumerate() {
            let mut data = json!({
                "position": prior + index + 1,
                "implementation_role": spec["role"].as_str().unwrap_or("implement"),
                "parent_revision": parent.revision,
                "implementation_depth":depth+1,
                "delegation_enabled":depth + 1 < MAX_IMPLEMENTATION_DEPTH,
                "workflow_role":spec["role"],
            });
            if let Some(paths) = spec
                .get("paths")
                .or_else(|| parent.data.get("implementation_paths"))
            {
                data["implementation_paths"] = paths.clone();
            }
            for key in ["delegation_risk", "delegation_reason"] {
                if let Some(value) = spec.get(key) {
                    data[key] = value.clone();
                }
            }
            if let Some(group) = spec["plan_group"].as_str() {
                data["plan_group"] = json!(group.trim());
            }
            if let Some(key) = spec["key"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                data["plan_key"] = json!(key);
            }
            if let Some(deps) = spec["depends_on"].as_array().filter(|d| !d.is_empty()) {
                data["depends_on"] = Value::Array(deps.clone());
            }
            if let Some(delegation) = spec.get("delegation") {
                let thread = fields["research_implementations"]
                    .get(prior + index)
                    .unwrap_or(&delegation["task_id"]);
                ensure!(
                    delegation["thread_id"] == *thread,
                    "Mismatched implementation thread."
                );
                data["delegation"] = delegation.clone();
            }
            let mut spec = spec.clone();
            if !spec["delegation"]["thread_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("n_"))
            {
                crate::orchestration::delegation::qualify_messages(self, parent, None, &mut spec)?;
            }
            if let Some(references) = spec.get("references") {
                data["references"] = references.clone();
            }
            let (child, _) = self.insert(
                &spec,
                data,
                Admission {
                    source: "subtask",
                    branch_slug: spec["branch_slug"].as_str(),
                    parent_id: Some(&parent.id),
                    mode: TaskMode::Development,
                    ..Default::default()
                },
            )?;
            if index == 0 {
                self.release_child(&child, checkpoint)?;
            }
            ids.push(child.id.clone());
        }
        let first = ids.get(prior).context("Expected an ordered subtask list")?;
        let allowed = if append {
            parent.data["allowed"].clone()
        } else {
            json!([])
        };
        let data = patch(
            &patch(&parent.data, fields.clone()),
            json!({"children":ids, "active_child":first, "completed_children":prior,
            "checkpoint":checkpoint, "allowed":allowed, "candidate":null}),
        );
        let event = patch(
            &json!({"plan":data["plan"], "base":base, "children":ids, "agent_strategy":data["agent_strategy"]}),
            receipt,
        );
        let updated = self.transition(
            parent,
            "children",
            "subtasks_created",
            data,
            event,
            Some(run),
            0,
        )?;
        Ok(updated)
    }

    fn release_child(&self, child: &Task, base: &str) -> Result<()> {
        ensure!(child.phase == "queued", "Subtask is already active.");
        let assignment = json!({"assigned_base":base});
        self.patch_task(
            child,
            "plan",
            "subtask_ready",
            assignment.clone(),
            assignment,
        )?;
        Ok(())
    }

    // Called in the same transaction as the child's approval. The next checkout starts
    // at that exact commit, so overlapping files and dependencies follow the plan order.
    pub(crate) fn accept_child(&self, child: &Task) -> Result<()> {
        let parent = self
            .active_parent(child)?
            .context("Missing subtask parent")?;
        ensure!(
            child.phase == "done" && parent.data["checkpoint"] == child.data["base"],
            "Subtask approval does not match its assigned checkpoint."
        );
        let head = string(&child.data, "candidate")?;
        let ids = strings(&parent.data["children"])?;
        let position = ids
            .iter()
            .position(|id| id == &child.id)
            .context("Subtask missing from its plan")?
            + 1;
        let next = ids.get(position);
        let mut allowed: BTreeSet<_> = strings(&parent.data["allowed"])?.into_iter().collect();
        let paths = strings(&child.data["allowed"])?;
        for scope in [
            child.data.get("implementation_paths"),
            parent.data.get("implementation_paths"),
        ]
        .into_iter()
        .flatten()
        {
            let scope = strings(scope)?;
            ensure!(
                !paths.is_empty() && paths.iter().all(|path| scope.contains(path)),
                "A subtask exceeded its assigned file scope."
            );
        }
        allowed.extend(paths);
        let delegated = parent.data["research_implementations"].is_array();
        if delegated {
            crate::orchestration::assignments::implementation::accept(
                self,
                &parent,
                child,
                position - 1,
            )?;
        }
        let phase = if let Some(id) = next {
            self.release_child(&self.get(id)?, head)?;
            "children"
        } else if delegated {
            // Resume the research tree before the combined checkout is checked.
            "plan"
        } else {
            "check"
        };
        let mut unstable = parent.data["unstable_checks"].clone();
        if let Some(names) = child.data["unstable_checks"].as_object() {
            for name in names.keys() {
                unstable[name] = json!(true);
            }
        }
        let fields = json!({"checkpoint":head,"unstable_checks":unstable, "candidate":next.is_none().then_some(head),
            "active_child":next, "completed_children":position, "allowed":allowed});
        self.patch_task(
            &parent,
            phase,
            "subtask_accepted",
            fields,
            json!({"child_id":child.id, "head":head, "next_child":next}),
        )?;
        Ok(())
    }

    pub(super) fn retire_children(&self, parent: &Task) -> Result<()> {
        // `patch_task(..., "cancelled", ...)` invokes `save()`, which recursively calls
        // `retire_children` on any intermediate child that has its own `children` array.
        for child in self.rows(
            "SELECT * FROM tasks WHERE parent_id=? AND phase NOT IN ('done','cancelled')",
            [&parent.id],
            Task::from_row,
        )? {
            self.patch_task(
                &child,
                "cancelled",
                "parent_plan_ended",
                json!({"block":null}),
                json!({"parent_id":parent.id,"parent_revision":parent.revision}),
            )?;
            self.execute(
                "UPDATE runs SET status='superseded',finished_at=? WHERE task_id=? AND status='running'",
                params![now(), child.id],
            )?;
        }
        Ok(())
    }

    /// Read the selected development subtree in preorder. A retained workspace
    /// can belong to an earlier discussion, which is not a parent in this tree.
    pub fn development_tree(&self, root: &Task) -> Result<Vec<Value>> {
        ensure!(root.mode.is_development(), "Expected a development task.");
        let current = self.get(&root.id)?;
        ensure!(
            current.revision == root.revision && current.generation == root.generation,
            StaleTask(root.id.clone())
        );
        let mut rows = Vec::new();
        let mut seen = BTreeSet::new();
        self.append_development_task(&current, &current, 0, &mut seen, &mut rows)?;
        Ok(rows)
    }

    fn append_development_task(
        &self,
        root: &Task,
        task: &Task,
        depth: usize,
        seen: &mut BTreeSet<String>,
        rows: &mut Vec<Value>,
    ) -> Result<()> {
        ensure!(
            depth <= MAX_IMPLEMENTATION_DEPTH
                && seen.len() <= MAX_DESCENDANTS
                && seen.insert(task.id.clone()),
            "Cyclic, duplicate or oversized development plan at {}.",
            task.id
        );
        let ids = match &task.data["children"] {
            Value::Null => &[][..],
            Value::Array(ids) => ids.as_slice(),
            _ => anyhow::bail!("Invalid development plan for {}.", task.id),
        };
        ensure!(
            ids.len() <= MAX_IMPLEMENTATION_FANOUT,
            "Too many children for {}.",
            task.id
        );
        let children = if ids.is_empty() {
            Vec::new()
        } else {
            self.rows(
                "SELECT t.* FROM json_each(?1) c JOIN tasks t ON t.id=c.value
                 WHERE t.parent_id=?2 AND t.mode='development' ORDER BY c.key",
                params![task.data["children"], task.id],
                Task::from_row,
            )?
        };
        ensure!(
            children.len() == ids.len(),
            "Missing or unrelated development child of {}.",
            task.id
        );
        let completed = children
            .iter()
            .filter(|child| child.phase == "done")
            .count();
        rows.push(json!({
            "node": {
                "domain":"development", "node_id":task.id, "root_task_id":root.id,
                "parent_id":task.parent_id, "task_revision":task.revision,
                "parent_revision":task.data["parent_revision"],"position":task.data["position"],
                "depth":depth, "generation":task.generation, "title":task.spec["title"],
                "phase":task.phase, "work_state":task.phase, "children":ids,
                "active_child":task.data["active_child"]
            },
            "completed_children":completed,
            "active_children":children.iter().filter(|child|child.phase!="cancelled").count()
        }));
        for (index, child) in children.iter().enumerate() {
            ensure!(
                ids[index] == child.id
                    && child.data["parent_revision"] == task.revision
                    && child.data["position"] == index + 1,
                "Stale development child {} for parent {} revision {}.",
                child.id,
                task.id,
                task.revision
            );
            self.append_development_task(root, child, depth + 1, seen, rows)?;
        }
        Ok(())
    }

    /// The current decomposition in execution order. Earlier plans remain in history.
    pub fn child_summaries(&self, parent: &Task) -> Result<Vec<Value>> {
        let children = self.rows(
            "SELECT t.* FROM json_each(?1) c JOIN tasks t ON t.id=c.value AND t.parent_id=?2 ORDER BY c.key",
            params![parent.data["children"], parent.id],
            Task::from_row,
        )?;
        Ok(children
            .into_iter()
            .map(|child| {
                let worktree_exists = self.task_has_worktree(&child);
                let settlement = self.task_settlement(&child);
                json!({
                    "id": child.id,
                    "branch": child.branch,
                    "title": child.spec["title"],
                    "phase": child.phase,
                    "settled": settlement.is_settled(),
                    "settlement": settlement,
                    "worktree_exists": worktree_exists,
                    "plan_group": child.data["plan_group"],
                    "reason": child.data["block"]["reason"],
                    "candidate": child.data["candidate"],
                })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::spec_from_text;
    use crate::store::TaskList;

    #[test]
    fn split_is_atomic_and_a_revision_retires_queued_and_running_children() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let parent = store.write(|db| db.add_description("Prepare a release"))?;
        let run = store.write(|db| db.start(&parent))?;
        let first = spec_from_text("First increment")?;
        let fields = json!({"base":"base", "policy":"policy", "plan":"Prepare both changes"});
        let split = |specs: &[Value]| {
            store.update(&parent.id, |db| {
                db.split_task(&parent, specs, fields.clone(), json!({}), &run)
            })
        };
        assert!(split(&[first.clone(), json!({})]).is_err());
        assert_eq!(
            store.read(|db| db.all(false))?,
            std::slice::from_ref(&parent)
        );
        let specs = [first, spec_from_text("Second increment")?];
        let group = split(&specs)?;
        assert!(split(&specs).unwrap_err().is::<StaleTask>());
        let ids = strings(&group.data["children"])?;
        store.write(|db| {
            assert_eq!(db.all(false)?.len(), 3);
            assert_eq!(db.task_ids(TaskList::Github)?, [parent.id.as_str()]);
            assert_eq!(db.next()?.unwrap().id, ids[0]);
            let child = db.get(&ids[0])?;
            let child_run = db.start(&child)?;
            db.event(
                "pi_trace",
                json!({"type":"loop_prompt_sent"}),
                Some(&child),
                Some(&child_run),
            )?;
            let held = db.patch_task(
                &group,
                "blocked",
                "fixture",
                json!({"block":{"reason":"issue_revised", "resume":"children"}}),
                json!({}),
            )?;
            assert!(db.next()?.is_none());
            assert!(db.active_parent(&child).unwrap_err().is::<StaleTask>());
            let new = db.revise(&held, &spec_from_text("Revised goal")?, None)?;
            assert_eq!(new.mode, TaskMode::Development);
            assert_eq!(db.next()?.unwrap(), new);
            for id in ids {
                assert_eq!(db.get(&id)?.phase, "cancelled");
            }
            assert!(!db.run_is_current(&child, &child_run)?);
            assert!(db.child_summaries(&new)?.is_empty());
            let usage = db.usage_with_subtasks(&new.id)?;
            assert_eq!(usage.by_task[&child.id].unreported_runs, 1);
            assert_eq!(usage.totals.unreported_runs, 1);
            assert_eq!(
                db.events(Some(&parent.id), 5, None, Some("subtasks_created"))?
                    .len(),
                1
            );
            Ok(())
        })
    }

    #[test]
    fn invalid_ancestor_skips_the_descendant_without_starving_another_root() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let (root, child, next) = store.write(|db| {
            let root = db.add_description("Delivery")?;
            let root = db.split_task(
                &root, &[spec_from_text("Implementation")?], json!({"base":"sha0"}),
                json!({}), &db.start(&root)?,
            )?;
            let child = db.get(string(&root.data, "active_child")?)?;
            let next = db.add_description("Independent")?;
            assert_eq!(db.next()?.unwrap().id,child.id);
            db.execute("UPDATE tasks SET data=json_remove(data,'$.agent_workflow') WHERE id=?", [&root.id])?;
            assert_eq!(db.next()?.unwrap().id,next.id);
            assert!(db.start(&child).is_err());
            db.execute("UPDATE tasks SET data=? WHERE id=?", params![root.data,root.id])?;
            let child = db.patch_task(&child,"implement","ready",json!({}),json!({}))?;
            db.start(&child)?;
            db.execute("UPDATE tasks SET data=json_set(data,'$.agent_workflow_digest','invalid') WHERE id=?", [&root.id])?;
            Ok((root,child,next))
        })?;
        store.recover(|_, _| panic!("checkpoint inspection requires a valid ancestor"))?;
        store.write(|db| {
            assert_eq!(db.get(&child.id)?, child);
            assert_eq!(db.active_runs()?.len(),1);
            assert_eq!(db.next()?,Some(next));
            db.execute("UPDATE tasks SET data=? WHERE id=?", params![root.data,root.id])?;
            let held = db.patch_task(&child,"blocked","hold",json!({"block":{"reason":"task_budget","resume":"implement"}}),json!({}))?;
            db.execute("UPDATE tasks SET generation=generation+1,data=json_set(data,'$.active_child','another') WHERE id=?", [&root.id])?;
            assert!(held.retryable());
            assert!(db.retry(&held).is_err());
            assert_eq!(db.get(&child.id)?,held);
            Ok(())
        })
    }

    #[test]
    fn development_capability_is_separate_from_user_mode() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let development = db.add_description("可拆分研发任务")?;
            let single = db.add_local(
                &spec_from_text("不可拆分研发任务")?,
                json!({"delegation_enabled":false}),
            )?;
            let brainstorming = db.add_topic("思维风暴议题")?;
            assert_eq!(development.mode, TaskMode::Development);
            assert_eq!(single.mode, TaskMode::Development);
            assert!(development.can_delegate());
            assert!(!single.can_delegate());
            assert!(!brainstorming.can_delegate());
            let running =
                db.test_transition(&development, "implement", "start", json!({}), json!({}))?;
            assert!(!running.can_delegate());
            Ok(())
        })
    }

    #[test]
    fn development_delegate_task_key_and_depends_on_persist_branching_work_node_deps() -> Result<()>
    {
        let (_dir, store) = crate::test_support::store()?;
        let root = store.write(|db| db.add_description("DAG Split Epic"))?;
        let run = store.write(|db| db.start(&root))?;
        let mut s1 = spec_from_text("Define shared schema")?;
        s1["key"] = json!("schema");
        let mut s2 = spec_from_text("Implement API layer")?;
        s2["key"] = json!("api");
        s2["depends_on"] = json!(["schema"]);
        let mut s3 = spec_from_text("Implement UI layer")?;
        s3["key"] = json!("ui");
        s3["depends_on"] = json!(["schema"]);

        let d0 = store.update(&root.id, |db| {
            db.split_task(
                &root,
                &[s1, s2, s3],
                json!({"base": "sha0", "policy": "p1", "plan": "DAG split"}),
                json!({}),
                &run,
            )
        })?;
        store.read(|db| {
            let children = db.child_summaries(&d0)?;
            assert_eq!(children.len(), 3);
            let ids = strings(&d0.data["children"])?;
            assert_eq!(db.get(&ids[0])?.data["plan_key"], "schema");
            assert_eq!(db.get(&ids[1])?.data["depends_on"], json!(["schema"]));
            assert_eq!(db.get(&ids[2])?.data["depends_on"], json!(["schema"]));
            Ok(())
        })
    }

    #[test]
    fn development_tree_rejects_stale_duplicate_and_cross_parent_links() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let root = db.add_description("Separate plans")?;
            let other = db.add_description("Unrelated task")?;
            let run = db.start(&root)?;
            let plan = db.split_task(
                &root,
                &[
                    spec_from_text("Write a file")?,
                    spec_from_text("Check the file")?,
                ],
                json!({"base":"base","policy":"policy","plan":"split"}),
                json!({}),
                &run,
            )?;
            let first = plan.data["children"][0].clone();
            assert_eq!(db.development_tree(&plan)?.len(), 3);
            let original = plan.data["children"].clone();
            for ids in [
                json!([first, first]),
                json!([other.id]),
                json!([root.id]),
                json!([original[1], original[0]]),
            ] {
                db.execute(
                    "UPDATE tasks SET data=json_set(data,'$.children',json(?1)) WHERE id=?2",
                    params![ids, plan.id],
                )?;
                assert!(db.development_tree(&plan).is_err());
            }
            db.execute(
                "UPDATE tasks SET data=json_set(data,'$.children',json(?1)) WHERE id=?2",
                params![original, plan.id],
            )?;
            db.execute(
                "UPDATE tasks SET data=json_set(data,'$.parent_revision',0) WHERE parent_id=?1",
                [&plan.id],
            )?;
            assert!(db.development_tree(&plan).is_err());
            let revised = db.revise(&plan, &spec_from_text("Revised development plan")?, None)?;
            assert!(db.development_tree(&plan).is_err());
            assert_eq!(db.development_tree(&revised)?.len(), 1);
            Ok(())
        })
    }

    #[test]
    fn delegations_reject_session_inheritance_and_keep_only_explicit_references() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let parent = store.write(|db| db.add_description("Plan"))?;
        let run = store.write(|db| db.start(&parent))?;
        let split = |spec: Value| {
            store.update(&parent.id, |db| {
                db.split_task(
                    &parent,
                    &[spec],
                    json!({"base":"sha0","plan":"Plan","planner_session_file":"/private.jsonl"}),
                    json!({}),
                    &run,
                )
            })
        };
        let spec = patch(
            &spec_from_text("Work")?,
            json!({
                "role":"implementer", "references":[{"thread_id":"input"}]
            }),
        );
        for request in [
            json!({"context":"fork","pass_context":false}),
            json!({"context":"fork","pass_context":true}),
            json!({"context":"scoped"}),
            json!({"context":"fresh"}),
            json!({"pass_context":false}),
            json!({"role":"unknown"}),
            json!({"references":[{"text":"private"}]}),
        ] {
            assert!(split(patch(&spec, request)).is_err());
        }
        store.write(|db| {
            db.event(
                "pi_session",
                json!({"phase":"plan","session_id":"caller"}),
                Some(&parent),
                Some(&run),
            )
        })?;
        let mut spec = spec;
        spec["title"] = json!("Build index");
        spec["references"]
            .as_array_mut()
            .unwrap()
            .push(json!({"message_id":7}));
        let updated = split(spec)?;
        let child = store.get(string(&updated.data, "active_child")?)?;
        assert_eq!(child.spec["title"], "Build index");
        assert_eq!(child.spec["objective"], "Work");
        assert_eq!(child.data["implementation_role"], "implementer");
        for data in [&child.data, &child.replan_data(false)] {
            assert!(data.get("context_mode").is_none());
            assert!(data.get("preceding_deliveries").is_none());
            assert!(data.get("planner_session_file").is_none());
            assert!(data.get("fork_source_session").is_none());
            assert_eq!(data["workflow_role"], "implementer");
            assert_eq!(
                data["references"],
                json!([{"thread_id":"input"},{"thread_id":"caller","message_id":7}])
            );
            assert_eq!(data["agent_workflow"], parent.data["agent_workflow"]);
        }
        Ok(())
    }

    #[test]
    fn nested_split_rejects_cycles_repeated_scopes_and_path_expansion() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let parent = store.write(|db| db.add_description("Ship the service"))?;
        let child_spec = patch(
            &spec_from_text("Build the adapter")?,
            json!({
                "delegation_risk":"critical_assumption","delegation_reason":"Recheck protocol version compatibility.","paths":["adapter.rs"]
            }),
        );
        let fields = json!({"base":"input","policy":"p","plan":"Integrate in order"});
        let parent = store.write(|db| {
            let run = db.start(&parent)?;
            db.split_task(
                &parent,
                &[child_spec, spec_from_text("Document the service")?],
                fields.clone(),
                json!({}),
                &run,
            )
        })?;
        let child = store.get(string(&parent.data, "active_child")?)?;
        assert!(child.can_delegate());
        let run = store.write(|db| db.start(&child))?;
        let mut invalid = vec![
            vec![spec_from_text("Ship the service.")?],
            vec![spec_from_text("Document the service")?],
            vec![patch(
                &spec_from_text("Expand")?,
                json!({"paths":["other.rs"]}),
            )],
            vec![patch(
                &spec_from_text("Self dependency")?,
                json!({"key":"self","depends_on":["self"]}),
            )],
            vec![patch(
                &spec_from_text("No reason")?,
                json!({"delegation_risk":"cross_domain","paths":["adapter.rs"]}),
            )],
        ];
        invalid.push(
            (0..=MAX_IMPLEMENTATION_FANOUT)
                .map(|i| spec_from_text(&format!("Part {i}")))
                .collect::<Result<Vec<_>>>()?,
        );
        for specs in invalid {
            assert!(
                store
                    .write(|db| db.split_task(&child, &specs, fields.clone(), json!({}), &run))
                    .is_err()
            );
        }
        store.write(|db| {
            assert_eq!(db.all(false)?.len(), 3);
            assert!(db.run_is_current(&child, &run)?);
            db.execute(
                "UPDATE tasks SET parent_id=? WHERE id=?",
                params![child.id, parent.id],
            )?;
            assert!(db.root_task(&child).is_err());
            Ok(())
        })
    }

    #[test]
    fn a_request_cannot_enable_delegation_beyond_the_depth_limit() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut child = store.write(|db| db.add_description("Root implementation"))?;
        for depth in 1..=MAX_IMPLEMENTATION_DEPTH {
            let mut spec = spec_from_text(&format!("Child {depth}"))?;
            spec["allow_delegate"] = json!(true);
            let updated = store.update(&child.id, |db| {
                let run = db.start(&child)?;
                db.split_task(
                    &child,
                    &[spec],
                    json!({"base":"sha0","policy":"p1","plan":"Split"}),
                    json!({}),
                    &run,
                )
            })?;
            child = store.get(string(&updated.data, "active_child")?)?;
            assert_eq!(child.mode, TaskMode::Development);
            assert_eq!(child.data["implementation_depth"], depth);
            assert_eq!(
                child.data["delegation_enabled"],
                depth < MAX_IMPLEMENTATION_DEPTH
            );
            assert_eq!(child.can_delegate(), depth < MAX_IMPLEMENTATION_DEPTH);
        }
        assert!(!child.can_delegate());
        Ok(())
    }
}
