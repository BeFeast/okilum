//! Recoverable archival lifecycle for closed scratch drafts in application state.
use super::{
    discard::{real_directory, Target},
    *,
};
use anyhow::{ensure, Context as _};
use okilum_core::file_editor::FileEditor;
use okilum_shell_kit::draft_storage::ARCHIVE;
use std::{fs, io::ErrorKind};

pub const RESTORED: &str = ".okilum-draft-restored";
pub const DAY: u64 = 86_400;

fn real_or_missing(path: &Path) -> std::io::Result<bool> {
    match real_directory(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        result => result,
    }
}

pub fn files(root: &Path) -> impl Iterator<Item = PathBuf> {
    real_directory(root)
        .ok()
        .filter(|real| *real)
        .and_then(|_| fs::read_dir(root).ok())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let folder = entry.path();
            Some(folder.join(authoritative_document_name(&folder)?))
        })
}

pub fn eligible(target: &Target, now: u64, days: u32) -> anyhow::Result<bool> {
    let restored = match fs::symlink_metadata(target.folder().join(RESTORED)) {
        Ok(meta) if meta.is_file() => seconds(meta.modified()?),
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    if now.saturating_sub(restored) < DAY {
        return Ok(false);
    }
    let metadata = fs::symlink_metadata(&target.file)?;
    let modified = metadata.modified()?;
    let mut most_recent = seconds(modified).max(restored);
    let expiry = u64::from(days) * DAY;
    if metadata.len() != 0 && now.saturating_sub(most_recent) < expiry {
        return Ok(false);
    }
    let own = target.file.file_name().unwrap_or_default();
    let mut has_attachments = false;
    let mut directories = vec![target.folder().to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if !kind.is_file() && !kind.is_dir() {
                return Ok(false);
            }
            if kind.is_dir() {
                directories.push(entry.path());
            }
            if entry.path().parent() != Some(target.folder())
                || ![
                    own,
                    std::ffi::OsStr::new(META),
                    std::ffi::OsStr::new(RESTORED),
                ]
                .contains(&entry.file_name().as_os_str())
            {
                has_attachments = true;
                most_recent = most_recent.max(seconds(entry.metadata()?.modified()?));
            }
        }
    }
    // Give a newly created scratch a moment to reach its window.
    let empty =
        metadata.len() == 0 && !has_attachments && now.saturating_sub(seconds(modified)) >= 10;
    Ok((empty || now.saturating_sub(most_recent) >= expiry)
        && !retired(&target.session, target.folder()))
}

