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

#[cfg(unix)]
pub(crate) fn stderr_best_effort(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr().lock(), "{args}");
}
