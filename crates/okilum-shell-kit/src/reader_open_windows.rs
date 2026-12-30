//! Persisted session windows, without the live Reader registry.
use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = "open-windows.json";
const RESTART_FILE: &str = "update-restart-windows.json";
const SCHEMA: u32 = 1;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    version: u32,
    /// One vault root per window, in window order; a vault open in two
    /// windows is listed twice. The window that was in front comes last, so
    /// reopening them in this order leaves it in front again. Builds before
    /// #1335 wrote one entry per vault, which still reads as one window each.
    roots: Vec<PathBuf>,
    /// The note each window showed, matching `roots` by position; empty when
    /// unknown (#1375). A separate list, so builds before it still read the
    /// roots.
    notes: Vec<String>,
    single_file: Vec<bool>,
}

/// A window to reopen: its vault and the note it showed, if known.
pub type Window = (PathBuf, Option<String>);

/// A window as it is saved, with its single-file mode.
pub type Recorded = (Window, bool);

/// `window` as the list holds it: a window asked to open without a note has none.
pub fn as_saved(((root, note), single_file): &Recorded) -> Recorded {
    let note = note.clone().filter(|note| !note.is_empty());
    ((root.clone(), note), *single_file)
}

/// One window carried across an update restart, independent of the ordinary saved session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RestartWindow {
    Vault {
        root: PathBuf,
        note: Option<String>,
    },
    /// A target written by builds before #3124: the file alone, so its parent
    /// becomes the root. Still read from an older build's restart handoff.
    File {
        path: PathBuf,
    },
    /// A quick viewer or folder view with the folder it was opened with
    /// (#3124): a document in a subfolder does not narrow the root.
    Quick {
        root: PathBuf,
        note: Option<String>,
    },
}

impl RestartWindow {
    /// This window as the list of open windows holds it.
    pub fn recorded(self) -> Recorded {
        match self {
            Self::Vault { root, note } => ((root, note), false),
            Self::Quick { root, note } => ((root, note), true),
            Self::File { path } => {
                let note = path.file_name().map(|name| name.to_string_lossy().into());
                let root = path.parent().unwrap_or(&path).to_path_buf();
                ((root, note), true)
            }
        }
    }

    pub fn into_args(self) -> Vec<std::ffi::OsString> {
        match self {
            Self::Vault { root, note } => vec![
                "--restore-vault-window".into(),
                root.into_os_string(),
                note.unwrap_or_default().into(),
            ],
            Self::File { path } => vec!["--restore-file-window".into(), path.into_os_string()],
            Self::Quick { root, note } => vec![
                "--restore-quick-window".into(),
                root.into_os_string(),
                note.unwrap_or_default().into(),
            ],
        }
    }
}

impl From<Recorded> for RestartWindow {
    fn from(((root, note), single_file): Recorded) -> Self {
        match single_file {
            true => Self::Quick { root, note },
            false => Self::Vault { root, note },
        }
    }
}

/// Write the update-restart window handoff file atomically.
pub fn persist_restart_windows(directory: &Path, windows: &[RestartWindow]) -> anyhow::Result<()> {
    std::fs::create_dir_all(directory)?;
    let mut pending = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut pending, windows)?;
    pending.as_file().sync_all()?;
    pending.persist(directory.join(RESTART_FILE))?;
    Ok(())
}

/// Remove any pending update-restart window handoff file.
pub fn clear_restart_windows(directory: &Path) {
    let _ = std::fs::remove_file(directory.join(RESTART_FILE));
}

