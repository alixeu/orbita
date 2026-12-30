use super::*;
use crate::library::lock_folder;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

const MAX_BYTES: usize = 128 * 1024;

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
pub struct Attachment {
    pub name: String,
    text: String,
}

impl Attachment {
    pub fn load(path: &Path) -> Result<Self> {
        ensure!(path.is_file(), "请选择普通文本文件。");
        let mut text = String::new();
        fs::File::open(path)?
            .take(MAX_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .context("附件仅支持 UTF-8 文本。")?;
        ensure!(
            text.len() <= MAX_BYTES && !text.contains('\0'),
            "附件需要是 128 KiB 以内的文本文件。"
        );
        Ok(Self {
            name: path
                .file_name()
                .context("缺少文件名。")?
                .to_string_lossy()
                .into_owned(),
            text,
        })
    }
}

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
pub(super) struct Saved {
    #[serde(default)]
    recipients: Recipients,
    message: String,
    request: String,
    goal: String,
    model: Option<String>,
    thinking: Option<String>,
    attachment: Option<Attachment>,
}

impl Saved {
    fn read(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(data) => serde_json::from_slice(&data).context("无法恢复会话草稿。"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn remove_if_unchanged(&self, folder: &Path, key: &str) -> Result<()> {
        if self == &Self::default() {
            return Ok(());
        }
        let _lock = lock_folder(folder)?;
        let path = folder.join(key);
        if Self::read(&path)? == *self {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn persist(&self, folder: &Path, path: &Path, previous: &Saved) -> Result<bool> {
        let _lock = lock_folder(folder)?;
        let disk = Self::read(path)?;
        if disk == *self {
            return Ok(true);
        }
        if disk != *previous {
            return Ok(false);
        }
        if self == &Self::default() {
            fs::remove_file(path)?;
        } else {
            let mut file = tempfile::NamedTempFile::new_in(folder)?;
            serde_json::to_writer(&mut file, self)?;
            file.flush()?;
            file.persist(path)?;
        }
        Ok(true)
    }
}

impl Model {
    pub(super) fn flush_previous_chat(&mut self) -> Result<()> {
        self.conversation.pending_save = None;
        if let Some((key, saved)) = &self.conversation.saved {
            let current = self.current_draft();
            if saved != &current {
                let folder = self.library.root().join("chat-drafts");
                self.conversation.draft_conflict =
                    !current.persist(&folder, &folder.join(key), saved)?;
                ensure!(
                    !self.conversation.draft_conflict,
                    "其他窗口已修改草稿。本稿仍在当前窗口，请回到聊天备份本稿并载入磁盘稿。"
                );
                self.conversation.saved = Some((key.clone(), current));
            }
        }
        Ok(())
    }

    fn current_draft(&self) -> Saved {
        Saved {
            recipients: self.conversation.recipients.clone(),
            message: self.value(Key::Message).into(),
            request: self.value(REQUEST).into(),
            goal: self.value(GOAL).into(),
            model: self.conversation.model.clone(),
            thinking: self.conversation.thinking.clone(),
            attachment: self.conversation.attachment.clone(),
        }
    }

    fn load_chat_draft(&mut self) -> Result<Option<String>> {
        let Some(project) = self.library.project() else {
            return Ok(None);
        };
        let thread = self.talk.as_ref().map(|chat| chat.id.as_str());
        let key = orbita::settings::digest(&serde_json::json!([project, thread]));
        let folder = self.library.root().join("chat-drafts");
        let path = folder.join(&key);
        if self
            .conversation
            .saved
            .as_ref()
            .is_none_or(|(prev, _)| *prev != key)
        {
            let mut saved = Saved::read(&path)?;
            // Adopting an unbound draft must not silently replace an existing project draft.
            let current = self.current_draft();
            if current == Saved::default() {
                self.restore_draft(&saved);
            } else if saved != current && saved != Saved::default() {
                self.conversation.draft_conflict = true;
                saved = Saved::default();
            }
            self.conversation.pending_save = None;
            self.conversation.saved = Some((key.clone(), saved));
        }
        Ok(Some(key))
    }

    fn restore_draft(&mut self, saved: &Saved) {
        for (key, text) in [
            (Key::Message, &saved.message),
            (REQUEST, &saved.request),
            (GOAL, &saved.goal),
        ] {
            if text.is_empty() {
                self.inputs.remove(&key);
            } else {
                self.inputs.insert(key, text.clone());
            }
        }
        self.conversation.recipients = saved.recipients.clone();
        self.conversation.model = saved.model.clone();
        self.conversation.thinking = saved.thinking.clone();
        self.conversation.attachment = saved.attachment.clone();
    }

    pub(super) fn recover_chat_draft(&mut self) -> Result<()> {
        ensure!(self.conversation.draft_conflict, "当前草稿没有冲突。");
        let key = self.load_chat_draft()?.context("请先打开原项目。")?;
        let folder = self.library.root().join("chat-drafts");
        let _lock = lock_folder(&folder)?;
        let disk = Saved::read(&folder.join(&key))?;
        let mut backup = tempfile::Builder::new()
            .prefix("backup-")
            .suffix(".json")
            .tempfile_in(&folder)?;
        serde_json::to_writer_pretty(&mut backup, &self.current_draft())?;
        backup.flush()?;
        let (_, path) = backup.keep()?;
        self.restore_draft(&disk);
        self.conversation.saved = Some((key, disk));
        self.conversation.draft_conflict = false;
        self.conversation.pending_save = None;
        self.discard_suggestion();
        self.notice = format!("已载入磁盘稿。原草稿已备份到 {}", path.display());
        Ok(())
    }

    pub fn schedule_chat_draft(&mut self) -> Result<Option<String>> {
        if self.load_chat_draft()?.is_none() || self.conversation.draft_conflict {
            return Ok(None);
        }
        let current = self.current_draft();
        if self
            .conversation
            .saved
            .as_ref()
            .is_some_and(|(_, saved)| saved == &current)
        {
            self.conversation.pending_save = None;
            return Ok(None);
        }
        if self
            .conversation
            .pending_save
            .as_ref()
            .is_some_and(|(_, saved)| saved == &current)
        {
            return Ok(None);
        }
        let token = orbita::id();
        self.conversation.pending_save = Some((token.clone(), current));
        Ok(Some(token))
    }

    pub fn flush_chat_draft(&mut self, token: &str) -> Result<()> {
        if self
            .conversation
            .pending_save
            .as_ref()
            .is_some_and(|(pending, _)| pending == token)
        {
            self.sync_chat_draft()?;
        }
        Ok(())
    }

    pub fn sync_chat_draft(&mut self) -> Result<()> {
        if self.load_chat_draft()?.is_none() {
            return Ok(());
        }
        ensure!(
            !self.conversation.draft_conflict,
            "草稿存在冲突，请先备份本稿并载入磁盘稿。"
        );
        self.flush_previous_chat()
    }

    pub(super) fn submitted_message(&self, message: &str) -> Result<String> {
        let Some(file) = &self.conversation.attachment else {
            return Ok(message.to_owned());
        };
        ensure!(file.text.len() <= MAX_BYTES, "附件超过 128 KiB。");
        Ok(format!(
            "{message}\n\nUser attachment (JSON data)\n{}",
            serde_json::to_string(file)?
        ))
    }
}
