use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

mod baseline;
mod experience;
mod integration;
#[cfg(test)]
mod nested_tests;
mod regression;
pub(crate) mod review;
pub(crate) mod test_risks;
mod workflow_boundary;

use crate::pi::Report;
use crate::settings::{Check, Settings, digest, task_spec};
use crate::store::{Db, StaleTask, Task, TaskLock, TaskMode, decision_block};
use crate::workspace::{check_output_excerpt, git_bytes, git_text};
use crate::{Runtime, id, now, patch, redact, string, strings, tail};

pub(crate) fn current_receipt(task: &Task, receipt: &Value, policy: &str) -> bool {
    crate::nonempty_text(&task.data["candidate"]).is_some_and(|head| receipt["head"] == head)
        && crate::nonempty_text(&task.data["base"]).is_some_and(|base| receipt["base"] == base)
        && task.data["policy"] == policy
        && receipt["policy"] == policy
        && receipt["revision"].as_i64() == Some(task.revision)
}

fn assertion_issue(result: &Value) -> Option<String> {
    if let Some(message) = result["assertion_error"].as_str() {
        return Some(message.to_owned());
    }
    if result["exit"] == 0 {
        let assertions = result.get("assertions")?;
        let Some(entries) = assertions.as_object() else {
            return Some("Invalid assertion receipt format".into());
        };
        if let Some((id, _)) = entries.iter().find(|(_, item)| item["state"] != "pass") {
            return Some(format!("Exit code was 0, but assertion {id} did not pass"));
        }
    }
    None
}

pub(crate) fn check_passed(result: &Value) -> bool {
    result["exit"].as_i64() == Some(0) && assertion_issue(result).is_none()
}

fn missing_repair_assertion<'a>(task: &'a Task, check: &str, receipt: &Value) -> Option<&'a str> {
    task.data["required_assertions"][check]
        .as_object()?
        .keys()
        .find(|id| receipt["assertions"][*id]["state"] != "pass")
        .map(String::as_str)
}

fn passing_checks(task: &Task, checks: &Value) -> bool {
    checks.as_object().is_some_and(|checks| {
        !checks.is_empty()
            && checks.values().all(check_passed)
            && task.data["required_assertions"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys())
                .all(|name| {
                    checks.get(name).is_some_and(|result| {
                        missing_repair_assertion(task, name, result).is_none()
                    })
                })
    })
}

pub(crate) fn review_checks(validation: &Value, settings: &Settings) -> Result<Value> {
    let mut checks = validation["checks"].clone();
    for check in &settings.checks {
        let item = &mut checks[&check.name];
        item["untrusted_output"] = json!(check_output_excerpt(string(item, "output")?, 1000));
        item.as_object_mut()
            .expect("check receipt")
            .remove("output");
    }
    Ok(checks)
}

pub fn review_matches(task: &Task, policy: &str) -> bool {
    let validation = &task.data["validation"];
    let review = &task.data["review"];
    current_receipt(task, validation, policy)
        && current_receipt(task, review, policy)
        && passing_checks(task, &validation["checks"])
        && baseline::confirmed(task, validation)
        && integration::covers(task, validation)
        && regression::covers(task, validation)
        && test_risks::confirmed(review)
        && review["verdict"] == "approve"
        && review_covers_acceptance(task, review)
        && review::approved(task, review)
        && crate::brainstorming::coverage::development_blocks(task).is_empty()
}

pub(crate) fn passing_assertion(checks: &Value, evidence: &Value) -> bool {
    evidence["check"]
        .as_str()
        .zip(evidence["assertion"].as_str())
        .is_some_and(|(check, id)| {
            crate::workspace::valid_assertion_id(id)
                && check_passed(&checks[check])
                && checks[check]["assertions"][id]["state"] == "pass"
        })
}

// Formal acceptance requires a numbered requirement and its text.
pub(crate) fn formal_acceptance(items: &Value) -> bool {
    items.as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["id"].is_u64() && crate::nonempty_text(&item["text"]).is_some())
    })
}

fn review_covers_acceptance(task: &Task, review: &Value) -> bool {
    let criteria = if review["evidence_digest"].is_string() && review["goals"].is_array() {
        &review["goals"]
    } else {
        &task.data["acceptance_items"]
    };
    let Some(items) = criteria.as_array() else {
        return true;
    };
    if !review["acceptance"].is_array() {
        return !formal_acceptance(criteria);
    }
    review["acceptance_digest"] == digest(&task.data["acceptance_items"])
        && review["acceptance"].as_array().is_some_and(|results| {
            results.len() == items.len()
                && items.iter().all(|item| {
                    results.iter().any(|result| {
                        result["id"] == item["id"]
                            && result["state"] == "verified"
                            && result["evidence"].is_object()
                    })
                })
        })
        && review["findings"].as_array().is_some_and(|findings| {
            findings
                .iter()
                .all(|finding| finding["severity"] == "advisory")
        })
}

pub(crate) fn restart_plan(
    db: &Db<'_>,
    task: &Task,
    reason: &str,
    run: Option<&str>,
) -> Result<Task> {
    db.transition(
        task,
        "plan",
        "baseline_invalidated",
        task.replan_data(false),
        json!({"reason": reason}),
        run,
        0,
    )
}

fn check_failure_signature(result: &Value) -> Option<String> {
    if !result["exit"]
        .as_i64()
        .is_some_and(|exit| (1..126).contains(&exit))
    {
        return None;
    }
    let mut failed: Vec<_> = result["assertions"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, assertion)| assertion["state"] == "fail")
        .map(|(id, _)| id.as_str())
        .collect();
    failed.sort_unstable();
    if !failed.is_empty() {
        Some(digest(&json!(failed)))
    } else {
        (result["regression_failure_matched"] == true).then(|| "regression_marker".to_owned())
    }
}

fn remember_assertions(data: &mut Value, validation: &Value) {
    if let Some(checks) = validation["checks"].as_object() {
        for (name, receipt) in checks {
            if let Some(assertions) = receipt["assertions"].as_object() {
                for id in assertions.keys() {
                    data["required_assertions"][name][id] = json!(true);
                }
            }
        }
    }
}

pub(crate) fn repair(
    db: &Db<'_>,
    task: &Task,
    settings: &Settings,
    failure: Value,
    kind: &str,
    run: Option<&str>,
    event: Value,
) -> Result<Task> {
    let mut signature = json!({"kind": failure["kind"], "check": failure["check"]});
    if let Some(observed) = failure["failure_signature"].as_str() {
        signature["assertion"] = json!(observed);
    } else if let Some(failed) = failure["acceptance_delta"]["failed"]
        .as_array()
        .filter(|ids| !ids.is_empty())
    {
        signature["acceptance"] = json!(failed);
    }
    let prior = task.data["repairs"].as_i64().unwrap_or_default();
    let count = if task.data["repair_key"] == signature {
        prior.saturating_add(1)
    } else {
        1
    };
    let total = task.data["total_repairs"]
        .as_i64()
        .unwrap_or(prior)
        .saturating_add(1);
    let mut data = patch(
        &task.data,
        json!({
            "last_failure": failure, "repairs": count, "repair_key": signature, "total_repairs": total,
            "validation": null, "review": null, "pr_review":null, "pr_review_draft":null,
        }),
    );
    if event["review"]["binding"].is_string() {
        data["goal_coverage"] = review::coverage_rows(&event["review"]);
        data["unresolved_items"] = event["review"]["open_findings"].clone();
    }
    if failure["acceptance_delta"].is_object() {
        data["acceptance_delta"] = failure["acceptance_delta"].clone();
    }
    // A repair may change control flow, but a successful rerun must still report the
    // stable assertion IDs seen in earlier attempts, including previously passing IDs.
    let validation = event.get("validation").unwrap_or(&task.data["validation"]);
    remember_assertions(&mut data, validation);
    baseline::record_failure(&mut data, &signature, validation);
    let details = patch(
        &json!({"failure": failure, "head": task.data["candidate"], "repair": count, "total_repairs": total}),
        event,
    );
    let phase = if count > settings.retries || total > settings.retries.saturating_mul(2) {
        data = exhausted_repairs(&data);
        "blocked"
    } else {
        "implement"
    };
    db.transition(task, phase, kind, data, details, run, 0)
}

fn exhausted_repairs(data: &Value) -> Value {
    let good = crate::nonempty_text(&data["known_good"]);
    patch(
        data,
        json!({
            "block": {"reason": "repair_limit", "resume": "implement"},
            "checkpoint": good.or(data["base"].as_str()), "candidate": good,
            "regression_red":good.and_then(|_| data.get("regression_red")),
            "regression_tests_ready":good.is_some() && data["regression_tests_ready"] == true,
            "validation": null, "review": null, "progress": null,
        }),
    )
}

impl Runtime {
    #[cfg(test)]
    pub(crate) fn tick(&self) -> Result<bool> {
        self.tick_with_publication(false)
    }

    pub(crate) fn tick_with_publication(&self, publish_documents: bool) -> Result<bool> {
        let mode = self
            .settings
            .brainstorming_only
            .then_some(TaskMode::Brainstorming);
        if self.stopped() {
            return Ok(false);
        }
        let _ = self.cleanup_ended_worktrees();
        if mode == Some(TaskMode::Brainstorming) {
            return self.process_next(mode, publish_documents);
        }
        let outdated = self.store.read(|db| {
            if !db.scalar::<bool>(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE phase='children')",
                [],
            )? {
                return Ok(None);
            }
            db.outdated_parent(self.base()?.as_deref(), &self.settings.policy)
        })?;
        if let Some(parent) = outdated {
            match self.store.update(&parent.id, |db| {
                restart_plan(
                    db,
                    &parent,
                    "The target or policy changed during the subtask plan.",
                    None,
                )
            }) {
                Err(error) if !error.is::<StaleTask>() => return Err(error),
                Ok(_) => {
                    let _ = self.cleanup_ended_worktrees();
                    return Ok(true);
                }
                _ => return Ok(true),
            }
        }
        if self.process_next(mode, publish_documents)? {
            return Ok(true);
        }
        if self.settings.auto_paths.is_empty()
            || self
                .settings
                .checks
                .iter()
                .all(|c| c.scan_failure.is_empty())
        {
            return Ok(false);
        }
        // Wait until a scan is due before taking a host slot. Recheck in the transaction.
        if self.store.read(|db| {
            Ok(db.meta("scout_after")?.as_i64().unwrap_or_default() > now()
                || db.defer_new(&self.settings)?)
        })? {
            return Ok(false);
        }
        let Some(_permit) = self.work_permit()? else {
            return Ok(false);
        };
        let due = self.store.write(|db| {
            let instant = now();
            if db.meta("scout_after")?.as_i64().unwrap_or_default() > instant {
                return Ok(false);
            }
            db.set_meta("scout_after", &json!(instant + self.settings.scan_interval))?;
            Ok(true)
        })?;
        if !due {
            return Ok(false);
        }
        match self.scan() {
            Ok(made) => Ok(made),
            Err(error) if crate::store::is_database_error(&error) => Err(error),
            Err(_) if self.stopped() => Ok(false),
            Err(error) => {
                let message = redact(&format!("{error:#}"));
                self.store.event(
                    "scout_error",
                    json!({"message": tail(&message, 2000)}),
                    None,
                    None,
                )?;
                Ok(false)
            }
        }
    }

    fn process_next(&self, mode: Option<TaskMode>, publish_documents: bool) -> Result<bool> {
        if self.stopped() {
            return Ok(false);
        }
        let next = |delivery_only: bool| {
            self.store.read(|db| {
                db.next_ready(
                    mode,
                    publish_documents,
                    !delivery_only && db.defer_new(&self.settings)?,
                    delivery_only,
                )
            })
        };
        let Some(mut task) = next(false)? else {
            return Ok(false);
        };
        let permit = if matches!(
            task.phase.as_str(),
            "brainstorm_export" | "brainstorm_publish"
        ) {
            None
        } else if let Some(permit) = self.work_permit()? {
            Some(permit)
        } else {
            let Some(delivery) = next(true)? else {
                return Ok(false);
            };
            task = delivery;
            None
        };
        self.process_admitted(&task, permit)?;
        Ok(true)
    }

    pub(crate) fn retry_selected(&self, task: &Task, failed_event: i64) -> Result<()> {
        let permit = if task.phase == "brainstorm_export" {
            None
        } else {
            Some(
                self.work_permit()?
                    .context("No worker slot is currently available.")?,
            )
        };
        let run = self.store.update(&task.id, |db| {
            self.guard()?;
            let mode = self
                .settings
                .brainstorming_only
                .then_some(TaskMode::Brainstorming);
            let selected = db.ready_task(
                mode,
                false,
                db.defer_new(&self.settings)?,
                false,
                Some(&task.id),
            )?;
            ensure!(selected.as_ref() == Some(task), StaleTask(task.id.clone()));
            // Recheck the displayed failure and local eligibility in the same
            // transaction that claims this step.
            let status = self.workflow_status_in(db, &task.id)?;
            ensure!(
                status["latest_failure_event_id"].as_i64() == Some(failed_event),
                StaleTask(task.id.clone())
            );
            ensure!(
                status["can_advance"] == true,
                "The selected task cannot advance locally."
            );
            if self.settings.github.is_some() {
                db.set_delivery_paused(true)?;
            } else {
                db.ensure_github_idle()?;
            }
            self.ensure_running()?;
            db.start(task)
        })?;
        self.with_workflow_worker(task, |worker| worker.execute_started(task, &run, permit))
    }

    #[cfg(test)]
    fn process_task(&self, task: &Task) -> Result<()> {
        self.process_admitted(task, None)
    }

    fn process_admitted(
        &self,
        task: &Task,
        permit: Option<crate::scheduling::Permit>,
    ) -> Result<()> {
        let run = match self
            .store
            .update(&task.id, |db| self.start_admitted(db, task))
        {
            Ok(Some(run)) => run,
            Ok(None) => return Ok(()),
            Err(error) if error.is::<StaleTask>() => return Ok(()),
            Err(error) => return Err(error),
        };
        self.with_workflow_worker(task, |worker| worker.execute_started(task, &run, permit))
    }

    fn execute_started(
        &self,
        task: &Task,
        run: &str,
        mut permit: Option<crate::scheduling::Permit>,
    ) -> Result<()> {
        let action = TaskRun::new(self, task, run);
        let outcome = match action.execute(&mut permit) {
            Err(error) if error.is::<crate::workflow::decision::Waiting>() => {
                drop(permit.take());
                crate::workflow::decision::park(self, task, run)
            }
            Err(error) if error.is::<crate::workflow::lifecycle::RevisionRequired>() => {
                action.return_for_revision(&error, None)
            }
            other => other,
        };
        let error = match outcome {
            Ok(next) => {
                self.end_workflow(&next, run)?;
                if next.terminal() {
                    let _ = self.cleanup_task_worktree(&next);
                }
                if task.data["children"].is_array()
                    && matches!(next.phase.as_str(), "cancelled" | "plan")
                {
                    let _ = self.cleanup_ended_worktrees();
                }
                // A terminating Pi delegation hands this scheduler slot directly
                // to the researchers. The committed plan remains restartable if
                // we stop here. Start a fresh run against its new generation.
                if crate::orchestration::workflow::current_step(&task.data) == Some("overall")
                    && crate::orchestration::workflow::current_step(&next.data) == Some("analyze")
                    && !self.stopped()
                    && self.store.read(|db| Ok(db.scalar::<bool>(
                        "SELECT EXISTS(SELECT 1 FROM events WHERE task_id=?1 AND run_id=?2 AND kind='brainstorm_dispatch')",
                        [&task.id, run],
                    )?))?
                {
                    return self.process_admitted(&next, permit);
                }
                return Ok(());
            }
            Err(error) => error,
        };
        // Leave a run recoverable if its database write failed. A superseded run
        // can finish without charging the newer task's retry budget.
        if crate::store::is_database_error(&error) {
            return Err(error);
        }
        if !error.is::<StaleTask>() && !self.stopped() {
            match action.failed(&error) {
                Ok(next) => return self.end_workflow(&next, run),
                Err(error) if error.is::<StaleTask>() || self.stopped() => (),
                Err(error) => return Err(error),
            }
        }
        // A stop between writing the Git ref and recording the transition must
        // leave this run visible to Store::recover on the next exclusive start.
        if self.stopped() && task.phase == "implement" && !error.is::<StaleTask>() {
            return Ok(());
        }
        self.store.write(|db| db.abandon(run))
    }
}

