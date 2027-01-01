//! Velopack can still kill a newly opened copy of current/okilum.exe after
//! the old owner has exited. Serialize a short snapshot update with the same
//! OS lock the successor must hold before consuming it. Never publish IPC here.
use super::*;
use crate::windows_update_restart as restart;
use anyhow::Context as _;

const RELAUNCH_LOCK: &str = "reader-relaunch.lock";
const QUIET_START: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(super) enum Notice {
    Updating,
    RetryLink,
    RetryCommand,
}

impl std::fmt::Display for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Updating => "Okilum is updating. Please wait for it to reopen.",
            Self::RetryLink => "Okilum is updating. Please open the link again after the update.",
            Self::RetryCommand => {
                "Okilum is updating. Please run the command again after the update."
            }
        })
    }
}

#[cfg(any(windows, test))]
pub(super) const NOTICE_LIMIT: Duration = Duration::from_secs(10);

// Keep the named object alive for the lifetime of the dialog. Never wait
// for another launch to close its window or take ownership of its mutex.
#[cfg(windows)]
pub(super) fn notice_guard(name: &str) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_ALREADY_EXISTS},
        System::Threading::CreateMutexW,
    };

    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: default security, no initial owner, and a live NUL-terminated
    // name. Both a new and an existing mutex return a handle we must close.
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if handle.is_null() {
            return None;
        }
        let existing = GetLastError() == ERROR_ALREADY_EXISTS;
        let guard = OwnedHandle::from_raw_handle(handle);
        (!existing).then_some(guard)
    }
}

#[cfg(any(windows, test))]
pub(super) fn show_once(
    guard: Option<impl Send + 'static>,
    limit: Duration,
    show: impl FnOnce() + Send + 'static,
) {
    let Some(guard) = guard else { return };
    let (closed, wait) = mpsc::channel();
    if std::thread::Builder::new()
        .name("update-notice".into())
        .spawn(move || {
            show();
            drop(guard);
            let _ = closed.send(());
        })
        .is_ok()
    {
        // Both startup callers exit immediately on return. Never join a
        // blocked MessageBox thread and keep current/ in use indefinitely.
        let _ = wait.recv_timeout(limit);
    }
}

/// Only errors from a confirmed update may stop an ordinary launch. The
/// reservation and its locks have been dropped before showing the notice.
pub fn show_update_notice(error: &anyhow::Error) -> bool {
    let Some(_notice) = error.downcast_ref::<Notice>() else {
        return false;
    };
    #[cfg(windows)]
    {
        let text = _notice.to_string();
        let guard = notice_guard(r"Local\Okilum.UpdateNotice");
        show_once(guard, NOTICE_LIMIT, move || restart::show_blocking(&text));
    }
    true
}

// The tagged launch holds this lock across SDK startup if it missed the
// profile. Only the OS lock matters, so an abandoned file never blocks a start.
fn announce_relaunch(state: &Path) -> anyhow::Result<std::fs::File> {
    let file = open_named_lock(state, RELAUNCH_LOCK)?;
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
    }
}

pub(super) fn relaunch_waiting(state: &Path) -> bool {
    std::fs::File::open(state.join(RELAUNCH_LOCK)).is_ok_and(|file| {
        matches!(
            file.try_lock_shared(),
            Err(std::fs::TryLockError::WouldBlock)
        )
    })
}

pub(super) struct Unpack {
    root: PathBuf,
    running: fn(&Path, bool) -> bool,
    no_history: bool,
}

impl Unpack {
    pub(super) fn active_age(&self, state: &Path) -> Option<Duration> {
        let age = restart::fresh_attempt(state, &self.root)?;
        (self.running)(&self.root, age <= restart::RELAUNCH_GRACE).then_some(age)
    }

    // Standalone options have no document to reopen. A plain IPC activation
    // would acknowledge a command that the receiver cannot execute.
    fn activation(age: Duration, command: bool) -> anyhow::Result<()> {
        if command {
            anyhow::bail!(Notice::RetryCommand);
        }
        if age >= QUIET_START {
            anyhow::bail!(Notice::Updating);
        }
        Ok(())
    }

    pub(super) fn append(
        &self,
        state: &Path,
        requests: Vec<Request>,
        age: Duration,
    ) -> anyhow::Result<()> {
        if !requests.iter().any(Request::has_target) {
            let command = requests
                .iter()
                .any(|r| r.query.is_some() || r.index_dir.is_some());
            return Self::activation(age, command);
        }
        native_restart::append(state, requests, self.no_history).context(Notice::RetryLink)
    }
}

impl StartupReservation {
    pub fn windows(
        directory: Option<PathBuf>,
        attempt: Option<&str>,
        intent: LaunchIntent,
        reopen: Vec<Request>,
        no_history: bool,
    ) -> anyhow::Result<Option<Self>> {
        let exe = std::env::current_exe()?;
        let root = exe
            .parent()
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("current"))
            })
            .and_then(Path::parent);
        Self::for_install(
            Self::profile(directory)?,
            attempt,
            intent,
            reopen,
            no_history,
            root,
            restart::update_helper_running,
        )
    }

    pub(super) fn for_install(
        directory: PathBuf,
        attempt: Option<&str>,
        intent: LaunchIntent,
        mut reopen: Vec<Request>,
        no_history: bool,
        root: Option<&Path>,
        running: fn(&Path, bool) -> bool,
    ) -> anyhow::Result<Option<Self>> {
        // Velopack hooks bypass the Reader parser. Its own tagged relaunch
        // must never wait for (or even enumerate) the helper that started it.
        let Some(root) = root.filter(|_| attempt.is_none()) else {
            let mut reservation = Self::reserve(directory)?;
            reservation.installer = attempt.is_some();
            if reservation.installer && reservation.lock.is_none() {
                match announce_relaunch(&reservation.directory) {
                    Ok(file) => reservation.priority = Some(file),
                    Err(error) => diagnostic_error!("Cannot announce Reader relaunch: {error:#}"),
                }
            }
            return Ok(Some(reservation));
        };
        let unpack = Unpack {
            root: root.into(),
            running,
            no_history,
        };
        // Do not even reserve the profile for a plain activation during apply.
        let active = unpack.active_age(&directory);
        if let Some(age) = active {
            if reopen.is_empty()
                && intent.link.is_none()
                && intent.vault.is_none()
                && intent.open_path.is_none()
                && !intent.new_draft
            {
                Unpack::activation(age, intent.query.is_some() || intent.index_dir.is_some())?;
                return Ok(None);
            }
        }

        let mut reservation = match Self::reserve(directory) {
            Err(error) if active.is_some() => return Err(error.context(Notice::RetryLink)),
            other => other?,
        };
        let state = &reservation.directory;
        // Restart may have published its record and released the profile
        // between the first check and our reservation.
        let Some(age) = active.or_else(|| unpack.active_age(state)) else {
            reservation.unpack = Some(unpack);
            return Ok(Some(reservation));
        };
        if reopen.is_empty() {
            reopen.push(intent.request(state).context(Notice::RetryLink)?);
        }
        if reservation.lock.is_none() {
            // Another appender or the new owner got there first. In the
            // latter case forward to its listener, never recreate the batch.
            let lock = open_lock(state).context(Notice::RetryLink)?;
            if hand_over(state, &lock, &mut reopen, false, || true).context(Notice::RetryLink)?
                == HandedOver::All
            {
                return Ok(None);
            }
            reservation.lock = Some(lock);
        }
        unpack.append(state, reopen, age)?;
        Ok(None)
    }
}
