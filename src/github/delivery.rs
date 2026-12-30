#[cfg(test)]
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::params;
use serde_json::{Value, json};

use super::receipts::{ci_publisher_matches, successful};
use super::{AppScope, Github, conflict, epoch, marker_for, positive_id as positive, short_issue};
use crate::engine::{repair, restart_plan, review_matches};
use crate::settings::{commit_sha, valid_sha};
use crate::store::{Db, Task, is_database_error};
#[cfg(test)]
use crate::workspace::git_text;
use crate::workspace::{is_ancestor, merge_matches};
use crate::{now, patch, string};

mod review;

fn push_intent_head<'a>(task: &Task, key: &'a str) -> Result<&'a str> {
    let parts = key
        .strip_prefix(&task.id)
        .and_then(|suffix| suffix.strip_prefix(":push:"))
        .and_then(|suffix| suffix.split_once(':'));
    if let Some((attempt, head)) = parts
        && attempt
            .parse::<i64>()
            .is_ok_and(|n| n > 0 && n.to_string() == attempt)
        && valid_sha(head)
    {
        return Ok(head);
    }
    conflict("Invalid recorded push intent.")
}

fn published_head(task: &Task) -> Result<Option<&str>> {
    match &task.data["published"] {
        Value::Null => Ok(None),
        Value::String(sha) if valid_sha(sha) => Ok(Some(sha)),
        _ => conflict("Invalid commit in the recorded publication lease."),
    }
}

fn branch_receipt(
    observed: Option<&str>,
    expected: Option<&str>,
    head: &str,
    state: Option<&str>,
) -> Result<Value> {
    if observed == Some(head) && (state.is_some() || expected == Some(head)) {
        return Ok(json!({"head": head}));
    }
    if observed != expected {
        return conflict("The remote task branch changed outside Loop.");
    }
    if state == Some("confirmed") {
        return conflict("A previously published task branch moved or was deleted.");
    }
    Ok(Value::Null)
}

fn strict_gate(rules: &Value, base: &str) -> bool {
    rules["base"] == base
        && rules["protected"] == true
        && rules["strict_gate"] == true
        && rules["active_rulesets"].as_i64() == Some(0)
}

struct Delivery<'a> {
    gh: &'a Github<'a>,
    binding: &'a Value,
    branch: String,
}

impl<'a> Delivery<'a> {
    fn new(gh: &'a Github<'a>, task: &Task, binding: &'a Value) -> Self {
        Self {
            gh,
            binding,
            branch: task.branch.clone(),
        }
    }

