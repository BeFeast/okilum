//! Copies into a private local staging directory. Source reads and cancellation
//! finish before publishing anything at the destination.

use super::{check_ignoring_stage, is_local_litter, is_remote, Destination};
use anyhow::{bail, ensure, Context, Result};
use okilum_write_authority::FolderIdentity;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, AtomicU8, Ordering},
};

const COPYING: u8 = 0;
const CANCELLED: u8 = 1;
const PUBLISHING: u8 = 2;

#[derive(Default)]
pub struct Progress {
    phase: AtomicU8,
    files: AtomicU64,
    bytes: AtomicU64,
}

impl Progress {
    /// A cancellation that wins this race prevents publication.
    pub fn cancel(&self) {
        let _ =
            self.phase
                .compare_exchange(COPYING, CANCELLED, Ordering::AcqRel, Ordering::Acquire);
    }

    pub fn is_cancelling(&self) -> bool {
        self.phase.load(Ordering::Acquire) == CANCELLED
    }

    pub fn is_publishing(&self) -> bool {
        self.phase.load(Ordering::Acquire) == PUBLISHING
    }

    pub fn copied(&self) -> (u64, u64) {
        (
            self.files.load(Ordering::Relaxed),
            self.bytes.load(Ordering::Relaxed),
        )
    }

    fn check_cancel(&self) -> Result<()> {
        if self.is_cancelling() {
            return Err(Cancelled.into());
        }
        Ok(())
    }

    fn begin_publishing(&self) -> Result<()> {
        self.phase
            .compare_exchange(COPYING, PUBLISHING, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Cancelled.into())
    }
}

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Copy cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// The directory published by this copy, and the link identity it carried.
/// Checking the receipt only needs the local disk.
#[derive(Clone, Debug)]
pub struct VerifiedCopy {
    path: PathBuf,
    folder: FolderIdentity,
    link_identity: Option<[u8; 32]>,
}

impl VerifiedCopy {
    pub fn verify(&self) -> Result<PathBuf> {
        self.verify_with_mount_probe(&is_remote)
    }

    pub fn verify_with_mount_probe(&self, remote: &dyn Fn(&Path) -> bool) -> Result<PathBuf> {
        ensure!(
            !remote(&self.path),
            "The copy is no longer on a local drive."
        );
        let directory = PublishDirectory::open(&self.path)
            .context("Cannot open the local copy. Check that its folder is still available.")?;
        ensure!(
            directory.identity()? == self.folder,
            "This folder is no longer the one Okilum copied."
        );
        ensure!(
            link_identity(&self.path)? == self.link_identity,
            "The local copy's vault identity changed."
        );
        directory.validate(&self.path)?;
        Ok(self.path.clone())
    }
}

fn link_identity(root: &Path) -> Result<Option<[u8; 32]>> {
    let relative = Path::new(crate::vault_link_identity::FILE);
    let path = root.join(relative);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_dir() => Ok(None),
        Ok(_) => {
            crate::vault_mutation::validate_directories(root, Path::new(".okilum"), false)?;
            let file = open_regular(&path)?;
            let size = file.metadata()?.len();
            Ok(Some(crate::change_detection::hash_reader(file, size)?))
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).context("Cannot check the copy's vault identity"),
    }
}

/// Copy the reviewed paths. Re-check both paths and the destination's vacancy
/// before staging and again before publishing.
pub fn create(reviewed: &Destination, progress: &Progress) -> Result<VerifiedCopy> {
    create_with(reviewed, progress, &is_remote, || {})
}

/// Use the same mount probe for the review and copy (the GUI rig supplies a
/// synthetic share). The probe returns true for a remote directory.
pub fn create_with_mount_probe(
    reviewed: &Destination,
    progress: &Progress,
    remote: &dyn Fn(&Path) -> bool,
) -> Result<VerifiedCopy> {
    create_with(reviewed, progress, remote, || {})
}

fn recheck(
    reviewed: &Destination,
    remote: &dyn Fn(&Path) -> bool,
    staging_name: Option<&OsStr>,
) -> Result<()> {
    let checked = check_ignoring_stage(&reviewed.source, &reviewed.path, remote, staging_name)?;
    ensure!(
        checked == *reviewed,
        "The source or destination changed. Review the folder again."
    );
    ensure!(
        fs::symlink_metadata(&checked.source)?.is_dir(),
        "The source vault is no longer a folder."
    );
    Ok(())
}

