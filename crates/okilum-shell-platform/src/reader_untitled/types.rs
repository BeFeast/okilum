//! Scratch draft type-change storage and atomic rename engine (#3474).
use super::*;
mod storage;
use anyhow::ensure;
use okilum_core::file_editor::{FileEditor, Save};
pub use okilum_shell_kit::draft_types::{by_extension, DraftType, MARKDOWN, TYPES};
pub use storage::recover_before_open;
pub(in crate::reader_untitled) use storage::PendingMove;

/// Give the draft document `file` the type `kind`, keeping its text. `None`
/// while an editor still holds it (the caller retries). The newest text is
/// on disk first: an unsaved recovery journal is saved through the ordinary
/// safe-save path, and the editor lock is held through the rename.
pub fn retype(session: &Path, file: &Path, kind: &DraftType) -> anyhow::Result<Option<PathBuf>> {
    let (target, mut bound) = storage::BoundDraft::open(session, file)?;
    let from_name = target
        .file
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("Invalid draft document name"))?;
    let to_name = kind.file_name();
    let renamed = target.folder().join(&to_name);
    if renamed == target.file {
        return Ok(Some(renamed));
    }
    bound.verify_no_siblings(from_name)?;
    let state = recovery_directory(&target.session);
    let recovery = storage::open_recovery(&state)?;
    bound.verify(&target, from_name)?;
    if FileEditor::editor_active(&target.file, &state)? {
        return Ok(None);
    }
    if FileEditor::has_unsaved_draft(&target.file, &state)? {
        let mut editor = FileEditor::open(&target.file, &state)?;
        bound.verify(&target, from_name)?;
        storage::verify_recovery(&recovery, &state)?;
        ensure!(
            editor.save()? == Save::Saved,
            "Resolve the draft’s conflicting edits before changing its type"
        );
        bound.after_save(&target, from_name, &editor)?;
    }
    bound.verify(&target, from_name)?;
    storage::verify_recovery(&recovery, &state)?;
    #[cfg(unix)]
    let claim = FileEditor::claim_idle_for_retype(&target.file, &recovery)?;
    #[cfg(windows)]
    let claim = FileEditor::claim_idle_for_archive(&target.file, &state)?;
    let Some(_claim) = claim else {
        return Ok(None);
    };
    let _destination = FileEditor::reserve_destination(&renamed, &state)?;
    #[cfg(test)]
    BEFORE_RETYPE_RENAME.with(|hook| {
        if let Some(hook) = hook.take() {
            hook(target.folder());
        }
    });
    storage::verify_recovery(&recovery, &state)?;
    bound.rename(&target, from_name, &to_name)?;
    Ok(Some(renamed))
}

#[cfg(test)]
thread_local! {
    static BEFORE_RETYPE_RENAME: std::cell::Cell<RemovalHook> = const { std::cell::Cell::new(None) };
}

