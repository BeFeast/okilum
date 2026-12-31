//! What the update notice says when «Restart now» could not restart (#4301).
use crate::storage_failure::{self, Reason};
use std::io::ErrorKind;
use std::path::Path;

/// A note has edits that could not be saved. The only refusal a note can cause.
#[derive(Debug)]
pub struct EditsUnprotected;

impl std::fmt::Display for EditsUnprotected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Your latest edits could not be protected. Okilum will stay open.")
    }
}

impl std::error::Error for EditsUnprotected {}

/// Refuses the restart unless every edit is `protected`.
pub fn edits(protected: bool) -> anyhow::Result<()> {
    anyhow::ensure!(protected, EditsUnprotected);
    Ok(())
}

/// A window is asking what to do with a deleted note (#4547).
#[derive(Debug)]
pub struct DeletedNotePrompt;

impl std::fmt::Display for DeletedNotePrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("A window is asking what to do with a deleted note. Okilum will stay open.")
    }
}

impl std::error::Error for DeletedNotePrompt {}

/// Refuses the restart while any window is asking about a deleted note.
pub fn deleted_note_prompt(asking: bool) -> anyhow::Result<()> {
    anyhow::ensure!(!asking, DeletedNotePrompt);
    Ok(())
}

/// A failed write inside `serde_json::to_writer` is not in the error's chain.
fn disk_is_full(error: &anyhow::Error) -> bool {
    storage_failure::reason(error) == Some(Reason::Full)
        || error
            .chain()
            .filter_map(|cause| cause.downcast_ref::<serde_json::Error>()?.io_error_kind())
            .any(|kind| matches!(kind, ErrorKind::StorageFull | ErrorKind::QuotaExceeded))
}

/// `folder` is the one the refused step writes to.
pub fn text(error: &anyhow::Error, folder: Option<&Path>) -> String {
    let (reason, advice) = if disk_is_full(error) {
        let reason = match folder {
            Some(folder) => format!(
                "the disk with {} is full",
                okilum_core::vault::display_path(folder)
            ),
            None => "the disk is full".to_owned(),
        };
        (reason, " Free up some space, then try again.")
    } else if error.downcast_ref::<EditsUnprotected>().is_some() {
        let advice = " Save or close the affected note, then try again.";
        (error.to_string(), advice)
    } else if error.downcast_ref::<DeletedNotePrompt>().is_some() {
        let advice = " Answer or close that dialog, then try again.";
        (error.to_string(), advice)
    } else {
        (error.to_string(), "")
    };
    let reason = reason.trim_end_matches('.');
    format!("Could not restart to update: {reason}.{advice}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use std::io::Error;

    #[test]
    fn a_full_disk_names_the_folder_and_asks_for_space_not_for_a_note() {
        let folder = Path::new("/home/someone/Applications");
        for kind in [ErrorKind::StorageFull, ErrorKind::QuotaExceeded] {
            // As tempfile reports it: the kind is kept, the text holds a long path.
            let io = Error::new(kind, "No space left at path \"/x/.okilum-update-a1\"");
            for error in [
                anyhow::Error::from(Error::from(kind)),
                anyhow::Error::from(io).context("AppImage installation record"),
            ] {
                assert_eq!(
                    text(&error, Some(folder)),
                    "Could not restart to update: the disk with /home/someone/Applications \
                     is full. Free up some space, then try again."
                );
                assert_eq!(
                    text(&error, None),
                    "Could not restart to update: the disk is full. \
                     Free up some space, then try again."
                );
            }
        }
    }

    /// The file with the windows to reopen on macOS is written this way.
    #[test]
    fn a_disk_that_fills_up_while_json_is_written_is_a_full_disk() {
        struct Refusing(ErrorKind);
        impl std::io::Write for Refusing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let refusal = |kind| {
            let error = serde_json::to_writer(Refusing(kind), &["window"]).unwrap_err();
            text(&error.into(), Some(Path::new("/state")))
        };
        for kind in [ErrorKind::StorageFull, ErrorKind::QuotaExceeded] {
            assert_eq!(
                refusal(kind),
                "Could not restart to update: the disk with /state is full. \
                 Free up some space, then try again."
            );
        }
        assert!(!refusal(ErrorKind::PermissionDenied).contains("full"));
    }

    #[test]
    fn only_edits_that_could_not_be_saved_speak_of_a_note() {
        assert!(edits(true).is_ok());
        assert_eq!(
            text(&edits(false).unwrap_err(), None),
            "Could not restart to update: Your latest edits could not be protected. \
             Okilum will stay open. Save or close the affected note, then try again."
        );
        // The type decides, also below a context, and never the text.
        let context = edits(false).context("Restart").unwrap_err();
        assert!(text(&context, None).contains("affected note"));
        let same_text = anyhow::anyhow!(EditsUnprotected.to_string());
        assert!(!text(&same_text, None).contains("affected note"));
    }

    #[test]
    fn deleted_note_prompt_refuses_with_advice_only_for_that_error() {
        assert!(deleted_note_prompt(false).is_ok());
        assert_eq!(
            text(&deleted_note_prompt(true).unwrap_err(), None),
            "Could not restart to update: A window is asking what to do with a deleted note. \
             Okilum will stay open. Answer or close that dialog, then try again."
        );
        let context = deleted_note_prompt(true).context("Restart").unwrap_err();
        assert!(text(&context, None).contains("Answer or close"));
        let same_text = anyhow::anyhow!(DeletedNotePrompt.to_string());
        assert!(!text(&same_text, None).contains("Answer or close"));
    }

    #[test]
    fn any_other_error_keeps_its_reason_without_advice() {
        for (error, expected) in [
            (
                anyhow::anyhow!("Check for updates again"),
                "Could not restart to update: Check for updates again.",
            ),
            (
                Err::<(), _>(Error::from(ErrorKind::PermissionDenied))
                    .context("Could not refresh the Okilum launcher")
                    .unwrap_err(),
                "Could not restart to update: Could not refresh the Okilum launcher.",
            ),
        ] {
            assert_eq!(text(&error, Some(Path::new("/x"))), expected);
        }
    }
}
