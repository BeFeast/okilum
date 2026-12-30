//! Pure Trash wording, path-matching, and foreign-vault notice helpers below
//! the okilum app crate (epic #3241).
use crate::{platform, reader_trash_fs};
use std::path::Path;

pub fn under(path: &str, parent: &str) -> bool {
    Path::new(path).starts_with(parent)
}

/// `Trashed.root` is canonical; the open vault root normally is too, but a
/// non-canonical spelling of the same folder must still match.
pub fn same_vault(trashed_root: &Path, vault_root: &Path) -> bool {
    trashed_root == vault_root
        || vault_root
            .canonicalize()
            .is_ok_and(|root| root == trashed_root)
}

/// The name the tree shows for a trashed item: a note's title (file stem), or
/// the folder or attachment name as is. Never a path or a `.md` suffix.
pub fn trashed_title(relative: &Path) -> String {
    let name = if relative
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
    {
        relative.file_stem()
    } else {
        relative.file_name()
    };
    name.map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| relative.display().to_string())
}

/// Whether the item went to the vault's own `.trash` because its volume has
/// no system Trash (#1924). Windows always uses the Recycle Bin.
pub fn in_vault_trash(trashed: &reader_trash_fs::Trashed) -> bool {
    #[cfg(unix)]
    return trashed.in_vault_trash();
    #[cfg(not(unix))]
    {
        let _ = trashed;
        false
    }
}

/// The link confirmation: incoming notes will stop opening this item until Undo.
pub fn link_stop_message(incoming: usize) -> String {
    if incoming == 1 {
        "1 link will stop opening this item until you Undo.".to_string()
    } else {
        format!("{incoming} links will stop opening this item until you Undo.")
    }
}

/// Folder confirmation names how many files the move takes.
pub fn folder_file_count(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 file".to_string()),
        n => Some(format!("{n} files")),
    }
}

pub fn preparing_message() -> String {
    format!(
        "Preparing to move to the {}…",
        platform::labels::Os::CURRENT.trash()
    )
}

pub fn moving_message() -> String {
    format!("Moving to the {}…", platform::labels::Os::CURRENT.trash())
}

pub fn cannot_move_message(error: &str) -> String {
    format!(
        "Cannot move to the {}: {error}",
        platform::labels::Os::CURRENT.trash()
    )
}

/// The Undo toast. The vault fallback says why the item is not in system Trash.
pub fn moved_message(vault_trash: bool) -> String {
    if vault_trash {
        "This disk has no system Trash. Moved to .trash in the vault.".to_owned()
    } else {
        format!("Moved to the {}", platform::labels::Os::CURRENT.trash())
    }
}

/// The Redo toast, naming the Trash the item actually came back from.
pub fn restored_message(vault_trash: bool) -> String {
    if vault_trash {
        "Restored from .trash in the vault".to_owned()
    } else {
        format!(
            "Restored from the {}",
            platform::labels::Os::CURRENT.trash()
        )
    }
}

/// Undo never restores into a vault other than the open one (#561). The item
/// stays in Trash and the user is told how to get it back.
pub fn foreign_vault_notice(trashed: &reader_trash_fs::Trashed) -> String {
    let vault = trashed
        .root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| trashed.root.display().to_string());
    let title = trashed_title(&trashed.relative);
    if in_vault_trash(trashed) {
        format!(
            "\u{201c}{title}\u{201d} is in .trash of vault \u{201c}{vault}\u{201d}. \
             Open that vault to Undo."
        )
    } else {
        format!(
            "\u{201c}{title}\u{201d} is in system Trash (from vault \u{201c}{vault}\u{201d}). \
             Open that vault to Undo."
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn foreign_vault_notice_names_the_item_vault_and_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Vault A");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("gone.md"), "x").unwrap();
        let trashed = reader_trash_fs::Trashed::test_move(
            &root,
            Path::new("gone.md"),
            &temp.path().join("Trash"),
        );
        let notice = foreign_vault_notice(&trashed);
        assert_eq!(
            notice,
            "\u{201c}gone\u{201d} is in system Trash (from vault \u{201c}Vault A\u{201d}). \
             Open that vault to Undo."
        );
        assert!(!notice.contains(".md"), "{notice}");
    }

    #[test]
    fn link_stop_message_counts_the_incoming_notes() {
        assert_eq!(
            link_stop_message(1),
            "1 link will stop opening this item until you Undo."
        );
        assert_eq!(
            link_stop_message(2),
            "2 links will stop opening this item until you Undo."
        );
        assert_eq!(folder_file_count(0), None);
        assert_eq!(folder_file_count(1).as_deref(), Some("1 file"));
        assert_eq!(folder_file_count(3).as_deref(), Some("3 files"));
    }

    #[test]
    fn vault_trash_wording_names_where_the_item_is() {
        assert_eq!(
            moved_message(true),
            "This disk has no system Trash. Moved to .trash in the vault."
        );
        assert_eq!(restored_message(true), "Restored from .trash in the vault");
        // Positive control: the system path keeps the platform's own Trash name.
        let trash = platform::labels::Os::CURRENT.trash();
        assert_eq!(moved_message(false), format!("Moved to the {trash}"));
        assert_eq!(
            restored_message(false),
            format!("Restored from the {trash}")
        );
        for text in [moved_message(true), restored_message(true)] {
            assert!(!text.contains('/') && !text.contains(".md"), "{text}");
        }
        let trash = platform::labels::Os::CURRENT.trash();
        assert_eq!(
            preparing_message(),
            format!("Preparing to move to the {trash}…")
        );
        assert_eq!(moving_message(), format!("Moving to the {trash}…"));
        assert_eq!(
            cannot_move_message("locked"),
            format!("Cannot move to the {trash}: locked")
        );
    }

    #[test]
    fn foreign_vault_notice_for_vault_trash_names_the_vault_trash() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                reader_trash_fs::INJECT_NO_VOLUME_TRASH.with(|v| v.set(false));
            }
        }
        let _reset = Reset;
        reader_trash_fs::INJECT_NO_VOLUME_TRASH.with(|v| v.set(true));
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Vault A");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("gone.md"), "x").unwrap();
        let trashed = reader_trash_fs::move_to_trash(&root, Path::new("gone.md")).unwrap();
        assert!(
            trashed.in_vault_trash(),
            "positive control: injected no-Trash"
        );
        assert_eq!(
            foreign_vault_notice(&trashed),
            "\u{201c}gone\u{201d} is in .trash of vault \u{201c}Vault A\u{201d}. \
             Open that vault to Undo."
        );
        trashed.restore().unwrap();
    }

    #[test]
    fn trashed_title_is_the_tree_name_without_md() {
        for (relative, title) in [
            ("Release plan.md", "Release plan"),
            ("Projects/Release plan.MD", "Release plan"),
            ("Projects", "Projects"),
            ("Archive/v1.2", "v1.2"),
            ("Assets/diagram.png", "diagram.png"),
        ] {
            assert_eq!(trashed_title(Path::new(relative)), title, "{relative}");
        }
    }
}
