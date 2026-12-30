//! Pure verification helpers for redaction, GitHub URLs, remote resource
//! readback, and task version/digest freshness.

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::redact;

/// Return true if `text` contains a secret or token pattern detected by `crate::redact`.
pub(crate) fn contains_secret_or_unredacted(text: &str) -> bool {
    redact(text) != text
}

fn valid_repo_slug(repository: &str) -> Option<(&str, &str)> {
    let (owner, repo) = repository.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    let is_valid_part = |s: &str| {
        !s.eq(".")
            && !s.eq("..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (is_valid_part(owner) && is_valid_part(repo)).then_some((owner, repo))
}

/// Strip `https://github.com/{repository}/` case-insensitively on the host and
/// repository slug while preserving the remainder of the path.
fn strip_github_repo_prefix<'a>(url: &'a str, repository: &str) -> Option<&'a str> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) || url.contains('\\') {
        return None;
    }
    valid_repo_slug(repository)?;
    let rest = url.strip_prefix("https://")?;
    let (host, after_host) = rest.split_once('/')?;
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let expected_prefix = format!("{repository}/");
    if after_host.len() < expected_prefix.len() {
        return None;
    }
    let (candidate_prefix, tail) = after_host.split_at_checked(expected_prefix.len())?;
    candidate_prefix
        .eq_ignore_ascii_case(&expected_prefix)
        .then_some(tail)
}

fn parse_positive_github_number(raw: &str) -> Option<i64> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<i64>().ok().filter(|&n| n > 0)
}

