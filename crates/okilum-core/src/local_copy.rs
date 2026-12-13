//! Local destination for a network vault's working copy (#3551, #2091).
//!
//! Before anything is copied, the person names a folder on this computer and
//! Okilum checks it. Destination validation is read-only. Explicit copy
//! consent invokes the staged operation, which checks the paths again.
//!
//! A destination is refused when it
//! - is not a full path, or names `..` below its existing part;
//! - is the vault itself, lies inside it, or contains it;
//! - is on a network share or a remote FUSE mount (SMB, NFS, sshfs, rclone),
//!   which would not be a local copy;
//! - is an existing file, or an existing folder that holds anything
//!   (it may contain the person's data, which the copy must not mix with).
//!
//! A missing folder is accepted when its nearest existing parent is a local
//! folder; the copy creates it. Symlinks are resolved through that parent, so
//! a link into the vault is recognised as the vault.

mod operation;
pub use operation::{create, create_with_mount_probe, Cancelled, Progress, VerifiedCopy};

use std::fmt;
use std::path::{Component, Path, PathBuf};

/// A destination that passed every check, as it will be shown for confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    /// The vault being copied, resolved.
    pub source: PathBuf,
    /// The folder the copy goes into, with existing parts resolved.
    pub path: PathBuf,
    /// The folder exists and is empty; otherwise the copy creates it.
    pub exists: bool,
}

/// Why a destination is refused. Each reason is shown to the person as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Empty,
    NotAbsolute,
    ParentReference,
    InsideSource,
    ContainsSource,
    RemoteMount,
    NotFolder(PathBuf),
    NotEmpty,
    Unreadable(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("Enter a folder on this computer."),
            Self::NotAbsolute => f.write_str("Enter a full path to a folder on this computer."),
            Self::ParentReference => f.write_str("Enter the path without \u{201c}..\u{201d}."),
            Self::InsideSource => {
                f.write_str("This folder is inside the network vault. Choose a folder outside it.")
            }
            Self::ContainsSource => {
                f.write_str("This folder contains the network vault. Choose another folder.")
            }
            Self::RemoteMount => f.write_str(
                "This folder is on a network or remote mount. Choose a folder on this computer.",
            ),
            Self::NotFolder(path) => write!(
                f,
                "{} is a file, not a folder.",
                crate::vault::display_path(path)
            ),
            Self::NotEmpty => f.write_str(
                "This folder is not empty and may hold your files. Choose an empty or new folder.",
            ),
            Self::Unreadable(error) => write!(f, "This folder cannot be checked: {error}"),
        }
    }
}

impl std::error::Error for Refusal {}

/// Files an operating system leaves in any folder it has shown. A folder
/// holding only these is treated as empty.
const SYSTEM_LITTER: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

fn is_local_litter(name: &std::ffi::OsStr) -> bool {
    SYSTEM_LITTER.iter().any(|litter| name == *litter)
}

fn is_remote(path: &Path) -> bool {
    crate::watch::is_network_root(path) || crate::watch::is_remote_fuse_root(path)
}

/// Check `destination` for a working copy of the vault at `source`, with the
/// platform's own network and remote FUSE detection.
pub fn check(source: &Path, destination: &Path) -> Result<Destination, Refusal> {
    check_with(source, destination, &is_remote)
}

/// [`check`] with the remote-mount probe supplied, so the rule can be tested
/// without a real network share. `remote` receives an existing folder.
pub fn check_with(
    source: &Path,
    destination: &Path,
    remote: &dyn Fn(&Path) -> bool,
) -> Result<Destination, Refusal> {
    check_ignoring_stage(source, destination, remote, None)
}

