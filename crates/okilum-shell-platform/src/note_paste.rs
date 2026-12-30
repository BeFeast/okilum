//! Paste into a note (#1602): text from any text representation, and an image
//! as a file in the vault's attachment folder plus an Obsidian embed.
//!
//! Shared by every platform. A platform that can read its clipboard inside the
//! paste command implements [`NoteClipboard`] (macOS and Linux); elsewhere
//! the note editor keeps the text-only [`ExactClipboardProvider`].
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod anchor;
pub mod attachments;
pub mod block_drop;
pub mod cf_html;
pub mod context;
pub mod copy_place;
pub mod download;
pub mod fetch;
pub mod files;
pub mod image_import;
pub mod offer;
pub mod rich;
pub mod router;
pub mod title;

use gpui::{App, Global, Task};
use gpui_component::input::clipboard::{
    ClipboardReadError, ClipboardReadRequest, ExactClipboardProvider, PasteContext, PasteMode,
};
use offer::{OfferError, PasteOffer};
use router::{FollowUp, Notice, RouteContext, Routed};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

gpui::actions!(
    okilum_paste,
    [
        /// Option+Shift+Cmd+V on macOS, Ctrl+Shift+V elsewhere (#1611).
        PasteAsPlainText,
        /// Cmd+Alt+V / Ctrl+Alt+V (#1611).
        PasteAsTitledLink,
        /// Convert Jira Server/DC wiki markup from the clipboard to Markdown (#3291).
        PasteFromJira
    ]
);

/// The platform clipboard as a note sees it, read synchronously inside the
/// paste command: text (rich text already converted), an image, or nothing.
pub trait NoteClipboard: Send + Sync {
    fn read_offer(&self) -> Result<PasteOffer, OfferError>;
    /// Chat reads typed clipboard data without probing filesystem paths.
    fn read_chat_offer(&self) -> Result<PasteOffer, OfferError> {
        self.read_offer()
    }
    /// Read inside the paste action so a self-owned or unsupported native
    /// selection can fall back to GPUI's clipboard on this UI thread.
    fn read_chat_offer_in_command(&self, _: &App) -> Result<PasteOffer, OfferError> {
        self.read_chat_offer()
    }
    /// Whether anything at all is on the clipboard (enables the Paste item).
    fn has_content(&self) -> bool;
    /// The clipboard's type names, for the paste log (never contents).
    fn types(&self) -> Vec<String> {
        Vec::new()
    }
    /// Smart paste (#1611): the router run against this clipboard.
    fn route(&self, context: &RouteContext) -> Result<Routed, OfferError>;
    /// Platforms with a self-owned selection must read GPUI on this UI thread.
    fn route_in_command(
        &self,
        context: &RouteContext,
        _: &App,
    ) -> Result<Routed, ClipboardReadError> {
        self.route(context).map_err(clipboard_error)
    }
    /// Copied image or video files, or image data, for the Feedback window
    /// (#1609): attached, never pasted as a path.
    fn read_attachment(&self) -> Option<offer::ClipAttachment>;
}

/// What a paste left to do after its text went in: a notice for the toast and
/// background work for the editor (#1611). Taken by the editor's paste
/// event handler.
#[derive(Default)]
pub struct Outbox {
    /// Async acquisition commits follow-ups only after the editor accepts it.
    pub request: Option<ClipboardReadRequest>,
    pub notice: Option<Notice>,
    pub follow_up: Option<FollowUp>,
    pub saved_files: Vec<PathBuf>,
}
impl std::fmt::Debug for Outbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outbox")
            .field("request_pending", &self.request.is_some())
            .field("has_notice", &self.notice.is_some())
            .field("has_follow_up", &self.follow_up.is_some())
            .field("saved_files", &self.saved_files.len())
            .finish()
    }
}
impl Outbox {
    pub fn take_for_event(
        &mut self,
        event: &gpui_component::input::clipboard::ClipboardPasteEvent,
    ) -> Self {
        if let Some(request) = &self.request {
            // One Input allows one pending request. Busy (or another unrelated
            // failure) must not consume that request's still-uncommitted work.
            if request.is_cancelled() {
                *self = Self::default();
                return Self::default();
            }
            if !matches!(
                event,
                gpui_component::input::clipboard::ClipboardPasteEvent::Applied { .. }
            ) {
                return Self::default();
            }
        }
        std::mem::take(self)
    }
}
pub type PasteOutbox = Arc<Mutex<Outbox>>;

