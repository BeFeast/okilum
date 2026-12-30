//! Checked access to documents inside a vault.
use std::path::{Path, PathBuf};

/// Canonicalize `rel` under `root` and ensure it stays within the vault root.
pub fn checked_path(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    let root = root.canonicalize()?;
    let path = root.join(rel).canonicalize()?;
    anyhow::ensure!(
        path.starts_with(&root),
        okilum_core::note_symlink::OUTSIDE_UNAVAILABLE
    );
    Ok(path)
}
