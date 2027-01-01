//! One desktop Reader process per application state directory. The lock is OS
//! owned (a crash releases it); the authenticated loopback endpoint only carries
//! open intents. Canonical path selection remains in `reader_open`.
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[path = "reader_instance/close_wait.rs"]
pub mod close_wait;
pub mod native_restart;
#[path = "reader_instance/quit.rs"]
mod quit;
#[cfg(any(windows, test, feature = "test-support"))]
mod windows_unpack;
pub use quit::{
    append_restart_landings, begin_update_restart, closing_for_update, drop_window_flight_handle,
    hold_for_window, hold_restore, hold_serve, parse_reopen, pass_window_flight, pending_flag,
    pending_window_target, quit, quit_cancelled, restart_landings, run_update_restart,
    session_ended, stay_closed, take_in_flight, take_window_flight, update_failed, with_in_flight,
    InFlight, PendingFlag, PendingGuard, Queue, ServeHold, UpdateRestartHandoff,
};
#[cfg(any(windows, test, feature = "test-support"))]
pub use windows_unpack::show_update_notice;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Endpoint {
    pub port: u16,
    pub pid: u32,
    pub nonce: String,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Request {
    pub nonce: String,
    pub vault: Option<PathBuf>,
    pub path: Option<PathBuf>,
    pub note: Option<String>,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub query: Option<String>,
    pub use_html: bool,
    pub copy_source: bool,
    pub jump: bool,
    /// An external `okilum:` link (#1049); older senders omit it.
    #[serde(default)]
    pub link: Option<String>,
    /// Open `path` as a standalone single-file window even inside an open vault (#3264).
    #[serde(default)]
    pub single_file: bool,
    #[serde(default)]
    pub new_draft: Option<uuid::Uuid>,
    #[serde(default)]
    pub draft_activation_token: Option<String>,
    /// Linux AppImage update refusal code from the helper's relaunch (#4289);
    /// omitted when absent so older receivers keep working without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_refused: Option<String>,
    /// Linux AppImage rollback signal from the helper's relaunch (#4314);
    /// omitted when false so older receivers keep working without it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub update_rolled_back: bool,
    /// Stage directory basename identifying the rolled-back update event (#4314).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_rolled_back_stage: Option<String>,
    /// True when the rollback came from `--restore-previous-update` of an
    /// already-confirmed build (#4568); omitted when false so older receivers
    /// ignore it and keep working as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub update_restored_manually: bool,
}

/// Maximum byte length of an `update_refused` code carried over the instance
/// channel (#4289). Known codes are short ASCII slugs (e.g. `disk-full`);
/// anything longer or malformed is normalized to `unexpected` on receipt.
pub const MAX_UPDATE_REFUSED_LEN: usize = 64;

pub(super) fn is_valid_refusal_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_UPDATE_REFUSED_LEN
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn sanitize_update_refused(value: Option<String>) -> Option<String> {
    let code = value?;
    if code.is_empty() {
        return None;
    }
    if is_valid_refusal_code(&code) {
        Some(code)
    } else {
        Some("unexpected".into())
    }
}

fn sanitize_rolled_back_stage(value: Option<String>) -> Option<String> {
    let stage = value?;
    (stage.starts_with(".okilum-update-")
        && stage.len() <= 128
        && stage
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')))
    .then_some(stage)
}

/// Forwarded launch intent extracted from the CLI options without depending on `Opts`.
#[derive(Clone, Default)]
pub struct LaunchIntent {
    pub vault: Option<PathBuf>,
    pub open_path: Option<PathBuf>,
    pub note: Option<String>,
    pub index_dir: Option<PathBuf>,
    pub query: Option<String>,
    pub use_html: bool,
    pub copy_source: bool,
    pub jump: bool,
    pub link: Option<String>,
    pub single_file: bool,
    pub new_draft: bool,
    pub update_refused: Option<String>,
    pub update_rolled_back: bool,
    pub update_rolled_back_stage: Option<String>,
    pub update_restored_manually: bool,
}

pub enum Instance {
    Primary(Ownership, async_channel::Receiver<Request>),
    Forwarded,
}

fn absolute(path: &Option<PathBuf>, cwd: &Path) -> Option<PathBuf> {
    path.as_ref().map(|path| {
        if path.is_absolute() {
            path.clone()
        } else {
            cwd.join(path)
        }
    })
}

/// Held across Velopack startup and transferred into the normal instance lock.
/// A probe followed by unlock would allow another launch to become primary
/// between the updater decision and IPC setup.
pub struct StartupReservation {
    directory: PathBuf,
    lock: Option<std::fs::File>,
    installer: bool,
    #[cfg(any(windows, test, feature = "test-support"))]
    unpack: Option<windows_unpack::Unpack>,
    #[cfg(any(windows, test, feature = "test-support"))]
    priority: Option<std::fs::File>,
}

impl StartupReservation {
    /// Both the pre-SDK reservation and the later IPC connection must use
    /// exactly the same state directory.
    pub fn profile(directory: Option<PathBuf>) -> anyhow::Result<PathBuf> {
        directory
            .map(Ok)
            .unwrap_or_else(okilum_shell_kit::reader_history::state_directory)
    }

    #[cfg(any(windows, test, feature = "test-support"))]
    pub fn reserve(directory: PathBuf) -> anyhow::Result<Self> {
        let lock = open_lock(&directory)?;
        let lock = match try_profile_lock(&lock, &directory, false) {
            Ok(()) => Some(lock),
            Err(std::fs::TryLockError::WouldBlock) => None,
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        };
        Ok(Self {
            directory,
            lock,
            installer: false,
            unpack: None,
            priority: None,
        })
    }

    #[cfg(any(windows, test, feature = "test-support"))]
    pub fn allows_auto_apply(&self) -> bool {
        self.lock.is_some()
    }
}

pub fn open_lock(directory: &Path) -> anyhow::Result<std::fs::File> {
    open_named_lock(directory, "reader-instance.lock")
}

fn open_named_lock(directory: &Path, name: &str) -> anyhow::Result<std::fs::File> {
    std::fs::create_dir_all(directory)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(directory.join(name))?)
}

// Check before every attempt, including contenders already retrying when
// Update.exe launches the successor. Never sleep while holding the profile.
fn try_profile_lock(
    lock: &std::fs::File,
    _directory: &Path,
    _installer: bool,
) -> Result<(), std::fs::TryLockError> {
    #[cfg(any(windows, test, feature = "test-support"))]
    if !_installer && windows_unpack::relaunch_waiting(_directory) {
        return Err(std::fs::TryLockError::WouldBlock);
    }
    lock.try_lock()
}

const DESCRIPTOR: &str = "reader-instance.json";
/// This writer's name in the shared unsaved-state notice.
const ENDPOINT: &str = "endpoint";
const ENDPOINT_RETRY: Duration = Duration::from_secs(2);

type Room = Arc<Mutex<Option<usize>>>;

/// Holds the instance lock. A retry of a refused endpoint has ended before the
/// lock is released, so it cannot overwrite a successor's.
pub struct Ownership {
    /// A saved native request will open a target without ordinary session startup.
    pub saved_target: bool,
    retry: Option<(mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
    /// `--index-dir` of this process.
    index_dir: Option<PathBuf>,
    /// Set once a quit has begun: what its restart can still carry.
    room: Room,
    /// Puts requests back into the UI queue if arming an update fails (#4363).
    requeue: async_channel::Sender<Request>,
    directory: PathBuf,
    _lock: std::fs::File,
}

impl Ownership {
    fn room(&self) -> MutexGuard<'_, Option<usize>> {
        self.room.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closing for an update: a start that waits for the lock must leave it to
    /// the new version. Removal works on a full disk too.
    fn withdraw(&self) {
        match std::fs::remove_file(self.directory.join(DESCRIPTOR)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                diagnostic_error!("Cannot withdraw the Reader endpoint: {error}");
            }
            _ => {}
        }
    }
}

impl Drop for Ownership {
    fn drop(&mut self) {
        if let Some((running, retry)) = self.retry.take() {
            drop(running);
            let _ = retry.join();
        }
        // The retry may have published after the quit withdrew the endpoint.
        if quit::closing_for_update() {
            self.withdraw();
        }
        // A request that was just taken is answered before the lock is free, or
        // its sender would open it as well. Nothing is taken after that.
        *self.room() = Some(0);
        // Closing the file is not enough while a child that was just forked
        // still has a copy of it.
        let _ = self._lock.unlock();
    }
}

/// Windows byte-range locks prohibit other processes from reading the locked
/// file. Publish the endpoint separately and atomically.
fn publish(directory: &Path, descriptor: &[u8]) -> anyhow::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(descriptor)?;
    file.persist(directory.join(DESCRIPTOR))?;
    Ok(())
}

