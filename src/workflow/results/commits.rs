use anyhow::Result;
use serde_json::Value;

use super::{MAX_VERSIONS, text, version};
use crate::store::{Db, Task};
use crate::{brainstorming, engine, nonempty_text, settings::commit_sha};

// Both version selection and evidence must exclude interrupted or uncommitted runs.
const RECORDED: &str = "(e.run_id IS NULL OR EXISTS (SELECT 1 FROM runs r WHERE r.id=e.run_id
                  AND r.task_id=e.task_id AND r.revision=e.revision AND r.status='recorded'))";

pub(super) fn read(db: &Db<'_>, task: &Task, policy: &str) -> Result<(Vec<Value>, String)> {
    let data = &task.data;
    let mut versions = Vec::new();
    let mut comparison = Vec::new();
    let mut newer = None;
    // A revision may have many failed attempts. Only the last candidate for
    // each old revision and the current task's exact head belong in the list.
    let history: Vec<(i64, Option<String>)> = db.rows(
        &format!("SELECT revision, coalesce(json_extract(data,'$.validation.head'),
           json_extract(data,'$.head'),json_extract(data,'$.checkpoint'))
         FROM events WHERE id IN (
           SELECT max(e.id) FROM events e WHERE e.task_id=?1 AND e.revision BETWEEN 1 AND ?2-1
             AND e.kind IN ('candidate','checks_passed','check_failed','candidate_approved','review_rejected')
             AND {RECORDED}
           GROUP BY e.revision ORDER BY e.revision DESC LIMIT ?3) ORDER BY revision DESC"),
        (&task.id, task.revision, MAX_VERSIONS),
        |row| row.try_into(),
    )?;
    let current = commit_sha(&data["candidate"]).map(|head| (task.revision, head));
    let prior = history.iter().filter_map(|(n, sha)| {
        let head = sha.as_deref().filter(|s| crate::settings::valid_sha(s))?;
        Some((*n, head))
    });
    for (n, head) in current.into_iter().chain(prior).take(MAX_VERSIONS) {
        let live = n == task.revision;
        let approved = live && engine::review::require_approval(db, task, policy).is_ok();
        let status = if !live {
            "历史候选"
        } else if approved {
            "复核通过"
        } else {
            "候选提交"
        };
        let mut lines = vec![format!("候选提交 · {head}")];
        let mut summary = None;
        // Bind both kinds of evidence to the selected commit. The check log,
        // agent replies and review inputs can contain private material.
        let events: Vec<(String, Value)> = db.rows(
            &format!("SELECT e.kind, e.data FROM events e WHERE e.task_id=?1 AND e.revision=?2
               AND ((e.kind='candidate' AND json_extract(e.data,'$.checkpoint')=?3)
                 OR (e.kind IN ('checks_passed','check_failed','check_evidence_invalid','candidate_approved')
                     AND json_extract(e.data,'$.validation.head')=?3)
                 OR (e.kind='review_rejected' AND json_extract(e.data,'$.head')=?3))
               AND {RECORDED}
             ORDER BY e.id DESC LIMIT 8"),
            (&task.id, n, head),
            |row| row.try_into(),
        )?;
        let mut checked = false;
        let mut reviewed = false;
        for (kind, event) in &events {
            if kind == "candidate" {
                summary = nonempty_text(&event["summary"]);
                break;
            }
            let validation = &event["validation"];
            if !checked
                && validation["revision"] == n
                && (!live || engine::current_receipt(task, validation, policy))
                && let Some(checks) = validation["checks"].as_object()
            {
                checked = true;
                for (name, result) in checks {
                    let verdict = if engine::check_passed(result) {
                        "通过"
                    } else {
                        "未通过"
                    };
                    lines.push(format!("检查 · {name} · {verdict}"));
                }
            }
            let review = &event["review"];
            if !reviewed
                && matches!(kind.as_str(), "candidate_approved" | "review_rejected")
                && review["revision"] == n
                && review["head"] == head
                && (!live
                    || (approved && review == &data["review"])
                    || (kind == "review_rejected" && engine::current_receipt(task, review, policy)))
            {
                reviewed = true;
                let verdict = if kind == "candidate_approved" {
                    "通过"
                } else {
                    "退回"
                };
                let detail = nonempty_text(&review["summary"]).unwrap_or_default();
                lines.push(format!("复核{verdict} · {}", text(detail, 1_000)));
            }
        }
        if live {
            summary = summary.or_else(|| nonempty_text(&data["progress"]));
            if let Some(pr) = data["pr"].as_u64().filter(|_| data["published"] == head) {
                lines.push(format!("PR #{pr}"));
            }
            if brainstorming::merged_delivery(task)
                && let Some(sha) = commit_sha(&data["merge_commit"])
            {
                lines.push(format!("合并提交 · {sha}"));
            }
        }
        let summary = summary.unwrap_or(head);
        let description = if summary == head {
            format!("v{n} · {head}")
        } else {
            format!("v{n} · {head}\n{}", text(summary, 240))
        };
        if let Some(after) = newer {
            comparison.push(format!("{description}\n→ {after}"));
        }
        newer = Some(description);
        versions.push(version(
            n,
            &format!("v{n} · {status}"),
            summary,
            &lines.join("\n"),
        ));
    }
    Ok((versions, comparison.join("\n\n")))
}
