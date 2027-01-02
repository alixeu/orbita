mod board;
mod build;
mod collection;
mod files;
mod input;
mod inspector;
mod live;
mod operations;
mod prediction;
mod quick;
mod rules;
mod shell;
mod sidebar;
mod stop;
mod ui;
mod work;

use crate::model::{
    Action, Model, Page,
    preferences::Preference,
    studio::{Command as Studio, View},
};
use gpui::{prelude::*, *};
use gpui_component::Root;
use prism_ui::{ActivePrism, ColorMode, PerformancePolicy, Prism, PrismSettings, VisualLanguage};
use std::{path::PathBuf, time::Duration};

#[derive(Default)]
enum ComposerBranchCache {
    #[default]
    Empty,
    Loading {
        project: PathBuf,
        request: u64,
    },
    Ready {
        project: PathBuf,
        branch: Option<String>,
    },
}

impl ComposerBranchCache {
    fn project(&self) -> Option<&std::path::Path> {
        match self {
            Self::Empty => None,
            Self::Loading { project, .. } | Self::Ready { project, .. } => Some(project),
        }
    }
}

struct Desktop {
    model: Model,
    composer_branch_cache: ComposerBranchCache,
    composer_branch_request: u64,
    last_page: Page,
    collection: collection::Collection,
    quick: quick::Quick,
    palette: ui::Palette,
    board: board::Board,
    demo: Option<Box<board::Demo>>,
    build: build::Build,
    inspector: inspector::Inspector,
    rules: rules::Rules,
    live: live::Live,
    work: work::Work,
    sidebar: sidebar::Sidebar,
    shell: shell::Shell,
    operations: operations::Operations,
    inputs: input::Inputs,
    prediction: prediction::Prediction,
    focus: FocusHandle,
    popup: FocusHandle,
    chat_info_previous: Option<WeakFocusHandle>,
    search: Option<Entity<gpui_component::input::InputState>>,
    appearance: Option<bool>,
    tick_timer: Option<Task<()>>,
    closing: bool,
    dragging: bool,
}

