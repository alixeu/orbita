//! Single-writer lock per target node partition for arbitrary-depth trees.
//! - Synchronous blocking questions jump ahead of queued non-blocking turns (never preempt active).
//! - Waiting behind an active parent immediately parks the worker and returns its host slot.
//! - Compatible review turns already queued for the same parent can batch via `take_reviews`.
//! - Independent nodes isolate their parent partition by `requester_node_id`.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Condvar, LazyLock, Mutex},
    time::Duration,
};

use anyhow::Result;
use serde_json::Value;

use crate::process::Deadline;

pub(crate) type PartitionKey = (String, Option<String>, String);
static INBOXES: LazyLock<Mutex<HashMap<PartitionKey, Inbox>>> = LazyLock::new(Mutex::default);
static RELEASED: Condvar = Condvar::new();

pub enum TurnKind {
    Blocking,
    Coordination,
    Review {
        contract: String,
        payload: Option<Value>,
    },
}

#[derive(Default)]
struct Inbox {
    active: bool,
    waiting: VecDeque<(String, TurnKind)>,
}

pub struct NodeTurn {
    key: PartitionKey,
    ticket: String,
}

impl NodeTurn {
    pub(crate) fn acquire(
        run_id: &str,
        target_node_id: &str,
        requester_node_id: &str,
        isolated: bool,
        kind: TurnKind,
        deadline: &Deadline<'_>,
    ) -> Result<Self> {
        let key = (
            run_id.to_owned(),
            isolated.then(|| requester_node_id.to_owned()),
            target_node_id.to_owned(),
        );
        let turn = Self {
            key,
            ticket: crate::id(),
        };
        let mut inboxes = INBOXES.lock().unwrap_or_else(|e| e.into_inner());
        let inbox = inboxes.entry(turn.key.clone()).or_default();
        let mut pos = inbox.waiting.len();
        if matches!(kind, TurnKind::Blocking) {
            pos = inbox
                .waiting
                .iter()
                .enumerate()
                .skip(usize::from(inbox.active))
                .find(|(_, (_, m))| !matches!(m, TurnKind::Blocking))
                .map_or(pos, |(i, _)| i);
        }
        inbox.waiting.insert(pos, (turn.ticket.clone(), kind));
        let wait_for_slot = (pos > 0).then(super::scheduler::suspend).transpose()?;
        while inboxes[&turn.key].waiting[0].0 != turn.ticket {
            let wait = deadline.remaining()?.min(Duration::from_millis(250));
            crate::process::monitor::progress();
            inboxes = RELEASED
                .wait_timeout(inboxes, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        inboxes.get_mut(&turn.key).unwrap().active = true;
        drop(inboxes);
        if let Some(wait) = wait_for_slot {
            wait.resume(deadline)?;
        }
        Ok(turn)
    }

    pub fn take_reviews(&self) -> Vec<(String, Value)> {
        let mut inboxes = INBOXES.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = inboxes.get_mut(&self.key).unwrap().waiting.iter_mut();
        let Some((
            _,
            TurnKind::Review {
                contract,
                payload: Some(_),
            },
        )) = entries.next()
        else {
            return Vec::new();
        };
        entries
            .filter_map(|(ticket, msg)| match msg {
                TurnKind::Review {
                    contract: other,
                    payload,
                } if other == contract => payload.take().map(|p| (ticket.clone(), p)),
                _ => None,
            })
            .collect()
    }

    pub fn waiting(&self, ticket: &str) -> bool {
        let inboxes = INBOXES.lock().unwrap_or_else(|e| e.into_inner());
        inboxes[&self.key]
            .waiting
            .iter()
            .any(|(id, _)| id == ticket)
    }

    #[cfg(test)]
    pub(crate) fn partition_key(&self) -> PartitionKey {
        self.key.clone()
    }

    #[cfg(test)]
    pub(crate) fn queue_len(&self) -> usize {
        INBOXES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.key)
            .map_or(0, |inbox| inbox.waiting.len())
    }

    #[cfg(test)]
    pub(crate) fn has_partition(key: &PartitionKey) -> bool {
        INBOXES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(key)
    }
}

impl Drop for NodeTurn {
    fn drop(&mut self) {
        let mut inboxes = INBOXES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(inbox) = inboxes.get_mut(&self.key) {
            if inbox
                .waiting
                .front()
                .is_some_and(|(id, _)| *id == self.ticket)
            {
                inbox.active = false;
            }
            inbox.waiting.retain(|(id, _)| *id != self.ticket);
            if inbox.waiting.is_empty() {
                inboxes.remove(&self.key);
            }
        }
        RELEASED.notify_all();
    }
}
