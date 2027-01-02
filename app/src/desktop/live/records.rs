//! Read-only identities and relationships from the execution journal.
use crate::trace::Node;
use orbita_app::engine::Run;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Identity {
    pub session: String,
    execution: Option<std::sync::Arc<serde_json::Value>>,
    pub receipt: String,
    pub trigger: Option<String>,
    pub trigger_session: Option<String>,
    receipt_number: String,
    pub event: String,
    pub handler: String,
    pub target_name: Option<String>,
    pub review_result: Option<String>,
    pub asynchronous: bool,
    pub origin: String,
    pub call: String,
    pub parent_call: String,
    review_stage: String,
    engine_record: bool,
    reviewer: Option<String>,
}

impl Identity {
    pub fn execution(&self) -> &serde_json::Value {
        self.execution
            .as_deref()
            .unwrap_or(&serde_json::Value::Null)
    }

    pub fn thinking(&self) -> Option<&str> {
        self.execution()["thinking"]
            .as_str()
            .map(super::super::rules::thinking_label)
    }

    pub fn engine_review(&self) -> bool {
        self.engine_record && !self.review_stage.is_empty() && !self.receipt.is_empty()
    }

    pub fn plan_progress(&self) -> Option<(usize, usize)> {
        let todos = self.execution()["todos"]
            .as_array()
            .filter(|a| !a.is_empty())?;
        let done = todos.iter().filter(|t| t["status"] == "completed").count();
        Some((done, todos.len()))
    }

    pub fn context_fraction(&self) -> Option<f64> {
        let data = self.execution();
        let used = data["context_tokens"].as_u64()?;
        let window = data["context_window"].as_u64().filter(|&v| v > 0)?;
        Some(used as f64 / window as f64)
    }

    pub fn progress_fraction(&self, n: &Node) -> Option<f32> {
        let (done, total) = self.plan_progress()?;
        // Success fills the execution bar without rewriting the recorded checklist.
        Some(if n.status == "done" {
            1.
        } else {
            done as f32 / total as f32
        })
    }

    pub fn card_metrics(&self, print: bool) -> Option<(String, Option<String>)> {
        if self.session.is_empty() {
            return None;
        }
        let data = self.execution();
        if data["tokens"].as_u64().is_none()
            && data["cache_hit_rate"].as_f64().is_none()
            && data["context_tokens"].as_u64().is_none()
        {
            return Some(("用量未上报".into(), None));
        }
        let partial = data["partial"] == true;
        let tokens = data["tokens"]
            .as_u64()
            .filter(|&t| !partial || t > 0)
            .map(|t| {
                let count = format_count(t);
                if partial {
                    format!("已报 {count} tok")
                } else {
                    format!("{count} tok")
                }
            });
        let cache = data["cache_hit_rate"]
            .as_f64()
            .map(|rate| format!("缓存 {:.0}%", rate * 100.));
        let context = self
            .context_fraction()
            .map(|f| format!("上下文 {:.0}%", 100. * f))
            .or_else(|| {
                data["context_tokens"]
                    .as_u64()
                    .map(|used| format!("上下文 {}", format_count(used)))
            });
        if print {
            let mut values = [tokens, cache, context].into_iter().flatten();
            let first = values.next().unwrap_or_else(|| "用量未上报".into());
            let rest = values.collect::<Vec<_>>().join(" · ");
            return Some((first, (!rest.is_empty()).then_some(rest)));
        }
        let tokens = tokens.unwrap_or_else(|| "Token —".into());
        let cache = cache.unwrap_or_else(|| "缓存 —".into());
        let context = context.unwrap_or_else(|| "上下文 —".into());
        Some((tokens, Some(format!("{cache} · {context}"))))
    }

