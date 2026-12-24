//! Failed saves of Okilum's own state (#4232). A full or read-only disk must
//! not stop the app from opening, and it fails every writer at once: each one
//! reports here, and the app shows a single notice per outage.
//! The files keep their last good contents; writers retry on their own terms.
use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Write as _};
use std::path::Path;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Full,
    Refused,
}

impl Reason {
    /// Only errors that say the disk takes no data. Anything else (a missing
    /// file, a busy resource, a lost connection) is not this notice's to explain.
    fn of(error: &io::Error) -> Option<Self> {
        match error.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Some(Self::Full),
            ErrorKind::ReadOnlyFilesystem
            | ErrorKind::PermissionDenied
            | ErrorKind::FileTooLarge => Some(Self::Refused),
            _ => None,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Full => {
                "The disk is full. You can read your notes, but Okilum can’t save its \
                 settings, session or drafts. Free up some space; saving then continues."
            }
            Self::Refused => {
                "Okilum can’t write to its data folder. You can read your notes, but \
                 settings, session and drafts are not saved. Check the folder’s disk \
                 and permissions."
            }
        }
    }
}

type Listener = Box<dyn Fn(Reason) + Send>;

/// One outage lasts from the first failure until a writer that failed in it
/// saves again. A small file that still fits while a larger one does not never
/// failed, so its saves do not end the outage and repeat the notice.
struct Notices {
    failed: BTreeSet<&'static str>,
    told: bool,
    /// Failed before the app could show anything (endpoint, markers).
    early: Option<Reason>,
    listener: Option<Listener>,
}

impl Notices {
    const fn new() -> Self {
        Self {
            failed: BTreeSet::new(),
            told: false,
            early: None,
            listener: None,
        }
    }

    fn fail(&mut self, writer: Option<&'static str>, reason: Reason) {
        self.failed.extend(writer);
        if std::mem::replace(&mut self.told, true) {
            return;
        }
        match &self.listener {
            Some(listener) => listener(reason),
            None => self.early = Some(reason),
        }
    }

    fn saved(&mut self, writer: &'static str) {
        if self.told && (self.failed.is_empty() || self.failed.contains(writer)) {
            self.failed.clear();
            self.told = false;
            self.early = None;
        }
    }

    fn listen(&mut self, listener: Listener) {
        if let Some(reason) = self.early.take() {
            listener(reason);
        }
        self.listener = Some(listener);
    }
}

static NOTICES: Mutex<Notices> = Mutex::new(Notices::new());

fn notices() -> std::sync::MutexGuard<'static, Notices> {
    NOTICES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The disk's own refusal inside `error`, if that is what failed.
pub fn reason(error: &anyhow::Error) -> Option<Reason> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .and_then(Reason::of)
}

fn tell(writer: Option<&'static str>, error: &anyhow::Error) -> bool {
    let reason = reason(error);
    if let Some(reason) = reason {
        notices().fail(writer, reason);
    }
    reason.is_some()
}

/// Report a failed save of `writer`, which tries again later. Returns whether
/// the shared notice covers it, so the caller shows none of its own.
pub fn report(writer: &'static str, error: &anyhow::Error) -> bool {
    tell(Some(writer), error)
}

/// [`report`] for a write this process does not repeat.
pub fn report_once(error: &anyhow::Error) -> bool {
    tell(None, error)
}

/// `writer` saved its file: if it had failed, a later failure is news again.
pub fn saved(writer: &'static str) {
    notices().saved(writer);
}

/// Call `listener` for each outage, at once if one has already begun.
pub fn listen(listener: impl Fn(Reason) + Send + 'static) {
    notices().listen(Box::new(listener));
}

