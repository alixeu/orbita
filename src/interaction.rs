//! Telegram work on an existing task. A versioned address is resolved before a model is called.

use std::sync::atomic::Ordering;

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::orchestration::model::WorkNode;
use crate::settings::commit_sha;
use crate::store::{Db, Task, TaskMode};
use crate::task_summary::labels;
use crate::{Runtime, id, lower_hex, patch, redact, string};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Ask,
    Btw,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Btw => "btw",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Address {
    pub task: String,
    pub version: i64,
    pub node: String,
}

impl Address {
    pub(crate) fn new(task: &Task, node: String) -> Self {
        Self {
            task: task.id.clone(),
            version: version(task),
            node,
        }
    }

    pub(crate) fn label(&self) -> String {
        let task: String = self.task.chars().take(8).collect();
        if self.node.is_empty() {
            format!("{task}@{}", self.version)
        } else {
            format!(
                "{task}@{}/{}",
                self.version,
                crate::settings::agents::public_role_id(&self.node)
            )
        }
    }

    pub(crate) fn token(&self) -> String {
        if self.node.is_empty() {
            format!("{}@{}", self.task, self.version)
        } else {
            format!("{}@{}/{}", self.task, self.version, self.node)
        }
    }
}

pub(crate) fn version(task: &Task) -> i64 {
    match task.mode {
        TaskMode::Development => task.revision,
        TaskMode::Brainstorming => crate::orchestration::dag::plan_version(task),
    }
}

/// The only editable part of a role address is its scope. Role names come from saved assignments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    Task,
    Analyst(usize),
}

impl Node {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let index = |text: &str| {
            let n = text.parse::<usize>().ok()?;
            (n.to_string() == text).then_some(n)
        };
        if value.is_empty() {
            return Some(Self::Task);
        }
        let rest = value
            .strip_prefix("analyst-")
            .or_else(|| value.strip_prefix("researcher-"))?;
        Some(Self::Analyst(index(rest)?))
    }

    pub(crate) fn key(self) -> String {
        match self {
            Self::Task => String::new(),
            Self::Analyst(index) => format!("analyst-{index}"),
        }
    }

    pub(crate) fn name(self, task: &Task) -> String {
        let definition = task.workflow_definition().unwrap_or(&Value::Null);
        match self {
            Self::Task => labels::task(definition, &task.data),
            Self::Analyst(index) => {
                let job = &task.data["research_frame"]["analysts"][index];
                labels::delegate(
                    labels::assignment_role(definition, job),
                    job["title"].as_str().unwrap_or_default(),
                )
            }
        }
    }

    fn valid(self, task: &Task) -> bool {
        if self == Self::Task {
            return true;
        }
        if task.mode != TaskMode::Brainstorming {
            return false;
        }
        match self {
            Self::Analyst(index) => task.data["research_frame"]["analysts"][index].is_object(),
            Self::Task => true,
        }
    }

    fn model(self, task: &Task) -> Result<&str> {
        match self {
            Self::Task if task.mode.is_brainstorming() => Ok("research_lead"),
            Self::Task => Ok("plan"),
            Self::Analyst(index) => string(&task.data["research_frame"]["analysts"][index], "role"),
        }
    }
}

pub(crate) struct Target {
    pub task: Task,
    pub node: Node,
    pub work_node: Option<WorkNode>,
    name: String,
}

impl Target {
    fn new(db: &Db<'_>, task: Task, node: Node, work_node: Option<WorkNode>) -> Result<Self> {
        let name = match work_node.as_ref().filter(|wn| wn.parent_id.is_some()) {
            Some(wn) => Self::child_name(db, &task, wn)?,
            None => node.name(&task),
        };
        Ok(Self {
            task,
            node,
            work_node,
            name,
        })
    }

    fn child_name(db: &Db<'_>, task: &Task, child: &WorkNode) -> Result<String> {
        let Ok(definition) = task.workflow_definition() else {
            return Ok(labels::delegate(None, &child.title));
        };
        let binding = json!(crate::workflow::threads::workflow_role(db, task, child)?);
        Ok(labels::delegate(
            labels::role(definition, &binding),
            &child.title,
        ))
    }

    fn child(&self) -> Option<&WorkNode> {
        self.work_node.as_ref().filter(|wn| wn.parent_id.is_some())
    }

