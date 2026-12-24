//! The status line of a vault or file that did not load (#4244): the cause
//! first, in plain words, because the line is cut at the header's width. The
//! whole technical chain stays one hover away.
use crate::storage_failure::{self, Reason};
use std::io::{self, ErrorKind};
use std::path::Path;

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
}

impl<'a> Action<'a> {
    fn path(self) -> Option<&'a Path> {
        match self {
            Self::PrepareVault(path) | Self::OpenFile(path) => path,
            Self::ReattachVault(path) => Some(path),
        }
    }

    fn refused(self) -> &'static str {
        match self {
            Self::PrepareVault(_) => "Can’t prepare this vault",
            Self::ReattachVault(_) => "Can’t re-attach this vault",
            Self::OpenFile(_) => "Can’t open this file",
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
            Some(Cause::NetworkAway) => format!("{what}: the network folder is unavailable"),
            None => innermost(error).unwrap_or_else(|| what.into()),
        };
        Self {
            summary,
            details: okilum_core::vault::display_error(&format!("{error:#}")),
            cause,
        }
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

/// The deepest message, up to the first path and without the error number.
fn innermost(error: &anyhow::Error) -> Option<String> {
    let message = okilum_core::vault::display_error(&error.root_cause().to_string());
    let message = message.lines().next().unwrap_or_default();
    let message = message
        .find(" (os error ")
        .map_or(message, |number| &message[..number]);
    let message = path_start(message).map_or(message, |path| &message[..path]);
    let message = message.trim_end_matches(|c: char| c.is_whitespace() || ":\"'`(“‘".contains(c));
    (!message.is_empty()).then(|| message.to_owned())
}

/// Where an absolute path begins: `/x`, `\\server` or `C:\`.
fn path_start(message: &str) -> Option<usize> {
    let mut previous = ' ';
    for (at, c) in message.char_indices() {
        if previous.is_whitespace() || "\"'`(“‘".contains(previous) {
            let rest = &message.as_bytes()[at..];
            let absolute = match rest {
                [b'/', next, ..] => !next.is_ascii_whitespace(),
                [b'\\', b'\\', ..] => true,
                [letter, b':', b'/' | b'\\', ..] => letter.is_ascii_alphabetic(),
                _ => false,
            };
            if absolute {
                return Some(at);
            }
        }
        previous = c;
    }
    None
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
                "the network folder is unavailable",
            ),
            (
                ErrorKind::StaleNetworkFileHandle,
                here.path(),
                "the network folder is unavailable",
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
        assert_eq!(failure.summary, "entity not found");
        // Words that only look like a known cause decide nothing.
        let error = chain(anyhow::anyhow!("No space left on device"));
        let failure = LoadFailure::new(Action::PrepareVault(None), &error);
        assert_eq!(failure.cause, None);
    }

    #[test]
    fn any_other_failure_starts_with_the_innermost_message_and_shows_no_path() {
        let line = |error: anyhow::Error| {
            LoadFailure::new(Action::PrepareVault(None), &chain(error)).summary
        };
        assert_eq!(
            line(anyhow::anyhow!("Unsupported local writer authority")),
            "Unsupported local writer authority"
        );
        #[cfg(unix)]
        assert_eq!(
            line(io::Error::from_raw_os_error(5).into()),
            "Input/output error"
        );
        for (message, expected) in [
            (
                "This vault is a read-only archive: /home/someone/My Notes",
                "This vault is a read-only archive",
            ),
            ("cannot list \"/srv/notes\"", "cannot list"),
            (r"cannot list C:\Users\someone", "cannot list"),
            (r"cannot list \\server\share", "cannot list"),
            ("/srv/notes: gone", "Can’t prepare this vault"),
            ("read/write or 1 / 2", "read/write or 1 / 2"),
        ] {
            assert_eq!(line(anyhow::anyhow!(message)), expected);
        }
    }
}
