use super::*;

impl Desktop {
    pub(super) fn attach_text(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.busy().is_some() {
            return;
        }
        let project = self.model.library.project().map(ToOwned::to_owned);
        let thread = self.model.talk.as_ref().map(|chat| chat.id.clone());
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("附加 UTF-8 文本 · 最大 128 KiB".into()),
        });
        cx.spawn_in(window, async move |desktop, cx| {
            let selection = match picker.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Ok(None)) => return,
                _ => {
                    let _ = desktop.update_in(cx, |this, window, cx| {
                        this.error(anyhow::anyhow!("无法打开文件选择器。"), window, cx)
                    });
                    return;
                }
            };
            let Some(path) = selection else { return };
            let result = cx
                .background_executor()
                .spawn(async move { conversation::Attachment::load(&path) })
                .await;
            let _ = desktop.update_in(cx, |this, window, cx| {
                if this.model.page != Page::Chat
                    || !matches!(this.model.conversation.view, View::Messages)
                    || this.model.busy().is_some()
                    || this.model.library.project() != project.as_deref()
                    || this.model.talk.as_ref().map(|chat| &chat.id) != thread.as_ref()
                {
                    return;
                }
                match result {
                    Ok(file) => {
                        this.model.conversation.attachment = Some(file);
                        cx.notify();
                    }
                    Err(error) => this.error(error, window, cx),
                }
            });
        })
        .detach();
    }
}
