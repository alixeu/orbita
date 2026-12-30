//! Standalone Markdown archives of a task and its descendants.
use std::collections::HashMap;
use std::io::{BufRead, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use tempfile::NamedTempFile;

use crate::pi::sessions::{Entry, dialogue_text, display_text, message_entries, sanitize};
use crate::store::{Db, Store, Task};

/// Export from any task entry point. Relative destinations resolve from the project root.
pub fn export_markdown(
    store: &Store,
    task_id: &str,
    root: &Path,
    output: Option<&Path>,
) -> Result<PathBuf> {
    let path = match output {
        Some(path) => root.join(path),
        None => {
            let id = store.get(task_id)?.id;
            root.join(format!(
                "orbita-{}-{}.md",
                &id[..8],
                chrono::Local::now().format("%Y%m%d-%H%M%S-%3f")
            ))
        }
    };
    task_markdown(store, task_id, &path)
        .with_context(|| format!("导出 Markdown 到 {}", path.display()))?;
    Ok(path)
}

/// Deliberately whitelist numeric and enum fields. A blacklist cannot predict
/// which task titles, file paths or ordinary prose are confidential.
pub fn summary_markdown(
    store: &Store,
    task_id: &str,
    root: &Path,
    output: Option<&Path>,
) -> Result<PathBuf> {
    let path = output
        .map(|p| root.join(p))
        .unwrap_or_else(|| root.join(format!("orbita-summary-{}.md", crate::id())));
    let mut file = NamedTempFile::new_in(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let (revision, state, starts, total) = store.read(|db| {
        let (task, usage) = db.task_with_usage(task_id)?;
        let state = match task.phase.as_str() {
            "done" => "已完成",
            "blocked" => "已阻塞",
            "cancelled" => "已取消",
            _ => "尚未完成",
        };
        let mut state = state.to_owned();
        if task.brainstorming_delivery() {
            let audit = crate::brainstorming::audit_view(db, &task)?;
            if audit["milestone"] == "reviewing" {
                state.push_str(" · reviewing");
            }
        }
        let observation = crate::brainstorming::observe(db, &task)?;
        for (key, label) in [
            ("delivered", "已交付"),
            ("approved", "已批准归档"),
            ("user_confirmed_apply", "已确认写入"),
            ("files_applied", "项目文件已落地"),
            ("discussion_posted", "讨论已同步"),
            ("pushed", "已推送"),
            ("merged", "已合并"),
            ("root_rejected", "根任务已终止"),
        ] {
            if observation["states"][key] == true {
                state.push_str(" · ");
                state.push_str(label);
            }
        }
        Ok((
            task.revision,
            state,
            usage.sessions.starts,
            usage.totals.total,
        ))
    })?;
    writeln!(
        file,
        "# 任务执行摘要\n\n- 修订版本 {revision}\n- 执行状态 {state}\n- 会话启动次数 {starts}\n- 已上报 Token（含缓存） {total}\n\n省略任务内容、路径和会话。执行完成不代表已经批准或发布。"
    )?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&path)?;
    Ok(path)
}

/// Write a standalone Markdown file, preserving any existing destination.
pub fn task_markdown(store: &Store, task_id: &str, output: &Path) -> Result<()> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = NamedTempFile::new_in(parent).context("Creating Markdown archive")?;
    store.read(|db| {
        let root = db.get(task_id)?;
        let tasks = db.rows(
            "WITH RECURSIVE family(id) AS (
                SELECT ?1 UNION SELECT t.id FROM tasks t JOIN family f ON t.parent_id=f.id
            ) SELECT t.* FROM tasks t JOIN family f ON t.id=f.id
            ORDER BY t.id<>?1,t.created_at,t.rowid",
            [&root.id],
            Task::from_row,
        )?;
        let mut out = BufWriter::new(&mut file);
        writeln!(out, "# {}\n", title(&root))?;
        if tasks.len() > 1 {
            if root.mode.is_development() {
                writeln!(out, "### Task archive including earlier plans\n")?;
            }
            for task in &tasks {
                writeln!(out, "- {} · {} · {}", task.id, task.phase, title(task))?;
            }
            writeln!(out)?;
        }
        // Keep every task's overview and deliverables ahead of long recordings.
        let mut summaries = Vec::with_capacity(tasks.len());
        for task in &tasks {
            summaries.push(write_task(&mut out, db, task, store)?);
        }
        for task in &tasks {
            write_sessions(&mut out, db, task, store)?;
        }
        for (task, summary) in tasks.iter().zip(summaries) {
            write_records(&mut out, db, task, summary)?;
        }
        out.flush()?;
        Ok(())
    })?;
    file.as_file().sync_all()?;
    file.persist_noclobber(output)
        .with_context(|| format!("Saving Markdown archive to {}", output.display()))?;
    Ok(())
}

fn title(task: &Task) -> String {
    inline(task.spec["title"].as_str().unwrap_or(&task.id))
}

// Keep metadata on one line. Quoted content belongs in fenced blocks.
fn inline(text: &str) -> String {
    display_text(text)
        .replace(['\r', '\n'], " ")
        .replace('<', "\\<")
}

// A recorded prompt or document may itself contain Markdown fences.
fn block(out: &mut impl Write, language: &str, text: &str) -> Result<()> {
    let longest = text
        .lines()
        .map(|line| line.trim_start().bytes().take_while(|&b| b == b'`').count())
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    writeln!(out, "{fence}{language}\n{text}\n{fence}\n")?;
    Ok(())
}

fn record(out: &mut impl Write, label: &str, value: impl Serialize) -> Result<()> {
    let mut value = serde_json::to_value(value)?;
    sanitize(&mut value);
    writeln!(out, "### {label}\n")?;
    block(out, "json", &value.to_string())
}

pub(crate) struct Diagnostic {
    pub id: i64,
    pub kind: String,
    pub passed: Option<i64>,
    phase: String,
    snippet: String,
}