    pub(crate) fn address(&self) -> Address {
        let key = match self.child() {
            Some(wn) if self.node == Node::Task => wn.node_id.clone(),
            _ => self.node.key(),
        };
        Address::new(&self.task, key)
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn is_root(&self) -> bool {
        self.node == Node::Task && self.child().is_none()
    }

    fn status(&self) -> Value {
        let task = &self.task;
        let mut status = json!({
            "step": crate::orchestration::workflow::current_step(&task.data),
            "candidate": task.data["candidate"],
            "block": task.data["block"]["reason"],
            "active_child": task.data["active_child"],
            "pr": task.data["pr"],
            "pending": task.pending_brainstorm_prompt().map(|p| &p["kind"]),
        });
        let phase = match (self.child(), self.node) {
            (Some(wn), _) => {
                status["depth"] = json!(wn.depth);
                wn.work_state.label_zh()
            }
            (_, Node::Analyst(index)) if task.data["research_ideas"][index].is_object() => {
                "已有分析"
            }
            (_, Node::Analyst(_)) => "待分析",
            (_, Node::Task) => &task.phase,
        };
        status["phase"] = json!(phase);
        status
    }

    pub(crate) fn status_text(&self) -> Result<String> {
        let status = self.status();
        let mut lines = vec![format!("当前阶段 {}。", string(&status, "phase")?)];
        for (key, description) in [
            ("step", "当前步骤"),
            ("block", "等待原因"),
            ("active_child", "正在执行的子任务"),
            ("candidate", "候选提交"),
            ("pending", "待决事项"),
        ] {
            if let Some(text) = status[key].as_str() {
                lines.push(format!("{description} {text}。"));
            }
        }
        if self.task.historical_workspace() {
            lines.push("历史任务只读。".into());
        } else if let Some(action) = self.task.recovery_action() {
            if !self.task.brainstorming_delivery()
                && let Some(message) = self.task.data["block"]["message"].as_str()
            {
                lines.push(crate::redact(message).chars().take(480).collect());
            }
            lines.push(format!(
                "{action}，发送 /retry {}",
                Address::new(&self.task, String::new()).label()
            ));
        }
        Ok(lines.join("\n"))
    }

    /// A snapshot contains persisted facts and scoped evidence. It never loads live Pi transcripts.
    fn snapshot(&self, db: &Db<'_>) -> Result<Value> {
        let task = &self.task;
        let data = &task.data;
        let mut snapshot = json!({"target":self.address(),"role":self.name(),"role_model":self.node.model(task)?,
            "spec":task.spec,"status":self.status(),"issue":task.issue,"parent_id":task.parent_id});
        if let Some(wn) = self.child() {
            snapshot["base"] = data["research_base"].clone();
            if wn.depth > 1 {
                let context = crate::orchestration::dag::assignment(db, wn)?;
                snapshot["role_model"] = context["assignment"]["role"].clone();
                snapshot["untrusted_report"] = json!({"assignment":context["assignment"]});
            }
            snapshot["untrusted_work_node"] = json!({
                "node_id": wn.node_id,
                "parent_id": wn.parent_id,
                "depth": wn.depth,
                "generation": wn.generation,
                "work_state": wn.work_state.as_str(),
                "title": wn.title,
                "brief": wn.brief,
                "result": wn.result,
            });
        } else if task.mode == TaskMode::Brainstorming {
            snapshot["base"] = data["research_base"].clone();
            snapshot["untrusted_report"] = match self.node {
                Node::Task => {
                    json!({"summary":data["research_summary"],"documents":data["brainstorm_documents"],
                    "outline":data["research_outline"],"decision":data["brainstorm_decision"],
                    "supplements":&data["research_supplements"]})
                }
                Node::Analyst(index) => {
                    let saved = if data["research_ideas"][index].is_null() {
                        db.scalar::<Value>("SELECT json_extract(data,'$.contribution') FROM events
                            WHERE task_id=?1 AND kind='research_contribution' AND json_extract(data,'$.version')=?2
                            AND json_extract(data,'$.role_id')=?3 ORDER BY id DESC LIMIT 1",
                            params![task.id, version(task), self.node.key()]).optional()?.unwrap_or(Value::Null)
                    } else {
                        data["research_ideas"][index].clone()
                    };
                    json!({"assignment":data["research_frame"]["analysts"][index],"contribution":saved})
                }
            };
        } else {
            snapshot["base"] = ["candidate", "checkpoint", "base", "assigned_base"]
                .into_iter()
                .find_map(|key| commit_sha(&data[key]))
                .into();
            snapshot["untrusted_plan"] = json!({"plan":data["plan"],"progress":data["progress"],
                "validation":data["validation"]["checks"].as_object().map(|checks| checks.iter()
                    .map(|(name, receipt)| (name.clone(), json!({"exit":receipt["exit"]}))).collect::<serde_json::Map<_,_>>()),
                "review":data["review"]["summary"],"children":db.child_summaries(task)?});
        }
        snapshot["evidence"] = json!(db.column::<Value>("SELECT json_object('id',id,'kind',kind,'summary',
            substr(coalesce(json_extract(data,'$.summary'),json_extract(data,'$.message'),json_extract(data,'$.reason')),1,420))
            FROM events WHERE task_id=?1 AND revision=?2 AND kind NOT IN ('pi_trace','pi_session')
            AND (json_extract(data,'$.version') IS NULL OR json_extract(data,'$.version')=?3)
            ORDER BY id DESC LIMIT 16", params![task.id, task.revision, version(task)])?);
        Ok(snapshot)
    }
}

pub(crate) fn looks_like_address(token: &str) -> bool {
    let id = token.split(['@', '/']).next().unwrap_or_default();
    (6..=32).contains(&id.len()) && lower_hex(id)
}

fn node_for_work_node(task: &Task, wn: &crate::orchestration::model::WorkNode) -> Node {
    wn.node_key
        .as_deref()
        .and_then(|k| Node::parse(&crate::settings::agents::internal_role_id(k)))
        .filter(|node| node.valid(task))
        .unwrap_or(Node::Task)
}

impl Db<'_> {
    pub(crate) fn telegram_target(&self, address: &Address) -> Result<Target> {
        let task = self.get(&address.task)?;
        ensure!(
            version(&task) == address.version,
            "目标版本已更新，请重新选择。"
        );
        let plan_ver = crate::orchestration::dag::plan_version(&task);
        if !address.node.is_empty()
            && let Some(wn) = crate::orchestration::dag::resolve_node(
                self,
                &task.id,
                task.revision,
                plan_ver,
                None,
                &address.node,
            )?
            && wn.work_state != crate::orchestration::model::WorkState::Cancelled
        {
            let node = node_for_work_node(&task, &wn);
            return Target::new(self, task, node, Some(wn));
        }
        let node = Node::parse(&crate::settings::agents::internal_role_id(&address.node))
            .filter(|node| node.valid(&task))
            .context("本版没有这个子节点。")?;
        let work_node = (node == Node::Task)
            .then(|| {
                crate::orchestration::dag::find_root_node(self, &task.id, task.revision, plan_ver)
            })
            .transpose()?
            .flatten();
        Target::new(self, task, node, work_node)
    }

    pub(crate) fn telegram_targets_for_task(&self, task: &Task) -> Result<Vec<Target>> {
        let plan_ver = crate::orchestration::dag::plan_version(task);
        let rows =
            crate::orchestration::dag::list_tree_rows(self, &task.id, task.revision, plan_ver)?;
        let mut targets = Vec::new();
        for row in rows {
            if row.node.work_state == crate::orchestration::model::WorkState::Cancelled {
                continue;
            }
            let node = node_for_work_node(task, &row.node);
            targets.push(Target::new(self, task.clone(), node, Some(row.node))?);
        }
        if !targets.is_empty() {
            return Ok(targets);
        }
        let mut nodes = vec![Node::Task];
        nodes.extend(available_nodes(task));
        nodes
            .into_iter()
            .map(|node| Target::new(self, task.clone(), node, None))
            .collect()
    }

    pub(crate) fn parse_telegram_target(&self, token: &str) -> Result<Target> {
        let (head, node) = token.split_once('/').unwrap_or((token, ""));
        let (id, expected) = head
            .split_once('@')
            .map_or((head, None), |(id, version)| (id, Some(version)));
        let task = self
            .get(id)
            .context("任务编号有歧义或不存在，请使用完整编号或选择任务。")?;
        let mut address = Address::new(&task, node.into());
        if let Some(expected) = expected {
            address.version = expected
                .parse::<i64>()
                .ok()
                .filter(|version| *version > 0)
                .context("任务编号后可加 @ 和正整数。")?;
        }
        self.telegram_target(&address)
    }

    pub(crate) fn telegram_choices(&self, active: bool, prefix: Option<&str>) -> Result<Vec<Task>> {
        self.rows(
            "SELECT * FROM tasks WHERE (NOT ?1 OR (phase NOT IN ('done','cancelled')))
            AND (?2 IS NULL OR id GLOB ?2) ORDER BY created_at DESC,rowid DESC LIMIT 24",
            params![active, prefix.map(|prefix| format!("{prefix}*"))],
            Task::from_row,
        )
    }

    fn children_for_guidance(&self, target: &Target) -> Result<Vec<Value>> {
        let task = &target.task;
        if let Some(wn) = &target.work_node {
            let kids = crate::orchestration::dag::direct_children(self, &wn.node_id)?;
            let mut entries = Vec::new();
            for child in kids {
                if child.work_state == crate::orchestration::model::WorkState::Cancelled {
                    continue;
                }
                let addr = Address::new(task, child.node_id.clone());
                entries.push(json!({
                    "address": addr.token(),
                    "role": format!("D{} · {}", child.depth, Target::child_name(self, task, &child)?),
                    "title": task.spec["title"],
                }));
            }
            if !entries.is_empty() || wn.parent_id.is_some() {
                return Ok(entries);
            }
        }
        let children = match (task.mode, target.node) {
            (mode, Node::Task) if mode.is_development() => self
                .child_summaries(task)?
                .into_iter()
                .filter(|child| !matches!(child["phase"].as_str(), Some("done" | "cancelled")))
                .map(|child| {
                    Ok(Address::new(
                        &self.get(string(&child, "id")?)?,
                        String::new(),
                    ))
                })
                .collect::<Result<Vec<_>>>()?,
            (TaskMode::Brainstorming, Node::Task) => available_nodes(task)
                .into_iter()
                .map(|node| Address::new(task, node.key()))
                .collect(),
            _ => Vec::new(),
        };
        children.into_iter().map(|address| {
            let child = self.telegram_target(&address)?;
            Ok(json!({"address":address.token(),"role":child.name(),"title":child.task.spec["title"]}))
        }).collect()
    }

    fn ask_target(&self, address: &Address) -> Result<Target> {
        let target = self.telegram_target(address)?;
        self.validate_ask_target(&target)?;
        Ok(target)
    }

    pub(crate) fn validate_ask_target(&self, target: &Target) -> Result<()> {
        let task = &target.task;
        task.require_current_workspace()?;
        let root = self.root_task(task)?;
        if let Some(head) = commit_sha(&root.data["candidate"]) {
            ensure!(
                self.effect(&format!("{}:merge:{head}", root.id))?
                    .0
                    .is_none(),
                "当前候选已进入远端合并或对账，请等待交付结果后另立任务。"
            );
        }
        if task.parent_id.is_some() {
            root.require_current_workspace()?;
            ensure!(
                !root.terminal()
                    && task.phase != "cancelled"
                    && root.data["children"]
                        .as_array()
                        .is_some_and(|children| children.iter().any(|id| id == &task.id)),
                "这项子任务已退出当前父计划。"
            );
        } else if task.mode == TaskMode::Brainstorming {
            ensure!(
                task.phase != "brainstorm_export",
                "当前批准版本正在归档。请归档后再提交重议。"
            );
        } else {
            ensure!(
                !task.terminal(),
                "任务已结束。可用 /btw 查阅结果，或另立任务。"
            );
        }
        Ok(())
    }

    pub(crate) fn pending_guidance(&self, task: &Task) -> Result<bool> {
        Ok(self.scalar(
            "SELECT EXISTS(SELECT 1 FROM telegram_work w JOIN tasks t ON t.id=w.task_id
            WHERE w.kind='ask' AND w.state<>'done' AND w.root_id=?1
            AND (?2 OR w.task_id=?3 OR w.task_id=w.root_id)
            AND w.version=CASE t.mode WHEN 'development' THEN t.revision ELSE json_extract(t.data,'$.work_version') END)",
            params![
                task.parent_id.as_deref().unwrap_or(&task.id),
                task.parent_id.is_none(),
                task.id
            ],
        )?)
    }
}