// Use the full diagnostic for identity. Display truncation must not merge
// distinct failures, and independent missing-item lines may arrive in any order.
fn failure_identity(kind: &str, message: &str) -> String {
    let mut lines = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    lines.sort_unstable();
    digest(&json!([kind, lines]))
}

fn failure_kind(error: &anyhow::Error) -> &'static str {
    use std::io::ErrorKind::*;
    if error.is::<crate::pi::InvalidReview>() {
        "invalid_review"
    } else if error.is::<crate::pi::IdleTimeout>() {
        "rpc_idle"
    } else if let Some(io) = error.downcast_ref::<std::io::Error>() {
        match io.kind() {
            PermissionDenied => "permission",
            TimedOut | ConnectionRefused | ConnectionAborted | ConnectionReset | BrokenPipe
            | UnexpectedEof | NotConnected => "transport",
            _ => "environment",
        }
    } else if error.is::<crate::pi::InvalidSubmission>() {
        "invalid_submission"
    } else if error.is::<serde_json::Error>() {
        "invalid_format"
    } else {
        "action"
    }
}

struct TaskRun<'a> {
    rt: &'a Runtime,
    task: &'a Task,
    id: &'a str,
}

impl<'a> TaskRun<'a> {
    fn new(rt: &'a Runtime, task: &'a Task, id: &'a str) -> Self {
        Self { rt, task, id }
    }

    fn base(&self) -> Result<Option<String>> {
        if self.task.parent_id.is_some() {
            return Ok(Some(string(&self.task.data, "assigned_base")?.to_owned()));
        }
        self.rt.task_base(self.task)
    }

    fn execute(&self, permit: &mut Option<crate::scheduling::Permit>) -> Result<Task> {
        let task = self.task;
        self.rt.ensure_running()?;
        // The first hook can already launch work. Verify the persisted handoff
        // (including inherited sources) before either delivery enters the workflow.
        if let Err(error) = self.rt.store.read(|db| {
            let current = db.get(&task.id)?;
            ensure!(current == *task, StaleTask(task.id.clone()));
            crate::workflow::continuation::require_source(db, &current)
        }) {
            if crate::store::is_database_error(&error) || error.is::<StaleTask>() {
                return Err(error);
            }
            return self.block("design_evidence_changed", Some(&error.to_string()));
        }
        if task.is_workflow_reply() {
            let answer = crate::workflow::reply::run(self.rt, task, self.id)?;
            return self.update(|db| {
                crate::workflow::reply::current(self.rt, db, task, self.id)?;
                let role = &task.workflow_definition()?["entry"];
                db.event(
                    "pi_trace",
                    json!({
                        "type":"message_end", "loop_session_id":answer["session_id"],
                        "loop_session_role":role, "loop_role":role, "loop_phase":"workflow_reply",
                        "loop_model":answer["model"], "loop_thinking":answer["thinking"],
                        "message":{"role":"assistant","usage":answer["usage"]}
                    }),
                    Some(task),
                    Some(self.id),
                )?;
                db.transition(
                    task,
                    "done",
                    "workflow_reply",
                    self.success_data(json!({"workflow_reply":answer})),
                    answer,
                    Some(self.id),
                    0,
                )
            });
        }
        self.begin_workflow()?;
        if task.mode == TaskMode::Brainstorming {
            return crate::brainstorming::run_admitted(self.rt, task, self.id, permit);
        }
        if task.parent_id.is_some() {
            self.rt.store.read(|db| db.active_parent(task))?;
        }
        if task.phase == "implement"
            && let Some(interrupted) = task.data["pending_checkpoint_run"].as_str()
        {
            // No new edits until the exact ref that failed recovery is present and valid.
            let inspected = self
                .rt
                .interrupted_checkpoint(task, interrupted)
                .and_then(|head| head.context("The disputed checkpoint ref is missing."));
            return self
                .update(|db| db.reconcile_checkpoint(task, interrupted, inspected, Some(self.id)));
        }
        if task.branch.is_empty()
            && (task.phase != "plan"
                || task.parent_id.is_some()
                    && self.rt.store.read(|db| {
                        Ok(db
                            .active_parent(task)?
                            .is_some_and(|parent| parent.branch.is_empty()))
                    })?)
        {
            let parent = self.rt.store.read(|db| db.active_parent(task))?;
            let target = parent
                .as_ref()
                .filter(|p| p.branch.is_empty())
                .unwrap_or(task);
            return self.update(|db| {
                let branch = db.ensure_task_branch(target, None)?;
                db.transition(
                    task,
                    &task.phase,
                    "branch_named",
                    self.success_data(json!({})),
                    json!({"named_task":target.id,"branch":branch}),
                    Some(self.id),
                    0,
                )
            });
        }
        if task.phase != "plan" {
            let reason = if task.data["policy"] != self.rt.settings.policy {
                Some("Operator configuration changed.")
            } else if task.data["base"].as_str() != self.base()?.as_deref() {
                Some("Target branch advanced.")
            } else {
                None
            };
            if let Some(reason) = reason {
                return self.update(|db| restart_plan(db, task, reason, Some(self.id)));
            }
        }
        match task.phase.as_str() {
            "plan" => self.plan(permit),
            "implement" => self.implement(),
            "check" => self.check(),
            "review" => self.review(),
            phase => bail!("Unexpected local task phase {phase}."),
        }
    }

    fn lock_tasks(&self) -> Result<Vec<TaskLock>> {
        // Lock parent before child so a revision never deadlocks with child execution.
        let store = &self.rt.store;
        let ancestors = store.read(|db| db.development_ancestors(self.task, false))?;
        let mut locks = Vec::with_capacity(ancestors.len() + 1);
        for parent in ancestors.iter().rev() {
            locks.push(store.lock(&parent.id)?);
        }
        locks.push(store.lock(&self.task.id)?);
        Ok(locks)
    }