    fn update<T>(&self, task: &Task, write: impl FnOnce(&Db<'_>) -> Result<T>) -> Result<T> {
        self.gh.rt.store.update(&task.id, write)
    }

    fn transition(
        &self,
        task: &Task,
        phase: &str,
        kind: &str,
        fields: Value,
        event: Value,
    ) -> Result<Task> {
        self.update(task, |db| db.patch_task(task, phase, kind, fields, event))
    }

    // Re-read the task and its append-only evidence together. A late finding can
    // arrive without changing the task generation. Only a recorded approval authorizes delivery.
    fn validate_delivery(db: &Db<'_>, task: &Task, policy: &str) -> Result<()> {
        let current = db.get(&task.id)?;
        ensure!(
            current.generation == task.generation,
            crate::store::StaleTask(task.id.clone())
        );
        if &current != task || crate::workspace::current_root_rejection(&current) {
            return conflict(
                "The stored development approval no longer matches this delivery. Recheck the candidate before publication.",
            );
        }
        if let Err(error) = db
            .require_runnable(&current)
            .and_then(|_| crate::engine::review::require_approval(db, &current, policy))
        {
            if is_database_error(&error) {
                return Err(error);
            }
            return conflict(format!(
                "Development review evidence changed. Recheck before publication. {error}"
            ));
        }
        Ok(())
    }

    fn check_delivery_review(&self, task: &Task, policy: &str) -> Result<()> {
        self.gh
            .rt
            .store
            .read(|db| Self::validate_delivery(db, task, policy))
    }

    fn guard_delivery(&self, task: &Task) -> Result<()> {
        self.check_delivery_review(task, &self.gh.rt.settings.policy)
    }

    fn checked_pull(&self, pull: Value, task: &Task) -> Result<Value> {
        let binding = self.binding;
        let writer = if task.data["pr"] == pull["number"] {
            positive(&task.data["pr_author"])
        } else {
            self.gh.writer(AppScope::Pulls, binding)
        };
        if positive(&pull["number"]).is_none()
            || (!task.data["pr"].is_null() && task.data["pr"] != pull["number"])
            || positive(&binding["repository_id"]).is_none()
            || positive(&binding["actor"]).is_none()
            || pull["base"]["ref"] != self.gh.cfg.branch
            || pull["base"]["repo"]["id"] != binding["repository_id"]
            || pull["head"]["ref"] != self.branch
            || pull["head"]["repo"]["id"] != binding["repository_id"]
            || commit_sha(&pull["head"]["sha"]).is_none()
            || positive(&pull["user"]["id"]) != writer
            || writer.is_none()
            || !pull["body"]
                .as_str()
                .is_some_and(|body| body.contains(&marker_for(binding, task)))
        {
            return conflict(
                "The PR no longer matches the authorized repository, branch, or task.",
            );
        }
        Ok(pull)
    }

    fn pull(&self, task: &Task, number: &Value) -> Result<Value> {
        let Some(number) = positive(number) else {
            return conflict("Invalid PR number for the task.");
        };
        let pull = self
            .gh
            .api("GET", &format!("/pulls/{number}"), None, false, true)?;
        if positive(&pull["number"]) != Some(number) {
            return conflict("The linked PR is unavailable or changed identity.");
        }
        self.checked_pull(pull, task)
    }

    fn find_pull(&self, task: &Task) -> Result<Value> {
        let (owner, _) = self
            .gh
            .cfg
            .repository
            .split_once('/')
            .context("Invalid GitHub repository.")?;
        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("state", "all"),
                ("head", &format!("{owner}:{}", self.branch)),
                ("base", self.gh.cfg.branch.as_str()),
                ("per_page", "100"),
            ])
            .finish();
        let mut pulls = self.gh.list(&format!("/pulls?{query}"), "PR")?;
        if pulls.len() > 1 {
            return conflict("More than one PR uses the task branch.");
        }
        let Some(pull) = pulls.pop() else {
            return Ok(Value::Null);
        };
        let pull = self.checked_pull(pull, task)?;
        Ok(json!({"number": pull["number"], "author": pull["user"]["id"]}))
    }

    fn link_pull(&self, task: &Task, saved: &Value) -> Result<Task> {
        let Some(number) = positive(&saved["number"]) else {
            return conflict("Invalid PR creation receipt for the task.");
        };
        let Some(author) = positive(&saved["author"]) else {
            return conflict("Invalid author in the PR creation receipt.");
        };
        if !task.data["pr"].is_null() {
            if task.data["pr"] != number || task.data["pr_author"] != author {
                return conflict("The PR creation receipt differs from the linked PR.");
            }
            return Ok(task.clone());
        }
        if Some(author) != self.gh.writer(AppScope::Pulls, self.binding) {
            return conflict("PR creation receipt has an unexpected author.");
        }
        self.transition(
            task,
            &task.phase,
            "pull_linked",
            json!({"pr": number, "pr_author":author}),
            json!({"issue": task.issue, "pr": number, "writer_id":author}),
        )
    }

    fn published_branch(&self, task: &Task, head: &str, confirm: Option<&str>) -> Result<Task> {
        let previous = &task.data["published"];
        let mut fields = json!({"published": head});
        if previous != head {
            fields["previous_published"] = previous.clone();
        }
        self.update(task, |db| {
            if let Some(key) = confirm { db.effect_confirmed(key, task, &json!({"head": head}))?; }
            let updated = db.patch_task(task, &task.phase, "branch_published", fields,
                json!({"branch": self.branch, "head": head, "previous": previous}))?;
            let cleared = db.column::<String>("DELETE FROM effects WHERE task_id=?1 AND state='sent' AND key GLOB ?2 RETURNING key",
                params![task.id, format!("{}:push:*", task.id)])?;
            for key in cleared {
                db.event("github_intent_cleared", json!({"key": key, "published": head}), Some(&updated), None)?;
            }
            Ok(updated)
        })
    }

    fn reconcile_push(&self, task: &Task, merged_head: Option<&str>) -> Result<Task> {
        // A revision can clear candidate before the next poll. Only intents newer than the last
        // publication can prove a new lease, even if somebody restores an older published head.
        let pushes: Vec<(String, String, Option<Value>)> = self.gh.rt.store.read(|db| {
            db.rows("SELECT e.key,e.state,e.receipt FROM events v JOIN effects e
                ON e.key=json_extract(v.data,'$.key') AND e.task_id=v.task_id
                WHERE v.task_id=?1 AND v.kind IN ('github_intent','github_confirmed') AND e.key GLOB ?2
                    AND v.id>coalesce((SELECT max(id) FROM events WHERE task_id=?1 AND kind IN ('branch_published','pull_published')),0)
                GROUP BY e.key ORDER BY max(v.id) DESC",
                params![task.id, format!("{}:push:*", task.id)],
                |row| row.try_into())
        })?;
        if pushes.is_empty() {
            return Ok(task.clone());
        }
        let observed = match merged_head {
            Some(head) => Some(head.to_owned()),
            None => self.gh.rt.remote_head(&self.branch)?,
        };
        let observed = observed.as_deref();
        let mut matched = None;
        for (key, state, receipt) in &pushes {
            let head = push_intent_head(task, key)?;
            match state.as_str() {
                "confirmed"
                    if receipt.as_ref() == Some(&json!({"head":head}))
                        && observed == Some(head) => {}
                "sent" if receipt.is_none() => {}
                _ => return conflict("The recorded push does not match the remote branch."),
            }
            if observed == Some(head) && matched.is_none() {
                matched = Some((head, (state == "sent").then_some(key.as_str())));
            }
        }
        if let Some((head, confirm)) = matched {
            return self.published_branch(task, head, confirm);
        }
        if observed != published_head(task)? {
            return conflict("The remote task branch changed outside Loop.");
        }
        Ok(task.clone())
    }

    fn publish(&self, task: &Task) -> Result<()> {
        let (gh, branch) = (self.gh, &self.branch);
        let Some(head) = commit_sha(&task.data["candidate"]) else {
            return conflict("Invalid publication candidate.");
        };
        self.guard_delivery(task)?;
        let expected = published_head(task)?;
        let Some(attempt) = positive(&task.data["publish_attempt"]) else {
            return conflict("Invalid publication attempt.");
        };
        let checkout = gh.rt.task_worktree(task, head)?;
        crate::workspace::verify_frozen(checkout.as_ref(), head)?;
        let key = format!("{}:push:{attempt}:{head}", task.id);
        let (state, receipt) = gh.rt.store.effect(&key)?;
        let find = || {
            branch_receipt(
                gh.rt.remote_head(branch)?.as_deref(),
                expected,
                head,
                state.as_deref(),
            )
        };
        if state.as_deref() == Some("confirmed") {
            if receipt != json!({"head": head}) {
                return conflict("Invalid receipt for the previously published task branch.");
            }
            find()?;
        }
        if gh.cfg.require_app_writes {
            gh.write_token(AppScope::Contents)?;
            gh.write_token(AppScope::Pulls)?;
        }
        let pushed = gh.effect(&key, task, true, find, || {
            let token = gh.write_token(AppScope::Contents)?;
            self.guard_delivery(task)?;
            if let Some(token) = token {
                gh.rt
                    .push_as_app(&gh.cfg.repository, branch, head, expected, &token)?;
            } else {
                gh.rt.push(branch, head, expected)?;
            }
            Ok(if gh.rt.remote_head(branch)?.as_deref() == Some(head) {
                json!({"head": head})
            } else {
                Value::Null
            })
        })?;
        if pushed.is_null() {
            return Ok(());
        }
        let task = if expected == Some(head) {
            task.clone()
        } else {
            self.published_branch(task, head, None)?
        };
        let saved = gh.effect(&format!("{}:pull", task.id), &task, false, || self.find_pull(&task), || {
            let marker = marker_for(self.binding, &task);
            let body = task.issue.map_or_else(|| marker.clone(), |issue| format!("日志 Issue #{issue}\n\n{marker}"));
            let payload = json!({"head": branch, "base": gh.cfg.branch, "title": short_issue(string(&task.spec, "title")?), "body":body});
            self.guard_delivery(&task)?;
            let created = gh.write("POST", "/pulls", &payload)?;
            let created = self.checked_pull(created, &task)?;
            Ok(json!({"number":created["number"], "author":created["user"]["id"]}))
        })?;
        if saved.is_null() {
            return Ok(());
        }
        let task = self.link_pull(&task, &saved)?;
        let pull = self.pull(&task, &saved["number"])?;
        if pull["merged"] == true {
            return self.merged(&task, &pull, &self.gh.fetch_target()?);
        }
        if pull["state"] != "open" {
            return conflict("The PR is no longer open.");
        }
        if pull["head"]["sha"] != head {
            let lagging = task.data["previous_published"] == pull["head"]["sha"]
                || gh.rt.store.read(|db| {
                    Ok(db
                        .events(Some(&task.id), 50, None, Some("branch_published"))?
                        .iter()
                        .any(|event| event["data"]["head"] == pull["head"]["sha"]))
                })?;
            if lagging {
                bail!("The PR head has not caught up with the published branch.");
            }
            return conflict("The PR head changed outside Loop.");
        }
        self.guard_delivery(&task)?;
        self.transition(&task, "ci", "pull_published", json!({"pr": pull["number"], "published": head, "previous_published": null, "waiting_since": now(), "ci_wait":null}),
            json!({"issue": task.issue, "pr": pull["number"], "head": head}))?;
        Ok(())
    }

    fn candidate_ci(&self, task: &Task, pull: &Value) -> Result<Option<Value>> {
        let gh = self.gh;
        let head = string(&task.data, "candidate")?;
        let repo_id =
            positive(&self.binding["repository_id"]).context("Invalid bound repository ID.")?;
        let ci = gh.ci(pull, head, repo_id)?;
        if ci.is_null() {
            return Ok(None);
        }
        if ci["head_sha"] != head || !ci_publisher_matches(gh.cfg, &ci) {
            return conflict("The CI result is for a different candidate or publisher.");
        }
        if task.revision > 1 {
            let Some(stamp) = ci["started_at"].as_str() else {
                return Ok(None);
            };
            let started = epoch(stamp)?;
            if !gh
                .rt
                .store
                .read(|db| db.ci_in_revision(task, &ci, gh.cfg, started))?
            {
                return Ok(None);
            }
        }
        if !successful(&ci) {
            self.update(task, |db| db.supersede_ci(task, gh.cfg, &ci))?;
        }
        Ok(Some(ci))
    }

    fn merged(&self, task: &Task, pull: &Value, base: &str) -> Result<()> {
        let (rt, cfg) = (self.gh.rt, self.gh.cfg);
        let head = string(&pull["head"], "sha")?;
        let Some(sha) = commit_sha(&pull["merge_commit_sha"]) else {
            return conflict("GitHub returned an invalid merge commit.");
        };
        let observation = json!({"pr": pull["number"], "head": head, "merge": sha});
        let updated;
        let task = if task.data["observed_merge"] == observation {
            task
        } else {
            updated = self.transition(
                task,
                &task.phase,
                "pull_merge_observed",
                json!({"observed_merge": observation}),
                observation.clone(),
            )?;
            &updated
        };
        let unverified = |reason| self.gh.block(task, "merge_unverified", reason);
        let block = &task.data["block"];
        let phase = if task.phase == "blocked" {
            block["resume"].as_str()
        } else {
            Some(task.phase.as_str())
        };
        if !matches!(phase, Some("publish" | "ci"))
            || task.data["published"] != head
            || task.data["candidate"] != head
        {
            return unverified("The merged PR does not match the current published candidate.");
        }
        let store = &rt.store;
        let key = format!("{}:merge:{head}", task.id);
        let (state, receipt) = store.effect(&key)?;
        // Only a successful PUT ties the frozen policy and CI event to this particular merge.
        // Observing a manual merge still requires independent verification.
        let pinned = if state.as_deref() == Some("confirmed")
            && receipt["number"] == pull["number"]
            && receipt["merge"] == sha
            && receipt["revision"].as_i64() == Some(task.revision)
            && receipt["policy"].is_string()
            && receipt["policy"] == task.data["policy"]
        {
            positive(&receipt["ci_event"])
        } else {
            None
        };
        let mut ci_event = store.read(|db| db.passing_ci(task, cfg, pinned, None))?;
        let self_merge = pinned.is_some() && ci_event.is_some();
        let policy = if self_merge {
            string(&receipt, "policy")?
        } else {
            &rt.settings.policy
        };
        if let Err(error) = self.check_delivery_review(task, policy) {
            if error.is::<super::Conflict>() {
                return unverified(
                    "The PR was merged, but the development review has changed. Retain the workspace for verification.",
                );
            }
            return Err(error);
        }
        if !review::approved(task, policy) {
            return unverified("合并提交缺少本次 PR 审查通过的回执。");
        }
        if !is_ancestor(&rt.root, sha, base)? {
            return unverified("The merge commit has not been observed on the target branch.");
        }
        if !merge_matches(&rt.root, string(&task.data, "base")?, head, sha)? {
            return unverified("The merge does not match the reviewed tree and base.");
        }
        if !self_merge && let Some(ci) = self.candidate_ci(task, pull)? {
            ci_event = if successful(&ci) {
                Some(self.update(task, |db| db.record_ci(task, cfg, &ci, None))?)
            } else {
                None
            };
        }
        let Some(ci_event) = ci_event else {
            return unverified("Waiting for a passing receipt from the required CI.");
        };
        if state.as_deref() == Some("sent") {
            self.update(task, |db| {
                db.effect_confirmed(&key, task, &json!({"number": pull["number"], "merge": sha}))
            })?;
        }
        let done = self.update(task, |db| {
            Self::validate_delivery(db, task, policy)?;
            db.patch_task(
                task,
                "done",
                "merged",
                json!({"merge_commit": sha, "block": null, "verified_merge": {
                    "target_branch":cfg.branch,"target_tip":base,"head":head,
                    "base":task.data["base"],"merge":sha
                }}),
                patch(
                    &observation,
                    json!({"issue": task.issue, "ci_event": ci_event}),
                ),
            )
        })?;
        let proof = crate::workspace::MergeProof {
            target_branch: cfg.branch.clone(),
            target_tip: base.to_owned(),
            base: string(&done.data, "base").unwrap_or("").to_owned(),
            head: head.to_owned(),
            merge: sha.to_owned(),
        };
        // Removal failure keeps the checkout. It does not undo the merge receipt.
        let _ = self.gh.rt.bind_merge_proof(&done, &proof);
        Ok(())
    }

    fn assess_ci(&self, task: &Task, pull: &Value, base: &str) -> Result<()> {
        self.guard_delivery(task)?;
        let gh = self.gh;
        let head = string(&task.data, "candidate")?;
        if pull["state"] != "open" || pull["head"]["sha"] != head || task.data["published"] != head
        {
            return conflict("The checked PR no longer has the published candidate.");
        }
        let latest = self.candidate_ci(task, pull)?;
        if !task.data["ci_wait"].is_null()
            && latest
                .as_ref()
                .is_none_or(|ci| ci["status"] != "completed" || successful(ci))
        {
            self.transition(
                task,
                "ci",
                "ci_rechecking",
                json!({"ci_wait":null}),
                json!({"receipt":latest}),
            )?;
            return Ok(());
        }
        let Some(ci) = latest.filter(|ci| ci["status"] == "completed") else {
            return Ok(());
        };
        let current = gh.base_sha()?;
        let fresh = self.pull(task, &pull["number"])?;
        if fresh["merged"] == true {
            return self.merged(task, &fresh, &gh.rt.fetch_base(&current)?);
        }
        if current != base {
            let fetched = gh.rt.fetch_base(&current)?;
            self.update(task, |db| {
                db.set_meta("base", &json!(fetched))?;
                restart_plan(db, task, "Target branch advanced before merge.", None)
            })?;
            return Ok(());
        }
        if fresh["head"]["sha"] != head || fresh["state"] != "open" {
            return conflict("The PR no longer has the published candidate.");
        }
        if !successful(&ci) {
            if ci["conclusion"] != "failure" {
                let reason = match ci["conclusion"].as_str() {
                    Some(
                        "required_job_missing_or_failed" | "action_required" | "startup_failure",
                    ) => "configuration",
                    Some("timed_out" | "error" | "workflow_failed_elsewhere") => "environment",
                    _ => "retry",
                };
                let wait = json!({"reason":reason,"id":ci["id"],"attempt":ci["run_attempt"],"conclusion":ci["conclusion"]});
                if task.data["ci_wait"] != wait {
                    self.transition(task, "ci", "ci_waiting", json!({"ci_wait":wait}), wait)?;
                }
                return Ok(());
            }
            if self.candidate_ci(task, &fresh)?.as_ref() != Some(&ci) {
                return Ok(());
            }
            let failure = json!({"kind": "ci", "receipt": ci, "output": gh.failed_logs(&ci)});
            self.update(task, |db| {
                repair(
                    db,
                    task,
                    &gh.rt.settings,
                    failure,
                    "ci_failed",
                    None,
                    json!({}),
                )
            })?;
            return Ok(());
        }
        let Some(ci) = self.candidate_ci(task, &fresh)?.filter(successful) else {
            return Ok(());
        };
        if self.reopened_problems(task)? {
            return Ok(());
        }
        let rules = gh.merge_rules(base)?;
        let ci_event = self.update(task, |db| {
            Self::validate_delivery(db, task, &gh.rt.settings.policy)?;
            db.record_ci(task, gh.cfg, &ci, Some(&rules))
        })?;
        if !strict_gate(&rules, base) {
            return self.await_manual_merge(task, ci_event);
        }
        if fresh["mergeable"] != true || fresh["mergeable_state"] != "clean" {
            return Ok(());
        }
        gh.write_token(AppScope::Contents)?;
        let key = format!("{}:merge:{head}", task.id);
        let saved = gh.effect(&key, task, true, || {
            let observed = self.pull(task, &pull["number"])?;
            if observed["head"]["sha"] != head { return conflict("The PR head changed outside Loop."); }
            if observed["merged"] == true { return Ok(json!({"number": observed["number"], "merge": observed["merge_commit_sha"]})); }
            if observed["state"] != "open" { return conflict("The PR is no longer open."); }
            Ok(Value::Null)
        }, || {
            self.guard_delivery(task)?;
            let result = gh.write("PUT", &format!("/pulls/{}/merge", pull["number"]), &json!({"merge_method": "squash", "sha": head}))?;
            if result["merged"] != true { return Ok(Value::Null); }
            let sha = commit_sha(&result["sha"]).context("GitHub returned an invalid merge commit.")?;
            Ok(json!({"number": pull["number"], "merge": sha, "revision": task.revision, "policy": task.data["policy"], "ci_event": ci_event}))
        })?;
        if !saved.is_null() {
            let observed = self.pull(task, &pull["number"])?;
            if observed["merged"] == true {
                let base = self.gh.fetch_target()?;
                gh.rt.store.set_meta("base", &json!(base))?;
                self.merged(task, &observed, &base)?;
            }
        }
        Ok(())
    }

    fn await_manual_merge(&self, task: &Task, ci_event: i64) -> Result<()> {
        self.guard_delivery(task)?;
        let checked_at = now();
        let manual = task.phase == "blocked";
        let prior = &task.data["block"];
        if manual
            && prior["ci_event"] == ci_event
            && prior["checked_at"]
                .as_i64()
                .is_some_and(|at| checked_at - at < 300)
        {
            return Ok(());
        }
        let block = json!({"reason":"manual_merge_required","resume":"ci",
            "message":"The target lacks a verified server-enforced up-to-date gate. Merge the PR manually.",
            "ci_event":ci_event,"checked_at":checked_at});
        self.transition(
            task,
            "blocked",
            if manual {
                "manual_merge_rechecked"
            } else {
                "manual_merge_required"
            },
            json!({"block":block,"ci_wait":null}),
            block,
        )?;
        Ok(())
    }

    fn sync(&self, task: &Task, base: &str) -> Result<()> {
        let rt = self.gh.rt;
        if task.terminal()
            || (self.branch.is_empty() && matches!(task.phase.as_str(), "publish" | "ci"))
        {
            return Ok(());
        }
        let checked;
        let task = if matches!(task.phase.as_str(), "publish" | "ci") {
            checked = self.update(task, |db| {
                db.check_delivery_deadline(task, rt.settings.stall_timeout)
            })?;
            if checked.phase == "blocked" {
                return Ok(());
            }
            &checked
        } else {
            task
        };
        let mut task = task.clone();
        if task.data["pr"].is_null() {
            let key = format!("{}:pull", task.id);
            let saved = self
                .gh
                .reconcile_creation(&key, &task, || self.find_pull(&task))?;
            if !saved.is_null() {
                task = self.link_pull(&task, &saved)?;
            }
        }
        let pull = task
            .data
            .get("pr")
            .filter(|n| !n.is_null())
            .map(|n| self.pull(&task, n))
            .transpose()?;
        let merged = pull.as_ref().filter(|pull| pull["merged"] == true);
        task = self.reconcile_push(&task, merged.and_then(|pull| pull["head"]["sha"].as_str()))?;
        if let Some(pull) = merged {
            return self.merged(&task, pull, base);
        }
        let manual =
            task.phase == "blocked" && task.data["block"]["reason"] == "manual_merge_required";
        if !matches!(task.phase.as_str(), "publish" | "ci") && !manual {
            return Ok(());
        }
        if manual
            && !pull
                .as_ref()
                .is_some_and(|p| p["state"] == "open" && p["head"]["sha"] == task.data["published"])
        {
            return conflict("The PR awaiting manual merge no longer has the published candidate.");
        }
        if task.data["base"] != base || !review_matches(&task, &rt.settings.policy) {
            self.update(&task, |db| {
                restart_plan(
                    db,
                    &task,
                    "GitHub base or local validation policy changed.",
                    None,
                )
            })?;
            return Ok(());
        }
        self.guard_delivery(&task)?;
        if (manual || task.phase == "ci") && !review::approved(&task, &rt.settings.policy) {
            let pull = pull.as_ref().context("缺少待审查的合并请求")?;
            return self.review_pull(&task, pull);
        }
        if manual {
            if self.reopened_problems(&task)? {
                return Ok(());
            }
            let pull = pull.as_ref().context("Missing PR awaiting manual merge.")?;
            let latest = self.candidate_ci(&task, pull)?;
            if let Some(ci) = latest.as_ref().filter(|ci| successful(ci)) {
                let event = self.update(&task, |db| {
                    Self::validate_delivery(db, &task, &rt.settings.policy)?;
                    db.record_ci(&task, self.gh.cfg, ci, None)
                })?;
                return self.await_manual_merge(&task, event);
            }
            // Withdraw the previous pass even when the run has disappeared.
            self.update(&task, |db| {
                db.supersede_ci(&task, self.gh.cfg, latest.as_ref().unwrap_or(&Value::Null))?;
                db.patch_task(
                    &task,
                    "ci",
                    "manual_merge_withdrawn",
                    json!({"block":null,"waiting_since":now(),"ci_wait":null}),
                    json!({"receipt":latest}),
                )?;
                Ok(())
            })?;
            return Ok(());
        }
        if task.phase == "publish" {
            self.publish(&task)
        } else if let Some(pull) = pull {
            self.assess_ci(&task, &pull, base)
        } else {
            conflict("The task has no linked PR for CI.")
        }
    }
}