/// What a paste that inserted nothing tells the user (#1602, #4532); it is
/// never silent — including a second paste while the first is still reading.
pub fn paste_failure_text(error: &ClipboardReadError, image: bool) -> Option<&'static str> {
    use ClipboardReadError as E;
    Some(match error {
        E::Unavailable if image => "Images can’t be pasted into a note yet, only text.",
        E::Unavailable => "Nothing to paste: the clipboard has no text or image.",
        E::Busy => "Previous paste is still running — paste again in a moment.",
        E::Cancelled => "Paste was cancelled. Click in the note and paste again.",
        E::Timeout => "The clipboard didn’t answer in time. Paste again.",
        E::TooLarge => "The clipboard text is too large to paste.",
        E::InvalidUtf8 => "The clipboard text isn’t valid UTF-8, so it wasn’t pasted.",
        E::ChangedOffer => "The clipboard changed while pasting. Paste again.",
        E::Unsupported | E::AmbiguousSeat => "Paste isn’t available here.",
        E::Io => "The clipboard couldn’t be read.",
    })
}

/// Show the paste failure notice (transient for `Busy`, error otherwise).
pub fn show_paste_failure(
    error: &ClipboardReadError,
    image: bool,
    window: &mut gpui::Window,
    cx: &mut App,
) {
    if let Some(text) = paste_failure_text(error, image) {
        if matches!(error, ClipboardReadError::Busy) {
            crate::reader_toast::transient(text, window, cx);
        } else {
            crate::reader_toast::error(text, window, cx);
        }
    }
}

/// Drop guard paired with `EditorState::set_exact_clipboard_orphaned_cancel`
/// so leaving the editor during an async clipboard read still shows the
/// cancelled notice (#4532).
pub struct EditingLiveGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for EditingLiveGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

pub fn install_orphaned_cancel_guard(
    input: &gpui::Entity<gpui_component::input::EditorState>,
    cx: &mut App,
) -> EditingLiveGuard {
    let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let check = live.clone();
    input.update(cx, |state, _| {
        state.set_exact_clipboard_orphaned_cancel(Some(std::rc::Rc::new(move |window, cx| {
            if !check.load(std::sync::atomic::Ordering::Acquire) {
                diagnostic_error!("Paste: nothing inserted (Cancelled; editor closed)");
                show_paste_failure(&ClipboardReadError::Cancelled, false, window, cx);
            }
        })));
    });
    EditingLiveGuard(live)
}

/// On the background read path, retake a follow-up's [`anchor::Anchor`] from
/// the text at read completion and the active remembered place (including when
/// no text was inserted). On the synchronous command path, keep the original
/// anchor untouched (#4532).
pub fn retarget_async_follow_up(
    input: &gpui::Entity<gpui_component::input::EditorState>,
    follow_up: &mut router::FollowUp,
    cx: &App,
) {
    let state = input.read(cx);
    if state.last_exact_paste_was_async() {
        if let Some(active) = state.last_exact_paste_active_range() {
            let current = state.value();
            crate::reader_paste_jobs::retarget(
                follow_up,
                anchor::Anchor::at(current.as_ref(), active.start),
            );
        }
    }
}

/// Exact byte span inserted by the most recent clipboard paste (or the
/// fallback caret-ending span when unavailable).
pub fn exact_paste_span(
    input: &gpui::Entity<gpui_component::input::EditorState>,
    bytes: usize,
    cx: &App,
) -> std::ops::Range<usize> {
    let state = input.read(cx);
    state.last_exact_paste_range().unwrap_or_else(|| {
        let caret = state.cursor();
        caret.saturating_sub(bytes)..caret
    })
}

gpui::actions!(okilum_edit, [PasteFromMenu]);

