//! Launches and links that reach a quitting owner (#4255). They were answered
//! "OK", so the owner starts Okilum again with them as its very last act.
use super::{Ownership, Request};
use gpui::{App, Global};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The owner's lock and the requests it has not opened yet.
pub struct Queue {
    lock: Cell<Option<Ownership>>,
    requests: async_channel::Receiver<Request>,
    /// Taken from the queue when the quit could not be stopped any more.
    late: RefCell<Vec<Request>>,
    /// The user quit Okilum. Any other end (SIGTERM, logout, an update restart)
    /// starts nothing: the session is over, or the helper starts the new version.
    by_user: Cell<bool>,
    /// Whether to start nothing even then, asked when all else is done.
    stay_closed: fn() -> bool,
}

struct Serving(Rc<Queue>);
impl Global for Serving {}

impl Request {
    /// Not a plain second start, which only raises the running app.
    pub fn has_target(&self) -> bool {
        self.link.is_some()
            || self.new_draft.is_some()
            || self.vault.is_some()
            || self.path.is_some()
    }
}

impl Queue {
    pub fn new(
        lock: Ownership,
        requests: async_channel::Receiver<Request>,
        stay_closed: fn() -> bool,
    ) -> Rc<Self> {
        Rc::new(Self {
            lock: Cell::new(Some(lock)),
            requests,
            late: RefCell::default(),
            by_user: Cell::new(false),
            stay_closed,
        })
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
                queue.by_user.set(true);
            }
            #[cfg(target_os = "macos")]
            let queue = queue.clone();
            async move {
                // AppKit ends the process without returning to `run`. GPUI polls
                // this after every quit observer has saved.
                #[cfg(target_os = "macos")]
                reopen(queue.finish());
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Ok(request) = self.requests.recv().await {
                cx.update(|cx| {
                    // Work already queued on this thread still runs after a quit
                    // was requested. On macOS the updater can cancel that quit.
                    let quitting = !cfg!(target_os = "macos")
                        && (self.by_user.get() || last_closed.get() && cx.windows().is_empty());
                    if quitting {
                        self.late.borrow_mut().push(request);
                    } else {
                        self.by_user.set(false);
                        open(request, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Stop answering, release the lock and return what is left to open.
    /// A request is answered only after it was queued, and a closed queue takes
    /// none, so none is lost in between.
    pub fn finish(&self) -> Vec<Request> {
        self.requests.close();
        let mut left = self.late.take();
        while let Ok(request) = self.requests.try_recv() {
            left.push(request);
        }
        drop(self.lock.take());
        if !self.by_user.get() || (self.stay_closed)() {
            left.clear();
        }
        left
    }
}

/// Quit because the user asked for it.
pub fn quit(cx: &mut App) {
    if let Some(serving) = cx.try_global::<Serving>() {
        serving.0.by_user.set(true);
    }
    cx.quit();
}

/// Start Okilum again with `requests`. Nothing may run in this process after it.
pub fn reopen(requests: Vec<Request>) {
    if requests.is_empty() {
        return;
    }
    if let Err(error) = start(&requests) {
        diagnostic_error!("Cannot reopen what arrived during the quit: {error:#}");
    }
}

/// Replace this process: systemd ends every other process of a user service
/// with its main one, so a child would not survive (#3077).
#[cfg(target_os = "linux")]
fn start(requests: &[Request]) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt as _;
    let launcher = crate::draft_shortcut_launcher::executable()?;
    // A package update replaced the file of the running app.
    let launcher = launcher.trim_end_matches(" (deleted)");
    let mut command = std::process::Command::new(launcher);
    command
        .arg("--reopen")
        .arg(serde_json::to_string(requests)?);
    if std::env::var_os("APPDIR").is_some() {
        for name in ["APPIMAGE", "APPDIR", "LD_LIBRARY_PATH"] {
            command.env_remove(name);
        }
    }
    for name in [
        "APPIMAGE_EXTRACT_AND_RUN",
        "OKILUM_APPIMAGE_UPDATE_RECEIPT",
        "OKILUM_APPIMAGE_ROLLED_BACK",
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
fn start(requests: &[Request]) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let executable = std::env::current_exe()?;
    let bundle = executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .context("Okilum does not run from an app bundle")?;
    let mut command = std::process::Command::new("/usr/bin/open");
    command.arg("-n").arg(bundle);
    if let Ok(state) = std::env::var("OKILUM_STATE_DIR") {
        command.args(["--env", &format!("OKILUM_STATE_DIR={state}")]);
    }
    command
        .args(["--args", "--reopen"])
        .arg(serde_json::to_string(requests)?)
        .spawn()?;
    Ok(())
}

#[cfg(windows)]
fn start(requests: &[Request]) -> anyhow::Result<()> {
    std::process::Command::new(std::env::current_exe()?)
        .arg("--reopen")
        .arg(serde_json::to_string(requests)?)
        .spawn()?;
    Ok(())
}
