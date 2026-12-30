//! Original user goals and the risk that decides whether one review is enough.
//! Goal text is write-once. A scope cut stays pending until the user accepts it.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::issues::{self, Meta};
mod requirements;
use crate::store::{Task, TaskMode};
use requirements::extract;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Risk {
    pub complex: bool,
    pub reasons: Vec<&'static str>,
    pub required_sessions: usize,
    // A scope gets its own sessions. Repeated minima on the same subject
    // reinforce one obligation. The whole-candidate floor applies to all.
    obligations: Vec<(String, usize)>,
}

impl Risk {
    pub(crate) fn assignment(&self, mut index: usize) -> Value {
        for (scope, minimum) in &self.obligations {
            if scope.is_empty() {
                continue;
            }
            if index < *minimum {
                return json!({"scope":scope,"ordinal":index+1,"minimum":minimum});
            }
            index -= minimum;
        }
        Value::Null
    }
}

pub(crate) fn request_text(task: &Task) -> String {
    task.spec["original_request"]
        .as_str()
        .or_else(|| task.spec["objective"].as_str())
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn classify(task: &Task) -> Risk {
    let text = task
        .data
        .get("brainstorm_goal_source")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| request_text(task));
    let mut reasons = Vec::new();
    let operation = &task
        .data
        .get("deliverable_intent")
        .cloned()
        .unwrap_or_default();
    if matches!(
        operation["kind"].as_str(),
        Some("staged_apply" | "direct_paths")
    ) {
        if crate::array_items(&operation["archive"]).next().is_some() {
            reasons.push("archive");
        }
        if crate::array_items(&operation["paths"]).count() > 1 {
            reasons.push("multiple_outputs");
        }
    }
    if task.mode == TaskMode::Brainstorming && requirements::compound(&text) {
        reasons.push("compound_requirements");
    }
    let obligations = explicit_reviews(&text);
    let scoped = obligations
        .iter()
        .filter(|(scope, _)| !scope.is_empty())
        .fold(0usize, |sum, (_, count)| sum.saturating_add(*count));
    let minimum = obligations
        .iter()
        .map(|(_, count)| *count)
        .max()
        .unwrap_or(1)
        .max(scoped);
    if minimum > 1 {
        reasons.push("required_independent_reviews");
    }
    if tradeoff(&text) {
        reasons.push("tradeoff");
    }
    if cross_module(&text) {
        reasons.push("cross_module");
    }
    if text.to_lowercase().contains("conflicting evidence")
        || text.contains("证据冲突")
        || crate::array_items(&task.data["brainstorm_issues"]).any(|item| {
            let id = item["identity"].as_str().unwrap_or_default();
            id.starts_with("host:citation:") || RETIRED_CHECKS.contains(&id)
        })
    {
        reasons.push("evidence_risk");
    }
    if migration(&text) {
        reasons.push("migration");
    }
    if text.to_lowercase().contains("independent alternative") || text.contains("独立备选") {
        reasons.push("independent_alternative");
    }
    let complex = !reasons.is_empty();
    Risk {
        required_sessions: if complex { minimum.max(3) } else { 1 },
        complex,
        reasons,
        obligations,
    }
}

pub(crate) fn ensure_goals(data: &mut Value, original: &str) {
    if data["brainstorm_goal_source"].as_str().is_none() {
        data["brainstorm_goal_source"] = json!(original);
    }
    let source = data["brainstorm_goal_source"].as_str().unwrap_or(original);
    if let Some(rows) = data["brainstorm_goals"]
        .as_array()
        .filter(|rows| !rows.is_empty())
    {
        // Keep old receipt IDs and decisions. Enrich only unfinished line-only
        // ledgers on resumption. Never rewrite an archived approval.
        if rows.iter().all(|g| g["source_start"].is_number())
            || data["brainstorm_decision"]["action"] == "approve"
        {
            return;
        }
        let mut upgraded = extract(source);
        for child in &mut upgraded {
            if let Some(old) = rows.iter().find(|g| g["id"] == child["id"]) {
                for (k, v) in old.as_object().into_iter().flatten() {
                    if !matches!(k.as_str(), "text" | "id") {
                        child[k] = v.clone();
                    }
                }
            }
        }
        data["brainstorm_goals"] = Value::Array(upgraded);
        return;
    }
    data["brainstorm_goals"] = Value::Array(extract(source));
}