/// The Edit menu. Editing actions use the focused input or feed selection.
/// Paste is the paste command for the focused note editor,
/// for a mouse user and for tools that press the menu item instead of posting
/// Cmd+V (#1602). It has no key equivalent of its own; Cmd+V stays with the
/// editor's binding, and the Cmd+V key monitor finds this item by its title
/// "Paste". Paste as Plain Text and Paste as Titled Link (#1611) act on the
/// focused note editor and show their shortcuts.
pub fn edit_menu() -> gpui::Menu {
    gpui::Menu {
        name: "Edit".into(),
        disabled: false,
        items: vec![
            gpui::MenuItem::action("Undo", gpui_component::input::Undo),
            gpui::MenuItem::action("Redo", gpui_component::input::Redo),
            gpui::MenuItem::separator(),
            gpui::MenuItem::action("Cut", gpui_component::input::Cut),
            gpui::MenuItem::action("Copy", gpui_component::input::Copy),
            gpui::MenuItem::action("Paste", PasteFromMenu),
            gpui::MenuItem::action("Paste as Plain Text", PasteAsPlainText),
            gpui::MenuItem::action("Paste as Titled Link", PasteAsTitledLink),
            gpui::MenuItem::action("Paste as Markdown from Jira", PasteFromJira),
            gpui::MenuItem::separator(),
            gpui::MenuItem::action("Select All", gpui_component::input::SelectAll),
        ],
    }
}

pub fn install_menu(cx: &mut App) {
    cx.on_action(|_: &PasteFromMenu, cx: &mut App| {
        diagnostic_error!("Paste: Edit menu");
        // Dispatch after the menu command releases the window.
        cx.defer(|cx| {
            let Some(window) = cx
                .active_window()
                .or_else(|| cx.windows().into_iter().next())
            else {
                return;
            };
            let _ = window.update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
            });
        });
    });
}

/// Files dropped onto a note, routed like a paste of their URLs (#1611).
pub struct DroppedFiles(pub Vec<PathBuf>);

impl DroppedFiles {
    fn urls(&self) -> Vec<String> {
        self.0
            .iter()
            .filter_map(|path| url::Url::from_file_path(path).ok())
            .map(|url| url.to_string())
            .collect()
    }
}

impl offer::Pasteboard for DroppedFiles {
    fn change_count(&self) -> i64 {
        0
    }
    fn types(&self) -> Vec<String> {
        vec![offer::FILE_URL.to_string()]
    }
    fn data(&self, kind: &str) -> Option<Vec<u8>> {
        self.string(kind).map(String::into_bytes)
    }
    fn string(&self, kind: &str) -> Option<String> {
        if kind != offer::FILE_URL {
            return None;
        }
        self.urls().into_iter().next()
    }
    fn rich_text(&self, _: &[u8], _: bool) -> Option<String> {
        None
    }
    fn file_urls(&self) -> Vec<String> {
        self.urls()
    }
}

/// Text, rich text, a URL or image data dropped onto a note (#1615), routed
/// like a paste of the same representations. GPUI read the contents when it
/// was dropped, bounded and only the useful flavors; only the platform's
/// rich-text reader is asked for more.
pub struct DroppedData(pub gpui::ExternalData);

// Keep GPUI's native MIME identifiers at the boundary; the router shares its
// established flavor names with the clipboard on every platform.
fn drop_flavor(kind: &str) -> &str {
    match kind {
        "text/plain" | "text/plain;charset=utf-8" | "UTF8_STRING" => offer::UTF8_TEXT,
        "text/plain;charset=utf-16"
        | "text/plain;charset=utf-16le"
        | "text/plain;charset=utf-16be" => "public.utf16-plain-text",
        "CF_UNICODETEXT" => "public.utf16-plain-text",
        "HTML Format" | "text/html" => "public.html",
        "UniformResourceLocatorW" | "UniformResourceLocator" => offer::URL,
        "PNG" => "public.png",
        "JFIF" | "JPEG" => "public.jpeg",
        "GIF" => "com.compuserve.gif",
        "WebP" => "org.webmproject.webp",
        "TIFF" | "CF_TIFF" => "public.tiff",
        "text/uri-list" => offer::URL,
        "image/png" => "public.png",
        "image/jpeg" => "public.jpeg",
        "image/gif" => "com.compuserve.gif",
        "image/webp" => "org.webmproject.webp",
        "image/tiff" => "public.tiff",
        _ => kind,
    }
}

impl DroppedData {
    fn windows_html(&self) -> Option<(String, Option<String>)> {
        let raw = self.0.contents("HTML Format")?;
        let raw = std::str::from_utf8(raw.split(|b| *b == 0).next()?).ok()?;
        cf_html::fragment(raw)
    }

    fn native_flavor(&self, kind: &str) -> Option<&str> {
        self.0
            .types()
            .iter()
            .find(|native| drop_flavor(native) == kind && self.0.contents(native).is_some())
            .map(|native| native.as_ref())
    }
}