/// A running owner has its own descriptor on disk, or none: an earlier owner's
/// names a port that any program can have now. Removal needs no free space, so
/// a full disk does not stop the start (#4232). Returns whether to try again.
fn publish_or_withdraw(directory: &Path, descriptor: &[u8]) -> anyhow::Result<bool> {
    let Err(error) = publish(directory, descriptor) else {
        return Ok(false);
    };
    match std::fs::remove_file(directory.join(DESCRIPTOR)) {
        Err(left) if left.kind() != std::io::ErrorKind::NotFound => {
            Err(error.context("Cannot replace the endpoint of an earlier Reader"))
        }
        _ => {
            okilum_shell_kit::storage_failure::report(ENDPOINT, &error);
            diagnostic_error!("Cannot publish the Reader endpoint: {error:#}");
            Ok(true)
        }
    }
}

pub fn connect_reserved(
    directory: PathBuf,
    intent: LaunchIntent,
    reservation: Option<StartupReservation>,
) -> anyhow::Result<Instance> {
    connect_reopening(directory, intent, reservation, Vec::new())
}

/// `reopen` are the requests a quitting Okilum started this process with
/// (#4255). They take the place of `intent`, whoever is the owner by now.
pub fn connect_reopening(
    directory: PathBuf,
    intent: LaunchIntent,
    mut reservation: Option<StartupReservation>,
    mut reopen: Vec<Request>,
) -> anyhow::Result<Instance> {
    let installer = reservation.as_ref().is_some_and(|r| r.installer);
    #[cfg(any(windows, test, feature = "test-support"))]
    let unpack = reservation.as_mut().and_then(|r| r.unpack.take());
    #[cfg(any(windows, test, feature = "test-support"))]
    let active = || {
        let unpack = unpack.as_ref()?;
        Some((unpack, unpack.active_age(&directory)?))
    };
    #[cfg(any(windows, test, feature = "test-support"))]
    let applying = || active().is_some();
    #[cfg(not(any(windows, test, feature = "test-support")))]
    let applying = || false;
    // Keep the tagged launch's priority lock until IPC is ready or startup fails.
    let reserved = match reservation.as_mut() {
        Some(reservation) => {
            anyhow::ensure!(
                reservation.directory == directory,
                "Reader startup profile changed"
            );
            reservation.lock.take()
        }
        None => None,
    };
    let (lock, already_held) = match reserved {
        Some(lock) => (lock, true),
        None => (open_lock(&directory)?, false),
    };
    let mut ownership = if already_held {
        Ok(())
    } else {
        try_profile_lock(&lock, &directory, installer)
    };
    let index_dir = absolute(
        &intent.index_dir,
        &std::env::current_dir().unwrap_or_default(),
    );
    // A competing start reserved nothing before the SDK ran. It may now
    // have acquired the profile that the old version released for apply.
    #[cfg(any(windows, test, feature = "test-support"))]
    if ownership.is_ok() && !already_held {
        if let Some((unpack, age)) = active() {
            if reopen.is_empty() {
                reopen.push(
                    intent
                        .request(&directory)
                        .map_err(|e| e.context(windows_unpack::Notice::RetryLink))?,
                );
            }
            unpack.append(&directory, reopen, age)?;
            return Ok(Instance::Forwarded);
        }
    }
    if matches!(ownership, Err(std::fs::TryLockError::WouldBlock)) {
        let ordinary = reopen.is_empty();
        let mut appended_refusal = false;
        if ordinary {
            reopen.push(intent.request(&directory)?);
        } else if okilum_shell_kit::reader_history::recording_disabled() {
            // That owner may record what this process must not (#3208).
            let lost = reopen.len();
            diagnostic_error!("Another Okilum started first: {lost} requests not reopened");
            return Ok(Instance::Forwarded);
        } else if let Some(code) = sanitize_update_refused(intent.update_refused.clone()) {
            // Helper refused the update before swap and relaunched with --reopen (#4363, #4289):
            // forward the refusal notice too, after the reopened requests.
            reopen.push(refusal_request(code, &directory));
            appended_refusal = true;
        } else if intent.update_rolled_back {
            // Helper rolled back and relaunched with --reopen (#4314):
            // forward the rollback signal too, after the reopened requests.
            let stage = sanitize_rolled_back_stage(intent.update_rolled_back_stage.clone());
            reopen.push(rolled_back_request(
                stage,
                intent.update_restored_manually,
                &directory,
            ));
            appended_refusal = true;
        }
        if hand_over(&directory, &lock, &mut reopen, installer, applying)? == HandedOver::All {
            return Ok(Instance::Forwarded);
        }
        #[cfg(any(windows, test, feature = "test-support"))]
        if let Some((unpack, age)) = active() {
            unpack.append(&directory, reopen, age)?;
            return Ok(Instance::Forwarded);
        }
        ownership = Ok(());
        if ordinary {
            // The app opens what it was started with itself, not from the queue.
            reopen.clear();
        } else if appended_refusal {
            // This process became primary, so its own launch notice shows the refusal.
            reopen.pop();
        }
    }
    match ownership {
        Ok(()) => {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
            let endpoint = Endpoint {
                port: listener.local_addr()?.port(),
                pid: std::process::id(),
                nonce: uuid::Uuid::new_v4().to_string(),
            };
            let descriptor = serde_json::to_vec(&endpoint)?;
            let unpublished = publish_or_withdraw(&directory, &descriptor)?;
            let (send, receive) = async_channel::unbounded();
            let requeue = send.clone();
            // Only the lock owner may consume a native restart. A sender
            // arriving during arm must leave the old owner's file alone.
            #[cfg(any(windows, target_os = "macos", test, feature = "test-support"))]
            let saved_target = native_restart::resume(&directory, &mut reopen);
            #[cfg(not(any(windows, target_os = "macos", test, feature = "test-support")))]
            let saved_target = false;
            // Their senders may ask again too, if the answer was lost.
            let mut delivered_drafts: std::collections::VecDeque<_> = reopen
                .iter()
                .filter_map(|request| request.new_draft)
                .collect();
            for mut request in reopen {
                request.session_directory = Some(directory.clone());
                request.update_refused = sanitize_update_refused(request.update_refused);
                request.update_rolled_back_stage =
                    sanitize_rolled_back_stage(request.update_rolled_back_stage);
                let _ = send.try_send(request);
            }
            let room = Room::default();
            let (admitted, profile) = (room.clone(), directory.clone());
            let own_directory = directory.clone();
            std::thread::Builder::new()
                .name("reader-open-intents".into())
                .spawn(move || {
                    for connection in listener.incoming() {
                        let Ok(mut stream) = connection else {
                            break;
                        };
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let mut line = String::new();
                        if std::io::BufReader::new((&mut stream).take(65536))
                            .read_line(&mut line)
                            .is_err()
                        {
                            continue;
                        }
                        let Ok(mut request) = serde_json::from_str::<Request>(&line) else {
                            continue;
                        };
                        if request.nonce != endpoint.nonce {
                            continue;
                        }
                        request.session_directory = Some(profile.clone());
                        request.update_refused = sanitize_update_refused(request.update_refused);
                        request.update_rolled_back_stage =
                            sanitize_rolled_back_stage(request.update_rolled_back_stage);
                        let draft = request.new_draft;
                        // If the first acknowledgement was lost, retrying this
                        // request must not allocate a second scratch draft.
                        // Held until the answer is out (`Ownership::drop`).
                        let mut room = admitted.lock().unwrap_or_else(PoisonError::into_inner);
                        if !draft.is_some_and(|id| delivered_drafts.contains(&id)) {
                            if hung_up(&stream) {
                                continue;
                            }
                            if quit::takes_nothing(room.is_some()) {
                                continue;
                            }
                            if let Some(free) = room.as_mut() {
                                let Some(left) = free.checked_sub(quit::cost(&request)) else {
                                    continue;
                                };
                                *free = left;
                            }
                            if send.try_send(request).is_err() {
                                break;
                            }
                            if let Some(id) = draft {
                                if delivered_drafts.len() >= 128 {
                                    delivered_drafts.pop_front();
                                }
                                delivered_drafts.push_back(id);
                            }
                        }
                        #[cfg(test)]
                        handover_tests::before_answer();
                        let _ = stream.write_all(b"OK\n");
                    }
                })?;
            let mut owner = Ownership {
                saved_target,
                retry: None,
                index_dir,
                room,
                requeue,
                directory: own_directory,
                _lock: lock,
            };
            if unpublished {
                let (running, ended) = mpsc::channel::<()>();
                let retry = std::thread::Builder::new()
                    .name("reader-endpoint-retry".into())
                    .spawn(move || {
                        while ended.recv_timeout(ENDPOINT_RETRY)
                            == Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            if quit::closing_for_update() {
                                continue; // the updater can still cancel (macOS)
                            }
                            match publish(&directory, &descriptor) {
                                Ok(()) => {
                                    okilum_shell_kit::storage_failure::saved(ENDPOINT);
                                    break;
                                }
                                // Still refused: it keeps the disk notice (#4382).
                                Err(error) => {
                                    okilum_shell_kit::storage_failure::report(ENDPOINT, &error)
                                }
                            };
                        }
                    })?;
                owner.retry = Some((running, retry));
            }
            Ok(Instance::Primary(owner, receive))
        }
        Err(error) => Err(std::io::Error::from(error).into()),
    }
}