impl Desktop {
    fn new(model: Model, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_focus_lost(window, |this, window, cx| {
            window.focus(this.default_focus(), cx)
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.invalidate_composer_branch();
                this.collection.reload(this.model.library.root());
                cx.notify();
            }
        })
        .detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.can_close(window, cx))
                .unwrap_or(true)
        });
        let last_page = model.page;
        let mut this = Self {
            collection: collection::Collection::load(&model),
            palette: ui::palette(cx),
            model,
            composer_branch_cache: ComposerBranchCache::default(),
            composer_branch_request: 0,
            last_page,
            quick: Default::default(),
            focus,
            popup: cx.focus_handle(),
            chat_info_previous: None,
            board: Default::default(),
            demo: None,
            build: Default::default(),
            inspector: Default::default(),
            rules: Default::default(),
            live: Default::default(),
            work: Default::default(),
            sidebar: Default::default(),
            shell: shell::Shell::default(),
            operations: Default::default(),
            inputs: Default::default(),
            prediction: Default::default(),
            search: None,
            tick_timer: None,
            closing: false,
            dragging: false,
            appearance: match std::env::var("ORBITA_APPEARANCE").as_deref() {
                Ok("dark") if cfg!(debug_assertions) => Some(true),
                Ok("light") if cfg!(debug_assertions) => Some(false),
                _ => None,
            },
        };
        this.ensure_prediction_config();
        this.apply_theme(window, cx);
        this.schedule_tick(window, cx);
        this
    }

    fn invalidate_composer_branch(&mut self) {
        self.composer_branch_cache = ComposerBranchCache::Empty;
    }

    fn sync_composer_branch_context(&mut self) {
        let entered_chat = self.model.page == Page::Chat && self.last_page != Page::Chat;
        self.last_page = self.model.page;
        let selected_project = self.model.library.project();
        let project_changed = self
            .composer_branch_cache
            .project()
            .is_some_and(|cached| Some(cached) != selected_project);
        if entered_chat || project_changed {
            self.invalidate_composer_branch();
        }
    }

    pub(in crate::desktop) fn composer_branch(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let Some(project) = self.model.library.project().map(PathBuf::from) else {
            if !matches!(&self.composer_branch_cache, ComposerBranchCache::Empty) {
                self.invalidate_composer_branch();
            }
            return None;
        };
        match &self.composer_branch_cache {
            ComposerBranchCache::Ready {
                project: cached,
                branch,
            } if cached == &project => return branch.clone(),
            ComposerBranchCache::Loading {
                project: cached, ..
            } if cached == &project => return None,
            _ => {}
        }

        self.composer_branch_request = self.composer_branch_request.wrapping_add(1);
        let request = self.composer_branch_request;
        self.composer_branch_cache = ComposerBranchCache::Loading {
            project: project.clone(),
            request,
        };
        let query_project = project.clone();
        cx.spawn(async move |weak, cx| {
            let branch = cx
                .background_executor()
                .spawn(async move { orbita_app::engine::composer_branch(&query_project) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let current_project = this.model.library.project();
                let current_request = matches!(
                    &this.composer_branch_cache,
                    ComposerBranchCache::Loading {
                        project: cached,
                        request: active,
                    } if cached == &project && *active == request
                );
                if current_project != Some(project.as_path()) || !current_request {
                    return;
                }
                this.composer_branch_cache = ComposerBranchCache::Ready { project, branch };
                cx.notify();
            });
        })
        .detach();
        None
    }

    fn apply_theme(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let experimental = self.model.preference(Preference::Experimental) == 1;
        if ui::ink::enabled(cx) != experimental {
            cx.set_global(ui::ink::Enabled(experimental));
        }
        if !experimental || self.model.page != Page::Run {
            self.live.replay = None;
        }
        let glass = if experimental {
            2
        } else {
            self.model.preference(Preference::Glass)
        };
        let scale = [15. / 16., 1., 17. / 16.][self.model.preference(Preference::Text)];
        let settings = PrismSettings {
            brand: experimental.then(|| prism_ui::Rgba::hex(ui::ink::RED)),
            color_mode: match (experimental, self.appearance) {
                (true, _) | (_, Some(true)) => ColorMode::Dark,
                (_, Some(false)) => ColorMode::Light,
                (_, None) => ColorMode::System,
            },
            performance_policy: if glass == 1 {
                PerformancePolicy::Performance
            } else {
                PerformancePolicy::Balanced
            },
            reduce_transparency: (glass == 2).then_some(true),
            reduce_motion: if cx.try_global::<BackgroundFrames>().is_some() {
                (!experimental).then_some(true)
            } else {
                cx.prism().settings().reduce_motion
            },
            text_size: ui::BODY * scale,
            ..*cx.prism().settings()
        };
        if settings != *cx.prism().settings() {
            Prism::update(cx, |current| *current = settings);
        }
    }

    fn default_focus(&self) -> &FocusHandle {
        if self.demo.is_some() {
            &self.focus
        } else if self.search.is_some() || self.modal() {
            &self.popup
        } else {
            &self.focus
        }
    }

    fn can_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing {
            return false;
        }
        self.flush_inputs(cx);
        if let Some(status) = self.model.active_work() {
            drop(window.prompt(
                PromptLevel::Info,
                status,
                Some("请等待当前操作结束再退出。"),
                &["好"],
                cx,
            ));
            return false;
        }
        if !self.model.has_unsaved_inputs() && !self.collection.has_draft(cx) {
            return true;
        }
        self.closing = true;
        let choice = window.prompt(
            PromptLevel::Warning,
            "放弃未保存的内容并退出？",
            Some("未保存的草稿、简报、会话输入和待答内容将丢失。已保存的副本不受影响。"),
            &["继续编辑", "放弃并退出"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let discard = matches!(choice.await, Ok(1));
            let _ = weak.update_in(cx, |this, window, _| {
                this.closing = false;
                if discard && this.model.active_work().is_none() {
                    window.remove_window();
                }
            });
        })
        .detach();
        false
    }

    fn on_click(
        cx: &Context<Self>,
        action: Action,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |this, _, window, cx| this.dispatch(action.clone(), window, cx))
    }

    fn dispatch(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.demo.is_some() {
            return;
        }
        if matches!(action, Action::Send) && self.quick_pending() {
            self.model.notice = "请先采用或关闭输入建议，再发送消息。".into();
            cx.notify();
            return;
        }
        if self.search.take().is_some() {
            window.focus(&self.focus, cx);
        }
        self.flush_inputs(cx);
        if self.file_action(&action, window, cx) {
            cx.notify();
            return;
        }
        self.perform(action, window, cx);
    }

    fn perform(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let switching = matches!(
            action,
            Action::Select(_)
                | Action::SaveTemplate
                | Action::Studio(
                    Studio::Home
                        | Studio::Resume
                        | Studio::Restore(_)
                        | Studio::Open(_)
                        | Studio::OpenRecording { .. }
                        | Studio::Manual
                        | Studio::Generate
                        | Studio::GenerateKind(_)
                        | Studio::Duplicate
                        | Studio::Copy(_)
                )
        );
        let page = self.model.page;
        let modal = self.modal();
        let was_chat_info = self.chat_info_open();
        let home_requested = matches!(action, Action::Studio(Studio::Home));
        let browsing = matches!(action, Action::Collection);
        let workflow_library = matches!(action, Action::Go(Page::Library));
        if let Err(err) = self.model.perform(action) {
            self.error(err, window, cx);
            return;
        }
        if self.model.page == Page::Library
            && (page != Page::Library || browsing || workflow_library)
        {
            self.enter_collection(browsing, window, cx);
        } else if page == Page::Library && self.model.page != page {
            self.collection.compose.cancel();
        }
        if switching {
            self.board = Default::default();
        }
        self.build.sync_starter(&self.model, home_requested);
        if !was_chat_info && self.chat_info_open() {
            self.chat_info_previous = window.focused(cx).map(|handle| handle.downgrade());
        }
        if was_chat_info && !self.chat_info_open() {
            // Opening a linked task leaves the conversation. Only restore on dismissal.
            let previous = self
                .chat_info_previous
                .take()
                .filter(|_| self.model.page == Page::Chat && !self.modal())
                .and_then(|handle| handle.upgrade())
                .filter(|handle| handle.is_rendered(window));
            window.focus(
                previous.as_ref().unwrap_or_else(|| self.default_focus()),
                cx,
            );
        } else if page != self.model.page || modal || self.modal() {
            window.focus(self.default_focus(), cx);
        }
        self.after_update(window, cx);
    }

    fn error(&mut self, err: anyhow::Error, window: &mut Window, cx: &mut Context<Self>) {
        let message = orbita::pi::sessions::display_text(&format!("{err:#}"));
        drop(window.prompt(
            PromptLevel::Warning,
            "无法完成操作",
            Some(&message),
            &["好"],
            cx,
        ));
        self.after_update(window, cx);
    }

    fn after_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_composer_branch_context();
        self.apply_theme(window, cx);
        self.sync_inputs(window, cx);
        // A retained editor handle can outlive its rendered element when a sheet changes.
        cx.on_next_frame(window, |this, w, c| {
            let target = this.default_focus();
            if !target.contains_focused(w, c) {
                w.focus(target, c);
            }
        });
        self.schedule_tick(window, cx);
        cx.notify();
    }

    fn schedule_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Replacing this handle cancels a stale idle wake when the user starts
        // work or leaves the task. Idle retries need no frame-by-frame polling.
        if self.demo.is_some() {
            return;
        }
        let delay = if self.model.active_work().is_some() {
            Duration::from_millis(100)
        } else if let Some(at) = self.model.run_refresh_at() {
            Duration::from_secs(at.saturating_sub(orbita::now()).clamp(0, 300) as u64)
        } else {
            self.tick_timer = None;
            return;
        };
        self.tick_timer = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(delay).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let page = this.model.page;
                // Sidebar-only progress must not resync editors or move focus.
                match this.model.poll_background() {
                    Ok(true) => cx.notify(),
                    Ok(false) => (),
                    Err(error) => return this.error(error, window, cx),
                }
                match this.model.tick() {
                    Ok(true) => {
                        if page != this.model.page {
                            window.focus(&this.focus, cx);
                        }
                        this.after_update(window, cx);
                        window.refresh();
                    }
                    Ok(false) => this.schedule_tick(window, cx),
                    Err(err) => {
                        this.error(err, window, cx);
                        window.refresh();
                    }
                }
            });
        }));
    }

    fn page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.build.sync_starter(&self.model, false);
        match self.model.page {
            Page::Studio
                if self.model.studio.draft.is_some() && self.model.studio.view == View::Graph =>
            {
                self.board_view(window, cx)
            }
            Page::Studio | Page::Library | Page::Blank | Page::Preview | Page::Pick => {
                self.build_view(window, cx)
            }
            Page::Run => self.live_view(window, cx),
            Page::Chat | Page::Launch | Page::Decision | Page::History => {
                self.work_view(window, cx)
            }
            Page::Agent | Page::Controls | Page::Review | Page::Details | Page::Activity => {
                self.operations_view(window, cx)
            }
        }
    }
}

