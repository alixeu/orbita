//! Core data model for research orchestration (`work_nodes` + `work_messages`).

use anyhow::{Context, Result};
use rusqlite::Row;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

crate::store::text_enum!(Domain, "Unknown orchestration domain {:?}.", {
    Research => "research",
});

crate::store::text_enum!(WorkState, "Unknown work_state {:?}.", {
    Pending => "pending",
    Working => "working",
    WaitingForChildren => "waiting_for_children",
    WaitingForParent => "waiting_for_parent",
    ResultAvailable => "result_available",
    Completed => "completed",
    Cancelled => "cancelled",
    Failed => "failed",
});

impl WorkState {
    pub(crate) fn display_label(self, blocked_root: bool) -> &'static str {
        if blocked_root && self.is_unfinished() {
            "已阻塞"
        } else {
            self.label_zh()
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Pending => "待启动",
            Self::Working => "运行中",
            Self::WaitingForChildren => "等子回报",
            Self::WaitingForParent => "等父答复",
            Self::ResultAvailable => "待验收",
            Self::Completed => "已完成",
            Self::Cancelled => "已取消",
            Self::Failed => "执行失败",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }

    pub fn is_unfinished(self) -> bool {
        matches!(
            self,
            Self::Pending
                | Self::Working
                | Self::WaitingForChildren
                | Self::WaitingForParent
                | Self::ResultAvailable
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodePolicy {
    pub independent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perspective: Option<String>,
}

impl NodePolicy {
    pub fn research_root(independent: bool) -> Self {
        Self {
            independent,
            perspective: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkNode {
    pub node_id: String,
    pub root_task_id: String,
    pub task_revision: i64,
    pub plan_version: i64,
    pub parent_id: Option<String>,
    pub depth: u8,
    pub generation: u64,
    pub node_key: Option<String>,
    pub domain: Domain,
    pub title: String,
    pub brief: String,
    pub work_state: WorkState,
    pub policy: NodePolicy,
    pub result: Option<Value>,
    pub active_run_id: Option<String>,
    pub last_event_id: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

struct Json<T>(T);

impl<T: serde::de::DeserializeOwned> rusqlite::types::FromSql for Json<T> {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        serde_json::from_str(value.as_str()?)
            .map(Self)
            .map_err(|err| rusqlite::types::FromSqlError::Other(err.into()))
    }
}

impl WorkNode {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let depth: i64 = row.get("depth")?;
        let generation: i64 = row.get("generation")?;

        Ok(Self {
            node_id: row.get("node_id")?,
            root_task_id: row.get("root_task_id")?,
            task_revision: row.get("task_revision")?,
            plan_version: row.get("plan_version")?,
            parent_id: row.get("parent_id")?,
            depth: depth.clamp(0, i64::from(u8::MAX)) as u8,
            generation: generation.max(0) as u64,
            node_key: row.get("node_key")?,
            domain: row.get("domain")?,
            title: row.get("title")?,
            brief: row.get("brief")?,
            work_state: row.get("work_state")?,
            policy: row.get::<_, Json<_>>("policy_json")?.0,
            result: row.get("result_json")?,
            active_run_id: row.get("active_run_id")?,
            last_event_id: row.get("last_event_id")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn display_id(&self) -> &str {
        self.node_key.as_deref().unwrap_or(&self.node_id)
    }
}

crate::store::text_enum!(MessageKind, "Unknown message kind {:?}.", {
    Question => "question",
    Finding => "finding",
    Challenge => "challenge",
    UpdateRequest => "update_request",
    Escalate => "escalate",
    Guidance => "guidance",
    Followup => "followup",
    Reply => "reply",
});

impl MessageKind {
    pub fn requires_resolution(self) -> bool {
        matches!(
            self,
            Self::Question
                | Self::Challenge
                | Self::UpdateRequest
                | Self::Escalate
                | Self::Followup
        )
    }
}

crate::store::text_enum!(DeliveryMode, "Unknown delivery mode {:?}.", {
    Auto => "auto",
    Steer => "steer",
    Queue => "queue",
    Wait => "wait",
});

crate::store::text_enum!(DeliveryState, "Unknown delivery state {:?}.", {
    Saved => "saved",
    Queued => "queued",
    Observed => "observed",
    Deferred => "deferred",
    Answered => "answered",
    Superseded => "superseded",
});

crate::store::text_enum!(ResolutionState, "Unknown resolution state {:?}.", {
    None => "none",
    Pending => "pending",
    Addressed => "addressed",
    Adjudicated => "adjudicated",
    Dismissed => "dismissed",
});

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkMessage {
    pub id: i64,
    pub event_id: i64,
    pub root_task_id: String,
    pub task_revision: i64,
    pub plan_version: i64,
    pub sender_id: String,
    pub sender_generation: u64,
    pub recipient_id: String,
    pub recipient_generation: u64,
    pub kind: MessageKind,
    pub delivery_mode: DeliveryMode,
    pub delivery_state: DeliveryState,
    pub resolution_state: ResolutionState,
    pub reply_to_id: Option<i64>,
    pub ref_message_ids: Vec<i64>,
    pub body: String,
    pub evidence_refs: Vec<String>,
    pub dedupe_key: String,
    pub observed_session_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl WorkMessage {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let sender_gen: i64 = row.get("sender_generation")?;
        let recipient_gen: i64 = row.get("recipient_generation")?;

        Ok(Self {
            id: row.get("id")?,
            event_id: row.get("event_id")?,
            root_task_id: row.get("root_task_id")?,
            task_revision: row.get("task_revision")?,
            plan_version: row.get("plan_version")?,
            sender_id: row.get("sender_id")?,
            sender_generation: sender_gen.max(0) as u64,
            recipient_id: row.get("recipient_id")?,
            recipient_generation: recipient_gen.max(0) as u64,
            kind: row.get("kind")?,
            delivery_mode: row.get("delivery_mode")?,
            delivery_state: row.get("delivery_state")?,
            resolution_state: row.get("resolution_state")?,
            reply_to_id: row.get("reply_to_id")?,
            ref_message_ids: row
                .get::<_, Option<Json<_>>>("ref_message_ids_json")?
                .map(|v| v.0)
                .unwrap_or_default(),
            body: row.get("body")?,
            evidence_refs: row
                .get::<_, Option<Json<_>>>("evidence_refs_json")?
                .map(|v| v.0)
                .unwrap_or_default(),
            dedupe_key: row.get("dedupe_key")?,
            observed_session_id: row.get("observed_session_id")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn to_wire_json(&self) -> Value {
        json!({
            "id": self.id,
            "sender": self.sender_id,
            "recipient": self.recipient_id,
            "kind": self.kind.as_str(),
            "delivery": self.delivery_mode.as_str(),
            "delivery_state": self.delivery_state.as_str(),
            "resolution_state": self.resolution_state.as_str(),
            "reply_to": self.reply_to_id,
            "ref_message_ids": self.ref_message_ids,
            "evidence_refs": self.evidence_refs,
            "summary": self.body,
        })
    }
}

/// Tree projection row used by `task_status`, CLI, TUI, Telegram, and Markdown export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeTreeRow {
    pub node: WorkNode,
    pub completed_children: usize,
    pub active_children: usize,
    pub pending_questions: usize,
    pub pending_disputes: usize,
    pub unread_messages: usize,
    pub depends_on: Vec<String>,
}

impl NodeTreeRow {
    pub fn progress_fraction(&self) -> Option<(usize, usize)> {
        (self.active_children > 0).then_some((self.completed_children, self.active_children))
    }
}

pub(crate) fn serialize_json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).context("Failed to serialize orchestration payload.")
}
