//! Verified GitHub publication records for Discussions and Issues.

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::Db;
use crate::{id, now};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    pub id: String,
    pub task_id: String,
    pub repository: String,
    pub target_type: String,
    pub remote_id: Option<String>,
    pub remote_number: Option<i64>,
    pub remote_url: String,
    pub source_version: i64,
    pub source_digest: String,
    pub publication_digest: String,
    pub title: String,
    pub telegram_summary: String,
    pub review_verdict: Option<String>,
    pub assets_json: String,
    pub published_at: i64,
    pub verified_at: Option<i64>,
}

impl Publication {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            task_id: row.get("task_id")?,
            repository: row.get("repository")?,
            target_type: row.get("target_type")?,
            remote_id: row.get("remote_id")?,
            remote_number: row.get("remote_number")?,
            remote_url: row.get("remote_url")?,
            source_version: row.get("source_version")?,
            source_digest: row.get("source_digest")?,
            publication_digest: row.get("publication_digest")?,
            title: row.get("title")?,
            telegram_summary: row.get("telegram_summary")?,
            review_verdict: row.get("review_verdict")?,
            assets_json: row.get("assets_json")?,
            published_at: row.get("published_at")?,
            verified_at: row.get("verified_at")?,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewPublication {
    pub task_id: String,
    pub repository: String,
    pub target_type: String,
    pub remote_id: Option<String>,
    pub remote_number: Option<i64>,
    pub remote_url: String,
    pub source_version: i64,
    pub source_digest: String,
    pub publication_digest: String,
    pub title: String,
    pub telegram_summary: String,
    pub review_verdict: Option<String>,
    pub assets_json: String,
    pub verified_at: Option<i64>,
}

impl Db<'_> {
    pub fn upsert_publication(&self, pub_rec: &NewPublication) -> Result<Publication> {
        ensure!(
            matches!(pub_rec.target_type.as_str(), "discussion" | "issue"),
            "Invalid GitHub publication target_type: {}. Expected discussion or issue.",
            pub_rec.target_type
        );
        let pub_id = id();
        let published_at = now();
        let assets_json = if pub_rec.assets_json.trim().is_empty() {
            "[]"
        } else {
            pub_rec.assets_json.as_str()
        };
        self.query_row(
            "INSERT INTO github_publications (
                id, task_id, repository, target_type, remote_id, remote_number,
                remote_url, source_version, source_digest, publication_digest,
                title, telegram_summary, review_verdict, assets_json,
                published_at, verified_at
             ) VALUES (
                ?, ?, ?, ?, ?, ?,
                ?, ?, ?, ?,
                ?, ?, ?, ?,
                ?, ?
             )
             ON CONFLICT(task_id, target_type, source_version, source_digest) DO UPDATE SET
                repository = excluded.repository,
                remote_id = COALESCE(excluded.remote_id, github_publications.remote_id),
                remote_number = COALESCE(excluded.remote_number, github_publications.remote_number),
                remote_url = excluded.remote_url,
                publication_digest = excluded.publication_digest,
                title = excluded.title,
                telegram_summary = excluded.telegram_summary,
                review_verdict = COALESCE(excluded.review_verdict, github_publications.review_verdict),
                assets_json = excluded.assets_json,
                published_at = excluded.published_at,
                verified_at = CASE
                    WHEN excluded.verified_at IS NOT NULL THEN excluded.verified_at
                    WHEN github_publications.publication_digest = excluded.publication_digest
                        THEN github_publications.verified_at
                    ELSE NULL
                END RETURNING *",
            params![
                pub_id,
                pub_rec.task_id,
                pub_rec.repository,
                pub_rec.target_type,
                pub_rec.remote_id,
                pub_rec.remote_number,
                pub_rec.remote_url,
                pub_rec.source_version,
                pub_rec.source_digest,
                pub_rec.publication_digest,
                pub_rec.title,
                pub_rec.telegram_summary,
                pub_rec.review_verdict,
                assets_json,
                published_at,
                pub_rec.verified_at
            ],
            Publication::from_row,
        )
        .optional()?
        .context("Upserted GitHub publication could not be loaded.")
    }

    #[cfg(test)]
    pub(crate) fn mark_publication_verified(
        &self,
        id: &str,
        verified_at: i64,
    ) -> Result<Publication> {
        self.query_row(
            "UPDATE github_publications SET verified_at = ? WHERE id = ? RETURNING *",
            params![verified_at, id],
            Publication::from_row,
        )
        .optional()?
        .with_context(|| format!("GitHub publication not found: {id}"))
    }

    pub fn latest_publication(
        &self,
        task_id: &str,
        target_type: Option<&str>,
    ) -> Result<Option<Publication>> {
        Ok(self
            .query_row(
                "SELECT * FROM github_publications
             WHERE task_id = ?1 AND (?2 IS NULL OR target_type = ?2)
             ORDER BY source_version DESC, published_at DESC, rowid DESC
             LIMIT 1",
                params![task_id, target_type],
                Publication::from_row,
            )
            .optional()?)
    }

    pub(crate) fn editor_confirmed_event(&self, task: &super::Task) -> Result<i64> {
        let target = crate::github_editor::context::recommended_target(task).as_str();
        let progress = self.meta(&format!("editor_progress:{}:{target}", task.id))?;
        if progress["revision"] == task.revision
            && let (Some(version), Some(digest)) = (
                progress["source_version"].as_i64(),
                progress["source_digest"].as_str(),
            )
            && let Some(publication) =
                self.verified_publication_exact(&task.id, target, version, digest)?
            && progress["publication_digest"] == publication.publication_digest
        {
            return Ok(progress["event_id"].as_i64().unwrap_or(0));
        }
        Ok(0)
    }

    pub fn verified_publication_for_version(
        &self,
        task_id: &str,
        version: i64,
        source_digest: &str,
    ) -> Result<Option<Publication>> {
        // Telegram approval cards carry the document digest. Resolve it to the
        // current event-bound receipt only, never an earlier question or reply.
        let task = self.get(task_id)?;
        let source = crate::github_editor::context::source(self, &task)?;
        if version != crate::github_editor::context::current_source_version(&task)
            || source_digest != source.base_digest && source_digest != source.digest
        {
            return Ok(None);
        }
        self.verified_publication_exact(
            task_id,
            crate::github_editor::context::recommended_target(&task).as_str(),
            version,
            &source.digest,
        )
    }

    /// Verified receipt for one target and the exact source digest.
    /// An older digest, or the other target, is not current.
    pub fn verified_publication_exact(
        &self,
        task_id: &str,
        target_type: &str,
        version: i64,
        source_digest: &str,
    ) -> Result<Option<Publication>> {
        self.query_row(
            "SELECT * FROM github_publications
             WHERE task_id = ?
               AND target_type = ?
               AND source_version = ?
               AND source_digest = ?
               AND verified_at IS NOT NULL
             ORDER BY verified_at DESC, published_at DESC, rowid DESC
             LIMIT 1",
            params![task_id, target_type, version, source_digest],
            Publication::from_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn publication_by_remote(
        &self,
        task_id: &str,
        target_type: &str,
    ) -> Result<Option<Publication>> {
        self.latest_publication(task_id, Some(target_type))
    }

    pub fn list_publications(&self, task_id: &str) -> Result<Vec<Publication>> {
        self.rows(
            "SELECT * FROM github_publications
             WHERE task_id = ?
             ORDER BY source_version DESC, published_at DESC, rowid DESC",
            [task_id],
            Publication::from_row,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Task;
    use serde_json::json;

    fn add_task(db: &Db<'_>) -> Result<Task> {
        db.add_local(
            &json!({
                "title": "Publication test task",
                "objective": "Exercise GitHub publication store.",
                "constraints": "Keep schema compatible.",
                "acceptance_criteria": "Verified lookups match exact digest."
            }),
            json!({}),
        )
    }

    fn new_pub(
        task_id: &str,
        target_type: &str,
        version: i64,
        source_digest: &str,
        pub_digest: &str,
        remote_url: &str,
    ) -> NewPublication {
        NewPublication {
            task_id: task_id.to_owned(),
            repository: "owner/repo".to_owned(),
            target_type: target_type.to_owned(),
            remote_id: Some("D_kwDO123".to_owned()),
            remote_number: Some(7),
            remote_url: remote_url.to_owned(),
            source_version: version,
            source_digest: source_digest.to_owned(),
            publication_digest: pub_digest.to_owned(),
            title: format!("Summary {version}"),
            telegram_summary: format!("Round {version} ready."),
            review_verdict: Some("pass".to_owned()),
            assets_json: String::new(),
            verified_at: None,
        }
    }

    #[test]
    fn upsert_is_idempotent_and_clears_verification_on_digest_change() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = add_task(db)?;
            let first = db.upsert_publication(&new_pub(
                &task.id,
                "discussion",
                1,
                "src-v1",
                "pub-a",
                "https://github.com/owner/repo/discussions/7",
            ))?;
            assert_eq!(first.assets_json, "[]");
            assert_eq!(first.verified_at, None);

            let verified = db.mark_publication_verified(&first.id, 1234)?;
            assert_eq!(verified.verified_at, Some(1234));

            // Same publication_digest keeps verified_at and row id.
            let same = db.upsert_publication(&new_pub(
                &task.id,
                "discussion",
                1,
                "src-v1",
                "pub-a",
                "https://github.com/owner/repo/discussions/7",
            ))?;
            assert_eq!(same.id, first.id);
            assert_eq!(same.verified_at, Some(1234));

            // New publication_digest with verified_at=None clears stale verification.
            let mut changed = new_pub(
                &task.id,
                "discussion",
                1,
                "src-v1",
                "pub-b",
                "https://github.com/owner/repo/discussions/7",
            );
            changed.remote_id = None;
            changed.remote_number = None;
            let updated = db.upsert_publication(&changed)?;
            assert_eq!(updated.id, first.id);
            assert_eq!(updated.publication_digest, "pub-b");
            assert_eq!(updated.remote_id.as_deref(), Some("D_kwDO123"));
            assert_eq!(updated.remote_number, Some(7));
            assert_eq!(updated.verified_at, None);

            assert!(
                db.upsert_publication(&new_pub(
                    &task.id,
                    "pr",
                    1,
                    "src-v1",
                    "pub-c",
                    "https://github.com/owner/repo/pull/1",
                ))
                .is_err()
            );
            Ok(())
        })
    }

    #[test]
    fn verified_lookup_rejects_unverified_and_mismatched_rows() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = add_task(db)?;
            let source = crate::github_editor::context::source(db, &task)?;
            let version = crate::github_editor::context::current_source_version(&task);
            let issue = db.upsert_publication(&new_pub(
                &task.id,
                "issue",
                version,
                &source.digest,
                "pub-i2",
                "https://github.com/owner/repo/issues/9",
            ))?;
            let disc = db.upsert_publication(&new_pub(
                &task.id,
                "discussion",
                version,
                &source.digest,
                "pub-d2",
                "https://github.com/owner/repo/discussions/7",
            ))?;

            // Unverified rows are rejected.
            assert!(
                db.verified_publication_for_version(&task.id, version, &source.digest)?
                    .is_none()
            );

            // Verify issue first -> returns issue.
            db.mark_publication_verified(&issue.id, 2000)?;
            assert_eq!(
                db.verified_publication_for_version(&task.id, version, &source.base_digest)?
                    .map(|p| p.id),
                Some(issue.id.clone())
            );

            // Wrong version or wrong digest returns None.
            assert!(
                db.verified_publication_for_version(&task.id, version + 1, &source.digest)?
                    .is_none()
            );
            assert!(
                db.verified_publication_for_version(&task.id, version, "wrong-digest")?
                    .is_none()
            );

            // A Discussion receipt cannot replace a development Issue.
            db.mark_publication_verified(&disc.id, 2001)?;
            assert_eq!(
                db.verified_publication_for_version(&task.id, version, &source.base_digest)?
                    .map(|p| p.id),
                Some(issue.id)
            );
            Ok(())
        })
    }

    #[test]
    fn publication_by_remote_reuses_latest_target_across_versions() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = add_task(db)?;
            let mut v1 = new_pub(
                &task.id,
                "discussion",
                1,
                "src-v1",
                "pub-1",
                "https://github.com/owner/repo/discussions/7",
            );
            v1.remote_id = Some("D_orig".to_owned());
            v1.remote_number = Some(7);
            db.upsert_publication(&v1)?;

            let mut v2 = new_pub(
                &task.id,
                "discussion",
                2,
                "src-v2",
                "pub-2",
                "https://github.com/owner/repo/discussions/7",
            );
            v2.remote_id = Some("D_orig".to_owned());
            v2.remote_number = Some(7);
            let v2_row = db.upsert_publication(&v2)?;

            let mut issue_v1 = new_pub(
                &task.id,
                "issue",
                1,
                "src-v1",
                "pub-i1",
                "https://github.com/owner/repo/issues/12",
            );
            issue_v1.remote_id = Some("I_orig".to_owned());
            issue_v1.remote_number = Some(12);
            db.upsert_publication(&issue_v1)?;

            let remote_disc = db
                .publication_by_remote(&task.id, "discussion")?
                .expect("discussion remote");
            assert_eq!(remote_disc.id, v2_row.id);
            assert_eq!(remote_disc.remote_id.as_deref(), Some("D_orig"));
            assert_eq!(remote_disc.remote_number, Some(7));

            let remote_issue = db
                .publication_by_remote(&task.id, "issue")?
                .expect("issue remote");
            assert_eq!(remote_issue.remote_id.as_deref(), Some("I_orig"));
            assert_eq!(remote_issue.remote_number, Some(12));

            assert_eq!(
                db.latest_publication(&task.id, None)?.map(|p| p.id),
                Some(v2_row.id)
            );
            assert_eq!(db.list_publications(&task.id)?.len(), 3);
            Ok(())
        })
    }
}
