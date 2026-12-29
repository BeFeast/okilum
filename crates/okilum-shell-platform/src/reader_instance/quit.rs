//! Launches and links that reach a quitting owner (#4255). They were answered
//! "OK", so the owner starts Okilum again with them as its very last act.
use super::{Ownership, Request};
use gpui::{App, Global};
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

/// The owner's lock and the requests it has not opened yet.
pub struct Queue {
    lock: RefCell<Option<Ownership>>,
    requests: async_channel::Receiver<Request>,
    /// Taken from the queue when the quit could not be stopped any more.
    late: RefCell<Vec<Request>>,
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
        requests.retain(|request| request.has_target() || request.update_refused.is_some());
    }
    Ok(requests)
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
            cancellable,
            restart: Box::new(restart),
        })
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
        cx.spawn(async move |cx| {
            while let Ok(request) = self.requests.recv().await {
                cx.update(|cx| {
                    // Work already queued on this thread still runs after a quit
                    // was requested.
                    let quitting = !self.cancellable
                        && (BY_USER.get() || last_closed.get() && cx.windows().is_empty());
                    if quitting {
                        self.late.borrow_mut().push(request);
                    } else {
                        open(request, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Stop answering, release the lock and start Okilum again with what is left
    /// to open. Nothing may run in this process after it. A request is answered
    /// only after it was queued, and a closed queue takes none, so none is lost
    /// in between.
    pub fn restart(&self) {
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
    taken: Vec<Request>,
    committed: bool,
}

/// Freeze new acknowledgements and drain every already-acknowledged request
/// from the running instance queue before arming an update helper (#4363).
pub fn begin_update_restart(cx: &mut App) -> UpdateRestartHandoff {
    stay_closed();
    let queue = cx.try_global::<Serving>().map(|serving| serving.0.clone());
    let mut taken = Vec::new();
    if let Some(queue) = &queue {
        // Synchronize with the listener thread: every request that already
        // passed `takes_nothing` finishes `try_send` and "OK\n" before this
        // lock is acquired, and no later request can pass `takes_nothing`.
        let lock = queue.lock.borrow();
        let _room = lock.as_ref().map(Ownership::room);
        taken = queue.late.take();
        taken.extend(std::iter::from_fn(|| queue.requests.try_recv().ok()));
    }
    UpdateRestartHandoff {
        queue,
        taken,
        committed: false,
    }
}

impl UpdateRestartHandoff {
    /// Append `--reopen <json>` to `args` for the drained requests, bounded by
    /// the same `LIMIT` as an ordinary quit. Anything that cannot be carried is
    /// logged rather than dropped silently.
    pub fn append_reopen_args(&self, args: &mut Vec<OsString>) {
        if self.taken.is_empty() {
            return;
        }
        let (mut free, mut invalid, mut overflow) = (LIMIT, 0usize, 0usize);
        let mut kept = Vec::new();
        for request in &self.taken {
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
        self.taken.clear();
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
                let _room = lock.room();
                for request in self.taken.drain(..) {
                    let _ = lock.requeue.try_send(request);
                }
                update_failed();
                return;
            }
        }
        update_failed();
    }
}

/// Run an update restart's preparation and arming while carrying every request
/// acknowledged before arming into `--reopen` (#4363).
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
