//! Decide whether a GitHub Editor publication may create or update a remote
//! object. Lookup failure never authorizes a write.

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::contract::MAX_BODY_CHARS;
use crate::settings::digest;

pub(crate) const UNCERTAIN_PREFIX: &str = "Publication uncertain:";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteObject {
    pub id: String,
    pub number: i64,
    pub url: String,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Identity {
    Unique(RemoteObject),
    /// Authoritative scan finished and no marker matched.
    None,
    Ambiguous,
    /// Transport error or a truncated scan. Absence is not proven.
    Unknown,
}

pub(crate) fn marker_prefix(task_id: &str) -> String {
    format!("pi-loop-publication:{task_id}:")
}

pub(crate) fn publication_marker(task_id: &str, source_digest: &str) -> String {
    format!(
        "<!-- {}{} -->",
        marker_prefix(task_id),
        digest(&json!(source_digest))
    )
}

pub(crate) fn body_with_marker(body: &str, task_id: &str, source_digest: &str) -> Result<String> {
    ensure!(
        crate::valid_id(task_id),
        "Publication marker requires a task id."
    );
    let marker = publication_marker(task_id, source_digest);
    let prefix = marker_prefix(task_id);
    let mut without = String::new();
    let mut rest = body;
    let mut removed = false;
    while let Some(index) = rest.find(&prefix) {
        let comment = rest[..index].rfind("<!--").filter(|start| {
            rest[*start..index]
                .chars()
                .all(|ch| ch.is_whitespace() || ch == '!' || ch == '-' || ch == '<')
        });
        let Some(start) = comment else {
            break;
        };
        let after = &rest[index + prefix.len()..];
        let Some(end) = after.find("-->") else {
            break;
        };
        without.push_str(&rest[..start]);
        rest = &after[end + 3..];
        removed = true;
    }
    without.push_str(rest);
    let trimmed = without.trim_end();
    let combined = if trimmed.is_empty() {
        marker.clone()
    } else {
        format!("{trimmed}\n{marker}")
    };
    ensure!(
        combined.chars().count() <= MAX_BODY_CHARS,
        "Discussion exceeds 65000 characters. Shorten the section or use linked material."
    );
    if !removed && body.contains(&marker) {
        return Ok(body.to_owned());
    }
    Ok(combined)
}

/// `truncated` means more pages existed than were scanned, so absence is not proven.
pub(crate) fn classify_matches(matches: Vec<RemoteObject>, truncated: bool) -> Identity {
    match matches.len() {
        _ if truncated => Identity::Unknown,
        0 => Identity::None,
        1 => Identity::Unique(matches.into_iter().next().expect("length checked")),
        _ => Identity::Ambiguous,
    }
}

pub(crate) trait GitHubIo {
    fn bot_id(&self) -> Result<i64>;
    fn graphql(&mut self, operation: &str, query: &str, variables: Value) -> Result<Value>;
    fn rest(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value>;
}

pub(crate) fn scan_discussions(
    io: &mut impl GitHubIo,
    repository: &str,
    task_id: &str,
) -> Result<Identity> {
    let Some((owner, name)) = repository.split_once('/') else {
        return Ok(Identity::Unknown);
    };
    let query = "query EditorDiscussionScan($owner:String!,$name:String!,$after:String) {
        repository(owner:$owner, name:$name) {
            discussions(first:100, after:$after, orderBy:{field:CREATED_AT, direction:DESC}) {
                nodes { id number title body url repository { nameWithOwner } author { ... on Bot { databaseId } } }
                pageInfo { hasNextPage endCursor }
            }
        }
    }";
    let mut after = Value::Null;
    let mut matches = Vec::new();
    let marker = marker_prefix(task_id);
    for _ in 0..100 {
        let data = io.graphql(
            "EditorDiscussionScan",
            query,
            json!({"owner": owner, "name": name, "after": after}),
        )?;
        let page = &data["repository"]["discussions"];
        let (Some(nodes), Some(more)) = (
            page["nodes"].as_array(),
            page["pageInfo"]["hasNextPage"].as_bool(),
        ) else {
            return Ok(Identity::Unknown);
        };
        for node in nodes {
            let Some(body) = node["body"].as_str() else {
                return Ok(Identity::Unknown);
            };
            if !node["repository"]["nameWithOwner"]
                .as_str()
                .is_some_and(|slug| slug.eq_ignore_ascii_case(repository))
            {
                return Ok(Identity::Unknown);
            }
            if !body.contains(&marker) {
                continue;
            }
            let Some(remote) = remote_from(
                node,
                node["id"].as_str().filter(|id| !id.is_empty()),
                node["url"].as_str(),
                body,
            ) else {
                return Ok(Identity::Unknown);
            };
            if node["author"]["databaseId"] != io.bot_id()?
                || !super::verification::is_valid_discussion_url(&remote.url, repository)
                || !remote.url.ends_with(&format!("/{}", remote.number))
            {
                return Ok(Identity::Unknown);
            }
            matches.push(remote);
        }
        if !more {
            return Ok(classify_matches(matches, false));
        }
        after = page["pageInfo"]["endCursor"].clone();
        if after.as_str().is_none_or(str::is_empty) {
            break;
        }
    }
    Ok(classify_matches(matches, true))
}

pub(crate) fn scan_issues(
    io: &mut impl GitHubIo,
    repository: &str,
    task_id: &str,
) -> Result<Identity> {
    let mut matches = Vec::new();
    let marker = marker_prefix(task_id);
    for page in 1..=100 {
        let listed = io.rest(
            "GET",
            &format!("/repos/{repository}/issues?state=all&per_page=100&page={page}"),
            None,
        )?;
        let Some(items) = listed.as_array() else {
            return Ok(Identity::Unknown);
        };
        for item in items {
            if item
                .get("pull_request")
                .is_some_and(|value| !value.is_null())
            {
                continue;
            }
            if item.get("body").is_none() || !item["number"].is_i64() {
                return Ok(Identity::Unknown);
            }
            let Some(body) = item["body"].as_str().filter(|s| s.contains(&marker)) else {
                continue;
            };
            let id = item["node_id"].as_str().or_else(|| item["id"].as_str());
            let url = item["html_url"].as_str().or_else(|| item["url"].as_str());
            let Some(remote) = remote_from(item, id, url, body) else {
                return Ok(Identity::Unknown);
            };
            if item["user"]["id"] != io.bot_id()?
                || !super::verification::is_valid_issue_url(&remote.url, repository)
                || !remote.url.ends_with(&format!("/{}", remote.number))
            {
                return Ok(Identity::Unknown);
            }
            matches.push(remote);
        }
        if items.len() < 100 {
            return Ok(classify_matches(matches, false));
        }
    }
    Ok(classify_matches(matches, true))
}

fn remote_from(
    node: &Value,
    id: Option<&str>,
    url: Option<&str>,
    body: &str,
) -> Option<RemoteObject> {
    Some(RemoteObject {
        id: id?.to_owned(),
        number: node["number"].as_i64().filter(|number| *number > 0)?,
        url: url?.to_owned(),
        title: node["title"].as_str()?.to_owned(),
        body: body.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(body: &str) -> RemoteObject {
        RemoteObject {
            id: "D1".into(),
            number: 4,
            url: "https://github.com/acme/repo/discussions/4".into(),
            title: "Title".into(),
            body: body.into(),
        }
    }

    #[test]
    fn marker_is_stable_and_replaced_in_place() {
        let first = body_with_marker("Decision", &"a".repeat(32), "digest-a").unwrap();
        let again = body_with_marker(&first, &"a".repeat(32), "digest-a").unwrap();
        assert_eq!(first, again);
        let revised = body_with_marker(&first, &"a".repeat(32), "digest-b").unwrap();
        assert!(revised.contains(&marker_prefix(&"a".repeat(32))));
        assert_eq!(revised.matches(&marker_prefix(&"a".repeat(32))).count(), 1);
        assert!(revised.starts_with("Decision\n"));
        assert!(body_with_marker(&"x".repeat(65_000), &"b".repeat(32), "d").is_err());
    }

    #[test]
    fn truncated_scan_is_not_absence() {
        assert_eq!(classify_matches(vec![], true), Identity::Unknown);
        assert_eq!(classify_matches(vec![remote("a")], true), Identity::Unknown);
        assert_eq!(classify_matches(vec![], false), Identity::None);
        assert!(matches!(
            classify_matches(vec![remote("a"), remote("b")], false),
            Identity::Ambiguous
        ));
    }
}
