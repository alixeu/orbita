//! Reusable GitHub App installation-token authentication and HTTP/GraphQL helpers.
//! Used by `github_editor` for Discussions, Issues, and Release Asset management.

use std::{fmt, process::Command, time::Duration};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{app::permissions_match, epoch};
use crate::{Runtime, now, positive_id, process::run, redact, string, tail};

#[derive(Debug)]
pub(crate) struct RequestRejected(pub String);

impl fmt::Display for RequestRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RequestRejected {}

/// Mint a repository-scoped GitHub App installation token with exactly one
/// requested write permission (plus optional `metadata: read`).
pub(crate) fn installation_token(
    rt: &Runtime,
    repository: &str,
    permission: &str,
) -> Result<String> {
    let app = rt
        .settings
        .issue_app
        .as_ref()
        .context("Configure the local GitHub App in github-app.toml.")?;
    let jwt = super::app::sign_jwt(rt, app, Command::new("/usr/bin/openssl").env_clear())?;
    let install = request(
        rt,
        "GET",
        &format!("/repos/{repository}/installation"),
        &jwt,
        None,
    )?;
    let installation =
        positive_id(&install["id"]).context("Invalid GitHub App installation ID.")?;
    ensure!(
        install["app_id"] == app.app_id
            && install["permissions"][permission] == "write"
            && install["suspended_at"].is_null(),
        "Install the configured GitHub App with {permission}: write permission."
    );
    let slug = string(&install, "app_slug")?;
    ensure!(
        !slug.is_empty() && slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Invalid GitHub App slug."
    );
    let (_, repo) = repository
        .split_once('/')
        .context("Invalid GitHub repository.")?;
    let payload = json!({"repositories": [repo], "permissions": {(permission): "write"}});
    let receipt = request(
        rt,
        "POST",
        &format!("/app/installations/{installation}/access_tokens"),
        &jwt,
        Some(&payload),
    )?;
    ensure!(
        permissions_match(&receipt, &payload)?
            && epoch(string(&receipt, "expires_at")?)? > now() + 60,
        "GitHub returned an unusable {permission} installation token."
    );
    let bot_login = format!("{slug}[bot]");
    let token = string(&receipt, "token")?.to_owned();
    let bot = request(rt, "GET", &format!("/users/{slug}%5Bbot%5D"), &token, None)?;
    ensure!(
        bot["id"] == app.bot_id && bot["login"] == bot_login && bot["type"] == "Bot",
        "GitHub App bot ID differs from github-app.toml."
    );
    Ok(token)
}

pub(crate) fn editor_request(method: &str, content_type: &str) -> Command {
    let mut curl = Command::new("/usr/bin/curl");
    super::api::configure_curl(curl.env_clear(), method, content_type);
    curl.args(["--include", "--write-out", "\n%{http_code}"]);
    curl
}

// Keep only the last header block when curl receives interim HTTP responses.
pub(crate) fn editor_response(bytes: &[u8]) -> Result<(u16, &[u8], &[u8])> {
    let offset = bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .context("Missing GitHub HTTP status.")?;
    let (mut response, status) = bytes.split_at(offset);
    let status = std::str::from_utf8(&status[1..])?.parse()?;
    let mut headers = &[][..];
    while response.starts_with(b"HTTP/") {
        let end = response
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .context("Missing end of GitHub HTTP headers.")?;
        headers = &response[..end];
        response = &response[end + 4..];
    }
    Ok((status, headers, response))
}

#[test]
fn editor_response_preserves_last_headers_and_binary_body() -> Result<()> {
    let bytes = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/2 429\r\nRetry-After: 15\r\n\r\n\xff\n\n429";
    let (status, headers, body) = editor_response(bytes)?;
    assert_eq!(status, 429);
    assert_eq!(headers, b"HTTP/2 429\r\nRetry-After: 15");
    assert_eq!(body, b"\xff\n");
    assert!(editor_response(b"HTTP/2 200\r\nmissing terminator\n200").is_err());
    assert!(editor_response(b"missing status").is_err());
    Ok(())
}

/// Issue a GitHub REST API request with the bearer token passed over stdin.
pub(crate) fn request(
    rt: &Runtime,
    method: &str,
    path: &str,
    bearer: &str,
    body: Option<&Value>,
) -> Result<Value> {
    ensure!(
        super::api::valid_bearer(bearer),
        "Invalid GitHub App authentication receipt."
    );
    if let Some(at) = rt
        .store
        .meta("github_editor_retry_at")?
        .as_i64()
        .filter(|&at| at > now())
    {
        return Err(RequestRejected(format!(
            "GitHub Editor is rate limited until {}.",
            super::iso(at)
        ))
        .into());
    }
    let config = super::api::auth_config(bearer, body)?;
    let mut curl = editor_request(method, "application/json");
    curl.args([
        "--header",
        "X-Github-Next-Global-ID: 1",
        &format!("https://api.github.com{path}"),
    ]);
    let output = run(
        &mut curl,
        Some(config.as_bytes()),
        Duration::from_secs(20),
        8_000_000,
        Some(&rt.stop),
    )?;
    ensure!(
        output.status.success(),
        "GitHub App transport failed for {method} {path}."
    );
    let (status, headers, response) = editor_response(&output.stdout)?;
    let headers = std::str::from_utf8(headers).context("Invalid GitHub HTTP headers.")?;
    let header = |name: &str| {
        headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value.trim()))
    };
    if status == 429
        || (status == 403
            && (header("retry-after").is_some() || header("x-ratelimit-remaining") == Some("0")))
    {
        let delay = header("retry-after")
            .and_then(|value| value.parse::<i64>().ok())
            .or_else(|| {
                header("x-ratelimit-reset")
                    .and_then(|value| value.parse::<i64>().ok())
                    .map(|at| at.saturating_sub(now()))
            })
            .unwrap_or(60)
            .max(1);
        rt.store.set_meta(
            "github_editor_retry_at",
            &json!(now().saturating_add(delay)),
        )?;
        return Err(RequestRejected(format!(
            "GitHub rate-limited the Editor adapter. Retrying after {delay} seconds."
        ))
        .into());
    }
    if matches!(status, 400 | 401 | 403 | 404 | 405 | 415 | 422) {
        return Err(RequestRejected(format!(
            "GitHub App {method} {path} returned HTTP {status}."
        ))
        .into());
    }
    ensure!(
        (200..300).contains(&status),
        "GitHub App {method} {path} returned HTTP {status}."
    );
    serde_json::from_slice(response).context("Invalid GitHub App response JSON.")
}

/// Issue a GitHub GraphQL query or mutation with a bearer token.
pub(crate) fn graphql(
    rt: &Runtime,
    bearer: &str,
    operation: &str,
    query: &str,
    variables: Value,
) -> Result<Value> {
    let payload = json!({"query": query, "variables": variables});
    let response = request(rt, "POST", "/graphql", bearer, Some(&payload))?;
    if let Some(errors) = response["errors"].as_array()
        && !errors.is_empty()
    {
        let summary = errors
            .iter()
            .filter_map(|e| e["message"].as_str().or_else(|| e["type"].as_str()))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(RequestRejected(format!(
            "GitHub GraphQL {operation} failed: {}",
            redact(tail(&summary, 400))
        ))
        .into());
    }
    response["data"]
        .is_object()
        .then(|| response["data"].clone())
        .with_context(|| format!("GitHub GraphQL {operation} returned no data."))
}
