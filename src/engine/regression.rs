use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::TaskRun;
use crate::settings::Check;
use crate::store::Task;
use crate::workspace::git_text;
use crate::{string, strings};

fn check_for<'a>(run: &'a TaskRun<'_>, plan: &Value) -> Result<&'a Check> {
    let name = string(plan, "check")?;
    run.rt
        .settings
        .checks
        .iter()
        .find(|check| check.name == name && !check.regression_failure.is_empty())
        .context("The planned regression check must have a failure marker.")
}

impl Task {
    /// Use the same stage-specific paths for live edits and interrupted checkpoints.
    pub(crate) fn implementation_paths(&self) -> Result<Vec<String>> {
        let mut allowed = strings(&self.data["allowed"])?;
        if self.data["regression"]["test_first"] == true {
            let tests = strings(&self.data["regression"]["test_paths"])?;
            if self.data["regression_red"].is_object() {
                allowed.retain(|path| !tests.contains(path));
            } else if self.data["regression_tests_ready"] == true {
                return Ok(Vec::new());
            } else if allowed.is_empty() {
                // Native plans may omit a file list. The test phase still has an exact scope.
                return Ok(tests);
            } else {
                allowed.retain(|path| tests.contains(path));
            }
        }
        Ok(allowed)
    }

    pub(crate) fn verify_regression_edits(
        &self,
        paths: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        if self.data["regression"]["test_first"] == true {
            let tests = strings(&self.data["regression"]["test_paths"])?;
            let red = self.data["regression_red"].is_object();
            ensure!(
                (red || self.data["regression_tests_ready"] != true)
                    && paths.iter().all(|path| tests.contains(path) != red),
                "Only planned tests may change before reproduction. After reproduction those files are frozen."
            );
        }
        Ok(())
    }
}

fn reproduced(result: &Value) -> bool {
    result["assertion_error"].is_null()
        && result["exit"]
            .as_i64()
            .is_some_and(|exit| (1..126).contains(&exit))
        && result["regression_failure_matched"] == true
}

fn missing_assertion<'a>(red: &'a Value, green: &Value) -> Option<&'a str> {
    red["assertions"]
        .as_object()?
        .keys()
        .find(|id| green["assertions"][*id]["state"] != "pass")
        .map(String::as_str)
}

pub(super) fn covers(task: &Task, validation: &Value) -> bool {
    let plan = &task.data["regression"];
    if plan.is_null() {
        return true;
    }
    let evidence = &validation["regression"];
    let red = &evidence["red"];
    let green = &evidence["green"];
    plan["check"].as_str().is_some_and(|name| {
        evidence["test_first"] == plan["test_first"]
            && red["check"] == name
            && red["base"] == validation["base"]
            && red["policy"] == validation["policy"]
            && red["revision"] == validation["revision"]
            && reproduced(&red["result"])
            && green["head"] == validation["head"]
            && green["result"] == validation["checks"][name]
            && super::check_passed(&green["result"])
            && missing_assertion(&red["result"], &green["result"]).is_none()
            && green["result"]["regression_failure_matched"] == false
    })
}

