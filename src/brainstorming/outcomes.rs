//! Observed work across all attempts and versions of one discussion. Approval is a
//! decision about a frozen draft. Neither approval nor a response proves an analyst's ROI.

use std::collections::BTreeMap;

use super::document_digest;
use crate::orchestration::{records, workflow, workflow::version};
use crate::{nonempty_text, patch, positive_id, string};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::store::{Db, Task, TaskMode};
use crate::usage::UsageTotals;

fn zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Default, Serialize)]
struct Role {
    sessions: u64,
    tokens: UsageTotals,
    contributions: usize,

    reviews: usize,
    #[serde(default, skip_serializing_if = "zero")]
    goal_reviews: usize,
    #[serde(default, skip_serializing_if = "zero")]
    evidence_reviews: usize,
    #[serde(default, skip_serializing_if = "zero")]
    delivery_reviews: usize,
    revisions_requested: usize,
    drafts: usize,
    web_reports: usize,
}

impl Role {
    fn merge(&mut self, other: &Self) {
        self.sessions += other.sessions;
        self.tokens.merge(&other.tokens);
        self.contributions += other.contributions;

        self.reviews += other.reviews;
        self.goal_reviews += other.goal_reviews;
        self.evidence_reviews += other.evidence_reviews;
        self.delivery_reviews += other.delivery_reviews;
        self.revisions_requested += other.revisions_requested;
        self.drafts += other.drafts;
        self.web_reports += other.web_reports;
    }
}

