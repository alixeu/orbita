use std::fmt;
use std::process::{Command, Output};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};

use super::{AppScope, Github, page_items};
use crate::process::{run, text};
use crate::settings::{GitHubSettings, commit_sha};
use crate::{string, tail};

const TIMEOUT: Duration = Duration::from_secs(40);
static HTTP_STATUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bHTTP (\d{3})\b").unwrap());

#[derive(Debug)]
pub(super) struct GitHubError {
    pub status: Option<u16>,
    message: String,
}

impl fmt::Display for GitHubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GitHubError {}

pub(super) fn status(error: &anyhow::Error) -> Option<u16> {
    error.downcast_ref::<GitHubError>()?.status
}

fn api_response(method: &str, path: &str, output: Output, missing: bool) -> Result<Value> {
    if !output.status.success() {
        let message = crate::process::diagnostic(&output);
        // A conflicting code in gh's diagnostic leaves the outcome of a write uncertain.
        let mut codes = HTTP_STATUS
            .captures_iter(&message)
            .filter_map(|cap| cap[1].parse::<u16>().ok());
        let code = codes
            .next()
            .filter(|code| codes.all(|other| other == *code));
        if missing && code == Some(404) {
            return Ok(Value::Null);
        }
        let details = if code == Some(422) {
            serde_json::from_slice::<Value>(&output.stdout)
                .ok()
                .and_then(|body| {
                    let errors = body["errors"].as_array()?;
                    Some(
                        errors
                            .iter()
                            .filter_map(|error| error["message"].as_str())
                            .take(3)
                            .collect::<Vec<_>>()
                            .join("; "),
                    )
                })
                .filter(|details| !details.is_empty())
        } else {
            None
        };
        let message = match details {
            Some(details) => format!("{message}\n{}", crate::redact(tail(&details, 500))),
            None => message,
        };
        return Err(GitHubError {
            status: code,
            message: format!("GitHub {method} {path}: {}", tail(&message, 1400)),
        }
        .into());
    }
    if output.stdout.trim_ascii().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("GitHub {method} {path} returned invalid JSON."))
}

