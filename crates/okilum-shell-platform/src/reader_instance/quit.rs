//! Launches and links that reach a quitting owner (#4255). They were answered
//! "OK", so the owner starts Okilum again with them as its very last act.
use super::{Ownership, Request};
use gpui::{AnyWindowHandle, App, Global, WindowId};
use okilum_core::deep_link::Position;
use okilum_shell_kit::reader_open_windows::Recorded;
use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

/// What one start can carry, as [`cost`] counts it. Windows allows 32767 UTF-16
/// units for the whole command line, Linux 128 KiB for one argument.
pub(super) const LIMIT: usize = 28_000;

static STAY_CLOSED: AtomicBool = AtomicBool::new(false);

static SESSION_ENDED: AtomicBool = AtomicBool::new(false);

/// This process ends for good: an update helper waits for its end. An `exec`
/// would keep the process that it waits for alive.
pub fn stay_closed() {
    STAY_CLOSED.store(true, Ordering::SeqCst);
}

/// This process ends for good: the session ends, or somebody ended Okilum
/// (SIGTERM). Only an atomic store, so a signal handler may call it.
pub fn session_ended() {
    SESSION_ENDED.store(true, Ordering::SeqCst);
}

pub fn closing_for_update() -> bool {
    STAY_CLOSED.load(Ordering::SeqCst)
}

struct InFlightEntry {
    id: u64,
    request: Request,
}

/// Keeps an accepted request in the queue's in-flight list until its target is
/// actually open, refused with a message, or declined by the user (#4363).
pub struct InFlight {
    id: u64,
    list: Rc<RefCell<Vec<InFlightEntry>>>,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.list.borrow_mut().retain(|entry| entry.id != self.id);
    }
}

/// How long an update restart that restores its windows may hold back links (#4548).
const SERVE_HOLD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Delays opening queued requests until dropped, at most [`SERVE_HOLD_TIMEOUT`]
/// (e.g. while an update restart restores its previous windows, #4363).
pub struct ServeHold(Option<async_channel::Sender<()>>);

impl Drop for ServeHold {
    fn drop(&mut self) {
        self.0.take();
    }
}

#[derive(Default)]
struct ActiveInFlight(Option<InFlight>);
impl Global for ActiveInFlight {}

#[derive(Default)]
struct WindowFlights(Vec<(WindowId, InFlight)>);
impl Global for WindowFlights {}

/// Take the currently dispatching request's in-flight guard so an async open
/// or prompt window can hold it until settled.
pub fn take_in_flight(cx: &mut App) -> Option<InFlight> {
    cx.try_global::<ActiveInFlight>()
        .is_some()
        .then(|| cx.global_mut::<ActiveInFlight>().0.take())
        .flatten()
}

/// Make `flight` active for the synchronous duration of `f`; if `f` does not
/// take it, it drops when `f` returns (settling the request).
pub fn with_in_flight<R>(
    flight: Option<InFlight>,
    cx: &mut App,
    f: impl FnOnce(&mut App) -> R,
) -> R {
    let previous = std::mem::replace(&mut cx.default_global::<ActiveInFlight>().0, flight);
    let result = f(cx);
    // Drop any unclaimed flight before restoring the previous one.
    let _ = std::mem::replace(&mut cx.default_global::<ActiveInFlight>().0, previous);
    result
}

/// Attach an in-flight request to a prompt window ("Open link", vault chooser);
/// closing the window settles (declines) it automatically.
pub fn hold_for_window(window: AnyWindowHandle, flight: Option<InFlight>, cx: &mut App) {
    let Some(flight) = flight else {
        return;
    };
    let id = window.window_id();
    let flights = &mut cx.default_global::<WindowFlights>().0;
    flights.retain(|(handle, _)| *handle != id);
    flights.push((id, flight));
}

