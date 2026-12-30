//! Token usage reported by Pi for scheduler actions, including tool and compaction work.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result};
use rusqlite::{Row, params_from_iter};
use serde::Serialize;
use serde_json::Value;

use crate::settings::Settings;
use crate::store::{Db, Task};

mod cost;
mod sessions;
pub use cost::{CostTotals, ReportedCost};
pub use sessions::{RoleUsage, SessionUsage};

#[derive(Serialize)]
pub struct TaskBudget<'a> {
    root_id: Cow<'a, str>,
    sessions: Option<Quota>,
    tokens: Option<Quota>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_admission: Option<TokenAdmission>,
}

// A handshake can reserve the first request only. Pi controls subsequent model turns.
#[derive(Serialize)]
struct TokenAdmission {
    soft: bool,
    reserved: u64,
    available: u64,
    unestimated_starts: u64,
    #[serde(skip)]
    first_request_peaks: BTreeMap<String, u64>,
}

impl TokenAdmission {
    fn from_usage(sessions: &SessionUsage, quota: &Quota) -> Self {
        let mut reserved = 0u64;
        let mut unestimated_starts = sessions.pending_starts;
        for amount in sessions
            .by_task
            .values()
            .flatten()
            .filter_map(|s| s.reserved_tokens)
        {
            reserved = reserved.saturating_add(amount);
            unestimated_starts = unestimated_starts.saturating_sub(1);
        }
        let first_request_peaks = sessions
            .by_role
            .iter()
            .filter_map(|role| {
                Some((
                    role.role.clone(),
                    role.first_request_tokens.peak_request_tokens?,
                ))
            })
            .collect();
        Self {
            soft: true,
            reserved,
            available: quota
                .limit
                .saturating_sub(quota.used)
                .saturating_sub(reserved),
            unestimated_starts,
            first_request_peaks,
        }
    }
}

impl TaskBudget<'_> {
    fn check(&self, receipt: Option<&Value>) -> Result<Option<u64>> {
        if let Some(q) = &self.sessions
            && q.used >= q.limit
        {
            return Err(TaskBudgetReached {
                root: self.root_id.to_string(),
                setting: "task_session_limit",
                used: q.used,
                limit: q.limit,
                reserved: 0,
                requested: 1,
            }
            .into());
        }
        let (Some(q), Some(admission)) = (&self.tokens, &self.token_admission) else {
            return Ok(None);
        };
        let requested = receipt
            .and_then(|data| {
                data["estimated_tokens"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .or_else(|| {
                        let role = crate::pi::sessions::session_role(data);
                        let peak = *admission.first_request_peaks.get(&role)?;
                        // A past peak alone must not permanently prevent a smaller final turn.
                        Some(if admission.reserved == 0 {
                            peak.min(admission.available)
                        } else {
                            peak
                        })
                    })
            })
            .filter(|n| *n > 0);
        if admission.available == 0 || requested.is_some_and(|n| n > admission.available) {
            return Err(TaskBudgetReached {
                root: self.root_id.to_string(),
                setting: "task_token_limit",
                used: q.used,
                limit: q.limit,
                reserved: admission.reserved,
                requested: requested.unwrap_or_default(),
            }
            .into());
        }
        Ok(requested)
    }
}

#[derive(Serialize)]
struct Quota {
    used: u64,
    limit: u64,
}

#[derive(Debug)]
pub(crate) struct TaskBudgetReached {
    root: String,
    setting: &'static str,
    used: u64,
    limit: u64,
    reserved: u64,
    requested: u64,
}

impl std::fmt::Display for TaskBudgetReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "任务 {} 及其子任务的 run.{} 额度不足（已记录 {}，已预留 {}，本次预计 {}，上限 {}）。请核对用量，调整额度后重试。",
            self.root, self.setting, self.used, self.reserved, self.requested, self.limit
        )
    }
}

impl std::error::Error for TaskBudgetReached {}

