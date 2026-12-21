//! Explicit OS/CLI paths may create a missing Markdown file. Core logic lives
//! in `okilum_shell_platform::path_resolution` (epic #3241).
use anyhow::Result;
pub(super) use okilum_shell_platform::path_resolution::MissingParent;
use std::path::{Path, PathBuf};

pub(crate) fn resolve_explicit_path(
    path: &Path,
    explicit_root: Option<&Path>,
) -> Result<(PathBuf, bool)> {
    okilum_shell_platform::path_resolution::resolve_explicit_path(path, explicit_root, |p, r| {
        Ok(super::resolve_requested_path(p, r)?)
    })
}

/// Entry points for `tests/reader.rs` (`reader_open`) (#4001, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
