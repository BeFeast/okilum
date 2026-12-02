//! Path forms used for retention and ownership checks.

use std::path::{Path, PathBuf};

/// `path` resolved without following its final component, plus the folder
/// it leads to when it is a link; `None` when either cannot be resolved.
pub fn resolved_forms(path: &Path) -> Option<Vec<PathBuf>> {
    let mut forms = vec![resolve_final(path).ok()?];
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        forms.push(std::fs::canonicalize(path).ok()?);
    }
    Some(forms)
}

/// Canonical form for comparison: the nearest existing ancestor is resolved
/// (symlinks and junctions, 8.3 names expanded, case as stored), missing
/// components are appended, and the final component itself is never
/// followed: an existing final directory or file is resolved too, a final
/// symlink or junction is not. Any error other than "missing" fails.
pub fn resolve_final(path: &Path) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};
    let invalid = || {
        Error::new(
            ErrorKind::InvalidInput,
            "not an absolute path with a final name",
        )
    };
    if !path.is_absolute() {
        return Err(invalid());
    }
    let name = path.file_name().ok_or_else(invalid)?;
    match std::fs::symlink_metadata(path) {
        // Not a link: resolving it changes only its spelling (case, 8.3).
        Ok(metadata) if !metadata.file_type().is_symlink() => {
            return std::fs::canonicalize(path);
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut existing = path.parent().ok_or_else(invalid)?;
    let mut missing = Vec::new();
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                missing.push(existing.file_name().ok_or_else(invalid)?);
                existing = existing.parent().ok_or_else(invalid)?;
            }
            Err(error) => return Err(error),
        }
    }
    let mut resolved = std::fs::canonicalize(existing)?;
    for component in missing.iter().rev() {
        resolved.push(component);
    }
    resolved.push(name);
    Ok(resolved)
}

/// Whether `path` is `root` or below it. NTFS paths are case-insensitive, so
/// a recorded vault that differs from the app root only in case still counts.
pub fn inside(path: &Path, root: &Path, ignore_case: bool) -> bool {
    if !ignore_case {
        return path.starts_with(root);
    }
    let lower = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    lower(path).starts_with(&lower(root))
}
