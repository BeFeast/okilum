//! Explicit ordinary-note filesystem operations; never part of the reader protocol.
use anyhow::{bail, Context, Result};
#[cfg(unix)]
use rustix::fs::{open, openat, Mode, OFlags};
#[cfg(unix)]
use std::fs::File;
use std::path::{Component, Path};

mod copy;
mod undo;
pub use copy::PreparedCopy;
pub use undo::CreatedItem;

/// Create an empty Markdown note exclusively in an existing real folder.
/// Walk relative directories through descriptors: symlink substitution cannot
/// redirect creation, and O_EXCL rejects even dangling destination symlinks.
/// On a sync error the created file is retained, never unlinked behind a writer.
pub fn create(root: &Path, relative: &Path) -> Result<()> {
    create_with_source(root, relative, b"")
}

/// Publish a complete recovered source with NOREPLACE; no partial destination.
pub fn create_with_source(root: &Path, relative: &Path, source: &[u8]) -> Result<()> {
    let parts = creation_parts(relative)?;
    if !relative
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
    {
        bail!("Use a Markdown (.md) filename");
    }
    publish_created(root, relative, source, &parts, None).map(drop)
}

/// Like [`create_with_source`] into `folder`, a folder this process created,
/// and return the receipt of the file this call published (#3400). Nothing is
/// written when the folder at that path is no longer the one in `folder`'s
/// receipt (another writer replaced it). The receipt's identity is read from
/// the prepared file's handle before its no-replace publication, never from
/// the published name; `None` when it cannot be read, so Undo keeps the file.
pub fn create_with_source_receipted(
    root: &Path,
    relative: &Path,
    source: &[u8],
    folder: &CreatedItem,
) -> Result<CreatedItem> {
    let parts = creation_parts(relative)?;
    if !relative
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
    {
        bail!("Use a Markdown (.md) filename");
    }
    let parent = relative.parent().context("Missing destination folder")?;
    let expected = (folder.source.is_none()
        && Path::new(&folder.relative) == parent)
        .then(|| folder.identity())
        .flatten()
        .with_context(|| {
            format!(
                "{} could not be identified as the folder just created; nothing was written into it",
                crate::vault::note_path(parent)
            )
        })?;
    let identity = publish_created(root, relative, source, &parts, Some(expected))?;
    Ok(CreatedItem::made(
        crate::vault::note_path(relative),
        Some(source.to_vec()),
        identity,
    ))
}

/// Publish exact attachment bytes through the same guarded NOREPLACE writer.
/// No directory creation, overwrite, note-template expansion or protocol entry.
pub fn create_attachment_with_source(root: &Path, relative: &Path, source: &[u8]) -> Result<()> {
    let parts = creation_parts(relative)?;
    publish_created(root, relative, source, &parts, None).map(drop)
}

fn creation_parts(relative: &Path) -> Result<Vec<Component<'_>>> {
    if crate::vault::service_path(relative) {
        bail!("Service files are not note creation targets");
    }
    let parts: Vec<_> = relative.components().collect();
    if parts.is_empty() || parts.iter().any(|p| !matches!(p, Component::Normal(_))) {
        bail!("Choose a filename inside the open folder");
    }
    Ok(parts)
}

