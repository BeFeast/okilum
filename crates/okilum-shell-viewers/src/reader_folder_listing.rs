//! Entries that report what could not be read while opening the Reader.
use std::path::Path;

pub use okilum_shell_platform::reader_folder_listing::quick_vault;

pub fn preparation_warning(
    path: &Path,
    operation: &'static str,
    error: &anyhow::Error,
) -> okilum_core::vault::UnreadableEntry {
    okilum_core::vault::UnreadableEntry {
        path: path.to_path_buf(),
        operation,
        error: okilum_core::vault::display_error(&format!("{error:#}")),
    }
}