fn check_ignoring_stage(
    source: &Path,
    destination: &Path,
    remote: &dyn Fn(&Path) -> bool,
    staging_name: Option<&std::ffi::OsStr>,
) -> Result<Destination, Refusal> {
    if destination.as_os_str().is_empty() {
        return Err(Refusal::Empty);
    }
    if !destination.is_absolute() {
        return Err(Refusal::NotAbsolute);
    }
    let source = source
        .canonicalize()
        .map_err(|error| Refusal::Unreadable(error.to_string()))?;

    // The nearest part of the path that exists, resolved; the rest is what
    // the copy would create.
    let mut existing = destination.to_path_buf();
    let mut missing = Vec::new();
    let resolved = loop {
        match existing.canonicalize() {
            Ok(resolved) => break resolved,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                // A missing folder cannot be resolved, so `..` after it is ambiguous.
                if matches!(
                    existing.components().next_back(),
                    Some(Component::ParentDir)
                ) {
                    return Err(Refusal::ParentReference);
                }
                let Some(name) = existing.file_name() else {
                    return Err(Refusal::Unreadable(error.to_string()));
                };
                missing.push(name.to_owned());
                if !existing.pop() {
                    return Err(Refusal::Unreadable(error.to_string()));
                }
            }
            Err(error) => return Err(Refusal::Unreadable(error.to_string())),
        }
    };
    if !resolved.is_dir() {
        return Err(Refusal::NotFolder(resolved));
    }
    let mut path = resolved.clone();
    path.extend(missing.iter().rev());

    if path.starts_with(&source) {
        return Err(Refusal::InsideSource);
    }
    if source.starts_with(&path) {
        return Err(Refusal::ContainsSource);
    }
    if remote(&resolved) {
        return Err(Refusal::RemoteMount);
    }
    let exists = missing.is_empty();
    if exists {
        let entries =
            std::fs::read_dir(&path).map_err(|error| Refusal::Unreadable(error.to_string()))?;
        for entry in entries {
            let entry = entry.map_err(|error| Refusal::Unreadable(error.to_string()))?;
            let name = entry.file_name();
            if staging_name != Some(name.as_os_str()) && !is_local_litter(&name) {
                return Err(Refusal::NotEmpty);
            }
        }
    }
    Ok(Destination {
        source,
        path,
        exists,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(_: &Path) -> bool {
        false
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        vault: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let vault = root.join("share").join("Vault");
        std::fs::create_dir_all(vault.join("Notes")).unwrap();
        std::fs::write(vault.join("Notes/a.md"), "# A").unwrap();
        Fixture {
            _dir: dir,
            root,
            vault,
        }
    }

    #[test]
    fn a_new_folder_beside_the_vault_is_accepted_and_nothing_is_created() {
        let f = fixture();
        let target = f.root.join("local").join("Vault copy");
        let checked = check_with(&f.vault, &target, &local).unwrap();
        assert_eq!(checked.source, f.vault);
        assert_eq!(checked.path, target);
        assert!(!checked.exists);
        assert!(!f.root.join("local").exists(), "checking is read-only");
    }

    #[test]
    fn an_empty_folder_or_one_with_only_system_litter_is_accepted() {
        let f = fixture();
        let target = f.root.join("empty");
        std::fs::create_dir(&target).unwrap();
        assert!(check_with(&f.vault, &target, &local).unwrap().exists);
        std::fs::write(target.join(".DS_Store"), b"x").unwrap();
        assert!(check_with(&f.vault, &target, &local).is_ok());
    }

    #[test]
    fn paths_inside_or_around_the_source_are_refused() {
        let f = fixture();
        for inside in [
            f.vault.clone(),
            f.vault.join("Notes"),
            f.vault.join("New copy"),
            f.vault.join("Notes").join("deep").join("copy"),
        ] {
            assert_eq!(
                check_with(&f.vault, &inside, &local),
                Err(Refusal::InsideSource),
                "{}",
                inside.display()
            );
        }
        // The parent already holds the vault, so it is never empty either;
        // containment is the more precise reason.
        assert_eq!(
            check_with(&f.vault, &f.root.join("share"), &local),
            Err(Refusal::ContainsSource)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_into_the_source_is_the_source() {
        let f = fixture();
        let link = f.root.join("shortcut");
        std::os::unix::fs::symlink(&f.vault, &link).unwrap();
        assert_eq!(
            check_with(&f.vault, &link.join("copy"), &local),
            Err(Refusal::InsideSource)
        );
    }

    #[test]
    fn a_remote_mount_is_refused_even_for_a_folder_still_to_be_created() {
        let f = fixture();
        let mount = f.root.join("mnt-remote");
        std::fs::create_dir(&mount).unwrap();
        let remote = |path: &Path| path.starts_with(&mount);
        assert_eq!(
            check_with(&f.vault, &mount.join("new").join("copy"), &remote),
            Err(Refusal::RemoteMount)
        );
        assert_eq!(
            check_with(&f.vault, &mount, &remote),
            Err(Refusal::RemoteMount)
        );
        assert!(check_with(&f.vault, &f.root.join("local-copy"), &remote).is_ok());
    }

    #[test]
    fn a_folder_with_user_data_or_a_file_is_refused() {
        let f = fixture();
        let target = f.root.join("documents");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join(".hidden-note.md"), "mine").unwrap();
        assert_eq!(
            check_with(&f.vault, &target, &local),
            Err(Refusal::NotEmpty)
        );
        let file = f.root.join("file.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(matches!(
            check_with(&f.vault, &file, &local),
            Err(Refusal::NotFolder(_))
        ));
        assert!(matches!(
            check_with(&f.vault, &file.join("copy"), &local),
            Err(Refusal::NotFolder(_))
        ));
    }

    #[test]
    fn relative_empty_and_unresolvable_parent_paths_are_refused() {
        let f = fixture();
        assert_eq!(
            check_with(&f.vault, Path::new(""), &local),
            Err(Refusal::Empty)
        );
        assert_eq!(
            check_with(&f.vault, Path::new("copy"), &local),
            Err(Refusal::NotAbsolute)
        );
        assert_eq!(
            check_with(
                &f.vault,
                &f.root.join("missing").join("..").join("copy"),
                &local
            ),
            Err(Refusal::ParentReference)
        );
        // `..` inside the existing part resolves like the shell would.
        let existing = f.root.join("share").join("..").join("fresh");
        assert_eq!(
            check_with(&f.vault, &existing, &local).unwrap().path,
            f.root.join("fresh")
        );
    }
}
