mod api;
pub(crate) use api::auth_config;
mod app;
pub(crate) use app::{AppScope, AppToken};
mod delivery;
pub(crate) mod discussions;
mod dispatch;
mod intake;
mod logs;
mod projects;
mod quality;
mod receipts;
mod replies;
mod robots;

use std::fmt::{self, Display};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Value, json};

use crate::settings::GitHubSettings;
use crate::store::{StaleTask, Task, TaskList};
use crate::workspace::verify_origin;
use crate::{Runtime, now, positive_id, redact, string, tail};

pub struct Github<'a> {
    pub rt: &'a Runtime,
    pub cfg: &'a GitHubSettings,
}

#[derive(Debug)]
pub(super) struct Conflict(pub String);

impl Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Conflict {}

fn conflict<T>(message: impl Into<String>) -> Result<T> {
    Err(Conflict(message.into()).into())
}

fn epoch(stamp: &str) -> Result<i64> {
    Ok(DateTime::parse_from_rfc3339(stamp)?.timestamp())
}

fn iso(timestamp: i64) -> String {
    DateTime::<Utc>::from_timestamp(timestamp.max(0), 0)
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn marker_for(binding: &Value, task: &Task) -> String {
    format!("<!-- pi-loop:{}:{} -->", binding["repository_id"], task.id)
}

fn short_issue(value: &str) -> String {
    static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<!-- pi-loop:").unwrap());
    MARKER
        .replace_all(&value.replace('@', "＠").replace('\r', ""), "〈pi-loop:")
        .into_owned()
}

fn valid_comment(comment: &Value) -> bool {
    (comment["user"].is_null() || comment["user"].is_object())
        && (comment["body"].is_null() || comment["body"].is_string())
}

fn page_items(pages: Value, label: &str) -> Result<Vec<Value>> {
    let Value::Array(pages) = pages else {
        bail!("GitHub returned invalid {label} pages.")
    };
    let mut items = Vec::new();
    for page in pages {
        let Value::Array(page) = page else {
            bail!("GitHub returned invalid {label} pages.")
        };
        ensure!(
            page.iter().all(Value::is_object),
            "GitHub returned an invalid {label}."
        );
        items.extend(page);
    }
    Ok(items)
}

impl<'a> Github<'a> {
    pub fn new(rt: &'a Runtime) -> Result<Self> {
        let cfg = rt
            .settings
            .github
            .as_ref()
            .context("Configure [github] in .loop.toml to use GitHub delivery.")?;
        Ok(Self { rt, cfg })
    }

    pub(crate) fn contents_write_token(&self) -> Result<String> {
        self.write_token(app::AppScope::Contents)?
            .context("Document publication requires the configured GitHub App write token.")
    }

    fn repository(&self) -> Result<Value> {
        verify_origin(&self.rt.root, &self.cfg.repository)?;
        self.get("")
    }

    fn fetch_target(&self) -> Result<String> {
        self.rt.fetch_base(&self.base_sha()?)
    }

    fn list(&self, route: &str, label: &str) -> Result<Vec<Value>> {
        page_items(self.api("GET", route, None, true, false)?, label)
    }

    fn operators(&self, actor: i64) -> Vec<i64> {
        if self.cfg.operators.is_empty() {
            vec![actor]
        } else {
            self.cfg.operators.clone()
        }
    }

    pub fn bind(&self) -> Result<Value> {
        let repo = self.repository()?;
        let user = self.get("/user")?;
        ensure!(
            string(&repo, "full_name")?.eq_ignore_ascii_case(&self.cfg.repository)
                && repo["permissions"]["push"] == true,
            "The authenticated GitHub account needs write access to the configured repository."
        );
        let repo_id =
            positive_id(&repo["id"]).context("GitHub returned an invalid repository ID.")?;
        let actor = positive_id(&user["id"]).context("GitHub returned an invalid account ID.")?;
        let compatible = |existing: &Value| -> Result<()> {
            ensure!(
                existing.is_null()
                    || (existing["repository_id"] == repo_id
                        && existing["actor"] == actor
                        && existing["branch"] == self.cfg.branch),
                "This state directory is bound to another repository, branch, or delivery identity."
            );
            Ok(())
        };
        self.rt.store.read(|db| compatible(&db.meta("binding")?))?;
        let base = self.fetch_target()?;
        self.guard(None)?;
        self.rt.store.write(|db| {
            let existing = db.meta("binding")?;
            compatible(&existing)?;
            let binding = json!({"repository":self.cfg.repository, "repository_id":repo_id, "branch":self.cfg.branch,
                "actor":actor, "operators":self.operators(actor), "created_at":existing["created_at"].as_i64().unwrap_or_else(now)});
            db.set_meta("binding", &binding)?;
            db.set_meta("base", &json!(base))?;
            Ok(binding)
        })
    }

    fn assert_bound(&self, binding: &Value) -> Result<()> {
        let repo = self.repository()?;
        let user = self.get("/user")?;
        self.check_binding(binding, &repo, &user)
    }

    fn check_binding(&self, binding: &Value, repo: &Value, user: &Value) -> Result<()> {
        let actor = positive_id(&user["id"]).context("GitHub returned an invalid account ID.")?;
        ensure!(
            positive_id(&repo["id"]).is_some()
                && repo["id"] == binding["repository_id"]
                && repo["full_name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&self.cfg.repository))
                && binding["repository"] == self.cfg.repository
                && binding["actor"] == actor
                && binding["branch"] == self.cfg.branch,
            "GitHub identity, operators, or repository changed. Check the explicit binding."
        );
        Ok(())
    }

    fn guard(&self, task: Option<&Task>) -> Result<()> {
        self.rt.guard()?;
        if let Some(task) = task {
            self.rt.store.read(|db| {
                let current = db.get(&task.id)?;
                db.require_runnable(&current)?;
                ensure!(&current == task, StaleTask(task.id.clone()));
                Ok(())
            })?;
        }
        self.rt.ensure_running()
    }

    pub(crate) fn sync_delivery(&self, include_logs: bool) -> Result<Value> {
        let store = &self.rt.store;
        store.expire_delivery(self.rt.settings.stall_timeout)?;
        let binding = store.meta("binding")?;
        if binding.is_null() {
            return Ok(json!({"bound":false}));
        }
        self.assert_bound(&binding)?;
        let base = self.fetch_target()?;
        store.set_meta("base", &json!(base))?;
        let mut count = 0;
        for id in store.read(|db| db.task_ids(TaskList::Github))? {
            if self.rt.stopped() {
                break;
            }
            match self.sync_queued(&id, &binding, &base) {
                Ok(checked) => count += i64::from(checked),
                Err(e) if e.is::<StaleTask>() => continue,
                Err(e) => return Err(e),
            }
        }
        let mut result = json!({"bound":true,"base":base,"tasks_checked":count});
        if include_logs {
            result["issue_logs"] = self.sync_issue_logs(&binding)?;
            result["issue_replies"] = self.sync_issue_replies(&binding)?;
        }
        result["robots"] = self.sync_robots(&binding)?;
        Ok(result)
    }

    fn sync_queued(&self, id: &str, binding: &Value, base: &str) -> Result<bool> {
        let store = &self.rt.store;
        let _lock = store.lock(id)?;
        let key = format!("github_retry:{id}");
        let (task, retry, paused) = store.read(|db| {
            let task = db.get(id)?;
            let pending = !db.runnable(&task)? || db.pending_guidance(&task)?;
            Ok((task, db.meta(&key)?, pending))
        })?;
        if paused
            || (task.phase == "blocked" && task.data["block"]["reason"] == "github_action_limit")
            || (retry["revision"] == task.revision
                && retry["phase"] == task.phase
                && retry["next_at"].as_i64().unwrap_or(0) > now())
        {
            return Ok(false);
        }
        if let Err(error) = self.sync_task(&task, binding, base) {
            if error.is::<StaleTask>() || crate::store::is_database_error(&error) {
                return Err(error);
            }
            let current = store.get(id)?;
            if error.is::<crate::usage::TaskBudgetReached>() {
                self.block(&current, "task_budget", &error.to_string())?;
            } else if error.is::<Conflict>() {
                self.block(&current, "remote_conflict", &error.to_string())?;
            } else if !self.rt.stopped() {
                self.retry_failed(&current, &error.to_string())?;
            }
            return Ok(false);
        }
        if !retry.is_null() {
            store.write(|db| db.clear_github_retry(id))?;
        }
        Ok(true)
    }

    fn retry_delay(&self, attempts: i64) -> i64 {
        (self.rt.settings.poll_interval * (1 << attempts.clamp(0, 6))).min(300)
    }

    fn retry_failed(&self, task: &Task, message: &str) -> Result<()> {
        let key = format!("github_retry:{}", task.id);
        let message = redact(message);
        let message = tail(&message, 2400);
        self.rt.store.write(|db| {
            let previous = db.meta(&key)?;
            let count = if previous["phase"] == task.phase && previous["revision"] == task.revision {
                previous["count"].as_i64().unwrap_or(0).saturating_add(1)
            } else { 1 };
            let retry = json!({"message":message, "count":count, "phase":task.phase, "revision":task.revision,
                "next_at":now()+self.retry_delay(count)});
            db.set_meta(&key, &retry)?;
            if count > self.rt.settings.retries && task.phase != "blocked" {
                let fields = json!({"block":{"reason":"github_action_limit", "resume":task.phase, "message":message}});
                db.patch_task(task, "blocked", "github_action_exhausted", fields, retry)?;
            } else { db.event("github_action_failed", retry, Some(task), None)?; }
            Ok(())
        })
    }

    fn record_error(&self, task: &Task, message: &str) -> Result<()> {
        let key = format!("github_error:{}", task.id);
        self.rt.store.write(|db| {
            if db.meta(&key)? != message {
                db.set_meta(&key, &json!(message))?;
                db.event(
                    "github_error",
                    json!({"message":tail(message, 2400)}),
                    Some(task),
                    None,
                )?;
            }
            Ok(())
        })
    }

    fn confirm_effect(&self, key: &str, task: &Task, receipt: Value) -> Result<Value> {
        if !receipt.is_null() {
            self.rt
                .store
                .write(|db| db.effect_confirmed(key, task, &receipt))?;
        }
        Ok(receipt)
    }

    // Recover uncertain creations without starting another remote write.
    fn reconcile_creation(
        &self,
        key: &str,
        task: &Task,
        find: impl FnOnce() -> Result<Value>,
    ) -> Result<Value> {
        let (state, receipt) = self.rt.store.effect(key)?;
        if state.as_deref() == Some("sent") {
            self.confirm_effect(key, task, find()?)
        } else {
            Ok(receipt)
        }
    }

    fn effect(
        &self,
        key: &str,
        task: &Task,
        repeat: bool,
        find: impl FnOnce() -> Result<Value>,
        send: impl FnOnce() -> Result<Value>,
    ) -> Result<Value> {
        let store = &self.rt.store;
        self.guard(Some(task))?;
        let (state, receipt) = store.effect(key)?;
        if state.as_deref() == Some("confirmed") {
            return Ok(receipt);
        }
        let observed = find()?;
        if !observed.is_null() {
            return self.confirm_effect(key, task, observed);
        }
        if state.as_deref() == Some("sent") && !repeat {
            self.record_error(
                task,
                &format!("Waiting to reconcile uncertain GitHub operation {key}."),
            )?;
            return Ok(Value::Null);
        }
        self.guard(Some(task))?;
        let inserted = store.write(|db| db.effect_started(key, task))?;
        if !repeat && !inserted {
            // A concurrent caller recorded its intent after our lookup.
            return store.read(|db| Ok(db.effect(key)?.1));
        }
        if let Err(error) = self.guard(Some(task)) {
            if inserted {
                store.write(|db| db.clear_effect(key, task))?;
            }
            return Err(error);
        }
        let sent = match send() {
            Ok(sent) => sent,
            Err(error) => {
                if inserted
                    && matches!(
                        api::status(&error),
                        Some(400 | 401 | 403 | 404 | 405 | 409 | 422)
                    )
                {
                    store.write(|db| db.clear_effect(key, task))?;
                }
                return Err(error);
            }
        };
        self.confirm_effect(key, task, sent)
    }

    fn block(&self, task: &Task, reason: &str, message: &str) -> Result<()> {
        let block = &task.data["block"];
        if task.terminal() || (task.phase == "blocked" && block["reason"] == reason) {
            return Ok(());
        }
        let pause = json!({"reason":reason,"message":message,"resume":block["resume"].as_str().unwrap_or(&task.phase)});
        self.rt.store.update(&task.id, |db| {
            db.patch_task(
                task,
                "blocked",
                reason,
                json!({"block":pause}),
                json!({"message":message}),
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch;

    use std::{fs, path::Path};

    fn fixture(root: &Path) -> Result<Runtime> {
        crate::test_support::local_runtime(
            root,
            r#"
[project]
allowed_paths = ["src/**"]
auto_paths = ["src/**"]
[checks.test]
argv = ["true"]
[github]
repository = "test/fixture"
branch = "main"
workflow = ".github/workflows/test.yml"
required_job = "test"
issue_labels = ["status:draft", "To WCG"]
operator_ids = [123]
"#,
        )
    }

    fn spec() -> Value {
        json!({"title":"Fix import", "objective":"Contact @owner.\r\n## Constraints\n<!-- PI-LOOP:ignored -->",
            "constraints":"Preserve existing reports.", "acceptance_criteria":"The import succeeds."})
    }

    fn put(root: &Path, file: &str, value: Value) -> Result<()> {
        Ok(fs::write(root.join(file), serde_json::to_vec(&value)?)?)
    }

    fn with_gh(test: &str, run: impl FnOnce(&mut Runtime) -> Result<()>) -> Result<()> {
        let scripts = &[
            (
                "git",
                r#"#!/bin/sh
case " $* " in
  *' remote get-url '*) echo 'git@github.com:test/fixture.git' ;;
  *' rev-parse --verify '*) echo 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' ;;
  *) exit 1 ;;
esac
"#,
            ),
            (
                "gh",
                r#"#!/bin/sh
set -eu
method=GET
route=
while [ "$#" -gt 0 ]; do
  case "$1" in --method) shift; method=$1 ;; /user|/repos/*|graphql) route=$1 ;; esac
  shift
done
case "$method $route" in
  'GET /repos/test/fixture') echo '{"id":17,"full_name":"Test/Fixture","permissions":{"push":true}}' ;;
  'GET /user') echo '{"id":123}' ;;
  'GET /repos/test/fixture/branches/main') echo '{"commit":{"sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}' ;;
  'GET /repos/test/fixture/branches/main/protection') echo 'HTTP 403' >&2; exit 1 ;;
  'GET /repos/test/fixture/issues/comments?'*) touch unexpected-issue-intake; exit 1 ;;
  'GET /repos/test/fixture/issues?state='*) /bin/cat issue-pages ;;
  'POST graphql')
    case "$(/bin/cat)" in *'"id":"P"'*) echo 'unexpected lookup of unbound plan' >&2; exit 1 ;; esac
    if [ -f revoked ]; then /bin/mv revoked .loop.toml; fi
    /bin/cat node ;;
  'GET /repos/test/fixture/code-scanning/alerts?'*) /bin/cat alerts ;;
  'GET /repos/test/fixture/labels?per_page=100') /bin/cat label-pages ;;
  'GET /repos/test/fixture/issues/1/comments?'*) /bin/cat comments ;;
  'GET /repos/test/fixture/issues/1') /bin/cat issue ;;
  'POST /repos/test/fixture/issues') /bin/cat > issue-request; printf . >> issue-posts; echo 'reply lost' >&2; exit 1 ;;
  'POST /repos/test/fixture/issues/1/comments')
    /bin/cat > log-request; printf . >> log-posts
    if [ -f lose-log ]; then echo 'reply lost' >&2; exit 1; fi
    if [ -f log-receipt ]; then /bin/cat log-receipt; else /usr/bin/sed 's/^{/{"id":42,"user":{"id":123},/' log-request; fi ;;
  'PATCH /repos/test/fixture/issues/comments/41')
    /bin/cat > log-request; printf . >> log-edits
    if [ -f log-receipt ]; then /bin/cat log-receipt; else /usr/bin/sed 's/^{/{"id":41,"user":{"id":123},/' log-request; fi ;;
  'POST /repos/test/fixture/pulls') /bin/cat >/dev/null; echo 'HTTP 422' >&2; exit 1 ;;
  *) echo "Unexpected fake request $method $route" >&2; exit 1 ;;
esac
"#,
            ),
        ];
        crate::test_support::with_tools(&format!("github::tests::{test}"), scripts, false, |root| {
            run(&mut fixture(root)?)
        })
    }

    fn configure_dispatch(rt: &mut Runtime, bindings: &str) -> Result<()> {
        // Make the snapshots distinguishable from the shared unit test fixtures.
        for (name, yaml) in [
            (
                "development",
                include_str!("../../tests/fixtures/workflows/development.yaml"),
            ),
            (
                "brainstorming",
                include_str!("../../tests/fixtures/workflows/brainstorming.yaml"),
            ),
        ] {
            fs::write(
                rt.root.join(format!("{name}.yaml")),
                yaml.replacen("name: ", "name: fixture-", 1),
            )?;
        }
        let path = rt.root.join(".loop.toml");
        let base = fs::read_to_string(&path)?;
        fs::write(
            path,
            format!(
                "{base}\ndispatch_label='dispatch'\nplan_category_id='CAT'\npropose_security_fixes=true\n{bindings}"
            ),
        )?;
        rt.settings = crate::settings::Settings::load(&rt.root, &rt.state_home)?;
        Ok(())
    }

    #[test]
    fn unbound_robots_skip_intake_even_with_workflow_files_present() -> Result<()> {
        with_gh(
            "unbound_robots_skip_intake_even_with_workflow_files_present",
            |rt| {
                configure_dispatch(rt, "")?;
                let gh = Github::new(rt)?;
                let binding = gh.bind()?;
                // No Issues, Discussions or alert pages are provided by the fake server.
                let result = gh.sync_robots(&binding)?;
                assert_eq!(result["ok"], true, "{result}");
                assert_eq!(result["dispatch"]["admitted"], json!([]));
                assert_eq!(result["discussion_plans"]["admitted"], json!([]));
                assert_eq!(result["security"], json!({"proposal":null}));
                assert!(rt.store.meta("security_scan_after")?.is_null());
                assert!(rt.store.meta("dispatch_page:17:dispatch")?.is_null());
                assert_eq!(
                    rt.store
                        .read(|db| Ok(db.scalar::<i64>("SELECT count(*) FROM tasks", [])?))?,
                    0
                );
                Ok(())
            },
        )
    }

    #[test]
    fn unbound_plan_does_not_consume_issue_or_block_a_later_run() -> Result<()> {
        with_gh(
            "unbound_plan_does_not_consume_issue_or_block_a_later_run",
            |rt| {
                configure_dispatch(rt, "[workflows]\ngithub_run='development.yaml'")?;
                let gh = Github::new(rt)?;
                let binding = gh.bind()?;
                let issue = json!({"id":11,"number":1,"state":"open","assignees":[],"labels":[{"name":"dispatch"}]});
                put(&rt.root, "issue-pages", json!([issue]))?;
                put(&rt.root, "issue", issue)?;
                let body = "/pi-run Check the import";
                let run = json!({"id":22,"node_id":"C","user":{"id":123,"type":"User"},
                "created_at":"now","updated_at":"now","body":body});
                let plan = patch(&run, json!({"id":21,"node_id":"P","body":"/plan First"}));
                put(&rt.root, "comments", json!([[plan, run]]))?;
                put(
                    &rt.root,
                    "node",
                    json!({"data":{"node":{"id":"C","author":{"__typename":"User","databaseId":123},"lastEditedAt":null,
                "issue":{"number":1,"repository":{"databaseId":17}},"body":body}}}),
                )?;
                put(&rt.root, "alerts", json!([[]]))?;
                let config = fs::read_to_string(rt.root.join(".loop.toml"))?;
                fs::write(
                    rt.root.join("revoked"),
                    config.replace("github_run='development.yaml'", ""),
                )?;
                // The fake GraphQL read revokes the trigger after the Issue page was fetched.
                assert_eq!(
                    gh.dispatch_issues(&binding, "dispatch")?["admitted"],
                    json!([])
                );
                assert!(!rt.root.join("revoked").exists());
                fs::write(rt.root.join(".loop.toml"), config)?;
                let result = gh.sync_robots(&binding)?;
                assert_eq!(result["ok"], true, "{result}");
                assert_eq!(result["discussion_plans"]["admitted"], json!([]));
                let task = rt.store.get(
                    result["dispatch"]["admitted"][0]
                        .as_str()
                        .context("Missing run")?,
                )?;
                assert_eq!(task.issue, Some(1));
                assert_eq!(
                    task.data["agent_workflow"],
                    crate::workflow::config::load(&rt.root.join("development.yaml"))?
                );
                assert_eq!(
                    gh.dispatch_issues(&binding, "dispatch")?["admitted"],
                    json!([])
                );
                assert_eq!(
                    rt.store
                        .task_events(&task, "github_dispatch_admitted", 2)?
                        .len(),
                    1
                );
                Ok(())
            },
        )
    }

    #[test]
    fn plan_only_discussion_replay_keeps_the_admitted_snapshot() -> Result<()> {
        with_gh(
            "plan_only_discussion_replay_keeps_the_admitted_snapshot",
            |rt| {
                configure_dispatch(rt, "[workflows]\ngithub_plan='brainstorming.yaml'")?;
                let gh = Github::new(rt)?;
                let binding = gh.bind()?;
                put(&rt.root, "issue-pages", json!([]))?;
                let mut page = json!({"data":{"repository":{"databaseId":17,"discussions":{
                "pageInfo":{"hasNextPage":false},"nodes":[{"id":"D","number":3,"lastEditedAt":null,
                "author":{"__typename":"User","databaseId":123},"closed":false,"locked":false,
                "category":{"id":"CAT"},"body":"/plan Check the design"}]}}}});
                // The first receipt lookup is unavailable. A retry can recover it after a template edit.
                put(&rt.root, "node", page.clone())?;
                let first = gh.sync_robots(&binding)?;
                assert_eq!(first["security"], json!({"proposal":null}));
                let plan = rt.store.get(
                    first["discussion_plans"]["admitted"][0]
                        .as_str()
                        .context("Missing Discussion task")?,
                )?;
                assert_eq!(first["discussion_plans"]["deferred"][0]["task"], plan.id);
                let path = rt.root.join("brainstorming.yaml");
                assert_eq!(
                    plan.data["agent_workflow"],
                    crate::workflow::config::load(&path)?
                );
                fs::write(
                    &path,
                    fs::read_to_string(&path)?.replace("fixture-brainstorming", "new-template"),
                )?;
                assert_ne!(
                    plan.data["agent_workflow"],
                    crate::workflow::config::load(&path)?
                );
                let body = format!(
                    "orbita 已登记研究议题 `{}`。\n\n<!-- pi-loop:dispatch:17:{} -->",
                    plan.id, plan.id
                );
                page["data"]["node"] = json!({"comments":{"nodes":[{"id":"R","discussion":{"id":"D"},
                "author":{"databaseId":123},"body":body}],"pageInfo":{"hasNextPage":false}}});
                put(&rt.root, "node", page)?;
                let retry = gh.sync_robots(&binding)?;
                assert_eq!(retry["ok"], true, "{retry}");
                assert_eq!(retry["discussion_plans"]["admitted"], json!([]));
                assert_eq!(
                    rt.store.get(&plan.id)?.data["agent_workflow"],
                    plan.data["agent_workflow"]
                );
                Ok(())
            },
        )
    }

    #[test]
    fn scan_rejects_a_workflow_without_the_required_checks() -> Result<()> {
        with_gh(
            "scan_rejects_a_workflow_without_the_required_checks",
            |rt| {
                configure_dispatch(rt, "[workflows]\ngithub_run='brainstorming.yaml'")?;
                let gh = Github::new(rt)?;
                let binding = gh.bind()?;
                put(
                    &rt.root,
                    "alerts",
                    json!([[{"number":7,"state":"open","rule":{"id":"rule"},
                "most_recent_instance":{"ref":"refs/heads/main","location":{"path":"src/lib.rs"}}}]]),
                )?;
                let error = gh.propose_security_fix(&binding).unwrap_err();
                assert!(
                    error.to_string().contains("does not match task mode"),
                    "{error:#}"
                );
                assert!(rt.store.meta("security_scan_after")?.is_null());
                assert_eq!(
                    rt.store
                        .read(|db| Ok(db.scalar::<i64>("SELECT count(*) FROM tasks", [])?))?,
                    0
                );
                Ok(())
            },
        )
    }

    #[test]
    fn verified_dispatch_and_scans_freeze_their_workflows() -> Result<()> {
        use crate::store::TaskMode::{Brainstorming, Development};
        with_gh("verified_dispatch_and_scans_freeze_their_workflows", |rt| {
            configure_dispatch(
                rt,
                "[workflows]\ngithub_plan='brainstorming.yaml'\ngithub_run='development.yaml'",
            )?;
            let gh = Github::new(rt)?;
            let binding = gh.bind()?;
            let issue = json!({"id":11,"number":1,"state":"open","assignees":[],"labels":[{"name":"dispatch"}]});
            put(&rt.root, "issue-pages", json!([issue]))?;
            put(&rt.root, "issue", issue)?;
            let body = "/pi-plan Check the design";
            put(
                &rt.root,
                "comments",
                json!([[{"id":21,"node_id":"C","user":{"id":123,"type":"User"},
                "created_at":"now","updated_at":"now","body":body}]]),
            )?;
            let mut node = json!({"id":"C","author":{"__typename":"User","databaseId":123},"lastEditedAt":null,
                "issue":{"number":1,"repository":{"databaseId":17}},"body":"/pi-run changed"});
            put(&rt.root, "node", json!({"data":{"node":node}}))?;
            assert_eq!(
                gh.dispatch_issues(&binding, "dispatch")?["admitted"],
                json!([])
            );
            node["body"] = json!(body);
            put(&rt.root, "node", json!({"data":{"node":node}}))?;
            let dispatched = gh.dispatch_issues(&binding, "dispatch")?;
            let plan = rt
                .store
                .get(dispatched["admitted"][0].as_str().context("Missing plan")?)?;
            assert_eq!(plan.mode, Brainstorming);
            assert_eq!(
                plan.data["agent_workflow"],
                crate::workflow::config::load(&rt.root.join("brainstorming.yaml"))?
            );
            put(
                &rt.root,
                "alerts",
                json!([[
                    {"number":4,"state":"closed","most_recent_instance":{"ref":"refs/heads/main","location":{"path":"src/lib.rs"}}},
                    {"number":5,"state":"open","most_recent_instance":{"ref":"refs/heads/other","location":{"path":"src/lib.rs"}}},
                    {"number":6,"state":"open","most_recent_instance":{"ref":"refs/heads/main","location":{"path":"other/lib.rs"}}},
                    {"number":7,"state":"open","rule":{"id":"rule"},
                     "most_recent_instance":{"ref":"refs/heads/main","location":{"path":"src/lib.rs"}}}
                ]]),
            )?;
            let proposal = gh.propose_security_fix(&binding)?;
            let scan = rt.store.get(string(&proposal, "proposal")?)?;
            assert_eq!(scan.mode, Development);
            assert_eq!(scan.source, "scout");
            assert_eq!(scan.data["scan_alert"], 7);
            assert_eq!(scan.data["scout_paths"], json!(["src/lib.rs"]));
            assert!(gh.propose_security_fix(&binding)?["next_at"].is_i64());
            assert_eq!(
                scan.data["agent_workflow"],
                crate::workflow::config::load(&rt.root.join("development.yaml"))?
            );
            assert_eq!(
                scan.pending_decision().context("Missing approval")?["kind"],
                "scout"
            );
            Ok(())
        })
    }

    #[test]
    fn lost_issue_and_log_replies() -> Result<()> {
        with_gh("lost_issue_and_log_replies", |rt| {
            let gh = Github::new(rt)?;
            let (root, store) = (&rt.root, &rt.store);
            let binding = gh.bind()?;
            let task = store.write(|db| {
                db.add_local(
                    &spec(),
                    json!({"issue_labels":["area:cli/tui","bug","P2","to wcg"]}),
                )
            })?;
            let key = format!("{}:issue", task.id);
            let log_key = format!("issue_log:{}", task.id);
            assert!(
                gh.effect(
                    "rejected",
                    &task,
                    false,
                    || Ok(Value::Null),
                    || gh.write("POST", "/pulls", &json!({}))
                )
                .is_err()
            );
            assert!(store.effect("rejected")?.0.is_none());
            put(root, "issue-pages", json!([[]]))?;
            let mut label_pages = json!([
                [{"name":"status:draft"},{"name":"To WCG"}],
                [{"name":"area:cli/tui"},{"name":"bug"}]
            ]);
            put(root, "label-pages", label_pages.clone())?;
            let error = gh.ensure_issue(&task, &binding).unwrap_err();
            assert!(error.to_string().contains("missing in test/fixture: P2"));
            assert!(store.effect(&key)?.0.is_none());
            assert!(!root.join("issue-posts").exists());
            label_pages[1]
                .as_array_mut()
                .unwrap()
                .push(json!({"name":"P2"}));
            put(root, "label-pages", label_pages)?;
            gh.sync_delivery(true)?;
            assert!(!root.join("unexpected-issue-intake").exists());
            assert_eq!(store.effect(&key)?, (Some("sent".into()), Value::Null));
            assert!(store.get(&task.id)?.issue.is_none());
            let request: Value = serde_json::from_slice(&fs::read(root.join("issue-request"))?)?;
            assert_eq!(
                request["labels"],
                json!(["status:draft", "To WCG", "area:cli/tui", "bug", "P2"])
            );
            let mut issue = patch(
                &request,
                json!({"number":1,"state":"open","user":{"id":123}}),
            );
            issue["body"] = json!(format!(
                "Edited externally\n\n{}",
                marker_for(&binding, &task)
            ));
            issue["state"] = json!("closed");
            put(root, "issue-pages", json!([[issue]]))?;
            put(root, "comments", json!([[]]))?;
            // Both a failed log write and remote Issue edits leave the task's spec and phase alone.
            fs::write(root.join("lose-log"), "")?;
            store.set_meta(&log_key, &json!({}))?;
            assert_eq!(gh.sync_issue_logs(&binding)?["deferred"], 1);
            let linked = store.get(&task.id)?;
            assert_eq!(linked.issue, Some(1));
            assert_eq!(
                (linked.revision, linked.phase, linked.spec),
                (task.revision, task.phase, task.spec)
            );
            assert_eq!(fs::read(root.join("issue-posts"))?, b".");
            let post: Value = serde_json::from_slice(&fs::read(root.join("log-request"))?)?;
            put(
                root,
                "comments",
                json!([[patch(&post, json!({"id":41,"user":{"id":123}}))]]),
            )?;
            store.set_meta(&log_key, &json!({}))?;
            assert_eq!(gh.sync_issue_logs(&binding)?["confirmed"], 1);
            assert_eq!(fs::read(root.join("log-posts"))?, b".");
            Ok(())
        })
    }

    #[test]
    fn terminal_creation_summarizes_backlog() -> Result<()> {
        with_gh("terminal_creation_summarizes_backlog", |rt| {
            let gh = Github::new(rt)?;
            let binding = gh.bind()?;
            let spec = crate::settings::spec_from_text("Fix import")?;
            let task = rt.store.write(|db| db.add_local(&spec, json!({})))?;
            rt.store.write(|db| {
                db.effect_started(&format!("{}:issue", task.id), &task)?;
                for _ in 0..48 {
                    db.event(
                        "pi_trace",
                        json!({"message":"private trace"}),
                        Some(&task),
                        None,
                    )?;
                    db.event(
                        "action_failed",
                        json!({"message":"private diagnostic","phase":"implement"}),
                        Some(&task),
                        None,
                    )?;
                }
                db.test_transition(
                    &task,
                    "cancelled",
                    "task_cancelled",
                    Value::Null,
                    Value::Null,
                )?;
                Ok(())
            })?;
            put(
                &rt.root,
                "issue-pages",
                json!([[{"number":1,"user":{"id":123},"body":marker_for(&binding,&task)}]]),
            )?;
            put(&rt.root, "comments", json!([[]]))?;
            let log_key = format!("issue_log:{}", task.id);
            let untouched = rt.store.write(|db| {
                let other = db.add_description("Cancelled before Issue creation")?;
                db.test_transition(
                    &other,
                    "cancelled",
                    "task_cancelled",
                    Value::Null,
                    Value::Null,
                )
            })?;
            put(&rt.root, "log-receipt", json!({"id":42}))?;
            assert_eq!(gh.sync_issue_logs(&binding)?["deferred"], 1);
            let untouched_key = format!("{}:issue", untouched.id);
            assert!(rt.store.effect(&untouched_key)?.0.is_none());
            assert!(rt.store.get(&untouched.id)?.issue.is_none());
            let post: Value = serde_json::from_slice(&fs::read(rt.root.join("log-request"))?)?;
            let expected = patch(&post, json!({"id":41,"user":{"id":123}}));
            let marker = string(&post, "body")?.lines().last().unwrap();
            let old = patch(&expected, json!({"body":format!("正在处理。\n\n{marker}")}));
            put(&rt.root, "comments", json!([[old]]))?;
            for invalid in [
                patch(&expected, json!({"id":42})),
                patch(&expected, json!({"user":{"id":555}})),
                old,
            ] {
                put(&rt.root, "log-receipt", invalid)?;
                let progress = rt.store.meta(&log_key)?;
                assert!(progress["summary"].is_null() && progress["complete"] != true);
                rt.store
                    .set_meta(&log_key, &patch(&progress, json!({"next_at":0})))?;
                assert_eq!(gh.sync_issue_logs(&binding)?["deferred"], 1);
            }
            fs::remove_file(rt.root.join("log-receipt"))?;
            rt.store.set_meta(&log_key, &json!({}))?;
            assert_eq!(
                gh.sync_issue_logs(&binding)?,
                json!({"confirmed":1,"deferred":0})
            );
            assert_eq!(fs::read(rt.root.join("log-posts"))?, b".");
            assert_eq!(fs::read(rt.root.join("log-edits"))?, b"....");
            let post: Value = serde_json::from_slice(&fs::read(rt.root.join("log-request"))?)?;
            assert_eq!(
                string(&post, "body")?.split("\n\n<!--").next(),
                Some("**Fix import**\n\n已取消。")
            );
            assert_eq!(rt.store.get(&task.id)?.issue, Some(1));
            assert_eq!(
                gh.sync_issue_logs(&binding)?,
                json!({"confirmed":0,"deferred":0})
            );
            assert!(!rt.root.join("issue-posts").exists());
            Ok(())
        })
    }

    fn remove_workflow(db: &crate::store::Db<'_>, task: &Task) -> Result<()> {
        db.execute(
            "UPDATE tasks SET data=json_remove(data,'$.agent_workflow','$.agent_workflow_digest') WHERE id=?",
            [&task.id],
        )?;
        Ok(())
    }

    #[test]
    fn unbound_history_does_not_publish_or_starve_current_issue_updates() -> Result<()> {
        with_gh(
            "unbound_history_does_not_publish_or_starve_current_issue_updates",
            |rt| {
                let gh = Github::new(rt)?;
                let binding = gh.bind()?;
                put(&rt.root, "comments", json!([[]]))?;
                let (old, current) = rt.store.write(|db| {
                    let old = db.add_description("Old issue")?;
                    let old = db.attach_issue(&old.id, 2, "old")?;
                    for _ in 0..4 {
                        db.event(
                            "decision_answered",
                            json!({"issue_ack":true}),
                            Some(&old),
                            None,
                        )?;
                    }
                    remove_workflow(db, &old)?;
                    let current = db.add_description("Current issue")?;
                    let current = db.attach_issue(&current.id, 1, "current")?;
                    db.event(
                        "decision_answered",
                        json!({"issue_ack":true}),
                        Some(&current),
                        None,
                    )?;
                    Ok((old, current))
                })?;
                assert_eq!(
                    gh.sync_issue_logs(&binding)?,
                    json!({"confirmed":1,"deferred":0})
                );
                assert_eq!(
                    gh.sync_issue_replies(&binding)?,
                    json!({"confirmed":1,"deferred":0})
                );
                assert!(rt.store.meta(&format!("issue_log:{}", old.id))?.is_null());
                assert_eq!(fs::read(rt.root.join("log-posts"))?, b"..");
                assert!(fs::read_to_string(rt.root.join("log-request"))?.contains(&current.id));
                Ok(())
            },
        )
    }

    #[test]
    fn missing_workflow_cannot_start_a_write() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let rt = fixture(&temp.path().canonicalize()?)?;
        let gh = Github::new(&rt)?;
        let task = rt.store.write(|db| {
            let task = db.add_local(&spec(), json!({}))?;
            remove_workflow(db, &task)?;
            Ok(task)
        })?;
        for observed in [&task, &rt.store.get(&task.id)?] {
            let error = gh
                .effect(
                    "unbound",
                    observed,
                    false,
                    || panic!("unbound task looked up a GitHub receipt"),
                    || panic!("unbound task sent a GitHub request"),
                )
                .unwrap_err();
            assert!(error.to_string().contains("agent_workflow"), "{error:#}");
            assert!(rt.store.effect("unbound")?.0.is_none());
        }
        Ok(())
    }

    #[test]
    fn stale_observation_cannot_start_a_write() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let rt = fixture(&temp.path().canonicalize()?)?;
        let gh = Github::new(&rt)?;
        let task = rt.store.write(|db| db.add_local(&spec(), json!({})))?;
        let error = gh
            .effect(
                "stale",
                &task,
                false,
                || {
                    rt.store
                        .update(&task.id, |db| db.revise(&task, &spec(), None))?;
                    Ok(Value::Null)
                },
                || panic!("stale request sent"),
            )
            .unwrap_err();
        assert!(error.is::<StaleTask>());
        assert!(rt.store.read(|db| db.pending_effects())?.is_empty());
        Ok(())
    }
}
