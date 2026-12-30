//! Explicit feedback drafts. Attachments are chosen by the user; nothing is
//! captured or transmitted until Send. Failed reports survive closing the independent Feedback window.
use crate::prelude::*;
use crate::reader_owned_windows;
use gpui_component::{
    checkbox::Checkbox,
    input::{Editor, EditorState, Input, InputState, Paste, WrappingIndent},
    Selectable as _,
};
use okilum_shell_kit::{
    edit_editor_spelling::EditEditorSpelling, reader_chrome::reader_icon_button, reader_layout,
};
use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub struct FeedbackUiHooks {
    pub release_version: &'static str,
    pub build_version: &'static str,
    pub source_commit: &'static str,
    pub channel: fn() -> &'static str,
    pub test_build: fn() -> Option<&'static str>,
    pub os_version: fn() -> String,
    pub network_failure: fn(&str, &anyhow::Error),
    pub feedback_delivery: fn(&str),
    pub window_close_requested: fn(&Window, &mut App, &'static str),
    pub feedback_log_path: fn(&App) -> anyhow::Result<PathBuf>,
    pub reveal_folder: fn(&Path, &mut Window, &mut App),
    pub sprint_enabled: fn() -> bool,
    pub sprint_context: fn() -> serde_json::Value,
    pub sprint_title: fn() -> String,
    pub sprint_enrich: fn(Report, Option<&Path>) -> anyhow::Result<Report>,
}

static HOOKS: OnceLock<FeedbackUiHooks> = OnceLock::new();

pub fn install_hooks(hooks: FeedbackUiHooks) {
    let _ = HOOKS.set(hooks);
}

fn hooks() -> &'static FeedbackUiHooks {
    HOOKS
        .get()
        .expect("reader_feedback::install_hooks must be called before opening Feedback")
}

fn sprint_enabled() -> bool {
    (hooks().sprint_enabled)()
}

fn sprint_enrich(report: Report, app_log: Option<&Path>) -> anyhow::Result<Report> {
    (hooks().sprint_enrich)(report, app_log)
}
use model::{
    placeholder, report_text, screenshot_hint, video_hint_for, Kind, Metadata, Receipt, Report,
};
use okilum_shell_feedback::{identity, images, model, video};
use okilum_shell_kit::{
    feedback_images::FeedbackImageStrip, feedback_live_logs::FeedbackLiveLogsView,
};
use oklabs_feedback_client::{AttemptFailure, DeliveryState};

gpui::actions!(
    okilum_feedback,
    [
        SendFeedback,
        CloseFeedback,
        SendSprintReport,
        ExportFeedbackReport
    ]
);
#[derive(Default)]
pub struct Drafts(pub std::collections::HashMap<WindowId, Draft>);
pub struct Draft {
    pub view: Entity<FeedbackView>,
    pub window: WindowHandle<Root>,
}
impl Global for Drafts {}

pub fn install(ui_hooks: FeedbackUiHooks, cx: &mut App) {
    install_hooks(ui_hooks);
    okilum_shell_feedback::hooks::install(okilum_shell_feedback::hooks::FeedbackHooks {
        network_failure: ui_hooks.network_failure,
        feedback_delivery: ui_hooks.feedback_delivery,
        sprint_enabled: ui_hooks.sprint_enabled,
        sprint_context: ui_hooks.sprint_context,
        sprint_title: ui_hooks.sprint_title,
    });
    cx.set_global(Drafts::default());
    cx.bind_keys([
        #[cfg(debug_assertions)]
        gpui::key_binding(
            "secondary-shift-e",
            ExportFeedbackReport,
            Some("OkilumFeedback"),
        ),
        gpui::key_binding("secondary-v", Paste, Some("OkilumFeedback")),
        #[cfg(not(target_os = "macos"))]
        gpui::key_binding("shift-insert", Paste, Some("OkilumFeedback")),
        gpui::key_binding("secondary-w", CloseFeedback, Some("OkilumFeedbackWindow")),
        gpui::key_binding("escape", CloseFeedback, Some("OkilumFeedbackWindow")),
    ]);
    cx.on_action(|_: &SendSprintReport, cx| {
        if !sprint_enabled() {
            return;
        }
        let Some(handle) = cx.active_window() else {
            return;
        };
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| show_mode(window, cx, true));
        });
    });
    cx.on_action(|_: &SendFeedback, cx| {
        let Some(handle) = cx.active_window() else {
            return;
        };
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| show(window, cx));
        });
    });
    #[cfg(debug_assertions)]
    if std::env::var_os("OKILUM_VERIFY_OPEN_FEEDBACK").is_some() {
        cx.spawn(async move |cx| {
            for _ in 0..60 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                let opened = cx.update(|cx| {
                    let Some(handle) = cx.active_window() else {
                        return false;
                    };
                    handle
                        .update(cx, |_, window, cx| {
                            show(window, cx);
                        })
                        .is_ok()
                });
                if opened {
                    break;
                }
            }
        })
        .detach();
    }
}
pub fn button(cx: &App) -> impl IntoElement {
    reader_icon_button(
        "reader-feedback",
        Icon::default().path("icons/message-square.svg"),
        "Send feedback",
        cx,
    )
    .debug_selector(|| "reader-feedback".into())
    .on_click(|_, window, cx| show(window, cx))
}
pub fn metadata(window: &Window, cx: &App) -> Metadata {
    let h = hooks();
    Metadata {
        version: h.release_version.into(),
        build: h.build_version.into(),
        channel: (h.channel)().to_ascii_lowercase(),
        test_build: (h.test_build)().map(Into::into),
        source: h.source_commit.into(),
        os: std::env::consts::OS.into(),
        os_version: (h.os_version)(),
        distro: cfg!(target_os = "linux").then(h.os_version),
        xdg_session_type: cfg!(target_os = "linux")
            .then(|| std::env::var("XDG_SESSION_TYPE").ok())
            .flatten(),
        desktop: cfg!(target_os = "linux")
            .then(|| std::env::var("XDG_CURRENT_DESKTOP").ok())
            .flatten(),
        arch: std::env::consts::ARCH.into(),
        scale: backing_scale(native_backing_scale(window), window.scale_factor()),
        window_width: window.bounds().size.width.into(),
        window_height: window.bounds().size.height.into(),
        decorations: match window.window_decorations() {
            Decorations::Server => "SSD",
            Decorations::Client { .. } => "CSD",
        }
        .into(),
        // #3244: GPUI render scale, UI zoom and the native window/layer scales.
        render: okilum_shell_kit::ui_zoom_diagnostics::snapshot(window, cx),
    }
}
// Prefer the backing scale of this actual AppKit window, not the main screen
// or the scale cached at GPUI window creation. External displays can be 1x.
pub fn backing_scale(native: Option<f32>, rendered: f32) -> f32 {
    native
        .filter(|scale| scale.is_finite() && *scale > 0.)
        .unwrap_or(rendered)
}
#[cfg(not(target_os = "macos"))]
fn native_backing_scale(_: &Window) -> Option<f32> {
    None
}
#[cfg(target_os = "macos")]
fn native_backing_scale(window: &Window) -> Option<f32> {
    use objc2::{msg_send, runtime::AnyObject};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    // SAFETY: called synchronously on the GPUI UI thread. The borrowed live
    // AppKit handle owns this NSView and its NSWindow for the duration of the call.
    unsafe {
        let view = &*handle.ns_view.as_ptr().cast::<AnyObject>();
        let native: *mut AnyObject = msg_send![view, window];
        let native = native.as_ref()?;
        let scale: f64 = msg_send![native, backingScaleFactor];
        Some(scale as f32)
    }
}

pub fn show(window: &mut Window, cx: &mut App) {
    show_mode(window, cx, false);
}

pub fn show_mode(window: &mut Window, cx: &mut App, send_immediately: bool) {
    cx.default_global::<Drafts>();
    let id = window.window_handle().window_id();
    // Help -> Send feedback in the Feedback window reuses its originating draft.
    let owner = cx
        .global::<Drafts>()
        .0
        .iter()
        .find_map(|(owner, draft)| (draft.window.window_id() == id).then_some(*owner))
        .unwrap_or(id);
    let owner = cx
        .windows()
        .into_iter()
        .find(|handle| handle.window_id() == owner)
        .map(|handle| reader_owned_windows::owner(handle, cx))
        .unwrap_or_else(|| window.window_handle());
    let meta = metadata(window, cx);
    // Menu/button dispatch may still borrow the caller's window. Opening or
    // activating another window happens only after that borrow is released.
    cx.defer(move |cx| show_for(owner.window_id(), meta, send_immediately, cx));
}