impl Db<'_> {
    pub(crate) fn diagnostic_events(&self, task: &Task, limit: i64) -> Result<Vec<Diagnostic>> {
        self.rows(
            "SELECT e.id, e.kind, e.data,
            (SELECT min(r.id) FROM events r WHERE r.task_id=e.task_id
              AND r.revision=e.revision AND r.id>e.id AND r.kind=CASE e.kind
                WHEN 'check_failed' THEN 'checks_passed'
                WHEN 'review_rejected' THEN 'candidate_approved'
                WHEN 'pr_review_rejected' THEN 'pr_review_approved'
                WHEN 'ci_failed' THEN 'ci_passed' END)
         FROM events e
         WHERE task_id=?1
           AND (kind IN ('action_failed','action_exhausted','research_assignment_failed','research_policy','agent_draft',
                         'check_failed','review_rejected','pr_review_rejected','ci_failed','repair_cycle','check_unstable')
                OR (kind='brainstorm_review' AND json_extract(data,'$.status')='revise'))
         ORDER BY e.id DESC LIMIT ?2",
            rusqlite::params![task.id,limit], |row| {
                let data = row.get::<_,Value>(2)?;
                let phase = data["phase"].as_str().or_else(|| data["role_id"].as_str()).unwrap_or("");
                let summary = data["summary"].as_str()
                    .or_else(|| data["message"].as_str())
                    .or_else(|| data["text"].as_str())
                    .or_else(|| data["failure"]["summary"].as_str())
                    .or_else(|| data["failure"]["check"].as_str())
                    .or_else(|| data["failure"]["receipt"]["conclusion"].as_str())
                    .unwrap_or("");
                Ok(Diagnostic {
                    id:row.get(0)?,kind:row.get(1)?,passed:row.get(3)?,
                    phase:phase.to_owned(),snippet:summary.chars().take(180).collect()
                })
            }
        )
    }
}

fn write_diagnostics(out: &mut impl Write, db: &Db<'_>, task: &Task) -> Result<()> {
    let items = db.diagnostic_events(task, -1)?;
    if items.is_empty() {
        return Ok(());
    }
    writeln!(out, "### 异常与退回摘要（{} 条）\n", items.len())?;
    for Diagnostic {
        id,
        kind,
        phase,
        snippet,
        passed,
    } in items.into_iter().rev()
    {
        write!(out, "- #{id} {}", inline(&kind))?;
        for part in [phase, snippet] {
            if !part.is_empty() {
                write!(out, " · {}", inline(&part))?;
            }
        }
        if let Some(event) = passed {
            write!(out, " · 后续通过 #{event}")?;
        }
        writeln!(out)?;
    }
    writeln!(out)?;
    Ok(())
}

struct TaskSummary<'a> {
    documents: Vec<(&'a str, &'a str)>,
    audit: Option<Value>,
    usage: crate::usage::UsageReport,
}

fn write_task<'a>(
    out: &mut impl Write,
    db: &Db<'_>,
    task: &'a Task,
    store: &Store,
) -> Result<TaskSummary<'a>> {
    writeln!(out, "## 任务 · {}\n", title(task))?;
    writeln!(
        out,
        "{} · {} · {}\n",
        task.id,
        task.phase,
        store.task_settlement(task).label_zh()
    )?;
    let audit = task
        .brainstorming_delivery()
        .then(|| crate::brainstorming::audit_view(db, task))
        .transpose()?;
    if let Some(audit) = &audit {
        writeln!(
            out,
            "{}\n",
            inline(&crate::brainstorming::audit_summary(audit))
        )?;
        block(out, "text", &crate::brainstorming::comparison(audit))?;
    } else {
        let observation = crate::brainstorming::observe(db, task)?;
        if let Some(objective) = task.spec["objective"].as_str() {
            block(out, "text", &display_text(objective))?;
        }
        writeln!(out, "### 可核对事实\n")?;
        block(
            out,
            "text",
            &display_text(&crate::brainstorming::facts_text(&observation)),
        )?;
    }
    if let Some(delivery) = crate::progress::document_delivery(task) {
        block(out, "text", &display_text(&delivery))?;
        if let Some(risk) = db.document_risks(task)? {
            block(out, "text", &display_text(&risk))?;
        }
    }
    if task.brainstorming_delivery() {
        write_work_tree(out, db, task)?;
    }
    let usage = db.agent_usage(Some(&task.id))?;
    if usage.sessions.starts > 0 {
        writeln!(
            out,
            "### 任务角色汇总 · 启动 {} 次 · {} 个物理会话\n",
            usage.sessions.starts, usage.sessions.physical_sessions
        )?;
        for row in &usage.sessions.by_role {
            writeln!(
                out,
                "- {} · {}",
                inline(&row.label()),
                inline(&row.phases.join(" → "))
            )?;
        }
        writeln!(out)?;
    }
    write_diagnostics(out, db, task)?;
    // Keep unrecognized historical bundles intact in the raw record.
    let documents = task.brainstorm_documents().unwrap_or_default();
    for &(name, body) in &documents {
        writeln!(out, "### 文档 · {}\n", inline(name))?;
        block(out, "markdown", &display_text(body))?;
    }
    write_dialogue(out, db, task)?;
    Ok(TaskSummary {
        documents,
        audit,
        usage,
    })
}