/// Write `bytes` to the new file `temporary` and rename it over `destination`.
/// On failure the destination keeps its contents and the partial file is
/// removed: a full disk must not collect one more fragment per attempt. A file
/// that was already there is someone else's: it is neither written nor removed.
pub fn replace_file(
    writer: &'static str,
    temporary: &Path,
    destination: &Path,
    bytes: &[u8],
) -> io::Result<()> {
    let result = std::fs::File::create_new(temporary).and_then(|mut file| {
        let written = file.write_all(bytes);
        drop(file);
        written
            .and_then(|()| std::fs::rename(temporary, destination))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(temporary);
            })
    });
    match &result {
        Ok(()) => saved(writer),
        Err(error) => {
            if let Some(reason) = Reason::of(error) {
                notices().fail(Some(writer), reason);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use std::sync::Arc;

    #[test]
    fn only_a_disk_refusal_is_explained_as_one() {
        // ENOSPC, EDQUOT.
        #[cfg(unix)]
        for code in [28, if cfg!(target_os = "macos") { 69 } else { 122 }] {
            let error = Err::<(), _>(io::Error::from_raw_os_error(code))
                .context("Cannot save reading history")
                .unwrap_err();
            assert_eq!(reason(&error), Some(Reason::Full), "os error {code}");
        }
        let of = |kind: ErrorKind| reason(&anyhow::Error::from(io::Error::from(kind)));
        assert_eq!(of(ErrorKind::PermissionDenied), Some(Reason::Refused));
        for unrelated in [
            ErrorKind::NotFound,
            ErrorKind::ConnectionRefused,
            ErrorKind::AlreadyExists,
            ErrorKind::Other,
        ] {
            assert_eq!(of(unrelated), None, "{unrelated:?}");
        }
        assert_eq!(reason(&anyhow::anyhow!("Unsupported version")), None);
    }

    #[test]
    fn each_outage_is_told_once_and_a_later_one_again() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let mut notices = Notices::new();
        notices.fail(Some("endpoint"), Reason::Full);
        notices.fail(None, Reason::Full);
        let seen = told.clone();
        notices.listen(Box::new(move |reason| seen.lock().unwrap().push(reason)));
        assert_eq!(*told.lock().unwrap(), [Reason::Full], "an early failure");
        // The same outage: other writers fail, a file that never failed fits.
        notices.fail(Some("ui"), Reason::Full);
        notices.saved("history");
        notices.fail(Some("ui"), Reason::Full);
        assert_eq!(told.lock().unwrap().len(), 1);
        // Writing recovered; the next outage is news.
        notices.saved("ui");
        notices.fail(Some("history"), Reason::Refused);
        assert_eq!(*told.lock().unwrap(), [Reason::Full, Reason::Refused]);
        // Recovered before anything could be shown: nothing left to say.
        let mut early = Notices::new();
        early.fail(None, Reason::Full);
        early.saved("ui");
        early.listen(Box::new(|_| panic!("the outage was over")));
    }

    #[test]
    fn a_failed_replacement_keeps_the_destination_and_removes_only_its_own_file() {
        let directory = tempfile::tempdir().unwrap();
        let temporary = directory.path().join("state.tmp");
        // A non-empty directory cannot be replaced by a file on any platform.
        let destination = directory.path().join("state");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("kept"), b"kept").unwrap();
        assert!(replace_file("test", &temporary, &destination, b"new").is_err());
        assert!(!temporary.exists());
        assert_eq!(std::fs::read(destination.join("kept")).unwrap(), b"kept");

        let file = directory.path().join("file");
        std::fs::write(&file, b"old").unwrap();
        std::fs::write(&temporary, b"foreign").unwrap();
        assert!(replace_file("test", &temporary, &file, b"new").is_err());
        assert_eq!(std::fs::read(&temporary).unwrap(), b"foreign");
        assert_eq!(std::fs::read(&file).unwrap(), b"old");

        std::fs::remove_file(&temporary).unwrap();
        replace_file("test", &temporary, &file, b"new").unwrap();
        assert_eq!(std::fs::read(file).unwrap(), b"new");
        assert!(!temporary.exists());
    }
}
