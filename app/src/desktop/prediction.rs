//! Ghost text is never part of the draft, selection, clipboard or undo stack.
mod settings;

use super::Desktop;
use crate::model::{Key, Page};
use gpui::{prelude::*, *};
use gpui_component::input::TextareaState;
use orbita_app::engine::prediction::Config;
use std::{
    ops::Range,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const PREDICTION_LIFETIME: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Prediction {
    root: Option<PathBuf>,
    config: Config,
    form: Option<settings::Form>,
    request: Option<Request>,
    accepted: Option<(EntityId, String)>,
    status: SharedString,
}

struct Request {
    editor: Entity<TextareaState>,
    draft: String,
    context: Conversation,
    expires: Instant,
    _activation: Subscription,
    _stop: CancelOnDrop,
    _task: Task<()>,
    suffix: Option<String>,
}
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(PartialEq)]
struct Conversation {
    project: Option<PathBuf>,
    thread: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
    count: usize,
    last: String,
}

fn tail(text: &str, max: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(max))..]
}

pub(super) fn eligible(text: &str, range: Option<Range<usize>>) -> bool {
    range == Some(text.len()..text.len()) && completable(text)
}

fn completable(text: &str) -> bool {
    text.len() <= 8192 && !text.trim().is_empty() && !text.ends_with(['。', '！', '？', '\n'])
}

impl Desktop {
    fn prediction_context(&self) -> Conversation {
        let chat = self.model.talk.as_ref();
        Conversation {
            project: self.model.library.project().map(ToOwned::to_owned),
            thread: chat.map(|t| t.id.clone()),
            model: self
                .model
                .conversation
                .model
                .clone()
                .or_else(|| chat?.model.clone()),
            thinking: self.model.conversation.thinking.clone(),
            count: chat.map_or(0, |t| t.messages.len()),
            last: chat
                .and_then(|t| {
                    t.messages.iter().rev().find(|m| {
                        matches!(m.author.as_str(), "user" | "assistant")
                            && !m.text.trim().is_empty()
                    })
                })
                .map(|m| format!("{}: {}", m.author, tail(&m.text, 1500)))
                .unwrap_or_default(),
        }
    }

    fn can_predict(&self) -> bool {
        !self.modal() && self.prediction_available()
    }

    fn prediction_available(&self) -> bool {
        !self.quick_pending()
            && !self.quick.menu_open()
            && self.prediction.config.enabled
            && self.model.page == Page::Chat
            && matches!(
                self.model.conversation.view,
                crate::model::conversation::View::Messages
            )
            && self.search.is_none()
            && self.model.busy().is_none()
            && self.model.pending(Page::Chat).is_empty()
            && self.prediction.root.as_deref() == Some(self.model.library.root())
    }

    pub(super) fn cancel_prediction(&mut self, cx: &mut Context<Self>) {
        if self.prediction.request.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn check_prediction(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(req) = &self.prediction.request else {
            return false;
        };
        let focus = req.editor.focus_handle(cx);
        let valid = Instant::now() < req.expires
            && self.can_predict()
            && focus.is_focused(window)
            && focus.is_rendered(window)
            && req.editor.read(cx).selections().len() == 1
            && self.model.value(Key::Message) == req.draft
            && req.editor.read(cx).text() == req.draft.as_str()
            && req.context == self.prediction_context()
            && eligible(&req.draft, super::input::selection(&req.editor, cx));
        if !valid {
            self.cancel_prediction(cx);
        }
        valid
    }

    pub(super) fn schedule_prediction(
        &mut self,
        state: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_prediction(cx);
        if !self.can_predict() || !state.focus_handle(cx).is_focused(window) {
            return;
        }
        let draft = self.model.value(Key::Message);
        // Accepting a suggestion also emits InputEvent::Change. It should
        // persist the new draft without paying for another completion.
        if self
            .prediction
            .accepted
            .take()
            .is_some_and(|(id, text)| state.entity_id() == id && draft == text)
        {
            return;
        }
        if !eligible(draft, super::input::selection(state, cx))
            || state.read(cx).selections().len() != 1
        {
            return;
        }
        let draft = draft.to_owned();
        let context = self.prediction_context();
        let stop = Arc::new(AtomicBool::new(false));
        let token = stop.clone();
        let expires = Instant::now() + PREDICTION_LIFETIME;
        self.prediction.status = "".into();
        let task = cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1050))
                .await;
            let Ok(Some((config, draft, last))) = weak.update_in(cx, |this, window, cx| {
                if token.load(Ordering::Acquire) || !this.check_prediction(window, cx) {
                    return None;
                }
                let req = this.prediction.request.as_ref()?;
                Some((
                    this.prediction.config.clone(),
                    req.draft.clone(),
                    req.context.last.clone(),
                ))
            }) else {
                return;
            };
            let cancel = token.clone();
            let result = cx
                .background_executor()
                .spawn(async move { config.complete(&draft, &last, &cancel) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if token.load(Ordering::Acquire) || !this.check_prediction(window, cx) {
                    return;
                }
                match result {
                    Ok(Some(suffix)) => {
                        this.prediction.request.as_mut().unwrap().suffix = Some(suffix)
                    }
                    Ok(None) => {
                        this.prediction.status = "本次无预测".into();
                        this.cancel_prediction(cx);
                    }
                    Err(error) => {
                        this.prediction.status =
                            orbita::pi::sessions::display_text(&error.to_string()).into();
                        this.cancel_prediction(cx);
                    }
                }
                cx.notify();
            });
            // Clear an idle suggestion even when the editor receives no more events.
            cx.background_executor()
                .timer(expires.saturating_duration_since(Instant::now()))
                .await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !token.load(Ordering::Acquire) {
                    this.cancel_prediction(cx);
                }
            });
        });
        self.prediction.request = Some(Request {
            editor: state.clone(),
            draft,
            context,
            expires,
            _activation: cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.cancel_prediction(cx);
                }
            }),
            _stop: CancelOnDrop(stop),
            _task: task,
            suffix: None,
        });
    }

    pub(super) fn prediction_key(
        &mut self,
        accept: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.check_prediction(window, cx) {
            return;
        }
        if accept {
            let req = self.prediction.request.as_ref().unwrap();
            let Some(text) = req.suffix.clone() else {
                return;
            };
            self.prediction.accepted =
                Some((req.editor.entity_id(), format!("{}{text}", req.draft)));
            req.editor.update(cx, |state, cx| {
                state.replace_text_in_range(None, &text, window, cx)
            });
        }
        self.cancel_prediction(cx);
        cx.stop_propagation();
        window.prevent_default();
    }

    pub(super) fn ghost(
        &self,
        editor: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let req = self
            .prediction
            .request
            .as_ref()
            .filter(|r| &r.editor == editor)?;
        let suffix = req.suffix.clone()?;
        let end = req.draft.encode_utf16().count();
        let caret = editor.update(cx, |state, cx| {
            state.bounds_for_range(end..end, Bounds::default(), window, cx)
        })?;
        Some(
            super::ui::label(
                suffix,
                super::ui::BODY,
                if self.palette.experimental {
                    self.palette.ok
                } else {
                    self.palette.muted.opacity(0.72)
                },
            )
            .absolute()
            .top(caret.origin.y + px(super::input::PAD_Y))
            .left(caret.origin.x + px(super::input::PAD_X))
            .right(px(super::input::PAD_X))
            .overflow_hidden()
            .whitespace_nowrap()
            .line_height(caret.size.height)
            .font_family("PingFang SC"),
        )
    }
}
