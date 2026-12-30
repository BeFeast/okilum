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

/// Explicit OS/CLI paths may create a missing Markdown file. Pure validation,
/// history restoration and derived-cache probing never call this operation.
#[derive(Debug)]
pub struct MissingParent(pub PathBuf);

impl std::fmt::Display for MissingParent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The containing folder {} does not exist.",
            okilum_core::vault::display_path(&self.0)
        )
    }
}

impl std::error::Error for MissingParent {}

pub fn resolve_explicit_path(
    path: &Path,
    explicit_root: Option<&Path>,
    resolve_requested_path: impl Fn(&Path, Option<&Path>) -> anyhow::Result<PathBuf>,
) -> anyhow::Result<(PathBuf, bool)> {
    use anyhow::{bail, Context as _};
    use std::{fs, io};

    if let Some(link) =
        explicit_root.and_then(|root| okilum_core::note_symlink::vault_link_path(root, path))
    {
        return Ok((link, false));
    }
    // A logical iCloud note can already exist as a placeholder. Hydrate that
    // identity before deciding it is missing; never replace it with an empty file.
    #[cfg(target_os = "macos")]
    let materialized = crate::reader_icloud::materialize(path, || Ok(()))?;
    #[cfg(target_os = "macos")]
    let path = materialized.as_path();
    let missing = match fs::symlink_metadata(path) {
        Ok(_) => false,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => return Err(error).context("The requested path cannot be inspected"),
    };
    let markdown = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    if !missing || !markdown {
        return Ok((
            resolve_requested_path(path, explicit_root)
                .context("The requested path is missing or inaccessible")?,
            false,
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = okilum_core::vault::canonical_root(parent).map_err(|error| {
        let kind = error.kind();
        let error = anyhow::Error::from(error);
        if kind == io::ErrorKind::NotFound {
            error.context(MissingParent(parent.to_path_buf()))
        } else {
            error.context(format!(
                "The containing folder {} cannot be opened",
                okilum_core::vault::display_path(parent)
            ))
        }
    })?;
    if !parent.is_dir() {
        bail!(
            "The containing path {} is not a folder",
            okilum_core::vault::display_path(&parent)
        );
    }
    if let Some(root) = explicit_root {
        let root = okilum_core::vault::canonical_root(root)
            .context("The selected root is inaccessible")?;
        if !root.is_dir() || !parent.starts_with(&root) {
            bail!("The requested path is outside the selected root");
        }
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("The document path is not valid UTF-8")?;
    let destination = parent.join(name);
    let _root = explicit_root
        .map(okilum_write_authority::operation)
        .transpose()?;
    let _admission = okilum_write_authority::operation_for_directory(&parent)?;
    let created = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&destination)
    {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error).context("The new Markdown file could not be created"),
    };
    Ok((
        resolve_requested_path(&destination, explicit_root)?,
        created,
    ))
}
