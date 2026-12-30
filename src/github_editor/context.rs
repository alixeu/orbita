//! Read-only task context extraction and UTF-8 safe pagination for GitHub
//! editor sessions. Never performs network calls or database mutations.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::contract::PublicationTarget;
use crate::brainstorming;
use crate::nonempty_text;
use crate::orchestration::{dag, model::WorkState};
use crate::orchestration::{
    records::{self, RecordKind},
    workflow::State,
};
use crate::redact;
use crate::settings::digest;
use crate::store::{Db, Task, TaskMode};

pub(crate) const MAX_PAGE_BYTES: usize = 24_000;
const MANIFEST_NAME: &str = "loop-manifest.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MaterialPage {
    pub source: String,
    pub offset: usize,
    pub total: usize,
    pub next_offset: Option<usize>,
    pub content: String,
}

pub(super) fn redact_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if is_internal_secret_key(k) {
                    continue;
                }
                out.insert(k.clone(), redact_value(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn is_internal_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "token"
            | "api_key"
            | "apikey"
            | "secret"
            | "password"
            | "private_key"
            | "access_token"
            | "refresh_token"
            | "session_file"
            | "session_id"
            | "run_id"
            | "call_id"
            | "invocation_id"
            | "operator_id"
            | "user_id"
            | "binding"
            | "model"
            | "manager_session_file"
            | "thinkingsignature"
    )
}

fn is_internal_secret_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower == MANIFEST_NAME || lower.ends_with(&format!("/{MANIFEST_NAME}")) {
        return true;
    }
    let filename = lower.rsplit('/').next().unwrap_or(&lower);
    filename == ".env"
        || filename.starts_with(".env.")
        || filename.ends_with(".pem")
        || filename.ends_with(".key")
        || filename == "id_rsa"
        || filename == "id_ed25519"
        || filename.contains("credentials")
        || filename.contains("secret")
}

pub(super) fn paginate_text(
    source: &str,
    text: &str,
    offset: usize,
    limit: usize,
) -> Result<MaterialPage> {
    let total = text.len();
    let bounded_limit = if limit == 0 {
        MAX_PAGE_BYTES
    } else {
        limit.min(MAX_PAGE_BYTES)
    };
    ensure!(
        offset <= total,
        "Invalid offset {offset} for '{source}' (total bytes: {total})."
    );
    ensure!(
        text.is_char_boundary(offset),
        "Invalid offset {offset} for '{source}': must fall on a UTF-8 character boundary."
    );
    if offset == total {
        return Ok(MaterialPage {
            source: source.to_owned(),
            offset,
            total,
            next_offset: None,
            content: String::new(),
        });
    }

    let mut end = offset.saturating_add(bounded_limit).min(total);
    while end > offset && !text.is_char_boundary(end) {
        end -= 1;
    }
    // Guarantee forward progress if `bounded_limit` is smaller than one UTF-8 character.
    if end == offset {
        let ch = text[offset..]
            .chars()
            .next()
            .expect("offset < total implies at least one character");
        end = offset + ch.len_utf8();
    }
    let next_offset = (end < total).then_some(end);
    Ok(MaterialPage {
        source: source.to_owned(),
        offset,
        total,
        next_offset,
        content: text[offset..end].to_owned(),
    })
}

/// Recommend the GitHub publication target for a task mode.
pub(crate) fn recommended_target(task: &Task) -> PublicationTarget {
    match task.mode {
        TaskMode::Brainstorming => PublicationTarget::Discussion,
        TaskMode::Development => PublicationTarget::Issue,
    }
}

/// Return the current logical version number of the task.
pub(crate) fn current_source_version(task: &Task) -> i64 {
    match task.mode {
        TaskMode::Brainstorming => crate::orchestration::dag::plan_version(task),
        TaskMode::Development => task.revision,
    }
}

