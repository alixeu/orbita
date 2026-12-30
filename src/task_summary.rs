//! Read-only task projections shared by the runtime, Telegram and exports.
pub(crate) mod labels;
mod roles;
#[cfg(test)]
mod tests;
mod tree;

pub(crate) use roles::{brainstorming_roles, dispatch_feedback};
pub(crate) use tree::{RowId, Tree};

use anyhow::Result;
use chrono::{Local, TimeZone};
use serde_json::{Value, json};

use crate::redact;
use crate::store::{Db, Task, TaskMode};

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Db<'_> {
    /// Read-only projection. Never pass this snapshot to a task transition.
    pub(crate) fn brainstorm_display(&self, task: &Task) -> Result<Task> {
        let mut view = task.clone();
        if task.phase == "brainstorm_plan" {
            let run:Value=self.scalar(
                "SELECT coalesce((SELECT json_object('status',status,'started_at',started_at,
                    'last_activity_at',(SELECT e.created_at FROM events e WHERE e.task_id=?1
                        AND e.run_id=r.id AND e.kind IN ('pi_session','pi_trace','brainstorm_dispatch',
                        'research_contribution','research_dialogue','agent_reply','web_research_result')
                        ORDER BY e.id DESC LIMIT 1))
                    FROM runs r WHERE task_id=?1 AND generation=?2 AND revision=?3 ORDER BY rowid DESC LIMIT 1),'{}')",
                rusqlite::params![task.id,task.generation,task.revision])?;
            view.data["research_run"] = run;
            let run = &mut view.data["research_run"];
            if !matches!(
                run["status"].as_str(),
                Some("running" | "superseded" | "interrupted")
            ) {
                run["step"] = task.data["work_state"]["step"].clone();
                if let Some(count) = task.data["action_error"]["count"].as_u64() {
                    let error = field(&task.data["action_error"], "message");
                    let mut reason = one_line(error);
                    if let Some((who, why)) = error
                        .strip_prefix("Research session failed (")
                        .and_then(|s| s.split_once("): "))
                    {
                        let title = crate::interaction::Node::parse(who)
                            .map(|n| n.name(task))
                            .unwrap_or_else(|| "会话".into());
                        let cause = if why == "A research plan needs at least one assignment." {
                            "分工清单为空"
                        } else {
                            why
                        };
                        reason = format!("{} · {cause}", labels::text(&title));
                    }
                    let when = if task.ready_at > crate::now() {
                        format!(
                            "{} 后重试",
                            Local.timestamp_opt(task.ready_at, 0).single().map_or_else(
                                || task.ready_at.to_string(),
                                |time| time.format("%H:%M:%S").to_string(),
                            )
                        )
                    } else {
                        "等待重试".into()
                    };
                    run["retry"] = json!(format!(
                        "{when} · 已失败 {count} 次 · {}",
                        one_line(&crate::pi::sessions::display_text(&reason))
                    ));
                }
            }
        }
        if task.mode.is_development() {
            let observation = crate::brainstorming::observe(self, task)?;
            view.data["work_tree"] = observation["development_tree"].clone();
            view.data["observation"] = observation;
            return Ok(view);
        }
        if crate::orchestration::dag::has_work_tree(self, task)? {
            let ver = crate::orchestration::dag::plan_version(task);
            let rows =
                crate::orchestration::dag::list_tree_rows(self, &task.id, task.revision, ver)?;
            if !rows.is_empty() {
                let mut tree = json!(rows);
                if task.workflow_definition().is_ok() {
                    for (index, row) in rows.iter().enumerate() {
                        if row.node.parent_id.is_some() {
                            tree[index]["workflow_role"] = json!(
                                crate::workflow::threads::workflow_role(self, task, &row.node,)?
                            );
                        }
                    }
                }
                view.data["work_tree"] = tree;
                view.data["work_tree_blocked"] = json!(task.phase == "blocked");
            }
        }
        let audit = crate::brainstorming::audit_view(self, task)?;
        if task.phase == "brainstorm_plan" {
            view.data["research_run"]["milestone"] = audit["milestone"].clone();
        }
        view.data["observation"] = audit["observation"].clone();
        view.data["brainstorm_audit"] = audit;
        let data = &view.data;
        let events=self.column::<Value>(
            "SELECT json_object('id',e.id,'kind',e.kind,'role',json_extract(e.data,'$.role_id'),
              'workflow_role',json_extract(e.data,'$.workflow_role'),
              'phase',json_extract(e.data,'$.phase'),'request',json_extract(e.data,'$.request_id'),
              'session',json_extract(e.data,'$.session_id'),'parent',json_extract(e.data,'$.parent_session'),
              'running',r.status='running' AND r.generation=?4,
              'question',CASE WHEN e.kind='web_research_requested' THEN json_extract(e.data,'$.question') END,
              'recipient',json_extract(e.data,'$.recipient'),
              'targets',CASE WHEN e.kind='brainstorm_dispatch' THEN json_extract(e.data,'$.targets') END,
              'completed',CASE WHEN e.kind='research_contribution'
                AND json_extract(e.data,'$.action')='research_analyze'
                THEN json_extract(e.data,'$.contribution.result.summary') END)
             FROM events e LEFT JOIN runs r ON r.id=e.run_id
             WHERE e.task_id=?1 AND e.revision=?2 AND e.kind IN
                ('pi_session','web_research_requested','web_research_result','research_contribution','agent_reply','brainstorm_dispatch')
                AND json_extract(e.data,'$.version')=?3 AND json_extract(e.data,'$.interaction_id') IS NULL
                AND (e.kind!='research_contribution' OR r.generation=?4 OR
                     (json_extract(e.data,'$.base')=?5 AND ?6 AND r.status='recorded'))
             ORDER BY e.id",
            rusqlite::params![task.id,task.revision,data["work_version"].as_i64(),task.generation,
                data["research_base"].as_str(),data["operator_guidance"].as_array().is_none_or(Vec::is_empty)])?;
        for e in &events {
            let data = &mut view.data;
            let role = field(e, "role");
            if let Some(summary) = e["completed"].as_str() {
                project_result(data, role, summary);
            }
        }
        view.data["display_events"] = Value::Array(events);
        Ok(view)
    }
}

