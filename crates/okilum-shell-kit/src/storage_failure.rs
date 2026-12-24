//! Failed saves of Okilum's own state (#4232). A full or read-only disk must
//! not stop the app from opening, and it fails every writer at once: each one
//! reports here, and the app shows a single notice per process.
//! The files keep their last good contents; writers retry on their own terms.
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Full,
    Other,
}

impl Reason {
    fn of(error: &io::Error) -> Self {
        match error.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Self::Full,
            _ => Self::Other,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Full => {
                "The disk is full. You can read your notes, but Okilum can’t save its \
                 settings, session or drafts. Free up some space; saving then continues."
            }
            Self::Other => {
                "Okilum can’t write to its data folder. You can read your notes, but \
                 settings, session and drafts are not saved. Check the folder’s disk \
                 and permissions."
            }
        }
    }
}

type Listener = Box<dyn FnOnce(Reason) + Send>;

enum State {
    Quiet,
    /// Failed before the app could show anything (instance endpoint, markers).
    Early(Reason),
    Listening(Listener),
    Told,
}
static STATE: Mutex<State> = Mutex::new(State::Quiet);

/// The disk's own error inside `error`; `None` when the save was refused for
/// another reason (invalid data, a busy lock), which this notice must not hide.
pub fn reason(error: &anyhow::Error) -> Option<Reason> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .map(Reason::of)
}

/// Report a failed save. Returns whether the shared notice covers it, so the
/// caller shows none of its own.
pub fn report(error: &anyhow::Error) -> bool {
    let reason = reason(error);
    if let Some(reason) = reason {
        tell(reason);
    }
    reason.is_some()
}

fn tell(reason: Reason) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    match std::mem::replace(&mut *state, State::Told) {
        State::Quiet => *state = State::Early(reason),
        State::Early(first) => *state = State::Early(first),
        State::Listening(listener) => listener(reason),
        State::Told => {}
    }
}

/// Call `listener` once: now if a save has already failed, else at the first
/// failure. Later failures of this process stay in the diagnostics only.
pub fn listen(listener: impl FnOnce(Reason) + Send + 'static) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    match std::mem::replace(&mut *state, State::Told) {
        State::Early(reason) => listener(reason),
        State::Quiet | State::Listening(_) => *state = State::Listening(Box::new(listener)),
        State::Told => {}
    }
}

/// Write `bytes` beside `destination` and rename over it. On failure the
/// destination keeps its contents and the partial file is removed: a full disk
/// must not collect one more fragment per attempt.
pub fn replace_file(temporary: &Path, destination: &Path, bytes: &[u8]) -> io::Result<()> {
    std::fs::write(temporary, bytes)
        .and_then(|()| std::fs::rename(temporary, destination))
        .inspect_err(|error| {
            let _ = std::fs::remove_file(temporary);
            tell(Reason::of(error));
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;

    #[test]
    fn a_disk_error_is_found_under_context_and_other_refusals_are_not() {
        // ENOSPC, EDQUOT.
        #[cfg(unix)]
        for code in [28, if cfg!(target_os = "macos") { 69 } else { 122 }] {
            let error = Err::<(), _>(io::Error::from_raw_os_error(code))
                .context("Cannot save reading history")
                .unwrap_err();
            assert_eq!(reason(&error), Some(Reason::Full), "os error {code}");
        }
        let refused = anyhow::Error::from(io::Error::from(ErrorKind::PermissionDenied));
        assert_eq!(reason(&refused), Some(Reason::Other));
        assert_eq!(reason(&anyhow::anyhow!("Unsupported version")), None);
    }

    #[test]
    fn a_failed_replacement_keeps_the_destination_and_removes_its_own_file() {
        let directory = tempfile::tempdir().unwrap();
        let temporary = directory.path().join("state.tmp");
        // A non-empty directory cannot be replaced by a file on any platform.
        let destination = directory.path().join("state");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("kept"), b"kept").unwrap();
        assert!(replace_file(&temporary, &destination, b"new").is_err());
        assert!(!temporary.exists());
        assert_eq!(std::fs::read(destination.join("kept")).unwrap(), b"kept");

        let file = directory.path().join("file");
        std::fs::write(&file, b"old").unwrap();
        replace_file(&temporary, &file, b"new").unwrap();
        assert_eq!(std::fs::read(file).unwrap(), b"new");
        assert!(!temporary.exists());
    }
}
