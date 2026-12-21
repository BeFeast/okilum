//! File symlinks inside a vault.
//!
//! A file symlink is a note. Its identity is the link path. A target inside
//! the vault is edited by writing that regular file, so the link itself stays
//! a link. The edit is bound to the alias and the target file's identity for
//! the whole save, undo, and recovery lifecycle. Outside targets are read-only.
//! Directory symlinks and Windows junctions are not followed. A `.lnk` file is
//! an ordinary file, not a symlink: it never becomes a note or an alias here.
//! The Reader shows a `.lnk` to a Markdown note read-only (`shell_link`, #4164).

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

/// Alias plus the regular file a save, undo, or recovered draft must still name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkPublication {
    pub alias: String,
    pub target: PathBuf,
    identity: okilum_write_authority::filesystem_identity::Identity,
}

/// Bytes and identity of one inside-vault link, read from a single no-follow open.
pub struct BoundNote {
    pub publication: LinkPublication,
    pub bytes: Vec<u8>,
    pub metadata: fs::Metadata,
    #[cfg(windows)]
    pub file_id: crate::windows_files::Identity,
}

/// Shown when a note is a link to a file outside the vault.
pub const OUTSIDE_UNAVAILABLE: &str = "Linked from outside this vault — unavailable";
pub const OUTSIDE_READ_ONLY: &str = "Linked from outside this vault";
/// Shown when a link is dangling, looping, or not a file.
pub const UNAVAILABLE: &str = "This linked note is unavailable.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableNoteLink {
    OutsideVault,
    Unavailable,
}

impl UnavailableNoteLink {
    pub fn message(self) -> &'static str {
        match self {
            Self::OutsideVault => OUTSIDE_UNAVAILABLE,
            Self::Unavailable => UNAVAILABLE,
        }
    }
}

impl std::fmt::Display for UnavailableNoteLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}
impl std::error::Error for UnavailableNoteLink {}

fn unavailable(reason: UnavailableNoteLink) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, reason)
}

/// The Reader can open the path's identity with an empty pane and this notice.
pub fn unavailable_reason(error: &anyhow::Error) -> Option<UnavailableNoteLink> {
    error.chain().find_map(|cause| {
        let error = cause.downcast_ref::<std::io::Error>()?;
        error
            .get_ref()?
            .downcast_ref::<UnavailableNoteLink>()
            .copied()
    })
}
/// Ordinary file moves do not accept symlink entries.
pub const LINK_MUTATION_REFUSED: &str = "Use a linked note move to rename or move this symlink";
/// Trash refuses symlinked note paths until move semantics are defined (#3732).
pub const LINK_TRASH_REFUSED: &str = "Linked notes can't be moved to Trash in Okilum yet";
/// User-visible write refusal for targets outside the vault.
pub const LINK_WRITE_REFUSED: &str = "Linked notes outside this vault are read-only";
/// The alias no longer names the file this edit was bound to (#3738).
pub const LINK_TARGET_CHANGED: &str =
    "This link no longer points to the same note; your edit was not saved.";
/// Automated view/task writes refuse symlink identity (#3729).
pub const AGENT_LINK_WRITE_REFUSED: &str = "Writes through symlinked notes are not supported yet";

const MAX_HOPS: usize = 40;

#[derive(Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// Not a symlink.
    Plain,
    /// Symlink chain ends at a regular file inside the vault root.
    /// The path is that file's canonical path.
    Inside(PathBuf),
    /// Symlink chain ends at a file outside the vault root.
    Outside,
    /// Symlink chain ends at a directory. Do not descend.
    Directory,
    /// Dangling, looping, or not a regular file.
    Unavailable,
}

