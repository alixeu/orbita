//! Route failed project checks using observations from the frozen base and candidate.
use super::*;

fn target_failed(task: &Task, check: &Check, result: &Value) -> bool {
    if !result["exit"]
        .as_i64()
        .is_some_and(|code| (1..126).contains(&code))
    {
        return false;
    }
    (task.data["regression"]["check"] == check.name && result["regression_failure_matched"] == true)
        || (task.data["red"]["check"] == check.name
            && task.data["red"]["marker"] == check.scan_failure
            && result["scan_failure_matched"] == true)
}

// Give the implementer recent observations without prescribing a repair strategy.
pub(super) fn record_failure(data: &mut Value, key: &Value, validation: &Value) {
    let Some(name) = key["check"]
        .as_str()
        .filter(|_| key["assertion"].is_string())
    else {
        data["repair_window"] = Value::Null;
        return;
    };
    let result = &validation["checks"][name];
    let failed: Vec<_> = result["assertions"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, item)| item["state"] == "fail")
        .map(|(id, _)| id.as_str())
        .take(3)
        .collect();
    let label = if failed.is_empty() {
        "regression marker".to_owned()
    } else {
        failed.join(", ")
    };
    let mut window = data["repair_window"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    window.push(json!({"head":validation["head"],"label":redact(&format!("{name} / {label}"))}));
    if window.len() > 4 {
        window.remove(0);
    }
    data["repair_window"] = json!(window);
}

fn same_failure(a: &Value, b: &Value) -> bool {
    if a["unavailable_executable"].is_string() {
        return a["unavailable_executable"] == b["unavailable_executable"];
    }
    if !a["exit"].is_i64() || a["exit"] != b["exit"] || assertion_issue(b).is_some() {
        return false;
    }
    match (check_failure_signature(a), check_failure_signature(b)) {
        (None, None) => a["output_digest"].is_string() && a["output_digest"] == b["output_digest"],
        (x, y) => x == y,
    }
}

pub(super) fn confirms(validation: &Value, name: &str, diagnostic: &Value) -> bool {
    let first = &validation["checks"][name];
    let result = &diagnostic["result"];
    diagnostic["head"] == validation["head"]
        && check_passed(first)
        && check_passed(result)
        && first["assertions"]
            .as_object()
            .into_iter()
            .flatten()
            .all(|(id, _)| result["assertions"][id]["state"] == "pass")
}

pub(super) fn confirmed(task: &Task, validation: &Value) -> bool {
    task.data["unstable_checks"]
        .as_object()
        .into_iter()
        .flatten()
        .all(|(name, _)| confirms(validation, name, &validation["confirmations"][name]))
}