fn refusal_request(code: String, directory: &Path) -> Request {
    Request {
        nonce: String::new(),
        vault: None,
        path: None,
        note: None,
        index_dir: None,
        session_directory: Some(directory.to_owned()),
        query: None,
        use_html: false,
        copy_source: false,
        jump: false,
        link: None,
        single_file: false,
        new_draft: None,
        draft_activation_token: None,
        update_refused: Some(code),
        update_rolled_back: false,
        update_rolled_back_stage: None,
        update_restored_manually: false,
    }
}

fn rolled_back_request(stage: Option<String>, manual: bool, directory: &Path) -> Request {
    Request {
        nonce: String::new(),
        vault: None,
        path: None,
        note: None,
        index_dir: None,
        session_directory: Some(directory.to_path_buf()),
        query: None,
        use_html: false,
        copy_source: false,
        jump: false,
        link: None,
        single_file: false,
        new_draft: None,
        draft_activation_token: None,
        update_refused: None,
        update_rolled_back: true,
        update_rolled_back_stage: stage,
        update_restored_manually: manual,
    }
}

impl LaunchIntent {
    fn request(self, directory: &Path) -> anyhow::Result<Request> {
        let cwd = std::env::current_dir()?;
        Ok(Request {
            nonce: String::new(),
            vault: absolute(&self.vault, &cwd),
            path: absolute(&self.open_path, &cwd),
            note: self.note,
            index_dir: absolute(&self.index_dir, &cwd),
            session_directory: Some(directory.to_owned()),
            query: self.query,
            use_html: self.use_html,
            copy_source: self.copy_source,
            jump: self.jump,
            link: self.link,
            single_file: self.single_file,
            new_draft: self.new_draft.then(uuid::Uuid::new_v4),
            draft_activation_token: self
                .new_draft
                .then(|| std::env::var("XDG_ACTIVATION_TOKEN").ok())
                .flatten(),
            update_refused: sanitize_update_refused(self.update_refused),
            update_rolled_back: self.update_rolled_back,
            update_rolled_back_stage: sanitize_rolled_back_stage(self.update_rolled_back_stage),
            update_restored_manually: self.update_restored_manually,
        })
    }
}