/// Whether `path` is a Windows directory junction (or another directory
/// reparse that is not a real folder). Unix directory symlinks are not
/// directories on `symlink_metadata`, so this is false there.
pub fn unfollowed_directory(path: &Path) -> bool {
    #[cfg(windows)]
    {
        crate::windows_files::is_real_directory(path).ok() == Some(false)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

pub fn is_real_dir(path: &Path, meta: &fs::Metadata) -> bool {
    meta.is_dir() && !meta.file_type().is_symlink() && !unfollowed_directory(path)
}

/// A symlink the inventory should list as a file (note or attachment),
/// including a dangling or looping link. Directory links are not files.
pub fn lists_as_file(root: &Path, path: &Path) -> bool {
    matches!(
        classify(root, path),
        LinkKind::Inside(_) | LinkKind::Outside | LinkKind::Unavailable
    )
}

/// Link path to keep when opening a vault file symlink. The parent is
/// canonical; the final name is not followed, so an outside target does not
/// replace the note's identity.
pub fn vault_link_path(vault_root: &Path, path: &Path) -> Option<PathBuf> {
    if !is_vault_symlink_note_path(path) || !lists_as_file(vault_root, path) {
        return None;
    }
    let parent = path.parent()?;
    let root = vault_root.canonicalize().ok()?;
    let parent = parent.canonicalize().ok()?;
    if !parent.starts_with(&root) {
        return None;
    }
    Some(parent.join(path.file_name()?))
}

pub fn classify(vault_root: &Path, path: &Path) -> LinkKind {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return LinkKind::Unavailable;
    };
    if !meta.file_type().is_symlink() {
        return LinkKind::Plain;
    }
    let target = match resolve_chain(path) {
        Chain::File(path) => path,
        Chain::Directory => return LinkKind::Directory,
        Chain::Unavailable => return LinkKind::Unavailable,
    };
    let (Ok(root), Ok(real)) = (vault_root.canonicalize(), target.canonicalize()) else {
        return LinkKind::Unavailable;
    };
    if real.starts_with(&root) && real != root {
        LinkKind::Inside(real)
    } else {
        LinkKind::Outside
    }
}

/// Vault-relative notes whose symlink resolves to `target` (canonical path).
pub fn link_notes_for_target(
    vault_root: &Path,
    notes: impl IntoIterator<Item = impl AsRef<str>>,
    target: &Path,
) -> Vec<String> {
    let Ok(target) = target.canonicalize() else {
        return Vec::new();
    };
    notes
        .into_iter()
        .filter_map(|note| {
            let rel = note.as_ref();
            let link = vault_root.join(rel);
            match classify(vault_root, &link) {
                LinkKind::Inside(resolved) if resolved == target => Some(rel.to_owned()),
                _ => None,
            }
        })
        .collect()
}

pub fn refuse_link_mutation(vault_root: &Path, relative: &Path) -> Result<()> {
    let path = vault_root.join(relative);
    if fs::symlink_metadata(&path)
        .ok()
        .is_some_and(|meta| meta.file_type().is_symlink())
    {
        bail!(LINK_MUTATION_REFUSED);
    }
    Ok(())
}

pub fn is_vault_symlink_note_path(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .ok()
        .is_some_and(|meta| meta.file_type().is_symlink())
}

pub fn is_vault_symlink_note(vault_root: &Path, relative: &Path) -> bool {
    is_vault_symlink_note_path(&vault_root.join(relative))
}

pub fn refuse_vault_symlink_write(vault_root: &Path, relative: &Path) -> Result<()> {
    if is_vault_symlink_note(vault_root, relative) {
        bail!(LINK_WRITE_REFUSED);
    }
    Ok(())
}

pub fn refuse_vault_symlink_write_path(path: &Path) -> Result<()> {
    if is_vault_symlink_note_path(path) {
        bail!(LINK_WRITE_REFUSED);
    }
    Ok(())
}

pub fn refuse_automated_write(vault_root: &Path, relative: &str) -> Result<()> {
    if is_vault_symlink_note(vault_root, Path::new(relative)) {
        bail!(AGENT_LINK_WRITE_REFUSED);
    }
    Ok(())
}

/// Read an inside-vault file symlink without following anything beyond that
/// one regular file. The returned identity is the target handle that matched
/// the link, not a later reopen.
pub fn read_bound_note(vault_root: &Path, link_path: &Path) -> Result<BoundNote> {
    let root = crate::vault::canonical_root(vault_root)?;
    let parent = crate::vault::canonical_root(link_path.parent().context("Missing note folder")?)?;
    ensure!(parent.starts_with(&root), "The note is outside the vault");
    let link = parent.join(link_path.file_name().context("Missing note filename")?);
    let meta = fs::symlink_metadata(&link).context("The linked note is unavailable")?;
    ensure!(meta.file_type().is_symlink(), "The note is not a link");
    let target = match classify(&root, &link) {
        LinkKind::Inside(target) => target,
        LinkKind::Outside => bail!(OUTSIDE_UNAVAILABLE),
        LinkKind::Plain | LinkKind::Directory | LinkKind::Unavailable => bail!(UNAVAILABLE),
    };
    let relative = target
        .strip_prefix(&root)
        .context("The linked note is outside the vault")?;
    ensure!(
        !crate::vault::service_path(relative),
        "Service files cannot be edited as notes"
    );
    let alias = link
        .strip_prefix(&root)
        .context("The link is outside the vault")?;
    let mut target_file = open_leaf(&root, relative, false)
        .with_context(|| format!("The linked target {}", crate::vault::display_path(&target)))?;
    let via_link = open_leaf(&root, alias, true)?;
    verify_link_identity(&target_file, &via_link)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = target_file.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            "Editing requires a regular file without symlinks or hard links"
        );
    }
    let identity = okilum_write_authority::filesystem_identity::from_file(&target_file)
        .context("The linked note has no stable file identity")?;
    #[cfg(windows)]
    let file_id = crate::windows_files::file_identity(&target_file)?;
    // Keep the classified handle alive until the identity is recorded so the
    // filesystem cannot recycle it between the link check and the binding.
    let metadata = target_file.metadata()?;
    let mut bytes = Vec::new();
    target_file.read_to_end(&mut bytes)?;
    Ok(BoundNote {
        publication: LinkPublication {
            alias: crate::vault::note_path(alias),
            target,
            identity,
        },
        bytes,
        metadata,
        #[cfg(windows)]
        file_id,
    })
}

/// Refuse unless `current` is still the bound alias and target file.
pub fn ensure_publication(vault_root: &Path, expected: &LinkPublication) -> Result<()> {
    let current = read_bound_note(vault_root, &vault_root.join(&expected.alias))?;
    ensure!(
        current.publication.alias == expected.alias
            && current.publication.target == expected.target
            && current.publication.identity == expected.identity,
        "{LINK_TARGET_CHANGED}"
    );
    Ok(())
}

/// Identity of the same target path after this editor's own replace.
/// A different path, or a link that no longer names it, is refused.
pub fn published_identity(
    vault_root: &Path,
    expected: &LinkPublication,
) -> Result<LinkPublication> {
    let current = read_bound_note(vault_root, &vault_root.join(&expected.alias))?;
    ensure!(
        current.publication.alias == expected.alias
            && current.publication.target == expected.target,
        "{LINK_TARGET_CHANGED}"
    );
    Ok(current.publication)
}

/// Read only from the handle admitted by the vault-relative open.
pub fn read_note_bytes(vault_root: &Path, path: &Path) -> std::io::Result<Vec<u8>> {
    read_opened(open_note(vault_root, path)?)
}

/// Read an ordinary source for rewriting without admitting a symlink leaf.
pub(crate) fn read_regular_note_bytes(vault_root: &Path, path: &Path) -> std::io::Result<Vec<u8>> {
    read_opened(open_regular_note(vault_root, path)?)
}

pub(crate) fn open_regular_note(vault_root: &Path, path: &Path) -> std::io::Result<fs::File> {
    let relative = note_relative(vault_root, path)?;
    check_local_source(path)?;
    open_leaf(vault_root, relative, false)
}