fn create_with(
    reviewed: &Destination,
    progress: &Progress,
    remote: &dyn Fn(&Path) -> bool,
    mut after_file: impl FnMut(),
) -> Result<VerifiedCopy> {
    progress.check_cancel()?;
    recheck(reviewed, remote, None)?;
    let source_was_remote = remote(&reviewed.source);
    #[cfg(unix)]
    let source_dir = okilum_safe_write::unix_files::Directory::open(&reviewed.source)?;
    let anchor = reviewed
        .path
        .ancestors()
        .find(|path| path.is_dir())
        .context("The destination drive is unavailable.")?;
    let missing = reviewed.path.strip_prefix(anchor)?;
    ensure!(
        missing.as_os_str().is_empty() == reviewed.exists,
        "The destination changed. Review the folder again."
    );
    let anchor_dir = PublishDirectory::open(anchor)?;
    recheck(reviewed, remote, None)?;
    anchor_dir.validate(anchor)?;
    let stage = tempfile::Builder::new()
        .prefix(".okilum-working-copy-")
        .tempdir_in(anchor)
        .context("Cannot prepare a temporary folder for the copy")?;
    // With a new destination, stage the entire missing suffix. Its first
    // component becomes visible in one exclusive rename.
    let tree = stage.path().join("tree");
    let contents = tree.join(missing);
    let staged_name = if reviewed.exists {
        stage.path().file_name()
    } else {
        None
    };

    let result = (|| {
        create_copy_directory(&contents, true)?;
        let mut buffer = vec![0; 256 * 1024];
        let entries = walkdir::WalkDir::new(&reviewed.source)
            .follow_root_links(false)
            .min_depth(1)
            .into_iter()
            .filter_entry(|entry| {
                !is_local_litter(entry.file_name())
                    && !(entry.depth() == 1
                        && [".okilum-index", ".stfolder", ".stversions"]
                            .iter()
                            .any(|name| entry.file_name() == *name))
            });
        for entry in entries {
            progress.check_cancel()?;
            let entry = entry.context("Cannot read the source vault")?;
            let relative = entry.path().strip_prefix(&reviewed.source)?;
            let output = contents.join(relative);
            let kind = entry.file_type();
            if kind.is_dir() {
                crate::vault_mutation::validate_directories(&reviewed.source, relative, false)?;
                create_copy_directory(&output, false)?;
            } else if kind.is_file() {
                crate::vault_mutation::validate_directories(
                    &reviewed.source,
                    relative.parent().context("Missing source parent")?,
                    false,
                )?;
                copy_file(entry.path(), &output, progress, &mut buffer).with_context(|| {
                    format!("Cannot copy {}", crate::vault::display_path(relative))
                })?;
                after_file();
            } else {
                bail!(
                    "The source entry {} is a link or special file. A working copy requires regular files and folders.",
                    crate::vault::display_path(relative)
                );
            }
        }

        progress.check_cancel()?;
        recheck(reviewed, remote, staged_name)?;
        ensure!(
            !source_was_remote || remote(&reviewed.source),
            "The source vault disconnected. Reconnect it, then retry."
        );
        #[cfg(unix)]
        source_dir
            .validate(&reviewed.source)
            .context("The source vault changed or disconnected. Reconnect it, then retry.")?;
        anchor_dir.validate(anchor)?;
        let verified = VerifiedCopy {
            path: reviewed.path.clone(),
            folder: if reviewed.exists {
                anchor_dir.identity()?
            } else {
                PublishDirectory::open(&contents)?.identity()?
            },
            link_identity: link_identity(&contents)?,
        };
        progress.begin_publishing()?;
        if reviewed.exists {
            publish_into_existing(&contents, &anchor_dir)?;
        } else {
            let first = missing.components().next().context("Missing copy folder")?;
            let stage_tree = PublishDirectory::open(&tree)?;
            stage_tree
                .rename(first.as_os_str(), &anchor_dir)
                .context("Cannot publish the copy at the destination")?;
        }
        Ok(verified)
    })();

    let staging_path = stage.path().to_owned();
    let cleanup = match anchor_dir.validate(anchor) {
        Ok(()) => stage.close().map_err(anyhow::Error::from),
        Err(error) => {
            // Recursive cleanup by path is unsafe once its parent has changed.
            let _ = stage.keep();
            Err(error)
        }
    };
    match cleanup {
        Ok(()) => result,
        Err(error) => {
            let path = crate::vault::display_path(&staging_path);
            match result {
                Ok(_) => bail!(
                    "The copy is ready, but temporary folder {path} could not be removed: {error}"
                ),
                Err(copy_error) => {
                    bail!("{copy_error:#}. Temporary folder {path} could not be removed: {error}")
                }
            }
        }
    }
}

