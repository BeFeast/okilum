//! Saved windows that did not open (#4346). Such a window is on screen before
//! its folder is checked, and closing the last window ends the app on Linux and
//! Windows: it closes only once another window can say what is missing.
use super::*;
use crate::reader_open_windows as list;
use okilum_shell_kit::load_failure::Cause;

#[derive(Default)]
struct Unopened {
    windows: Vec<AnyWindowHandle>,
    /// Folders the next window has to name.
    untold: Vec<PathBuf>,
    /// Windows that loaded again, by Retry or for another request.
    again: Vec<AnyWindowHandle>,
    /// Windows the user has closed; they go when another one is up.
    closing: Vec<AnyWindowHandle>,
}
impl Global for Unopened {}

/// The window's preparation ended without a note.
pub(super) fn ended_empty(window: AnyWindowHandle, cx: &App) -> bool {
    reader_in(window, cx).is_some_and(|reader| {
        let reader = reader.read(cx);
        !reader.document_ready() && reader.loading.as_ref().is_some_and(|load| !load.active)
    })
}

pub(crate) fn loads_again(window: AnyWindowHandle, cx: &mut App) {
    let again = &mut cx.default_global::<Unopened>().again;
    if !again.contains(&window) {
        again.push(window);
    }
}

/// What the check found is about an earlier load: this window shows a note
/// since, or is loading one.
pub(super) fn moved_on(window: AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<Unopened>()
        .is_some_and(|state| state.again.contains(&window))
        && reader_in(window, cx).is_some()
        && !ended_empty(window, cx)
}

pub(super) fn add(window: AnyWindowHandle, cx: &mut App) {
    cx.default_global::<Unopened>().windows.push(window);
}

pub(super) fn tell(roots: Vec<PathBuf>, cx: &mut App) {
    cx.default_global::<Unopened>().untold.extend(roots);
}

pub(super) fn untold(cx: &App) -> &[PathBuf] {
    cx.try_global::<Unopened>()
        .map_or(&[], |state| &state.untold)
}

pub(crate) fn contains(window: AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<Unopened>()
        .is_some_and(|state| state.windows.contains(&window))
        && !moved_on(window, cx)
}

/// No window is up besides those that did not open.
pub(crate) fn nothing_else(cx: &App) -> bool {
    cx.windows().iter().all(|window| contains(*window, cx))
}

/// Another window may be up now: close these and let it name their folders.
pub(crate) fn replace(cx: &mut App) {
    if cx.has_global::<Unopened>() {
        cx.defer(replace_now);
    }
}

fn replace_now(cx: &mut App) {
    let windows = cx.active_window().into_iter().chain(cx.windows());
    let Some(window) = windows.into_iter().find(|window| !contains(*window, cx)) else {
        return;
    };
    let state = cx.default_global::<Unopened>();
    let mut untold = std::mem::take(&mut state.untold);
    for unopened in std::mem::take(&mut state.windows) {
        if moved_on(unopened, cx) {
            let root = reader_in(unopened, cx).map(|reader| reader.read(cx).vault_root.clone());
            untold.retain(|other| Some(other) != root.as_ref());
            continue;
        }
        list::keep(unopened, cx);
        let _ = unopened.update(cx, |_, window, cx| {
            crate::reader_diagnostics::window_close_requested(
                window,
                cx,
                "saved target validation failed",
            );
            window.remove_window();
        });
    }
    // The start screen says it on the vault's row or above the list.
    let entry = cx.try_global::<Startup>().and_then(Startup::entry_window);
    if !untold.is_empty() && entry != Some(window) {
        let message = okilum_shell_viewers::reader_startup_data::skipped_message(&untold, cx);
        let _ = window.update(cx, |_, window, cx| {
            crate::reader_toast::transient(message, window, cx)
        });
    }
}