/// Validate an HTTPS GitHub release asset download URL scoped to `repository`.
pub(crate) fn is_valid_release_asset_url(url: &str, repository: &str) -> bool {
    let Some(tail) = strip_github_repo_prefix(url, repository) else {
        return false;
    };
    let Some(after_download) = tail.strip_prefix("releases/download/") else {
        return false;
    };
    // Require `<tag>/<asset>` with no query/fragment injection or traversal segments.
    let path_only = after_download
        .split_once(['?', '#'])
        .map_or(after_download, |(p, _)| p);
    let mut parts = path_only.split('/');
    let Some(tag) = parts.next() else {
        return false;
    };
    let Some(file) = parts.next() else {
        return false;
    };
    if tag.is_empty() || file.is_empty() {
        return false;
    }
    path_only
        .split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// Validate an HTTPS GitHub Discussion URL: `https://github.com/{repo}/discussions/<positive-int>`.
pub(crate) fn is_valid_discussion_url(url: &str, repository: &str) -> bool {
    strip_github_repo_prefix(url, repository)
        .and_then(|tail| tail.strip_prefix("discussions/"))
        .and_then(parse_positive_github_number)
        .is_some()
}

/// Validate an HTTPS GitHub Issue URL: `https://github.com/{repo}/issues/<positive-int>`.
pub(crate) fn is_valid_issue_url(url: &str, repository: &str) -> bool {
    strip_github_repo_prefix(url, repository)
        .and_then(|tail| tail.strip_prefix("issues/"))
        .and_then(parse_positive_github_number)
        .is_some()
}

fn verify_repo_field(value: Option<&Value>, expected_repo: &str) -> Result<()> {
    if let Some(repo_obj) = value {
        let name = repo_obj["nameWithOwner"]
            .as_str()
            .or_else(|| repo_obj["full_name"].as_str())
            .or_else(|| repo_obj.as_str());
        if let Some(actual) = name {
            ensure!(
                actual.eq_ignore_ascii_case(expected_repo),
                "Remote repository '{actual}' does not match expected '{expected_repo}'."
            );
        }
    }
    Ok(())
}

/// Verify a GitHub Discussion GraphQL node against expected values and return
/// `(node_id, number, url)`.
pub(crate) fn verify_remote_discussion(
    node: &Value,
    expected_repo: &str,
    expected_category_id: &str,
    expected_title: &str,
    expected_body: &str,
) -> Result<(String, i64, String)> {
    let node_id = node["id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .context("Remote discussion is missing a valid node id.")?;
    let number = node["number"]
        .as_i64()
        .filter(|&n| n > 0)
        .context("Remote discussion is missing a positive number.")?;
    let url = node["url"]
        .as_str()
        .context("Remote discussion is missing a URL.")?;
    ensure!(
        is_valid_discussion_url(url, expected_repo) && url.ends_with(&format!("/{number}")),
        "Remote discussion URL '{url}' does not match expected repository '{expected_repo}' and number #{number}."
    );
    verify_repo_field(node.get("repository"), expected_repo)?;

    let category_id = node["category"]["id"]
        .as_str()
        .context("Remote discussion is missing category id.")?;
    ensure!(
        category_id == expected_category_id,
        "Remote discussion category id '{category_id}' does not match expected '{expected_category_id}'."
    );

    let title = node["title"]
        .as_str()
        .context("Remote discussion is missing title.")?;
    ensure!(
        title == expected_title,
        "Remote discussion title does not match the submitted title."
    );

    let body = node["body"]
        .as_str()
        .context("Remote discussion is missing body.")?;
    ensure!(
        body == expected_body,
        "Remote discussion body does not match the submitted body."
    );

    Ok((node_id.to_owned(), number, url.to_owned()))
}

/// Verify a GitHub Issue REST or GraphQL object against expected values and
/// return `(node_id, number, url)`.
pub(crate) fn verify_remote_issue(
    issue: &Value,
    expected_repo: &str,
    expected_title: &str,
    expected_body: &str,
) -> Result<(String, i64, String)> {
    let node_id = issue["node_id"]
        .as_str()
        .or_else(|| issue["id"].as_str())
        .filter(|s| !s.trim().is_empty())
        .context("Remote issue is missing a valid node id.")?;
    let number = issue["number"]
        .as_i64()
        .filter(|&n| n > 0)
        .context("Remote issue is missing a positive number.")?;
    let url = issue["html_url"]
        .as_str()
        .or_else(|| issue["url"].as_str())
        .context("Remote issue is missing a URL.")?;
    ensure!(
        is_valid_issue_url(url, expected_repo) && url.ends_with(&format!("/{number}")),
        "Remote issue URL '{url}' does not match expected repository '{expected_repo}' and number #{number}."
    );
    verify_repo_field(issue.get("repository"), expected_repo)?;

    let title = issue["title"]
        .as_str()
        .context("Remote issue is missing title.")?;
    ensure!(
        title == expected_title,
        "Remote issue title does not match the submitted title."
    );

    let body = issue["body"]
        .as_str()
        .context("Remote issue is missing body.")?;
    ensure!(
        body == expected_body,
        "Remote issue body does not match the submitted body."
    );

    Ok((node_id.to_owned(), number, url.to_owned()))
}

/// Ensure that a staged publication still matches the task's current version and digest.
pub(crate) fn verify_task_version_current(
    task_version: i64,
    task_digest: &str,
    expected_version: i64,
    expected_digest: &str,
) -> Result<()> {
    ensure!(
        task_version == expected_version,
        "Task is stale: current version is {task_version}, expected {expected_version}."
    );
    ensure!(
        !task_digest.trim().is_empty() && task_digest == expected_digest,
        "Task is stale: source digest mismatch (current '{task_digest}', expected '{expected_digest}')."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn detects_unredacted_secrets() {
        assert!(!contains_secret_or_unredacted("Ordinary design summary."));
        assert!(contains_secret_or_unredacted(
            "Authorization: Bearer secret_token_123"
        ));
        let gh_token = format!("token ghp_{}", "a".repeat(20));
        assert!(contains_secret_or_unredacted(&gh_token));
        let sk_token = format!("api key sk-{}", "b".repeat(20));
        assert!(contains_secret_or_unredacted(&sk_token));
    }

    #[test]
    fn validates_release_asset_urls() {
        assert!(is_valid_release_asset_url(
            "https://github.com/Acme/Repo/releases/download/v1.0/chart.png",
            "acme/repo"
        ));
        assert!(is_valid_release_asset_url(
            "https://GITHUB.COM/acme/repo/releases/download/assets-t1/dir/img.svg",
            "Acme/Repo"
        ));
        assert!(!is_valid_release_asset_url(
            "http://github.com/acme/repo/releases/download/v1/chart.png",
            "acme/repo"
        ));
        assert!(!is_valid_release_asset_url(
            "https://github.com/other/repo/releases/download/v1/chart.png",
            "acme/repo"
        ));
        assert!(!is_valid_release_asset_url(
            "https://github.com/acme/repo/releases/download/v1/../secret.png",
            "acme/repo"
        ));
        assert!(!is_valid_release_asset_url(
            "https://github.com/acme/repo/releases/download/v1/chart.png\n",
            "acme/repo"
        ));
        assert!(!is_valid_release_asset_url(
            "https://github.com/acme/repo/releases/download/only-tag",
            "acme/repo"
        ));
        assert!(!is_valid_release_asset_url(
            "https://github.com/acme/repo/releases/download/v1/chart.png",
            "invalid-repo"
        ));
    }

    #[test]
    fn validates_discussion_and_issue_urls() {
        assert!(is_valid_discussion_url(
            "https://github.com/Acme/Repo/discussions/42",
            "acme/repo"
        ));
        assert!(!is_valid_discussion_url(
            "https://github.com/acme/repo/discussions/0",
            "acme/repo"
        ));
        assert!(!is_valid_discussion_url(
            "https://github.com/acme/repo/discussions/042",
            "acme/repo"
        ));
        assert!(!is_valid_discussion_url(
            "https://github.com/acme/repo/discussions/42/comments",
            "acme/repo"
        ));
        assert!(!is_valid_discussion_url(
            "https://github.com/acme/repo/issues/42",
            "acme/repo"
        ));

        assert!(is_valid_issue_url(
            "https://github.com/Acme/Repo/issues/7",
            "acme/repo"
        ));
        assert!(!is_valid_issue_url(
            "https://github.com/other/repo/issues/7",
            "acme/repo"
        ));
        assert!(!is_valid_issue_url(
            "https://github.com/acme/repo/issues/7?ref=1",
            "acme/repo"
        ));
        assert!(!is_valid_issue_url(
            "https://github.com/acme/repo/issues/abc",
            "acme/repo"
        ));
    }

    #[test]
    fn verifies_remote_discussion_node() {
        let node = json!({
            "id": "D_kwDO123",
            "number": 12,
            "url": "https://github.com/Acme/Repo/discussions/12",
            "repository": { "nameWithOwner": "Acme/Repo" },
            "category": { "id": "DIC_abc" },
            "title": "Design RFC",
            "body": "Proposal body"
        });
        let (id, num, url) =
            verify_remote_discussion(&node, "acme/repo", "DIC_abc", "Design RFC", "Proposal body")
                .unwrap();
        assert_eq!(id, "D_kwDO123");
        assert_eq!(num, 12);
        assert_eq!(url, "https://github.com/Acme/Repo/discussions/12");

        assert!(
            verify_remote_discussion(
                &node,
                "acme/repo",
                "DIC_other",
                "Design RFC",
                "Proposal body"
            )
            .is_err()
        );
        assert!(
            verify_remote_discussion(&node, "acme/repo", "DIC_abc", "Wrong", "Proposal body")
                .is_err()
        );
        assert!(
            verify_remote_discussion(&node, "acme/repo", "DIC_abc", "Design RFC", "Wrong").is_err()
        );
        assert!(
            verify_remote_discussion(
                &node,
                "other/repo",
                "DIC_abc",
                "Design RFC",
                "Proposal body"
            )
            .is_err()
        );
    }

    #[test]
    fn verifies_remote_issue_rest_and_graphql_shapes() {
        let rest_issue = json!({
            "node_id": "I_kwDO456",
            "number": 99,
            "html_url": "https://github.com/acme/repo/issues/99",
            "title": "Release summary",
            "body": "Issue body"
        });
        let (id, num, url) =
            verify_remote_issue(&rest_issue, "Acme/Repo", "Release summary", "Issue body").unwrap();
        assert_eq!(id, "I_kwDO456");
        assert_eq!(num, 99);
        assert_eq!(url, "https://github.com/acme/repo/issues/99");

        let gql_issue = json!({
            "id": "I_kwDO789",
            "number": 100,
            "url": "https://github.com/acme/repo/issues/100",
            "repository": { "nameWithOwner": "acme/repo" },
            "title": "Release summary",
            "body": "Issue body"
        });
        let (id, num, _) =
            verify_remote_issue(&gql_issue, "acme/repo", "Release summary", "Issue body").unwrap();
        assert_eq!(id, "I_kwDO789");
        assert_eq!(num, 100);

        let mut wrong_num_url = rest_issue.clone();
        wrong_num_url["html_url"] = json!("https://github.com/acme/repo/issues/98");
        assert!(
            verify_remote_issue(&wrong_num_url, "acme/repo", "Release summary", "Issue body")
                .is_err()
        );
    }

    #[test]
    fn verifies_task_version_current() {
        assert!(verify_task_version_current(3, "digest-a", 3, "digest-a").is_ok());
        assert!(verify_task_version_current(4, "digest-a", 3, "digest-a").is_err());
        assert!(verify_task_version_current(3, "digest-b", 3, "digest-a").is_err());
        assert!(verify_task_version_current(3, "", 3, "").is_err());
    }
}