/// Rename the whole UUID folder on the same filesystem. Directory handles on
/// Unix keep the destination tied to the verified state directory.
fn relocate(target: &Target, destination: &str) -> anyhow::Result<()> {
    let source = target
        .folder()
        .parent()
        .context("Missing draft directory")?;
    let id = target
        .folder()
        .file_name()
        .context("Missing draft identifier")?;
    #[cfg(unix)]
    {
        use rustix::fs::{
            mkdirat, open, openat, renameat_with, statat, AtFlags, FileType, Mode, OFlags,
            RenameFlags,
        };
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let state = fs::File::from(open(&target.session, flags, Mode::empty())?);
        match mkdirat(&state, destination, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        let source = source
            .file_name()
            .context("Missing source directory name")?;
        let from = fs::File::from(openat(&state, source, flags, Mode::empty())?);
        let to = fs::File::from(openat(&state, destination, flags, Mode::empty())?);
        let stat = statat(&from, id, AtFlags::SYMLINK_NOFOLLOW)?;
        ensure!(
            FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
            "Invalid draft folder"
        );
        state.sync_all()?;
        renameat_with(&from, id, &to, id, RenameFlags::NOREPLACE)?;
        // The move has committed even if a later flush fails.
        for folder in [&from, &to] {
            if let Err(error) = folder.sync_all() {
                diagnostic_error!("Cannot flush draft relocation: {error}");
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
        let destination = target.session.join(destination);
        match fs::create_dir(&destination) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        ensure!(
            real_directory(source)?
                && real_directory(&destination)?
                && real_directory(target.folder())?,
            "Invalid draft storage folder"
        );
        let wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        };
        let from = wide(target.folder());
        let to = wide(&destination.join(id));
        // No COPY_ALLOWED or REPLACE_EXISTING: refuse cross-volume moves and collisions.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn archive_one(session: &Path, file: &Path, now: u64, days: u32) -> anyhow::Result<bool> {
    let target = Target::verify_in(session, file, DIRECTORY)?;
    let recovery = recovery_directory(&target.session);
    ensure!(
        real_or_missing(&recovery)?,
        "Invalid editor recovery folder"
    );
    let Some(_claim) = FileEditor::claim_idle_for_archive(&target.file, &recovery)? else {
        return Ok(false);
    };
    let current = Target::verify_in(session, file, DIRECTORY)?;
    if current.meta != target.meta || !eligible(&current, now, days)? {
        return Ok(false);
    }
    relocate(&current, ARCHIVE)?;
    Ok(true)
}

pub fn list_archived(session: &Path) -> Vec<Listed> {
    let Ok(session) = session.canonicalize() else {
        return Vec::new();
    };
    let mut listed: Vec<_> = files(&session.join(ARCHIVE))
        .filter_map(|file| {
            let target = Target::verify_in(&session, &file, ARCHIVE).ok()?;
            let modified = fs::symlink_metadata(&file)
                .ok()?
                .modified()
                .map(seconds)
                .unwrap_or_default();
            use std::io::Read as _;
            let mut text = Vec::new();
            let default_label = fallback_label(target.folder(), target.meta.number);
            let label = fs::File::open(&file)
                .and_then(|file| file.take(8192).read_to_end(&mut text))
                .ok()
                .and_then(|_| label(&String::from_utf8_lossy(&text)))
                .unwrap_or_else(|| default_label.clone());
            Some(Listed {
                label,
                default_label,
                modified,
                file,
            })
        })
        .collect();
    listed.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.file.cmp(&b.file)));
    listed
}

pub fn restore(session: &Path, file: &Path) -> anyhow::Result<()> {
    let target = Target::verify_in(session, file, ARCHIVE)?;
    let recovery = recovery_directory(&target.session);
    ensure!(
        real_or_missing(&recovery)?,
        "Invalid editor recovery folder"
    );
    let Some(_claim) = FileEditor::claim_idle_for_archive(&target.file, &recovery)? else {
        anyhow::bail!("Close the archived draft and resolve any pending edits first");
    };
    let marker = target.folder().join(RESTORED);
    match fs::symlink_metadata(&marker) {
        Ok(meta) => ensure!(meta.is_file(), "Invalid draft restore marker"),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let stamp = tempfile::NamedTempFile::new_in(target.folder())?;
    stamp.as_file().sync_all()?;
    stamp.persist(marker)?;
    #[cfg(unix)]
    fs::File::open(target.folder())?.sync_all()?;
    relocate(&target, DIRECTORY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_shell_kit::reader_sidebar;
    use std::time::{Duration, SystemTime};

    fn age(file: &Path, days: u64) {
        fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(days * DAY))
            .unwrap();
    }

    fn archived(session: &Path, draft: &Path) -> PathBuf {
        session
            .join(ARCHIVE)
            .join(draft.strip_prefix(drafts_directory(session)).unwrap())
    }

    #[test]
    fn archives_empty_and_stale_drafts_and_restores_entire_folders() {
        let temp = tempfile::tempdir().unwrap();
        // The list names real paths; macOS reaches its temporary directory
        // through a symlink. The next test covers a symlinked state folder.
        let session = temp.path().canonicalize().unwrap().join("state");
        let vault = temp.path().join("Vault.md");
        fs::write(&vault, "Vault control").unwrap();
        let empty = create(&session, None).unwrap();
        age(&empty, 1);
        let stale = create(&session, None).unwrap();
        let fresh = create(&session, None).unwrap();
        fs::write(&stale, "Stale scratch").unwrap();
        fs::write(&fresh, "Fresh scratch").unwrap();
        age(&stale, 31);
        age(&fresh, 29);
        let attachment = stale.parent().unwrap().join("attachment.txt");
        fs::write(&attachment, "Draft attachment").unwrap();

        let now = reader_sidebar::now();
        assert!(
            !archive_one(&session, &stale, now, 30).unwrap(),
            "a new attachment counts as a modification"
        );
        age(&attachment, 31);
        assert!(archive_one(&session, &empty, now, 30).unwrap());
        assert!(archive_one(&session, &stale, now, 30).unwrap());
        assert!(!archive_one(&session, &fresh, now, 30).unwrap());
        assert!(!empty.exists() && !stale.exists() && fresh.is_file());
        let archived_list = list_archived(&session);
        assert_eq!(archived_list.len(), 2);
        let empty_listed = archived_list
            .iter()
            .find(|item| item.file == archived(&session, &empty))
            .expect("empty draft listed");
        assert_eq!(empty_listed.label, "Untitled");
        assert_eq!(empty_listed.default_label, "Untitled");
        let stale_listed = archived_list
            .iter()
            .find(|item| item.file == archived(&session, &stale))
            .expect("stale draft listed");
        assert_eq!(stale_listed.label, "Stale scratch");
        assert_eq!(stale_listed.default_label, "Untitled 2");
        for draft in [&empty, &stale] {
            restore(&session, &archived(&session, draft)).unwrap();
            assert!(draft.is_file());
            assert!(!archive_one(&session, draft, now, 30).unwrap());
        }
        assert!(list_archived(&session).is_empty());
        assert_eq!(fs::read(&empty).unwrap(), b"");
        assert_eq!(fs::read(&stale).unwrap(), b"Stale scratch");
        assert_eq!(fs::read(&attachment).unwrap(), b"Draft attachment");
        assert_eq!(default_label(empty.parent().unwrap()), "Untitled");
        assert_eq!(fs::read(&vault).unwrap(), b"Vault control");
    }

    /// #4336: a state folder reached through a symlink, as macOS reaches /var.
    /// The list names the real path, and either spelling of a draft works.
    #[cfg(unix)]
    #[test]
    fn a_state_folder_behind_a_symlink_archives_lists_and_restores() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().canonicalize().unwrap().join("real");
        fs::create_dir(&real).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let session = alias.join("state");
        let real_session = real.join("state");
        let draft = create(&session, None).unwrap();
        assert!(draft.starts_with(&alias), "positive control: an alias path");
        fs::write(&draft, "Kept through the link").unwrap();
        let attachment = draft.parent().unwrap().join("attachment.txt");
        fs::write(&attachment, "Attachment").unwrap();
        age(&draft, 31);
        age(&attachment, 31);
        let now = reader_sidebar::now();

        // An editor that opened the real path holds the draft for the alias.
        let real_draft = draft.canonicalize().unwrap();
        let editor = FileEditor::open(&real_draft, &recovery_directory(&real_session)).unwrap();
        assert!(!archive_one(&session, &draft, now, 30).unwrap());
        drop(editor);

        for spelling in [&session, &real_session] {
            assert!(archive_one(&session, &draft, now, 30).unwrap());
            assert!(!draft.exists());
            let listed = list_archived(&session);
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].file, archived(&real_session, &real_draft));
            assert_eq!(listed[0].label, "Kept through the link");
            let file = archived(
                spelling,
                &drafts_directory(spelling)
                    .join(draft.strip_prefix(drafts_directory(&session)).unwrap()),
            );
            restore(&session, &file).unwrap();
            assert!(list_archived(&session).is_empty());
            assert_eq!(fs::read(&draft).unwrap(), b"Kept through the link");
            assert_eq!(fs::read(&attachment).unwrap(), b"Attachment");
            // A restored draft stays for a day; archive it again now.
            fs::remove_file(draft.parent().unwrap().join(RESTORED)).unwrap();
        }
    }

    #[test]
    fn skips_editor_locks_and_pending_recovery_without_changing_files() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        age(&file, 31);
        let recovery = recovery_directory(&session);
        let mut editor = FileEditor::open(&file, &recovery).unwrap();
        let now = reader_sidebar::now();
        assert!(!archive_one(&session, &file, now, 30).unwrap());
        editor.queue_text("Newer text".into()).persist().unwrap();
        drop(editor);
        // Even receiving those same bytes from elsewhere does not acknowledge
        // the editor's pending revision.
        fs::write(&file, "Newer text").unwrap();
        age(&file, 31);
        assert!(!archive_one(&session, &file, now, 30).unwrap());
        let reader = FileEditor::open(&file, &recovery).unwrap();
        assert_eq!(reader.text(), "Newer text");
        assert!(!archived(&session, &file).exists());
    }

    #[test]
    fn collisions_preserve_both_locations() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        fs::write(&file, "Keep this").unwrap();
        age(&file, 31);
        let archived = archived(&session, &file);
        let folder = archived.parent().unwrap();
        fs::create_dir_all(folder).unwrap();
        let now = reader_sidebar::now();
        assert!(archive_one(&session, &file, now, 30).is_err());
        assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
        assert_eq!(fs::read(&file).unwrap(), b"Keep this");
        fs::remove_dir(folder).unwrap();

        assert!(archive_one(&session, &file, now, 30).unwrap());
        fs::create_dir(file.parent().unwrap()).unwrap();
        fs::write(&file, "Different scratch").unwrap();
        assert!(restore(&session, &archived).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"Different scratch");
        assert_eq!(fs::read(&archived).unwrap(), b"Keep this");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_storage_and_attachments() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let draft = create(&session, None).unwrap();
        age(&draft, 31);
        let link = draft.parent().unwrap().join("attachment");
        symlink(&outside, &link).unwrap();
        let now = reader_sidebar::now();
        assert!(!archive_one(&session, &draft, now, 30).unwrap());
        fs::remove_file(link).unwrap();
        symlink(&outside, session.join(ARCHIVE)).unwrap();
        assert!(archive_one(&session, &draft, now, 30).is_err());
        assert!(draft.is_file());
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    }
}
