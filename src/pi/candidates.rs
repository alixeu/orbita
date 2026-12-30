//! Drafts are inert author data. Only this turn's explicit request can send a repair to review.
use anyhow::{Context, Result, ensure};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Report, redact_value};
use crate::store::{Db, StaleTask, Store, Task};
use crate::{brainstorming, settings::digest};

pub(super) mod checkout;
pub(super) mod preflight;
mod repair;
#[cfg(test)]
mod tests;
mod workspace;
pub(super) use workspace::Workspace;

// Never persist an executable batch for later replay. In particular, approval,
// review, coordination and dispatch calls have no representation here.
const FIELDS: &[(&str, &str)] = &[
    ("document", "documents"),
    ("add_acceptance", "implementation_acceptance"),
];

fn field(name: &str) -> Option<&'static str> {
    FIELDS
        .iter()
        .find(|(op, _)| *op == name)
        .map(|(_, key)| *key)
}

fn restored_file_summary(docs: &[Value]) -> Vec<Value> {
    docs.iter()
        .filter_map(|doc| {
            let path = doc["path"].as_str()?;
            let text = doc["text"].as_str()?;
            Some(json!({
                "path": path,
                "bytes": text.len(),
                "han": brainstorming::inspection::count_han(text),
                "lines": text.lines().count(),
                "sha256": format!("{:x}", Sha256::digest(text.as_bytes())),
            }))
        })
        .collect()
}

fn content(actions: &[Value]) -> Value {
    let mut data = json!({});
    for action in actions {
        if let Some(key) = action["name"].as_str().and_then(field) {
            if data.get(key).is_none() {
                data[key] = json!([]);
            }
            data[key]
                .as_array_mut()
                .unwrap()
                .push(action["args"].clone());
        }
    }
    data
}

fn hashes(data: &Value) -> Value {
    let documents: Vec<_> = crate::array_items(&data["documents"]).map(|doc| {
        json!({"path":doc["path"],"sha256":format!("{:x}", Sha256::digest(doc["text"].as_str().unwrap_or_default().as_bytes()))})
    }).collect();
    json!({"files":documents,"content":digest(data)})
}

fn valid_hashes(event: &Value) -> bool {
    let expected = hashes(&event["content"]);
    let saved = &event["hashes"];
    saved["files"] == expected["files"] && saved["content"] == expected["content"]
}

fn restore_required(phase: &str, task: &Task, context: &Value) -> bool {
    if context["untrusted_candidate"]["retained_for_revision"] == true {
        return true;
    }
    context["untrusted_review"]["status"] == "revise"
        && context["untrusted_review"] == task.data["brainstorm_review"]
        && task.data["brainstorm_candidate"]["step"]
            .as_str()
            .is_none_or(|step| {
                Some(step) == phase.strip_prefix("brainstorm_")
                    || (phase == "brainstorm_synthesize" && step == "overall")
            })
}

