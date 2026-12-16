//! Shared bottom-right toast overlay, persistent notice tokens, and saved-attachment
//! receipt formatting below the okilum app crate (epic #3241). Nothing here knows `Reader`.
use crate::platform;
use gpui::*;
use gpui_component::{
    button::Button, notification::Notification, IconName, Root, Sizable as _, Theme, WindowExt,
};
use okilum_shell_kit::reader_chrome::reader_icon_button;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

struct Toast;
static NEXT_TOAST: AtomicU64 = AtomicU64::new(1);
static NEXT_NOTICE: AtomicU64 = AtomicU64::new(1);

/// One occurrence of a persistent reader notice.
///
/// Every producer assignment mints a fresh occurrence, so two notices with the
/// same text published by different operations stay distinguishable. Equality
/// includes the occurrence: closing an older toast never clears a newer
/// occurrence of the same message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    occurrence: u64,
}

impl Notice {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            occurrence: NEXT_NOTICE.fetch_add(1, Ordering::Relaxed),
        }
    }
}

impl std::ops::Deref for Notice {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl std::fmt::Display for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<String> for Notice {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for Notice {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

/// Gap between the toast stack and what it stands on (the toolkit's default).
const TOAST_GAP: Pixels = px(16.);

/// Bottom toasts stand above the bottom line, never on it: a four-second
/// «Copied 1 cell.» toast covered the line's right-hand actions, so Load more
/// rows took no clicks until it closed (#2840). `bottom_chrome_height` is
/// everything between that line's top and the window's bottom edge (the
/// line and any strip below it). Theme changes keep this setting; set it once
/// after `gpui_component::init`.
pub fn init(bottom_chrome_height: Pixels, cx: &mut App) {
    Theme::global_mut(cx).notification.margins.bottom = TOAST_GAP + bottom_chrome_height;
}

/// Scroll-only space: keep the last line reachable above the notification stack.
/// This never takes a layout row or changes the document viewport.
pub fn bottom_space(base_space: Pixels, window: &Window, cx: &App) -> Pixels {
    let height = window.viewport_size().height;
    if Root::read(window, cx)
        .notification
        .read(cx)
        .notifications()
        .is_empty()
    {
        base_space
    } else {
        base_space.max(height * 0.65)
    }
}

pub fn transient(message: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    let _ = push(
        Notification::new().message(message),
        Some(Duration::from_secs(4)),
        window,
        cx,
    );
}

pub fn duckdb_error(message: String, window: &mut Window, cx: &mut App) {
    let _ = push(
        Notification::new().message(message).action(|_, _, _| {
            Button::new("table-get-duckdb")
                .small()
                .label("Get DuckDB")
                .debug_selector(|| "table-get-duckdb".into())
                .on_click(|_, _, cx| cx.open_url("https://duckdb.org/docs/installation/"))
        }),
        Some(Duration::from_secs(8)),
        window,
        cx,
    );
}

pub fn missing_file(path: String, window: &mut Window, cx: &mut App) {
    let _ = push(
        Notification::new()
            .message("File not found")
            .action(move |_, _, cx| {
                let path = path.clone();
                reader_icon_button("copy-missing-file-path", IconName::Copy, "Copy path", cx)
                    .debug_selector(|| "copy-missing-file-path".into())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
                    })
            }),
        Some(Duration::from_secs(4)),
        window,
        cx,
    );
}

pub fn error(message: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    let key = ("reader-error", NEXT_TOAST.fetch_add(1, Ordering::Relaxed));
    let message = message.into();
    window.push_notification(
        Notification::new()
            .id1::<Toast>(key)
            .content(move |_, _, _| {
                div()
                    .debug_selector(|| "reader-error-toast".into())
                    .text_sm()
                    .child(message.clone())
                    .into_any_element()
            })
            .placement(Anchor::BottomRight)
            .py_2()
            .timeout(Duration::from_secs(8)),
        cx,
    );
}

pub type ToastKey = (&'static str, u64);

pub fn remove(key: ToastKey, window: &mut Window, cx: &mut App) {
    window.remove_notification1::<Toast>(key, cx);
}

pub fn push(
    notification: Notification,
    lifetime: Option<Duration>,
    window: &mut Window,
    cx: &mut App,
) -> ToastKey {
    let key = ("reader-toast", NEXT_TOAST.fetch_add(1, Ordering::Relaxed));
    window.push_notification(
        notification
            .id1::<Toast>(key)
            .placement(Anchor::BottomRight)
            .py_2()
            .autohide(false),
        cx,
    );
    if let Some(lifetime) = lifetime {
        let handle = window.window_handle();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(lifetime).await;
            let _ = cx.update_window(handle, |_, window, cx| {
                window.remove_notification1::<Toast>(key, cx);
            });
        })
        .detach();
    }
    key
}

pub fn dismiss(window: &mut Window, cx: &mut App) -> bool {
    let notice = window.notifications(cx).last().cloned();
    if let Some(notice) = notice {
        notice.update(cx, |notice, cx| notice.dismiss(window, cx));
        true
    } else {
        false
    }
}

/// An import receipt names the file that was actually saved, including collision
/// suffixes and image conversion. It never guesses a clipboard filename (#1622).
pub fn saved_attachments(
    root: &Path,
    paths: &[PathBuf],
    reveal: fn(&Path, &str, &mut Window, &mut App),
    window: &mut Window,
    cx: &mut App,
) {
    let relatives = paths
        .iter()
        .filter_map(|path| path.strip_prefix(root).ok())
        .filter(|path| {
            !path.as_os_str().is_empty()
                && path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
                && !okilum_core::vault::service_path(path)
        })
        .map(okilum_core::vault::note_path)
        .collect::<Vec<_>>();
    // Image import puts the converted/linked image after an optional original.
    let Some(relative) = relatives.last().cloned() else {
        return;
    };
    let message = if relatives.len() == 1 {
        format!("Saved {relative}")
    } else {
        format!("Saved {} files · {relative}", relatives.len())
    };
    let root = root.to_path_buf();
    let path_label = relative.clone();
    let reveal_label = match platform::labels::Os::CURRENT {
        platform::labels::Os::Mac => "Reveal in Finder",
        platform::labels::Os::Windows => "Reveal in Explorer",
        platform::labels::Os::Linux => "Show in folder",
    };
    push(
        Notification::new()
            .content(move |_, _, _| {
                let path = path_label.clone();
                div()
                    .debug_selector(move || format!("paste-saved-path-{path}"))
                    .text_sm()
                    .whitespace_normal()
                    .child(message.clone())
                    .into_any_element()
            })
            .action(move |_, _, _| {
                let root = root.clone();
                let relative = relative.clone();
                Button::new("reveal-saved-attachment")
                    .debug_selector(|| "reveal-saved-attachment".into())
                    .small()
                    .icon(IconName::FolderOpen)
                    .label(reveal_label)
                    .on_click(move |_, window, cx| {
                        // Re-check current containment/existence when the user
                        // acts; a stale receipt never authorizes a new target.
                        reveal(&root, &relative, window, cx)
                    })
            }),
        Some(Duration::from_secs(8)),
        window,
        cx,
    );
}
