//! Saved windows that did not open (#4346). Such a window is on screen before
//! its folder is checked, and closing the last window ends the app on Linux and
//! Windows: it closes only once another window can say what is missing.
use super::*;
use crate::reader_open_windows as list;

#[derive(Default)]
struct Unopened {
    windows: Vec<AnyWindowHandle>,
    /// Folders the next window has to name.
    untold: Vec<PathBuf>,
    /// Windows that loaded again, by Retry or for another request.
    again: Vec<AnyWindowHandle>,
    /// The one pending close request of a window, by number. Retry or a note
    /// that has opened ends it, and a late answer to it changes nothing.
    closing: Vec<(AnyWindowHandle, usize)>,
    requests: usize,
}
impl Global for Unopened {}

/// Holds back the folder check of a close, as a dead disk does.
#[cfg(any(test, feature = "reader-test-support"))]
pub(crate) struct CloseCheckHold(pub async_channel::Receiver<()>);
#[cfg(any(test, feature = "reader-test-support"))]
impl Global for CloseCheckHold {}

/// The user's close request that this window still waits with.
fn asked(window: AnyWindowHandle, cx: &App) -> Option<usize> {
    let closing = &cx.try_global::<Unopened>()?.closing;
    let found = closing.iter().find(|(other, _)| *other == window);
    found.map(|(_, id)| *id)
}

/// A macOS reopen starts over; nothing asked before it counts.
pub(super) fn reset(cx: &mut App) {
    cx.set_global(Unopened::default());
}

/// The window's preparation ended without a note.
pub(super) fn ended_empty(window: AnyWindowHandle, cx: &App) -> bool {
    reader_in(window, cx).is_some_and(|reader| {
        let reader = reader.read(cx);
        !reader.document_ready() && reader.loading.as_ref().is_some_and(|load| !load.active)
    })
}

pub(crate) fn loads_again(window: AnyWindowHandle, cx: &mut App) {
    let state = cx.default_global::<Unopened>();
    state.closing.retain(|(other, _)| *other != window);
    if !state.again.contains(&window) {
        state.again.push(window);
    }
}

/// The window shows its folder: one that was to close stays, for the user may
/// have typed in it.
pub(crate) fn has_opened(window: AnyWindowHandle, cx: &mut App) {
    if asked(window, cx).is_some() {
        loads_again(window, cx);
    }
}

/// What the check found is about an earlier load: this window shows a note
/// since, or is loading one.
pub(super) fn moved_on(window: AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<Unopened>()
        .is_some_and(|state| state.again.contains(&window))
        && asked(window, cx).is_none()
        && reader_in(window, cx).is_some()
        && !ended_empty(window, cx)
}

pub(super) fn add(window: AnyWindowHandle, cx: &mut App) {
    let windows = &mut cx.default_global::<Unopened>().windows;
    if !windows.contains(&window) {
        windows.push(window);
    }
}

