//! File symlinks inside a vault.
//!
//! A file symlink is a note. Its identity is the link path. Symlinked notes
//! are read-only in v0 (#3738 will add write-through). Directory symlinks and
//! Windows junctions are not followed. A `.lnk` file is an ordinary file, not a
//! symlink, and is not opened as its target.

use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
};

/// Shown when a note is a link to a file outside the vault.
pub const OUTSIDE_READ_ONLY: &str = "Linked from outside this vault — read-only";
/// Shown when an inside-vault link is opened for reading (#3732).
pub const INSIDE_READ_ONLY: &str = "Linked note — read-only in this version";
/// Shown when a link is dangling, looping, or not a file.
pub const UNAVAILABLE: &str = "This linked note is unavailable.";

#[derive(Debug)]
pub(crate) struct UnavailableNoteLink;
impl std::fmt::Display for UnavailableNoteLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(UNAVAILABLE)
    }
}
impl std::error::Error for UnavailableNoteLink {}
/// Rename, move, and Inbox Move refuse symlinked notes (#3729).
pub const LINK_MUTATION_REFUSED: &str = "Linked notes can't be renamed or moved in Okilum yet";
/// Trash refuses symlinked note paths until move semantics are defined (#3732).
pub const LINK_TRASH_REFUSED: &str = "Linked notes can't be moved to Trash in Okilum yet";
/// User-visible write refusal at save and related entry points (#3732).
pub const LINK_WRITE_REFUSED: &str = "Linked notes are read-only in this version";
/// Automated view/task writes refuse symlink identity (#3729).
pub const AGENT_LINK_WRITE_REFUSED: &str = "Writes through symlinked notes are not supported yet";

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

/// Vault-relative notes whose symlink resolves to `target` (canonical path).
pub fn link_notes_for_target(
    vault_root: &Path,
    notes: impl IntoIterator<Item = impl AsRef<str>>,
    target: &Path,
) -> Vec<String> {
    let Ok(target) = target.canonicalize() else {
        return Vec::new();
    };
    notes
        .into_iter()
        .filter_map(|note| {
            let rel = note.as_ref();
            let link = vault_root.join(rel);
            match classify(vault_root, &link) {
                LinkKind::Inside(resolved) if resolved == target => Some(rel.to_owned()),
                _ => None,
            }
        })
        .collect()
}

pub fn refuse_link_mutation(vault_root: &Path, relative: &Path) -> Result<()> {
    let path = vault_root.join(relative);
    if fs::symlink_metadata(&path)
        .ok()
        .is_some_and(|meta| meta.file_type().is_symlink())
    {
        bail!(LINK_MUTATION_REFUSED);
    }
    Ok(())
}

pub fn is_vault_symlink_note_path(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .ok()
        .is_some_and(|meta| meta.file_type().is_symlink())
}

pub fn is_vault_symlink_note(vault_root: &Path, relative: &Path) -> bool {
    is_vault_symlink_note_path(&vault_root.join(relative))
}

pub fn refuse_vault_symlink_write(vault_root: &Path, relative: &Path) -> Result<()> {
    if is_vault_symlink_note(vault_root, relative) {
        bail!(LINK_WRITE_REFUSED);
    }
    Ok(())
}

pub fn refuse_vault_symlink_write_path(path: &Path) -> Result<()> {
    if is_vault_symlink_note_path(path) {
        bail!(LINK_WRITE_REFUSED);
    }
    Ok(())
}

pub fn refuse_automated_write(vault_root: &Path, relative: &str) -> Result<()> {
    if is_vault_symlink_note(vault_root, Path::new(relative)) {
        bail!(AGENT_LINK_WRITE_REFUSED);
    }
    Ok(())
}

/// Read a note path, following an inside or outside file symlink safely.
pub fn read_note_bytes(vault_root: &Path, path: &Path) -> std::io::Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_symlink() {
        return crate::vault::read_source_bytes(path);
    }
    let target = match classify(vault_root, path) {
        LinkKind::Inside(target) => target,
        LinkKind::Outside => resolved_file_target(path)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, UNAVAILABLE))?,
        LinkKind::Plain | LinkKind::Directory | LinkKind::Unavailable => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                UnavailableNoteLink,
            ));
        }
    };
    let mut file = open_regular_target(&target)?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes)?;
    Ok(bytes)
}

fn resolved_file_target(link: &Path) -> Option<PathBuf> {
    match resolve_chain(link) {
        Chain::File(path) => Some(path),
        _ => None,
    }
}

