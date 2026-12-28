//! Deferred Quit and window-close coordination while unsaved editors write on
//! their background workers (#4436). Once no save is running, the caller's
//! existing synchronous path runs as the final check.
use gpui::{AnyWindowHandle, App, Global, Window};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(25);
/// If the person keeps typing across this many extra save rounds, or starts
/// typing after this long, cancel the pending Quit/close so it never surprises
/// them minutes later.
const MAX_TYPING_SAVES: u8 = 2;
const MAX_TYPING_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveWait {
    /// No editor is saving or needs another worker save.
    Idle,
    /// At least one worker save or recovery persist is still running.
    Running,
    /// New edits typed during the wait started another worker save round.
    StartedNew,
}

impl SaveWait {
    pub fn is_busy(self) -> bool {
        self != Self::Idle
    }

    pub fn started(running: bool, first: bool) -> Self {
        if !running {
            Self::Idle
        } else if first {
            Self::Running
        } else {
            Self::StartedNew
        }
    }

    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::StartedNew, _) | (_, Self::StartedNew) => Self::StartedNew,
            (Self::Running, _) | (_, Self::Running) => Self::Running,
            (Self::Idle, Self::Idle) => Self::Idle,
        }
    }

    pub fn fold(iter: impl IntoIterator<Item = Self>) -> Self {
        iter.into_iter().fold(Self::Idle, Self::combine)
    }
}

type PollFn = fn(Option<AnyWindowHandle>, bool, &mut App) -> SaveWait;
pub type WindowRetry = Box<dyn FnOnce(&mut Window, &mut App)>;

struct QuitWait {
    retry: fn(&mut App),
    started: Instant,
    extra_saves: u8,
}

struct WindowWait {
    window: AnyWindowHandle,
    finish: WindowRetry,
    started: Instant,
    extra_saves: u8,
}

#[derive(Default)]
struct State {
    poll: Option<PollFn>,
    quit: Option<QuitWait>,
    windows: Vec<WindowWait>,
    polling: bool,
    finishing_quit: bool,
    finishing_window: Option<AnyWindowHandle>,
}
impl Global for State {}

/// Returns `true` when the caller should run its synchronous Quit check now.
/// Returns `false` when worker saves are running (or a Quit is already waiting).
pub fn request_quit(poll: PollFn, retry: fn(&mut App), cx: &mut App) -> bool {
    let state = cx.default_global::<State>();
    if state.finishing_quit {
        return true;
    }
    if state.quit.is_some() {
        return false;
    }
    if poll(None, true, cx) == SaveWait::Idle {
        return true;
    }
    let state = cx.global_mut::<State>();
    state.poll = Some(poll);
    state.quit = Some(QuitWait {
        retry,
        started: Instant::now(),
        extra_saves: 0,
    });
    state.windows.clear();
    ensure_polling(cx);
    false
}

/// Checks whether a window-close wait can bypass or is already active before
/// the caller starts worker saves on a currently borrowed `Reader`.
pub fn window_preflight(window: AnyWindowHandle, cx: &mut App) -> Option<bool> {
    let state = cx.default_global::<State>();
    if state.finishing_window == Some(window) {
        return Some(true);
    }
    if state.quit.is_some() || state.windows.iter().any(|w| w.window == window) {
        return Some(false);
    }
    None
}

/// Registers a deferred window close after the caller already started saves
/// (`initial != SaveWait::Idle`). Returns `true` when `initial == SaveWait::Idle`.
pub fn register_window(
    window: AnyWindowHandle,
    initial: SaveWait,
    poll: PollFn,
    finish: WindowRetry,
    cx: &mut App,
) -> bool {
    if initial == SaveWait::Idle {
        return true;
    }
    let state = cx.default_global::<State>();
    state.poll = Some(poll);
    state.windows.push(WindowWait {
        window,
        finish,
        started: Instant::now(),
        extra_saves: 0,
    });
    ensure_polling(cx);
    false
}

/// Returns `true` when the caller should run its synchronous window-close check now.
/// Use when no `Reader` entity is currently borrowed.
pub fn request_window(
    window: AnyWindowHandle,
    poll: PollFn,
    finish: WindowRetry,
    cx: &mut App,
) -> bool {
    if let Some(immediate) = window_preflight(window, cx) {
        return immediate;
    }
    let initial = poll(Some(window), true, cx);
    register_window(window, initial, poll, finish, cx)
}

