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

#[cfg(unix)]
pub(crate) fn stderr_best_effort(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr().lock(), "{args}");
}
