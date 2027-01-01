//! Destination preflight and revision-bound planning for Reader moves.
use anyhow::{ensure, Context as _, Result};
use okilum_core::{
    file_editor::{EditorLock, FileEditor},
    link_rewrite::{moved_path, CandidateIndex, Preview},
    note_move::MovePlan,
    Changes,
};
use std::{
    collections::BTreeSet,
    fs::Metadata,
    path::{Path, PathBuf},
};

pub struct PreparedMove {
    pub to: String,
    pub guards: MoveGuards,
}

/// Hold the editor paths through review, then release them before applying.
pub struct MoveGuards {
    _source: Option<FileEditor>,
    _destination: EditorLock,
}

pub fn prepare_destination(
    root: &Path,
    from: &str,
    destination: &Path,
    source: &Metadata,
    edited: bool,
    state: Option<&Path>,
) -> Result<PreparedMove> {
    let directory = source.is_dir();
    let regular_move = !directory && !source.file_type().is_symlink();
    let drafts = state
        .context("No recovery storage is available")?
        .join("editor-drafts");
    let source_guard = if regular_move && !edited {
        let editor = FileEditor::open(&root.join(from), &drafts)?;
        ensure!(
            !editor.dirty(),
            "Restore and save this note's unsaved draft before moving it"
        );
        Some(editor)
    } else {
        None
    };
    let mut path: PathBuf = destination.components().collect();
    if !directory && path.extension().is_none() {
        path.set_extension("md");
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| anyhow::anyhow!("Choose a destination inside the open folder"))?;
    relative.to_str().context("Use a UTF-8 filename")?;
    let to = okilum_core::vault::note_path(relative);
    if regular_move {
        MovePlan::prepare(root, Path::new(from), Path::new(&to))?;
    }
    let destination_guard = FileEditor::reserve_destination(&path, &drafts)?;
    Ok(PreparedMove {
        to,
        guards: MoveGuards {
            _source: source_guard,
            _destination: destination_guard,
        },
    })
}

pub fn prepare_link_preview(
    root: &Path,
    from: &str,
    to: &str,
    index: Option<&CandidateIndex>,
    expected: Option<[u8; 32]>,
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
) -> Result<Preview> {
    let preview = Preview::prepare_with(root, from, to, index, checkpoint)?;
    if let Some(hash) = expected {
        preview.check_inbox_revision(hash)?;
    }
    Ok(preview)
}

pub fn changes_after_move(from: &str, to: &str, links: &Preview, update: bool) -> Changes {
    let mut changes = Changes {
        changed: BTreeSet::from([to.to_owned()]),
        removed: BTreeSet::from([from.to_owned()]),
        ..Default::default()
    };
    if links.directory.is_some() {
        changes.directories.extend([from.to_owned(), to.to_owned()]);
        changes.changed.extend(
            links
                .affected_paths()
                .iter()
                .map(|path| moved_path(path, from, to)),
        );
    }
    if update {
        changes.changed.extend(
            links
                .changes
                .iter()
                .map(|change| moved_path(&change.path, from, to)),
        );
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest as _, Sha256};
    use std::fs;

    #[test]
    fn note_destination_adds_extension_and_reserves_both_paths() {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let source = root.path().join("Start.md");
        fs::write(&source, "Body").unwrap();
        let target = root.path().join("Next.md");
        let prepared = prepare_destination(
            root.path(),
            "Start.md",
            &root.path().join("./Next"),
            &fs::symlink_metadata(&source).unwrap(),
            false,
            Some(state.path()),
        )
        .unwrap();

        let drafts = state.path().join("editor-drafts");
        assert_eq!(prepared.to, "Next.md");
        assert!(FileEditor::open(&source, &drafts).is_err());
        assert!(FileEditor::reserve_destination(&target, &drafts).is_err());
        drop(prepared.guards);
        assert!(FileEditor::open(&source, &drafts).is_ok());
        assert!(FileEditor::reserve_destination(&target, &drafts).is_ok());
    }

    #[test]
    fn destination_preflight_rejects_outside_and_occupied_paths() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let source = root.path().join("Start.md");
        fs::write(&source, "Body").unwrap();
        fs::write(root.path().join("Next.md"), "Occupied").unwrap();
        let metadata = fs::symlink_metadata(&source).unwrap();
        let prepare = |destination: &Path| {
            prepare_destination(
                root.path(),
                "Start.md",
                destination,
                &metadata,
                false,
                Some(state.path()),
            )
        };

        let error = prepare(&outside.path().join("Next")).err().unwrap();
        assert_eq!(
            error.to_string(),
            "Choose a destination inside the open folder"
        );
        assert!(prepare(&root.path().join("Next")).is_err());
        assert!(prepare(&root.path().join("Fresh")).is_ok());
    }

    #[test]
    fn folder_destination_keeps_its_name_and_marks_moved_descendants() {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let source = root.path().join("Folder");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("Note.md"), "Body").unwrap();
        let prepared = prepare_destination(
            root.path(),
            "Folder",
            &root.path().join("Next"),
            &fs::symlink_metadata(&source).unwrap(),
            false,
            Some(state.path()),
        )
        .unwrap();
        assert_eq!(prepared.to, "Next");
        let preview = Preview::prepare(root.path(), "Folder", &prepared.to).unwrap();
        let changes = changes_after_move("Folder", &prepared.to, &preview, false);
        assert_eq!(
            changes.changed,
            BTreeSet::from(["Next".into(), "Next/Note.md".into()])
        );
        assert_eq!(changes.removed, BTreeSet::from(["Folder".into()]));
        assert_eq!(
            changes.directories,
            BTreeSet::from(["Folder".into(), "Next".into()])
        );
    }

    #[test]
    fn link_preview_binds_inbox_revision_and_marks_only_approved_rewrites() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("Start.md"), "Body").unwrap();
        fs::write(root.path().join("Ref.md"), "[[Start]]").unwrap();
        let prepare = |expected| {
            prepare_link_preview(
                root.path(),
                "Start.md",
                "Next.md",
                None,
                Some(expected),
                &mut |_, _| Ok(()),
            )
        };
        let preview = prepare(Sha256::digest(b"Body").into()).unwrap();
        let without_links = changes_after_move("Start.md", "Next.md", &preview, false);
        let with_links = changes_after_move("Start.md", "Next.md", &preview, true);
        assert_eq!(without_links.changed, BTreeSet::from(["Next.md".into()]));
        assert_eq!(
            with_links.changed,
            BTreeSet::from(["Next.md".into(), "Ref.md".into()])
        );
        let error = prepare(Sha256::digest(b"Older body").into()).unwrap_err();
        assert!(error.to_string().contains("Open it from Inbox again"));
    }
}
