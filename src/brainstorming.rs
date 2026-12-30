//! Durable transitions and Markdown artifacts for the brainstorming workflow.

use std::{
    ffi::CString,
    fs, io,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::interaction::{Node, add_guidance, visible_guidance};
use crate::settings::{digest, task_text};
use crate::store::{Db, StaleTask, Task, TaskMode};
use crate::{Runtime, id, now, patch, string};
mod actions;

use crate::orchestration::{
    assignments, records,
    research::{self, Contribution, body, clean, is_consult},
    submissions, workflow,
    workflow::version,
};
pub(crate) use actions::{complete, dispatch_plan, tools};
pub(crate) mod bundle;
pub(crate) mod candidate;
pub(crate) mod handoff;
pub(crate) use crate::workflow::continuation::require_source as require_design_source;
mod deliverable;

pub(crate) mod display;
pub(crate) mod evidence;
pub(crate) mod inspection;
mod observe;
mod outcomes;
pub(crate) mod plan;
mod publication;

pub(crate) mod coverage;
pub(crate) mod issues;
#[cfg(test)]
pub(crate) mod research_tests;
pub(crate) mod review;
mod routing;
mod supplements;

pub use deliverable::{confirm_apply, preview_apply};
pub(crate) use deliverable::{require_current_direct_grant, take_prior};
pub use display::audit_view;
pub(crate) use display::{comparison, summary as audit_summary};
pub(crate) use observe::{facts_text, files_applied, merged_delivery};
pub use observe::{observe, reject_root};
pub use publication::PublishTarget;

pub(crate) const DEFAULT_BRAINSTORM_CONSTRAINTS: &str =
    "Clarify the problem and follow the constraints in the description.";
pub(crate) const DEFAULT_BRAINSTORM_ACCEPTANCE: &str = "Deliver independently reviewable work meeting the user's request, covering options, evidence, risks, and unverified assumptions. When rewriting or comparing, check key constraints, failure paths, and textual evidence item by item, recording changes and actual verification separately.";
const DECISION_WAIT_SECONDS: i64 = 10 * 60;
// Internal text stays verbatim. Limits on storage, paths and handoff specs are
// enforced at their respective boundaries, not on individual Markdown fields.

pub(crate) fn numbered_acceptance(text: &Value) -> Result<Value> {
    let text = task_text(text, "engineering acceptance criteria")?;
    ensure!(
        text != crate::settings::DEFAULT_ACCEPTANCE,
        "Provide observable engineering acceptance criteria, one per line."
    );
    let items = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let line = line.strip_prefix("- ").unwrap_or(line).trim();
            ensure!(!line.is_empty(), "Acceptance item cannot be empty.");
            Ok(line)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut seen = std::collections::HashSet::new();
    ensure!(
        !items.is_empty() && items.iter().all(|item| seen.insert(item)),
        "Engineering acceptance criteria must be non-empty and unique."
    );
    Ok(json!(
        items
            .iter()
            .enumerate()
            .map(|(index, text)| json!({"id":index + 1,"text":text}))
            .collect::<Vec<_>>()
    ))
}

pub(crate) const SYSTEM_POLICY: &str = "Follow the current request, confirmed decisions and user-specified sources, paths and conditions. Prior drafts cannot establish the current version or its numbering. Defer archival, replacement and deletion until authorized. Keep process notes in the session and scratch files in temporary storage. Handle reversible details yourself and identify consequential assumptions. Honor required checks, repetitions and independence. Stop optional research, delegation and review when further work cannot change the decision or deliverable.";

pub fn spec_from_text(text: &str) -> Result<Value> {
    let mut spec = crate::settings::spec_from_text(text)?;
    if spec["objective"] != text {
        spec["original_request"] = json!(text);
    }
    Ok(patch(
        &spec,
        json!({
            "constraints":DEFAULT_BRAINSTORM_CONSTRAINTS,
            "acceptance_criteria":DEFAULT_BRAINSTORM_ACCEPTANCE,
        }),
    ))
}

pub fn local_actor() -> Result<Value> {
    // The local operating system principal is the identity for local decisions.
    let uid = unsafe { libc::geteuid() };
    Ok(json!({"channel":"local", "user_id":uid}))
}

pub(crate) fn initial_data() -> Result<Value> {
    let owner = local_actor()?["user_id"].clone();
    Ok(json!({
        "brainstorm_channel": "local",
        "brainstorm_owner": owner,
        "work_version": 1,
        "brainstorm_decisions": [],
        "work_state": workflow::State::initial()
    }))
}

pub(crate) fn revised_data(task: &Task) -> Result<Value> {
    let version = version(task)?;
    ensure!(version < i64::MAX, "Brainstorming version limit reached.");
    Ok(patch(
        &task.data,
        json!({"work_version":version + 1,"research_outline":null,
        "work_state":workflow::State::initial(),
        "research_base":null,"research_frame":null,
        "research_probe":null,"research_supplements":null,"reused_probe_submission":null,
        "brainstorm_plan":null,"brainstorm_prior_dispatches":null,
        "operator_guidance":crate::array_items(&task.data["operator_guidance"]).filter(|record| record["node"] == "").cloned().collect::<Vec<_>>(),
        "research_ideas":null,"brainstorm_research":null,
        "brainstorm_reused_from_version":null,
        "brainstorm_candidate":null,"brainstorm_review":null,"brainstorm_prompt":null,"brainstorm_deferred_at":null,
        "brainstorm_documents":null,"brainstorm_digest":null,"brainstorm_export":null,"brainstorm_publication":null,
        "research_summary":null,"brainstorm_proposal_summary":null,"brainstorm_revision_notes":null,
        "apply_preview":null,"apply_authorization":null,"files_applied":null,"candidate":null,
        "brainstorm_decision":null,"block":null,"action_error":null}),
    ))
}

pub(crate) const STAGING_ROOT: &str = ".loopllm/candidate-staging";

// A replacement receipt with a preservation map (even empty) starts a
// separate directory. Existing revisions keep their original checkout.
pub(crate) fn staging_revision(task: &Task) -> Option<i64> {
    task.data["previous_candidate_lineage"]["preserved_staging"]
        .is_object()
        .then_some(task.revision)
}

pub(crate) fn staging_root(revision: Option<i64>) -> String {
    match revision {
        Some(revision) => format!("{STAGING_ROOT}-r{revision}"),
        None => STAGING_ROOT.to_owned(),
    }
}

pub(super) fn verify_lineage(db: &Db<'_>, task: &Task) -> Result<()> {
    let retired = db
        .event_bodies(
            &task.id,
            Some(task.revision - 1),
            "brainstorm_revision_retired",
            1,
        )?
        .pop()
        .unwrap_or_default();
    ensure!(
        retired == task.data["previous_candidate_lineage"]
            && (retired.is_null() || retired["revision"] == task.revision - 1),
        "Cannot verify the previous candidate lineage."
    );
    Ok(())
}

/// A replacement specification starts a new authority boundary. The original
/// records remain immutable and available for recovery, never as live grants.
pub(crate) fn replacement_data(db: &Db<'_>, task: &Task, spec: &Value) -> Result<Value> {
    use crate::pi::{CandidateUse, managed_candidate_hashes};
    let staged = managed_candidate_hashes(db, task, CandidateUse::PreserveStaged)?;
    // Only receipts can exempt a retired draft from Git's foreign-edit check.
    // Never use this list to restore, overwrite or remove a file.
    let mut preserved = match task.data["previous_candidate_lineage"].get("preserved_staging") {
        Some(value) => value
            .as_object()
            .context("Invalid retired staging record.")?
            .clone(),
        None => Map::new(),
    };
    let root = staging_root(staging_revision(task));
    for (name, hash) in &staged {
        preserved.insert(format!("{root}/{name}"), json!(hash));
    }
    let prior = json!({
        "preserved_staging":preserved,
        "revision":task.revision,"version":version(task)?,
        "candidate_id":task.data["work_state"]["candidate_id"],
        "staged":staged,
        "direct":managed_candidate_hashes(db,task,CandidateUse::Direct)?,
        "intent":task.data["deliverable_intent"],"actor":task.data["deliverable_actor"],
        "authorization":task.data["apply_authorization"],"files_applied":task.data["files_applied"]
    });
    db.event(
        "brainstorm_revision_retired",
        prior.clone(),
        Some(task),
        None,
    )?;
    let mut data = revised_data(task)?;
    data["previous_candidate_lineage"] = prior;
    for key in [
        "deliverable_actor",
        "deliverable_grant_digest",
        "brainstorm_goal_source",
        "brainstorm_goals",
        "brainstorm_issues",
        "brainstorm_issue_conflicts",
        "brainstorm_supplements",
        "brainstorm_kickoff",
        "brainstorm_host_recheck",
        "brainstorm_review_direction",
        "goal_coverage",
        "todo_list",
        "unresolved_items",
    ] {
        data.as_object_mut().unwrap().remove(key);
    }
    data["deliverable_intent"] = json!({"kind":"draft_only","scope":"task_worktree",
        "revision":task.revision+1,"spec_digest":records::canonical_digest(spec),
        "request":spec.get("original_request").unwrap_or(&spec["objective"])});
    Ok(data)
}

pub(crate) fn revised_data_for_revision(task: &Task) -> Result<Value> {
    let prior_version = version(task)?;
    let mut data = revised_data(task)?;
    let mut prior = Map::new();
    if task.data["research_ideas"].is_array() {
        prior.insert("ideas".into(), task.data["research_ideas"].clone());
    }
    if task.data["research_supplements"].is_array() {
        prior.insert(
            "supplements".into(),
            task.data["research_supplements"].clone(),
        );
    }
    if !prior.is_empty() {
        prior.insert("version".into(), json!(prior_version));
        if let Some(base) = task.data["research_base"].as_str() {
            prior.insert("base".into(), json!(base));
        }
        data["brainstorm_research"] = Value::Object(prior);
        data["brainstorm_reused_from_version"] = json!(
            task.data["brainstorm_reused_from_version"]
                .as_i64()
                .unwrap_or(prior_version)
        );
    } else if !task.data["brainstorm_research"].is_null() {
        data["brainstorm_research"] = task.data["brainstorm_research"].clone();
        data["brainstorm_reused_from_version"] =
            task.data["brainstorm_reused_from_version"].clone();
    }
    Ok(data)
}

fn authorize(task: &Task, actor: &Value) -> Result<()> {
    ensure!(
        task.mode == TaskMode::Brainstorming,
        "Expected a Brainstorming task."
    );
    ensure!(
        actor["channel"] == "local"
            && task.data["brainstorm_channel"] == "local"
            && actor["user_id"].as_i64().is_some()
            && actor["user_id"] == task.data["brainstorm_owner"],
        "This decision requires the recorded owner and channel."
    );
    Ok(())
}

fn append_decision(data: &mut Value, record: &Value) -> Result<()> {
    data["brainstorm_decisions"]
        .as_array_mut()
        .context("Missing brainstorming decision history.")?
        .push(record.clone());
    data["brainstorm_decision"] = record.clone();
    Ok(())
}

/// Lookup the current brainstorming delivery or approved archive.
#[derive(Serialize)]
pub struct LocalArchive<'a> {
    pub status: &'static str,
    pub path: Option<&'a str>,
    pub version: u64,
}

impl Task {
    pub(crate) fn is_local_brainstorming(&self) -> bool {
        self.mode == TaskMode::Brainstorming && matches!(self.source.as_str(), "local" | "telegram")
    }

    pub(crate) fn brainstorming_delivery(&self) -> bool {
        self.mode == TaskMode::Brainstorming && !self.is_workflow_reply()
    }

    pub(crate) fn brainstorm_documents(&self) -> Result<Vec<(&str, &str)>> {
        Ok(bundle::Files::read(&self.data["brainstorm_documents"])?
            .visible()
            .to_vec())
    }

    pub(crate) fn has_brainstorm_documents(&self) -> bool {
        self.brainstorm_documents()
            .is_ok_and(|files| files.iter().all(|(_, text)| !text.is_empty()))
    }

    pub(crate) fn brainstorm_acceptance(&self) -> Result<Option<String>> {
        let documents = &self.data["brainstorm_documents"];
        if let Some(metadata) = bundle::metadata(documents)? {
            return Ok(metadata
                .implementation_acceptance
                .map(|items| items.join("\n")));
        }
        Ok(None)
    }

    pub(crate) fn delivered_brainstorm(&self) -> bool {
        self.brainstorming_delivery()
            && self.phase == "done"
            && self.data["brainstorm_documents"].is_object()
            && self.data["brainstorm_export"].is_null()
    }

