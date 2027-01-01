//! Move and restore preconditions and filesystem work for the Reader's Trash flow.
use crate::{
    reader_trash_fs::{self, Trashed},
    reader_trash_history::OPERATION_PENDING,
    reader_trash_inventory::{inventory, reserve_notes, Inventory},
    reader_trash_messages::under,
};
use anyhow::{ensure, Result};
use okilum_core::{
    file_editor::{EditorLock, FileEditor},
    note_symlink::{is_vault_symlink_note, LINK_TRASH_REFUSED},
    Changes, Vault,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

pub fn validate_move(
    root: &Path,
    relative: &str,
    pending: bool,
    opening: bool,
) -> Result<(), &'static str> {
    if relative.is_empty() {
        Err("Select a file or folder first")
    } else if is_vault_symlink_note(root, Path::new(relative)) {
        Err(LINK_TRASH_REFUSED)
    } else if pending {
        Err(OPERATION_PENDING)
    } else if opening {
        Err("The vault is still opening. Please try moving to Trash when it is ready")
    } else {
        Ok(())
    }
}

pub fn incoming_link_count(vault: &Vault, relative: &str) -> usize {
    vault
        .entries
        .iter()
        .filter(|entry| under(&entry.path, relative))
        .map(|entry| {
            vault
                .backlinks(&entry.path)
                .iter()
                .filter(|link| !under(&link.path, relative))
                .count()
        })
        .sum()
}

pub fn prepare_move(
    path: &Path,
    own: &BTreeSet<PathBuf>,
    state: &Path,
    verify_creation: impl FnOnce() -> Result<()>,
) -> Result<(usize, Vec<EditorLock>, Inventory)> {
    verify_creation()?;
    let before = inventory(path)?;
    let (count, locks) = reserve_notes(path, own, &state.join("editor-drafts"))?;
    ensure!(
        inventory(path)? == before,
        "The item changed while preparing to move it. Try again"
    );
    Ok((count, locks, before))
}

pub fn move_confirmed(
    root: &Path,
    relative: &Path,
    own: &BTreeSet<PathBuf>,
    state: &Path,
    before: &Inventory,
    verify_creation: impl FnOnce() -> Result<()>,
) -> Result<Trashed> {
    let drafts = state.join("editor-drafts");
    let _late_guards = own
        .iter()
        .map(|path| FileEditor::reserve_destination(path, &drafts))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        inventory(&root.join(relative))? == *before,
        "The item changed since confirmation. Nothing was moved; try again"
    );
    verify_creation()?;
    reader_trash_fs::move_to_trash(root, relative)
}

pub fn restore(trashed: &Trashed, state: &Path) -> Result<bool> {
    let destination = trashed.root.join(&trashed.relative);
    let _guard = if trashed
        .relative
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
    {
        Some(FileEditor::reserve_destination(
            &destination,
            &state.join("editor-drafts"),
        )?)
    } else {
        None
    };
    trashed.restore()?;
    Ok(destination.is_dir())
}

pub fn removed_changes(relative: String, directory: bool) -> Changes {
    let mut changes = Changes::default();
    if directory {
        changes.directories.insert(relative);
    } else {
        changes.removed.insert(relative);
    }
    changes
}

pub fn restored_changes(relative: &Path, directory: bool) -> Changes {
    let mut changes = Changes::default();
    let relative = okilum_core::vault::note_path(relative);
    if directory {
        changes.directories.insert(relative);
    } else {
        changes.changed.insert(relative);
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_validation_keeps_refusal_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            validate_move(root, "", true, true),
            Err("Select a file or folder first")
        );
        assert_eq!(
            validate_move(root, "note.md", true, true),
            Err(OPERATION_PENDING)
        );
        assert_eq!(
            validate_move(root, "note.md", false, true),
            Err("The vault is still opening. Please try moving to Trash when it is ready")
        );
        assert_eq!(validate_move(root, "note.md", false, false), Ok(()));
    }

    #[cfg(unix)]
    #[test]
    fn restore_waits_for_the_markdown_destination_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let relative = Path::new("note.MD");
        let destination = root.join(relative);
        std::fs::write(&destination, "trashed text").unwrap();
        let trashed = Trashed::test_move(&root, relative, &root.join("trash"));
        let guard =
            FileEditor::reserve_destination(&destination, &root.join("editor-drafts")).unwrap();

        assert!(restore(&trashed, &root).is_err());
        assert!(!destination.exists());
        drop(guard);

        assert!(!restore(&trashed, &root).unwrap());
        assert_eq!(
            std::fs::read_to_string(destination).unwrap(),
            "trashed text"
        );
    }

    #[test]
    fn confirmed_move_refuses_an_inventory_changed_during_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let relative = Path::new("folder");
        let path = root.join(relative);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("original.txt"), "before").unwrap();
        let own = BTreeSet::new();
        let (count, _locks, before) = prepare_move(&path, &own, root, || Ok(())).unwrap();
        assert_eq!(count, 1);
        std::fs::write(path.join("added.txt"), "after").unwrap();
        let error = move_confirmed(root, relative, &own, root, &before, || {
            panic!("creation verification runs after the inventory check")
        })
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "The item changed since confirmation. Nothing was moved; try again"
        );
        assert!(path.join("original.txt").exists());
        assert!(path.join("added.txt").exists());
    }
}