impl crate::Runtime {
    // The handshake invokes this before writing any prompt. Store::write uses BEGIN IMMEDIATE,
    // so parallel researchers cannot both claim the last session. Interrupted sessions count.
    pub(crate) fn record_pi_session(
        &self,
        mut receipt: Value,
        task: Option<&Task>,
        run: Option<&str>,
    ) -> Result<()> {
        receipt["runtime"] = serde_json::json!({
            "binary_sha256":self.settings.build_sha256,
            "policy_digest":self.settings.policy, "platform":std::env::consts::OS,
            "arch":std::env::consts::ARCH, "native_pi":true
        });
        self.store.write(|db| {
            self.ensure_running()?;
            if let Some(task) = task.filter(|task| task.is_workflow_reply()) {
                anyhow::ensure!(
                    receipt["phase"] == "workflow_reply",
                    "A reply cannot launch a tool-enabled session."
                );
                crate::workflow::reply::current(
                    self,
                    db,
                    task,
                    run.context("Missing reply run.")?,
                )?;
            }
            if let Some(task) = task
                && let Some(budget) = db.task_budget(task, &self.settings)?
                && let Some(amount) = budget.check(Some(&receipt))?
                && run.is_some()
            {
                receipt["reserved_tokens"] = amount.into();
            }
            db.event("pi_session", receipt, task, run)?;
            Ok(())
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UsageTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
    /// Reported output detail. Never added to total a second time.
    pub reasoning: Option<u64>,
    /// Largest single receipt, not the model's context window.
    pub peak_request_tokens: Option<u64>,
    pub cost: CostTotals,
    /// Number of receipts with at least one usable token count.
    pub reported_messages: u64,
    /// Subset of reported receipts missing at least one of the four token categories.
    pub partial_messages: u64,
    /// Completed assistant, metered tool or compaction frames with no usable counts.
    pub unreported_messages: u64,
    /// Distinct run/role pairs with a start marker and no completed assistant message.
    pub unreported_runs: u64,
}

impl UsageTotals {
    pub(crate) fn cache_hit_rate(&self) -> Option<f64> {
        let input = self.input as f64 + self.cache_read as f64 + self.cache_write as f64;
        (input > 0.0).then(|| self.cache_read as f64 / input)
    }

    pub fn merge(&mut self, other: &Self) {
        let add = |total: &mut u64, amount| *total = total.saturating_add(amount);
        add(&mut self.input, other.input);
        add(&mut self.output, other.output);
        add(&mut self.cache_read, other.cache_read);
        add(&mut self.cache_write, other.cache_write);
        add(&mut self.total, other.total);
        if let Some(reasoning) = other.reasoning {
            add(self.reasoning.get_or_insert(0), reasoning);
        }
        self.peak_request_tokens = self.peak_request_tokens.max(other.peak_request_tokens);
        self.cost.merge(&other.cost);
        add(&mut self.reported_messages, other.reported_messages);
        add(&mut self.partial_messages, other.partial_messages);
        add(&mut self.unreported_messages, other.unreported_messages);
        add(&mut self.unreported_runs, other.unreported_runs);
    }

    pub(crate) fn from_receipt(counters: [Value; 5]) -> Self {
        let counters = counters.map(|v| v.as_u64());
        let cost = CostTotals {
            unreported_messages: 1,
            ..Default::default()
        };
        // Pi initializes all five counters to zero while waiting for a provider and uses that
        // same placeholder for synthetic error/abort messages. A partial receipt can explicitly
        // report zero, for example {"totalTokens":0}.
        if counters == [None; 5] || counters == [Some(0); 5] {
            return Self {
                unreported_messages: 1,
                cost,
                ..Self::default()
            };
        }
        let [input, output, cache_read, cache_write, total] = counters;
        let components = [input, output, cache_read, cache_write];
        let subtotal = components
            .into_iter()
            .flatten()
            .fold(0, u64::saturating_add);
        let total = total.filter(|&n| n > 0).unwrap_or(subtotal);
        Self {
            input: input.unwrap_or_default(),
            output: output.unwrap_or_default(),
            cache_read: cache_read.unwrap_or_default(),
            cache_write: cache_write.unwrap_or_default(),
            total,
            peak_request_tokens: Some(total),
            cost,
            reported_messages: 1,
            partial_messages: u64::from(components.contains(&None)),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentUsage {
    pub role: String,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub tokens: UsageTotals,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct UsageReport {
    pub sessions: SessionUsage,
    pub totals: UsageTotals,
    pub by_agent: Vec<AgentUsage>,
    pub by_task: BTreeMap<String, UsageTotals>,
    pub unassigned: UsageTotals,
}

// SQLite uses identical expressions in the partial index and the reader.
const USAGE_FRAMES: &str = "kind='pi_trace' AND json_valid(data) AND (
    json_extract(data,'$.type') IN ('agent_start','loop_prompt_sent','loop_session_start','compaction_end','tool_execution_end') OR (
        json_extract(data,'$.type')='message_end' AND (
            json_extract(data,'$.message.role')='assistant' OR (json_extract(data,'$.message.role')='toolResult'
                AND json_type(data,'$.message.usage')='object' AND json_extract(data,'$.message.usage')<>'{}'))))";
const ASSISTANT: &str = "(json_extract(data,'$.type')='message_end' AND json_extract(data,'$.message.role')='assistant')";
const STARTED: &str =
    "(json_extract(data,'$.type') IN ('agent_start','loop_prompt_sent','loop_session_start'))";
// SQLite 3.46 cannot read a JSON-subtyped function result from an expression index. These
// projections contain ordinary JSON *text*, so both writers and readers use the cast.
const AGENT: &str = "CAST(json_extract(data, '$.loop_role', '$.loop_model', '$.loop_thinking', '$.message.provider',
    '$.message.model', '$.message.responseModel', '$.message.thinkingLevel', '$.message.providerThinkingLevel') AS TEXT)";
const SESSION: &str =
    "CAST(json_extract(data, '$.loop_session_role', '$.loop_phase', '$.loop_session_id') AS TEXT)";
const TOOL: &str = "CAST(CASE WHEN json_extract(data,'$.type')='tool_execution_end'
    THEN json_extract(data,'$.toolName','$.isError','$.business_status') END AS TEXT)";
const COUNTERS: &str = "CAST(CASE WHEN json_extract(data,'$.type')='compaction_end' THEN
    json_extract(data, '$.result.usage.input', '$.result.usage.output', '$.result.usage.cacheRead',
                       '$.result.usage.cacheWrite', '$.result.usage.totalTokens') ELSE
    json_extract(data, '$.message.usage.input', '$.message.usage.output', '$.message.usage.cacheRead',
                       '$.message.usage.cacheWrite', '$.message.usage.totalTokens') END AS TEXT)";

const DETAILS: &str = "CAST(CASE WHEN json_extract(data,'$.type')='compaction_end' THEN
    json_extract(data, '$.result.usage.reasoning', '$.result.usage.reasoningTokens',
                 '$.result.usage.cost.total', '$.result.usage.cost.currency', '$.result.usage.cost.rateVersion') ELSE
    json_extract(data, '$.message.usage.reasoning', '$.message.usage.reasoningTokens',
                 '$.message.usage.cost.total', '$.message.usage.cost.currency', '$.message.usage.cost.rateVersion') END AS TEXT)";

fn session_query(scope: &str) -> String {
    format!(
        "SELECT e.id,e.task_id,e.run_id,e.data,e.revision,coalesce(r.status='running',0)
         FROM events e LEFT JOIN runs r ON r.id=e.run_id AND r.task_id=e.task_id
         WHERE e.kind='pi_session' {scope} ORDER BY e.id"
    )
}

fn report_query(scope: &str) -> String {
    format!("SELECT e.id AS trace_id, e.task_id, e.run_id, {ASSISTANT} AS assistant, {STARTED} AS started, {AGENT} AS agent, {COUNTERS} AS counters, {DETAILS} AS details, {SESSION} AS session, {TOOL} AS tool
        FROM events e INDEXED BY pi_agent_usage WHERE {USAGE_FRAMES} {scope}
        ORDER BY e.task_id, e.run_id, assistant DESC, started DESC, e.id")
}

type AgentKey = (String, Option<String>, Option<String>);

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn agent_key(row: &Row<'_>, main_model: bool) -> Result<AgentKey> {
    let [
        role,
        loop_model,
        loop_thinking,
        provider,
        model,
        response,
        thinking,
        native_thinking,
    ]: [Value; 8] = serde_json::from_str(row.get_ref("agent")?.as_str()?)?;
    let role = crate::settings::agents::public_role(text(&role).unwrap_or("unknown"));
    if !main_model {
        // Pi can route compaction and nested tool calls separately from the prompt.
        return Ok((role.to_owned(), None, None));
    }
    let provider = text(&provider).or_else(|| text(&model["provider"]));
    let actual = text(&response)
        .or_else(|| text(&model))
        .or_else(|| text(&model["id"]));
    let model = match (provider, actual) {
        (Some(provider), Some(id))
            if id.split_once('/').map(|(prefix, _)| prefix) != Some(provider) =>
        {
            Some(format!("{provider}/{id}"))
        }
        (_, Some(id)) => Some(id.to_owned()),
        (_, None) => text(&loop_model).map(str::to_owned),
    };
    let thinking = text(&thinking)
        .or_else(|| text(&loop_thinking))
        .or_else(|| text(&native_thinking));
    Ok((role.to_owned(), model, thinking.map(str::to_owned)))
}

// Membership is historical. In particular, a cancelled child still spent its tokens.
const TASK_FAMILY: &str = "WITH RECURSIVE family(id) AS (
    SELECT id FROM tasks WHERE id=?1
    UNION SELECT t.id FROM tasks t JOIN family f ON t.parent_id=f.id
)";

impl Db<'_> {
    pub fn task_budget<'a>(
        &self,
        task: &'a Task,
        settings: &Settings,
    ) -> Result<Option<TaskBudget<'a>>> {
        // Brainstorming records every launch and usage receipt without reserving
        // a development task family's remaining sessions or tokens.
        if task.brainstorming_delivery()
            || (settings.task_session_limit == 0 && settings.task_token_limit == 0)
        {
            return Ok(None);
        }
        let root_id = if task.parent_id.is_none() {
            Cow::Borrowed(task.id.as_str())
        } else {
            // UNION terminates on malformed cycles. No root means no permission to start.
            Cow::Owned(self.scalar::<String>(
                "WITH RECURSIVE ancestors(id,parent_id) AS (
                    SELECT id,parent_id FROM tasks WHERE id=?1
                    UNION SELECT t.id,t.parent_id FROM tasks t JOIN ancestors a ON t.id=a.parent_id
                ) SELECT id FROM ancestors WHERE parent_id IS NULL",
                [&task.id],
            )?)
        };
        let usage = (settings.task_token_limit > 0)
            .then(|| self.usage_with_subtasks(&root_id))
            .transpose()?;
        let sessions = if settings.task_session_limit == 0 {
            None
        } else {
            // The token report already counts every pi_session in this family.
            let used = match &usage {
                Some(report) => report.sessions.starts,
                None => self.scalar(
                    &format!(
                        "{TASK_FAMILY} SELECT count(*) FROM events WHERE kind='pi_session'
                        AND task_id IN (SELECT id FROM family)"
                    ),
                    [root_id.as_ref()],
                )?,
            };
            Some(Quota {
                used,
                limit: settings.task_session_limit,
            })
        };
        let (tokens, token_admission) = if let Some(usage) = usage {
            let quota = Quota {
                used: usage.totals.total,
                limit: settings.task_token_limit,
            };
            let admission = TokenAdmission::from_usage(&usage.sessions, &quota);
            (Some(quota), Some(admission))
        } else {
            (None, None)
        };
        Ok(Some(TaskBudget {
            root_id,
            sessions,
            tokens,
            token_admission,
        }))
    }

    pub(crate) fn check_task_budget(&self, task: &Task, settings: &Settings) -> Result<()> {
        let Some(budget) = self.task_budget(task, settings)? else {
            return Ok(());
        };
        budget.check(None)?;
        Ok(())
    }

    // Prepare the actual budget readers without scanning history. This also
    // checks that SQLite can use the required partial index for these frames.
    pub(crate) fn check_usage_schema(&self) -> Result<()> {
        self.prepare(&session_query(""))?;
        self.prepare(&report_query(""))?;
        Ok(())
    }

    pub(crate) fn index_agent_usage(&self) -> Result<()> {
        self.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS pi_agent_usage ON events(
            task_id, run_id, {ASSISTANT} DESC, {STARTED} DESC, id, {AGENT}, {COUNTERS}, {DETAILS}, {SESSION}, {TOOL}) WHERE {USAGE_FRAMES}"
        ))?;
        Ok(())
    }

    /// Resolve a task prefix and read its usage in the same snapshot.
    pub fn task_with_usage(&self, id: &str) -> Result<(Task, UsageReport)> {
        let task = self.get(id)?;
        let usage = self.agent_usage(Some(&task.id))?;
        Ok((task, usage))
    }

    /// Reports every observed attempt in the requested scope across revisions and run statuses.
    pub fn agent_usage(&self, task_id: Option<&str>) -> Result<UsageReport> {
        let scope = if task_id.is_some() {
            "AND e.task_id=?1"
        } else {
            ""
        };
        self.scoped_usage(scope, task_id)
    }

    /// Include work spent on earlier decompositions after the parent was revised.
    pub fn usage_with_subtasks(&self, task_id: &str) -> Result<UsageReport> {
        self.scoped_usage(
            &format!("AND e.task_id IN ({TASK_FAMILY} SELECT id FROM family)"),
            Some(task_id),
        )
    }

    pub(crate) fn question_usage(&self, request_id: &str) -> Result<UsageTotals> {
        Ok(self
            .scoped_usage(
                "AND json_extract(e.data,'$.interaction_id')=?1",
                Some(request_id),
            )?
            .totals)
    }

    /// A scheduler run can start several analysts. Keep this report grouped by agent.
    pub(crate) fn task_role_costs(
        &self,
        task: &Task,
    ) -> Result<BTreeMap<String, (u64, UsageTotals)>> {
        let mut roles = BTreeMap::<String, (u64, UsageTotals)>::new();
        let mut pending = BTreeMap::<_, BTreeMap<String, HashSet<i64>>>::new();
        for (id, run, role) in self.rows(
            "SELECT id, run_id, coalesce(nullif(trim(json_extract(data,'$.role')),''),'unknown')
             FROM events WHERE task_id=?1 AND kind='pi_session'",
            [&task.id],
            |row| <(i64, Option<String>, String)>::try_from(row),
        )? {
            let role = crate::settings::agents::public_role(&role).to_owned();
            roles.entry(role.clone()).or_default().0 += 1;
            pending
                .entry(run)
                .or_default()
                .entry(role)
                .or_default()
                .insert(id);
        }
        let usage = self.collect_usage(
            "AND e.task_id=?1",
            Some(&task.id),
            |run, role, started, id| {
                if let Some(left) = pending.get_mut(run).and_then(|roles| roles.get_mut(role)) {
                    if started {
                        // The unanswered run/role pair already contributed a gap below.
                        left.clear();
                    } else if let Some(id) = id {
                        left.remove(&id);
                    }
                }
            },
        )?;
        for agent in usage.by_agent {
            roles.entry(agent.role).or_default().1.merge(&agent.tokens);
        }
        for (role, left) in pending.into_values().flatten() {
            if !left.is_empty() {
                roles.entry(role).or_default().1.unreported_runs += 1;
            }
        }
        Ok(roles)
    }

    fn scoped_usage(&self, scope: &str, key: Option<&str>) -> Result<UsageReport> {
        self.collect_usage(scope, key, |_, _, _, _| {})
    }

    fn collect_usage(
        &self,
        scope: &str,
        key: Option<&str>,
        mut observe_main: impl FnMut(&Option<String>, &str, bool, Option<i64>),
    ) -> Result<UsageReport> {
        let mut sessions = sessions::Sessions::load(self, scope, key)?;
        let mut report = UsageReport::default();
        let mut agents = BTreeMap::<_, UsageTotals>::new();
        let mut stmt = self.prepare(&report_query(scope))?;
        let mut rows = stmt.query(params_from_iter(key))?;
        let mut previous_run = None;
        let mut seen_roles = HashSet::new();
        while let Some(row) = rows.next()? {
            let run: (Option<String>, Option<String>) = (row.get("task_id")?, row.get("run_id")?);
            let started = row.get::<_, bool>("started")?;
            let main_model = started || row.get::<_, bool>("assistant")?;
            let agent = agent_key(row, main_model)?;
            if let Some(tool) = row.get::<_, Option<String>>("tool")? {
                let [name, failed, status]: [Value; 3] = serde_json::from_str(&tool)?;
                sessions.tool(
                    &agent.0,
                    row,
                    name == "inspect_candidate",
                    failed == true || failed == 1,
                    status.as_str(),
                )?;
                continue;
            }
            // Assistant messages sort before starts. A sibling's answer cannot cover
            // a missing response from a different role sharing the same scheduler run.
            if previous_run.as_ref() != Some(&run) {
                seen_roles.clear();
            }
            if main_model && !seen_roles.insert(agent.0.clone()) && started {
                continue;
            }
            let tokens = if started {
                UsageTotals {
                    unreported_runs: 1,
                    ..UsageTotals::default()
                }
            } else {
                let mut tokens = UsageTotals::from_receipt(serde_json::from_str(
                    row.get_ref("counters")?.as_str()?,
                )?);
                let [reasoning, native, amount, currency, version]: [Value; 5] =
                    serde_json::from_str(row.get_ref("details")?.as_str()?)?;
                tokens.reasoning = reasoning.as_u64().or_else(|| native.as_u64());
                // Synthetic abort frames can contain both zero counters and a zero price.
                if tokens.reported_messages > 0 || amount.as_f64() != Some(0.) {
                    tokens.cost = CostTotals::receipt(&amount, &currency, &version);
                }
                tokens
            };
            let start = sessions.trace(&run, &agent.0, row, &tokens)?;
            if main_model {
                observe_main(&run.1, &agent.0, started, start);
            }
            agents.entry(agent).or_default().merge(&tokens);
            match &run.0 {
                Some(id) => report.by_task.entry(id.clone()).or_default().merge(&tokens),
                None => report.unassigned.merge(&tokens),
            }
            report.totals.merge(&tokens);
            previous_run = Some(run);
        }
        report.sessions = sessions.finish();
        report.by_agent = agents
            .into_iter()
            .map(|((role, model, thinking), tokens)| AgentUsage {
                role,
                model,
                thinking,
                tokens,
            })
            .collect();
        Ok(report)
    }
}

