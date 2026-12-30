//! Durable preimages precede mutations; recovery compares bytes before reverting.
use super::*;
use crate::{
    file_editor::{EditorLock, FileEditor, Save},
    note_move::{LinkTransfer, MovePlan},
};
use std::path::PathBuf;

#[derive(Debug, Serialize, Deserialize)]
pub struct Operation {
    pub root: PathBuf,
    #[serde(default)]
    pub directory: Option<crate::note_move::DirectorySnapshot>,
    #[serde(default)]
    link: Option<LinkTransfer>,
    #[serde(default)]
    reverse_link: Option<LinkTransfer>,
    pub from: String,
    pub to: String,
    pub files: BTreeMap<String, Versions>,
    pub complete: bool,
    pub reverted: bool,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Versions {
    pub before: String,
    pub after: String,
}
pub struct RecoveryList {
    pub operations: Vec<PathBuf>,
    pub warnings: Vec<String>,
}
pub struct Applied {
    pub journal: PathBuf,
    pub moved: bool,
    pub warning: Option<String>,
}
// APFS/HFS lookup may preserve a different canonical Unicode form than the
// requested name. Compare that form without case folding: case distinguishes
// the two journal locations. Invalid UTF-8 must never compare through lossiness.
#[cfg(any(target_os = "macos", test))]
fn stored_filename_matches(stored: &std::ffi::OsStr, requested: Option<&std::ffi::OsStr>) -> bool {
    use unicode_normalization::UnicodeNormalization;
    let Some(requested) = requested else {
        return false;
    };
    match (stored.to_str(), requested.to_str()) {
        (Some(stored), Some(requested)) => stored.nfd().eq(requested.nfd()),
        _ => stored == requested,
    }
}

impl Operation {
    fn move_completed(&self) -> Result<bool> {
        let from = self.root.join(&self.from);
        let to = self.root.join(&self.to);
        self.move_completed_at(&from, &to)
    }