fn write_records(
    out: &mut impl Write,
    db: &Db<'_>,
    task: &Task,
    summary: TaskSummary<'_>,
) -> Result<()> {
    writeln!(out, "## 任务数据 · 执行记录与用量 · {}\n", task.id)?;
    // The document bodies above are already readable in full. Retain the manifest.
    let mut data = serde_json::to_value(task)?;
    if let Some(documents) = data["data"]
        .get_mut("brainstorm_documents")
        .and_then(Value::as_object_mut)
    {
        for (name, _) in summary.documents {
            documents.remove(name);
        }
    }
    record(out, "任务记录", data)?;
    if let Some(audit) = summary.audit {
        record(out, "brainstorm_audit", audit)?;
    }
    record(out, "角色、模型与用量", summary.usage)?;
    for (label, sql) in [
        (
            "执行记录",
            "SELECT json_object('id',id,'revision',revision,'generation',generation,'phase',phase,'status',status,'started_at',started_at,'finished_at',finished_at) FROM runs WHERE task_id=? ORDER BY started_at,rowid",
        ),
        (
            "关联同步记录",
            "SELECT json_object('key',key,'value',json(value)) FROM metadata
             WHERE key = 'issue_log:'||?1
             ORDER BY key",
        ),
        (
            "GitHub Editor 任务",
            "SELECT json_object('id',id,'parent_id',parent_id,'event_type',event_type,'target_type',target_type,'source_version',source_version,'status',status,'remote_url',remote_url,'attempts',attempts,'last_error',last_error)
             FROM github_editor_jobs WHERE task_id=? ORDER BY created_at,id",
        ),
        (
            "GitHub 发布记录",
            "SELECT json_object('target_type',target_type,'source_version',source_version,'source_digest',source_digest,'publication_digest',publication_digest,'remote_url',remote_url,'title',title,'verified_at',verified_at)
             FROM github_publications WHERE task_id=? ORDER BY source_version DESC,published_at DESC",
        ),
        (
            "外部操作回执",
            "SELECT json_object('key',key,'state',state,'receipt',json(receipt)) FROM effects WHERE task_id=? ORDER BY key",
        ),
    ] {
        let rows: Vec<Value> = db.column(sql, [&task.id])?;
        if !rows.is_empty() {
            record(out, label, rows)?;
        }
    }
    writeln!(out, "### 事件时间线\n\n```jsonl")?;
    let mut query = db.prepare(
        "SELECT id,revision,run_id,kind,created_at,data FROM events
        WHERE task_id=?1 OR (task_id IS NULL AND run_id IN (SELECT id FROM runs WHERE task_id=?1))
        ORDER BY id",
    )?;
    let mut events = query.query([&task.id])?;
    while let Some(row) = events.next()? {
        let mut event = serde_json::json!({
            "id":row.get::<_,i64>(0)?, "kind":row.get::<_,String>(3)?,
            "revision":row.get::<_,Option<i64>>(1)?, "run_id":row.get::<_,Option<String>>(2)?,
            "created_at":row.get::<_,i64>(4)?, "data":row.get::<_,Value>(5)?
        });
        sanitize(&mut event);
        writeln!(out, "{event}")?;
    }
    writeln!(out, "```\n")?;
    Ok(())
}

fn write_sessions(out: &mut impl Write, db: &Db<'_>, task: &Task, store: &Store) -> Result<()> {
    let sessions = db.pi_session_events(&task.id)?;
    if !sessions.is_empty() {
        writeln!(out, "## Pi 会话 · {}\n", task.id)?;
        // A manager may resume the same JSONL for several consultations.
        let mut recordings = HashMap::new();
        let mut traces = Vec::new();
        for session in sessions.iter().rev() {
            let data = &session["data"];
            let index = data["session_file"].as_str().map_or(traces.len(), |path| {
                *recordings
                    .entry((crate::pi::sessions::session_role(data), path))
                    .or_insert(traces.len())
            });
            if index == traces.len() {
                traces.push((data, Vec::new()));
            }
            traces[index].1.push(session["id"].to_string());
        }
        let display = db.brainstorm_display(task)?;
        for (data, starts) in traces {
            write_session(out, store, &display, data, &starts.join(" "))?;
        }
    }
    Ok(())
}