/// Take the in-flight request attached to a prompt window when the user accepts it.
pub fn take_window_flight(window: AnyWindowHandle, cx: &mut App) -> Option<InFlight> {
    if !cx.has_global::<WindowFlights>() {
        return None;
    }
    let id = window.window_id();
    let flights = &mut cx.global_mut::<WindowFlights>().0;
    let index = flights.iter().position(|(handle, _)| *handle == id)?;
    Some(flights.swap_remove(index).1)
}

/// Transfer a prompt window's in-flight request into `f`.
pub fn pass_window_flight<R>(
    window: AnyWindowHandle,
    cx: &mut App,
    f: impl FnOnce(&mut App) -> R,
) -> R {
    let flight = take_window_flight(window, cx);
    with_in_flight(flight, cx, f)
}

/// Live flag for a pending note preparation; cleared automatically when its
/// [`PendingGuard`] drops (whether accepted, failed, or refused before exit).
pub struct PendingFlag(Rc<Cell<bool>>);

impl PendingFlag {
    pub fn is_live(&self) -> bool {
        self.0.get()
    }
}

/// Drops a pending note preparation target when the owning closure or task ends.
pub struct PendingGuard(Rc<Cell<bool>>);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Create a linked `(PendingFlag, PendingGuard)` pair (#4363).
pub fn pending_flag() -> (PendingFlag, PendingGuard) {
    let flag = Rc::new(Cell::new(true));
    (PendingFlag(flag.clone()), PendingGuard(flag))
}

fn drop_window_flight(window: WindowId, cx: &mut App) {
    if cx.has_global::<WindowFlights>() {
        cx.global_mut::<WindowFlights>()
            .0
            .retain(|(handle, _)| *handle != window);
    }
}

/// Drop any in-flight request attached to `window` (e.g. once a single-file
/// Reader registers or its initial load fails, #4363).
pub fn drop_window_flight_handle(window: AnyWindowHandle, cx: &mut App) {
    drop_window_flight(window.window_id(), cx);
}

type PendingNote<'a> = (&'a str, Option<&'a Position>);
type ActiveLoad<'a> = (
    Option<&'a Path>,
    Option<&'a str>,
    bool,
    Option<&'a Position>,
);

/// Live target of an open Reader window that is still loading a vault, switching
/// vaults, preparing a note, or holding a queued note behind an initial load (#4363).
pub fn pending_window_target(
    vault_root: &Path,
    single_file: bool,
    queued_note: Option<PendingNote<'_>>,
    preparing_note: Option<PendingNote<'_>>,
    active_load: Option<ActiveLoad<'_>>,
) -> Option<(Recorded, Option<Position>)> {
    let root = active_load
        .and_then(|(vault, ..)| vault)
        .unwrap_or(vault_root);
    let queued_note = queued_note.filter(|(_, landing)| {
        !cfg!(target_os = "linux") || active_load.is_some() || landing.is_none()
    });
    let nonempty = |(note, _): &PendingNote<'_>| !note.is_empty();
    let (note, single, landing) = match queued_note
        .filter(nonempty)
        .or(preparing_note.filter(nonempty))
    {
        Some((note, landing)) => (Some(note), single_file, landing),
        None => active_load.map(|(_, note, single, landing)| (note, single, landing))?,
    };
    let note = note.filter(|n| !n.is_empty()).map(str::to_owned);
    let landing = landing
        .filter(|position| **position != Position::default())
        .cloned();
    Some((((root.to_path_buf(), note), single), landing))
}

/// Sparkle restores windows even if a launch by URL won the race to the
/// instance lock. In that case the normal CLI dispatch is skipped. Deliver
/// the launch link behind the saved requests, once restoration permits it.
pub fn hold_restore(cx: &mut App, link: Option<String>) -> ServeHold {
    let hold = hold_serve(cx);
    if let (Some(link), Some(serving)) = (link, cx.try_global::<Serving>()) {
        if let Some(owner) = serving.0.lock.borrow().as_ref() {
            let _ = owner.requeue.try_send(Request {
                link: Some(link),
                ..Default::default()
            });
        }
    }
    hold
}

