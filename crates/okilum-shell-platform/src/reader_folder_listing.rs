//! Shallow quick viewer inventory and reconciliation of browsed folders.
use anyhow::{bail, Result};
use okilum_core::vault::{self, EntryKind, UnreadableEntry, Vault, VaultEntry};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn check(&self) -> Result<()> {
        if self.0.load(Ordering::Acquire) {
            bail!("Opening cancelled");
        }
        Ok(())
    }
}

pub fn quick_vault(root: &Path, mut entries: Vec<VaultEntry>) -> Vault {
    entries.retain(|entry| !vault::service_path(Path::new(&entry.path)));
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let mut vault = Vault::from_note_paths(
        entries
            .iter()
            .filter(|e| e.kind == EntryKind::Markdown)
            .map(|e| e.path.clone()),
    );
    vault.root = root.to_owned();
    vault.entries = entries;
    // Complete within the explicitly browsed folders, never a vault-wide graph.
    vault.inventory_complete = true;
    vault.inventory_scanned = true;
    vault.single_file = true;
    vault
}

/// A directory is enumerated only after publication or an explicit expansion.
/// No recursive scanner, source reads, index, or cache participates.
pub fn quick_folder(
    root: &Path,
    folder: &str,
    previous: &[VaultEntry],
    cancel: &Cancellation,
) -> Result<Vault> {
    let (mut entries, warnings) = list_folder(root, folder, cancel)?;
    entries.extend(
        previous
            .iter()
            .filter(|entry| Path::new(&entry.path).parent() != Some(Path::new(folder)))
            .cloned(),
    );
    let mut vault = quick_vault(root, entries);
    vault.inventory_complete = warnings.is_empty();
    vault.unreadable = warnings;
    Ok(vault)
}

pub fn list_folder(
    root: &Path,
    folder: &str,
    cancel: &Cancellation,
) -> Result<(Vec<VaultEntry>, Vec<UnreadableEntry>)> {
    anyhow::ensure!(
        Path::new(folder)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_))),
        "Invalid quick viewer folder path"
    );
    let requested = root.join(folder);
    let directory = requested.canonicalize()?;
    if directory != requested || !directory.starts_with(root) {
        bail!("Folder is outside the quick viewer root or redirects through a symlink");
    }
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        cancel.check()?;
        let entry = entry?;
        let kind = entry.file_type()?;
        // Match the Reader inventory policy: do not follow symlink entries.
        if kind.is_symlink() {
            continue;
        }
        let entry_path = entry.path();
        let Some(path) = entry_path.strip_prefix(root)?.to_str() else {
            warnings.push(UnreadableEntry {
                path: entry_path,
                operation: "list siblings",
                error: "Filename is not valid UTF-8".into(),
            });
            continue;
        };
        let path = vault::note_path(Path::new(path));
        if vault::service_path(Path::new(&path)) {
            continue;
        }
        let kind = if kind.is_dir() {
            EntryKind::Directory
        } else if kind.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("md"))
        {
            EntryKind::Markdown
        } else if kind.is_file() {
            EntryKind::Attachment
        } else {
            continue;
        };
        entries.push(VaultEntry { path, kind });
    }
    Ok((entries, warnings))
}

