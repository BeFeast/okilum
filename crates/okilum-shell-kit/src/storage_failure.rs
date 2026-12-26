//! Failed saves of Okilum's own state (#4232). A full or read-only disk must
//! not stop the app from opening, and it fails every writer at once: each one
//! reports here, and the app shows a single notice per outage.
//! The files keep their last good contents; writers retry on their own terms.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a refused writer keeps the notice open after its last attempt, once
/// another one saves again. Most writers try again only when something changes,
/// so nobody can know that one never will.
const RETRY_HOLD: Duration = Duration::from_secs(5 * 60);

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

/// One outage. A later one of the same kind is another outage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outage {
    pub reason: Reason,
    id: u64,
}

type Listener = Box<dyn Fn() + Send>;

/// One outage lasts from the first failure until a writer that failed in it
/// saves again and no other is still refused (#4382), except one that has not
/// tried for [`RETRY_HOLD`]. A small file that still fits while a larger one does
/// not never failed, so its saves do not end the outage and repeat the notice.
struct Notices {
    failed: BTreeSet<&'static str>,
    /// A writer that failed in this outage has saved since.
    recovered: bool,
    /// Writers whose own last write was refused, whatever the others did since,
    /// and when that was. One with a file per vault has an entry per file (#4390).
    refused: BTreeMap<(&'static str, Option<PathBuf>), Instant>,
    /// The outage that was told and is not over.
    current: Option<Outage>,
    last_id: u64,
    listener: Option<Listener>,
}

impl Notices {
    const fn new() -> Self {
        Self {
            failed: BTreeSet::new(),
            recovered: false,
            refused: BTreeMap::new(),
            current: None,
            last_id: 0,
            listener: None,
        }
    }

    fn fail(&mut self, writer: Option<&'static str>, reason: Reason) {
        self.fail_file(writer, None, reason);
    }

    fn fail_file(&mut self, writer: Option<&'static str>, file: Option<&Path>, reason: Reason) {
        self.failed.extend(writer);
        let file = file.map(Path::to_owned);
        (self.refused).extend(writer.map(|w| ((w, file), Instant::now())));
        if self.current.is_some() {
            return;
        }
        self.recovered = false;
        self.last_id += 1;
        self.current = Some(Outage {
            reason,
            id: self.last_id,
        });
        if let Some(listener) = &self.listener {
            listener();
        }
    }

    fn saved(&mut self, writer: &'static str) {
        self.saved_at(writer, Instant::now());
    }

    fn saved_at(&mut self, writer: &'static str, now: Instant) {
        self.saved_file(writer, None, now);
    }

    /// Ends the refusal of this file, and one reported without a file. Another
    /// file of the writer stays refused, but the writer has recovered: a closed
    /// vault, which never tries again, holds the notice for [`RETRY_HOLD`] only.
    fn saved_file(&mut self, writer: &'static str, file: Option<&Path>, now: Instant) {
        (self.refused).retain(|(w, f), _| *w != writer || f.is_some() && f.as_deref() != file);
        self.recovered |= self.failed.is_empty() || self.failed.contains(writer);
        let held = (self.refused.values())
            .any(|refused| now.saturating_duration_since(*refused) < RETRY_HOLD);
        if self.current.is_some() && self.recovered && !held {
            self.failed.clear();
            self.current = None;
            if let Some(listener) = &self.listener {
                listener();
            }
        }
    }

    /// The disk refused a write that has not succeeded since. The next one may
    /// be accepted into the cache only.
    fn unsettled(&self) -> bool {
        self.current.is_some() || !self.refused.is_empty()
    }

    fn tell_again(&mut self, outage: Outage, now: bool) -> bool {
        if self.current != Some(outage) {
            return false;
        }
        if !now {
            self.current = None;
        } else if let Some(listener) = &self.listener {
            listener();
        }
        now
    }

    fn listen(&mut self, listener: Listener) {
        // Failed before the app could show anything (endpoint, markers).
        if self.current.is_some() {
            listener();
        }
        self.listener = Some(listener);
    }
}

static NOTICES: Mutex<Notices> = Mutex::new(Notices::new());

fn lock(notices: &Mutex<Notices>) -> std::sync::MutexGuard<'_, Notices> {
    notices.lock().unwrap_or_else(|e| e.into_inner())
}

fn notices() -> std::sync::MutexGuard<'static, Notices> {
    lock(&NOTICES)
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

