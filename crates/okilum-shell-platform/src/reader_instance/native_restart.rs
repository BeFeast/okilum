//! Native installers own the next launch. Take the same snapshot as AppImage,
//! but never truncate a batch to fit the Windows command line.
use super::{begin_update_restart, Request, UpdateRestartHandoff};
use gpui::App;
use okilum_shell_kit::{reader_history, reader_open_windows::clear_restart_windows};
use std::{
    cell::RefCell,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

// Older versions ignore this sibling of update-restart-windows.json.
const FILE: &str = "update-restart-requests.json";

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Saved {
    no_history: bool,
    requests: Vec<Request>,
}

fn save(directory: &Path, requests: Vec<Request>, replace: bool) -> anyhow::Result<bool> {
    let no_history = reader_history::recording_disabled();
    if requests.is_empty() && !no_history {
        return Ok(false);
    }
    write_snapshot(
        directory,
        &Saved {
            no_history,
            requests,
        },
        replace,
    )?;
    Ok(true)
}

fn write_snapshot(directory: &Path, saved: &Saved, replace: bool) -> anyhow::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut file, saved)?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(directory.join(FILE))?;
    } else {
        file.persist_noclobber(directory.join(FILE))?;
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos", test, feature = "test-support"))]
fn claimed_path(directory: &Path) -> PathBuf {
    directory.join(format!("{FILE}.claimed-{}", uuid::Uuid::new_v4()))
}

/// Called under the instance lock. Only quarantine a batch we could read
/// and prove malformed. A busy or otherwise unreadable file may be valid.
#[cfg(any(windows, test, feature = "test-support"))]
pub(super) fn append(
    directory: &Path,
    requests: Vec<Request>,
    no_history: bool,
) -> anyhow::Result<()> {
    let path = directory.join(FILE);
    let mut saved: Saved = match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(saved) => saved,
            Err(error) => {
                fs::rename(&path, claimed_path(directory))?;
                diagnostic_error!("Set aside malformed update requests: {error}");
                Saved::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
        Err(e) => return Err(e.into()),
    };
    saved.no_history |= no_history || reader_history::recording_disabled();
    for mut request in requests {
        request.nonce.clear();
        saved.requests.push(request);
    }
    write_snapshot(directory, &saved, true)
}

fn clear(directory: &Path) {
    if let Err(error) = fs::remove_file(directory.join(FILE)) {
        if error.kind() != std::io::ErrorKind::NotFound {
            diagnostic_error!("Cannot clear update requests: {error}");
        }
    }
}

#[cfg(any(windows, target_os = "macos", test, feature = "test-support"))]
pub(super) fn take(directory: &Path) -> anyhow::Result<Vec<Request>> {
    let path = directory.join(FILE);
    // Claim before reading. An unreadable entry stays available for diagnosis
    // under a unique name without blocking persist_noclobber on every retry.
    let claimed = claimed_path(directory);
    match fs::rename(&path, &claimed) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    }
    anyhow::ensure!(
        fs::symlink_metadata(&claimed)?.is_file(),
        "Invalid update request file"
    );
    let bytes = fs::read(&claimed)?;
    if let Err(error) = fs::remove_file(&claimed) {
        diagnostic_error!("Cannot remove claimed update requests: {error}");
    }
    let saved: Saved = serde_json::from_slice(&bytes)?;
    if saved.no_history {
        reader_history::disable_recording();
    }
    Ok(saved.requests)
}

#[cfg(any(windows, target_os = "macos", test, feature = "test-support"))]
pub(super) fn resume(directory: &Path, reopen: &mut Vec<Request>) -> bool {
    match take(directory) {
        Ok(mut requests) => {
            let target = requests.iter().any(Request::has_target);
            requests.append(reopen);
            *reopen = requests;
            target
        }
        Err(error) => {
            diagnostic_error!("Cannot restore update requests: {error:#}");
            false
        }
    }
}