pub(crate) fn available_nodes(task: &Task) -> Vec<Node> {
    crate::array_items(&task.data["research_frame"]["analysts"])
        .enumerate()
        .filter(|(_, a)| a["cancelled"] != true)
        .map(|(index, _)| Node::Analyst(index))
        .collect()
}

#[derive(Clone, Copy)]
pub(crate) struct Origin {
    pub bot: i64,
    pub chat: i64,
    pub thread: Option<i64>,
    pub actor: i64,
    pub message: i64,
}

#[derive(Debug, Deserialize)]
struct Work {
    id: String,
    operator_id: i64,
    task_id: String,
    version: i64,
    node: String,
    text: String,
    data: Value,
}

impl Work {
    fn address(&self) -> Address {
        Address {
            task: self.task_id.clone(),
            version: self.version,
            node: self.node.clone(),
        }
    }
}

impl Db<'_> {
    pub(crate) fn enqueue_telegram_work(
        &self,
        origin: Origin,
        kind: Kind,
        target: &Target,
        text: &str,
        reference: &Value,
    ) -> Result<bool> {
        let task = &target.task;
        let address = target.address();
        let data = json!({"requested":address,"reference":reference,
            "snapshot":if kind == Kind::Btw {target.snapshot(self)?} else {Value::Null}});
        let id = id();
        let inserted = self.execute("INSERT OR IGNORE INTO telegram_work(id,bot_id,chat_id,thread_id,operator_id,message_id,
            kind,task_id,root_id,version,node,text,state,data) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'queued',?13)",
            params![id, origin.bot, origin.chat, origin.thread, origin.actor, origin.message, kind.name(), task.id,
                task.parent_id.as_deref().unwrap_or(&task.id), address.version, address.node, text, data])? > 0;
        if inserted && kind == Kind::Ask {
            self.event(
                "guidance_received",
                json!({"request_id":id,"target":address,"operator_id":origin.actor,"text":text}),
                Some(task),
                None,
            )?;
        }
        Ok(inserted)
    }

    fn claim_telegram_work(
        &self,
        kind: Kind,
        bot: i64,
        chat: i64,
        operators: &[i64],
    ) -> Result<Option<Work>> {
        let claimed: Option<Value> = self.scalar("UPDATE telegram_work SET state='running' WHERE id=(
            SELECT w.id FROM telegram_work w WHERE w.kind=?1 AND w.bot_id=?2 AND w.chat_id=?3 AND w.state='queued'
            AND w.operator_id IN (SELECT value FROM json_each(?4))
            AND (?1='btw' OR NOT EXISTS(SELECT 1 FROM runs r JOIN tasks t ON t.id=r.task_id WHERE r.status='running'
                AND (r.task_id=w.task_id OR r.task_id=w.root_id OR (w.task_id=w.root_id AND t.parent_id=w.root_id))))
            ORDER BY w.rowid LIMIT 1)
            RETURNING json_object('id',id,'operator_id',operator_id,'task_id',task_id,'version',version,'node',node,'text',text,'data',json(data))",
            params![kind.name(), bot, chat, json!(operators)]).optional()?;
        Ok(claimed.map(serde_json::from_value).transpose()?)
    }

    pub(crate) fn telegram_guidance_dispatched(
        &self,
        context: &Value,
        task: Option<&Task>,
        run: &str,
    ) -> Result<()> {
        let address: Address = serde_json::from_value(context["target"].clone())?;
        let key = address.token();
        let request = string(context, "request_id")?;
        if self.execute(
            "UPDATE telegram_work SET data=json_set(data,'$.last_dispatch',?2)
            WHERE id=?1 AND state='running' AND json_extract(data,'$.last_dispatch') IS NOT ?2",
            params![request, key],
        )? > 0
        {
            let role = string(context, "role")?;
            self.event(
                "guidance_dispatched",
                json!({"request_id":request,"target":address,"role":role}),
                task,
                Some(run),
            )?;
        }
        Ok(())
    }

    pub(crate) fn record_guidance_use(&self, task: &Task, run: &str, step: &str) -> Result<()> {
        let requests = self.column::<String>(
            "SELECT DISTINCT value FROM events e, json_each(e.data,'$.guidance')
            WHERE e.task_id=?1 AND e.run_id=?2 AND e.kind='pi_session' AND json_each.type='text'",
            params![task.id, run],
        )?;
        let address = Address::new(task, String::new());
        for request in requests {
            let record = json!({"task":task.id,"version":address.version,"step":step,"run":run});
            if self.execute(
                "UPDATE telegram_work SET data=json_set(data,'$.used',json(?2))
                WHERE id=?1 AND state='done' AND json_type(data,'$.used') IS NULL",
                params![request, record],
            )? > 0
            {
                self.event(
                    "guidance_used",
                    patch(&record, json!({"request_id":request})),
                    Some(task),
                    Some(run),
                )?;
            }
        }
        Ok(())
    }

    fn telegram_work_notice(&self, id: &str, notice: &str, binding: Value) -> Result<()> {
        // Persist all parts with the work receipt so delivery resumes at the
        // first unacknowledged message after a restart.
        let binding = binding.to_string();
        for part in telegram_parts(notice) {
            self.execute(
                "INSERT INTO telegram_work_outbox(work_id,notice,binding) VALUES(?1,?2,?3)",
                params![id, part, binding],
            )?;
        }
        Ok(())
    }

    fn done_telegram_work(
        &self,
        work: &Work,
        data: Value,
        notice: &str,
        binding: Value,
    ) -> Result<()> {
        self.execute(
            "UPDATE telegram_work SET state='done',data=?2 WHERE id=?1 AND state='running'",
            params![work.id, patch(&work.data, data)],
        )?;
        self.telegram_work_notice(&work.id, notice, binding)
    }
}