/// The outage that lasts now. Ask right before showing it: it may have ended
/// since the listener was called.
pub fn outage() -> Option<Outage> {
    notices().current
}

/// Call `listener` whenever an outage begins or ends, at once if one has already
/// begun. [`outage`] says which it was.
pub fn listen(listener: impl Fn() + Send + 'static) {
    notices().listen(Box::new(listener));
}

/// The window with the notice closed before the user dismissed it. Unless the
/// outage is over, tell it again: at once, or without another window to show
/// it (`now` is false) at the next refused write. Returns whether it was told.
pub fn tell_again(outage: Outage, now: bool) -> bool {
    notices().tell_again(outage, now)
}

/// Write `bytes` to the new file `temporary` and rename it over `destination`.
/// On failure the destination keeps its contents and the partial file is
/// removed: a full disk must not collect one more fragment per attempt. A file
/// that was already there is someone else's: it is neither written nor removed.
/// During and after a refusal the bytes must reach the disk before the rename;
/// otherwise there is no sync, because this runs on interactions.
pub fn replace_file(
    writer: &'static str,
    temporary: &Path,
    destination: &Path,
    bytes: &[u8],
) -> io::Result<()> {
    let sync = std::fs::File::sync_all;
    replace_file_with(&NOTICES, writer, temporary, destination, bytes, sync)
}