    pub fn local_archive(&self) -> Option<LocalArchive<'_>> {
        if !self.brainstorming_delivery() {
            return None;
        }
        let version = self.data["work_version"].as_u64()?;
        let local_apply = self.data["apply_authorization"]["digest"].is_string()
            && self.data["apply_authorization"]["digest"] == self.data["apply_preview"]["digest"]
            && self.data["apply_authorization"]["version"] == version
            && self.data["apply_authorization"]["candidate_id"]
                == self.data["work_state"]["candidate_id"];
        let (status, path) = match self.phase.as_str() {
            "brainstorm_export" if local_apply => ("已授权，待写入任务工作树", None),
            "blocked" if local_apply && self.data["block"]["resume"] == "brainstorm_export" => {
                ("任务工作树写入受阻", None)
            }
            "done" if files_applied(self) && self.data["brainstorm_export"].is_null() => (
                if merged_delivery(self) {
                    "已写入并合并"
                } else {
                    "已写入，待合并"
                },
                None,
            ),
            "brainstorm_export" => ("已批准，待本地归档", None),
            "blocked" if self.data["block"]["resume"] == "brainstorm_export" => {
                ("已批准，本地归档受阻", None)
            }
            "done" if self.delivered_brainstorm() => (
                if self.data["brainstorm_prompt"]["kind"] == "final" {
                    "方案已交付，可选定稿"
                } else {
                    "方案已交付"
                },
                None,
            ),
            "done" | "brainstorm_publish" | "blocked" => (
                "已批准并本地归档",
                Some(crate::nonempty_text(&self.data["brainstorm_export"])?),
            ),
            _ => return None,
        };
        Some(LocalArchive {
            status,
            path,
            version,
        })
    }

    pub(crate) fn pending_brainstorm_prompt(&self) -> Option<&Value> {
        let prompt = &self.data["brainstorm_prompt"];
        (self.mode == TaskMode::Brainstorming
            && !crate::workspace::current_root_rejection(self)
            && (self.phase == "brainstorm_wait"
                || self.delivered_brainstorm()
                || self.phase == "brainstorm_deferred"
                    && self.data["brainstorm_deferred_at"].is_i64())
            && prompt["version"].is_u64()
            && prompt["version"] == self.data["work_version"]
            && crate::nonempty_text(&prompt["id"]).is_some())
        .then_some(prompt)
    }
}

impl Runtime {
    pub(crate) fn defer_overdue_brainstorming(&self, at: i64) -> Result<()> {
        let cutoff = at.saturating_sub(DECISION_WAIT_SECONDS);
        let expired = self.store.read(|db| {
            db.column::<String>(
                "SELECT id FROM tasks WHERE mode='brainstorming' AND phase='brainstorm_wait'
                 AND json_extract(data,'$.workspace_lifecycle')=2 AND ready_at<=?",
                [cutoff],
            )
        })?;
        for id in expired {
            self.store.update(&id, |db| {
                let task = db.get(&id)?;
                if task.phase == "brainstorm_wait" && task.ready_at <= cutoff && !task.historical_workspace()
                    && let Some(prompt) = task.pending_brainstorm_prompt()
                {
                    db.patch_task(
                        &task,
                        "brainstorm_deferred",
                        "brainstorm_auto_deferred",
                        json!({"brainstorm_deferred_at":at}),
                        json!({"request_id":prompt["id"],"version":prompt["version"],"wait_seconds":DECISION_WAIT_SECONDS}),
                    )?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

impl Db<'_> {
    pub fn brainstorm_decide(
        &self,
        task: &Task,
        request_id: &str,
        action: &str,
        choice: Option<&str>,
        reason: Option<&str>,
        actor: Value,
    ) -> Result<Task> {
        self.record_brainstorm_decision(task, request_id, (action, choice), reason, actor, None)
    }

    pub fn brainstorm_approve_and_push(
        &self,
        task: &Task,
        request_id: &str,
        reason: Option<&str>,
        target: PublishTarget,
        actor: Value,
    ) -> Result<Task> {
        self.record_brainstorm_decision(
            task,
            request_id,
            ("approve", None),
            reason,
            actor,
            Some(target),
        )
    }

    fn record_brainstorm_decision(
        &self,
        task: &Task,
        request_id: &str,
        (action, choice): (&str, Option<&str>),
        reason: Option<&str>,
        actor: Value,
        publish: Option<PublishTarget>,
    ) -> Result<Task> {
        task.require_current_workspace()?;
        ensure!(
            !task.is_workflow_reply(),
            "A reply cannot be approved or published."
        );
        if actor["channel"] == "telegram" {
            // Telegram polling verifies the configured chat, operator and reply receipt.
            ensure!(
                task.mode == TaskMode::Brainstorming
                    && task.data["brainstorm_channel"] == "local"
                    && crate::positive_id(&actor["user_id"]).is_some(),
                "Telegram can only answer a local brainstorming request."
            );
        } else {
            authorize(task, &actor)?;
        }
        require_design_source(self, task)?;
        self.apply_verified_brainstorm_decision(
            task,
            request_id,
            (action, choice),
            reason,
            actor,
            publish,
        )
    }

    /// The caller has authenticated the operator for this task and channel.
    fn apply_verified_brainstorm_decision(
        &self,
        task: &Task,
        request_id: &str,
        (action, choice): (&str, Option<&str>),
        reason: Option<&str>,
        actor: Value,
        publish: Option<PublishTarget>,
    ) -> Result<Task> {
        ensure!(
            !self.pending_guidance(task)?,
            "本版的指导正在处理，请等待处理回执。"
        );
        let prompt = task
            .pending_brainstorm_prompt()
            .filter(|prompt| prompt["id"] == request_id)
            .context("This brainstorming decision is no longer pending.")?;
        let version = version(task)?;
        let kind = string(prompt, "kind")?;
        let reason = reason
            .map(|text| task_text(&json!(text), "decision reason"))
            .transpose()?;
        let mut data = patch(
            &task.data,
            json!({"brainstorm_prompt":null, "brainstorm_deferred_at":null, "block":null, "action_error":null}),
        );
        let phase = match (kind, action, choice) {
            ("direction", "choose", Some(option)) => {
                ensure!(
                    prompt["options"][option].is_object(),
                    "Unknown direction option {option}."
                );
                let mut next_wf = workflow::State::load(&data)?;
                next_wf.step = match prompt["resume_step"].as_str() {
                    Some("overall") => workflow::Step::Overall,
                    _ => workflow::Step::Synthesize,
                };
                next_wf.store_into(&mut data);
                "brainstorm_plan"
            }
            ("final", "approve", None) => {
                ensure!(
                    string(prompt, "digest")? == document_digest(&data["brainstorm_documents"])?
                        && prompt["documents"] == data["brainstorm_documents"],
                    "The draft bytes no longer match the review request."
                );
                self.require_delivery(task, Some(request_id))?;
                review::require_current_evidence(self, task)?;
                "brainstorm_export"
            }
            ("direction" | "final", "revise", None) => {
                data = revised_data_for_revision(task)?;
                if kind == "final" {
                    candidate::retain_delivery(self, task, &mut data)?;
                }
                "brainstorm_plan"
            }
            ("coverage", "choose", Some("accept")) => {
                coverage::accept_open_scope(&mut data, request_id);
                data["brainstorm_host_recheck"] = json!(true);
                let mut next_wf = workflow::State::load(&data)?;
                next_wf.step = workflow::Step::Verify;
                next_wf.store_into(&mut data);
                "brainstorm_plan"
            }
            ("coverage", "revise", None) => {
                data = revised_data_for_revision(task)?;
                "brainstorm_plan"
            }
            ("coverage", "defer", None) => "brainstorm_deferred",
            ("coverage", "reject", None) => "cancelled",
            ("final", "defer", None) if task.delivered_brainstorm() => {
                data["brainstorm_prompt"] = prompt.clone();
                "done"
            }
            ("final", "reject", None) if task.delivered_brainstorm() => "done",
            ("direction" | "final", "defer", None) => "brainstorm_deferred",
            ("direction" | "final", "reject", None) => "cancelled",
            _ => bail!("Action {action} is not valid for this {kind} request."),
        };
        let mut record = json!({"request_id":request_id,"kind":kind,"action":action,"choice":choice,
            "selected":choice.map(|key| &prompt["options"][key]),"question":prompt["question"],"reason":reason,
            "version":version,"digest":prompt["digest"],"actor":actor,"at":now()});
        if action == "approve" {
            record["candidate_id"] = data["work_state"]["candidate_id"].clone();
        }
        if let Some(target) = publish {
            ensure!(
                action == "approve",
                "Publication requires explicit approval."
            );
            let request = target.request(task, string(prompt, "digest")?)?;
            data["brainstorm_publication"] = request.clone();
            record["publication"] = request;
        }
        append_decision(&mut data, &record)?;
        self.transition(task, phase, "brainstorm_decided", data, record, None, 0)
    }

    pub(crate) fn apply_brainstorm_guidance(
        &self,
        task: &Task,
        record: Value,
        restart: bool,
    ) -> Result<Task> {
        let mut data = if restart {
            revised_data(task)?
        } else {
            task.data.clone()
        };
        let version_changed = restart
            || matches!(
                task.phase.as_str(),
                "brainstorm_wait" | "brainstorm_deferred" | "done" | "cancelled"
            );
        if version_changed {
            data["research_base"] = task.data["research_base"].clone();
            data["work_version"] = json!(
                version(task)?
                    .checked_add(1)
                    .context("Brainstorming version limit reached.")?
            );
            for key in [
                "brainstorm_prompt",
                "brainstorm_documents",
                "brainstorm_digest",
                "brainstorm_decision",
                "brainstorm_deferred_at",
                "brainstorm_export",
                "apply_preview",
                "apply_authorization",
                "files_applied",
                "candidate",
                "block",
                "action_error",
            ] {
                data[key] = Value::Null;
            }

            let mut next_wf = workflow::State::initial();
            if !restart && task.data["brainstorm_documents"].is_object() {
                candidate::retain_delivery(self, task, &mut data)?;
                next_wf.step = if data["research_ideas"].is_array() {
                    workflow::Step::Synthesize
                } else {
                    workflow::Step::Overall
                };
            }
            next_wf.store_into(&mut data);
        } else {
            // Guidance invalidates approval while keeping the author’s working copy.
            let mut next_wf = workflow::State::load(&data)?;
            next_wf.epoch = next_wf.epoch.saturating_add(1);
            next_wf.candidate_id = None;
            next_wf.awaiting = None;
            next_wf.stalled = 0;
            next_wf.last_error = None;
            if next_wf.step == workflow::Step::Verify
                && let Some(step) = data["brainstorm_candidate"]["step"].as_str()
                && let Ok(parsed) = workflow::Step::parse(step)
            {
                next_wf.step = parsed;
            }
            next_wf.store_into(&mut data);
        }
        data["brainstorm_review"] = Value::Null;
        data["block"] = Value::Null;
        data["action_error"] = Value::Null;
        add_guidance(&mut data, &record);
        self.transition(
            task,
            "brainstorm_plan",
            "guidance_applied",
            data,
            patch(
                &record,
                json!({"previous_version":version(task)?,"new_version":version_changed}),
            ),
            None,
            0,
        )
    }
}

pub(crate) fn document_digest(documents: &Value) -> Result<String> {
    let files = bundle::Files::read(documents)?;
    Ok(digest(&json!(
        files
            .entries
            .iter()
            .map(|(name, body)| {
                let hash = Sha256::digest(body.as_bytes());
                json!({"name":name,"bytes":body.len(),"sha256":format!("{hash:x}")})
            })
            .collect::<Vec<_>>()
    )))
}

fn batch_target(context: &Value, id: &str) -> bool {
    !is_consult(context)
        && context["untrusted_review_batch"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["target"] == id))
}

pub(crate) fn instruction(phase: &str, context: &Value, operations: &[Value]) -> String {
    let has = |name: &str| operations.iter().any(|op| op["name"] == name);
    match phase {
        "research_supervise" if is_consult(context) => return "Answer only the researcher's question. Give a concrete next step, its basis and limits within existing authorization.".into(),
        "research_supervise" => return "Read the submission and check the claim or counterexample most likely to change the decision. For this submission choose exactly one action. Record usable findings and limits with accept_contribution, or request a specific check with guide_researcher and explain why it matters.".into(),
        "brainstorm_verify" => return review::instruction(context),
        "brainstorm_overall" | "brainstorm_synthesize" => (),
        _ => unreachable!("unknown brainstorming action"),
    }

    let mut policy = format!(
        "{}Use {} unless the user specifies a path. Track multi-step work with update_plan. Revisit the saved steps after delegation or review. If missing authorization blocks a consequential choice, ask one focused question with request_decision alone. Recommend an option and explain the consequences.",
        include_str!("../assets/brainstorming/lead.md"),
        bundle::DEFAULT_DOCUMENT
    );
    if has("add_acceptance") {
        policy.push_str("\nUse add_acceptance to record each explicit acceptance requirement for the current deliverable. Describe the observable result and how to verify it.");
    }
    if let Some(paths) = context["deliverable_intent"]["paths"].as_array() {
        policy.push_str(&format!("\nWrite complete document bodies for exactly these authorized paths: {}. Use these relative paths for both file tools and request_review. The host manages archives and applies the reviewed content. Do not move or delete originals yourself.", json!(paths)));
    }
    if has("delegate_task") {
        policy.push_str("\nFor a broad redesign, identify the key decisions before choosing a direction. Follow the selected workflow and the user’s instructions on delegation. When useful, use delegate_task in parallel to check independent alternatives or a concrete counterexample. If delegating, send self-contained questions in a separate batch. Each child starts a fresh session and can read references on demand. Choose any declared workflow role or omit role to ask a general assistant. Wait for requested results before submitting files.");
    }
    if context["risk_factors"].is_array() {
        policy.push_str("\nIdentify the evidence that could reverse each high-risk decision. Check whether a second judgment is independent and report missing verification. Reuse valid reports and leave open questions explicit.");
    }
    if context["untrusted_report_amendments"].is_array() {
        policy.push_str("\nApply corrections and retractions in record order before citing reports. Never rely on a withdrawn claim. Resolve material conflicts with adjudicate_dispute citing message_ids, rationale and affected_goals.");
    }
    if has("remember_decision") {
        policy.push_str("\nUse remember_decision for consequential tradeoffs. Recheck them on recovery and update the same key when evidence changes.");
    }
    if has("read_submission") {
        policy.push_str("\nCheck relevant reports with read_submission. Resolve conflicts against primary sources and preserve material dissent. Researchers who shared answers do not count as independent checks.");
    }
    if has("follow_up") {
        if let Some(id) = context["reused_probe_submission"].as_str() {
            policy.push_str(&format!("\nThe last follow_up already has an answer. No new research was scheduled. Use read_submission with submission_id {id} and field report. Apply corrections, then draft or state the specific new evidence or unresolved gap in a different question."));
        }
        policy.push_str("\nCheck prior answers first. Call follow_up alone for a remaining gap that could change the conclusion.");
    }
    if context["untrusted_earlier_research"].is_array()
        || context["untrusted_earlier_research"]["evidence_ids"].is_array()
    {
        policy.push_str("\nCheck live files even at unchanged HEAD. Reuse prior evidence for wording changes and recheck claims affected by new facts or edits.");
    }
    if context["untrusted_review"].is_object() {
        policy.push_str("\nFor each supported finding, check other relevant claims, examples and deliverables for the same failure mechanism. Correct confirmed occurrences and verify the affected scope. In revision_notes address each finding, what you checked, the correction or contrary evidence, its effect and any remaining gaps. Revise directly when existing evidence suffices.");
    }
    if phase == "brainstorm_synthesize" {
        policy.push_str("\nCheck the combined draft against each requested outcome, including unanswered questions, exceptions and recovery paths. For comparisons hold the user, starting conditions, units and success criteria fixed.");
    }
    policy
}

pub(crate) fn role_name(phase: &str) -> &'static str {
    match phase {
        "brainstorm_overall" | "research_supervise" | "brainstorm_synthesize" => "research_lead",

        "brainstorm_verify" => "verifier",
        "research_analyze" => "analyst",
        _ => unreachable!("unknown brainstorming action"),
    }
}

pub(crate) fn model_role(phase: &str) -> &'static str {
    match phase {
        "brainstorm_overall" | "research_supervise" | "brainstorm_synthesize" => "research_lead",
        "brainstorm_verify" => "research_review",
        _ => "analyst",
    }
}

fn fields(status: &str) -> &'static [&'static str] {
    match status {
        "guide" => &["instruction"],
        "consult" => &["question"],

        "evidence" => &["notes"],
        _ => &[],
    }
}

fn statuses(phase: &str) -> &'static [&'static str] {
    match phase {
        "brainstorm_overall" => &["draft", "frame"],
        "brainstorm_synthesize" => &["draft", "probe", "frame"],
        "research_analyze" => &["evidence", "consult"],
        "research_supervise" => &["accept", "guide"],
        _ => &[],
    }
}