fn read_opened(mut file: impl std::io::Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes)?;
    Ok(bytes)
}

/// Capability issued by the initial metadata scan of a desktop vault session.
/// It carries no source bytes and is never part of a Vault or its source bank.
#[derive(Debug)]
pub struct OutsideNoteLinks {
    root: PathBuf,
    links: std::sync::Mutex<HashMap<String, OutsideNote>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutsideNote {
    revision: LinkRevision,
    link_target: std::ffi::OsString,
    target: PathBuf,
    target_revision: TargetRevision,
}

impl OutsideNoteLinks {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            links: Default::default(),
        }
    }

    pub(crate) fn record(&mut self, rel: &str, path: &Path) {
        if let Ok(note) = self.capture(path) {
            self.links.get_mut().unwrap().insert(rel.to_owned(), note);
        }
    }

    fn capture(&self, path: &Path) -> std::io::Result<OutsideNote> {
        let revision = link_revision(path)?;
        let link_target = fs::read_link(path)?.into_os_string();
        let target = path.canonicalize()?;
        if target.starts_with(&self.root) {
            return Err(unavailable(UnavailableNoteLink::OutsideVault));
        }
        check_local_source(&target)?;
        let note = OutsideNote {
            revision,
            link_target,
            target_revision: target_revision_at(&target)?,
            target,
        };
        note.check_link(path)?;
        Ok(note)
    }

    fn get(&self, root: &Path, rel: &str) -> Option<OutsideNote> {
        (self.root == root)
            .then(|| self.links.lock().unwrap().get(rel).cloned())
            .flatten()
    }

    pub fn contains(&self, vault_root: &Path, rel: &str) -> bool {
        self.root == vault_root && self.links.lock().unwrap().contains_key(rel)
    }

    fn check<T>(&self, rel: &str, result: std::io::Result<T>) -> std::io::Result<T> {
        if result.as_ref().is_err_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
            )
        }) {
            self.links.lock().unwrap().remove(rel);
        }
        result
    }

    pub fn still_points_to_opening_target(&self, vault_root: &Path, rel: &str) -> bool {
        let Some(note) = self.get(vault_root, rel) else {
            return false;
        };
        let result = self.capture(&vault_root.join(rel)).and_then(|current| {
            if current == note {
                Ok(())
            } else {
                Err(unavailable(UnavailableNoteLink::OutsideVault))
            }
        });
        self.check(rel, result).is_ok()
    }

    pub fn revalidate(&self, vault_root: &Path) {
        if self.root == vault_root {
            let paths: Vec<_> = self.links.lock().unwrap().keys().cloned().collect();
            for rel in paths {
                self.still_points_to_opening_target(vault_root, &rel);
            }
        }
    }

    fn open(&self, vault_root: &Path, rel: &str) -> std::io::Result<fs::File> {
        let refused = || unavailable(UnavailableNoteLink::OutsideVault);
        let note = self.get(vault_root, rel).ok_or_else(refused)?;
        let path = vault_root.join(rel);
        let result = (|| {
            note.check_link(&path)?;
            check_local_source(&note.target)?;
            let opened = open_leaf(vault_root, note_relative(vault_root, &path)?, true)?;
            if target_revision(&opened)? != note.target_revision {
                return Err(refused());
            }
            note.check_link(&path)?;
            Ok(opened)
        })();
        let opened = self.check(rel, result).map_err(|_| refused())?;
        // Another validation can revoke the entry while this handle is opening.
        if !self.contains(vault_root, rel) {
            return Err(refused());
        }
        Ok(opened)
    }

    /// The only content read which can use the outside-link capability.
    /// Call from an explicit desktop note selection, never a refresh or preview.
    pub fn read_explicitly_opened(
        &self,
        vault_root: &Path,
        rel: &str,
    ) -> Result<crate::vault::DisplayNote> {
        let refused = || unavailable(UnavailableNoteLink::OutsideVault);
        let opened = self.open(vault_root, rel)?;
        let bytes = read_opened(&opened)?;
        let note = self.get(vault_root, rel).ok_or_else(refused)?;
        let result = target_revision(&opened).and_then(|revision| {
            if revision != note.target_revision {
                return Err(refused());
            }
            note.check_link(&vault_root.join(rel))
        });
        self.check(rel, result).map_err(|_| refused())?;
        Ok(crate::vault::display_note_from_bytes(&bytes))
    }
}

impl OutsideNote {
    fn check_link(&self, path: &Path) -> std::io::Result<()> {
        if link_revision(path)? != self.revision
            || fs::read_link(path)?.as_os_str() != self.link_target.as_os_str()
            || path.canonicalize()? != self.target
        {
            return Err(unavailable(UnavailableNoteLink::OutsideVault));
        }
        Ok(())
    }
}

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct TargetRevision {
    device: u64,
    inode: u64,
    change_time: (i64, i64),
    size: u64,
}

#[cfg(unix)]
impl TargetRevision {
    fn from_metadata(meta: fs::Metadata) -> std::io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(unavailable(UnavailableNoteLink::Unavailable));
        }
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
            change_time: (meta.ctime(), meta.ctime_nsec()),
            size: meta.len(),
        })
    }
}

#[cfg(unix)]
fn target_revision_at(path: &Path) -> std::io::Result<TargetRevision> {
    TargetRevision::from_metadata(fs::symlink_metadata(path)?)
}

#[cfg(unix)]
fn target_revision(file: &fs::File) -> std::io::Result<TargetRevision> {
    TargetRevision::from_metadata(file.metadata()?)
}

#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct TargetRevision {
    volume: u32,
    index: (u32, u32),
    change_time: i64,
    last_write: i64,
    size: u64,
}

#[cfg(windows)]
fn target_revision_at(path: &Path) -> std::io::Result<TargetRevision> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let file = fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    target_revision(&file)
}

