//! Validated, local-only open requests, extracted from the app crate's
//! `reader_open.rs` (epic #3241). Validation never creates files.
use anyhow::{bail, Context as _, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Resolve the requested path while preserving the name of a vault file link.
pub fn resolve_requested_path(path: &Path, root: Option<&Path>) -> std::io::Result<PathBuf> {
    if let Some(link) = root.and_then(|root| okilum_core::note_symlink::vault_link_path(root, path))
    {
        return Ok(link);
    }
    okilum_core::vault::canonical_root(path)
}

pub fn enclosing_link_vault(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let parent = path.parent()?;
    if !okilum_core::note_symlink::is_vault_symlink_note_path(path) {
        return None;
    }
    roots
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
        .cloned()
        .or_else(|| okilum_core::vault_descriptor::find_enclosing_marked_vault(parent, roots))
        .filter(|root| okilum_core::note_symlink::vault_link_path(root, path).is_some())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenIntent {
    pub root: PathBuf,
    pub single_file: bool,
    pub note: Option<String>,
    /// Only an explicit open may create a note; validation itself stays read-only.
    pub created_note: bool,
}

impl OpenIntent {
    pub fn validate(
        path: &Path,
        explicit_root: Option<&Path>,
        reusable_root: Option<&Path>,
    ) -> Result<Self> {
        Self::validate_inner(path, explicit_root, reusable_root, true)
    }

    /// A validated snapshot supplies the bytes; still check current path identity
    /// and containment, without hydrating a cloud-backed primary document.
    pub fn validate_cached(
        path: &Path,
        explicit_root: Option<&Path>,
        reusable_root: Option<&Path>,
    ) -> Result<Self> {
        Self::validate_inner(path, explicit_root, reusable_root, false)
    }

    fn validate_inner(
        path: &Path,
        explicit_root: Option<&Path>,
        reusable_root: Option<&Path>,
        read_primary: bool,
    ) -> Result<Self> {
        let path = resolve_requested_path(path, explicit_root.or(reusable_root))
            .context("The requested path is missing or inaccessible")?;
        let explicit_root = explicit_root
            .map(|root| {
                let root = okilum_core::vault::canonical_root(root)
                    .context("The selected root is inaccessible")?;
                if !root.is_dir() {
                    bail!("The selected root must be a directory");
                }
                if !path.starts_with(&root) {
                    bail!("The requested path is outside the selected root");
                }
                Ok(root)
            })
            .transpose()?;
        if path.is_dir() {
            std::fs::read_dir(&path).context("The requested directory cannot be read")?;
            if explicit_root.as_ref().is_some_and(|root| root != &path) {
                bail!("A folder and a different explicit root are contradictory");
            }
            return Ok(Self {
                root: path,
                single_file: false,
                note: None,
                created_note: false,
            });
        }
        let log = okilum_core::log::is_log_path(&path);
        let plain = crate::reader_delimited::previewable(&path.to_string_lossy());
        let markdown = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        // Inside an explicitly chosen vault any file opens as it would from the file
        // tree (PDF, image, archive…); a lone file still has to be a document kind.
        let in_vault = explicit_root.is_some();
        let linked = okilum_core::note_symlink::is_vault_symlink_note_path(&path);
        if !(linked || path.is_file()) || !(log || plain || markdown || in_vault) {
            bail!("Choose a local Markdown, CSV, TSV, text, code or log file, or a folder");
        }
        // Fail before constructing a Reader rather than falling back to its first note.
        // Damaged Markdown is displayable read-only; encoding is not an admission gate.
        if read_primary && !linked && (log || plain || !markdown) {
            std::fs::File::open(&path).context("The file cannot be read")?;
        } else if read_primary && !linked {
            let root = explicit_root
                .as_deref()
                .or(reusable_root)
                .filter(|root| path.starts_with(root))
                .or_else(|| path.parent())
                .context("The document has no containing directory")?;
            okilum_core::vault::read_note_source_bytes(root, &path)
                .context("The Markdown file cannot be read")?;
        }
        let parent = path
            .parent()
            .context("The document has no containing directory")?;
        let reusable = reusable_root
            .and_then(|root| okilum_core::vault::canonical_root(root).ok())
            .filter(|root| root.is_dir() && path.starts_with(root));
        let single_file = explicit_root.is_none() && reusable.is_none();
        let root = explicit_root
            .or(reusable)
            .unwrap_or_else(|| parent.to_path_buf());
        let relative = path.strip_prefix(&root)?;
        relative
            .to_str()
            .context("The document path is not valid UTF-8")?;
        let note = okilum_core::vault::note_path(relative);
        Ok(Self {
            single_file,
            root,
            note: Some(note),
            created_note: false,
        })
    }

    /// The caller provides the OS application cache base, never the document root.
    pub fn cache_path(&self, cache_base: &Path) -> PathBuf {
        let digest = Sha256::digest(self.root.as_os_str().as_encoded_bytes());
        cache_base
            .join("okilum")
            .join("reader")
            .join(format!("{digest:x}"))
    }
}