/// Why a start could neither hand its request over nor become the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotHandedOver {
    /// Something holds the connection and does not answer.
    Silent,
    /// Nobody took the request, and the lock was not to be had.
    Closing,
}

impl std::fmt::Display for NotHandedOver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Silent => "The running Reader does not answer",
            Self::Closing => "Cannot contact the already running Reader",
        })
    }
}

impl NotHandedOver {
    /// For the window that explains why nothing was opened.
    pub fn message(self) -> &'static str {
        match self {
            Self::Silent => {
                "Okilum is already running but does not answer, so this start opened nothing. \
                 Switch to its window, or wait until it responds, then try again."
            }
            Self::Closing => {
                "Okilum is just starting, closing or restarting, so this start opened nothing. \
                 Wait a moment, then try again."
            }
        }
    }
}

/// All that a start waits for an owner that holds the connection but does not
/// answer. A healthy one answers at once, on a thread that only another silent
/// connection can hold up, for 2 s. Longer than this, people take a start that
/// shows nothing for a failed one and click again.
const SILENCE: Duration = Duration::from_secs(10);
/// How often a start asks when it is turned away at once, about a second in all.
const TRIES: usize = 20;

#[derive(PartialEq)]
enum HandedOver {
    All,
    /// This process has the lock now, and the requests that are left are its own.
    OwnerGone,
}