#[cfg(windows)]
fn target_revision(file: &fs::File) -> std::io::Result<TargetRevision> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO,
    };
    require_regular(file)?;
    let info = crate::windows_files::legacy_information(file)?;
    let index = (info.nFileIndexHigh, info.nFileIndexLow);
    if info.nNumberOfLinks != 1 || index == (0, 0) {
        return Err(unavailable(UnavailableNoteLink::Unavailable));
    }
    let mut basic = FILE_BASIC_INFO::default();
    // The file owns the handle and basic has the Win32 output layout.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    if basic.ChangeTime <= 0 && basic.LastWriteTime <= 0 {
        return Err(unavailable(UnavailableNoteLink::Unavailable));
    }
    Ok(TargetRevision {
        volume: info.dwVolumeSerialNumber,
        index,
        change_time: basic.ChangeTime,
        last_write: basic.LastWriteTime,
        size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
    })
}

#[cfg(unix)]
type LinkRevision = (u64, u64, i64, i64);

#[cfg(unix)]
fn link_revision(path: &Path) -> std::io::Result<LinkRevision> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_symlink() {
        return Err(unavailable(UnavailableNoteLink::Unavailable));
    }
    Ok((meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

#[cfg(windows)]
type LinkRevision = (u32, u32, u32, u64);

#[cfg(windows)]
fn link_revision(path: &Path) -> std::io::Result<LinkRevision> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let link = fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = link.metadata()?;
    let info = crate::windows_files::legacy_information(&link)?;
    if !meta.file_type().is_symlink() || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0) {
        return Err(unavailable(UnavailableNoteLink::Unavailable));
    }
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
        meta.creation_time(),
    ))
}

pub(crate) fn open_note(vault_root: &Path, path: &Path) -> std::io::Result<fs::File> {
    let relative = note_relative(vault_root, path)?;
    if !fs::symlink_metadata(path)?.file_type().is_symlink() {
        check_local_source(path)?;
        return open_leaf(vault_root, relative, false);
    }

    let root = crate::vault::canonical_root(vault_root)?;
    let target = match classify(&root, path) {
        LinkKind::Inside(target) => target,
        LinkKind::Outside => return Err(unavailable(UnavailableNoteLink::OutsideVault)),
        _ => return Err(unavailable(UnavailableNoteLink::Unavailable)),
    };
    check_local_source(&target)?;
    // Open the classified target without following any redirects. Keep its
    // handle alive so the filesystem cannot recycle its identity before the
    // link is checked.
    let expected = open_leaf(&root, note_relative(&root, &target)?, false)?;
    let opened = open_leaf(vault_root, relative, true)?;
    verify_link_identity(&expected, &opened)?;
    Ok(opened)
}

fn note_relative<'a>(root: &Path, path: &'a Path) -> std::io::Result<&'a Path> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| unavailable(UnavailableNoteLink::OutsideVault))?;
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
    {
        return Err(unavailable(UnavailableNoteLink::OutsideVault));
    }
    Ok(relative)
}

fn check_local_source(path: &Path) -> std::io::Result<()> {
    if crate::vault::cloud_placeholder(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            crate::vault::CloudPlaceholder,
        ));
    }
    Ok(())
}

fn require_regular(file: &fs::File) -> std::io::Result<()> {
    let metadata = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(unavailable(UnavailableNoteLink::Unavailable));
        }
    }
    if !metadata.is_file() {
        return Err(std::io::Error::other("Not a regular note file"));
    }
    Ok(())
}