#[cfg(unix)]
fn open_regular_target(path: &Path) -> std::io::Result<fs::File> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NONBLOCK.bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                UnavailableNoteLink,
            ));
        }
    }
    #[cfg(windows)]
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            UnavailableNoteLink,
        ));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_regular_target(path: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            UnavailableNoteLink,
        ));
    }
    Ok(file)
}

/// Path `FileEditor` may open for writing. Symlinked note paths are refused.
pub fn edit_path(vault_root: &Path, path: &Path) -> Result<PathBuf> {
    let root = crate::vault::canonical_root(vault_root)?;
    let parent = crate::vault::canonical_root(path.parent().context("Missing note folder")?)?;
    ensure!(parent.starts_with(&root), "The note is outside the vault");
    let path = parent.join(path.file_name().context("Missing note filename")?);
    let meta = fs::symlink_metadata(&path)?;
    if meta.file_type().is_symlink() {
        match classify(&root, &path) {
            LinkKind::Outside => bail!(OUTSIDE_READ_ONLY),
            LinkKind::Inside(_) => bail!(INSIDE_READ_ONLY),
            LinkKind::Plain | LinkKind::Directory | LinkKind::Unavailable => bail!(UNAVAILABLE),
        }
    }
    Ok(path)
}

/// Vault-relative note path. Parents must be real directories. Symlink leaves refuse.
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
        refuse_vault_symlink_write_path(&path)?;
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
    fn inside_symlink_is_a_note_read_only_and_save_refuses() {
        let root = vault();
        let real = root.path().join("Real.md");
        let body = "# Real\n\nsymlinkfox inside the vault.\n";
        fs::write(&real, body).unwrap();
        symlink(&real, root.path().join("Linked.md")).unwrap();
        let scanned = Vault::scan(root.path()).unwrap();
        assert!(
            scanned.notes.iter().any(|note| note.path == "Linked.md"),
            "a file symlink is a note"
        );
        assert_eq!(scanned.read_note("Linked.md").unwrap(), body);
        let index = tempfile::tempdir().unwrap();
        let searcher = crate::search::Searcher::open_or_build(&scanned, index.path()).unwrap();
        let hits = searcher.search("symlinkfox", 10).unwrap();
        assert!(
            hits.iter().any(|hit| hit.path == "Linked.md"),
            "the link is searchable, hits: {hits:?}"
        );
        let state = tempfile::tempdir().unwrap();
        let link = root.path().join("Linked.md");
        let Err(error) =
            crate::file_editor::FileEditor::open_in_vault(root.path(), &link, state.path())
        else {
            panic!("owned edit must refuse a vault symlink");
        };
        assert!(format!("{error:#}").contains(INSIDE_READ_ONLY), "{error:#}");
        let mut editor = crate::file_editor::FileEditor::open_deferred_in_vault(
            root.path(),
            &link,
            state.path(),
        )
        .unwrap();
        assert!(editor.vault_symlink_read_only());
        let err = editor.acquire_lock().unwrap_err();
        assert!(format!("{err:#}").contains(LINK_WRITE_REFUSED), "{err:#}");
        assert_eq!(fs::read_to_string(&real).unwrap(), body);
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn automated_write_through_a_symlink_is_refused() {
        let root = vault();
        let real = root.path().join("Real.md");
        fs::write(&real, "body\n").unwrap();
        symlink(&real, root.path().join("Linked.md")).unwrap();
        let err = refuse_automated_write(root.path(), "Linked.md").unwrap_err();
        assert!(
            format!("{err:#}").contains(AGENT_LINK_WRITE_REFUSED),
            "{err:#}"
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
    fn warm_reconcile_with_fifo_symlink_note_finishes() {
        use crate::vault::warm::reconcile_parallel;
        let root = vault();
        fs::write(root.path().join("First.md"), "first note\n").unwrap();
        let fifo = root.path().join("pipe");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        symlink(&fifo, root.path().join("Linked.md")).unwrap();
        let started = std::time::Instant::now();
        reconcile_parallel(root.path(), None, true, &mut |_, _| Ok(())).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn fifo_symlink_stays_unavailable_without_blocking_reads() {
        let root = vault();
        let fifo = root.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success(),
            "mkfifo failed"
        );
        symlink(&fifo, root.path().join("Linked.md")).unwrap();
        assert!(matches!(
            classify(root.path(), &root.path().join("Linked.md")),
            LinkKind::Unavailable
        ));
        let started = std::time::Instant::now();
        assert!(read_note_bytes(root.path(), &root.path().join("Linked.md")).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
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