fn window_size(value: &str) -> Size<Pixels> {
    let parsed = value
        .split_once('x')
        .and_then(|(w, h)| Some((w.parse::<u16>().ok()?, h.parse::<u16>().ok()?)));
    let (w, h) = parsed.unwrap_or((1280, 800));
    size(px(w.max(1000) as f32), px(h.max(650) as f32))
}

fn startup_message(error: &anyhow::Error, home: &std::path::Path) -> String {
    let reason = if let Some(json) = error.downcast_ref::<serde_json::Error>() {
        format!(
            "{}\nlibrary.json 格式错误，第 {} 行，第 {} 列。",
            error,
            json.line(),
            json.column()
        )
    } else {
        format!("{error:#}")
    };
    let reason = reason.replace(home.to_string_lossy().as_ref(), "~");
    orbita::pi::sessions::display_text(&format!(
        "{reason}\n\n请检查目录权限和文件内容，修复后重试。原有文件不会被重置。"
    ))
}

fn desktop_root(model: Model, window: &mut Window, cx: &mut Context<Root>) -> Root {
    let desktop = cx.new(|cx| Desktop::new(model, window, cx));
    Root::new(desktop, window, cx)
}

fn workspace_root(home: std::path::PathBuf, window: &mut Window, cx: &mut Context<Root>) -> Root {
    cx.observe_window_activation(window, |_, window, cx| Prism::sync_system(window, cx))
        .detach();
    match crate::open_desktop_workspace(&home) {
        Ok(model) => desktop_root(model, window, cx),
        Err(error) => {
            let detail = startup_message(&error, &home);
            cx.on_next_frame(window, move |_, window, cx| {
                let response = window.prompt(
                    PromptLevel::Critical,
                    "无法打开工作流库",
                    Some(&detail),
                    &["重试", "退出"],
                    cx,
                );
                cx.spawn_in(window, async move |weak, cx| {
                    let retry = matches!(response.await, Ok(0));
                    let _ = weak.update_in(cx, |_, window, cx| {
                        if retry {
                            window.replace_root(cx, move |w, c| workspace_root(home, w, c));
                        } else {
                            window.remove_window();
                        }
                    });
                })
                .detach();
            });
            Root::new(cx.new(|_| Empty), window, cx)
        }
    }
}

