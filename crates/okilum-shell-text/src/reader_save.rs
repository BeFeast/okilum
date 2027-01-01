//! Disk work shared by synchronous and deferred Reader lifecycle saves.
use okilum_core::file_editor::{FileEditor, Save};
use std::path::{Path, PathBuf};

/// A revision of the exact saved UTF-8 source, never a native editor generation.
/// Only files in the open project's rules scope get this receipt (decided by
/// the caller from the Rules stack); callers publish it after confirmed success.
fn saved_agents_revision(path: &Path, changed: bool, text: &str) -> Option<(PathBuf, String)> {
    if !changed || !path.is_absolute() {
        return None;
    }
    use sha2::{Digest, Sha256};
    Some((
        path.to_owned(),
        format!("sha256:{:x}", Sha256::digest(text.as_bytes())),
    ))
}

/// FileEditor returns Saved for an already matching file too. Exclude that
/// no-op before attempting the save; a failed/ambiguous read produces no offer.
pub fn pending_agents_revision(
    store: &FileEditor,
    changed: bool,
    in_scope: bool,
) -> Option<(PathBuf, String)> {
    if !changed || !in_scope {
        return None;
    }
    let current = store.current().ok()?;
    saved_agents_revision(store.path(), current != store.text(), store.text())
}

#[cfg(test)]
mod saved_agents_revision_tests {
    use super::saved_agents_revision;
    use std::path::Path;

    #[test]
    fn receipt_is_exact_source_sha256_and_only_for_a_changed_absolute_file() {
        let path = std::env::temp_dir().join("AGENTS.md");
        let (absolute_path, revision) = saved_agents_revision(&path, true, "abc").unwrap();
        assert_eq!(absolute_path, path);
        assert_eq!(
            revision,
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(saved_agents_revision(&path, false, "abc").is_none());
        assert!(saved_agents_revision(Path::new("AGENTS.md"), true, "abc").is_none());
        // Scope is the caller's Rules-stack decision, not a file-name list.
        assert!(saved_agents_revision(&path.with_file_name("CLAUDE.md"), true, "abc").is_some());
    }
}

pub struct LifecycleSave {
    pub recovery_pending: bool,
    pub rules_scope: bool,
    pub retained: bool,
    pub explicit_pending: bool,
    pub asked: bool,
}

pub struct SaveOutcome {
    pub result: anyhow::Result<Save>,
    pub protected: bool,
    pub source_changed: bool,
    pub rules_revision: Option<(PathBuf, String)>,
    pub conflict: Option<String>,
    pub missing: bool,
    pub explicit_pending: bool,
    pub asked: bool,
}

impl LifecycleSave {
    pub fn run(self, store: &mut FileEditor, check_missing: bool) -> SaveOutcome {
        let source_changed = store.dirty();
        let draft = if self.recovery_pending || store.has_pending_revision() {
            store.flush_draft()
        } else {
            Ok(())
        };
        let protected = draft.is_ok();
        let rules_revision = protected
            .then(|| pending_agents_revision(store, store.dirty(), self.rules_scope))
            .flatten();
        let result = draft.and_then(|_| {
            if self.retained {
                Ok(Save::Conflict)
            } else {
                store.save()
            }
        });
        let conflict = matches!(result, Ok(Save::Conflict))
            .then(|| store.current().ok())
            .flatten();
        let missing = check_missing
            && std::fs::symlink_metadata(store.path())
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        SaveOutcome {
            result,
            protected,
            source_changed,
            rules_revision,
            conflict,
            missing,
            explicit_pending: self.explicit_pending,
            asked: self.asked,
        }
    }
}

use okilum_core::file_editor::{
    PublishedPermissionsUnconfirmed, PublishedSaveNeedsAttention, UnconfirmedSave,
};

/// Consult before errno-based access notices: the cause can also contain EIO.
fn publication_notice(error: &anyhow::Error) -> Option<&'static str> {
    if let Some(outcome) = error.downcast_ref::<UnconfirmedSave>() {
        return Some(match outcome {
            UnconfirmedSave::UnknownPublication => "The drive did not confirm the save. Your draft and recovery copy are kept. Inspect the file before retrying.",
            UnconfirmedSave::Published => "The file was replaced, but save completion was not confirmed. Recovery is kept. Inspect the file before retrying.",
        });
    }
    if error.is::<PublishedPermissionsUnconfirmed>() {
        return Some("Your text was written to the file, but Okilum couldn’t confirm the file’s permissions. Your draft and recovery copy are kept. Check who owns the file and who can access it.");
    }
    error.is::<PublishedSaveNeedsAttention>().then_some(
        "The save was published, but recovery changed during verification. Your draft is preserved. Inspect the file before saving again.",
    )
}