    fn move_completed_at(&self, from: &Path, to: &Path) -> Result<bool> {
        let exists = |path: &Path| -> std::io::Result<bool> {
            match fs::symlink_metadata(path) {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        };
        let source_exists = exists(from)?;
        let target_exists = exists(to)?;
        #[cfg(target_os = "macos")]
        if source_exists && target_exists {
            use std::os::unix::fs::MetadataExt;
            let source = fs::symlink_metadata(from)?;
            let target = fs::symlink_metadata(to)?;
            let source_parent = from.parent().context("Missing source folder")?;
            let target_parent = to.parent().context("Missing destination folder")?;
            if (self.link.is_some()
                || (!source.file_type().is_symlink() && !target.file_type().is_symlink()))
                && (source.dev(), source.ino()) == (target.dev(), target.ino())
                && source_parent.canonicalize()? == target_parent.canonicalize()?
            {
                // exists() sees both spellings on APFS. The stored directory
                // entry, not the journal acknowledgement, identifies a rename
                // which completed immediately before a crash.
                let names = fs::read_dir(source_parent)?
                    .map(|entry| entry.map(|entry| entry.file_name()))
                    .collect::<std::io::Result<Vec<_>>>()?;
                let old = names
                    .iter()
                    .any(|name| stored_filename_matches(name, from.file_name()));
                let new = names
                    .iter()
                    .any(|name| stored_filename_matches(name, to.file_name()));
                ensure!(
                    old != new,
                    "Cannot identify the stored filename; recovery is retained"
                );
                return Ok(new);
            }
        }
        ensure!(
            !(source_exists && target_exists),
            "Both source and destination exist; recovery will not guess which belongs to the operation"
        );
        Ok(!source_exists && target_exists)
    }

    fn directory_rewrites(&self) -> Vec<String> {
        self.files
            .keys()
            .filter_map(|p| {
                p.strip_prefix(&format!("{}/", self.from))
                    .map(str::to_owned)
            })
            .collect()
    }

    fn persist(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("Missing operation directory")?;
        fs::create_dir_all(parent)?;
        crate::source_state::persist(path, &serde_json::to_vec(self)?)?;
        #[cfg(unix)]
        {
            use std::fs::File;
            File::open(parent)?.sync_all()?;
            if let Some(directory) = parent.parent() {
                File::open(directory)?.sync_all()?;
            }
        }
        Ok(())
    }
    pub fn load(path: &Path) -> Result<Self> {
        let operation: Self = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            operation.root.is_absolute()
                && operation.from != operation.to
                && (operation.directory.is_some()
                    || operation.link.is_some()
                    || operation.files.contains_key(&operation.from))
                && (operation.link.is_none()
                    || (operation.directory.is_none()
                        && !operation.files.contains_key(&operation.from)))
                && (operation.reverse_link.is_none() || operation.link.is_some()),
            "Invalid recovery operation identity"
        );
        for name in operation
            .files
            .keys()
            .chain([&operation.from, &operation.to])
        {
            let name = Path::new(name);
            ensure!(
                !name.as_os_str().is_empty()
                    && name
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                    && (operation.directory.is_some()
                        || name
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("md"))),
                "Invalid recovery note path"
            );
        }
        ensure!(
            operation.files.keys().all(|p| Path::new(p)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))),
            "Invalid recovery source path"
        );
        Ok(operation)
    }
    /// All retained operations are discoverable, including a crash before the
    /// completion acknowledgement. Preimages are never removed automatically.
    pub fn list(state: &Path, root: &Path) -> Result<RecoveryList> {
        let directory = state.join("link-moves");
        if !directory.exists() {
            return Ok(RecoveryList {
                operations: vec![],
                warnings: vec![],
            });
        }
        let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        let mut result = vec![];
        let mut warnings = vec![];
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                let operation = match Self::load(&path) {
                    Ok(operation) => operation,
                    Err(error) => {
                        warnings.push(format!(
                            "Unreadable recovery {}: {error:#}. The file is retained.",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                        continue;
                    }
                };
                if operation
                    .root
                    .canonicalize()
                    .unwrap_or_else(|_| operation.root.clone())
                    == root
                    && !operation.reverted
                {
                    result.push(path);
                }
            }
        }
        result.sort();
        Ok(RecoveryList {
            operations: result,
            warnings,
        })
    }
    /// Refuses diverged files; no rollback ever overwrites later user edits.
    /// A second invocation can resume a partially completed revert.
    pub(crate) fn lock(path: &Path) -> Result<EditorLock> {
        EditorLock::acquire(
            &path
                .parent()
                .context("Missing operation folder")?
                .join(".recovery.lock"),
        )
    }
    pub fn revert(path: &Path, state: &Path) -> Result<()> {
        let _guard = Self::lock(path)?;
        let mut operation = Self::load(path)?;
        let _admission = okilum_write_authority::operation(&operation.root)?;
        ensure!(!operation.reverted, "This operation was already reverted");
        let root = operation.root.clone();
        let from = PathBuf::from(&operation.from);
        let to = PathBuf::from(&operation.to);
        let _link_locks = if operation.link.is_some() {
            let drafts = state.join("editor-drafts");
            Some((
                FileEditor::reserve_destination(&root.join(&from), &drafts)?,
                FileEditor::reserve_destination(&root.join(&to), &drafts)?,
            ))
        } else {
            None
        };
        let moved = if let Some(reverse) = &operation.reverse_link {
            !reverse.published(&root, &to, &from, || {
                operation.move_completed_at(&root.join(&to), &root.join(&from))
            })?
        } else if let Some(link) = &operation.link {
            link.published(&root, &from, &to, || operation.move_completed())?
        } else {
            operation.move_completed()?
        };
        let _move_admission = if moved && operation.link.is_none() {
            Some(
                crate::vault_mutation::MoveScope::prepare(
                    &operation.root,
                    Path::new(&operation.to),
                    Path::new(&operation.from),
                )?
                .admit()?,
            )
        } else {
            None
        };
        if let Some(snapshot) = &operation.directory {
            let location = if moved {
                &operation.to
            } else {
                &operation.from
            };
            let current =
                crate::note_move::DirectorySnapshot::read(&operation.root, Path::new(location))?;
            snapshot.validate_except(&current, &operation.directory_rewrites())?;
        }
        let mut editors = BTreeMap::new();
        for (original, versions) in &operation.files {
            let current = if moved {
                moved_path(original, &operation.from, &operation.to)
            } else {
                original.clone()
            };
            let mut editor =
                FileEditor::open(&operation.root.join(&current), &state.join("editor-drafts"))?;
            ensure!(
                !editor.dirty()
                    || editor.text() == versions.after
                    || editor.text() == versions.before,
                "{current} has an unrelated unsaved draft; resolve it before reverting"
            );
            let bytes = editor.current()?;
            ensure!(
                bytes == versions.before || bytes == versions.after,
                "{current} changed since the move; its preimage is retained, but it cannot be reverted automatically"
            );
            if editor.dirty() {
                editor.reload()?;
            }
            editors.insert(original.clone(), editor);
        }
        let _destination = if moved && operation.link.is_none() {
            Some(FileEditor::reserve_destination(
                &operation.root.join(&operation.from),
                &state.join("editor-drafts"),
            )?)
        } else {
            None
        };
        let mut destination_children = vec![];
        if moved && operation.directory.is_some() {
            for original in operation.files.keys() {
                if moved_path(original, &operation.from, &operation.to) != *original {
                    destination_children.push(FileEditor::reserve_future_destination(
                        &operation.root,
                        Path::new(original),
                        &state.join("editor-drafts"),
                    )?);
                }
            }
        }
        // A failed/partial revert is protected from retention until completed.
        operation.complete = false;
        operation.persist(path)?;
        // Restore links before moving back, just as forward application moves last.
        for (original, editor) in &mut editors {
            let versions = &operation.files[original];
            if editor.current()? == versions.before {
                continue;
            }
            editor.set_text(crate::source_history::move_preimage(&operation, original)?)?;
            ensure!(
                editor.save()? == Save::Saved,
                "{original} changed while reverting; recovery remains available"
            );
        }
        if let Some(link) = &operation.link {
            if moved {
                if let Some(reverse) = &operation.reverse_link {
                    reverse.cancel(&root, &to, &from)?;
                }
                operation.reverse_link = Some(link.reverse());
                operation.persist(path)?;
                let mut transfer = operation
                    .reverse_link
                    .take()
                    .context("Missing reverse link transfer")?;
                transfer.commit(&root, &to, &from, |staged| {
                    operation.reverse_link = Some(staged.clone());
                    operation.persist(path)
                })?;
                operation.reverse_link = Some(transfer);
            } else if operation.reverse_link.is_none() {
                link.cancel(&root, &from, &to)?;
            }
        } else if moved {
            let moved = if let Some(snapshot) = &operation.directory {
                let current = crate::note_move::DirectorySnapshot::read(
                    &operation.root,
                    Path::new(&operation.to),
                )?;
                snapshot.validate_except(&current, &operation.directory_rewrites())?;
                crate::note_move::DirectoryMovePlan::prepare(
                    &operation.root,
                    Path::new(&operation.to),
                    Path::new(&operation.from),
                    &current,
                )?
                .commit()?
            } else {
                MovePlan::prepare_exact(
                    &operation.root,
                    Path::new(&operation.to),
                    Path::new(&operation.from),
                    operation.files[&operation.from].before.as_bytes(),
                )?
                .commit()?
            };
            ensure!(
                moved.warning.is_none(),
                "Revert moved the file, but verification requires attention: {}",
                moved.warning.unwrap_or_default()
            );
        }
        operation.reverted = true;
        operation.persist(path)
    }
}
impl Preview {
    /// `open` holds clean native editor locks without replacing their in-memory
    /// input until application completes. Other affected paths are locked here.
    pub fn apply(
        &self,
        root: &Path,
        state: &Path,
        open: &mut BTreeMap<String, &mut FileEditor>,
    ) -> Result<Applied> {
        self.apply_with(root, state, open, |_| Ok(()))
    }
    fn apply_with(
        &self,
        root: &Path,
        state: &Path,
        open: &mut BTreeMap<String, &mut FileEditor>,
        mut before_file: impl FnMut(&str) -> Result<()>,
    ) -> Result<Applied> {
        let _admission = okilum_write_authority::operation(root)?;
        let _source = if self.link.is_some() {
            Some(FileEditor::reserve_destination(
                &root.join(&self.from),
                &state.join("editor-drafts"),
            )?)
        } else {
            None
        };
        let _destination =
            FileEditor::reserve_destination(&root.join(&self.to), &state.join("editor-drafts"))?;
        let mut destination_children = vec![];
        if self.directory.is_some() {
            let writable = self.affected_paths();
            for path in self.editor_paths() {
                let next = moved_path(&path, &self.from, &self.to);
                if next != path {
                    if !writable.contains(&path) {
                        // Skipped/non-UTF-8 sources still protect old drafts and writers.
                        destination_children.push(FileEditor::reserve_destination(
                            &root.join(&path),
                            &state.join("editor-drafts"),
                        )?);
                    }
                    destination_children.push(FileEditor::reserve_future_destination(
                        root,
                        Path::new(&next),
                        &state.join("editor-drafts"),
                    )?);
                }
            }
        }
        let mut owned = BTreeMap::new();
        for path in self.affected_paths() {
            if !open.contains_key(&path) {
                owned.insert(
                    path.clone(),
                    FileEditor::open(&root.join(&path), &state.join("editor-drafts"))?,
                );
            }
        }
        let mut editors: BTreeMap<String, &mut FileEditor> =
            owned.iter_mut().map(|(p, e)| (p.clone(), e)).collect();
        for (path, editor) in open.iter_mut() {
            if self.snapshots.contains_key(path) {
                editors.insert(path.clone(), *editor);
            }
        }
        for (path, editor) in &editors {
            ensure!(
                !editor.dirty() && editor.text() == self.snapshots[path],
                "{path} has unsaved or stale editor text; reload/save and preview again"
            );
        }
        self.validate(root)?;
        let mut operation = Operation {
            root: root.canonicalize()?,
            directory: self.directory.clone(),
            link: self.link.as_ref().map(crate::note_move::LinkMove::transfer),
            reverse_link: None,
            from: self.from.clone(),
            to: self.to.clone(),
            files: BTreeMap::new(),
            complete: false,
            reverted: false,
        };
        for path in self.affected_paths() {
            operation.files.insert(
                path.clone(),
                Versions {
                    before: self.snapshots[&path].clone(),
                    after: self.rewritten(&path)?,
                },
            );
        }
        let journal = state.join("link-moves").join(format!(
            "{}-{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(state.join("link-moves"))?;
        let _journal_lock = Operation::lock(&journal)?;
        operation.persist(&journal)?;
        let mut attempted = vec![];
        let result = (|| -> Result<_> {
            for (path, versions) in &operation.files {
                before_file(path)?;
                let editor = editors.get_mut(path).context("Missing affected editor")?;
                ensure!(
                    editor.current()? == versions.before,
                    "{path} changed during application"
                );
                if versions.before != versions.after {
                    attempted.push(path.clone());
                    editor.set_text(versions.after.clone())?;
                    ensure!(
                        editor.save()? == Save::Saved,
                        "{path} changed during application"
                    );
                }
            }
            if let Some(link) = &self.link {
                ensure!(
                    crate::note_move::LinkMove::prepare(
                        root,
                        Path::new(&self.from),
                        Path::new(&self.to)
                    )? == *link,
                    "The linked note changed during application"
                );
                let mut transfer = operation.link.take().context("Missing link transfer")?;
                let result =
                    transfer.commit(root, Path::new(&self.from), Path::new(&self.to), |staged| {
                        operation.link = Some(staged.clone());
                        operation.persist(&journal)
                    });
                let outcome = match result {
                    Ok(()) => Ok(None),
                    Err(error) => match transfer.published(
                        root,
                        Path::new(&self.from),
                        Path::new(&self.to),
                        || operation.move_completed(),
                    ) {
                        Ok(true) => Ok(Some(format!(
                            "The linked note moved, but verification requires attention: {error:#}"
                        ))),
                        Ok(false) => {
                            match transfer.cancel(root, Path::new(&self.from), Path::new(&self.to))
                            {
                                Ok(()) => Err(error),
                                Err(cleanup) => Err(error.context(format!(
                                    "Link recovery requires attention: {cleanup:#}"
                                ))),
                            }
                        }
                        Err(_) => Err(error),
                    },
                };
                operation.link = Some(transfer);
                return outcome;
            }
            let moved = if let Some(snapshot) = &self.directory {
                let current =
                    crate::note_move::DirectorySnapshot::read(root, Path::new(&self.from))?;
                snapshot.validate_except(&current, &operation.directory_rewrites())?;
                // Rewritten notes must still contain the approved bytes at rename time.
                for (path, versions) in &operation.files {
                    ensure!(
                        fs::read(root.join(path))? == versions.after.as_bytes(),
                        "Source changed during folder application"
                    );
                }
                crate::note_move::DirectoryMovePlan::prepare(
                    root,
                    Path::new(&self.from),
                    Path::new(&self.to),
                    &current,
                )?
                .commit()?
            } else {
                MovePlan::prepare_exact(
                    root,
                    Path::new(&self.from),
                    Path::new(&self.to),
                    operation.files[&self.from].after.as_bytes(),
                )?
                .commit()?
            };
            Ok(moved.warning)
        })();
        match result {
            Ok(warning) => {
                operation.complete = warning.is_none();
                let persist = operation.persist(&journal);
                Ok(Applied {
                    journal,
                    moved: true,
                    warning: warning.or_else(|| {
                        persist.err().map(|e| {
                            format!("Move completed; recovery acknowledgement failed: {e}")
                        })
                    }),
                })
            }
            Err(error) => {
                // Generated link text belongs to this operation, not to the
                // user's editor draft. Restore attempted drafts even if a save
                // failed before publishing. Revert published bytes only through
                // the revision-aware editor, never over an external writer.
                let mut rollback_errors = vec![];
                for path in attempted.iter().rev() {
                    let versions = &operation.files[path];
                    let editor = editors.get_mut(path).unwrap();
                    let rollback = (|| -> Result<()> {
                        let current = editor.current();
                        if current.as_ref().is_ok_and(|text| text == &versions.after) {
                            // A durability/acknowledgement error may have left
                            // after bytes on disk with the old editor baseline.
                            // Acknowledge those bytes before a CAS rollback.
                            ensure!(
                                editor.save()? == Save::Saved,
                                "{path} changed before rollback"
                            );
                        }
                        editor.set_text(versions.before.clone())?;
                        let current = current?;
                        ensure!(
                            current == versions.before || current == versions.after,
                            "{path} changed externally; rollback refused"
                        );
                        ensure!(
                            editor.save()? == Save::Saved,
                            "{path} changed during rollback"
                        );
                        Ok(())
                    })();
                    if let Err(failure) = rollback {
                        // Even a blocked rollback must not expose generated
                        // links as an ordinary recoverable user edit.
                        let restore = editor.set_text(versions.before.clone());
                        rollback_errors.push(format!("{path}: {failure:#}"));
                        if let Err(failure) = restore {
                            rollback_errors.push(format!("{path} draft: {failure:#}"));
                        }
                    }
                }
                let applied: Vec<_> = operation
                    .files
                    .iter()
                    .filter(|(p, v)| {
                        crate::note_symlink::read_regular_note_bytes(root, &root.join(p))
                            .ok()
                            .is_some_and(|b| b == v.after.as_bytes() && v.before != v.after)
                    })
                    .map(|(p, _)| p.as_str())
                    .collect();
                Ok(Applied {
                    journal,
                    moved: false,
                    warning: Some(format!(
                        "Move interrupted: {error:#}. Applied files: {}. Use Recover link moves to inspect/revert; original bytes are retained.{}",
                        if applied.is_empty() {
                            "none".into()
                        } else {
                            applied.join(", ")
                        },
                        if rollback_errors.is_empty() {
                            String::new()
                        } else {
                            format!(" Rollback needs inspection: {}", rollback_errors.join("; "))
                        }
                    )),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn undo_filename_comparison_preserves_case_across_unicode_normalization() {
        use std::ffi::OsStr;
        for (composed, decomposed) in [("Café.md", "Cafe\u{301}.md"), ("Årea", "A\u{30a}rea")] {
            assert!(stored_filename_matches(
                OsStr::new(decomposed),
                Some(OsStr::new(composed))
            ));
            assert!(stored_filename_matches(
                OsStr::new(composed),
                Some(OsStr::new(decomposed))
            ));
            assert!(!stored_filename_matches(
                OsStr::new(decomposed),
                Some(OsStr::new(&composed.to_lowercase()))
            ));
        }
        assert!(!stored_filename_matches(OsStr::new("test.md"), None));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert!(!stored_filename_matches(
                OsStr::from_bytes(b"bad\xff"),
                Some(OsStr::from_bytes(b"bad\xfe"))
            ));
        }
    }

    #[test]
    fn interrupted_directory_apply_retains_preimages_and_reverts_without_moving() {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("Dir")).unwrap();
        fs::write(root.path().join("Dir/a.md"), "# A\r\n").unwrap();
        fs::write(root.path().join("0.md"), "[[Dir/a|alias]]\r\n").unwrap();
        let preview = Preview::prepare(root.path(), "Dir", "Renamed").unwrap();
        let partial = preview
            .apply_with(root.path(), state.path(), &mut BTreeMap::new(), |path| {
                if path == "Dir/a.md" {
                    anyhow::bail!("Injected interruption after first link rewrite");
                }
                Ok(())
            })
            .unwrap();
        assert!(!partial.moved);
        assert!(partial.warning.is_some());
        assert_eq!(
            fs::read_to_string(root.path().join("0.md")).unwrap(),
            "[[Dir/a|alias]]\r\n"
        );
        assert!(root.path().join("Dir/a.md").exists());
        assert!(!root.path().join("Renamed").exists());
        assert!(Operation::list(state.path(), root.path())
            .unwrap()
            .operations
            .contains(&partial.journal));
        Operation::revert(&partial.journal, state.path()).unwrap();
        assert_eq!(
            fs::read(root.path().join("0.md")).unwrap(),
            b"[[Dir/a|alias]]\r\n"
        );
        assert_eq!(fs::read(root.path().join("Dir/a.md")).unwrap(), b"# A\r\n");
    }

    #[test]
    fn interrupted_apply_is_discoverable_and_revertible_after_restart() {
        let fixture = super::super::tests::fixture();
        let root = fixture.path().canonicalize().unwrap();
        let state = tempfile::tempdir().unwrap();
        let preview = Preview::prepare(&root, "Old/Заметка 🧠.md", "Новое.md").unwrap();
        let mut count = 0;
        let applied = preview
            .apply_with(&root, state.path(), &mut BTreeMap::new(), |_| {
                count += 1;
                if count == 2 {
                    bail!("Injected write failure");
                }
                Ok(())
            })
            .unwrap();
        assert!(!applied.moved);
        assert!(applied.warning.unwrap().contains("Injected write failure"));
        assert_eq!(
            fs::read_to_string(root.join(&preview.from)).unwrap(),
            preview.snapshots[&preview.from]
        );
        assert_eq!(
            Operation::list(state.path(), &root).unwrap().operations,
            vec![applied.journal.clone()]
        );
        Operation::revert(&applied.journal, state.path()).unwrap();
        for (path, source) in preview.snapshots {
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), source);
        }
        assert!(Operation::list(state.path(), &root)
            .unwrap()
            .operations
            .is_empty());
    }
    #[test]
    fn windows_editor_failed_link_move_preserves_external_changes_and_original_draft() {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        fs::write(root.path().join("source.md"), "# Source\n").unwrap();
        fs::write(root.path().join("0-refs.md"), "[[source]]\n").unwrap();
        let preview = Preview::prepare(root.path(), "source.md", "target.md").unwrap();
        let applied = preview
            .apply_with(root.path(), state.path(), &mut BTreeMap::new(), |path| {
                if path == "source.md" {
                    fs::write(root.path().join("0-refs.md"), "External edit\n")?;
                    bail!("Injected failure after external change");
                }
                Ok(())
            })
            .unwrap();
        assert!(!applied.moved);
        assert!(applied.warning.unwrap().contains("rollback refused"));
        assert_eq!(
            fs::read_to_string(root.path().join("0-refs.md")).unwrap(),
            "External edit\n"
        );
        assert!(!root.path().join("target.md").exists());
        let editor = FileEditor::open(
            &root.path().join("0-refs.md"),
            &state.path().join("editor-drafts"),
        )
        .unwrap();
        assert_eq!(
            editor.text(),
            "[[source]]\n",
            "operation text must not become a user draft"
        );
    }

    #[test]
    fn discovery_keeps_valid_operations_when_another_journal_is_corrupt() {
        let fixture = super::super::tests::fixture();
        let root = fixture.path().canonicalize().unwrap();
        let state = tempfile::tempdir().unwrap();
        let p = Preview::prepare(&root, "Old/Заметка 🧠.md", "Новое.md").unwrap();
        let applied = p.apply(&root, state.path(), &mut BTreeMap::new()).unwrap();
        assert!(applied.moved);
        fs::write(state.path().join("link-moves/bad.json"), "garbage").unwrap();
        let found = Operation::list(state.path(), &root.join("Old/..")).unwrap();
        assert_eq!(found.operations, vec![applied.journal]);
        assert_eq!(found.warnings.len(), 1);
    }
}
