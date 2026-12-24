//! The status line of a vault or file that did not load (#4244): the cause
//! first, in plain words, because the line is cut at the header's width. The
//! whole technical chain stays one hover away.
use crate::storage_failure::{self, Reason};
use okilum_core::log::UnsupportedLogEncoding;
use std::io::{self, ErrorKind};
use std::path::Path;

pub const LOCATION_UNAVAILABLE: &str =
    "Vault location is unavailable — showing last loaded content";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    DiskFull,
    ReadOnly,
    NoPermission,
    /// The folder or file itself is gone, not something inside it.
    Missing,
    NetworkAway,
}

/// What was being done, with the path that must exist for it.
#[derive(Clone, Copy, Debug)]
pub enum Action<'a> {
    PrepareVault(Option<&'a Path>),
    ReattachVault(&'a Path),
    OpenFile(Option<&'a Path>),
    /// A folder in the quick viewer.
    OpenFolder(&'a Path),
}

impl<'a> Action<'a> {
    /// `root` is the prepared folder, once its first document is published;
    /// what fails after that is the folder, never the file. `requested` is empty
    /// for the last vault. Looks at the disk; call it off the UI thread.
    pub fn of(
        requested: &'a Path,
        vault: Option<&'a Path>,
        root: Option<&'a Path>,
        quick_view: bool,
    ) -> Self {
        let folder = root.unwrap_or(requested);
        let lone_file = vault.is_none() && !folder.is_dir() && folder.extension().is_some();
        if quick_view && (root.is_some() || folder.is_dir()) {
            Self::OpenFolder(folder)
        } else if root.is_none() && (quick_view || lone_file) {
            Self::OpenFile(Some(requested))
        } else {
            let vault = root.or(vault).unwrap_or(requested);
            Self::PrepareVault(Some(vault).filter(|path| !path.as_os_str().is_empty()))
        }
    }

    fn path(self) -> Option<&'a Path> {
        match self {
            Self::PrepareVault(path) | Self::OpenFile(path) => path,
            Self::ReattachVault(path) | Self::OpenFolder(path) => Some(path),
        }
    }

    fn refused(self) -> &'static str {
        match self {
            Self::PrepareVault(_) => "Can’t prepare this vault",
            Self::ReattachVault(_) => "Can’t re-attach this vault",
            Self::OpenFile(_) => "Can’t open this file",
            Self::OpenFolder(_) => "Can’t open this folder",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadFailure {
    /// The visible line. It names no path.
    pub summary: String,
    /// Every message from the outermost to the cause, for the tooltip.
    pub details: String,
    pub cause: Option<Cause>,
}

impl LoadFailure {
    /// May look at the action's path on disk; call it off the UI thread.
    pub fn new(action: Action, error: &anyhow::Error) -> Self {
        let cause = cause(action, error);
        let what = action.refused();
        let summary = match cause {
            Some(Cause::DiskFull) => format!("{what}: the disk is full"),
            Some(Cause::ReadOnly) => format!("{what}: the disk is read-only"),
            Some(Cause::NoPermission) => format!("{what}: no permission"),
            Some(Cause::Missing) => match action {
                Action::OpenFile(_) => format!("{what}: the file is missing"),
                _ => format!("{what}: the folder is missing"),
            },
            Some(Cause::NetworkAway) => format!("{what}: network folder offline"),
            None => match error.downcast_ref::<UnsupportedLogEncoding>() {
                Some(encoding) => encoding.to_string(),
                // Any other text may hold a path: it stays in the details.
                None => format!("{what}: unexpected error"),
            },
        };
        Self {
            summary,
            details: okilum_core::vault::display_error(&format!("{error:#}")),
            cause,
        }
    }

    pub fn reattaching(root: &Path, error: anyhow::Error) -> Self {
        let root_shown = okilum_core::vault::display_path(root);
        let error = error.context(format!("Re-attach vault {root_shown}"));
        Self::new(Action::ReattachVault(root), &error)
    }

    /// The vault is on a network drive and its last content stays on screen.
    pub fn of_loaded_network_vault(mut self) -> Self {
        match self.cause {
            Some(Cause::Missing | Cause::NetworkAway) => self.summary = LOCATION_UNAVAILABLE.into(),
            None => self.summary = "Cannot refresh vault — showing last loaded content".into(),
            Some(Cause::DiskFull | Cause::ReadOnly | Cause::NoPermission) => {}
        }
        self
    }
}

fn cause(action: Action, error: &anyhow::Error) -> Option<Cause> {
    if storage_failure::reason(error) == Some(Reason::Full) {
        return Some(Cause::DiskFull);
    }
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .find_map(|error| match error.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Some(Cause::DiskFull),
            ErrorKind::ReadOnlyFilesystem => Some(Cause::ReadOnly),
            ErrorKind::PermissionDenied => Some(Cause::NoPermission),
            // A file missing inside a folder that is there is another failure.
            ErrorKind::NotFound => action
                .path()
                .is_some_and(|path| matches!(path.try_exists(), Ok(false)))
                .then_some(Cause::Missing),
            ErrorKind::HostUnreachable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::NotConnected
            | ErrorKind::StaleNetworkFileHandle
            | ErrorKind::TimedOut => Some(Cause::NetworkAway),
            _ => error
                .raw_os_error()
                .is_some_and(network_away)
                .then_some(Cause::NetworkAway),
        })
}

/// Codes of a lost share that the standard library gives no kind.
fn network_away(code: i32) -> bool {
    if cfg!(windows) {
        // BAD_NETPATH, UNEXP_NET_ERR, NETNAME_DELETED, BAD_NET_NAME.
        matches!(code, 53 | 59 | 64 | 67)
    } else {
        // EHOSTDOWN.
        code == if cfg!(target_os = "macos") { 64 } else { 112 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;

    fn chain(error: impl Into<anyhow::Error>) -> anyhow::Error {
        Err::<(), _>(error.into())
            .context("Scan vault inventory /home/someone/Notes")
            .context("Prepare vault /home/someone/Notes")
            .unwrap_err()
    }

    #[test]
    fn the_line_leads_with_the_cause_and_the_details_keep_the_chain() {
        let here = tempfile::tempdir().unwrap();
        let gone = here.path().join("gone");
        for (kind, path, expected) in [
            (ErrorKind::StorageFull, here.path(), "the disk is full"),
            (ErrorKind::QuotaExceeded, here.path(), "the disk is full"),
            (
                ErrorKind::ReadOnlyFilesystem,
                here.path(),
                "the disk is read-only",
            ),
            (ErrorKind::PermissionDenied, here.path(), "no permission"),
            (ErrorKind::NotFound, &gone, "the folder is missing"),
            (
                ErrorKind::HostUnreachable,
                here.path(),
                "network folder offline",
            ),
            (
                ErrorKind::StaleNetworkFileHandle,
                here.path(),
                "network folder offline",
            ),
        ] {
            let error = chain(io::Error::from(kind));
            let failure = LoadFailure::new(Action::PrepareVault(Some(path)), &error);
            assert_eq!(
                failure.summary,
                format!("Can’t prepare this vault: {expected}"),
                "{kind:?}"
            );
            assert_eq!(failure.details, format!("{error:#}"), "{kind:?}");
        }
        let error = chain(io::Error::from(ErrorKind::NotFound));
        assert_eq!(
            LoadFailure::new(Action::OpenFile(Some(&gone)), &error).summary,
            "Can’t open this file: the file is missing"
        );
        let error = chain(io::Error::from(ErrorKind::StorageFull));
        assert_eq!(
            LoadFailure::new(Action::ReattachVault(here.path()), &error).summary,
            "Can’t re-attach this vault: the disk is full"
        );
    }

    #[test]
    fn a_missing_file_inside_the_vault_is_not_a_missing_vault() {
        let here = tempfile::tempdir().unwrap();
        let error = chain(io::Error::from(ErrorKind::NotFound));
        let failure = LoadFailure::new(Action::PrepareVault(Some(here.path())), &error);
        assert_eq!(failure.cause, None);
        assert_eq!(
            failure.summary,
            "Can’t prepare this vault: unexpected error"
        );
        // Words that only look like a known cause decide nothing.
        let error = chain(anyhow::anyhow!("No space left on device"));
        let failure = LoadFailure::new(Action::PrepareVault(None), &error);
        assert_eq!(failure.cause, None);
    }

    #[test]
    fn what_failed_is_named_by_what_was_opened() {
        let here = tempfile::tempdir().unwrap();
        let (dir, note) = (here.path(), here.path().join("note.md"));
        let of = |requested, vault, root, quick| {
            let error = chain(io::Error::from(ErrorKind::PermissionDenied));
            LoadFailure::new(Action::of(requested, vault, root, quick), &error).summary
        };
        let file = "Can’t open this file: no permission";
        let folder = "Can’t open this folder: no permission";
        let vault = "Can’t prepare this vault: no permission";
        assert_eq!(of(dir, None, None, true), folder);
        assert_eq!(of(&note, None, None, true), file);
        assert_eq!(of(&note, None, None, false), file, "a lone file");
        assert_eq!(of(&note, None, Some(dir), true), folder, "its siblings");
        assert_eq!(of(dir, None, None, false), vault);
        assert_eq!(of(&note, Some(dir), None, false), vault);
        assert_eq!(of(Path::new(""), None, None, false), vault);
    }

    #[test]
    fn any_other_failure_shows_no_inner_text() {
        for message in [
            "This vault is a read-only archive: /home/someone/My Notes",
            "path=/srv/notes is broken",
            "cannot list Private/diary.md",
        ] {
            let error = chain(anyhow::anyhow!(message));
            let failure = LoadFailure::new(Action::PrepareVault(None), &error);
            assert_eq!(
                failure.summary,
                "Can’t prepare this vault: unexpected error"
            );
            assert!(failure.details.ends_with(message), "{}", failure.details);
        }
    }
}
