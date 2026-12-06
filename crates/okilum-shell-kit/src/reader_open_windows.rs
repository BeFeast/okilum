//! Persisted session windows, without the live Reader registry.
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
    std::fs::write(&temporary, serde_json::to_vec_pretty(&saved)?)?;
    std::fs::rename(&temporary, directory.join(FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?;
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

/// Read window restore targets and their modes from one snapshot.
pub fn load_session_windows(directory: &Path) -> Vec<(Window, bool)> {
    let scratch = crate::draft_storage::Storage::new(directory);
    load_recorded_windows(directory)
        .into_iter()
        .filter(|((root, _), _)| !scratch.contains(root))
        .collect()
}

/// Scratch archiving also reads the raw snapshot to protect drafts that were
/// open at quit. Missing mode entries in older sessions mean vault mode.
pub fn load_recorded_windows(directory: &Path) -> Vec<(Window, bool)> {
    let Some(saved) = std::fs::read(directory.join(FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
        .filter(|saved| saved.version == SCHEMA)
    else {
        return Vec::new();
    };
    let mut notes = saved.notes.into_iter();
    let mut modes = saved.single_file.into_iter();
    saved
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
        .collect()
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