impl Github<'_> {
    pub(super) fn sync_task(&self, task: &Task, binding: &Value, base: &str) -> Result<()> {
        Delivery::new(self, task, binding).sync(task, base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Runtime;
    use crate::github::Conflict;
    use crate::settings::{GitHubSettings, digest, spec_from_text};
    use std::fs;

    use tempfile::{TempDir, tempdir};

    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn fixture() -> Result<(TempDir, Runtime, Task)> {
        let dir = tempdir()?;
        let root = dir.path();
        crate::test_support::init_repo(root)?;
        fs::write(
            root.join(".loop.toml"),
            r#"
[project]
allowed_paths = ["answer"]
[checks.check]
argv = ["true"]
[github]
repository = "fixture/repo"
branch = "main"
workflow = ".github/workflows/ci.yml"
required_job = "check"
ci_source = "status"
status_actor = 7
"#,
        )?;
        let rt = Runtime::for_test(root)?;
        let spec = spec_from_text("Update the answer")?;
        let (task, _) = rt.store.write(|db| {
            db.add(
                &spec,
                "github",
                Some(3),
                Some(&digest(&spec)),
                None,
                json!({"candidate": HEAD, "agent_workflow":crate::workflow::builtin(crate::store::TaskMode::Development)?}),
            )
        })?;
        Ok((dir, rt, task))
    }

    fn commit(root: &Path, contents: &str, parents: &[&str], message: &str) -> Result<String> {
        fs::write(root.join("answer"), contents)?;
        git_text(root, &["add", "--", "answer"])?;
        let tree = git_text(root, &["write-tree"])?;
        let mut args = vec!["commit-tree", &tree, "-m", message];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        git_text(root, &args)
    }

    fn pull(task: &Task, head: &str, binding: &Value) -> Value {
        let repo = json!({"id": binding["repository_id"]});
        json!({"number": 9, "state": "open", "merged": false, "body": marker_for(binding, task), "user": {"id": binding["actor"]},
               "base": {"ref": "main", "repo": repo}, "head": {"ref": task.branch, "repo": repo, "sha": head}})
    }

    #[test]
    fn passing_evidence_is_scoped_superseded_and_bound_to_revision() -> Result<()> {
        let (_dir, rt, task) = fixture()?;
        let status = Github::new(&rt)?.cfg;
        let actions = GitHubSettings {
            ci_source: "actions".into(),
            status_actor: None,
            ..status.clone()
        };
        let green = json!({"source":"actions","id": 51, "run_attempt": 1, "head_sha": HEAD, "status": "completed", "conclusion": "success"});
        let published = patch(&green, json!({"source": "status", "status_actor": 7}));
        rt.store.write(|db| {
            let mut missing = green.clone();
            missing.as_object_mut().unwrap().remove("source");
            assert!(db.record_ci(&task, &actions, &missing, None).is_err());
            db.event(
                "ci_passed",
                json!({"receipt":missing,"workflow":actions.workflow,"job":actions.required_job}),
                Some(&task),
                None,
            )?;
            assert!(db.passing_ci(&task, &actions, None, None)?.is_none());
            let first = db.record_ci(&task, &actions, &green, None)?;
            assert_eq!(db.record_ci(&task, &actions, &green, None)?, first);
            let other = db.record_ci(&task, status, &published, None)?;
            for changed in [
                GitHubSettings {
                    status_actor: Some(8),
                    ..status.clone()
                },
                GitHubSettings {
                    required_job: "other".into(),
                    ..status.clone()
                },
                GitHubSettings {
                    workflow: ".github/workflows/other.yml".into(),
                    ..status.clone()
                },
            ] {
                assert!(db.passing_ci(&task, &changed, None, None)?.is_none());
            }
            assert!(db.record_ci(&task, status, &green, None).is_err());
            assert!(
                db.record_ci(
                    &task,
                    &actions,
                    &patch(&green, json!({"run_attempt": true})),
                    None
                )
                .is_err()
            );
            db.supersede_ci(
                &task,
                &actions,
                &patch(&green, json!({"status": "in_progress"})),
            )?;
            let event = &db.task_events(&task, "ci_superseded", 1)?[0];
            assert_eq!(
                event["data"]["scope"],
                json!([HEAD, ".github/workflows/ci.yml", "check", "actions", null])
            );
            assert_eq!(db.passing_ci(&task, &actions, None, None)?, None);
            assert_eq!(event["data"]["ci_event"], first);
            assert_eq!(db.passing_ci(&task, &actions, None, Some(&green))?, None);
            let receipt = &db.task_events(&task, "ci_passed", 1)?[0];
            assert_eq!(receipt["id"], other);
            assert_eq!(receipt["data"]["receipt"], published);
            assert_eq!(
                db.passing_ci(&task, status, None, Some(&published))?,
                Some(other)
            );
            assert_eq!(db.passing_ci(&task, status, None, None)?, Some(other));
            assert_eq!(
                db.passing_ci(&task, &actions, Some(first), None)?,
                Some(first)
            );
            assert!(db.record_ci(&task, &actions, &green, None)? > first);

            let revised = db.revise(
                &task,
                &spec_from_text("New requirements on the same commit")?,
                None,
            )?;
            let revised = db.test_transition(
                &revised,
                "ci",
                "fixture",
                json!({"candidate": HEAD}),
                json!({}),
            )?;
            let stamp = db.task_events(&task, "task_revised", 1)?[0]["created_at"]
                .as_i64()
                .unwrap();
            assert_eq!(db.passing_ci(&revised, &actions, Some(first), None)?, None);
            assert!(!db.ci_in_revision(&revised, &green, &actions, stamp)?);
            let rerun = patch(&green, json!({"run_attempt": 2}));
            assert!(!db.ci_in_revision(&revised, &rerun, &actions, stamp - 1)?);
            assert!(db.ci_in_revision(&revised, &rerun, &actions, stamp)?);
            Ok(())
        })
    }

    #[test]
    fn squash_merge_and_rebase_prove_the_exact_base_and_reviewed_trees() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path();
        crate::test_support::init_repo(root)?;
        let base = commit(root, "base", &[], "base")?;
        let first = commit(root, "first", &[&base], "change one")?;
        let head = commit(root, "final", &[&first], "change two")?;
        let rebased_first = commit(root, "first", &[&base], "rewritten one")?;
        for (parents, message) in [
            (vec![&base[..]], "squash"),
            (vec![&base, &head], "merge"),
            (vec![&rebased_first], "rewritten two"),
        ] {
            let merged = commit(root, "final", &parents, message)?;
            assert!(merge_matches(root, &base, &head, &merged)?);
        }
        let empty_advance = commit(
            root,
            "base",
            &[&base],
            "target advanced without tree changes",
        )?;
        for (parents, contents) in [
            (vec![&empty_advance[..]], "final"),
            (vec![&head, &base], "final"),
            (vec![&base], "unexpected"),
        ] {
            let foreign = commit(root, contents, &parents, "foreign")?;
            assert!(!merge_matches(root, &base, &head, &foreign)?);
        }
        Ok(())
    }

    #[test]
    fn malformed_push_intents_cannot_authorize_publication() -> Result<()> {
        let (_dir, rt, task) = fixture()?;
        let gh = Github::new(&rt)?;
        let delivery = Delivery::new(&gh, &task, &Value::Null);
        for prefix in ["", "0:", "-1:", "01:", "1:2:", "invalid:"] {
            let key = format!("{}:push:{prefix}{HEAD}", task.id);
            assert!(push_intent_head(&task, &key).is_err());
        }
        for attempt in [Value::Null, json!(0), json!("1"), json!(-1)] {
            let mut malformed = task.clone();
            malformed.data["publish_attempt"] = attempt;
            assert!(delivery.publish(&malformed).unwrap_err().is::<Conflict>());
        }
        let invalid = format!("{}:push:{HEAD}", task.id);
        let valid = format!("{}:push:1:{HEAD}", task.id);
        rt.store.write(|db| {
            db.effect_started(&invalid, &task)?;
            db.effect_started(&valid, &task)?;
            Ok(())
        })?;
        assert!(
            delivery
                .reconcile_push(&task, Some(HEAD))
                .unwrap_err()
                .is::<Conflict>()
        );
        assert_eq!(rt.store.effect(&valid)?.0.as_deref(), Some("sent"));
        Ok(())
    }

    #[test]
    fn recovers_outstanding_push_after_revision_without_adopting_restored_heads() -> Result<()> {
        let (_dir, rt, task) = fixture()?;
        let gh = Github::new(&rt)?;
        let delivery = Delivery::new(&gh, &task, &Value::Null);
        let branch = task.branch.clone();
        let root = &rt.root;
        git_text(root, &["init", "--bare", "--template=", "remote.git"])?;
        git_text(root, &["remote", "add", "origin", "./remote.git"])?;
        let old = commit(root, "1", &[], "first")?;
        let new = commit(root, "2", &[&old], "next")?;
        let first = format!("{}:push:1:{old}", task.id);
        rt.store.write(|db| db.effect_started(&first, &task))?;
        rt.push(&branch, &old, None)?;
        let revised = rt.store.update(&task.id, |db| {
            db.revise(&task, &spec_from_text("Revised specification")?, None)
        })?;
        assert!(revised.data["candidate"].is_null());
        let revised = delivery.reconcile_push(&revised, None)?;
        assert_eq!(revised.data["published"], old);
        assert_eq!(rt.store.effect(&first)?.0.as_deref(), Some("confirmed"));

        let unfired = format!("{}:push:2:{HEAD}", task.id);
        let pushed = format!("{}:push:3:{new}", task.id);
        rt.store.write(|db| {
            db.effect_started(&unfired, &revised)?;
            db.effect_started(&pushed, &revised)?;
            Ok(())
        })?;
        assert_eq!(
            delivery.reconcile_push(&revised, None)?.generation,
            revised.generation
        );
        rt.push(&branch, &new, Some(&old))?;
        rt.store
            .write(|db| db.effect_confirmed(&pushed, &revised, &json!({"head": new})))?;
        let updated = delivery.reconcile_push(&revised, Some(&new))?;
        assert_eq!(updated.data["previous_published"], old);
        assert_eq!(updated.data["published"], new);
        assert!(rt.store.read(|db| db.pending_effects())?.is_empty());
        rt.push(&branch, &old, Some(&new))?;
        assert!(rt.push(&branch, &new, Some(&new)).is_err());
        let pending = format!("{}:push:4:{HEAD}", task.id);
        rt.store.write(|db| db.effect_started(&pending, &updated))?;
        assert!(
            delivery
                .reconcile_push(&updated, None)
                .unwrap_err()
                .is::<Conflict>()
        );
        assert!(
            branch_receipt(Some(&old), Some(&new), &old, None)
                .unwrap_err()
                .is::<Conflict>()
        );
        assert_eq!(rt.store.get(&task.id)?.data["published"], new);
        Ok(())
    }

    #[test]
    fn pull_identity_and_server_gate_are_strict() -> Result<()> {
        let (_dir, rt, mut task) = fixture()?;
        let gh = Github::new(&rt)?;
        let binding = json!({"repository_id": 1, "actor": 2});
        task.data["pr"] = json!(9);
        task.data["pr_author"] = json!(2);
        let good = pull(&task, HEAD, &binding);
        let delivery = Delivery::new(&gh, &task, &binding);
        delivery.checked_pull(good.clone(), &task)?;
        for (key, wrong) in [
            ("/number", json!(10)),
            ("/number", json!(true)),
            ("/base/ref", json!("other")),
            ("/head/ref", json!("other")),
            ("/base/repo/id", json!(2)),
            ("/head/repo/id", json!(2)),
            ("/head/sha", json!("HEAD")),
            ("/body", json!("")),
            ("/user/id", json!(3)),
        ] {
            let mut foreign = good.clone();
            *foreign.pointer_mut(key).unwrap() = wrong;
            assert!(
                delivery
                    .checked_pull(foreign, &task)
                    .unwrap_err()
                    .is::<Conflict>(),
                "{key}"
            );
        }
        let gate =
            json!({"base": HEAD, "protected": true, "strict_gate": true, "active_rulesets": 0});
        assert!(strict_gate(&gate, HEAD));
        for change in [
            json!({"base": "moved"}),
            json!({"protected": false}),
            json!({"strict_gate": 1}),
            json!({"active_rulesets": false}),
            json!({"active_rulesets": 1}),
        ] {
            assert!(!strict_gate(&patch(&gate, change), HEAD));
        }
        Ok(())
    }

    #[test]
    fn app_author_is_required_for_new_pulls_and_recorded_for_existing_pulls() -> Result<()> {
        let (_dir, mut rt, mut task) = fixture()?;
        rt.settings.github.as_mut().unwrap().require_app_writes = true;
        rt.settings.issue_app = Some(crate::settings::IssueAppSettings {
            app_id: 4,
            bot_id: 17,
            key_file: "/unused.pem".into(),
        });
        let gh = Github::new(&rt)?;
        let binding = json!({"repository_id":1,"actor":2});
        let delivery = Delivery::new(&gh, &task, &binding);
        let human_pull = pull(&task, HEAD, &binding);
        let mut bot_pull = human_pull.clone();
        bot_pull["user"]["id"] = json!(17);
        assert!(delivery.checked_pull(human_pull.clone(), &task).is_err());
        delivery.checked_pull(bot_pull.clone(), &task)?;
        for author in [Value::Null, json!("17"), json!(2), json!(false)] {
            assert!(
                delivery
                    .link_pull(&task, &json!({"number":9,"author":author}))
                    .is_err()
            );
        }
        task.data["pr"] = json!(9);
        assert!(delivery.checked_pull(human_pull.clone(), &task).is_err());
        assert!(delivery.link_pull(&task, &json!({"number":9})).is_err());
        task.data["pr_author"] = json!(2);
        delivery.checked_pull(human_pull.clone(), &task)?;
        assert!(
            delivery
                .link_pull(&task, &json!({"number":9,"author":17}))
                .is_err()
        );
        task.data["pr_author"] = json!(17);
        assert!(delivery.checked_pull(human_pull, &task).is_err());
        delivery.checked_pull(bot_pull, &task)?;
        assert_eq!(task.replan_data(true)["pr_author"], 17);
        Ok(())
    }

    fn approve(rt: &Runtime, task: &Task) -> Result<Task> {
        rt.store
            .write(|db| crate::engine::review::test_bound_approval(db, task))
    }

    fn with_merge_fixture(
        test: &str,
        exercise: impl FnOnce(&Runtime, &Task, &Value, &str, &str, &str) -> Result<()>,
    ) -> Result<()> {
        const SCRIPT: &str = r#"#!/bin/sh
set -eu
route=${8#/repos/fixture/repo}
case "$5 $route" in
  'POST graphql'|'GET '*) ;;
  *) printf '%s\n' "$5 $route" >> write-attempts ;;
esac
case "$5 $route" in
  'POST graphql')
    payload=$(cat)
    case "$payload" in
      *resolveReviewThread*)
        printf '%s' "$payload" > resolve-request
        cp empty-threads threads
        echo '{"data":{"resolveReviewThread":{"thread":{"id":"own","isResolved":true}}}}' ;;
      *) cat threads ;;
    esac ;;
  'GET /pulls/9/reviews?per_page=100') cat reviews ;;
  'POST /pulls/9/reviews')
    cat > review-request
    echo posted >> review-posts
    if [ -f lose-response ]; then exit 1; fi
    if [ -f reopened ]; then cp reopened threads; fi
    cat review-response ;;
  'GET /pulls/9')
    if [ -f inject-late ] || [ -f inject-source ]; then
      echo read >> pull-reads
      if [ "$(wc -l < pull-reads)" -eq 3 ]; then
        python3 - <<'PY'