#[cfg(all(test, unix))]
thread_local! {
    /// Makes the next post-commit directory flush fail so tests can verify
    /// that a committed atomic move is not reported as leaving the old name.
    static FAIL_DIR_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn draft(kind: &DraftType) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        std::fs::create_dir_all(&session).unwrap();
        let session = session.canonicalize().unwrap();
        let file = create_typed(&session, None, kind).unwrap();
        (temp, session, file)
    }

    #[test]
    fn a_draft_is_created_as_its_type_and_saved_with_its_extension() {
        let (_temp, session, file) = draft(by_extension("js").unwrap());
        assert_eq!(file.file_name().unwrap(), "Untitled.js");
        let folder = file.parent().unwrap();
        assert_eq!(document(folder).as_deref(), Some(file.as_path()));
        assert_eq!(document_extension(folder), "js");
        assert_eq!(default_label(folder), "Untitled.js");
        std::fs::write(&file, "const lantern = 42;\n").unwrap();
        assert_eq!(list(&session)[0].file, file);
        assert_eq!(
            suggested_name("const lantern = 42;\n", &default_stem(folder), "js"),
            "Untitled.js"
        );
        assert_eq!(
            typed_destination(PathBuf::from("/somewhere/lantern"), folder),
            PathBuf::from("/somewhere/lantern.js")
        );
        assert_eq!(
            typed_destination(PathBuf::from("/somewhere/lantern.mjs"), folder),
            PathBuf::from("/somewhere/lantern.mjs")
        );
    }

    #[test]
    fn change_type_keeps_the_text_under_the_new_name() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "const lantern = 42;\n").unwrap();
        let js = by_extension("js").unwrap();
        let renamed = retype(&session, &file, js).unwrap().unwrap();
        assert_eq!(renamed.file_name().unwrap(), "Untitled.js");
        assert!(!file.exists());
        assert_eq!(
            std::fs::read_to_string(&renamed).unwrap(),
            "const lantern = 42;\n"
        );
        let folder = renamed.parent().unwrap();
        assert_eq!(document(folder).as_deref(), Some(renamed.as_path()));
        assert_eq!(attachments(folder).unwrap(), []);
        assert_eq!(list(&session).len(), 1);
        assert_eq!(list(&session)[0].file, renamed);
        // And back: Markdown is just another type.
        let back = retype(&session, &renamed, &MARKDOWN).unwrap().unwrap();
        assert_eq!(back, file);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "const lantern = 42;\n"
        );
    }

    #[test]
    fn change_type_saves_text_only_in_the_recovery_journal_first() {
        let (_temp, session, file) = draft(&MARKDOWN);
        let recovery = recovery_directory(&session);
        {
            let mut editor = FileEditor::open(&file, &recovery).unwrap();
            editor.set_text("{\"lantern\": 42}\n".into()).unwrap();
            // A crash before autosave: the text exists only in the journal.
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
        let json = by_extension("json").unwrap();
        let renamed = retype(&session, &file, json).unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(&renamed).unwrap(),
            "{\"lantern\": 42}\n"
        );
    }

    #[test]
    fn a_failed_rename_keeps_the_original_draft_and_text() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "keep me\n").unwrap();
        let folder = file.parent().unwrap();

        // A name already taken is never replaced.
        std::fs::write(folder.join("Untitled.py"), "other").unwrap();
        let py = by_extension("py").unwrap();
        assert!(retype(&session, &file, py).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me\n");
        assert_eq!(
            std::fs::read_to_string(folder.join("Untitled.py")).unwrap(),
            "other"
        );
        assert_eq!(document(folder).as_deref(), Some(file.as_path()));
    }

    #[test]
    fn a_missing_legacy_document_does_not_promote_an_attachment() {
        let (_temp, session, file) = draft(&MARKDOWN);
        let folder = file.parent().unwrap();
        std::fs::write(folder.join(META), b"{}").unwrap();
        let attachment = folder.join("Untitled.txt");
        std::fs::write(&attachment, "attachment").unwrap();
        std::fs::remove_file(&file).unwrap();

        assert!(list(&session).is_empty());
        assert!(discard::Target::verify(&session, &attachment).is_err());
        assert_eq!(std::fs::read_to_string(attachment).unwrap(), "attachment");
    }

    #[cfg(unix)]
    #[test]
    fn retype_refuses_a_folder_replaced_after_journal_check() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "original").unwrap();
        BEFORE_RETYPE_RENAME.with(|hook| {
            hook.set(Some(Box::new(|folder| {
                let moved = folder.with_extension("moved");
                std::fs::rename(folder, &moved).unwrap();
                std::fs::create_dir(folder).unwrap();
                std::fs::copy(moved.join(META), folder.join(META)).unwrap();
                std::fs::write(folder.join(FILE), "replacement").unwrap();
            })));
        });

        assert!(retype(&session, &file, by_extension("js").unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "replacement");
        let moved = file.parent().unwrap().with_extension("moved");
        assert_eq!(
            std::fs::read_to_string(moved.join(FILE)).unwrap(),
            "original"
        );
        assert!(!moved.join("Untitled.js").exists());
    }

    #[test]
    fn retype_refuses_a_source_replaced_after_journal_check() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "original").unwrap();
        BEFORE_RETYPE_RENAME.with(|hook| {
            hook.set(Some(Box::new(|folder| {
                std::fs::rename(folder.join(FILE), folder.join("original.md")).unwrap();
                std::fs::write(folder.join(FILE), "replacement").unwrap();
            })));
        });

        assert!(retype(&session, &file, by_extension("js").unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "replacement");
        assert_eq!(
            std::fs::read_to_string(file.with_file_name("original.md")).unwrap(),
            "original"
        );
        assert!(!file.with_extension("js").exists());
    }

    #[test]
    fn typed_document_remains_authoritative_with_a_markdown_attachment() {
        let (_temp, session, file) = draft(by_extension("js").unwrap());
        let attachment = file.with_extension("md");
        std::fs::write(&attachment, "attachment").unwrap();
        assert_eq!(list(&session)[0].file, file);
        assert!(discard::Target::verify(&session, &attachment).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(list(&session).is_empty());
    }

    #[test]
    fn retype_refuses_invalid_recovery_directory() {
        let (temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "keep me\n").unwrap();
        let recovery = recovery_directory(&session);
        #[cfg(unix)]
        {
            let outside = temp.path().join("outside-recovery");
            std::fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, &recovery).unwrap();
        }
        #[cfg(not(unix))]
        {
            let _ = &temp;
            std::fs::write(&recovery, "not a dir").unwrap();
        }
        let js = by_extension("js").unwrap();
        assert!(
            retype(&session, &file, js).is_err(),
            "retype must refuse a non-real editor-drafts directory"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me\n");
        assert!(!file.parent().unwrap().join("Untitled.js").exists());
    }

    #[cfg(unix)]
    #[test]
    fn retype_post_commit_dir_sync_error_returns_new_path() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "const lantern = 42;\n").unwrap();
        let js = by_extension("js").unwrap();

        FAIL_DIR_SYNC.with(|fail| fail.set(true));
        let renamed = retype(&session, &file, js)
            .expect("post-commit dir sync failure must not report a failed move")
            .expect("rename committed");
        assert_eq!(renamed.file_name().unwrap(), "Untitled.js");
        assert!(!file.exists(), "old name is gone after atomic move");
        assert_eq!(
            std::fs::read_to_string(&renamed).unwrap(),
            "const lantern = 42;\n"
        );
        let folder = renamed.parent().unwrap();
        assert_eq!(document(folder).as_deref(), Some(renamed.as_path()));
        assert!(read_meta(folder).unwrap().retype.is_some());
        recover_before_open(&session, &renamed).unwrap();
        assert!(read_meta(folder).unwrap().retype.is_none());
        // The renamed file has a single link and remains editable.
        let recovery = recovery_directory(&session);
        let mut editor = FileEditor::open(&renamed, &recovery).unwrap();
        editor.set_text("Edited after recovery".into()).unwrap();
        assert_eq!(editor.save().unwrap(), Save::Saved);
        assert_eq!(document(folder).as_deref(), Some(renamed.as_path()));
    }

    #[test]
    fn retype_refuses_ambiguous_recognized_sibling() {
        let (_temp, session, file) = draft(&MARKDOWN);
        std::fs::write(&file, "markdown draft\n").unwrap();
        let folder = file.parent().unwrap();
        let attachment = folder.join("Untitled.txt");
        std::fs::write(&attachment, "plain attachment\n").unwrap();

        let js = by_extension("js").unwrap();
        assert!(
            retype(&session, &file, js).is_err(),
            "ambiguous Untitled.txt sibling must block retype"
        );
        assert!(file.is_file());
        assert!(!folder.join("Untitled.js").exists());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "markdown draft\n");
        assert_eq!(
            std::fs::read_to_string(&attachment).unwrap(),
            "plain attachment\n"
        );
        assert_eq!(
            authoritative_document_name(folder).as_deref(),
            Some("Untitled.md")
        );

        // If two non-Markdown recognized files exist without Untitled.md,
        // neither is silently promoted as the authoritative document.
        std::fs::remove_file(&file).unwrap();
        std::fs::write(folder.join("Untitled.js"), "js text\n").unwrap();
        assert_eq!(authoritative_document_name(folder), None);
        assert!(list(&session).is_empty());
    }

    #[test]
    fn change_type_waits_for_an_open_editor() {
        let (_temp, session, file) = draft(&MARKDOWN);
        let recovery = recovery_directory(&session);
        let editor = FileEditor::open(&file, &recovery).unwrap();
        let js = by_extension("js").unwrap();
        assert_eq!(retype(&session, &file, js).unwrap(), None);
        assert!(file.is_file());
        drop(editor);
        assert!(retype(&session, &file, js).unwrap().is_some());
    }
}
