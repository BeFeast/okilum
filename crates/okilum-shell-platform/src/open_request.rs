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

/// Prefix the Finder Service puts on its folder URL so the shared open queue
/// can tell «Open in Okilum as Vault» from an ordinary folder open (#3098).
/// No OS route delivers this scheme; at most it opens a folder as a vault,
/// which the user can always do.
pub const VAULT_URL_PREFIX: &str = "okilum-open-as-vault+";

/// Prefix the Finder Service puts on its file URL so the shared open queue
/// can tell «Open in Okilum as Single File» from an ordinary file open (#3264).
pub const SINGLE_FILE_URL_PREFIX: &str = "okilum-open-as-single-file+";

/// The target named by an OS URL event or a Finder Service.
#[derive(Debug, PartialEq, Eq)]
pub enum UrlTarget<'a> {
    Link(&'a str),
    Vault(PathBuf),
    SingleFile(PathBuf),
    Path(PathBuf),
}

impl<'a> UrlTarget<'a> {
    pub fn parse(url: &'a str) -> Result<Self> {
        if has_scheme(url, "okilum:") {
            Ok(Self::Link(url))
        } else if let Some(url) = url.strip_prefix(VAULT_URL_PREFIX) {
            Ok(Self::Vault(file_url_path(url)?))
        } else if let Some(url) = url.strip_prefix(SINGLE_FILE_URL_PREFIX) {
            Ok(Self::SingleFile(file_url_path(url)?))
        } else {
            Ok(Self::Path(file_url_path(url)?))
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_target_preserves_finder_modes_and_rejects_nonlocal_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a note.md");
        let file = url::Url::from_file_path(&path).unwrap();
        assert_eq!(
            UrlTarget::parse(file.as_str()).unwrap(),
            UrlTarget::Path(path.clone())
        );
        assert_eq!(
            UrlTarget::parse(&format!("{VAULT_URL_PREFIX}{file}")).unwrap(),
            UrlTarget::Vault(path.clone())
        );
        assert_eq!(
            UrlTarget::parse(&format!("{SINGLE_FILE_URL_PREFIX}{file}")).unwrap(),
            UrlTarget::SingleFile(path)
        );
        let link = "OKILUM://dashboard";
        assert_eq!(UrlTarget::parse(link).unwrap(), UrlTarget::Link(link));
        assert!(UrlTarget::parse("file://remote/note.md").is_err());
    }
}