pub(super) fn valid_bearer(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(super) fn bearer_request(
    method: &str,
    path: &str,
    token: &str,
    payload: Option<&Value>,
) -> Result<(Command, String)> {
    ensure!(valid_bearer(token), "Invalid GitHub API credential.");
    let mut curl = Command::new(if cfg!(test) { "curl" } else { "/usr/bin/curl" });
    configure_curl(&mut curl, method, "application/json");
    curl.args(["--url", &format!("https://api.github.com{path}")]);
    Ok((curl, auth_config(token, payload)?))
}

// Keep credentials and JSON out of process arguments. Callers validate their token first.
pub(crate) fn auth_config(token: &str, payload: Option<&Value>) -> Result<String> {
    let header = format!("Authorization: Bearer {token}");
    let mut config = format!("header = {}\n", serde_json::to_string(&header)?);
    if let Some(payload) = payload {
        config.push_str(&format!(
            "data-raw = {}\n",
            serde_json::to_string(&payload.to_string())?
        ));
    }
    Ok(config)
}

pub(super) fn configure_curl(curl: &mut Command, method: &str, content_type: &str) {
    curl.args([
        "--disable",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--request",
        method,
        "--header",
        "Accept: application/vnd.github+json",
        "--header",
        "X-GitHub-Api-Version: 2022-11-28",
        "--header",
        &format!("Content-Type: {content_type}"),
        "--config",
        "-",
    ]);
}

fn segment(value: &str) -> String {
    form_urlencoded::byte_serialize(value.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

fn graphql_result(reply: Value) -> Result<Value> {
    ensure!(
        reply["errors"].is_null() && reply["data"].is_object(),
        "GitHub GraphQL request was not confirmed: {}",
        crate::redact(tail(
            reply["errors"][0]["message"].as_str().unwrap_or_default(),
            300
        ))
    );
    Ok(reply["data"].clone())
}

// The read operations use the same GET transport for ordinary, paginated and optional resources.
type Get<'a> = dyn Fn(&str, bool, bool) -> Result<Value> + 'a;

impl Github<'_> {
    pub(super) fn graphql_data(&self, query: &str, variables: Value) -> Result<Value> {
        graphql_result(self.api(
            "POST",
            "graphql",
            Some(&json!({"query":query,"variables":variables})),
            false,
            false,
        )?)
    }

    pub(super) fn graphql_with_writer(
        &self,
        scope: AppScope,
        query: &str,
        variables: Value,
    ) -> Result<Value> {
        graphql_result(self.write_scoped(
            scope,
            "POST",
            "graphql",
            &json!({"query":query,"variables":variables}),
        )?)
    }

    pub(super) fn graphql_with_token(
        &self,
        token: &str,
        query: &str,
        variables: Value,
    ) -> Result<Value> {
        graphql_result(self.bearer_api(
            "POST",
            "/graphql",
            token,
            Some(&json!({"query":query,"variables":variables})),
        )?)
    }

    pub(super) fn bearer_api(
        &self,
        method: &str,
        path: &str,
        token: &str,
        payload: Option<&Value>,
    ) -> Result<Value> {
        let (mut curl, config) = bearer_request(method, path, token, payload)?;
        curl.current_dir(&self.rt.root)
            .args(["--write-out", "\n%{http_code}"]);
        let output = run(
            &mut curl,
            Some(config.as_bytes()),
            TIMEOUT,
            12_000_000,
            Some(&self.rt.stop),
        )?;
        ensure!(
            output.status.success(),
            "GitHub {method} {path}: {}",
            tail(
                &crate::process::diagnostic(&output).replace(token, "[redacted]"),
                1400
            ),
        );
        let offset = output
            .stdout
            .iter()
            .rposition(|&byte| byte == b'\n')
            .context("Missing GitHub HTTP status.")?;
        let (body, status) = output.stdout.split_at(offset);
        let status: u16 = std::str::from_utf8(&status[1..])?.parse()?;
        let reply = serde_json::from_slice::<Value>(body);
        if !(200..300).contains(&status) {
            let message = reply
                .as_ref()
                .ok()
                .and_then(|body| body["message"].as_str())
                .unwrap_or("Request rejected")
                .replace(token, "[redacted]");
            return Err(GitHubError {
                status: Some(status),
                message: format!(
                    "GitHub {method} {path} (HTTP {status}): {}",
                    tail(&crate::redact(&message), 1400),
                ),
            }
            .into());
        }
        reply.with_context(|| format!("GitHub {method} {path} returned invalid JSON."))
    }

    pub(super) fn api(
        &self,
        method: &str,
        route: &str,
        payload: Option<&Value>,
        pages: bool,
        missing: bool,
    ) -> Result<Value> {
        let path = if matches!(route, "/user" | "graphql") {
            route.to_owned()
        } else {
            format!("/repos/{}{route}", self.cfg.repository)
        };
        self.api_path(method, &path, payload, pages, missing, None)
    }

    pub(super) fn api_path(
        &self,
        method: &str,
        path: &str,
        payload: Option<&Value>,
        pages: bool,
        missing: bool,
        token: Option<&str>,
    ) -> Result<Value> {
        let mut command = Command::new("gh");
        if let Some(token) = token {
            command.env("GH_TOKEN", token).env_remove("GH_DEBUG");
        }
        command.current_dir(&self.rt.root).args([
            "api",
            "--hostname",
            "github.com",
            "--method",
            method,
            "-H",
            "X-GitHub-Api-Version: 2022-11-28",
            path,
        ]);
        if pages {
            command.args(["--paginate", "--slurp"]);
        }
        let input = payload.map(serde_json::to_vec).transpose()?;
        if input.is_some() {
            command.args(["--input", "-"]);
        }
        let output = run(
            &mut command,
            input.as_deref(),
            TIMEOUT,
            12_000_000,
            Some(&self.rt.stop),
        )?;
        api_response(method, path, output, missing)
    }

    pub(super) fn get(&self, route: &str) -> Result<Value> {
        self.api("GET", route, None, false, false)
    }

    pub(super) fn issue(&self, number: i64) -> Result<Value> {
        self.api("GET", &format!("/issues/{number}"), None, false, true)
    }

    pub(super) fn write(&self, method: &str, route: &str, payload: &Value) -> Result<Value> {
        let scope = if route == "/issues" || route.starts_with("/issues/") {
            AppScope::Issues
        } else if route.starts_with("/pulls/") && route.ends_with("/merge") {
            AppScope::Contents
        } else {
            ensure!(
                route == "/pulls" || route.starts_with("/pulls/"),
                "No write scope is defined for {route}."
            );
            AppScope::Pulls
        };
        self.write_scoped(scope, method, route, payload)
    }

    fn write_scoped(
        &self,
        scope: AppScope,
        method: &str,
        route: &str,
        payload: &Value,
    ) -> Result<Value> {
        let Some(token) = self.write_token(scope)? else {
            return self.api(method, route, Some(payload), false, false);
        };
        let path = if route == "graphql" {
            route.to_owned()
        } else {
            format!("/repos/{}{route}", self.cfg.repository)
        };
        let result = self.api_path(method, &path, Some(payload), false, false, Some(&token));
        if result.as_ref().err().and_then(status) == Some(401) {
            self.rt.app_tokens.lock().unwrap().remove(&scope);
        }
        result
    }

    fn reader(&self) -> impl Fn(&str, bool, bool) -> Result<Value> + '_ {
        |route, pages, missing| self.api("GET", route, None, pages, missing)
    }

    pub(super) fn base_sha(&self) -> Result<String> {
        let path = format!("/branches/{}", segment(&self.cfg.branch));
        let branch = self.get(&path)?;
        let sha = commit_sha(&branch["commit"]["sha"])
            .context("GitHub returned an invalid target commit.")?;
        Ok(sha.to_owned())
    }

    pub(super) fn merge_rules(&self, base: &str) -> Result<Value> {
        branch_rules(self.cfg, base, &self.reader())
    }

    pub(super) fn ci(&self, pull: &Value, head: &str, repo_id: i64) -> Result<Value> {
        if self.cfg.ci_source == "status" {
            let path = format!("/commits/{}/statuses?per_page=100", segment(head));
            let pages = self.api("GET", &path, None, true, false)?;
            return commit_status(self.cfg, head, pages);
        }
        workflow_ci(self.cfg, pull, head, repo_id, &self.reader())
    }

    pub(super) fn failed_logs(&self, receipt: &Value) -> String {
        if receipt["source"] == "status" {
            return receipt["description"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
        }
        let (Some(id), Some(attempt)) = (receipt["id"].as_i64(), receipt["run_attempt"].as_i64())
        else {
            return "Invalid GitHub Actions run or attempt in CI receipt.".to_owned();
        };
        let mut command = Command::new("gh");
        command.current_dir(&self.rt.root).args([
            "run",
            "view",
            &id.to_string(),
            "--repo",
            &self.cfg.repository,
            "--attempt",
            &attempt.to_string(),
            "--log-failed",
        ]);
        match run(&mut command, None, TIMEOUT, 3_000_000, Some(&self.rt.stop)) {
            Ok(output) => {
                let bytes = if output.status.success() {
                    &output.stdout
                } else {
                    &output.stderr
                };
                tail(&text(bytes), 5000).to_owned()
            }
            Err(error) => error.to_string(),
        }
    }
}

fn branch_protection(cfg: &GitHubSettings, get: &Get<'_>) -> Result<Option<bool>> {
    let route = format!("/branches/{}/protection", segment(&cfg.branch));
    let rule = match get(&route, false, true) {
        Err(error) if status(&error) == Some(403) => return Ok(None),
        result => result?,
    };
    let required = &rule["required_status_checks"];
    let named = required["contexts"]
        .as_array()
        .is_some_and(|xs| xs.iter().any(|name| name == &cfg.required_job))
        || required["checks"]
            .as_array()
            .is_some_and(|xs| xs.iter().any(|check| check["context"] == cfg.required_job));
    Ok(Some(
        named && required["strict"] == true && rule["enforce_admins"]["enabled"] == true,
    ))
}

fn branch_rules(cfg: &GitHubSettings, base: &str, get: &Get<'_>) -> Result<Value> {
    let name = segment(&cfg.branch);
    let branch = get(&format!("/branches/{name}"), false, false)?;
    ensure!(
        branch["commit"]["sha"] == base,
        "The target branch changed while checking its merge rules."
    );
    let protected = branch["protected"]
        .as_bool()
        .context("GitHub did not report the target branch protection status.")?;
    if !protected {
        return Ok(
            json!({"base": base, "protected": false, "strict_gate": false, "active_rulesets": null}),
        );
    }
    ensure!(
        branch_protection(cfg, get)? == Some(true),
        "Cannot verify an administrator-enforced strict branch protection gate."
    );
    let pages = get(&format!("/rules/branches/{name}?per_page=100"), true, false)?;
    let rules = page_items(pages, "branch rule")?;
    ensure!(
        rules.is_empty(),
        "Active rulesets require operator review before automatic merging."
    );
    Ok(json!({"base": base, "protected": true, "strict_gate": true, "active_rulesets": 0}))
}

// Actions wraps each page's list in a named field before gh --slurp collects the pages.
fn action_items(mut pages: Value, field: &str) -> Result<Vec<Value>> {
    for page in pages
        .as_array_mut()
        .context("Expected an array of GitHub Actions pages.")?
    {
        *page = page
            .get_mut(field)
            .with_context(|| format!("Missing {field} in the GitHub Actions page."))?
            .take();
    }
    page_items(pages, field)
}

fn integer(value: &Value, field: &str) -> Result<i64> {
    value[field]
        .as_i64()
        .with_context(|| format!("Expected an integer {field} in the GitHub response."))
}

fn newest<'a, K: Ord>(
    items: &'a [Value],
    rank: impl Fn(&'a Value) -> Result<Option<K>>,
) -> Result<Option<&'a Value>> {
    let mut latest = None;
    for item in items {
        if let Some(key) = rank(item)?
            && latest.as_ref().is_none_or(|(previous, _)| &key > previous)
        {
            latest = Some((key, item));
        }
    }
    Ok(latest.map(|(_, item)| item))
}

fn commit_status(cfg: &GitHubSettings, head: &str, pages: Value) -> Result<Value> {
    let actor = cfg
        .status_actor
        .context("Commit status CI needs a configured publisher.")?;
    let statuses = page_items(pages, "commit status")?;
    let latest = newest(&statuses, |item| {
        if item["context"] == cfg.required_job && item["creator"]["id"].as_i64() == Some(actor) {
            Ok(Some((string(item, "created_at")?, integer(item, "id")?)))
        } else {
            Ok(None)
        }
    })?;
    let Some(latest) = latest else {
        return Ok(Value::Null);
    };
    let state = string(latest, "state")?;
    Ok(json!({
        "id": latest["id"], "head_sha": head, "run_attempt": 1,
        "status": if state == "pending" { "in_progress" } else { "completed" },
        "conclusion": state, "description": latest["description"].as_str().unwrap_or_default(),
        "source": "status", "status_actor": actor, "started_at": latest["created_at"],
    }))
}

fn matches_pull(run: &Value, number: i64) -> Result<bool> {
    if run["pull_requests"].is_null() {
        return Ok(true);
    }
    let pulls = run["pull_requests"]
        .as_array()
        .context("Expected pull requests for the GitHub Actions run.")?;
    for pull in pulls {
        if integer(pull, "number")? == number {
            return Ok(true);
        }
    }
    Ok(pulls.is_empty())
}

fn workflow_ci(
    cfg: &GitHubSettings,
    pull: &Value,
    head: &str,
    repo_id: i64,
    get: &Get<'_>,
) -> Result<Value> {
    let file = cfg.workflow.rsplit('/').next().unwrap_or_default();
    let route = format!(
        "/actions/workflows/{}/runs?event=pull_request&head_sha={}&per_page=100",
        segment(file),
        segment(head)
    );
    let pages = get(&route, true, true)?;
    if pages.is_null() {
        return Ok(Value::Null);
    }
    let branch = string(&pull["head"], "ref")?;
    let number = integer(pull, "number")?;
    let runs = action_items(pages, "workflow_runs")?;
    let latest = newest(&runs, |item| {
        if item["head_sha"] != head
            || item["event"] != "pull_request"
            || item["head_branch"] != branch
            || item["head_repository"]["id"].as_i64() != Some(repo_id)
        {
            return Ok(None);
        }
        if let Some(path) = item.get("path") {
            let path = path
                .as_str()
                .context("Expected a workflow path in the GitHub Actions run.")?;
            if path.split('@').next() != Some(cfg.workflow.as_str()) {
                return Ok(None);
            }
        }
        if !matches_pull(item, number)? {
            return Ok(None);
        }
        Ok(Some((
            integer(item, "run_number")?,
            integer(item, "run_attempt")?,
        )))
    })?;
    let Some(latest) = latest else {
        return Ok(Value::Null);
    };
    let id = integer(latest, "id")?;
    let attempt = &latest["run_attempt"];
    let status = string(latest, "status")?;
    let conclusion = latest
        .get("conclusion")
        .context("Missing conclusion in the GitHub Actions run.")?;
    let started =
        crate::nonempty_text(&latest["run_started_at"]).or_else(|| latest["created_at"].as_str());
    let mut receipt = json!({
        "id": id, "head_sha": head, "run_attempt": attempt, "source": "actions",
        "status": status, "conclusion": conclusion, "started_at": started,
    });
    if status == "completed" && (conclusion == "success" || conclusion == "failure") {
        let route = format!("/actions/runs/{id}/attempts/{attempt}/jobs?per_page=100");
        let pages = get(&route, true, false)?;
        let jobs = action_items(pages, "jobs")?;
        ensure!(
            jobs.iter().all(|job| job["name"].is_string()),
            "GitHub returned a job without a name."
        );
        let mut matches = jobs.iter().filter(|job| job["name"] == cfg.required_job);
        let job = matches
            .next()
            .filter(|job| job["status"] == "completed" && matches.next().is_none());
        // A workflow failure alone cannot identify which job failed. Never turn
        // a failing workflow into a passing receipt, even if this job passed.
        receipt["conclusion"] = match job.and_then(|j| j["conclusion"].as_str()) {
            Some("success") if conclusion == "success" => json!("success"),
            Some("success") => json!("workflow_failed_elsewhere"),
            Some("failure") if conclusion == "failure" => json!("failure"),
            Some(reason @ ("cancelled" | "timed_out" | "action_required" | "stale")) => {
                json!(reason)
            }
            _ => json!("required_job_missing_or_failed"),
        };
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::assert_error;
    use std::cell::RefCell;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    const HEAD: &str = "abc123abc123abc123abc123abc123abc123abcd";
    const BRANCH: &str = "/branches/release%2Fv1";
    const PROTECTION: &str = "/branches/release%2Fv1/protection";
    const RULES: &str = "/rules/branches/release%2Fv1?per_page=100";
    const JOBS: &str = "/actions/runs/22/attempts/2/jobs?per_page=100";

    fn config() -> GitHubSettings {
        GitHubSettings {
            require_app_writes: false,
            repository: "owner/project".into(),
            branch: "release/v1".into(),
            workflow: ".github/workflows/ci.yml".into(),
            required_job: "check".into(),
            ci_source: "actions".into(),
            status_actor: None,
            operators: vec![],
            issue_labels: vec![],
            dispatch_label: None,
            plan_category_id: None,
            project_board: None,
            project_issue_status_label: None,
            propose_security_fixes: false,
        }
    }

    fn output(exit: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(exit << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    fn http_error(code: u16) -> Result<Value> {
        api_response(
            "GET",
            "",
            output(1, "", &format!("gh: request failed (HTTP {code})")),
            false,
        )
    }

    fn with_responses<'a, T>(
        steps: impl IntoIterator<Item = (&'a str, bool, bool, Result<Value>)>,
        read: impl FnOnce(&Get<'_>) -> Result<T>,
    ) -> Result<T> {
        let steps = RefCell::new(steps.into_iter());
        let result = read(&|route, pages, missing| {
            let (expected, paged, optional, response) =
                steps.borrow_mut().next().expect("unexpected GET");
            assert_eq!((route, pages, missing), (expected, paged, optional));
            response
        });
        assert!(steps.borrow_mut().next().is_none(), "expected another GET");
        result
    }

    #[test]
    fn http_failures_keep_their_status_and_only_optional_404s_are_absent() -> Result<()> {
        let error = http_error(404).unwrap_err().context("creating an issue");
        assert_eq!(status(&error), Some(404));
        let response =
            |stdout, stderr| api_response("GET", "/issues/3", output(1, stdout, stderr), true);
        assert_eq!(response("", "gh: Not Found (HTTP 404)")?, Value::Null);
        for (stdout, stderr, code) in [
            ("", "gh: denied (HTTP 403)", Some(403)),
            ("gh: unavailable (HTTP 503)", "", Some(503)),
            ("", "connection reset", None),
            ("", "gh: upstream HTTP 404 (HTTP 502)", None),
        ] {
            assert_eq!(status(&response(stdout, stderr).unwrap_err()), code);
        }
        assert_eq!(
            api_response("GET", "", output(0, "  \n", ""), false)?,
            Value::Null
        );
        assert!(api_response("GET", "", output(0, "invalid", ""), true).is_err());
        Ok(())
    }

    #[test]
    fn protection_requires_strict_checks_for_admins_and_distinguishes_limited_access() -> Result<()>
    {
        let cfg = config();
        let read = |response| {
            with_responses([(PROTECTION, false, true, response)], |get| {
                branch_protection(&cfg, get)
            })
        };
        assert_eq!(read(http_error(403))?, None);
        assert_eq!(status(&read(http_error(500)).unwrap_err()), Some(500));
        assert_eq!(read(Ok(Value::Null))?, Some(false));
        for checks in [
            json!({"strict":true,"contexts":["check"]}),
            json!({"strict":true,"checks":[{"context":"check"}]}),
        ] {
            assert_eq!(
                read(Ok(
                    json!({"required_status_checks":checks,"enforce_admins":{"enabled":true}})
                ))?,
                Some(true)
            );
        }
        for (strict, admins, name) in [
            (false, true, "check"),
            (true, false, "check"),
            (true, true, "other"),
        ] {
            let rule = json!({"required_status_checks":{"strict":strict,"contexts":[name]},"enforce_admins":{"enabled":admins}});
            assert_eq!(read(Ok(rule))?, Some(false));
        }
        Ok(())
    }

    #[test]
    fn branch_rules_bind_the_gate_to_the_base_and_inspect_every_rules_page() -> Result<()> {
        let cfg = config();
        let read = |get: &Get<'_>| branch_rules(&cfg, HEAD, get);
        let branch = json!({"commit":{"sha":HEAD}, "protected":true});
        let gate = json!({"required_status_checks":{"strict":true,"contexts":["check"]},"enforce_admins":{"enabled":true}});
        let single = |value| with_responses([(BRANCH, false, false, Ok(value))], read);
        assert!(single(json!({"commit":{"sha":"moved"},"protected":false})).is_err());
        assert!(single(json!({"commit":{"sha":HEAD}})).is_err());
        let unprotected = single(json!({"commit":{"sha":HEAD},"protected":false}))?;
        assert_eq!(
            unprotected,
            json!({"base":HEAD,"protected":false,"strict_gate":false,"active_rulesets":null})
        );
        let limited = with_responses(
            [
                (BRANCH, false, false, Ok(branch.clone())),
                (PROTECTION, false, true, http_error(403)),
            ],
            read,
        );
        assert_error(limited, "administrator-enforced");
        let verify = |rules| {
            with_responses(
                [
                    (BRANCH, false, false, Ok(branch.clone())),
                    (PROTECTION, false, true, Ok(gate.clone())),
                    (RULES, true, false, rules),
                ],
                read,
            )
        };
        assert_error(
            verify(Ok(json!([[], [{"type":"pull_request"}]]))),
            "Active rulesets",
        );
        assert!(verify(Ok(json!([{}]))).is_err());
        assert_eq!(status(&verify(http_error(403)).unwrap_err()), Some(403));
        assert_eq!(
            verify(Ok(json!([[]])))?,
            json!({"base":HEAD,"protected":true,"strict_gate":true,"active_rulesets":0})
        );
        Ok(())
    }

    #[test]
    fn commit_status_selects_the_latest_context_from_the_configured_actor() -> Result<()> {
        let cfg = GitHubSettings {
            ci_source: "status".into(),
            status_actor: Some(123),
            ..config()
        };
        let status = |id, stamp, actor, context, state| json!({"id":id,"created_at":stamp,"creator":{"id":actor},"context":context,"state":state});
        let pages = json!([
            [
                status(99, "2026-01-01T00:00:00Z", 123, "check", "success"),
                status(10, "2026-01-02T00:00:00Z", 123, "check", "success")
            ],
            [
                status(11, "2026-01-02T00:00:00Z", 123, "check", "pending"),
                status(12, "2026-01-03T00:00:00Z", 456, "check", "success"),
                status(13, "2026-01-03T00:00:00Z", 123, "other", "success")
            ]
        ]);
        assert_eq!(
            commit_status(&cfg, HEAD, pages)?,
            json!({"id":11,"head_sha":HEAD,"run_attempt":1,"status":"in_progress","conclusion":"pending","description":"","source":"status","status_actor":123,"started_at":"2026-01-02T00:00:00Z"})
        );
        assert_eq!(
            commit_status(
                &cfg,
                HEAD,
                json!([[status(7, "2026-01-01T00:00:00Z", 456, "check", "success")]])
            )?,
            Value::Null
        );
        Ok(())
    }

    fn candidate_run() -> Value {
        json!({"id":22, "head_sha":HEAD, "head_branch":"pi-loop/task", "head_repository":{"id":1},
               "event":"pull_request", "pull_requests":[{"number":4}], "run_number":7, "run_attempt":2,
               "status":"completed", "conclusion":"success", "created_at":"2026-06-01T12:30:00Z"})
    }

    fn workflow(runs: Value, jobs: Option<Value>) -> Result<Value> {
        let route = format!(
            "/actions/workflows/ci.yml/runs?event=pull_request&head_sha={HEAD}&per_page=100"
        );
        let mut responses = vec![(route.as_str(), true, true, Ok(runs))];
        if let Some(jobs) = jobs {
            responses.push((JOBS, true, false, Ok(jobs)));
        }
        with_responses(responses, |get| {
            workflow_ci(
                &config(),
                &json!({"number":4, "head":{"ref":"pi-loop/task"}}),
                HEAD,
                1,
                get,
            )
        })
    }

    #[test]
    fn workflow_run_matches_candidate_identity_before_ranking_runs_and_attempts() -> Result<()> {
        let mut run = candidate_run();
        run["path"] = json!(".github/workflows/ci.yml@refs/pull/4/merge");
        run["pull_requests"] = json!([]);
        run["run_started_at"] = json!("2026-06-01T13:00:00Z");
        let mut newer = run.clone();
        newer["id"] = json!(23);
        newer["run_number"] = json!(8);
        let unrelated: Vec<_> = [
            ("head_sha", json!("old")),
            ("head_branch", json!("other")),
            ("head_repository", json!({"id":2})),
            ("event", json!("push")),
            ("pull_requests", json!([{"number":5}])),
            ("path", json!(".github/workflows/other.yml")),
        ]
        .into_iter()
        .map(|(key, value)| {
            let mut record = newer.clone();
            record[key] = value;
            record
        })
        .collect();
        let mut previous_attempt = run.clone();
        previous_attempt["run_attempt"] = json!(1);
        let mut previous_run = run.clone();
        previous_run["run_number"] = json!(6);
        previous_run["run_attempt"] = json!(9);
        let pages = json!([{"workflow_runs":unrelated}, {"workflow_runs":[previous_run,run,previous_attempt]}]);
        let jobs = json!([{"jobs":[]}, {"jobs":[{"name":"check","status":"completed","conclusion":"success"}]}]);
        let receipt = workflow(pages, Some(jobs))?;
        assert_eq!(
            receipt,
            json!({"id":22,"head_sha":HEAD,"run_attempt":2,"source":"actions","status":"completed","conclusion":"success","started_at":"2026-06-01T13:00:00Z"})
        );
        Ok(())
    }

    #[test]
    fn workflow_failure_must_belong_to_the_required_job() -> Result<()> {
        let mut run = candidate_run();
        run["conclusion"] = json!("failure");
        for (name, result, expected) in [
            ("check", "failure", "failure"),
            ("other", "failure", "required_job_missing_or_failed"),
            ("check", "cancelled", "cancelled"),
            ("check", "success", "workflow_failed_elsewhere"),
        ] {
            let jobs = json!([{"jobs":[{"name":name,"status":"completed","conclusion":result}]}]);
            let receipt = workflow(json!([{"workflow_runs":[run]}]), Some(jobs))?;
            assert_eq!(receipt["conclusion"], expected);
        }
        run["conclusion"] = json!("cancelled");
        let receipt = workflow(json!([{"workflow_runs":[run]}]), None)?;
        assert_eq!(receipt["conclusion"], "cancelled");
        Ok(())
    }

    #[test]
    fn successful_workflow_requires_exactly_one_passing_named_job_in_that_attempt() -> Result<()> {
        let pages = json!([{"workflow_runs":[candidate_run()]}]);
        let check = json!({"name":"check", "status":"completed", "conclusion":"success"});
        for jobs in [
            json!([{"jobs":[]}]),
            json!([{"jobs":[check]},{"jobs":[check]}]),
            json!([{"jobs":[{"name":"other","status":"completed","conclusion":"success"}]}]),
            json!([{"jobs":[{"name":"check","status":"completed","conclusion":"skipped"}]}]),
            json!([{"jobs":[{"name":"check","status":"in_progress","conclusion":"success"}]}]),
        ] {
            let receipt = workflow(pages.clone(), Some(jobs))?;
            assert_eq!(receipt["conclusion"], "required_job_missing_or_failed");
            assert_eq!(receipt["started_at"], "2026-06-01T12:30:00Z");
        }
        let unnamed = json!([{"jobs":[check, {"status":"completed", "conclusion":"success"}]}]);
        assert!(workflow(pages, Some(unnamed)).is_err());
        let mut pending = candidate_run();
        pending["id"] = json!(23);
        pending["run_number"] = json!(8);
        pending["status"] = json!("in_progress");
        pending["conclusion"] = Value::Null;
        let pages = json!([{"workflow_runs":[candidate_run(),pending]}]);
        let receipt = workflow(pages, None)?;
        assert_eq!(receipt["id"], 23);
        assert_eq!(receipt["conclusion"], Value::Null);
        assert_eq!(workflow(Value::Null, None)?, Value::Null);
        Ok(())
    }
}