impl offer::Pasteboard for DroppedData {
    fn change_count(&self) -> i64 {
        0
    }
    /// Only the types GPUI read: a skipped representation (over its size
    /// limit, a second image, a private type) is not offered to the router.
    fn types(&self) -> Vec<String> {
        let mut types: Vec<String> = self
            .0
            .types()
            .iter()
            .filter(|kind| self.0.contents(kind).is_some())
            .map(|native| drop_flavor(native).to_owned())
            .collect();
        if self.windows_html().is_some_and(|(_, base)| base.is_some()) {
            types.push(offer::CHROMIUM_SOURCE_URL.to_owned());
        }
        types
    }
    fn data(&self, kind: &str) -> Option<Vec<u8>> {
        if kind == offer::CHROMIUM_SOURCE_URL && self.0.contents("HTML Format").is_some() {
            return self.windows_html()?.1.map(String::into_bytes);
        }
        let native = self.native_flavor(kind)?;
        if native == "HTML Format" {
            return self.windows_html().map(|(html, _)| html.into_bytes());
        }
        let bytes = self.0.contents(native)?;
        if kind == offer::UTF8_TEXT {
            return Some(bytes.split(|byte| *byte == 0).next()?.to_vec());
        }
        Some(bytes.to_vec())
    }
    fn string(&self, kind: &str) -> Option<String> {
        if kind == offer::CHROMIUM_SOURCE_URL && self.0.contents("HTML Format").is_some() {
            return self.windows_html()?.1;
        }
        let native = self.native_flavor(kind)?;
        if native == "HTML Format" {
            return self.windows_html().map(|(html, _)| html);
        }
        let text = dropped_text(native, self.0.contents(native)?)?;
        if native == "text/uri-list" {
            Some(
                text.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        } else {
            Some(text)
        }
    }
    fn rich_text(&self, data: &[u8], rtfd: bool) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            crate::platform::exact_macos_clipboard::rich_text_of(data, rtfd)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (data, rtfd);
            None
        }
    }
    fn rich_html(&self) -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            crate::platform::exact_macos_clipboard::rich_html_of(&self.types(), |kind| {
                self.0.contents(kind)
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }
}

/// A dropped text flavor as text: the UTF-16 types as UTF-16 (a byte-order
/// mark wins, little-endian without one), every other type as UTF-8. A
/// trailing NUL some writers add is not text.
fn dropped_text(kind: &str, bytes: &[u8]) -> Option<String> {
    let text = if kind == "CF_UNICODETEXT"
        || kind == "UniformResourceLocatorW"
        || kind.contains("utf16")
        || kind.contains("utf-16")
        || bytes.starts_with(&[0xFE, 0xFF])
        || bytes.starts_with(&[0xFF, 0xFE])
    {
        if !bytes.len().is_multiple_of(2) {
            return None;
        }
        let (big_endian, bytes) = match bytes {
            [0xFE, 0xFF, rest @ ..] => (true, rest),
            [0xFF, 0xFE, rest @ ..] => (false, rest),
            _ => (kind.ends_with("utf-16be"), bytes),
        };
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                if big_endian {
                    u16::from_be_bytes(*pair)
                } else {
                    u16::from_le_bytes(*pair)
                }
            })
            .collect();
        String::from_utf16(&units).ok()?
    } else {
        String::from_utf8(bytes.to_vec()).ok()?
    };
    Some(text.split('\0').next()?.to_owned())
}

/// Settings → Editor: ask before copying a file larger than this many MB
/// into the vault (0: never ask).
pub fn ask_above_bytes(cx: &App) -> Option<u64> {
    let mb = okilum_shell_kit::reader_ui_state::paste_ask_above_mb(cx);
    (mb > 0).then(|| u64::from(mb) * 1024 * 1024)
}

pub fn router_mode(mode: PasteMode) -> router::Mode {
    match mode {
        PasteMode::Smart => router::Mode::Smart,
        PasteMode::Plain => router::Mode::Plain,
        PasteMode::TitledLink => router::Mode::TitledLink,
    }
}

pub struct ManagedNoteClipboard(pub Arc<dyn NoteClipboard>);
impl Global for ManagedNoteClipboard {}