fn write_work_tree(out: &mut impl Write, db: &Db<'_>, task: &Task) -> Result<()> {
    let ver = crate::orchestration::dag::plan_version(task);
    let rows = crate::orchestration::dag::list_tree_rows(db, &task.id, task.revision, ver)?;
    if rows.is_empty() {
        return Ok(());
    }
    writeln!(out, "### 统一编排任务树（{} 个节点）\n", rows.len())?;
    for row in rows {
        let node = &row.node;
        let indent = "  ".repeat(usize::from(node.depth));
        let frac = row
            .progress_fraction()
            .map(|(d, t)| format!(" · 子任务 {d}/{t}"))
            .unwrap_or_default();
        let risk = node
            .result
            .as_ref()
            .and_then(|r| r["risk"].as_str())
            .map(|r| format!(" · 风险 {r}"))
            .unwrap_or_default();
        let badges = [
            (row.pending_questions > 0).then(|| format!("未决请示 {}", row.pending_questions)),
            (row.pending_disputes > 0).then(|| format!("待裁分歧 {}", row.pending_disputes)),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let state = node
            .work_state
            .display_label(task.phase == "blocked" && node.depth == 0);
        write!(
            out,
            "{indent}- D{} · {} · {} · {state}{}{}",
            node.depth,
            inline(&node.title),
            inline(&node.node_id),
            frac,
            inline(&risk)
        )?;
        if !badges.is_empty() {
            write!(out, " · {badges}")?;
        }
        writeln!(out)?;
    }
    writeln!(out)?;
    Ok(())
}

fn write_dialogue(out: &mut impl Write, db: &Db<'_>, task: &Task) -> Result<()> {
    let turns = db.dialogue(task, true, -1)?;
    if turns.is_empty() {
        return Ok(());
    }
    writeln!(out, "### Pi 回复与会话记录\n")?;
    let label = crate::interaction::Node::Task.name(task);
    for turn in turns {
        let id = &turn["id"];
        let (route, body) = dialogue_text(&turn, &label);
        write!(out, "#### #{id} · {}", inline(&route))?;
        for (key, label) in [
            ("phase", "阶段"),
            ("session_id", "会话"),
            ("parent_session", "父会话"),
            ("request_id", "联网请求"),
        ] {
            if let Some(value) = turn[key].as_str() {
                write!(out, " · {label} {}", inline(value))?;
            }
        }
        writeln!(out, "\n")?;
        block(out, "text", &display_text(&body))?;
    }
    Ok(())
}

fn trace_row(out: &mut impl Write, label: &str, text: &str, time: &str) -> Result<()> {
    write!(out, "#### {}", inline(label))?;
    if !time.is_empty() {
        write!(out, " · {}", inline(time))?;
    }
    writeln!(out, "\n")?;
    block(out, "text", &display_text(text))
}

type ToolSet = std::collections::BTreeMap<String, Rc<str>>;

// Each entry inherits the tool state of its parent, not the previous line.
#[derive(Clone, Default)]
struct ToolHistory {
    active: Rc<ToolSet>,
}

impl ToolHistory {
    fn record(
        &mut self,
        out: &mut impl Write,
        positions: &mut HashMap<String, Self>,
        entry: &Value,
        time: &str,
    ) -> Result<()> {
        if entry["type"] == "session" {
            return Ok(());
        }
        // A missing parentId is a pre-tree recording. Explicit null starts a root.
        if let Some(parent) = entry.get("parentId") {
            let state = parent
                .as_str()
                .and_then(|id| positions.get(id))
                .cloned()
                .unwrap_or_default();
            if !Rc::ptr_eq(&self.active, &state.active) && self.active != state.active {
                trace_row(
                    out,
                    "工具上下文 · 切换分支",
                    parent.as_str().unwrap_or("根节点"),
                    time,
                )?;
                tool_changes(out, &self.active, &state.active, time)?;
            }
            *self = state;
        }

        let compact = entry["type"] == "compaction";
        let system = if compact {
            &entry["systemMessage"]
        } else {
            &entry["message"]
        };
        let delta = system["role"] == "system"
            && (system["toolsAdded"].is_array() || system["toolsRemoved"].is_array());
        if compact || delta {
            // Pi folds prior declarations into one checkpoint. An omitted
            // toolsAdded on that checkpoint means there are no active tools.
            let before = self.active.clone();
            if compact {
                self.active = Rc::default();
            }
            let active = Rc::make_mut(&mut self.active);
            for item in crate::array_items(&system["toolsRemoved"]) {
                if let Some(name) = item["name"].as_str() {
                    active.remove(name);
                }
            }
            add_tools(active, &system["toolsAdded"]);
            tool_changes(out, &before, active, time)?;
        }
        if let Some(id) = entry["id"].as_str() {
            positions.insert(id.to_owned(), self.clone());
        }
        Ok(())
    }
}

fn add_tools(active: &mut ToolSet, tools: &Value) {
    for tool in crate::array_items(tools) {
        let Some(name) = crate::nonempty_text(&tool["name"]) else {
            continue;
        };
        let mut declaration = serde_json::json!({
            "name":name, "description":tool["description"], "parameters":tool["parameters"]
        });
        if let Some(sampling) = tool.get("constrainedSampling") {
            declaration["constrainedSampling"] = sampling.clone();
        }
        sanitize(&mut declaration);
        active.insert(name.to_owned(), Rc::from(declaration.to_string()));
    }
}

fn tool_changes(out: &mut impl Write, before: &ToolSet, after: &ToolSet, time: &str) -> Result<()> {
    for name in before.keys().filter(|name| !after.contains_key(*name)) {
        trace_row(out, "移除工具", name, time)?;
    }
    for (name, declaration) in after {
        if before.get(name) != Some(declaration) {
            trace_row(out, &format!("工具定义 · {name}"), declaration, time)?;
        }
    }
    Ok(())
}

// Only open private JSONL files named by recorded session events. A session can
// be visible in the database before Pi flushes its first message.
fn write_session(
    out: &mut impl Write,
    store: &Store,
    task: &Task,
    data: &Value,
    starts: &str,
) -> Result<()> {
    let id = data["session_id"].as_str().unwrap_or_default();
    let speaker = crate::pi::sessions::Speaker::new(task, data);
    let actor = speaker.session_label();
    writeln!(out, "### Pi 会话 · {} · {}\n", inline(&actor), inline(id))?;
    write!(out, "启动事件 {starts}")?;
    for (key, label) in [
        ("model", "模型"),
        ("phase", "阶段"),
        ("parent_session", "父会话"),
        ("request_id", "联网请求"),
    ] {
        if let Some(value) = data[key].as_str() {
            write!(out, " · {label} {}", inline(value))?;
        }
    }
    writeln!(out, "\n")?;
    if let Some(mut input) = crate::pi::sessions::transcript(store, data)? {
        if input.fill_buf()?.is_empty() {
            writeln!(out, "会话尚未写入内容。\n")?;
        }
        let mut has_system = false;
        let mut tools = ToolHistory::default();
        let mut positions = HashMap::new();
        let mut usage = crate::usage::UsageTotals::default();
        for line in input.split(b'\n') {
            let line = line?;
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(entry) = serde_json::from_slice::<Value>(&line) else {
                writeln!(out, "跳过一条不完整的会话记录。\n")?;
                continue;
            };
            let time = entry["timestamp"].as_str().unwrap_or_default();
            tools.record(out, &mut positions, &entry, time)?;
            if entry["type"] == "custom_message" && entry["customType"] == "pi-loop.event" {
                let body = crate::pi::sessions::text_parts(&entry["content"], "\n");
                trace_row(out, "角色事件", &body, time)?;
                continue;
            }
            if entry["type"] == "custom" && entry["customType"] == "pi-loop.context" {
                let snapshot = &entry["data"];
                for (key, label) in [
                    ("skills", "技能"),
                    ("prompts", "提示词模板"),
                    ("extensions", "扩展"),
                ] {
                    let names = crate::array_items(&snapshot["resources"][key])
                        .filter_map(Value::as_str)
                        .filter(|name| !name.contains(['/', '\\']))
                        .collect::<Vec<_>>();
                    if !names.is_empty() {
                        trace_row(out, label, &names.join(", "), time)?;
                    }
                }
                continue;
            }
            let message = &entry["message"];
            if message["role"] == "assistant" {
                let counters = ["input", "output", "cacheRead", "cacheWrite", "totalTokens"]
                    .map(|key| message["usage"][key].clone());
                usage.merge(&crate::usage::UsageTotals::from_receipt(counters));
            }
            if message["role"] == "system" {
                if let Some(prompt) = crate::pi::sessions::system_text(message) {
                    trace_row(out, "系统提示词", &prompt, time)?;
                    has_system = true;
                }
                continue;
            }
            if message["role"] == "developer" {
                let text = crate::pi::sessions::text_parts(&message["content"], "\n");
                if !text.is_empty() {
                    trace_row(out, "上下文", &text, time)?;
                }
                continue;
            }
            if entry["type"] == "compaction"
                && let Some(summary) = entry["summary"].as_str()
            {
                trace_row(out, "压缩摘要", summary, time)?;
            }
            let mut entries = Vec::new();
            message_entries(message, &mut entries, &speaker);
            for entry in entries {
                let (label, text) = match entry {
                    Entry::Prompt(text) => ("输入提示词", text),
                    Entry::Thinking(text) => ("思考", text),
                    Entry::Final(text) => ("Pi · 最终回复", text),
                    Entry::Answer(label, text) => (label, text),
                    Entry::Error(text) => ("异常", text),
                    Entry::Tool(text) => ("工具调用", text),
                    Entry::Output(text) => ("工具输出", text),
                };
                trace_row(out, label, &text, time)?;
            }
        }
        if usage.reported_messages > 0 {
            let partial = if usage.unreported_messages + usage.partial_messages > 0 {
                "（部分上报）"
            } else {
                ""
            };
            writeln!(
                out,
                "模型累计 {} Token{partial} · 输入 {} · 输出 {} · 缓存读 {} / 写 {}\n",
                usage.total, usage.input, usage.output, usage.cache_read, usage.cache_write
            )?;
        }
        if !has_system {
            writeln!(out, "此会话未记录系统提示词。\n")?;
        }
    } else {
        writeln!(out, "会话文件不可用。已保留数据库事件。\n")?;
    }
    if let Some(summary) = crate::task_summary::dispatch_feedback(task, data) {
        trace_row(out, "分派后续", &summary, "")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{id, settings::spec_from_text, store::TaskMode};
    use serde_json::json;
    use std::fs;

    #[test]
    fn summary_omits_all_unstructured_fields_and_refuses_overwrite() -> Result<()> {
        let (dir, store) = crate::test_support::store()?;
        let task = store.write(|db| db.add_description("Private client name"))?;
        let file = summary_markdown(&store, &task.id, dir.path(), None)?;
        assert_eq!(file.extension().unwrap(), "md");
        let text = fs::read_to_string(&file)?;
        assert!(!text.contains("Private") && !text.contains(&task.id) && text.contains("Token"));
        assert!(summary_markdown(&store, &task.id, dir.path(), Some(&file)).is_err());
        Ok(())
    }

    #[test]
    fn historical_exports_do_not_restore_a_missing_workflow() -> Result<()> {
        let (dir, store) = crate::test_support::store()?;
        for task in store.write(|db| {
            let tasks = [db.add_description("historical code")?, db.add_topic("historical design")?];
            db.execute("UPDATE tasks SET data=json_remove(data,'$.agent_workflow','$.agent_workflow_digest')", [])?;
            Ok(tasks)
        })? {
            let archive = export_markdown(&store, &task.id, dir.path(), None)?;
            assert!(fs::read_to_string(archive)?.contains(&task.id));
            let summary = summary_markdown(&store, &task.id, dir.path(), None)?;
            assert!(!fs::read_to_string(summary)?.contains("historical"));
            assert!(store.get(&task.id)?.workflow_definition().is_err());
        }
        Ok(())
    }

    #[test]
    fn development_failures_reference_same_revision_recovery() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let task = db.add_description("test failure")?;
            let failed = db.event(
                "check_failed",
                json!({"failure":{"check":"unit"}}),
                Some(&task),
                None,
            )?;
            let mut other = task.clone();
            other.revision += 1;
            let unrelated = db.event("checks_passed", json!({}), Some(&other), None)?;
            let passed = db.event("checks_passed", json!({}), Some(&task), None)?;
            let mut out = Vec::new();
            write_diagnostics(&mut out, db, &task)?;
            let markdown = String::from_utf8(out)?;
            assert!(
                markdown.contains(&format!("#{failed} check_failed")) && markdown.contains("unit")
            );
            assert!(markdown.contains(&format!("后续通过 #{passed}")));
            assert!(!markdown.contains(&format!("后续通过 #{unrelated}")));
            Ok(())
        })
    }

    #[test]
    fn archive_blocked_task_does_not_render_a_running_root() -> Result<()> {
        use crate::orchestration::{
            dag,
            model::{Domain, NodePolicy},
        };
        let (_dir, store) = crate::test_support::store()?;
        store.write(|db| {
            let mut task = db.add_fixture(
                &spec_from_text("复核")?,
                Value::Null,
                TaskMode::Brainstorming,
            )?;
            dag::ensure_root_node(
                db,
                &task,
                dag::plan_version(&task),
                Domain::Research,
                "研究",
                "测试",
                NodePolicy::research_root(false),
                None,
            )?;
            task.phase = "blocked".into();
            let mut markdown = Vec::new();
            write_work_tree(&mut markdown, db, &task)?;
            let body = String::from_utf8(markdown)?;
            assert!(body.contains("已阻塞") && !body.contains("运行中"));
            Ok(())
        })
    }

    #[test]
    fn archive_displays_public_dialogue_and_omits_private_records() -> Result<()> {
        let (dir, store) = crate::test_support::store()?;
        let sessions = store.directory.join("sessions");
        fs::create_dir_all(&sessions)?;
        let path = sessions.join(format!("{}.jsonl", id()));
        let mut file = fs::File::create(&path)?;
        writeln!(
            file,
            "{}",
            json!({"type":"message","message":{"role":"system",
                "content":"初始指令 </pre><script>bad()</script> api_key=hidden-system",
                "toolsAdded":[{"name":"read_file","description":"核查文件","parameters":{"secret":"hidden-key"}}],
                "private":"hidden-extra"
            }})
        )?;
        let long = format!("第一句。{}\n最后一句。", "核对".repeat(180));
        let tool_output = format!("开头\n````\n{}\n结尾", "证据".repeat(1200));
        for message in [
            json!({"role":"toolResult","toolName":"read","content":tool_output}),
            json!({"role":"developer","content":[{"type":"text","text":"项目规则"},{"type":"thinking","text":"hidden-context"}]}),
            json!({"role":"assistant","stopReason":"toolUse","content":[
                {"type":"thinking","thinking":"hidden-thought","signature":"hidden-signature"},
                {"type":"thinking","thinking":"hidden-private","redacted":true},
                {"type":"thinking","thinking":"private-provider-reasoning","thinkingSignature":"reasoning_content"},
                {"type":"reasoning_summary","text":long},
                {"type":"thinking","summary":"核查日期 <来源> token=hidden-secret","thinking":"hidden-raw"},
                {"type":"text","text":"查询中"},
                {"type":"toolCall","name":"thread_send","arguments":{"to":"lead","message":"核对日期？","token":"hidden-token"}}
            ]}),
            json!({"role":"toolResult","toolName":"thread_send","content":[{"type":"text","text":"请核对原始记录"}]}),
            json!({"role":"assistant","stopReason":"error","errorMessage":"content_policy_violation","content":[
                {"type":"toolCall","name":"delegate_task","arguments":{"task":"hidden-refusal"}}
            ]}),
            json!({"role":"assistant","stopReason":"length","content":"尚未完成"}),
            json!({"role":"assistant","stopReason":"stop","usage":{"totalTokens":123},"content":[{"type":"text","text":"已核实 <原文>"}]}),
            json!({"role":"assistant","content":[{"type":"toolCall","id":"call_script_1","name":"codemode","arguments":{}}]}),
            json!({"role":"toolResult","toolName":"codemode","toolCallId":"call_script_1","nestedCalls":{"calls":[{"id":"nested_read","name":"read","status":"ok"}]}}),
            json!({"role":"assistant","content":[{"type":"toolCall","id":"call_delegate_1","name":"delegate_task","arguments":{"task":"逐项确认日期。"}}]}),
            json!({"role":"toolResult","toolName":"delegate_task","toolCallId":"call_delegate_1","isError":false,"content":"Delegation staged"}),
            json!({"role":"system","content":"","sections":{"project":"第二轮规则\n末行","old":null}}),
        ] {
            writeln!(file, "{}", json!({"type":"message","message":message}))?;
        }
        write!(file, "{{\"thinking\":\"hidden-malformed")?;
        let task = store.write(|db| {
            let task = db.add_fixture(&spec_from_text("dialogue")?,json!({}),TaskMode::Brainstorming)?;
            let mut task = task;
            task.data["work_version"] = json!(2);
            for (kind, data) in [
                ("pi_session",json!({"version":2,"role_id":"analyst-1","session_id":"root","session_file":path})),
                ("pi_session",json!({"version":2,"role":"web_researcher","role_id":"analyst-1","session_id":"child","parent_session":"root","request_id":"request"})),
                ("pi_trace",json!({"message":{"content":[{"type":"thinking","text":"hidden-trace"}]},"api_key":"hidden-api"})),
                ("agent_reply",json!({"version":1,"text":"上一版"})),
                ("research_dialogue",json!({"version":2,"requester":"analyst-1","contribution":{"result":{"status":"guide","instruction":"查明日期"}}})),
                ("web_research_tool",json!({"version":2,"mode":"delegate","request_id":"request","session_id":"child","tool":"web_search","query":"发布日期"})),
                ("web_research_result",json!({"version":2,"mode":"delegate","request_id":"request","requester":"analyst-1","parent_session":"root","report":{"status":"researched","summary":"核验完成","sources":["https://example.org/"],"source_details":[{"url":"https://example.org/","truncated":true,"date":"2026-01-15"}]}})),
                ("web_research_result",json!({"version":2,"mode":"direct","session_id":"root","requester":"analyst-1","report":{"status":"researched","summary":"直接查询结果","sources":["https://example.org/direct"]}})),
                ("agent_reply",json!({"version":2,"role_id":"analyst-1","session_id":"root","text":"最终意见\n</pre><script>bad()</script>\nAuthorization: Bearer hidden-credential","actions":[{"name":"report_blocker","args":{"summary":"资料不足","token":"hidden-action"}}]})),
            ] {
                db.event(kind,data,Some(&task),None)?;
            }
            let turns = db.dialogue(&task, false, -1)?;
            assert_eq!(turns.len(),5);
            assert_eq!(turns[0]["researcher"],"researcher-1");
            assert_eq!(turns[0]["message"],"查明日期");
            assert_eq!(turns[4]["status"],"reply");
            assert!(!serde_json::to_string(&turns)?.contains("hidden-"));
            let text = db.evidence_summary(&task)?;
            assert!(text.contains("最终意见") && text.contains("来源 · https://example.org/"));
            assert!(!text.contains("上一版"));
            Ok(task)
        })?;
        let output = dir.path().join("dialogue.md");
        task_markdown(&store, &task.id, &output)?;
        let markdown = fs::read_to_string(output)?;
        assert_eq!(markdown.matches("codemode · call_script_1").count(), 2);
        assert!(markdown.contains("call_script_1 → nested_read · read · ok"));
        for expected in [
            "初始指令 </pre><script>",
            "工具定义 · read_file",
            "核查文件",
            "项目规则",
            "模型累计 123 Token",
            "思考",
            "核查日期 <来源>",
            "#### Pi · 中间消息",
            "分派回执 · delegate_task",
            "最终回复",
            "上一版",
            "最终意见\n</pre><script>",
            "父会话 root",
            "Delegation staged",
            "直接联网",
            "联网会话 → researcher-1",
            "web_search  发布日期",
            "来源 · https://example.org/ · 2026-01-15 · 原文已截断",
            "动作 · report_blocker  资料不足",
            "thread_send",
            "请核对原始记录",
            "服务商拒绝",
            "回复被截断",
            "已核实 <原文>",
        ] {
            assert!(markdown.contains(expected), "missing {expected}");
        }
        assert!(!markdown.contains("hidden-"));
        assert!(markdown.contains("```text\n初始指令 </pre><script>bad()</script>"));
        assert!(!markdown.contains("private-provider-reasoning"));
        assert!(markdown.contains(&long));
        assert!(markdown.contains(&format!("`````text\n{tool_output}\n`````")));
        assert!(markdown.contains("第二轮规则\n末行"));
        Ok(())
    }

    #[test]
    fn native_tool_history_keeps_only_public_resources() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let task = store.write(|db| db.add_description("tool history"))?;
        let path = crate::pi::sessions::new_path(&store)?;
        let mut file = fs::File::create(&path)?;
        let resources = json!({"type":"custom","customType":"pi-loop.context","data":{
            "tools":[{"name":"stale","description":"hidden-stale"}],
            "resources":{"skills":["investigate"],"prompts":["review"],"extensions":["agent.ts","/hidden-path/private.ts"],"private":"hidden-extra"}
        }});
        let first =
            json!({"name":"lookup","description":"version one","parameters":{"type":"object"}});
        let updated = json!({"name":"lookup","description":"version two token=hidden-value",
            "parameters":{"type":"object","properties":{"secret":"hidden-nested","query":{"type":"string"}}},
            "constrainedSampling":false,"sourceInfo":{"path":"hidden-source"}});
        let removed = json!([{"name":"lookup"}]);
        for entry in [
            resources,
            json!({"type":"message","message":{"role":"system","content":"instructions","toolsAdded":[{"name":"read"}]}}),
            json!({"type":"message","message":{"role":"user","content":"Investigate."}}),
            json!({"type":"message","message":{"role":"system","content":"","toolsAdded":[first]}}),
            json!({"type":"message","message":{"role":"system","toolsAdded":[updated],"toolsRemoved":removed}}),
            json!({"type":"message","message":{"role":"system","toolsRemoved":removed}}),
            json!({"type":"message","message":{"role":"system","toolsAdded":[updated]}}),
            json!({"type":"message","message":{"role":"system","toolsAdded":[updated]}}),
            json!({"type":"message","message":{"role":"assistant","toolsAdded":[{"name":"hidden-forged"}],"content":"done"}}),
        ] {
            writeln!(file, "{entry}")?;
        }
        let mut out = Vec::new();
        write_session(
            &mut out,
            &store,
            &task,
            &json!({"session_id":"lead","session_file":path}),
            "1",
        )?;
        let text = String::from_utf8(out)?;
        assert!(
            text.contains("investigate") && text.contains("review") && text.contains("agent.ts")
        );
        assert!(text.contains("instructions") && text.contains("Investigate."));
        assert!(!text.contains("hidden-") && !text.contains("stale"));
        assert_eq!(text.matches("工具定义 · read").count(), 1);
        assert_eq!(text.matches("工具定义 · lookup").count(), 3);
        assert_eq!(text.matches("移除工具").count(), 1);
        assert_eq!(text.matches("version one").count(), 1);
        assert_eq!(text.matches("version two").count(), 2);
        assert_eq!(text.matches("\"constrainedSampling\":false").count(), 2);
        let (before, after) = text.split_once("移除工具").unwrap();
        assert!(before.contains("version two") && after.contains("version two"));
        Ok(())
    }

    #[test]
    fn compaction_replaces_tools_and_tree_navigation_restores_the_parent() -> Result<()> {
        let mut history = ToolHistory::default();
        let mut positions = HashMap::new();
        let mut out = Vec::new();
        let read = json!({"name":"read"});
        let lookup = json!({"name":"lookup"});
        let entries = [
            json!({"type":"message","id":"base","parentId":null,"message":{"role":"system","toolsAdded":[read]}}),
            json!({"type":"message","id":"a","parentId":"base","message":{"role":"system","toolsAdded":[lookup]}}),
            json!({"type":"compaction","id":"c","parentId":"a","firstKeptEntryId":"base","summary":"checkpoint",
                "systemMessage":{"role":"system","toolsAdded":[read,lookup]}}),
            json!({"type":"message","id":"removed","parentId":"c","message":{"role":"system","toolsRemoved":[lookup]}}),
            json!({"type":"message","id":"sibling","parentId":"base","message":{"role":"system","toolsAdded":[{"name":"other"}]}}),
            json!({"type":"branch_summary","id":"back","parentId":"c","fromId":"sibling","summary":"return"}),
            json!({"type":"compaction","id":"new","parentId":"back","firstKeptEntryId":"new","systemMessage":{"role":"system","toolsAdded":[lookup]}}),
            json!({"type":"compaction","id":"empty","parentId":"new","systemMessage":{"role":"system","content":"no tools"}}),
            json!({"type":"message","id":"resume","parentId":"sibling","message":{"role":"user","content":"Resume"}}),
            json!({"type":"message","id":"root","parentId":null,"message":{"role":"user","content":"Restart"}}),
        ];
        for entry in &entries {
            history.record(&mut out, &mut positions, entry, "")?;
        }
        let text = String::from_utf8(out)?;
        assert_eq!(text.matches("工具定义 · lookup").count(), 2);
        assert_eq!(text.matches("工具定义 · other").count(), 2);
        assert_eq!(text.matches("切换分支").count(), 3);
        assert_eq!(text.matches("工具定义 · read").count(), 2);
        assert_eq!(text.matches("移除工具").count(), 6);
        Ok(())
    }

    #[test]
    fn ai_friendly_archive_places_summary_before_docs_and_deduplicates_unchanged_tools()
    -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let sessions = store.directory.join("sessions");
        fs::create_dir_all(&sessions)?;
        let path = sessions.join(format!("{}.jsonl", id()));
        let mut file = fs::File::create(&path)?;
        // Round 1: two tool definitions
        writeln!(
            file,
            "{}",
            json!({"type":"message","message":{"role":"system",
                "content":"第一轮提示",
                "toolsAdded":[
                    {"name":"read_file","description":"读取文件","parameters":{"type":"object"}},
                    {"name":"thread_list","description":"查询树","parameters":{"type":"object"}}
                ]
            }})
        )?;
        // Round 2 (same physical session): read_file unchanged, thread_list updated, delegate_task added
        writeln!(
            file,
            "{}",
            json!({"type":"message","message":{"role":"system",
                "content":"第二轮提示",
                "toolsAdded":[
                    {"name":"read_file","description":"读取文件","parameters":{"type":"object"}},
                    {"name":"thread_list","description":"查询树 v2","parameters":{"type":"object"}},
                    {"name":"delegate_task","description":"分派任务","parameters":{"type":"object"}}
                ]
            }})
        )?;
        let task = store.write(|db| {
            let task = db.add_fixture(
                &spec_from_text("AI 友好归档验证")?,
                Value::Null,
                TaskMode::Brainstorming,
            )?;
            let mut data = task.data.clone();
            data["work_state"] = json!({"step":"finalize","epoch":1,"stalled":0});
            data["work_version"] = json!(1);
            data["brainstorm_documents"] = json!({
                "proposal.md": "超长交付文档正文".repeat(200),
                "loop-manifest.json": json!({"format":1,"base":"base","summary":"简报","paths":["proposal.md"],"citations":[]}).to_string()
            });
            let task = db.test_transition(&task, "done", "fixture", data, json!({}))?;
            db.event(
                "pi_session",
                json!({"phase":"brainstorm_synthesize","role_id":"research_lead","session_file":path,"version":1,"session_id":"lead"}),
                Some(&task),
                None,
            )?;
            db.event(
                "brainstorm_review",
                json!({"status":"revise","summary":"一审退回：缺少反例边界"}),
                Some(&task),
                None,
            )?;
            Ok(task)
        })?;
        let output = store.directory.join("ai-friendly.md");
        task_markdown(&store, &task.id, &output)?;
        let markdown = fs::read_to_string(output)?;
        // Executive summary & failure diagnostics appear BEFORE long delivered documents and raw task JSON
        let role_pos = markdown.find("任务角色汇总").expect("role summary");
        let diag_pos = markdown
            .find("异常与退回摘要（1 条）")
            .expect("diagnostics");
        let doc_pos = markdown.find("proposal.md").expect("delivered doc");
        let raw_pos = markdown
            .find("任务数据 · 执行记录与用量")
            .expect("raw task data");
        assert!(role_pos < diag_pos && diag_pos < doc_pos && doc_pos < raw_pos);
        assert!(markdown.contains("一审退回：缺少反例边界"));
        // Unchanged tool deduplicated on round 2 while changed & added tools are emitted in full
        assert_eq!(markdown.matches("工具定义 · read_file").count(), 1);
        assert_eq!(markdown.matches("工具定义 · thread_list").count(), 2);
        assert_eq!(markdown.matches("工具定义 · delegate_task").count(), 1);
        assert_eq!(markdown.matches("超长交付文档正文").count(), 200);
        Ok(())
    }

    #[test]
    fn resumed_recording_keeps_both_rounds_without_repeating_the_trace() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let path = crate::pi::sessions::new_path(&store)?;
        fs::write(
            &path,
            json!({"message":{"role":"assistant","content":"共同录制","stopReason":"stop"}})
                .to_string(),
        )?;
        let (task, starts) = store.write(|db| {
            let task = db.add_local(&spec_from_text("rounds")?, json!({}))?;
            let mut starts = Vec::new();
            for phase in ["brainstorm_overall", "research_supervise"] {
                let event = db.event(
                    "pi_session",
                    json!({"phase":phase,"role_id":"research_lead",
                    "logical_thread":"主持","session_file":path,"version":1,"session_id":"lead"}),
                    Some(&task),
                    None,
                )?;
                starts.push(event.to_string());
            }
            Ok((task, starts.join(" ")))
        })?;
        let output = store.directory.join("rounds.md");
        task_markdown(&store, &task.id, &output)?;
        let markdown = fs::read_to_string(output)?;
        assert!(markdown.contains(&format!("启动事件 {starts}")));
        assert_eq!(markdown.matches("#### Pi · 最终回复").count(), 1);
        assert!(markdown.contains("共同录制"));
        let role = markdown
            .lines()
            .find(|line| line.contains("research_lead · 启动 2 次"))
            .expect("both rounds in the research lead summary");
        assert!(role.contains(" · 1 个物理会话"));
        assert!(markdown.contains("brainstorm_overall → research_supervise"));
        Ok(())
    }

    #[test]
    fn archive_scopes_descendants_traces_and_session_contents() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::open(&temp.path().canonicalize()?.join("state"))?;
        let sessions = store.directory.join("sessions");
        fs::create_dir(&sessions)?;
        let transcript = sessions.join(format!("{}.jsonl", id()));
        fs::write(&transcript, json!({"type":"message","message":{"role":"assistant","content":"<script>transcript</script>"}}).to_string())?;
        let root = store.write(|db| {
            let root = db.add_description("design")?;
            let root = db.split_task(
                &root,
                &[spec_from_text("child-output")?],
                json!({"base":"base","policy":"policy","plan":"split"}),
                json!({}),
                &db.start(&root)?,
            )?;
            let child = db.get(crate::string(&root.data, "active_child")?)?;
            let other = db.add_description("unrelated-canary")?;
            let run = db.start(&child)?;
            db.event(
                "pi_session",
                json!({"session_file":transcript,"role":"facilitator","session_id":"example"}),
                Some(&child),
                Some(&run),
            )?;
            db.event(
                "agent_reply",
                json!({"phase":"plan","text":"先核对边界。","role_id":"planner"}),
                Some(&child),
                Some(&run),
            )?;
            db.event("unassigned-run-event", json!({}), None, Some(&run))?;
            db.event("unrelated-event", json!({}), Some(&other), None)?;
            db.effect_confirmed("receipt", &child, &json!({"marker":"child-receipt"}))?;
            Ok(root)
        })?;
        let output = temp.path().join("output.md");
        task_markdown(&store, &root.id[..8], &output)?;
        let archive = fs::read_to_string(&output)?;
        for included in [
            "此会话未记录系统提示词",
            "child-output",
            "planner · Pi 最终回复",
            "先核对边界。",
            "unassigned-run-event",
            "facilitator",
            "child-receipt",
            "<script>transcript</script>",
        ] {
            assert!(archive.contains(included), "missing {included}");
        }
        for excluded in ["unrelated-canary", "unrelated-event"] {
            assert!(!archive.contains(excluded), "included {excluded}");
        }
        assert!(task_markdown(&store, &root.id, &output).is_err());
        assert_eq!(archive, fs::read_to_string(output)?);
        Ok(())
    }
}