/// The editor's notice for a note that went away (the deleted-note notice of
/// #1986 says more and replaces it).
pub const MOVED_OR_DELETED_NOTICE: &str = "This file was moved or deleted. Your edits are still here. Copy them or close, keeping a draft.";

pub fn missing_source(error: &anyhow::Error) -> bool {
    #[cfg(unix)]
    if okilum_core::unix_publish::is_missing(error) {
        return true;
    }
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

pub fn file_access_notice(error: &anyhow::Error) -> &'static str {
    if let Some(notice) = publication_notice(error) {
        return notice;
    }
    #[cfg(unix)]
    if okilum_core::unix_publish::is_unsupported(error) {
        return "This drive does not support the required safe file operation. Your edits are preserved. Copy them or keep a draft.";
    }
    if missing_source(error) {
        MOVED_OR_DELETED_NOTICE
    } else {
        "Okilum couldn’t access this file. Your edits are still here. Copy them or close, keeping a draft."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_outcome_wins_over_io_cause_and_survives_context() {
        for outcome in [
            UnconfirmedSave::UnknownPublication,
            UnconfirmedSave::Published,
        ] {
            let error = anyhow::Error::from(std::io::Error::other("lost reply"))
                .context(outcome)
                .context("Saving note");
            let notice = publication_notice(&error).unwrap();
            assert!(notice.contains("Inspect the file before retrying"));
            assert!(!notice.contains("couldn’t access"));
        }
        assert!(publication_notice(&anyhow::anyhow!("ordinary access failure")).is_none());
        assert!(publication_notice(&anyhow::Error::new(PublishedSaveNeedsAttention)).is_some());
    }
    #[test]
    fn permission_failure_after_publication_names_permissions() {
        let error = anyhow::anyhow!("Published DACL differs from the source")
            .context(PublishedPermissionsUnconfirmed)
            .context("Saving note");
        let notice = file_access_notice(&error);
        assert!(notice.contains("permissions"), "{notice}");
        assert!(!notice.contains("couldn’t access"), "{notice}");
        assert!(!notice.contains("changed outside"), "{notice}");
        // The published outcome wins over an I/O cause of the failed repair.
        let caused_by_io = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::NotFound))
            .context(PublishedPermissionsUnconfirmed);
        assert_eq!(file_access_notice(&caused_by_io), notice);
    }
    #[test]
    fn each_access_failure_keeps_its_own_notice() {
        use std::io::{Error, ErrorKind};
        let notice = |error: Error| file_access_notice(&anyhow::Error::from(error).context("Save"));
        assert_eq!(notice(ErrorKind::NotFound.into()), MOVED_OR_DELETED_NOTICE);
        assert!(notice(ErrorKind::PermissionDenied.into()).contains("couldn’t access"));
        #[cfg(unix)]
        for code in [libc::ENOTSUP, libc::EINVAL] {
            assert!(notice(Error::from_raw_os_error(code)).contains("does not support"));
        }
    }
}

pub fn conflict_copy_rel(current_rel: &str) -> String {
    let path = Path::new(current_rel);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .map(|value| format!(".{}", value.to_string_lossy()))
        .unwrap_or_default();
    let id = uuid::Uuid::new_v4();
    // This random discriminator is not a claim about a device identity.
    let suffix: String = id
        .as_bytes()
        .iter()
        .take(7)
        .map(|b| b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[(b & 31) as usize] as char)
        .collect();
    let name = format!(
        "{stem}.okilum-conflict-{}-{suffix}{extension}",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    // Syncthing prunes *.sync-conflict-*. Even an original named by Syncthing
    // must not pass its retention marker on to an Okilum-owned copy.
    let name = name.replace(".sync-conflict-", ".syncthing-conflict-");
    okilum_core::vault::note_path(&path.with_file_name(name))
}

/// The authored reason an editor could not start, or plain words for an OS
/// error with no authored context. The raw chain stays in stderr.
pub fn edit_error_text(error: &anyhow::Error) -> String {
    use std::io::ErrorKind;
    // `downcast_ref` looks through context, so inspect only the outermost layer.
    let outermost = error.chain().next();
    let Some(io) = outermost.and_then(|e| e.downcast_ref::<std::io::Error>()) else {
        return error.to_string();
    };
    match io.kind() {
        ErrorKind::PermissionDenied => "Okilum doesn’t have permission to change this note.",
        ErrorKind::NotFound => "This note no longer exists. It may have been moved or deleted.",
        _ => "This note couldn’t be opened for editing.",
    }
    .into()
}