impl TaskRun<'_> {
    fn stop_check(
        &self,
        reason: &str,
        message: String,
        failure: &Value,
        validation: &Value,
    ) -> Result<Task> {
        let name = string(failure, "check")?;
        let mut fields = json!({
            "block":{"reason":reason,"resume":"check","check":name,"message":redact(&message)},
            "last_failure":failure,"validation":null,"review":null,"pr_review":null,"pr_review_draft":null,
            "required_assertions":self.task.data["required_assertions"]
        });
        remember_assertions(&mut fields, validation);
        if reason == "check_unstable" {
            fields["unstable_checks"] = self.task.data["unstable_checks"].clone();
            fields["unstable_checks"][name] = json!(true);
        }
        self.advance(
            "blocked",
            reason,
            fields,
            json!({"failure":failure,"validation":validation}),
        )
    }

    // A diagnostic success never replaces a full check run. Even after operator retry,
    // require an independent matching pass for each check with conflicting observations.
    pub(super) fn confirm_unstable_checks(&self, validation: &mut Value) -> Result<Option<Task>> {
        let Some(names) = self.task.data["unstable_checks"].as_object() else {
            return Ok(None);
        };
        for name in names.keys() {
            let check = self
                .rt
                .settings
                .checks
                .iter()
                .find(|check| &check.name == name)
                .context("Check no longer registered")?;
            let diagnostic = self.observe_check(string(validation, "head")?, check)?;
            if !confirms(validation, name, &diagnostic) {
                let failure = json!({"kind":"check","check":name,"diagnostic":diagnostic});
                let message = format!(
                    "Check {name} passed initially, but independent recheck did not confirm all the same assertions passed. Compare both receipts and retry."
                );
                return self
                    .stop_check("check_unstable", message, &failure, validation)
                    .map(Some);
            }
            validation["confirmations"][name] = diagnostic;
        }
        Ok(None)
    }

    pub(super) fn observe_check(&self, head: &str, check: &Check) -> Result<Value> {
        let observed = self.run_checks(|rt| {
            let tree = rt.worktree(head)?;
            rt.run_frozen_check(tree.as_ref(), check, true)
        });
        self.rt.ensure_running()?;
        Ok(match observed {
            Ok(result) => json!({"head":head,"result":result}),
            Err(error) if error.is::<StaleTask>() => return Err(error),
            Err(error) => json!({"head":head,"error":tail(&redact(&format!("{error:#}")), 1000)}),
        })
    }

    pub(super) fn failed_check(
        &self,
        check: &Check,
        result: &Value,
        validation: &Value,
    ) -> Result<Task> {
        let task = self.task;
        let mut failure =
            json!({"kind":"check","check":check.name,"output":string(result,"output")?});
        if result["exit"]
            .as_i64()
            .is_some_and(|code| (1..126).contains(&code))
            && result["assertion_error"].is_null()
        {
            failure["head"] = validation["head"].clone();
            let failed: serde_json::Map<_, _> = result["assertions"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, item)| item["state"] == "fail")
                .take(3)
                .map(|(id, _)| (id.clone(), json!({"state":"fail"})))
                .collect();
            failure["failed_assertions"] = Value::Object(failed);
        }
        let signature = check_failure_signature(result);
        if let Some(signature) = &signature {
            failure["failure_signature"] = json!(signature);
        }
        let name = &check.name;
        let external =
            result["unavailable_executable"].is_string() && result["external_executable"] == true;
        if external && !self.rt.settings.compare_baseline_checks {
            return self.stop_check(
                "check_environment_unavailable",
                format!(
                    "Check {name} could not launch external program {}. Verify installation path and execute permissions before retrying.",
                    string(result, "unavailable_executable")?
                ),
                &failure,
                validation,
            );
        }
        if self.rt.settings.compare_baseline_checks {
            let head = string(validation, "head")?;
            let mut baseline = self.observe_check(string(validation, "base")?, check)?;
            let reference = &baseline["result"];
            let same = same_failure(result, reference);
            let environment = external && same && reference["external_executable"] == true;
            let introduced = check_passed(reference)
                && (result["exit"]
                    .as_i64()
                    .is_some_and(|code| (1..126).contains(&code))
                    || result["external_executable"] == false);
            if reference.is_object() {
                baseline["same_failure"] = json!(same);
            }
            failure["baseline"] = baseline;
            if environment {
                return self.stop_check(
                    "check_environment_unavailable",
                    format!(
                        "Check {name} could not launch external program {} on either baseline or candidate. Fix and retry.",
                        string(result, "unavailable_executable")?
                    ),
                    &failure,
                    validation,
                );
            }
            failure["diagnostic"] = self.observe_check(head, check)?;
            let probe = &failure["diagnostic"]["result"];
            let reproduced = same_failure(result, probe);
            let target = target_failed(task, check, result) && target_failed(task, check, probe);
            if check_passed(probe)
                || (!reproduced
                    && check_failure_signature(result).is_some()
                    && check_failure_signature(probe).is_some())
            {
                let message = format!(
                    "Check {name} produced inconsistent results across two runs of the same candidate. Investigate environment or flakiness. Retry requires both full checks and independent recheck to pass."
                );
                return self.stop_check("check_unstable", message, &failure, validation);
            }
            if same && reproduced && !target && check_failure_signature(result).is_some() {
                let message = format!(
                    "Check {name} hit the same non-target failure on the baseline and both candidate runs. Inspect the pre-existing issue or revise task scope if needed."
                );
                return self.stop_check("check_baseline_failure", message, &failure, validation);
            }
            if !reproduced || !(introduced || target) {
                let message = format!(
                    "Failure attribution for check {name} is undetermined. Inspect baseline, candidate, and recheck receipts; retry re-runs the full check."
                );
                return self.stop_check(
                    "check_failure_inconclusive",
                    message,
                    &failure,
                    validation,
                );
            }
        }
        self.update(|db| {
            repair(
                db,
                task,
                &self.rt.settings,
                failure,
                "check_failed",
                Some(self.id),
                json!({"validation":validation}),
            )
        })
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::workspace::git_text;
    use std::fs;
    use tempfile::TempDir;

    // Each case starts at this project's actual commit and writes refs only in its local clone.
    struct Project {
        directory: TempDir,
        root: std::path::PathBuf,
    }

    impl Project {
        fn new() -> Result<Self> {
            let directory = tempfile::tempdir()?;
            let root = directory.path().canonicalize()?.join("project");
            git_text(
                directory.path(),
                &[
                    "clone",
                    "--quiet",
                    "--local",
                    "--no-checkout",
                    env!("CARGO_MANIFEST_DIR"),
                    "project",
                ],
            )?;
            let source = git_text(
                Path::new(env!("CARGO_MANIFEST_DIR")),
                &["rev-parse", "HEAD"],
            )?;
            git_text(&root, &["checkout", "-q", "-B", "test-base", &source])?;
            git_text(&root, &["config", "user.name", "Baseline Test"])?;
            git_text(&root, &["config", "user.email", "baseline@example.invalid"])?;
            Ok(Self { directory, root })
        }

        fn check(&self, args: &[&str], verification: Value) -> Result<(Runtime, Task)> {
            self.configured_check(args, verification, true)
        }

        fn configured_check(
            &self,
            args: &[&str],
            _verification: Value,
            compare: bool,
        ) -> Result<(Runtime, Task)> {
            fs::write(
                self.root.join(".loop.toml"),
                format!(
                    "[project]\nallowed_paths=['Cargo.toml']\n[run]\ncompare_baseline_checks={compare}\n[checks.unit]\nargv={}\n",
                    json!(args)
                ),
            )?;
            let rt = Runtime::for_test(&self.root)?;
            let base = rt.base()?.context("missing project baseline")?;
            let allowed = vec!["Cargo.toml".to_owned()];
            let tree = rt.worktree(&base)?;
            let path = tree.as_ref().join("Cargo.toml");
            fs::write(
                &path,
                format!("{}\n# triage-candidate\n", fs::read_to_string(&path)?),
            )?;
            let head = rt
                .checkpoint(tree.as_ref(), &base, &allowed, &id())?
                .context("missing candidate")?;
            drop(tree);
            assert_eq!(
                git_text(&self.root, &["rev-parse", &format!("{head}^")])?,
                base
            );
            let task = rt.store.write(|db| {
                let task = db.add_description("Check project manifest")?;
                db.test_transition(&task, "check", "candidate", json!({
                    "base":base,"candidate":head,"checkpoint":head,"allowed":allowed,"policy":rt.settings.policy,
                    "repairs":1,"total_repairs":2,"steps":3
                }),json!({}))
            })?;
            rt.process_task(&task)?;
            let checked = rt.store.get(&task.id)?;
            Ok((rt, checked))
        }
    }

    #[test]
    fn zero_exit_with_failed_assertion_blocks_before_review() -> Result<()> {
        let project = Project::new()?;
        let (rt, task) = project.check(
            &[
                "/bin/sh",
                "-c",
                "echo 'ORBITA_ASSERTION count fail unexpected'; exit 0",
            ],
            json!([]),
        )?;
        assert_eq!(task.phase, "blocked");
        assert_eq!(task.data["block"]["reason"], "check_evidence_invalid");
        assert_eq!(task.data["block"]["check"], "unit");
        assert!(
            task.data["block"]["message"]
                .as_str()
                .unwrap()
                .contains("count")
        );
        assert!(task.data["validation"].is_null());
        let resumed = rt.store.write(|db| db.retry(&task))?;
        assert_eq!(resumed.phase, "check");
        assert_eq!(resumed.data["candidate"], task.data["candidate"]);
        assert_eq!(resumed.data["total_repairs"], 2);
        assert_eq!(resumed.data["steps"], 3);
        Ok(())
    }

    #[test]
    fn conflicting_candidate_runs_block_before_spending_a_repair() -> Result<()> {
        let project = Project::new()?;
        let (rt, task) = project.check(
            &[
                "/bin/sh",
                "-c",
                r#"
            case "$PWD" in */tree-*) echo 'ORBITA_ASSERTION count pass 1'; exit 0;; esac
            echo 'ORBITA_ASSERTION count fail 0'; exit 1"#,
            ],
            json!([]),
        )?;
        assert_eq!(task.phase, "blocked");
        assert_eq!(task.data["block"]["reason"], "check_unstable");
        assert_eq!(task.data["block"]["check"], "unit");
        assert_eq!(task.data["last_failure"]["diagnostic"]["result"]["exit"], 0);
        assert_eq!(task.data["total_repairs"], 2);
        assert!(task.data["validation"].is_null());
        let retry = rt.store.write(|db| db.retry(&task))?;
        assert_eq!(retry.data["steps"], 3);
        rt.process_task(&retry)?;
        let blocked = rt.store.get(&task.id)?;
        assert_eq!(blocked.data["block"]["reason"], "check_unstable");
        assert_eq!(blocked.data["candidate"], task.data["candidate"]);
        assert_eq!(blocked.data["total_repairs"], 2);
        Ok(())
    }

    #[test]
    fn unstable_retry_needs_full_checks_and_an_independent_matching_pass() -> Result<()> {
        let project = Project::new()?;
        let script = project.directory.path().join("test-script");
        let write = |body: &str| {
            crate::test_support::write_script(&script, format!("#!/bin/sh\n{body}\n"), 0o755)
        };
        write(
            "case \"$PWD\" in */tree-*) exit 0;; esac; echo 'ORBITA_ASSERTION count fail 0'; exit 1",
        )?;
        let (rt, task) = project.check(&[script.to_str().unwrap()], json!([]))?;
        assert_eq!(task.data["block"]["reason"], "check_unstable");
        let retry = |task: &Task| -> Result<Task> {
            let resumed = rt.store.write(|db| db.retry(task))?;
            rt.process_task(&resumed)?;
            rt.store.get(&task.id)
        };
        write("case \"$PWD\" in */tree-*) exit 0;; esac; echo 'ORBITA_ASSERTION count pass 1'")?;
        let blocked = retry(&task)?;
        assert_eq!(blocked.data["block"]["reason"], "check_unstable");
        assert!(blocked.data["validation"].is_null());
        write("echo 'ORBITA_ASSERTION count pass 1'")?;
        let passed = retry(&blocked)?;
        assert_eq!(passed.phase, "review");
        assert_eq!(passed.data["total_repairs"], 2);
        let mut validation = passed.data["validation"].clone();
        assert!(confirmed(&passed, &validation));
        validation["confirmations"]["unit"]["head"] = json!("old");
        assert!(!confirmed(&passed, &validation));
        Ok(())
    }

    #[test]
    fn matching_non_target_failure_stays_on_the_baseline() -> Result<()> {
        let project = Project::new()?;
        let (_, task) = project.check(
            &[
                "/bin/sh",
                "-c",
                "echo 'ORBITA_ASSERTION old fail 1'; exit 1",
            ],
            json!([]),
        )?;
        assert_eq!(task.data["block"]["reason"], "check_baseline_failure");
        assert_eq!(task.data["last_failure"]["diagnostic"]["result"]["exit"], 1);
        assert_eq!(task.data["total_repairs"], 2);
        Ok(())
    }

    #[test]
    fn missing_external_program_blocks_even_without_baseline_comparison() -> Result<()> {
        let project = Project::new()?;
        let program = project
            .directory
            .path()
            .canonicalize()?
            .join("missing-check");
        let (_, task) = project.configured_check(&[program.to_str().unwrap()], json!([]), false)?;
        assert_eq!(
            task.data["block"]["reason"],
            "check_environment_unavailable"
        );
        assert_eq!(task.data["block"]["check"], "unit");
        assert!(task.data["last_failure"]["baseline"].is_null());
        assert_eq!(task.data["total_repairs"], 2);
        Ok(())
    }

    #[test]
    fn missing_host_program_resumes_full_checks_on_same_candidate() -> Result<()> {
        let project = Project::new()?;
        let program = project
            .directory
            .path()
            .canonicalize()?
            .join("manifest-check");
        let (rt, task) = project.check(&[program.to_str().unwrap()], json!([]))?;
        assert_eq!(task.phase, "blocked");
        assert_eq!(
            task.data["block"]["reason"],
            "check_environment_unavailable"
        );
        assert_eq!(
            task.data["last_failure"]["baseline"]["result"]["unavailable_executable"],
            json!(program)
        );
        assert!(task.data["validation"].is_null());
        assert_eq!(task.data["total_repairs"], 2);
        std::os::unix::fs::symlink("/usr/bin/true", program)?;
        let retry = rt.store.write(|db| db.retry(&task))?;
        assert_eq!(retry.phase, "check");
        rt.process_task(&retry)?;
        let passed = rt.store.get(&task.id)?;
        assert_eq!(passed.phase, "review");
        assert_eq!(passed.data["validation"]["head"], task.data["candidate"]);
        assert_eq!(passed.data["validation"]["checks"]["unit"]["exit"], 0);
        assert_eq!(passed.data["total_repairs"], 2);
        assert_eq!(passed.data["steps"], 3);
        Ok(())
    }

    #[test]
    fn ambiguous_failure_runs_one_probe_and_waits_without_repairing() -> Result<()> {
        let project = Project::new()?;
        let (rt,task) = project.check(&["/bin/sh","-c","grep -q '^# triage-candidate' Cargo.toml && echo candidate; echo 'tool not found'; exit 127"],json!([]))?;
        assert_eq!(task.phase, "blocked");
        assert_eq!(task.data["block"]["reason"], "check_failure_inconclusive");
        let failure = &task.data["last_failure"];
        assert_eq!(failure["baseline"]["same_failure"], false);
        assert_eq!(failure["diagnostic"]["head"], task.data["candidate"]);
        assert_eq!(failure["diagnostic"]["result"]["exit"], 127);
        assert_eq!(failure["diagnostic"]["result"]["output"], failure["output"]);
        assert_eq!(task.data["total_repairs"], 2);
        assert!(task.data["validation"].is_null());
        assert!(!rt.tick()?);
        assert_eq!(rt.store.get(&task.id)?.generation, task.generation);
        Ok(())
    }
}