// Parking only persists a wait already represented by decision_requested.
fn source_phase(task: &Task) -> &str {
    // Only the digest uses the intended ending. The public task context still
    // says "waiting" until the final remote read-back has been checked.
    if crate::workflow::publication::waiting(task) {
        return "done";
    }
    if task.phase == "waiting"
        && let Some(wait) = task.data.get("waiting").filter(|w| w["kind"] == "decision")
        && let Some(resume) = wait["resume"].as_str()
    {
        return resume;
    }
    &task.phase
}

/// Compute or retrieve the current canonical source digest for the task.
pub(crate) fn current_source_digest(task: &Task) -> String {
    match task.mode {
        TaskMode::Brainstorming => {
            if let Some(d) = nonempty_text(&task.data["brainstorm_digest"]) {
                return d.to_owned();
            }
            if let Some(d) = nonempty_text(&task.data["brainstorm_prompt"]["digest"]) {
                return d.to_owned();
            }
            if let Ok(d) = brainstorming::document_digest(&task.data["brainstorm_documents"]) {
                return d;
            }
            digest(&json!({
                "spec": task.spec,
                "phase": source_phase(task),
                "version": current_source_version(task),
                "documents": task.data["brainstorm_documents"],
                "summary": task.data["research_summary"],
                "proposal_summary": task.data["brainstorm_proposal_summary"],
                "review": task.data["brainstorm_review"],
            }))
        }
        TaskMode::Development => digest(&json!({
            "spec": task.spec,
            "phase": source_phase(task),
            "revision": task.revision,
            "review": task.data["review"],
            "pr": task.data["pr"],
            "merge_commit": task.data["merge_commit"],
        })),
    }
}

pub(crate) fn sync_configured(task: &Task) -> Result<bool> {
    Ok(definition_sync_configured(task.workflow_definition()?))
}

/// Admission check for required publication. A declaration alone never
/// activates optional synchronization, which needs a dispatched hook.
pub fn definition_sync_configured(definition: &Value) -> bool {
    let scopes = std::iter::once(definition).chain(
        definition["roles"]
            .as_object()
            .into_iter()
            .flat_map(|roles| roles.values()),
    );
    scopes
        .flat_map(|scope| scope["hooks"].as_object())
        .flat_map(|events| events.values())
        .flat_map(crate::array_items)
        .any(|hook| hook["handler"] == "github_sync")
}

pub(crate) struct Source {
    pub digest: String,
    pub event_id: i64,
    pub event_digest: String,
    pub base_digest: String,
}

/// A later root event can mask a retired assignment below the cursor.
/// Recheck the original event set, participants and frozen workflow before
/// carrying pending comments into a new draft.
pub(super) fn event_position(db: &Db<'_>, task: &Task, through: i64) -> Result<(i64, String)> {
    task.workflow_definition()?;
    let family = db.editor_event_family(task)?;
    let (event_id, events) = db.editor_event_position(&family, through)?;
    let data = &task.data;
    let mut binding = vec![
        data["agent_workflow"]["digest"].clone(),
        family,
        Value::String(events),
    ];
    // Keep optional sync's original digest. A required receipt and its
    // pending comments also belong to the frozen repository and category.
    if data["require_publication"] == true {
        binding.push(data["publication_destination"].clone());
    }
    Ok((event_id, digest(&Value::Array(binding))))
}

/// Approval uses the unchanged document digest. Editor receipts additionally bind to events.
pub(crate) fn source(db: &Db<'_>, task: &Task) -> Result<Source> {
    let (event_id, event_digest) = event_position(db, task, i64::MAX)?;
    let base_digest = current_source_digest(task);
    let digest = digest(&json!({
        "event_digest":event_digest,
        "base":base_digest,"revision":task.revision,
        "phase":source_phase(task), "event_id":event_id, "review":task.data.get("brainstorm_review"),
        "decision":task.data.get("brainstorm_decision"), "candidate":task.data.get("brainstorm_candidate"),
    }));
    Ok(Source {
        digest,
        event_id,
        event_digest,
        base_digest,
    })
}

