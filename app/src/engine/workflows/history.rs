use super::{Workflow, checked_file};
use anyhow::{Context, Result, ensure};
use orbita::{
    Runtime, string,
    workflow::{config, improve},
};
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct HistoryEvent {
    pub task: String,
    pub title: String,
    pub id: i64,
    pub kind: String,
    pub data: Value,
    pub same_definition: bool,
    pub suggestion_current: Option<bool>,
}

/// Prefer events that can actually be adopted, while allowing comparisons
/// against earlier versions. The engine joins evidence to its original hook.
pub fn history(repo: &Path, path: &Path) -> Result<Vec<HistoryEvent>> {
    let active = config::load(path)?;
    let digest = string(&active, "digest")?;
    Runtime::open(repo)?.store.read(|db| {
        let mut query = db.prepare(
            "SELECT e.task_id, coalesce(json_extract(t.spec,'$.title'), e.task_id),
                    e.id, e.kind, e.data, json_extract(t.data,'$.agent_workflow_digest') = ?1 AS same_definition,
                    e.revision, t.revision, t.generation, t.phase IN ('done', 'cancelled'),
                    CASE WHEN json_extract(t.spec, '$.title') GLOB '# Quoted reply · *'
                         THEN CAST(json_extract(t.spec, '$.objective') AS TEXT) END
             FROM events e JOIN tasks t ON e.task_id = t.id
             WHERE t.source <> 'chat' AND json_extract(t.data,'$.agent_workflow_digest') IS NOT NULL
               AND e.kind IN ('workflow_hook','workflow_hook_result','workflow_hook_feedback',
                              'workflow_suggestion','workflow_engine_handoff')
             ORDER BY same_definition DESC, e.id DESC LIMIT 200",
        )?;
        let events = query.query_map([digest], |row| {
            let kind: String = row.get(3)?;
            let data: Value = row.get(4)?;
            let suggestion_current = if kind == "workflow_suggestion" {
                crate::engine::timeline::suggestion_current(
                    row.get(6)?, data["generation"].as_i64(), row.get(7)?, row.get(8)?, row.get(9)?,
                )
            } else {
                None
            };
            Ok(HistoryEvent {
                task: row.get(0)?,
                title: crate::engine::timeline::excerpt(crate::engine::task_title(
                    row.get_ref(1)?.as_str()?,
                    row.get_ref(10)?.as_str_or_null()?.unwrap_or_default(),
                )),
                id: row.get(2)?,
                kind,
                data,
                suggestion_current,
                same_definition: row.get(5)?,
            })
        })?;
        Ok(events.collect::<Result<_, _>>()?)
    })
}

impl Workflow {
    /// The receiver is the unsaved proposal. Apply only the exact pair of
    /// definitions shown in the report, using the engine's atomic file commit.
    pub fn improve(
        &self,
        repo: &Path,
        path: &Path,
        event: &HistoryEvent,
        compared: Option<&Value>,
    ) -> Result<Value> {
        self.ensure_editable()?;
        let rt = Runtime::open(repo)?;
        let task = rt.store.get(&event.task)?;
        let proposal = checked_file(
            &self.definition,
            path.parent().context("Missing workflow directory")?,
        )?;
        if let Some(report) = compared {
            let selected = if report["evidence"].is_null() {
                &report["source"]
            } else {
                &report["evidence"]
            };
            ensure!(
                report["baseline_matches"] == true
                    && selected["task_id"] == event.task
                    && selected["id"] == event.id
                    && task.data.get("agent_workflow_digest") == report.get("original_digest")
                    && report["proposal_digest"] == config::load(proposal.path())?["digest"],
                "The selection or proposal changed. Compare again before applying."
            );
        }
        improve::improve(
            &rt,
            &task,
            path,
            proposal.path(),
            Some(event.id),
            compared.is_some(),
        )
    }
}