/// Read and remove a pending update-restart window handoff file.
pub fn take_restart_windows(directory: &Path) -> anyhow::Result<Vec<RestartWindow>> {
    let bytes = match std::fs::read(directory.join(RESTART_FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    let windows = serde_json::from_slice(&bytes)?;
    std::fs::remove_file(directory.join(RESTART_FILE))?;
    Ok(windows)
}

/// The saved windows that no window of this session stands for (#4240, #4346).
/// An entry leaves only when a window has opened on it or the user gave it up.
#[derive(Default)]
pub struct Unrestored(Vec<Recorded>);

impl std::ops::Deref for Unrestored {
    type Target = [Recorded];
    fn deref(&self) -> &[Recorded] {
        &self.0
    }
}

impl From<Vec<Recorded>> for Unrestored {
    fn from(windows: Vec<Recorded>) -> Self {
        Self(windows)
    }
}

impl Unrestored {
    /// Startup is about to open these. A macOS reopen restores the list a second
    /// time in one session, perhaps on other notes, so each replaces its entry.
    pub fn restoring(&mut self, windows: &[Recorded]) {
        let windows: Vec<_> = windows.iter().map(as_saved).collect();
        // Equal ones first: another note must not take the entry of a later one.
        let mut moved = Vec::new();
        for window in &windows {
            match self.0.iter().position(|kept| kept == window) {
                Some(index) => drop(self.0.remove(index)),
                None => moved.push(window),
            }
        }
        for ((root, _), mode) in moved {
            let same = (self.0.iter()).position(|((r, _), m)| r == root && m == mode);
            same.map(|index| self.0.remove(index));
        }
        self.0.extend(windows);
    }

    /// An update restart opens these, and only these. One without a note was
    /// still loading: it does not say which saved window of its folder it was,
    /// so it takes the place of none that has a note (#4384).
    pub fn restarting(&mut self, windows: &[Recorded]) {
        let unsure = |((root, note), mode): &Recorded| {
            let mut kept = self.0.iter();
            note.is_none() && kept.any(|((r, n), m)| r == root && m == mode && n.is_some())
        };
        let sure: Vec<_> = (windows.iter()).filter(|w| !unsure(w)).cloned().collect();
        self.restoring(&sure);
    }

    pub fn keep(&mut self, window: Recorded) {
        self.0.push(window);
    }

    /// Put `other` in the place of one entry equal to `window`, or take that
    /// entry out. Anything less certain keeps it: a window too many can be
    /// closed, a lost one is gone.
    pub fn replace(&mut self, window: &Recorded, other: Option<Recorded>) {
        if let Some(index) = self.0.iter().position(|kept| kept == window) {
            self.0.splice(index..=index, other);
        }
    }

    /// The user took this vault off the list. Folder and single-file views of
    /// the same folder are not that vault.
    pub fn forget(&mut self, vault: &Path) {
        (self.0).retain(|((root, _), single_file)| *single_file || root != vault);
    }
}

#[cfg(test)]
fn write(directory: &Path, windows: &[Window]) -> anyhow::Result<()> {
    write_modes(directory, windows, &[])
}

pub fn write_modes(directory: &Path, windows: &[Window], modes: &[bool]) -> anyhow::Result<()> {
    std::fs::create_dir_all(directory)?;
    let saved = Saved {
        version: SCHEMA,
        single_file: modes.to_vec(),
        roots: windows.iter().map(|(root, _)| root.clone()).collect(),
        notes: windows
            .iter()
            .map(|(_, note)| note.clone().unwrap_or_default())
            .collect(),
    };
    let temporary = directory.join(format!("{FILE}.{}.tmp", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(&saved)?;
    crate::storage_failure::replace_file("windows", &temporary, &directory.join(FILE), &bytes)?;
    Ok(())
}

/// The vault roots to reopen, in order; empty when none were recorded or the
/// file cannot be read, so startup falls back to the last vault.
#[cfg(any(test, feature = "test-support"))]
pub fn load(directory: &Path) -> Vec<PathBuf> {
    load_windows(directory)
        .into_iter()
        .map(|(root, _)| root)
        .collect()
}

/// The windows to reopen, each with the note it showed. A note that is not
/// a plain relative path is dropped, and the window opens as its vault would.
#[cfg(any(test, feature = "test-support"))]
pub fn load_windows(directory: &Path) -> Vec<Window> {
    load_session_windows(directory)
        .into_iter()
        .map(|(window, _)| window)
        .collect()
}

/// Why the recorded windows are not known. A missing file is neither: it is an
/// empty session (#4240).
#[derive(Debug)]
pub enum Unknown {
    /// The file is there but could not be read, perhaps only for now.
    Unreadable(std::io::Error),
    /// Damaged, or written by a build with another schema.
    Invalid,
}

impl std::fmt::Display for Unknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(error) => write!(f, "{FILE} cannot be read: {error}"),
            Self::Invalid => write!(f, "{FILE} is damaged or from another version"),
        }
    }
}

/// Read window restore targets and their modes from one snapshot.
pub fn load_session_windows(directory: &Path) -> Vec<(Window, bool)> {
    read_session_windows(directory).unwrap_or_default()
}

/// [`load_session_windows`] for the start of a session, which must tell an
/// empty list from an unknown one before it saves its own.
pub fn read_session_windows(directory: &Path) -> Result<Vec<(Window, bool)>, Unknown> {
    let scratch = crate::draft_storage::Storage::new(directory);
    Ok(read_recorded_windows(directory)?
        .into_iter()
        .filter(|((root, _), _)| !scratch.contains(root))
        .collect())
}

/// The raw snapshot, or nothing when it is unknown.
#[cfg(any(test, feature = "test-support"))]
pub fn load_recorded_windows(directory: &Path) -> Vec<(Window, bool)> {
    read_recorded_windows(directory).unwrap_or_default()
}

/// Scratch archiving also reads the raw snapshot to protect drafts that were
/// open at quit. Missing mode entries in older sessions mean vault mode.
pub fn read_recorded_windows(directory: &Path) -> Result<Vec<(Window, bool)>, Unknown> {
    let bytes = match std::fs::read(directory.join(FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Unknown::Unreadable(error)),
    };
    let saved = serde_json::from_slice::<Saved>(&bytes)
        .ok()
        .filter(|saved| saved.version == SCHEMA)
        .ok_or(Unknown::Invalid)?;
    let mut notes = saved.notes.into_iter();
    let mut modes = saved.single_file.into_iter();
    Ok(saved
        .roots
        .into_iter()
        .map(|root| {
            let note = notes.next().filter(|note| {
                !note.is_empty()
                    && Path::new(note)
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
            });
            ((root, note), modes.next().unwrap_or(false))
        })
        .collect())
}

/// The list that a session which started without it must keep, from a later
/// `read`. An error means that nothing may be saved yet. Invalid contents are
/// moved aside, so a newer build or a person can still use them.
pub fn keep_recorded_windows(
    directory: &Path,
    read: Result<Vec<(Window, bool)>, Unknown>,
) -> anyhow::Result<Vec<(Window, bool)>> {
    match read {
        Ok(windows) => Ok(windows),
        Err(Unknown::Invalid) => {
            let name = format!("open-windows.invalid-{}.json", uuid::Uuid::new_v4());
            std::fs::rename(directory.join(FILE), directory.join(&name))
                .context("Cannot set aside the invalid list of open windows")
                .inspect_err(|error| {
                    crate::storage_failure::report("windows", error);
                })?;
            diagnostic_error!("The list of open windows was invalid and was saved as {name}");
            Ok(Vec::new())
        }
        Err(unknown) => Err(anyhow::anyhow!("{unknown}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn unrestored_windows_are_counted_once_and_forgotten_by_vault() {
        let window =
            |note: Option<&str>, single| ((PathBuf::from("/a"), note.map(String::from)), single);
        let (one, two) = (window(Some("1.md"), false), window(Some("2.md"), false));
        let folder = window(None, true);
        let mut kept = Unrestored::default();
        let saved = [one.clone(), one.clone(), two.clone(), folder.clone()];
        kept.restoring(&saved);
        kept.restoring(&saved);
        assert_eq!(kept[..], saved, "a second restore adds nothing");
        kept.replace(&one, None);
        assert_eq!(kept[..], [one.clone(), two.clone(), folder.clone()]);
        kept.restoring(&[window(Some(""), false), two.clone(), folder.clone()]);
        assert_eq!(kept.len(), 3, "a window on another note is the same one");
        let away = ((PathBuf::from("/b"), None), false);
        let mut restart = Unrestored::from(vec![two.clone(), away.clone(), one.clone()]);
        restart.restoring(&[window(Some("3.md"), false), two.clone()]);
        let expected = [away, window(Some("3.md"), false), two.clone()];
        assert_eq!(restart[..], expected, "only the moved one is replaced");
        let mut restart = Unrestored::from(vec![one.clone(), two.clone()]);
        restart.restarting(&[window(None, false), folder.clone()]);
        let expected = [one.clone(), two.clone(), folder.clone()];
        assert_eq!(restart[..], expected, "no note says which one it was");
        restart.restarting(&[window(Some("3.md"), false), two.clone()]);
        let expected = [folder.clone(), window(Some("3.md"), false), two.clone()];
        assert_eq!(restart[..], expected, "control: a note replaces one entry");
        kept.replace(&two, Some(window(None, false)));
        assert!(!kept.contains(&two));
        kept.replace(&two, Some(two.clone()));
        assert!(!kept.contains(&two), "what is gone does not come back");
        kept.forget(Path::new("/a"));
        assert_eq!(kept[..], [folder], "the folder view is not the vault");
    }

    #[test]
    fn scratch_roots_are_dropped_without_shifting_real_window_modes_or_notes() {
        use crate::draft_storage::{ACTIVE, ARCHIVE};
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path();
        let state = base.join("state");
        let scratch = state.join(ACTIVE).join("missing-draft");
        let archived = state.join(ARCHIVE).join("old-draft");
        let real = base.join(ACTIVE).join("my-vault");
        let quick = base.join("quick-viewer");
        let windows = vec![
            (scratch.clone(), Some("Untitled.md".into())),
            (real, Some("First.md".into())),
            (archived, None),
            (quick, Some("Second.md".into())),
            (scratch, None),
        ];
        write_modes(&state, &windows, &[true, false, false, true]).unwrap();
        assert_eq!(load_recorded_windows(&state).len(), 5);
        assert_eq!(
            load_session_windows(&state),
            vec![(windows[1].clone(), false), (windows[3].clone(), true)]
        );
    }

    #[test]
    fn window_modes_round_trip_independently_for_the_same_vault() {
        let fixture = tempfile::tempdir().unwrap();
        let windows = vec![
            (PathBuf::from("/a"), Some("one.md".into())),
            (PathBuf::from("/a"), Some("one.md".into())),
        ];
        write_modes(fixture.path(), &windows, &[false, true]).unwrap();
        assert_eq!(load_windows(fixture.path()), windows);
        assert_eq!(
            load_session_windows(fixture.path()),
            vec![(windows[0].clone(), false), (windows[1].clone(), true)]
        );
        write(fixture.path(), &windows).unwrap();
        assert!(
            load_session_windows(fixture.path())
                .iter()
                .all(|(_, mode)| !mode),
            "legacy sessions default to vault mode"
        );
    }

    #[test]
    fn the_set_round_trips_and_a_damaged_file_reads_as_none() {
        let fixture = tempfile::tempdir().unwrap();
        let roots = vec![PathBuf::from("/a"), PathBuf::from("/b")];
        let windows: Vec<Window> = roots.iter().map(|root| (root.clone(), None)).collect();
        write(fixture.path(), &windows).unwrap();
        assert_eq!(load(fixture.path()), roots);
        std::fs::write(fixture.path().join(FILE), b"{ not json").unwrap();
        assert!(load(fixture.path()).is_empty());
        // Positive control: an empty set is written and read as empty too.
        write(fixture.path(), &[]).unwrap();
        assert!(load(fixture.path()).is_empty());
        assert!(fixture.path().join(FILE).exists());
    }

    fn keep(directory: &Path) -> anyhow::Result<Vec<(Window, bool)>> {
        keep_recorded_windows(directory, read_recorded_windows(directory))
    }

    #[test]
    fn a_missing_list_is_empty_and_an_unreadable_one_is_unknown() {
        let fixture = tempfile::tempdir().unwrap();
        let file = fixture.path().join(FILE);
        assert!(read_recorded_windows(fixture.path()).unwrap().is_empty());
        assert!(keep(fixture.path()).unwrap().is_empty());
        // A folder in its place cannot be read as a file by any user.
        std::fs::create_dir(&file).unwrap();
        assert!(matches!(
            read_session_windows(fixture.path()),
            Err(Unknown::Unreadable(_))
        ));
        assert!(keep(fixture.path()).is_err());
        assert!(file.is_dir(), "an unreadable list stays where it is");
    }

    #[test]
    fn invalid_contents_are_set_aside_before_a_new_list_is_saved() {
        for contents in [&b"{ not json"[..], br#"{"version":2,"roots":["/a"]}"#] {
            let fixture = tempfile::tempdir().unwrap();
            std::fs::write(fixture.path().join(FILE), contents).unwrap();
            assert!(matches!(
                read_recorded_windows(fixture.path()),
                Err(Unknown::Invalid)
            ));
            assert!(keep(fixture.path()).unwrap().is_empty());
            write(fixture.path(), &[(PathBuf::from("/b"), None)]).unwrap();
            assert_eq!(load(fixture.path()), [PathBuf::from("/b")]);
            let kept: Vec<_> = std::fs::read_dir(fixture.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| *path != fixture.path().join(FILE))
                .collect();
            assert_eq!(kept.len(), 1, "{kept:?}");
            assert_eq!(std::fs::read(&kept[0]).unwrap(), contents);
        }
    }

    #[test]
    fn each_window_keeps_its_note_and_older_files_still_read() {
        // #1375: two windows of one vault, each on its own note.
        let fixture = tempfile::tempdir().unwrap();
        let windows = vec![
            (PathBuf::from("/vault"), Some("Alpha.md".to_string())),
            (PathBuf::from("/vault"), Some("Folder/Beta.md".to_string())),
            (PathBuf::from("/other"), None),
        ];
        write(fixture.path(), &windows).unwrap();
        assert_eq!(load_windows(fixture.path()), windows);
        // A file from before #1375 has no notes: each window opens as its
        // vault would.
        std::fs::write(
            fixture.path().join(FILE),
            br#"{"version":1,"roots":["/vault","/vault"]}"#,
        )
        .unwrap();
        assert_eq!(
            load_windows(fixture.path()),
            vec![
                (PathBuf::from("/vault"), None),
                (PathBuf::from("/vault"), None)
            ]
        );
        // A note that leaves its vault is not trusted.
        std::fs::write(
            fixture.path().join(FILE),
            br#"{"version":1,"roots":["/vault","/vault"],"notes":["../x.md","/etc/x.md"]}"#,
        )
        .unwrap();
        assert_eq!(
            load_windows(fixture.path()),
            vec![
                (PathBuf::from("/vault"), None),
                (PathBuf::from("/vault"), None)
            ]
        );
    }
}
