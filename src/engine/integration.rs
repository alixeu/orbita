//! Check the union of previously accepted assertion IDs on the actual combined tree.
use std::collections::BTreeSet;

use super::review::require_approval;
use super::*;
use crate::workspace::is_ancestor;

pub(super) fn accepted_children(db: &Db<'_>, task: &Task, policy: &str) -> Result<Vec<Value>> {
    let mut prior = task.data["base"].clone();
    let mut members = Vec::new();
    for id in crate::array_items(&task.data["children"]) {
        let child = db.get(id.as_str().context("Invalid child task ID")?)?;
        ensure!(
            child.phase == "done"
                && child.parent_id.as_ref() == Some(&task.id)
                && child.data["parent_revision"] == task.revision
                && child.data["base"] == prior,
            "Subtask {} version or delivery order changed.",
            child.id
        );
        db.development_ancestors(&child, false)?;
        members.push(member(db, &child, policy)?);
        prior = child.data["candidate"].clone();
    }
    Ok(members)
}

fn member(db: &Db<'_>, task: &Task, policy: &str) -> Result<Value> {
    require_approval(db, task, policy)?;
    let mut required = json!({});
    remember_assertions(&mut required, &task.data["validation"]);
    let mut entry = json!({"id":task.id,"revision":task.revision,"base":task.data["base"],"head":task.data["candidate"],
        "assertions":required["required_assertions"],"regression":task.data["regression"]["check"],
        "test_paths":task.data["regression"]["test_paths"]});
    if task.data["validation"]["integration"].is_array() {
        entry["children"] = task.data["validation"]["integration"].clone();
    }
    Ok(entry)
}

fn missing_tests(root: &Path, members: &[Value], head: &str) -> Result<Option<(String, String)>> {
    for item in members {
        if let Some(children) = item["children"].as_array()
            && let Some(issue) = missing_tests(root, children, head)?
        {
            return Ok(Some(issue));
        }
        if let Some(check) = item["regression"].as_str() {
            let paths = strings(&item["test_paths"])?;
            ensure!(!paths.is_empty(), "Missing regression test paths.");
            let mut args = vec![
                "--literal-pathspecs",
                "diff",
                "--no-ext-diff",
                "--no-renames",
                "--diff-filter=D",
                "--name-only",
                "-z",
                string(item, "head")?,
                head,
                "--",
            ];
            args.extend(paths.iter().map(String::as_str));
            let deleted = git_bytes(root, &args)?;
            if !deleted.is_empty() {
                let id = string(item, "id")?;
                let path = std::str::from_utf8(&deleted)?
                    .split('\0')
                    .next()
                    .unwrap_or_default();
                return Ok(Some((
                    check.to_owned(),
                    format!("Regression test {path} from task {id} was deleted after integration"),
                )));
            }
        }
    }
    Ok(None)
}

fn missing(members: &[Value], checks: &Value) -> Option<(String, String)> {
    for item in members {
        if let Some(children) = item["children"].as_array()
            && let Some(issue) = missing(children, checks)
        {
            return Some(issue);
        }
        let id = item["id"].as_str().unwrap_or_default();
        for (name, ids) in item["assertions"].as_object().into_iter().flatten() {
            for (key, _) in ids.as_object().into_iter().flatten() {
                if checks[name]["assertions"][key]["state"] != "pass" {
                    return Some((
                        name.clone(),
                        format!(
                            "Check {name} for task {id} is missing a passing receipt for assertion {key}"
                        ),
                    ));
                }
            }
        }
        if let Some(name) = item["regression"].as_str()
            && checks[name]["regression_failure_matched"] != false
        {
            return Some((
                name.to_owned(),
                format!(
                    "Regression check {name} for task {id} failed to confirm the failure marker disappeared"
                ),
            ));
        }
    }
    None
}

pub(super) fn covers(task: &Task, validation: &Value) -> bool {
    let Some(ids) = task.data["children"].as_array().filter(|a| !a.is_empty()) else {
        return true;
    };
    let Some(members) = validation["integration"].as_array() else {
        return false;
    };
    members.len() == ids.len()
        && ids.iter().zip(members).all(|(id, m)| m["id"] == *id)
        && missing(members, &validation["checks"]).is_none()
}