/// Hold dispatching queued requests until the returned guard is dropped.
pub fn hold_serve(cx: &mut App) -> ServeHold {
    let Some(serving) = cx.try_global::<Serving>() else {
        return ServeHold(None);
    };
    let (tx, rx) = async_channel::bounded(1);
    *serving.0.serve_gate.borrow_mut() = Some(rx);
    ServeHold(Some(tx))
}

/// The owner's lock and the requests it has not opened yet.
pub struct Queue {
    lock: RefCell<Option<Ownership>>,
    requests: async_channel::Receiver<Request>,
    /// Taken from the queue when the quit could not be stopped any more.
    late: RefCell<Vec<Request>>,
    /// Requests handed to `open` whose window/note/prompt has not settled yet.
    in_flight: Rc<RefCell<Vec<InFlightEntry>>>,
    next_flight_id: Cell<u64>,
    /// Optional gate holding `serve` while update-restart windows are restored.
    serve_gate: RefCell<Option<async_channel::Receiver<()>>>,
    /// The updater can still cancel a quit that the user asked for (macOS).
    cancellable: bool,
    /// Starts Okilum again with these arguments.
    restart: Box<dyn Fn(Vec<OsString>) -> anyhow::Result<()>>,
}

thread_local! {
    /// The user quit Okilum; known on the UI thread. Any other end (SIGTERM,
    /// logout, an update restart) starts nothing: the session is over, or the
    /// helper starts the new version.
    static BY_USER: Cell<bool> = const { Cell::new(false) };
}

/// The updater cancelled the quit, whoever asked for it: Okilum stays open and
/// takes requests again, and a later quit is not one for that update.
pub fn quit_cancelled() {
    BY_USER.set(false);
    STAY_CLOSED.store(false, Ordering::SeqCst);
    SESSION_ENDED.store(false, Ordering::SeqCst);
}

/// The update could not be installed: no helper waits for the end of this
/// process. A quit that somebody asked for, or a SIGTERM, still stands.
pub fn update_failed() {
    STAY_CLOSED.store(false, Ordering::SeqCst);
}

/// No quit of this process starts Okilum again.
fn ends_for_good() -> bool {
    closing_for_update() || SESSION_ENDED.load(Ordering::SeqCst)
}

/// Whether the listener may take nothing more. The flags are set before the quit
/// observers run, and one that saves can hold up [`Queue::begin`] for long. On
/// macOS an installation that fails leaves Okilum open with the mark of the
/// update, so there that mark counts only once the quit has `begun`.
pub(super) fn takes_nothing(begun: bool) -> bool {
    SESSION_ENDED.load(Ordering::SeqCst)
        || closing_for_update() && (begun || !cfg!(target_os = "macos"))
}

/// Whether the end of this quit opens what is left. Only then may a request be
/// answered "OK" during it. On the UI thread.
fn starts_again() -> bool {
    BY_USER.get() && !ends_for_good()
}

pub(super) fn native_flight(request: Request, cx: &App) -> Option<InFlight> {
    cx.try_global::<Serving>()
        .map(|serving| serving.0.track_in_flight(request))
}

struct Serving(Rc<Queue>);
impl Global for Serving {}

impl Request {
    /// Not a plain second start: that one only raises the running app, and as the
    /// only reopened request it opens the last windows.
    pub fn has_target(&self) -> bool {
        self.link.is_some()
            || self.new_draft.is_some()
            || self.vault.is_some()
            || self.path.is_some()
    }

    /// The rules of the command line, which also made every genuine request.
    fn is_launch(&self) -> bool {
        let reader = self.vault.is_some() || self.note.is_some() || self.single_file;
        let paths = [&self.vault, &self.path, &self.index_dir];
        let note = self.note.as_ref();
        paths.into_iter().flatten().all(|path| path.is_absolute())
            && !(self.new_draft.is_some() && (reader || self.path.is_some() || self.link.is_some()))
            && !(self.single_file
                && (self.path.is_none() || self.vault.is_some() || self.link.is_some()))
            && !(self.path.is_some() && (note.is_some() || self.jump))
            && note.is_none_or(|note| self.vault.is_some() && !Path::new(note).is_absolute())
            && self
                .update_refused
                .as_deref()
                .is_none_or(super::is_valid_refusal_code)
    }
}

