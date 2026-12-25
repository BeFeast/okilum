//! Saved windows that did not open (#4346). Such a window is on screen before
//! its folder is checked, and closing the last window ends the app on Linux and
//! Windows: it closes only once another window can say what is missing.
use super::*;

#[derive(Default)]
struct Unopened {
    /// The window, its folder, and whether it showed a note when it failed.
    windows: Vec<(AnyWindowHandle, PathBuf, bool)>,
    /// Folders the next window has to name.
    untold: Vec<PathBuf>,
}
impl Global for Unopened {}

fn shows_note(window: AnyWindowHandle, cx: &App) -> bool {
    reader_in(window, cx).is_some_and(|reader| reader.read(cx).document_ready())
}

/// The window's preparation ended without a note.
pub(super) fn ended_empty(window: AnyWindowHandle, cx: &App) -> bool {
    reader_in(window, cx).is_some_and(|reader| {
        let reader = reader.read(cx);
        !reader.document_ready() && reader.loading.as_ref().is_some_and(|load| !load.active)
    })
}

pub(super) fn add(window: AnyWindowHandle, root: PathBuf, cx: &mut App) {
    let shown = shows_note(window, cx);
    let state = cx.default_global::<Unopened>();
    state.windows.push((window, root, shown));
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
        .is_some_and(|state| state.windows.iter().any(|(other, ..)| *other == window))
}

/// No window is up besides those that did not open.
pub(crate) fn nothing_else(cx: &App) -> bool {
    cx.windows().iter().all(|window| contains(*window, cx))
}

/// Another window may be up now: close these and let it name their folders.
pub(super) fn replace(cx: &mut App) {
    if cx.has_global::<Unopened>() {
        cx.defer(replace_now);
    }
}

fn replace_now(cx: &mut App) {
    let windows = cx.active_window().into_iter().chain(cx.windows());
    let Some(window) = windows.into_iter().find(|window| !contains(*window, cx)) else {
        return;
    };
    let state = std::mem::take(cx.default_global::<Unopened>());
    for (unopened, root, shown) in state.windows {
        // Retry or another vault opened in it meanwhile keeps it.
        if shows_note(unopened, cx) != shown
            || reader_in(unopened, cx).is_none_or(|reader| reader.read(cx).vault_root != root)
        {
            continue;
        }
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
    if !state.untold.is_empty() && entry != Some(window) {
        let message = okilum_shell_viewers::reader_startup_data::skipped_message(&state.untold, cx);
        let _ = window.update(cx, |_, window, cx| {
            crate::reader_toast::transient(message, window, cx)
        });
    }
}

/// A saved window whose folder cannot be read stays in the saved list: the
/// folder may come back. One the user took off the vault list does not.
pub(super) async fn keep_if_away(
    directory: Option<PathBuf>,
    window: ((PathBuf, Option<String>), bool),
    cx: &mut AsyncApp,
) {
    let ((root, _), single_file) = window.clone();
    let away = cx.background_executor().spawn(async move {
        let removed = !single_file
            && directory.is_some_and(|directory| {
                reader_history::ReadingHistory::is_hidden(&directory, &root)
            });
        !removed && std::fs::read_dir(&root).is_err()
    });
    if away.await {
        cx.update(|cx| crate::reader_open_windows::keep(window, cx));
    }
}

/// The check ended after the window had shown something or had been waited for
/// long enough. If it is the only one, startup goes on to its fallback.
pub(super) async fn failed_late(
    handle: AnyWindowHandle,
    window: ((PathBuf, Option<String>), bool),
    base: Opts,
    cx: &mut AsyncApp,
) {
    let root = window.0 .0.clone();
    keep_if_away(base.session_directory.clone(), window, cx).await;
    let alone = cx.update(|cx| {
        if !cx.windows().contains(&handle) {
            return false;
        }
        add(handle, root.clone(), cx);
        tell(vec![root], cx);
        replace(cx);
        nothing_else(cx)
    });
    if alone {
        fall_back(base, cx).await;
    }
}
