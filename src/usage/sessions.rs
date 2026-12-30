//! Session starts and token receipts have different cardinalities. Count them separately.
use super::*;
use crate::pi::sessions::session_role;

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct SessionUsage {
    pub starts: u64,
    pub reported_starts: u64,
    pub unreported_starts: u64,
    pub pending_starts: u64,
    pub physical_sessions: usize,
    pub by_role: Vec<RoleUsage>,
    // Event IDs identify individual starts, even when a recording is resumed.
    #[serde(skip)]
    pub(crate) by_task: BTreeMap<String, Vec<SessionStart>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionStart {
    pub id: i64,
    pub revision: Option<i64>,
    pub version: Option<i64>,
    pub role: String,
    pub phase: String,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub(super) reserved_tokens: Option<u64>,
    pub tokens: UsageTotals,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct RoleUsage {
    pub role: String,
    pub starts: u64,
    /// Starts with at least one attributable assistant token receipt (including explicit zero).
    pub reported_starts: u64,
    /// Starts without an attributable assistant token receipt.
    pub unreported_starts: u64,
    /// Stable pi_session event IDs; a resumed recording may have several starts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreported_start_ids: Vec<i64>,
    /// Still awaiting the first assistant response in a running scheduler run.
    pub pending_starts: u64,
    pub physical_sessions: usize,
    pub phases: Vec<String>,
    pub tokens: UsageTotals,
    pub cache_hit_rate: Option<f64>,
    /// First assistant receipt per attributable start, including missing usage.
    pub first_request_tokens: UsageTotals,
    pub first_request_cache_hit_rate: Option<f64>,
    pub input_chars: Option<u64>,
    pub input_reports: u64,
    pub event_kinds: BTreeMap<String, u64>,
    pub policy_digests: BTreeMap<String, u64>,
    pub tool_calls: u64,
    pub tool_errors: u64,
    pub preflight_calls: u64,
    pub pending_decisions: u64,
    pub duplicate_decisions: u64,
    pub recorded_decisions: u64,
}

impl RoleUsage {
    pub(crate) fn label(&self) -> String {
        let rate = self
            .cache_hit_rate
            .map_or_else(|| "未知".into(), |n| format!("{:.1}%", 100.0 * n));
        let first = self
            .first_request_cache_hit_rate
            .map_or_else(|| "未知".into(), |n| format!("{:.1}%", 100.0 * n));
        format!(
            "{} · 启动 {} 次（已上报 {}，缺报 {}，等回执 {}） · {} 个物理会话 · 缓存命中率 {rate} · 首请求 {first} · 工具错误 {}/{} · 预检 {} 次 · 复核工具待补 {}，重复 {}，已登记 {}",
            self.role,
            self.starts,
            self.reported_starts,
            self.unreported_starts,
            self.pending_starts,
            self.physical_sessions,
            self.tool_errors,
            self.tool_calls,
            self.preflight_calls,
            self.pending_decisions,
            self.duplicate_decisions,
            self.recorded_decisions
        )
    }
}

#[derive(Default)]
struct Starts {
    running: bool,
    by_session: BTreeMap<String, Vec<(i64, String)>>,
    by_role: BTreeMap<String, Vec<i64>>,
}

#[derive(Default)]
pub(super) struct Sessions {
    starts: BTreeMap<(Option<String>, Option<String>), Starts>,
    by_task: BTreeMap<String, Vec<SessionStart>>,
    roles: BTreeMap<String, RoleUsage>,
    first_requests: HashSet<i64>,
    reported: HashSet<i64>,
    physical: HashSet<(Option<String>, String, String)>,
}

impl Sessions {
    pub(super) fn load(db: &Db<'_>, scope: &str, key: Option<&str>) -> Result<Self> {
        let mut sessions = Self::default();
        let mut stmt = db.prepare(&session_query(scope))?;
        let mut rows = stmt.query(params_from_iter(key))?;
        while let Some(row) = rows.next()? {
            let data: Value = row.get(3)?;
            let task: Option<String> = row.get(1)?;
            let role = session_role(&data);
            let starts = sessions
                .starts
                .entry((task.clone(), row.get(2)?))
                .or_default();
            starts.running = row.get(5)?;
            let id = row.get::<_, i64>(0)?;
            starts.by_role.entry(role.clone()).or_default().push(id);
            if let Some(session) = text(&data["session_id"]) {
                starts
                    .by_session
                    .entry(session.to_owned())
                    .or_default()
                    .push((id, role.clone()));
            }
            if let Some(task_id) = &task {
                sessions
                    .by_task
                    .entry(task_id.clone())
                    .or_default()
                    .push(SessionStart {
                        id,
                        revision: row.get(4)?,
                        version: data["version"].as_i64(),
                        role: text(&data["role_id"])
                            .map(crate::settings::agents::public_role_id)
                            .unwrap_or_else(|| role.clone()),
                        phase: text(&data["phase"]).unwrap_or_default().to_owned(),
                        model: text(&data["model"]).map(str::to_owned),
                        thinking: text(&data["thinking"]).map(str::to_owned),
                        reserved_tokens: data["reserved_tokens"]
                            .as_u64()
                            .filter(|_| starts.running),
                        tokens: UsageTotals::default(),
                    });
            }
            let physical = if let Some(file) = text(&data["session_file"]) {
                format!("file:{file}")
            } else if let Some(id) = text(&data["session_id"]) {
                format!("id:{id}")
            } else {
                format!("event:{}", row.get::<_, i64>(0)?)
            };
            let fresh = sessions.physical.insert((task, role.clone(), physical));
            let entry = sessions.role(role, text(&data["phase"]));
            entry.starts += 1;
            entry.physical_sessions += usize::from(fresh);
            if let Some(chars) = data["input_chars"].as_u64() {
                entry.input_chars =
                    Some(entry.input_chars.unwrap_or_default().saturating_add(chars));
                entry.input_reports += 1;
            }
            if let Some(kind) = text(&data["event_kind"]) {
                *entry.event_kinds.entry(kind.to_owned()).or_default() += 1;
            }
            if let Some(digest) = text(&data["policy_digest"]) {
                *entry.policy_digests.entry(digest.to_owned()).or_default() += 1;
            }
        }
        Ok(sessions)
    }

    fn role(&mut self, role: String, phase: Option<&str>) -> &mut RoleUsage {
        let entry = self.roles.entry(role.clone()).or_insert_with(|| RoleUsage {
            role,
            ..Default::default()
        });
        if let Some(phase) = phase
            && !entry.phases.iter().any(|s| s == phase)
        {
            entry.phases.push(phase.to_owned());
        }
        entry
    }

    fn identity(agent: &str, row: &Row<'_>) -> Result<(String, Value, Value)> {
        let [role, phase, session]: [Value; 3] =
            serde_json::from_str(row.get_ref("session")?.as_str()?)?;
        let role = crate::settings::agents::public_role_id(text(&role).unwrap_or(agent));
        Ok((role, phase, session))
    }

    pub(super) fn tool(
        &mut self,
        agent: &str,
        row: &Row<'_>,
        preflight: bool,
        failed: bool,
        status: Option<&str>,
    ) -> Result<()> {
        let (role, phase, _) = Self::identity(agent, row)?;
        let usage = self.role(role, text(&phase));
        usage.tool_calls += 1;
        usage.tool_errors += u64::from(failed);
        usage.preflight_calls += u64::from(preflight);
        if !failed {
            match status {
                Some("pending") => usage.pending_decisions += 1,
                Some("duplicate") => usage.duplicate_decisions += 1,
                Some("recorded") => usage.recorded_decisions += 1,
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn trace(
        &mut self,
        run: &(Option<String>, Option<String>),
        agent: &str,
        row: &Row<'_>,
        tokens: &UsageTotals,
    ) -> Result<Option<i64>> {
        let (role, phase, session) = Self::identity(agent, row)?;
        let trace = row.get::<_, i64>("trace_id")?;
        let start = text(&session)
            .and_then(|session| self.starts.get(run)?.by_session.get(session))
            .and_then(|ids| {
                let end = ids.partition_point(|(id, _)| *id < trace);
                ids[..end].last()
            })
            .filter(|(_, owner)| owner == &role)
            .map(|(id, _)| *id);
        let assistant = row.get::<_, bool>("assistant")?;
        let mut first = false;
        if let Some(id) = start {
            if let Some(attempts) = run.0.as_ref().and_then(|task| self.by_task.get_mut(task))
                && let Ok(index) = attempts.binary_search_by_key(&id, |start| start.id)
            {
                attempts[index].tokens.merge(tokens);
                if assistant {
                    attempts[index].reserved_tokens = None;
                }
            }
            // An auxiliary receipt cannot stand in for a missing assistant response.
            if assistant {
                first = self.first_requests.insert(id);
                if tokens.reported_messages > 0 {
                    self.reported.insert(id);
                }
            }
        }
        let usage = self.role(role, text(&phase));
        usage.tokens.merge(tokens);
        if first {
            usage.first_request_tokens.merge(tokens);
        }
        Ok(start)
    }

    pub(super) fn finish(mut self) -> SessionUsage {
        for starts in self.starts.into_values() {
            for (role, ids) in starts.by_role {
                let row = self.roles.get_mut(&role).expect("registered session role");
                for id in ids {
                    if self.reported.contains(&id) {
                        row.reported_starts += 1;
                    } else if starts.running && !self.first_requests.contains(&id) {
                        row.pending_starts += 1;
                    } else {
                        row.unreported_starts += 1;
                        row.unreported_start_ids.push(id);
                    }
                }
            }
        }
        let mut sessions = SessionUsage {
            by_task: self.by_task,
            ..Default::default()
        };
        for mut row in self.roles.into_values() {
            row.unreported_start_ids.sort_unstable();
            row.cache_hit_rate = row.tokens.cache_hit_rate();
            row.first_request_cache_hit_rate = row.first_request_tokens.cache_hit_rate();
            sessions.starts += row.starts;
            sessions.reported_starts += row.reported_starts;
            sessions.unreported_starts += row.unreported_starts;
            sessions.pending_starts += row.pending_starts;
            sessions.physical_sessions += row.physical_sessions;
            sessions.by_role.push(row);
        }
        sessions
    }
}
