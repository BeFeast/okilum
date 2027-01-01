#[cfg(target_os = "linux")]
pub mod exact_wayland_clipboard;
#[cfg(any(windows, test))]
pub mod exact_windows_clipboard;
#[cfg(target_os = "linux")]
pub mod exact_x11_clipboard;
#[cfg(target_os = "linux")]
pub mod wayland_note_clipboard;
#[cfg(any(windows, test, feature = "test-support"))]
pub mod windows_note_clipboard;

pub use okilum_shell_kit::platform_labels as labels;
pub mod rich_clipboard;

// Tests of `okilum-text-platform`, here because CI runs this crate's tests and
// the emoji fonts and text system they need are here.
#[cfg(test)]
mod bidi_layout {
    use gpui::{px, LineLayout};
    use okilum_text_platform::bidi_layout::*;
    use unicode_bidi::{bidi_class, BidiClass};
    mod tests;
}
#[cfg(all(test, target_os = "linux"))]
mod linux_bidi {
    use gpui::{FontRun, LineLayout, PlatformTextSystem};
    use okilum_text_platform::linux_bidi::*;
    mod tests;
}
#[cfg(test)]
mod macos_bidi {
    use okilum_text_platform::macos_bidi::*;
    mod tests;
}
#[cfg(all(test, target_os = "linux"))]
mod linux_emoji {
    mod tests;
}
pub mod reveal;
/// The shaped-line cache in front of the platform shaper (#1312).
pub mod shaped_line_cache;
/// GPUI's platform with Okilum's text system (#1121, #1312).
pub mod text_platform;

use gpui::Global;
use gpui_component::input::clipboard::ExactClipboardProvider;
use std::sync::Arc;

pub struct ManagedClipboard(pub Arc<dyn ExactClipboardProvider>);
impl Global for ManagedClipboard {}

#[cfg(any(
    target_os = "macos",
    windows,
    all(any(test, feature = "test-support"), target_os = "linux")
))]
mod clipboard_process;
#[cfg(target_os = "macos")]
pub mod exact_macos_clipboard;

pub fn managed_clipboard() -> Arc<dyn ExactClipboardProvider> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(exact_macos_clipboard::MacClipboard)
    }
    #[cfg(windows)]
    {
        Arc::new(exact_windows_clipboard::WindowsClipboard)
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(exact_wayland_clipboard::WaylandClipboard::new(
            exact_wayland_clipboard::existing_compositor(),
            std::env::var("OKILUM_CLIPBOARD_SEAT").ok(),
        ))
    }
}

#[cfg(all(test, windows))]
mod windows_clipboard_tests;

pub mod text_diagnostics;