/// An upper bound of the length in the argument of a new process, in bytes and
/// in UTF-16 units: Windows puts a backslash before a quote or a backslash.
pub(super) fn cost(request: &Request) -> usize {
    let json = serde_json::to_vec(request).unwrap_or_default();
    let quoted = json.iter().filter(|b| matches!(b, b'"' | b'\\')).count();
    json.len() + quoted + 1
}

/// The value of `--reopen`. Requests that no launch can make are refused.
pub fn parse_reopen(value: &OsStr) -> anyhow::Result<Vec<Request>> {
    let mut requests: Vec<Request> = serde_json::from_slice(value.as_encoded_bytes())?;
    requests.retain(Request::is_launch);
    anyhow::ensure!(!requests.is_empty(), "--reopen has no valid request");
    // A plain start only raises the app, and the others do that as well.
    // A refused-update notice from the helper has no target of its own, so keep it.
    if requests.iter().any(Request::has_target) {
        requests.retain(|request| {
            request.has_target() || request.update_refused.is_some() || request.update_rolled_back
        });
    }
    Ok(requests)
}

// The older parser accepts this as a plain activation. The restore flags still
// name the windows, and any real --reopen argument follows this one.
const RESTART_LANDINGS: &str = "restart-landings";

pub fn append_restart_landings(args: &mut Vec<OsString>, landings: Vec<Option<Position>>) {
    if landings.iter().any(Option::is_some) {
        let packet = serde_json::json!([{
            "nonce": RESTART_LANDINGS, "query": serde_json::to_string(&landings).unwrap(),
            "use_html": false, "copy_source": false, "jump": false
        }]);
        let packet = packet.to_string();
        if packet.len() <= LIMIT {
            args.extend([OsString::from("--reopen"), packet.into()]);
        } else {
            diagnostic_error!("Too many link positions to carry across the update restart");
        }
    }
}

pub fn restart_landings(requests: &[Request]) -> Option<Vec<Option<Position>>> {
    let [request] = requests else { return None };
    if request.nonce != RESTART_LANDINGS || request.has_target() {
        return None;
    }
    serde_json::from_str(request.query.as_deref()?).ok()
}

impl Queue {
    pub fn new(lock: Ownership, requests: async_channel::Receiver<Request>) -> Rc<Self> {
        Self::restarting(lock, requests, cfg!(target_os = "macos"), start)
    }