impl Db<'_> {
    /// Save the first comparison in the same transaction as the first lead update.
    pub(crate) fn save_plan_kickoff(&self, task: &Task) -> Result<()> {
        if task.data["brainstorm_kickoff"].is_null() {
            self.execute(
                "UPDATE tasks SET data=json_set(data,'$.brainstorm_kickoff',json(?2)) WHERE id=?1",
                params![task.id, super::kickoff(self, task)?],
            )?;
        }
        Ok(())
    }

    pub(crate) fn delivered_inspection(&self, task: &Task) -> Result<Option<Value>> {
        let (Some(v), Some(digest)) = (
            positive_id(&task.data["work_version"]),
            nonempty_text(&task.data["brainstorm_digest"]),
        ) else {
            return Ok(None);
        };
        Ok(self
            .scalar(
                "SELECT json_extract(data,'$.results[0].result.inspection') FROM events
              WHERE task_id=?1 AND kind='work_step'
                AND json_extract(data,'$.version')=?2
                AND json_extract(data,'$.digest')=?3
                AND json_type(data,'$.results[0].result.inspection')='object'
              ORDER BY id DESC LIMIT 1",
                params![task.id, v, digest],
            )
            .optional()?)
    }

    /// Current delivery state for each development task admitted from any version of this topic.
    pub fn brainstorm_implementations(&self, topic: &Task) -> Result<Vec<Value>> {
        let tasks = self.rows(
            "SELECT * FROM tasks WHERE json_extract(data,'$.approved_design.task_id')=? AND parent_id IS NULL AND mode='development'
             ORDER BY created_at,rowid",
            [&topic.id],
            Task::from_row,
        )?;
        Ok(tasks
            .into_iter()
            .map(|work| {
                let worktree_exists = self.task_has_worktree(&work);
                let settlement = self.task_settlement(&work);
                json!({
                    "id": work.id,
                    "title": work.spec["title"],
                    "revision": work.revision,
                    "version": work.data["approved_design"]["version"],
                    "design_base": work.data["approved_design"]["base"],
                    "base": work.data["base"],
                    "branch": (!work.branch.is_empty()).then_some(work.branch.as_str()),
                    "phase": work.phase,
                    "settled": settlement.is_settled(),
                    "settlement": settlement,
                    "worktree_exists": worktree_exists,
                    "candidate": work.data["candidate"],
                    "issue": work.issue,
                    "pr": work.data["pr"],
                    "merge_commit": work.data["merge_commit"],
                })
            })
            .collect())
    }

    /// Bind the frozen event, candidate and delivery to one version and epoch.
    pub(crate) fn require_delivery(&self, task: &Task, request: Option<&str>) -> Result<()> {
        ensure!(
            !task.is_workflow_reply(),
            "A reply has no document delivery."
        );
        let wf = workflow::State::load(&task.data)?;
        let scope = records::Scope::new(&task.id, task.revision, version(task)?, wf.epoch);
        let candidate_id = wf
            .candidate_id
            .as_deref()
            .context("Missing delivered candidate.")?;
        let documents = &task.data["brainstorm_documents"];
        let digest = document_digest(documents)?;
        ensure!(
            task.mode == TaskMode::Brainstorming
                && wf.step == workflow::Step::Finalize
                && task.data["brainstorm_digest"] == digest,
            "The draft does not match a finalized delivery."
        );
        let candidate = records::get_in_scope(self, &scope, candidate_id)?
            .filter(|c| c.scope == scope && c.kind == records::RecordKind::Candidate)
            .context("Missing frozen delivery candidate.")?;
        let delivery = records::list(self, &scope, records::RecordKind::Delivery)?
            .into_iter()
            .find(|r| {
                r.candidate_id.as_deref() == Some(candidate_id)
                    && r.input_digest == digest
                    && r.body["document_digest"] == digest
                    && r.body["candidate_id"] == candidate_id
                    && r.body["candidate_digest"] == candidate.input_digest
            })
            .context("Missing matching delivery receipt.")?;
        ensure!(
            delivery.body["review"].is_string(),
            "Delivery receipt is incomplete."
        );
        let frozen = self.delivery_event(task, scope.version)?;
        ensure!(
            request.is_none_or(|id| frozen["prompt"]["id"] == id)
                && frozen["documents"] == *documents
                && frozen["digest"] == digest,
            "The decision does not match the delivered request."
        );
        Ok(())
    }

    fn delivery_event(&self, task: &Task, requested: i64) -> Result<Value> {
        self.scalar(
            "SELECT data FROM events WHERE task_id=?1 AND revision=?2 AND kind='work_step'
             AND json_extract(data,'$.version')=?3 AND json_extract(data,'$.delivered')=1
             ORDER BY id DESC LIMIT 1",
            params![task.id, task.revision, requested],
        )
        .context("That brainstorming version has not been delivered or approved.")
    }

    pub fn brainstorm_approved_version(&self, task: &Task, requested: i64) -> Result<Task> {
        let approved = self.brainstorm_export_version(task, requested)?;
        ensure!(
            approved.data["brainstorm_decision"]["action"] == "approve",
            "That brainstorming version has no human approval."
        );
        Ok(approved)
    }

    /// Historical drafts use their own sealed candidate and epoch, never the live workflow.
    pub fn brainstorm_export_version(&self, task: &Task, requested: i64) -> Result<Task> {
        ensure!(
            task.mode == TaskMode::Brainstorming && requested > 0 && requested <= version(task)?,
            "Expected an existing brainstorming version."
        );
        let mut archived = task.clone();
        let decision = crate::array_items(&task.data["brainstorm_decisions"])
            .find(|entry| entry["action"] == "approve" && entry["version"] == requested);
        if requested != version(task)? {
            let prior = self.delivery_event(task, requested)?;
            let receipt = records::list_version(
                self,
                &task.id,
                task.revision,
                requested,
                records::RecordKind::Delivery,
            )?
            .into_iter()
            .find(|r| r.body["document_digest"] == prior["digest"])
            .context("Missing historical delivery receipt.")?;
            let mut wf = workflow::State::initial();
            wf.step = workflow::Step::Finalize;
            wf.epoch = receipt.scope.epoch;
            wf.candidate_id = receipt.candidate_id;
            archived.phase = "done".into();
            archived.data = patch(
                &task.data,
                json!({
                    "work_state":wf, "work_version":requested,
                    "brainstorm_documents":prior["documents"], "research_base":prior["base"],
                    "brainstorm_digest":prior["digest"], "brainstorm_decision":decision,
                    "brainstorm_decisions":crate::array_items(&task.data["brainstorm_decisions"])
                        .filter(|d| d["version"].as_i64().is_some_and(|v| v <= requested)).collect::<Vec<_>>(),
                    "brainstorm_prompt":null, "brainstorm_export":null, "brainstorm_publication":null,
                }),
            );
        }
        if let Some(decision) = decision {
            let id = string(decision, "request_id")?;
            self.require_delivery(&archived, Some(id))?;
            let recorded: Value = self.scalar(
                "SELECT data FROM events WHERE task_id=?1 AND revision=?2 AND kind='brainstorm_decided'
                 AND json_extract(data,'$.request_id')=?3 AND json_extract(data,'$.action')='approve'
                 ORDER BY id DESC LIMIT 1", params![task.id, task.revision, id],
            ).context("Missing human approval receipt.")?;
            ensure!(
                recorded == *decision
                    && archived.data["brainstorm_decision"] == *decision
                    && decision["digest"] == archived.data["brainstorm_digest"]
                    && decision["candidate_id"] == archived.data["work_state"]["candidate_id"],
                "The approved draft no longer matches the decision."
            );
        } else {
            ensure!(
                archived.delivered_brainstorm()
                    && archived.data["brainstorm_decision"]["action"] != "approve",
                "That brainstorming version has not been delivered or approved."
            );
            self.require_delivery(&archived, None)?;
        }
        Ok(archived)
    }

    // The archive spans revisions. Current outcomes follow the active version.
    pub(crate) fn dialogue(
        &self,
        task: &Task,
        all_versions: bool,
        limit: i64,
    ) -> Result<Vec<Value>> {
        let mut query = self.prepare(
            "SELECT id,created_at,kind,data,run_id FROM events
             WHERE task_id=?1 AND (?2 OR (revision=?3 AND json_extract(data,'$.version') IS ?4))
             AND (kind IN ('agent_reply','brainstorm_dispatch','research_dialogue','research_policy','research_delivery',
                          'orch_node_created','orch_node_state','orch_message_sent','orch_message_delivery','orch_decision',
                          'web_research_requested','web_research_tool','web_research_result','web_research_reused','web_research_budget_reached')
                OR (kind='research_contribution' AND json_extract(data,'$.action')='research_analyze'))
             ORDER BY id DESC LIMIT ?5",
        )?;
        let mut rows = query.query(rusqlite::params![
            task.id,
            all_versions,
            task.revision,
            task.data["work_version"].as_i64(),
            limit,
        ])?;
        let mut turns = Vec::new();
        while let Some(row) = rows.next()? {
            let kind: String = row.get(2)?;
            let data: Value = row.get(3)?;
            let result = &data["contribution"]["result"];
            let researcher = data["requester"]
                .as_str()
                .or(data["role_id"].as_str())
                .or(data["role"].as_str())
                .map(crate::settings::agents::public_role_id);
            let mut turn = json!({
                "id":row.get::<_,i64>(0)?, "at":row.get::<_,i64>(1)?, "kind":kind,
                "run_id":row.get::<_,Option<String>>(4)?, "version":data["version"],
                "researcher":researcher, "phase":data["phase"],
                "session_id":data["session_id"], "parent_session":data["parent_session"],
            });
            for field in [
                "sender",
                "recipient",
                "recipient_session",
                "targets",
                "in_reply_to",
                "delivery",
                "ids",
            ] {
                if let Some(value) = data.get(field) {
                    turn[field] = value.clone();
                }
            }
            match kind.as_str() {
                "orch_node_created" => {
                    turn["status"] = json!("delegate");
                    turn["sender"] = data["parent_id"].clone();
                    turn["recipient"] = data["node_id"].clone();
                    turn["message"] = json!(format!(
                        "{} (D{})",
                        data["title"].as_str().unwrap_or(""),
                        data["depth"].as_u64().unwrap_or(0)
                    ));
                }
                "orch_node_state" => {
                    turn["status"] = data["to"].clone();
                    turn["sender"] = data["node_id"].clone();
                    turn["message"] = data["summary"]
                        .as_str()
                        .or_else(|| data["reason"].as_str())
                        .map(|s| json!(s))
                        .unwrap_or(Value::Null);
                }
                "orch_message_sent" | "orch_message_delivery" => {
                    turn["status"] = json!(
                        data["status"]
                            .as_str()
                            .or_else(|| data["kind"].as_str())
                            .unwrap_or("message")
                    );
                    turn["sender"] = data["sender_id"].clone();
                    turn["recipient"] = data["recipient_id"].clone();
                    turn["message"] = data["summary"].clone();
                }
                "orch_decision" => {
                    turn["status"] = data["action"].clone();
                    turn["sender"] = data["actor_id"].clone();
                    turn["recipient"] = data["target_id"].clone();
                    turn["message"] = data["reason"].clone();
                }
                "research_delivery" => {
                    turn["status"] = data["status"].clone();
                    turn["message"] = data["summary"].clone();
                }
                "agent_reply" | "brainstorm_dispatch" => {
                    turn["status"] = if kind == "brainstorm_dispatch" {
                        json!("dispatch")
                    } else {
                        json!("reply")
                    };
                    turn["text"] = data["text"].clone();
                    turn["actions"] = data["actions"].clone();
                    turn["role"] = data["role"].clone();
                }
                kind if kind.starts_with("web_research_") => {
                    let report = &data["report"];
                    turn["mode"] = json!(data["mode"].as_str().unwrap_or("delegate"));
                    turn["request_id"] = data["request_id"].clone();
                    if kind == "web_research_tool" {
                        turn["source"] = data["source"].clone();
                    } else {
                        turn["message"] = data["question"].clone();
                    }
                    for key in ["tool", "query", "error"] {
                        if let Some(value) = data.get(key) {
                            turn[key] = value.clone();
                        }
                    }
                    turn["status"] = match kind {
                        "web_research_tool" if data["error"].is_string() => json!("tool_error"),
                        "web_research_tool" => json!("tool"),
                        "web_research_requested" => json!("requested"),
                        "web_research_reused" => json!("reused"),
                        "web_research_budget_reached" => json!("budget_reached"),
                        _ if report["reason"] == "provider_policy" => json!("provider_policy"),
                        _ => report["status"].clone(),
                    };
                    turn["summary"] = report["summary"].clone();
                    turn["sources"] = report["sources"].clone();
                    turn["source_details"] = report["source_details"].clone();
                    turn["gap"] = report["gap"].clone();
                    turn["opened_urls"] = data["opened_urls"].clone();
                }
                _ => {
                    if data["manager"].is_string() {
                        turn["manager"] = data["manager"].clone();
                    }
                    for field in ["adopted", "limits"] {
                        if let Some(value) = result.get(field) {
                            turn[field] = value.clone();
                        }
                    }
                    turn["status"] = json!(result["status"].as_str().unwrap_or("provider_policy"));
                    turn["summary"] =
                        json!(data["summary"].as_str().or(result["summary"].as_str()));
                    turn["message"] = json!(
                        result["question"]
                            .as_str()
                            .or(result["instruction"].as_str())
                            .or(result["notes"].as_str())
                    );
                    turn["gap"] = json!(data["contribution"]["dialogue"]["gap"].is_object());
                }
            }
            crate::settings::agents::public_routes(&mut turn);
            crate::pi::sessions::sanitize(&mut turn);
            turns.push(turn);
        }
        turns.reverse();
        Ok(turns)
    }

    pub fn research_outcomes(&self, task: &Task) -> Result<Value> {
        if task.mode != TaskMode::Brainstorming {
            return Ok(Value::Null);
        }
        let mut roles = BTreeMap::<String, Role>::new();
        for (name, (sessions, usage)) in self.task_role_costs(task)? {
            roles.insert(
                name,
                Role {
                    sessions,
                    tokens: usage,
                    ..Role::default()
                },
            );
        }
        // Read each durable contribution once. Step results and probes can repeat it,
        // including after a sibling failed and the cached contribution was reused.
        let mut drafts = BTreeMap::<_, Value>::new();
        let mut receipts = self.prepare(
            "SELECT id, kind, CASE WHEN kind='work_step' THEN json_object(
                'version',json_extract(data,'$.version'),'digest',json_extract(data,'$.digest'),
                'role',json_extract(data,'$.results[0].role')) ELSE data END
             FROM events WHERE task_id=?1 AND (kind IN ('research_contribution','brainstorm_review',
               'brainstorm_decided','web_research_result') OR
               (kind='work_step' AND json_type(data,'$.documents')='object')) ORDER BY id",
        )?;
        let mut rows = receipts.query([&task.id])?;
        while let Some(row) = rows.next()? {
            let event: i64 = row.get(0)?;
            let kind: String = row.get(1)?;
            let data: Value = row.get(2)?;
            let role = |v: &Value| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(crate::settings::agents::public_role)
                    .unwrap_or("unknown")
                    .to_owned()
            };
            match kind.as_str() {
                "research_contribution" => {
                    let contribution = &data["contribution"];
                    let result = &contribution["result"];
                    if !result.is_object() {
                        continue;
                    }
                    let output = roles.entry(role(&contribution["role"])).or_default();
                    output.contributions += 1;
                }
                "brainstorm_review"
                    if matches!(data["status"].as_str(), Some("verified" | "revise")) =>
                {
                    let verifier = roles
                        .entry(super::role_name("brainstorm_verify").into())
                        .or_default();
                    verifier.reviews += 1;
                    match data["direction"].as_str() {
                        Some("goal") => verifier.goal_reviews += 1,
                        Some("evidence") => verifier.evidence_reviews += 1,
                        Some("delivery") => verifier.delivery_reviews += 1,
                        _ => {}
                    }
                    verifier.revisions_requested += usize::from(data["status"] == "revise");
                }

                "web_research_result" if data["report"].is_object() => {
                    roles
                        .entry(if data["mode"] == "direct" {
                            role(&data["role"])
                        } else {
                            "web_researcher".into()
                        })
                        .or_default()
                        .web_reports += 1;
                }
                "work_step" | "brainstorm_decided" => {
                    let (Some(version), Some(digest)) = (
                        data["version"].as_i64(),
                        data["digest"].as_str().filter(|s| !s.is_empty()),
                    ) else {
                        continue;
                    };
                    let key = (version, digest.to_owned());
                    if kind == "brainstorm_decided" {
                        if data["action"] == "approve"
                            && data["kind"] == "final"
                            && let Some(draft) = drafts.get_mut(&key)
                        {
                            draft["approval_event"] = json!(event);
                        }
                        continue;
                    }
                    if drafts.contains_key(&key) {
                        continue;
                    }
                    drafts.insert(key, json!({"version":version,"digest":digest,"draft_event":event,"approval_event":null}));
                    roles.entry(role(&data["role"])).or_default().drafts += 1;
                }
                _ => {}
            }
        }
        let scale = if task.data["research_outline"]["status"] == "draft" {
            json!({"mode":"direct","analysts":0,"merged":0})
        } else {
            task.data["research_outline"]["scale"].clone()
        };
        let mut totals = Role::default();
        let by_role: Vec<_> = roles
            .into_iter()
            .map(|(name, role)| {
                totals.merge(&role);
                let mut row = json!(role);
                row["role"] = json!(name);
                row
            })
            .collect();
        let approvals = drafts
            .values()
            .filter(|draft| !draft["approval_event"].is_null())
            .count();
        let mut report = json!(totals);
        report["scale"] = scale;
        report["roles"] = Value::Array(by_role);
        report["approvals"] = json!(approvals);
        report["draft_receipts"] = Value::Array(drafts.into_values().collect());
        Ok(report)
    }
}