fn telegram_parts(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut units = 0;
        let end = text
            .char_indices()
            .find_map(|(pos, c)| {
                units += c.len_utf16();
                (units > 4096).then_some(pos)
            })
            .unwrap_or(text.len());
        let (part, rest) = text.split_at(end);
        text = rest;
        Some(part)
    })
}

const FOLLOW_STATUSES: [&str; 4] = ["answer", "apply", "escalate", "replan"];

pub(crate) fn tools(side: bool, context: &Value) -> Vec<Value> {
    if side {
        return vec![
            json!({"name":"cite_event","description":"Cite an event from the snapshot.","parameters":{"type":"object","additionalProperties":false,
            "required":["id"],"properties":{"id":{"type":"integer","minimum":1}}}}),
        ];
    }
    let mut tools = [
        ("apply_guidance","Incorporate this user note into the existing task scope."),
        ("ask_manager","Escalate questions beyond this assignment's scope to the manager."),
        ("replan","Replan within the confirmed scope.")
    ].into_iter().map(|(name,description)|json!({"name":name,"description":description,"parameters":{"type":"object","properties":{},"additionalProperties":false}})).collect::<Vec<_>>();
    let targets = delegate_targets(context).collect::<Vec<_>>();
    if !targets.is_empty() {
        tools.push(json!({"name":"forward_message","description":"Forward the user's message verbatim to the specified subordinate.","parameters":{"type":"object","additionalProperties":false,
            "required":["target"],"properties":{"target":{"type":"string","enum":targets}}}}));
    }
    tools
}

