//! Velopack can still kill a newly opened copy of current/okilum.exe after
//! the old owner has exited. Serialize a short snapshot update with the same
//! OS lock the successor must hold before consuming it. Never publish IPC here.
use super::*;
use crate::windows_update_restart as restart;

#[derive(Clone)]
pub(super) struct Unpack {
    root: PathBuf,
    running: fn(&Path) -> bool,
}

impl Unpack {
    pub(super) fn active(&self, state: &Path) -> bool {
        restart::fresh_attempt(state, &self.root) && (self.running)(&self.root)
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
            |root| restart::update_helper_running(Some(root), "BeFeast.Okilum"),
        )
    }

    pub(super) fn for_install(
        directory: PathBuf,
        attempt: Option<&str>,
        intent: LaunchIntent,
        mut reopen: Vec<Request>,
        no_history: bool,
        root: Option<&Path>,
        running: fn(&Path) -> bool,
    ) -> anyhow::Result<Option<Self>> {
        // Velopack hooks bypass the Reader parser. Its own tagged relaunch
        // must never wait for (or even enumerate) the helper that started it.
        let Some(root) = root.filter(|_| attempt.is_none()) else {
            let mut reservation = Self::reserve(directory)?;
            reservation.installer = attempt.is_some();
            return Ok(Some(reservation));
        };
        let unpack = Unpack {
            root: root.into(),
            running,
        };
        // Do not even reserve the profile for a plain activation during apply.
        let active = unpack.active(&directory);
        if active
            && reopen.is_empty()
            && intent.link.is_none()
            && intent.vault.is_none()
            && intent.open_path.is_none()
            && !intent.new_draft
        {
            return Ok(None);
        }

        let mut reservation = Self::reserve(directory)?;
        let state = &reservation.directory;
        // Restart may have published its record and released the profile
        // between the first check and our reservation.
        if !active && !unpack.active(state) {
            reservation.unpack = Some(unpack);
            return Ok(Some(reservation));
        }
        if reopen.is_empty() {
            reopen.push(intent.request(state)?);
        }
        if reservation.lock.is_none() {
            // Another appender or the new owner got there first. In the
            // latter case forward to its listener, never recreate the batch.
            let lock = open_lock(state)?;
            if hand_over(state, &lock, &mut reopen, || true)? == HandedOver::All {
                return Ok(None);
            }
            reservation.lock = Some(lock);
        }
        native_restart::append(state, reopen, no_history)?;
        Ok(None)
    }
}
