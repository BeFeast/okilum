//! The windows that were open, so a launch can restore the workspace (#1325).
//! The set is rewritten whenever a window opens, closes or
//! shows another vault, so a crash, a forced quit or a logout keeps the latest
//! one; quit writes the final set and later closes no longer change it.
//! Each window reopens on the note it showed (#1375); a window on its vault's
//! last note also gets its position back, which is stored per vault.
//! Each window retains its explicit vault or single-file mode (#1527).
use gpui::{AnyWindowHandle, App, Global};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use okilum_shell_kit::reader_open_windows::{keep_recorded_windows, write_modes, Unrestored};
pub use okilum_shell_kit::reader_open_windows::{
    load_session_windows, read_recorded_windows, Recorded, Unknown, Window,
};

/// The least time between two attempts to read a list that could not be read, or
/// to save one that was refused.
const RETRY: std::time::Duration = std::time::Duration::from_secs(5);

pub type OpenWindow = (AnyWindowHandle, Recorded);

type Change = Box<dyn Fn(&mut Unrestored)>;

struct State {
    reader_windows: fn(&App, &[AnyWindowHandle]) -> Vec<OpenWindow>,
    directory: PathBuf,
    written: Option<Vec<Recorded>>,
    /// The last save failed; [`retry`] repeats it (#4397).
    refused: bool,
    retrying: bool,
    /// The number of the latest save, locked while the file is written: a retry
    /// must not put an older list over a newer one.
    saves: Arc<Mutex<u64>>,
    /// The saved list was not read at the start (#4240). Nothing replaces it
    /// until it is read, in the background or once at quit.
    unread: bool,
    rereading: bool,
    reread_after: std::time::Duration,
    /// Saved windows that no window of this session stands for. They stay in
    /// every list it saves, unchanged.
    unrestored: Unrestored,
    /// What changed them while the list is unread, to repeat on it.
    changes: Vec<Change>,
    /// The window that opens each of them. Until it is up, the entry is saved.
    standing: Vec<(gpui::AnyWindowHandle, Recorded)>,
    /// The windows that finished opening, each as it opened (see [`opened`]);
    /// `None` when that stands for no saved window.
    opened: Vec<(gpui::AnyWindowHandle, Option<Recorded>)>,
    quitting: bool,
    /// The vault window focused last; it stays the front one while another
    /// application has the focus (#1329).
    front: Option<gpui::AnyWindowHandle>,
    pending: Option<gpui::Task<()>>,
}
impl Global for State {}

impl State {
    /// A window that is still opening, or did not open, shows no note. While a
    /// saved window of its folder and mode is kept, that one stands for it.
    fn still_saved(&self, window: gpui::AnyWindowHandle, ((root, note), mode): &Recorded) -> bool {
        if self.standing.iter().any(|(other, _)| *other == window) {
            return true;
        }
        note.is_none()
            && !(self.opened.iter()).any(|(other, shown)| *other == window && shown.is_some())
            && (self.unrestored.iter()).any(|((saved, _), m)| saved == root && m == mode)
    }

    fn change(&mut self, change: impl Fn(&mut Unrestored) + 'static) {
        change(&mut self.unrestored);
        if self.unread {
            self.changes.push(Box::new(change));
        }
    }

    /// Decide once which saved windows this session has not restored.
    fn reread(&mut self, read: Result<Vec<Recorded>, Unknown>) {
        match keep_recorded_windows(&self.directory, read) {
            Ok(saved) => {
                self.unread = false;
                self.unrestored = saved.into();
                for change in std::mem::take(&mut self.changes) {
                    change(&mut self.unrestored);
                }
                for recorded in self.opened.clone().into_iter().filter_map(|(_, w)| w) {
                    self.unrestored.replace(&recorded, None);
                }
            }
            Err(error) => diagnostic_error!("The saved open windows are kept: {error:#}"),
        }
    }
}

