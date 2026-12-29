//! What the update notice says when «Restart now» could not restart (#4301).
use crate::storage_failure::{self, Reason};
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

/// `folder` is the one the refused step writes to.
pub fn text(error: &anyhow::Error, folder: Option<&Path>) -> String {
    let (reason, advice) = if storage_failure::reason(error) == Some(Reason::Full) {
        let reason = match folder {
            Some(folder) => format!(
                "the disk with {} is full",
                okilum_core::vault::display_path(folder)
            ),
            None => "the disk is full".to_owned(),
        };
        (reason, " Free up some space, then try again.")
    } else if error.is::<EditsUnprotected>() {
        let advice = " Save or close the affected note, then try again.";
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
    use std::io::{Error, ErrorKind};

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

    #[test]
    fn only_edits_that_could_not_be_saved_speak_of_a_note() {
        let refused = || -> anyhow::Result<()> {
            anyhow::ensure!(false, EditsUnprotected);
            Ok(())
        };
        assert_eq!(
            text(&refused().unwrap_err(), None),
            "Could not restart to update: Your latest edits could not be protected. \
             Okilum will stay open. Save or close the affected note, then try again."
        );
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
