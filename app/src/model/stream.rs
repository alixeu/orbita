use super::*;
use orbita::workflow::chat::{ChatControl, ChatStream, stream_pair};

pub(super) struct Live {
    control: ChatControl,
    generation: String,
    project: PathBuf,
    source: Option<String>,
    resuming_other: bool,
    submitted: Option<orbita_app::chat::Message>,
    text: String,
    tools: usize,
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
        submitted: Option<orbita_app::chat::Message>,
        work: impl FnOnce(&Path, ChatStream) -> Result<Update> + Send + 'static,
    ) -> Result<()> {
        ensure!(self.job.is_none(), "请等待当前操作完成。");
        let repo = self.repo()?;
        let (control, stream) = stream_pair();
        let live = Live {
            control,
            submitted,
            generation: orbita::id(),
            project: repo.clone(),
            source: self.talk.as_ref().map(|chat| chat.id.clone()),
            resuming_other: target != self.talk.as_ref().map(|chat| chat.id.as_str()),
            text: String::new(),
            tools: 0,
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

    pub fn chat_progress(&self) -> Option<(&str, usize)> {
        let live = self.live_chat()?;
        // While switching threads, the old transcript remains on screen until
        // the runtime confirms the target. Never append target text to it.
        Some((
            if live.resuming_other { "" } else { &live.text },
            live.tools,
        ))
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
        if batch.reset {
            live.text.clear();
        }
        orbita::workflow::chat::ChatBatch::append_preview(&mut live.text, &batch.text);
        live.tools += batch.tools_started;
        true
    }
}