/// Extract the latest review verdict/status string for the task, if any.
pub(crate) fn current_review_verdict(task: &Task) -> Option<String> {
    let raw = match task.mode {
        TaskMode::Brainstorming => task.data["brainstorm_review"]["status"]
            .as_str()
            .or_else(|| task.data["brainstorm_review"]["verdict"].as_str()),
        TaskMode::Development => task.data["review"]["verdict"]
            .as_str()
            .or_else(|| task.data["review"]["status"].as_str()),
    };
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Return metadata for all readable draft documents, excluding internal manifests and secrets.
pub(crate) fn draft_document_list(task: &Task) -> Vec<Value> {
    let Some(map) = task.data["brainstorm_documents"].as_object() else {
        return Vec::new();
    };
    let ordered: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
    ordered
        .into_iter()
        .filter(|(path, _)| !is_internal_secret_path(path))
        .filter_map(|(path, value)| {
            let text = value.as_str()?;
            Some(json!({
                "path": path,
                "byte_len": text.len(),
                "char_len": text.chars().count(),
                "line_count": text.lines().count(),
            }))
        })
        .collect()
}

/// Build the read-only task context summary exposed to the editor session.
pub(crate) fn task_context_json(
    task: &Task,
    existing_publication: Option<&Value>,
    linked_issues: &[Value],
) -> Value {
    let summary = nonempty_text(&task.data["brainstorm_proposal_summary"])
        .or_else(|| nonempty_text(&task.data["research_summary"]))
        .map(redact);
    let approved_design = if task.data["approved_design"].is_object() {
        redact_value(&json!({
            "task_id": task.data["approved_design"]["task_id"],
            "version": task.data["approved_design"]["version"],
            "digest": task.data["approved_design"]["digest"],
            "base": task.data["approved_design"]["base"],
        }))
    } else {
        Value::Null
    };
    let linked: Vec<Value> = linked_issues.iter().map(redact_value).collect();
    json!({
        "task_id": task.id,
        "mode": task.mode.canonical_name(),
        "source": task.source,
        "phase": task.phase,
        "branch": task.branch,
        "issue": task.issue,
        "parent_id": task.parent_id,
        "revision": task.revision,
        "generation": task.generation,
        "created_at": task.created_at,
        "recommended_target": recommended_target(task).as_str(),
        "version": current_source_version(task),
        "source_digest": current_source_digest(task),
        "review_verdict": current_review_verdict(task),
        "spec": redact_value(&task.spec),
        "summary": summary,
        "pr": redact_value(&task.data["pr"]),
        "merge_commit": redact_value(&task.data["merge_commit"]),
        "approved_design": approved_design,
        "existing_publication": existing_publication.map(redact_value).unwrap_or(Value::Null),
        "linked_issues": linked,
        "documents": draft_document_list(task),
    })
}

/// Read a bounded, UTF-8 safe page of either the draft manifest index (`path: None`)
/// or a specific draft document (`path: Some(...)`).
pub(crate) fn read_draft_page(
    task: &Task,
    path: Option<&str>,
    offset: usize,
    limit: usize,
    source_digest: &str,
) -> Result<MaterialPage> {
    let Some(doc_path) = path else {
        let index = json!({
            "task_id": task.id,
            "version": current_source_version(task),
            "source_digest": source_digest,
            "documents": draft_document_list(task),
        });
        let text = serde_json::to_string_pretty(&index)
            .context("Failed to serialize draft document index.")?;
        return paginate_text("draft_index", &text, offset, limit);
    };

    ensure!(
        !is_internal_secret_path(doc_path),
        "Draft document '{doc_path}' is internal or restricted and cannot be read."
    );
    let map = task.data["brainstorm_documents"]
        .as_object()
        .context("Task has no draft documents.")?;
    let raw = map
        .get(doc_path)
        .and_then(Value::as_str)
        .with_context(|| format!("Draft document '{doc_path}' was not found."))?;
    let redacted = redact(raw);
    paginate_text(doc_path, &redacted, offset, limit)
}

// Contribution events contain previews. Load the immutable reports once so that
// page offsets stay stable even as subsequent events arrive during editing.
pub(crate) fn research_materials(db: &Db<'_>, task: &Task) -> Result<String> {
    let mut sections = Vec::new();
    task.workflow_definition()?;
    let after = db.editor_confirmed_event(task)?;
    let updates = db.editor_events_since(task, after)?;
    sections.push(format!(
        "## New workflow events after {after} (untrusted)\n{}",
        serde_json::to_string(&redact_value(&Value::Array(updates)))?
    ));
    if task.mode == TaskMode::Brainstorming {
        let state = State::load(&task.data)?;
        let scope = state.scope(task)?;
        if let Some(checklist) = crate::brainstorming::plan::checklist(db, task)? {
            let plan = redact(&checklist);
            sections.push(format!("## Research Plan\n{plan}"));
        }
        // Review history outlives the recent event window. Never expose raw tool
        // commands, session metadata or superseded scopes to the editor.
        for record in records::list(db, &scope, RecordKind::Review)? {
            let review = redact_value(&json!({
                "created_at": record.created_at, "candidate_id": record.candidate_id,
                "status": record.body["status"], "summary": record.body["summary"],
                "checks": record.body["checks"],
            }));
            sections.push(format!("## Review round\n{review}"));
        }
        for record in records::list(db, &scope, RecordKind::Submission)? {
            let Some(node_id) = record.node_id.as_deref() else {
                continue;
            };
            let node = dag::get_node(db, node_id)?;
            if node.work_state == WorkState::Cancelled
                || record.generation != Some(node.generation as i64)
            {
                continue;
            }
            let body = &record.body;
            let material = redact_value(&json!({
                "submission_id": record.id, "created_at": record.created_at, "kind": body["submission_kind"],
                "parent_submission_id": body["parent_submission_id"],
                "assignment": body["assignment_key"], "status": body["status"],
                "question": body["probe_question"], "summary": body["summary"],
                "report": body["report"],
            }));
            sections.push(format!("## Research Submission\n{material}"));
        }
    }

    for (key, title) in [
        ("brainstorm_proposal_summary", "Proposal Summary"),
        ("research_summary", "Brainstorm Summary"),
    ] {
        if let Some(summary) = nonempty_text(&task.data[key]) {
            sections.push(format!("## {title}\n{}", redact(summary)));
        }
    }
    for (key, title) in [
        ("brainstorm_prompt", "Current Prompt"),
        ("research_ideas", "Ideas & Findings"),
        ("brainstorm_research", "Prior Research"),
        ("brainstorm_decision", "Latest Decision"),
        ("brainstorm_decisions", "Decision History"),
    ] {
        let value = &task.data[key];
        if value.is_null()
            || (key == "brainstorm_decisions" && value.as_array().is_none_or(Vec::is_empty))
        {
            continue;
        }
        let text = serde_json::to_string_pretty(&redact_value(value)).unwrap_or_default();
        sections.push(format!("## {title}\n{text}"));
    }
    Ok(sections.join("\n\n"))
}

pub(crate) fn read_research_page(text: &str, offset: usize, limit: usize) -> Result<MaterialPage> {
    paginate_text("research_materials", text, offset, limit)
}

pub(crate) fn message_event(item: &Value) -> Option<i64> {
    let id = item["message_id"].as_i64()?;
    match item["kind"].as_str() {
        Some("finding" | "challenge" | "reply") => item["event_id"].as_i64(),
        None if item["recipient_revision"].is_number() => Some(id),
        _ => None,
    }
}

/// Only project publishable fields from the shared, read-only history. In
/// particular, expose the Pi thread ID but keep the underlying node, source
/// chat, briefs, raw replies and private session metadata out of this view.
pub(super) fn thread_view(
    db: &Db<'_>,
    task: &Task,
    expected_digest: &str,
    name: &str,
    args: &Value,
) -> Result<Value> {
    use crate::workflow::threads::history;
    let live = db.get(&task.id)?;
    super::require_root(&live)?;
    super::verification::verify_task_version_current(
        current_source_version(&live),
        &source(db, &live)?.digest,
        current_source_version(task),
        expected_digest,
    )?;
    let Some(root) = dag::find_root_node(db, &task.id, task.revision, dag::plan_version(task))?
    else {
        ensure!(name == "thread_list", "No workflow threads yet.");
        return Ok(json!({"threads":[],"total":0,"next_offset":null}));
    };
    let raw = match name {
        "thread_list" => history::list(db, task, &root, args)?,
        "thread_read" => history::read(db, task, &root, args)?,
        _ => anyhow::bail!("Only thread_list and thread_read are available to editors."),
    };
    let named_threads = if raw["role"] == "github_editor"
        || crate::array_items(&raw["threads"]).any(|row| row["role"] == "github_editor")
    {
        db.editor_role_threads(&live)?
    } else {
        Vec::new()
    };
    let visible = |row: &Value| {
        row["kind"] != "chat"
            && row["status"] != "cancelled"
            && (row["role"] != "github_editor"
                || named_threads.iter().any(|id| row["node_id"] == id.as_str()))
    };
    ensure!(visible(&raw), "Unavailable thread.");
    let mut out = public_fields(
        &raw,
        &[
            "thread_id",
            "role",
            "view",
            "version",
            "offset",
            "next_offset",
            "total",
        ],
    );
    let view = if name == "thread_list" {
        "threads"
    } else {
        crate::string(args, "view")?
    };
    let events = db.editor_message_events(task, &raw["messages"])?;
    out[view] = match view {
        "threads" => Value::Array(
            crate::array_items(&raw[view])
                .filter(|item| visible(item))
                .map(|item| public_fields(item, &["thread_id", "role", "title", "status"]))
                .collect(),
        ),
        "messages" => Value::Array(
            crate::array_items(&raw[view])
                .filter(|item| {
                    item["sender"] != "github_editor"
                        && message_event(item).is_some_and(|id| events.contains(&id))
                })
                .map(|item| public_fields(item, &["message_id", "kind", "text", "reply_to"]))
                .collect(),
        ),
        "todos" => Value::Array(
            crate::array_items(&raw[view])
                .map(|item| public_fields(item, &["step", "status"]))
                .collect(),
        ),
        "result" => public_fields(&raw[view], &["summary", "status", "submission_id"]),
        _ => anyhow::bail!("Unknown editor thread view."),
    };
    Ok(out)
}

fn public_fields(value: &Value, fields: &[&str]) -> Value {
    let mut result = json!({});
    for &field in fields {
        if let Some(item) = value.get(field).filter(|v| !v.is_object() && !v.is_array()) {
            result[field] = redact_value(item);
        }
    }
    result
}

/// Extract structured review findings, verdicts, test risks, and objections.
pub(crate) fn read_review_findings(task: &Task) -> Value {
    match task.mode {
        TaskMode::Brainstorming => {
            let review = &task.data["brainstorm_review"];
            redact_value(&json!({
                "mode": "brainstorming",
                "verdict": current_review_verdict(task),
                "summary": review["summary"],
                "checks": review["checks"],
                "findings": review["findings"],
                "objections": review["objections"],
                "evidence": review["evidence"],
                "conditions": review["conditions"],
                "decision": task.data["brainstorm_decision"],
                "raw_review": review,
            }))
        }
        TaskMode::Development => {
            let review = &task.data["review"];
            let validation = &task.data["validation"];
            redact_value(&json!({
                "mode": "development",
                "verdict": current_review_verdict(task),
                "summary": review["summary"],
                "head": review["head"],
                "findings": review["findings"],
                "blocking": review["blocking"],
                "test_risks": review["test_risks"],
                "test_risk_reviews": review["test_risk_reviews"],
                "objections": review["objections"],
                "validation": {
                    "status": validation["status"],
                    "checks": validation["checks"],
                    "regression": validation["regression"],
                },
                "pr": task.data["pr"],
                "merge_commit": task.data["merge_commit"],
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_configuration_uses_only_declared_handlers() {
        let global = json!({"hooks":{"before_workflow":[{"handler":"github_sync"}]}});
        let role = json!({"roles":{"host":{"hooks":{"after_tool":[{"tool":"update_plan","handler":"github_sync"}]}}}});
        let inactive = json!({"roles":{"github_editor":{"prompt":"github_sync","hooks":{"after_agent":[{"handler":"sample","prompt":"github_sync"}]}}}});
        assert!(crate::github_editor::definition_sync_configured(&global));
        assert!(crate::github_editor::definition_sync_configured(&role));
        assert!(!crate::github_editor::definition_sync_configured(&inactive));
        assert!(sync_configured(&sample_task(TaskMode::Development, json!({}))).is_err());
    }

    fn sample_task(mode: TaskMode, data: Value) -> Task {
        Task {
            id: "task-001".to_owned(),
            branch: "feat/editor".to_owned(),
            mode,
            parent_id: None,
            spec: json!({"objective": "Build editor", "notes": "Authorization: Bearer secret"}),
            source: "local".to_owned(),
            issue: Some(42),
            issue_digest: None,
            fingerprint: None,
            revision: 3,
            generation: 1,
            phase: "done".to_owned(),
            ready_at: 0,
            data,
            created_at: 1_700_000_000,
        }
    }

    #[test]
    fn draft_index_excludes_manifest_and_secrets() {
        let task = sample_task(
            TaskMode::Brainstorming,
            json!({
                "work_version": 2,
                "brainstorm_digest": "d-v2",
                "brainstorm_documents": {
                    "proposal.md": "# Title\nLine two",
                    "notes/details.md": "Details",
                    "loop-manifest.json": "{\"format\":1}",
                    ".env": "SECRET=1",
                    "certs/server.key": "PRIVATE"
                }
            }),
        );
        let list = draft_document_list(&task);
        let paths: Vec<&str> = list.iter().filter_map(|v| v["path"].as_str()).collect();
        assert_eq!(paths, vec!["notes/details.md", "proposal.md"]);
        assert_eq!(list[1]["line_count"], 2);
        assert!(read_draft_page(&task, Some("loop-manifest.json"), 0, 1024, "digest").is_err());
        assert!(read_draft_page(&task, Some(".env"), 0, 1024, "digest").is_err());
    }

    #[test]
    fn paginates_multibyte_unicode_safely() {
        let content = "αβγδε🚀中文测试\n".repeat(10);
        let task = sample_task(
            TaskMode::Brainstorming,
            json!({
                "work_version": 1,
                "brainstorm_documents": {
                    "unicode.md": content
                }
            }),
        );
        let mut offset = 0;
        let mut reassembled = String::new();
        let mut pages = 0;
        loop {
            let page = read_draft_page(&task, Some("unicode.md"), offset, 17, "digest").unwrap();
            assert!(page.content.len() <= 17);
            reassembled.push_str(&page.content);
            pages += 1;
            match page.next_offset {
                Some(next) => {
                    assert!(next > offset);
                    offset = next;
                }
                None => break,
            }
        }
        assert!(pages > 1);
        assert_eq!(reassembled, content);
        // Offset in the middle of a multibyte character is rejected.
        assert!(read_draft_page(&task, Some("unicode.md"), 1, 10, "digest").is_err());
    }

    #[test]
    fn extracts_review_findings_and_redacts_context() {
        let bs = sample_task(
            TaskMode::Brainstorming,
            json!({
                "work_version": 4,
                "brainstorm_digest": "bs-digest",
                "brainstorm_review": {
                    "status": "verified",
                    "summary": "All claims verified"
                },
                "research_ideas": [{"result": {"summary": "Found root cause"}}]
            }),
        );
        assert_eq!(current_source_version(&bs), 4);
        assert_eq!(current_source_digest(&bs), "bs-digest");
        assert_eq!(current_review_verdict(&bs).as_deref(), Some("verified"));
        let ctx = task_context_json(&bs, None, &[json!({"number": 42})]);
        assert!(!ctx.to_string().contains("secret"));
        assert_eq!(ctx["recommended_target"], "discussion");

        let dev = sample_task(
            TaskMode::Development,
            json!({
                "review": {
                    "verdict": "approve",
                    "summary": "Looks solid",
                    "test_risks": [{"id": 1, "severity": "low"}]
                },
                "validation": {"status": "passed"},
                "pr": {"number": 88},
                "merge_commit": "0123456789abcdef0123456789abcdef01234567"
            }),
        );
        assert_eq!(current_source_version(&dev), 3);
        assert_eq!(current_review_verdict(&dev).as_deref(), Some("approve"));
        let findings = read_review_findings(&dev);
        assert_eq!(findings["verdict"], "approve");
        assert_eq!(findings["validation"]["status"], "passed");
        assert_eq!(findings["test_risks"][0]["id"], 1);
        assert!(!current_source_digest(&dev).is_empty());
    }

    #[test]
    fn pages_complete_scoped_research_reports() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = crate::store::Store::open(&dir.path().canonicalize()?)?;
        let task = store.write(|db| {
            let task = db.add_topic("Research pagination")?;
            dag::sync_research_plan(db, &task, None, &[json!({"assignment_generation":0,"title":"Analyst"})], &[], false)?;
            let node = dag::find_research_node(db, &task, "analyst-0")?.unwrap();
            let state = State::load(&task.data)?;
            let scope = state.scope(&task)?;
            records::insert_idempotent(
                db, &scope, RecordKind::Submission, "analysis", "input", Some(&node.node_id),
                Some(node.generation as i64), None, None, Some("private-session"),
                &json!({"summary":"preview", "report":format!("{}end of report", "Δ".repeat(MAX_PAGE_BYTES))}),
            )?;
            for (key,summary) in [("first","initial objection"),("second","verified revision")] {
                records::insert_idempotent(db,&scope,RecordKind::Review,key,key,None,None,None,None,Some("private-session"),
                    &json!({"summary":summary,"host_commands":["private-command"]}))?;
            }
            Ok(task)
        })?;
        let text = store.read(|db| research_materials(db, &task))?;
        assert!(text.find("initial objection").unwrap() < text.find("verified revision").unwrap());
        assert!(!text.contains("private-command"));
        let mut offset = 0;
        let mut pages = String::new();
        loop {
            let page = read_research_page(&text, offset, MAX_PAGE_BYTES)?;
            pages.push_str(&page.content);
            let Some(next) = page.next_offset else { break };
            offset = next;
        }
        assert!(offset > 0);
        assert_eq!(pages, text);
        assert!(text.contains("end of report"));
        assert!(!text.contains("private-session"));
        let mut next = task;
        let mut state = State::load(&next.data)?;
        state.epoch += 1;
        state.store_into(&mut next.data);
        assert!(
            !store
                .read(|db| research_materials(db, &next))?
                .contains("end of report")
        );
        Ok(())
    }

    #[test]
    fn reads_research_page_with_events() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let text = store.write(|db| {
            let task = db.add_topic("Research")?;
            let task = db.patch_task(
                &task,
                &task.phase,
                "research_drafted",
                json!({
                    "research_summary": "Summary line",
                    "research_ideas": [{"result": {"summary": "Idea A"}}],
                    "brainstorm_decisions": [{"action": "approve", "version": 1}]
                }),
                json!({}),
            )?;
            db.event(
                "brainstorm_review",
                json!({"status":"verified"}),
                Some(&task),
                None,
            )?;
            db.event("heartbeat", json!({"ignored":true}), Some(&task), None)?;
            db.event(
                "decision_answered",
                json!({"answer":"Check edge case","session_id":"private-session"}),
                Some(&task),
                None,
            )?;
            research_materials(db, &task)
        })?;
        let page = read_research_page(&text, 0, MAX_PAGE_BYTES).unwrap();
        assert!(page.content.contains("Idea A"));
        assert!(page.content.contains("brainstorm_review"));
        assert!(page.content.contains("Check edge case"));
        assert!(!page.content.contains("heartbeat"));
        assert!(page.next_offset.is_none());
        assert!(!page.content.contains("private-session"));
        Ok(())
    }
}