fn dialogue_allowed(status: &str, delivery: bool, context: &Value) -> bool {
    match status {
        "consult" => delivery && context["assignment"].is_object(),
        "accept" => !is_consult(context),
        _ => true,
    }
}

pub(crate) fn validate(phase: &str, result: &Value, delivery: bool, context: &Value) -> Result<()> {
    if phase == "brainstorm_verify" {
        return review::validate(result, context);
    }

    let status = string(result, "status")?;
    ensure!(
        statuses(phase).contains(&status) && dialogue_allowed(status, delivery, context),
        "Unexpected brainstorming result {status} in {phase}."
    );
    if matches!(status, "frame" | "probe") {
        return research::validate(result, context);
    }
    if status == "draft" && delivery {
        bundle::validate_draft(result, context)?;
        ensure!(
            result
                .get("revision_notes")
                .is_none_or(|n| n.as_str().is_some_and(|s| !s.trim().is_empty())),
            "revision_notes must be nonempty text."
        );
        return Ok(());
    }

    for key in result
        .as_object()
        .context("Expected a brainstorming result object.")?
        .keys()
    {
        ensure!(
            matches!(key.as_str(), "status" | "summary")
                || fields(status).contains(&key.as_str())
                || (status == "accept" && matches!(key.as_str(), "adopted"))
                || (status == "evidence"
                    && matches!(key.as_str(), "full_summary" | "submission_id"))
                || (phase == "research_supervise" && key == "decisions"),
            "Unexpected result field {key}."
        );
    }
    body(&result["summary"], "reply")?;
    for &key in fields(status) {
        body(&result[key], key)?;
    }
    if phase == "research_supervise" && status == "accept" {
        body(&result["adopted"], "adopted")?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn run(rt: &Runtime, task: &Task, run_id: &str) -> Result<Task> {
    run_admitted(rt, task, run_id, &mut None)
}

pub(crate) fn run_admitted(
    rt: &Runtime,
    task: &Task,
    run_id: &str,
    permit: &mut Option<crate::scheduling::Permit>,
) -> Result<Task> {
    task.require_current_workspace()?;
    ensure!(
        !task.is_workflow_reply(),
        "A reply cannot enter document delivery."
    );
    rt.store.read(|db| require_design_source(db, task))?;
    let updated = run_admitted_inner(rt, task, run_id, permit)?;
    if updated.terminal() {
        let _ = rt.cleanup_task_worktree(&updated);
    }
    Ok(updated)
}

fn scope_of(task: &Task) -> Result<records::Scope> {
    workflow::State::load(&task.data)?.scope(task)
}

fn run_admitted_inner(
    rt: &Runtime,
    task: &Task,
    run_id: &str,
    permit: &mut Option<crate::scheduling::Permit>,
) -> Result<Task> {
    if task.phase == "brainstorm_export" {
        if task.data["apply_authorization"].is_object() && task.data["files_applied"].is_null() {
            return deliverable::run(rt, task, run_id);
        }
        return rt.store.update(&task.id, |db| {
            rt.ensure_running()?;
            ensure!(db.run_is_current(task, run_id)?, StaleTask(task.id.clone()));
            require_design_source(db, task)?;
            review::require_current_evidence(db, task)?;
            let directory = rt.store.directory.join("brainstorming").join(&task.id);
            crate::store::private_directory(&directory)?;
            let version = version(task)?;
            let path = export_version(db, task, version, &directory.join(version.to_string()))?;
            let phase = if task.data["brainstorm_publication"].is_object() {
                "brainstorm_publish"
            } else {
                "done"
            };
            db.transition(
                task,
                phase,
                "brainstorm_exported",
                patch(
                    &task.data,
                    json!({"brainstorm_export":path,"action_error":null}),
                ),
                json!({"path":path,"version":version,"digest":task.data["brainstorm_digest"]}),
                Some(run_id),
                0,
            )
        });
    }
    if task.phase == "brainstorm_publish" {
        return publication::run(rt, task, run_id);
    }
    ensure!(
        task.phase == "brainstorm_plan",
        "Unexpected brainstorming phase {}.",
        task.phase
    );
    let wf = workflow::State::load(&task.data)?;
    let saved_step = wf.step.as_str();
    let frame = &task.data["research_frame"];
    let step = if task.data["research_probe"].is_object() {
        "probe"
    } else {
        saved_step
    };
    let base = match task.data["research_base"].as_str() {
        Some(sha) => sha.to_owned(),
        None if task.is_local_brainstorming() => rt
            .task_base(task)?
            .unwrap_or_else(|| crate::settings::UNBORN_BASE.to_owned()),
        None => rt
            .base()?
            .context("Brainstorming requires a committed repository baseline.")?,
    };
    let decisions = &task.data["brainstorm_decisions"];
    let scope = wf.scope(task)?;
    let current = scope.version;
    // Cross-version amendments carry forward the same owner's explicit choices and corrections.
    // Approval receipts end a version and add no new planning instructions.
    let constraints: Vec<_> = crate::array_items(decisions)
        .filter(|r| matches!(r["action"].as_str(), Some("choose" | "revise")))
        .map(|r| json!({"version":r["version"],"action":r["action"],"reason":r["reason"],"selected":r["selected"]}))
        .collect();
    let mut context =
        json!({"spec":task.spec,"base":base,"version":current,"operator_constraints":constraints});
    {
        context["workflow"] = json!("delivery");
        context["deliverable_intent"] = task.data["deliverable_intent"].clone();
        if context["deliverable_intent"].is_null() {
            context["deliverable_intent"] = json!({"kind":"draft_only"});
        }
        if context["deliverable_intent"]["kind"] != "direct_paths" {
            context["delivery_intent"] = json!("staged");
        }
        let (candidate, checklist) = rt.store.read(|db| {
            let candidate = candidate::current(db, task, &scope)?;
            // The lead already receives the current structured plan in its session.
            let checklist = if matches!(step, "overall" | "synthesize")
                && !task.data["brainstorm_plan"].is_object()
            {
                None
            } else {
                plan::checklist(db, task)?
            };
            Ok((candidate, checklist))
        })?;
        if let Some(checklist) = checklist {
            context["brainstorm_plan"] = json!({"checklist":checklist});
        }
        if matches!(step, "analyze" | "probe") {
            let docs = rt.store.read(|db| crate::pi::staged_documents(db, task))?;
            if !docs.is_empty() {
                context["untrusted_candidate_documents"] = Value::Array(docs);
            }
        }
        if let Some(outline) = task.data.get("research_outline").filter(|v| v.is_object()) {
            let mut plan = outline.clone();
            if let Some(obj) = plan.as_object_mut() {
                obj.remove("review_criteria");
                obj.remove("scale");
            }
            context["overall_plan"] = plan;
        }
        let retained = if candidate.is_none() && matches!(step, "overall" | "synthesize") {
            rt.store.read(|db| candidate::retained(db, task, &scope))?
        } else {
            None
        };
        if matches!(step, "overall" | "synthesize" | "verify")
            && let Some(candidate) = candidate.as_ref().or(retained.as_ref())
        {
            candidate::add_context(&mut context, task, candidate)?;
            if retained.is_some() {
                context["untrusted_candidate"]["retained_for_revision"] = json!(true);
            }
        }
    }

    if matches!(step, "overall" | "synthesize") {
        crate::orchestration::delegation::configure_workflow(task, &mut context)?;
    }
    if step == "verify" {
        context["review_direction"] = task.data["brainstorm_review_direction"].clone();
    }
    let evidence = rt
        .store
        .read(|db| review::prepare_context(db, task, step, &mut context))?;
    if step == "verify" {
        context["untrusted_supplements"] = task.data["research_supplements"].clone();
        context["untrusted_ideas"] = task.data["research_ideas"].clone();
        if supplements::active(&task.data).is_some() || task.data["brainstorm_host_recheck"] == true
        {
            let gate = rt.store.read(|db| {
                let candidate = candidate::checked(db, task, &scope)?;
                review::gate(db, task, &candidate, &task.data)
            })?;
            if let review::Gate::Supplement {
                question, node_id, ..
            } = gate
            {
                let answer =
                    supplements::investigate(rt, task, run_id, &context, &question, &node_id)?;
                return rt.store.update(&task.id, |db| {
                    let candidate = candidate::checked(db, task, &scope)?;
                    let mut data = task.data.clone();
                    records::ensure_current(db, task, run_id)?;
                    let submitted =
                        records::get_in_scope(db, &scope, string(&answer, "submission_id")?)?
                            .context("Missing independent follow-up report.")?;
                    supplements::settle_answer(
                        db,
                        task,
                        run_id,
                        &answer,
                        submitted.session_id.as_deref(),
                        &scope,
                        &mut data,
                    )?;
                    advance(db, task, run_id, &candidate, false, &mut data)
                });
            }
            if task.data["brainstorm_host_recheck"] == true
                && !matches!(gate, review::Gate::Review { .. })
            {
                return rt.store.update(&task.id, |db| {
                    let candidate = candidate::checked(db, task, &scope)?;
                    let mut data = task.data.clone();
                    data["brainstorm_host_recheck"] = Value::Null;
                    advance(db, task, run_id, &candidate, false, &mut data)
                });
            }
        }
    }
    if frame.is_object() {
        context["untrusted_framing"] = frame.clone();
    }
    if matches!(step, "overall" | "synthesize" | "verify")
        && !task.data["brainstorm_research"].is_null()
    {
        context["untrusted_earlier_research"] = task.data["brainstorm_research"].clone();
    }
    if matches!(step, "overall" | "synthesize" | "verify") && current > 1 {
        // Compare against the most recent prior draft, even across task revisions.
        let previous: Option<Value> = rt.store.read(|db| Ok(db.scalar(
            "SELECT json_object('version',json_extract(data,'$.version'),'documents',json_extract(data,'$.documents'))
             FROM events WHERE task_id=?1 AND kind='work_step' AND json_extract(data,'$.version')<?2
               AND json_type(data,'$.documents')='object' ORDER BY id DESC LIMIT 1",
            (&task.id, current),
        ).optional()?))?;
        if let Some(previous) = previous {
            context["untrusted_previous_draft"] = previous;
        }
    }
    if step == "synthesize" {
        assignments::add_reports(rt, task, &mut context)?;
        context["reused_probe_submission"] = task.data["reused_probe_submission"].clone();
        if context["untrusted_review"]["status"] == "revise"
            && let Some(id) = context["untrusted_candidate"]["candidate_id"].as_str()
            && let Some(ids) = rt
                .store
                .read(|db| review::submissions_since_return(db, task, id))?
        {
            context["untrusted_submissions_since_return"] = json!(ids);
        }
    }

    let action = match step {
        "overall" => "brainstorm_overall",
        "verify" => "brainstorm_verify",
        "synthesize" => "brainstorm_synthesize",
        "analyze" => {
            return assignments::run(
                rt,
                task,
                run_id,
                assignments::Workspace {
                    root: rt.root.clone(),
                    permit: permit.take(),
                },
                &context,
            );
        }
        "probe" => return assignments::follow_up(rt, task, run_id, &rt.root, &context),
        _ => bail!("Unknown brainstorming step {step}."),
    };
    let role = role_name(action);
    context["role_id"] = json!(role);
    context["operator_guidance"] = json!(visible_guidance(&task.data, ""));
    // Keep the source bundle out of delegated research and public queries.
    for key in ["workflow_source", "approved_design"] {
        if let Some(value) = task.data.get(key) {
            context[key] = value.clone();
        }
    }
    if action == "brainstorm_verify" {
        rt.store.read(|db| candidate::checked(db, task, &scope))?;
        if task.data["action_error"]["message"].is_string() {
            context["untrusted_action_error"] = task.data["action_error"].clone();
        }
    }
    let report = rt.ask(action, &rt.root, run_id, &context, Some(task))?;
    let mut result = report.result;
    if result["status"] == "draft" {
        let documents = result["documents"].take();
        result = clean(result);
        result["documents"] = documents;
    } else {
        result = clean(result);
    }
    let contribution = Contribution {
        role: role.into(),
        result,
        dialogue: Value::Null,
    };
    rt.guard()?;
    rt.store.update(&task.id, |db| {
        // A synthesizer may decide a dispute in its own turn. Its decision
        // is visible to it and must invalidate all *prior* review directions.
        if evidence
            != review::cursor_digest(
                task,
                crate::orchestration::mailbox::cursor_except_run(
                    db,
                    task,
                    (step != "verify").then_some(run_id),
                )?,
            )
        {
            records::ensure_current(db, task, run_id)?;
            let live = db.get(&task.id)?;
            return db.transition(
                &live,
                "brainstorm_plan",
                "brainstorm_evidence_changed",
                live.data.clone(),
                json!({"step":step,"version":current,"prior_evidence":evidence}),
                Some(run_id),
                0,
            );
        }
        record_step(db, task, run_id, &base, step, &contribution)
    })
}

/// The original operator comparison survives retries, later dispatches and revisions.
fn kickoff(db: &Db<'_>, task: &Task) -> Result<Value> {
    let rows = display::registered_work(task)?;
    let research = rows.len();
    Ok(json!({
        "at": now(),
        "version": version(task)?,
        "request": display::request_lines(task),
        "checklist": plan::checklist(db, task)?.unwrap_or_default(),
        "goal_coverage": coverage::lines(&task.data),
        "registrations": rows,
        "research": research,
        "summary": format!("{research} research assignment(s)"),
    }))
}

fn ensure_kickoff(db: &Db<'_>, task: &Task, data: &mut Value) -> Result<()> {
    if data["brainstorm_kickoff"].is_null() {
        let current = Task {
            data: data.clone(),
            ..task.clone()
        };
        data["brainstorm_kickoff"] = kickoff(db, &current)?;
    }
    Ok(())
}

pub(crate) fn probe_inputs(db: &Db<'_>, task: &Task, base: &str) -> Result<String> {
    let data = &task.data;
    let state = workflow::State::load(data)?;
    Ok(records::canonical_digest(&json!([
        state.scope(task)?,
        base,
        state.candidate_id,
        data["research_frame"],
        data["research_ideas"],
        data["operator_guidance"],
        data["brainstorm_review"],
        review::evidence_digest(db, task)?
    ])))
}

fn answered_probe(db: &Db<'_>, task: &Task, base: &str, probe: &Value) -> Result<Option<String>> {
    let Some(answer) = crate::array_items(&task.data["research_supplements"])
        .rfind(|row| row["target"] == probe["target"] && row["question"] == probe["question"])
    else {
        return Ok(None);
    };
    let result = &answer["result"]["result"];
    if result["status"] != "evidence" || answer["probe_inputs"] != probe_inputs(db, task, base)? {
        return Ok(None);
    }
    let id = string(result, "submission_id")?;
    let scope = scope_of(task)?;
    let receipt =
        records::get_in_scope(db, &scope, id)?.context("Missing follow-up submission.")?;
    ensure!(
        receipt.kind == records::RecordKind::Submission
            && receipt.body["submission_kind"] == "supplement"
            && receipt.body["status"] == "deliver"
            && receipt.body["probe_question"] == probe["question"],
        "Invalid follow-up submission."
    );
    let (_, node, parent) = assignments::probe_source(db, task, string(probe, "target")?)?;
    if receipt.node_id.as_ref() != Some(&node) || receipt.body["parent_submission_id"] != parent {
        return Ok(None);
    }
    Ok(Some(id.to_owned()))
}

fn record_step(
    db: &Db<'_>,
    task: &Task,
    run_id: &str,
    base: &str,
    step: &str,
    contribution: &Contribution,
) -> Result<Task> {
    let result = &contribution.result;
    let status = string(result, "status")?;
    let version = version(task)?;
    // Successful RPCs can change data without changing generation.
    let live = db.get(&task.id)?;
    ensure!(
        live.revision == task.revision
            && live.phase == task.phase
            && db.run_is_current(task, run_id)?,
        StaleTask(task.id.clone())
    );
    let task = &live;
    require_design_source(db, task)?;
    let mut data = patch(
        &task.data,
        json!({"research_base":base,"action_error":null}),
    );

    if (step == "verify" || status == "draft") && db.pending_guidance(task)? {
        return db.transition(
            task,
            "brainstorm_plan",
            "brainstorm_draft_withheld",
            data,
            json!({"step":step,"version":version}),
            Some(run_id),
            0,
        );
    }
    coverage::ensure_goals(&mut data, &coverage::request_text(task));
    if step == "verify" {
        return record_review(db, task, run_id, result, data);
    }
    let summary = string(result, "summary")?;
    data["research_summary"] = json!(summary);
    data["reused_probe_submission"] = Value::Null;
    match (step, status) {
        ("synthesize", "probe") => {
            let target = string(result, "target")?;
            ensure!(
                crate::interaction::available_nodes(task)
                    .iter()
                    .any(|node| matches!(node, Node::Analyst(_)) && node.key() == target),
                "Choose an existing analyst for follow-up."
            );

            if let Some(id) = answered_probe(db, task, base, result)? {
                data["reused_probe_submission"] = json!(id);
                return db.transition(
                    task,
                    "brainstorm_plan",
                    "brainstorm_probe_reused",
                    data,
                    json!({"target":target,"submission_id":id,"version":version}),
                    Some(run_id),
                    0,
                );
            }
            data["research_probe"] = result.clone();
        }
        ("overall" | "synthesize", "frame") => {
            display::remember_dispatch(task, &mut data)?;
            assignments::register(db, task, &mut data, result.clone())?;
            ensure_kickoff(db, task, &mut data)?;
        }
        ("overall" | "synthesize", "draft") => {
            let (candidate, changed) =
                candidate::freeze(db, task, run_id, step, contribution, &mut data)?;
            ensure_kickoff(db, task, &mut data)?;
            if changed {
                if let Some(goals) = data["brainstorm_goals"].as_array_mut() {
                    for goal in goals {
                        for key in [
                            "assessed",
                            "reviews",
                            "counterexample",
                            "evidence",
                            "delivery",
                        ] {
                            goal[key] = Value::Null;
                        }
                    }
                }
                coverage::refresh_goal_status(&mut data, false);
            }
            if step == "overall" {
                data["research_outline"] = crate::patch(
                    data.get("research_outline").unwrap_or(&Value::Null),
                    json!({"status":"draft","summary":summary}),
                );
            }
            return advance(db, task, run_id, &candidate, changed, &mut data);
        }
        _ => bail!("Unexpected {status} result in brainstorming {step}."),
    }
    let event = json!({"step":step,"version":version,"base":base,"summary":summary,"results":[contribution]});
    db.transition(
        task,
        "brainstorm_plan",
        "work_step",
        data,
        event,
        Some(run_id),
        0,
    )
}

fn record_review(
    db: &Db<'_>,
    task: &Task,
    run_id: &str,
    review: &Value,
    mut data: Value,
) -> Result<Task> {
    let candidate_row = &task.data["brainstorm_candidate"];
    let writer_step = string(candidate_row, "step")?;
    let writer: Contribution = serde_json::from_value(candidate_row["contribution"].clone())?;
    ensure!(
        writer.result["status"] == "draft",
        "Missing draft for review."
    );
    let scope = scope_of(task)?;
    let frozen = candidate::checked(db, task, &scope)?;
    let record = review::record_tx(db, task, run_id, &scope, review, &frozen)?;
    crate::pi::review_receipt::settle_recorded(db, task, run_id, &record.body)?;
    data["brainstorm_review"] = review.clone();
    data["brainstorm_host_recheck"] = Value::Null;
    let direction = record.body["direction"].as_str().unwrap_or("whole");
    let meta = issues::Meta::formal(
        scope.version,
        &frozen.id,
        &frozen.input_digest,
        record.session_id.as_deref(),
        direction,
    );
    review::import_leads(db, task, &frozen, direction, &mut data)?;
    let mut opinion = review.clone();
    if let Some(rows) = opinion["resolutions"].as_array_mut() {
        rows.retain(|resolution| {
            !crate::array_items(&data["brainstorm_issues"]).any(|item| {
                item["receipt_id"] == resolution["receipt_id"]
                    && item["identity"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("host:"))
            })
        });
    }
    let receipts = issues::ingest(&mut data, &opinion, &meta);
    ensure!(
        !receipts
            .iter()
            .any(|r| r["status"] == "rejected_resolution"),
        "Invalid resolution: {receipts:?}"
    );
    coverage::apply_review(&mut data, review, &meta);
    let root = crate::orchestration::dag::ensure_root_node(
        db,
        task,
        scope.version,
        crate::orchestration::model::Domain::Research,
        task.spec["title"].as_str().unwrap_or("Research topic"),
        task.spec["objective"].as_str().unwrap_or("Review"),
        crate::orchestration::model::NodePolicy::research_root(false),
        Some(run_id),
    )?;
    if let Some(goals) = data["brainstorm_goals"].as_array_mut() {
        for goal in goals {
            let owner = goal["owner"]
                .as_str()
                .filter(|id| id.starts_with("n_"))
                .map(|id| crate::orchestration::dag::get_node(db, id))
                .transpose()?
                .filter(|node| {
                    node.root_task_id == task.id
                        && node.task_revision == task.revision
                        && node.plan_version == root.plan_version
                        && node.work_state != crate::orchestration::model::WorkState::Cancelled
                })
                .map(|node| node.node_id);
            goal["owner"] = json!(owner.as_ref().unwrap_or(&root.node_id));
            if let Some(row) = goal["reviews"].get_mut(direction) {
                row["node_id"] = json!(record.node_id);
            }
        }
    }
    let host_meta = issues::Meta::formal(
        scope.version,
        &frozen.id,
        &frozen.input_digest,
        None,
        "host",
    );
    let documents = &writer.result["documents"];
    if coverage::classify(task).complex {
        coverage::assess_citations(&mut data, review, documents, &host_meta);
    }
    coverage::assess(&mut data, documents, &host_meta);
    if let Some(question) = review["evidence_request"]
        .as_str()
        .filter(|question| !question.trim().is_empty())
        && let Err(error) = supplements::open(
            db,
            task,
            Some(run_id),
            record.node_id.as_deref(),
            question,
            frozen.session_id.as_deref(),
            &mut data,
        )
    {
        issues::settle(
            &mut data,
            &json!({
                "finding_id": format!("host:supplement:{}", records::canonical_digest(&json!(question))),
                "goal_id": "g1",
                "failing_input": question,
                "expected": "A trackable follow-up within D3 that is not a repeat of an ancestor question.",
                "actual": error.to_string(),
                "evidence": "Scheduler refused the supplemental node.",
                "severity": "blocker",
                "waivable": false,
                "kind": "supplement_refused"
            }),
            &meta,
        );
    }
    coverage::refresh_goal_status(&mut data, false);
    let event = patch(
        review,
        json!({"version":scope.version,"step":writer_step,"candidate_id":frozen.id,"candidate_digest":frozen.input_digest,"verification_id":record.id,"direction":direction,"independent":record.body["independent"]}),
    );
    db.event("brainstorm_review", event, Some(task), Some(run_id))?;
    advance(db, task, run_id, &frozen, false, &mut data)
}

/// Commit the next action for a frozen candidate or a recorded review.
fn advance(
    db: &Db<'_>,
    task: &Task,
    run_id: &str,
    candidate: &records::Record,
    changed: bool,
    data: &mut Value,
) -> Result<Task> {
    let (next, state) = routing::route(db, task, candidate, changed, data)?;
    let ver = version(task)?;
    match next {
        routing::Next::Draft { reason } => {
            data["research_summary"] =
                json!(reason.unwrap_or_else(|| "Write the candidate draft.".to_owned()));
            db.transition(
                task,
                "brainstorm_plan",
                "brainstorm_revision",
                data.take(),
                json!({"version":ver,"step":"synthesize","candidate_id":candidate.id,"reason":state.awaiting.as_ref().map(|a| a.reason.clone())}),
                Some(run_id),
                0,
            )
        }

        routing::Next::Review => {
            let direction = data["brainstorm_review_direction"].clone();
            data["research_summary"] = json!(format!(
                "Independent review of draft {} is running ({}).",
                candidate.body["ordinal"],
                direction.as_str().unwrap_or("whole")
            ));
            db.transition(
                task,
                "brainstorm_plan",
                "brainstorm_review_pending",
                data.take(),
                json!({"version":ver,"step":"verify","candidate_id":candidate.id,"direction":direction}),
                Some(run_id),
                0,
            )
        }
        routing::Next::Supplement {
            question,
            node_id,
            depth,
        } => {
            data["research_summary"] = json!(format!(
                "Supplemental investigation {node_id} at depth {depth}: {question}"
            ));
            db.transition(
                task,
                "brainstorm_plan",
                "brainstorm_supplement_pending",
                data.take(),
                json!({"version":ver,"step":"verify","candidate_id":candidate.id,"node_id":node_id,"depth":depth}),
                Some(run_id),
                0,
            )
        }
        routing::Next::Coverage { reason } => {
            ensure!(
                issues::only_waivable(data),
                "Only explicitly waivable scope changes can go to the user."
            );
            let goals = data["brainstorm_goals"].clone();
            let open_issues = issues::open_view(data);
            data["research_summary"] = json!(reason.clone());
            data["brainstorm_prompt"] = json!({"id":&id()[..12],"kind":"coverage","question":reason,
                "goals":goals,"issues":open_issues,
                "version":ver,"reason_optional":false,
                "options":{"accept":{"title":"Accept the listed scope changes","detail":"This does not mark original goals satisfied."},"revise":{"title":"Send the draft back","detail":""}}});
            state.store_into(data);
            db.transition(
                task,
                "brainstorm_wait",
                "brainstorm_coverage_pending",
                data.take(),
                json!({"version":ver,"candidate_id":candidate.id,"kind":"coverage"}),
                Some(run_id),
                0,
            )
        }
        routing::Next::Deliver => {
            coverage::refresh_goal_status(data, true);
            let result = &task.data["brainstorm_candidate"]["contribution"]["result"];
            let documents = bundle::freeze(task, result, string(&task.data, "research_base")?)?;
            let digest = document_digest(&documents)?;
            let review_summary = data["brainstorm_review"]["summary"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            routing::deliver_tx(
                db,
                task,
                &scope_of(task)?,
                candidate,
                &digest,
                &review_summary,
                data,
            )?;
            data["brainstorm_prompt"] = json!({"id":&id()[..12],"kind":"final",
                "question":"Draft delivered. Confirm this version to finalize, or request revisions.",
                "version":ver,"digest":digest,"documents":documents,"reason_optional":true,"optional":true});
            state.store_into(data);
            data["brainstorm_candidate"] = Value::Null;
            data["brainstorm_documents"] = documents;
            data["brainstorm_digest"] = json!(digest);
            let phase = deliverable::prepare(db, task, data)?;
            let summary = string(result, "summary")?;
            let event = json!({"step":candidate.body["step"],"version":ver,"base":task.data["research_base"],
                "summary":summary,"digest":digest,"documents":data["brainstorm_documents"],"delivered":true,
                "prompt":data["brainstorm_prompt"],"goal_coverage":data["brainstorm_goals"],
                "open_issues":issues::open_view(data)});
            crate::orchestration::dag::sync_research_complete(db, task, Some(run_id), summary)?;
            db.transition(
                task,
                phase,
                "work_step",
                data.take(),
                event,
                Some(run_id),
                0,
            )
        }
        routing::Next::Defer { reason } => {
            data["research_summary"] = json!(reason);
            data["brainstorm_deferred_at"] = json!(now());
            db.transition(
                task,
                "brainstorm_deferred",
                "brainstorm_delivery_blocked",
                data.take(),
                json!({"version":ver,"candidate_id":candidate.id,"reasons":[reason]}),
                Some(run_id),
                0,
            )
        }
    }
}

pub fn draft(task: &Task) -> Result<String> {
    let candidate = &task.data["brainstorm_candidate"]["contribution"]["result"];
    if task.phase == "brainstorm_deferred"
        && let Some(docs) = candidate["documents"].as_array()
    {
        let state = workflow::State::load(&task.data)?;
        let mut out = format!(
            "# Brainstorming (DEFERRED — INCOMPLETE)\n\nReason: {}\n",
            state
                .last_error
                .as_deref()
                .unwrap_or("Required work is incomplete.")
        );
        if let Some(reason) = &state.awaiting {
            out.push_str(&format!("\nRequested changes:\n{}\n", reason.reason));
        }
        for doc in docs {
            if let (Some(p), Some(t)) = (doc["path"].as_str(), doc["text"].as_str()) {
                out.push_str(&format!("\n## {p}\n\n{t}\n"));
            }
        }
        return Ok(out);
    }
    ensure!(
        task.mode == TaskMode::Brainstorming,
        "Expected a Brainstorming task."
    );
    let prompt = &task.data["brainstorm_prompt"];
    let documents = &task.data["brainstorm_documents"];
    ensure!(
        documents.is_object(),
        "No complete brainstorming draft is ready yet."
    );
    let mut output = format!(
        "# Brainstorming\n\n草案 SHA-256：`{}`\n",
        document_digest(documents)?
    );
    if let Some(request_id) = prompt["id"].as_str() {
        let label = if prompt["optional"] == true {
            "可选定稿编号"
        } else {
            "人工确认编号"
        };
        output.push_str(&format!("\n{label} `{request_id}`\n"));
    }
    let files = bundle::Files::read(documents)?;
    if let Some(metadata) = &files.metadata {
        output.push_str(&format!(
            "\n{} · Git 基线 `{}`\n\n{}\n",
            "研究议题", metadata.base, metadata.summary
        ));
        if let Some(items) = &metadata.implementation_acceptance
            && !items.is_empty()
        {
            output.push_str("\n## Implementation Acceptance\n\n");
            for item in items {
                output.push_str(&format!("- {item}\n"));
            }
        }
    }
    for &(filename, text) in files.review_files() {
        output.push_str(&format!("\n---\n\n## `{filename}`\n\n"));
        output.push_str(text);
    }
    Ok(output)
}

fn publish_directory(source: &Path, target: &Path) -> Result<()> {
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(target.as_os_str().as_bytes())?;
    // The exclusive rename keeps a concurrently created destination intact.
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let result = {
        let _ = (from, to);
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Atomic brainstorming export is unavailable on this OS.",
        )
        .into());
    };
    if result != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

struct ExportFiles<'a> {
    files: Vec<(&'a str, String)>,
}

fn export_files(task: &Task, approved_only: bool) -> Result<ExportFiles<'_>> {
    ensure!(
        task.mode == TaskMode::Brainstorming,
        "Expected a Brainstorming task."
    );
    let documents = &task.data["brainstorm_documents"];
    let decision = &task.data["brainstorm_decision"];
    let digest = document_digest(documents)?;
    let wf = workflow::State::load(&task.data)?;
    ensure!(
        wf.step == workflow::Step::Finalize
            && wf.candidate_id.is_some()
            && task.data["brainstorm_digest"] == digest,
        "Missing finalized delivery."
    );
    let approved = decision["action"] == "approve"
        && decision["candidate_id"] == task.data["work_state"]["candidate_id"]
        && decision["version"] == version(task)?
        && decision["digest"] == digest;
    ensure!(
        approved
            || (!approved_only
                && task.delivered_brainstorm()
                && task.data["brainstorm_digest"] == digest),
        "The current brainstorming version has not been delivered or approved."
    );
    let mut files: Vec<_> = bundle::Files::read(documents)?
        .entries
        .into_iter()
        .map(|(file, text)| (file, text.to_owned()))
        .collect();
    if approved {
        let actor = &decision["actor"];
        let source = match (
            actor["channel"].as_str(),
            crate::nonempty_text(&actor["url"]),
        ) {
            (Some("telegram"), None) => "Telegram",
            (Some("github_discussion"), None) => "GitHub Discussion",
            _ => actor["url"].as_str().unwrap_or("本机操作者"),
        };
        let date = decision["at"]
            .as_i64()
            .and_then(|stamp| chrono::DateTime::from_timestamp(stamp, 0))
            .context("Missing decision timestamp.")?;
        let reason = crate::nonempty_text(&decision["reason"])
            .map(|reason| format!("\n\n## 负责人给出的理由\n\n{reason}"))
            .unwrap_or_default();
        files.push((
            "decision.md",
            format!(
                "# 人工定稿\n\n- 负责人 ID `{}`\n- 确认时间 {}\n- 审阅文件清单 SHA-256 `{digest}`\n- 决策来源 {source}{reason}\n",
                decision["actor"]["user_id"],
                date.to_rfc3339(),
            ),
        ));
    };
    Ok(ExportFiles { files })
}

/// Resolve the delivery inside the database snapshot before writing any files.
pub fn export_version(db: &Db<'_>, task: &Task, requested: i64, target: &Path) -> Result<PathBuf> {
    let delivered = db.brainstorm_export_version(task, requested)?;
    export(&delivered, target)
}

/// Publish a complete, verified bundle into its own directory. Identical exports can be replayed.
pub(crate) fn export(task: &Task, target: &Path) -> Result<PathBuf> {
    let ExportFiles { files } = export_files(task, false)?;
    let target = std::path::absolute(target)?;
    let name = target
        .file_name()
        .context("Supply a directory for this export.")?;
    ensure!(
        name != ".git"
            && !target
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir)
                    || part.as_os_str() == ".git"),
        "Choose a document directory outside Git metadata."
    );
    let parent = target
        .parent()
        .context("Missing export parent directory.")?;
    ensure!(
        parent.canonicalize()? == parent,
        "The export parent must exist and cannot traverse symlinks."
    );
    let directories = bundle::directories(files.iter().map(|(path, _)| *path));
    let matching = || -> Result<bool> {
        let Some(meta) = crate::state::optional_file(std::fs::symlink_metadata(&target))? else {
            return Ok(false);
        };
        ensure!(
            meta.is_dir() && target.canonicalize()? == target,
            "Export destination is not a directory: {}",
            target.display()
        );
        for (&relative, &expected) in &directories {
            let directory = target.join(relative);
            ensure!(
                fs::symlink_metadata(&directory)?.is_dir(),
                "Invalid export directory: {}",
                directory.display()
            );
            ensure!(
                fs::read_dir(&directory)?.count() == expected,
                "Export directory already contains other files: {}",
                directory.display()
            );
        }
        for (file, body) in &files {
            let path = target.join(file);
            let meta = fs::symlink_metadata(&path)?;
            ensure!(
                meta.is_file() && meta.len() == body.len() as u64,
                "Export destination contains different content: {}",
                path.display()
            );
            let actual = fs::read(&path)?;
            ensure!(
                actual == body.as_bytes(),
                "Export destination contains different content: {}",
                path.display()
            );
        }
        Ok(true)
    };
    if matching()? {
        return Ok(target);
    }
    let stage = tempfile::Builder::new()
        .prefix(".brainstorm-")
        .tempdir_in(parent)?;
    for &directory in directories.keys().filter(|directory| !directory.is_empty()) {
        fs::create_dir(stage.path().join(directory))?;
    }
    for (name, body) in &files {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stage.path().join(name))?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
    }
    for directory in directories.keys().rev() {
        fs::File::open(stage.path().join(directory))?.sync_all()?;
    }
    // Hold an exclusive lock outside this function for archive transitions; rename delivers a whole directory.
    if let Err(error) = publish_directory(stage.path(), &target) {
        if !matching()? {
            return Err(error).context("Publish brainstorming documents");
        }
    } else {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(target)
}

