//! Explicit OS/CLI paths may create a missing Markdown file. Core logic lives
//! in `okilum_shell_platform::path_resolution` (epic #3241).
use anyhow::Result;
pub(super) use okilum_shell_platform::path_resolution::MissingParent;
#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn resolve_explicit_path(
    path: &Path,
    explicit_root: Option<&Path>,
) -> Result<(PathBuf, bool)> {
    okilum_shell_platform::path_resolution::resolve_explicit_path(path, explicit_root, |p, r| {
        Ok(super::resolve_requested_path(p, r)?)
    })
}

#[cfg(test)]
mod tests;
