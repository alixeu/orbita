//! Pure data contracts, validation rules, and canonical digesting for the
//! GitHub editor publication workflow.

use std::collections::HashSet;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::verification::{contains_secret_or_unredacted, is_valid_release_asset_url};
use crate::settings::digest;

pub const MAX_TITLE_CHARS: usize = 240;
pub const MAX_BODY_CHARS: usize = 65_000;
pub const MAX_TELEGRAM_SUMMARY_CHARS: usize = 1_000;
pub const MAX_COMMENT_CHARS: usize = 65_000;
pub const MAX_ASSET_ID_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationTarget {
    Discussion,
    Issue,
}

impl PublicationTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discussion => "discussion",
            Self::Issue => "issue",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetRef {
    pub id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicationSubmission {
    pub task_id: String,
    pub target: PublicationTarget,
    pub version: i64,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub assets: Vec<AssetRef>,
    pub telegram_summary: String,
    pub source_digest: String,
    #[serde(default)]
    pub comments: Vec<EditorComment>,
}

/// Keys identify immutable Discussion contributions across retries and revisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorComment {
    pub body: String,
    pub key: Option<String>,
    pub reply_to: Option<String>,
}

impl EditorComment {
    pub fn key(&self) -> String {
        self.key
            .clone()
            .unwrap_or_else(|| digest(&json!(self.body)))
    }

    pub fn validate(&self, target: PublicationTarget) -> Result<()> {
        validate_text_field("comment", &self.body, MAX_COMMENT_CHARS)?;
        if target == PublicationTarget::Issue {
            ensure!(
                self.reply_to.is_none() && self.key.is_none(),
                "Thread keys are for Discussions only."
            );
        } else {
            for key in self.key.iter().chain(self.reply_to.iter()) {
                validate_asset_id(key)?;
            }
            ensure!(
                self.reply_to.is_none() || self.key.is_some(),
                "A reply needs its own stable key."
            );
            ensure!(
                self.marked_body().chars().count() <= MAX_COMMENT_CHARS,
                "Comment including its marker is too long."
            );
        }
        Ok(())
    }