pub(super) fn tell(roots: Vec<PathBuf>, cx: &mut App) {
    let untold = &mut cx.default_global::<Unopened>().untold;
    for root in roots {
        if !untold.contains(&root) {
            untold.push(root);
        }
    }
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

/// The user closed the last window without waiting for the start screen, which
/// ends the app everywhere but on macOS. A reopen starts again.
pub(super) fn all_closed(cx: &App) -> bool {
    let state = cx.try_global::<Unopened>();
    cx.windows().is_empty() && state.is_some_and(|state| !state.closing.is_empty())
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
        let Some(reader) = reader_in(unopened, cx) else {
            continue;
        };
        let root = reader.read(cx).vault_root.clone();
        let close = |_: AnyView, window: &mut Window, cx: &mut App| {
            crate::reader_diagnostics::window_close_requested(
                window,
                cx,
                "saved target validation failed",
            );
            // It stays if it holds text that cannot be saved or protected.
            let saved = reader.update(cx, |reader, cx| {
                reader.for_each_pane(cx, |reader, cx| reader.save_source_for_close(cx))
            });
            let closes = saved.into_iter().all(|saved| saved);
            if closes {
                list::keep(unopened, cx);
                window.remove_window();
            }
            closes
        };
        if moved_on(unopened, cx) || matches!(unopened.update(cx, close), Ok(false)) {
            // It is still up, and says itself what it shows.
            untold.retain(|other| *other != root);
        }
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
/// kept without its note, or given up if it has none. Whether the folder is away.
pub(crate) async fn check(opts: Opts, cx: &mut AsyncApp) -> bool {
    let Some(saved) = opts.saved.clone() else {
        return false;
    };
    let ((root, note), single_file) = saved.clone();
    let checking = cx.background_executor().spawn(async move {
        let directory = opts.session_directory.clone();
        let hidden = !single_file
            && directory
                .as_deref()
                .is_some_and(|dir| reader_history::ReadingHistory::is_hidden(dir, &root));
        let away = std::fs::read_dir(&root).is_err();
        if hidden {
            return (Some(None), away);
        }
        let stays = away || reader_open::resolve_sync(opts, directory).is_ok();
        let other = (!stays).then(|| note.map(|_| ((root, None), single_file)));
        (other, away)
    });
    let (other, away) = checking.await;
    if let Some(other) = other {
        cx.update(|cx| list::replace(&saved, other, cx));
    }
    away
}

/// The check ended after the window had shown something or had been waited for
/// long enough. If it is the only one, startup goes on to its fallback.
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

/// Answers close request `id`. If the folder is there now, the saved window is
/// given up and closes. If not, it stays saved, and the only window goes on to
/// the start screen, once startup itself has opened what it could.
async fn answer_close(
    (window, id): (AnyWindowHandle, usize),
    saved: list::Recorded,
    alone: bool,
    base: Opts,
    cx: &mut AsyncApp,
) {
    #[cfg(any(test, feature = "reader-test-support"))]
    if let Some(hold) = cx.update(|cx| cx.try_global::<CloseCheckHold>().map(|h| h.0.clone())) {
        let _ = hold.recv().await;
    }
    // Asked once: a folder that comes back later does not close the window.
    let root = saved.0 .0.clone();
    let reading = (cx.background_executor()).spawn(async move { std::fs::read_dir(root).is_ok() });
    let there = reading.await;
    loop {
        let launching = cx.update(|cx| {
            if asked(window, cx) != Some(id) || !(there || alone) {
                return None;
            }
            if there {
                give_up(window, &saved, cx);
                return None;
            }
            if cx.try_global::<Startup>().is_some_and(Startup::launching) {
                return Some(true);
            }
            if cx.windows().contains(&window) {
                add(window, cx);
            } else if !nothing_else(cx) {
                return None;
            }
            tell(vec![saved.0 .0.clone()], cx);
            replace(cx);
            nothing_else(cx).then_some(false)
        });
        match launching {
            None => return,
            Some(false) => return fall_back(base, cx).await,
            Some(true) => {
                let pause = std::time::Duration::from_millis(100);
                cx.background_executor().timer(pause).await;
            }
        }
    }
}

/// Closes the window like the user does, with the save guard, and forgets it.
fn give_up(window: AnyWindowHandle, saved: &list::Recorded, cx: &mut App) {
    let Some(reader) = reader_in(window, cx).map(|reader| reader.downgrade()) else {
        return list::replace(saved, None, cx);
    };
    let _ = window.update(cx, |_, window, cx| {
        if reader_open::request_reader_close(&reader, "closed while opening", window, cx) {
            list::replace(saved, None, cx);
            window.remove_window();
        }
    });
}

impl crate::Reader {
    /// The user closes a restored window that is still opening, or did not open.
    /// The only window waits for [`answer_close`]; a second close is not held
    /// back. A quit does not come here.
    pub(crate) fn close_waits_for_startup(&self, cx: &mut App) -> bool {
        let window = self.reader_window;
        let Some(saved) = list::standing(window, cx) else {
            return false;
        };
        if asked(window, cx).is_some() {
            return false;
        }
        let mut others = cx.windows().into_iter().filter(|other| *other != window);
        let alone = others.all(|other| contains(other, cx));
        let state = cx.default_global::<Unopened>();
        state.requests += 1;
        let request = (window, state.requests);
        state.closing.push(request);
        let base = Opts {
            session_directory: self.session_directory.clone(),
            #[cfg(any(test, feature = "reader-test-support"))]
            cache_base_override: (self.loading.as_ref())
                .and_then(|load| load.opts.cache_base_override.clone()),
            restore_workspace: true,
            ..Default::default()
        };
        cx.spawn(async move |cx| answer_close(request, saved, alone, base, cx).await)
            .detach();
        alone
    }
}