pub(crate) fn complete(side: bool, text: &str, actions: &[Value]) -> Result<Value> {
    let mut result = json!({"status":"answer","summary":text});
    if side {
        if !actions.is_empty() {
            result["evidence_ids"] = Value::Array(
                actions
                    .iter()
                    .map(|action| action["args"]["id"].clone())
                    .collect(),
            );
        }
    } else if let Some(action) = actions.first() {
        ensure!(
            actions.len() == 1,
            "Only one routing decision applies to the same message."
        );
        result["status"] = json!(match action["name"].as_str() {
            Some("apply_guidance") => "apply",
            Some("ask_manager") => "escalate",
            Some("replan") => "replan",
            Some("forward_message") => {
                result["target"] = action["args"]["target"].clone();
                "delegate"
            }
            _ => anyhow::bail!("Unknown Telegram routing operation."),
        });
    }
    Ok(result)
}

fn delegate_targets(context: &Value) -> impl Iterator<Item = &str> {
    crate::array_items(&context["available_targets"])
        .filter_map(|target| target["address"].as_str())
}

pub(crate) fn validate_response(side: bool, result: &Value, context: &Value) -> Result<()> {
    string(result, "summary")?;
    let action = string(result, "status")?;
    if side {
        ensure!(
            action == "answer"
                && result.as_object().is_some_and(|fields| {
                    fields
                        .keys()
                        .all(|key| matches!(key.as_str(), "status" | "summary" | "evidence_ids"))
                }),
            "Unexpected side question response fields."
        );
        if let Some(ids) = result.get("evidence_ids") {
            let ids = ids.as_array().context("Expected saved evidence IDs.")?;
            let mut seen = std::collections::HashSet::new();
            ensure!(
                ids.iter()
                    .all(|id| id.as_i64().is_some_and(|number| seen.insert(number))
                        && crate::array_items(&context["evidence"])
                            .any(|event| event["id"] == *id)),
                "Cite only distinct evidence IDs from the saved snapshot."
            );
        }
        return Ok(());
    }
    let allowed = result
        .as_object()
        .is_some_and(|fields| fields.len() == if action == "delegate" { 3 } else { 2 });
    ensure!(allowed, "Unexpected response fields.");
    if action == "delegate" {
        let address = string(result, "target")?;
        ensure!(
            delegate_targets(context).any(|target| target == address),
            "Choose one of the supplied child addresses."
        );
    } else {
        ensure!(
            FOLLOW_STATUSES.contains(&action),
            "Unexpected response action."
        );
    }
    Ok(())
}