    pub fn marked_body(&self) -> String {
        format!(
            "{}\n\n<!-- pi-loop-comment:{} -->",
            self.body.trim_end(),
            self.key()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualDraft {
    pub asset_id: String,
    pub title: String,
    pub html: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtaskResult {
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub risks_and_constraints: Vec<String>,
    #[serde(default)]
    pub disagreements: Vec<String>,
    #[serde(default)]
    pub citations: Vec<String>,
    #[serde(default)]
    pub visual_drafts: Vec<VisualDraft>,
}

/// Staged draft assembled inside a root editor session via `prepare_*` tools
/// before `submit_publication` validates and commits the final submission.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedDraft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<PublicationTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default)]
    pub comments: Vec<EditorComment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_summary: Option<String>,
    #[serde(default)]
    pub assets: Vec<AssetRef>,
}

/// Validate that an asset identifier matches ASCII `[A-Za-z0-9_-]{1,64}`.
pub fn validate_asset_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.len() <= MAX_ASSET_ID_LEN,
        "Invalid asset id: length must be between 1 and {MAX_ASSET_ID_LEN} characters."
    );
    ensure!(
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "Invalid asset id '{id}': only ASCII letters, digits, '_' and '-' are allowed."
    );
    Ok(())
}

fn validate_text_field(label: &str, value: &str, max_chars: usize) -> Result<()> {
    ensure!(!value.trim().is_empty(), "{label} must not be empty.");
    ensure!(!value.contains('\0'), "{label} must not contain NUL bytes.");
    ensure!(
        value.chars().count() <= max_chars,
        "{label} exceeds maximum length of {max_chars} characters."
    );
    ensure!(
        !contains_secret_or_unredacted(value),
        "Redaction check failed: {label} contains an unredacted secret or token."
    );
    Ok(())
}

/// Validate a publication submission against expected task metadata and repository rules.
pub fn validate_submission(
    sub: &PublicationSubmission,
    expected_task_id: &str,
    expected_version: i64,
    expected_source_digest: Option<&str>,
    repository: &str,
) -> Result<()> {
    ensure!(
        !expected_task_id.trim().is_empty() && sub.task_id == expected_task_id,
        "Submission task_id '{}' does not match expected task_id '{expected_task_id}'.",
        sub.task_id
    );
    ensure!(
        sub.version == expected_version,
        "Stale submission version {}: expected version {expected_version}.",
        sub.version
    );
    ensure!(
        !sub.source_digest.trim().is_empty(),
        "Submission source_digest must not be empty."
    );
    if let Some(expected) = expected_source_digest {
        ensure!(
            sub.source_digest == expected,
            "Stale submission source_digest '{}': expected '{expected}'.",
            sub.source_digest
        );
    }

    validate_text_field("title", &sub.title, MAX_TITLE_CHARS)?;
    validate_text_field("body", &sub.body, MAX_BODY_CHARS)?;
    validate_text_field(
        "telegram_summary",
        &sub.telegram_summary,
        MAX_TELEGRAM_SUMMARY_CHARS,
    )?;

    let mut keys = HashSet::new();
    for comment in &sub.comments {
        comment.validate(sub.target)?;
        if sub.target == PublicationTarget::Discussion {
            ensure!(keys.insert(comment.key()), "Duplicate comment key.");
        }
    }

    let mut seen_ids = HashSet::new();
    for asset in &sub.assets {
        validate_asset_id(&asset.id)?;
        ensure!(
            seen_ids.insert(asset.id.as_str()),
            "Duplicate asset id '{}' in submission.",
            asset.id
        );
        ensure!(
            is_valid_release_asset_url(&asset.url, repository),
            "Invalid asset URL for asset '{}': URL must use HTTPS and point to https://github.com/{repository}/releases/download/.",
            asset.id
        );
        if let Some(alt) = &asset.alt {
            ensure!(
                !contains_secret_or_unredacted(alt),
                "Redaction check failed: asset '{}' alt text contains an unredacted secret or token.",
                asset.id
            );
            ensure!(
                !alt.contains('\0'),
                "Asset '{}' alt text must not contain NUL bytes.",
                asset.id
            );
        }
    }

    Ok(())
}

/// Compute a deterministic SHA-256 digest over the canonical fields of a submission.
pub fn publication_digest(sub: &PublicationSubmission) -> String {
    let assets: Vec<_> = sub
        .assets
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "url": a.url,
                "alt": a.alt,
            })
        })
        .collect();
    digest(&json!({
        "target": sub.target.as_str(),
        "version": sub.version,
        "source_digest": sub.source_digest,
        "title": sub.title,
        "body": sub.body,
        "assets": assets,
        "telegram_summary": sub.telegram_summary,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_submission() -> PublicationSubmission {
        PublicationSubmission {
            task_id: "task-123".to_owned(),
            target: PublicationTarget::Discussion,
            version: 2,
            title: "Design proposal for editor pipeline".to_owned(),
            body: "## Summary\n\nDetailed proposal content.".to_owned(),
            assets: vec![AssetRef {
                id: "arch-diagram_1".to_owned(),
                url: "https://github.com/Acme/Repo/releases/download/assets-v1/arch.png".to_owned(),
                alt: Some("Architecture diagram".to_owned()),
            }],
            telegram_summary: "Proposal v2 is ready for review.".to_owned(),
            source_digest: "abc123digest".to_owned(),
            comments: vec![EditorComment {
                body: "Revision 2 addresses reviewer feedback.".to_owned(),
                key: None,
                reply_to: None,
            }],
        }
    }

    #[test]
    fn validates_asset_ids() {
        assert!(validate_asset_id("diagram_01-final").is_ok());
        assert!(validate_asset_id(&"a".repeat(64)).is_ok());
        assert!(validate_asset_id("").is_err());
        assert!(validate_asset_id(&"a".repeat(65)).is_err());
        assert!(validate_asset_id("bad.id").is_err());
        assert!(validate_asset_id("bad/id").is_err());
        assert!(validate_asset_id("bad id").is_err());
        assert!(validate_asset_id("中文").is_err());
    }

    #[test]
    fn accepts_valid_submission_with_case_insensitive_repo() {
        let sub = sample_submission();
        assert!(
            validate_submission(&sub, "task-123", 2, Some("abc123digest"), "acme/repo").is_ok()
        );
        assert!(validate_submission(&sub, "task-123", 2, None, "ACME/REPO").is_ok());
    }

    #[test]
    fn rejects_mismatched_metadata_and_empty_or_oversized_fields() {
        let sub = sample_submission();
        assert!(validate_submission(&sub, "other", 2, Some("abc123digest"), "acme/repo").is_err());
        assert!(
            validate_submission(&sub, "task-123", 3, Some("abc123digest"), "acme/repo").is_err()
        );
        assert!(validate_submission(&sub, "task-123", 2, Some("wrong"), "acme/repo").is_err());

        let mut bad = sub.clone();
        bad.title = "   ".to_owned();
        assert!(validate_submission(&bad, "task-123", 2, None, "acme/repo").is_err());

        let mut bad = sub.clone();
        bad.title = "t".repeat(MAX_TITLE_CHARS + 1);
        assert!(validate_submission(&bad, "task-123", 2, None, "acme/repo").is_err());

        let mut bad = sub.clone();
        bad.body = String::new();
        assert!(validate_submission(&bad, "task-123", 2, None, "acme/repo").is_err());

        let mut bad = sub.clone();
        bad.body = "b".repeat(MAX_BODY_CHARS + 1);
        assert!(validate_submission(&bad, "task-123", 2, None, "acme/repo").is_err());

        let mut bad = sub.clone();
        bad.telegram_summary = " ".to_owned();
        assert!(validate_submission(&bad, "task-123", 2, None, "acme/repo").is_err());

        let mut bad = sub;
        bad.telegram_summary = "s".repeat(MAX_TELEGRAM_SUMMARY_CHARS + 1);
        assert!(validate_submission(&bad, "task-123", 2, None, "acme/repo").is_err());
    }

    #[test]
    fn rejects_unredacted_secrets_in_all_text_fields() {
        let secret = format!("Authorization: Bearer {}", "x".repeat(16));
        let gh_token = format!("ghp_{}", "a".repeat(20));

        let mut sub = sample_submission();
        sub.title = format!("Title with {secret}");
        assert!(validate_submission(&sub, "task-123", 2, None, "acme/repo").is_err());

        let mut sub = sample_submission();
        sub.body = format!("Leak {gh_token}");
        assert!(validate_submission(&sub, "task-123", 2, None, "acme/repo").is_err());

        let mut sub = sample_submission();
        sub.telegram_summary = format!("Summary {gh_token}");
        assert!(validate_submission(&sub, "task-123", 2, None, "acme/repo").is_err());

        let mut sub = sample_submission();
        sub.comments[0].body = format!("Comment {secret}");
        assert!(validate_submission(&sub, "task-123", 2, None, "acme/repo").is_err());

        let mut sub = sample_submission();
        sub.assets[0].alt = Some(format!("Alt {gh_token}"));
        assert!(validate_submission(&sub, "task-123", 2, None, "acme/repo").is_err());
    }

    #[test]
    fn rejects_invalid_or_cross_repo_asset_urls_and_duplicates() {
        let mut sub = sample_submission();
        sub.assets[0].url =
            "https://github.com/other/repo/releases/download/v1/arch.png".to_owned();
        assert!(validate_submission(&sub, "task-123", 2, None, "acme/repo").is_err());

        let mut sub = sample_submission();
        sub.assets[0].url = "http://github.com/acme/repo/releases/download/v1/arch.png".to_owned();
        assert!(validate_submission(&sub, "task-123", 2, None, "acme/repo").is_err());

        let mut sub = sample_submission();
        let dup = sub.assets[0].clone();
        sub.assets.push(dup);
        assert!(validate_submission(&sub, "task-123", 2, None, "acme/repo").is_err());
    }

    #[test]
    fn publication_digest_is_deterministic_and_ignores_comments() {
        let a = sample_submission();
        let mut b = sample_submission();
        b.comments[0].body = "Extra history note".to_owned();
        assert_eq!(publication_digest(&a), publication_digest(&b));

        let mut c = sample_submission();
        c.title = "Different title".to_owned();
        assert_ne!(publication_digest(&a), publication_digest(&c));

        let mut d = sample_submission();
        d.target = PublicationTarget::Issue;
        assert_ne!(publication_digest(&a), publication_digest(&d));
    }
}