fn candidate_id(task: &Task, context: &Value) -> Result<String> {
    let mut ids = Vec::new();
    for id in [
        context["untrusted_candidate"]["candidate_id"].as_str(),
        task.data["brainstorm_candidate"]["candidate_id"].as_str(),
        task.data["work_state"]["candidate_id"].as_str(),
    ]
    .into_iter()
    .flatten()
    {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    match ids.as_slice() {
        [] => anyhow::bail!(
            "Returned candidate has no candidate_id. Refusing to restore an earlier draft."
        ),
        [id] => Ok((*id).to_owned()),
        _ => anyhow::bail!(
            "Candidate id conflict between the returned draft and task state. Refusing to restore."
        ),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum CandidateUse {
    Direct,
    AuthorStaged,
    PreserveStaged,
}

/// Hashes identify managed bytes only. Never reuse the prior grant or restore
/// prior contents into another storage location after specification replacement.
pub(crate) fn managed_candidate_hashes(
    db: &Db<'_>,
    task: &Task,
    usage: CandidateUse,
) -> Result<std::collections::BTreeMap<String, String>> {
    crate::brainstorming::verify_lineage(db, task)?;
    let (mode, other) = if matches!(usage, CandidateUse::Direct) {
        ("direct", "staged")
    } else {
        ("staged", "direct")
    };
    // Skip only the other valid mode. A missing or invalid mode must fail verification.
    let latest: Value = db
        .scalar(
            "SELECT data FROM events WHERE task_id=?1 AND revision=?2
         AND kind='brainstorm_candidate_staged'
         AND json_extract(data,'$.storage') IS NOT ?3 ORDER BY id DESC LIMIT 1",
            (&task.id, task.revision, other),
        )
        .optional()?
        .unwrap_or_default();
    if !latest.is_null() {
        ensure!(
            latest["storage"] == mode && valid_hashes(&latest),
            "Managed candidate storage or hash mismatch."
        );
        return crate::array_items(&latest["hashes"]["files"])
            .map(|entry| {
                Ok((
                    crate::string(entry, "path")?.to_owned(),
                    crate::string(entry, "sha256")?.to_owned(),
                ))
            })
            .collect();
    }
    // Before revision isolation, replacement receipts identified bytes still
    // in the shared directory. Preserve them without granting author access.
    let prior = &task.data["previous_candidate_lineage"];
    let shared = match usage {
        CandidateUse::Direct => true,
        CandidateUse::AuthorStaged => false,
        CandidateUse::PreserveStaged => crate::brainstorming::staging_revision(task).is_none(),
    };
    if !shared || prior.is_null() {
        return Ok(Default::default());
    }
    Ok(serde_json::from_value(prior[mode].clone())?)
}

/// The current draft is only for callers authorized to share the lead's context.
pub(crate) fn staged_documents(db: &Db<'_>, task: &Task) -> Result<Vec<Value>> {
    let scope = crate::orchestration::workflow::State::load(&task.data)?.scope(task)?;
    let staged = db.staged_drafts(&scope, 1)?.pop().unwrap_or_default();
    if staged.is_null() {
        return Ok(Vec::new());
    }
    ensure!(valid_hashes(&staged), "Candidate hash mismatch.");
    Ok(staged["content"]["documents"]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

pub(super) struct Writer<'a> {
    store: &'a Store,
    task: &'a Task,
    run: &'a str,
    phase: &'a str,
    scope: Value,
    head: i64,
    previous: Option<Value>,
    workspace: Workspace<'a>,
    first_acceptance: Value,
}

impl<'a> Writer<'a> {
    pub(super) fn open(
        workspace: Workspace<'a>,
        store: &'a Store,
        task: &'a Task,
        run: &'a str,
        phase: &'a str,
        role: &str,
        context: &mut Value,
    ) -> Result<Self> {
        // The same author continues the draft in synthesis after delegation.
        let epoch = crate::orchestration::workflow::State::load(&task.data)?.epoch;
        let mut scope = json!({"epoch":epoch,"role_id":role,"version":context["version"],"base":context["base"],
            "review_hash":digest(&context["untrusted_review"])});
        if let Some(id) = context["untrusted_candidate"]["candidate_id"].as_str() {
            scope["candidate_id"] = json!(id);
        }
        scope["scope_hash"] = json!(digest(&scope));
        scope["phase"] = json!(phase);
        let (first_acceptance, latest) = store.read(|db| db.draft_history(task, &scope))?;
        let mut writer = Self {
            store,
            task,
            run,
            phase,
            scope,
            head: latest["candidate_version"].as_i64().unwrap_or(0),
            previous: None,
            workspace,
            first_acceptance,
        };
        if task.data["brainstorm_review"]["status"] == "revise" {
            ensure!(
                context["untrusted_review"] == task.data["brainstorm_review"],
                "Missing or stale review for the returned candidate."
            );
        }
        if let Some(error) = task.data["action_error"]["message"].as_str() {
            context["untrusted_action_error"] = json!(error);
        }
        if writer.head > 0 && latest["checked"] != true {
            ensure!(valid_hashes(&latest), "Candidate hash mismatch.");
            let mut metadata = latest["content"].clone();
            metadata
                .as_object_mut()
                .context("Invalid candidate metadata.")?
                .remove("documents");
            context["untrusted_failed_draft"] = metadata;
            let note = if latest["dispatch"] == true {
                "Draft files were restored after delegation. Incorporate relevant findings and call request_review when ready."
            } else {
                "Files and metadata were automatically restored. Use inspect_candidate to preflight and read to verify excerpts. Fix the reported issues and call request_review."
            };
            context["untrusted_candidate_repair"] = json!({"candidate_version":writer.head,"sha256":latest["hashes"]["content"],
                "failed_operations":latest["failed_operations"],"errors":latest["errors"],"receipt_only":latest["receipt_only"],
                "restored_files":restored_file_summary(latest["content"]["documents"].as_array().map_or(&[][..],Vec::as_slice)),
                "note":note});
            writer.previous = Some(latest);
        } else if restore_required(phase, task, context) {
            // Never search again with a null review hash. That lookup only hits the
            // first draft and drops every later returned candidate.
            if let Some(previous) = store.read(|db| writer.exact_previous(db, context))? {
                let retained = context["untrusted_candidate"]["retained_for_revision"] == true;
                let note = if retained {
                    "The last submitted files were restored from the exact candidate. Apply the new guidance, then request a fresh review."
                } else {
                    "Independent review returned the draft. The submitted files were automatically restored from the exact candidate. Make targeted fixes, explain them in revision_notes, and call request_review again."
                };
                context["untrusted_candidate_repair"] = json!({
                    "candidate_id": previous["candidate_id"],
                    "candidate_version": previous["candidate_version"],
                    "sha256": previous["hashes"]["content"],
                    "note": note
                });
                writer.previous = Some(previous);
            }
        }
        writer.verify_staging()?;
        Ok(writer)
    }

    /// Bytes of the candidate_id the reviewer returned or guidance retained.
    /// `Ok(None)` means this role does not own that snapshot.
    fn exact_previous(&self, db: &Db<'_>, context: &Value) -> Result<Option<Value>> {
        let id = candidate_id(self.task, context)?;
        let record = crate::orchestration::records::get(db, &id)?.with_context(|| {
            format!("Missing candidate record {id}. Refusing to restore an earlier draft.")
        })?;
        ensure!(
            record.kind == crate::orchestration::records::RecordKind::Candidate
                && record.scope.task_id == self.task.id
                && record.scope.revision == self.task.revision,
            "Candidate {id} is not an immutable draft for this task."
        );
        if context["untrusted_candidate"]["retained_for_revision"] != true {
            ensure!(
                self.scope["version"] == record.scope.version
                    && self.scope["epoch"] == record.scope.epoch,
                "The returned candidate belongs to an earlier version or guidance epoch."
            );
        }
        let documents = &record.body["documents"];
        ensure!(documents.is_array(), "Candidate {id} has no document list.");
        let digest = crate::brainstorming::candidate::digest(&json!({
            "documents": documents,
            "implementation_acceptance": record.body["implementation_acceptance"],
        }));
        ensure!(
            digest == record.input_digest,
            "Candidate {id} failed integrity check."
        );
        if let Some(stored) = record.body["candidate_digest"].as_str() {
            ensure!(
                stored == record.input_digest,
                "Candidate {id} digest does not match its snapshot."
            );
        }
        let returned = &context["untrusted_candidate_documents"];
        ensure!(
            returned.is_array() && returned == documents,
            "Candidate {id} does not match the returned documents."
        );
        let saved = &self.task.data["brainstorm_candidate"]["contribution"]["result"]["documents"];
        if saved.is_array() {
            ensure!(
                saved == documents,
                "Candidate {id} does not match the retained task snapshot."
            );
        }
        let mut other_role = false;
        for mut event in db.staged_drafts(&record.scope, -1)? {
            if &event["content"]["documents"] != documents {
                continue;
            }
            if event["role_id"] != self.scope["role_id"] {
                other_role = true;
                continue;
            }
            ensure!(
                valid_hashes(&event),
                "Staged snapshot for candidate {id} failed its hash check."
            );
            event["checked"] = json!(true);
            event["candidate_id"] = json!(id);
            return Ok(Some(event));
        }
        if other_role {
            return Ok(None);
        }
        let content = json!({
            "documents": documents,
            "implementation_acceptance": crate::array_items(&record.body["implementation_acceptance"])
                .map(|item| Ok(json!({"text":item.as_str().context("Invalid acceptance criterion.")?})))
                .collect::<Result<Vec<_>>>()?,
        });
        Ok(Some(json!({
            "checked": true,
            "candidate_id": id,
            "content": content,
            "hashes": hashes(&content),
        })))
    }

    pub(super) fn restored(&self) -> &[Value] {
        self.previous
            .as_ref()
            .and_then(|p| p["content"]["documents"].as_array())
            .map_or(&[], Vec::as_slice)
    }

    pub(super) fn add_tools(&self, operations: &mut Vec<Value>) {
        operations.push(preflight::tool());
    }

    fn record(&self, kind: &str, mut event: Value, expected: i64) -> Result<()> {
        event["candidate_version"] = json!(self.head + 1);
        self.store.write(|db| {
            ensure!(
                db.run_is_current(self.task, self.run)?,
                StaleTask(self.task.id.clone())
            );
            let hash = crate::string(&self.scope, "scope_hash")?;
            let version: i64 = db
                .scalar(
                    "SELECT coalesce(json_extract(data,'$.candidate_version'),0) FROM events
                 WHERE task_id=?1 AND revision=?2 AND kind='brainstorm_candidate_staged'
                 AND json_extract(data,'$.scope_hash')=?3 ORDER BY id DESC LIMIT 1",
                    (&self.task.id, self.task.revision, hash),
                )
                .optional()?
                .unwrap_or_default();
            ensure!(
                version == expected,
                "Candidate changed; read the latest version."
            );
            db.event(kind, event, Some(self.task), Some(self.run))?;
            Ok(())
        })
    }

    fn stage(&self, report: &Report, data: Value, changes: Value, failed: Value) -> Result<()> {
        self.stage_with_original(
            &report.session,
            &report.text,
            data,
            changes,
            failed,
            &Value::Null,
        )
    }

    pub(super) fn save_dispatch(&self, report: &Report, docs: &[Value]) -> Result<()> {
        if docs.is_empty() {
            return Ok(());
        }
        let mut data = self
            .previous
            .as_ref()
            .map_or_else(|| json!({}), |p| p["content"].clone());
        let documents = content(docs)["documents"].take();
        if documents == data["documents"] {
            return Ok(());
        }
        data["documents"] = documents;
        let failed = self
            .previous
            .as_ref()
            .map_or_else(|| json!([]), |p| p["failed_operations"].clone());
        let mut event = self.staged_event(
            &report.session,
            &report.text,
            data,
            Value::Null,
            failed,
            &self.first_acceptance,
        )?;
        event["dispatch"] = json!(true);
        self.record("brainstorm_candidate_staged", event, self.head)
    }

    pub(super) fn save_interrupted(
        &self,
        session: &str,
        reason: &str,
        docs: &[Value],
    ) -> Result<()> {
        if docs.is_empty() || self.previous.is_some() {
            return Ok(());
        }
        // Only disk bytes are recovered here. Never import an unacknowledged operation.
        self.stage_with_original(
            session,
            reason,
            content(docs),
            Value::Null,
            json!([]),
            &Value::Null,
        )?;
        self.validation(&[format!("Draft interrupted before submission: {reason}. Inspect restored files and resubmit.")], true)
    }

    fn stage_with_original(
        &self,
        session: &str,
        summary: &str,
        data: Value,
        changes: Value,
        failed: Value,
        original: &Value,
    ) -> Result<()> {
        let event = self.staged_event(session, summary, data, changes, failed, original)?;
        self.record("brainstorm_candidate_staged", event, self.head)
    }

    fn staged_event(
        &self,
        session: &str,
        summary: &str,
        mut data: Value,
        changes: Value,
        failed: Value,
        original: &Value,
    ) -> Result<Value> {
        let original_docs = digest(&data["documents"]);
        redact_value(&mut data);
        ensure!(
            digest(&data["documents"]) == original_docs,
            "Candidate files contain sensitive content that would be redacted; rewrite safe text before submitting."
        );
        let mut event = self.scope.clone();
        event["session_id"] = json!(session);
        event["summary"] = json!(crate::redact(summary));
        event["hashes"] = hashes(&data);
        event["storage"] = json!(
            if self.task.data["deliverable_intent"]["kind"] == "direct_paths" {
                "direct"
            } else {
                "staged"
            }
        );
        if original.as_array().is_some_and(|a| !a.is_empty())
            && original != &data["implementation_acceptance"]
        {
            event["original_acceptance"] = original.clone();
            redact_value(&mut event["original_acceptance"]);
        }
        event["content"] = data;
        if let Some(base) = &self.previous {
            event["restored_from"] = json!({
                "scope_hash": base["scope_hash"],
                "candidate_version": base["candidate_version"],
                "candidate_id": base["candidate_id"],
            });
        }
        event["changes"] = changes;
        // The immutable snapshot already carries the exact document bytes.
        for change in event["changes"].as_array_mut().into_iter().flatten() {
            if change["name"] == "document" {
                change["args"].as_object_mut().unwrap().remove("text");
            }
        }
        redact_value(&mut event["changes"]);
        event["failed_operations"] = failed;
        Ok(event)
    }

    fn validation(&self, errors: &[String], receipt_only: bool) -> Result<()> {
        let mut event = self.scope.clone();
        event["receipt_only"] = json!(receipt_only);
        event["checked"] = json!(errors.is_empty());
        event["errors"] = json!(errors);
        redact_value(&mut event["errors"]);
        self.record("brainstorm_candidate_validation", event, self.head + 1)
    }

    pub(super) fn save_incomplete(&self, report: &Report) -> Result<()> {
        // A failed patch never replaces the last intact version with a partial edit.
        if self.previous.is_some() || !report.actions.iter().any(|a| a["name"] == "document") {
            return Ok(());
        }
        let failed: Vec<_> = report
            .failed_tools
            .iter()
            .filter(|name| field(name).is_some() || *name == "request_review")
            .collect();
        self.stage(report, content(&report.actions), Value::Null, json!(failed))?;
        self.validation(
            &[format!(
                "Previous tool calls did not complete; fix and resubmit. {:?}",
                report.failed_tools
            )],
            false,
        )
    }

    pub(super) fn settle(&self, report: &mut Report, context: &Value) -> Result<()> {
        let original = self.original_acceptance(&report.actions);
        let changes = match repair::apply(&mut report.actions, self.previous.as_ref()) {
            Ok(changes) => changes,
            Err(error) => {
                // Keep a first submission's unmodified files even when its first
                // patch fails. Never advance an existing head on an invalid patch.
                if self.previous.is_none()
                    && report.actions.iter().any(|op| op["name"] == "document")
                {
                    self.stage(report, content(&report.actions), Value::Null, json!([]))?;
                    self.validation(&[format!("{error:#}")], false)?;
                }
                return Err(error);
            }
        };
        let result =
            brainstorming::complete(self.phase, true, context, &report.text, &report.actions);
        let mut data = content(&report.actions);
        if let Ok(result) = &result {
            if result["status"] != "draft" {
                brainstorming::validate(self.phase, result, true, context)?;
                report.result = result.clone();
                return Ok(());
            }
            data["documents"] = result["documents"].clone();
        } else if !data["documents"].is_array() {
            return result.map(|_| ());
        }
        self.workspace.validate(&data)?;
        let inspection = self.inspect(&data, &original)?;
        // Do not install an invalid path as the next automatically restored draft.
        if inspection.get("path_errors").is_some() {
            anyhow::bail!("{}", preflight::issues(&inspection).join("\n"));
        }
        self.stage_with_original(
            &report.session,
            &report.text,
            data,
            changes,
            json!([]),
            &original,
        )?;
        let mut errors = preflight::issues(&inspection);
        match result {
            Ok(result) => {
                if let Err(error) = brainstorming::validate(self.phase, &result, true, context) {
                    errors.push(format!("{error:#}"));
                }
                report.result = result;
                report.result["inspection"] = inspection;
            }
            Err(error) => errors.push(format!("{error:#}")),
        }
        self.validation(&errors, false)?;
        ensure!(errors.is_empty(), "{}", errors.join("\n"));
        Ok(())
    }
}
