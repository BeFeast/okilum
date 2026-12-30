//! Verified discard targets for application-owned draft folders.
use super::*;
use crate::reader_trash_fs;
use anyhow::{ensure, Context as _};
use okilum_core::file_editor::{FileEditor, Save};
use okilum_shell_kit::reader_sidebar;
use std::fs;

#[derive(Debug)]
pub struct Target {
    pub session: PathBuf,
    pub file: PathBuf,
    pub(in crate::reader_untitled) meta: Meta,
}

impl Target {
    pub fn verify(session: &Path, file: &Path) -> anyhow::Result<Self> {
        Self::verify_in(session, file, DIRECTORY)
    }

    pub fn paths(
        session: &Path,
        file: &Path,
        directory: &str,
    ) -> anyhow::Result<(PathBuf, PathBuf)> {
        let canonical_session = session.canonicalize()?;
        let parent = canonical_session.join(directory);
        let folder = file.parent().context("Missing draft folder")?;
        let id = folder.file_name().context("Missing draft identifier")?;
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        ensure!(
            is_document_name(name)
                && (folder.parent() == Some(parent.as_path())
                    || folder.parent() == Some(session.join(directory).as_path()))
                && id.to_str().is_some_and(|id| {
                    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
                }),
            "Choose a draft in this session’s untitled folder"
        );
        Ok((canonical_session, parent.join(id).join(name)))
    }

    pub fn verify_in(session: &Path, file: &Path, directory: &str) -> anyhow::Result<Self> {
        let (canonical_session, file) = Self::paths(session, file, directory)?;
        let parent = canonical_session.join(directory);
        let contained = file.parent().context("Missing draft folder")?;
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let meta_file = contained.join(META);
        ensure!(
            real_directory(&parent)?
                && real_directory(contained)?
                && fs::symlink_metadata(&file)?.is_file()
                && fs::symlink_metadata(&meta_file)?.is_file()
                && file.canonicalize()? == file
                && meta_file.canonicalize()? == meta_file,
            "Drafts and their metadata must be inside the untitled folder"
        );
        let meta = serde_json::from_slice(&fs::read(meta_file)?)?;
        ensure!(
            document_name_in(contained, &meta).as_deref() == Some(name),
            "The draft changed its type"
        );
        Ok(Self {
            session: canonical_session,
            file,
            meta,
        })
    }

    pub fn folder(&self) -> &Path {
        self.file.parent().expect("verified draft")
    }

    pub fn details(&self, live_label: Option<String>) -> anyhow::Result<(String, String)> {
        let name = live_label
            .or_else(|| match content(&self.session, self.folder()) {
                Content::Text(text) => label(&text),
                Content::Unknown => None,
            })
            .unwrap_or_else(|| fallback_label(self.folder(), self.meta.number));
        let created = if self.meta.created > 0 {
            self.meta.created
        } else {
            seconds(fs::metadata(&self.file)?.modified()?)
        };
        Ok((
            name,
            reader_sidebar::age_label(created, reader_sidebar::now()),
        ))
    }

    pub fn verify_unchanged(&self) -> anyhow::Result<()> {
        let current = Self::verify(&self.session, &self.file)?;
        ensure!(current.meta == self.meta, "The draft changed identity");
        Ok(())
    }

    pub fn move_to_trash(&self) -> anyhow::Result<Option<reader_trash_fs::Trashed>> {
        self.move_with(reader_trash_fs::move_to_trash)
    }