#[cfg(unix)]
fn open_leaf(root: &Path, relative: &Path, follow_leaf: bool) -> std::io::Result<fs::File> {
    use rustix::fs::{openat, Mode, OFlags, CWD};
    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut dir = openat(CWD, root, directory_flags, Mode::empty())?;
    for component in relative
        .parent()
        .expect("validated note filename")
        .components()
    {
        dir = openat(
            &dir,
            component.as_os_str(),
            directory_flags | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
    }
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let flags = if follow_leaf {
        flags
    } else {
        flags | OFlags::NOFOLLOW
    };
    let file = fs::File::from(openat(
        &dir,
        relative.file_name().expect("validated note filename"),
        flags,
        Mode::empty(),
    )?);
    require_regular(&file)?;
    Ok(file)
}

#[cfg(unix)]
fn verify_link_identity(expected: &fs::File, opened: &fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let expected = expected.metadata()?;
    let opened = opened.metadata()?;
    if opened.nlink() != 1 || (opened.dev(), opened.ino()) != (expected.dev(), expected.ino()) {
        return Err(unavailable(UnavailableNoteLink::Unavailable));
    }
    Ok(())
}

#[cfg(windows)]
fn open_leaf(root: &Path, relative: &Path, follow_leaf: bool) -> std::io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let mut path = root.to_path_buf();
    // A Windows path open needs pinned ancestors. Hold directory handles
    // without DELETE sharing until the leaf is open, and reject redirects
    // below the explicitly selected root.
    let mut ancestors = Vec::new();
    let mut folder = fs::File::options();
    folder
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    ancestors.push(folder.open(root)?);
    for component in relative
        .parent()
        .expect("validated note filename")
        .components()
    {
        path.push(component.as_os_str());
        let dir = folder.open(&path)?;
        let information = crate::windows_files::legacy_information(&dir)?;
        crate::windows_files::plain(&information, true, &dir)
            .map_err(|_| unavailable(UnavailableNoteLink::Unavailable))?;
        ancestors.push(dir);
    }

    let mut options = fs::File::options();
    options.read(true);
    if follow_leaf {
        options.share_mode(FILE_SHARE_READ);
    } else {
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(root.join(relative))?;
    require_regular(&file)?;
    Ok(file)
}

#[cfg(windows)]
fn verify_link_identity(expected: &fs::File, opened: &fs::File) -> std::io::Result<()> {
    let expected = crate::windows_files::legacy_information(expected)?;
    let opened = crate::windows_files::legacy_information(opened)?;
    let identity = |info: &windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION| {
        (
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        )
    };
    // Some servers provide no usable file index. An empty index cannot
    // establish equality between two different handles.
    if opened.nNumberOfLinks != 1
        || (opened.nFileIndexHigh == 0 && opened.nFileIndexLow == 0)
        || identity(&opened) != identity(&expected)
    {
        return Err(unavailable(UnavailableNoteLink::Unavailable));
    }
    Ok(())
}

/// Path a writer may open. An inside-vault file symlink is returned
/// unfollowed; the editor binds the target instead of resolving it.
pub fn edit_path(vault_root: &Path, path: &Path) -> Result<PathBuf> {
    let root = crate::vault::canonical_root(vault_root)?;
    let parent = crate::vault::canonical_root(path.parent().context("Missing note folder")?)?;
    ensure!(parent.starts_with(&root), "The note is outside the vault");
    let path = parent.join(path.file_name().context("Missing note filename")?);
    let meta = fs::symlink_metadata(&path)?;
    if meta.file_type().is_symlink() {
        match classify(&root, &path) {
            LinkKind::Outside => bail!(OUTSIDE_UNAVAILABLE),
            LinkKind::Inside(_) => return Ok(path),
            LinkKind::Plain | LinkKind::Directory | LinkKind::Unavailable => bail!(UNAVAILABLE),
        }
    }
    Ok(path)
}

/// Vault-relative note path. Parents must be real directories. A symlink leaf
/// is returned unfollowed so the caller can bind it instead of resolving it.
pub fn editable_leaf(
    root: &Path,
    relative: &str,
    missing: &'static str,
    traverse: &'static str,
) -> Result<PathBuf> {
    let rel = Path::new(relative);
    ensure!(
        !relative.is_empty()
            && rel
                .components()
                .all(|component| matches!(component, Component::Normal(_))),
        "Invalid note path"
    );
    let mut path = root.to_path_buf();
    let parts: Vec<_> = rel.components().collect();
    let (leaf, parents) = parts.split_last().context(missing)?;
    for component in parents {
        path.push(component);
        let metadata = fs::symlink_metadata(&path).context(missing)?;
        ensure!(is_real_dir(&path, &metadata), "{traverse}");
    }
    path.push(leaf);
    let metadata = fs::symlink_metadata(&path).context(missing)?;
    if metadata.file_type().is_symlink() {
        return Ok(path);
    }
    ensure!(
        path.canonicalize().context(missing)? == path,
        "The note location changed"
    );
    Ok(path)
}

enum Chain {
    File(PathBuf),
    Directory,
    Unavailable,
}

fn resolve_chain(start: &Path) -> Chain {
    let mut current = start.to_path_buf();
    let mut seen = HashSet::new();
    for _ in 0..MAX_HOPS {
        let Ok(meta) = fs::symlink_metadata(&current) else {
            return Chain::Unavailable;
        };
        if !meta.file_type().is_symlink() {
            if meta.is_file() {
                return Chain::File(current);
            }
            if meta.is_dir() {
                return Chain::Directory;
            }
            return Chain::Unavailable;
        }
        if !seen.insert(current.clone()) {
            return Chain::Unavailable;
        }
        let Ok(target) = fs::read_link(&current) else {
            return Chain::Unavailable;
        };
        current = if target.is_absolute() {
            target
        } else {
            match current.parent() {
                Some(parent) => parent.join(target),
                None => target,
            }
        };
    }
    Chain::Unavailable
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::Vault;
    #[cfg(unix)]
    use std::os::unix::fs::{symlink, symlink as symlink_dir};
    #[cfg(windows)]
    use std::os::windows::fs::{symlink_dir, symlink_file as symlink};
    use std::path::Path;

    fn vault() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn regular_note_read_uses_a_vault_relative_leaf() {
        let root = vault();
        let outside = vault();
        let private = outside.path().join("Private.md");
        fs::write(&private, "outside text").unwrap();
        fs::create_dir(root.path().join("Notes")).unwrap();
        let note = root.path().join("Notes/Regular.md");
        fs::write(&note, "inside text").unwrap();
        let scanned = Vault::scan(root.path()).unwrap();
        assert_eq!(
            scanned.read_note("Notes/Regular.md").unwrap(),
            "inside text"
        );
        assert!(scanned.read_note(private.to_str().unwrap()).is_err());
        let alias = outside.path().join("Vault alias");
        symlink_dir(root.path(), &alias).unwrap();
        assert_eq!(
            read_note_bytes(&alias, &alias.join("Notes/Regular.md")).unwrap(),
            b"inside text"
        );
        symlink_dir(outside.path(), root.path().join("Redirect")).unwrap();
        assert!(scanned.read_note("Redirect/Private.md").is_err());
        fs::remove_file(&note).unwrap();
        symlink(&private, &note).unwrap();
        // Force the regular open path as though metadata was observed before
        // the symlink arrived.
        assert!(open_leaf(root.path(), Path::new("Notes/Regular.md"), false).is_err());
    }

    #[test]
    fn symlink_read_requires_the_classified_file_identity() {
        let root = vault();
        let expected = root.path().join("Expected.md");
        let other = root.path().join("Other.md");
        fs::write(&expected, "same size").unwrap();
        fs::write(&other, "same size").unwrap();
        let expected = open_leaf(root.path(), Path::new("Expected.md"), false).unwrap();
        let link = root.path().join("Linked.md");
        symlink(&other, &link).unwrap();
        let opened = open_leaf(root.path(), Path::new("Linked.md"), true).unwrap();
        assert!(verify_link_identity(&expected, &opened).is_err());
        drop(opened);
        fs::remove_file(&link).unwrap();
        symlink("Expected.md", &link).unwrap();
        let opened = open_leaf(root.path(), Path::new("Linked.md"), true).unwrap();
        verify_link_identity(&expected, &opened).unwrap();
    }

    fn replace_file(path: &Path, bytes: &str) {
        fs::remove_file(path).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn windows_symlink_bind_saves_through_the_link_and_keeps_it() {
        let root = vault();
        let real = root.path().join("Real.md");
        let body = "# Real\n\nsymlinkfox inside the vault.\n";
        fs::write(&real, body).unwrap();
        let link = root.path().join("Linked.md");
        symlink(&real, &link).unwrap();
        let scanned = Vault::scan(root.path()).unwrap();
        assert!(scanned.notes.iter().any(|note| note.path == "Linked.md"));
        assert_eq!(scanned.read_note("Linked.md").unwrap(), body);
        let state = tempfile::tempdir().unwrap();
        let mut editor =
            crate::file_editor::FileEditor::open_in_vault(root.path(), &link, state.path())
                .unwrap();
        assert!(!editor.vault_symlink_read_only());
        editor.set_text(format!("{body}edited\n")).unwrap();
        assert!(matches!(
            editor.save().unwrap(),
            crate::file_editor::Save::Saved
        ));
        assert_eq!(
            fs::read_to_string(&real).unwrap(),
            format!("{body}edited\n")
        );
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        editor.set_text(format!("{body}second\n")).unwrap();
        assert!(matches!(
            editor.save().unwrap(),
            crate::file_editor::Save::Saved
        ));
        assert_eq!(
            fs::read_to_string(&real).unwrap(),
            format!("{body}second\n")
        );
        let mut copy = editor.save_copy().unwrap();
        copy.set_text(format!("{body}worker\n")).unwrap();
        assert!(matches!(
            copy.save().unwrap(),
            crate::file_editor::Save::Saved
        ));
        editor.saved_as(format!("{body}worker\n")).unwrap();
        editor.set_text(format!("{body}after-worker\n")).unwrap();
        assert!(matches!(
            editor.save().unwrap(),
            crate::file_editor::Save::Saved
        ));
        assert_eq!(
            fs::read_to_string(&real).unwrap(),
            format!("{body}after-worker\n")
        );
    }

    #[test]
    fn windows_symlink_bind_refuses_retarget_and_identical_replacement() {
        let root = vault();
        let real = root.path().join("Real.md");
        let other = root.path().join("Other.md");
        let body = "same bytes\n";
        fs::write(&real, body).unwrap();
        fs::write(&other, body).unwrap();
        let link = root.path().join("Linked.md");
        symlink(&real, &link).unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut editor =
            crate::file_editor::FileEditor::open_in_vault(root.path(), &link, state.path())
                .unwrap();
        editor.set_text("draft through the link\n".into()).unwrap();
        fs::remove_file(&link).unwrap();
        symlink(&other, &link).unwrap();
        let error = editor.save().unwrap_err();
        assert!(
            format!("{error:#}").contains(LINK_TARGET_CHANGED),
            "{error:#}"
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), body);
        assert_eq!(fs::read_to_string(&other).unwrap(), body);
        assert_eq!(editor.text(), "draft through the link\n");
        fs::remove_file(&link).unwrap();
        symlink(&real, &link).unwrap();
        replace_file(&real, body);
        let error = editor.save().unwrap_err();
        assert!(
            format!("{error:#}").contains(LINK_TARGET_CHANGED),
            "{error:#}"
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), body);
        assert_eq!(editor.text(), "draft through the link\n");
    }

    #[test]
    fn windows_symlink_bind_recovery_keeps_the_alias_binding() {
        let root = vault();
        let real = root.path().join("Real.md");
        let body = "original\n";
        fs::write(&real, body).unwrap();
        let link = root.path().join("Linked.md");
        symlink(&real, &link).unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut editor =
            crate::file_editor::FileEditor::open_in_vault(root.path(), &link, state.path())
                .unwrap();
        editor.set_text("unsaved draft\n".into()).unwrap();
        drop(editor);
        replace_file(&real, body);
        let error =
            match crate::file_editor::FileEditor::open_in_vault(root.path(), &link, state.path()) {
                Err(error) => error,
                Ok(_) => panic!("a replaced target must not adopt the alias draft"),
            };
        assert!(
            format!("{error:#}").contains(LINK_TARGET_CHANGED),
            "{error:#}"
        );
        assert!(
            crate::file_editor::FileEditor::has_unsaved_draft(&link, state.path()).unwrap(),
            "the alias draft stays on disk"
        );
        let direct = crate::file_editor::FileEditor::open(&real, state.path()).unwrap();
        assert_eq!(direct.text(), body);
        drop(direct);
        assert!(
            crate::file_editor::FileEditor::has_unsaved_draft(&link, state.path()).unwrap(),
            "opening the target must not consume the alias draft"
        );
    }

    #[test]
    fn automated_write_through_a_symlink_is_refused() {
        let root = vault();
        let real = root.path().join("Real.md");
        fs::write(&real, "body\n").unwrap();
        symlink(&real, root.path().join("Linked.md")).unwrap();
        let err = refuse_automated_write(root.path(), "Linked.md").unwrap_err();
        assert!(
            format!("{err:#}").contains(AGENT_LINK_WRITE_REFUSED),
            "{err:#}"
        );
    }

    #[test]
    fn outside_symlink_is_listed_without_source_or_resolution() {
        let root = vault();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("External.md");
        fs::write(&outside, "outside-sentence stays put.\n").unwrap();
        symlink(&outside, root.path().join("Outside.md")).unwrap();
        let scanned = Vault::scan(root.path()).unwrap();
        assert!(scanned.notes.iter().any(|note| note.path == "Outside.md"));
        let error = scanned.read_note("Outside.md").unwrap_err();
        assert_eq!(
            unavailable_reason(&error),
            Some(UnavailableNoteLink::OutsideVault)
        );
        assert_eq!(scanned.resolve("Outside").path(), None);
        let absolute = root.path().join("Outside.md");
        for path in ["Outside.md", absolute.to_str().unwrap()] {
            let error = crate::render::note_source(&scanned, path).unwrap_err();
            assert_eq!(
                unavailable_reason(&error),
                Some(UnavailableNoteLink::OutsideVault)
            );
        }
        assert!(crate::html_profile::render_note(&scanned, "Outside.md").is_err());
        let index = tempfile::tempdir().unwrap();
        let searcher = crate::search::Searcher::build(&scanned, index.path()).unwrap();
        assert!(searcher.search("outside-sentence", 10).unwrap().is_empty());
        let state = tempfile::tempdir().unwrap();
        let link = root.path().join("Outside.md");
        let Err(error) = crate::file_editor::FileEditor::open_deferred_in_vault(
            root.path(),
            &link,
            state.path(),
        ) else {
            panic!("a deferred editor must not load an outside target");
        };
        assert_eq!(
            unavailable_reason(&error),
            Some(UnavailableNoteLink::OutsideVault)
        );
        let Err(error) = crate::file_editor::FileEditor::open_in_vault(
            root.path(),
            &root.path().join("Outside.md"),
            &root.path().join("state"),
        ) else {
            panic!("an outside link must not open for editing");
        };
        let message = format!("{error:#}");
        assert!(message.contains(OUTSIDE_UNAVAILABLE), "{message}");
        assert_eq!(
            fs::read(&outside).unwrap(),
            b"outside-sentence stays put.\n"
        );
        assert!(fs::symlink_metadata(root.path().join("Outside.md"))
            .unwrap()
            .file_type()
            .is_symlink());
        let kept = vault_link_path(root.path(), &root.path().join("Outside.md")).unwrap();
        assert_eq!(kept.file_name().unwrap(), "Outside.md");
        assert!(kept.starts_with(root.path().canonicalize().unwrap()));
        assert_ne!(kept.canonicalize().unwrap(), kept);
    }

    #[test]
    fn retargeted_link_drops_cached_source_and_alias() {
        use crate::vault::warm::reconcile_parallel;
        let root = vault();
        let outside = vault();
        fs::write(
            root.path().join("Real.md"),
            "---\naliases: [Inside alias]\n---\nInside body",
        )
        .unwrap();
        fs::write(outside.path().join("Private.md"), "# Private source").unwrap();
        let link = root.path().join("Linked.md");
        symlink("Real.md", &link).unwrap();
        let (before_vault, before, _) =
            reconcile_parallel(root.path(), None, false, &mut |_, _| Ok(())).unwrap();
        assert!(before.source("Linked.md").unwrap().contains("Inside body"));

        fs::remove_file(&link).unwrap();
        symlink(outside.path().join("Private.md"), &link).unwrap();
        assert_eq!(
            unavailable_reason(&before_vault.read_note("Linked.md").unwrap_err()),
            Some(UnavailableNoteLink::OutsideVault)
        );
        let (after_vault, after, _) =
            reconcile_parallel(root.path(), Some(&before), false, &mut |_, _| Ok(())).unwrap();
        assert!(after_vault
            .notes
            .iter()
            .any(|note| note.path == "Linked.md"));
        assert_eq!(after_vault.resolve("Linked").path(), None);
        assert_eq!(after_vault.resolve("Inside alias").path(), Some("Real.md"));
        assert!(after.source("Linked.md").is_none());
    }

    #[test]
    fn outside_snapshot_is_explicit_session_only_and_checks_the_target_revision() {
        use crate::{render, vault::warm::reconcile_parallel_prioritized_with_inventory};
        let fixture = vault();
        let root = fixture.path().join("vault");
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let target = fixture.path().join("private.md");
        let replacement = fixture.path().join("replacement.md");
        let modified = fixture.path().join("modified.md");
        let link = root.join("Outside.md");
        let old_link = root.join("Retarget.md");
        let rel = "Outside.md";
        let secret = "# Outsidequartz\n\n[[Start]]";
        fs::write(&target, secret).unwrap();
        fs::write(&replacement, "# Replacement").unwrap();
        fs::write(&modified, "# Original").unwrap();
        fs::write(root.join("Start.md"), "# Public\n\n[[Outside]]").unwrap();
        symlink(&target, &link).unwrap();
        symlink(&target, &old_link).unwrap();
        symlink(&modified, root.join("Modified.md")).unwrap();
        fs::hard_link(&replacement, fixture.path().join("hardlink.md")).unwrap();
        symlink(&replacement, root.join("Hardlinked.md")).unwrap();
        fs::write(fixture.path().join("retarget.md"), "# Retarget").unwrap();
        let session = std::sync::OnceLock::new();
        let (vault, bank, _) = reconcile_parallel_prioritized_with_inventory(
            &root,
            None,
            false,
            &[],
            &mut |_, _| Ok(()),
            |_| {
                assert!(
                    session.get().is_some(),
                    "capability precedes metadata publication"
                );
                Ok(())
            },
            Some(&session),
        )
        .unwrap();
        let snapshot = session.get().unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            fs::File::options()
                .read(true)
                .share_mode(0)
                .open(&target)
                .unwrap();
        }
        assert!(!snapshot.contains(&root, "Hardlinked.md"));
        assert_eq!(
            snapshot.read_explicitly_opened(&root, rel).unwrap().text,
            secret
        );
        assert!(vault.read_note("Start.md").unwrap().contains("Public"));

        for (entry, refused) in [
            ("vault read", vault.read_note(rel).is_err()),
            ("vault display", vault.read_note_display(rel).is_err()),
            (
                "raw source bytes",
                crate::vault::read_note_source_bytes(&root, &link).is_err(),
            ),
            (
                "title prefix",
                crate::vault::read_note_source_prefix(&root, &link, 16).is_err(),
            ),
            (
                "MCP/agent source",
                render::note_source(&vault, rel).is_err(),
            ),
            (
                "Reader preview",
                render::reader_document(&vault, rel).is_err(),
            ),
            ("Reader source", render::reader_source(&vault, rel).is_err()),
            (
                "HTML export",
                render::render_html(&vault, rel, "InspiredGitHub").is_err(),
            ),
            (
                "profile export",
                crate::html_profile::render_note(&vault, rel).is_err(),
            ),
            ("source bank", bank.source(rel).is_none()),
            ("backlinks", vault.backlinks("Start.md").is_empty()),
            ("wiki resolution", vault.resolve("Outside").path().is_none()),
            (
                "Markdown resolution",
                vault
                    .resolve_markdown("Outside.md", "Start.md")
                    .path()
                    .is_none(),
            ),
        ] {
            assert!(refused, "{entry} exposed the outside note");
        }
        for (target, wiki) in [("Outside", true), ("Outside.md", false)] {
            let authored = crate::document_links::prepared::LinkIdentity {
                from: "Start.md".into(),
                target: target.into(),
                wiki,
                url: String::new(),
            };
            assert!(
                crate::document_links::outside_note_action(&vault, snapshot, &authored).is_some()
            );
        }
        let searcher =
            crate::search::Searcher::build(&vault, &fixture.path().join("index")).unwrap();
        assert!(!searcher.search("Public", 10).unwrap().is_empty());
        assert!(searcher.search("Outsidequartz", 10).unwrap().is_empty());
        let cache = fixture.path().join("cache");
        bank.save(&cache).unwrap();
        let loaded = crate::vault::warm::Snapshot::load(&cache, &root).unwrap();
        assert!(loaded.source(rel).is_none());
        assert!(crate::vault::warm::remember_primary(&cache, &root, rel).is_err());
        assert!(loaded.vault().read_note(rel).is_err());

        symlink(&target, root.join("Late.md")).unwrap();
        fs::remove_file(&old_link).unwrap();
        symlink(fixture.path().join("retarget.md"), &old_link).unwrap();
        fs::write(&modified, "# Edited in place with a different size").unwrap();
        snapshot.revalidate(&root);
        assert!(snapshot.contains(&root, rel));
        for path in ["Late.md", "Retarget.md", "Modified.md"] {
            assert!(!snapshot.contains(&root, path));
            assert!(
                snapshot.read_explicitly_opened(&root, path).is_err(),
                "{path}"
            );
        }
        // Leave the original symlink intact while replacing the file behind it.
        fs::rename(&target, fixture.path().join("retired.md")).unwrap();
        fs::write(&target, "# Different file at the opening path").unwrap();
        assert!(snapshot.read_explicitly_opened(&root, rel).is_err());
        let reopened = std::sync::OnceLock::new();
        reconcile_parallel_prioritized_with_inventory(
            &root,
            Some(&bank),
            false,
            &[],
            &mut |_, _| Ok(()),
            |_| Ok(()),
            Some(&reopened),
        )
        .unwrap();
        assert_eq!(
            reopened
                .get()
                .unwrap()
                .read_explicitly_opened(&root, rel)
                .unwrap()
                .text,
            "# Different file at the opening path"
        );
    }

    #[cfg(unix)]
    #[test]
    fn warm_reconcile_with_fifo_symlink_note_finishes() {
        use crate::vault::warm::reconcile_parallel;
        let root = vault();
        fs::write(root.path().join("First.md"), "first note\n").unwrap();
        let fifo = root.path().join("pipe");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        symlink(&fifo, root.path().join("Linked.md")).unwrap();
        let started = std::time::Instant::now();
        reconcile_parallel(root.path(), None, true, &mut |_, _| Ok(())).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn fifo_symlink_stays_unavailable_without_blocking_reads() {
        let root = vault();
        let fifo = root.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success(),
            "mkfifo failed"
        );
        symlink(&fifo, root.path().join("Linked.md")).unwrap();
        assert!(matches!(
            classify(root.path(), &root.path().join("Linked.md")),
            LinkKind::Unavailable
        ));
        let started = std::time::Instant::now();
        assert!(read_note_bytes(root.path(), &root.path().join("Linked.md")).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn dangling_and_directory_cycles_do_not_fail_the_scan() {
        let root = vault();
        fs::write(root.path().join("Only.md"), "only note\n").unwrap();
        symlink("missing-target.md", root.path().join("Dangling.md")).unwrap();
        symlink_dir(root.path(), root.path().join("loop")).unwrap();
        symlink("Loop-b.md", root.path().join("Loop-a.md")).unwrap();
        symlink("Loop-a.md", root.path().join("Loop-b.md")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("Hidden.md"), "not in the vault\n").unwrap();
        symlink_dir(outside.path(), root.path().join("escaped")).unwrap();
        let scanned = Vault::scan(root.path()).unwrap();
        let paths: Vec<_> = scanned
            .notes
            .iter()
            .map(|note| note.path.as_str())
            .collect();
        assert!(paths.contains(&"Only.md"), "{paths:?}");
        assert!(paths.contains(&"Dangling.md"), "{paths:?}");
        assert!(
            !paths.iter().any(|path| path.contains("Hidden")),
            "{paths:?}"
        );
        assert!(!scanned.entries.iter().any(|entry| entry.path == "loop"));
        assert!(!scanned.entries.iter().any(|entry| entry.path == "escaped"));
        assert!(scanned.read_note("Dangling.md").is_err());
        for link in ["Loop-a.md", "Loop-b.md"] {
            assert!(paths.contains(&link), "{paths:?}");
            assert!(scanned.read_note(link).is_err());
        }
    }
}
