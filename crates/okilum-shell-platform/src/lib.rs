//! Platform adapters, clipboard/smart-paste, note upload, capture namespace,
//! trash transport, derived Reader cache, SSH askpass, PDF engine, iCloud hydration, Open-in editor
//! detection and Windows handlers below the okilum app crate (#3234, epic #3241).
//! Nothing here knows `Reader`; the app crate (`okilum-shell`, binary `okilum`)
//! builds on it.
//!
//! Module names match their former paths in the app crate, so test names stay
//! the same (`platform::reveal::tests::…`, `note_paste::…`, etc.).
#[macro_use]
#[path = "../../okilum-core/src/diagnostic_io.rs"]
mod diagnostic_io;

pub mod about;
// #3814, #4107: launch work that waits for the first window's first frame.
pub mod after_first_frame;
// #4289: two-slot update notice queue and multi-window presentation.
pub mod update_notice;
// #1110, #3333: the launch trace, its writer thread and the bounded diagnostic log.
pub mod diagnostic_trace;
// The "Items needing attention" dialog for unreadable notes and warnings.
pub mod diagnostic_attention;
// AppImage lifecycle and platform uninstall orchestration.
pub mod app_footprint;
// #974, #3307: pure uninstall purge and unsaved-draft settlement engine.
pub mod app_footprint_purge;
// #1528, #3474: untitled draft storage, link-rewriting save, retype, archive, and discard core.
pub mod reader_untitled;

// #3473: the system shortcut for New draft, its desktop bindings and Settings panel.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod draft_shortcut;
// #3473: GNOME custom keybinding management for the New draft global shortcut.
#[cfg(target_os = "linux")]
pub mod draft_shortcut_gnome;
// #3473: the Hyprland New draft binding in the user's compositor config.
#[cfg(target_os = "linux")]
pub mod draft_shortcut_hyprland;
// #3473: the KDE global shortcut service binding for New draft.
#[cfg(target_os = "linux")]
pub mod draft_shortcut_kde;
// #3473: the New draft key combination and its Linux preference file.
pub mod draft_shortcut_keys;
// #3473: the command every Linux New draft binding starts.
#[cfg(target_os = "linux")]
pub mod draft_shortcut_launcher;
// #3473: storing `draft-shortcut.json` around a Linux binding change.
#[cfg(target_os = "linux")]
pub mod draft_shortcut_store;
// #3566: uninstall's New draft shortcut removal (Linux GNOME/KDE bindings).
#[cfg(any(target_os = "linux", test))]
pub mod draft_shortcut_uninstall;
// #3756: long-lived children start outside the Windows install folder.
pub mod child_dir;
#[cfg(any(test, feature = "test-support"))]
pub mod own_process;
// #4232: a kernel-enforced full disk for tests.
#[cfg(all(target_os = "linux", any(test, feature = "test-support")))]
pub mod full_disk;
// #2177: Read-only HEIC/HEIF decoding via OS-native bounded child decoders.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub mod heic;
pub mod hooks;
// #1110: durable launch markers that detect a crashed previous run.
pub mod launch_marker;
#[cfg(windows)]
pub mod markdown_handler;
#[cfg(test)]
mod network_write_qa;
pub mod note_paste;
pub mod note_share;
pub mod note_upload;
pub mod open_in;
// #1502: Windows own-window capture; its pixel checks also run in tests elsewhere.
pub mod open_request;
#[cfg(any(windows, test, feature = "test-support"))]
#[cfg_attr(not(windows), allow(dead_code))]
pub mod own_window_capture;
pub mod path_resolution;
pub mod pdf_engine;
pub mod platform;
pub mod reader_cache;
pub mod reader_capture;
pub mod reader_cli;
pub mod reader_confirm;
pub mod startup_vault;
// The source edit to painted frame timings in the diagnostic log.
pub mod reader_editor_latency;
pub mod reader_feedback;
pub mod reader_file_metadata;
pub mod reader_file_watch;
pub mod reader_folder_listing;
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
pub mod reader_icloud;
pub mod reader_instance;
pub mod reader_keymap;
pub mod reader_keymap_panel;
pub mod reader_open_windows;
pub mod reader_owned_windows;
pub mod reader_paste_jobs;
pub mod reader_paste_upload;
pub mod reader_recent;
pub mod reader_ssh_askpass;
pub mod reader_toast;
pub mod reader_trash_dialog;
#[cfg(unix)]
pub mod reader_trash_fs;
#[cfg(windows)]
#[path = "reader_trash_fs_windows.rs"]
pub mod reader_trash_fs;
pub mod reader_trash_history;
pub mod reader_trash_inventory;
pub mod reader_trash_messages;
pub mod reader_trash_operation;
pub mod reader_welcome;
pub mod running_clock;
pub mod shortcut_toast;
pub mod update_scheduler;
pub mod vault_changes;
// #4009: a launch whose first window fails ends with a native message.
pub mod first_window;
// #4232: the window for a start that is refused, and the unsaved-state notice.
pub mod startup_failure;
// Graceful quit on SIGTERM and SIGINT.
#[cfg(unix)]
pub mod termination;
// `okilum t3-sign-in`: headless T3 MCP token renewal into the macOS keychain.
pub mod t3_sign_in_cli;
#[cfg(windows)]
pub mod url_protocol;
// #1097: the OS name in the version line and Feedback.
#[cfg(any(target_os = "linux", test))]
pub mod linux_install_display;
pub mod version_info;
pub mod version_line;
#[cfg(any(windows, test))]
pub mod windows_about;
#[cfg(windows)]
pub mod windows_cli_path;
#[cfg(any(windows, test, feature = "test-support"))]
#[cfg_attr(not(windows), allow(dead_code))]
pub mod windows_uninstall;
// #3756: Restart now reports an update Velopack did not install.
#[cfg(any(windows, test, feature = "test-support"))]
#[cfg_attr(not(windows), allow(dead_code))]
pub mod windows_update_restart;

#[cfg(test)]
#[allow(unused_imports)]
use okilum_shell_kit::bidi_geometry as vendor_bidi_geometry;

#[cfg(test)]
use okilum_shell_kit::test_support::init as test_init;

/// Whether this build has the platform crate's `test-support` feature: true
/// only in test builds. `okilum --build-info` reports it (#1043, #3234).
pub const TEST_SUPPORT: bool = cfg!(feature = "test-support") || okilum_pdf::TEST_SUPPORT;

/// Linux Sprint credential key prefix, mirroring `linux_sprint::credential_key`.
pub(crate) fn credential_key(key: &str) -> String {
    if cfg!(all(target_os = "linux", feature = "linux-sprint")) {
        format!("okilum-sprint:{key}")
    } else {
        key.to_owned()
    }
}

/// What platform modules take from the root, as `use super::*` did in the app.
#[allow(unused_imports)]
pub(crate) mod prelude {
    pub(crate) use crate::{note_paste, note_upload, open_in, pdf_engine, platform};
    pub(crate) use gpui::prelude::FluentBuilder as _;
    pub(crate) use gpui::*;
    pub(crate) use gpui_component::{
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Root, Sizable as _, Theme,
        TitleBar,
    };
    pub(crate) use okilum_shell_kit::{brand, reader_ui_state, window_state};
    pub(crate) use std::path::{Path, PathBuf};
    pub(crate) use std::rc::Rc;
    pub(crate) use std::sync::Arc;
    pub(crate) use std::time::Duration;
}
