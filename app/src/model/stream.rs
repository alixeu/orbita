use super::*;
use orbita::workflow::chat::{ChatBatch, ChatControl, ChatStream, stream_pair};

pub(super) struct Live {
    control: ChatControl,
    generation: String,
    project: PathBuf,
    source: Option<String>,
    resuming_other: bool,
    structured_reply: bool,
    submitted: Option<orbita_app::chat::Message>,
    batch: ChatBatch,
}

impl Live {
    pub(super) fn current(&self, model: &Model) -> bool {
        model.library.project() == Some(self.project.as_path())
            && model.talk.as_ref().map(|chat| &chat.id) == self.source.as_ref()
    }
}

impl Model {
    pub(super) fn spawn_chat(
        &mut self,
        label: &'static str,
        target: Option<&str>,
        structured_reply: bool,
        submitted: Option<orbita_app::chat::Message>,
        work: impl FnOnce(&Path, ChatStream) -> Result<Update> + Send + 'static,
    ) -> Result<()> {
        ensure!(self.job.is_none(), "请等待当前操作完成。");
        let repo = self.repo()?;
        let (control, stream) = stream_pair();
        let live = Live {
            control,
            submitted,
            structured_reply,
            generation: orbita::id(),
            project: repo.clone(),
            source: self.talk.as_ref().map(|chat| chat.id.clone()),
            resuming_other: target != self.talk.as_ref().map(|chat| chat.id.as_str()),
            batch: ChatBatch::default(),
        };
        self.spawn_worker(label, JobKind::Chat(Box::new(live)), move || {
            work(&repo, stream)
        })
    }

    fn live_chat(&self) -> Option<&Live> {
        match &self.job.as_ref()?.kind {
            JobKind::Chat(live) if live.current(self) => Some(live),
            _ => None,
        }
    }

    pub fn chat_submission(&self) -> Option<(&str, &orbita_app::chat::Message)> {
        let live = self.live_chat()?;
        Some((&live.generation, live.submitted.as_ref()?))
    }

    // The editor compares and initializes from the same presentation value.
    // An untouched empty next-message field never overwrites the saved submission.
    pub fn editor_value(&self, key: Key) -> &str {
        if key == Key::Message
            && self.chat_submission().is_some()
            && !self.conversation.edited_during_turn
        {
            ""
        } else {
            self.value(key)
        }
    }

    pub fn chat_progress(&self) -> Option<(&str, usize)> {
        let live = self.live_chat()?;
        // While switching threads, the old transcript remains on screen until
        // the runtime confirms the target. Never append target text to it.
        Some(if live.resuming_other {
            ("", 0)
        } else {
            (
                &live.batch.text,
                live.batch.tools.as_ref().map_or(0, Vec::len),
            )
        })
    }

    pub fn structured_chat_reply(&self) -> bool {
        self.live_chat().is_some_and(|live| live.structured_reply)
    }

    pub fn chat_activity(&self) -> Option<&ChatBatch> {
        let live = self.live_chat()?;
        (!live.resuming_other).then_some(&live.batch)
    }

    pub fn chat_stop_token(&self) -> Option<&str> {
        let live = self.live_chat()?;
        (!live.control.stopping()).then_some(&live.generation)
    }

    pub(super) fn stop_chat(&mut self, generation: &str) -> Result<()> {
        ensure!(
            self.chat_stop_token() == Some(generation),
            "该轮回复已结束或已切换。"
        );
        if let Some(Job {
            kind: JobKind::Chat(live),
            label,
            ..
        }) = &mut self.job
        {
            live.control.stop();
            *label = "正在停止回复";
        }
        Ok(())
    }

    pub(super) fn poll_chat(&mut self) -> bool {
        if self.chat_stop_token().is_none() {
            return false;
        }
        let Some(Job {
            kind: JobKind::Chat(live),
            ..
        }) = &mut self.job
        else {
            return false;
        };
        let Some(batch) = live.control.drain() else {
            return false;
        };
        live.batch.apply(batch);
        true
    }
}
