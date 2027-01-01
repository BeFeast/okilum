//! GPUI-free, vault-free filesystem save and exclusive-publication primitives.
//!
//! Shared between the note editor save path (`okilum-core`) and the PDF output
//! writer (`okilum-pdf`, #3372).

#[cfg(unix)]
pub mod unix_files;
#[cfg(unix)]
pub mod unix_publish;
#[cfg(windows)]
pub mod windows_files;

/// The caller cancelled before the prepared replacement was published.
#[derive(Debug)]
pub struct ReplacementCancelled;

impl std::fmt::Display for ReplacementCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("replacement cancelled before publication")
    }
}

impl std::error::Error for ReplacementCancelled {}

#[cfg(any(unix, windows))]
fn check_replacement_cancel(
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), ReplacementCancelled> {
    use std::sync::atomic::Ordering;

    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(ReplacementCancelled);
    }
    Ok(())
}

/// The staged output changed after it was written and verified. Nothing
/// unverified is left at the public name; the changed file is retained.
#[derive(Debug)]
pub struct StagingChanged(pub String);

impl std::fmt::Display for StagingChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StagingChanged {}

/// The proposed bytes were published and verified at the public name, but its
/// permissions could not be confirmed to match the replaced file. This is not
/// an outside change: the caller must keep draft and recovery files, and may
/// treat the published bytes as its own (#4634).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublishedPermissionsUnconfirmed;

impl std::fmt::Display for PublishedPermissionsUnconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The replacement completed but exact source permissions could not be confirmed; retain draft and recovery files")
    }
}

impl std::error::Error for PublishedPermissionsUnconfirmed {}

#[cfg(unix)]
pub(crate) fn stderr_best_effort(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr().lock(), "{args}");
}