fn create_copy_directory(path: &Path, recursive: bool) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn copy_file(
    source: &Path,
    destination: &Path,
    progress: &Progress,
    buffer: &mut [u8],
) -> Result<()> {
    let mut input = open_regular(source)?;
    let initial = input.metadata()?;
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600 | (initial.permissions().mode() & 0o100));
    }
    let mut output = options.open(destination)?;
    let mut copied = 0;
    loop {
        progress.check_cancel()?;
        let count = input.read(buffer)?;
        if count == 0 {
            break;
        }
        progress.check_cancel()?;
        output.write_all(&buffer[..count])?;
        copied += count as u64;
        progress.bytes.fetch_add(count as u64, Ordering::Relaxed);
    }
    let final_metadata = input.metadata()?;
    ensure!(
        initial.len() == copied
            && final_metadata.len() == copied
            && initial.modified()? == final_metadata.modified()?,
        "The source file changed while it was being copied. Retry when it is stable."
    );
    output.sync_all()?;
    progress.files.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// An existing empty folder retains its own identity and permissions. Each
/// entry moves exclusively from staging. If something changes during
/// publication, keep the complete entries already installed and report it.
fn publish_into_existing(contents: &Path, destination: &PublishDirectory) -> Result<()> {
    let staged = PublishDirectory::open(contents)?;
    let entries = fs::read_dir(contents)?.collect::<std::io::Result<Vec<_>>>()?;
    for (published, entry) in entries.iter().enumerate() {
        let name = entry.file_name();
        staged.rename(&name, destination).with_context(|| {
            format!(
                "Cannot publish {}. {published} entries were copied. Choose an empty or new folder to retry.",
                crate::vault::display_path(Path::new(&name))
            )
        })?;
    }
    Ok(())
}

#[cfg(unix)]
struct PublishDirectory(okilum_safe_write::unix_files::Directory);

#[cfg(unix)]
impl PublishDirectory {
    fn open(path: &Path) -> Result<Self> {
        Ok(Self(okilum_safe_write::unix_files::Directory::open(path)?))
    }

    fn validate(&self, path: &Path) -> Result<()> {
        self.0
            .validate(path)
            .context("The destination folder changed")
    }

    fn identity(&self) -> Result<FolderIdentity> {
        FolderIdentity::from_file(&self.0.file)
    }

    fn rename(&self, name: &OsStr, destination: &Self) -> Result<()> {
        use rustix::fs::{renameat_with, RenameFlags};
        renameat_with(
            &self.0.file,
            name,
            &destination.0.file,
            name,
            RenameFlags::NOREPLACE,
        )?;
        Ok(())
    }
}

#[cfg(windows)]
struct PublishDirectory(okilum_safe_write::windows_files::Directory);

#[cfg(windows)]
impl PublishDirectory {
    fn open(path: &Path) -> Result<Self> {
        Ok(Self(okilum_safe_write::windows_files::Directory::open(
            path,
        )?))
    }

    fn validate(&self, path: &Path) -> Result<()> {
        ensure!(self.0.path() == path, "The destination folder changed");
        Ok(())
    }

    fn identity(&self) -> Result<FolderIdentity> {
        self.0.folder_identity()
    }

    fn rename(&self, name: &OsStr, destination: &Self) -> Result<()> {
        okilum_safe_write::windows_files::move_no_replace(
            &self.0.child(name)?,
            &destination.0.child(name)?,
        )
    }
}