    pub fn metrics(&self) -> String {
        if self.session.is_empty() {
            return String::new();
        }
        let data = self.execution();
        let partial = data["partial"] == true;
        let mut parts = vec![];
        if let Some(tokens) = data["tokens"]
            .as_u64()
            .filter(|tokens| !partial || *tokens > 0)
        {
            parts.push(if partial {
                format!("已报告 Token {tokens}（统计不完整）")
            } else {
                format!("Token 合计 {tokens}")
            });
        } else if partial {
            parts.push("Token 用量统计不完整".into());
        } else {
            parts.push("Token 未上报".into());
        }
        for (label, key) in [("输入", "input"), ("输出", "output")] {
            if let Some(value) = data[key].as_u64().filter(|value| !partial || *value > 0) {
                parts.push(if partial {
                    format!("已报告{label} {value} Token")
                } else {
                    format!("{label} {value} Token")
                });
            }
        }
        for (label, key) in [("缓存读取", "cache_read"), ("缓存写入", "cache_write")] {
            if let Some(value) = data[key].as_u64().filter(|value| !partial || *value > 0) {
                parts.push(if partial {
                    format!("已报告{label} {value} Token")
                } else {
                    format!("{label} {value} Token")
                });
            }
        }
        if let Some(rate) = data["cache_hit_rate"].as_f64() {
            parts.push(format!("缓存命中率 {:.0}%", rate * 100.));
        } else if partial && data["tokens"].as_u64().is_some() {
            parts.push("缓存命中率统计不完整，暂不可用".into());
        } else {
            parts.push("缓存命中率未上报".into());
        }
        if let (Some(used), Some(window)) = (
            data["context_tokens"].as_u64(),
            data["context_window"].as_u64().filter(|&v| v > 0),
        ) {
            parts.push(format!(
                "上下文 {used} / {window} Token（{:.0}%）",
                100. * used as f64 / window as f64
            ));
        } else if let Some(used) = data["context_tokens"].as_u64() {
            parts.push(format!("上下文 {used} Token，窗口未上报"));
        } else {
            parts.push("上下文未上报".into());
        }
        parts.join(" · ")
    }
}

pub(super) fn plan_state(status: Option<&str>, ended: bool) -> &'static str {
    match (status, ended) {
        (Some("completed"), true) => "已完成",
        (Some("completed"), false) => "✓ 已完成",
        (Some("in_progress"), true) => "未完成（结束时进行中）",
        (Some("in_progress"), false) => "◉ 进行中",
        (Some("pending"), true) => "未完成（结束时待办）",
        (Some("pending"), false) => "○ 待办",
        _ => "状态未知",
    }
}

fn format_count(tokens: u64) -> String {
    if tokens >= 1000 {
        format!("{:.1}k", tokens as f64 / 1000.)
    } else {
        tokens.to_string()
    }
}

pub(super) fn status_icon_visible(n: &Node, ended: bool) -> bool {
    !ended
        || matches!(
            n.status.as_str(),
            "failed"
                | "timeout"
                | "cancelled"
                | "error"
                | "interrupted"
                | "stopped"
                | "stale"
                | "skipped"
                | "waiting"
        )
}