/// Returns the identity of the published file, read from its prepared handle,
/// when it can be read. With `expected_folder`, refuses before writing when
/// the destination folder is not that object.
// Each platform uses its validated path representation.
#[allow(unused_variables)]
fn publish_created(
    root: &Path,
    relative: &Path,
    source: &[u8],
    parts: &[Component<'_>],
    expected_folder: Option<&okilum_write_authority::FolderIdentity>,
) -> Result<Option<okilum_write_authority::FolderIdentity>> {
    let parent = relative.parent().context("Missing destination folder")?;
    crate::vault_mutation::validate_directories(root, parent, false)?;
    let _scope = okilum_write_authority::operation(root)?;
    let _admission = okilum_write_authority::operation_for_directory(&root.join(parent))?;
    #[cfg(windows)]
    {
        // Validate the original root before canonicalization can follow links.
        let _root = crate::windows_files::Directory::open(root)?;
        let folder = crate::windows_files::Directory::open(
            &root.join(relative.parent().context("Missing destination folder")?),
        )?;
        if let Some(expected) = expected_folder {
            anyhow::ensure!(
                folder.folder_identity().ok().as_ref() == Some(expected),
                "The folder was replaced after it was created; nothing was written into it"
            );
        }
        return folder.create_identified(
            relative
                .file_name()
                .context("Missing destination filename")?,
            source,
        );
    }
    #[cfg(unix)]
    {
        crate::unix_publish::register_vault(root)?;
        let mut folder = open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        for part in &parts[..parts.len() - 1] {
            folder = openat(
                &folder,
                part.as_os_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .context("Choose an existing real folder, not a symbolic link")?;
        }
        if let Some(expected) = expected_folder {
            let opened = File::from(folder);
            anyhow::ensure!(
                okilum_write_authority::FolderIdentity::from_file(&opened)
                    .ok()
                    .as_ref()
                    == Some(expected),
                "The folder was replaced after it was created; nothing was written into it"
            );
            folder = opened.into();
        }
        let temporary = format!(".okilum-create-{}", uuid::Uuid::new_v4());
        let file = openat(
            &folder,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )
        .context("Cannot create note: the name may already exist or the folder is not writable")?;
        let result = (|| -> Result<Option<okilum_write_authority::FolderIdentity>> {
            use std::io::Write;
            let mut file = File::from(file);
            file.write_all(source)?;
            file.sync_all()?;
            // The receipt: this file object, before anyone can see its name.
            let identity = okilum_write_authority::FolderIdentity::from_file(&file).ok();
            crate::unix_publish::no_replace(
                &folder,
                std::ffi::OsStr::new(&temporary),
                &folder,
                parts.last().unwrap().as_os_str(),
            )
            .context("Cannot create note: destination already exists or cannot be written")?;
            Ok(identity)
        })();
        if result.is_err() {
            let _ = rustix::fs::unlinkat(&folder, temporary.as_str(), rustix::fs::AtFlags::empty());
        }
        let identity = result?;
        File::from(folder)
            .sync_all()
            .context("The new file exists, but its folder could not be synced")?;
        Ok(identity)
    }
}

#[cfg(all(test, unix))]
mod attachment_writer_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn exact_binary_publication_and_note_wrapper_guard() {
        let vault = tempfile::tempdir().unwrap();
        std::fs::create_dir(vault.path().join("assets")).unwrap();
        let relative = Path::new("assets/payload.bin");
        let bytes = b"\0binary\xff\r\n";
        assert!(create_with_source(vault.path(), relative, bytes).is_err());
        assert!(!vault.path().join(relative).exists());
        create_attachment_with_source(vault.path(), relative, bytes).unwrap();
        assert_eq!(std::fs::read(vault.path().join(relative)).unwrap(), bytes);
        assert!(create_attachment_with_source(vault.path(), relative, b"replacement").is_err());
        assert_eq!(std::fs::read(vault.path().join(relative)).unwrap(), bytes);
        create_with_source(vault.path(), Path::new("note.md"), b"note").unwrap();
        assert_eq!(
            std::fs::read(vault.path().join("note.md")).unwrap(),
            b"note"
        );
    }

    #[test]
    fn attachment_guards_reject_paths_service_files_and_symlink_redirection() {
        let vault = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        for path in ["../outside.bin", "/absolute.bin", ".obsidian/file.bin"] {
            assert!(
                create_attachment_with_source(vault.path(), Path::new(path), b"bytes").is_err()
            );
        }
        symlink(outside.path(), vault.path().join("link")).unwrap();
        assert!(
            create_attachment_with_source(vault.path(), Path::new("link/file.bin"), b"bytes")
                .is_err()
        );
        symlink(
            outside.path().join("missing.bin"),
            vault.path().join("dangling.bin"),
        )
        .unwrap();
        assert!(
            create_attachment_with_source(vault.path(), Path::new("dangling.bin"), b"bytes")
                .is_err()
        );
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        std::fs::create_dir(vault.path().join("real")).unwrap();
        create_attachment_with_source(vault.path(), Path::new("real/file.bin"), b"bytes").unwrap();
        assert_eq!(
            std::fs::read(vault.path().join("real/file.bin")).unwrap(),
            b"bytes"
        );
    }

    #[test]
    fn failed_shared_publish_has_no_partial_destination() {
        let vault = tempfile::tempdir().unwrap();
        let target = Path::new("file.bin");
        assert!(crate::unix_publish::inject(rustix::io::Errno::ACCESS, || {
            create_attachment_with_source(vault.path(), target, b"exact binary")
        })
        .is_err());
        assert!(!vault.path().join(target).exists());
        create_attachment_with_source(vault.path(), target, b"exact binary").unwrap();
        assert_eq!(
            std::fs::read(vault.path().join(target)).unwrap(),
            b"exact binary"
        );
    }
}

/// Validate typed sidebar paths before any filesystem writes. Empty, absolute,
/// dot and parent segments are errors rather than silently normalized names.
pub fn typed_path(parent: &Path, name: &str, directory: bool) -> Result<std::path::PathBuf> {
    if name.is_empty()
        || name.split('/').any(|p| {
            p.is_empty()
                || p == "."
                || p == ".."
                || p.trim() != p
                || p.chars().any(|c| c.is_control() || c == '\\')
        })
    {
        bail!("Enter a name or a path such as Folder/Name. Avoid blank names, . and ..");
    }
    if parent
        .components()
        .any(|p| !matches!(p, Component::Normal(_)))
    {
        bail!("Choose a folder inside the vault");
    }
    let mut relative = parent.join(name);
    if !directory
        && !relative
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
    {
        let filename = relative
            .file_name()
            .context("Enter a filename")?
            .to_string_lossy();
        relative.set_file_name(format!("{filename}.md"));
    }
    relative.to_str().context("Use a UTF-8 filename")?;
    // Filesystem joins introduce native separators. Everything published as a
    // vault identity (including immediate tree updates) uses the scanner's form.
    Ok(crate::vault::note_path(&relative).into())
}

/// Create intermediate real directories via descriptors. Existing final folders
/// are an error for New Folder; intermediate existing folders are allowed.
pub fn create_folders(root: &Path, relative: &Path, exclusive_last: bool) -> Result<()> {
    create_folders_receipted(root, relative, exclusive_last).map(drop)
}

/// Like [`create_folders`], and return a receipt for each folder this call
/// itself made, outermost first (#3400). A folder found already present,
/// including one another writer made a moment ago, gets none. The receipt's
/// identity is the one read from the made folder's own handle before its
/// no-replace publication; a folder made without a readable identity gets
/// none either, so Undo never takes a folder it cannot prove it made.
pub fn create_folders_receipted(
    root: &Path,
    relative: &Path,
    exclusive_last: bool,
) -> Result<Vec<CreatedItem>> {
    if relative
        .components()
        .any(|p| !matches!(p, Component::Normal(_)))
    {
        bail!("Choose a folder inside the vault");
    }
    crate::vault_mutation::validate_directories(root, relative, true)?;
    let _scope = okilum_write_authority::operation(root)?;
    let _admission = okilum_write_authority::operation_for_directory(&root.join(relative))?;
    // A deleted registered folder this create brings back is re-registered;
    // one that reappeared outside the app still asks for Retry (#3272).
    let parts: Vec<_> = relative.components().collect();
    okilum_write_authority::create_folders_in_operation(|made| {
        let mut receipts = Vec::new();
        make_folders(root, relative, exclusive_last, made, &mut receipts)?;
        #[cfg(test)]
        AFTER_MAKE_FOLDERS.with(|hook| {
            if let Some(hook) = hook.take() {
                hook();
            }
        });
        Ok(receipts
            .into_iter()
            .map(|(level, identity)| {
                let path: std::path::PathBuf = parts[..=level].iter().collect();
                CreatedItem::made(crate::vault::note_path(&path), None, Some(identity))
            })
            .collect())
    })
}

#[cfg(test)]
thread_local! {
    /// Runs after the create step made its folders and closed their handles,
    /// before any re-register step reads them (#3272).
    static AFTER_MAKE_FOLDERS: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
    #[cfg(unix)]
    static BEFORE_FOLDER_IDENTITY: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// Each level is created non-recursively; only a level whose own create call
/// succeeded is recorded in `made`, with the identity read from a handle of
/// the folder that call made (#3272). Read the identity from the prepared
/// folder before no-replace publication. If the identity cannot be read or
/// exclusive rename is unsupported, keep the old binding for Retry.
fn make_folders(
    root: &Path,
    relative: &Path,
    exclusive_last: bool,
    made: &mut okilum_write_authority::CreatedFolders,
    receipts: &mut Vec<(usize, okilum_write_authority::FolderIdentity)>,
) -> Result<()> {
    #[cfg(windows)]
    {
        let mut folder = crate::windows_files::Directory::open(root)?;
        let parts: Vec<_> = relative.components().collect();
        for (index, part) in parts.iter().enumerate() {
            let path = folder.path().join(part.as_os_str());
            match std::fs::symlink_metadata(&path) {
                Ok(_) if exclusive_last && index + 1 == parts.len() => {
                    bail!("The destination already exists")
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if let Some(identity) = folder.create_directory_identified(part.as_os_str())? {
                        receipts.push((index, identity.clone()));
                        made.record(&path, identity);
                    }
                }
                Err(error) => return Err(error.into()),
            }
            folder = crate::windows_files::Directory::open(&path)?;
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut folder = open(root, flags, Mode::empty())?;
        let mut parts = relative.components().enumerate().peekable();
        let mut path = root.to_path_buf();
        while let Some((index, part)) = parts.next() {
            let name = part.as_os_str();
            path.push(name);
            let exclusive = exclusive_last && parts.peek().is_none();
            let open_child = || openat(&folder, name, flags, Mode::empty());
            folder = match open_child() {
                Ok(_) if exclusive => bail!("The destination already exists"),
                Err(rustix::io::Errno::NOENT) => {
                    match create_unix_directory(&folder, name, flags) {
                        Ok(Some(identity)) => {
                            receipts.push((index, identity.clone()));
                            made.record(&path, identity);
                        }
                        Ok(None) => {}
                        Err(rustix::io::Errno::EXIST) if !exclusive => {}
                        Err(error) => {
                            return Err(error)
                                .context("Cannot create folder: the name may already exist");
                        }
                    }
                    open_child()
                }
                existing => existing,
            }
            .context("Choose a real folder, not a symbolic link")?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn create_unix_directory(
    parent: &rustix::fd::OwnedFd,
    name: &std::ffi::OsStr,
    flags: OFlags,
) -> rustix::io::Result<Option<okilum_write_authority::FolderIdentity>> {
    use rustix::fs::{fsync, mkdirat, unlinkat, AtFlags, RenameFlags};

    let staging = format!(".okilum-create-{}", uuid::Uuid::new_v4());
    let staging = std::ffi::OsStr::new(&staging);
    let mode = Mode::from_bits_truncate(0o755);
    mkdirat(parent, staging, mode)?;
    #[cfg(test)]
    BEFORE_FOLDER_IDENTITY.with(|hook| {
        if let Some(hook) = hook.take() {
            hook();
        }
    });
    let staged = openat(parent, staging, flags, Mode::empty())
        .ok()
        .map(File::from);
    let identity = staged
        .as_ref()
        .and_then(|folder| okilum_write_authority::FolderIdentity::from_file(folder).ok());
    // Never derive a creation identity from the published name. A sync client
    // can replace it with another real directory as soon as it appears.
    let identity = match crate::unix_publish::flagged_rename(
        parent,
        staging,
        parent,
        name,
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => identity,
        Err(error) => {
            unlinkat(parent, staging, AtFlags::REMOVEDIR)?;
            if !crate::unix_publish::unsupported(error) {
                return Err(error);
            }
            // mkdirat itself is exclusive. Without exclusive rename there is
            // no reliable identity to record, so leave rebind to Retry.
            mkdirat(parent, name, mode)?;
            None
        }
    };
    fsync(parent)?;
    Ok(identity)
}

/// Create-only publication with an explicit vault template and draft protection.
/// Intermediate folders may remain if later publication fails.
pub fn create_from_template(
    root: &Path,
    relative: &Path,
    now: time::OffsetDateTime,
    drafts: &Path,
    catalog: &crate::note_templates::Catalog,
    selected: Option<&str>,
) -> Result<String> {
    relative.to_str().context("Use a UTF-8 filename")?;
    let name = crate::vault::note_path(relative);
    let checked = typed_path(Path::new(""), &name, false)?;
    if checked != relative {
        bail!("Use a Markdown (.md) filename");
    }
    let parent = relative.parent().context("Choose a note filename")?;
    crate::vault_mutation::validate_directories(root, parent, true)?;
    let _scope = okilum_write_authority::operation(root)?;
    let _admission = okilum_write_authority::operation_for_directory(&root.join(parent))?;
    if catalog.contains_target(relative) {
        bail!("Choose a note destination outside the templates folder");
    }
    let current = catalog.reload(root)?;
    if &current != catalog {
        bail!("Templates changed. Cancel and choose New File again");
    }
    let title = relative
        .file_stem()
        .and_then(|s| s.to_str())
        .context("Use a UTF-8 title")?;
    let source = catalog.source(root, selected, title, now)?;
    create_folders(root, parent, false)?;
    let _reservation =
        crate::file_editor::FileEditor::reserve_destination(&root.join(relative), drafts)?;
    create_with_source(root, relative, source.as_bytes())?;
    Ok(source)
}

/// Where typing starts in a newly created note: after its frontmatter and its
/// first heading line, past blank lines; the end of the note when nothing
/// follows (#1117). Never before the frontmatter.
pub fn body_start(source: &str) -> usize {
    let mut lines = source.split_inclusive('\n').peekable();
    let mut at = 0;
    let bare = |line: &str| line.trim_end_matches(['\n', '\r']).to_owned();
    if lines.peek().map(|line| bare(line)).as_deref() == Some("---") {
        at += lines.next().map_or(0, str::len);
        let mut closed = false;
        for line in lines.by_ref() {
            at += line.len();
            if matches!(bare(line).as_str(), "---" | "...") {
                closed = true;
                break;
            }
        }
        if !closed {
            return source.len();
        }
    }
    let skip_blank = |lines: &mut std::iter::Peekable<std::str::SplitInclusive<'_, char>>,
                      at: &mut usize| {
        while let Some(line) = lines.peek().filter(|line| line.trim().is_empty()) {
            *at += line.len();
            lines.next();
        }
    };
    skip_blank(&mut lines, &mut at);
    if lines.peek().is_some_and(|line| line.starts_with('#')) {
        at += lines.next().map_or(0, str::len);
        skip_blank(&mut lines, &mut at);
    }
    at.min(source.len())
}

#[cfg(test)]
mod folder_creation_tests {
    use super::*;

    #[test]
    fn new_folder_replaced_after_its_create_still_requires_retry() {
        let (temp, root, child) = deleted_promoted_child();
        let (swapped, replaced) = (child.clone(), temp.path().join("created-child"));
        AFTER_MAKE_FOLDERS.with(|hook| {
            hook.set(Some(Box::new(move || {
                // Sync replaces the folder New Folder just made.
                std::fs::rename(&swapped, &replaced).unwrap();
                std::fs::create_dir(&swapped).unwrap();
            })))
        });
        create_folders(&root, Path::new("child"), true).unwrap();
        assert!(temp.path().join("created-child").is_dir());
        assert_retry_required(&root, &child);
    }

    #[cfg(unix)]
    #[test]
    fn new_folder_replaced_before_identity_capture_still_requires_retry() {
        let (temp, root, child) = deleted_promoted_child();

        let replacement = temp.path().join("sync-replacement");
        std::fs::create_dir(&replacement).unwrap();
        let destination = child.clone();
        let displaced = temp.path().join("displaced");
        BEFORE_FOLDER_IDENTITY.with(|hook| {
            hook.set(Some(Box::new(move || {
                if destination.exists() {
                    std::fs::rename(&destination, displaced).unwrap();
                }
                std::fs::rename(replacement, destination).unwrap();
            })));
        });
        create_folders(&root, Path::new("child"), false).unwrap();
        assert!(child.is_dir());
        assert_retry_required(&root, &child);
        assert_no_staging(&root);
    }

    #[test]
    fn new_folder_made_by_the_app_is_still_re_registered() {
        let (_temp, root, child) = deleted_promoted_child();
        create_folders(&root, Path::new("child/inner"), false).unwrap();
        create(&root, Path::new("child/inner/new.md")).unwrap();
        create(&root, Path::new("child/new.md")).unwrap();
        assert!(child.join("new.md").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn new_folder_without_exclusive_rename_still_requires_retry() {
        use rustix::io::Errno;

        for unsupported in [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP] {
            let (_temp, root, child) = deleted_promoted_child();
            crate::unix_publish::inject(unsupported, || {
                create_folders(&root, Path::new("child"), true).unwrap();
            });
            assert!(child.is_dir());
            assert_no_staging(&root);
            assert_retry_required(&root, &child);
        }
    }

    fn deleted_promoted_child() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let child = root.join("child");
        std::fs::create_dir_all(&child).unwrap();
        okilum_write_authority::Authority::for_root(&child).unwrap();
        okilum_write_authority::Authority::for_root(&root).unwrap();
        std::fs::rename(&child, temp.path().join("deleted-child")).unwrap();
        (temp, root, child)
    }

    fn assert_retry_required(root: &Path, child: &Path) {
        let error = create(root, Path::new("child/new.md")).unwrap_err();
        let replaced =
            okilum_write_authority::replaced_root(&error).unwrap_or_else(|| panic!("{error:#}"));
        assert_eq!(replaced, child.canonicalize().unwrap());
        assert!(!child.join("new.md").exists());
        okilum_write_authority::Authority::rebind_replaced_root(&replaced).unwrap();
        create(root, Path::new("child/new.md")).unwrap();
        assert!(child.join("new.md").is_file());
    }

    #[cfg(unix)]
    fn assert_no_staging(root: &Path) {
        assert!(!std::fs::read_dir(root).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(b".okilum-create-")));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn nested_archive(root: &Path) {
        std::fs::create_dir_all(root.join("Archive vault/Notes")).unwrap();
        std::fs::write(root.join("Archive vault/.brain-read-only"), "").unwrap();
    }

    #[test]
    fn vd4_review_root_hold_precedes_admission_of_an_archive_target() {
        let root = tempfile::tempdir().unwrap();
        nested_archive(root.path());
        let authority = okilum_write_authority::Authority::for_root(root.path()).unwrap();
        let hold = authority.begin_drain("vd4-root-hold").unwrap();
        let errors = [
            create(root.path(), Path::new("Archive vault/Notes/New.md")).unwrap_err(),
            create_folders(root.path(), Path::new("Archive vault/Notes/New"), true).unwrap_err(),
        ];
        let token = hold.token().clone();
        hold.release(&token).unwrap();
        for error in errors {
            assert!(error.to_string().contains("writer hold"), "{error:#}");
        }
    }

    #[test]
    fn vd4_review_creation_rejects_a_directory_symlink_before_archive_admission() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        nested_archive(outside.path());
        std::os::unix::fs::symlink(
            outside.path().join("Archive vault/Notes"),
            root.path().join("alias"),
        )
        .unwrap();
        for error in [
            create(root.path(), Path::new("alias/New.md")).unwrap_err(),
            create_folders(root.path(), Path::new("alias/New"), true).unwrap_err(),
        ] {
            assert!(error.to_string().contains("symbolic link"), "{error:#}");
        }
        assert!(!outside.path().join("Archive vault/Notes/New").exists());
        assert!(!outside.path().join("Archive vault/Notes/New.md").exists());
    }

    #[test]
    fn nested_archive_refuses_create() {
        let root = tempfile::tempdir().unwrap();
        nested_archive(root.path());
        let relative = Path::new("Archive vault/Notes/New.md");
        let error = create(root.path(), relative).unwrap_err();
        assert!(error.to_string().contains("read-only archive"), "{error:#}");
        assert!(!root.path().join(relative).exists());
    }

    #[test]
    fn nested_archive_refuses_create_folders() {
        let root = tempfile::tempdir().unwrap();
        nested_archive(root.path());
        let relative = Path::new("Archive vault/Notes/New/Subfolder");
        let error = create_folders(root.path(), relative, true).unwrap_err();
        assert!(error.to_string().contains("read-only archive"), "{error:#}");
        assert!(!root.path().join("Archive vault/Notes/New").exists());
    }

    #[test]
    fn nested_archive_refuses_create_from_template() {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        nested_archive(root.path());
        let relative = Path::new("Archive vault/Notes/New/Templated.md");
        let error = create_note(root.path(), relative, state.path()).unwrap_err();
        assert!(error.to_string().contains("read-only archive"), "{error:#}");
        assert!(!root.path().join("Archive vault/Notes/New").exists());
        assert!(std::fs::read_dir(state.path()).unwrap().next().is_none());
    }

    fn create_note(root: &Path, relative: &Path, state: &Path) -> Result<String> {
        let catalog = crate::note_templates::Catalog::load(root)?;
        let selected = catalog.default_file();
        create_from_template(
            root,
            relative,
            time::macros::datetime!(2026-10-05 09:07 UTC),
            state,
            &catalog,
            selected.as_deref(),
        )
    }
    #[test]
    fn typing_in_a_new_note_starts_after_its_frontmatter_and_heading() {
        fn at(source: &str) -> &str {
            &source[..body_start(source)]
        }
        // A front matter template: the caret is on the line after the H1.
        let note = "---\ntype: Note\ncreated: 2026-10-05\n---\n\n# Привет 🧠\n";
        assert_eq!(body_start(note), note.len());
        // A template body starts after the heading and its blank line.
        let body = "---\ntype: Note\n---\n\n# T\n\nTemplate body\n";
        assert!(body[body_start(body)..].starts_with("Template body"));
        assert!(at(body).starts_with("---"));
        // CRLF, no frontmatter, no heading, unclosed frontmatter.
        let crlf = "---\r\na: 1\r\n---\r\n# T\r\nx";
        assert_eq!(&crlf[body_start(crlf)..], "x");
        assert_eq!(body_start("# T\n"), "# T\n".len());
        assert_eq!(body_start("plain"), 0);
        assert_eq!(body_start("---\nopen"), "---\nopen".len());
    }

    /// #1394: a catalog loaded with a folder chosen in Settings is reloaded
    /// with that folder, not with the default, so creating a note works.
    #[test]
    fn a_folder_chosen_in_settings_survives_the_reload_before_create() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("templates")).unwrap();
        std::fs::write(root.join("templates/Note.md"), "# {{title}}\nchosen\n").unwrap();
        let catalog =
            crate::note_templates::Catalog::load_with_folder(root, Some("templates")).unwrap();
        assert!(!catalog.missing());
        let selected = catalog.default_file();
        let source = create_from_template(
            root,
            Path::new("A.md"),
            time::macros::datetime!(2026-10-18 09:07 UTC),
            state.path(),
            &catalog,
            selected.as_deref(),
        )
        .unwrap();
        assert_eq!(source, "# A\nchosen\n");
        // A chosen folder that is not there: no template, and it says so.
        let gone =
            crate::note_templates::Catalog::load_with_folder(root, Some("elsewhere")).unwrap();
        assert!(gone.missing());
        assert!(gone.default_file().is_none());
        let plain = create_from_template(
            root,
            Path::new("B.md"),
            time::macros::datetime!(2026-10-18 09:07 UTC),
            state.path(),
            &gone,
            None,
        )
        .unwrap();
        assert_eq!(plain, "# B\n");
        // The default folder missing is normal and not reported.
        assert!(!crate::note_templates::Catalog::load(root)
            .unwrap()
            .missing());
    }

    #[test]
    fn configured_template_publication_is_lossless_and_create_only() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rel = typed_path(Path::new(""), "A/B/Привет 🧠", false).unwrap();
        let source = create_note(root, &rel, state.path()).unwrap();
        // No front matter nobody wrote (#1352); a Note.md template still applies.
        assert_eq!(source, "# Привет 🧠\n");
        std::fs::create_dir_all(root.join("@Schema/Templates")).unwrap();
        std::fs::write(
            root.join("@Schema/Templates/Note.md"),
            "\u{feff}# {{title}}\r\n{{date:DD.MM.YYYY}} {{time:HH:mm}} {{unknown}}\r\n",
        )
        .unwrap();
        std::fs::write(
            root.join("A/_template.md"),
            "old mechanism must not be used",
        )
        .unwrap();
        assert_eq!(
            create_note(root, Path::new("A/{{date}}.md"), state.path()).unwrap(),
            "\u{feff}# {{date}}\r\n05.10.2026 09:07 {{unknown}}\r\n"
        );
        assert!(create_note(root, &rel, state.path()).is_err());
        assert_eq!(std::fs::read_to_string(root.join(&rel)).unwrap(), source);
        assert!(create_note(root, Path::new("@Schema/Templates/new.md"), state.path()).is_err());
        std::fs::write(root.join("@Schema/Templates/Note.md"), [0xff]).unwrap();
        assert!(create_note(root, Path::new("invalid.md"), state.path()).is_err());
        assert!(!root.join("invalid.md").exists());
        for name in [
            "",
            "/abs",
            "../escape",
            "a/../escape",
            "a//b",
            "a/./b",
            "bad\nname",
        ] {
            assert!(typed_path(Path::new(""), name, false).is_err(), "{name:?}");
        }
        assert_eq!(
            typed_path(Path::new(""), "Meeting 1.2", false).unwrap(),
            Path::new("Meeting 1.2.md")
        );
        create_folders(root, Path::new("Empty/Nested"), true).unwrap();
        assert!(create_folders(root, Path::new("Empty/Nested"), true).is_err());
    }
    #[test]
    fn templates_and_nested_creation_reject_symlinks_and_orphan_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        assert!(create_note(root, Path::new("link/new/note.md"), state.path()).is_err());
        assert!(!outside.path().join("new").exists());
        std::fs::create_dir_all(root.join("@Schema/Templates")).unwrap();
        std::fs::write(root.join("@Schema/Templates/Note.md"), "template").unwrap();
        let catalog = crate::note_templates::Catalog::load(root).unwrap();
        std::fs::remove_file(root.join("@Schema/Templates/Note.md")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("absent.md"),
            root.join("@Schema/Templates/Note.md"),
        )
        .unwrap();
        assert!(create_from_template(
            root,
            Path::new("new.md"),
            time::macros::datetime!(2026-10-05 09:07 UTC),
            state.path(),
            &catalog,
            Some("Note.md")
        )
        .is_err());
        std::fs::remove_file(root.join("@Schema/Templates/Note.md")).unwrap();
        std::fs::write(root.join("note.md"), "base").unwrap();
        let mut editor =
            crate::file_editor::FileEditor::open(&root.join("note.md"), state.path()).unwrap();
        editor.set_text("recover me".into()).unwrap();
        drop(editor);
        std::fs::remove_file(root.join("note.md")).unwrap();
        assert!(create_note(root, Path::new("note.md"), state.path()).is_err());
        assert!(!root.join("note.md").exists());
    }

    #[test]
    fn unicode_creation_collision_and_first_save_recovery() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Notes")).unwrap();
        let rel = Path::new("Notes/Привет 🧠e\u{301}.md");
        create(dir.path(), rel).unwrap();
        let path = dir.path().join(rel);
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        let state = dir.path().join("drafts");
        let mut editor = crate::file_editor::FileEditor::open(&path, &state).unwrap();
        editor.set_text("first unsaved 🧠".into()).unwrap();
        drop(editor);
        assert!(crate::file_editor::FileEditor::has_unsaved_draft(&path, &state).unwrap());
        let mut editor = crate::file_editor::FileEditor::open(&path, &state).unwrap();
        assert_eq!(editor.text(), "first unsaved 🧠");
        assert_eq!(editor.save().unwrap(), crate::file_editor::Save::Saved);
        assert!(create(dir.path(), rel).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first unsaved 🧠");
    }
    #[test]
    fn concurrent_creation_has_one_winner_and_rejects_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::thread::scope(|scope| {
            let a = scope.spawn(|| create(root, Path::new("race.md")));
            let b = scope.spawn(|| create(root, Path::new("race.md")));
            assert_eq!(
                usize::from(a.join().unwrap().is_ok()) + usize::from(b.join().unwrap().is_ok()),
                1
            );
        });
        for rel in [
            "../escape.md",
            "/absolute.md",
            "absent/note.md",
            "wrong.txt",
        ] {
            assert!(create(root, Path::new(rel)).is_err());
        }
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        assert!(create(root, Path::new("link/note.md")).is_err());
        std::os::unix::fs::symlink(outside.path().join("absent.md"), root.join("dangling.md"))
            .unwrap();
        assert!(create(root, Path::new("dangling.md")).is_err());
        assert!(!outside.path().join("note.md").exists());
        assert!(!outside.path().join("absent.md").exists());
    }
}