/// Wakes a waiting Quit or window close immediately when a worker save or
/// recovery persist completes, avoiding an extra poll interval.
pub fn notify_save_done(cx: &mut App) {
    let waiting = cx
        .try_global::<State>()
        .is_some_and(|s| s.quit.is_some() || !s.windows.is_empty());
    if waiting {
        cx.defer(|cx| {
            let _ = step(cx);
        });
    }
}

fn ensure_polling(cx: &mut App) {
    let state = cx.default_global::<State>();
    if state.polling {
        return;
    }
    state.polling = true;
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(POLL_INTERVAL).await;
        let keep_going = cx.update(step);
        if !keep_going {
            break;
        }
    })
    .detach();
}

fn should_cancel(extra_saves: &mut u8, started: Instant) -> bool {
    *extra_saves = extra_saves.saturating_add(1);
    *extra_saves >= MAX_TYPING_SAVES || started.elapsed() >= MAX_TYPING_WAIT
}

fn step(cx: &mut App) -> bool {
    let (poll, has_quit) = {
        let state = cx.default_global::<State>();
        (state.poll, state.quit.is_some())
    };
    let Some(poll) = poll else {
        cx.global_mut::<State>().polling = false;
        return false;
    };
    if has_quit {
        return step_quit(poll, cx);
    }
    step_windows(poll, cx)
}

fn step_quit(poll: PollFn, cx: &mut App) -> bool {
    match poll(None, false, cx) {
        SaveWait::Running => true,
        SaveWait::StartedNew => {
            let cancel = cx
                .global_mut::<State>()
                .quit
                .as_mut()
                .is_none_or(|quit| should_cancel(&mut quit.extra_saves, quit.started));
            if cancel {
                let state = cx.global_mut::<State>();
                state.quit = None;
                state.polling = false;
                false
            } else {
                true
            }
        }
        SaveWait::Idle => {
            let retry = {
                let state = cx.global_mut::<State>();
                state.polling = false;
                state.quit.take().map(|quit| quit.retry)
            };
            if let Some(retry) = retry {
                cx.global_mut::<State>().finishing_quit = true;
                retry(cx);
                cx.global_mut::<State>().finishing_quit = false;
            }
            let state = cx.global_mut::<State>();
            if state.quit.is_some() || !state.windows.is_empty() {
                state.polling = true;
                true
            } else {
                false
            }
        }
    }
}

fn step_windows(poll: PollFn, cx: &mut App) -> bool {
    let open = cx.windows();
    let pending = std::mem::take(&mut cx.global_mut::<State>().windows);
    let mut remaining = Vec::new();
    let mut ready = Vec::new();
    for mut entry in pending {
        if !open.contains(&entry.window) {
            continue;
        }
        match poll(Some(entry.window), false, cx) {
            SaveWait::Running => remaining.push(entry),
            SaveWait::StartedNew => {
                if !should_cancel(&mut entry.extra_saves, entry.started) {
                    remaining.push(entry);
                }
            }
            SaveWait::Idle => ready.push(entry),
        }
    }
    cx.global_mut::<State>().windows.extend(remaining);
    for entry in ready {
        if cx.global::<State>().quit.is_some() {
            break;
        }
        cx.global_mut::<State>().finishing_window = Some(entry.window);
        let _ = entry
            .window
            .update(cx, |_, window, cx| (entry.finish)(window, cx));
        cx.global_mut::<State>().finishing_window = None;
    }
    let state = cx.global_mut::<State>();
    let keep = state.quit.is_some() || !state.windows.is_empty();
    state.polling = keep;
    keep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_wait_combine_prefers_started_new_then_running() {
        assert_eq!(SaveWait::Idle.combine(SaveWait::Idle), SaveWait::Idle);
        assert_eq!(SaveWait::Idle.combine(SaveWait::Running), SaveWait::Running);
        assert_eq!(
            SaveWait::Running.combine(SaveWait::StartedNew),
            SaveWait::StartedNew
        );
        assert_eq!(
            SaveWait::StartedNew.combine(SaveWait::Idle),
            SaveWait::StartedNew
        );
    }

    #[test]
    fn typing_budget_allows_one_extra_round_then_cancels() {
        let started = Instant::now();
        let mut extra = 0;
        assert!(!should_cancel(&mut extra, started));
        assert_eq!(extra, 1);
        assert!(should_cancel(&mut extra, started));
        assert_eq!(extra, 2);
    }
}
