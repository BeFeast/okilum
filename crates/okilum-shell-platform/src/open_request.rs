//! What an open request names, and the words for one that failed (epic #3241).
use crate::path_resolution::MissingParent;
use anyhow::{bail, Context as _, Result};
use okilum_shell_kit::reader_history::ReadingHistory;
use std::path::{Path, PathBuf};

/// `value` starts with `scheme` (case-insensitive) and has more after it.
/// `get` keeps a multi-byte first character from panicking the slice.
pub fn has_scheme(value: &str, scheme: &str) -> bool {
    value.len() > scheme.len()
        && value
            .get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
}

pub fn file_url_path(value: &str) -> Result<PathBuf> {
    let url = url::Url::parse(value).context("Invalid file-open URL")?;
    if url.scheme() != "file"
        || url.query().is_some()
        || url.fragment().is_some()
        || url
            .host_str()
            .is_some_and(|host| host != "localhost" && !host.is_empty())
    {
        bail!("Only local file URLs without query or fragment can be opened");
    }
    url.to_file_path()
        .map_err(|_| anyhow::anyhow!("The file-open URL is not a local path"))
}

/// Vaults the user already has: open vault windows and full vaults in the
/// reading history (quick-viewer folders are not vaults). Opening one of these
/// folders opens the vault again instead of a folder view (#3098).
pub fn is_known_vault(folder: &Path, open_vaults: &[PathBuf], state: Option<&Path>) -> bool {
    let same =
        |root: &PathBuf| root == folder || root.canonicalize().ok().as_deref() == Some(folder);
    open_vaults.iter().any(same)
        || state
            .and_then(|state| ReadingHistory::known_vault_roots(state).ok())
            .is_some_and(|roots| roots.iter().any(same))
}

/// The open-failure text: plain words for the common OS errors, otherwise
/// the outermost, human-written context. The full chain stays in stderr.
pub fn open_error_text(error: &anyhow::Error) -> String {
    if let Some(parent) = error.downcast_ref::<MissingParent>() {
        return parent.to_string();
    }
    use std::io::ErrorKind;
    let io = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>());
    match io.map(std::io::Error::kind) {
        Some(ErrorKind::PermissionDenied) => {
            "Okilum doesn’t have permission to open this file or folder. Check its \
             permissions, then try again."
                .into()
        }
        Some(ErrorKind::NotFound) => "This file or folder no longer exists. It may have \
                                      been moved, renamed or deleted."
            .into(),
        // `downcast_ref` looks through context, so inspect only the outermost layer.
        Some(_)
            if error
                .chain()
                .next()
                .is_some_and(|e| e.downcast_ref::<std::io::Error>().is_some()) =>
        {
            "This file or folder couldn’t be opened.".into()
        }
        _ => error.to_string(),
    }
}