// Historic receipts still need a grounded review on a changed candidate.
// Their former topic-specific rules never create new obligations.
const RETIRED_CHECKS: [&str; 2] = ["host:valuation", "host:metric"];

/// Compare the frozen candidate to the original request. Domain criteria
/// belong to the selected workflow's reviewers and explicit user goals.
pub(crate) fn assess(data: &mut Value, documents: &Value, meta: &Meta) {
    let source = data["brainstorm_goal_source"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let paths = document_paths(documents);
    let primary = goal_id(data, 0);
    for path in requested_paths(&source) {
        let Some(goal) = crate::array_items(&data["brainstorm_goals"]).find(|goal| {
            let text = goal["text"].as_str().unwrap_or_default();
            text.contains(&path) && target_request(text)
        }) else {
            continue;
        };
        let target_goal = goal["id"].clone();
        if !paths.contains(&path) {
            host_issue(
                data,
                meta,
                &format!("host:file:{path}"),
                target_goal.as_str().unwrap_or(&primary),
                (
                    &path,
                    "The candidate contains this requested file.",
                    "The requested file is not in the candidate.",
                ),
                "omitted_file",
                true,
            );
        } else {
            close_host(
                data,
                &format!("host:file:{path}"),
                meta,
                "The requested file is in the candidate.",
            );
        }
    }
    if let Some(scope_goal) = narrowed_goal(data, documents) {
        host_issue(
            data,
            meta,
            "host:scope",
            &scope_goal,
            (
                "original capability",
                "Keep the requested capability or get an explicit user decision.",
                "The draft drops a requested capability without a user decision.",
            ),
            "scope_unapproved",
            true,
        );
    } else {
        close_host(
            data,
            "host:scope",
            meta,
            "The draft no longer drops the requested capability.",
        );
    }
    refresh_goal_status(data, false);
}

fn target_request(text: &str) -> bool {
    static TARGET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)\b(deliver|create|write|replace|output|produce|update|edit|modify)\b|交付|写入|生成|修改|更新"
    ).unwrap()
    });
    TARGET.is_match(text)
}

/// Keep the evidence from each review bound to the exact bytes it judged.
pub(crate) fn apply_review(data: &mut Value, review: &Value, meta: &Meta) {
    let mut gaps = Vec::new();
    let Some(rows) = data["brainstorm_goals"].as_array_mut() else {
        return;
    };
    let single = rows.len() == 1;
    for goal in rows {
        let entry = crate::array_items(&review["coverage"]).find(|r| r["goal_id"] == goal["id"]);
        let evidence = if let Some(entry) = entry {
            entry.clone()
        } else if single && review["status"] == "verified" && review["checks"][0].is_object() {
            let check = &review["checks"][0];
            json!({"status":"met","counterexample":check["assessment"],"evidence":check["quote"],"delivery":check["path"]})
        } else {
            continue;
        };
        if goal["candidate_id"] != meta.candidate_id {
            goal["reviews"] = json!({});
        }
        goal["candidate_id"] = json!(meta.candidate_id);
        goal["reviews"][&meta.direction] =
            json!({"session_id":meta.session_id,"assessment":evidence});
        for field in ["counterexample", "evidence", "delivery"] {
            goal[field] = evidence[field].clone();
        }
        goal["assessed"] = evidence["status"].clone();
        if evidence["status"] != "met" {
            gaps.push(json!({"goal_id":goal["id"], "failing_input":evidence["counterexample"],
                "expected":goal["text"],"actual":evidence["delivery"],"evidence":evidence["evidence"],
                "kind":"goal_gap","severity":"blocker","waivable":evidence["status"]=="tradeoff_pending"}));
        }
    }
    for gap in gaps {
        issues::settle(data, &gap, meta);
    }
}