    fn update<T>(&self, apply: impl FnOnce(&Db<'_>) -> Result<T>) -> Result<T> {
        let _locks = self.lock_tasks()?;
        self.rt.store.write(|db| {
            self.rt.ensure_running()?;
            db.active_parent(self.task)?;
            ensure!(
                !crate::workspace::current_root_rejection(
                    &db.get(crate::workspace::root_task_id(self.task))?
                ),
                StaleTask(self.task.id.clone())
            );
            apply(db)
        })
    }

    // Revision and recovery can both supersede a model session while it edits its
    // retained tree. Take the task lock before writing a durable checkpoint ref.
    fn checkpoint(
        &self,
        create: impl FnOnce() -> Result<Option<String>>,
    ) -> Result<Option<String>> {
        let _locks = self.lock_tasks()?;
        self.rt.guard()?;
        let current = self.rt.store.read(|db| {
            db.active_parent(self.task)?;
            ensure!(
                !crate::workspace::current_root_rejection(
                    &db.get(crate::workspace::root_task_id(self.task))?
                ),
                StaleTask(self.task.id.clone())
            );
            db.run_is_current(self.task, self.id)
        })?;
        ensure!(current, StaleTask(self.task.id.clone()));
        create()
    }

    fn record(
        &self,
        phase: &str,
        kind: &str,
        data: Value,
        event: Value,
        after: i64,
    ) -> Result<Task> {
        self.update(|db| {
            if self.task.mode == TaskMode::Brainstorming && self.task.phase == "brainstorm_plan" {
                // Plan RPCs can commit between launch and failure without advancing generation.
                let live = db.get(&self.task.id)?;
                ensure!(
                    db.run_is_current(self.task, self.id)?,
                    StaleTask(self.task.id.clone())
                );
                let mut current = live.data.clone();
                for key in ["action_error", "block"] {
                    if let Some(value) = data.get(key) {
                        current[key] = value.clone();
                    }
                }

                return db.transition(&live, phase, kind, current, event, Some(self.id), after);
            }
            db.transition(self.task, phase, kind, data, event, Some(self.id), after)
        })
    }

    fn success_data(&self, fields: Value) -> Value {
        let mut data = patch(&self.task.data, fields);
        data["action_error"] = Value::Null;
        data
    }

    fn advance(&self, phase: &str, kind: &str, fields: Value, event: Value) -> Result<Task> {
        self.record(phase, kind, self.success_data(fields), event, 0)
    }

    fn block(&self, reason: &str, message: Option<&str>) -> Result<Task> {
        let mut block = json!({"reason": reason, "resume": self.task.phase});
        if let Some(message) = message {
            block["message"] = json!(message);
        }
        self.advance("blocked", reason, json!({"block": block}), json!({}))
    }

    fn failed(&self, error: &anyhow::Error) -> Result<Task> {
        let task = self.task;
        let message = redact(&format!("{error:#}"));
        if error.is::<crate::usage::TaskBudgetReached>() {
            return self.block("task_budget", Some(&message));
        }
        if error.is::<crate::pi::AgentBlocked>() {
            return self.block("agent_blocked", Some(&message));
        }
        if error.is::<crate::pi::PolicyRefusal>() {
            return self.block("provider_policy", Some(&message));
        }
        let mut failure = json!({"phase": task.phase, "message": tail(&message, 2000)});
        if let Some(review) = error.downcast_ref::<crate::pi::ReviewFailure>() {
            failure["outer_phase"] = json!(task.phase);
            failure["inner_phase"] = json!("brainstorm_verify");
            failure["role"] = json!("verifier");
            failure["role_id"] = json!(review.role_id);
            failure["review_direction"] = json!(review.direction);
        }
        if task.data["brainstorm_publication"].is_object() {
            failure["work_version"] = task.data["work_version"].clone();
        }
        let prior = &task.data["action_error"];
        let category = failure_kind(error);
        let same_phase = prior["phase"] == task.phase;
        failure["kind"] = json!(category);
        failure["fingerprint"] = json!(failure_identity(category, &message));
        let repeated_review = same_phase
            && category == "invalid_review"
            && prior["kind"] == category
            && prior["fingerprint"] == failure["fingerprint"];
        let mut counts = if same_phase && prior["counts"].is_object() {
            prior["counts"].clone()
        } else {
            json!({})
        };
        let count = counts[category]
            .as_i64()
            .unwrap_or(0)
            .max(0)
            .saturating_add(1);
        counts[category] = json!(count);
        let total = if same_phase {
            prior["total"]
                .as_i64()
                .unwrap_or(0)
                .max(0)
                .saturating_add(1)
        } else {
            1
        };
        failure["count"] = json!(count);
        failure["total"] = json!(total);
        failure["counts"] = counts;
        let mut data = task.data.clone();
        data["action_error"] = failure.clone();
        let retries = self.rt.settings.retries;
        let (phase, kind, after) = if repeated_review || count > retries || total > retries * 2 {
            let reason = if repeated_review {
                "repeated_review_error"
            } else {
                "action_limit"
            };
            data["block"] = json!({"reason": reason, "resume": task.phase});
            ("blocked", "action_exhausted", 0)
        } else {
            (
                task.phase.as_str(),
                "action_failed",
                (15 << (count - 1).min(5)).min(300),
            )
        };
        self.record(phase, kind, data, failure, after)
    }

    fn ask(&self, tree: &Path, extra: Value) -> Result<Report> {
        let task = self.task;
        let (history, ancestors) = self.rt.store.read(|db| {
            let history = (task.phase != "review")
                .then(|| db.event_index(&task.id, 35, None))
                .transpose()?;
            Ok((history, db.development_ancestors(task, true)?))
        })?;
        let mut context = json!({
            "parent": null,
            "task_id": task.id, "revision": task.revision, "spec": task.spec, "phase": task.phase,
            "operator_guidance":crate::interaction::visible_guidance(&task.data, ""),"approved_design":task.data["approved_design"],
            "workflow_source": task.data["workflow_source"],
            "acceptance_items":task.data["acceptance_items"],
            "required_assertions":task.data["required_assertions"],
            "regression_red":task.data["regression_red"],
            "regression": task.data["regression"],
            "regression_verification":task.data["validation"]["regression"],
            "base": task.data["base"], "checkpoint": task.data["checkpoint"], "plan": task.data["plan"],
            "allowed": task.data["allowed"],
            "can_delegate": task.can_delegate(),
            "can_replan": extra["regression_step"].is_null() && task.can_replan_strategy(),
            "project_write_paths": self.rt.settings.allowed_paths,
            "scout_write_paths": (task.source == "scout").then_some(&self.rt.settings.auto_paths),
        });
        if task.phase == "plan" {
            context["implementation_depth"] = json!(ancestors.len());
            context["delegation_risk"] = task.data["delegation_risk"].clone();
            context["delegation_reason"] = task.data["delegation_reason"].clone();
        }
        if let Some(paths) = task.data["implementation_paths"].as_array() {
            context["implementation_paths"] = json!(paths);
            context["project_write_paths"] = json!(paths);
        }
        if let Some(history) = history {
            context["evidence_index"] = Value::Array(history);
            if crate::array_items(&task.data["repair_window"]).count() > 1 {
                context["untrusted_check_failures"] = task.data["repair_window"].clone();
            }
            context["untrusted_action_error"] = task.data["action_error"].clone();
            context["untrusted_implementation_summary"] = task.data["progress"].clone();
        }
        if task.phase != "review" || task.data["last_failure"]["kind"] == "ci" {
            context["untrusted_feedback"] = task.data["last_failure"].clone();
            if task.phase != "review"
                && task.data["acceptance_delta"].is_object()
                && context["untrusted_feedback"].is_object()
            {
                // Intervening check failures must not hide the last itemized review.
                context["untrusted_feedback"]["acceptance_delta"] =
                    task.data["acceptance_delta"].clone();
            }
        }
        if task.phase == "plan" {
            self.rt.add_guidance(&mut context, None)?;
        } else if task.phase == "implement" {
            if !self.rt.settings.guidance.is_empty() {
                let allowed = strings(&task.data["allowed"])?;
                let scope = (!allowed.is_empty()).then_some(allowed.as_slice());
                self.rt.add_guidance(&mut context, scope)?;
            }
            if task.data["repair_history"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
                && task.data["last_failure"].is_null()
            {
                context["untrusted_repair_history"] = task.data["repair_history"].clone();
            }
        }
        if formal_acceptance(&task.data["acceptance_items"]) {
            context["review_criteria"] = task.data["acceptance_items"].clone();
        }
        let context = patch(&patch(&context, task.decision_context()), extra);
        self.rt
            .ask(&task.phase, tree, self.id, &context, Some(task))
    }

    fn plan(&self, permit: &mut Option<crate::scheduling::Permit>) -> Result<Task> {
        use crate::orchestration::{assignments, workflow};
        let (rt, task) = (self.rt, self.task);
        if rt.store.read(|db| db.scout_needs_approval(task))? {
            return self.update(|db| db.request_scout_approval(task, Some(self.id)));
        }
        let base = self
            .base()?
            .context("A committed target branch is required to plan a task.")?;
        if task.data["scope_request"].is_object()
            && (task.data["base"] != base || task.data["policy"] != rt.settings.policy)
        {
            return self.update(|db| {
                restart_plan(db, task, "Strategy checkpoint is stale.", Some(self.id))
            });
        }
        let mut red = task.data["red"].clone();
        if !red.is_null() {
            let name = string(&red, "check")?;
            let Some(check) = rt.settings.checks.iter().find(|check| {
                check.name == name
                    && !check.scan_failure.is_empty()
                    && red["marker"] == check.scan_failure
            }) else {
                return self.block("scan_scope_removed", None);
            };
            if task.data["scan_base"] != base || red["policy"] != rt.settings.policy {
                let Some(confirmed) = rt.confirm_red(&base, check)? else {
                    if !task.data["pr"].is_null() {
                        return self.block("baseline_already_fixed", None);
                    }
                    return self.advance(
                        "cancelled",
                        "baseline_already_fixed",
                        json!({}),
                        json!({"base": base, "check": name}),
                    );
                };
                red = confirmed;
            }
        }
        let mut context = json!({
            "base": base, "rollback_source": task.data["previous_checkpoint"],
            "needs_branch_slug": task.parent_id.is_some() && task.branch.is_empty(),
            "regression_checks":rt.settings.checks.iter().filter(|check| !check.regression_failure.is_empty())
                .map(|check| &check.name).collect::<Vec<_>>(),
            "previous_regression":task.data["regression"],
            "untrusted_correction_history": task.data["correction"], "untrusted_baseline_check": red,
            "scope_request": task.data["scope_request"],
        });
        if task.data["scope_request"].is_object() && task.data["regression"].is_object() {
            // A scoped replan retains the original regression test and its red receipt.
            context["regression_checks"] = json!([]);
        }
        if task.can_delegate() {
            if task.research_phase() {
                let wf = workflow::State::load(&task.data)?;
                if task.data["research_base"] != base
                    || (task.data["research_implementations"].is_array()
                        && task.data["policy"] != rt.settings.policy)
                {
                    return self.update(|db| restart_plan(db, task, "base_changed", Some(self.id)));
                }
                if wf.step == workflow::Step::Analyze || task.data["research_probe"].is_object() {
                    context["version"] = task.data["work_version"].clone();
                    context["overall_plan"] = task.data["research_outline"].clone();
                    if task.data["research_probe"].is_object() {
                        return assignments::follow_up(rt, task, self.id, &rt.root, &context);
                    }
                    return assignments::run(
                        rt,
                        task,
                        self.id,
                        assignments::Workspace {
                            root: rt.root.clone(),
                            permit: permit.take(),
                        },
                        &context,
                    );
                }
                ensure!(
                    wf.step == workflow::Step::Synthesize,
                    "Unexpected research step."
                );
                context["role_id"] = json!("task_planner");
            }
            crate::orchestration::delegation::configure_workflow(task, &mut context)?;
            if task.research_phase() {
                assignments::add_reports(rt, task, &mut context)?;
            }
        }
        let scope_request = &task.data["scope_request"];
        let previous = task.data["previous_base"].as_str();
        let unfinished = task.data["previous_checkpoint"].as_str();
        let same_base = previous == Some(&base);
        let scoped = scope_request.is_object();
        let integrating = task.research_phase() && task.data["research_implementations"].is_array();
        let report = {
            let source = if integrating {
                rt.store.read(|db| {
                    assignments::implementation::verify_chain(db, task, &rt.settings.policy)
                })?;
                context["can_delegate"] = json!(false);
                context["regression_checks"] = json!([]);
                context["integration_candidate"] = task.data["candidate"].clone();
                string(&task.data, "candidate")?
            } else {
                unfinished.filter(|_| scoped && same_base).unwrap_or(&base)
            };
            let tree = rt.task_worktree(task, source)?;
            self.ask(tree.as_ref(), context)?
        };
        if report.result["status"] == "probe" {
            ensure!(task.research_phase(), "No active research team.");
            return self.advance(
                "plan",
                "research_follow_up",
                json!({"research_probe":report.result}),
                report.receipt(),
            );
        }
        if integrating {
            ensure!(
                report.result["status"] == "planned" && report.result["regression"].is_null(),
                "Synthesize the checked child deliveries before integration."
            );
            let mut fields = json!({"integration_plan":report.result["summary"]});
            if let Some(items) = report.result.get("acceptance_items") {
                fields["acceptance_items"] = items.clone();
            }
            return self.advance("check", "research_integrated", fields, report.receipt());
        }
        if report.result["status"] == "frame" {
            ensure!(task.can_delegate(), "Research delegation is unavailable.");
            return self.update(|db| {
                let live = db.get(&task.id)?;
                ensure!(
                    db.run_is_current(task, self.id)?,
                    StaleTask(task.id.clone())
                );
                let mut data = patch(
                    &live.data,
                    json!({"research_base":base,"action_error":null}),
                );
                if !task.research_phase() {
                    data["work_version"] = json!(live.generation + 1);
                    workflow::State::initial().store_into(&mut data);
                }
                assignments::register(db, &live, &mut data, report.result.clone())?;
                db.transition(
                    &live,
                    "plan",
                    "research_assigned",
                    data,
                    report.receipt(),
                    Some(self.id),
                    0,
                )
            });
        }
        let acceptance = report
            .result
            .get("acceptance_items")
            .unwrap_or(&task.data["acceptance_items"]);
        let assign_branch = |db: &Db<'_>| -> Result<()> {
            if task.branch.is_empty() && db.get(&task.id)?.branch.is_empty() {
                let branch = db.ensure_task_branch(task, report.result["branch_slug"].as_str())?;
                db.event(
                    "branch_named",
                    json!({"branch":branch,"named_task":task.id}),
                    Some(task),
                    Some(self.id),
                )?;
            }
            Ok(())
        };
        if report.result["status"] == "split" {
            let planner_session = rt.store.read(|db| {
                Ok(db
                    .scalar::<String>(
                        "SELECT json_extract(data,'$.session_file') FROM events
                     WHERE task_id=?1 AND run_id=?2 AND kind='pi_session'
                     AND json_extract(data,'$.session_id')=?3 ORDER BY id DESC LIMIT 1",
                        [&task.id, self.id, &report.session],
                    )
                    .optional()?)
            })?;
            let fields = self.success_data(json!({"plan":report.result["summary"], "base":base,
                "planner_session_file": planner_session, "acceptance_items":acceptance,
                "agent_strategy":report.result["agent_strategy"],
                "regression":null,
                "policy":rt.settings.policy, "block":null, "correction":null,
                "previous_base":null,"previous_checkpoint":null}));
            let specs = report.result["subtasks"]
                .as_array()
                .context("Missing subtask specifications")?;
            return self.update(|db| {
                assign_branch(db)?;
                db.split_task(task, specs, fields, report.receipt(), self.id)
            });
        }
        ensure!(
            report.result["status"] == "planned",
            "Pi did not submit a plan."
        );
        let inherited = task
            .data
            .get("implementation_paths")
            .map(strings)
            .transpose()?;
        let paths = if report.result["paths"].as_array().is_none_or(Vec::is_empty) {
            inherited.clone().unwrap_or_default()
        } else {
            rt.settings
                .paths(&report.result["paths"], task.source == "scout")?
        };
        if let Some(scope) = &inherited {
            ensure!(
                !scope.is_empty() && paths.iter().all(|path| scope.contains(path)),
                "The plan exceeds its delegated file scope."
            );
        }
        let summary = string(&report.result, "summary")?.to_owned();
        let mut checkpoint = base.clone();
        if let (Some(previous), Some(unfinished)) = (previous, unfinished)
            && previous != unfinished
        {
            if scoped && same_base {
                rt.verify_diff(&base, unfinished, &paths)?;
                checkpoint = unfinished.to_owned();
            } else if rt.verify_diff(previous, unfinished, &paths).is_ok()
                && let Some(saved) =
                    self.checkpoint(|| rt.transplant(previous, unfinished, &base, &paths, self.id))?
            {
                checkpoint = saved;
            }
        }
        let keep_approved = scoped && same_base && task.data["policy"] == rt.settings.policy;
        let approved = |key: &str| {
            task.data[key]
                .as_str()
                .filter(|sha| keep_approved && rt.verify_diff(&base, sha, &paths).is_ok())
        };
        let correction = &task.data["correction"];
        let feedback = if scoped {
            task.data["last_failure"].clone()
        } else if !correction.is_null() {
            json!({"kind": "correction", "previous_spec": correction["previous_spec"]})
        } else {
            Value::Null
        };
        let mut regression = &report.result["regression"];
        let previous_regression = &task.data["regression"];
        if scoped && previous_regression.is_object() {
            ensure!(
                regression.is_null() || regression == previous_regression,
                "A strategy change must preserve the existing regression plan."
            );
            regression = previous_regression;
        }
        if regression.is_object() {
            let tests = rt
                .settings
                .paths(&regression["test_paths"], task.source == "scout")?;
            ensure!(
                inherited
                    .as_ref()
                    .is_none_or(|scope| tests.iter().all(|path| scope.contains(path))),
                "Regression tests exceed the delegated file scope."
            );
        }
        let keep_regression = keep_approved
            && regression.is_object()
            && regression == previous_regression
            && unfinished == Some(checkpoint.as_str());
        let mut fields = json!({
            "base": base, "checkpoint": checkpoint, "allowed": paths, "plan": summary, "acceptance_items":acceptance,
            "agent_strategy":report.result["agent_strategy"],
            "regression":regression,"regression_red":keep_regression.then_some(&task.data["regression_red"]),
            "regression_tests_ready":keep_regression && task.data["regression_tests_ready"] == true,
            "policy": rt.settings.policy, "steps": task.data["steps"].as_i64().unwrap_or_default(),
            "total_repairs": task.data["total_repairs"].as_i64().unwrap_or_default(),
            "repairs": if keep_approved { task.data["repairs"].as_i64().unwrap_or_default() } else { 0 },
            "repair_window":keep_approved.then_some(&task.data["repair_window"]),
            "unstable_checks":keep_approved.then_some(&task.data["unstable_checks"]),
            "repair_key": keep_approved.then_some(&task.data["repair_key"]), "scope_request": null,
            "progress": null, "correction": null, "previous_base": null, "previous_checkpoint": null,
            "candidate": null, "validation": null, "review": null, "block": null,
            "known_good": approved("known_good"), "previous_good": approved("previous_good"),
            "last_failure": feedback,
        });
        if rt.settings.repair_history {
            match rt.related_repairs(&base, &paths) {
                Ok(items) => fields["repair_history"] = Value::Array(items),
                // Historical evidence is advisory. An unreadable hint must not strand a plan.
                Err(_) => fields["repair_history_skipped"] = json!(true),
            }
        }
        if !red.is_null() {
            fields["red"] = red;
            fields["scan_base"] = json!(base);
        }
        let event = patch(
            &json!({"base": base, "checkpoint": checkpoint, "files": paths, "plan": summary,
                "repair_history":fields["repair_history"], "acceptance_items":acceptance,
                "agent_strategy":fields["agent_strategy"],
                "regression":fields["regression"]}),
            report.receipt(),
        );
        self.update(|db| {
            assign_branch(db)?;
            db.transition(
                task,
                "implement",
                "plan_frozen",
                self.success_data(fields),
                event,
                Some(self.id),
                0,
            )
        })
    }

    fn implement(&self) -> Result<Task> {
        let (rt, task) = (self.rt, self.task);
        let steps = task.data["steps"].as_i64().unwrap_or_default();
        if let Some(updated) = self.test_first(steps)? {
            return Ok(updated);
        }
        let parent = string(&task.data, "checkpoint")?;
        let allowed = strings(&task.data["allowed"])?;
        let editable = task.implementation_paths()?;
        if let Some(scope) = task.data["implementation_paths"].as_array() {
            ensure!(
                !allowed.is_empty()
                    && allowed
                        .iter()
                        .chain(&editable)
                        .all(|p| scope.contains(&json!(p))),
                "The implementation cannot expand its delegated paths."
            );
        }
        let (report, changed) = {
            let tree = rt.task_worktree(task, parent)?;
            rt.apply_review_input(task, tree.as_ref(), &editable)?;
            let report = match self.ask(tree.as_ref(), json!({})) {
                Err(error) if error.is::<crate::workflow::lifecycle::RevisionRequired>() => {
                    // Keep the rejected author's edits under the normal file and run guards.
                    let saved = self.checkpoint(|| {
                        rt.save_checkpoint(tree.as_ref(), parent, &editable, self.id, Some(task))
                    })?;
                    return self.return_for_revision(&error, saved.as_deref());
                }
                report => report?,
            };
            ensure!(
                matches!(
                    report.result["status"].as_str(),
                    Some("candidate" | "progress" | "replan")
                ),
                "Unexpected implementation response."
            );
            let saved = self.checkpoint(|| {
                rt.save_checkpoint(tree.as_ref(), parent, &editable, self.id, Some(task))
            })?;
            (report, saved)
        };
        let checkpoint = changed.as_deref().unwrap_or(parent);
        let summary = string(&report.result, "summary")?.to_owned();
        if report.result["status"] == "replan" {
            ensure!(
                task.can_replan_strategy(),
                "Strategy replanning is unavailable. Make progress on the current plan or request a decision."
            );
            let request = json!({
                "reason": redact(string(&report.result, "reason")?),
                "summary": redact(&summary),
            });
            let unchanged = if changed.is_none() {
                task.data["unchanged_replans"].as_u64().unwrap_or_default() + 1
            } else {
                0
            };
            // Scoped planning preserves the checkpoint and budget without opening another split.
            let fields = json!({
                "scope_request":request, "previous_base":task.data["base"], "previous_checkpoint":checkpoint,
                "unchanged_replans":unchanged,
                "checkpoint":checkpoint, "steps":steps + 1, "candidate":null, "validation":null, "review":null
            });
            let event = patch(
                &json!({"request":request,"checkpoint":checkpoint}),
                report.receipt(),
            );
            return self.advance("plan", "strategy_replanned", fields, event);
        }
        let candidate = report.result["status"] == "candidate";
        if candidate {
            rt.verify_diff(string(&task.data, "base")?, checkpoint, &allowed)?;
        } else {
            ensure!(
                changed.is_some(),
                "Progress requires saved partial changes."
            );
        }
        let (phase, kind) = if candidate {
            ("check", "candidate")
        } else {
            ("implement", "checkpoint")
        };
        let event = patch(
            &json!({"summary": summary, "checkpoint": checkpoint}),
            report.receipt(),
        );
        self.advance(
            phase,
            kind,
            json!({
                "checkpoint": checkpoint, "progress": summary, "steps": steps + 1,
                "unchanged_replans":null,
                "candidate": candidate.then_some(checkpoint), "validation": null, "review": null,
            }),
            event,
        )
    }

    // A scheduler stop affects every task. Superseding a single run must only
    // interrupt its own process group, even when revision happens in another process.
    fn run_checks<T>(&self, run: impl FnOnce(&Runtime) -> Result<T>) -> Result<T> {
        use std::sync::{atomic::Ordering, mpsc};
        use std::time::Duration;

        let current = || {
            self.rt
                .store
                .read(|db| db.run_is_current(self.task, self.id))
        };
        self.rt.ensure_running()?;
        ensure!(current()?, StaleTask(self.task.id.clone()));
        let worker = self.rt.research_runtime();
        let (done, wait) = mpsc::channel::<()>();
        let result = std::thread::scope(|scope| {
            let stop = worker.stop.clone();
            scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    wait.recv_timeout(Duration::from_millis(150))
                {
                    // Transient read errors do not imply cancellation.
                    if self.rt.stopped() || matches!(current(), Ok(false)) {
                        stop.store(true, Ordering::Release);
                        break;
                    }
                }
            });
            let result = run(&worker);
            drop(done);
            result
        });
        if !current()? {
            self.rt.store.write(|db| {
                db.event(
                    "check_superseded",
                    json!({"interrupted":worker.stopped()}),
                    Some(self.task),
                    Some(self.id),
                )?;
                Ok(())
            })?;
            return Err(StaleTask(self.task.id.clone()).into());
        }
        self.rt.ensure_running()?;
        result
    }

    fn registered_results(&self, checks: &Value) -> bool {
        let registered = &self.rt.settings.checks;
        checks.as_object().is_some_and(|entries| {
            !entries.is_empty()
                && entries.len() == registered.len()
                && registered.iter().all(|c| entries.contains_key(&c.name))
        })
    }

    fn check(&self) -> Result<Task> {
        let (rt, task) = (self.rt, self.task);
        let base = string(&task.data, "base")?;
        let head = string(&task.data, "candidate")?;
        rt.verify_diff(base, head, &strings(&task.data["allowed"])?)?;
        let mut checks = self.run_checks(|worker| {
            let tree = worker.task_worktree(task, head)?;
            crate::workspace::verify_frozen(tree.as_ref(), head)?;
            let result = worker.checks(tree.as_ref())?;
            crate::workspace::verify_frozen(tree.as_ref(), head)?;
            Ok(result)
        })?;
        ensure!(
            self.registered_results(&checks),
            "Expected receipts for all registered project checks."
        );
        let mut validation = json!({"head": head, "base": base, "policy": rt.settings.policy, "revision": task.revision, "checks": checks});
        for check in &rt.settings.checks {
            let receipt = &checks[&check.name];
            let issue = assertion_issue(receipt).or_else(|| {
                if receipt["exit"] != 0 {
                    return None;
                }
                missing_repair_assertion(task, &check.name, receipt)
                    .map(|id| format!("修复前的断言 {id} 缺少通过回执"))
            });
            if let Some(issue) = issue {
                let message = redact(&format!(
                    "检查 {} 的证据无效，{issue}。请核对检查脚本，重试将重新检查同一候选。",
                    check.name
                ));
                return self.advance("blocked", "check_evidence_invalid", json!({
                    "block":{"reason":"check_evidence_invalid","resume":"check","check":check.name,"message":message},
                    "validation":null,"review":null,"pr_review":null,"pr_review_draft":null,
                    "last_failure":{"kind":"check_evidence_invalid","check":check.name,"head":head,"message":message}
                }), json!({"validation":validation,"check":check.name,"message":message}));
            }
        }
        for check in &rt.settings.checks {
            let result = &checks[&check.name];
            if !check_passed(result) {
                return self.failed_check(check, result, &validation);
            }
        }
        if rt.settings.compare_baseline_checks {
            for check in &rt.settings.checks {
                let result = &mut checks[&check.name];
                if result["scope"] != "diff_only" {
                    let baseline = self.observe_check(base, check)?;
                    test_risks::compare_execution(&baseline["result"], result);
                }
            }
            validation["checks"] = checks.clone();
        }
        if let Some(blocked) = self.check_children(&mut validation)? {
            return Ok(blocked);
        }
        if let Some(blocked) = self.confirm_unstable_checks(&mut validation)? {
            return Ok(blocked);
        }
        if !task.data["regression"].is_null() {
            validation["regression"] = match self.regression_evidence(base, head, &checks) {
                Ok(evidence) => evidence,
                Err(error) if error.is::<StaleTask>() => return Err(error),
                Err(error) => {
                    return self.block(
                        "regression_evidence_missing",
                        Some(&redact(&format!("{error:#}"))),
                    );
                }
            };
        }
        let event = json!({"validation": validation});
        self.advance("review", "checks_passed", event.clone(), event)
    }

    fn review(&self) -> Result<Task> {
        let (rt, task) = (self.rt, self.task);
        let validation = &task.data["validation"];
        ensure!(
            current_receipt(task, validation, &rt.settings.policy)
                && self.registered_results(&validation["checks"])
                && passing_checks(task, &validation["checks"])
                && baseline::confirmed(task, validation)
                && integration::covers(task, validation)
                && regression::covers(task, validation),
            "Review requires current passing checks and any planned regression evidence."
        );
        let head = string(validation, "head")?;
        let base = string(validation, "base")?;
        let checkout = rt.task_worktree(task, head)?;
        let tree = checkout.as_ref();
        crate::workspace::verify_frozen(tree, head)?;
        let outcome = {
            let stat = git_text(tree, &["diff", "--no-ext-diff", "--stat", base, head, "--"])?;
            let raw = git_bytes(
                tree,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--raw",
                    "-z",
                    "--patch",
                    "--no-renames",
                    "--unified=3",
                    base,
                    head,
                    "--",
                ],
            )?;
            let diff = String::from_utf8_lossy(&raw);
            let test_paths =
                crate::array_items(&task.data["regression"]["test_paths"])
                    .filter_map(Value::as_str)
                    .chain(rt.settings.checks.iter().flat_map(|check| {
                        check.argv.iter().map(|arg| arg.trim_start_matches("./"))
                    }))
                    .collect();
            let (change, mut risks) = test_risks::scan(&diff, &test_paths)?;
            for (check, result) in validation["checks"].as_object().into_iter().flatten() {
                if let Some(risk) = result.get("coverage_risk") {
                    risks.push(json!({"id":risks.len()+1, "kind":"test_execution_reduced",
                        "check":check, "comparison":risk}));
                }
            }
            let size = change.chars().count();
            let limit = rt.settings.review_diff_limit;
            let change = redact(change);
            let mut context = json!({"candidate":head,"base":base,"untrusted_diff_stat":tail(&stat, 3000),
                "plan_paths":task.data["allowed"],"checks":review_checks(validation, &rt.settings)?});
            let actual: Vec<_> = rt.checkpoint_paths(base, head)?.into_iter().collect();
            if !rt.settings.guidance.is_empty() {
                rt.add_guidance(&mut context, Some(&actual))?;
            }
            if !risks.is_empty() {
                context["test_risks"] = Value::Array(risks);
            }
            let parts = if size <= limit {
                None
            } else if let Some(parts) =
                review::diff_parts(&change, limit).filter(|parts| !parts.is_empty())
            {
                Some(parts)
            } else {
                return self.block_review_size(size, limit);
            };
            self.review_round(tree, context, &change, parts.as_deref(), &actual)?
        };
        let mut review = match outcome {
            review::Round::Complete(receipt) => receipt,
            review::Round::Pause(message) => return self.block("review_coverage", Some(&message)),
        };
        if validation["checks"].as_object().is_some_and(|checks| {
            !checks.is_empty() && checks.values().all(|check| check["scope"] == "diff_only")
        }) {
            review["summary"] = json!(format!(
                "Diff inspected. Functionality unverified.\n\n{}",
                string(&review, "summary")?
            ));
        }
        if review["verdict"] == "approve" {
            match rt.repair_observation(task) {
                Ok(Some(observation)) => review["repair"] = observation,
                Ok(None) => (),
                // A missing historical Git object must not invalidate the current review.
                Err(_) => review["repair_skipped"] = json!(true),
            }
        }
        crate::workspace::verify_frozen(tree, head)?;
        self.finish_review(review)
    }

    fn block_review_size(&self, size: usize, limit: usize) -> Result<Task> {
        let message = format!(
            "The candidate diff is {size} characters and cannot be split within the {limit}-character review budget per part. Narrow the deliverable or raise run.review_diff_limit."
        );
        self.block("review_too_large", Some(&message))
    }

    fn review_parts(
        &self,
        tree: &Path,
        context: &Value,
        parts: &[review::Part<'_>],
    ) -> Result<(Report, Vec<Value>)> {
        let (key, cached) = self.rt.store.read(|db| {
            let task = self.task;
            let parent = db.active_parent(task)?;
            let key = digest(&json!([
                "independent-review",
                task.revision,
                self.rt.settings.policy,
                context,
                task.spec,
                task.data["plan"],
                task.data["agent_strategy"]["review"]["thinking"],
                task.data["acceptance_items"],
                task.decision_context(),
                task.data["operator_guidance"],
                parent.map(|p| json!([p.spec, p.decision_context(), p.data["operator_guidance"]]))
            ]));
            let cached = db.column::<Value>(
                "SELECT data FROM events WHERE task_id=?1 AND kind='review_section_approved'
                 AND json_extract(data,'$.review_key')=?2 ORDER BY id",
                params![task.id, key],
            )?;
            Ok((key, cached))
        })?;
        let mut section_context = context.clone();
        section_context
            .as_object_mut()
            .expect("review context")
            .remove("test_risks");
        let mut receipts = Vec::with_capacity(parts.len());
        for (index, part) in parts.iter().enumerate() {
            let scope = json!({"index":index+1,"total":parts.len(),"file_header":part.file_header,"hunk_header":part.hunk_header});
            let diff_digest = digest(&json!(part.text));
            if let Some(receipt) = cached
                .iter()
                .rev()
                .find(|entry| entry["scope"] == scope && entry["diff_digest"] == diff_digest)
            {
                receipts.push(receipt.clone());
                continue;
            }
            crate::workspace::verify_frozen(tree, string(context, "candidate")?)?;
            let report = self.ask(
                tree,
                patch(
                    &section_context,
                    json!({"review_scope":scope,"untrusted_diff":part.text}),
                ),
            )?;
            crate::workspace::verify_frozen(tree, string(context, "candidate")?)?;
            let status = string(&report.result, "status")?;
            let receipt = json!({"scope":scope,"diff_digest":diff_digest,"review_key":key,
                "verdict":status,"summary":report.result["summary"],"agent":report.receipt()});
            if status == "approve" {
                self.update(|db| {
                    ensure!(
                        db.run_is_current(self.task, self.id)?,
                        StaleTask(self.task.id.clone())
                    );
                    db.event(
                        "review_section_approved",
                        receipt.clone(),
                        Some(self.task),
                        Some(self.id),
                    )?;
                    Ok(())
                })?;
            }
            receipts.push(receipt);
            if status != "approve" {
                return Ok((report, receipts));
            }
            self.rt.guard()?;
        }
        let integration = self.ask(
            tree,
            patch(
                context,
                json!({"review_scope":{"integration":true},
            "untrusted_partition_reviews":receipts}),
            ),
        )?;
        Ok((integration, receipts))
    }

    fn with_current_review(&self, apply: impl FnOnce(&Db<'_>) -> Result<Task>) -> Result<Task> {
        let (rt, task, run) = (self.rt, self.task, Some(self.id));
        let validation = &task.data["validation"];
        // Keep the ancestor locks, but do not hold SQLite's exclusive writer
        // slot while loading configuration or waiting for Git.
        let _locks = self.lock_tasks()?;
        rt.ensure_running()?;
        let policy = Settings::load(&rt.root, &rt.store.directory)?.policy;
        let base = rt.task_base(task)?;
        rt.store.write(|db| {
            rt.ensure_running()?;
            db.active_parent(task)?;
            ensure!(
                db.run_is_current(task, self.id)?,
                StaleTask(task.id.clone())
            );
            let root = db.root_task(task)?;
            ensure!(
                !crate::workspace::current_root_rejection(&root),
                StaleTask(task.id.clone())
            );
            if policy != validation["policy"] || base.as_deref() != root.data["base"].as_str() {
                return restart_plan(
                    db,
                    &root,
                    "The base or configuration changed during review.",
                    if task.parent_id.is_some() { None } else { run },
                );
            }
            if task.parent_id.is_some() && task.data["assigned_base"] != validation["base"] {
                return restart_plan(
                    db,
                    task,
                    "The assigned checkpoint changed during review.",
                    run,
                );
            }
            apply(db)
        })
    }

    fn finish_review(&self, mut review: Value) -> Result<Task> {
        if review["acceptance"].is_array() {
            review["acceptance_delta"] =
                review::acceptance_delta(&self.task.data["acceptance_delta"], &review);
        }
        let (rt, task, run) = (self.rt, self.task, Some(self.id));
        let validation = &task.data["validation"];
        self.with_current_review(|db| {
            if db.pending_guidance(task)? {
                return db.transition(task, "review", "candidate_review_withheld", task.data.clone(),
                    json!({"head":validation["head"]}), run, 0);
            }
            review::validate_snapshot(db, task, &review)?;
            if review["verdict"] == "reject" {
                if let Some(question) = review::scope_question(task, &review) {
                    let options = json!({"A":"Keep the original requirements and revise the candidate.",
                        "B":"Accept only the listed scope changes and independently recheck the candidate."});
                    let block = decision_block("review", task.revision, &question, options, "task");
                    let event = patch(&block["decision"],json!({"review":review}));
                    let mut data = self.success_data(json!({"block":block,"goal_coverage":review::coverage_rows(&review),
                        "unresolved_items":review["open_findings"]}));
                    let decision = string(&block["decision"],"id")?;
                    data["development_scope_requests"][decision] = review::scope_request(&review);
                    return db.transition(task,"blocked","decision_requested",data,event,run,0);
                }
                let mut failure = json!({"kind": "review", "summary": review["summary"]});
                if review["acceptance"].is_array() {
                    failure["acceptance"] = review["acceptance"].clone();
                    failure["acceptance_delta"] = review["acceptance_delta"].clone();
                    failure["findings"] = review["findings"].clone();
                }
                failure["open_findings"] = review["open_findings"].clone();
                return repair(db, task, &rt.settings, failure, "review_rejected", run, json!({"review": review}));
            }
            ensure!(review::approved(task, &review), "Review approval is missing current independent judgments or finding dispositions.");
            ensure!(crate::brainstorming::coverage::development_blocks(task).is_empty(), "Outstanding scope or evidence disputes block development approval.");
            ensure!(test_risks::confirmed(&review), "Review approval is missing test risk confirmations.");
            ensure!(review_covers_acceptance(task, &review), "Review approval is missing current acceptance evidence.");
            let head = &validation["head"];
            let previous = &task.data["known_good"];
            let phase = if task.parent_id.is_none() && rt.settings.github.is_some() { "publish" } else { "done" };
            let data = self.success_data(json!({
                "review": review, "acceptance_delta":review["acceptance_delta"], "known_good": head, "waiting_since": now(),
                "goal_coverage":review::coverage_rows(&review), "unresolved_items":review["open_findings"],
                "development_review_version": 1,
                "publish_attempt": task.data["publish_attempt"].as_i64().unwrap_or_default().saturating_add(1),
                "previous_good": if previous != head { previous } else { &task.data["previous_good"] },
            }));
            let event = json!({"validation": validation, "review": review, "replaced": previous});
            let approved = db.transition(task, phase, "candidate_approved", data, event, run, 0)?;
            if approved.parent_id.is_some() {
                db.accept_child(&approved)?;
            }
            Ok(approved)
        })
    }
}

impl Runtime {
    fn confirm_red(&self, base: &str, check: &Check) -> Result<Option<Value>> {
        let mut runs: Vec<Value> = Vec::with_capacity(2);
        for _ in 0..2 {
            self.ensure_running()?;
            let result = {
                let tree = self.worktree(base)?;
                self.run_check(tree.as_ref(), &check.argv, &check.scan_failure)?
            };
            let exit = result["exit"]
                .as_i64()
                .context("Missing scout check exit status.")?;
            if !(1..126).contains(&exit)
                || result["scan_failure_matched"] != true
                || runs
                    .first()
                    .is_some_and(|first| first["exit"] != result["exit"])
            {
                return Ok(None);
            }
            runs.push(result);
        }
        Ok(Some(
            json!({"check": check.name, "marker": check.scan_failure, "base": base, "policy": self.settings.policy, "runs": runs}),
        ))
    }

    fn scan(&self) -> Result<bool> {
        let Some(snapshot) = self.bound_workflow("scout")? else {
            return Ok(false);
        };
        crate::workflow::validate_for_task(&snapshot, TaskMode::Development, &self.settings)?;
        let Some(base) = self.base()? else {
            return Ok(false);
        };
        for check in self
            .settings
            .checks
            .iter()
            .filter(|c| !c.scan_failure.is_empty())
        {
            let fingerprint = digest(&json!([base, check.name, check.scan_failure]));
            if self
                .store
                .read(|db| db.seen_scout_failure(&fingerprint, check))?
            {
                continue;
            }
            let Some(red) = self.confirm_red(&base, check)? else {
                continue;
            };
            let scout_run = id();
            let report = {
                let tree = self.worktree(&base)?;
                self.ask("scout", tree.as_ref(), &scout_run, &json!({"base": base, "untrusted_failed_check": red, "project_write_paths": self.settings.allowed_paths, "scout_write_paths": self.settings.auto_paths}), None)?
            };
            self.ensure_running()?;
            if report.result["status"] == "skip" {
                let summary = string(&report.result, "summary")?.to_owned();
                self.store.event(
                    "scout_skipped",
                    json!({"check": check.name, "base": base, "summary": summary}),
                    None,
                    Some(&scout_run),
                )?;
                continue;
            }
            ensure!(
                report.result["status"] == "found",
                "Pi did not submit a discovery result."
            );
            let paths = self.settings.paths(&report.result["paths"], true)?;
            let spec = task_spec(&report.result)?;
            let made = self.store.write(|db| {
                self.ensure_running()?;
                if db.seen_scout_failure(&fingerprint, check)? {
                    return Ok(false);
                }
                let (task, made) = db.add(
                    &spec,
                    "scout",
                    None,
                    None,
                    Some(&fingerprint),
                    json!({"agent_workflow":snapshot, "red": red, "scan_base": base, "scout_paths": paths, "scout_evidence": report.result["evidence"]}),
                )?;
                if made {
                    // Scouting precedes admission. Only attach this run's unowned evidence.
                    db.execute(
                        "UPDATE events SET task_id=?1, revision=?2 WHERE task_id IS NULL
                         AND run_id=?3 AND kind IN ('pi_trace','pi_session')",
                        params![task.id, task.revision, scout_run],
                    )?;
                    let evidence = patch(&json!({"red": red, "paths": paths, "evidence": report.result["evidence"]}), report.receipt());
                    db.event("reproduced_defect", evidence, Some(&task), Some(&scout_run))?;
                }
                Ok(made)
            })?;
            if made {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::{TempDir, tempdir};

    const CONFIG: &str = r#"
[pi]
binary = "/usr/bin/false"
[project]
allowed_paths = ["answer.txt"]
[checks.unit]
argv = ["/usr/bin/true"]
"#;

    fn fixture() -> Result<(TempDir, Runtime)> {
        let dir = tempdir()?;
        let root = dir.path().canonicalize()?;
        crate::test_support::init_repo(&root)?;
        fs::write(root.join(".loop.toml"), CONFIG)?;
        fs::write(root.join("answer.txt"), "41\n")?;
        git_text(&root, &["add", "--", "answer.txt"])?;
        git_text(&root, &["commit", "-qm", "baseline"])?;
        Ok((dir, Runtime::for_test(&root)?))
    }

    fn ready_review(rt: &Runtime, head: &str) -> Result<Task> {
        let base = rt.base()?.unwrap();
        rt.store.write(|db| {
            let task = db.add_description("Return 42.")?;
            let validation = json!({"revision": task.revision, "base": base, "head": head,
                "policy": rt.settings.policy, "checks": {"unit": {"exit": 0, "output": "ok"}}});
            db.test_transition(
                &task,
                "review",
                "checks_passed",
                json!({"base": base, "checkpoint": head,
                "candidate": head, "policy": rt.settings.policy, "validation": validation,
                "allowed": ["answer.txt"]}),
                json!({"validation": validation}),
            )
        })
    }

    fn approval(rt: &Runtime, task: &Task) -> Result<Value> {
        let review = json!({"revision":task.revision, "base":task.data["base"], "head":task.data["candidate"],
            "policy":task.data["policy"], "verdict":"approve", "summary":"Verified the answer."});
        rt.store.read(|db| review::test_approval(db, task, &review))
    }

    #[test]
    fn repairs_cannot_erase_assertions_from_earlier_failed_or_passing_checks() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let mut task = ready_review(&rt, "candidate")?;
        for id in ["first", "second"] {
            let event = json!({"validation":{"checks":{"unit":{"exit":1,"assertions":{
                id:{"state":"fail"}, "existing":{"state":"pass"}}}}}});
            task = rt.store.write(|db| {
                repair(
                    db,
                    &task,
                    &rt.settings,
                    json!({"kind":"check","check":"unit"}),
                    "check_failed",
                    None,
                    event,
                )
            })?;
        }
        let mut checks = json!({"unit":{"exit":0,"assertions":{"second":{"state":"pass"}}}});
        assert!(!passing_checks(&task, &checks));
        checks["unit"]["assertions"]["first"] = json!({"state":"pass"});
        assert!(!passing_checks(&task, &checks));
        checks["unit"]["assertions"]["existing"] = json!({"state":"pass"});
        assert!(passing_checks(&task, &checks));
        Ok(())
    }

    #[test]
    fn approval_cannot_cover_missing_or_contradictory_regression_assertions() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let mut task = ready_review(&rt, "candidate")?;
        task.data["regression"] =
            json!({"check":"unit","test_first":true,"test_paths":["check.sh"]});
        let red = json!({"check":"unit","base":task.data["base"],"revision":task.revision,"policy":rt.settings.policy,
            "result":{"exit":1,"regression_failure_matched":true,"assertions":{"count":{"state":"fail"}}}});
        for (assertions, expected) in [
            (json!({"count":{"state":"pass"}}), true),
            (json!({"other":{"state":"pass"}}), false),
            (json!({"count":{"state":"fail"}}), false),
            (json!({}), false),
        ] {
            let green =
                json!({"exit":0,"regression_failure_matched":false,"assertions":assertions});
            task.data["validation"]["checks"]["unit"] = green.clone();
            task.data["validation"]["regression"] = json!({"test_first":true,"red":red,
                "green":{"head":"candidate","result":green}});
            task.data["review"] = approval(&rt, &task)?;
            assert_eq!(
                review_matches(&task, &rt.settings.policy),
                expected,
                "{green}"
            );
        }
        Ok(())
    }

    #[test]
    fn reviewer_decision_resumes_the_same_candidate_without_a_repair() -> Result<()> {
        use crate::workflow::decision;
        let (dir, initial) = fixture()?;
        let mock = dir.path().join("pi");
        crate::test_support::write_script(
            &mock,
            include_str!("../tests/fixtures/pi.sh").replace(
                "/*BRAINSTORM_FIXTURE*/",
                include_str!("../tests/fixtures/brainstorm.cjs"),
            ),
            0o755,
        )?;
        fs::write(
            initial.root.join(".loop.toml"),
            CONFIG.replace(r#""/usr/bin/false""#, &json!(mock).to_string()),
        )?;
        let rt = Runtime::for_test(&initial.root)?;
        let base = rt.base()?.unwrap();
        let tree = rt.worktree(&base)?;
        fs::write(tree.as_ref().join("answer.txt"), "Confirm answer type\n")?;
        let head = rt
            .checkpoint(tree.as_ref(), &base, &["answer.txt".into()], &id())?
            .unwrap();
        let task = ready_review(&rt, &head)?;
        rt.process_task(&task)?;
        let blocked = rt.store.get(&task.id)?;
        assert_eq!(blocked.phase, "waiting", "{}", blocked.data["action_error"]);
        assert_eq!(blocked.data["waiting"]["kind"], "decision");
        assert_eq!(blocked.data["waiting"]["resume"], "review");
        assert_eq!(blocked.data["validation"], task.data["validation"]);
        assert_eq!(blocked.data["total_repairs"], task.data["total_repairs"]);
        assert!(!review_matches(&blocked, &rt.settings.policy));
        let question = decision::pending(&rt, &blocked)?;
        let request = string(&question, "request_id")?;
        let answer = json!([{"header":question["questions"][0]["header"], "other":"采用整数约定"}]);
        let receipt = decision::answer(&rt, &blocked, request, &answer)?;
        assert_eq!(receipt["waiting"], false);
        let resumed = rt.store.get(&task.id)?;
        assert_eq!(resumed.phase, "review");
        assert_eq!(resumed.data["candidate"], head);
        assert_eq!(resumed.data["validation"], task.data["validation"]);
        rt.process_task(&resumed)?;
        let done = rt.store.get(&task.id)?;
        assert_eq!(done.phase, "done", "{}", done.data["action_error"]);
        assert_eq!(done.data["review"]["head"], head);
        assert_eq!(done.data["total_repairs"], task.data["total_repairs"]);
        Ok(())
    }

    #[test]
    fn approval_binds_both_receipts_and_passing_checks() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let task = ready_review(&rt, &"b".repeat(40))?;
        let run = rt.store.write(|db| db.start(&task))?;
        let mut task = TaskRun::new(&rt, &task, &run).finish_review(approval(&rt, &task)?)?;
        assert_eq!(task.phase, "done");
        assert!(review_matches(&task, &rt.settings.policy));
        assert!(!review_matches(&task, "different policy"));
        for receipt in ["validation", "review"] {
            for (key, value) in [
                ("head", json!("other")),
                ("base", json!("old")),
                ("revision", json!(2)),
                ("policy", json!("old")),
            ] {
                let mut old = task.clone();
                old.data[receipt][key] = value;
                assert!(
                    !review_matches(&old, &rt.settings.policy),
                    "{receipt}.{key}"
                );
            }
        }
        for checks in [
            json!({}),
            json!(null),
            json!({"unit": {"exit": 1}}),
            json!({"unit": {"exit": false}}),
            json!({"unit": {}}),
        ] {
            let mut invalid = task.clone();
            invalid.data["validation"]["checks"] = checks;
            assert!(!review_matches(&invalid, &rt.settings.policy));
        }
        task.data["review"]["verdict"] = json!("reject");
        assert!(!review_matches(&task, &rt.settings.policy));
        Ok(())
    }

    #[test]
    fn both_implementation_paths_show_the_frozen_review_input_to_the_author() -> Result<()> {
        for test_first in [false, true] {
            let (_dir, initial) = fixture()?;
            let root = &initial.root;
            let mock = root.join("pi");
            crate::test_support::write_script(
                &mock,
                include_str!("../tests/fixtures/pi.sh").replace("src/answer.txt", "answer.txt"),
                0o755,
            )?;
            fs::write(
                root.join(".loop.toml"),
                CONFIG.replace(r#""/usr/bin/false""#, &json!(mock).to_string()),
            )?;
            let rt = Runtime::for_test(root)?;
            let base = rt.base()?.unwrap();
            let path = root.join("repair.yaml");
            fs::write(
                &path,
                include_str!("../tests/fixtures/workflows/development.yaml"),
            )?;
            // The mock produces 42 only when it reads first-attempt in the checkout.
            let file = root.join("answer.txt");
            fs::write(&file, "first-attempt\n")?;
            let diff = String::from_utf8(git_bytes(root, &["diff", &base, "--", "answer.txt"])?)?;
            let selected = crate::workflow::repair::start(
                &rt,
                &path,
                "Repair the selected change.",
                &json!({"path":"answer.txt", "base":base, "task_id":null, "diff":diff}),
                false,
            )?;
            fs::write(&file, "subsequent local edit\n")?;
            let regression = test_first
                .then(|| json!({"test_first":true,"check":"unit","test_paths":["answer.txt"]}));
            let task = rt.store.write(|db| {
                db.patch_task(
                    &selected,
                    "implement",
                    "plan_frozen",
                    json!({"base":base,"checkpoint":base,"policy":rt.settings.policy,
                       "allowed":["answer.txt"], "regression":regression}),
                    json!({}),
                )
            })?;
            rt.process_task(&task)?;
            let next = rt.store.get(&task.id)?;
            assert_eq!(
                next.phase,
                if test_first { "implement" } else { "check" },
                "{}",
                next.data
            );
            assert_eq!(next.data["regression_tests_ready"] == true, test_first);
            let head = string(&next.data, "checkpoint")?;
            assert_eq!(
                git_text(root, &["show", &format!("{head}:answer.txt")])?,
                "42"
            );
            assert_eq!(
                rt.store
                    .task_events(&task, "review_input_applied", 2)?
                    .len(),
                1
            );
            assert_eq!(fs::read_to_string(file)?, "subsequent local edit\n");
        }
        Ok(())
    }

    #[test]
    fn test_first_preserves_red_tests_through_green() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.allowed_paths.push("regression.sh".to_owned());
        rt.settings.checks[0].argv = vec!["/bin/sh".into(), "regression.sh".into()];
        rt.settings.checks[0].regression_failure = "expected-42".into();
        let base = rt.base()?.unwrap();
        let task =
            rt.store.write(|db| {
                let task = db.add_description("Fix the answer")?;
                db.test_transition(&task, "implement", "planned", json!({
                "base":base,"checkpoint":base,"allowed":[],"policy":rt.settings.policy,
                "regression":{"test_first":true,"check":"unit","test_paths":["regression.sh"]}
            }),json!({}))
            })?;
        let red = {
            let tree = rt.task_worktree(&task, &base)?;
            fs::write(
                tree.as_ref().join("regression.sh"),
                "grep -q 42 answer.txt || { echo expected-42; exit 1; }\n",
            )?;
            rt.save_checkpoint(
                tree.as_ref(),
                &base,
                &task.implementation_paths()?,
                &id(),
                Some(&task),
            )?
            .unwrap()
        };
        let ready = rt.store.write(|db| {
            db.patch_task(
                &task,
                "implement",
                "tests",
                json!({
                    "checkpoint":red, "regression_tests_ready":true
                }),
                json!({}),
            )
        })?;
        rt.process_task(&ready)?;
        let reproduced = rt.store.get(&task.id)?;
        assert_eq!(
            reproduced.data["regression_red"]["head"], red,
            "{:?}",
            reproduced.data
        );
        let head = {
            let tree = rt.task_worktree(&reproduced, &red)?;
            let editable = reproduced.implementation_paths()?;
            fs::write(tree.as_ref().join("regression.sh"), "exit 0\n")?;
            assert!(
                rt.save_checkpoint(tree.as_ref(), &red, &editable, &id(), Some(&reproduced))
                    .is_err()
            );
            git_text(tree.as_ref(), &["restore", "--", "regression.sh"])?;
            fs::write(tree.as_ref().join("answer.txt"), "42\n")?;
            rt.save_checkpoint(tree.as_ref(), &red, &editable, &id(), Some(&reproduced))?
                .unwrap()
        };
        let candidate = rt.store.write(|db| {
            db.patch_task(
                &reproduced,
                "check",
                "candidate",
                json!({"candidate":head,"checkpoint":head}),
                json!({}),
            )
        })?;
        rt.process_task(&candidate)?;
        let passed = rt.store.get(&task.id)?;
        assert_eq!(passed.phase, "review", "{:?}", passed.data);
        assert!(regression::covers(&passed, &passed.data["validation"]));
        Ok(())
    }

    #[test]
    fn audit_superseded_check_stops_only_its_run() -> Result<()> {
        use std::time::{Duration, Instant};
        let (_dir, mut rt) = fixture()?;
        let marker = rt.root.join(".git/check-started");
        rt.settings.checks[0].argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            "touch \"$1\"; sleep 4".into(),
            "check".into(),
            marker.to_string_lossy().into_owned(),
        ];
        let task = check_candidate(&rt)?;
        std::thread::scope(|scope| -> Result<()> {
            let handle = scope.spawn(|| rt.process_task(&task));
            let start = Instant::now();
            while !marker.exists() {
                ensure!(
                    start.elapsed() < Duration::from_secs(5),
                    "check never started"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
            rt.store.write(|db| {
                db.revise(&task, &crate::settings::spec_from_text("new goal")?, None)
            })?;
            let stop = Instant::now();
            handle.join().unwrap()?;
            assert!(stop.elapsed() < Duration::from_secs(2));
            assert!(!rt.stopped());
            assert!(rt.store.get(&task.id)?.data["validation"].is_null());
            assert_eq!(
                rt.store
                    .read(|db| db.events(Some(&task.id), 10, None, Some("check_superseded")))?
                    .len(),
                1
            );
            assert_eq!(
                rt.run_check(&rt.root, &["/usr/bin/true".into()], "")?["exit"],
                0
            );
            Ok(())
        })
    }

    fn check_candidate(rt: &Runtime) -> Result<Task> {
        let base = rt.base()?.unwrap();
        let tree = rt.worktree(&base)?;
        fs::write(tree.as_ref().join("answer.txt"), "42\n")?;
        let head = rt
            .checkpoint(tree.as_ref(), &base, &["answer.txt".into()], &id())?
            .unwrap();
        rt.store.write(|db| {
            let task = db.add_description("Check candidate")?;
            db.test_transition(&task, "check", "candidate", json!({
                "base":base,"candidate":head,"checkpoint":head,"allowed":["answer.txt"],"policy":rt.settings.policy
            }),json!({}))
        })
    }

    #[test]
    fn audit_zero_exit_with_fewer_tests_requires_review() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.compare_baseline_checks = true;
        rt.settings.checks[0].argv = vec!["/bin/sh".into(), "-c".into(),
            "if grep -q 41 answer.txt; then echo 'ORBITA_ASSERTION groupA pass tested'; echo '2 passed in 1s'; else echo '1 passed, 1 skipped in 1s'; fi".into()];
        let task = check_candidate(&rt)?;
        rt.process_task(&task)?;
        let checked = rt.store.get(&task.id)?;
        assert_eq!(checked.phase, "review");
        let receipt = &checked.data["validation"]["checks"]["unit"];
        assert_eq!(receipt["test_counts"]["skipped"], 1);
        assert_eq!(
            receipt["coverage_risk"]["missing_assertions"],
            json!(["groupA"])
        );
        Ok(())
    }

    #[test]
    fn audit_formal_acceptance_cannot_be_omitted() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let mut task = ready_review(&rt, "candidate")?;
        task.data["acceptance_items"] = json!([{"id":1,"text":"return 42"}]);
        task.data["review"] = approval(&rt, &task)?;
        assert!(!review_matches(&task, &rt.settings.policy));
        Ok(())
    }

    #[test]
    fn new_target_retires_the_whole_plan_even_when_a_child_is_blocked() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let base = rt.base()?.unwrap();
        let parent = rt.store.write(|db| {
            let task = db.add_description("Prepare two changes")?;
            let specs = [
                crate::settings::spec_from_text("First change")?,
                crate::settings::spec_from_text("Second change")?,
            ];
            let group = db.split_task(
                &task,
                &specs,
                json!({"base":base, "policy":rt.settings.policy,"plan":"Both changes"}),
                json!({}),
                &db.start(&task)?,
            )?;
            let first = db.get(string(&group.data, "active_child")?)?;
            db.patch_task(
                &first,
                "blocked",
                "fixture",
                json!({"block":{"reason":"action_limit", "resume":"plan"}}),
                json!({}),
            )?;
            assert!(db.next()?.is_none());
            Ok(group)
        })?;
        git_text(
            &rt.root,
            &["commit", "--allow-empty", "-qm", "advance target"],
        )?;
        assert!(rt.tick()?);
        rt.store.read(|db| {
            assert_eq!(db.next()?.unwrap().id, parent.id);
            assert_eq!(db.get(&parent.id)?.phase, "plan");
            for id in strings(&parent.data["children"])? {
                assert_eq!(db.get(&id)?.phase, "cancelled");
            }
            Ok(())
        })
    }

    #[test]
    fn changed_base_or_policy_during_review_replans_with_checkpoint() -> Result<()> {
        for change in ["base", "policy"] {
            let (_dir, rt) = fixture()?;
            let task = ready_review(&rt, &"b".repeat(40))?;
            let run = rt.store.write(|db| db.start(&task))?;
            if change == "base" {
                git_text(&rt.root, &["commit", "--allow-empty", "-qm", "new base"])?;
            } else {
                fs::write(
                    rt.root.join(".loop.toml"),
                    format!("{CONFIG}\n[run]\ncheck_timeout = 25\n"),
                )?;
            }
            let updated = TaskRun::new(&rt, &task, &run).finish_review(approval(&rt, &task)?)?;
            assert_eq!(updated.phase, "plan");
            assert_eq!(updated.data["previous_checkpoint"], task.data["candidate"]);
            assert!(
                rt.store
                    .task_events(&task, "candidate_approved", 1)?
                    .is_empty()
            );
        }
        Ok(())
    }

    #[test]
    fn scout_requires_an_explicit_code_workflow_before_checks_and_model() -> Result<()> {
        let (_dir, initial) = fixture()?;
        let root = &initial.root;
        let marker = root.join("scan-started");
        let mock = root.join("pi");
        crate::test_support::write_script(
            &mock,
            include_str!("../tests/fixtures/pi.sh").replace("src/answer.txt", "answer.txt"),
            0o755,
        )?;
        let config = format!(
            r#"[pi]
binary = {mock:?}
model = 'fixture/offline'
[project]
allowed_paths = ['answer.txt']
auto_paths = ['answer.txt']
[checks.unit]
argv = ['/bin/sh', '-c', 'echo scan >> "$1"; echo wrong-answer; exit 1', 'check', {marker:?}]
scan_failure = 'wrong-answer'
"#
        );
        fs::write(root.join(".loop.toml"), &config)?;
        assert!(!Runtime::for_test(root)?.scan()?);
        assert!(!marker.exists());

        fs::write(
            root.join(".loop.toml"),
            format!("{config}[workflows]\nscout = 'project.yaml'\n"),
        )?;
        let path = root.join("project.yaml");
        fs::write(
            &path,
            include_str!("../tests/fixtures/workflows/brainstorming.yaml"),
        )?;
        let rt = Runtime::for_test(root)?;
        assert!(
            rt.scan()
                .unwrap_err()
                .to_string()
                .contains("does not match task mode")
        );
        assert!(!marker.exists());
        assert!(
            rt.store
                .read(|db| db.events(None, 1, None, Some("pi_session")))?
                .is_empty()
        );

        fs::write(
            &path,
            include_str!("../tests/fixtures/workflows/development.yaml")
                .replace("name: development", "name: project-scout"),
        )?;
        let expected = rt.preflight_workflow(&path, false)?;
        assert!(rt.scan()?);
        assert_eq!(fs::read_to_string(marker)?, "scan\nscan\n");
        let tasks = rt.store.read(|db| db.all(false))?;
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].source, "scout");
        assert_eq!(tasks[0].data["agent_workflow"], expected);
        assert_eq!(tasks[0].pending_decision().unwrap()["kind"], "scout");
        Ok(())
    }

    #[test]
    fn idle_scan_does_not_touch_host_slots() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.auto_paths.push("answer.txt".into());
        rt.settings.checks[0].scan_failure = "failed".into();
        rt.store.set_meta("scout_after", &json!(now() + 3600))?;
        assert!(!rt.tick()?);
        assert!(!rt.state_home.join("work-slots").exists());
        Ok(())
    }

    #[test]
    fn stopped_implementation_remains_recoverable_once() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let task = rt.store.write(|db| {
            let task = db.add_description("Return 42.")?;
            db.test_transition(
                &task,
                "implement",
                "plan_frozen",
                json!({"checkpoint":"prior"}),
                Value::Null,
            )
        })?;
        rt.stop.store(true, std::sync::atomic::Ordering::Release);
        rt.process_task(&task)?;
        rt.store.recover(|current, _| {
            assert_eq!(current.id, task.id);
            Ok(Some("saved".into()))
        })?;
        assert_eq!(rt.store.get(&task.id)?.data["checkpoint"], "saved");
        rt.store.recover(|_, _| panic!("duplicate recovery"))?;
        Ok(())
    }

    #[test]
    fn late_revision_cannot_write_a_checkpoint_or_an_approval() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let task = ready_review(&rt, &"c".repeat(40))?;
        let run = rt.store.write(|db| db.start(&task))?;
        let approved = approval(&rt, &task)?;
        let revised = rt.store.update(&task.id, |db| {
            db.revise(&task, &crate::settings::spec_from_text("Return 43.")?, None)
        })?;
        let action = TaskRun::new(&rt, &task, &run);
        let stale = action.checkpoint(|| panic!("a stale run attempted to save a ref"));
        assert!(stale.unwrap_err().is::<StaleTask>());
        assert!(
            action
                .finish_review(approved)
                .unwrap_err()
                .is::<StaleTask>()
        );
        assert_eq!(rt.store.get(&task.id)?, revised);
        Ok(())
    }

    #[test]
    fn review_blocks_when_a_single_diff_line_exceeds_the_budget() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        let base = rt.base()?.unwrap();
        let head = {
            let tree = rt.worktree(&base)?;
            fs::write(tree.as_ref().join("answer.txt"), "答案是 42。\n")?;
            rt.checkpoint(tree.as_ref(), &base, &["answer.txt".into()], &id())?
                .unwrap()
        };
        let raw = git_bytes(
            &rt.root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--unified=3",
                &base,
                &head,
                "--",
            ],
        )?;
        let diff = std::str::from_utf8(&raw)?;
        assert!(diff.ends_with('\n'));
        rt.settings.review_diff_limit =
            diff.lines().map(|line| line.chars().count()).max().unwrap() - 1;
        let task = ready_review(&rt, &head)?;
        assert!(rt.tick()?);
        let blocked = rt.store.get(&task.id)?;
        assert_eq!(blocked.phase, "blocked");
        assert_eq!(blocked.data["block"]["reason"], "review_too_large");
        assert!(
            string(&blocked.data["block"], "message")?
                .contains(&format!("{} characters", diff.chars().count()))
        );
        Ok(())
    }

    #[test]
    fn only_a_stable_named_assertion_or_regression_marker_identifies_a_failure() {
        let failure = |id: &str, observed: &str| json!({"exit":1,"assertions":{id:{"state":"fail","observed":observed}}});
        let initial = check_failure_signature(&failure("wrong_value", "6"));
        assert!(initial.is_some());
        assert_eq!(
            initial,
            check_failure_signature(&failure("wrong_value", "7"))
        );
        assert_ne!(
            initial,
            check_failure_signature(&failure("wrong_type", "7"))
        );
        assert_eq!(
            check_failure_signature(&json!({"exit":127,"regression_failure_matched":true})),
            None
        );
        assert_eq!(
            check_failure_signature(&json!({"exit":1,"output":"dependency did not start"})),
            None
        );
        assert!(
            check_failure_signature(&json!({"exit":1,"regression_failure_matched":true})).is_some()
        );
    }

    #[test]
    fn repair_budget_follows_the_failing_check_and_restores_known_good() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.retries = 1;
        let spec = crate::settings::spec_from_text("Fix the regression.")?;
        let mut task = rt.store.write(|db| {
            db.add_local(&spec, json!({
            "base": "base", "checkpoint": "broken", "candidate": "broken", "known_good": "working",
            "validation": {"old": true}, "review": {"old": true},
        }))
        })?;
        for (name, phase) in [
            ("unit", "implement"),
            ("integration", "implement"),
            ("integration", "blocked"),
        ] {
            task = rt.store.update(&task.id, |db| {
                repair(
                    db,
                    &task,
                    &rt.settings,
                    json!({"kind": "check", "check": name}),
                    "check_failed",
                    None,
                    json!({"extra": 7}),
                )
            })?;
            assert_eq!(task.phase, phase);
            assert!(task.data["validation"].is_null() && task.data["review"].is_null());
        }
        assert_eq!(task.data["checkpoint"], "working");
        assert_eq!(task.data["candidate"], "working");
        assert_eq!(task.data["block"]["reason"], "repair_limit");
        let events = rt.store.task_events(&task, "check_failed", 1)?;
        assert_eq!(events[0]["data"]["head"], "broken");
        assert_eq!(events[0]["data"]["extra"], 7);
        Ok(())
    }

    #[test]
    fn review_repairs_follow_failed_items_and_share_total_budget() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.retries = 2;
        let mut task = ready_review(&rt, "candidate")?;
        for (id, repeats, total) in [(1, 1, 1), (2, 1, 2), (2, 2, 3), (1, 1, 4), (2, 1, 5)] {
            task = rt.store.update(&task.id, |db| {
                repair(
                    db,
                    &task,
                    &rt.settings,
                    json!({"kind":"review","acceptance_delta":{"failed":[id]}}),
                    "review_rejected",
                    None,
                    json!({}),
                )
            })?;
            assert_eq!(task.data["repairs"], repeats);
            assert_eq!(task.data["total_repairs"], total);
            assert_eq!(task.phase, if total <= 4 { "implement" } else { "blocked" });
            assert!(task.data["repair_window"].is_null());
        }
        Ok(())
    }

    #[test]
    fn alternating_failures_exhaust_a_shared_repair_budget() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.retries = 2;
        let spec = crate::settings::spec_from_text("Fix the regression.")?;
        let mut task = rt.store.write(|db| {
            db.add_local(
                &spec,
                json!({
                    "base": "base", "checkpoint": "broken", "candidate": "broken",
                    "steps": 6, "repairs": 1, "repair_key": {"kind": "check", "check": "unit"},
                }),
            )
        })?;
        for (total, kind, check) in [
            (2, "check", Some("integration")),
            (3, "review", None),
            (4, "check", Some("unit")),
            (5, "ci", None),
        ] {
            task = rt.store.update(&task.id, |db| {
                repair(
                    db,
                    &task,
                    &rt.settings,
                    json!({"kind": kind, "check": check}),
                    "fixture_failure",
                    None,
                    json!({}),
                )
            })?;
            assert_eq!(task.data["repairs"], 1);
            assert_eq!(task.data["total_repairs"], total);
            assert_eq!(task.phase, if total < 5 { "implement" } else { "blocked" });
        }
        assert_eq!(task.data["block"]["reason"], "repair_limit");
        assert_eq!(task.data["checkpoint"], "base");
        assert!(task.data["candidate"].is_null());
        let resumed = rt.store.update(&task.id, |db| db.retry(&task))?;
        assert_eq!(resumed.data["steps"], 6);
        assert_eq!(resumed.data["total_repairs"], 0);
        assert_eq!(resumed.data["repairs"], 0);
        assert!(resumed.data["repair_key"].is_null());
        Ok(())
    }

    #[test]
    fn invalid_workflow_source_blocks_both_deliveries_before_hooks_or_models() -> Result<()> {
        let (_dir, rt) = fixture()?;
        for mode in [TaskMode::Development, TaskMode::Brainstorming] {
            let task = rt.store.write(|db| {
                let task = db.add_fixture(
                    &mode.spec_from_text("Verify the source.")?,
                    Value::Null,
                    mode,
                )?;
                db.execute(
                    "UPDATE tasks SET data=json_set(data,'$.workflow_source','damaged') WHERE id=?",
                    [&task.id],
                )?;
                db.get(&task.id)
            })?;
            rt.process_task(&task)?;
            let blocked = rt.store.get(&task.id)?;
            assert_eq!(blocked.phase, "blocked", "{blocked:?}");
            assert_eq!(blocked.data["block"]["reason"], "design_evidence_changed");
            assert_eq!(blocked.data["block"]["resume"], task.phase);
            for kind in [
                "workflow_hook",
                "pi_session",
                "action_failed",
                "workflow_ended",
            ] {
                assert!(rt.store.task_events(&task, kind, 1)?.is_empty(), "{kind}");
            }
        }
        Ok(())
    }

    #[test]
    fn failed_author_turn_preserves_committed_registrations() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let task = rt.store.write(|db| {
            db.add_fixture(
                &crate::brainstorming::spec_from_text("Check before delivery.")?,
                Value::Null,
                TaskMode::Brainstorming,
            )
        })?;
        let run = rt.store.write(|db| db.start(&task))?;
        let mut data = task.data.clone();
        data["brainstorm_plan"] = json!({"checklist":"Check it"});
        rt.store.write(|db| {
            db.execute(
                "UPDATE tasks SET data=?1 WHERE id=?2",
                params![data.to_string(), task.id],
            )?;
            Ok(())
        })?;
        let failed = TaskRun::new(&rt, &task, &run).failed(&anyhow::anyhow!("No final reply."))?;
        assert_eq!(failed.data["brainstorm_plan"], data["brainstorm_plan"]);
        Ok(())
    }

    #[test]
    fn archive_duplicate_review_validation_failure_stops_but_transport_can_retry() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.retries = 3;
        let mut task = rt.store.write(|db| {
            let task = db.add_fixture(
                &crate::brainstorming::spec_from_text("复核")?,
                Value::Null,
                TaskMode::Brainstorming,
            )?;
            let data = patch(
                &task.data,
                json!({"work_state":{"step":"verify","epoch":1,"stalled":0}}),
            );
            db.test_transition(&task, "brainstorm_plan", "candidate", data, json!({}))
        })?;
        for (i, invalid) in [false, false, true, true].into_iter().enumerate() {
            let run = rt.store.write(|db| db.start(&task))?;
            let error = anyhow::anyhow!("same error");
            let error = if invalid {
                error.context(crate::pi::InvalidReview)
            } else {
                error
            };
            task = TaskRun::new(&rt, &task, &run).failed(&error)?;
            assert_eq!(
                task.phase,
                if i == 3 { "blocked" } else { "brainstorm_plan" }
            );
        }
        assert_eq!(task.data["block"]["reason"], "repeated_review_error");
        Ok(())
    }

    #[test]
    fn retry_identity_uses_full_diagnostics_and_bounded_category_budgets() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.retries = 2;
        let mut task = ready_review(&rt, &"b".repeat(40))?;
        for (i, count) in [1, 1, 2, 2, 3].into_iter().enumerate() {
            let run = rt.store.write(|db| db.start(&task))?;
            let err = if i == 0 || i == 3 {
                std::io::Error::from(std::io::ErrorKind::ConnectionReset).into()
            } else {
                anyhow::anyhow!("field {i}").context(crate::pi::InvalidSubmission)
            };
            task = TaskRun::new(&rt, &task, &run).failed(&err)?;
            assert_eq!(task.data["action_error"]["count"], count);
            assert_eq!(task.phase == "blocked", i == 4);
        }
        assert_eq!(
            failure_identity("review", "a\nb"),
            failure_identity("review", "b\na")
        );
        let suffix = "x".repeat(2500);
        assert_ne!(
            failure_identity("review", &format!("a{suffix}")),
            failure_identity("review", &format!("b{suffix}"))
        );
        Ok(())
    }

    #[test]
    fn action_failure_backs_off_then_blocks_until_operator_retry() -> Result<()> {
        let (_dir, mut rt) = fixture()?;
        rt.settings.retries = 1;
        let task = ready_review(&rt, &"b".repeat(40))?;
        rt.store.update(&task.id, |db| {
            let mut data = task.data.clone();
            data["validation"]["checks"] = json!({});
            db.test_transition(&task, "review", "invalid_receipt", data, json!({}))
        })?;
        let before = now();
        assert!(rt.tick()?);
        let failed = rt.store.get(&task.id)?;
        assert_eq!(failed.phase, "review");
        assert_eq!(failed.data["action_error"]["count"], 1);
        assert!(failed.ready_at >= before + 15);
        assert!(!rt.tick()?);
        rt.store.write(|db| {
            db.execute("UPDATE tasks SET ready_at=0 WHERE id=?", [&task.id])?;
            Ok(())
        })?;
        assert!(rt.tick()?);
        let blocked = rt.store.get(&task.id)?;
        assert_eq!(
            blocked.data["block"],
            json!({"reason": "action_limit", "resume": "review"})
        );
        let resumed = rt.store.update(&task.id, |db| db.retry(&blocked))?;
        assert_eq!(resumed.phase, "review");
        assert!(resumed.data["action_error"].is_null());
        Ok(())
    }

    #[test]
    fn scout_proposals_deduplicate_across_bases_and_require_consent_to_plan() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let check = Check {
            name: "unit".into(),
            argv: vec!["test".into()],
            scan_failure: "stable regression".into(),
            regression_failure: String::new(),
        };
        let spec = crate::settings::spec_from_text("Fix the reproduced defect.")?;
        let (proposal, _) = rt.store.write(|db| {
            db.add(
                &spec,
                "scout",
                None,
                None,
                Some("base-1"),
                json!({"agent_workflow":crate::workflow::builtin(TaskMode::Development)?, "red": {"check": check.name, "marker": check.scan_failure}}),
            )
        })?;
        let queued = rt.store.update(&proposal.id, |db| {
            db.test_transition(
                &proposal,
                "plan",
                "resume_without_approval",
                patch(&proposal.data, json!({"block": null})),
                json!({}),
            )
        })?;
        assert!(rt.tick()?);
        let pending = rt.store.get(&queued.id)?;
        assert_eq!(pending.pending_decision().unwrap()["kind"], "scout");
        assert!(
            rt.store
                .read(|db| db.seen_scout_failure("base-2", &check))?
        );
        rt.store.update(&pending.id, |db| {
            db.test_transition(
                &pending,
                "cancelled",
                "fixture",
                pending.data.clone(),
                json!({}),
            )
        })?;
        assert!(
            !rt.store
                .read(|db| db.seen_scout_failure("base-2", &check))?
        );
        assert!(
            rt.store
                .read(|db| db.seen_scout_failure("base-1", &check))?
        );
        Ok(())
    }

    #[test]
    fn non_english_task_names_branch_deterministically_without_starting_pi() -> Result<()> {
        let (_dir, rt) = fixture()?;
        let base = rt.base()?.unwrap();
        let task = rt.store.write(|db| {
            let created = db.add_description("修复空列表计数结果")?;
            assert!(created.branch.is_empty());
            db.test_transition(
                &created,
                "implement",
                "plan_frozen",
                json!({"base": base, "checkpoint": base, "policy": rt.settings.policy, "allowed": ["answer.txt"]}),
                json!({}),
            )
        })?;
        // CONFIG uses pi binary = /usr/bin/false, proving zero LLM invocations occur.
        rt.process_task(&task)?;
        let named = rt.store.get(&task.id)?;
        assert!(
            named.branch.starts_with("work-") && named.branch.ends_with("/main"),
            "{named:?}"
        );
        Ok(())
    }
}
