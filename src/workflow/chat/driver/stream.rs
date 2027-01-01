//! One pending batch per foreground session, including each named assistant.
use super::*;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

#[derive(Default)]
struct Shared {
    stop: Arc<AtomicBool>,
    pending: Mutex<Option<ChatBatch>>,
    preview: Mutex<String>,
    trace: Mutex<Trace>,
    assistants: Mutex<Vec<AssistantStreamEntry>>,
}

type AssistantStreamEntry = (String, String, String, Arc<Shared>);

#[derive(Default)]
struct Trace {
    progress: String,
    tools: Vec<LiveTool>,
}

#[derive(Clone)]
pub struct LiveTool {
    id: String,
    pub name: String,
    pub nested: bool,
    pub status: &'static str,
    pub output_bytes: Option<usize>,
}

#[derive(Clone)]
pub struct ChatStream(Arc<Shared>, Option<String>);

pub struct AssistantUpdate {
    pub thread: String,
    pub role: String,
    pub name: String,
    pub batch: ChatBatch,
}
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
    pub progress: Option<String>,
    pub tools: Option<Vec<LiveTool>>,
    pub thinking: Option<bool>,
    pub assistants: Vec<AssistantUpdate>,
    pub phase: Option<String>,
}

pub fn stream_pair() -> (ChatControl, ChatStream) {
    let shared = Arc::new(Shared::default());
    (ChatControl(shared.clone()), ChatStream(shared, None))
}

impl ChatBatch {
    pub fn apply(&mut self, update: Self) {
        for assistant in update.assistants {
            if let Some(current) = self
                .assistants
                .iter_mut()
                .find(|a| a.thread == assistant.thread)
            {
                current.batch.apply(assistant.batch);
            } else {
                self.assistants.push(assistant);
            }
        }
        if update.reset {
            self.text.clear();
            self.phase = None;
        }
        if update.phase.is_some() {
            self.phase = update.phase;
        }
        Self::append_preview(&mut self.text, &update.text);
        self.tools_started += update.tools_started;
        if update.progress.is_some() {
            self.progress = update.progress;
        }
        if update.tools.is_some() {
            self.tools = update.tools;
        }
        if update.thinking.is_some() {
            self.thinking = update.thinking;
        }
    }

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
        let mut pending = self.0.pending.lock().unwrap().take();
        for (thread, role, name, child) in self.0.assistants.lock().unwrap().iter() {
            if let Some(batch) = child.pending.lock().unwrap().take() {
                pending
                    .get_or_insert_with(ChatBatch::default)
                    .assistants
                    .push(AssistantUpdate {
                        thread: thread.clone(),
                        role: role.clone(),
                        name: name.clone(),
                        batch,
                    });
            }
        }
        pending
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

    pub(super) fn assistant(&self, thread: &str, member: &Member) -> Self {
        let shared = Arc::new(Shared {
            stop: self.flag(),
            ..Shared::default()
        });
        self.0.assistants.lock().unwrap().push((
            thread.to_owned(),
            member.id.clone(),
            member.name.clone(),
            shared.clone(),
        ));
        Self(shared, self.1.clone())
    }

    // Publish only after the task and its notification have committed.
    pub(super) fn settled(&self, phase: String, text: Option<&str>) {
        let mut pending = self.0.pending.lock().unwrap();
        let batch = pending.get_or_insert_with(ChatBatch::default);
        batch.reset = true;
        batch.text.clear();
        if phase == "completed"
            && let Some(text) = text
        {
            ChatBatch::append_preview(&mut batch.text, text);
        }
        batch.phase = Some(phase);
        batch.thinking = Some(false);
    }

    pub(super) fn begin_run(&self) {
        let mut pending = self.0.pending.lock().unwrap();
        self.take_preview();
        *self.0.trace.lock().unwrap() = Trace::default();
        *pending = Some(ChatBatch {
            reset: true,
            progress: Some(String::new()),
            tools: Some(Vec::new()),
            thinking: Some(false),
            ..Default::default()
        });
    }

    pub(super) fn progress(&self) -> String {
        self.0.trace.lock().unwrap().progress.clone()
    }

    pub(super) fn output_bytes(&self, id: &str) -> Option<usize> {
        self.0
            .trace
            .lock()
            .unwrap()
            .tools
            .iter()
            .find(|tool| tool.id == id)?
            .output_bytes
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
            "message_update"
                if matches!(
                    event["type"].as_str(),
                    Some("thinking_start" | "thinking_end")
                ) =>
            {
                None
            }
            "message_end"
                if frame["message"]["role"] == "assistant"
                    && frame["message"]["stopReason"] == "toolUse" =>
            {
                None
            }
            "auto_retry_start" | "tool_execution_start" | "tool_execution_end" => None,
            _ => return,
        };
        let mut pending = self.0.pending.lock().unwrap();
        let batch = pending.get_or_insert_with(ChatBatch::default);
        // Only expose the phase of reasoning. Never copy thinking content or signatures.
        batch.thinking = Some(kind == "message_update" && event["type"] == "thinking_start");
        if let Some(text) = delta {
            ChatBatch::append_preview(&mut batch.text, text);
            ChatBatch::append_preview(&mut self.0.preview.lock().unwrap(), text);
        } else if kind.starts_with("tool_execution_") {
            let mut trace = self.0.trace.lock().unwrap();
            if kind == "tool_execution_start" {
                batch.tools_started += 1;
                if let Some(id) = frame["toolCallId"].as_str() {
                    trace.tools.push(LiveTool {
                        id: id.to_owned(),
                        name: super::display_tool_name(&frame["toolName"]).to_owned(),
                        nested: frame["parentToolCallId"].is_string(),
                        status: "running",
                        output_bytes: None,
                    });
                }
            } else if let Some(tool) = trace
                .tools
                .iter_mut()
                .rev()
                .find(|tool| frame["toolCallId"] == tool.id)
            {
                tool.status = match frame["isError"].as_bool() {
                    Some(true) => "error",
                    Some(false) => "ok",
                    None => "unknown",
                };
                tool.output_bytes = frame["result"]["content"].as_array().map(|blocks| {
                    blocks
                        .iter()
                        .filter(|b| b["type"] == "text")
                        .filter_map(|b| b["text"].as_str())
                        .map(str::len)
                        .sum()
                });
            }
            batch.tools = Some(trace.tools.clone());
        } else if kind == "message_update" {
            // The phase change above is the whole update.
        } else {
            if kind == "message_end" {
                let public = crate::array_items(&frame["message"]["content"])
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<String>();
                if !public.trim().is_empty() {
                    let mut trace = self.0.trace.lock().unwrap();
                    if !trace.progress.is_empty() {
                        trace.progress.push('\n');
                    }
                    ChatBatch::append_preview(&mut trace.progress, &crate::redact(public.trim()));
                    batch.progress = Some(trace.progress.clone());
                }
            }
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
                Ok(ChatOutcome::Stopped(self.projected_history(id)?))
            }
            Err(error) => Err(error),
        }
    }
}