/// Hand `requests` to the owner, or become the owner once it has gone (#4342).
/// Each request that was acknowledged is removed; the others were not taken.
fn hand_over(
    directory: &Path,
    lock: &std::fs::File,
    requests: &mut Vec<Request>,
    installer: bool,
    during_apply: impl Fn() -> bool,
) -> anyhow::Result<HandedOver> {
    // The update helper must see that its first start did not get the lock
    // (#4252), so that one never takes over.
    #[cfg(target_os = "linux")]
    let may_own = !okilum_appimage::is_update_start();
    #[cfg(not(target_os = "linux"))]
    let may_own = true;
    let (mut tries, mut deadline) = (TRIES, Instant::now() + SILENCE);
    let mut applying = false;
    while let Some(request) = requests.first_mut() {
        let error = match forward(directory, request, deadline) {
            Answer::Taken => {
                requests.remove(0);
                (tries, deadline) = (TRIES, Instant::now() + SILENCE);
                continue;
            }
            Answer::Silent(error) => return Err(error.context(NotHandedOver::Silent)),
            Answer::NotTaken(error) => error,
        };
        // An appender holds the profile only for the atomic file update
        // and publishes no endpoint. The installer may take over immediately.
        applying = applying || installer || during_apply();
        if !applying {
            std::thread::sleep(Duration::from_millis(50));
        }
        // An owner that closes for an update withdraws its endpoint before it
        // releases the lock: the new version must find that free.
        let closed_for_update = || !applying && !directory.join(DESCRIPTOR).exists();
        if may_own && !closed_for_update() {
            match try_profile_lock(lock, directory, installer) {
                Ok(()) if !closed_for_update() => return Ok(HandedOver::OwnerGone),
                Ok(()) => lock.unlock()?,
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        if applying {
            if Instant::now() >= deadline {
                return Err(error.context(NotHandedOver::Closing));
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        tries -= 1;
        if tries == 0 {
            return Err(error.context(NotHandedOver::Closing));
        }
    }
    Ok(HandedOver::All)
}

enum Answer {
    Taken,
    /// The owner says "OK" to every request it takes before it can end, so a
    /// connection that ends without one means that it did not take this.
    NotTaken(anyhow::Error),
    Silent(anyhow::Error),
}

/// Ask once, on one connection: were it given up and tried again, the owner
/// could still find the first request there and take both.
fn forward(directory: &Path, request: &mut Request, deadline: Instant) -> Answer {
    let connected = (|| -> anyhow::Result<TcpStream> {
        let endpoint: Endpoint =
            serde_json::from_slice(&std::fs::read(directory.join(DESCRIPTOR))?)?;
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(endpoint.pid);
        }
        request.nonce = endpoint.nonce;
        Ok(TcpStream::connect_timeout(
            &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, endpoint.port)),
            Duration::from_millis(250),
        )?)
    })();
    let mut stream = match connected {
        Ok(stream) => stream,
        Err(error) => return Answer::NotTaken(error),
    };
    let mut ack = [0; 3];
    let answered = (|| -> std::io::Result<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        let left = left.max(Duration::from_millis(1));
        stream.set_read_timeout(Some(left))?;
        stream.set_write_timeout(Some(left))?;
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        stream.write_all(&line)?;
        stream.read_exact(&mut ack)
    })();
    match answered {
        Ok(()) if &ack == b"OK\n" => Answer::Taken,
        Ok(()) => Answer::NotTaken(anyhow::anyhow!("Reader rejected the open request")),
        Err(error) => match error.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                Answer::Silent(error.into())
            }
            _ => Answer::NotTaken(error.into()),
        },
    }
}