    pub(super) fn restarting(
        lock: Ownership,
        requests: async_channel::Receiver<Request>,
        cancellable: bool,
        restart: impl Fn(Vec<OsString>) -> anyhow::Result<()> + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            lock: RefCell::new(Some(lock)),
            requests,
            late: RefCell::default(),
            in_flight: Rc::default(),
            next_flight_id: Cell::new(1),
            serve_gate: RefCell::default(),
            cancellable,
            restart: Box::new(restart),
        })
    }

    fn track_in_flight(&self, request: Request) -> InFlight {
        let id = self.next_flight_id.get();
        self.next_flight_id.set(id.wrapping_add(1));
        self.in_flight
            .borrow_mut()
            .push(InFlightEntry { id, request });
        InFlight {
            id,
            list: self.in_flight.clone(),
        }
    }

    fn in_flight_requests(&self) -> Vec<Request> {
        self.in_flight
            .borrow()
            .iter()
            .map(|entry| entry.request.clone())
            .collect()
    }

    /// The quit has begun: from now on the listener answers "OK" only to what
    /// the next start can still carry, and to nothing if there is none.
    fn begin(&self) {
        let lock = self.lock.borrow();
        let Some(lock) = lock.as_ref() else {
            return;
        };
        if closing_for_update() {
            lock.withdraw();
        }
        let mut room = lock.room();
        if room.is_some() {
            return;
        }
        if !starts_again() {
            *room = Some(0);
            return;
        }
        let (mut free, mut lost) = (LIMIT, 0);
        let mut late = self.late.borrow_mut();
        late.extend(std::iter::from_fn(|| self.requests.try_recv().ok()));
        late.retain(|request| {
            let left = free.checked_sub(cost(request));
            free = left.unwrap_or(free);
            lost += usize::from(left.is_none());
            left.is_some()
        });
        *room = Some(free);
        if lost > 0 {
            diagnostic_error!("Too much arrived before the quit: {lost} not reopened");
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn quit_with(&self, late: Vec<Request>) {
        BY_USER.set(true);
        self.late.replace(late);
    }

    /// Open requests on the UI thread until the app quits.
    pub fn serve(self: Rc<Self>, cx: &mut App, open: impl Fn(Request, &mut App) + 'static) {
        cx.set_global(Serving(self.clone()));
        // GPUI quits when the last window closes, except on macOS.
        let last_closed = Rc::new(Cell::new(false));
        if !cfg!(target_os = "macos") {
            let last_closed = last_closed.clone();
            cx.on_window_closed(move |cx, _| last_closed.set(cx.windows().is_empty()))
                .detach();
        }
        let (queue, closed) = (self.clone(), last_closed.clone());
        cx.on_app_quit(move |cx| {
            if closed.get() && cx.windows().is_empty() {
                BY_USER.set(true);
            }
            queue.begin();
            #[cfg(target_os = "macos")]
            let queue = queue.clone();
            async move {
                // AppKit ends the process without returning to `run`. GPUI polls
                // this after every quit observer has saved.
                #[cfg(target_os = "macos")]
                queue.restart();
            }
        })
        .detach();
        cx.on_window_closed(|cx, window| {
            drop_window_flight(window, cx);
        })
        .detach();
        cx.spawn(async move |cx| loop {
            let gate = self.serve_gate.borrow().clone();
            if let Some(gate) = gate {
                let limit = cx.background_executor().timer(SERVE_HOLD_TIMEOUT);
                futures::future::select(std::pin::pin!(gate.recv()), limit).await;
                self.serve_gate.borrow_mut().take();
            }
            let Ok(request) = self.requests.recv().await else {
                break;
            };
            cx.update(|cx| {
                // Work already queued on this thread still runs after a quit
                // was requested.
                let quitting = !self.cancellable
                    && (BY_USER.get() || last_closed.get() && cx.windows().is_empty());
                if quitting {
                    self.late.borrow_mut().push(request);
                } else {
                    let flight = self.track_in_flight(request.clone());
                    with_in_flight(Some(flight), cx, |cx| open(request, cx));
                }
            });
        })
        .detach();
    }

    /// Stop answering, release the lock and start Okilum again with what is left
    /// to open. Nothing may run in this process after it. A request is answered
    /// only after it was queued, and a closed queue takes none, so none is lost
    /// in between.
    pub fn restart(&self) {
        #[cfg(any(target_os = "macos", test))]
        super::native_restart::finish_sparkle();
        self.requests.close();
        let mut left = self.late.take();
        while let Ok(request) = self.requests.try_recv() {
            left.push(request);
        }
        let Some(lock) = self.lock.take() else {
            return;
        };
        let index_dir = lock.index_dir.clone();
        drop(lock);
        if left.is_empty() || !starts_again() {
            return;
        }
        // The options of this process; each request carries its own.
        let mut arguments: Vec<OsString> = Vec::new();
        if okilum_shell_kit::reader_history::recording_disabled() {
            arguments.push("--no-history".into());
        }
        if let Some(index_dir) = index_dir {
            arguments.extend(["--index-dir".into(), index_dir.into()]);
        }
        let started = serde_json::to_string(&left)
            .map_err(Into::into)
            .and_then(|json| {
                arguments.extend(["--reopen".into(), json.into()]);
                (self.restart)(arguments)
            });
        if let Err(error) = started {
            let lost = left.len();
            diagnostic_error!("Cannot reopen {lost} requests of the quit: {error:#}");
        }
    }
}

/// Quit because the user asked for it.
pub fn quit(cx: &mut App) {
    if let Some(serving) = cx.try_global::<Serving>() {
        BY_USER.set(true);
        if !serving.0.cancellable {
            serving.0.begin();
        }
    }
    cx.quit();
}

/// Requests already acknowledged by this process before an update helper is
/// armed (#4363). While this guard lives, the listener answers no new requests;
/// [`commit`] keeps the process closed for the update, while dropping it
/// without `commit` puts every drained request back in order and lets the
/// listener answer again.
pub struct UpdateRestartHandoff {
    queue: Option<Rc<Queue>>,
    /// Already handed to `open` and still opening/prompting; carried in
    /// `--reopen` but never requeued on a failed `arm`.
    in_flight: Vec<Request>,
    /// Not yet handed to `open`; requeued in order if `arm` fails.
    pub(super) queued: Vec<Request>,
    previous_room: Option<usize>,
    committed: bool,
}

/// Freeze new acknowledgements and collect every in-flight or queued request
/// from the running instance queue before arming an update helper (#4363).
pub fn begin_update_restart(cx: &mut App) -> UpdateRestartHandoff {
    stay_closed();
    let queue = cx.try_global::<Serving>().map(|serving| serving.0.clone());
    let mut in_flight = Vec::new();
    let mut queued = Vec::new();
    let mut previous_room = None;
    if let Some(queue) = &queue {
        // Synchronize with the listener thread: every request that already
        // passed `takes_nothing` finishes `try_send` and "OK\n" before this
        // lock is acquired, and no later request can pass `takes_nothing`.
        let lock = queue.lock.borrow();
        // A cancellable AppKit quit normally still accepts requests until
        // termination begins. A relaunch must freeze them before arm instead.
        let mut room = lock.as_ref().map(Ownership::room);
        if let Some(room) = room.as_mut() {
            previous_room = room.replace(0);
        }
        in_flight = queue.in_flight_requests();
        queued = queue.late.take();
        queued.extend(std::iter::from_fn(|| queue.requests.try_recv().ok()));
    }
    UpdateRestartHandoff {
        queue,
        in_flight,
        queued,
        previous_room,
        committed: false,
    }
}

impl UpdateRestartHandoff {
    pub(super) fn native_requests(&self) -> anyhow::Result<Vec<Request>> {
        let mut requests = Vec::new();
        for request in self.in_flight.iter().chain(&self.queued) {
            anyhow::ensure!(request.is_launch(), "Cannot restore an invalid launch");
            let mut request = request.clone();
            // Only the old listener used this credential.
            request.nonce.clear();
            requests.push(request);
        }
        Ok(requests)
    }

    /// Append `--no-history` (when recording is disabled) and `--reopen <json>`
    /// to `args` for the in-flight and drained requests, bounded by the same
    /// `LIMIT` as an ordinary quit. Anything that cannot be carried is logged
    /// rather than dropped silently.
    pub fn append_reopen_args(&self, args: &mut Vec<OsString>) {
        if okilum_shell_kit::reader_history::recording_disabled()
            && !args.iter().any(|arg| arg == "--no-history")
        {
            args.push(OsString::from("--no-history"));
        }
        if self.in_flight.is_empty() && self.queued.is_empty() {
            return;
        }
        let (mut free, mut invalid, mut overflow) = (LIMIT, 0usize, 0usize);
        let mut kept = Vec::new();
        for request in self.in_flight.iter().chain(&self.queued) {
            if !request.is_launch() {
                invalid += 1;
                continue;
            }
            if let Some(left) = free.checked_sub(cost(request)) {
                free = left;
                kept.push(request.clone());
            } else {
                overflow += 1;
            }
        }
        if invalid > 0 {
            diagnostic_error!("Cannot reopen {invalid} invalid requests across the update restart");
        }
        if overflow > 0 {
            diagnostic_error!(
                "Too much arrived before the update restart: {overflow} not reopened"
            );
        }
        if kept.is_empty() {
            return;
        }
        match serde_json::to_string(&kept) {
            Ok(json) => args.extend([OsString::from("--reopen"), OsString::from(json)]),
            Err(error) => {
                let lost = kept.len();
                diagnostic_error!(
                    "Cannot serialize {lost} requests for the update restart: {error:#}"
                );
            }
        }
    }

    /// The update helper is armed and carries the `--reopen` arguments: keep
    /// the instance closed for the update without requeuing on drop.
    pub fn commit(mut self) {
        self.committed = true;
        self.in_flight.clear();
        self.queued.clear();
    }
}

impl Drop for UpdateRestartHandoff {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Some(queue) = self.queue.take() {
            let lock = queue.lock.borrow();
            if let Some(lock) = lock.as_ref() {
                // Hold `room` while `STAY_CLOSED` is still set so the listener
                // cannot interleave new requests ahead of the drained ones.
                let mut room = lock.room();
                for request in self.queued.drain(..) {
                    let _ = lock.requeue.try_send(request);
                }
                *room = self.previous_room;
                update_failed();
                return;
            }
        }
        update_failed();
    }
}