// ORBITA_BACKGROUND=1 opens a visible window without taking keyboard focus
// or activating the application. Ordinary launches still request both.
fn startup_options(background: Option<&str>) -> WindowOptions {
    WindowOptions {
        focus: background != Some("1"),
        app_owns_titlebar_drag: true,
        window_min_size: Some(window_size("1000x650")),
        titlebar: Some(TitlebarOptions {
            title: Some("orbita".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(20.), px(19.))),
        }),
        ..Default::default()
    }
}

#[cfg(target_os = "macos")]
fn appkit_view(window: &Window) -> objc2::rc::Retained<objc2_app_kit::NSView> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = HasWindowHandle::window_handle(window).expect("GPUI window handle");
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        unreachable!("GPUI macOS windows use AppKit")
    };
    // SAFETY: GPUI supplies its live NSView on the AppKit main thread. Retain
    // the view while the borrowed window handle still guarantees its lifetime.
    unsafe { objc2::rc::Retained::retain(handle.ns_view.cast().as_ptr()).unwrap() }
}

// The accessory window has no display link when fully covered. Finite
// animation clocks share its existing coalesced paint request. Ordinary
// windows have no such override and settle immediately while occluded.
type FrameRequest = dyn Fn(&Window, &App);
struct BackgroundFrames(Box<FrameRequest>);
impl Global for BackgroundFrames {}

