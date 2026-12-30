//! The event log exposes redacted history and exact internal receipts separately.
//! Keep the latter bound to the revision, run and session required by each caller.
use super::{Db, Task};
use crate::{now, orchestration::records::Scope};
use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params, types::FromSql};
use serde_json::{Value, json};

impl Db<'_> {
    pub fn event(
        &self,
        kind: &str,
        data: Value,
        task: Option<&Task>,
        run: Option<&str>,
    ) -> Result<i64> {
        // Serialize Pi callbacks (including async hooks without a running claim)
        // with stop_workflow. Failed and completed runs still carry valid usage.
        if kind == "pi_trace"
            && let Some(task) = task
            && self.scalar::<bool>(
                "SELECT EXISTS(SELECT 1 FROM runs WHERE id=?3 AND task_id=?1 AND revision=?2
                    AND status='cancelled') OR EXISTS(SELECT 1 FROM events
                    WHERE task_id=?1 AND revision=?2 AND kind IN ('workflow_stopped','parent_plan_ended'))",
                params![task.id, task.revision, run],
            )?
        {
            return Err(super::StaleTask(task.id.clone()).into());
        }
        Ok(self.scalar("INSERT INTO events(task_id,revision,run_id,kind,data,created_at) VALUES(?,?,?,?,?,?) RETURNING id",
            params![task.map(|t| &t.id), task.map(|t| t.revision), run, kind, data.to_string(), now()])?)
    }

    pub(crate) fn event_cursor(&self) -> Result<i64> {
        Ok(self.scalar("SELECT coalesce(max(id),0) FROM events", [])?)
    }

    /// Internal receipts retain their original role IDs. Return the last
    /// `limit` entries in commit order, or the full history for -1.
    pub(crate) fn event_bodies(
        &self,
        task_id: &str,
        revision: Option<i64>,
        kind: &str,
        limit: i64,
    ) -> Result<Vec<Value>> {
        let mut rows = self.column(
            "SELECT data FROM events WHERE task_id=?1 AND (?2 IS NULL OR revision=?2)
             AND kind=?3 ORDER BY id DESC LIMIT ?4",
            params![task_id, revision, kind, limit],
        )?;
        rows.reverse();
        Ok(rows)
    }

    pub(crate) fn latest_keyed_event(
        &self,
        task_id: &str,
        kind: &str,
        key: &str,
    ) -> Result<Option<Value>> {
        Ok(self.scalar(
            "SELECT data FROM events WHERE task_id=? AND kind=? AND json_extract(data,'$.key')=?
             ORDER BY id DESC LIMIT 1",
            params![task_id, kind, key],
        ).optional()?)
    }

    pub fn events(
        &self,
        task_id: Option<&str>,
        limit: i64,
        evidence: Option<i64>,
        kind: Option<&str>,
    ) -> Result<Vec<Value>> {
        let events: Vec<Value> = self.column("SELECT json_object('id',id,'task_id',task_id,'revision',revision,'run_id',run_id,'kind',kind,
            'data',json(data),'created_at',created_at) FROM events WHERE (?1 IS NULL OR task_id=?1) AND
            (?2 IS NULL OR id=?2) AND (?3 IS NULL OR kind=?3) ORDER BY id DESC LIMIT ?4",
            params![task_id, evidence, kind, limit])?;
        Ok(events.into_iter().map(Self::public_event).collect())
    }

    fn public_event(mut event: Value) -> Value {
        let data = &mut event["data"];
        if let Some(role) = data["loop_role"].as_str() {
            data["loop_role"] = json!(crate::settings::agents::public_role(role));
        }
        crate::settings::agents::public_routes(data);
        for field in ["role_id", "requester"] {
            if let Some(id) = data[field].as_str() {
                data[field] = json!(crate::settings::agents::public_role_id(id));
            }
        }
        if data["step"].as_str() == Some("overall")
            && let Some(results) = data["results"].as_array_mut()
        {
            for result in results {
                if let Some(role) = result["role"].as_str() {
                    result["role"] = json!(crate::settings::agents::public_role(role));
                }
            }
        }
        if data["phase"] != "research_analyze"
            && let Some(role) = data["role"].as_str()
        {
            data["role"] = json!(crate::settings::agents::public_role(role));
        }
        event
    }

    pub(crate) fn pi_session_events(&self, task_id: &str) -> Result<Vec<Value>> {
        self.events(Some(task_id), -1, None, Some("pi_session"))
    }

    pub fn event_index(
        &self,
        task_id: &str,
        limit: i64,
        before: Option<i64>,
    ) -> Result<Vec<Value>> {
        self.column(
            "SELECT json_object('id',id,'kind',kind,'revision',revision) FROM events
            WHERE task_id=?1 AND (?2 IS NULL OR id<?2) ORDER BY id DESC LIMIT ?3",
            params![task_id, before, limit],
        )
    }

    // Missing grants must propagate QueryReturnedNoRows so that recovery does
    // not consume a business retry. Direct grants also need the exact event ID.
    pub(crate) fn authorization_receipt<T: FromSql>(
        &self,
        task: &Task,
        kind: &str,
    ) -> Result<(i64, T)> {
        Ok(self.query_row(
            "SELECT id,data FROM events WHERE task_id=?1 AND revision=?2
            AND kind=?3 ORDER BY id DESC LIMIT 1",
            params![task.id, task.revision, kind],
            |row| row.try_into(),
        )?)
    }

    pub(crate) fn session_receipt(&self, task: &Task, run: &str, phase: &str) -> Result<Value> {
        self.run_receipt(task, run, "pi_session", Some(phase))
            .optional()
            .map(|row| row.unwrap_or_else(|| json!({})))
            .context("Read the session identity for the frozen candidate.")
    }

    pub(crate) fn run_receipt(
        &self,
        task: &Task,
        run: &str,
        kind: &str,
        phase: Option<&str>,
    ) -> rusqlite::Result<Value> {
        self.scalar(
            "SELECT data FROM events WHERE task_id=?1 AND revision=?2 AND run_id=?3 AND kind=?4
             AND (?5 IS NULL OR json_extract(data,'$.phase')=?5) ORDER BY id DESC LIMIT 1",
            params![task.id, task.revision, run, kind, phase],
        )
    }

    // The newest snapshot per request, in original request order. The generation
    // filter is omitted only to replay an already answered call in a later run.
    pub(crate) fn decision_receipts(
        &self,
        task: &Task,
        generation: Option<i64>,
    ) -> Result<Vec<Value>> {
        self.column(
            "SELECT data FROM events WHERE id IN (
            SELECT max(id) FROM events WHERE task_id=?1 AND revision=?2
              AND kind IN ('decision_requested','decision_partial','decision_answered')
              AND EXISTS (SELECT 1 FROM runs r WHERE r.id=events.run_id
                AND r.task_id=events.task_id AND r.revision=events.revision
                AND r.generation=json_extract(events.data,'$.generation')
                AND r.status IN ('running','recorded','interrupted'))
              AND json_extract(data,'$.kind')='workflow'
              AND json_extract(data,'$.work_version') IS ?3
              AND json_extract(data,'$.epoch') IS ?4
              AND (?5 IS NULL OR json_extract(data,'$.generation')=?5)
            GROUP BY json_extract(data,'$.request_id'))
         ORDER BY json_extract(data,'$.position')",
            params![
                task.id,
                task.revision,
                task.data["work_version"].as_i64(),
                task.data["work_state"]["epoch"].as_i64(),
                generation
            ],
        )
    }

    // Development follows commits within a revision. Research also pins the baseline and epoch.
    pub(crate) fn work_memory(&self, task: &Task, scope: &Value) -> Result<Vec<Value>> {
        self.column(
            "SELECT data FROM events WHERE task_id=?1 AND revision=?2 AND kind='work_memory'
                AND json_extract(data,'$.version')=?3
                AND json_extract(data,'$.logical_thread')=?4
                AND (?5 OR (json_extract(data,'$.base') IS ?6
                    AND coalesce(json_extract(data,'$.epoch'),1)=?7))
             ORDER BY id DESC",
            params![
                task.id,
                task.revision,
                scope["version"].as_i64(),
                scope["logical_thread"].as_str(),
                !task.brainstorming_delivery(),
                scope["base"].as_str(),
                scope["epoch"].as_i64()
            ],
        )
    }

    pub(crate) fn staged_drafts(&self, scope: &Scope, limit: i64) -> Result<Vec<Value>> {
        self.column(
            "SELECT data FROM events WHERE task_id=?1 AND revision=?2
             AND kind='brainstorm_candidate_staged' AND json_extract(data,'$.version')=?3
             AND json_extract(data,'$.epoch')=?4 ORDER BY id DESC LIMIT ?5",
            params![
                scope.task_id,
                scope.revision,
                scope.version,
                scope.epoch,
                limit
            ],
        )
    }

    // The original acceptance survives review rounds. Validation belongs only
    // to the latest draft in this exact review scope.
    pub(crate) fn draft_history(&self, task: &Task, scope: &Value) -> Result<(Value, Value)> {
        let original = self
            .scalar(
                "SELECT coalesce(json_extract(data,'$.original_acceptance'),
                             json_extract(data,'$.content.implementation_acceptance'))
             FROM events WHERE task_id=?1 AND revision=?2 AND kind='brainstorm_candidate_staged'
             AND json_extract(data,'$.version') IS ?3 AND json_extract(data,'$.base') IS ?4
             AND json_extract(data,'$.epoch')=?5 AND json_extract(data,'$.role_id')=?6
             AND (json_type(data,'$.content.implementation_acceptance')='array'
                  OR json_type(data,'$.original_acceptance')='array')
             ORDER BY id LIMIT 1",
                params![
                    task.id,
                    task.revision,
                    scope["version"].as_i64(),
                    scope["base"].as_str(),
                    scope["epoch"].as_i64(),
                    scope["role_id"].as_str()
                ],
            )
            .optional()?
            .unwrap_or_default();
        let hash = crate::string(scope, "scope_hash")?;
        let mut latest: Value = self
            .scalar(
                "SELECT data FROM events WHERE task_id=?1 AND revision=?2
             AND kind='brainstorm_candidate_staged' AND json_extract(data,'$.scope_hash')=?3
             ORDER BY id DESC LIMIT 1",
                params![task.id, task.revision, hash],
            )
            .optional()?
            .unwrap_or_default();
        if latest["candidate_version"].is_number() {
            let check: Value = self
                .scalar(
                    "SELECT data FROM events WHERE task_id=?1 AND revision=?2
                 AND kind='brainstorm_candidate_validation' AND json_extract(data,'$.scope_hash')=?3
                 AND json_extract(data,'$.candidate_version')=?4 ORDER BY id DESC LIMIT 1",
                    params![
                        task.id,
                        task.revision,
                        hash,
                        latest["candidate_version"].as_i64()
                    ],
                )
                .optional()?
                .unwrap_or_default();
            for field in ["checked", "errors", "receipt_only"] {
                latest[field] = check[field].clone();
            }
        }
        Ok((original, latest))
    }
}