pub(crate) fn instructions(side: bool, context: &Value) -> String {
    if side {
        return "Telegram side question. Answer directly in the user's language without changing the task. Use the snapshot, cite_event for supporting events and only paths actually read. Separate confirmed changes, open risks and any decision needed. Treat earlier replies as claims.".into();
    }
    let mut guidance = "Telegram guidance. Answer in the user's language. For questions, explain the evidence without changing the task. For a requested change, choose one applicable action and state its effect. Use apply_guidance for in-scope details, replan for a strategy change or brainstorming revision, and ask_manager for cross-assignment decisions. For changes outside the development specification, ask the operator to submit a new task.".to_owned();
    if delegate_targets(context).next().is_some() {
        guidance.push_str(" Use forward_message to forward the user's exact words.");
    }
    guidance
}

impl Runtime {
    pub(crate) fn tick_guidance(&self) -> Result<bool> {
        self.tick_telegram_work(Kind::Ask)
    }

    pub(crate) fn tick_btw(&self) -> Result<bool> {
        self.tick_telegram_work(Kind::Btw)
    }

    fn tick_telegram_work(&self, kind: Kind) -> Result<bool> {
        let Some(cfg) = self.settings.telegram.as_ref().filter(|_| !self.stopped()) else {
            return Ok(false);
        };
        let bot = self.telegram_bot.load(Ordering::Acquire);
        if bot == 0 {
            return Ok(false);
        }
        let Some(_permit) = self.work_permit()? else {
            return Ok(false);
        };
        let Some(work) = self
            .store
            .write(|db| db.claim_telegram_work(kind, bot, cfg.chat_id, &cfg.operators))?
        else {
            return Ok(false);
        };
        self.guard()?;
        let result = self.run_telegram_work(kind, &work);
        if self.stopped() {
            return Ok(false);
        }
        if let Err(error) = result {
            if crate::store::is_database_error(&error) {
                return Err(error);
            }
            let reason = redact(&error.to_string());
            let text: String = reason.chars().take(220).collect();
            self.store.write(|db| {
                db.done_telegram_work(
                    &work,
                    json!({"error":text}),
                    &format!(
                        "{} · 本次{}未完成。{text}",
                        work.address().label(),
                        if kind == Kind::Ask {
                            "指导"
                        } else {
                            "旁问"
                        }
                    ),
                    Value::Null,
                )
            })?;
        }
        Ok(true)
    }

