//! Persisted session windows, without the live Reader registry.
use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = "open-windows.json";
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
#[cfg(test)]
pub(crate) fn load(directory: &Path) -> Vec<PathBuf> {
    load_windows(directory)
        .into_iter()
        .map(|(root, _)| root)
        .collect()
}

/// The windows to reopen, each with the note it showed. A note that is not
/// a plain relative path is dropped, and the window opens as its vault would.
#[cfg(test)]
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

/// The list a session that started without it must keep, read again before its
/// first save. An error means that nothing may be saved yet. Invalid contents
/// are moved aside, so a newer build or a person can still use them.
pub fn recover_recorded_windows(directory: &Path) -> anyhow::Result<Vec<(Window, bool)>> {
    match read_recorded_windows(directory) {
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

/// `open` with the windows of `saved` that this session never restored in front
/// of it. An open window stands for one saved window of its vault and mode: the
/// one with its note, else the last one.
pub fn with_unrestored(
    saved: &[(Window, bool)],
    open: &(Vec<Window>, Vec<bool>),
) -> (Vec<Window>, Vec<bool>) {
    let mut rest = saved.to_vec();
    let mut moved_on = Vec::new();
    for (window, mode) in open.0.iter().zip(&open.1) {
        match rest.iter().position(|(w, m)| w == window && m == mode) {
            Some(same) => drop(rest.remove(same)),
            None => moved_on.push((&window.0, mode)),
        }
    }
    for (root, mode) in moved_on {
        if let Some(same) = rest.iter().rposition(|((r, _), m)| r == root && m == mode) {
            rest.remove(same);
        }
    }
    let open = open.0.iter().cloned().zip(open.1.iter().copied());
    rest.into_iter().chain(open).unzip()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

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

    #[test]
    fn a_missing_list_is_empty_and_an_unreadable_one_is_unknown() {
        let fixture = tempfile::tempdir().unwrap();
        let file = fixture.path().join(FILE);
        assert!(read_recorded_windows(fixture.path()).unwrap().is_empty());
        assert!(recover_recorded_windows(fixture.path()).unwrap().is_empty());
        // A folder in its place cannot be read as a file by any user.
        std::fs::create_dir(&file).unwrap();
        assert!(matches!(
            read_session_windows(fixture.path()),
            Err(Unknown::Unreadable(_))
        ));
        assert!(recover_recorded_windows(fixture.path()).is_err());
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
            assert!(recover_recorded_windows(fixture.path()).unwrap().is_empty());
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
    fn open_windows_replace_only_their_own_saved_ones() {
        let window = |root: &str, note: &str| (PathBuf::from(root), Some(note.to_owned()));
        let saved = [
            (window("/a", "one.md"), false),
            (window("/a", "two.md"), false),
            (window("/b", "b.md"), false),
            (window("/b", "b.md"), true),
        ];
        let merged = |open: Vec<Window>| {
            let modes = vec![false; open.len()];
            let (windows, modes) = with_unrestored(&saved, &(open, modes));
            windows.into_iter().zip(modes).collect::<Vec<_>>()
        };
        assert_eq!(merged(vec![]), saved);
        assert_eq!(
            merged(vec![window("/a", "one.md")]),
            [&saved[1], &saved[2], &saved[3], &saved[0]].map(Clone::clone),
            "the window with the same note is the one that is open"
        );
        assert_eq!(
            merged(vec![window("/a", "new.md"), window("/a", "two.md")]),
            [
                saved[2].clone(),
                saved[3].clone(),
                (window("/a", "new.md"), false),
                saved[1].clone()
            ]
        );
        assert_eq!(merged(vec![window("/c", "c.md")]).len(), 5);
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