/// Run an update restart's preparation and arming while carrying every request
/// acknowledged before arming (queued or still opening) into `--reopen` (#4363).
pub fn run_update_restart<T>(
    cx: &mut App,
    prepare: impl FnOnce(&mut App) -> anyhow::Result<Vec<OsString>>,
    arm: impl FnOnce(&[OsString]) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut args = prepare(cx)?;
    let handoff = begin_update_restart(cx);
    handoff.append_reopen_args(&mut args);
    let result = arm(&args)?;
    handoff.commit();
    Ok(result)
}

/// Replace this process: systemd ends every other process of a user service
/// with its main one, so a child would not survive (#3077).
#[cfg(target_os = "linux")]
pub(super) fn start(arguments: Vec<OsString>) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt as _;
    let launcher = crate::draft_shortcut_launcher::executable()?;
    // A package update replaced the file of the running app.
    let launcher = launcher.trim_end_matches(" (deleted)");
    let mut command = std::process::Command::new(launcher);
    command.args(arguments);
    if std::env::var_os("APPDIR").is_some() {
        for name in ["APPIMAGE", "APPDIR", "LD_LIBRARY_PATH"] {
            command.env_remove(name);
        }
    }
    for name in [
        "APPIMAGE_EXTRACT_AND_RUN",
        "OKILUM_APPIMAGE_UPDATE_RECEIPT",
        "OKILUM_APPIMAGE_ROLLED_BACK",
        "OKILUM_APPIMAGE_UPDATE_REFUSED",
    ] {
        command.env_remove(name);
    }
    // The AppImage runtime leaves its mount open in the app (#3076).
    // SAFETY: marks descriptors only; an old kernel refuses it harmlessly.
    unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        );
    }
    Err(command.exec().into())
}

#[cfg(target_os = "macos")]
pub(super) fn start(arguments: Vec<OsString>) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let executable = std::env::current_exe()?;
    let bundle = executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .context("Okilum does not run from an app bundle")?;
    let mut command = std::process::Command::new("/usr/bin/open");
    command.arg("-n").arg(bundle);
    // The new process does not inherit this environment.
    for (mut name, value) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("OKILUM_") {
            name.push("=");
            name.push(value);
            command.arg("--env").arg(name);
        }
    }
    command.arg("--args").args(arguments).spawn()?;
    Ok(())
}

#[cfg(windows)]
pub(super) fn start(arguments: Vec<OsString>) -> anyhow::Result<()> {
    std::process::Command::new(std::env::current_exe()?)
        .args(arguments)
        .spawn()?;
    Ok(())
}