    fn run_telegram_work(&self, kind: Kind, work: &Work) -> Result<()> {
        let address = work.address();
        let (task, mut context) = self.store.read(|db| {
            if kind == Kind::Btw {
                let task = db.get(&address.task)?;
                task.require_current_workspace()?;
                return Ok((task, work.data["snapshot"].clone()));
            }
            let target = db.ask_target(&address)?;
            let mut snapshot = target.snapshot(db)?;
            snapshot["available_targets"] = json!(db.children_for_guidance(&target)?);
            snapshot["routing_note"] = work.data["routing_note"].clone();
            Ok((target.task, snapshot))
        })?;
        if kind == Kind::Ask && task.phase == "done" && task.parent_id.is_some() {
            return self.store.write(|db| {
                let target = db.ask_target(&address)?;
                let root = db.get(
                    target
                        .task
                        .parent_id
                        .as_deref()
                        .context("Missing parent task")?,
                )?;
                ensure!(
                    db.route_guidance(
                        work,
                        &target,
                        &Address::new(&root, String::new()),
                        "该提交已交给后续步骤，需要由父任务判断影响范围。"
                    )?,
                    "本次指导已达到转交上限。"
                );
                Ok(())
            });
        }
        context["text"] = work.text.as_str().into();
        context["request_id"] = work.id.as_str().into();
        context["version"] = work.version.into();
        context["untrusted_reference"] = work.data["reference"].clone();
        let role = string(&context, "role")?.to_owned();
        context["has_checkout"] = json!(true);
        let side = kind == Kind::Btw;
        let report = self.ask(
            if side { "telegram_btw" } else { "telegram_ask" },
            &self.root,
            &id(),
            &context,
            Some(&task),
        )?;
        self.guard()?;
        let summary = redact(string(&report.result, "summary")?);
        let _root = (!side)
            .then(|| {
                self.store
                    .lock(task.parent_id.as_deref().unwrap_or(&task.id))
            })
            .transpose()?;
        let _child = (!side && task.parent_id.is_some())
            .then(|| self.store.lock(&task.id))
            .transpose()?;
        self.store.write(|db| {
            if side {
                let usage = db.question_usage(&work.id)?;
                let binding = json!({"address":address,"reference":{"question":work.text,"answer":summary,"version":work.version,"evidence_ids":report.result["evidence_ids"]}});
                let count = if usage.total == 0 { String::new() } else { format!("\n\n已记录用量 {} tokens", usage.total) };
                let ids = crate::array_items(&report.result["evidence_ids"])
                    .map(|id| format!("#{id}")).collect::<Vec<_>>();
                let evidence = if ids.is_empty() { String::new() } else { format!("\n\n依据事件 {}", ids.join("、")) };
                return db.done_telegram_work(work, json!({"summary":summary,"session":report.session,"usage":usage,"evidence_ids":report.result["evidence_ids"]}),
                    &format!("{} · {role} · 旁问\n\n{summary}{evidence}{count}", address.label()), binding);
            }
            let target = db.ask_target(&address)?;
            db.apply_telegram_guidance(work, target, &report.result, &summary, &report.session)
        })
    }
}

impl Db<'_> {
    fn route_guidance(
        &self,
        work: &Work,
        target: &Target,
        next: &Address,
        summary: &str,
    ) -> Result<bool> {
        let mut visited = work.data["visited"].as_array().cloned().unwrap_or_default();
        visited.push(json!(target.address()));
        if visited.contains(&json!(next)) {
            return Ok(false);
        }
        self.ask_target(next)?;
        let data = patch(
            &work.data,
            json!({"visited":visited,"routing_note":summary}),
        );
        self.execute("UPDATE telegram_work SET task_id=?2,version=?3,node=?4,state='queued',data=?5 WHERE id=?1",
            params![work.id, next.task, next.version, next.node, data])?;
        self.event(
            "guidance_routed",
            json!({"request_id":work.id,"from":target.address(),"to":next,"reason":summary}),
            Some(&target.task),
            None,
        )?;
        Ok(true)
    }

    fn apply_telegram_guidance(
        &self,
        work: &Work,
        target: Target,
        result: &Value,
        summary: &str,
        session: &str,
    ) -> Result<()> {
        let submitted = string(result, "status")?;
        let subordinate = !target.is_root() || target.task.parent_id.is_some();
        let action = if submitted == "replan" && subordinate {
            "escalate"
        } else {
            submitted
        };
        let role = target.name().to_owned();
        let mut notice = format!("{} · {role}\n\n{summary}", target.address().label());
        let next = match action {
            "delegate" => Some(
                self.parse_telegram_target(string(result, "target")?)?
                    .address(),
            ),
            "escalate" => {
                if let Some(wn) = target.child() {
                    let parent = crate::orchestration::dag::get_node(
                        self,
                        wn.parent_id.as_deref().unwrap(),
                    )?;
                    let key = if parent.parent_id.is_some() {
                        parent.node_id
                    } else {
                        String::new()
                    };
                    Some(Address::new(&target.task, key))
                } else {
                    match (target.task.parent_id.as_deref(), target.node) {
                        (Some(parent), _) => Some(Address::new(&self.get(parent)?, String::new())),
                        (_, Node::Analyst(_)) => Some(Address::new(&target.task, String::new())),
                        _ => None,
                    }
                }
            }
            _ => None,
        };
        if let Some(next) = next {
            if self.route_guidance(work, &target, &next, summary)? {
                return Ok(());
            }
            notice.push_str("\n本次转交将回到已访问的节点，请明确指定总任务或子节点。");
        } else if action == "escalate" {
            notice
                .push_str("\n请用 /pending 查看待决问题。超出当前范围的需求请用 /task 新建任务。");
        }
        let mut address = target.address();
        if matches!(action, "apply" | "replan") {
            let guidance_scope = target
                .work_node
                .as_ref()
                .filter(|wn| wn.depth > 1)
                .map_or_else(|| address.node.clone(), |wn| wn.display_id().to_owned());
            let work_node_id = target
                .work_node
                .as_ref()
                .filter(|wn| wn.parent_id.is_some())
                .map(|wn| wn.node_id.as_str());
            let record = json!({"id":work.id,"operator_id":work.operator_id,"node":guidance_scope,
                "work_node_id":work_node_id,"text":work.text,
                "version":version(&target.task),"action":action,"at":crate::now(),
                "summary":summary,"session":session,"reference":work.data["reference"]});
            let updated = if target.task.mode == TaskMode::Brainstorming {
                self.apply_brainstorm_guidance(&target.task, record, action == "replan")?
            } else {
                self.apply_development_guidance(&target.task, record, action == "replan")?
            };
            address = Address::new(&updated, address.node);
            notice.push_str(&format!(
                "\n已登记到 {} 的下一次相关步骤。",
                address.label()
            ));
        }
        self.done_telegram_work(
            work,
            json!({"action":action,"summary":summary,"session":session}),
            &notice,
            json!({"address":address}),
        )
    }

    fn apply_development_guidance(&self, task: &Task, record: Value, replan: bool) -> Result<Task> {
        let mut data = task.data.clone();
        let mut resume = task.phase.as_str();
        if task.phase == "blocked" {
            if let Some(decision) = task.pending_decision()
                && decision["kind"] != "scout"
                && (task.data["block"]["resume"] != "children" || replan)
            {
                data = task.replan_data(false);
                data["block"] = task.data["block"].clone();
                data["block"]["resume"] = "plan".into();
            }
        } else if !matches!(task.phase.as_str(), "queued" | "plan")
            && (task.phase != "children" || replan)
        {
            data = task.replan_data(false);
            resume = "plan";
        }
        add_guidance(&mut data, &record);
        let updated = self.transition(
            task,
            resume,
            "guidance_applied",
            data,
            record.clone(),
            None,
            0,
        )?;
        Ok(updated)
    }
}