#[cfg(target_os = "macos")]
fn background_frames(window: &mut Window, cx: &mut App, interval: Duration) {
    use objc2_app_kit::NSAccessibility;
    use std::{cell::Cell, rc::Rc};

    // AccessKit otherwise supplies an empty window until a frame *after*
    // the first accessibility query. Start the tree before GPUI's first draw.
    let content = appkit_view(window)
        .window()
        .and_then(|window| window.contentView())
        .expect("GPUI content view");
    let _ = content.accessibilityChildren();

    // GPUI stops its display link under full occlusion. A refresh alone leaves
    // the frame pending. Coalesce notifications across one frame interval so
    // the inactive frame limiter won't defer our only callback to a stopped link.
    let pending = Rc::new(Cell::new(false));
    let request = move |window: &Window, cx: &App| {
        if window.is_visible() || pending.replace(true) {
            return;
        }
        let pending = pending.clone();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(interval).await;
                pending.set(false);
                // Reacquire the window after the wait. It may have closed or
                // regained a display link. Never retain a native handle across it.
                let layer = cx.update(|window, _| {
                    if window.is_visible() || window.is_window_active() {
                        return None;
                    }
                    appkit_view(window).layer()
                });
                if let Ok(Some(layer)) = layer {
                    // displayLayer: re-enters GPUI to draw and present. The App
                    // borrow from update must already have been released.
                    layer.setNeedsDisplay();
                    layer.displayIfNeeded();
                }
            })
            .detach();
    };
    cx.set_global(BackgroundFrames(Box::new(request.clone())));
    request(window, cx);
    let on_visibility = request.clone();
    window
        .observe_window_visibility(move |_, window, cx| on_visibility(window, cx))
        .detach();
    let on_change = request.clone();
    cx.observe_new::<Desktop>(move |_, window, cx| {
        let window = window.expect("Desktop is created in a window");
        let on_change = on_change.clone();
        window
            .observe(&cx.entity(), cx, move |_, window, cx| on_change(window, cx))
            .detach();
        // Prism refreshes windows directly, including on system appearance changes.
        cx.observe_global::<Prism>(|_, cx| cx.notify()).detach();
    })
    .detach();

    // AppKit sheets use a separate window. Keep confirmations in the
    // inactive window, with the same choices and response channel.
    cx.set_prompt_builder(move |_, message, detail, actions, handle, window, cx| {
        let prompt = cx.new(|cx| stop::BackgroundPrompt::new(message, detail, actions, cx));
        request(window, cx);
        let on_response = request.clone();
        window
            .subscribe(&prompt, cx, move |_, _: &PromptResponse, window, cx| {
                on_response(window, cx)
            })
            .detach();
        handle.with_view(prompt, window, cx)
    });
}

pub fn run(home: std::path::PathBuf) {
    let mut options = startup_options(std::env::var("ORBITA_BACKGROUND").ok().as_deref());
    let platform = gpui::platform::current_platform(false);
    #[cfg(target_os = "macos")]
    if !options.focus {
        platform.set_activation_policy(ActivationPolicy::Accessory);
    }
    Application::with_platform(platform)
        .with_assets(ui::Assets)
        .run(move |cx| {
            #[cfg(target_os = "macos")]
            if !options.focus {
                // Verify the pre-launch accessory policy before creating a QA window.
                use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
                let app = NSApplication::sharedApplication(
                    objc2::MainThreadMarker::new().expect("AppKit main thread"),
                );
                if app.activationPolicy() != NSApplicationActivationPolicy::Accessory
                    || app.isActive()
                {
                    eprintln!("Cannot open a background window without activation");
                    cx.quit();
                    return;
                }
            }
            prism_ui::init(
                PrismSettings {
                    language: VisualLanguage::LiquidGlass,
                    reduce_motion: (!options.focus).then_some(true),
                    ..Default::default()
                },
                cx,
            );
            options.window_background = cx.prism().window_background();
            shell::menus(cx);
            let size = window_size(&std::env::var("ORBITA_WINDOW_SIZE").unwrap_or_default());
            // A half-point origin can expand the native frame by a point.
            let origin = Bounds::centered(None, size, cx).origin.map(|v| v.round());
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::new(origin, size)));
            let activate = options.focus;
            #[cfg(target_os = "macos")]
            let interval = options
                .inactive_frame_interval
                .max(options.low_power_frame_interval)
                .max(options.thermal_frame_interval)
                .unwrap_or_default();
            let opening = cx.open_window(options, move |window, cx| {
                #[cfg(target_os = "macos")]
                if !activate {
                    background_frames(window, cx, interval);
                }
                Prism::sync_system(window, cx);
                window
                    .observe_global::<Prism>(cx, |window, cx| {
                        window.set_background_appearance(cx.prism().window_background());
                    })
                    .detach();
                window
                    .observe_window_appearance(|window, cx| Prism::sync_system(window, cx))
                    .detach();
                cx.new(|cx| workspace_root(home, window, cx))
            });
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            cx.spawn(async move |cx| {
                opening.await.expect("open orbita window");
                if activate {
                    cx.update(|cx| cx.activate(true));
                }
            })
            .detach();
        });
}
