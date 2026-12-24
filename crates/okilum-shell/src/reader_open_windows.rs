//! The windows that were open, so a launch can restore the workspace (#1325).
//! The set is rewritten whenever a window opens, closes or
//! shows another vault, so a crash, a forced quit or a logout keeps the latest
//! one; quit writes the final set and later closes no longer change it.
//! Each window reopens on the note it showed (#1375); a window on its vault's
//! last note also gets its position back, which is stored per vault.
//! Each window retains its explicit vault or single-file mode (#1527).
use gpui::{App, Global};
use std::path::PathBuf;

pub(crate) use okilum_shell_kit::reader_open_windows::{
    load_session_windows, read_recorded_windows, Unknown, Window,
};
use okilum_shell_kit::reader_open_windows::{
    recover_recorded_windows, with_unrestored, write_modes,
};
#[cfg(all(feature = "reader-test-support", not(test)))]
use std::path::Path;

struct State {
    directory: PathBuf,
    written: Option<(Vec<Window>, Vec<bool>)>,
    /// The saved list was not read at the start (#4240). Nothing replaces it
    /// until it is read; its windows then stay in every list of this session.
    unread: bool,
    unrestored: Vec<(Window, bool)>,
    quitting: bool,
    /// The vault window focused last; it stays the front one while another
    /// application has the focus (#1329).
    front: Option<gpui::AnyWindowHandle>,
    pending: Option<gpui::Task<()>>,
}
impl Global for State {}

pub(crate) fn install(directory: PathBuf, cx: &mut App) {
    cx.set_global(State {
        directory,
        written: None,
        unread: false,
        unrestored: Vec::new(),
        quitting: false,
        front: None,
        pending: None,
    });
    cx.on_window_closed(|cx, _| record(cx)).detach();
    let mut saving = Some(okilum_shell_kit::quit_watchdog::saving());
    cx.on_app_quit(move |cx| {
        let _saving = saving.take();
        quit(cx);
        async {}
    })
    .detach();
}

/// A reader of the startup snapshot did not get it: keep the saved list.
pub(crate) fn hold(unknown: &Unknown, cx: &mut App) {
    diagnostic_error!("Cannot restore the open windows: {unknown}");
    if cx.has_global::<State>() {
        cx.global_mut::<State>().unread = true;
    }
}

/// [`hold`] when that kept the windows of the last session from opening.
pub(crate) fn not_restored(unknown: &Unknown, cx: &mut App) {
    hold(unknown, cx);
    if matches!(unknown, Unknown::Unreadable(_)) {
        okilum_shell_platform::startup_failure::show_unread_session(cx);
    }
}

/// Write the final set. Windows closing as the app ends leave it as it is.
pub(crate) fn quit(cx: &mut App) {
    record(cx);
    if cx.has_global::<State>() {
        cx.global_mut::<State>().quitting = true;
    }
}

/// A vault window got the focus: it is the front one. Written after the
/// switching settles, so a run of quick switches is one write (#1329).
pub(crate) fn focused(window: gpui::AnyWindowHandle, cx: &mut App) {
    if !cx.has_global::<State>() {
        return;
    }
    let task = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(300))
            .await;
        cx.update(record);
    });
    let state = cx.global_mut::<State>();
    state.front = Some(window);
    // Dropping the previous task cancels its write.
    state.pending = Some(task);
}

/// Rewrite the set after this effect cycle, once a new window is in the
/// window list.
pub(crate) fn record_soon(cx: &mut App) {
    cx.defer(record);
}

fn record(cx: &mut App) {
    let Some(state) = cx.try_global::<State>() else {
        return;
    };
    if state.quitting {
        return;
    }
    let windows = open_windows(cx);
    let state = cx.global_mut::<State>();
    if !state.unread && state.written.as_ref() == Some(&windows) {
        return;
    }
    if state.unread {
        match recover_recorded_windows(&state.directory) {
            Ok(saved) => (state.unrestored, state.unread) = (saved, false),
            Err(error) => {
                diagnostic_error!("The saved open windows are kept: {error:#}");
                return;
            }
        }
    }
    let (list, modes) = with_unrestored(&state.unrestored, &windows);
    match write_modes(&state.directory, &list, &modes) {
        Ok(()) => cx.global_mut::<State>().written = Some(windows),
        Err(error) => diagnostic_error!("Cannot save the open windows: {error:#}"),
    }
}

/// Vault windows that are open now, the one focused last at the end.
fn open_windows(cx: &App) -> (Vec<Window>, Vec<bool>) {
    let windows = cx.windows();
    let active = cx
        .try_global::<State>()
        .and_then(|state| state.front)
        .or_else(|| cx.active_window());
    let mut roots: Vec<(bool, Window, bool)> = Vec::new();
    for reader in super::reader_open::readers(cx) {
        let reader = reader.read(cx);
        // One entry per window: two windows of a vault are listed twice and
        // both come back (#1335).
        // Checkout rules are reopened from their dashboard.
        if reader.read_only || !windows.contains(&reader.reader_window) {
            continue;
        }
        let note = Some(reader.selected_file().to_owned()).filter(|note| !note.is_empty());
        roots.push((
            active == Some(reader.reader_window),
            (reader.vault_root.clone(), note),
            reader.single_file,
        ));
    }
    // A stable sort keeps the opening order and moves the front window last.
    roots.sort_by_key(|(front, _, _)| *front);
    roots
        .into_iter()
        .map(|(_, window, mode)| (window, mode))
        .unzip()
}

/// The vault roots to reopen, in order; empty when none were recorded or the
/// file cannot be read, so startup falls back to the last vault.
#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) fn load(directory: &Path) -> Vec<PathBuf> {
    load_windows(directory)
        .into_iter()
        .map(|(root, _)| root)
        .collect()
}

/// The windows to reopen, each with the note it showed. A note that is not
/// a plain relative path is dropped, and the window opens as its vault would.
#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) fn load_windows(directory: &Path) -> Vec<Window> {
    load_session_windows(directory)
        .into_iter()
        .map(|(window, _)| window)
        .collect()
}