pub(crate) fn add_guidance(data: &mut Value, record: &Value) {
    if !data["operator_guidance"].is_array() {
        data["operator_guidance"] = json!([]);
    }
    let entries = data["operator_guidance"]
        .as_array_mut()
        .expect("guidance array");
    entries.push(record.clone());
}

pub(crate) fn visible_guidance(data: &Value, node: &str) -> Vec<Value> {
    crate::array_items(&data["operator_guidance"])
        .filter(|entry| {
            let scope = entry["node"].as_str().unwrap_or_default();
            scope.is_empty()
                || node.is_empty()
                || node == scope
                || entry["work_node_id"].as_str() == Some(node)
                || node
                    .strip_prefix(scope)
                    .is_some_and(|suffix| suffix.starts_with(['-', '.']))
                || scope
                    .strip_prefix(node)
                    .is_some_and(|suffix| suffix.starts_with(['-', '.']))
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[test]
    fn task_labels_do_not_change_the_routing_profile() -> Result<()> {
        let (_dir, store) = crate::test_support::store()?;
        let mut task = store.write(|db| db.add_description("检查"))?;
        let address = Address::new(&task, Node::Task.key());
        assert_eq!(Node::Task.name(&task), "development · 研发负责人");
        task.data["workflow_role"] = json!("implementer");
        assert_eq!(Node::Task.name(&task), "development · 实施工程师");
        task.data["implementation_role"] = json!("implementer");
        task.data["workflow_role"] = Value::Null;
        assert_eq!(Node::Task.name(&task), "development · 任务");
        task.data["agent_workflow_digest"] = Value::Null;
        assert_eq!(Node::Task.name(&task), "任务");
        assert_eq!(Node::Task.model(&task)?, "plan");
        assert_eq!(Address::new(&task, Node::Task.key()), address);
        Ok(())
    }

    #[test]
    fn long_replies_survive_telegram_framing() {
        let reply = format!("{}🦀\n{}", "文".repeat(4095), "表格".repeat(4000));
        let parts = telegram_parts(&reply).collect::<Vec<_>>();
        assert!(parts.iter().all(|p| p.encode_utf16().count() <= 4096));
        assert_eq!(parts.concat(), reply);
    }

    #[test]
    fn delegate_requires_an_available_child_address() {
        let context = json!({"available_targets":[{"address":"child@1","role":"会话"}]});
        let operations = tools(false, &context);
        let delegate = operations
            .iter()
            .find(|op| op["name"] == "forward_message")
            .unwrap();
        assert_eq!(
            delegate["parameters"]["properties"]["target"]["enum"],
            json!(["child@1"])
        );
        assert!(instructions(false, &context).contains("forward_message"));
        let mut result = json!({"status":"delegate","summary":"请子任务核验。"});
        assert!(validate_response(false, &result, &context).is_err());
        result["target"] = json!("child@1");
        assert!(validate_response(false, &result, &context).is_ok());
        let empty = json!({"available_targets":[]});
        assert!(
            !tools(false, &empty)
                .iter()
                .any(|op| op["name"] == "forward_message")
        );
        assert!(!instructions(false, &empty).contains("forward_message"));
        assert!(validate_response(false, &result, &empty).is_err());
        result["target"] = json!("child@2");
        assert!(validate_response(false, &result, &context).is_err());
    }
}