#[cfg(unix)]
fn open_regular(source: &Path) -> Result<File> {
    use rustix::fs::{openat, Mode, OFlags};
    let parent = okilum_safe_write::unix_files::Directory::open(
        source.parent().context("Missing source parent")?,
    )?;
    let name = source.file_name().context("Missing source filename")?;
    let file = File::from(openat(
        &parent.file,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    ensure!(
        file.metadata()?.is_file(),
        "The source is no longer a regular file."
    );
    Ok(file)
}

#[cfg(windows)]
fn open_regular(source: &Path) -> Result<File> {
    Ok(okilum_safe_write::windows_files::open_regular(source)?.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_copy::{check_with, Refusal};

    struct Fixture {
        _temp: tempfile::TempDir,
        root: std::path::PathBuf,
        source: std::path::PathBuf,
    }

    const NOTE: &[u8] = b"# Network note\r\n";
    const ATTACHMENT: &[u8] = &[0, 0xff, 19, 0];
    const LINK_IDENTITY: &[u8] =
        br#"{"version":1,"id":"8ff276c4-21c1-4ea6-a68d-54ebd8ea055a","future":true}"#;

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let source = root.join("network");
            fs::create_dir_all(source.join("Notes/Empty")).unwrap();
            fs::write(source.join("Notes/one.md"), NOTE).unwrap();
            fs::write(source.join("asset.bin"), ATTACHMENT).unwrap();
            Self {
                _temp: temp,
                root,
                source,
            }
        }

        fn reviewed(&self, relative: &str) -> Destination {
            check_with(&self.source, &self.root.join(relative), &local_mount).unwrap()
        }

        fn assert_contents(path: &Path) {
            assert_eq!(fs::read(path.join("Notes/one.md")).unwrap(), NOTE);
            assert_eq!(fs::read(path.join("asset.bin")).unwrap(), ATTACHMENT);
            assert!(path.join("Notes/Empty").is_dir());
        }

        fn assert_no_stage(path: &Path) {
            assert!(fs::read_dir(path).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".okilum-working-copy-")));
        }
    }

    fn local_mount(_: &Path) -> bool {
        false
    }

    #[test]
    fn consent_copies_bytes_and_empty_folders_without_changing_the_source() {
        let f = Fixture::new();
        fs::create_dir(f.source.join(".okilum")).unwrap();
        fs::write(f.source.join(".okilum/vault.json"), b"{}").unwrap();
        fs::create_dir(f.source.join(".okilum-index")).unwrap();
        fs::write(f.source.join(".okilum-index/cache"), b"derived").unwrap();
        let reviewed = f.reviewed("missing parent/Vault copy");
        assert!(!reviewed.path.parent().unwrap().exists());
        let progress = Progress::default();
        create_with_mount_probe(&reviewed, &progress, &local_mount).unwrap();

        Fixture::assert_contents(&f.source);
        Fixture::assert_contents(&reviewed.path);
        assert_eq!(
            fs::read(reviewed.path.join(".okilum/vault.json")).unwrap(),
            b"{}"
        );
        assert_eq!(
            fs::read(f.source.join(".okilum-index/cache")).unwrap(),
            b"derived"
        );
        assert!(!reviewed.path.join(".okilum-index").exists());
        assert_eq!(
            progress.copied(),
            (3, (NOTE.len() + ATTACHMENT.len() + 2) as u64)
        );
        Fixture::assert_no_stage(&f.root);
    }

    #[test]
    fn an_existing_destination_keeps_its_system_file() {
        let f = Fixture::new();
        let target = f.root.join("local");
        fs::create_dir(&target).unwrap();
        fs::write(target.join(".DS_Store"), b"existing").unwrap();
        fs::write(f.source.join(".DS_Store"), b"remote").unwrap();
        let reviewed = f.reviewed("local");
        create_with_mount_probe(&reviewed, &Progress::default(), &local_mount).unwrap();
        Fixture::assert_contents(&target);
        assert_eq!(fs::read(target.join(".DS_Store")).unwrap(), b"existing");
        assert_eq!(fs::read(f.source.join(".DS_Store")).unwrap(), b"remote");
        Fixture::assert_no_stage(&target);
    }

    #[test]
    fn the_published_copy_verifies_without_the_network_source() {
        for existing in [false, true] {
            let f = Fixture::new();
            let link_identity = Path::new(crate::vault_link_identity::FILE);
            fs::create_dir(f.source.join(".okilum")).unwrap();
            fs::write(f.source.join(link_identity), LINK_IDENTITY).unwrap();
            let target = f.root.join("local");
            if existing {
                fs::create_dir(&target).unwrap();
            }
            let reviewed = f.reviewed("local");
            let copy =
                create_with_mount_probe(&reviewed, &Progress::default(), &local_mount).unwrap();
            fs::rename(&f.source, f.root.join("offline")).unwrap();

            assert_eq!(copy.verify_with_mount_probe(&local_mount).unwrap(), target);
            assert_eq!(fs::read(target.join(link_identity)).unwrap(), LINK_IDENTITY);
            assert!(copy.verify_with_mount_probe(&|_| true).is_err());
            fs::write(target.join(link_identity), b"changed").unwrap();
            assert!(copy.verify_with_mount_probe(&local_mount).is_err());
            fs::write(target.join(link_identity), LINK_IDENTITY).unwrap();
            fs::rename(&target, f.root.join("original")).unwrap();
            fs::create_dir_all(target.join(".okilum")).unwrap();
            fs::write(target.join(link_identity), LINK_IDENTITY).unwrap();
            assert!(copy.verify_with_mount_probe(&local_mount).is_err());
        }
    }

    #[test]
    fn a_copy_without_link_identity_can_open_offline_without_creating_one() {
        let f = Fixture::new();
        let copy =
            create_with_mount_probe(&f.reviewed("local"), &Progress::default(), &local_mount)
                .unwrap();
        fs::rename(&f.source, f.root.join("offline")).unwrap();
        let target = copy.verify_with_mount_probe(&local_mount).unwrap();
        assert!(!target.join(".okilum").exists());
    }

    #[test]
    fn a_collision_after_copying_begins_keeps_the_other_files() {
        for existing in [false, true] {
            let f = Fixture::new();
            let target = f.root.join("local");
            if existing {
                fs::create_dir(&target).unwrap();
            }
            let reviewed = f.reviewed("local");
            let publish_collision = || {
                fs::create_dir_all(&target).unwrap();
                fs::write(target.join("asset.bin"), b"mine").unwrap();
            };
            let failure = create_with(
                &reviewed,
                &Progress::default(),
                &local_mount,
                publish_collision,
            )
            .unwrap_err();
            assert_eq!(failure.downcast_ref::<Refusal>(), Some(&Refusal::NotEmpty));
            assert_eq!(fs::read(target.join("asset.bin")).unwrap(), b"mine");
            assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
            Fixture::assert_contents(&f.source);
            Fixture::assert_no_stage(&f.root);
        }
    }

    #[test]
    fn cancellation_discards_staging_and_the_same_review_can_be_retried() {
        for existing in [false, true] {
            let f = Fixture::new();
            let target = f.root.join("local");
            if existing {
                fs::create_dir(&target).unwrap();
            }
            let reviewed = f.reviewed("local");
            let progress = Progress::default();
            let failure =
                create_with(&reviewed, &progress, &local_mount, || progress.cancel()).unwrap_err();
            assert!(failure.is::<Cancelled>());
            assert_eq!(progress.copied().0, 1);
            assert_eq!(target.exists(), existing);
            if existing {
                assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
            }
            Fixture::assert_no_stage(&f.root);

            create_with_mount_probe(&reviewed, &Progress::default(), &local_mount).unwrap();
            Fixture::assert_contents(&target);
            Fixture::assert_contents(&f.source);
        }
    }

    #[test]
    fn a_disconnect_after_a_file_is_staged_allows_a_clean_retry() {
        let f = Fixture::new();
        let reviewed = f.reviewed("local");
        let offline = f.root.join("offline");
        let progress = Progress::default();
        let error = create_with(&reviewed, &progress, &local_mount, || {
            if progress.copied().0 == 1 {
                fs::rename(&f.source, &offline).unwrap();
            }
        })
        .unwrap_err();
        assert!(!error.is::<Cancelled>());
        assert_eq!(progress.copied().0, 1);
        assert!(!reviewed.path.exists());
        Fixture::assert_no_stage(&f.root);

        fs::rename(offline, &f.source).unwrap();
        create_with_mount_probe(&reviewed, &Progress::default(), &local_mount).unwrap();
        Fixture::assert_contents(&reviewed.path);
        Fixture::assert_contents(&f.source);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_leading_outside_the_source_never_copies_its_target() {
        let f = Fixture::new();
        fs::write(f.root.join("outside"), b"outside the vault").unwrap();
        std::os::unix::fs::symlink(f.root.join("outside"), f.source.join("link")).unwrap();
        let reviewed = f.reviewed("local");
        let error =
            create_with_mount_probe(&reviewed, &Progress::default(), &local_mount).unwrap_err();
        assert!(error.to_string().contains("link or special file"));
        assert!(!reviewed.path.exists());
        Fixture::assert_no_stage(&f.root);
    }
}