pub(crate) fn refresh_goal_status(data: &mut Value, reviews_clear: bool) {
    let goals = data["brainstorm_goals"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut next = Vec::new();
    for mut goal in goals {
        let id = goal["id"].as_str().unwrap_or_default().to_owned();
        let related: Vec<Value> = crate::array_items(&data["brainstorm_issues"])
            .filter(|item| item["goal_id"] == id || item["body"]["goal_id"] == id)
            .cloned()
            .collect();
        let open = |status: &str| {
            related.iter().any(|item| {
                item["status"] == status && (item["formal"] == true || status == "unverified_lead")
            })
        };
        let hard = related.iter().any(|item| {
            item["status"] == "unverified_lead"
                || (item["status"] == "open" && item["waivable"] != true && item["formal"] == true)
        });
        if hard {
            goal["status"] = json!(if goal["assessed"] == "partial" {
                "partial"
            } else {
                "unmet"
            });
        } else if open("needs_user")
            || related
                .iter()
                .any(|item| item["status"] == "open" && item["waivable"] == true)
        {
            goal["status"] = json!("pending_tradeoff");
        } else if related
            .iter()
            .any(|item| item["status"] == "accepted_change")
        {
            goal["status"] = json!("accepted_change");
        } else if reviews_clear && goal["assessed"] == "met" && goal["evidence"].is_string() {
            goal["status"] = json!("satisfied");
        } else if goal["status"] != "accepted_change" {
            goal["status"] = json!("unmet");
        }
        if let Some(issue) = related.iter().rev().find(|item| {
            matches!(
                item["status"].as_str(),
                Some("open" | "needs_user" | "unverified_lead")
            )
        }) {
            goal["counterexample"] = issue["body"]["failing_input"].clone();
            goal["evidence"] = issue["body"]["evidence"].clone();
            goal["delivery"] = issue["body"]["actual"].clone();
        }
        next.push(goal);
    }
    if !next.is_empty() {
        data["goal_coverage"] = Value::Array(
            next.iter()
                .cloned()
                .map(|mut goal| {
                    goal["status"] = match goal["status"].as_str() {
                        Some("satisfied") => json!("met"),
                        Some("pending_tradeoff") => json!("tradeoff_pending"),
                        _ => goal["status"].clone(),
                    };
                    goal
                })
                .collect(),
        );
        data["brainstorm_goals"] = Value::Array(next);
        data["unresolved_items"] = Value::Array(crate::array_items(&data["brainstorm_issues"])
            .filter(|item| matches!(item["status"].as_str(),Some("open"|"needs_user"|"unverified_lead")))
            .map(|item| json!({"id":item["receipt_id"],"kind":item["body"]["kind"],"summary":item["body"]["actual"],
                "action":item["body"]["expected"],"owner":item["direction"],"goal_id":item["goal_id"],
                "severity":item["severity"],"status":item["status"]})).collect());
    }
}

pub(crate) fn accept_open_scope(data: &mut Value, decision_id: &str) {
    let changed = issues::accept_waivable(data, decision_id);
    if changed > 0
        && let Some(goals) = data["brainstorm_goals"].as_array_mut()
    {
        for goal in goals {
            if goal["status"] == "pending_tradeoff" {
                goal["status"] = json!("accepted_change");
                goal["scope_change"] = json!({"decision_id":decision_id});
            }
        }
    }
    refresh_goal_status(data, false);
}

pub(crate) fn lines(data: &Value) -> Option<String> {
    let goals = data["brainstorm_goals"].as_array()?;
    if goals.is_empty() {
        return None;
    }
    Some(
        goals
            .iter()
            .map(|goal| {
                format!(
                    "- [{}] {}",
                    goal["status"].as_str().unwrap_or("unmet"),
                    goal["text"].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Development reviews keep the existing integration and acceptance receipts.
/// A ledger is an extra block, never a way to skip those receipts.
pub fn development_blocks(task: &Task) -> Vec<String> {
    if task.mode != TaskMode::Development {
        return Vec::new();
    }
    if task.data["brainstorm_goals"].is_null() && task.data["brainstorm_issues"].is_null() {
        return Vec::new();
    }
    let mut gaps = issues::blocking_lines(&task.data);
    for goal in crate::array_items(&task.data["brainstorm_goals"]) {
        if matches!(
            goal["status"].as_str(),
            Some("unmet" | "partial" | "pending_tradeoff")
        ) {
            gaps.push(format!(
                "{} {}",
                goal["id"].as_str().unwrap_or("goal"),
                goal["text"].as_str().unwrap_or_default()
            ));
        }
    }
    gaps
}

fn host_issue(
    data: &mut Value,
    meta: &Meta,
    finding_id: &str,
    goal_id: &str,
    (failing_input, expected, actual): (&str, &str, &str),
    kind: &str,
    waivable: bool,
) {
    issues::settle(
        data,
        &json!({
            "finding_id": finding_id,
            "goal_id": goal_id,
            "failing_input": failing_input,
            "expected": expected,
            "actual": actual,
            "evidence": "Host comparison of the original request and the frozen candidate.",
            "severity": "blocker",
            "waivable": waivable,
            "kind": kind
        }),
        meta,
    );
}

fn close_host(data: &mut Value, finding_id: &str, meta: &Meta, evidence: &str) {
    let Some(receipt_id) = data["brainstorm_issues"].as_array().and_then(|rows| {
        rows.iter().find_map(|row| {
            (row["identity"] == finding_id && row["status"] == "open")
                .then(|| row["receipt_id"].as_str().unwrap_or_default().to_owned())
        })
    }) else {
        return;
    };
    if meta.candidate_digest.is_empty() {
        return;
    }
    let _ = issues::resolve(data, &receipt_id, "fixed", evidence, &meta.candidate_digest);
}

fn goal_id(data: &Value, index: usize) -> String {
    data["brainstorm_goals"]
        .get(index)
        .and_then(|goal| goal["id"].as_str())
        .unwrap_or("g1")
        .to_owned()
}

/// Evaluate each citation against the actual document. Missing evidence is a
/// correction request. A proposed scope change uses the explicit user gate.
pub(super) fn assess_citations(data: &mut Value, review: &Value, files: &Value, meta: &Meta) {
    if review["status"] != "verified" {
        return;
    }
    for goal in crate::array_items(&data["brainstorm_goals"])
        .cloned()
        .collect::<Vec<_>>()
    {
        let id = goal["id"].as_str().unwrap_or_default();
        let key = format!("host:citation:{id}");
        let row = crate::array_items(&review["coverage"]).find(|row| row["goal_id"] == id);
        if let Some(row) = row
            && row["status"] != "met"
        {
            close_host(
                data,
                &key,
                meta,
                "The revised proposal identifies the gap explicitly. The separate gap receipt remains unresolved.",
            );
            continue;
        }
        if row.is_some_and(|row| requirements::grounded(&goal, row, files, &review["coverage"])) {
            close_host(
                data,
                &key,
                meta,
                "A separate supporting excerpt was verified in the named file.",
            );
            // Reviewers cannot resolve host receipts directly. For a check
            // that no longer exists, require an explicit fix and verify its
            // goal evidence above before applying the usual digest check.
            for resolution in crate::array_items(&review["resolutions"]) {
                if resolution["outcome"] == "fixed"
                    && crate::array_items(&data["brainstorm_issues"]).any(|item| {
                        item["receipt_id"] == resolution["receipt_id"]
                            && item["goal_id"] == id
                            && item["status"] == "open"
                            && RETIRED_CHECKS
                                .contains(&item["identity"].as_str().unwrap_or_default())
                    })
                {
                    let _ = issues::resolve(
                        data,
                        resolution["receipt_id"].as_str().unwrap_or_default(),
                        "fixed",
                        resolution["evidence"].as_str().unwrap_or_default(),
                        &meta.candidate_digest,
                    );
                }
            }
        } else {
            host_issue(
                data,
                meta,
                &key,
                id,
                (
                    goal["text"].as_str().unwrap_or_default(),
                    "Cite a distinct, relevant example verbatim from the named candidate file, or propose an explicit change in scope.",
                    "The cited evidence does not demonstrate this original requirement.",
                ),
                "unsupported_goal",
                false,
            );
        }
    }
}

fn explicit_reviews(text: &str) -> Vec<(String, usize)> {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b([0-9]+)\s+independent\s+reviews?\b").unwrap());
    static SCOPE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s+(?:for|of|on|covering)\s+(?:the\s+)?(.+)$").unwrap());
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[.;]\s*|\band\s+)(?:for|on)\s+(?:the\s+)?([^,;:]+)[,:]\s*(?:(?:require|use|request|perform|run|need)\s+)?(?:at least\s+)?$").unwrap()
    });
    static CONNECTOR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\s+(?:(?:and|then|plus|but)\s+)?(?:(?:require|use|request|perform|run|need)\s+)?(?:at least\s+)?$").unwrap()
    });
    let mut obligations = Vec::<(String, usize)>::new();
    for line in text.lines() {
        // Keep adjacent counts separate even in the same sentence. Do not
        // split on periods inside file names such as docs/api.md.
        let mut found = PATTERN.captures_iter(line).peekable();
        while let Some(caps) = found.next() {
            let count = caps[1].parse::<usize>().unwrap_or(usize::MAX);
            if count == 0 {
                continue;
            }
            let span = caps.get(0).unwrap();
            let end = found
                .peek()
                .map_or(line.len(), |next| next.get(0).unwrap().start());
            let tail = &line[span.end()..end];
            let clause = tail
                .split([';', ',', '!', '?'])
                .next()
                .unwrap_or_default()
                .split(". ")
                .next()
                .unwrap_or_default()
                .trim_end_matches('.');
            let suffix = SCOPE
                .captures(clause)
                .and_then(|m| m.get(1))
                .map(|m| m.as_str());
            let before = &line[..span.start()];
            let prefix = PREFIX
                .captures(before)
                .and_then(|m| m.get(1))
                .map(|m| m.as_str());
            let label = before
                .rsplit([';', ','])
                .next()
                .and_then(|s| s.rsplit(". ").next())
                .and_then(|s| s.split_once(':'))
                .map(|(subject, _)| subject);
            let raw = suffix.or(prefix).or(label).unwrap_or_default();
            let scope = CONNECTOR
                .replace(raw, " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if let Some((_, prior)) = obligations.iter_mut().find(|(name, _)| *name == scope) {
                *prior = (*prior).max(count);
            } else {
                obligations.push((scope, count));
            }
        }
    }
    obligations
}

fn tradeoff(text: &str) -> bool {
    let items = text
        .lines()
        .filter(|line| {
            let line = line.trim();
            line.starts_with("- ")
                || line.starts_with("* ")
                || line.chars().next().is_some_and(|c| c.is_ascii_digit())
        })
        .count();
    items >= 2
        && (text.to_lowercase().contains("tradeoff")
            || text.to_lowercase().contains("trade-off")
            || text.contains("权衡"))
}

fn cross_module(text: &str) -> bool {
    let lower = text.to_lowercase();
    if text.contains("跨模块")
        || lower.contains("cross-module")
        || lower.contains("cross module")
        || lower.contains("across modules")
    {
        return true;
    }
    let mut roots = std::collections::BTreeSet::new();
    for path in requested_paths(text) {
        if let Some((root, _)) = path.split_once('/') {
            roots.insert(root.to_owned());
        }
    }
    roots.len() >= 2
}

fn migration(text: &str) -> bool {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(migrate|migration|irreversible)\b").unwrap());
    PATTERN.is_match(text)
        || text.contains("迁移")
        || text.contains("不可逆")
        || (text.to_lowercase().contains("archive") && !requested_paths(text).is_empty())
}

fn requested_paths(text: &str) -> Vec<String> {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b[\w./-]+\.(?:md|txt|rs|json|py|toml)\b").unwrap());
    let mut paths = Vec::new();
    for found in PATTERN.find_iter(text) {
        let path = found.as_str().to_owned();
        if !paths.iter().any(|seen| seen == &path) {
            paths.push(path);
        }
    }
    paths
}

fn document_paths(documents: &Value) -> Vec<String> {
    crate::array_items(documents)
        .filter_map(|doc| doc["path"].as_str().map(str::to_owned))
        .collect()
}

// Bind a declared scope cut to a subject in the same clause. An unrelated
// exclusion elsewhere in the document is not a change to a requested goal.
fn narrowed_goal(data: &Value, documents: &Value) -> Option<String> {
    static CUT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:out of scope|will not implement|not in this version|dropped the|no longer provide)\b|放弃|不再提供|不在范围内").unwrap()
    });
    static SUBJECT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\p{Han}{2,}|\b[\p{L}\p{N}_-]{4,}\b").unwrap());
    for doc in crate::array_items(documents) {
        let text = doc["text"].as_str().unwrap_or_default();
        for clause in text.split(['.', ';', ',', '\n', '。', '；', '，']) {
            if !CUT.is_match(clause) {
                continue;
            }
            let subject = CUT.replace_all(clause, " ").to_lowercase();
            for goal in crate::array_items(&data["brainstorm_goals"]) {
                let source = goal["text"].as_str().unwrap_or_default().to_lowercase();
                if !CUT.is_match(&source)
                    && SUBJECT.find_iter(&subject).any(|term| {
                        let word = term.as_str();
                        if word.starts_with(|ch: char| !ch.is_ascii()) {
                            return source.contains(word);
                        }
                        SUBJECT.find_iter(&source).any(|source_word| {
                            let goal_word = source_word.as_str();
                            word == goal_word || word.strip_suffix('y') == Some(goal_word)
                        })
                    })
                {
                    return goal["id"].as_str().map(str::to_owned);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod workflow_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brainstorming::spec_from_text;
    use crate::store::TaskMode;

    pub(super) fn task(text: &str, mode: TaskMode) -> Task {
        let task = Task {
            id: "t".into(),
            spec: spec_from_text(text).unwrap(),
            source: "local".into(),
            mode,
            parent_id: None,
            branch: String::new(),
            issue: None,
            issue_digest: None,
            fingerprint: None,
            revision: 1,
            generation: 1,
            phase: "brainstorm_plan".into(),
            ready_at: 0,
            data: json!({}),
            created_at: 0,
        };
        let _ = task.spec;
        task
    }

    #[test]
    fn scoped_review_minima_and_archive_only_floor() {
        for mode in [TaskMode::Brainstorming, TaskMode::Development] {
            let request = "1 independent review for the introduction. Require 5 independent reviews for the migration.";
            let risk = classify(&task(request, mode));
            assert_eq!(risk.required_sessions, 6);
            assert_eq!(risk.assignment(0)["scope"], "introduction");
            assert_eq!(
                risk.assignment(5),
                json!({"scope":"migration","ordinal":5,"minimum":5})
            );
            let prefix = classify(&task(
                "For the API, require 3 independent reviews. For the CLI, require 4 independent reviews.",
                mode,
            ));
            assert_eq!(prefix.required_sessions, 7);
            assert_eq!(prefix.assignment(3)["scope"], "CLI");
            let huge = classify(&task(
                "999999999999999999999999999 independent reviews for API. 1 independent review for CLI.",
                mode,
            ));
            assert_eq!(huge.required_sessions, usize::MAX);
            assert_eq!(huge.assignment(0)["scope"], "API");
            assert_eq!(
                classify(&task(
                    "Require 5 independent reviews for the migration.",
                    mode
                ))
                .required_sessions,
                5
            );
            assert_eq!(
                classify(&task(
                    "Use 5 independent reviews. Require 2 independent reviews.",
                    mode
                ))
                .required_sessions,
                5
            );
            assert_eq!(
                classify(&task(
                    "Require 2 independent reviews for API and 4 independent reviews for CLI.",
                    mode
                ))
                .required_sessions,
                6
            );
            assert_eq!(
                classify(&task(
                    "Require 3 independent reviews for API. Require 5 independent reviews for API.",
                    mode
                ))
                .required_sessions,
                5
            );
        }
        let mut archive = task("Move the document.", TaskMode::Brainstorming);
        archive.data["deliverable_intent"] = json!({"kind":"staged_apply","paths":["one.md"],"archive":[{"from":"old.md","to":"archive/old.md"}]});
        let risk = classify(&archive);
        assert_eq!(risk.required_sessions, 3);
        assert_eq!(risk.reasons, vec!["archive"]);
    }

    #[test]
    fn operation_risk_is_a_floor() {
        let mut staged = task("Five design files", TaskMode::Brainstorming);
        staged.data["deliverable_intent"] = json!({"kind":"staged_apply","paths":["a.md","b.md","c.md","d.md","e.md"],"archive":[{"from":"docs","to":"archive"}]});
        let explicit = task(
            "At least 1 independent review for irreversible trading migration",
            TaskMode::Brainstorming,
        );
        assert!(
            classify(&staged).required_sessions >= 3 && classify(&explicit).required_sessions >= 3,
            "staged={:?}, explicit={:?}",
            classify(&staged),
            classify(&explicit)
        );
    }

    #[test]
    fn a_local_edit_stays_one_review_and_a_risk_request_does_not() {
        let simple = task("Fix the typo in the title.", TaskMode::Brainstorming);
        assert!(!classify(&simple).complex);
        assert_eq!(classify(&simple).required_sessions, 1);
        let explicit = task(
            "Use 1 independent review and stop.",
            TaskMode::Brainstorming,
        );
        assert!(!classify(&explicit).complex);
        let complex = task(
            "Compare fixed policy and discretionary trading on the same account.\n\
             - Keep the ability to discover opportunities.\n\
             - Archive docs/design/README.md and src/guide.md after confirmation.\n\
             Weigh the tradeoff before dropping exploration.",
            TaskMode::Brainstorming,
        );
        let risk = classify(&complex);
        assert!(risk.complex, "{:?}", risk.reasons);
        assert!(risk.reasons.contains(&"tradeoff"));
        assert!(risk.reasons.contains(&"migration"));
        assert!(risk.reasons.contains(&"cross_module"));
        assert_eq!(risk.required_sessions, 3);
    }

    #[test]
    fn host_checks_requested_files_and_unapproved_scope_cuts() {
        let mut data = json!({});
        let request = "When one holding has no official close, still size the other.\n\
             Keep discovery.\n\
             Deliver docs/design/safety.md and docs/design/ledger.md.\n\
             Cut the docs by about one third on the same basis.";
        ensure_goals(&mut data, request);
        assert_eq!(data["brainstorm_goals"].as_array().unwrap().len(), 4);
        let meta = Meta::formal(2, "c2", "digest-new", Some("host"), "goal");
        let docs =
            json!([{"path":"proposal.md","text":"Discovery is out of scope. Reduced by 80%."}]);
        assess(&mut data, &docs, &meta);
        let kinds: Vec<_> = crate::array_items(&data["brainstorm_issues"])
            .filter(|row| row["status"] == "open")
            .map(|row| row["body"]["kind"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(kinds, ["omitted_file", "omitted_file", "scope_unapproved"]);
        assert_eq!(data["brainstorm_goals"][0]["status"], "unmet");
        assert_eq!(data["brainstorm_goals"][1]["status"], "pending_tradeoff");
        assert_eq!(data["brainstorm_goals"][2]["status"], "pending_tradeoff");
        assert_eq!(data["brainstorm_goals"][3]["status"], "unmet");
        assert_eq!(data["brainstorm_goal_source"], request);
        let fixed = json!([
            {"path":"docs/design/safety.md","text":"kept"},
            {"path":"docs/design/ledger.md","text":"Source: exchange close as of 2024-01-01. If missing, carry the last valid price. Example: 10 shares."},
            {"path":"proposal.md","text":"Same basis: 90 files before, 60 files after. Discovery stays."}
        ]);
        let later = Meta::formal(3, "c3", "digest-fixed", Some("host"), "goal");
        assess(&mut data, &fixed, &later);
        let open: Vec<_> = crate::array_items(&data["brainstorm_issues"])
            .filter(|row| row["status"] == "open")
            .map(|row| row["identity"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert!(open.is_empty(), "{open:?}");
    }

    #[test]
    fn accepting_a_scope_cut_does_not_mark_the_goal_satisfied() {
        let mut data = json!({});
        ensure_goals(
            &mut data,
            "- Discover opportunities.\n- Publish the note.\nRecord the tradeoff.",
        );
        let meta = Meta::formal(1, "c", "d1", None, "goal");
        assess(
            &mut data,
            &json!([{"path":"proposal.md","text":"Discovery is out of scope."}]),
            &meta,
        );
        assert_eq!(data["brainstorm_goals"][0]["status"], "pending_tradeoff");
        accept_open_scope(&mut data, "decision-9");
        assert_eq!(data["brainstorm_goals"][0]["status"], "accepted_change");
        assert_ne!(data["brainstorm_goals"][0]["status"], "satisfied");
        assert_eq!(
            data["brainstorm_goals"][0]["text"],
            "Discover opportunities."
        );
    }

    #[test]
    fn evidence_must_bind_the_example_to_the_child_and_file() {
        let goals =
            extract("Collect samples, filter noise, explore new methods and allocate capacity.");
        assert_eq!(goals.len(), 4);
        let goal = &goals[2];
        let text = "When no detector fits, explore a new method using residual clusters.";
        let docs = json!([{"path":"design.md","text":text}]);
        let mut row = json!({"goal_id":goal["id"],"status":"met","counterexample":"no detector fits","evidence":text,"delivery":"design.md"});
        assert!(requirements::grounded(goal, &row, &docs, &json!([row])));
        assert!(!requirements::grounded(&goals[3], &row, &docs, &json!([])));
        row["delivery"] = json!("elsewhere.md");
        assert!(!requirements::grounded(goal, &row, &docs, &json!([])));
        row["delivery"] = json!("design.md");
        row["evidence"] = json!("Explore new methods using the fixed menu.");
        let menu = json!([{"path":"design.md","text":row["evidence"]}]);
        assert!(!requirements::grounded(goal, &row, &menu, &json!([])));
        let mut data = json!({"brainstorm_goals":goals});
        let meta = Meta::formal(1, "c", "v", None, "goal");
        row["status"] = json!("tradeoff_pending");
        apply_review(&mut data, &json!({"coverage":[row]}), &meta);
        refresh_goal_status(&mut data, true);
        assert!(issues::only_waivable(&data));
        assert_eq!(data["goal_coverage"][2]["status"], "tradeoff_pending");
        accept_open_scope(&mut data, "operator");
        assert_eq!(data["goal_coverage"][2]["status"], "accepted_change");
    }

    #[test]
    fn unrelated_excerpt_cannot_cover_separate_goals() {
        let mut data = json!({});
        ensure_goals(&mut data, "Discover opportunities.\nManage the portfolio.");
        let files = json!([{"path":"draft.md","text":"A static menu is available."}]);
        let rows=["g1","g2"].map(|id|json!({"goal_id":id,"delivery":"draft.md","evidence":"A static menu is available.","status":"met","counterexample":"All checked."}));
        let review = json!({"status":"verified","coverage":rows});
        let meta = Meta::formal(1, "candidate", "digest", None, "goal");
        apply_review(&mut data, &review, &meta);
        assess_citations(&mut data, &review, &files, &meta);
        refresh_goal_status(&mut data, true);
        assert!(issues::blocks_ready(&data));
        assert!(crate::array_items(&data["goal_coverage"]).all(|g| g["status"] == "unmet"));
    }

    #[test]
    fn keeps_legacy_approval() {
        let request = "Reduce the document count by one third.";
        let mut prior = json!({"brainstorm_goal_source":request,"brainstorm_goals":[{"id":"g1","status":"satisfied","text":request}],
             "brainstorm_decision":{"action":"approve"}});
        let snapshot = prior.clone();
        ensure_goals(&mut prior, "Changed request.");
        assert_eq!(prior, snapshot);
    }

    #[test]
    fn development_without_a_ledger_is_unchanged_and_an_open_blocker_is_not() {
        let mut task = task("Update the parser.", TaskMode::Development);
        assert!(development_blocks(&task).is_empty());
        task.data["brainstorm_issues"] = json!([{
            "receipt_id":"iss_1","formal":true,"status":"open","severity":"blocker","waivable":false,
            "body":{"kind":"regression","actual":"integration receipt missing"}
        }]);
        assert!(!development_blocks(&task).is_empty());
    }
}