#[cfg(test)]
mod regressions;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::spec_from_text;
    use crate::store::{Store, Task};
    use rusqlite::params;
    use serde_json::json;

    fn task(db: &Db<'_>) -> Result<Task> {
        db.add_local(&spec_from_text("Fix the queue.")?, Value::Null)
    }

    fn message(usage: Value) -> Value {
        json!({"type":"message_end", "message":{"role":"assistant", "usage":usage}})
    }

    #[test]
    fn first_requests_and_tools_are_counted_per_start_without_inflating_usage() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = task(db)?;
            for (kind, chars) in [("initial", 100), ("resume", 20)] {
                db.event("pi_session", json!({"session_id":"s", "role":"critic",
                    "event_kind":kind, "policy_digest":"policy", "input_chars":chars}),
                    Some(&task), Some("run"))?;
                for mut frame in [
                    json!({"type":"tool_execution_end","toolName":"inspect_candidate","isError":true}),
                    json!({"type":"tool_execution_end","toolName":"approve_review","business_status":if kind=="initial" {"pending"}else{"recorded"},"isError":false}),
                    message(json!({"input":2,"output":1,"cacheRead":6,"cacheWrite":2})),
                    message(json!({"input":1,"output":1,"cacheRead":99,"cacheWrite":0})),
                ] {
                    frame["loop_session_id"] = json!("s");
                    frame["loop_session_role"] = json!("critic");
                    db.event("pi_trace", frame, Some(&task), Some("run"))?;
                }
            }
            let report = db.agent_usage(Some(&task.id))?;
            assert_eq!(report.totals.reported_messages, 4);
            assert_eq!(report.totals.unreported_messages, 0);
            let row = &report.sessions.by_role[0];
            assert_eq!(row.first_request_tokens.reported_messages, 2);
            assert_eq!(row.first_request_cache_hit_rate, Some(0.6));
            assert_eq!((row.tool_calls, row.tool_errors, row.preflight_calls), (4, 2, 2));
            assert_eq!((row.pending_decisions,row.recorded_decisions),(1,1));
            assert_eq!((row.input_chars, row.input_reports), (Some(120), 2));
            assert_eq!(row.event_kinds["resume"], 1);
            assert_eq!(row.policy_digests["policy"], 2);
            Ok(())
        })
    }

    #[test]
    fn session_starts_and_cache_hits_follow_participants_across_phases() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = task(db)?;
            for (phase, role, file, input, read) in [
                ("brainstorm_overall", "research_lead", "a", 1, 5),
                ("brainstorm_synthesize", "research_lead", "a", 5, 10),
                ("brainstorm_synthesize", "research_lead", "b", 0, 0),
                ("brainstorm_verify", "verifier", "c", 0, 0),
            ] {
                let start = json!({"phase":phase, "role":role, "role_id":role,
                    "session_role":role, "session_id":"reused", "session_file":file});
                let mut frame = message(json!({"input":input,"output":500,"cacheRead":read,
                    "cacheWrite":if role == "verifier" {0} else {3}}));
                frame["loop_role"] = json!(role);
                frame["loop_session_id"] = start["session_id"].clone();
                frame["loop_session_role"] = json!(role);
                frame["loop_phase"] = json!(phase);
                db.event("pi_session", start, Some(&task), Some("run"))?;
                db.event("pi_trace", frame, Some(&task), Some("run"))?;
            }
            let sessions = db.agent_usage(Some(&task.id))?.sessions;
            assert_eq!((sessions.starts, sessions.physical_sessions), (4, 3));
            assert_eq!(sessions.reported_starts, 4);
            assert_eq!(sessions.by_role.len(), 2);
            let lead = &sessions.by_role[0];
            assert_eq!(lead.role, "research_lead");
            assert_eq!((lead.starts, lead.physical_sessions), (3, 2));
            assert_eq!(lead.phases, ["brainstorm_overall", "brainstorm_synthesize"]);
            assert_eq!(lead.cache_hit_rate, Some(0.5));
            assert_eq!(sessions.by_role[1].cache_hit_rate, None);
            Ok(())
        })
    }

    #[test]
    fn failed_superseded_and_retried_runs_survive_reopen() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        let task = store.write(|db| {
            let task = task(db)?;
            let run = db.start(&task)?;
            let failed = json!({"type":"message_end", "loop_role":"plan", "message":{
                "role":"assistant", "provider":"historic", "model":"alias", "stopReason":"error",
                "usage":{"input":10,"output":3,"cacheRead":50,"cacheWrite":5,"totalTokens":80,
                         "reasoning":2,"cacheWrite1h":5,"cost":{"total":0.03}}}});
            let mut retry = failed.clone();
            retry["message"]["usage"] = json!({"input":1,"output":1,"cacheRead":0,"cacheWrite":0});
            for frame in [
                json!({"type":"agent_start","loop_role":"plan"}), failed.clone(),
                json!({"type":"turn_end", "message":failed["message"]}),
                json!({"type":"agent_end", "messages":[failed["message"]], "willRetry":true}),
                json!({"type":"agent_start","loop_role":"plan"}), retry,
                json!({"type":"message_update", "usage":{"totalTokens":500}}),
                json!({"type":"message_end", "message":{"role":"toolResult","content":[]}}),
            ] {
                db.event("pi_trace", frame, Some(&task), Some(&run))?;
            }
            let task = db.transition(&task, "plan", "action_failed", Value::Null, Value::Null, Some(&run), 0)?;
            let abandoned = db.start(&task)?;
            let mut late = failed;
            late["message"]["usage"] = json!({"input":2,"output":4,"cacheRead":1,"cacheWrite":0});
            db.abandon(&abandoned)?;
            db.event("pi_trace", late, Some(&task), Some(&abandoned))?;
            let revised = db.revise(&task, &spec_from_text("Repair the replacement.")?, None)?;
            let run = db.start(&revised)?;
            let current = json!({"type":"message_end", "loop_role":"implement", "loop_model":"default/model",
                "loop_thinking":"low", "message":{"role":"assistant","provider":"actual","model":"alias",
                "responseModel":"actual/v2", "thinkingLevel":"high", "usage":{"totalTokens":9}}});
            db.event("pi_trace", current.clone(), Some(&revised), Some(&run))?;
            db.transition(&revised, "check", "plan_frozen", Value::Null, current, Some(&run), 0)
        })?;
        let old = store.read(|db| db.agent_usage(Some(&task.id)))?;
        let reopened = Store::open(&store.directory)?;
        reopened.read(|db| {
            let report = db.agent_usage(None)?;
            assert_eq!(old, report);
            assert_eq!(db.agent_usage(Some(&task.id))?, report);
            assert_eq!(
                report.totals,
                UsageTotals {
                    input: 13,
                    output: 8,
                    cache_read: 51,
                    cache_write: 5,
                    total: 98,
                    peak_request_tokens: Some(80),
                    reasoning: Some(2),
                    cost: CostTotals {
                        reported_messages: 1,
                        unreported_messages: 3,
                        known: vec![ReportedCost {
                            currency: None,
                            rate_version: None,
                            amount: serde_json::Number::from_f64(0.03)
                        }],
                    },
                    reported_messages: 4,
                    partial_messages: 1,
                    ..UsageTotals::default()
                }
            );
            assert_eq!(report.by_task[&task.id], report.totals);
            assert_eq!(report.unassigned, UsageTotals::default());
            assert_eq!(report.by_agent.len(), 2);
            let (current, historic) = (&report.by_agent[0], &report.by_agent[1]);
            assert_eq!(
                (
                    current.role.as_str(),
                    current.model.as_deref(),
                    current.thinking.as_deref(),
                    current.tokens.total
                ),
                ("implement", Some("actual/v2"), Some("high"), 9)
            );
            assert_eq!(
                (
                    historic.role.as_str(),
                    historic.model.as_deref(),
                    historic.thinking.as_deref(),
                    historic.tokens.total
                ),
                ("task_planner", Some("historic/alias"), None, 89)
            );
            Ok(())
        })?;
        assert_eq!(
            Store::open(&store.directory)?.read(|db| db.agent_usage(None))?,
            old
        );
        Ok(())
    }

    #[test]
    fn missing_partial_and_explicit_zero_receipts_are_distinct() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = task(db)?;
            assert_eq!(db.agent_usage(Some(&task.id))?, UsageReport::default());
            let send = |run: &str, frame| db.event("pi_trace", frame, Some(&task), Some(run));
            for kind in ["loop_prompt_sent", "agent_start", "agent_start"] {
                send("no-response", json!({"type":kind, "loop_role":"review", "loop_model":"p/sent", "loop_thinking":"off"}))?;
            }
            send("no-response", json!({"type":"message_end","message":{"role":"user","usage":{"totalTokens":99}}}))?;
            send("missing-role", json!({"type":"agent_start"}))?;
            send("partial", json!({"type":"agent_start"}))?;
            let frames = [
                json!({"type":"message_end","message":{"role":"assistant","stopReason":"error"}}),
                message(json!({"cost":{"total":1}, "reasoning":7, "cacheWrite1h":2})),
                // Pi also emits this placeholder on provider errors and aborted requests.
                message(json!({"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0})),
                message(json!({"input":11,"output":"2","cacheRead":1,"cacheWrite":false})),
                message(json!({"totalTokens":0})),
                message(json!({"totalTokens":9})),
                message(json!({"input":0,"output":0,"cacheRead":0,"cacheWrite":0})),
            ];
            for frame in frames { send("partial", frame)?; }
            let report = db.agent_usage(Some(&task.id))?;
            assert_eq!(report.totals, UsageTotals {input:11, cache_read:1, total:21, reported_messages:4,
                partial_messages:3, unreported_messages:3, unreported_runs:2, reasoning:Some(7), peak_request_tokens:Some(12),
                cost: CostTotals { reported_messages:1, unreported_messages:6,
                    known: vec![ReportedCost { currency: None, rate_version: None, amount: serde_json::Number::from_f64(1.0) }] },
                ..UsageTotals::default()});
            let review = report.by_agent.iter().find(|a| a.role=="review").unwrap();
            assert_eq!((review.model.as_deref(), review.thinking.as_deref()), (Some("p/sent"), Some("off")));
            assert_eq!(review.tokens, UsageTotals {unreported_runs:1, ..UsageTotals::default()});
            Ok(())
        })
    }

    #[test]
    fn compaction_and_metered_tools_have_their_own_receipts_and_model_identity() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = task(db)?;
            let send = |run: &str, mut frame: Value| {
                frame["loop_role"] = json!("review");
                frame["loop_model"] = json!("main/model");
                frame["loop_thinking"] = json!("low");
                db.event("pi_trace", frame, Some(&task), Some(run))
            };
            let main = message(json!({"input":4,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":5}));
            let tool = json!({"role":"toolResult", "toolName":"nested", "content":[], "usage":{
                "input":2,"output":3,"cacheRead":7,"cacheWrite":1,"totalTokens":13}});
            let result = json!({"tokensBefore":40000,"estimatedTokensAfter":9000,"usage":{"totalTokens":17}});
            for frame in [
                json!({"type":"loop_prompt_sent"}), main.clone(),
                json!({"type":"message_end", "message":tool}),
                json!({"type":"compaction_start", "reason":"overflow"}),
                json!({"type":"compaction_end", "reason":"overflow", "result":result, "aborted":false}),
                json!({"type":"turn_end", "message":main["message"], "toolResults":[tool]}),
                json!({"type":"agent_end", "messages":[main["message"],tool]}),
                json!({"type":"tool_execution_end", "result":tool}),
                json!({"type":"response", "command":"get_session_stats", "data":{"tokens":{"total":350}}}),
                json!({"type":"message_end", "message":{"role":"toolResult", "usage":{}}}),
                json!({"type":"message_end", "message":{"role":"toolResult", "usage":null}}),
            ] { send("complete", frame)?; }
            send("no-assistant", json!({"type":"loop_prompt_sent"}))?;
            send("no-assistant", json!({"type":"compaction_end", "aborted":true}))?;
            send("no-assistant", json!({"type":"compaction_end", "result":{"usage":{
                "input":2,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":3}}}))?;
            let report = db.agent_usage(Some(&task.id))?;
            assert_eq!(report.totals, UsageTotals {input:8,output:5,cache_read:7,cache_write:1,total:38,
                reported_messages:4,partial_messages:1,unreported_messages:1,unreported_runs:1,
                peak_request_tokens:Some(17),reasoning:None,cost:CostTotals{unreported_messages:5,..Default::default()}});
            assert_eq!(report.by_agent.len(), 2);
            let (auxiliary, main) = (&report.by_agent[0], &report.by_agent[1]);
            assert_eq!((auxiliary.role.as_str(), auxiliary.model.as_deref(), auxiliary.thinking.as_deref()), ("review", None, None));
            assert_eq!((auxiliary.tokens.total, auxiliary.tokens.unreported_messages), (33, 1));
            assert_eq!((main.model.as_deref(), main.thinking.as_deref()), (Some("main/model"), Some("low")));
            assert_eq!((main.tokens.total, main.tokens.unreported_runs), (5, 1));
            Ok(())
        })
    }

    #[test]
    fn scout_attribution_follows_committed_event_ownership() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        let existing = store.write(|db| {
            let existing = task(db)?;
            db.event(
                "pi_trace",
                message(json!({"totalTokens":20})),
                Some(&existing),
                Some("work"),
            )?;
            let mut proposal = message(json!({"totalTokens":7}));
            proposal["loop_role"] = json!("scout");
            db.event("pi_trace", proposal, None, Some("proposal"))?;
            db.event(
                "pi_trace",
                message(json!({"totalTokens":5})),
                None,
                Some("historical-scout"),
            )?;
            db.event(
                "pi_trace",
                json!({"type":"loop_session_start"}),
                None,
                Some("interrupted-scout"),
            )?;
            db.event(
                "reproduced_defect",
                json!({"model":"shared/model"}),
                Some(&existing),
                None,
            )?;
            Ok(existing)
        })?;
        let before = store.read(|db| db.agent_usage(None))?;
        assert_eq!(before.unassigned.total, 12);
        assert_eq!(before.unassigned.unreported_runs, 1);
        let accept = |db: &Db<'_>| -> Result<Task> {
            let (task, _) = db.add(
                &spec_from_text("Fix the discovered issue.")?,
                "scout",
                None,
                None,
                Some("fingerprint"),
                json!({"agent_workflow": crate::workflow::builtin(crate::store::TaskMode::Development)?}),
            )?;
            db.execute("UPDATE events SET task_id=?1,revision=?2 WHERE run_id='proposal' AND kind='pi_trace' AND task_id IS NULL",
                params![task.id,task.revision])?;
            Ok(task)
        };
        let rolled_back: Result<()> = store.write(|db| {
            accept(db)?;
            anyhow::bail!("interrupted")
        });
        assert!(rolled_back.is_err());
        assert_eq!(store.read(|db| db.agent_usage(None))?, before);
        let accepted = store.write(accept)?;
        store.read(|db| {
            let project = db.agent_usage(None)?;
            assert_eq!(project.totals, before.totals);
            assert_eq!(project.by_agent, before.by_agent);
            assert_eq!(project.by_task.len(), 2);
            assert_eq!(project.by_task[&existing.id].total, 20);
            assert_eq!(project.by_task[&accepted.id].total, 7);
            assert_eq!(
                project.unassigned,
                UsageTotals {
                    total: 5,
                    peak_request_tokens: Some(5),
                    cost: CostTotals {
                        unreported_messages: 1,
                        ..Default::default()
                    },
                    reported_messages: 1,
                    partial_messages: 1,
                    unreported_runs: 1,
                    ..UsageTotals::default()
                }
            );
            let mut assigned = project.unassigned.clone();
            for task in project.by_task.values() {
                assigned.merge(task);
            }
            assert_eq!(assigned, project.totals);
            let mut per_agent = UsageTotals::default();
            for agent in &project.by_agent {
                per_agent.merge(&agent.tokens);
            }
            assert_eq!(per_agent, project.totals);
            let selected = db.agent_usage(Some(&accepted.id))?;
            assert_eq!(selected.totals, project.by_task[&accepted.id]);
            assert_eq!(selected.by_task.len(), 1);
            assert_eq!(selected.by_agent[0].role, "scout");
            assert_eq!(selected.unassigned, UsageTotals::default());
            Ok(())
        })
    }

    #[test]
    fn project_and_task_refresh_read_the_index_without_opening_event_payloads() -> Result<()> {
        let (_directory, store) = crate::test_support::store()?;
        let task_id = store.write(|db| {
            let task = task(db)?;
            let mut frame = message(json!({"totalTokens":2}));
            frame["message"]["content"] = json!([{"type":"text","text":"x".repeat(256 * 1024)}]);
            db.event("pi_trace", frame, Some(&task), Some("one"))?;
            db.execute_batch("ANALYZE")?;
            Ok(task.id)
        })?;
        store.read(|db| {
            let events: i64 = db.scalar(
                "SELECT rootpage FROM sqlite_schema WHERE type='table' AND name='events'",
                [],
            )?;
            for task in [None, Some(task_id.as_str())] {
                assert_eq!(db.agent_usage(task)?.totals.total, 2);
                let sql = report_query(if task.is_some() {
                    "AND e.task_id=?1"
                } else {
                    ""
                });
                let plan = db
                    .rows(
                        &format!("EXPLAIN QUERY PLAN {sql}"),
                        params_from_iter(task),
                        |row| row.get::<_, String>(3),
                    )?
                    .join("\n");
                assert!(plan.contains("pi_agent_usage"), "{plan}");
                assert!(task.is_none() || plan.contains("(task_id=?)"), "{plan}");
                // SQLite can select an expression index for ordering and still reload the table
                // to evaluate SELECT expressions. Its bytecode distinguishes an actual table read.
                let ops: Vec<(String, i64, i64)> =
                    db.rows(&format!("EXPLAIN {sql}"), params_from_iter(task), |row| {
                        Ok((row.get(1)?, row.get(2)?, row.get(3)?))
                    })?;
                for (op, cursor, root) in &ops {
                    if op == "OpenRead" && *root == events {
                        assert!(
                            !ops.iter()
                                .any(|(op, from, _)| op == "Column" && from == cursor),
                            "{plan}"
                        );
                    }
                }
            }
            Ok(())
        })
    }
}