/// The sender gave up while its request waited here, and has told its user so.
fn hung_up(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let gone = match stream.peek(&mut [0]) {
        Ok(read) => read == 0,
        Err(error) => !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ),
    };
    gone || stream.set_nonblocking(false).is_err()
}

#[cfg(test)]
#[path = "reader_instance/handover_tests.rs"]
mod handover_tests;

#[cfg(test)]
#[path = "reader_instance/quit_tests.rs"]
mod quit_tests;

#[cfg(test)]
#[path = "reader_instance/update_restart_tests.rs"]
mod update_restart_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    pub(super) fn intent() -> LaunchIntent {
        LaunchIntent {
            vault: Some("private vault".into()),
            open_path: None,
            note: None,
            index_dir: None,
            query: None,
            use_html: false,
            copy_source: false,
            jump: false,
            link: None,
            single_file: false,
            new_draft: false,
            update_refused: None,
            update_rolled_back: false,
            update_rolled_back_stage: None,
            update_restored_manually: false,
        }
    }

    #[test]
    fn manual_restore_flag_serializes_when_true_and_omits_when_false_for_older_receivers() {
        let manual = rolled_back_request(None, true, Path::new("/tmp/state"));
        let manual_json = serde_json::to_string(&manual).unwrap();
        assert!(manual_json.contains("\"update_restored_manually\":true"));
        let parsed: Request = serde_json::from_str(&manual_json).unwrap();
        assert!(parsed.update_rolled_back && parsed.update_restored_manually);

        let automatic = rolled_back_request(None, false, Path::new("/tmp/state"));
        let auto_json = serde_json::to_string(&automatic).unwrap();
        assert!(!auto_json.contains("update_restored_manually"));
        let parsed_auto: Request = serde_json::from_str(&auto_json).unwrap();
        assert!(parsed_auto.update_rolled_back && !parsed_auto.update_restored_manually);
    }

    /// Another program on the port an earlier owner published. Counts its
    /// connections and keeps every byte it is sent.
    struct Foreign {
        port: u16,
        heard: Arc<Mutex<(usize, Vec<u8>)>>,
    }

    impl Foreign {
        fn start(state: &Path) -> Self {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let heard = Arc::<Mutex<(usize, Vec<u8>)>>::default();
            let log = heard.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_millis(200)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let _ = stream.read_to_end(&mut bytes);
                    let mut log = log.lock().unwrap();
                    log.0 += 1;
                    log.1.extend(bytes);
                }
            });
            let foreign = Self { port, heard };
            let stale = serde_json::json!({ "port": port, "pid": 1, "nonce": "earlier" });
            std::fs::create_dir_all(state).unwrap();
            std::fs::write(state.join("reader-instance.json"), stale.to_string()).unwrap();
            foreign
        }

        /// Control: this listener does record what a launch would send.
        fn assert_heard_nothing_but_can_hear(&self) {
            assert_eq!(
                String::from_utf8_lossy(&self.heard.lock().unwrap().1),
                "",
                "a request went to a foreign program"
            );
            let address = (std::net::Ipv4Addr::LOCALHOST, self.port);
            TcpStream::connect(address)
                .unwrap()
                .write_all(b"heard")
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.heard.lock().unwrap().1 != b"heard" {
                assert!(Instant::now() < deadline, "the listener records nothing");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_withdraws_the_earlier_endpoint_and_publishes_later() {
        use crate::full_disk::{directory, in_child, FullDisk};
        if !in_child(
            "reader_instance::tests::a_full_disk_withdraws_the_earlier_endpoint_and_publishes_later",
        ) {
            return;
        }
        let fixture = directory();
        let state = fixture.path().join("state");
        let foreign = Foreign::start(&state);
        drop(open_lock(&state).unwrap());
        let disk = FullDisk::fill();
        let primary = connect_reserved(state.clone(), intent(), None);
        let Ok(Instance::Primary(_owner, requests)) = primary else {
            panic!("a full disk stopped the start");
        };
        let withdrawn = !state.join("reader-instance.json").exists();
        let started = Instant::now();
        assert!(connect_reserved(state.clone(), intent(), None).is_err());
        assert!(started.elapsed() < Duration::from_secs(2), "added wait");
        foreign.assert_heard_nothing_but_can_hear();
        assert!(withdrawn, "the earlier endpoint is still there");
        // Every refused retry is told, so the disk notice does not take the
        // endpoint for a file that nobody saves again (#4382).
        use okilum_shell_kit::storage_failure::{outage, tell_again};
        let told = outage().expect("control: the start told it");
        assert!(!tell_again(told, false) && outage().is_none(), "control");
        let deadline = Instant::now() + Duration::from_secs(20);
        while outage().is_none() {
            assert!(Instant::now() < deadline, "a refused retry is not told");
            std::thread::sleep(Duration::from_millis(20));
        }
        disk.free();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !state.join("reader-instance.json").exists() {
            assert!(Instant::now() < deadline, "endpoint not retried");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(
            connect_reserved(state, intent(), None).unwrap(),
            Instance::Forwarded
        ));
        requests.try_recv().unwrap();
    }

    /// Not a full disk: the earlier descriptor can be neither replaced nor removed.
    #[cfg(unix)]
    #[test]
    fn an_endpoint_that_cannot_be_withdrawn_refuses_the_start() {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let foreign = Foreign::start(&state);
        drop(open_lock(&state).unwrap());
        let mode = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&state, mode(0o555)).unwrap();
        let refused = connect_reserved(state.clone(), intent(), None);
        let lock = open_lock(&state).and_then(|lock| Ok(lock.try_lock()?));
        std::fs::set_permissions(&state, mode(0o755)).unwrap();
        let Err(error) = refused else {
            panic!("started under an earlier owner's endpoint");
        };
        assert!(format!("{error:#}").contains("denied"), "{error:#}");
        assert!(lock.is_ok(), "the lock was not released");
        assert!(state.join("reader-instance.json").exists(), "control");
        foreign.assert_heard_nothing_but_can_hear();
    }

    /// The app file can be updated under a running app, so the protocol is
    /// shared with every earlier version. This is their owner.
    #[test]
    fn a_launch_hands_over_to_a_running_owner_of_an_older_version() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let _older = {
            let lock = open_lock(&state).unwrap();
            lock.try_lock().unwrap();
            lock
        };
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let descriptor = serde_json::json!({
            "port": listener.local_addr().unwrap().port(), "pid": 1, "nonce": "older"
        });
        std::fs::write(state.join("reader-instance.json"), descriptor.to_string()).unwrap();
        // As that version answers: read the line, then acknowledge.
        let answered = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&mut stream)
                .read_line(&mut line)
                .unwrap();
            stream.write_all(b"OK\n").unwrap();
            line
        });
        let mut link = intent();
        link.link = Some("okilum://open?note=a".into());
        let started = Instant::now();
        assert!(matches!(
            connect_reserved(state, link, None).unwrap(),
            Instance::Forwarded
        ));
        assert!(started.elapsed() < Duration::from_secs(1), "added wait");
        let request: Request = serde_json::from_str(&answered.join().unwrap()).unwrap();
        assert_eq!(request.nonce, "older");
        assert_eq!(request.link.as_deref(), Some("okilum://open?note=a"));
    }

    /// A rollback, or an older copy: this is its launch.
    #[test]
    fn a_launch_of_an_older_version_hands_over_to_this_owner() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let Ok(Instance::Primary(_owner, requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("primary expected");
        };
        let descriptor = std::fs::read(state.join("reader-instance.json")).unwrap();
        let endpoint: Endpoint = serde_json::from_slice(&descriptor).unwrap();
        let address = (std::net::Ipv4Addr::LOCALHOST, endpoint.port);
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let request = serde_json::json!({
            "nonce": endpoint.nonce, "use_html": false, "copy_source": false,
            "jump": false, "link": "okilum://open?note=a"
        });
        writeln!(stream, "{request}").unwrap();
        let mut ack = [0; 3];
        stream.read_exact(&mut ack).unwrap();
        assert_eq!(&ack, b"OK\n");
        let received = requests.try_recv().unwrap();
        assert_eq!(received.link.as_deref(), Some("okilum://open?note=a"));
        assert_eq!(received.update_refused, None);
    }

    #[test]
    fn a_launch_with_update_refused_hands_over_to_an_older_receiver_and_keeps_its_target() {
        #[derive(serde::Deserialize)]
        struct OlderRequest {
            nonce: String,
            link: Option<String>,
        }
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let _older = {
            let lock = open_lock(&state).unwrap();
            lock.try_lock().unwrap();
            lock
        };
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let descriptor = serde_json::json!({
            "port": listener.local_addr().unwrap().port(), "pid": 1, "nonce": "older"
        });
        std::fs::write(state.join(DESCRIPTOR), descriptor.to_string()).unwrap();
        let answered = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&mut stream)
                .read_line(&mut line)
                .unwrap();
            stream.write_all(b"OK\n").unwrap();
            line
        });
        let mut refused = intent();
        refused.link = Some("okilum://open?note=a".into());
        refused.update_refused = Some("disk-full".into());
        assert!(matches!(
            connect_reserved(state, refused, None).unwrap(),
            Instance::Forwarded
        ));
        let line = answered.join().unwrap();
        let older: OlderRequest = serde_json::from_str(&line).unwrap();
        assert_eq!(older.nonce, "older");
        assert_eq!(older.link.as_deref(), Some("okilum://open?note=a"));
        let raw: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(raw["update_refused"].as_str(), Some("disk-full"));
    }

    #[test]
    fn update_refused_is_bounded_sanitized_and_requires_the_same_user_nonce() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let Ok(Instance::Primary(_owner, requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("primary expected");
        };
        let descriptor = std::fs::read(state.join(DESCRIPTOR)).unwrap();
        let endpoint: Endpoint = serde_json::from_slice(&descriptor).unwrap();
        let send = |nonce: &str, update_refused: Option<&str>| {
            let mut stream =
                TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, endpoint.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut payload = serde_json::json!({
                "nonce": nonce, "use_html": false, "copy_source": false, "jump": false
            });
            if let Some(code) = update_refused {
                payload["update_refused"] = serde_json::Value::String(code.into());
            }
            writeln!(stream, "{payload}").unwrap();
            let mut ack = Vec::new();
            let _ = stream.read_to_end(&mut ack);
            ack == b"OK\n"
        };
        // Different user / wrong nonce is rejected.
        assert!(!send("wrong-nonce", Some("disk-full")));
        assert!(requests.try_recv().is_err());
        // Empty string is treated as no refusal.
        assert!(send(&endpoint.nonce, Some("")));
        assert_eq!(requests.try_recv().unwrap().update_refused, None);
        // Oversized and malformed values are collapsed to bounded "unexpected".
        let huge = "a".repeat(4096);
        assert!(send(&endpoint.nonce, Some(&huge)));
        assert_eq!(
            requests.try_recv().unwrap().update_refused.as_deref(),
            Some("unexpected")
        );
        assert!(send(&endpoint.nonce, Some("<b>bad\nline</b>")));
        assert_eq!(
            requests.try_recv().unwrap().update_refused.as_deref(),
            Some("unexpected")
        );
        // Valid slug is preserved.
        assert!(send(&endpoint.nonce, Some("disk-full")));
        assert_eq!(
            requests.try_recv().unwrap().update_refused.as_deref(),
            Some("disk-full")
        );
        // Ordinary launch omits update_refused on the wire.
        let ordinary = intent().request(&state).unwrap();
        let json = serde_json::to_string(&ordinary).unwrap();
        assert!(!json.contains("update_refused"), "{json}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_retry_ends_with_its_owner_and_leaves_the_successors_endpoint() {
        use crate::full_disk::{directory, in_child, FullDisk};
        if !in_child(
            "reader_instance::tests::a_retry_ends_with_its_owner_and_leaves_the_successors_endpoint",
        ) {
            return;
        }
        let fixture = directory();
        let state = fixture.path().join("state");
        drop(open_lock(&state).unwrap());
        let disk = FullDisk::fill();
        let Ok(Instance::Primary(first, _first_requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("a full disk stopped the start");
        };
        disk.free();
        let quit = Instant::now();
        drop(first);
        assert!(quit.elapsed() < Duration::from_secs(1), "quit was delayed");
        let Ok(Instance::Primary(_second, requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("the lock was not released");
        };
        let descriptor = std::fs::read(state.join("reader-instance.json")).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(
            std::fs::read(state.join("reader-instance.json")).unwrap(),
            descriptor,
            "the earlier owner overwrote its successor"
        );
        assert!(matches!(
            connect_reserved(state, intent(), None).unwrap(),
            Instance::Forwarded
        ));
        requests.try_recv().unwrap();
    }
}