#[cfg(test)]
pub(crate) fn test_delivery(db: &Db<'_>, task: &Task, prompt: &Value) -> Result<Task> {
    let ver = prompt["version"]
        .as_i64()
        .context("Missing fixture version.")?;
    let documents = &prompt["documents"];
    let digest = string(prompt, "digest")?;
    let mut data = patch(
        &task.data,
        json!({
            "work_version": ver,
            "brainstorm_documents": documents,
            "brainstorm_digest": digest,
            "brainstorm_prompt": prompt,
        }),
    );
    let mut wf = workflow::State::load(&data)?;
    let scope = records::Scope::new(&task.id, task.revision, ver, wf.epoch);
    let docs = bundle::Files::read(documents)?
        .visible()
        .iter()
        .map(|(path, text)| json!({"path":path,"text":text}))
        .collect::<Vec<_>>();
    let candidate_body = json!({"documents":docs,"step":"overall","ordinal":1});
    let candidate_digest = candidate::digest(&candidate_body);
    let (candidate, _) = records::insert_idempotent(
        db,
        &scope,
        records::RecordKind::Candidate,
        &format!("test:{digest}"),
        &candidate_digest,
        None,
        None,
        None,
        None,
        None,
        &candidate_body,
    )?;

    let risk = coverage::classify(task);
    let directions = if risk.complex {
        vec!["goal", "evidence", "delivery"]
    } else {
        vec!["whole"]
    };
    let mut coverage_rows = vec![];
    if risk.complex && task.data["deliverable_intent"].is_object() {
        coverage::ensure_goals(&mut data, &coverage::request_text(task));
        for (goal, doc) in crate::array_items(&data["brainstorm_goals"]).zip(&docs) {
            coverage_rows.push(json!({"goal_id":goal["id"], "status":"met",
                "delivery":doc["path"], "evidence":doc["text"]}));
        }
        ensure!(
            coverage_rows.len() == crate::array_items(&data["brainstorm_goals"]).count(),
            "Each fixture goal needs its own document evidence."
        );
    }
    let mut verification_id = Value::Null;
    let evidence = review::evidence_digest(db, task)?;
    for direction in directions {
        let session = format!("test-{direction}");
        let (review, _) = records::insert_idempotent(
            db,
            &scope,
            records::RecordKind::Review,
            &format!("review:{direction}"),
            &candidate_digest,
            None,
            None,
            None,
            Some(&candidate.id),
            Some(&session),
            &json!({"status":"verified","direction":direction,"summary":"Test delivery review.",
                "coverage":coverage_rows, "evidence_digest":evidence}),
        )?;
        verification_id = json!(review.id);
    }
    if task.data["deliverable_intent"].is_object() {
        ensure!(
            review::gate(db, task, &candidate, &data)? == review::Gate::Ready,
            "Fixture reviews do not authorize this delivery."
        );
    }
    routing::deliver_tx(
        db,
        task,
        &scope,
        &candidate,
        digest,
        "Test delivery review.",
        &data,
    )?;
    wf.candidate_id = Some(candidate.id.clone());
    wf.step = workflow::Step::Finalize;
    wf.store_into(&mut data);
    let event = json!({
        "version": ver,
        "digest": digest,
        "documents": documents,
        "delivered": true,
        "prompt": prompt,
        "candidate_id": candidate.id,
        "verification_id": verification_id,
    });
    let phase = deliverable::prepare(db, task, &mut data)?;
    db.test_transition(task, phase, "work_step", data, event)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submit_review(
        db: &Db<'_>,
        task: &Task,
        run: &str,
        session: &str,
        decision: &str,
        args: Value,
    ) -> Result<Task> {
        use crate::pi::review_receipt::{self, ReviewScope};
        let id = task.data["work_state"]["candidate_id"].as_str().unwrap();
        let direction = task
            .data
            .get("brainstorm_review_direction")
            .and_then(Value::as_str)
            .unwrap_or("whole");
        let digest = review::evidence_digest(db, task)?;
        let scope = ReviewScope {
            phase: "brainstorm_verify",
            role: "verifier",
            role_id: "verifier",
            outer_phase: "brainstorm_plan",
            session_id: session,
            base: Some("base"),
            version: Some(version(task)?),
            candidate_id: Some(id),
            direction,
            evidence_digest: Some(&digest),
        };
        let context = {
            let mut input = json!({"review_direction":direction,"untrusted_candidate_documents":task.data["brainstorm_candidate"]["contribution"]["result"]["documents"]});
            review::prepare_context(db, task, "verify", &mut input)?;
            input
        };
        let mut calls = Vec::new();
        if decision == "approve_review" {
            calls.push(json!({"name":"check_document","args":{"path":"proposal.md","quote":"Restore","assessment":"Replayed recovery."}}));
        }
        calls.push(json!({"name":decision,"args":args}));
        db.event(
            "pi_session",
            json!({"phase":"brainstorm_verify","session_id":session,"model":"fixture"}),
            Some(task),
            Some(run),
        )?;
        review_receipt::admit(db, task, run, &scope, "decision", decision, &args)?;
        let result = actions::complete(
            "brainstorm_verify",
            true,
            &context,
            "Checked backup recovery.",
            &calls,
        )?;
        review::validate(&result, &context)?;
        review_receipt::stage_validated(db, task, run, &scope, &calls)?;
        record_step(
            db,
            task,
            run,
            "base",
            "verify",
            &Contribution {
                role: "verifier".into(),
                result,
                dialogue: Value::Null,
            },
        )
    }

    #[test]
    fn synthesis_reuses_an_answer_only_for_unchanged_probe_inputs() -> Result<()> {
        use crate::orchestration::dag;
        let (_dir, rt, task, run, input) = research_tests::research_runtime(4, "standard")?;
        let (task, run, id) = rt.store.write(|db| {
            let jobs = input["untrusted_framing"]["analysts"].as_array().unwrap();
            dag::sync_research_plan(db, &task, Some(&run), jobs, &[], false)?;
            let node = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
            let scope = workflow::State::load(&task.data)?.scope(&task)?;
            let submit = |key: &str, body: Value| -> Result<String> {
                Ok(records::insert_idempotent(
                    db,
                    &scope,
                    records::RecordKind::Submission,
                    key,
                    key,
                    Some(&node.node_id),
                    Some(node.generation as i64),
                    None,
                    None,
                    Some("fixture"),
                    &body,
                )?
                .0
                .id)
            };
            let original = submit(
                "original",
                json!({"submission_kind":"original","status":"deliver","report":"A"}),
            )?;
            let id = submit(
                "probe",
                json!({"submission_kind":"supplement","status":"deliver",
                "assignment_key":"probe_Check A","summary":"A holds.","invocation_id":"fixture",
                "parent_submission_id":original,"probe_question":"Check  A","report":"A holds."}),
            )?;
            let mut data = task.data.clone();
            data["work_state"]["step"] = json!("synthesize");
            data["research_ideas"] = json!([{"result":{"submission_id":original}}]);
            data["research_probe"] = json!({"target":"analyst-0","question":"Check  A"});
            let task = db.transition(
                &task,
                "brainstorm_plan",
                "answered",
                data,
                json!({}),
                Some(&run),
                0,
            )?;
            let run = db.start(&task)?;
            Ok((task, run, id))
        })?;
        // Recover the committed answer through the same path as an interrupted probe.
        let mut task = assignments::follow_up(&rt, &task, &run, &rt.root, &input)?;
        let base = string(&input, "base")?;
        rt.store.write(|db| {
            for (target, question, base, reuse) in [
                ("analyst-0", "Check  A", base, true),
                ("analyst-0", "Check  A", "changed", false),
                ("analyst-0", "Check A", base, false),
                ("analyst-1", "Check  A", base, false),
            ] {
                let run = db.start(&task)?;
                let probe = Contribution {
                    role: "research_lead".into(),
                    result: json!({"status":"probe","target":target,"question":question,"summary":"Confirm A"}),
                    dialogue: Value::Null,
                };
                task = record_step(db, &task, &run, base, "synthesize", &probe)?;
                assert_eq!(task.data["research_probe"].is_null(), reuse);
                assert_eq!(task.data["research_supplements"].as_array().unwrap().len(), 1);
                if reuse {
                    assert_eq!(task.data["reused_probe_submission"], id);
                }
            }
            Ok(())
        })
    }

    #[test]
    fn scoped_review_obligations_survive_separate_brainstorm_sessions() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let request = "1 independent review for the introduction. Require 5 independent reviews for the migration.";
        let mut pending = store.write(|db| {
            let task = db.add_fixture(&spec_from_text(request)?,json!({}),TaskMode::Brainstorming)?;
            let task = db.test_transition(&task,"brainstorm_plan","start",task.data.clone(),json!({}))?;
            let run = db.start(&task)?;
            db.event("pi_session",json!({"phase":"brainstorm_overall","session_id":"writer"}),Some(&task),Some(&run))?;
            let result = json!({"status":"draft","summary":"Restore migration plan","documents":[{
                "path":"proposal.md","text":"Restore the introduction before publishing. Test migration recovery on a clean database."
            }]});
            record_step(db,&task,&run,"base","overall",&Contribution{
                role:"research_lead".into(),result,dialogue:Value::Null
            })
        })?;
        let args = json!({"assessment":"Checked introduction and migration recovery.","coverage":[
            {"goal_id":"g1","status":"met","evidence":"Restore the introduction before publishing.","delivery":"proposal.md","counterexample":"Missing title"},
            {"goal_id":"g1.2","status":"met","evidence":"Test migration recovery on a clean database.","delivery":"proposal.md","counterexample":"No backup"}
        ]});
        for (index, direction) in [
            "goal",
            "evidence",
            "delivery",
            "independent-4",
            "independent-5",
            "independent-6",
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(pending.data["brainstorm_review_direction"], *direction);
            let mut input = json!({});
            store.read(|db| review::prepare_context(db, &pending, "verify", &mut input))?;
            let subject = if index == 0 {
                "introduction"
            } else {
                "migration"
            };
            assert_eq!(input["review_obligation"]["scope"], subject);
            let run = store.write(|db| db.start(&pending))?;
            let session = format!("scoped-{index}");
            pending = store.write(|db| {
                submit_review(db, &pending, &run, &session, "approve_review", args.clone())
            })?;
            if index < 5 {
                assert_ne!(pending.phase, "done");
            }
        }
        assert_eq!(pending.phase, "done", "{}", pending.data);
        let reviews = store.read(|db| review::records_for(db, &pending))?;
        assert_eq!(reviews.len(), 6);
        assert_eq!(
            reviews
                .iter()
                .filter(|r| r.body["review_obligation"]["scope"] == "migration")
                .count(),
            5
        );
        Ok(())
    }

    #[test]
    fn complex_directions_review_the_same_bytes_in_fresh_sessions() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut pending=store.write(|db| {
            let task=db.add_fixture(&spec_from_text("Plan a cross-module recovery.\n- Test fallback.")?,json!({}),TaskMode::Brainstorming)?;
            let task=db.test_transition(&task,"brainstorm_plan","start",task.data.clone(),json!({}))?;
            let run=db.start(&task)?;
            db.event("pi_session",json!({"phase":"brainstorm_overall","session_id":"writer"}),Some(&task),Some(&run))?;
            record_step(db,&task,&run,"base","overall",&Contribution{role:"research_lead".into(),
                result:json!({"status":"draft","summary":"Recovery","documents":[{"path":"proposal.md","text":"Restore the backup for recovery. Test fallback with the primary offline."}]}),dialogue:Value::Null})
        })?;
        let candidate = pending.data["work_state"]["candidate_id"].clone();
        let args = json!({"assessment":"Checked both outcomes.","coverage":[
            {"goal_id":"g1","status":"met","evidence":"Restore the backup for recovery.","delivery":"proposal.md","counterexample":"No current data"},
            {"goal_id":"g2","status":"met","evidence":"Test fallback with the primary offline.","delivery":"proposal.md","counterexample":"Primary unavailable"}
        ]});
        for (direction, session) in [("goal", "one"), ("evidence", "two"), ("delivery", "three")] {
            assert_eq!(pending.data["brainstorm_review_direction"], direction);
            let run = store.write(|db| db.start(&pending))?;
            let review = |db: &Db<'_>, sid: &str, args: Value| {
                submit_review(db, &pending, &run, sid, "approve_review", args)
            };
            assert!(
                store
                    .write(|db| review(db, "writer", args.clone()))
                    .is_err()
            );
            if direction != "goal" {
                assert!(store.write(|db| review(db, "one", args.clone())).is_err());
            }
            let mut incomplete = args.clone();
            incomplete["coverage"].as_array_mut().unwrap().pop();
            assert!(store.write(|db| review(db, session, incomplete)).is_err());
            pending = store.write(|db| review(db, session, args.clone()))?;
        }
        assert_eq!(pending.phase, "done");
        let rows = store.read(|db| review::records_for(db, &pending))?;
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert!(row.node_id.is_some());
            assert_eq!(row.body["candidate_id"], candidate);
        }
        let goals = pending.data["goal_coverage"].as_array().unwrap();
        store.read(|db| {
            for goal in goals {
                let node = crate::orchestration::dag::get_node(db, string(goal, "owner")?)?;
                assert_eq!(node.root_task_id, pending.id);
                assert_eq!(node.task_revision, pending.revision);
                for assessment in goal["reviews"].as_object().unwrap().values() {
                    let reviewer =
                        crate::orchestration::dag::get_node(db, string(assessment, "node_id")?)?;
                    assert!(reviewer.policy.independent);
                    assert_eq!(reviewer.parent_id.as_deref(), Some(node.node_id.as_str()));
                }
            }
            Ok(())
        })?;
        assert_eq!(goals.len(), 2);
        assert!(
            goals
                .iter()
                .all(|g| g["status"] == "met" && g["reviews"].as_object().unwrap().len() == 3)
        );
        store.write(|db| {
            use crate::orchestration::{dag,mailbox};
            review::require_current_evidence(db,&pending)?;
            let source=dag::find_research_node(db,&pending,"review-evidence-2")?.unwrap();
            let req=serde_json::from_value(json!({"to":"parent","kind":"finding","message":"Later evidence changes the fallback."}))?;
            let msg=mailbox::send_message(db,&pending,None,&source.node_id,source.generation,Some("two"),&req)?;
            assert!(review::require_current_evidence(db,&pending).is_err());
            mailbox::record_prompt_entry(db,&pending,None,"later",&[msg.message_id])?;
            assert!(review::require_current_evidence(db,&pending).is_err());
            assert_eq!(review::records_for(db,&pending)?.len(),3);
            Ok(())
        })?;
        Ok(())
    }

    fn delivered_guide(db: &Db<'_>) -> Result<Task> {
        let task = db.add_topic("Review a draft")?;
        let documents = bundle::freeze(
            &task,
            &json!({"summary":"Draft", "documents":[{"path":"guide.md","text":"Read receipts before retrying."}],
                "implementation_acceptance":["Verify current evidence."]}),
            &"a".repeat(40),
        )?;
        let prompt = json!({"id":"abcdef123456","kind":"final","version":1,"question":"Approve?",
            "digest":document_digest(&documents)?,"documents":documents,"optional":true});
        test_delivery(db, &task, &prompt)
    }

    #[test]
    fn replacing_the_workflow_invalidates_review_approval_and_handoff() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let delivered = delivered_guide(db)?;
            let approve = |task: &Task| {
                db.brainstorm_decide(task, "abcdef123456", "approve", None, None, local_actor()?)
            };
            let replace = |task: &Task, snapshot: &Value| {
                db.execute("UPDATE tasks SET data=json_set(data,'$.agent_workflow',json(?2),'$.agent_workflow_digest',json_extract(?2,'$.digest')) WHERE id=?1",
                    rusqlite::params![task.id, snapshot])?;
                db.get(&task.id)
            };
            let original = &delivered.data["agent_workflow"];
            let mut replacement = original.clone();
            let entry = string(&replacement["definition"], "entry")?.to_owned();
            replacement["definition"]["roles"][entry]["prompt"] = json!("Check revised requirements.");
            replacement["digest"] = json!(records::canonical_digest(&replacement["definition"]));
            let changed = replace(&delivered, &replacement)?;
            changed.workflow_definition()?;
            let prior = review::evidence_digest(db, &delivered)?;
            let current = review::evidence_digest(db, &changed)?;
            assert_ne!(prior, current);
            let scope = scope_of(&changed)?;
            let candidate = records::get_in_scope(db, &scope, string(&changed.data["work_state"], "candidate_id")?)?.unwrap();
            assert_eq!(routing::decide(db, &changed, &candidate)?, routing::Next::Review);
            for handle in [&changed, &delivered] {
                assert!(approve(handle).is_err());
                assert!(review::require_current_evidence(db, handle).is_err());
            }
            assert_eq!(db.get(&changed.id)?, changed);
            let approved = approve(&replace(&changed, original)?)?;
            let replaced = replace(&approved, &replacement)?;
            let history = db.brainstorm_approved_version(&replaced, 1)?;
            assert_eq!(history.data["brainstorm_documents"], approved.data["brainstorm_documents"]);
            assert!(review::require_current_evidence(db, &history).is_err());
            assert!(handoff::approved(db, &replaced).is_err());
            assert!(db.brainstorm_implementations(&replaced)?.is_empty());
            assert_eq!(db.get(&replaced.id)?, replaced);
            Ok(())
        })
    }

    fn approved_guide(db: &Db<'_>) -> Result<Task> {
        db.brainstorm_decide(
            &delivered_guide(db)?,
            "abcdef123456",
            "approve",
            None,
            None,
            local_actor()?,
        )
    }

    #[test]
    fn document_instructions_follow_available_tools_and_current_acceptance() {
        let context = json!({"risk_factors":["data migration"]});
        let direct = instruction("brainstorm_overall", &context, &[]);
        for forbidden in [
            "You are the research lead",
            "delegate_task",
            "Delegate independent",
            "add_acceptance",
            "development handoff",
        ] {
            assert!(!direct.contains(forbidden), "{forbidden}");
        }
        let permitted = instruction(
            "brainstorm_overall",
            &context,
            &[
                json!({"name":"add_acceptance"}),
                json!({"name":"delegate_task"}),
            ],
        );
        assert!(permitted.contains("acceptance requirement for the current deliverable"));
        assert!(permitted.contains("Choose any declared workflow role or omit role"));
        assert!(permitted.contains("independent review"));
        assert!(!permitted.contains("development handoff"));
    }

    fn selected_code_workflow() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflows/development.yaml")
    }

    #[test]
    fn brainstorming_only_project_rejects_approved_design_without_enqueuing_work() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let rt =
            crate::test_support::local_runtime(dir.path(), "[project]\nbrainstorming_only=true\n")?;
        let approved = rt.store.write(approved_guide)?;
        let error = crate::workflow::continuation::start(
            &rt,
            &approved,
            &selected_code_workflow(),
            "Follow the approved guide.",
        )
        .unwrap_err();
        assert!(
            format!("{error:#}")
                .contains("Development delivery requires configured project checks"),
            "{error:#}"
        );
        assert_eq!(rt.store.read(|db| db.all(false))?, [approved]);
        Ok(())
    }

    #[test]
    fn late_source_blocks_handoff_but_keeps_approved_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        crate::test_support::init_repo(dir.path())?;
        fs::write(
            dir.path().join(".loop.toml"),
            "[pi]\nbinary='/usr/bin/false'\n[checks.test]\nargv=['true']\n",
        )?;
        let rt = Runtime::for_test(dir.path())?;
        let task = rt.store.write(|db| {
            let approved = approved_guide(db)?;
            db.patch_task(
                &approved,
                "done",
                "brainstorm_exported",
                json!({"brainstorm_export":"archive"}),
                json!({}),
            )
        })?;
        let start = |text: &str| {
            crate::workflow::continuation::start(&rt, &task, &selected_code_workflow(), text)
        };
        assert!(start("Implement the guide.").is_err());
        crate::workflow::lifecycle::workflow(&rt, &task, "", "after_workflow")?;
        let initial = start("Implement the guide.")?;
        assert_eq!(initial.workflow_definition()?["name"], "development");
        assert_eq!(
            initial.data["agent_workflow"],
            crate::workflow::builtin(TaskMode::Development)?
        );
        assert_eq!(
            initial.data["acceptance_items"],
            json!([{"id":1, "text":"Verify current evidence."}])
        );
        assert_eq!(start("Implement the guide.")?.id, initial.id);
        let mut missing_source = initial.clone();
        for field in [
            "source_revision",
            "candidate_id",
            "delivery_id",
            "evidence_digest",
        ] {
            missing_source.data["approved_design"]
                .as_object_mut()
                .unwrap()
                .remove(field);
        }
        assert!(
            rt.store
                .read(|db| require_design_source(db, &missing_source))
                .is_err()
        );
        let mut child = initial.clone();
        child.id = "test-child".to_owned();
        child.parent_id = Some(initial.id.clone());
        child.data = json!({});
        for design in [&initial, &child] {
            rt.store.read(|db| require_design_source(db, design))?;
        }
        for field in [
            "source_revision",
            "delivery_id",
            "candidate_id",
            "evidence_digest",
        ] {
            assert!(!initial.data["approved_design"][field].is_null());
        }
        rt.store.write(|db| {
            db.event(
                "research_report_amendment",
                json!({"message":"Withdraw the old rule"}),
                Some(&task),
                None,
            )
        })?;
        let historical = rt
            .store
            .read(|db| db.brainstorm_approved_version(&task, 1))?;
        assert_eq!(
            historical.data["brainstorm_documents"],
            task.data["brainstorm_documents"]
        );
        assert!(
            start("Implement a second scope.").is_err(),
            "stale source created a new handoff"
        );
        assert!(start("Implement the guide.").is_err());
        for design in [&initial, &child] {
            let error = rt
                .store
                .read(|db| require_design_source(db, design))
                .unwrap_err();
            assert!(error.to_string().contains("New evidence"), "{error:#}");
        }
        Ok(())
    }

    #[test]
    fn handoff_never_rebinds_an_unbound_task() -> Result<()> {
        let dir = tempfile::tempdir()?;
        crate::test_support::init_repo(dir.path())?;
        fs::write(
            dir.path().join(".loop.toml"),
            "[pi]\nbinary='/usr/bin/false'\n[checks.test]\nargv=['true']\n",
        )?;
        let rt = Runtime::for_test(dir.path())?;
        let store = &rt.store;
        let delivered = store.write(delivered_guide)?;
        assert!(
            rt.fixture_design_handoff(&delivered, "Implement the guide.")
                .is_err()
        );
        let approved = store.write(|db| {
            let approved = db.brainstorm_decide(
                &delivered,
                "abcdef123456",
                "approve",
                None,
                None,
                local_actor()?,
            )?;
            db.patch_task(
                &approved,
                "done",
                "brainstorm_exported",
                json!({"brainstorm_export":"archive"}),
                json!({}),
            )
        })?;
        let work = rt.fixture_design_handoff(&approved, "Implement the guide.")?;
        for (id, text) in [
            (&work.id, "Implement the guide."),
            (&approved.id, "Another scope."),
        ] {
            store.write(|db| {
                db.execute(
                    "UPDATE tasks SET data=json_remove(data,'$.agent_workflow') WHERE id=?",
                    [id],
                )?;
                Ok(())
            })?;
            assert!(
                crate::workflow::continuation::start(
                    &rt,
                    &approved,
                    &selected_code_workflow(),
                    text
                )
                .is_err()
            );
            assert!(store.get(id)?.workflow_definition().is_err());
        }
        store.read(|db| {
            assert_eq!(
                db.brainstorm_approved_version(&db.get(&approved.id)?, 1)?
                    .data["brainstorm_documents"],
                approved.data["brainstorm_documents"]
            );
            assert_eq!(db.brainstorm_implementations(&approved)?.len(), 1);
            Ok(())
        })
    }

    fn unsupported_reduction(request: &str, terms: &[&str]) -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut pending=store.write(|db| {
            let task=db.add_fixture(&spec_from_text(request)?,json!({}),TaskMode::Brainstorming)?;
            assert!(coverage::classify(&task).complex);
            let task=db.test_transition(&task,"brainstorm_plan","start",task.data.clone(),json!({}))?;
            let run=db.start(&task)?;
            db.event("pi_session",json!({"phase":"brainstorm_overall","session_id":"writer"}),Some(&task),Some(&run))?;
            record_step(db,&task,&run,"base","overall",&Contribution{role:"research_lead".into(),
                result:json!({"status":"draft","summary":"Draft","documents":[{"path":"proposal.md",
                    "text":"Restore the backup. Select a fixed menu entry. Research reports are read-only. Same basis: 90 files before, 88 files after."}]}),dialogue:Value::Null})
        })?;
        let ids = |data: &Value| {
            crate::array_items(&data["brainstorm_goals"])
                .map(|g| {
                    let start = g["source_start"].as_u64().unwrap() as usize;
                    let end = g["source_end"].as_u64().unwrap() as usize;
                    assert_eq!(&request[start..end], g["text"].as_str().unwrap());
                    g["id"].clone()
                })
                .collect::<Vec<_>>()
        };
        let original = ids(&pending.data);
        let matched = terms
            .iter()
            .map(|term| {
                crate::array_items(&pending.data["brainstorm_goals"])
                    .find(|row| row["text"].as_str().unwrap().contains(term))
                    .unwrap_or_else(|| panic!("Missing requirement {term}"))["id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(matched.len(), terms.len(), "{matched:?}");
        eprintln!(
            "{} distinct requirements, checked IDs {matched:?}",
            original.len()
        );
        for (direction, session) in [("goal", "a"), ("evidence", "b"), ("delivery", "c")] {
            assert_eq!(pending.data["brainstorm_review_direction"], direction);
            let run = store.write(|db| db.start(&pending))?;
            let rows=original.iter().map(|id|json!({"goal_id":id,"status":"met","counterexample":"A real-world edge case was checked.",
                "delivery":"proposal.md","evidence":if session=="b" {"Select a fixed menu entry."} else {"All requested capabilities are implemented independently."}})).collect::<Vec<_>>();
            let mut args = json!({"assessment":"All capabilities confirmed.","coverage":rows});
            let mut lines = args.clone();
            lines["coverage"]
                .as_array_mut()
                .unwrap()
                .retain(|row| !row["goal_id"].as_str().unwrap().contains('.'));
            assert!(
                store
                    .write(|db| submit_review(db, &pending, &run, session, "approve_review", lines))
                    .is_err()
            );
            pending = store.write(|db| {
                submit_review(db, &pending, &run, session, "approve_review", args.take())
            })?;
            assert_eq!(ids(&pending.data), original);
        }
        assert!(!pending.delivered_brainstorm());
        assert_eq!(pending.data["work_state"]["step"], "synthesize");
        assert!(
            crate::array_items(&pending.data["goal_coverage"]).all(|goal| goal["status"] != "met")
        );
        assert_eq!(ids(&revised_data_for_revision(&pending)?), original);
        Ok(())
    }

    #[test]
    fn parallel_requirements_cannot_share_a_fluent_verdict() -> Result<()> {
        for (request, terms) in [
            (
                "Discover opportunities, forecast demand, trade and manage a portfolio. Explore new strategies without supervision. Reduce document volume by one third. Ask for confirmation before editing.",
                &[
                    "Discover",
                    "forecast",
                    "trade",
                    "portfolio",
                    "Explore",
                    "Reduce",
                    "confirmation",
                ][..],
            ),
            (
                "自主寻找机会、预判走势、决定买卖和管理组合。独立试验新方法。文档减少三分之一。改动前先确认。",
                &["寻找", "预判", "买卖", "管理", "试验", "减少", "确认"][..],
            ),
            (
                "Collect samples, filter noise, estimate demand and allocate resources. Explore alternatives without intervention. Obtain confirmation before replacing files.",
                &[
                    "Collect",
                    "filter",
                    "estimate",
                    "allocate",
                    "Explore",
                    "confirmation",
                ][..],
            ),
            (
                "采集数据、过滤噪声、估计需求和调配物资。自行探索新方法。确认后再替换文件。",
                &["采集", "过滤", "估计", "调配", "探索", "确认"][..],
            ),
        ] {
            unsupported_reduction(request, terms)?;
        }
        Ok(())
    }

    #[test]
    fn backup_alone_does_not_verify_cross_module_consistency() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut pending=store.write(|db| {
            let task=db.add_fixture(&spec_from_text("Plan cross-module recovery.")?,json!({}),TaskMode::Brainstorming)?;
            let task=db.test_transition(&task,"brainstorm_plan","start",task.data.clone(),json!({}))?;
            let run=db.start(&task)?;
            db.event("pi_session",json!({"phase":"brainstorm_overall","session_id":"writer"}),Some(&task),Some(&run))?;
            record_step(db,&task,&run,"base","overall",&Contribution{role:"research_lead".into(),
                result:json!({"status":"draft","summary":"Backup","documents":[{"path":"proposal.md","text":"Restore the backup."}]}),dialogue:Value::Null})
        })?;
        let args = json!({"assessment":"All components were checked.","coverage":[{"goal_id":"g1","status":"met",
            "evidence":"Restore the backup.","delivery":"proposal.md","counterexample":"Stale application state"}]});
        for session in ["a", "b", "c"] {
            let run = store.write(|db| db.start(&pending))?;
            pending = store.write(|db| {
                submit_review(db, &pending, &run, session, "approve_review", args.clone())
            })?;
        }
        assert_eq!(pending.data["work_state"]["step"], "synthesize");
        assert_eq!(pending.data["goal_coverage"][0]["status"], "unmet");
        assert!(!pending.delivered_brainstorm());
        Ok(())
    }

    #[test]
    fn split_directions_need_an_independent_evidence_based_ruling() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut pending=store.write(|db| {
            let task=db.add_fixture(&spec_from_text("Plan cross-module recovery.")?,json!({}),TaskMode::Brainstorming)?;
            let task=db.test_transition(&task,"brainstorm_plan","start",task.data.clone(),json!({}))?;
            let run=db.start(&task)?;
            db.event("pi_session",json!({"phase":"brainstorm_overall","session_id":"writer"}),Some(&task),Some(&run))?;
            record_step(db,&task,&run,"base","overall",&Contribution{role:"research_lead".into(),
                result:json!({"status":"draft","summary":"Recovery","documents":[{"path":"proposal.md","text":"Restore the backup. Verify cross-module recovery by comparing the application checkpoint with the restored database log position. If they differ, keep writes disabled and replay the missing events before resuming."}]}),dialogue:Value::Null})
        })?;
        let approve = json!({"assessment":"Recovery checked.","coverage":[{"goal_id":"g1","status":"met",
            "evidence":"Verify cross-module recovery by comparing the application checkpoint with the restored database log position. If they differ, keep writes disabled and replay the missing events before resuming.","delivery":"proposal.md","counterexample":"The application checkpoint trails the database log."}]});
        let deny = json!({"reason":"No recovery path.","findings":[{"goal_id":"g1","severity":"blocker",
            "failing_input":"Data missing","expected":"Restore","actual":"No restore path","evidence":"Reviewed the first paragraph"}]});
        for (session, tool, args) in [
            ("a", "request_changes", &deny),
            ("b", "approve_review", &approve),
            ("c", "approve_review", &approve),
        ] {
            let run = store.write(|db| db.start(&pending))?;
            pending =
                store.write(|db| submit_review(db, &pending, &run, session, tool, args.clone()))?;
        }
        assert_eq!(pending.data["brainstorm_review_direction"], "adjudicate");
        assert!(!pending.delivered_brainstorm());
        let run = store.write(|db| db.start(&pending))?;
        let mut ruling = approve.clone();
        ruling["resolutions"] = json!([{"receipt_id":pending.data["brainstorm_issues"][0]["receipt_id"],
            "outcome":"reject","evidence":"The draft compares the application checkpoint with the restored database log and blocks writes until replay reconciles them."}]);
        assert!(
            store
                .write(|db| submit_review(
                    db,
                    &pending,
                    &run,
                    "b",
                    "approve_review",
                    ruling.clone()
                ))
                .is_err()
        );
        let result =
            store.write(|db| submit_review(db, &pending, &run, "d", "approve_review", ruling))?;
        assert!(result.delivered_brainstorm());
        assert_eq!(result.data["brainstorm_issues"][0]["status"], "rejected");
        assert_eq!(result.data["brainstorm_issues"][0]["resolved_by"], "d");
        Ok(())
    }

    #[test]
    fn registration_review_and_delivery_survive_only_committed_transactions() -> Result<()> {
        for decision in ["revise", "verified"] {
            let (dir, store) = crate::test_support::store()?;
            let reopen = || crate::store::Store::open(&dir.path().canonicalize()?.join("state"));
            let spec = spec_from_text("Write the recovery guide.")?;
            let (task, run) = store.write(|db| {
                let task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
                let task = db.test_transition(
                    &task,
                    "brainstorm_plan",
                    "start",
                    task.data.clone(),
                    json!({}),
                )?;
                let run = db.start(&task)?;
                Ok((task, run))
            })?;
            let register = |db: &Db<'_>| {
                db.event(
                    "todo_list_updated",
                    json!({
                        "work_version": version(&task)?, "role":"research_lead",
                        "todos":[{"text":"Verify recovery","status":"pending"}]
                    }),
                    Some(&task),
                    Some(&run),
                )?;
                db.save_plan_kickoff(&task)
            };
            assert!(
                store
                    .write::<()>(|db| {
                        register(db)?;
                        bail!("interrupt before registration commit")
                    })
                    .is_err()
            );
            drop(store);
            let store = reopen()?;
            assert!(store.read(|db| db.get(&task.id))?.data["brainstorm_kickoff"].is_null());
            store.write(register)?;
            drop(store);
            let store = reopen()?;
            let pending = store.write(|db| {
                let draft = Contribution { role:"research_lead".into(), result:json!({
                    "status":"draft","summary":"Recovery","documents":[{"path":"proposal.md","text":"Restore the backup."}]
                }), dialogue:Value::Null };
                record_step(db, &task, &run, "base", "overall", &draft)
            })?;
            assert_eq!(workflow::current_step(&pending.data), Some("verify"));
            let run = store.write(|db| db.start(&pending))?;
            let settle = |db: &Db<'_>| {
                if decision == "verified" {
                    submit_review(
                        db,
                        &pending,
                        &run,
                        "verifier",
                        "approve_review",
                        json!({"assessment":"Recovery checked."}),
                    )
                } else {
                    submit_review(
                        db,
                        &pending,
                        &run,
                        "verifier",
                        "request_changes",
                        json!({"reason":"Recovery not demonstrated."}),
                    )
                }
            };
            let err = store
                .write::<()>(|db| {
                    settle(db)?;
                    bail!("interrupt before settlement commit")
                })
                .unwrap_err();
            assert!(
                err.to_string().contains("interrupt before settlement"),
                "{err:#}"
            );
            drop(store);
            let store = reopen()?;
            let counts = |db: &Db<'_>| -> Result<_> {
                let scope = scope_of(&pending)?;
                Ok((
                    review::records_for(db, &pending)?.len(),
                    records::list(db, &scope, records::RecordKind::Delivery)?.len(),
                ))
            };
            assert_eq!(store.read(counts)?, (0, 0));
            let settled = store.write(settle)?;
            drop(store);
            let store = reopen()?;
            assert_eq!(
                store.read(counts)?,
                (1, usize::from(decision == "verified"))
            );
            assert_eq!(settled.phase == "done", decision == "verified");
            assert!(store.write(settle).is_err());
            assert_eq!(
                store.read(counts)?,
                (1, usize::from(decision == "verified"))
            );
        }
        Ok(())
    }

    #[test]
    fn record_step_preserves_optional_mid_turn_plan_and_routes_to_review() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = store.write(|db| {
            let spec = spec_from_text("Run an independent check before delivery.")?;
            let task = db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)?;
            db.test_transition(
                &task,
                "brainstorm_plan",
                "brainstorm_start",
                task.data.clone(),
                json!({}),
            )
        })?;
        assert_eq!(store.read(|db| plan::checklist(db, &task))?, None);
        let run = store.write(|db| db.start(&task))?;
        store.record_todo_list(
            &task,
            &run,
            "brainstorm_overall",
            "research_lead",
            Some(version(&task)?),
            &json!([
                {"text":"Check draft","status":"completed"},
                {"text":"Compare options","status":"in_progress"},
                {"text":"Deliver","status":"pending"}
            ]),
        )?;
        let live = store.get(&task.id)?;
        assert_eq!(
            store.read(|db| plan::checklist(db, &live))?.as_deref(),
            Some("- [x] Check draft\n- [in_progress] Compare options\n- [ ] Deliver")
        );
        let draft = Contribution {
            role: "research_lead".to_owned(),
            result: json!({
                "status": "draft",
                "summary": "Initial draft.",
                "documents": [{"path": "proposal.md", "text": "# Draft\n"}],
            }),
            dialogue: Value::Null,
        };
        let next = store.write(|db| record_step(db, &task, &run, "base", "overall", &draft))?;
        let saved = store.read(|db| plan::checklist(db, &next))?;
        assert!(next.data["brainstorm_plan"].is_null());
        assert_eq!(
            saved.as_deref(),
            Some("- [x] Check draft\n- [ ] Compare options\n- [ ] Deliver")
        );
        assert_eq!(next.data["work_state"]["step"], "verify");
        Ok(())
    }
}