fn replace_file_with(
    notices: &Mutex<Notices>,
    writer: &'static str,
    temporary: &Path,
    destination: &Path,
    bytes: &[u8],
    sync: impl FnOnce(&std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let unsettled = lock(notices).unsettled();
    let result = std::fs::File::create_new(temporary).and_then(|mut file| {
        let written = file.write_all(bytes).and_then(|()| match unsettled {
            true => sync(&file),
            false => Ok(()),
        });
        drop(file);
        written
            .and_then(|()| std::fs::rename(temporary, destination))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(temporary);
            })
    });
    match &result {
        Ok(()) => lock(notices).saved_file(writer, Some(destination), Instant::now()),
        Err(error) => {
            if let Some(reason) = Reason::of(error) {
                lock(notices).fail_file(Some(writer), Some(destination), reason);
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
        let told = Arc::new(Mutex::new(0));
        let count = || *told.lock().unwrap();
        let mut notices = Notices::new();
        notices.fail(Some("endpoint"), Reason::Full);
        notices.fail(None, Reason::Full);
        let seen = told.clone();
        notices.listen(Box::new(move || *seen.lock().unwrap() += 1));
        assert_eq!(count(), 1, "an early failure");
        let first = notices.current.unwrap();
        assert_eq!(first.reason, Reason::Full);
        // The same outage: other writers fail, a file that never failed fits.
        notices.fail(Some("ui"), Reason::Full);
        notices.saved("history");
        notices.fail(Some("ui"), Reason::Full);
        assert_eq!((count(), notices.current), (1, Some(first)));
        // The endpoint is still refused.
        notices.saved("endpoint");
        assert_eq!((count(), notices.current), (1, Some(first)));
        // Writing recovered; the next outage is news, also of the same kind.
        notices.saved("ui");
        assert_eq!((count(), notices.current), (2, None), "the end is told too");
        *told.lock().unwrap() = 1;
        notices.fail(Some("history"), Reason::Full);
        let second = notices.current.unwrap();
        assert_eq!(count(), 2);
        assert_ne!(first, second);
        // The window with the notice closed: at once, or at the next failure.
        assert!(
            !notices.tell_again(first, true),
            "an earlier outage is over"
        );
        assert_eq!(count(), 2);
        assert!(notices.tell_again(second, true));
        assert_eq!(count(), 3);
        assert!(!notices.tell_again(second, false));
        assert_eq!(count(), 3);
        notices.fail(Some("history"), Reason::Refused);
        assert_eq!(count(), 4);
        // Over: a closing window brings nothing back.
        let third = notices.current.unwrap();
        notices.saved("history");
        assert_eq!(count(), 5);
        assert!(!notices.tell_again(third, true));
        assert_eq!(count(), 5);
        // Recovered before anything could be shown: nothing left to say.
        let mut early = Notices::new();
        early.fail(None, Reason::Full);
        early.saved("ui");
        early.listen(Box::new(|| panic!("the outage was over")));
    }

    /// #4382: a little space comes back, enough for the small file only.
    #[test]
    fn the_outage_lasts_while_another_refused_writer_may_try_again() {
        let ended = Arc::new(Mutex::new(0));
        let count = || *ended.lock().unwrap();
        let mut notices = Notices::new();
        for writer in ["settings", "session"] {
            notices.fail(Some(writer), Reason::Full);
        }
        let outage = notices.current;
        assert!(outage.is_some(), "control");
        let seen = ended.clone();
        notices.listener = Some(Box::new(move || *seen.lock().unwrap() += 1));
        notices.saved("settings");
        assert_eq!((count(), notices.current), (0, outage), "session waits");
        notices.fail(Some("session"), Reason::Full);
        notices.saved("settings");
        assert_eq!((count(), notices.current), (0, outage), "refused again");
        notices.saved("session");
        assert_eq!((count(), notices.current), (1, None), "all saved");

        // A writer that never tries again does not hold the notice forever.
        for writer in ["settings", "session"] {
            notices.fail(Some(writer), Reason::Full);
        }
        let later = Instant::now() + RETRY_HOLD;
        notices.saved_at("history", later);
        assert!(notices.current.is_some(), "nothing refused has recovered");
        notices.saved("settings");
        assert!(notices.current.is_some(), "session may still try");
        notices.saved_at("history", later);
        assert_eq!(notices.current, None, "session has given up");
        assert!(notices.unsettled(), "its next write is still checked");
    }

    /// #4390: two open vaults, each with its own sidebar file.
    #[test]
    fn a_saved_file_does_not_end_the_refusal_of_another_file_of_its_writer() {
        let directory = tempfile::tempdir().unwrap();
        let temporary = directory.path().join("state.tmp");
        let notices = Mutex::new(Notices::new());
        let save = |vault: &str, refused: bool| {
            let file = directory.path().join(vault);
            replace_file_with(
                &notices,
                "sidebar",
                &temporary,
                &file,
                b"new",
                |_| match refused {
                    true => Err(ErrorKind::StorageFull.into()),
                    false => Ok(()),
                },
            )
        };
        let current = || lock(&notices).current;
        // A failure without a file makes the next writes reach the disk.
        lock(&notices).fail(Some("sidebar"), Reason::Full);
        let outage = current();
        assert!(outage.is_some(), "control");
        assert!(save("a", true).is_err());
        save("b", false).unwrap();
        assert_eq!(current(), outage, "the file of vault a is not saved");
        save("a", false).unwrap();
        assert_eq!(current(), None, "both are saved");
        assert!(!lock(&notices).unsettled());

        // Vault a is closed while its file is refused.
        lock(&notices).fail(None, Reason::Full);
        assert!(save("a", true).is_err());
        save("b", false).unwrap();
        assert!(current().is_some(), "it may still try");
        lock(&notices).saved_at("history", Instant::now() + RETRY_HOLD);
        assert_eq!(current(), None, "it has given up");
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

    #[test]
    fn a_replacement_is_synced_only_while_a_refusal_is_unsettled() {
        let directory = tempfile::tempdir().unwrap();
        let temporary = directory.path().join("state.tmp");
        let file = directory.path().join("state");
        std::fs::write(&file, b"old").unwrap();
        let notices = Mutex::new(Notices::new());
        let syncs = std::cell::Cell::new(0);
        let replace = |writer, bytes: &[u8], synced: Option<ErrorKind>| {
            replace_file_with(&notices, writer, &temporary, &file, bytes, |_| {
                syncs.set(syncs.get() + 1);
                synced.map_or(Ok(()), |kind| Err(kind.into()))
            })
        };
        replace("a", b"ordinary", Some(ErrorKind::StorageFull)).unwrap();
        assert_eq!(syncs.get(), 0, "an ordinary write waits for no disk");

        // Accepted into the cache, refused by the disk.
        for writer in ["a", "b"] {
            lock(&notices).fail(Some(writer), Reason::Full);
        }
        assert!(replace("a", b"cached", Some(ErrorKind::StorageFull)).is_err());
        assert_eq!(syncs.get(), 1);
        assert_eq!(std::fs::read(&file).unwrap(), b"ordinary");
        assert!(!temporary.exists());

        // One writer recovers; the other's first write is still checked.
        replace("a", b"first", None).unwrap();
        assert!(replace("b", b"cached", Some(ErrorKind::StorageFull)).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        replace("b", b"second", None).unwrap();
        assert_eq!(syncs.get(), 4);
        replace("a", b"settled", None).unwrap();
        assert_eq!(syncs.get(), 4, "settled writes are not synced");
        assert_eq!(std::fs::read(&file).unwrap(), b"settled");
    }
}