pub fn velopack(
    cx: &mut App,
    directory: &Path,
    mut args: Vec<OsString>,
    arm: impl FnOnce(Vec<OsString>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let handoff = begin_update_restart(cx);
    let requests = handoff.native_requests()?;
    if reader_history::recording_disabled() {
        args.push("--no-history".into());
    }
    // Even a single link must survive an Update.exe that started but
    // never relaunched us (#3320). Only the next lock owner consumes it.
    // Passing the same batch in --reopen would deliver it twice.
    let saved = !requests.is_empty() && save(directory, requests, false)?;
    arm(args).inspect_err(|_| {
        if saved {
            clear(directory);
        }
    })?;
    handoff.commit();
    Ok(())
}

// macOS delivers URL events to the app itself. The IPC listener never sees
// these, and a quit can run before the foreground task gets another turn.
type UrlReceiver = async_channel::Receiver<Vec<String>>;
#[derive(Clone)]
struct Events {
    receiver: UrlReceiver,
    dispatch: fn(Vec<String>, &mut App),
}
impl gpui::Global for Events {}

fn link_request(link: String) -> Request {
    Request {
        link: Some(link),
        ..Default::default()
    }
}

fn is_link(url: &str) -> bool {
    crate::open_request::has_scheme(url, "okilum:")
}

pub fn receive_events(receiver: UrlReceiver, cx: &mut App, dispatch: fn(Vec<String>, &mut App)) {
    cx.set_global(Events {
        receiver: receiver.clone(),
        dispatch,
    });
    cx.spawn(async move |cx| {
        while let Ok(urls) = receiver.recv().await {
            cx.update(|cx| {
                if !cfg!(any(target_os = "macos", test, feature = "test-support")) {
                    return dispatch(urls, cx);
                }
                for url in urls {
                    if !is_link(&url) {
                        dispatch(vec![url], cx);
                        continue;
                    }
                    let deferred = SPARKLE.with_borrow_mut(|pending| {
                        if let Some(pending) = pending {
                            pending.handoff.queued.push(link_request(url.clone()));
                            return true;
                        }
                        false
                    });
                    if !deferred {
                        // Keep an asynchronous open or consent prompt in the
                        // same in-flight list as a link delivered through IPC.
                        let flight = super::quit::native_flight(link_request(url.clone()), cx);
                        super::with_in_flight(flight, cx, |cx| dispatch(vec![url], cx));
                    }
                }
            });
        }
    })
    .detach();
}

struct Sparkle {
    directory: PathBuf,
    handoff: UpdateRestartHandoff,
    events: Option<Events>,
    saved_count: usize,
    written: bool,
}

impl Sparkle {
    fn drain(&mut self, mut cx: Option<&mut App>) {
        let Some(events) = &self.events else { return };
        while let Ok(urls) = events.receiver.try_recv() {
            for url in urls {
                if is_link(&url) {
                    self.handoff.queued.push(link_request(url));
                } else if let Some(cx) = cx.as_deref_mut() {
                    let dispatch = events.dispatch;
                    cx.defer(move |cx| dispatch(vec![url], cx));
                }
            }
        }
    }
}

thread_local! {
    // AppKit may refuse synchronously inside the continuation or later,
    // after Sparkle returned success. Both callbacks run on the main thread.
    static SPARKLE: RefCell<Option<Sparkle>> = const { RefCell::new(None) };
}

pub fn sparkle(
    cx: &mut App,
    directory: &Path,
    arm: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut pending = Sparkle {
        directory: directory.to_owned(),
        handoff: begin_update_restart(cx),
        events: cx.try_global::<Events>().cloned(),
        saved_count: 0,
        written: false,
    };
    pending.drain(Some(cx));
    pending.saved_count = pending.handoff.queued.len();
    pending.written = save(directory, pending.handoff.native_requests()?, false)?;
    SPARKLE.set(Some(pending));
    arm().inspect_err(|_| cancel_sparkle())
}

/// An empty retry notification (10) can precede successful termination.
/// Only an error, cancellation or refused quit returns the batch to GPUI.
pub fn sparkle_report(kind: i32, reason: &str, terminating: bool) {
    let failed_retry = kind == 10 && !reason.is_empty();
    if !terminating && (matches!(kind, 2 | 7 | 16) || failed_retry) {
        cancel_sparkle();
    }
}

pub fn cancel_sparkle() {
    if let Some(pending) = SPARKLE.take() {
        if pending.written {
            clear(&pending.directory);
        }
        clear_restart_windows(&pending.directory);
        // Dropping the handoff puts queued URLs back behind any active prompts.
    }
}

pub fn finish_sparkle() {
    if let Some(mut pending) = SPARKLE.take() {
        pending.drain(None);
        if pending.handoff.queued.len() != pending.saved_count {
            let result = pending
                .handoff
                .native_requests()
                .and_then(|requests| save(&pending.directory, requests, pending.written));
            if let Err(error) = result {
                diagnostic_error!("Cannot add late update links: {error:#}");
            }
        }
        pending.handoff.commit();
    }
}