// The scheduler commits the full graph only after all sibling jobs finish.
// Overlay submitted contributions on the read-only view, one slot per assignment.
fn project_result(data: &mut Value, role: &str, summary: &str) {
    use crate::interaction::Node;
    if let Some(Node::Analyst(index)) = Node::parse(role) {
        let Some(jobs) = data["research_frame"]["analysts"].as_array() else {
            return;
        };
        let total = jobs.len();
        if index >= total {
            return;
        }
        if !data["research_ideas"].is_array() {
            data["research_ideas"] = json!(vec![Value::Null; total]);
        }
        if let Some(slot) = data["research_ideas"].get_mut(index)
            && slot.is_null()
        {
            *slot = json!({"result":{"summary":summary}});
        }
    }
}

impl Db<'_> {
    pub(crate) fn evidence_summary(&self, task: &Task) -> Result<String> {
        let mut lines = Vec::new();
        let turns = self.dialogue(task, false, 6)?;
        if !turns.is_empty() {
            lines.push("最近 Pi 回复与会话记录".into());
            let label = crate::interaction::Node::Task.name(task);
            for turn in turns {
                let (route, body) = crate::pi::sessions::dialogue_text(&turn, &label);
                let mut heading = format!("#{}  {route}", turn["id"]);
                for (key, label) in [
                    ("session_id", "会话"),
                    ("parent_session", "父会话"),
                    ("request_id", "联网请求"),
                ] {
                    if let Some(id) = turn[key].as_str() {
                        heading.push_str(&format!(" · {label} {}", short(id)));
                    }
                }
                lines.push(heading);
                lines.push(body);
            }
        }
        if task.mode == TaskMode::Brainstorming {
            if let Some(risk) = self.document_risks(task)? {
                lines.push(risk);
            }
            let report = self.research_outcomes(task)?;
            let scale = &report["scale"];
            if let Some(count) = scale["analysts"].as_u64() {
                lines.push(format!(
                    "本轮分工  {count} 项，合并 {} 项分工",
                    scale["merged"].as_u64().unwrap_or(0)
                ));
            }
            lines.push(format!(
                "历版记录  {} 次会话，{} 份贡献",
                report["sessions"], report["contributions"]
            ));
            lines.push(format!(
                "复核 {} 次，请求修订 {} 次，交稿 {} 版，人工批准 {} 版",
                report["reviews"],
                report["revisions_requested"],
                report["drafts"],
                report["approvals"]
            ));
            for row in crate::array_items(&report["roles"]) {
                let tokens = &row["tokens"];
                let incomplete = tokens["reported_messages"].as_u64().unwrap_or(0) == 0
                    || ["unreported_runs", "partial_messages", "unreported_messages"]
                        .iter()
                        .any(|k| tokens[*k].as_u64().unwrap_or(0) > 0);
                let role: String = field(row, "role").chars().take(48).collect();
                lines.push(format!(
                    "{role} · {} 次会话 · {}{} token · 贡献 {}",
                    row["sessions"],
                    tokens["total"],
                    if incomplete { "（缺报）" } else { "" },
                    row["contributions"],
                ));
            }
        } else {
            for item in self.diagnostic_events(task, 6)? {
                let recovery = item
                    .passed
                    .map_or_else(String::new, |id| format!(" · 后续通过 #{id}"));
                lines.push(format!("异常 #{}  {}{recovery}", item.id, item.kind));
            }
            if let Some(members) = task.data["validation"]["integration"].as_array() {
                lines.push(format!("组合检查覆盖 {} 个子任务的验收回执", members.len()));
            }
            if let Some(risks) = task.data["review"]["test_risks"]
                .as_array()
                .filter(|r| !r.is_empty())
            {
                lines.push(format!("测试覆盖风险  {} 项，详见审查记录", risks.len()));
                for risk in risks.iter().take(6) {
                    lines.push(format!(
                        "{} · {}:{}",
                        field(risk, "kind"),
                        field(risk, "path"),
                        risk["line"]
                    ));
                }
            }
        }
        Ok(redact(&lines.join("\n")))
    }
}