/// Replace the refreshed folder's entries and warnings, pruning descendants
/// whose parent directories are gone.
pub fn merge_folder_refresh(previous: &Vault, root: &Path, folder: &str, vault: Vault) -> Vault {
    let directory = root.join(folder);
    let mut entries: Vec<_> = previous
        .entries
        .iter()
        .filter(|entry| Path::new(&entry.path).parent() != Some(Path::new(folder)))
        .cloned()
        .collect();
    entries.extend(vault.entries);
    // A removed parent must also discard already-browsed descendants.
    let directories: BTreeSet<_> = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::Directory)
        .map(|entry| Path::new(&entry.path).to_owned())
        .collect();
    entries.retain(|entry| {
        Path::new(&entry.path)
            .ancestors()
            .skip(1)
            .take_while(|parent| !parent.as_os_str().is_empty())
            .all(|parent| directories.contains(parent))
    });
    let mut updated = quick_vault(root, entries);
    updated.unreadable = previous
        .unreadable
        .iter()
        .filter(|warning| warning.path.parent() != Some(directory.as_path()))
        .cloned()
        .collect();
    updated.unreadable.extend(vault.unreadable);
    updated.inventory_complete = updated.unreadable.is_empty();
    updated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(root: &Path, folder: &str) -> Result<Vault> {
        quick_folder(root, folder, &[], &Cancellation::default())
    }

    #[test]
    fn quick_folder_rejects_traversal_and_redirected_directories() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("notes");
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::write(root.join("child/inside.md"), "# Inside").unwrap();
        let root = root.canonicalize().unwrap();
        assert_eq!(listing(&root, "child").unwrap().notes.len(), 1);
        assert!(listing(&root, "child/..").is_err());
        assert!(listing(&root, root.to_str().unwrap()).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("child"), root.join("redirect")).unwrap();
            assert!(listing(&root, "redirect").is_err());
            let outside = fixture.path().join("outside");
            std::fs::create_dir(&outside).unwrap();
            std::fs::write(outside.join("private.md"), "# Outside").unwrap();
            assert_eq!(
                listing(&outside.canonicalize().unwrap(), "")
                    .unwrap()
                    .notes
                    .len(),
                1
            );
            std::fs::rename(&root, fixture.path().join("old-notes")).unwrap();
            std::os::unix::fs::symlink(outside, &root).unwrap();
            assert!(
                listing(&root, "").is_err(),
                "a redirected root cannot widen containment"
            );
        }
    }

    #[test]
    fn quick_inventory_preserves_wikilink_ambiguity() {
        use okilum_core::vault::Resolution;
        let vault = quick_vault(
            Path::new("/notes"),
            ["one/same.md", "two/same.md"]
                .into_iter()
                .map(|path| VaultEntry {
                    path: path.into(),
                    kind: EntryKind::Markdown,
                })
                .collect(),
        );
        assert!(
            matches!(vault.resolve("same"), Resolution::Ambiguous { candidates } if candidates.len() == 2)
        );
        assert!(
            matches!(vault.resolve("one/same"), Resolution::Resolved { path } if path == "one/same.md")
        );
    }

    #[test]
    fn refreshing_the_root_replaces_its_entries_and_prunes_missing_subtrees() {
        let root = Path::new("/notes");
        let previous = quick_vault(
            root,
            [
                ("removed", EntryKind::Directory),
                ("removed/nested", EntryKind::Directory),
                ("removed/nested/old.md", EntryKind::Markdown),
                ("kept", EntryKind::Directory),
                ("kept/still.md", EntryKind::Markdown),
                ("old.md", EntryKind::Markdown),
            ]
            .into_iter()
            .map(|(path, kind)| VaultEntry {
                path: path.into(),
                kind,
            })
            .collect(),
        );
        let result = quick_vault(
            root,
            vec![
                VaultEntry {
                    path: "new.md".into(),
                    kind: EntryKind::Markdown,
                },
                VaultEntry {
                    path: "kept".into(),
                    kind: EntryKind::Directory,
                },
            ],
        );
        let updated = merge_folder_refresh(&previous, root, "", result);
        assert_eq!(
            updated
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            ["kept", "kept/still.md", "new.md"],
        );
    }

    #[cfg(unix)]
    #[test]
    fn quick_siblings_keep_usable_entries_when_a_name_is_not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        std::fs::write(root.join("valid.md"), "# Valid").unwrap();
        std::fs::write(
            root.join(std::ffi::OsString::from_vec(b"invalid-\xff.md".to_vec())),
            "# Other",
        )
        .unwrap();
        let vault = quick_folder(&root, "", &[], &Cancellation::default()).unwrap();
        assert_eq!(vault.notes.len(), 1);
        assert_eq!(vault.notes[0].path, "valid.md");
        assert_eq!(vault.unreadable.len(), 1);
        assert!(!vault.inventory_complete);
    }
}