/// This saved window did not open. It stays saved, unless its vault is off the
/// list, for the folder may come back. A target that stays wrong in a folder
/// that can be read would fail at every start with no window to close: it is
/// kept without its note, or given up if it has none.
pub(crate) async fn check(opts: Opts, cx: &mut AsyncApp) {
    let Some(saved) = opts.saved.clone() else {
        return;
    };
    let ((root, note), single_file) = saved.clone();
    let checking = cx.background_executor().spawn(async move {
        let directory = opts.session_directory.clone();
        let hidden = !single_file
            && directory
                .as_deref()
                .is_some_and(|dir| reader_history::ReadingHistory::is_hidden(dir, &root));
        if hidden {
            return Some(None);
        }
        let stays =
            reader_open::resolve_sync(opts, directory).is_ok() || std::fs::read_dir(&root).is_err();
        (!stays).then(|| note.map(|_| ((root, None), single_file)))
    });
    if let Some(other) = checking.await {
        cx.update(|cx| list::replace(&saved, other, cx));
    }
}

/// The check ended after the window had shown something or had been waited for
/// long enough. If it is the only one, startup goes on to its fallback, also
/// when the user has closed it meanwhile without having seen a note.
pub(super) async fn failed_late(
    window: AnyWindowHandle,
    opts: Opts,
    base: Opts,
    cx: &mut AsyncApp,
) {
    let up = cx.update(|cx| cx.windows().contains(&window));
    let kept = |cx: &mut App| opts.saved.as_ref().is_some_and(|s| list::is_kept(s, cx));
    if !up && !cx.update(kept) {
        return;
    }
    let root = opts.vault.clone();
    check(opts, cx).await;
    let alone = cx.update(|cx| {
        if up {
            add(window, cx);
        }
        tell(root.into_iter().collect(), cx);
        replace(cx);
        nothing_else(cx)
    });
    if alone {
        fall_back(base, cx).await;
    }
}

/// The user closed this window while its check was still running.
pub(super) fn close_if_asked(window: AnyWindowHandle, cx: &mut App) {
    let state = cx.try_global::<Unopened>();
    if state.is_some_and(|state| state.closing.contains(&window)) {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
}

impl crate::Reader {
    /// The user closes a window that did not open its saved folder. If it is the
    /// only one, it waits for the start screen, which says why; a second close
    /// is not held back. If the folder is there and something else is wrong, the
    /// saved window is given up: it would fail like this at every start.
    pub(crate) fn close_waits_for_startup(&self, cx: &mut App) -> bool {
        let window = self.reader_window;
        let Some(saved) = list::standing(window, cx) else {
            return false;
        };
        let Some(load) = self.loading.as_ref().filter(|load| !load.active) else {
            return false;
        };
        let cause = load.failure.as_ref().and_then(|failure| failure.cause);
        if !matches!(
            cause,
            Some(Cause::Missing | Cause::NoPermission | Cause::NetworkAway)
        ) {
            list::replace(&saved, None, cx);
            return false;
        }
        let mut others = cx.windows().into_iter().filter(|other| *other != window);
        let alone = others.all(|other| contains(other, cx));
        let closing = &mut cx.default_global::<Unopened>().closing;
        if closing.contains(&window) {
            return false;
        }
        if alone {
            closing.push(window);
        }
        let base = Opts {
            session_directory: self.session_directory.clone(),
            cache_base_override: load.opts.cache_base_override.clone(),
            restore_workspace: true,
            ..Default::default()
        };
        let launching = cx.try_global::<Startup>().is_some_and(Startup::launching);
        let ((root, note), _) = saved.clone();
        let reading = cx.background_executor().spawn(async move {
            let there = std::fs::read_dir(&root).is_ok();
            let opens = note.is_some_and(|note| std::fs::File::open(root.join(note)).is_ok());
            (there, opens)
        });
        cx.spawn(async move |cx| {
            let (there, opens) = reading.await;
            cx.update(|cx| {
                if there && !opens {
                    list::replace(&saved, None, cx);
                }
                if there {
                    close_if_asked(window, cx);
                } else if alone && !launching {
                    add(window, cx);
                    tell(vec![saved.0 .0], cx);
                }
            });
            if !there && alone && !launching {
                fall_back(base, cx).await;
            }
        })
        .detach();
        alone
    }
}