pub(super) struct Records {
    pub ids: Vec<Identity>,
    pub previous: Vec<Option<usize>>,
    pub next: Vec<Option<usize>>,
    pub parent: Vec<Option<usize>>,
    pub children: Vec<Vec<usize>>,
    pub reviews: usize,
    review_pending: bool,
    pub failures: Vec<usize>,
    pub recovered: Vec<usize>,
    pub start: i64,
    pub hook_events: HashMap<(i64, i64), usize>,
}
impl Records {
    pub fn new(
        run: &Run,
        nodes: &[Node],
        workflow: Option<&orbita_app::engine::workflows::Workflow>,
    ) -> Self {
        let final_reviewer = workflow.and_then(|w| w.final_reviewer());
        let mut entries = HashMap::new();
        // Node.event grants access to the completed document. Resolve the stable
        // creation ID separately so a running session never needs that grant.
        if run.context.links.iter().any(|l| l.record.is_some()) {
            for link in run.context.links.iter() {
                if let Some(event) = &link.record {
                    entries.insert((link.task.as_str(), event.id), (event, Some(link)));
                }
            }
        } else {
            let links: HashMap<_, _> = run.context.links.iter().map(|l| (l.event, l)).collect();
            for e in &run.events {
                entries.insert((run.id.as_str(), e.id), (e, links.get(&e.id).copied()));
            }
        }
        // The journal is paged. Number the complete execution projection,
        // including descendants, independently of the visible page.
        let mut hooks = Vec::new();
        let indices: HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.as_str(), i))
            .collect();
        let mut out = Self {
            ids: vec![],
            previous: vec![None; nodes.len()],
            next: vec![None; nodes.len()],
            parent: vec![],
            children: vec![vec![]; nodes.len()],
            reviews: 0,
            review_pending: false,
            failures: vec![],
            recovered: vec![],
            start: run
                .context
                .links
                .iter()
                .filter_map(|l| l.record.as_ref().map(|e| e.at))
                .chain(run.events.iter().map(|e| e.at))
                .min()
                .unwrap_or_default(),
            hook_events: HashMap::new(),
        };
        let mut attempts: HashMap<_, usize> = HashMap::new();
        for (i, n) in nodes.iter().enumerate() {
            let parent = n.parent.as_deref().and_then(|id| indices.get(id).copied());
            out.parent.push(parent);
            if let Some(j) = parent {
                out.children[j].push(i)
            }
            let source = n.id.rsplit_once(':').and_then(|(task, num)| {
                let id = num.parse::<i64>().ok()?;
                if let Some(original) = task.strip_suffix(":local")
                    && let Some(e) = run
                        .events
                        .get(usize::try_from(id).ok()?)
                        .filter(|e| e.id <= 0)
                {
                    return Some((original, e, None));
                }
                entries.get(&(task, id)).map(|&(e, l)| (task, e, l))
            });
            let mut identity = Identity {
                event: n.id.clone(),
                ..Default::default()
            };
            if let Some((task, e, link)) = source {
                identity.session = e.session.clone();
                identity.asynchronous = e.kind == "async";
                if n.kind == "tool" {
                    identity.call = e.call.clone();
                    identity.parent_call = link.map(|l| l.parent_call.clone()).unwrap_or_default();
                }
                if n.kind == "hook" {
                    identity.handler = e.tool.clone();
                    hooks.push((n.at, e.id, i));
                    if e.id > 0 {
                        out.hook_events.insert((e.revision, e.id), i);
                    }
                }
                if let Some(l) = link {
                    identity.execution = l.execution.clone();
                    identity.receipt = l.hook.clone();
                    identity.asynchronous |= l.asynchronous;
                    if !l.parent_task.is_empty() {
                        identity.origin = match l.parent_revision {
                            Some(rev) => format!("{} · 修订 {rev}", l.parent_task),
                            None => l.parent_task.clone(),
                        };
                    }
                    identity.review_stage = l.review_stage.clone();
                    identity.review_result = l.review_result.clone();
                    identity.engine_record = l.record.is_some();
                }
                if n.kind == "agent" {
                    // Reused role names and repeated titles are not retry evidence.
                    let scope = if let Some(l) =
                        link.filter(|l| !l.node.is_empty() && l.generation.is_some())
                    {
                        Some((l.node.as_str(), l.generation, ""))
                    } else if !e.session.is_empty() {
                        Some((e.session.as_str(), None, e.run_id.as_str()))
                    } else {
                        None
                    };
                    if let Some(scope) = scope
                        && let Some(old) =
                            attempts.insert((task, e.revision, scope, n.role.as_str()), i)
                        && nodes[old].attempt < n.attempt
                    {
                        out.next[old] = Some(i);
                        out.previous[i] = Some(old);
                    }
                }
            }
            out.ids.push(identity);
        }
        hooks.sort_unstable();
        for (k, (_, _, i)) in hooks.into_iter().enumerate() {
            out.ids[i].receipt_number = format!("H{:03}", k + 1);
        }
        out.bind_hook_events(run);
        // Only a bound reviewer activation and a positive settlement can count.
        // The first receipt can remain "waiting" after a later verified verdict.
        for (j, hook) in nodes.iter().enumerate().filter(|(_, n)| n.kind == "hook") {
            if let Some(e) = hook.event.and_then(|i| run.events.get(i)).filter(|e| {
                matches!(e.kind.as_str(), "workflow_hook" | "workflow_hook_result")
                    && !e.tool.is_empty()
            }) {
                if e.id > 0 {
                    out.hook_events.insert((e.revision, e.id), j);
                }
                out.ids[j].handler = e.tool.clone();
                if let Some((_, Some(link))) = entries.get(&(run.id.as_str(), e.id)) {
                    out.ids[j].asynchronous |= link.asynchronous;
                }
            }
            if let Some(target) = out.ids[j].handler.strip_prefix("agent:")
                && let Some(role) = workflow.and_then(|w| w.roles.iter().find(|r| r.id == target))
                && !role.name.is_empty()
            {
                out.ids[j].target_name = Some(role.name.clone());
            }
            let receipt = &out.ids[j];
            if receipt.receipt.is_empty() {
                continue;
            }
            let reviewer = if !receipt.review_stage.is_empty() {
                receipt.review_stage.strip_prefix("agent:")
            } else if !receipt.engine_record {
                receipt
                    .handler
                    .strip_prefix("agent:")
                    .filter(|id| Some(*id) == final_reviewer)
            } else {
                None
            };
            let Some(role) = reviewer.filter(|&role| !role.is_empty() && role != hook.role) else {
                continue;
            };
            let settled = out.children[j].iter().any(|&i| {
                nodes[i].kind == "agent"
                    && nodes[i].role == role
                    && nodes[i].status == "done"
                    && out.ids[i].receipt == receipt.receipt
                    && !out.ids[i].session.is_empty()
                    && out.ids[i].session != receipt.session
            });
            out.ids[j].reviewer = Some(role.to_owned());
            out.review_pending |= matches!(hook.status.as_str(), "waiting" | "running" | "queued");
            if hook.status == "done" && settled {
                out.reviews += 1;
            }
        }
        for (i, n) in nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| matches!(n.status.as_str(), "failed" | "timeout"))
        {
            if n.kind == "hook" && out.parent[i].is_some_and(|j| nodes[j].status == "failed") {
                continue;
            }
            let mut latest = i;
            while let Some(j) = out.next[latest] {
                latest = j;
            }
            if nodes[latest].status == "done" {
                out.recovered.push(i)
            } else if latest == i {
                out.failures.push(i)
            }
        }
        out
    }
    // Compact links are ordered by journal ID. An async registration can
    // absorb a later start, and a synchronous start can absorb a later
    // registration. Keep each attempt bound to its own child session.
    fn bind_hook_events(&mut self, run: &Run) {
        let mut current = HashMap::new();
        let mut starts = HashMap::new();
        let mut launches = std::collections::HashSet::new();
        let mut registrations = HashMap::new();
        let mut results = Vec::new();
        for link in run.context.links.iter() {
            let Some(e) = &link.record else { continue };
            let key = (link.task.as_str(), e.revision, link.hook.as_str());
            let attempt = (
                key,
                e.run_id.as_str(),
                e.session.as_str(),
                link.node.as_str(),
            );
            let event = (e.revision, e.id);
            let session = (link.task.as_str(), e.revision, e.session.as_str());
            match e.kind.as_str() {
                "pi_session" if !e.session.is_empty() => {
                    launches.insert(session);
                }
                "workflow_hook_result" if !link.hook.is_empty() => {
                    results.push(((key, e.tool.as_str()), event));
                }
                "workflow_hook" | "workflow_hook_agent_started" => {
                    if !link.hook.is_empty()
                        && let Some(&i) = self.hook_events.get(&event)
                    {
                        current.insert(key, i);
                    }
                    let Some(&i) = self.hook_events.get(&event).or_else(|| current.get(&key))
                    else {
                        continue;
                    };
                    let receipt = &mut self.ids[i];
                    if e.kind == "workflow_hook" {
                        receipt.trigger = Some(format!("{}:{}", link.task, e.id));
                        // Session history only accepts a launch at or before the anchor.
                        receipt.trigger_session =
                            launches.contains(&session).then(|| e.session.clone());
                        if link.status == "queued" && !link.hook.is_empty() {
                            registrations.insert((key, e.tool.as_str()), i);
                        }
                        receipt.handler = e.tool.clone();
                        receipt.asynchronous |= link.asynchronous;
                    } else if !e.session.is_empty()
                        && receipt.handler == e.tool
                        && !link.hook.is_empty()
                    {
                        starts.insert(attempt, i);
                    } else {
                        continue;
                    }
                    self.hook_events.insert(event, i);
                }
                "workflow_hook_agent_settled" | "workflow_hook_agent_fault" => {
                    if let Some(&i) = starts.get(&attempt) {
                        self.hook_events.insert(event, i);
                    }
                }
                _ => {}
            }
        }
        // A fast worker can finish before its registration commits. Descendant
        // receipts and old pages have no index in the root's visible journal.
        for (registration, event) in results {
            if let Some(&i) = registrations.get(&registration) {
                self.hook_events.insert(event, i);
            }
        }
    }

    pub fn review_summary(&self) -> Option<String> {
        match (self.reviews, self.review_pending) {
            (0, false) => None,
            (0, true) => Some("复核中".into()),
            (n, false) => Some(format!("{n} 组独立复核通过")),
            (n, true) => Some(format!("{n} 组独立复核通过 · 复核中")),
        }
    }

    pub fn id<'a>(&'a self, i: usize, n: &Node) -> &'a str {
        let m = &self.ids[i];
        if n.kind == "tool" && !m.call.is_empty() {
            &m.call
        } else if n.kind == "hook" {
            &m.receipt_number
        } else if n.kind == "agent" || n.status == "queued" {
            if m.session.is_empty() {
                "未启动"
            } else {
                &m.session
            }
        } else {
            &m.event
        }
    }
    pub fn hook_numbers(&self) -> HashMap<(i64, i64), String> {
        self.hook_events
            .iter()
            .map(|(&key, &i)| (key, self.ids[i].receipt_number.clone()))
            .collect()
    }

    pub fn hook_summary(&self, j: usize, nodes: &[Node]) -> String {
        let n = &nodes[j];
        let identity = &self.ids[j];
        let (stage, handler) = super::hook_labels(n, &n.role, identity);
        let mut lines = vec![
            format!(
                "{} · +{} · {stage}",
                self.id(j, n),
                super::stamp(n.at.saturating_sub(self.start))
            ),
            handler,
        ];
        let session = |i: usize| {
            format!(
                "{} · {}",
                super::compact_id(&self.ids[i].session),
                nodes[i].title
            )
        };
        if let Some(i) =
            self.parent[j].filter(|&i| nodes[i].kind == "agent" && !self.ids[i].session.is_empty())
        {
            lines.push(format!("来源 {}", session(i)));
        } else if let Some(source) = &identity.trigger_session {
            lines.push(format!("来源会话 {}", super::compact_id(source)));
        }
        for &i in &self.children[j] {
            if nodes[i].kind == "agent" && !self.ids[i].session.is_empty() {
                lines.push(format!("启动 {}", session(i)));
            }
        }
        let result = super::hook_result(n, identity);
        if !result.is_empty() {
            lines.push(super::caption(result, 90));
        }
        lines.join("\n")
    }

    pub fn downstream(&self, i: usize, nodes: &[Node]) -> Vec<usize> {
        let mut children = vec![];
        for &j in &self.children[i] {
            if nodes[j].kind == "hook" {
                children.extend(
                    self.children[j]
                        .iter()
                        .copied()
                        .filter(|&k| nodes[k].kind == "agent"),
                )
            } else if nodes[j].kind == "agent" {
                children.push(j)
            }
        }
        children.sort_by_key(|&j| nodes[j].at);
        children
    }
}
