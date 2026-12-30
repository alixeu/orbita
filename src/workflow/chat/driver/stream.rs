//! One producer per foreground turn. A slow UI retains one batch, never a queue of frames.
use super::*;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

#[derive(Default)]
struct Shared {
    stop: Arc<AtomicBool>,
    pending: Mutex<Option<ChatBatch>>,
    preview: Mutex<String>,
}

pub struct ChatStream(Arc<Shared>, Option<String>);
pub struct ChatControl(Arc<Shared>);

pub enum ChatOutcome {
    Completed(Value),
    Stopped(Value),
}

#[derive(Default)]
pub struct ChatBatch {
    pub reset: bool,
    pub text: String,
    pub tools_started: usize,
}

pub fn stream_pair() -> (ChatControl, ChatStream) {
    let shared = Arc::new(Shared::default());
    (ChatControl(shared.clone()), ChatStream(shared, None))
}

impl ChatBatch {
    // Cap both sides of the preview. Durable history still uses Pi's settled message.
    pub fn append_preview(target: &mut String, delta: &str) {
        const LIMIT: usize = 128 * 1024;
        if delta.len() >= LIMIT {
            target.clear();
            target.push_str(&delta[delta.ceil_char_boundary(delta.len() - LIMIT)..]);
            return;
        }
        if target.len() + delta.len() > LIMIT {
            let trim = (target.len() + delta.len() - LIMIT).max(target.len() / 4);
            target.drain(..target.ceil_char_boundary(trim));
        }
        target.push_str(delta);
    }
}

impl ChatControl {
    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::Release);
    }

    pub fn stopping(&self) -> bool {
        self.0.stop.load(Ordering::Acquire)
    }

    pub fn drain(&self) -> Option<ChatBatch> {
        self.0.pending.lock().unwrap().take()
    }
}

impl ChatStream {
    /// Read exactly the operator settings used for this chat's Pi invocation.
    pub fn settings(repo: &Path) -> Result<Option<crate::settings::Settings>> {
        rpc::settings(repo)
    }

    pub fn with_thinking(mut self, level: Option<String>) -> Result<Self> {
        if let Some(level) = &level {
            ensure!(
                crate::settings::agents::THINKING.contains(&level.as_str()),
                "Invalid Pi thinking level."
            );
        }
        self.1 = level;
        Ok(self)
    }

    pub(in crate::workflow::chat) fn thinking(&self) -> Option<&str> {
        self.1.as_deref()
    }

    pub(in crate::workflow::chat) fn flag(&self) -> Arc<AtomicBool> {
        self.0.stop.clone()
    }

    // The desktop has one preview pane. Background siblings share cancellation
    // and thinking settings, but keep partial text private to their own run.
    pub(super) fn sibling(&self) -> Self {
        Self(
            Arc::new(Shared {
                stop: self.flag(),
                ..Shared::default()
            }),
            self.1.clone(),
        )
    }

    pub(super) fn take_preview(&self) -> String {
        std::mem::take(&mut *self.0.preview.lock().unwrap())
    }

    pub(in crate::workflow::chat) fn record(&self, kind: &str, frame: &Value) {
        let event = &frame["assistantMessageEvent"];
        let delta = match kind {
            // Pi RPC sends the role on message_start. A message_update carries
            // only usage and assistantMessageEvent. Never preview thinking deltas.
            "message_update"
                if event["type"] == "text_delta"
                    && frame
                        .get("message")
                        .is_none_or(|message| message["role"] == "assistant") =>
            {
                let Some(text) = event["delta"].as_str() else {
                    return;
                };
                Some(text)
            }
            "message_start" if frame["message"]["role"] == "assistant" => None,
            "auto_retry_start" | "tool_execution_start" => None,
            _ => return,
        };
        let mut pending = self.0.pending.lock().unwrap();
        let batch = pending.get_or_insert_with(ChatBatch::default);
        if let Some(text) = delta {
            ChatBatch::append_preview(&mut batch.text, text);
            ChatBatch::append_preview(&mut self.0.preview.lock().unwrap(), text);
        } else if kind == "tool_execution_start" {
            batch.tools_started += 1;
        } else {
            batch.reset = true;
            batch.text.clear();
            self.0.preview.lock().unwrap().clear();
        }
    }

    /// Ask the selected members independently, without a coordinating model turn.
    /// Pass the team digest and root model (including None) from the same displayed history.
    pub fn invite(
        self,
        repo: &Path,
        thread: &str,
        model: Option<&str>,
        message: &str,
        recipients: &[String],
        expected: InvitationContext<'_>,
    ) -> Result<ChatOutcome> {
        let chat = Chat::open(repo)?;
        let stop = self.flag();
        let result = chat.invite(thread, model, message, recipients, expected, Some(self));
        chat.outcome(thread, &stop, result)
    }

    pub fn turn(
        self,
        repo: &Path,
        thread: Option<&str>,
        model: Option<&str>,
        message: Option<&str>,
        answer: Option<&Value>,
        suggest: bool,
    ) -> Result<ChatOutcome> {
        let chat = Chat::open(repo)?;
        let stop = self.flag();
        let id = thread.context("Reserve the chat thread before streaming.")?;
        let result = chat.turn_inner(Some(id), model, message, answer, suggest, Some(self));
        chat.outcome(id, &stop, result)
    }
}

impl Chat {
    fn outcome(&self, id: &str, stop: &AtomicBool, result: Result<Value>) -> Result<ChatOutcome> {
        match result {
            Ok(value) => Ok(ChatOutcome::Completed(value)),
            Err(error)
                if stop.load(Ordering::Acquire)
                    && error.root_cause().to_string() == "Execution was interrupted." =>
            {
                // Read only. Calling turn again could restart unacknowledged work.
                Ok(ChatOutcome::Stopped(self.store.read(|db| history(db, id))?))
            }
            Err(error) => Err(error),
        }
    }
}