fn show_for(owner: WindowId, meta: Metadata, send_immediately: bool, cx: &mut App) {
    if let Some(handle) = cx
        .global::<Drafts>()
        .0
        .get(&owner)
        .map(|draft| draft.window)
    {
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            if send_immediately {
                let view = cx.global::<Drafts>().0[&owner].view.clone();
                view.update(cx, |view, cx| view.send(cx));
            }
            return;
        }
    }
    let alive = cx
        .windows()
        .into_iter()
        .map(|window| window.window_id())
        .collect::<std::collections::HashSet<_>>();
    cx.global_mut::<Drafts>().0.retain(|id, draft| {
        *id == owner || alive.contains(id) || alive.contains(&draft.window.window_id())
    });
    let previous = cx
        .global::<Drafts>()
        .0
        .get(&owner)
        .map(|draft| draft.view.clone())
        .filter(|view| !matches!(view.read(cx).state, SendState::Sent(_)));
    let owner_window = cx
        .windows()
        .into_iter()
        .find(|handle| handle.window_id() == owner);
    let options = reader_owned_windows::options(
        owner_window,
        size(px(980.), px(700.)),
        size(px(400.), px(360.)),
        cx,
    );
    let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
    let opened_in = opened.clone();
    let result = cx.open_window(options, move |window, cx| {
        window.set_window_title("Send feedback — Okilum");
        reader_owned_windows::attach(owner_window, window, cx);
        let view = if let Some(view) = previous {
            // Input focus subscriptions belong to the window that created them.
            // Rebuild the field on reopen, keeping text and all draft attachments.
            view.update(cx, |view, cx| view.remount(window, cx));
            view
        } else {
            cx.new(|cx| FeedbackView::new(meta, window, cx))
        };
        view.update(cx, |view, cx| view.wire_spelling(cx));
        let paths: Vec<_> = okilum_shell_feedback::verify_attachment_paths()
            .into_iter()
            .filter(|path| path.is_file())
            .collect();
        if !paths.is_empty() {
            view.update(cx, |view, cx| view.attach_paths(&paths, cx));
        }
        view.update(cx, |view, _| {
            view.visible = true;
            view.capture_target = owner_window;
        });
        let weak = view.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            (hooks().window_close_requested)(window, cx, "native platform request");
            weak.update(cx, |view, cx| view.prepare_close(cx))
                .unwrap_or(true)
        });
        Focusable::focus_handle(view.read(cx).text.read(cx), cx).focus(window, cx);
        *opened_in.borrow_mut() = Some(view.clone());
        let content = cx.new(|cx| {
            cx.on_release(|this: &mut FeedbackWindow, cx| {
                this.view.update(cx, |view, _| view.visible = false);
            })
            .detach();
            let sent = matches!(view.read(cx).state, SendState::Sent(_));
            let state = cx.observe_in(&view, window, |this, view, window, cx| {
                let sent = matches!(view.read(cx).state, SendState::Sent(_));
                // Transfer focus once when the textarea leaves the screen.
                if sent && !this.sent {
                    this.focus.focus(window, cx);
                }
                this.sent = sent;
            });
            FeedbackWindow {
                view,
                focus: cx.focus_handle(),
                sent,
                _state: state,
            }
        });
        cx.new(|cx| Root::new(content, window, cx))
    });
    cx.spawn(async move |cx| match result.await {
        Ok(window) => {
            cx.update(|cx| {
                let view = opened.borrow_mut().take().unwrap();
                let close_view = view.downgrade();
                reader_owned_windows::register(
                    owner_window,
                    window.into(),
                    std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
                        if close_view
                            .update(cx, |view, cx| view.prepare_close(cx))
                            .unwrap_or(true)
                        {
                            window.remove_window();
                        }
                    }),
                    cx,
                );
                cx.global_mut::<Drafts>().0.insert(
                    owner,
                    Draft {
                        view: view.clone(),
                        window,
                    },
                );
                if send_immediately {
                    view.update(cx, |view, cx| view.send(cx));
                }
            });
        }
        Err(error) => diagnostic_error!("Could not open Feedback: {error}"),
    })
    .detach();
}

struct FeedbackWindow {
    view: Entity<FeedbackView>,
    focus: FocusHandle,
    sent: bool,
    _state: Subscription,
}
impl Render for FeedbackWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.view.clone();
        let p = brand::palette(cx);
        // A tiling compositor decorates the window itself but may draw no
        // border, and the form has its owner's background color (#4172).
        let own_frame = cfg!(target_os = "linux")
            && matches!(window.window_decorations(), gpui::Decorations::Server);
        v_flex()
            .size_full()
            .when(own_frame, |view| view.border_1().border_color(p.border))
            .bg(p.surface)
            .text_color(p.text)
            .key_context("OkilumFeedbackWindow")
            .track_focus(&self.focus)
            .capture_action({
                let view = view.clone();
                move |_: &CloseFeedback, window, cx| {
                    if view.update(cx, |view, cx| view.prepare_close(cx)) {
                        window.remove_window();
                    }
                }
            })
            .child(
                // GNOME draws our own close button; it keeps the draft like
                // the platform close (#2805), never by bare removal.
                TitleBar::new()
                    .on_close_window(move |_, window, cx| {
                        (hooks().window_close_requested)(window, cx, "title bar close button");
                        if view.update(cx, |view, cx| view.prepare_close(cx)) {
                            window.remove_window();
                        }
                    })
                    .child("Send feedback"),
            )
            .child(div().flex_1().min_h_0().p_5().child(self.view.clone()))
    }
}
fn open_logs_folder_for(log_path: Option<&Path>, window: &mut Window, cx: &mut App) {
    match okilum_shell_feedback::live_logs::ensure_logs_dir(log_path) {
        Ok(dir) => (hooks().reveal_folder)(&dir, window, cx),
        Err(error) => crate::hooks::toast_error(format!("{error:#}"), window, cx),
    }
}

fn feedback_draft_root() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_DRAFT_ROOT.with(|root| root.borrow().clone())
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        reader_layout::config_base().map(|base| base.join("okilum/feedback-drafts"))
    }
}

fn feedback_limits_path() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_DRAFT_ROOT.with(|root| {
            root.borrow()
                .as_ref()
                .and_then(|p| p.parent())
                .map(|p| p.join("feedback-limits.json"))
        })
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        reader_layout::config_base().map(|base| base.join("okilum/feedback-limits.json"))
    }
}

/// The app config folder that holds exported reports.
fn feedback_export_base() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(base) = TEST_DRAFT_ROOT.with(|root| {
        let root = root.borrow();
        root.as_ref().and_then(|p| p.parent()).map(Path::to_owned)
    }) {
        return Some(base);
    }
    reader_layout::config_base()
}

#[cfg(any(test, feature = "test-support"))]
pub struct SendHold {
    pub reached: async_channel::Sender<()>,
    pub release: async_channel::Receiver<()>,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static TEST_DRAFT_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    // Holds only the existing sender's scheduling boundary, keyed to its view.
    // The original Sender, cancellation signal and completion path still run.
    pub static TEST_SEND_HOLD: std::cell::RefCell<Option<(EntityId, SendHold)>> = const { std::cell::RefCell::new(None) };
}

/// The log no longer has the lines of the first attempt.
#[derive(Debug)]
struct LogNeedsReview;
impl std::fmt::Display for LogNeedsReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The diagnostic log no longer has the lines of the first attempt, so nothing was sent, copied or exported. The current log and system details are shown now. Review them and repeat the action.")
    }
}
impl std::error::Error for LogNeedsReview {}

pub enum SendState {
    Compose,
    Sending,
    Failed(String),
    Sent(Receipt),
}
pub enum ImageInput {
    File(PathBuf),
    Clipboard(Vec<u8>),
    /// Image data read from the platform pasteboard (#1609); a TIFF is
    /// converted to PNG first.
    Pasted(crate::note_paste::offer::PastedImage),
    /// The owner window's own pixels (#1502), PNG-encoded off the UI thread.
    #[cfg(windows)]
    Captured(crate::own_window_capture::Captured),
}
pub type Sender = Arc<dyn Fn(Report) -> anyhow::Result<Receipt> + Send + Sync>;
fn feedback_spelling(view: &mut FeedbackView) -> &mut EditEditorSpelling {
    &mut view.spelling
}

