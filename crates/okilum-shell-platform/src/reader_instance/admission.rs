//! When the owner may answer "OK" (#4255): once the UI thread has taken the
//! request, not when it was queued. A UI thread that saves before a quit takes
//! nothing, and may never again, so its sender must not go away satisfied.
use super::{handover, Request};
use gpui::{App, Global};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// How long a request waits for the UI thread before its sender must ask again.
/// Shorter than the sender's own patience (`ANSWER`), also in older versions.
pub(super) const TAKE: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct State {
    /// The UI thread takes requests. Before that, a starting app queues them.
    attended: bool,
    /// A quit has begun and cannot be cancelled any more.
    closed: bool,
    last: u64,
    /// The one request that is offered and not taken yet.
    offered: Option<u64>,
}

pub struct Admission {
    directory: PathBuf,
    state: Mutex<State>,
    changed: Condvar,
}

/// Lets the UI thread take a request that the listener still offers.
pub(super) struct Ticket {
    admission: Arc<Admission>,
    number: u64,
}

pub(super) enum Outcome {
    Taken,
    Refused,
    /// Nobody receives requests any more.
    Ended,
}

impl Admission {
    pub(super) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn attend(&self) {
        self.state().attended = true;
    }

    fn close(&self) {
        self.state().closed = true;
        self.changed.notify_all();
    }

    /// Queue `request` and wait until the UI thread has taken it.
    pub(super) fn offer(
        self: &Arc<Self>,
        send: &async_channel::Sender<Request>,
        mut request: Request,
    ) -> Outcome {
        let mut state = self.state();
        if state.closed {
            return Outcome::Refused;
        }
        if !state.attended {
            return match send.try_send(request) {
                Ok(()) => Outcome::Taken,
                Err(_) => Outcome::Ended,
            };
        }
        state.last += 1;
        let number = state.last;
        state.offered = Some(number);
        request.ticket = Some(Ticket {
            admission: self.clone(),
            number,
        });
        if send.try_send(request).is_err() {
            return Outcome::Ended;
        }
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, TAKE, |state| {
                state.offered.is_some() && !state.closed
            })
            .unwrap_or_else(|e| e.into_inner());
        // Still offered: withdraw it, so that it cannot be taken later as well.
        match state.offered.take() {
            Some(_) => Outcome::Refused,
            None => Outcome::Taken,
        }
    }
}

impl Request {
    /// Whether this request is still offered; its sender is told that it was
    /// taken. One that was withdrawn is asked again by its sender.
    fn take(&self) -> bool {
        let Some(ticket) = &self.ticket else {
            return true;
        };
        let mut state = ticket.admission.state();
        if state.closed || state.offered != Some(ticket.number) {
            return false;
        }
        state.offered = None;
        ticket.admission.changed.notify_all();
        true
    }
}

struct Serving(Arc<Admission>);
impl Global for Serving {}

/// Open requests on the UI thread until the app quits.
pub fn serve(
    admission: Arc<Admission>,
    requests: async_channel::Receiver<Request>,
    cx: &mut App,
    open: impl Fn(Request, &mut App) + 'static,
) {
    cx.set_global(Serving(admission.clone()));
    let quitting = admission.clone();
    cx.on_app_quit(move |_| {
        quitting.close();
        async {}
    })
    .detach();
    // Except on macOS, GPUI quits when the last window closes. Work that is
    // already queued on this thread still runs before that quit is processed.
    let last_closed = Rc::new(Cell::new(false));
    if !cfg!(target_os = "macos") {
        let last_closed = last_closed.clone();
        cx.on_window_closed(move |cx, _| last_closed.set(cx.windows().is_empty()))
            .detach();
    }
    cx.spawn(async move |cx| {
        admission.attend();
        while let Ok(request) = requests.recv().await {
            cx.update(|cx| {
                let ending = last_closed.get() && cx.windows().is_empty();
                if !ending && request.take() {
                    open(request, cx);
                }
            });
        }
    })
    .detach();
}

/// Quit. Later requests are refused, and their senders wait for the lock.
pub fn quit(cx: &mut App) {
    // macOS can still cancel this quit (the updater's freshness check), so
    // there only the quit observer of `serve` closes.
    if !cfg!(target_os = "macos") {
        if let Some(serving) = cx.try_global::<Serving>() {
            serving.0.close();
        }
    }
    cx.quit();
}

/// Quit for an armed update, whose helper starts the new version.
pub fn quit_for_update(cx: &mut App) {
    announce_update(cx);
    quit(cx);
}

/// An update helper restarts the app after this quit: a launch that waits for
/// it must leave the lock to the new version.
pub fn announce_update(cx: &App) {
    if let Some(serving) = cx.try_global::<Serving>() {
        if let Err(error) = handover::announce_update(&serving.0.directory) {
            diagnostic_error!("Cannot announce the update restart: {error:#}");
        }
    }
}

/// The update did not go ahead.
pub fn withdraw_update(cx: &App) {
    if let Some(serving) = cx.try_global::<Serving>() {
        handover::withdraw_update(&serving.0.directory);
    }
}