impl TaskRun<'_> {
    pub(super) fn check_children(&self, validation: &mut Value) -> Result<Option<Task>> {
        if self.task.data["children"]
            .as_array()
            .is_none_or(Vec::is_empty)
        {
            return Ok(None);
        }
        let members = self
            .rt
            .store
            .read(|db| accepted_children(db, self.task, &self.rt.settings.policy))?;
        let issue = match missing(&members, &validation["checks"]) {
            Some(issue) => Some(issue),
            None => missing_tests(&self.rt.root, &members, string(validation, "head")?)?,
        };
        validation["integration"] = Value::Array(members);
        if let Some((name, reason)) = issue {
            let message = redact(&format!(
                "{reason}. Inspect subsequent changes and integration check scripts before retrying or adding guidance."
            ));
            return self.advance("blocked","integration_regression",json!({
                "block":{"reason":"integration_regression","resume":"check","check":name,"message":message},
                "validation":null,"review":null,"pr_review":null,"pr_review_draft":null,
                "last_failure":{"kind":"integration_regression","check":name,"message":message}
            }),json!({"validation":validation,"message":message})).map(Some);
        }
        Ok(None)
    }
}

impl Runtime {
    /// Explicitly test independent reviewed candidates without moving any branch or publishing.
    pub fn integrate_tasks(&self, ids: &[String]) -> Result<Value> {
        ensure!(
            (2..=8).contains(&ids.len()),
            "Select 2 to 8 independent tasks."
        );
        let _permit = self
            .work_permit()?
            .context("Insufficient host resources or concurrency budget; retry later.")?;
        ensure!(
            !self.settings.checks.is_empty(),
            "Project has no integration checks configured."
        );
        let base = self.base()?.context("Current Git baseline is required.")?;
        let (tasks, members): (Vec<_>, Vec<_>) = self.store.read(|db| {
            ids.iter()
                .map(|id| {
                    let task = db.get(id)?;
                    ensure!(
                        task.parent_id.is_none()
                            && task.mode != TaskMode::Brainstorming
                            && matches!(task.phase.as_str(), "done" | "publish" | "ci")
                            && task.data["base"] == base,
                        "Task {id} must be a reviewed standalone development task on the current baseline."
                    );
                    let member = member(db, &task, &self.settings.policy)?;
                    Ok((task, member))
                })
                .collect::<Result<_>>()
        })?;
        let mut allowed = BTreeSet::new();
        let mut heads = BTreeSet::new();
        let mut combined = String::new();
        for task in &tasks {
            let head = string(&task.data, "candidate")?;
            ensure!(heads.insert(head), "Duplicate task or candidate commit.");
            let paths = strings(&task.data["allowed"])?;
            self.verify_diff(&base, head, &paths)?;
            allowed.extend(paths);
            if combined.is_empty() {
                combined = head.to_owned();
                continue;
            }
            ensure!(
                !is_ancestor(&self.root, head, &combined)?
                    && !is_ancestor(&self.root, &combined, head)?,
                "Candidates overlap in commit history; select independent tasks."
            );
            let tree = git_text(&self.root, &["merge-tree", "--write-tree", &combined, head])
                .context(
                    "Temporary integration failed; check Git conflicts and merge-tree support.",
                )?;
            combined = git_text(
                &self.root,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &combined,
                    "-p",
                    head,
                    "-m",
                    "orbita integration check",
                ],
            )?;
        }
        self.verify_diff(&base, &combined, &allowed.into_iter().collect::<Vec<_>>())?;
        let checks = self.checks(self.worktree(&combined)?.as_ref())?;
        let mut failures: Vec<_> = self
            .settings
            .checks
            .iter()
            .filter(|check| !check_passed(&checks[&check.name]))
            .map(|check| format!("Check {} failed", check.name))
            .collect();
        if let Some((_, issue)) = missing(&members, &checks) {
            failures.push(issue);
        }
        if let Some((_, issue)) = missing_tests(&self.root, &members, &combined)? {
            failures.push(issue);
        }
        let mut confirmations = json!({});
        if failures.is_empty() {
            let validation = json!({"head":combined,"checks":checks});
            for check in &self.settings.checks {
                if tasks
                    .iter()
                    .any(|task| task.data["unstable_checks"][&check.name] == true)
                {
                    let result =
                        self.run_frozen_check(self.worktree(&combined)?.as_ref(), check, true)?;
                    let observation = json!({"head":combined,"result":result});
                    if !baseline::confirms(&validation, &check.name, &observation) {
                        failures.push(format!("Check {} independent recheck failed", check.name));
                    }
                    confirmations[&check.name] = observation;
                }
            }
        }
        self.guard()?;
        ensure!(
            self.base()?.as_ref() == Some(&base),
            "Baseline changed during checks; re-run checks."
        );
        self.store.read(|db| {
            for task in &tasks {
                let current = db.get(&task.id)?;
                ensure!(
                    current.generation == task.generation,
                    StaleTask(task.id.clone())
                );
                // Findings and amendments can arrive without changing the generation.
                require_approval(db, &current, &self.settings.policy)?;
            }
            Ok(())
        })?;
        Ok(
            json!({"passed":failures.is_empty(),"failures":failures,"base":base,"combined":combined,"members":members,"checks":checks,"confirmations":confirmations}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn two_separately_green_candidates_can_fail_only_in_combination() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        crate::test_support::init_repo(&root)?;
        std::fs::write(
            root.join(".loop.toml"),
            r#"
[project]
allowed_paths=['left','right','other']
[checks.contract]
argv=['/bin/sh','-c','test ! -f left || test ! -f right']
"#,
        )?;
        git_text(&root, &["commit", "--allow-empty", "-qm", "initial"])?;
        let rt = Runtime::for_test(&root)?;
        let base = rt.base()?.unwrap();
        let candidate = |name: &str| -> Result<String> {
            let tree = rt.worktree(&base)?;
            std::fs::write(tree.as_ref().join(name), "test\n")?;
            let allowed = vec![name.to_owned()];
            let head = rt
                .checkpoint(tree.as_ref(), &base, &allowed, &id())?
                .unwrap();
            let checks = rt.checks(tree.as_ref())?;
            assert!(check_passed(&checks["contract"]));
            rt.store.write(|db| {
                let task=db.add_description(name)?;
                let receipt=json!({"revision":task.revision,"base":base,"head":head,"policy":rt.settings.policy});
                let data=json!({"base":base,"policy":rt.settings.policy,"candidate":head,"allowed":allowed,
                    "validation":patch(&receipt,json!({"checks":checks})),"review":patch(&receipt,json!({"verdict":"approve"}))});
                let done = db.test_transition(&task,"done","checks_passed",data,json!({}))?;
                crate::test_support::assert_error(
                    require_approval(db, &done, &rt.settings.policy), "missing a valid review receipt",
                );
                Ok(review::test_bound_approval(db, &done)?.id)
            })
        };
        let left = candidate("left")?;
        let right = candidate("right")?;
        let other = candidate("other")?;
        let before = git_text(&root, &["show-ref"])?;
        let failed = rt.integrate_tasks(&[left.clone(), right])?;
        assert_eq!(failed["passed"], false);
        assert_eq!(failed["checks"]["contract"]["exit"], 1);
        assert_eq!(
            rt.integrate_tasks(&[left.clone(), other.clone()])?["passed"],
            true
        );
        assert!(rt.integrate_tasks(&[left.clone(), left.clone()]).is_err());
        rt.store.write(|db| {
            let task = db.get(&left)?;
            db.event(
                "development_review_call",
                json!({"tool":"record_finding", "session":"late",
                "receipt_id":"late", "body":{"severity":"blocking","summary":"New evidence"}}),
                Some(&task),
                None,
            )
        })?;
        crate::test_support::assert_error(rt.integrate_tasks(&[left, other]), "Review evidence");
        assert_eq!(git_text(&root, &["show-ref"])?, before);
        assert_eq!(rt.base()?.unwrap(), base);
        assert!(!root.join("left").exists());
        Ok(())
    }

    #[test]
    fn combined_tree_must_retain_child_regression_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        crate::test_support::init_repo(root)?;
        std::fs::write(root.join("case.sh"), "exit 0\n")?;
        git_text(root, &["add", "case.sh"])?;
        git_text(root, &["commit", "-qm", "test"])?;
        let head = git_text(root, &["rev-parse", "HEAD"])?;
        let members =
            vec![json!({"id":"leaf","head":head,"regression":"unit","test_paths":["case.sh"]})];
        git_text(root, &["rm", "case.sh"])?;
        git_text(root, &["commit", "-qm", "removed"])?;
        let combined = git_text(root, &["rev-parse", "HEAD"])?;
        assert!(
            missing_tests(root, &members, &combined)?
                .is_some_and(|(_, issue)| issue.contains("leaf") && issue.contains("case.sh"))
        );
        Ok(())
    }

    #[test]
    fn successful_combination_must_keep_every_child_assertion_and_marker() {
        let members = vec![
            json!({"id":"first","assertions":{"unit":{"count":true}}}),
            json!({"id":"second","regression":"unit"}),
        ];
        let mut checks = json!({"unit":{"exit":0,"regression_failure_matched":false}});
        assert!(missing(&members, &checks).unwrap().1.contains("count"));
        checks["unit"]["assertions"]["count"] = json!({"state":"pass"});
        assert!(missing(&members, &checks).is_none());
        checks["unit"]["regression_failure_matched"] = json!(true);
        assert!(missing(&members, &checks).unwrap().1.contains("second"));
    }
}
