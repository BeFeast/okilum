//! The windows that were open, so a launch can restore the workspace (#1325).
//! The set is rewritten whenever a window opens, closes or
//! shows another vault, so a crash, a forced quit or a logout keeps the latest
//! one; quit writes the final set and later closes no longer change it.
//! Each window reopens on the note it showed (#1375); a window on its vault's
//! last note also gets its position back, which is stored per vault.
//! Each window retains its explicit vault or single-file mode (#1527).
use gpui::{App, Global};
use std::path::PathBuf;

use okilum_shell_kit::reader_open_windows::{keep_recorded_windows, write_modes};
pub(crate) use okilum_shell_kit::reader_open_windows::{
    load_session_windows, read_recorded_windows, Unknown, Window,
};
#[cfg(all(feature = "reader-test-support", not(test)))]
use std::path::Path;

/// A window as it is saved, with its single-file mode.
type Recorded = (Window, bool);

/// The least time between two attempts to read a list that could not be read.
const REREAD: std::time::Duration = std::time::Duration::from_secs(5);

struct State {
    directory: PathBuf,
    written: Option<Vec<Recorded>>,
    /// The saved list was not read at the start (#4240). Nothing replaces it
    /// until it is read, in the background or once at quit.
    unread: bool,
    rereading: bool,
    reread_after: std::time::Duration,
    /// Saved windows that no window of this session stands for. They stay in
    /// every list it saves, unchanged.
    unrestored: Vec<Recorded>,
    /// The open windows, each as it opened. A window takes its saved entry
    /// once, by that; where it goes later says nothing about the others.
    opened: Vec<(gpui::AnyWindowHandle, Recorded)>,
    quitting: bool,
    /// The vault window focused last; it stays the front one while another
    /// application has the focus (#1329).
    front: Option<gpui::AnyWindowHandle>,
    pending: Option<gpui::Task<()>>,
}
impl Global for State {}

impl State {
    /// Take the saved entry equal to `window`. Anything less certain keeps it:
    /// a window too many can be closed, a lost one is gone.
    fn claim(&mut self, window: &Recorded) -> bool {
        let same = self.unrestored.iter().position(|saved| saved == window);
        same.map(|same| self.unrestored.remove(same)).is_some()
    }

    fn follow(&mut self, open: &[(gpui::AnyWindowHandle, Recorded)]) {
        self.opened
            .retain(|(window, _)| open.iter().any(|(other, _)| other == window));
        for (window, recorded) in open {
            if self.opened.iter().any(|(other, _)| other == window) {
                continue;
            }
            // Without a note it may still be loading, or it is a folder view.
            if self.claim(recorded) || recorded.0 .1.is_some() {
                self.opened.push((*window, recorded.clone()));
            }
        }
    }

    /// Decide once which saved windows this session has not restored.
    fn reread(&mut self, read: Result<Vec<Recorded>, Unknown>) {
        match keep_recorded_windows(&self.directory, read) {
            Ok(saved) => {
                self.unread = false;
                self.unrestored = saved;
                for (_, recorded) in self.opened.clone() {
                    self.claim(&recorded);
                }
            }
            Err(error) => diagnostic_error!("The saved open windows are kept: {error:#}"),
        }
    }
}

pub(crate) fn install(directory: PathBuf, cx: &mut App) {
    cx.set_global(State {
        directory,
        written: None,
        unread: false,
        rereading: false,
        reread_after: std::time::Duration::ZERO,
        unrestored: Vec::new(),
        opened: Vec::new(),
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

/// A reader of the startup snapshot did not get it: keep the saved list. Once
/// this session has saved, the list on disk is its own.
pub(crate) fn hold(unknown: &Unknown, cx: &mut App) {
    diagnostic_error!("Cannot restore the open windows: {unknown}");
    if cx.has_global::<State>() {
        let state = cx.global_mut::<State>();
        state.unread = state.written.is_none();
    }
}

/// The folders and notes of the saved windows that were not restored; `None`
/// while the list is unread.
pub(crate) fn unrestored_paths(cx: &App) -> Option<Vec<PathBuf>> {
    let Some(state) = cx.try_global::<State>() else {
        return Some(Vec::new());
    };
    let windows = state.unrestored.iter().map(|(window, _)| window);
    (!state.unread).then(|| windows.flat_map(paths).collect())
}

/// A window's folder and note.
pub(crate) fn paths((root, note): &Window) -> impl Iterator<Item = PathBuf> {
    let note = note.as_ref().map(|note| root.join(note));
    note.into_iter().chain([root.clone()])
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
    if cx
        .try_global::<State>()
        .is_some_and(|s| s.unread && !s.quitting)
    {
        let open = open_windows(cx);
        let state = cx.global_mut::<State>();
        let read = read_recorded_windows(&state.directory);
        state.reread(read);
        state.follow(&open);
    }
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
    let open = open_windows(cx);
    let state = cx.global_mut::<State>();
    state.follow(&open);
    if state.unread {
        reread(cx);
        return;
    }
    let windows = open.into_iter().map(|(_, recorded)| recorded);
    let list: Vec<_> = state.unrestored.iter().cloned().chain(windows).collect();
    if state.written.as_ref() == Some(&list) {
        return;
    }
    let (windows, modes): (Vec<_>, Vec<_>) = list.iter().cloned().unzip();
    match write_modes(&state.directory, &windows, &modes) {
        Ok(()) => state.written = Some(list),
        Err(error) => diagnostic_error!("Cannot save the open windows: {error:#}"),
    }
}

/// Read the list again off the UI thread, one attempt at a time and only when
/// there is something to save: its disk may be slow or away.
fn reread(cx: &mut App) {
    let state = cx.global_mut::<State>();
    if std::mem::replace(&mut state.rereading, true) {
        return;
    }
    let after = std::mem::replace(&mut state.reread_after, REREAD);
    let directory = state.directory.clone();
    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        executor.timer(after).await;
        let read = executor
            .spawn(async move { read_recorded_windows(&directory) })
            .await;
        cx.update(|cx| {
            let state = cx.global_mut::<State>();
            state.rereading = false;
            if state.quitting || !state.unread {
                return;
            }
            state.reread(read);
            if !state.unread {
                record(cx);
            }
        });
    })
    .detach();
}

/// Vault windows that are open now, the one focused last at the end.
fn open_windows(cx: &App) -> Vec<(gpui::AnyWindowHandle, Recorded)> {
    let windows = cx.windows();
    let active = cx
        .try_global::<State>()
        .and_then(|state| state.front)
        .or_else(|| cx.active_window());
    let mut roots = Vec::new();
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
            reader.reader_window,
            ((reader.vault_root.clone(), note), reader.single_file),
        ));
    }
    // A stable sort keeps the opening order and moves the front window last.
    roots.sort_by_key(|(front, _, _)| *front);
    roots
        .into_iter()
        .map(|(_, window, recorded)| (window, recorded))
        .collect()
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
