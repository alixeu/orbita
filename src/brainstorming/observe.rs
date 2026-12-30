//! One operator fact set for Telegram, Markdown, and progress.
//! Callers render this value. They do not invent work-tree nodes or collapse
//! delivery, approval, discussion, file apply, push, and merge into one flag.

mod development;

use anyhow::{Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};

use crate::store::{Db, Task, TaskMode};
use crate::{nonempty_text, now};

const GOAL_STATUSES: [&str; 5] = [
    "met",
    "partial",
    "unmet",
    "tradeoff_pending",
    "accepted_change",
];

/// Archive approval is not permission to write project paths.
pub(crate) fn files_applied(task: &Task) -> bool {
    if task.mode.is_development() {
        return crate::settings::commit_sha(&task.data["candidate"]).is_some()
            && task.data["candidate"] != task.data["base"]
            && (task.data["candidate"] == task.data["worktree_retention"]["head_sha"]
                || merged_delivery(task));
    }
    let applied = &task.data["files_applied"];
    let preview = &task.data["apply_preview"];
    crate::settings::commit_sha(&applied["commit"]).is_some()
        && preview["digest"].is_string()
        && applied["digest"] == preview["digest"]
        && applied["candidate_digest"].is_string()
        && applied["candidate_digest"] == task.data["brainstorm_digest"]
        && applied["version"] == task.data["work_version"]
        && applied["candidate_id"].is_string()
        && applied["candidate_id"] == task.data["work_state"]["candidate_id"]
}

pub(crate) fn merged_delivery(task: &Task) -> bool {
    let observed = &task.data["observed_merge"];
    let removed = &task.data["worktree_retention"]["removal_proof"];
    let expected = if task.mode.is_development() {
        &task.data["candidate"]
    } else {
        &task.data["files_applied"]["commit"]
    };
    crate::settings::commit_sha(expected).is_some()
        && ((crate::settings::commit_sha(&task.data["merge_commit"]).is_some()
            && observed["merge"] == task.data["merge_commit"]
            && observed["head"] == *expected
            && observed["pr"] == task.data["pr"])
            || (removed["cause"] == "merged" && removed["proof"]["head"] == *expected))
}

impl Task {
    pub fn historical_workspace(&self) -> bool {
        self.data["workspace_lifecycle"] != 2 || self.workflow_definition().is_err()
    }

    pub fn require_current_workspace(&self) -> Result<()> {
        self.workflow_definition()?;
        ensure!(
            self.data["workspace_lifecycle"] == 2,
            "Historical task is read-only."
        );
        ensure!(
            !crate::workspace::current_root_rejection(self),
            "Root delivery has been terminated."
        );
        Ok(())
    }
}

pub fn observe(db: &Db<'_>, task: &Task) -> Result<Value> {
    let version = task.data["work_version"].as_i64().unwrap_or(task.revision);
    let plan_version = crate::orchestration::dag::plan_version(task);
    let goals = goals(task);
    let scope_changes = scope_changes(task);
    let mut activity = activity(db, task, plan_version)?;
    let development_tree = if task.mode.is_development() {
        let rows = db.development_tree(task)?;
        let mut depths = std::collections::BTreeMap::new();
        for row in &rows {
            *depths
                .entry(row["node"]["depth"].to_string())
                .or_insert(0usize) += 1;
        }
        activity["implementation_nodes"] = json!(rows.len());
        activity["tree_nodes"] = json!(rows.len());
        activity["by_depth"] = json!(depths);
        Value::Array(rows)
    } else {
        Value::Null
    };
    let development_review = development::snapshot(db, task)?;
    if development_review.is_object() {
        activity["review_attempts"] = development_review["attempt_count"].clone();
        activity["review_sessions"] = development_review["session_count"].clone();
        activity["review_calls"] = development_review["call_count"].clone();
        activity["formal_reviews"] = development_review["judgment_count"].clone();
        activity["role_reviews_without_node"] = development_review["judgment_count"].clone();
    }
    let unresolved = unresolved(db, task, plan_version)?;
    let commands = commands(db, task)?;
    let editor = editor(db, task)?;
    let worktree = worktree(db, task)?;
    let recovery = recovery(task, &worktree);
    let candidate = candidate(db, task, version)?;
    let states = states(db, task, &candidate, &editor)?;
    let preview = if worktree["historical"] == true {
        Value::Null
    } else if task.data["apply_preview"].is_object() {
        super::preview_apply(db, task)?["preview"].take()
    } else {
        Value::Null
    };
    let next = if worktree["historical"] == true {
        "历史任务只读。".to_owned()
    } else {
        next_action(task, &states, &preview, &recovery, &unresolved, &goals)
    };
    let mut observation = json!({
        "goals": goals,
        "scope_changes": scope_changes,
        "worktree": worktree,
        "recovery": recovery,
        "candidate": candidate,
        "states": states,
        "apply_preview": preview,
        "apply_authorization": task.data.get("apply_authorization").cloned().unwrap_or(Value::Null),
        "root_rejection": task.data.get("root_rejection").cloned().unwrap_or(Value::Null),
        "activity": activity,
        "development_tree": development_tree,
        "development_review": development_review,
        "unresolved": unresolved,
        "commands": commands,
        "editor": editor,
        "next_action": next,
        "phase": task.phase,
        "step": task.data["work_state"]["step"],
        "error": task.data["action_error"],
        "intent": task.data["deliverable_intent"],
        "files_applied": task.data["files_applied"],
    });
    observation["homepage"] = Value::String(homepage(task, &observation));
    Ok(observation)
}