/// This platform's note clipboard, if it has one.
pub fn platform_note_clipboard() -> Option<Arc<dyn NoteClipboard>> {
    #[cfg(target_os = "macos")]
    {
        Some(Arc::new(
            crate::platform::exact_macos_clipboard::MacClipboard,
        ))
    }
    #[cfg(target_os = "linux")]
    {
        Some(Arc::new(
            crate::platform::wayland_note_clipboard::LinuxNoteClipboard::new(),
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

pub fn clipboard_error(error: OfferError) -> ClipboardReadError {
    match error {
        OfferError::TooLarge => ClipboardReadError::TooLarge,
        OfferError::InvalidUtf8 => ClipboardReadError::InvalidUtf8,
        OfferError::Changed => ClipboardReadError::ChangedOffer,
        OfferError::Io => ClipboardReadError::Io,
    }
}

/// Why the last paste inserted nothing, when the editor's error kind can't
/// say it (an image that couldn't be saved). Taken by the toast.
pub type PasteNotice = Arc<Mutex<Option<String>>>;

/// The note editor's clipboard provider. `note_rel` is `None` for a plain
/// file (CSV, code), which takes text only.
pub fn provider_for_note(
    cx: &App,
    vault_root: PathBuf,
    note_rel: Option<String>,
    notice: PasteNotice,
    outbox: PasteOutbox,
) -> Option<Arc<dyn ExactClipboardProvider>> {
    let text = cx
        .try_global::<crate::platform::ManagedClipboard>()
        .map(|managed| managed.0.clone());
    // Only Markdown note editors opt into Windows CF_HTML. Other fields and
    // plain/code files keep the exact CF_UNICODETEXT provider unchanged.
    #[cfg(windows)]
    if let (Some(text), Some(note)) = (text.as_ref(), note_rel.as_ref()) {
        return Some(Arc::new(
            crate::platform::windows_note_clipboard::WindowsNoteClipboard::new(
                text.clone(),
                vault_root,
                note.clone(),
                notice,
                outbox,
            ),
        ));
    }
    let Some(clipboard) = cx
        .try_global::<ManagedNoteClipboard>()
        .map(|managed| managed.0.clone())
    else {
        return text;
    };
    Some(Arc::new(NotePaste {
        text,
        clipboard,
        vault_root,
        note_rel,
        notice,
        outbox,
        #[cfg(all(debug_assertions, target_os = "linux"))]
        deferred: Mutex::new(None),
    }))
}

#[cfg(all(debug_assertions, target_os = "linux"))]
type DeferredPaste = (
    u64,
    Result<Option<String>, ClipboardReadError>,
    Option<Notice>,
    Option<FollowUp>,
    Vec<PathBuf>,
    Option<String>,
);

#[cfg(all(debug_assertions, target_os = "linux"))]
fn verify_async_paste_ms() -> Option<u64> {
    std::env::var("OKILUM_VERIFY_ASYNC_PASTE_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| (1..=5000).contains(ms))
}

struct NotePaste {
    text: Option<Arc<dyn ExactClipboardProvider>>,
    clipboard: Arc<dyn NoteClipboard>,
    vault_root: PathBuf,
    note_rel: Option<String>,
    notice: PasteNotice,
    outbox: PasteOutbox,
    #[cfg(all(debug_assertions, target_os = "linux"))]
    deferred: Mutex<Option<DeferredPaste>>,
}

impl ExactClipboardProvider for NotePaste {
    fn read_text(
        &self,
        request: ClipboardReadRequest,
        cx: &App,
    ) -> Task<Result<Option<String>, ClipboardReadError>> {
        #[cfg(all(debug_assertions, target_os = "linux"))]
        if let Some((delay_ms, result, notice, follow_up, saved_files, fail_notice)) =
            self.deferred.lock().ok().and_then(|mut slot| slot.take())
        {
            let outbox = self.outbox.clone();
            let notice_slot = self.notice.clone();
            return cx.background_executor().spawn(async move {
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_millis(delay_ms);
                while std::time::Instant::now() < deadline {
                    if request.is_cancelled() {
                        return Err(ClipboardReadError::Cancelled);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                if request.is_cancelled() {
                    return Err(ClipboardReadError::Cancelled);
                }
                if let (Ok(mut slot), Some(text)) = (notice_slot.lock(), fail_notice) {
                    *slot = Some(text);
                }
                if let Ok(mut slot) = outbox.lock() {
                    slot.request = Some(request);
                    slot.notice = notice;
                    slot.follow_up = follow_up;
                    slot.saved_files = saved_files;
                }
                result
            });
        }
        match &self.text {
            Some(text) => text.read_text(request, cx),
            None => Task::ready(Err(ClipboardReadError::Unsupported)),
        }
    }

    fn read_text_now(&self, cx: &App) -> Option<Result<Option<String>, ClipboardReadError>> {
        let started = std::time::Instant::now();
        let offer = self.clipboard.read_offer();
        let (path, bytes) = describe(&offer);
        let types = self.clipboard.types();
        let attachment_folder =
            okilum_shell_kit::reader_ui_state::attachment_folder(&self.vault_root, cx);
        let result = paste_now_with_folder(
            offer,
            &self.vault_root,
            self.note_rel.as_deref(),
            &self.notice,
            &attachments::stamp_now(),
            attachment_folder.as_deref(),
        );
        // One line per paste: type names, the path taken, sizes, time. Never contents.
        let outcome = match &result {
            Ok(Some(text)) => format!("inserted={}", text.len()),
            Ok(None) => "inserted=0".into(),
            Err(error) => format!("error={error:?}"),
        };
        diagnostic_error!(
            "Paste: attempt types={types:?} path={path} bytes={bytes} {outcome} ms={}",
            started.elapsed().as_millis()
        );
        Some(result)
    }

    /// Smart paste, Paste as Plain Text and Paste as Titled Link (#1611): the
    /// router decides from the clipboard and the caret; a notice and any
    /// background work go to the outbox for the editor.
    fn read_paste_now(
        &self,
        context: &PasteContext,
        cx: &App,
    ) -> Option<Result<Option<String>, ClipboardReadError>> {
        let started = std::time::Instant::now();
        if let Ok(mut slot) = self.notice.lock() {
            *slot = None;
        }
        if let Ok(mut outbox) = self.outbox.lock() {
            *outbox = Outbox::default();
        }
        let stamp = attachments::stamp_now();
        let attachment_folder =
            okilum_shell_kit::reader_ui_state::attachment_folder(&self.vault_root, cx);
        let route_context = RouteContext {
            mode: router_mode(context.mode),
            source: &context.source,
            selection: context.selection.clone(),
            vault_root: &self.vault_root,
            note_rel: self.note_rel.as_deref(),
            stamp: &stamp,
            image_options: okilum_shell_kit::reader_ui_state::image_import_options(cx),
            ask_above: ask_above_bytes(cx),
            attachment_folder: attachment_folder.as_deref(),
        };
        let routed = self.clipboard.route_in_command(&route_context, cx);
        let elapsed = started.elapsed();
        Some(match routed {
            Ok(routed) => {
                // Type names, the path taken, sizes and time; never contents.
                diagnostic_error!(
                    "Paste: mode={:?} route={:?} bytes={} inserted={} follow_up={} ms={:.1} {} types={:?}",
                    context.mode,
                    routed.route,
                    routed.bytes,
                    routed.insert.as_ref().map_or(0, String::len),
                    routed.follow_up.is_some(),
                    elapsed.as_secs_f64() * 1000.0,
                    routed.detail,
                    routed.types
                );
                let insert = routed.insert;
                let failed = routed
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.error && insert.is_none());
                #[cfg(all(debug_assertions, target_os = "linux"))]
                if let Some(delay_ms) = verify_async_paste_ms() {
                    let result = if failed {
                        Err(ClipboardReadError::Io)
                    } else {
                        Ok(insert)
                    };
                    let fail_notice = failed
                        .then(|| routed.notice.as_ref().map(|n| n.text.clone()))
                        .flatten();
                    let (notice, follow_up, saved_files) = if failed {
                        (None, None, Vec::new())
                    } else {
                        (routed.notice, routed.follow_up, routed.saved_files)
                    };
                    if let Ok(mut slot) = self.deferred.lock() {
                        *slot = Some((
                            delay_ms,
                            result,
                            notice,
                            follow_up,
                            saved_files,
                            fail_notice,
                        ));
                    }
                    return None;
                }
                if failed {
                    if let (Ok(mut slot), Some(notice)) = (self.notice.lock(), &routed.notice) {
                        *slot = Some(notice.text.clone());
                    }
                } else if let Ok(mut outbox) = self.outbox.lock() {
                    outbox.notice = routed.notice;
                    outbox.follow_up = routed.follow_up;
                    outbox.saved_files = routed.saved_files;
                }
                if failed {
                    Err(ClipboardReadError::Io)
                } else {
                    Ok(insert)
                }
            }
            Err(error) => {
                // A refused paste logs its one line too (#1618).
                diagnostic_error!(
                    "Paste: mode={:?} route=None error={error:?} ms={:.1}",
                    context.mode,
                    elapsed.as_secs_f64() * 1000.0
                );
                Err(error)
            }
        })
    }
}

/// The path a paste takes and its size, for the log.
fn describe(offer: &Result<PasteOffer, OfferError>) -> (&'static str, u64) {
    match offer {
        Ok(PasteOffer::Text(text)) => ("text", text.len() as u64),
        Ok(PasteOffer::Image(image)) => ("image", image.bytes.len() as u64),
        Ok(PasteOffer::Files(files)) => (
            "files",
            files
                .iter()
                .filter_map(|f| std::fs::metadata(f).ok())
                .map(|m| m.len())
                .sum(),
        ),
        Ok(PasteOffer::Nothing { .. }) => ("nothing", 0),
        Err(_) => ("error", 0),
    }
}

/// The text the editor inserts at the caret for one clipboard offer. An image
/// is saved first; its embed is returned only once the file is on disk.
#[cfg(test)]
fn paste_now(
    offer: Result<PasteOffer, OfferError>,
    vault_root: &std::path::Path,
    note_rel: Option<&str>,
    notice: &PasteNotice,
    stamp: &str,
) -> Result<Option<String>, ClipboardReadError> {
    paste_now_with_folder(offer, vault_root, note_rel, notice, stamp, None)
}

fn paste_now_with_folder(
    offer: Result<PasteOffer, OfferError>,
    vault_root: &std::path::Path,
    note_rel: Option<&str>,
    notice: &PasteNotice,
    stamp: &str,
    attachment_folder: Option<&str>,
) -> Result<Option<String>, ClipboardReadError> {
    let tell = |text: String| {
        if let Ok(mut slot) = notice.lock() {
            *slot = Some(text);
        }
    };
    if let Ok(mut slot) = notice.lock() {
        *slot = None;
    }
    match offer {
        Ok(PasteOffer::Text(text)) => Ok(Some(text)),
        Ok(PasteOffer::Image(image)) => {
            let Some(note_rel) = note_rel else {
                diagnostic_error!("Paste: image refused, this file takes text only");
                tell("Images can be pasted into notes, not into this file.".into());
                return Ok(None);
            };
            match attachments::save_pasted_image_with_folder(
                vault_root,
                note_rel,
                &image,
                stamp,
                image_import::Options::disabled(),
                attachment_folder,
            ) {
                Ok(saved) => {
                    diagnostic_error!(
                        "Paste: saved image {:?} ({:?}, {} bytes)",
                        saved.file_name,
                        image.kind,
                        image.bytes.len()
                    );
                    Ok(Some(saved.embed))
                }
                Err(error) => {
                    diagnostic_error!("Paste: image not saved ({error:?}), nothing inserted");
                    tell(error.user_text());
                    Err(ClipboardReadError::Io)
                }
            }
        }
        Ok(PasteOffer::Files(files)) => {
            let Some(note_rel) = note_rel else {
                // A plain file takes the paths as text.
                let paths: Vec<String> = files
                    .iter()
                    .map(|f| f.to_string_lossy().into_owned())
                    .collect();
                return Ok(Some(paths.join("\n")));
            };
            match attachments::save_pasted_files_with_folder(
                vault_root,
                note_rel,
                &files,
                stamp,
                &attachments::is_clipboard_cache,
                attachment_folder,
            ) {
                Ok(saved) => {
                    diagnostic_error!(
                        "Paste: files={} copied={} ({} bytes) in_vault={} linked_outside={}",
                        files.len(),
                        saved.copied,
                        saved.copied_bytes,
                        saved.in_vault,
                        saved.linked_outside.len()
                    );
                    if !saved.linked_outside.is_empty() {
                        tell(format!(
                            "Linked, not copied (over 100 MB or a folder): {}",
                            saved.linked_outside.join(", ")
                        ));
                    }
                    Ok(Some(saved.text))
                }
                Err(error) => {
                    diagnostic_error!("Paste: files not saved ({error:?}), nothing inserted");
                    tell(error.user_text());
                    Err(ClipboardReadError::Io)
                }
            }
        }
        Ok(PasteOffer::Nothing { types }) => {
            // Type names only, never contents: the next report shows what was there.
            diagnostic_error!("Paste: no text or image on the clipboard; types: {types:?}");
            Ok(None)
        }
        Err(error) => {
            diagnostic_error!("Paste: clipboard read failed ({error:?})");
            Err(clipboard_error(error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::offer::{ImageKind, PastedImage};
    use super::*;

    fn png() -> PastedImage {
        PastedImage {
            bytes: b"\x89PNG\r\n\x1a\n".to_vec(),
            kind: ImageKind::Png,
            source: None,
        }
    }

    /// #1602: an image on the clipboard is saved, then its embed is inserted.
    #[test]
    fn image_paste_saves_the_file_then_inserts_the_embed() {
        let vault = tempfile::tempdir().unwrap();
        std::fs::create_dir(vault.path().join("attachments")).unwrap();
        let notice = PasteNotice::default();
        let inserted = paste_now(
            Ok(PasteOffer::Image(png())),
            vault.path(),
            Some("Daily/2026-10-23.md"),
            &notice,
            "20261023180000",
        );
        assert_eq!(
            inserted,
            Ok(Some("![[Pasted image 20261023180000.png]]".into()))
        );
        assert!(vault
            .path()
            .join("attachments/Pasted image 20261023180000.png")
            .is_file());
        assert_eq!(*notice.lock().unwrap(), None);
    }

    /// #1602: a failed save inserts nothing and says why.
    #[test]
    fn image_paste_failure_inserts_nothing_and_explains() {
        let vault = tempfile::tempdir().unwrap();
        std::fs::create_dir(vault.path().join(".obsidian")).unwrap();
        std::fs::write(
            vault.path().join(".obsidian/app.json"),
            r#"{"attachmentFolderPath":"attachments"}"#,
        )
        .unwrap();
        std::fs::write(vault.path().join("attachments"), b"a file, not a folder").unwrap();
        let notice = PasteNotice::default();
        let inserted = paste_now(
            Ok(PasteOffer::Image(png())),
            vault.path(),
            Some("n.md"),
            &notice,
            "20261023180000",
        );
        assert_eq!(inserted, Err(ClipboardReadError::Io));
        assert!(notice
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|text| text.contains("attachment folder")));
        // A plain file takes text only.
        let inserted = paste_now(
            Ok(PasteOffer::Image(png())),
            vault.path(),
            None,
            &notice,
            "20261023180000",
        );
        assert_eq!(inserted, Ok(None));
        assert!(notice.lock().unwrap().is_some());
    }

    /// #1602 Raycast: a file URL into its cache is copied and embedded.
    #[test]
    fn pasted_files_are_saved_then_linked() {
        let vault = tempfile::tempdir().unwrap();
        std::fs::create_dir(vault.path().join("attachments")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let doc = outside.path().join("spec.pdf");
        std::fs::write(&doc, b"%PDF").unwrap();
        let notice = PasteNotice::default();
        let inserted = paste_now(
            Ok(PasteOffer::Files(vec![doc.clone()])),
            vault.path(),
            Some("n.md"),
            &notice,
            "20261023180000",
        );
        assert_eq!(inserted, Ok(Some("[[spec.pdf]]".into())));
        assert!(vault.path().join("attachments/spec.pdf").is_file());
        assert_eq!(*notice.lock().unwrap(), None);
        // A plain file takes the path as text.
        let inserted = paste_now(
            Ok(PasteOffer::Files(vec![doc.clone()])),
            vault.path(),
            None,
            &notice,
            "x",
        );
        assert_eq!(inserted, Ok(Some(doc.to_string_lossy().into_owned())));
    }

    #[test]
    fn text_and_nothing_pass_through() {
        let vault = tempfile::tempdir().unwrap();
        let notice = PasteNotice::default();
        *notice.lock().unwrap() = Some("stale".into());
        assert_eq!(
            paste_now(
                Ok(PasteOffer::Text("hi".into())),
                vault.path(),
                Some("n.md"),
                &notice,
                "x"
            ),
            Ok(Some("hi".into()))
        );
        assert_eq!(*notice.lock().unwrap(), None);
        assert_eq!(
            paste_now(
                Ok(PasteOffer::Nothing { types: vec![] }),
                vault.path(),
                Some("n.md"),
                &notice,
                "x"
            ),
            Ok(None)
        );
        assert_eq!(
            paste_now(Err(OfferError::Changed), vault.path(), None, &notice, "x"),
            Err(ClipboardReadError::ChangedOffer)
        );
    }
}
