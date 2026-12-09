//! File symlinks inside a vault.
//!
//! A file symlink is a note. Its identity is the link path. A target inside
//! the vault root is edited by writing that regular file, so the link itself
//! stays a link. A target outside the vault is readable and never written.
//! Directory symlinks and Windows junctions are not followed. A `.lnk` file
//! is an ordinary file, not a symlink, and is not opened as its target.

use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
};

/// Shown when a note is a link to a file outside the vault.
pub const OUTSIDE_READ_ONLY: &str = "Linked from outside this vault — read-only";
/// Shown when a link is dangling, looping, or not a file.
pub const UNAVAILABLE: &str = "This linked note is unavailable.";

const MAX_HOPS: usize = 40;

#[derive(Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// Not a symlink.
    Plain,
    /// Symlink chain ends at a regular file inside the vault root.
    /// The path is that file's canonical path.
    Inside(PathBuf),
    /// Symlink chain ends at a file outside the vault root.
    Outside,
    /// Symlink chain ends at a directory. Do not descend.
    Directory,
    /// Dangling, looping, or not a regular file.
    Unavailable,
}

/// Whether `path` is a Windows directory junction (or another directory
/// reparse that is not a real folder). Unix directory symlinks are not
/// directories on `symlink_metadata`, so this is false there.
pub fn unfollowed_directory(path: &Path) -> bool {
    #[cfg(windows)]
    {
        crate::windows_files::is_real_directory(path).ok() == Some(false)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

pub fn is_real_dir(path: &Path, meta: &fs::Metadata) -> bool {
    meta.is_dir() && !meta.file_type().is_symlink() && !unfollowed_directory(path)
}

/// A symlink the inventory should list as a file (note or attachment),
/// including a dangling or looping link. Directory links are not files.
pub fn lists_as_file(root: &Path, path: &Path) -> bool {
    matches!(
        classify(root, path),
        LinkKind::Inside(_) | LinkKind::Outside | LinkKind::Unavailable
    )
}

/// Link path to keep when opening a vault file symlink. The parent is
/// canonical; the final name is not followed, so an outside target does not
/// replace the note's identity.
pub fn vault_link_path(vault_root: &Path, path: &Path) -> Option<PathBuf> {
    if !lists_as_file(vault_root, path) {
        return None;
    }
    let parent = path.parent()?;
    let root = vault_root.canonicalize().ok()?;
    let parent = parent.canonicalize().ok()?;
    if !parent.starts_with(&root) {
        return None;
    }
    Some(parent.join(path.file_name()?))
}

pub fn classify(vault_root: &Path, path: &Path) -> LinkKind {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return LinkKind::Unavailable;
    };
    if !meta.file_type().is_symlink() {
        return LinkKind::Plain;
    }
    let target = match resolve_chain(path) {
        Chain::File(path) => path,
        Chain::Directory => return LinkKind::Directory,
        Chain::Unavailable => return LinkKind::Unavailable,
    };
    let (Ok(root), Ok(real)) = (vault_root.canonicalize(), target.canonicalize()) else {
        return LinkKind::Unavailable;
    };
    if real.starts_with(&root) && real != root {
        LinkKind::Inside(real)
    } else {
        LinkKind::Outside
    }
}

/// Path `FileEditor` may open. A symlink whose target is a regular file
/// inside the vault becomes that file, so an atomic replace cannot turn the
/// link into a regular file. Anything else that is a symlink is refused.
pub fn edit_path(vault_root: &Path, path: &Path) -> Result<PathBuf> {
    let root = crate::vault::canonical_root(vault_root)?;
    let parent = crate::vault::canonical_root(path.parent().context("Missing note folder")?)?;
    ensure!(parent.starts_with(&root), "The note is outside the vault");
    let path = parent.join(path.file_name().context("Missing note filename")?);
    let meta = fs::symlink_metadata(&path)?;
    if !meta.file_type().is_symlink() {
        return Ok(path);
    }
    match classify(&root, &path) {
        LinkKind::Inside(target) => {
            let relative = target.strip_prefix(&root)?;
            ensure!(
                !crate::vault::service_path(relative),
                "Service files cannot be edited as notes"
            );
            Ok(target)
        }
        LinkKind::Outside => bail!(OUTSIDE_READ_ONLY),
        LinkKind::Plain | LinkKind::Directory | LinkKind::Unavailable => bail!(UNAVAILABLE),
    }
}

/// Vault-relative note path. Parents must be real directories. A symlinked
/// leaf is editable only through [`edit_path`].
pub fn editable_leaf(
    root: &Path,
    relative: &str,
    missing: &'static str,
    traverse: &'static str,
) -> Result<PathBuf> {
    let rel = Path::new(relative);
    ensure!(
        !relative.is_empty()
            && rel
                .components()
                .all(|component| matches!(component, Component::Normal(_))),
        "Invalid note path"
    );
    let mut path = root.to_path_buf();
    let parts: Vec<_> = rel.components().collect();
    let (leaf, parents) = parts.split_last().context(missing)?;
    for component in parents {
        path.push(component);
        let metadata = fs::symlink_metadata(&path).context(missing)?;
        ensure!(is_real_dir(&path, &metadata), "{traverse}");
    }
    path.push(leaf);
    let metadata = fs::symlink_metadata(&path).context(missing)?;
    if metadata.file_type().is_symlink() {
        return edit_path(root, &path);
    }
    ensure!(
        path.canonicalize().context(missing)? == path,
        "The note location changed"
    );
    Ok(path)
}

enum Chain {
    File(PathBuf),
    Directory,
    Unavailable,
}

fn resolve_chain(start: &Path) -> Chain {
    let mut current = start.to_path_buf();
    let mut seen = HashSet::new();
    for _ in 0..MAX_HOPS {
        let Ok(meta) = fs::symlink_metadata(&current) else {
            return Chain::Unavailable;
        };
        if !meta.file_type().is_symlink() {
            if meta.is_file() {
                return Chain::File(current);
            }
            if meta.is_dir() {
                return Chain::Directory;
            }
            return Chain::Unavailable;
        }
        if !seen.insert(current.clone()) {
            return Chain::Unavailable;
        }
        let Ok(target) = fs::read_link(&current) else {
            return Chain::Unavailable;
        };
        current = if target.is_absolute() {
            target
        } else {
            match current.parent() {
                Some(parent) => parent.join(target),
                None => target,
            }
        };
    }
    Chain::Unavailable
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::vault::Vault;
    use std::os::unix::fs::symlink;

    fn vault() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn inside_symlink_is_a_note_and_save_keeps_the_link() {
        let root = vault();
        let real = root.path().join("Real.md");
        fs::write(&real, "# Real\n\nsymlinkfox inside the vault.\n").unwrap();
        symlink(&real, root.path().join("Linked.md")).unwrap();
        let scanned = Vault::scan(root.path()).unwrap();
        assert!(
            scanned.notes.iter().any(|note| note.path == "Linked.md"),
            "a file symlink is a note"
        );
        assert!(scanned.notes.iter().any(|note| note.path == "Real.md"));
        assert_eq!(
            scanned.read_note("Linked.md").unwrap(),
            "# Real\n\nsymlinkfox inside the vault.\n"
        );
        assert!(matches!(
            scanned.resolve("Linked"),
            crate::vault::Resolution::Resolved { path } if path == "Linked.md"
        ));
        let index = tempfile::tempdir().unwrap();
        let searcher = crate::search::Searcher::open_or_build(&scanned, index.path()).unwrap();
        let hits = searcher.search("symlinkfox", 10).unwrap();
        assert!(
            hits.iter().any(|hit| hit.path == "Linked.md"),
            "the link is searchable, hits: {hits:?}"
        );

        let state = tempfile::tempdir().unwrap();
        let mut editor = crate::file_editor::FileEditor::open_in_vault(
            root.path(),
            &root.path().join("Linked.md"),
            state.path(),
        )
        .unwrap();
        editor
            .set_text("# Real\n\nsymlinkfox rewritten through the link.\n".into())
            .unwrap();
        assert!(matches!(
            editor.save().unwrap(),
            crate::file_editor::Save::Saved
        ));
        assert!(
            fs::symlink_metadata(root.path().join("Linked.md"))
                .unwrap()
                .file_type()
                .is_symlink(),
            "save must not replace the symlink with a regular file"
        );
        let written = fs::read_to_string(&real).unwrap();
        assert!(written.contains("rewritten through the link"));
        assert_eq!(
            fs::read_to_string(root.path().join("Linked.md")).unwrap(),
            written
        );
    }

    #[test]
    fn outside_symlink_is_readable_and_not_writable() {
        let root = vault();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("External.md");
        fs::write(&outside, "outside-sentence stays put.\n").unwrap();
        symlink(&outside, root.path().join("Outside.md")).unwrap();
        let scanned = Vault::scan(root.path()).unwrap();
        assert!(scanned.notes.iter().any(|note| note.path == "Outside.md"));
        assert_eq!(
            scanned.read_note("Outside.md").unwrap(),
            "outside-sentence stays put.\n"
        );
        let Err(error) = crate::file_editor::FileEditor::open_in_vault(
            root.path(),
            &root.path().join("Outside.md"),
            &root.path().join("state"),
        ) else {
            panic!("an outside link must not open for editing");
        };
        let message = format!("{error:#}");
        assert!(message.contains(OUTSIDE_READ_ONLY), "{message}");
        assert_eq!(
            fs::read(&outside).unwrap(),
            b"outside-sentence stays put.\n"
        );
        assert!(fs::symlink_metadata(root.path().join("Outside.md"))
            .unwrap()
            .file_type()
            .is_symlink());
        let kept = vault_link_path(root.path(), &root.path().join("Outside.md")).unwrap();
        assert_eq!(kept.file_name().unwrap(), "Outside.md");
        assert!(kept.starts_with(root.path().canonicalize().unwrap()));
        assert_ne!(kept.canonicalize().unwrap(), kept);
    }

    #[test]
    fn dangling_and_directory_cycles_do_not_fail_the_scan() {
        let root = vault();
        fs::write(root.path().join("Only.md"), "only note\n").unwrap();
        symlink("missing-target.md", root.path().join("Dangling.md")).unwrap();
        symlink(".", root.path().join("loop")).unwrap();
        symlink("Loop-b.md", root.path().join("Loop-a.md")).unwrap();
        symlink("Loop-a.md", root.path().join("Loop-b.md")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("Hidden.md"), "not in the vault\n").unwrap();
        symlink(outside.path(), root.path().join("escaped")).unwrap();
        let scanned = Vault::scan(root.path()).unwrap();
        let paths: Vec<_> = scanned
            .notes
            .iter()
            .map(|note| note.path.as_str())
            .collect();
        assert!(paths.contains(&"Only.md"), "{paths:?}");
        assert!(paths.contains(&"Dangling.md"), "{paths:?}");
        assert!(
            !paths.iter().any(|path| path.contains("Hidden")),
            "{paths:?}"
        );
        assert!(!scanned.entries.iter().any(|entry| entry.path == "loop"));
        assert!(!scanned.entries.iter().any(|entry| entry.path == "escaped"));
        assert!(scanned.read_note("Dangling.md").is_err());
        for link in ["Loop-a.md", "Loop-b.md"] {
            assert!(paths.contains(&link), "{paths:?}");
            assert!(scanned.read_note(link).is_err());
        }
    }
}