pub fn reject_root(db: &Db<'_>, task: &Task, reason: &str, actor: Value) -> Result<Task> {
    require_operator(task, &actor)?;
    ensure!(
        !task.historical_workspace(),
        "Historical task is read-only."
    );
    ensure!(
        task.parent_id.is_none() && !task.data["workspace_root_id"].is_string(),
        "Only the root task {} can be rejected.",
        task.data["workspace_root_id"]
            .as_str()
            .or(task.parent_id.as_deref())
            .unwrap_or(&task.id)
    );
    let current_task = db.get(&task.id)?;
    ensure!(
        current_task.generation == task.generation
            && current_task.revision == task.revision
            && current_task.data["worktree_retention"]["head_sha"]
                == task.data["worktree_retention"]["head_sha"],
        "The delivery has changed. Review the current task before rejecting it."
    );
    let reason = reason.trim();
    ensure!(!reason.is_empty(), "Root rejection requires a reason.");
    ensure!(
        reason.chars().count() <= 2000,
        "Root rejection reason is too long."
    );
    let version = task.data["work_version"].as_i64().unwrap_or(task.revision);
    let digest = nonempty_text(&task.data["brainstorm_digest"]).unwrap_or("");
    let candidate = nonempty_text(&task.data["work_state"]["candidate_id"]).unwrap_or("");
    let current = &task.data["root_rejection"];
    if crate::workspace::current_root_rejection(task)
        && current["version"] == version
        && current["candidate_id"] == candidate
        && current["digest"] == digest
        && current["reason"] == reason
        && current["terminates_delivery"] == true
    {
        return Ok(task.clone());
    }
    let mut history = task.data["root_rejection_history"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if current.is_object() {
        history.push(current.clone());
    }
    let approval = task.data["brainstorm_decision"].clone();
    let phase = task.phase.clone();
    let record = json!({
        "action": "reject_root",
        "root_task_id": task.id,
        "revision": task.revision,
        "head": nonempty_text(&task.data["worktree_retention"]["head_sha"])
            .or_else(|| nonempty_text(&task.data["candidate"]))
            .or_else(|| nonempty_text(&task.data["checkpoint"])),
        "actor": actor,
        "reason": reason,
        "version": version,
        "candidate_id": candidate,
        "digest": digest,
        "at": now(),
        "terminates_delivery": true,
        "removes_worktree": false,
        "distinct_from": ["revise", "cancel_direction", "archive_reject"]
    });
    let updated = db.patch_task(
        task,
        &phase,
        "root_task_rejected",
        json!({"root_rejection": record, "root_rejection_history": history}),
        record,
    )?;
    ensure!(
        updated.phase == phase,
        "Root rejection must not reuse revise, cancel, or archive-reject phases."
    );
    ensure!(
        updated.data["brainstorm_decision"] == approval,
        "Root rejection must not erase an existing approval."
    );
    Ok(updated)
}

pub(crate) fn facts_text(observation: &Value) -> String {
    let mut lines = vec![observation["homepage"].as_str().unwrap_or("").to_owned()];
    if let Some(goals) = observation["goals"].as_array() {
        lines.push("Goals".into());
        if goals.is_empty() {
            lines.push("- (no stored user goal)".into());
        }
        let mut source_group = None;
        for goal in goals {
            if let Some(group) = nonempty_text(&goal["source_group"])
                && source_group != Some(group)
                && let Some(source) = nonempty_text(&goal["source_line"])
            {
                source_group = Some(group);
                lines.push(format!("Source {group} · {source}"));
            }
            // Source offsets refer to the immutable original request, not the
            // normalized excerpt. Display its stored text without slicing it.
            let text = goal["text"].as_str().unwrap_or("");
            let id = goal["id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| goal["id"].as_u64().map(|v| v.to_string()))
                .unwrap_or_default();
            let span = goal["source_start"]
                .as_u64()
                .zip(goal["source_end"].as_u64())
                .filter(|(start, end)| start <= end)
                .map(|(start, end)| format!(" [bytes {start}..{end}]"))
                .unwrap_or_default();
            lines.push(format!(
                "- {id}{span} {} · {text}",
                goal_label(goal["status"].as_str().unwrap_or("unconfirmed"))
            ));
            for field in ["evidence", "counterexample", "delivery"] {
                if let Some(value) = nonempty_text(&goal[field]) {
                    lines.push(format!("  {field} · {value}"));
                }
            }
        }
    }
    for change in crate::array_items(&observation["scope_changes"]) {
        lines.push(format!(
            "Scope {} · {}",
            change["status"].as_str().unwrap_or("proposed"),
            clip(change["text"].as_str().unwrap_or(""), 160)
        ));
    }
    let tree = &observation["worktree"];
    lines.push(format!(
        "Worktree {} · {}",
        tree["status"].as_str().unwrap_or("unknown"),
        tree["path"].as_str().unwrap_or("(path not recorded)")
    ));
    if let Some(branch) = nonempty_text(&tree["branch"]) {
        lines.push(format!(
            "Branch {branch} · target {} · base {} · HEAD {}",
            tree["target_branch"].as_str().unwrap_or("?"),
            tree["base_sha"].as_str().unwrap_or("?"),
            tree["head_sha"].as_str().unwrap_or("?")
        ));
    }
    if let Some(reason) = nonempty_text(&tree["retention_reason"]) {
        lines.push(format!("Retention {reason}"));
    }
    lines.push(format!(
        "Cleanup {}",
        tree["cleanup_status"].as_str().unwrap_or("not eligible")
    ));
    if let Some(gap) = nonempty_text(&observation["recovery"]["gap"]) {
        lines.push(format!("Recovery gap {gap}"));
    }
    let activity = &observation["activity"];
    if let Some(rows) = observation["development_tree"].as_array() {
        lines.push(format!("Development tree · {} tasks", rows.len()));
        for row in rows {
            let node = &row["node"];
            let depth = node["depth"].as_u64().unwrap_or_default() as usize;
            lines.push(format!(
                "{}D{depth} · {} · {} · {} · revision {} · children {}/{}",
                "  ".repeat(depth),
                node["title"].as_str().unwrap_or_default(),
                node["node_id"].as_str().unwrap_or_default(),
                node["phase"].as_str().unwrap_or_default(),
                node["task_revision"],
                row["completed_children"],
                row["active_children"]
            ));
        }
    }
    lines.push(format!(
        "Activity · web {} · formal reviews {} · retries {} · role reviews without a node {}",
        activity["web_calls"].as_u64().unwrap_or(0),
        activity["formal_reviews"].as_u64().unwrap_or(0),
        activity["review_retries"].as_u64().unwrap_or(0),
        activity["role_reviews_without_node"].as_u64().unwrap_or(0)
    ));
    if observation["development_tree"].is_null() {
        lines.push(format!(
            "Research tree · {} nodes",
            activity["research_nodes"]
        ));
    }
    if let Some(depths) = activity["by_depth"].as_object()
        && !depths.is_empty()
    {
        let mut pairs: Vec<_> = depths
            .iter()
            .map(|(depth, count)| format!("D{depth} {count}"))
            .collect();
        pairs.sort();
        lines.push(format!("Recorded depths {}", pairs.join(" ")));
    }
    if observation["development_review"].is_null()
        && activity["review_attempts"].as_u64().unwrap_or_default() > 0
    {
        lines.push(format!(
            "Review starts {} · distinct sessions {}",
            activity["review_attempts"], activity["review_sessions"]
        ));
    }
    development::append(&mut lines, &observation["development_review"]);
    for event in crate::array_items(&activity["review_events"]) {
        lines.push(format!(
            "#{} {} · {} · {} · {} · {} · effective {}",
            event["event_id"],
            event["kind"].as_str().unwrap_or_default(),
            event["direction"].as_str().unwrap_or("whole"),
            event["action"].as_str().unwrap_or_default(),
            event["receipt_id"].as_str().unwrap_or_default(),
            event["status"].as_str().unwrap_or("unknown"),
            event["effective"]
        ));
    }
    for failure in crate::array_items(&activity["failures"]) {
        lines.push(format!(
            "#{} {} / {} · {} · {}",
            failure["event_id"],
            failure["outer_phase"].as_str().unwrap_or("?"),
            failure["inner_phase"].as_str().unwrap_or("?"),
            failure["role"].as_str().unwrap_or("?"),
            clip(failure["error"].as_str().unwrap_or("?"), 300)
        ));
    }
    if let Some(error) = nonempty_text(&observation["error"]["message"]) {
        lines.push(format!(
            "{} · {}",
            observation["phase"].as_str().unwrap_or_default(),
            clip(error, 300)
        ));
    }
    if let Some(commit) = nonempty_text(&observation["files_applied"]["commit"]) {
        lines.push(format!(
            "Local commit {commit} · preview {}",
            observation["files_applied"]["digest"]
        ));
    }
    if let Some(url) = nonempty_text(&observation["editor"]["discussion_url"]) {
        lines.push(format!("Discussion {url}"));
    }
    for job in crate::array_items(&observation["editor"]["diagnostics"]["attempts"]) {
        for attempt in crate::array_items(&job["attempts"]) {
            lines.push(format!(
                "Editor {} · v{} · {} · validation {} · remote {} · cause {}",
                job["job_id"].as_str().unwrap_or("?"),
                job["source_version"],
                attempt["termination"].as_str().unwrap_or("unknown"),
                attempt["validation"].as_str().unwrap_or("unknown"),
                attempt["remote_action"].as_str().unwrap_or("unknown"),
                attempt["cause"].as_str().unwrap_or("unknown")
            ));
        }
    }
    lines.push("Unresolved".into());
    let items = observation["unresolved"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if items.is_empty() {
        lines.push("- (none)".into());
    }
    for item in &items {
        lines.push(format!(
            "- {} · {} · {} · {} · {} · {} · {}",
            item["id"].as_str().unwrap_or("?"),
            item["goal_id"],
            item["severity"].as_str().unwrap_or("unknown"),
            item["owner"].as_str().unwrap_or("unassigned"),
            item["action"].as_str().unwrap_or("needs a decision"),
            item["kind"].as_str().unwrap_or("item"),
            clip(item["summary"].as_str().unwrap_or(""), 160)
        ));
    }
    if observation["commands"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty())
    {
        lines.push("Commands (exit and business result are separate)".into());
        for command in crate::array_items(&observation["commands"]) {
            lines.push(format!(
                "- exit_ok {} · exit_code {} · business {}",
                command["exit_ok"],
                command["exit_code"],
                clip(command["business_result"].as_str().unwrap_or(""), 160)
            ));
        }
    }
    lines.push(format!(
        "Next {}",
        observation["next_action"].as_str().unwrap_or("")
    ));
    lines.join("\n")
}

fn require_operator(task: &Task, actor: &Value) -> Result<()> {
    if actor["channel"] == "telegram" {
        ensure!(
            crate::positive_id(&actor["user_id"]).is_some()
                && actor["chat_id"].is_i64()
                && actor["update_id"].is_i64(),
            "Missing Telegram operator receipt."
        );
        return Ok(());
    }
    ensure!(
        actor["channel"] == "local" && actor["user_id"] == super::local_actor()?["user_id"],
        "This action requires the local operator."
    );
    if task.data["brainstorm_owner"].is_number() {
        ensure!(
            actor["user_id"] == task.data["brainstorm_owner"],
            "Only the local owner can record this decision."
        );
    }
    Ok(())
}

fn goals(task: &Task) -> Vec<Value> {
    if let Some(rows) = task.data["goal_coverage"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .or_else(|| {
            task.data["brainstorm_goals"]
                .as_array()
                .filter(|rows| !rows.is_empty())
        })
    {
        return rows
            .iter()
            .map(|row| {
                let status = match row["status"].as_str() {
                    Some("satisfied") => "met",
                    Some("pending_tradeoff") => "tradeoff_pending",
                    Some(value) if GOAL_STATUSES.contains(&value) => value,
                    _ => "unconfirmed",
                };
                json!({
                    "id": row["id"],
                    "source_line": row["source_line"],
                    "source_group": row["source_group"],
                    "source_start": row["source_start"],
                    "source_end": row["source_end"],
                    "summary": row["summary"],
                    "text": row["text"].as_str().unwrap_or(""),
                    "status": status,
                    "counterexample": row["counterexample"],
                    "delivery": row["delivery"],
                    "scope_change": row["scope_change"],
                    "evidence": row.get("evidence").cloned().unwrap_or(Value::Null),
                    "owner": row.get("owner").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
    }
    super::display::request_lines(task)
        .into_iter()
        .map(|line| {
            json!({
                "source": line["source"],
                "text": line["text"],
                "status": "unconfirmed"
            })
        })
        .collect()
}

fn scope_changes(task: &Task) -> Vec<Value> {
    if let Some(rows) = task.data["scope_changes"].as_array() {
        return rows
            .iter()
            .map(|row| {
                let status = match row["status"].as_str() {
                    Some("accepted") => "accepted",
                    _ => "proposed",
                };
                json!({"text": row["text"].as_str().unwrap_or(""), "status": status})
            })
            .collect();
    }
    let changes = crate::array_items(&task.data["goal_coverage"]).filter_map(|goal| {
        let status = match goal["status"].as_str()? {
            "tradeoff_pending" => "proposed",
            "accepted_change" => "accepted",
            _ => return None,
        };
        Some(json!({"text":goal["text"],"status":status,"decision":goal["scope_change"]}))
    });
    crate::array_items(&task.data["brainstorm_decisions"])
        .filter(|entry| matches!(entry["action"].as_str(), Some("revise" | "choose")))
        .filter_map(|entry| {
            let text =
                nonempty_text(&entry["reason"]).or_else(|| nonempty_text(&entry["choice"]))?;
            Some(json!({
                "text": text,
                "status": if entry["accepted"] == true { "accepted" } else { "proposed" }
            }))
        })
        .chain(changes)
        .collect()
}

fn activity(db: &Db<'_>, task: &Task, plan_version: i64) -> Result<Value> {
    let depths: Vec<(i64, i64)> = db.rows(
        "SELECT depth, COUNT(*) FROM work_nodes
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
         GROUP BY depth",
        params![task.id, task.revision, plan_version],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut by_depth = serde_json::Map::new();
    let mut tree_nodes = 0u64;
    for (depth, count) in depths {
        let count = u64::try_from(count).unwrap_or(0);
        tree_nodes += count;
        by_depth.insert(depth.to_string(), json!(count));
    }
    let review_events: Vec<Value> = db.column(
        "SELECT json_object('event_id',id,'kind',kind,'session_id',json_extract(data,'$.session_id'),
            'candidate_id',json_extract(data,'$.candidate_id'),'direction',json_extract(data,'$.review_direction'),
            'receipt_id',json_extract(data,'$.receipt_id'),'call_id',json_extract(data,'$.call_id'),
            'status',json_extract(data,'$.business_status'),'action',json_extract(data,'$.tool'),
            'effective',json_extract(data,'$.effective'),'preceding_receipt_id',json_extract(data,'$.preceding_receipt_id'))
         FROM events WHERE task_id=?1 AND kind IN ('review_receipt','review_decision') ORDER BY id",
        [task.id.as_str()],
    )?;
    let failures:Vec<Value> = db.column(
        "SELECT json_object('event_id',e.id,'kind',e.kind,'role',COALESCE(json_extract(e.data,'$.role_id'),
            (SELECT json_extract(p.data,'$.role_id') FROM events p WHERE p.run_id=e.run_id AND p.task_id=e.task_id
             AND p.id<e.id AND p.kind='pi_session' ORDER BY p.id DESC LIMIT 1)),
            'inner_phase',COALESCE(json_extract(e.data,'$.inner_phase'),(SELECT json_extract(p.data,'$.phase') FROM events p WHERE p.run_id=e.run_id
                AND p.task_id=e.task_id AND p.id<e.id AND p.kind='pi_session' ORDER BY p.id DESC LIMIT 1),
                json_extract(e.data,'$.phase')), 'outer_phase',json_extract(e.data,'$.phase'),
            'error',coalesce(json_extract(e.data,'$.message'),json_extract(e.data,'$.error')))
         FROM events e WHERE task_id=?1 AND kind IN ('action_failed','action_exhausted','run_failed','agent_error','pi_error') ORDER BY id",
        [task.id.as_str()],
    )?;
    let (formal_reviews, role_reviews_without_node): (i64, i64) = db.query_row(
        "SELECT count(*), count(*) FILTER (WHERE node_id IS NULL)
         FROM work_records WHERE task_id=?1 AND kind='review'
           AND json_extract(body_json,'$.status') IN ('verified','revise')",
        [&task.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (web_calls, review_attempts, review_sessions, review_retries): (i64, i64, i64, i64) = db.query_row(
        "SELECT count(DISTINCT coalesce(json_extract(data,'$.request_id'), printf('#%s',id)))
                 FILTER (WHERE kind IN ('web_research_requested','web_research_result')),
                count(*) FILTER (WHERE verification),
                count(DISTINCT nullif(json_extract(data,'$.session_id'),''))
                 FILTER (WHERE verification),
                count(*) FILTER (WHERE kind='review.retry' OR json_extract(data,'$.event_kind')='review.retry')
         FROM (SELECT id, kind, data,
                   kind='pi_session' AND json_extract(data,'$.phase')='brainstorm_verify' AS verification
               FROM events WHERE task_id=?1)",
        [&task.id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    Ok(json!({
        "tree_nodes": tree_nodes,
        "research_nodes": tree_nodes,
        "implementation_nodes": 0,
        "by_depth": by_depth,
        "web_calls": web_calls,
        "formal_reviews": formal_reviews,
        "review_sessions": review_sessions,
        "review_attempts": review_attempts,
        "review_retries": review_retries,
        "role_reviews_without_node": role_reviews_without_node,
        "review_events": review_events,
        "failures": failures,
    }))
}

fn unresolved(db: &Db<'_>, task: &Task, plan_version: i64) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let rows: Vec<(i64, String, String, String, String, String)> = db.rows(
        "SELECT id, kind, resolution_state, delivery_state, body, recipient_id
         FROM work_messages
         WHERE root_task_id=?1 AND task_revision=?2 AND plan_version=?3
           AND delivery_state<>'superseded'
           AND (resolution_state='pending'
             OR (kind IN ('finding','challenge','update_request')
                 AND delivery_state IN ('saved','queued','deferred')
                 AND resolution_state='none'))
         ORDER BY id",
        params![task.id, task.revision, plan_version],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    for (id, kind, resolution, delivery, body, recipient) in rows {
        let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let summary = nonempty_text(&parsed["summary"])
            .or_else(|| nonempty_text(&parsed["text"]))
            .or_else(|| nonempty_text(&parsed["question"]))
            .unwrap_or(&body);
        let action = if resolution == "pending" {
            "需要裁决"
        } else {
            "需要送达"
        };
        items.push(json!({
            "id": format!("message:{id}"),
            "kind": kind,
            "owner": recipient,
            "resolution_state": resolution,
            "delivery_state": delivery,
            "summary": clip(summary, 180),
            "action": action,
        }));
    }
    for row in crate::array_items(&task.data["unresolved_items"]) {
        let id = nonempty_text(&row["id"]).unwrap_or("");
        if id.is_empty() || items.iter().any(|item| item["id"] == id) {
            continue;
        }
        let state = row["state"].as_str().unwrap_or("pending");
        if matches!(state, "adjudicated" | "dismissed" | "addressed") {
            continue;
        }
        items.push(json!({
            "id": id,
            "kind": row["kind"].as_str().unwrap_or("item"),
            "goal_id": row["goal_id"],
            "status": row["status"],
            "severity": row["severity"],
            "direction": row["direction"],
            "head": row["head"],
            "session": row["session"],
            "summary": clip(row["summary"].as_str().unwrap_or(""), 180),
            "action": nonempty_text(&row["action"]).unwrap_or("需要处理"),
            "owner": row.get("owner").cloned().unwrap_or(Value::Null),
        }));
    }
    Ok(items)
}

fn commands(db: &Db<'_>, task: &Task) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let bodies: Vec<String> = db.column(
        "SELECT body_json FROM work_records
         WHERE task_id=?1 AND kind='review'
         ORDER BY created_at DESC, rowid DESC",
        [task.id.as_str()],
    )?;
    for body in &bodies {
        let review: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        for command in crate::array_items(&review["host_commands"]) {
            out.push(json!({
                "source": "host_command",
                "tool_call_id":command["tool_call_id"],
                "command_digest":command["command_digest"],
                "exit_ok": command["exit"].as_i64().map(|code|code==0).or_else(||command["success"].as_bool()),
                "exit_code": command["exit"],
                "business_result": command["output_excerpt"].as_str().or_else(||command["diagnostic"].as_str()),
                "separated": true,
            }));
        }
    }
    for event in db.event_bodies(&task.id, None, "repair_premise_checked", 5)? {
        let result = &event["result"];
        out.push(json!({
            "source": "repair_premise_checked",
            "check": event["check"],
            "exit_ok": result["exit"].as_i64().map(|code|code==0),
            "assertions": result["assertions"],
            "assertion_error": result["assertion_error"],
            "exit_code": result["exit"].clone(),
            "business_result": result["output_excerpt"].as_str().unwrap_or(""),
            "separated": true,
        }));
    }
    Ok(out)
}

fn editor(db: &Db<'_>, task: &Task) -> Result<Value> {
    // Without the frozen definition no publication can be verified against this source.
    let diagnostics = match task.workflow_definition() {
        Ok(_) => crate::github_editor::delivery_facts(db, task)?,
        Err(error) => json!({"unavailable":crate::redact(&error.to_string())}),
    };
    let current = &diagnostics["current_verified"];
    let url =
        nonempty_text(&current["remote_url"]).filter(|_| current["target_type"] == "discussion");
    let (jobs, unsubmitted): (i64,i64) = db.query_row(
        "SELECT count(*), count(*) FILTER (WHERE status NOT IN ('published','notified','superseded'))
         FROM github_editor_jobs WHERE task_id=?1",
        [&task.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let unknown_stop = crate::array_items(&diagnostics["attempts"])
        .filter(|job| {
            matches!(
                job["status"].as_str(),
                Some("failed" | "superseded" | "retry_wait")
            ) && crate::array_items(&job["attempts"])
                .next_back()
                .is_none_or(|attempt| attempt["cause"] == "unknown")
        })
        .count();
    Ok(json!({
        "discussion_posted": url.is_some(),
        "discussion_url": url,
        "diagnostics": diagnostics,
        "jobs": jobs,
        "unsubmitted": unsubmitted,
        "unknown_stop": unknown_stop,
    }))
}

fn worktree(db: &Db<'_>, task: &Task) -> Result<Value> {
    let root = match task.data["workspace_root_id"].as_str() {
        Some(id) => db.get(id)?,
        None => db.root_task(task)?,
    };
    let historical =
        task.historical_workspace() || (root.id != task.id && root.historical_workspace());
    let task = &root;
    let paths = crate::workspace::task_worktree_paths_in(db.directory, task);
    let present = paths
        .iter()
        .find(|path| {
            path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
                && path
                    .join(".git")
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
        })
        .cloned();
    let retention = crate::workspace::retention_for_task(db.directory, task)?;
    let recorded = retention
        .as_ref()
        .unwrap_or(&task.data["worktree_retention"]);
    let recorded_path = nonempty_text(&recorded["path"]).map(str::to_owned);
    let path = present
        .clone()
        .map(|path| path.display().to_string())
        .or(recorded_path.clone())
        .or_else(|| paths.first().map(|path| path.display().to_string()));
    let directory_present = present.is_some();
    let path = if historical && !directory_present && recorded_path.is_none() {
        None
    } else {
        path
    };
    let record_claims_present = recorded["available"] == true || recorded["removed"] == false;
    let gap = recorded.is_object()
        && recorded["available"] == true
        && !directory_present
        && recorded_path.is_some();
    let branch = if !task.branch.is_empty() {
        Some(task.branch.as_str())
    } else {
        nonempty_text(&recorded["branch"])
    };
    let removed_proof = recorded["removed"] == true && recorded["removal_proof"].is_object();
    let (status, retention_reason) = if historical && !removed_proof {
        if directory_present {
            (
                "历史目录待核对",
                "历史任务只读。目录存在，尚未核对分支、版本和未保存的修改。".to_owned(),
            )
        } else {
            (
                "历史目录不在场",
                "历史任务只读。没有可核对的目录，未自动重建或导入文件。".to_owned(),
            )
        }
    } else if gap {
        (
            "记录与目录不一致",
            "保留记录称工作树可用，但目录不在场。不能当作恢复成功。".to_owned(),
        )
    } else if directory_present {
        (
            "保留",
            nonempty_text(&recorded["retention_reason"])
                .unwrap_or("目录仍在。未核对通过前不可清理。")
                .to_owned(),
        )
    } else if removed_proof {
        (
            "已移除",
            format!(
                "有移除凭据（{}）。",
                recorded["removal_proof"]["cause"]
                    .as_str()
                    .unwrap_or("unknown")
            ),
        )
    } else if task.terminal() {
        (
            "已移除",
            "工作树不在场。没有新的移除凭据，不能据此声称已按合并或拒绝清理。".to_owned(),
        )
    } else if !task.branch.is_empty() && recorded["available"] == true {
        ("缺失", "应有工作树目录，但当前不在场。".to_owned())
    } else {
        ("尚未创建", "还没有可定位的任务工作树。".to_owned())
    };
    let proof = cleanup_proof(task);
    let block = nonempty_text(&recorded["cleanup_block"]).map(str::to_owned);
    let checked = recorded["cleanup_checked"] == true;
    let eligible = !historical && directory_present && proof && checked && block.is_none() && !gap;
    let cleanup_status = if removed_proof && !directory_present {
        "已核对并移除".to_owned()
    } else if let Some(block) = &block {
        format!("不可清理 · {block}")
    } else if eligible {
        "可以清理".to_owned()
    } else if proof {
        "有清理资格线索，尚未核对未提交内容".to_owned()
    } else if task.data["root_rejection"].is_object() {
        "已明确拒绝根任务，但拒绝未绑定当前版本或候选，不可清理".to_owned()
    } else {
        "不可清理".to_owned()
    };
    Ok(json!({
        "path": path,
        "present": directory_present,
        "root_task_id": task.id,
        "historical": historical,
        "lifecycle": task.data["workspace_lifecycle"],
        "revision": task.revision,
        "generation": task.generation,
        "inputs": recorded["inputs"],
        "restored": recorded["restored"],
        "child_checkpoints": recorded["child_checkpoints"],
        "status": status,
        "retention_reason": retention_reason,
        "git_registered": recorded.get("registered").cloned().unwrap_or(Value::Null),
        "branch": branch,
        "target_branch": recorded["target_branch"],
        "removal_proof": recorded["removal_proof"],
        "base_sha": recorded["base_sha"],
        "head_sha": recorded.get("head_sha").cloned().unwrap_or(Value::Null),
        "cleanup_eligible": eligible,
        "cleanup_status": cleanup_status,
        "cleanup_block": block,
        "record_claims_present": record_claims_present,
    }))
}

fn cleanup_proof(task: &Task) -> bool {
    crate::workspace::current_root_rejection(task) || merged_delivery(task)
}

fn recovery(task: &Task, worktree: &Value) -> Value {
    let recorded = if task.data["recovery"].is_object() {
        &task.data["recovery"]
    } else {
        &task.data["recovery_report"]
    };
    let mut gap = nonempty_text(&recorded["gap"]).map(str::to_owned);
    let status = recorded["status"].as_str().unwrap_or("");
    if worktree["status"] == "记录与目录不一致" && gap.is_none() {
        gap = Some("工作树保留记录与目录不一致。".to_owned());
    } else if worktree["status"] == "缺失" && gap.is_none() {
        gap = Some("工作树缺失，不能假装恢复成功。".to_owned());
    }
    let reported = if worktree["historical"] == true {
        "historical_read_only"
    } else if gap.is_some() {
        "gap"
    } else if worktree["restored"] == true && worktree["present"] == true {
        "restored"
    } else if matches!(status, "continued" | "restored") && worktree["present"] == true {
        status
    } else {
        "unknown"
    };
    json!({
        "status": reported,
        "uncommitted_content_verified": false,
        "candidate_id": recorded.get("candidate_id").cloned().unwrap_or(Value::Null),
        "gap": gap,
    })
}

fn candidate(db: &Db<'_>, task: &Task, version: i64) -> Result<Value> {
    if task.mode.is_development() {
        return Ok(
            json!({"id": task.data["candidate"], "version": task.revision, "digest": task.data["candidate"]}),
        );
    }
    let mut ordinal = task.data["brainstorm_candidate"]["body"]["ordinal"].clone();
    if ordinal.is_null() {
        ordinal = task.data["draft_ordinal"].clone();
    }
    let candidate_id = nonempty_text(&task.data["work_state"]["candidate_id"]).map(str::to_owned);
    if ordinal.is_null()
        && let Some(id) = &candidate_id
        && let Ok(row) = db.query_row(
            "SELECT body_json FROM work_records WHERE id=?1 AND task_id=?2 AND kind='candidate'",
            params![id, task.id],
            |row| row.get::<_, String>(0),
        )
    {
        let body: Value = serde_json::from_str(&row).unwrap_or(Value::Null);
        ordinal = body["ordinal"].clone();
    }
    Ok(json!({
        "id": candidate_id,
        "version": version,
        "ordinal": ordinal,
        "digest": task.data.get("brainstorm_digest").cloned().unwrap_or(Value::Null),
    }))
}

fn states(db: &Db<'_>, task: &Task, candidate: &Value, editor: &Value) -> Result<Value> {
    let delivered = if task.mode == TaskMode::Brainstorming {
        task.data["brainstorm_documents"].is_object() && db.require_delivery(task, None).is_ok()
    } else {
        task.phase == "done" && nonempty_text(&task.data["candidate"]).is_some()
    };
    let approved =
        task.mode == TaskMode::Brainstorming && crate::progress::current_approval(&task.data);
    let pushed = if task.mode == TaskMode::Brainstorming {
        crate::progress::confirmed_publication(task).is_some()
    } else {
        match (
            nonempty_text(&task.data["candidate"]),
            nonempty_text(&task.data["published"]),
        ) {
            (Some(head), Some(published)) => head == published,
            _ => false,
        }
    };
    let user_confirmed_apply = task.data["apply_authorization"]["action"] == "confirm_apply"
        && task.data["apply_authorization"]["digest"].is_string()
        && task.data["apply_authorization"]["candidate_id"]
            == task.data["work_state"]["candidate_id"]
        && task.data["apply_authorization"]["version"] == task.data["work_version"]
        && task.data["apply_preview"]["candidate_digest"] == task.data["brainstorm_digest"]
        && task.data["apply_authorization"]["digest"] == task.data["apply_preview"]["digest"]
        && task.data["apply_authorization"]["version"] == task.data["apply_preview"]["version"];
    Ok(json!({
        "delivered": delivered,
        "approved": approved,
        "user_confirmed_apply": user_confirmed_apply,
        "discussion_posted": editor["discussion_posted"] == true,
        "files_applied": files_applied(task),
        "pushed": pushed,
        "merged": merged_delivery(task),
        "root_rejected": match task.data["workspace_root_id"].as_str().or(task.parent_id.as_deref()) {
            Some(id) => crate::workspace::current_root_rejection(&db.get(id)?),
            None => crate::workspace::current_root_rejection(task),
        },
        "candidate_ordinal": candidate["ordinal"].clone(),
    }))
}

fn next_action(
    task: &Task,
    states: &Value,
    preview: &Value,
    recovery: &Value,
    unresolved: &[Value],
    goals: &[Value],
) -> String {
    if nonempty_text(&recovery["gap"]).is_some() {
        return "先报告恢复缺口。不能假装恢复成功，也不能覆盖现场。".into();
    }
    if states["root_rejected"] == true {
        return "根任务已终止。清理结果见工作树记录。".into();
    }
    if states["merged"] == true {
        return "已合并，清理结果见工作树记录。".into();
    }
    if states["files_applied"] == true && task.phase == "done" {
        return "已写入，待合并。".into();
    }
    if task.phase == "blocked" || task.data["action_error"].is_object() {
        return "执行受阻，请查看阶段和错误记录。".into();
    }
    if unresolved.iter().any(|item| item["action"] == "需要裁决") {
        return "有未裁决的实质分歧。不能把缺少结论当成通过。".into();
    }
    if unresolved.iter().any(|item| item["action"] == "需要送达") {
        return "有已保存但未送达的意见。不能凭 saved 当作已读。".into();
    }
    let tradeoff = goals
        .iter()
        .any(|goal| goal["status"] == "tradeoff_pending")
        || goals.iter().any(|goal| goal["status"] == "unmet");
    if tradeoff && states["approved"] != true {
        return "有未满足或待确认的目标。可以讨论取舍，不能宣称原目标已达成。".into();
    }
    if preview["ready"] == false {
        return "预览不可执行。请核对缺失文件、证据或工作树变更。".into();
    }
    if task.data["deliverable_intent"]["kind"] == "direct_paths"
        && task.phase == "brainstorm_export"
    {
        return "已授权直接写入，等待任务工作树提交。".into();
    }
    if preview["ready"] == true
        && states["files_applied"] != true
        && task.data["deliverable_intent"]["kind"] == "staged_apply"
        && task.data["brainstorm_decision"]["action"] != "reject"
    {
        if states["user_confirmed_apply"] == true {
            return "已批准，待写入任务工作树。".into();
        }
        return "确认并按预览写入任务工作树。批准定稿仍然只归档。".into();
    }
    if let Some(prompt) = task.pending_brainstorm_prompt() {
        if prompt["kind"] == "final" {
            return "草案待确认。批准只归档，不会写入项目路径。".into();
        }
        return "等待方向决定。拒绝某个方向不是明确拒绝根任务。".into();
    }
    if states["delivered"] == true && states["merged"] != true {
        return "已交付且未合并。工作树默认保留。".into();
    }
    "继续当前阶段。".into()
}

fn homepage(task: &Task, observation: &Value) -> String {
    let goals = crate::array_items(&observation["goals"]).as_slice();
    let scope_changes = crate::array_items(&observation["scope_changes"]).as_slice();
    let states = &observation["states"];
    let worktree = &observation["worktree"];
    let recovery = &observation["recovery"];
    let activity = &observation["activity"];
    let unresolved = crate::array_items(&observation["unresolved"]).as_slice();
    let next = observation["next_action"].as_str().unwrap_or_default();
    let mut parts = Vec::new();
    if task.mode == TaskMode::Brainstorming {
        if let Some(ordinal) = states["candidate_ordinal"].as_u64().or_else(|| {
            states["candidate_ordinal"]
                .as_i64()
                .and_then(|n| u64::try_from(n).ok())
        }) {
            if states["delivered"] == true {
                parts.push(format!("第 {ordinal} 稿已交付"));
            } else {
                parts.push(format!("第 {ordinal} 稿"));
            }
        } else if states["delivered"] == true {
            parts.push("草案已交付".into());
        } else {
            parts.push(stage_label(&task.phase).into());
        }
        if task.data["deliverable_intent"]["kind"] == "direct_paths" {
            parts.push("已授权直接写入".into());
        } else if states["user_confirmed_apply"] == true {
            parts.push("已确认按预览写入".into());
        } else if states["approved"] == true {
            parts.push("已批准归档".into());
        } else {
            parts.push("用户未确认".into());
        }
    } else {
        parts.push(stage_label(&task.phase).into());
    }
    parts.push(
        if states["discussion_posted"] == true {
            "讨论已同步"
        } else {
            "讨论未同步"
        }
        .into(),
    );
    parts.push(
        if states["files_applied"] == true {
            "项目文件已落地"
        } else {
            "项目文件未落地"
        }
        .into(),
    );
    parts.push(if states["pushed"] == true {
        "已推送任务分支".into()
    } else {
        "未推送".into()
    });
    parts.push(if states["merged"] == true {
        "已合并".into()
    } else {
        "未合并".into()
    });
    if states["root_rejected"] == true {
        parts.push("已明确拒绝根任务".into());
    } else if task.phase == "cancelled" {
        parts.push("阶段已取消，不是明确拒绝根任务".into());
    }
    parts.push(format!(
        "工作树{}",
        worktree["status"].as_str().unwrap_or("未知")
    ));
    if nonempty_text(&recovery["gap"]).is_some() {
        parts.push("恢复有缺口".into());
    }
    let unmet = goals
        .iter()
        .filter(|goal| goal["status"] == "unmet")
        .count();
    let partial = goals
        .iter()
        .filter(|goal| goal["status"] == "partial")
        .count();
    let pending = goals
        .iter()
        .filter(|goal| {
            matches!(
                goal["status"].as_str(),
                Some("unconfirmed" | "tradeoff_pending")
            )
        })
        .count();
    let met = goals
        .iter()
        .filter(|goal| matches!(goal["status"].as_str(), Some("met" | "accepted_change")))
        .count();
    if !goals.is_empty() {
        if unmet > 0 || pending > 0 || partial > 0 {
            parts.push(format!(
                "目标未闭合 {pending} 待确认 / {unmet} 未满足 / {partial} 部分满足"
            ));
            for goal in goals
                .iter()
                .filter(|goal| {
                    matches!(
                        goal["status"].as_str(),
                        Some("unmet" | "partial" | "tradeoff_pending")
                    )
                })
                .take(3)
            {
                if let Some(id) = goal["id"].as_str() {
                    parts.push(format!(
                        "{} {}",
                        clip(id, 36),
                        goal_label(goal["status"].as_str().unwrap_or_default())
                    ));
                }
            }
        } else if met == goals.len() {
            parts.push("目标记录均已闭合".into());
        }
    }
    if scope_changes.iter().any(|row| row["status"] == "proposed") {
        parts.push("范围变更待确认".into());
    } else if scope_changes.iter().any(|row| row["status"] == "accepted") {
        parts.push("用户已接受范围变更".into());
    }
    if activity["web_calls"].as_u64().unwrap_or(0) > 0
        || activity["formal_reviews"].as_u64().unwrap_or(0) > 0
        || activity["tree_nodes"].as_u64().unwrap_or(0) > 0
    {
        parts.push(format!(
            "节点 {} · 联网 {} · 正式复核 {} · 重试 {}",
            activity["tree_nodes"].as_u64().unwrap_or(0),
            activity["web_calls"].as_u64().unwrap_or(0),
            activity["formal_reviews"].as_u64().unwrap_or(0),
            activity["review_retries"].as_u64().unwrap_or(0)
        ));
    }
    if !unresolved.is_empty() {
        parts.push(format!("未决 {}", unresolved.len()));
    }
    parts.push(format!("下一动作：{next}"));
    parts.join(" · ")
}

fn stage_label(phase: &str) -> &str {
    match phase {
        "brainstorm_plan" => "规划中",
        "brainstorm_wait" => "等待决定",
        "brainstorm_deferred" => "已暂缓",
        "blocked" => "已阻塞",
        "done" => "已结束",
        "cancelled" => "已取消",
        other => other,
    }
}

fn goal_label(status: &str) -> &str {
    match status {
        "met" => "已满足",
        "partial" => "部分满足",
        "unmet" => "未满足",
        "tradeoff_pending" => "待确认取舍",
        "accepted_change" => "用户已接受变更",
        _ => "未确认",
    }
}

fn clip(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for (index, ch) in text.chars().enumerate() {
        if index >= limit {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn brainstorm(store: &crate::store::Store, text: &str) -> Result<Task> {
        store.write(|db| {
            let spec = crate::brainstorming::spec_from_text(text)?;
            db.add_fixture(&spec, json!({}), TaskMode::Brainstorming)
        })
    }

    #[test]
    fn goals_stay_unconfirmed_and_web_calls_are_not_nodes() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = brainstorm(&store, "Keep the five design files.")?;
        store.write(|db| {
            db.event(
                "web_research_result",
                json!({"request_id":"web-1","report":{"summary":"looked up"}}),
                Some(&task),
                None,
            )?;
            db.event(
                "web_research_tool",
                json!({"request_id":"web-1","tool":"web_search"}),
                Some(&task),
                None,
            )?;
            db.execute(
                "INSERT INTO work_records (id, task_id, revision, version, epoch, kind, operation_key, input_digest, body_json, created_at)
                 VALUES ('rev-h', ?1, ?2, 1, 0, 'review', 'review:1', 'digest', '{\"status\":\"revise\",\"host_commands\":[{\"success\":false,\"diagnostic\":\"no\"}]}', 1)",
                params![task.id, task.revision],
            )?;
            db.event(
                "agent_reply",
                json!({"event_kind":"review.retry"}),
                Some(&task),
                None,
            )?;
            let facts = observe(db, &task)?;
            assert_eq!(facts["goals"][0]["status"], "unconfirmed");
            assert_eq!(facts["activity"]["web_calls"], 1);
            assert_eq!(facts["activity"]["tree_nodes"], 0);
            assert_eq!(facts["activity"]["formal_reviews"], 1);
            assert_eq!(facts["activity"]["review_retries"], 1);
            assert_eq!(facts["activity"]["role_reviews_without_node"], 1);
            assert_eq!(facts["activity"]["review_events"], json!([]));
            assert!(facts["activity"]["by_depth"].as_object().unwrap().get("2").is_none());
            let page = facts["homepage"].as_str().unwrap();
            assert!(page.contains("用户未确认"), "{page}");
            assert!(page.contains("讨论未同步"), "{page}");
            assert!(page.contains("项目文件未落地"), "{page}");
            assert!(page.contains("未合并"), "{page}");
            assert!(page.contains("联网 1"), "{page}");
            assert!(!page.contains("全部目标"), "{page}");
            assert_eq!(facts["commands"][0]["exit_ok"], false);
            assert_eq!(facts["commands"][0]["business_result"], "no");
            assert_ne!(
                facts["commands"][0]["exit_ok"].to_string(),
                facts["commands"][0]["business_result"].as_str().unwrap()
            );
            Ok(())
        })
    }

    #[test]
    fn independent_directions_keep_attempts_sessions_and_open_items_separate() -> Result<()> {
        let (dir, store) = crate::test_support::store()?;
        let task = store.write(|db| {
            let task = db.add_description("Keep the original path.")?;
            let head = "a".repeat(40);
            let direction = json!({"direction":"goals","session":"s1","verdict":"reject","summary":"Wrong path","head":head});
            let review = json!({"revision":task.revision,"head":head,"directions":[direction],"goals":[{"id":1,"text":"Keep the original path."}],"history":[{"receipt_id":"failed-1"}]});
            for (kind,event) in [
                ("development_review_started",json!({"direction":"goals","head":head})),
                ("development_review_call",json!({"session":"s1","tool":"record_finding"})),
                ("development_review_call",json!({"session":"s1","tool":"request_changes"})),
                ("development_review_direction",direction),
                ("development_review_started",json!({"direction":"delivery","head":head})),
                ("review_rejected",json!({"review":review})),
            ] {
                db.event(kind,event,Some(&task),None)?;
            }
            db.patch_task(&task,"review","fixture",json!({"candidate":head,"review":review,
                "goal_coverage":[{"id":1,"text":"Keep the original path.","status":"partial","delivery":"Changed location"}],
                "unresolved_items":[{"id":"lead-2","kind":"development_review","severity":"blocking","goal_id":1,"owner":"s1","summary":"The file moved.","action":"reconcile"}]}),json!({}))
        })?;
        let facts = store.read(|db| observe(db, &task))?;
        let dev = &facts["development_review"];
        assert_eq!(dev["session_count"], 1);
        assert_eq!(dev["attempt_count"], 2);
        assert_eq!(dev["call_count"], 2);
        assert_eq!(dev["judgment_count"], 1);
        assert_eq!(dev["previous_rounds"][0]["kind"], "review_rejected");
        assert_eq!(dev["goals"][0]["id"], 1);
        assert_eq!(facts["unresolved"][0]["goal_id"], 1);
        let path = dir.path().join("review.md");
        crate::export::task_markdown(&store, &task.id, &path)?;
        for text in [facts_text(&facts), std::fs::read_to_string(path)?] {
            for marker in [
                "2 attempts",
                "1 distinct sessions",
                "goals · reject",
                "delivery · no recorded judgment",
                "Changed location",
                "lead-2",
                "failed-1",
            ] {
                assert!(text.contains(marker), "Missing {marker}: {text}");
            }
        }
        Ok(())
    }

    #[test]
    fn historical_tasks_keep_their_approval_without_adopting_or_rebuilding() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = brainstorm(&store, "Keep my delivered draft.")?;
        let historical = store.write(|db| {
            db.execute(
                "UPDATE tasks SET data=json_remove(data,'$.workspace_lifecycle') WHERE id=?",
                [&task.id],
            )?;
            db.get(&task.id)
        })?;
        let facts = store.read(|db| observe(db, &historical))?;
        assert_eq!(facts["worktree"]["historical"], true);
        assert_eq!(facts["worktree"]["cleanup_eligible"], false);
        assert_eq!(facts["worktree"]["revision"], task.revision);
        assert_eq!(facts["worktree"]["generation"], task.generation);
        assert_eq!(facts["recovery"]["status"], "historical_read_only");
        assert_eq!(facts["next_action"], "历史任务只读。");
        assert!(facts["worktree"]["path"].is_null());
        assert!(historical.require_current_workspace().is_err());
        assert!(
            store
                .write(|db| reject_root(db, &historical, "End", super::super::local_actor()?))
                .is_err()
        );
        assert_eq!(store.get(&task.id)?, historical);
        Ok(())
    }

    #[test]
    fn missing_workflow_keeps_current_lifecycle_tasks_read_only() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = brainstorm(&store, "Keep my draft.")?;
        for path in ["$.agent_workflow", "$.agent_workflow_digest"] {
            let unbound = store.write(|db| {
                db.execute(
                    "UPDATE tasks SET data=json_remove(data,?2) WHERE id=?1",
                    [&task.id, path],
                )?;
                db.get(&task.id)
            })?;
            assert_eq!(unbound.data["workspace_lifecycle"], 2);
            assert!(unbound.require_current_workspace().is_err());
            assert!(store.write(|db| db.start(&unbound)).is_err());
            let facts = store.read(|db| observe(db, &unbound))?;
            assert_eq!(facts["worktree"]["historical"], true);
            assert_eq!(facts["worktree"]["cleanup_eligible"], false);
            assert_eq!(facts["recovery"]["status"], "historical_read_only");
            assert_eq!(facts["editor"]["discussion_posted"], false);
            assert!(facts["editor"]["diagnostics"]["current_verified"].is_null());
            assert!(facts["editor"]["diagnostics"]["unavailable"].is_string());
            assert!(
                store
                    .write(|db| reject_root(db, &unbound, "End", super::super::local_actor()?))
                    .is_err()
            );
            assert_eq!(store.get(&task.id)?, unbound);
        }
        Ok(())
    }

    #[test]
    fn review_attempts_failures_and_business_outcomes_remain_distinct() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = brainstorm(&store, "Check the original path.")?;
        store.write(|db| {
            let run = db.start(&task)?;
            for (kind, body) in [
                ("pi_session", json!({"role_id":"verifier","phase":"brainstorm_verify","session_id":"s1"})),
                ("pi_session", json!({"role_id":"verifier","phase":"brainstorm_verify","session_id":"s1"})),
                ("review_receipt",json!({"tool":"request_changes","receipt_id":"r1","business_status":"pending","effective":false})),
                ("action_failed",json!({"phase":"brainstorm_plan","message":"Operation failed."})),
                ("review_decision",json!({"tool":"request_changes","receipt_id":"r1","effective":true})),
                ("repair_premise_checked",json!({"check":"exists","result":{"exit":0,"output_excerpt":"no","assertions":false}})),
            ] {
                db.event(kind, body, Some(&task), Some(&run))?;
            }
            let facts = observe(db,&task)?;
            let activity = &facts["activity"];
            assert_eq!(activity["formal_reviews"],0);
            assert_eq!(activity["review_attempts"],2);
            assert_eq!(activity["review_sessions"],1);
            assert_eq!(activity["review_events"][0]["kind"],"review_receipt");
            assert_eq!(activity["review_events"][1]["kind"],"review_decision");
            assert_eq!(activity["failures"][0]["role"],"verifier");
            assert_eq!(activity["failures"][0]["outer_phase"],"brainstorm_plan");
            assert_eq!(activity["failures"][0]["inner_phase"],"brainstorm_verify");
            assert_eq!(facts["commands"][0]["exit_ok"],true);
            assert_eq!(facts["commands"][0]["business_result"],"no");
            assert_eq!(facts["commands"][0]["assertions"],false);
            Ok(())
        })
    }

    #[test]
    fn root_rejection_preserves_archive_approval_and_binds_current_head() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = brainstorm(&store, "Draft then apply in place.")?;
        let actor = crate::brainstorming::local_actor()?;
        let task = store.write(|db| {
            db.patch_task(
            &task, &task.phase, "fixture", json!({
                "work_version": 1, "brainstorm_digest": "abc",
                "worktree_retention":{"head_sha":"abcd"},
                "brainstorm_decision":{"action":"approve","kind":"final","version":1,"digest":"abc"}
            }), json!({})
        )
        })?;
        let rejected = store.write(|db| reject_root(db, &task, "Stop this delivery.", actor))?;
        assert_eq!(rejected.phase, task.phase);
        assert_eq!(rejected.data["root_rejection"]["head"], "abcd");
        assert_eq!(rejected.data["root_rejection"]["root_task_id"], task.id);
        assert_eq!(rejected.data["brainstorm_decision"]["action"], "approve");
        assert_eq!(rejected.data["root_rejection"]["terminates_delivery"], true);
        assert_eq!(rejected.data["root_rejection"]["removes_worktree"], false);
        let facts = store.read(|db| observe(db, &rejected))?;
        let page = facts["homepage"].as_str().unwrap();
        assert!(page.contains("已明确拒绝根任务"), "{page}");
        assert!(!page.contains("已确认按预览写入"), "{page}");
        assert!(!page.contains("阶段已取消"), "{page}");
        assert_eq!(facts["worktree"]["cleanup_eligible"], false);
        Ok(())
    }

    #[test]
    fn recorded_goal_gap_and_recovery_gap_stay_visible() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = brainstorm(&store, "Do not shrink the goal.")?;
        let task = store.write(|db| {
            db.patch_task(
                &task,
                "done",
                "fixture",
                json!({
                    "goal_coverage": [
                        {"id":"g1","text":"Keep autonomous research","status":"unmet"},
                        {"id":"g2","text":"Fixed basket only","status":"tradeoff_pending"}
                    ],
                    "scope_changes": [{"text":"Fixed basket","status":"proposed"}],
                    "recovery": {"status":"restored","gap":"Uncommitted edit was not restored.","candidate_id":"cand-6"},
                    "worktree_retention": {"available": true, "path": "/tmp/does-not-exist-h", "removed": false}
                }),
                json!({}),
            )
        })?;
        let facts = store.read(|db| observe(db, &task))?;
        assert_eq!(facts["goals"][0]["status"], "unmet");
        assert_eq!(facts["recovery"]["status"], "gap");
        let page = facts["homepage"].as_str().unwrap();
        assert!(page.contains("恢复有缺口"), "{page}");
        assert!(page.contains("范围变更待确认"), "{page}");
        assert!(!page.contains("目标记录均已闭合"), "{page}");
        assert_ne!(facts["worktree"]["status"], "保留");
        Ok(())
    }
}