    // The callback is invoked with the source claim held through the move.
    pub fn move_with<T>(
        &self,
        move_folder: impl FnOnce(&Path, &Path) -> anyhow::Result<T>,
    ) -> anyhow::Result<Option<T>> {
        self.verify_unchanged()?;
        let state = recovery_directory(&self.session);
        match real_directory(&state) {
            Ok(real) => ensure!(real, "Invalid editor recovery folder"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if FileEditor::editor_active(&self.file, &state)? {
            return Ok(None);
        }
        // A closed draft can have newer text solely in its crash journal.
        // Publish through the normal safe-save path, so Trash holds that text
        // too. If the file and recovery disagree, keep both for review.
        if FileEditor::has_unsaved_draft(&self.file, &state)? {
            let mut editor = FileEditor::open(&self.file, &state)?;
            ensure!(
                editor.save()? == Save::Saved,
                "Open the draft and resolve its conflicting edits before discarding"
            );
        }
        let Some(_claim) = FileEditor::claim_idle_for_removal(&self.file, &state)? else {
            return Ok(None);
        };
        self.verify_unchanged()?;
        let root = drafts_directory(&self.session);
        let relative = self.folder().strip_prefix(&root)?;
        move_folder(&root, relative).map(Some)
    }
}

pub fn real_directory(path: &Path) -> std::io::Result<bool> {
    Ok(fs::symlink_metadata(path)?.is_dir() && path.canonicalize()? == path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn discard_refuses_an_outside_file_or_a_symlink_to_another_draft() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let draft = create(&session, None).unwrap();
        let outside = create(&temp.path().join("other-state"), None).unwrap();
        fs::write(&outside, "Keep this").unwrap();
        assert!(Target::verify(&session, &outside).is_err());

        #[cfg(unix)]
        {
            let link = drafts_directory(&session).join(uuid::Uuid::new_v4().to_string());
            std::os::unix::fs::symlink(draft.parent().unwrap(), &link).unwrap();
            assert!(Target::verify(&session, &link.join(FILE)).is_err());

            let other_session = temp.path().join("symlinked-state");
            fs::create_dir(&other_session).unwrap();
            std::os::unix::fs::symlink(
                drafts_directory(&session),
                drafts_directory(&other_session),
            )
            .unwrap();
            let relative = draft.strip_prefix(&session).unwrap();
            assert!(Target::verify(&other_session, &other_session.join(relative)).is_err());
        }
        assert!(draft.exists());
        assert_eq!(fs::read_to_string(outside).unwrap(), "Keep this");
    }

    #[cfg(unix)]
    #[test]
    fn closed_draft_with_recovery_and_attachment_round_trips_through_trash() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let draft = create(&session, None).unwrap();
        fs::write(&draft, "On disk").unwrap();
        let attachment = draft.parent().unwrap().join("pasted-file");
        fs::write(&attachment, "Attachment").unwrap();
        let saved = temp.path().join("Saved.md");
        fs::write(&saved, "Saved elsewhere").unwrap();
        let state = recovery_directory(&session);
        let mut editor = FileEditor::open(&draft, &state).unwrap();
        editor.set_text("Latest scratch text".into()).unwrap();
        let queued_write = editor.recovery_write();
        let mut autosave = editor.save_copy().unwrap();
        drop(editor);
        let target = Target::verify(&session, &draft).unwrap();
        assert!(target
            .move_with::<()>(|_, _| panic!("editor still owns the draft"))
            .unwrap()
            .is_none());
        assert_eq!(fs::read_to_string(&draft).unwrap(), "On disk");
        // A late journal worker still holds the claim after an autosave ends.
        assert_eq!(autosave.save().unwrap(), Save::Saved);
        drop(autosave);
        assert!(target
            .move_with::<()>(|_, _| panic!("journal writer still owns the draft"))
            .unwrap()
            .is_none());
        queued_write.persist().unwrap();

        // Simulate a closed draft recovered from a crash before its first save.
        let mut editor = FileEditor::open(&draft, &state).unwrap();
        editor.set_text("Only in recovery".into()).unwrap();
        drop(editor);
        let trash = temp.path().join("isolated-trash");
        let trashed = target
            .move_with(|root, rel| Ok(reader_trash_fs::Trashed::test_move(root, rel, &trash)))
            .unwrap()
            .expect("idle draft can be moved");
        assert!(!draft.parent().unwrap().exists());
        assert!(list(&session).is_empty());
        assert!(okilum_core::source_history::drafts(&state, &session)
            .unwrap()
            .versions
            .is_empty());
        assert_eq!(fs::read_to_string(saved).unwrap(), "Saved elsewhere");

        trashed.restore().unwrap();
        assert_eq!(fs::read_to_string(&draft).unwrap(), "Only in recovery");
        assert_eq!(fs::read_to_string(attachment).unwrap(), "Attachment");
        assert_eq!(list(&session)[0].label, "Only in recovery");
    }
}