import json, pathlib, sqlite3
source = pathlib.Path('inject-source').exists()
path, task, revision = json.load(open('inject-source' if source else 'inject-late'))
lead = {'tool':'record_finding','session':'late','receipt_id':'late','body':{'severity':'blocking','summary':'Late recovery counterexample'}}
kind = 'research_report_amendment' if source else 'development_review_call'
if source: lead = {'message':'Withdraw the old rule'}
with sqlite3.connect(path) as db:
    db.execute('INSERT INTO events(task_id,revision,kind,data,created_at) VALUES(?,?,?,?,1)', (task,revision,kind,json.dumps(lead)))
PY
      fi
    fi
    if [ -f merged ]; then cat merged-pull; else cat open-pull; fi ;;
  'GET /issues/'*|'PATCH /issues/'*) touch unexpected-issue-access; exit 1 ;;
  'GET /branches/main')
    if [ -f merged ]; then cat merged-branch; elif [ -f unprotected ]; then cat unprotected-branch; else cat branch; fi ;;
  'GET /branches/main/protection') echo '{"required_status_checks":{"strict":true,"contexts":["check"]},"enforce_admins":{"enabled":true}}' ;;
  'GET /rules/branches/main?per_page=100') echo '[[]]' ;;
  'GET /commits/'*'/statuses?per_page=100') cat statuses ;;
  'PUT /pulls/9/merge') [ ! -f merged ]; cat > merge-request; touch merged; cat merge-response ;;
  *) echo "Unexpected request $5 $route" >&2; exit 1 ;;