impl TaskRun<'_> {
    pub(super) fn test_first(&self, steps: i64) -> Result<Option<Task>> {
        let task = self.task;
        let plan = &task.data["regression"];
        if plan["test_first"] != true || task.data["regression_red"].is_object() {
            return Ok(None);
        }
        let base = string(&task.data, "base")?;
        let checkpoint = string(&task.data, "checkpoint")?;
        let paths = strings(&plan["test_paths"])?;
        if checkpoint != base && self.rt.verify_test_diff(base, checkpoint, &paths).is_err() {
            return self
                .block(
                    "regression_test_first_requires_test_only",
                    Some("The checkpoint already contains edits outside the planned test files."),
                )
                .map(Some);
        }
        if task.data["regression_tests_ready"] == true {
            let check = check_for(self, plan)?;
            let receipt = self.regression_red(check, base, checkpoint)?;
            if !reproduced(&receipt["result"]) {
                return self.advance("blocked", "regression_not_reproduced", json!({
                    "block":{"reason":"regression_not_reproduced","resume":"implement",
                        "message":"The test-only checkpoint did not fail with the configured regression marker."}
                }), receipt).map(Some);
            }
            return self
                .advance(
                    "implement",
                    "regression_reproduced",
                    json!({"regression_red":receipt}),
                    receipt,
                )
                .map(Some);
        }
        let paths = task.implementation_paths()?;
        let tree = self.rt.task_worktree(task, checkpoint)?;
        self.rt.apply_review_input(task, tree.as_ref(), &paths)?;
        let report = self.ask(tree.as_ref(), json!({"regression_step":"write_tests"}))?;
        let status = string(&report.result, "status")?;
        ensure!(
            matches!(status, "candidate" | "progress"),
            "The test-only step needs a test candidate or partial progress."
        );
        let saved = self.checkpoint(|| {
            self.rt
                .save_checkpoint(tree.as_ref(), checkpoint, &paths, self.id, Some(task))
        })?;
        let head = saved.as_deref().unwrap_or(checkpoint);
        self.rt.verify_test_diff(base, head, &paths)?;
        self.advance(
            "implement",
            "regression_tests_saved",
            json!({
                "checkpoint":head,"regression_tests_ready":status == "candidate","steps":steps + 1,
            }),
            json!({"head":head,"complete":status == "candidate","agent":report.receipt()}),
        )
        .map(Some)
    }

    fn regression_red(&self, check: &Check, base: &str, test_head: &str) -> Result<Value> {
        let tree = self.rt.worktree(test_head)?;
        let result = self.run_checks(|rt| rt.run_frozen_check(tree.as_ref(), check, false))?;
        Ok(
            json!({"base":base,"head":test_head,"check":check.name,"policy":self.rt.settings.policy,
            "revision":self.task.revision,"result":result}),
        )
    }

    pub(super) fn regression_evidence(
        &self,
        base: &str,
        head: &str,
        checks: &Value,
    ) -> Result<Value> {
        let plan = &self.task.data["regression"];
        if plan.is_null() {
            return Ok(Value::Null);
        }
        let check = check_for(self, plan)?;
        let paths = strings(&plan["test_paths"])?;
        let green = &checks[&check.name];
        ensure!(
            super::check_passed(green) && green["regression_failure_matched"] == false,
            "The candidate did not pass the planned regression check without its failure marker."
        );
        let test_first = plan["test_first"] == true;
        let red = if test_first {
            self.task.data["regression_red"].clone()
        } else {
            let saved = self
                .checkpoint(|| self.rt.retain_checkpoint(base, head, &paths, self.id))?
                .context(
                    "The candidate did not change any of the planned regression test files.",
                )?;
            self.regression_red(check, base, &saved)?
        };
        let red_head = string(&red, "head")?;
        self.rt.verify_test_diff(base, red_head, &paths)?;
        ensure!(
            red["check"] == check.name
                && red["base"] == base
                && red["policy"] == self.rt.settings.policy
                && red["revision"] == self.task.revision
                && reproduced(&red["result"]),
            "The planned test did not reproduce the expected failure on the base plus test files."
        );
        if let Some(id) = missing_assertion(&red["result"], green) {
            anyhow::bail!(
                "Check {} reported assertion {id} during reproduction, but the candidate is missing a passing receipt for that assertion.",
                check.name
            );
        }
        let mut args = vec![
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--name-only",
            red_head,
            head,
            "--",
        ];
        args.extend(paths.iter().map(String::as_str));
        ensure!(
            git_text(&self.rt.root, &args)?.is_empty(),
            "The final candidate must use the same test files as the failed run."
        );
        Ok(json!({"test_first":test_first,"red":red,"green":{"head":head,"result":green}}))
    }
}
