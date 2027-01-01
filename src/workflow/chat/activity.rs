use super::{Thread, existing_chat_store};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{collections::HashMap, path::Path};

/// Unix seconds of the last recorded message for each known ordinary chat.
/// A missing thread or a chat without messages contributes no timestamp.
pub fn latest_messages(repo: &Path, ids: &[String]) -> Result<HashMap<String, i64>> {
    latest_messages_in(repo, &crate::state::home()?, ids)
}

pub(super) fn latest_messages_in(
    repo: &Path,
    home: &Path,
    ids: &[String],
) -> Result<HashMap<String, i64>> {
    ensure!(
        ids.iter().all(|id| crate::valid_id(id)),
        "Invalid thread ID."
    );
    let (_, store) = existing_chat_store(repo, home)?;
    store.read(|db| {
        // Use the chat_messages index in commit order. Clock adjustments must
        // not cause an older message to win over the last committed message.
        let rows = db.rows(
            "SELECT requested.value, m.value,
                    (SELECT created_at FROM events WHERE kind='chat_message'
                     AND json_extract(data,'$.thread_id')=requested.value
                     ORDER BY id DESC LIMIT 1)
             FROM json_each(?1) requested
             JOIN metadata m ON m.key='chat_thread:' || requested.value",
            [serde_json::to_string(ids)?],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Value>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            },
        )?;
        let mut times = HashMap::new();
        for (id, value, at) in rows {
            let thread: Thread = serde_json::from_value(value)?;
            ensure!(
                thread.thread_id == id && thread.task_id.is_none(),
                "Expected an ordinary source thread."
            );
            thread.check_identity(db)?;
            if let Some(at) = at {
                times.insert(id, at);
            }
        }
        Ok(times)
    })
}