esac
"#;
        crate::test_support::with_tools(
            &format!("github::delivery::tests::{test}"),
            &[("gh", SCRIPT)],
            true,
            |_| {
                let (_dir, rt, task) = fixture()?;
                let root = &rt.root;
                let base = commit(root, "41", &[], "baseline")?;
                let head = commit(root, "42", &[&base], "approved")?;
                let merge = commit(root, "42", &[&base], "manual squash")?;
                let evidence = json!({"head": head, "base": base, "policy": rt.settings.policy, "revision": task.revision});
                let data = json!({"candidate": head, "base": base, "pr": 9, "pr_author": 2, "published": head, "waiting_since": now(), "policy": rt.settings.policy,
                          "validation": patch(&evidence, json!({"checks": {"check": {"exit": 0}}})), "review": patch(&evidence, json!({"verdict": "approve"})),
                          "pr_review": patch(&evidence, json!({"pr":9, "verdict":"approve", "review_id":51}))});
                let task = rt.store.update(&task.id, |db| {
                    db.test_transition(&task, "ci", "fixture", data, json!({}))
                })?;
                let binding = json!({"repository_id": 1, "actor": 2});
                let open = patch(
                    &pull(&task, &head, &binding),
                    json!({"mergeable": true, "mergeable_state": "clean"}),
                );
                for (file, value) in [
                    (
                        "threads",
                        json!({"data":{"repository":{"pullRequest":{"headRefOid":head,"baseRefOid":base,"reviewThreads":{"nodes":[],"pageInfo":{"hasNextPage":false}}}}}}),
                    ),
                    ("open-pull", open.clone()),
                    (
                        "merged-pull",
                        patch(
                            &open,
                            json!({"merged": true, "state": "closed", "merge_commit_sha": merge}),
                        ),
                    ),
                    (
                        "branch",
                        json!({"commit": {"sha": base}, "protected": true}),
                    ),
                    (
                        "unprotected-branch",
                        json!({"commit": {"sha": base}, "protected": false}),
                    ),
                    (
                        "merged-branch",
                        json!({"commit": {"sha": merge}, "protected": true}),
                    ),
                    ("merge-response", json!({"sha": merge, "merged": true})),
                ] {
                    fs::write(root.join(file), value.to_string())?;
                }
                exercise(&rt, &task, &binding, &base, &head, &merge)
            },
        )
    }

    #[test]
    fn reopening_during_review_withdraws_the_stale_draft() -> Result<()> {
        with_merge_fixture(
            "reopening_during_review_withdraws_the_stale_draft",
            |rt, task, binding, base, head, _| {
                let task = &approve(rt, task)?;
                let gh = Github::new(rt)?;
                let delivery = Delivery::new(&gh, task, binding);
                let mut pull = pull(task, head, binding);
                pull["base"]["sha"] = json!(base);
                let draft = json!({"head":head,"base":base,"policy":rt.settings.policy,"revision":task.revision,"pr":9,
                    "verdict":"approve","summary":"通过","resolved":[],"problems_digest":digest(&json!([]))});
                let task = rt.store.update(&task.id, |db| {
                    db.patch_task(
                        task,
                        "ci",
                        "fixture",
                        json!({"pr_review":null,"pr_review_draft":draft}),
                        json!({}),
                    )
                })?;
                let marker = format!("<!-- pi-loop:review:{}:{} -->", task.id, digest(&draft));
                let root = &rt.root;
                fs::write(root.join("open-pull"), pull.to_string())?;
                fs::write(root.join("review-response"),json!({"id":77,"state":"COMMENTED","user":{"id":2},"commit_id":head,"body":marker}).to_string())?;
                let mut reopened: Value = serde_json::from_slice(&fs::read(root.join("threads"))?)?;
                reopened["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"] = json!([{
                    "id":"again","isResolved":false,"path":"answer","originalLine":1,
                    "comments":{"nodes":[{"author":{"databaseId":2},"body":format!("旧问题\n<!-- pi-loop:finding:{} -->",task.id)}]}}]);
                fs::write(root.join("reopened"), reopened.to_string())?;
                fs::write(root.join("reviews"), "[[]]")?;
                delivery.review_pull(&task, &pull)?;
                let updated = rt.store.get(&task.id)?;
                assert!(updated.data["pr_review_draft"].is_null());
                assert!(!review::approved(&updated, &rt.settings.policy));
                assert!(!root.join("resolve-request").exists());
                Ok(())
            },
        )
    }

    #[test]
    fn published_review_repairs_then_recovers_and_resolves_the_verified_thread() -> Result<()> {
        with_merge_fixture(
            "published_review_repairs_then_recovers_and_resolves_the_verified_thread",
            |rt, task, binding, base, head, _| {
                let gh = Github::new(rt)?;
                let delivery = Delivery::new(&gh, task, binding);
                let root = &rt.root;
                let save =
                    |name: &str, value: &Value| fs::write(root.join(name), value.to_string());
                let prepare = |t: &Task,
                               sha: &str,
                               verdict: &str,
                               resolved: Value|
                 -> Result<(Task, Value)> {
                    let mut pull = pull(t, sha, binding);
                    pull["base"]["sha"] = json!(base);
                    save("open-pull", &pull)?;
                    let evidence = json!({"head":sha,"base":base,"policy":rt.settings.policy,"revision":t.revision,"pr":9});
                    let inline = if verdict == "reject" {
                        json!([{"path":"answer","line":1,"side":"RIGHT","body":"请核对返回值。"}])
                    } else {
                        json!([])
                    };
                    let draft = patch(
                        &evidence,
                        json!({"verdict":verdict,"summary":"本次代码核验结果。","resolved":resolved,
                    "problems_digest":digest(&if verdict == "reject" { json!([]) } else {
                        json!([{"id":"own","path":"answer","original_line":1,"body":"问题"}])
                    }),
                    "inline":inline,"feedback":[{"path":"answer","line":1,"body":"返回值需要修复。"}]}),
                    );
                    let marker = format!("<!-- pi-loop:review:{}:{} -->", t.id, digest(&draft));
                    save("reviews", &json!([[]]))?;
                    save(
                        "review-response",
                        &json!({"id":66,"state":"COMMENTED","user":{"id":2},"commit_id":sha,"body":marker}),
                    )?;
                    let updated = rt.store.update(&t.id,|db| db.patch_task(t,"ci","fixture",json!({
                    "candidate":sha,"published":sha,"pr_review_draft":draft,"pr_review":null,
                    "review":patch(&evidence,json!({"verdict":"approve"})),"validation":patch(&evidence,json!({"checks":{"check":{"exit":0}}}))
                }),json!({})))?;
                    Ok((approve(rt, &updated)?, pull))
                };
                let (first, pull) = prepare(task, head, "reject", json!([]))?;
                delivery.review_pull(&first, &pull)?;
                let sent: Value = serde_json::from_slice(&fs::read(root.join("review-request"))?)?;
                assert_eq!(sent["comments"][0]["line"], 1);
                let repairing = rt.store.get(&task.id)?;
                assert_eq!(repairing.phase, "implement");
                assert_eq!(
                    repairing.data["last_failure"]["findings"][0]["path"],
                    "answer"
                );
                assert!(
                    repairing.data["validation"].is_null() && repairing.data["review"].is_null()
                );
                assert!(
                    !root.join("merge-request").exists() && !root.join("close-request").exists()
                );

                let fixed = commit(root, "corrected", &[head], "fix the reported line")?;
                let (second, pull) = prepare(&repairing, &fixed, "approve", json!(["own"]))?;
                let threads = |nodes: Value| {
                    json!({"data":{"repository":{"pullRequest":{"headRefOid":fixed,
                "baseRefOid":base,"reviewThreads":{"nodes":nodes,"pageInfo":{"hasNextPage":false}}}}}})
                };
                let thread = |id: &str, author: i64| {
                    json!({"id":id,"isResolved":false,"path":"answer","originalLine":1,
                "comments":{"nodes":[{"author":{"databaseId":author},"body":format!("问题\n<!-- pi-loop:finding:{} -->",task.id)}]}})
                };
                save(
                    "threads",
                    &threads(json!([thread("own", 2), thread("human", 3)])),
                )?;
                save("empty-threads", &threads(json!([thread("human", 3)])))?;
                fs::write(root.join("lose-response"), "")?;
                assert!(delivery.review_pull(&second, &pull).is_err());
                assert!(!root.join("resolve-request").exists());
                let sent: Value = serde_json::from_slice(&fs::read(root.join("review-request"))?)?;
                assert_eq!(sent["event"], "COMMENT");
                assert_eq!(sent["commit_id"], fixed);
                assert!(sent.get("comments").is_none());
                let response: Value =
                    serde_json::from_slice(&fs::read(root.join("review-response"))?)?;
                save("reviews", &json!([[response]]))?;
                delivery.review_pull(&second, &pull)?;
                assert_eq!(
                    fs::read_to_string(root.join("review-posts"))?
                        .lines()
                        .count(),
                    2
                );
                let resolved: Value =
                    serde_json::from_slice(&fs::read(root.join("resolve-request"))?)?;
                assert_eq!(resolved["variables"]["id"], "own");
                let approved = rt.store.get(&task.id)?;
                assert!(review::approved(&approved, &rt.settings.policy));
                assert!(!review::approved(&approved, "changed"));
                assert!(!delivery.reopened_problems(&approved)?);
                Ok(())
            },
        )
    }

    fn pass_status(root: &Path) -> Result<()> {
        fs::write(root.join("statuses"), json!([[{"id": 51, "context": "check", "creator": {"id": 7}, "state": "success", "created_at": "2025-01-01T12:00:00Z"}]]).to_string())?;
        Ok(())
    }

    #[test]
    fn observed_merge_waits_for_verified_ci_after_restart() -> Result<()> {
        with_merge_fixture(
            "observed_merge_waits_for_verified_ci_after_restart",
            |rt, task, binding, base, head, merge| {
                let task = &approve(rt, task)?;
                fs::write(rt.root.join("merged"), "")?;
                fs::write(rt.root.join("statuses"), "[[]]")?;
                Github::new(rt)?.sync_task(task, binding, base)?;
                let blocked = rt.store.get(&task.id)?;
                assert_eq!(blocked.data["block"]["reason"], "merge_unverified");
                assert!(rt.store.task_events(task, "ci_passed", 10)?.is_empty());
                let reopened = Runtime::for_test(&rt.root)?;
                pass_status(&rt.root)?;
                Github::new(&reopened)?.sync_task(&blocked, binding, merge)?;
                assert!(!rt.root.join("unexpected-issue-access").exists());
                reopened.store.read(|db| {
                    assert_eq!(db.get(&task.id)?.phase, "done");
                    let pass = db.task_events(task, "ci_passed", 5)?;
                    assert_eq!(pass.len(), 1);
                    assert_eq!(
                        db.task_events(task, "merged", 1)?[0]["data"]["ci_event"],
                        pass[0]["id"]
                    );
                    assert!(db.effect(&format!("{}:merge:{head}", task.id))?.0.is_none());
                    Ok(())
                })
            },
        )
    }

    #[test]
    fn manual_merge_rechecks_same_head_and_preserves_repairs_on_status_error() -> Result<()> {
        with_merge_fixture(
            "manual_merge_rechecks_same_head_and_preserves_repairs_on_status_error",
            |rt, task, binding, base, head, _| {
                let task = &approve(rt, task)?;
                let gh = Github::new(rt)?;
                pass_status(&rt.root)?;
                fs::write(rt.root.join("unprotected"), "")?;
                gh.sync_task(task, binding, base)?;
                let blocked = rt.store.get(&task.id)?;
                assert_eq!(blocked.data["block"]["reason"], "manual_merge_required");
                let status = |state: &str| {
                    fs::write(rt.root.join("statuses"),
                    json!([[{"id":52,"context":"check","creator":{"id":7},"state":state,"created_at":"2025-01-01T13:00:00Z"}]]).to_string())
                };
                status("error")?;
                gh.sync_task(&blocked, binding, base)?;
                let waiting = rt.store.get(&task.id)?;
                assert_eq!(waiting.phase, "ci");
                assert!(waiting.data["block"].is_null());
                assert!(
                    rt.store
                        .read(|db| db.passing_ci(&waiting, gh.cfg, None, None))?
                        .is_none()
                );
                gh.sync_task(&waiting, binding, base)?;
                let pending = rt.store.get(&task.id)?;
                assert_eq!(pending.phase, "ci");
                assert_eq!(pending.data["candidate"], head);
                assert_eq!(pending.data["total_repairs"], task.data["total_repairs"]);
                assert_eq!(pending.data["ci_wait"]["reason"], "environment");
                status("cancelled")?;
                gh.sync_task(&pending, binding, base)?;
                let cancelled = rt.store.get(&task.id)?;
                assert_eq!(cancelled.data["ci_wait"]["reason"], "retry");
                assert_eq!(cancelled.data["candidate"], head);
                assert_eq!(cancelled.data["total_repairs"], task.data["total_repairs"]);
                status("failure")?;
                gh.sync_task(&cancelled, binding, base)?;
                let repairing = rt.store.get(&task.id)?;
                assert_eq!(repairing.phase, "implement");
                assert_eq!(repairing.data["total_repairs"], 1);
                assert!(!rt.root.join("merge-request").exists());
                Ok(())
            },
        )
    }

    #[test]
    fn bound_approval_stops_late_evidence_before_merge_and_after_restart() -> Result<()> {
        with_merge_fixture(
            "bound_approval_stops_late_evidence_before_merge_and_after_restart",
            |rt, task, binding, base, head, _| {
                let task = approve(rt, task)?;
                let root = &rt.root;
                pass_status(root)?;
                fs::write(
                    root.join("inject-late"),
                    json!([rt.store.path, task.id, task.revision]).to_string(),
                )?;
                let gh = Github::new(rt)?;
                let error = gh.sync_task(&task, binding, base).unwrap_err();
                assert!(error.is::<Conflict>(), "{error:#}");
                assert!(error.to_string().contains("evidence changed"), "{error:#}");
                assert_eq!(
                    rt.store
                        .task_events(&task, "development_review_call", 1)?
                        .len(),
                    1
                );
                assert_eq!(rt.store.task_events(&task, "ci_passed", 1)?.len(), 1);
                let key = format!("{}:merge:{head}", task.id);
                assert!(rt.store.effect(&key)?.1.is_null());
                let reopened = Runtime::for_test(root)?;
                let gh = Github::new(&reopened)?;
                let task = reopened.store.get(&task.id)?;
                assert!(
                    gh.sync_task(&task, binding, base)
                        .unwrap_err()
                        .is::<Conflict>()
                );
                let delivery = Delivery::new(&gh, &task, binding);
                assert!(delivery.publish(&task).unwrap_err().is::<Conflict>());
                assert!(reopened.store.task_events(&task, "merged", 1)?.is_empty());
                for path in [
                    "merge-request",
                    "merged",
                    "review-request",
                    "resolve-request",
                    "write-attempts",
                ] {
                    assert!(
                        !root.join(path).exists(),
                        "unexpected external write {path}"
                    );
                }
                // A merge observed after evidence changed is retained as a fact,
                // without marking it verified or authorizing workspace cleanup.
                fs::write(root.join("merged"), "")?;
                gh.sync_task(&task, binding, base)?;
                let blocked = reopened.store.get(&task.id)?;
                assert_eq!(blocked.data["block"]["reason"], "merge_unverified");
                assert!(blocked.data["observed_merge"].is_object());
                assert!(blocked.data["verified_merge"].is_null());
                Ok(())
            },
        )
    }

    #[test]
    fn unsigned_review_cannot_authorize_delivery() -> Result<()> {
        with_merge_fixture(
            "unsigned_review_cannot_authorize_delivery",
            |rt, task, binding, _, _, _| {
                let gh = Github::new(rt)?;
                let delivery = Delivery::new(&gh, task, binding);
                assert!(
                    rt.store
                        .task_events(task, "candidate_approved", 1)?
                        .is_empty()
                );
                assert!(delivery.guard_delivery(task).unwrap_err().is::<Conflict>());
                assert!(delivery.publish(task).unwrap_err().is::<Conflict>());
                let approved = approve(rt, task)?;
                delivery.guard_delivery(&approved)?;
                assert!(
                    delivery
                        .guard_delivery(task)
                        .unwrap_err()
                        .is::<crate::store::StaleTask>()
                );
                rt.store.write(|db| {
                    db.execute_batch("CREATE TEMP TABLE events (id INTEGER)")?;
                    let result = Delivery::validate_delivery(db, &approved, &rt.settings.policy);
                    db.execute_batch("DROP TABLE temp.events")?;
                    assert!(result.unwrap_err().is::<rusqlite::Error>());
                    Ok(())
                })?;
                rt.store
                    .write(|db| db.event("candidate_approved", json!({}), Some(&approved), None))?;
                assert!(
                    delivery
                        .guard_delivery(&approved)
                        .unwrap_err()
                        .is::<Conflict>()
                );
                assert!(!rt.root.join("write-attempts").exists());
                Ok(())
            },
        )
    }

    #[test]
    fn bound_approval_cannot_downgrade_or_follow_a_changed_candidate() -> Result<()> {
        with_merge_fixture(
            "bound_approval_cannot_downgrade_or_follow_a_changed_candidate",
            |rt, task, binding, base, head, merge| {
                let original = rt.store.write(|db| {
                    let ready = db.patch_task(
                        task,
                        "ci",
                        "fixture_ready",
                        json!({"publish_attempt":1}),
                        json!({}),
                    )?;
                    crate::engine::review::test_bound_approval(db, &ready)
                })?;
                git_text(
                    &rt.root,
                    &["init", "--bare", "--quiet", "--template=", "remote.git"],
                )?;
                git_text(&rt.root, &["remote", "add", "origin", "remote.git"])?;
                let gh = Github::new(rt)?;
                let delivery = Delivery::new(&gh, &original, binding);
                pass_status(&rt.root)?;
                delivery.guard_delivery(&original)?;
                for modification in [
                    "missing",
                    "invalid",
                    "downgrade",
                    "candidate",
                    "unbound",
                    "damaged",
                    "rejected",
                ] {
                    let mut data = original.data.clone();
                    match modification {
                        "missing" => {
                            data["review"].as_object_mut().unwrap().remove("binding");
                        }
                        "invalid" => data["review"]["binding"] = json!(42),
                        "downgrade" => {
                            data["review"] = task.data["review"].clone();
                            data.as_object_mut()
                                .unwrap()
                                .remove("development_review_version");
                        }
                        "unbound" => {
                            let fields = data.as_object_mut().unwrap();
                            fields.remove("agent_workflow");
                            fields.remove("agent_workflow_digest");
                        }
                        "damaged" => data["agent_workflow"]["digest"] = json!("changed"),
                        "rejected" => {
                            data["root_rejection"] = json!({
                                "action":"reject_root","terminates_delivery":true,"root_task_id":task.id,
                                "revision":task.revision,"actor":{"user_id":7},"head":head,"version":task.revision
                            })
                        }
                        _ => data["candidate"] = json!(merge),
                    }
                    // Corrupt the stored view without changing its generation.
                    let changed = rt.store.write(|db| {
                        db.execute(
                            "UPDATE tasks SET data=? WHERE id=?",
                            params![data.to_string(), task.id],
                        )?;
                        db.get(&task.id)
                    })?;
                    if modification == "rejected" {
                        assert!(crate::workspace::current_root_rejection(&changed));
                    }
                    for handle in [&original, &changed] {
                        assert!(
                            delivery
                                .guard_delivery(handle)
                                .unwrap_err()
                                .is::<Conflict>()
                        );
                        assert!(delivery.publish(handle).unwrap_err().is::<Conflict>());
                        assert!(
                            delivery
                                .assess_ci(handle, &pull(&original, head, binding), base)
                                .unwrap_err()
                                .is::<Conflict>()
                        );
                    }
                    assert!(rt.store.task_events(task, "github_intent", 1)?.is_empty());
                    assert_eq!(rt.remote_head(&original.branch)?, None);
                    assert!(!rt.root.join("write-attempts").exists());
                    assert!(!rt.root.join("merge-request").exists());
                }
                Ok(())
            },
        )
    }

    fn approved_handoff(
        rt: &Runtime,
        template: &Task,
        binding: &Value,
        base: &str,
        explicit: bool,
    ) -> Result<(Task, Task)> {
        use crate::brainstorming::{document_digest, local_actor, test_delivery};
        use crate::store::TaskMode;
        let approved = rt.store.write(|db| {
            let source = db.add_fixture(
                &crate::brainstorming::spec_from_text("Review a draft")?,
                json!({}),
                TaskMode::Brainstorming,
            )?;
            let manifest = json!({
                "format":1, "artifact":"topic", "base":base, "summary":"Draft",
                "paths":["guide.md"], "citations":[],
                "implementation_acceptance":["Verify the current evidence."]
            });
            let docs = json!({
                "guide.md":"Read receipts before retrying.",
                "loop-manifest.json":manifest.to_string()
            });
            let prompt = json!({
                "id":"abcdef123456","kind":"final","version":1,"question":"Approve?",
                "digest":document_digest(&docs)?,"documents":docs,"optional":true
            });
            let delivered = test_delivery(db, &source, &prompt)?;
            let approved = db.brainstorm_decide(
                &delivered,
                "abcdef123456",
                "approve",
                None,
                None,
                local_actor()?,
            )?;
            db.patch_task(
                &approved,
                "done",
                "fixture_archived",
                json!({"brainstorm_export":null}),
                json!({}),
            )
        })?;
        let brief = if explicit {
            "Implement the agreed delivery."
        } else {
            "Follow the approved guide."
        };
        let handoff = rt.fixture_design_handoff(&approved, brief)?;
        let (source, task) = rt.store.write(|db| {
            assert!(handoff.parent_id.is_none());
            assert_eq!(handoff.data["approved_design"]["task_id"], approved.id);
            assert!(handoff.data["approved_design"]["evidence_digest"].is_string());
            let goals = &handoff.data["acceptance_items"];
            let acceptance = crate::array_items(goals).map(|item|json!({
                "id":item["id"], "state":"verified", "summary":"Checked the current evidence.",
                "evidence":{"check":"check"}
            })).collect::<Vec<_>>();
            assert!(!acceptance.is_empty());
            let review = patch(
                &template.data["review"],
                json!({
                    "goals":goals, "acceptance_digest":digest(goals),
                    "acceptance":acceptance, "findings":[]
                }),
            );
            let fields = patch(&template.data, json!({"review":review,"publish_attempt":1}));
            let ready = db.patch_task(&handoff, "ci", "fixture_ready", fields, json!({}))?;
            let bound = crate::engine::review::test_bound_approval(db, &ready)?;
            Ok((approved, bound))
        })?;
        for file in ["open-pull", "merged-pull"] {
            let path = rt.root.join(file);
            let mut pull: Value = serde_json::from_slice(&fs::read(&path)?)?;
            pull["body"] = json!(marker_for(binding, &task));
            pull["head"]["ref"] = json!(task.branch);
            fs::write(path, pull.to_string())?;
        }
        pass_status(&rt.root)?;
        Ok((source, task))
    }

    #[test]
    fn source_handoff_late_report_stops_development_and_external_writes() -> Result<()> {
        with_merge_fixture(
            "source_handoff_late_report_stops_development_and_external_writes",
            |rt, template, binding, base, _, _| {
                for explicit in [true, false] {
                    let (source, task) = approved_handoff(rt, template, binding, base, explicit)?;
                    crate::github_editor::check_editor_snapshot(rt, &task)?;
                    assert!(review_matches(&task, &rt.settings.policy));
                    rt.store.read(|db| {
                        crate::engine::review::validate_snapshot(db, &task, &task.data["review"])
                    })?;
                    rt.store.write(|db| {
                        db.event(
                            "research_report_amendment",
                            json!({"message":"Withdraw the old rule"}),
                            Some(&source),
                            None,
                        )
                    })?;
                    let reopened = Runtime::for_test(&rt.root)?;
                    let gh = Github::new(&reopened)?;
                    let ready = reopened.store.get(&task.id)?;
                    assert!(
                        crate::github_editor::check_editor_snapshot(&reopened, &ready).is_err()
                    );
                    let snapshot = reopened.store.read(|db| {
                        crate::engine::review::validate_snapshot(db, &ready, &ready.data["review"])
                    });
                    let verdict = gh.sync_task(&ready, binding, base);
                    let writes =
                        fs::read_to_string(rt.root.join("write-attempts")).unwrap_or_default();
                    assert!(
                        snapshot.is_err() && verdict.is_err() && writes.is_empty(),
                        "explicit={explicit} snapshot={snapshot:?} sync={verdict:?} writes={writes:?}"
                    );
                    assert!(
                        Delivery::new(&gh, &ready, binding)
                            .publish(&ready)
                            .unwrap_err()
                            .is::<Conflict>()
                    );
                    assert!(
                        reopened
                            .store
                            .task_events(&task, "github_intent", 1)?
                            .is_empty()
                    );
                    assert!(
                        reopened
                            .store
                            .write(|db| crate::engine::review::test_bound_approval(db, &ready))
                            .is_err(),
                        "Stale design must not receive a new development approval"
                    );
                    let archived = reopened
                        .store
                        .read(|db| db.brainstorm_approved_version(&source, 1))?;
                    assert_eq!(
                        archived.data["brainstorm_documents"],
                        source.data["brainstorm_documents"]
                    );
                }
                Ok(())
            },
        )
    }

    #[test]
    fn source_handoff_amendment_after_ci_pass_stops_the_merge_write() -> Result<()> {
        with_merge_fixture(
            "source_handoff_amendment_after_ci_pass_stops_the_merge_write",
            |rt, template, binding, base, _, _| {
                let (source, task) = approved_handoff(rt, template, binding, base, true)?;
                fs::write(
                    rt.root.join("inject-source"),
                    json!([rt.store.path, source.id, source.revision]).to_string(),
                )?;
                let gh = Github::new(rt)?;
                let error = gh.sync_task(&task, binding, base).unwrap_err();
                assert!(error.is::<Conflict>(), "{error:#}");
                assert_eq!(rt.store.task_events(&task, "ci_passed", 1)?.len(), 1);
                assert_eq!(
                    rt.store
                        .task_events(&source, "research_report_amendment", 1)?
                        .len(),
                    1
                );
                assert!(!rt.root.join("write-attempts").exists());
                assert!(!rt.root.join("merged").exists());
                assert!(rt.store.get(&task.id)?.data["verified_merge"].is_null());
                Ok(())
            },
        )
    }

    #[test]
    fn source_handoff_new_approval_does_not_refresh_the_previous_source() -> Result<()> {
        with_merge_fixture(
            "source_handoff_new_approval_does_not_refresh_the_previous_source",
            |rt, template, binding, base, _, _| {
                use crate::brainstorming::{document_digest, local_actor, test_delivery};
                let (source, old) = approved_handoff(rt, template, binding, base, true)?;
                let approved = rt.store.write(|db| {
                    let archived = db.patch_task(
                        &source,
                        "done",
                        "fixture_archived",
                        json!({"brainstorm_export":null}),
                        json!({}),
                    )?;
                    db.event(
                        "research_report_amendment",
                        json!({"message":"Withdraw the old rule"}),
                        Some(&archived),
                        None,
                    )?;
                    let reopened = db.apply_brainstorm_guidance(
                        &archived,
                        json!({"message":"Use the corrected evidence."}),
                        false,
                    )?;
                    let mut docs = archived.data["brainstorm_documents"].clone();
                    docs["guide.md"] = json!("Use the corrected evidence before retrying.");
                    let prompt = json!({
                        "id":"abcdef123457","kind":"final","version":2,"question":"Approve?",
                        "digest":document_digest(&docs)?,"documents":docs,"optional":true
                    });
                    let delivered = test_delivery(db, &reopened, &prompt)?;
                    let approved = db.brainstorm_decide(
                        &delivered,
                        "abcdef123457",
                        "approve",
                        None,
                        None,
                        local_actor()?,
                    )?;
                    db.patch_task(
                        &approved,
                        "done",
                        "fixture_archived",
                        json!({"brainstorm_export":null}),
                        json!({}),
                    )
                })?;
                let handoff =
                    rt.fixture_design_handoff(&approved, string(&old.spec, "objective")?)?;
                let fresh = rt.store.write(|db| {
                    assert_ne!(handoff.id, old.id);
                    assert_ne!(
                        handoff.data["approved_design"]["delivery_id"],
                        old.data["approved_design"]["delivery_id"]
                    );
                    let fields = patch(
                        &template.data,
                        json!({
                            "review":old.data["review"]["directions"][0],"publish_attempt":1
                        }),
                    );
                    let ready =
                        db.patch_task(&handoff, "ci", "fixture_ready", fields, json!({}))?;
                    crate::engine::review::test_bound_approval(db, &ready)
                })?;
                let runtime = Runtime::for_test(&rt.root)?;
                let gh = Github::new(&runtime)?;
                assert!(
                    Delivery::new(&gh, &old, binding)
                        .guard_delivery(&old)
                        .is_err()
                );
                Delivery::new(&gh, &fresh, binding).guard_delivery(&fresh)?;
                let current = runtime.store.get(&source.id)?;
                let historical = runtime
                    .store
                    .read(|db| db.brainstorm_approved_version(&current, 1))?;
                assert_eq!(
                    historical.data["brainstorm_documents"],
                    source.data["brainstorm_documents"]
                );
                assert!(!rt.root.join("write-attempts").exists());
                Ok(())
            },
        )
    }

    #[test]
    fn source_handoff_current_explicit_spec_survives_restart_and_merges() -> Result<()> {
        with_merge_fixture(
            "source_handoff_current_explicit_spec_survives_restart_and_merges",
            |rt, template, binding, base, _, merge| {
                let (_, task) = approved_handoff(rt, template, binding, base, true)?;
                let reopened = Runtime::for_test(&rt.root)?;
                let ready = reopened.store.get(&task.id)?;
                Github::new(&reopened)?.sync_task(&ready, binding, base)?;
                assert_eq!(
                    reopened.store.get(&task.id)?.data["verified_merge"]["merge"],
                    merge
                );
                assert_eq!(
                    fs::read_to_string(rt.root.join("write-attempts"))?,
                    "PUT /pulls/9/merge\n"
                );
                Ok(())
            },
        )
    }

    #[test]
    fn bound_approval_survives_restart_and_allows_one_verified_merge() -> Result<()> {
        with_merge_fixture(
            "bound_approval_survives_restart_and_allows_one_verified_merge",
            |rt, task, binding, base, head, merge| {
                approve(rt, task)?;
                let reopened = Runtime::for_test(&rt.root)?;
                let ready = reopened.store.get(&task.id)?;
                let gh = Github::new(&reopened)?;
                pass_status(&rt.root)?;
                gh.sync_task(&ready, binding, base)?;
                let done = reopened.store.get(&task.id)?;
                assert_eq!(done.phase, "done", "{}", done.data);
                assert_eq!(done.data["verified_merge"]["merge"], merge);
                let sent: Value =
                    serde_json::from_slice(&fs::read(rt.root.join("merge-request"))?)?;
                assert_eq!(sent, json!({"merge_method":"squash","sha":head}));
                gh.sync_task(&done, binding, base)?;
                assert_eq!(
                    fs::read_to_string(rt.root.join("write-attempts"))?,
                    "PUT /pulls/9/merge\n"
                );
                assert_eq!(reopened.store.task_events(task, "merged", 10)?.len(), 1);
                Ok(())
            },
        )
    }

    #[test]
    fn protected_put_finishes_without_issue_access() -> Result<()> {
        with_merge_fixture(
            "protected_put_finishes_without_issue_access",
            |rt, task, binding, base, head, merge| {
                let task = &approve(rt, task)?;
                let gh = Github::new(rt)?;
                let root = &rt.root;
                let task = rt.store.update(&task.id, |db| {
                    db.execute("UPDATE tasks SET issue=NULL WHERE id=?", [&task.id])?;
                    db.get(&task.id)
                })?;
                let merge_key = format!("{}:merge:{head}", task.id);
                pass_status(root)?;
                fs::write(root.join("unprotected"), "")?;
                gh.sync_task(&task, binding, base)?;
                let blocked = rt.store.get(&task.id)?;
                assert_eq!(blocked.data["block"]["reason"], "manual_merge_required");
                assert!(rt.store.effect(&merge_key)?.0.is_none());
                assert!(!root.join("merge-request").exists());
                assert!(!root.join("unexpected-issue-access").exists());
                let ready = rt.store.update(&task.id, |db| db.retry(&blocked))?;
                fs::remove_file(root.join("unprotected"))?;
                gh.sync_task(&ready, binding, base)?;
                let sent: Value = serde_json::from_slice(&fs::read(root.join("merge-request"))?)?;
                assert_eq!(sent, json!({"merge_method": "squash", "sha": head}));
                let (state, receipt) = rt.store.effect(&merge_key)?;
                assert_eq!(state.as_deref(), Some("confirmed"));
                let passed = rt.store.task_events(&task, "ci_passed", 1)?;
                assert_eq!(
                    receipt,
                    json!({"number": 9, "merge": merge, "revision": task.revision, "policy": rt.settings.policy, "ci_event": passed[0]["id"]})
                );
                assert_eq!(rt.store.get(&task.id)?.phase, "done");
                assert!(!root.join("unexpected-issue-access").exists());
                Ok(())
            },
        )
    }
}