pub struct FeedbackView {
    pub text: Entity<EditorState>,
    spelling: EditEditorSpelling,
    _spelling_subs: Vec<gpui::Subscription>,
    pub reporter: Entity<InputState>,
    pub identity: identity::Data,
    identity_store: Option<identity::Store>,
    pub identity_error: Option<String>,
    _reporter: Subscription,
    pub meta: Metadata,
    kind: Kind,
    pub visible: bool,
    pub images: FeedbackImageStrip,
    pub image_error: Option<String>,
    /// What a paste did to the attachments, e.g. replaced the screenshot.
    image_note: Option<String>,
    pub attaching: bool,
    /// The window Feedback was opened from; Capture reads only its pixels.
    pub capture_target: Option<AnyWindowHandle>,
    image_generation: u64,
    /// Optional screen recording, sent as the multipart part "video".
    pub video: Option<model::Video>,
    pub video_error: Option<String>,
    pub include_log: bool,
    pub log_path: Option<PathBuf>,
    submission: model::Submission,
    /// The last action stopped at `LogNeedsReview`.
    log_review: bool,
    pub live_logs: Entity<FeedbackLiveLogsView>,
    _live_logs: Subscription,
    pub state: SendState,
    delivery: DeliveryState,
    pub sender: Sender,
    _send: Option<Task<()>>,
    pub send_abort: Option<futures::future::AbortHandle>,
    pub send_cancel: Arc<std::sync::Mutex<Option<model::CancelSignal>>>,
    _image: Option<Task<()>>,
    pub draft_store: Option<model::draft::Store>,
    saved_drafts: Vec<(model::draft::Store, model::draft::Saved)>,
    persistence_error: Option<String>,
    recovery_error: Option<String>,
    pub unavailable_screenshot: Option<String>,
    pub video_needs_reselect: bool,
    pub limits: model::Limits,
    pub limits_path: Option<PathBuf>,
    pub limits_error: Option<String>,
    pub limit_inputs: Option<[Entity<InputState>; 6]>,
    pub preflight_error: Option<String>,
    export_error: Option<String>,
    export_note: Option<String>,
    sender_limits: Arc<std::sync::Mutex<model::Limits>>,
    _text: Subscription,
    _draft_checkpoint: Option<Task<()>>,
}
impl FeedbackView {
    fn new(meta: Metadata, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (identity_store, identity_error) = match feedback_limits_path()
            .map(|path| identity::Store::open(path.with_file_name("feedback-identity.json")))
            .transpose()
        {
            Ok(store) => (store, None),
            Err(_) => (None, Some("Couldn't read the private feedback identity. Its file was kept; restore it before sending.".into())),
        };
        let identity = identity_store
            .as_ref()
            .map(|store| store.data.clone())
            .unwrap_or_else(identity::Data::anonymous);
        let reporter = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Name or GitHub (optional)");
            input.set_value(identity.reporter_name.clone(), window, cx);
            input
        });
        let reporter_subscription = cx.subscribe(
            &reporter,
            |this, _, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.schedule_checkpoint(cx);
                    cx.notify();
                }
            },
        );
        let text = cx.new(|cx| {
            let mut text = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .searchable(false)
                .replaceable(false)
                .soft_wrap(true)
                .wrapping_indent(WrappingIndent::None)
                .placeholder(placeholder(sprint_enabled()));
            text.set_ime_settle(std::time::Duration::from_millis(500));
            text
        });
        let subscription = cx.subscribe(
            &text,
            |this, _, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.preflight_error = None;
                    this.schedule_checkpoint(cx);
                    cx.notify();
                }
            },
        );
        let log_path = (hooks().feedback_log_path)(cx).ok();
        let sprint_log = log_path.clone();
        let send_cancel = Arc::new(std::sync::Mutex::new(None::<model::CancelSignal>));
        let cancellation = send_cancel.clone();
        let limits_path = feedback_limits_path();
        let (limits, limits_error) = match limits_path
            .as_ref()
            .map(|p| model::Limits::load(p))
            .transpose()
        {
            Ok(limits) => (limits.unwrap_or_default(), None),
            Err(error) => (
                model::Limits::default(),
                Some(format!(
                    "Couldn't read attachment limits: {error}. Review Attachment limits before sending."
                )),
            ),
        };
        let sender_limits = Arc::new(std::sync::Mutex::new(limits));
        let sending_limits = sender_limits.clone();
        let (saved_drafts, recovery_error) = match feedback_draft_root()
            .map(|root| model::draft::discover(&root))
            .transpose()
        {
            Ok(saved) => {
                let (drafts, errors) = saved.unwrap_or_default();
                for error in &errors {
                    eprintln!("Feedback recovery: {error}");
                }
                (drafts, (!errors.is_empty()).then(|| errors.join("\n")))
            }
            Err(error) => (
                Vec::new(),
                Some(format!(
                    "Couldn't read saved Feedback drafts: {error}. Their files have been kept."
                )),
            ),
        };
        let saved_drafts = saved_drafts
            .into_iter()
            .filter(|(store, _)| {
                !cx.try_global::<Drafts>().is_some_and(|drafts| {
                    drafts.0.values().any(|draft| {
                        draft
                            .view
                            .read(cx)
                            .draft_store
                            .as_ref()
                            .is_some_and(|active| active.directory == store.directory)
                    })
                })
            })
            .collect();
        let folder_log_path = log_path.clone();
        let live_logs = cx.new(|cx| {
            FeedbackLiveLogsView::new(
                log_path.clone(),
                limits.log_bytes as usize,
                std::rc::Rc::new(move |window, cx| {
                    open_logs_folder_for(folder_log_path.as_deref(), window, cx);
                }),
                cx,
            )
        });
        let live_logs_subscription = cx.observe(&live_logs, |_, _, cx| cx.notify());
        Self {
            text,
            spelling: EditEditorSpelling::default(),
            _spelling_subs: Vec::new(),
            reporter,
            identity,
            identity_store,
            identity_error,
            _reporter: reporter_subscription,
            meta,
            kind: Kind::Bug,
            visible: false,
            images: FeedbackImageStrip::default(),
            image_error: None,
            image_note: None,
            attaching: false,
            capture_target: None,
            image_generation: 0,
            video: None,
            video_error: None,
            include_log: true,
            submission: model::Submission::new(),
            log_review: false,
            log_path,
            live_logs,
            _live_logs: live_logs_subscription,
            state: SendState::Compose,
            delivery: DeliveryState::Draft,
            sender: Arc::new(move |report| {
                let report = sprint_enrich(report, sprint_log.as_deref())?;
                sending_limits
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .check_report(&report)?;
                let cancel = cancellation
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                match cancel {
                    Some(cancel) => model::send_cancellable(report, cancel),
                    None => model::send(report),
                }
            }),
            _send: None,
            send_abort: None,
            send_cancel,
            _image: None,
            draft_store: None,
            saved_drafts,
            persistence_error: None,
            recovery_error,
            unavailable_screenshot: None,
            video_needs_reselect: false,
            limits,
            limits_path,
            limits_error,
            limit_inputs: None,
            preflight_error: None,
            export_error: None,
            export_note: None,
            sender_limits,
            _text: subscription,
            _draft_checkpoint: None,
        }
    }

    fn description_height(&self, cx: &App) -> Pixels {
        let text = self.text.read(cx);
        let line_height = text
            .line_height()
            .unwrap_or_else(|| (cx.theme().mono_font_size * 1.5).round());
        let rows = text.value().split('\n').count().clamp(3, 8);
        // Editor renders through Input (Size::Medium): input_py top/bottom + 1px borders.
        let chrome = gpui_component::Size::Medium.input_py() * 2. + px(2.);
        line_height * rows as f32 + chrome
    }

    fn wire_spelling(&mut self, cx: &mut Context<Self>) {
        if !self._spelling_subs.is_empty() {
            return;
        }
        let host = cx.entity();
        self._spelling_subs = EditEditorSpelling::watch(&host, &self.text, cx, feedback_spelling);
        self.spelling
            .settings_changed(&self.text, &host, cx, feedback_spelling);
    }

    fn schedule_checkpoint(&mut self, cx: &mut Context<Self>) {
        // Coalesce authored text changes. Send and window close synchronously
        // flush the latest state before crossing their lifecycle boundaries.
        self._draft_checkpoint = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.checkpoint(cx);
                cx.notify();
            });
        }));
    }
    /// Commit authored data before any network request; failures stay visible
    /// and stop Send rather than pretending restart recovery is available.
    pub fn checkpoint(&mut self, cx: &App) -> bool {
        let reporter = self.reporter.read(cx).value().to_string();
        if let Some(store) = &mut self.identity_store {
            if store.remember(&reporter).is_err() {
                self.identity_error = Some("Couldn't save the private reporter name. Use at most 128 characters without line breaks and check the app data folder.".into());
                return false;
            }
            self.identity = store.data.clone();
            self.identity_error = None;
        } else {
            #[cfg(not(any(test, feature = "test-support")))]
            {
                self.identity_error = Some("Feedback identity storage is unavailable. Sending is stopped; keep this window open and check the app data folder.".into());
                return false;
            }
        }
        if self.draft_store.is_none() {
            // An empty, diagnostics-only report must keep its ID over a restart.
            if !matches!(self.state, SendState::Sending)
                && self.text.read(cx).value().is_empty()
                && self.images.is_empty()
                && self.video.is_none()
            {
                return true;
            }
            let Some(root) = feedback_draft_root() else {
                #[cfg(any(test, feature = "test-support"))]
                return true;
                #[cfg(not(any(test, feature = "test-support")))]
                {
                    self.persistence_error = Some("Couldn't locate Feedback draft storage. Sending is stopped; copy your report before closing.".into());
                    return false;
                }
            };
            self.draft_store = Some(model::draft::Store::new(
                root.join(self.submission.folder_name()),
            ));
        }
        let status = match &self.state {
            SendState::Compose => "Saved draft. Review it before sending.".to_string(),
            SendState::Sending => "Sending was interrupted. Delivery is uncertain; check whether an issue was created before retrying.".to_string(),
            SendState::Failed(error) => error.clone(),
            SendState::Sent(receipt) => format!("Sent: {}", receipt.issue_url),
        };
        let saved = model::draft::Saved {
            version: 1,
            contents: model::draft::Contents {
                text: self.text.read(cx).value().to_string(),
                feature: self.kind == Kind::Feature,
                include_log: self.include_log,
                submission: Some(self.submission.clone()),
                video: self.video.clone(),
                images: Vec::new(),
            },
            screenshot: self.unavailable_screenshot.clone(),
            status,
            sent: matches!(self.state, SendState::Sent(_)),
            delivery: self.delivery,
        };
        let composed = self.images.upload_png();
        let store = self.draft_store.as_mut().unwrap();
        let result = model::draft::save_with_images(
            store,
            saved,
            &self.images.png_slices(),
            composed.as_deref().map(Vec::as_slice),
            matches!(self.state, SendState::Sending),
        );
        match result {
            Ok(()) => {
                self.persistence_error = None;
                true
            }
            Err(error) => {
                self.persistence_error = Some(format!(
                    "Couldn't save Feedback draft: {error}. Sending is stopped; copy the report before closing."
                ));
                false
            }
        }
    }
    fn reopen_saved_revision(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.attaching {
            return;
        }
        let Some(previous) = self.draft_store.take() else {
            return;
        };
        // Preserve unsaved authored changes under a new identity before loading
        // a revision changed by another window/process.
        let submission = std::mem::replace(&mut self.submission, model::Submission::new());
        if !self.checkpoint(cx) {
            self.draft_store = Some(previous);
            self.submission = submission;
            cx.notify();
            return;
        }
        self.set_submission(self.submission.clone(), cx);
        match model::draft::load(previous.directory) {
            Ok(loaded) => {
                let index = self.saved_drafts.len();
                self.saved_drafts.push(loaded);
                self.restore_draft(index, window, cx);
            }
            Err(error) => {
                self.persistence_error = Some(format!(
                    "Couldn't reopen the saved revision: {error}. The current draft was kept as a separate copy."
                ));
                cx.notify();
            }
        }
    }
    fn restore_draft(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.attaching || index >= self.saved_drafts.len() {
            return;
        }
        if (!self.text.read(cx).value().is_empty()
            || !self.images.is_empty()
            || self.video.is_some())
            && !self.checkpoint(cx)
        {
            cx.notify();
            return;
        }
        let (store, _) = &self.saved_drafts[index];
        if cx.try_global::<Drafts>().is_some_and(|drafts| {
            drafts.0.values().any(|draft| {
                draft.view.entity_id() != cx.entity_id()
                    && draft
                        .view
                        .read(cx)
                        .draft_store
                        .as_ref()
                        .is_some_and(|active| active.directory == store.directory)
            })
        }) {
            self.persistence_error =
                Some("This saved draft is already open in another Feedback window.".into());
            cx.notify();
            return;
        }
        self._draft_checkpoint = None;
        let (store, _) = self.saved_drafts.remove(index);
        // Re-read the committed revision at the explicit selection boundary.
        let (store, saved) = match model::draft::load(store.directory.clone()) {
            Ok(loaded) => loaded,
            Err(error) => {
                self.persistence_error = Some(format!("Couldn't reopen Feedback draft: {error}"));
                cx.notify();
                return;
            }
        };
        if saved.sent {
            self.persistence_error = Some("This draft has already been sent. Its saved receipt is kept; it will not be resent.".into());
            cx.notify();
            return;
        }
        self.images.clear();
        self.unavailable_screenshot = None;
        self.image_error = None;
        match FeedbackImageStrip::restore_from_draft(
            &store,
            &saved,
            self.limits.screenshot_bytes as usize,
        ) {
            Ok(strip) => self.images = strip,
            Err(error) => {
                self.unavailable_screenshot = Some(error.filename);
                self.image_error = Some(format!(
                    "Couldn't restore the selected screenshot: {}. Remove it or attach it again.",
                    error.message
                ));
            }
        }
        self.delivery = saved.delivery;
        self.video = saved.contents.video;
        self.video_needs_reselect = self.video.as_ref().is_some_and(|video| {
            model::video_file(&video.path).map_or(true, |current| current != *video)
        });
        self.video_error = self.video_needs_reselect.then(|| "The selected video changed, was replaced or is unavailable. Select it again or remove it before retrying.".into());
        self.preflight_error = self
            .video
            .as_ref()
            .filter(|_| !self.video_needs_reselect)
            .and_then(|video| self.limits.check_video(video).err())
            .map(|error| format!("{error:#}"));
        self.kind = if saved.contents.feature {
            Kind::Feature
        } else {
            Kind::Bug
        };
        self.include_log = saved.contents.include_log;
        let submission = saved.contents.submission;
        self.set_submission(submission.unwrap_or_else(model::Submission::new), cx);
        self.drop_missing_log(cx);
        self.image_note = None;
        self.state = SendState::Failed(format!(
            "Reopened saved draft. {} Review the attachments and explicitly choose Retry.",
            saved.status
        ));
        self.draft_store = Some(store);
        self.persistence_error = None;
        self.text.update(cx, |text, cx| {
            text.set_value(saved.contents.text, window, cx)
        });
        cx.notify();
    }
    pub fn remount(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.limit_inputs = None;
        let reporter = self.reporter.read(cx).value();
        self.reporter = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Name or GitHub (optional)");
            input.set_value(reporter, window, cx);
            input
        });
        self._reporter = cx.subscribe(
            &self.reporter,
            |this, _, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.schedule_checkpoint(cx);
                    cx.notify();
                }
            },
        );
        let value = self.text.read(cx).value();
        let selection = self.text.read(cx).selected_range();
        let scroll = self.text.read(cx).scroll_offset();
        self.spelling = EditEditorSpelling::default();
        self._spelling_subs.clear();
        self.text = cx.new(|cx| {
            let mut text = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .searchable(false)
                .replaceable(false)
                .soft_wrap(true)
                .wrapping_indent(WrappingIndent::None)
                .placeholder(placeholder(sprint_enabled()));
            text.set_ime_settle(std::time::Duration::from_millis(500));
            text.set_value(value, window, cx);
            text.set_selected_range(selection, cx);
            text.set_scroll_offset(scroll, cx);
            text
        });
        self.wire_spelling(cx);
        self._text = cx.subscribe(
            &self.text,
            |this, _, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.preflight_error = None;
                    this.schedule_checkpoint(cx);
                    cx.notify();
                }
            },
        );
    }
    fn busy(&self) -> bool {
        matches!(self.state, SendState::Sending | SendState::Sent(_))
    }
    fn toggle_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.attaching {
            return;
        }
        if self.limit_inputs.is_some() {
            self.limit_inputs = None;
        } else {
            let values = self.limits.fields();
            self.limit_inputs = Some(std::array::from_fn(|index| {
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx).placeholder(if index == 1 {
                        "No duration limit"
                    } else {
                        "Limit"
                    });
                    input.set_value(values[index].clone(), window, cx);
                    input
                })
            }));
        }
        cx.notify();
    }
    fn apply_limits(&mut self, cx: &mut Context<Self>) {
        if self.busy() || self.attaching {
            return;
        }
        let Some(inputs) = &self.limit_inputs else {
            return;
        };
        let result = model::Limits::from_fields(std::array::from_fn(|i| {
            inputs[i].read(cx).value().to_string()
        }))
        .and_then(|limits| {
            let path = self.limits_path.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "Attachment limits storage is unavailable. Limits were not changed."
                )
            })?;
            limits.save(path)?;
            Ok(limits)
        });
        match result {
            Ok(limits) => {
                self.limits = limits;
                self.live_logs.update(cx, |logs, cx| {
                    logs.set_max_bytes(limits.log_bytes as usize, cx)
                });
                *self.sender_limits.lock().unwrap_or_else(|e| e.into_inner()) = limits;
                self.drop_missing_log(cx);
                self.limits_error = None;
                self.preflight_error = self
                    .video
                    .as_ref()
                    .and_then(|video| limits.check_video(video).err())
                    .map(|error| format!("{error:#}"));
                self.limit_inputs = None;
            }
            Err(error) => self.limits_error = Some(format!("{error:#}")),
        }
        cx.notify();
    }
    pub fn selection_limits_error(&self, cx: &App) -> Option<String> {
        let mut identity = self.identity.clone();
        identity.reporter_name = self.reporter.read(cx).value().trim().to_owned();
        if let Err(error) = identity.validate() {
            return Some(error.to_string());
        }
        let text = self.text.read(cx).value();
        if text.chars().count() > 10_000 || text.contains('\0') {
            return Some(
                "Feedback must contain at most 10,000 characters and no NUL characters.".into(),
            );
        }
        self.limits
            .check_sizes(
                self.images.upload_bytes_len(),
                self.video.as_ref().map(|video| video.size),
                self.include_log.then_some(0),
            )
            .err()
            .map(|error| error.to_string())
    }
    pub fn report_without_log(&self, cx: &App) -> Report {
        Report {
            report_id: None,
            text: report_text(&self.text.read(cx).value(), sprint_enabled()),
            kind: self.kind,
            meta: self.effective_meta().clone(),
            identity: identity::Data {
                install_id: self.identity.install_id,
                reporter_name: self.reporter.read(cx).value().trim().to_owned(),
            },
            screenshot: self.images.upload_png(),
            log: None,
            video: self.video.clone(),
        }
    }
    /// The one place that builds a report for sending, copying or exporting.
    /// Its log lines and system details are the ones the form shows. It never
    /// replaces lost lines of the first attempt with other ones: that is
    /// `LogNeedsReview`, and `release` shows the current log.
    pub fn report(&self, cx: &App) -> anyhow::Result<Report> {
        self.report_and_selection(cx).map(|(report, _)| report)
    }
    fn report_and_selection(
        &self,
        cx: &App,
    ) -> anyhow::Result<(Report, Option<model::LogSelection>)> {
        let mut report = self.report_without_log(cx);
        if self.include_log && sprint_enabled() {
            report.log = Some(String::new());
        } else if self.include_log {
            let (text, selection) = self.selected_log()?;
            let first = self.submission.log.as_ref();
            if first.is_some_and(|first| *first != selection) {
                return Err(LogNeedsReview.into());
            }
            report.log = Some(text);
            return Ok((report, Some(selection)));
        }
        Ok((report, None))
    }
    /// Passes a built report on, or shows the current log and asks for the
    /// action once more when the first attempt's lines are gone.
    fn release<T>(
        &mut self,
        built: anyhow::Result<T>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<T> {
        self.log_review = built
            .as_ref()
            .is_err_and(|error| error.is::<LogNeedsReview>());
        if self.log_review {
            self.use_current_details(cx);
            self.checkpoint(cx);
            cx.notify();
        }
        built
    }
    fn selected_log(&self) -> anyhow::Result<(String, model::LogSelection)> {
        let path = self.log_path.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "Diagnostic log unavailable. Uncheck the log attachment to send without it."
            )
        })?;
        model::read_log_selection(
            path,
            self.limits.log_bytes as usize,
            self.submission.log.as_ref(),
        )
    }
    /// What the form shows and every copy of the report contains: the system
    /// details of the first attempt while a retry repeats them (#4135).
    fn effective_meta(&self) -> &Metadata {
        self.submission.meta.as_ref().unwrap_or(&self.meta)
    }
    fn set_submission(&mut self, submission: model::Submission, cx: &mut Context<Self>) {
        self.submission = submission;
        let repeated = self.submission.log.clone();
        self.live_logs
            .update(cx, |logs, cx| logs.set_repeated(repeated, cx));
    }
    /// Go back to the current log and system details. The report changes, its
    /// ID does not: a server that has the first version answers with 409.
    fn use_current_details(&mut self, cx: &mut Context<Self>) {
        let mut submission = self.submission.clone();
        submission.log = None;
        submission.meta = None;
        self.set_submission(submission, cx);
    }
    /// After a restore or a new size limit: shows the current log at once when
    /// it no longer has the first attempt's lines.
    fn drop_missing_log(&mut self, cx: &mut Context<Self>) {
        if self
            .report(cx)
            .is_err_and(|error| error.is::<LogNeedsReview>())
        {
            self.use_current_details(cx);
        }
    }
    /// Takes the shown report for sending and pins its log lines and system
    /// details, so that a retry repeats them and a server can recognize it.
    /// Sprint reports use a separate ingestion contract without an ID.
    fn delivery_report(&mut self, cx: &mut Context<Self>) -> anyhow::Result<Report> {
        let built = self.report_and_selection(cx);
        let (mut report, selection) = self.release(built, cx)?;
        if sprint_enabled() {
            return Ok(report);
        }
        let mut submission = self.submission.clone();
        submission.log = selection;
        submission.meta = Some(report.meta.clone());
        report.report_id = Some(submission.report_id()?);
        self.set_submission(submission, cx);
        Ok(report)
    }
    pub fn can_send(&self, cx: &App) -> bool {
        !self.busy()
            && !self.attaching
            && self.unavailable_screenshot.is_none()
            && !self.video_needs_reselect
            && self.limits_error.is_none()
            && self.identity_error.is_none()
            && self.limit_inputs.is_none()
            && self.preflight_error.is_none()
            && self.selection_limits_error(cx).is_none()
    }
    pub fn send(&mut self, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        if let Err(error) = self.delivery.check_retry() {
            self.state = SendState::Failed(error.to_string());
            cx.notify();
            return;
        }
        self._draft_checkpoint = None;
        let before = self.submission.clone();
        let report = match self.delivery_report(cx) {
            Ok(report) => report,
            Err(_) if self.log_review => return,
            Err(error) => {
                self.state = SendState::Failed(error.to_string());
                self.checkpoint(cx);
                cx.notify();
                return;
            }
        };
        if let Err(error) = self.limits.check_report(&report) {
            self.preflight_error = Some(format!("{error:#}"));
            self.checkpoint(cx);
            cx.notify();
            return;
        }
        use futures::FutureExt;
        let (abort, registration) = futures::future::AbortHandle::new_pair();
        let cancel = futures::future::Abortable::new(std::future::pending::<()>(), registration)
            .boxed()
            .shared();
        *self.send_cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(cancel);
        self.send_abort = Some(abort);
        self.state = SendState::Sending;
        if !self.checkpoint(cx) {
            self.send_abort = None;
            *self.send_cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.state =
                SendState::Failed("Sending stopped because the draft could not be saved.".into());
            cx.notify();
            return;
        }
        let sender = self.sender.clone();
        let selected_video = report.video.clone();
        #[cfg(any(test, feature = "test-support"))]
        let hold = TEST_SEND_HOLD.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|(owner, _)| *owner == cx.entity_id())
            {
                slot.take().map(|(_, hold)| hold)
            } else {
                None
            }
        });
        self._send = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(any(test, feature = "test-support"))]
                    if let Some(hold) = hold {
                        hold.reached.try_send(()).expect("mounted sender reached");
                        hold.release.recv().await.expect("mounted sender released");
                    }
                    let result = sender(report);
                    // Validate on the worker after a failed/cancelled provider
                    // completion. Hashing a recording must not block the UI.
                    let selection_error = result
                        .as_ref()
                        .err()
                        .and_then(|_| video::recovery_error(selected_video.as_ref()));
                    (result, selection_error)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.send_abort = None;
                *this.send_cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let (result, selection_error) = result;
                if result.is_err() {
                    this.video_needs_reselect = selection_error.is_some();
                    this.video_error = selection_error;
                }
                let failure = result
                    .as_ref()
                    .err()
                    .and_then(|error| error.downcast_ref::<AttemptFailure>())
                    .copied();
                this.delivery =
                    failure.map_or(DeliveryState::Draft, |failure| failure.delivery_state());
                match failure {
                    Some(failure) if failure.retires_report_id() => {
                        this.set_submission(model::Submission::new(), cx);
                        // An older build that rewrites the draft keeps only the
                        // folder's ID, so the folder follows the new one.
                        if let Some(store) = &mut this.draft_store {
                            if let Err(error) = store.rename(&this.submission.folder_name()) {
                                eprintln!("Could not rename the Feedback draft folder: {error}");
                            }
                        }
                    }
                    // Nothing reached a server: the next attempt may carry the
                    // log lines written since.
                    Some(AttemptFailure::Network(DeliveryState::Draft)) => {
                        this.set_submission(before, cx);
                    }
                    _ => {}
                }
                this.state = match result {
                    Ok(receipt) => SendState::Sent(receipt),
                    Err(error) => SendState::Failed(error.to_string()),
                };
                this.checkpoint(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }
    fn cancel_send(&mut self, cx: &mut Context<Self>) {
        if let Some(abort) = &self.send_abort {
            abort.abort();
        }
        // Remain busy until the transport acknowledges cancellation. A new
        // Send cannot race an old upload or consume its completion.
        cx.notify();
    }
    fn open_feedback_folder(&self, window: &mut Window, cx: &mut App) {
        let root = match reader_layout::config_base()
            .ok_or_else(|| anyhow::anyhow!("Feedback folder unavailable"))
            .and_then(|base| okilum_shell_feedback::ensure_feedback_root(&base))
        {
            Ok(root) => root,
            Err(error) => {
                crate::hooks::toast_error(format!("{error:#}"), window, cx);
                return;
            }
        };
        (hooks().reveal_folder)(&root, window, cx);
    }
    fn export_report(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.export_error = None;
        self.export_note = None;
        let base = match feedback_export_base() {
            Some(base) => base,
            None => {
                self.export_error =
                    Some("Feedback export is unavailable. Check the app data directory.".into());
                cx.notify();
                return;
            }
        };
        let built = self.report(cx);
        let mut report = match self.release(built, cx) {
            Ok(report) => report,
            Err(_) if self.log_review => return,
            Err(error) => {
                self.export_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        if report.log.is_some() {
            report = match sprint_enrich(report, self.log_path.as_deref()) {
                Ok(report) => report,
                Err(error) => {
                    self.export_error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            };
        }
        let input = okilum_shell_feedback::BundleInput {
            description: report.text,
            kind: report.kind.wire(),
            metadata: match serde_json::to_value(&report.meta) {
                Ok(meta) => meta,
                Err(error) => {
                    self.export_error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            },
            screenshot: report
                .screenshot
                .as_ref()
                .map(|bytes| bytes.as_ref().clone()),
            video_source: report.video.as_ref().map(|video| video.path.clone()),
            video_name: report.video.as_ref().map(|video| video.name.clone()),
            diagnostics_text: report.log,
        };
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    okilum_shell_feedback::write_bundle(&base, &input).and_then(|result| {
                        okilum_shell_feedback::write_verify_manifest(&result).map(|()| result)
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(result) => {
                        this.export_note = Some(okilum_shell_feedback::export_note(&result))
                    }
                    Err(error) => {
                        this.export_error = Some(format!("Couldn't export the report: {error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub fn copy(&mut self, cx: &mut Context<Self>) {
        let built = self.report(cx);
        match self.release(built, cx) {
            Err(_) if self.log_review => {}
            Ok(report) => cx.write_to_clipboard(ClipboardItem::new_string(report.copy_text())),
            Err(error) => {
                let mut text = self.report_without_log(cx).copy_text();
                text.push_str(&format!(
                    "\n\nDiagnostic log could not be included: {error}"
                ));
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.state =
                    SendState::Failed(format!("Copied report without the diagnostic log. {error}"));
                cx.notify();
            }
        }
    }
    pub fn image_input(&mut self, input: ImageInput, cx: &mut Context<Self>) {
        self.add_images(vec![input], cx);
    }
    fn add_images(&mut self, inputs: Vec<ImageInput>, cx: &mut Context<Self>) {
        if self.busy() || inputs.is_empty() {
            return;
        }
        if inputs.len() > self.images.remaining() {
            self.image_error = Some(format!(
                "A report can include at most {} images. Remove one before adding another.",
                images::MAX_IMAGES
            ));
            cx.notify();
            return;
        }
        let limits = self.limits;
        let existing = self.images.attached_snapshot();
        self.run_image_task(
            move || {
                let raw = inputs
                    .into_iter()
                    .map(|input| match input {
                        ImageInput::File(path) => Ok(images::RawImageInput::File(path)),
                        ImageInput::Clipboard(bytes) => Ok(images::RawImageInput::Bytes {
                            bytes,
                            clipboard: true,
                        }),
                        ImageInput::Pasted(image) => {
                            crate::note_paste::attachments::normalize(&image)
                                .map(|(bytes, _)| images::RawImageInput::Bytes {
                                    bytes,
                                    clipboard: true,
                                })
                                .map_err(|_| anyhow::anyhow!("Choose a PNG or JPEG screenshot."))
                        }
                        #[cfg(windows)]
                        ImageInput::Captured(captured) => crate::own_window_capture::png(captured)
                            .map(|bytes| images::RawImageInput::Bytes {
                                bytes,
                                clipboard: false,
                            }),
                    })
                    .collect::<anyhow::Result<Vec<_>>>()?;
                images::append_and_compose(existing, raw, limits)
            },
            cx,
        );
    }
    fn remove_image_at(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.busy() || index >= self.images.len() {
            return;
        }
        if self.images.len() == 1 {
            self.remove_image(cx);
            return;
        }
        self.image_note = None;
        let existing = self.images.attached_snapshot();
        let cap = self.limits.screenshot_bytes as usize;
        self.run_image_task(
            move || images::remove_and_recompose(existing, index, cap),
            cx,
        );
    }
    fn run_image_task(
        &mut self,
        work: impl FnOnce() -> anyhow::Result<(Vec<images::AttachedImage>, Option<images::ComposedUpload>)>
            + Send
            + 'static,
        cx: &mut Context<Self>,
    ) {
        self.image_generation += 1;
        let generation = self.image_generation;
        self.attaching = true;
        self.image_error = None;
        self.preflight_error = None;
        self._image = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = cx.background_executor().spawn(async move { work() }).await;
            let _ = this.update(cx, |this, cx| {
                if generation != this.image_generation {
                    return;
                }
                this.attaching = false;
                match result {
                    Ok((attached, composed)) => {
                        this.unavailable_screenshot = None;
                        this.images = FeedbackImageStrip::from_parts(attached, composed);
                    }
                    Err(error) => this.image_error = Some(error.to_string()),
                }
                this.checkpoint(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }
    pub fn remove_image(&mut self, cx: &mut Context<Self>) {
        self.image_generation += 1;
        self._image = None;
        self.attaching = false;
        self.images.clear();
        self.unavailable_screenshot = None;
        self.image_error = None;
        self.image_note = None;
        self.preflight_error = None;
        self.checkpoint(cx);
        cx.notify();
    }
    /// Attaches the owner window's pixels as a screenshot (#1502). Only that
    /// Okilum window is read, never the desktop; the user still previews,
    /// removes or sends explicitly.
    #[cfg(windows)]
    fn capture_owner(&mut self, cx: &mut Context<Self>) {
        use crate::own_window_capture::{capture, Failure};
        if self.busy() {
            return;
        }
        let result = self
            .capture_target
            .and_then(|owner| owner.update(cx, |_, window, _| capture(window)).ok())
            .unwrap_or(Err(Failure::NotOwn));
        match result {
            Ok(captured) => {
                self.image_note = Some(
                    "Attached a capture of the Okilum window; nothing else on the screen is included."
                        .into(),
                );
                self.image_input(ImageInput::Captured(captured), cx);
            }
            Err(failure) => {
                self.image_note = None;
                self.image_error = Some(failure.to_string());
                cx.notify();
            }
        }
    }
    fn note_added(&mut self) {
        self.image_note = Some("Attached the pasted image.".into());
    }
    /// Captures an explicit video selection and its identity. A rejected
    /// replacement keeps the previous selection; transport verifies it again.
    pub fn attach_video(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        match model::video_file_with_limits(path, self.limits) {
            Ok(video) => {
                self.video = Some(video);
                self.video_needs_reselect = false;
                self.video_error = None;
                self.preflight_error = None;
                self.checkpoint(cx);
            }
            Err(error) => self.video_error = Some(error.to_string()),
        }
        cx.notify();
    }
    fn remove_video(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, SendState::Sending) {
            return;
        }
        self.video = None;
        self.video_needs_reselect = false;
        self.video_error = None;
        self.preflight_error = None;
        self.checkpoint(cx);
        cx.notify();
    }
    /// Routes dropped or pasted files: videos (mp4/mov/webm) to the video
    /// slot, anything else to the image strip (up to 6 images, 1 video).
    pub fn attach_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (videos, imgs): (Vec<_>, Vec<_>) = paths
            .iter()
            .partition(|path| model::video_mime(path).is_some());
        if paths.is_empty() || videos.len() > 1 || imgs.len() > images::MAX_IMAGES {
            self.image_error = Some(format!(
                "Attach up to {} images and at most one video.",
                images::MAX_IMAGES
            ));
            cx.notify();
            return;
        }
        // A new attempt replaces the reasons from the last one, also for the
        // slot this drop does not touch.
        self.image_error = None;
        self.video_error = None;
        if let Some(video) = videos.first() {
            self.attach_video(video, cx);
        }
        if !imgs.is_empty() {
            self.note_added();
            self.add_images(
                imgs.into_iter().cloned().map(ImageInput::File).collect(),
                cx,
            );
        }
    }
    fn video_picker(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Attach MP4, MOV or WebM video".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = result.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.attach_video(&path, cx);
                    }
                }
                Ok(Ok(None)) => {}
                _ => {
                    this.video_error =
                        Some("Couldn't open the file picker. Drop the video here instead.".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }
    fn picker(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach PNG or JPEG screenshots (up to 6)".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = result.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(Some(paths))) => {
                    this.add_images(paths.into_iter().map(ImageInput::File).collect(), cx);
                }
                Ok(Ok(None)) => {}
                _ => {
                    this.image_error = Some(
                        "Couldn't open the image picker. Paste or drop a screenshot instead."
                            .into(),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }
    fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        // #1609: the platform pasteboard first. GPUI's clipboard read reports
        // a copied file's path as text before the file (Raycast's history
        // pasted ".../com.raycast.macos/clipboard/file-….png" into the text).
        let platform = cx
            .try_global::<crate::note_paste::ManagedNoteClipboard>()
            .map(|managed| managed.0.clone());
        if let Some(attachment) = platform.and_then(|clipboard| clipboard.read_attachment()) {
            use crate::note_paste::offer::ClipAttachment;
            // Media never goes into the text as a path, not even while an
            // attachment is still loading.
            if self.busy() {
                return true;
            }
            match attachment {
                ClipAttachment::Files(paths) => self.attach_paths(&paths, cx),
                ClipAttachment::Image(image) => {
                    self.note_added();
                    self.image_input(ImageInput::Pasted(image), cx);
                }
            }
            return true;
        }
        if self.busy() {
            return false;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        for entry in item.into_entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    self.image_input(ImageInput::Clipboard(image.bytes), cx);
                    return true;
                }
                ClipboardEntry::ExternalPaths(paths)
                    if (1..=images::MAX_IMAGES + 1).contains(&paths.0.len()) =>
                {
                    let paths = paths.0.to_vec();
                    self.attach_paths(&paths, cx);
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}
impl FeedbackView {
    /// Every close of the Feedback window keeps the draft; a send in flight
    /// keeps the window open. `true` means close now.
    fn prepare_close(&mut self, cx: &mut Context<Self>) -> bool {
        if matches!(self.state, SendState::Sending) {
            return false;
        }
        // An unsaved report keeps its window: checkpoint already shows why.
        if !self.checkpoint(cx) {
            cx.notify();
            return false;
        }
        self.visible = false;
        true
    }
}

impl Render for FeedbackView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy();
        let p = brand::palette(cx);
        let mut body = v_flex()
            .id("feedback-form")
            .debug_selector(|| "feedback-form".into())
            .key_context("OkilumFeedback")
            .gap_3()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .capture_action(cx.listener(|this, _: &ExportFeedbackReport, _, cx| {
                this.export_report(cx);
            }))
            .capture_action(cx.listener(|this, _: &Paste, _, cx| {
                if !this.paste_image(cx) {
                    cx.propagate();
                }
            }))
            .drag_over::<ExternalPaths>(|style, _, _, cx| {
                style.bg(brand::palette(cx).selected.opacity(0.2))
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if this.busy() {
                    return;
                }
                let paths = paths.0.to_vec();
                if paths.is_empty() {
                    return;
                }
                this.attach_paths(&paths, cx);
            }));
        if let SendState::Sent(receipt) = &self.state {
            return okilum_shell_kit::feedback_images::render_sent_receipt(receipt, body);
        }
        for (index, (_, saved)) in self.saved_drafts.iter().enumerate() {
            let title: String = saved.contents.text.chars().take(60).collect();
            body = body.child(
                Button::new(("feedback-reopen-draft", index))
                    .when(cfg!(any(test, feature = "test-support")), |button| {
                        button.debug_selector(move || format!("feedback-reopen-draft-{index}"))
                    })
                    .small()
                    .ghost()
                    .disabled(busy || self.attaching)
                    .label(format!(
                        "Reopen saved draft: {}",
                        if title.is_empty() { "Untitled" } else { &title }
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.restore_draft(index, window, cx)
                    })),
            );
        }
        for error in [
            &self.recovery_error,
            &self.persistence_error,
            &self.identity_error,
        ]
        .into_iter()
        .flatten()
        {
            body = body.child(div().text_sm().child(error.clone()));
        }
        if self.persistence_error.is_some() && self.draft_store.is_some() {
            body = body.child(
                Button::new("feedback-reopen-revision")
                    .small()
                    .ghost()
                    .disabled(busy || self.attaching)
                    .label("Reopen saved revision; keep current draft as a copy")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.reopen_saved_revision(window, cx)),
                    ),
            );
        }
        body = body
            .child(div().text_sm().child(self.limits.summary()))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("feedback-limits")
                            .small()
                            .ghost()
                            .debug_selector(|| "feedback-limits".into())
                            .disabled(busy || self.attaching)
                            .label("Attachment limits…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_limits(window, cx)),
                            ),
                    )
                    .child(FeedbackLiveLogsView::toggle_button(
                        self.live_logs.clone(),
                        busy,
                        cx,
                    )),
            );
        if let Some(inputs) = &self.limit_inputs {
            let labels = [
                "Video (MB, up to 90)",
                "Video duration (seconds; blank = no limit)",
                "Screenshot (MB)",
                "Diagnostic log (KB)",
                "All attachments combined (MB)",
                "Attachment count (1–3)",
            ];
            body = body.child(
                v_flex()
                    .gap_2()
                    .children(inputs.iter().enumerate().map(|(index, input)| {
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().text_sm().child(labels[index]))
                            .child(Input::new(input).w(px(160.)))
                    }))
                    .child(
                        Button::new("feedback-apply-limits")
                            .small()
                            .label("Save limits")
                            .debug_selector(|| "feedback-apply-limits".into())
                            .on_click(cx.listener(|this, _, _, cx| this.apply_limits(cx))),
                    ),
            );
        }
        let selection_error = self.selection_limits_error(cx);
        for error in [
            self.limits_error.as_ref(),
            self.preflight_error.as_ref(),
            selection_error.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            body = body.child(
                div()
                    .debug_selector(|| "feedback-limit-error".into())
                    .text_sm()
                    .child(error.clone()),
            );
        }
        body = body
            .child(
                div()
                    .debug_selector(|| "feedback-public-notice".into())
                    .text_sm()
                    .child("Sending creates a public issue. Your message, system details and all attached images or video are public. Diagnostic logs stay private."),
            )
            .child(h_flex().gap_1().children(
                [(Kind::Bug, "Problem"), (Kind::Feature, "Idea")].map(|(kind, label)| {
                    Button::new(label)
                        .small()
                        .ghost()
                        .selected(self.kind == kind)
                        .disabled(busy)
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.kind = kind;
                            this.checkpoint(cx);
                            cx.notify();
                        }))
                }),
            ))
            .child(
                div()
                    .debug_selector(|| "feedback-description".into())
                    .flex_shrink_0()
                    // Only the description sends with Enter. Reporter and
                    // attachment-limit inputs retain their own key handling.
                    .capture_action(cx.listener(|this, action: &gpui_component::input::Enter, window, cx| {
                        // A candidate-confirming Enter may arrive just after
                        // its marked range has cleared. Never send or alter it.
                        if this.text.read(cx).ime_settling(cx) {
                            cx.stop_propagation();
                            return;
                        }
                        if action.secondary {
                            // GPUI Kit 1.0 treats Cmd/Ctrl+Enter as a submit
                            // and never inserts a newline; here it is the
                            // documented new-line key (#2749, #4007).
                            cx.stop_propagation();
                            this.text.update(cx, |text, cx| {
                                gpui::EntityInputHandler::replace_text_in_range(
                                    text, None, "\n", window, cx,
                                );
                            });
                        } else if action.shift {
                            cx.propagate();
                        } else {
                            cx.stop_propagation();
                            this.send(cx);
                        }
                    }))
                    .child(
                        Editor::new(&self.text)
                            .disabled(busy)
                            .h(self.description_height(cx))
                            .flex_shrink_0(),
                    ),
            )
            .child(div().text_sm().text_color(p.text_muted).child(if cfg!(target_os = "macos") {
                "Enter to send · ⌘Enter for a new line"
            } else {
                "Enter to send · Ctrl+Enter for a new line"
            }))
            .child(div().debug_selector(|| "feedback-reporter".into()).child(Input::new(&self.reporter).disabled(busy)))
            .child(div().text_sm().child("Your optional name and a random installation ID are sent privately to group reports. Public issues show only an opaque label. Your name is remembered on this installation."))
            .child(
                div()
                    .debug_selector(|| "feedback-metadata".into())
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(self.effective_meta().summary()),
            )
            .child(
                // Wraps, or the form clips the last button, Remove: Windows
                // adds a button to this row, and any window can be narrow.
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("feedback-attach")
                            .debug_selector(|| "feedback-attach".into())
                            .small()
                            .ghost()
                            .disabled(busy)
                            .label("Attach screenshot…")
                            .on_click(cx.listener(|this, _, _, cx| this.picker(cx))),
                    )
                    .when(cfg!(windows), |row| {
                        row.child(
                            Button::new("feedback-capture-window")
                                .debug_selector(|| "feedback-capture-window".into())
                                .small()
                                .ghost()
                                .disabled(busy || self.capture_target.is_none())
                                .label("Capture Okilum window")
                                .on_click(cx.listener(|_this, _, _, _cx| {
                                    #[cfg(windows)]
                                    _this.capture_owner(_cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("feedback-attach-video")
                            .debug_selector(|| "feedback-attach-video".into())
                            .small()
                            .ghost()
                            .disabled(busy)
                            .label("Attach video…")
                            .on_click(cx.listener(|this, _, _, cx| this.video_picker(cx))),
                    )
                    .when(
                        !self.images.is_empty()
                            || self.attaching
                            || self.unavailable_screenshot.is_some(),
                        |row| {
                            row.child(
                                Button::new("feedback-remove")
                                    .debug_selector(|| "feedback-remove".into())
                                    .small()
                                    .ghost()
                                    .disabled(busy)
                                    .label(if self.images.len() > 1 {
                                        "Remove all"
                                    } else {
                                        "Remove"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.remove_image(cx))),
                            )
                        },
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(screenshot_hint()),
            )
            .child(
                div()
                    .debug_selector(|| "feedback-video-hint".into())
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(video_hint_for(self.limits)),
            );
        let entity = cx.entity().downgrade();
        if let Some(strip) = self.images.render(
            busy,
            std::rc::Rc::new(move |index, _, cx| {
                let _ = entity.update(cx, |this, cx| this.remove_image_at(index, cx));
            }),
            cx,
        ) {
            body = body.child(strip);
        }
        if let Some(video) = &self.video {
            let entity = cx.entity().downgrade();
            body = body.child(okilum_shell_kit::feedback_images::render_video_card(
                video,
                busy,
                std::rc::Rc::new(move |_, cx| {
                    let _ = entity.update(cx, |this, cx| this.remove_video(cx));
                }),
                cx,
            ));
        }
        if let Some(error) = &self.video_error {
            body = body.child(
                div()
                    .debug_selector(|| "feedback-video-error".into())
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(error.clone()),
            );
        }
        if self.attaching {
            body = body.child(div().text_sm().child("Preparing screenshot…"));
        }
        if let Some(error) = &self.image_error {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(error.clone()),
            );
        }
        if let Some(note) = &self.image_note {
            body = body.child(
                div()
                    .debug_selector(|| "feedback-paste-note".into())
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(note.clone()),
            );
        }
        let first_log = self.live_logs.read(cx).shows_repeated();
        body = body
            .child(
                Checkbox::new("feedback-log")
                    .debug_selector(|| "feedback-log".into())
                    .label(if sprint_enabled() {
                        "Attach Sprint and app diagnostic logs"
                    } else if first_log {
                        "Attach the log lines of the first attempt"
                    } else {
                        "Attach last 250 log lines"
                    })
                    .checked(self.include_log)
                    .disabled(busy)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.include_log = *checked;
                        this.use_current_details(cx);
                        this.preflight_error = None;
                        this.checkpoint(cx);
                        cx.notify();
                    })),
            )
            .child(div().text_sm().text_color(p.text_muted).child(
                "The log names your vault folder and opened files. Review it before sharing.",
            ));
        if self.submission.meta.is_some() && !busy {
            body = body.child(
                // A column: in a wrapping row the text keeps its one-line width.
                v_flex()
                    .w_full()
                    .items_start()
                    .gap_1()
                    .child(
                        div()
                            .debug_selector(|| "feedback-first-attempt".into())
                            .w_full()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child(if self.submission.log.is_some() && !first_log {
                                "The log no longer has the lines of the first attempt. Review the current log."
                            } else {
                                "Retry repeats the first attempt with the system details and log lines shown here, so that the server can recognize it."
                            }),
                    )
                    .child(
                        Button::new("feedback-use-current")
                            .debug_selector(|| "feedback-use-current".into())
                            .small()
                            .ghost()
                            .label("Use current details and log")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.use_current_details(cx);
                                this.checkpoint(cx);
                                cx.notify();
                            })),
                    ),
            );
        }
        if self.log_review {
            body = body.child(
                div()
                    .debug_selector(|| "feedback-log-review".into())
                    .text_sm()
                    .child(LogNeedsReview.to_string()),
            );
        }
        if let SendState::Failed(error) = &self.state {
            body = body.child(
                div()
                    .debug_selector(|| "feedback-error".into())
                    .text_sm()
                    .child(error.clone()),
            );
        }
        if let Some(error) = &self.export_error {
            body = body.child(
                div()
                    .debug_selector(|| "feedback-export-error".into())
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(error.clone()),
            );
        }
        if let Some(note) = &self.export_note {
            body = body.child(
                div()
                    .debug_selector(|| "feedback-export-note".into())
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(note.clone()),
            );
        }
        let label = match self.state {
            SendState::Sending if self.video.is_some() => "Uploading video…",
            SendState::Sending => "Sending…",
            SendState::Failed(_) => "Retry",
            _ => "Send",
        };
        let show_live_logs =
            self.live_logs.read(cx).is_open() && window.bounds().size.width >= px(720.);
        let form = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_3()
            .child(body)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("feedback-export-report")
                                    .debug_selector(|| "feedback-export-report".into())
                                    .ghost()
                                    .disabled(busy)
                                    .label("Export report…")
                                    .on_click(cx.listener(|this, _, _, cx| this.export_report(cx))),
                            )
                            .child(
                                Button::new("feedback-open-folder")
                                    .debug_selector(|| "feedback-open-folder".into())
                                    .ghost()
                                    .disabled(busy)
                                    .label("Open Feedback Folder")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_feedback_folder(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap_2()
                            .child(
                                Button::new("feedback-copy")
                                    .debug_selector(|| "feedback-copy".into())
                                    .ghost()
                                    .disabled(busy)
                                    .label("Copy report")
                                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                            )
                            .child(
                                Button::new("feedback-cancel")
                                    .debug_selector(|| "feedback-cancel".into())
                                    .ghost()
                                    .disabled(
                                        self.send_abort
                                            .as_ref()
                                            .is_some_and(|abort| abort.is_aborted()),
                                    )
                                    .label(
                                        if self
                                            .send_abort
                                            .as_ref()
                                            .is_some_and(|abort| abort.is_aborted())
                                        {
                                            "Cancelling…"
                                        } else if matches!(self.state, SendState::Sending) {
                                            "Cancel sending"
                                        } else {
                                            "Cancel"
                                        },
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if matches!(this.state, SendState::Sending) {
                                            this.cancel_send(cx);
                                        } else {
                                            window.dispatch_action(Box::new(CloseFeedback), cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("feedback-send")
                                    .debug_selector(|| "feedback-send".into())
                                    .primary()
                                    .disabled(self.busy() || self.attaching)
                                    .label(label)
                                    .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                            ),
                    ),
            );
        h_flex()
            .size_full()
            .gap_4()
            .child(form)
            .when(show_live_logs, |row| row.child(self.live_logs.clone()))
            .into_any_element()
    }
}