pub fn install(
    directory: PathBuf,
    reader_windows: fn(&App, &[AnyWindowHandle]) -> Vec<OpenWindow>,
    cx: &mut App,
) {
    cx.set_global(State {
        reader_windows,
        directory,
        written: None,
        refused: false,
        retrying: false,
        saves: Default::default(),
        unread: false,
        rereading: false,
        reread_after: std::time::Duration::ZERO,
        unrestored: Unrestored::default(),
        changes: Vec::new(),
        standing: Vec::new(),
        opened: Vec::new(),
        quitting: false,
        front: None,
        pending: None,
    });
    cx.on_window_closed(|cx, id| {
        let state = cx.global_mut::<State>();
        (state.opened).retain(|(window, _)| window.window_id() != id);
        (state.standing).retain(|(window, _)| window.window_id() != id);
        record(cx);
    })
    .detach();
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
pub fn hold(unknown: &Unknown, cx: &mut App) {
    diagnostic_error!("Cannot restore the open windows: {unknown}");
    if cx.has_global::<State>() {
        let state = cx.global_mut::<State>();
        state.unread = state.written.is_none();
    }
}

/// Report the end of opening. Returns whether the window now stands for a saved one.
pub fn opened(window: AnyWindowHandle, recorded: Option<Recorded>, up: bool, cx: &mut App) -> bool {
    if !cx.has_global::<State>() {
        return false;
    }
    let state = cx.global_mut::<State>();
    let standing = state.standing.iter().position(|(w, _)| *w == window);
    let saved = standing.map(|index| state.standing.remove(index).1);
    let saved = saved.filter(|_| up);
    let up = saved.is_some();
    if up {
        state.opened.retain(|(other, _)| *other != window);
    } else if state.opened.iter().any(|(other, _)| *other == window) {
        return false;
    }
    let recorded = saved.or(recorded);
    // While the list is unread, `reread` does this for every such window.
    if let Some(recorded) = recorded.as_ref().filter(|_| !state.unread) {
        state.unrestored.replace(recorded, None);
    }
    state.opened.push((window, recorded));
    record_soon(cx);
    up
}

/// These saved windows are about to open. Each stays in the list until its
/// window is up, so a quit or a crash meanwhile loses none (#4346).
pub fn restoring(windows: &[Recorded], cx: &mut App) {
    if cx.has_global::<State>() {
        let windows = windows.to_vec();
        (cx.global_mut::<State>()).change(move |kept| kept.restoring(&windows));
    }
}

/// An update restart opens these windows, not the list. What else is saved is
/// read off the UI thread meanwhile, and nothing is written before that (#4384).
pub fn restarting(windows: Vec<Recorded>, cx: &mut App) {
    if cx.has_global::<State>() {
        let state = cx.global_mut::<State>();
        state.unread = true;
        state.change(move |kept| kept.restarting(&windows));
        reread(cx);
    }
}

/// `window` opens this saved one.
pub fn stands_for(window: gpui::AnyWindowHandle, saved: Recorded, cx: &mut App) {
    if cx.has_global::<State>() {
        cx.global_mut::<State>().standing.push((window, saved));
    }
}

/// The saved window of this folder and mode that was in front.
pub fn kept(root: &std::path::Path, single_file: bool, cx: &App) -> Option<Recorded> {
    let mut kept = cx.try_global::<State>()?.unrestored.iter().rev();
    kept.find(|((r, _), mode)| r == root && *mode == single_file)
        .cloned()
}

/// The saved window that `window` is still opening.
pub fn standing(window: gpui::AnyWindowHandle, cx: &App) -> Option<Recorded> {
    let standing = &cx.try_global::<State>()?.standing;
    let found = standing.iter().find(|(other, _)| *other == window);
    found.map(|(_, saved)| saved.clone())
}

pub fn is_kept(saved: &Recorded, cx: &App) -> bool {
    cx.try_global::<State>()
        .is_some_and(|state| state.unrestored.contains(saved))
}

/// Keep `other` instead of this saved window, or give it up.
pub fn replace(saved: &Recorded, other: Option<Recorded>, cx: &mut App) {
    if cx.has_global::<State>() {
        let saved = saved.clone();
        (cx.global_mut::<State>()).change(move |kept| kept.replace(&saved, other.clone()));
        record_soon(cx);
    }
}

/// Startup closes this window, which had opened: it stays saved.
pub fn keep(window: gpui::AnyWindowHandle, cx: &mut App) {
    let Some(state) = cx.try_global::<State>() else {
        return;
    };
    let open = open_windows(cx, state.reader_windows)
        .into_iter()
        .find(|(w, _)| *w == window);
    if let Some((_, recorded)) = open.filter(|_| standing(window, cx).is_none()) {
        if cx.has_global::<State>() {
            cx.global_mut::<State>().unrestored.keep(recorded);
        }
    }
}

/// The user took this vault off the list or replaced it.
pub fn forget(vault: &std::path::Path, cx: &mut App) {
    if cx.has_global::<State>() {
        let vault = vault.to_owned();
        (cx.global_mut::<State>()).change(move |kept| kept.forget(&vault));
        record_soon(cx);
    }
}

/// The folders and notes of the saved windows that were not restored; `None`
/// while the list is unread.
pub fn unrestored_paths(cx: &App) -> Option<Vec<PathBuf>> {
    let Some(state) = cx.try_global::<State>() else {
        return Some(Vec::new());
    };
    let windows = state.unrestored.iter().map(|(window, _)| window);
    (!state.unread).then(|| windows.flat_map(paths).collect())
}

/// A window's folder and note.
pub fn paths((root, note): &Window) -> impl Iterator<Item = PathBuf> {
    let note = note.as_ref().map(|note| root.join(note));
    note.into_iter().chain([root.clone()])
}

/// [`hold`] when that kept the windows of the last session from opening.
pub fn not_restored(unknown: &Unknown, cx: &mut App) {
    hold(unknown, cx);
    if matches!(unknown, Unknown::Unreadable(_)) {
        crate::startup_failure::show_unread_session(cx);
    }
}

/// Write the final set. Windows closing as the app ends leave it as it is.
pub fn quit(cx: &mut App) {
    if cx
        .try_global::<State>()
        .is_some_and(|s| s.unread && !s.quitting)
    {
        let state = cx.global_mut::<State>();
        let read = read_recorded_windows(&state.directory);
        state.reread(read);
    }
    record(cx);
    if cx.has_global::<State>() {
        cx.global_mut::<State>().quitting = true;
    }
}

/// A vault window got the focus: it is the front one. Written after the
/// switching settles, so a run of quick switches is one write (#1329).
pub fn focused(window: gpui::AnyWindowHandle, cx: &mut App) {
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
pub fn record_soon(cx: &mut App) {
    cx.defer(record);
}

fn record(cx: &mut App) {
    let Some(state) = cx.try_global::<State>() else {
        return;
    };
    if state.quitting {
        return;
    }
    if state.unread {
        reread(cx);
        return;
    }
    let list = current(cx);
    let state = cx.global_mut::<State>();
    if !state.refused && state.written.as_ref() == Some(&list) {
        return;
    }
    let saved = {
        let mut latest = state.saves.lock().unwrap_or_else(PoisonError::into_inner);
        *latest += 1;
        write(&state.directory, &list)
    };
    state.refused = saved.is_err();
    match saved {
        Ok(()) => state.written = Some(list),
        Err(error) => {
            diagnostic_error!("Cannot save the open windows: {error:#}");
            retry(cx);
        }
    }
}

/// The list to save now.
fn current(cx: &App) -> Vec<Recorded> {
    let state = cx.global::<State>();
    let windows = (open_windows(cx, state.reader_windows).into_iter())
        .filter(|(window, recorded)| !state.still_saved(*window, recorded))
        .map(|(_, recorded)| recorded);
    state.unrestored.iter().cloned().chain(windows).collect()
}

fn write(directory: &std::path::Path, list: &[Recorded]) -> anyhow::Result<()> {
    let (windows, modes): (Vec<_>, Vec<_>) = list.iter().cloned().unzip();
    write_modes(directory, &windows, &modes)
}

/// Save the refused list again off the UI thread, one attempt at a time, until
/// it or a newer one is saved: no window may change after space is free (#4397).
fn retry(cx: &mut App) {
    if std::mem::replace(&mut cx.global_mut::<State>().retrying, true) {
        return;
    }
    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        loop {
            executor.timer(RETRY).await;
            let next = cx.update(|cx| {
                let state = cx.global_mut::<State>();
                if state.quitting || !state.refused {
                    state.retrying = false;
                    return None;
                }
                let (directory, saves) = (state.directory.clone(), state.saves.clone());
                let number = *saves.lock().unwrap_or_else(PoisonError::into_inner);
                Some((state.unread, directory, saves, number, current(cx)))
            });
            let Some((unread, directory, saves, number, list)) = next else {
                return;
            };
            if unread {
                // Saves once the list was read.
                cx.update(reread);
                continue;
            }
            let saved = executor
                .spawn(async move {
                    let latest = saves.lock().unwrap_or_else(PoisonError::into_inner);
                    // Told as refused again, which keeps the disk notice.
                    (*latest == number && write(&directory, &list).is_ok()).then_some(list)
                })
                .await;
            cx.update(|cx| {
                let state = cx.global_mut::<State>();
                let latest = *state.saves.lock().unwrap_or_else(PoisonError::into_inner);
                if saved.is_some() && latest == number {
                    state.written = saved;
                    state.refused = false;
                }
            });
        }
    })
    .detach();
}

/// Read the list again off the UI thread, one attempt at a time and only when
/// there is something to save: its disk may be slow or away.
fn reread(cx: &mut App) {
    let state = cx.global_mut::<State>();
    if std::mem::replace(&mut state.rereading, true) {
        return;
    }
    let after = std::mem::replace(&mut state.reread_after, RETRY);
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
pub fn open_windows(
    cx: &App,
    reader_windows: fn(&App, &[AnyWindowHandle]) -> Vec<OpenWindow>,
) -> Vec<OpenWindow> {
    let windows = cx.windows();
    let active = cx
        .try_global::<State>()
        .and_then(|state| state.front)
        .or_else(|| cx.active_window());
    let mut roots = reader_windows(cx, &windows);
    // Keep one entry per window (#1335). A stable sort keeps the opening
    // order and moves the front window last.
    roots.sort_by_key(|(window, _)| active == Some(*window));
    roots
}
