//! Per-user AppImage location. Never writes system paths or replaces foreign files.
use anyhow::{ensure, Context, Result};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, Instant},
};
const OWNER: &[u8] = b"Okilum managed AppImage v1\n";
static VERIFIED_RUNNING: Mutex<Option<(PathBuf, u64, u64, u64)>> = Mutex::new(None);

pub fn paths(home: &Path) -> Result<(PathBuf, PathBuf)> {
    ensure!(home.is_absolute(), "Installation home must be absolute");
    Ok((
        crate::xdg::data_home_for_install(home).join("okilum/Okilum.AppImage"),
        home.join(".local/bin/okilum"),
    ))
}

fn default_image(home: &Path) -> PathBuf {
    crate::xdg::default_data_home(home).join("okilum/Okilum.AppImage")
}
fn regular(path: &Path) -> Result<fs::Metadata> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_file() && m.uid() == unsafe { libc::geteuid() } && m.nlink() == 1,
        "Refusing non-regular, linked or foreign AppImage: {}",
        path.display()
    );
    Ok(m)
}
fn marker(image: &Path) -> PathBuf {
    image.with_file_name(".appimage-owner")
}
/// Build of the bytes at the managed path, recorded by the process that put
/// them there or ran from there (#2455). The record is bound to the file's
/// identity (size, mtime, inode): bytes written by anything else, such as an
/// older Okilum that knows nothing of this record, make the build unknown.
fn build_record(image: &Path) -> PathBuf {
    image.with_file_name(".appimage-build")
}
/// Build of a staged update's incoming bytes, kept separate from the committed
/// `.appimage-build` record until startup confirmation (#3326).
fn incoming_build_record(image: &Path) -> PathBuf {
    image.with_file_name(".appimage-build-incoming")
}
fn identity(metadata: &fs::Metadata) -> String {
    format!(
        "{} {} {} {}",
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ino()
    )
}
fn read_build_record(record_path: &Path, current_identity: &str) -> Option<u64> {
    // The identity binds it, so its owner is enough, as in `bound_build_sh`.
    let record = fs::symlink_metadata(record_path).ok()?;
    (record.is_file() && record.uid() == unsafe { libc::geteuid() }).then_some(())?;
    let text = fs::read_to_string(record_path).ok()?;
    let (build, recorded) = text.trim().split_once(' ')?;
    (recorded == current_identity).then_some(())?;
    parse_build(build)
}
/// A build number as every writer prints it. The shell twin is `is_build_sh`.
pub(crate) fn parse_build(text: &str) -> Option<u64> {
    let printed = text == "0" || !text.starts_with('0');
    (printed && text.len() <= 19 && text.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
    text.parse().ok()
}
pub(crate) fn committed_build(image: &Path) -> Option<u64> {
    bound_build(&build_record(image), image)
}
/// The build in `record` if it is bound to `image`.
pub(crate) fn bound_build(record: &Path, image: &Path) -> Option<u64> {
    let current = fs::symlink_metadata(image).ok()?;
    read_build_record(record, &identity(&current))
}
fn recorded_build(image: &Path) -> Option<u64> {
    let current = fs::symlink_metadata(image).ok()?;
    let current_identity = identity(&current);
    // Incoming first: a commit writes the committed record before it clears the
    // incoming one, so a reader without the lock finds one of them (#4238).
    read_build_record(&incoming_build_record(image), &current_identity)
        .or_else(|| read_build_record(&build_record(image), &current_identity))
}
fn clear_incoming_build(image: &Path) {
    let incoming = incoming_build_record(image);
    if regular(&incoming).is_ok() {
        let _ = fs::remove_file(&incoming);
        if let Some(parent) = image.parent() {
            let _ = fs::File::open(parent).and_then(|dir| dir.sync_all());
        }
    }
}
/// `bytes` is the file that is, or is about to be renamed to, `image`.
fn write_build(image: &Path, build: u64, bytes: &Path) -> Result<()> {
    write_build_record(&build_record(image), build, bytes)?;
    clear_incoming_build(image);
    Ok(())
}

pub(crate) fn write_build_record(record_path: &Path, build: u64, bytes: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(bytes)?;
    let parent = record_path.parent().context("Missing parent")?;
    let mut record = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(parent)?;
    record.write_all(format!("{build} {}", identity(&metadata)).as_bytes())?;
    record.as_file().sync_all()?;
    record.persist(record_path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub(crate) fn recorded_build_for(image: &Path) -> Option<u64> {
    recorded_build(image)
}

pub(crate) fn restore_build_record(image: &Path, build: u64) -> Result<()> {
    if image.file_name() == Some(std::ffi::OsStr::new("Okilum.AppImage")) && owned(image).is_ok() {
        write_build(image, build, image)?;
    }
    Ok(())
}

/// Give the installed file a committed record of its own before another file
/// takes the incoming one (#4238). `build` is what a verified checksum says it
/// is; without it only an existing record counts. `false`: no bound record.
pub(crate) fn bind_installed(image: &Path, build: Option<u64>) -> Result<bool> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) || owned(image).is_err() {
        return Ok(false);
    }
    match build {
        Some(build) if committed_build(image) == Some(build) => {}
        Some(build) => write_build(image, build, image)?,
        None => promote_incoming_build(image)?,
    }
    Ok(committed_build(image).is_some())
}

/// Commit `build` to `.appimage-build` only when `image` still resolves to the
/// exact `(dev, ino)` that was verified. Caller holds the install + update locks.
pub(crate) fn commit_build_for_identity(
    image: &Path,
    build: u64,
    dev: u64,
    ino: u64,
) -> Result<()> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) || owned(image).is_err() {
        return Ok(());
    }
    let current = regular(image)?;
    if current.dev() == dev && current.ino() == ino {
        write_build(image, build, image)?;
    }
    Ok(())
}

pub(crate) fn clear_build_records(image: &Path) {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) || owned(image).is_err() {
        return;
    }
    let committed = build_record(image);
    if regular(&committed).is_ok() {
        let _ = fs::remove_file(&committed);
    }
    clear_incoming_build(image);
}

pub(crate) fn promote_incoming_build(image: &Path) -> Result<()> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) || owned(image).is_err() {
        return Ok(());
    }
    let incoming = incoming_build_record(image);
    if regular(&incoming).is_err() {
        return Ok(());
    }
    let current = fs::symlink_metadata(image)?;
    let current_identity = identity(&current);
    if let Some(build) = read_build_record(&incoming, &current_identity) {
        write_build(image, build, image)?;
    } else {
        clear_incoming_build(image);
    }
    Ok(())
}

/// Before the update helper renames `staged` over `image`, record the incoming
/// build separately from the committed `.appimage-build` record (#3326). Until
/// the rename, `.appimage-build` continues to identify the currently installed
/// bytes; after the rename and before startup confirmation, the incoming record
/// identifies the new bytes; on auto-rollback or pre-apply abort, the committed
/// record still matches the original inode.
pub(crate) fn note_incoming(image: &Path, staged: &Path, build: u64) -> Result<()> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) || owned(image).is_err() {
        return Ok(());
    }
    write_build_record(&incoming_build_record(image), build, staged)
}

pub(crate) fn note_verified_running(image: &Path, build: u64, dev: u64, ino: u64) {
    if let Ok(mut guard) = VERIFIED_RUNNING.lock() {
        *guard = Some((image.to_path_buf(), build, dev, ino));
    }
}

fn verified_running_matches(image: &Path, build: u64, current: &fs::Metadata) -> bool {
    VERIFIED_RUNNING
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .is_some_and(|(path, verified_build, dev, ino)| {
            path == image && verified_build == build && current.dev() == dev && current.ino() == ino
        })
}

fn running_identity_verified(image: &Path, build: u64, current: &fs::Metadata) -> bool {
    let current_identity = identity(current);
    verified_running_matches(image, build, current)
        || read_build_record(&incoming_build_record(image), &current_identity) == Some(build)
        || fs::metadata("/proc/self/exe")
            .ok()
            .is_some_and(|exe| same_file(&exe, current))
}

/// Record the build now running from `running` when it is our managed image
/// (an applied update, or an ordinary managed launch). Anything else is ignored.
/// Acquires the install and update locks and only writes when the current inode
/// is verified (matching `confirm_startup`'s verified inode, the matching
/// `.appimage-build-incoming` record, or `/proc/self/exe`), so a stale process
/// cannot bind its build to an unrecorded or newer replacement inode.
pub fn record_running(home: &Path, running: &Path, build: u64) -> Result<()> {
    let (image, _) = paths(home)?;
    if running != image || image.symlink_metadata().is_err() {
        return Ok(());
    }
    regular(&image)?;
    owned(&image)?;
    let Some(_install_lock) = lock_install_if_managed(&image)? else {
        return Ok(());
    };
    let Ok(_update_lock) = crate::update_lock(&image) else {
        return Ok(());
    };
    let current = regular(&image)?;
    owned(&image)?;
    if !running_identity_verified(&image, build, &current) {
        return Ok(());
    }
    if committed_build(&image) != Some(build)
        || incoming_build_record(&image).symlink_metadata().is_ok()
    {
        write_build(&image, build, &image)?;
    }
    Ok(())
}

fn owned(image: &Path) -> Result<()> {
    regular(&marker(image))?;
    ensure!(
        fs::read(marker(image))? == OWNER,
        "Unowned AppImage installation"
    );
    Ok(())
}

fn write_owner(image: &Path) -> Result<()> {
    let mut owner = tempfile::NamedTempFile::new_in(image.parent().context("Missing parent")?)?;
    owner.write_all(OWNER)?;
    owner.as_file().sync_all()?;
    owner.persist(marker(image))?;
    Ok(())
}

fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

fn stage_copy(
    source: &Path,
    image: &Path,
    metadata: &fs::Metadata,
    permissions: fs::Permissions,
) -> Result<tempfile::NamedTempFile> {
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)?;
    let mut staged = tempfile::NamedTempFile::new_in(image.parent().context("Missing parent")?)?;
    io::copy(&mut input, staged.as_file_mut())?;
    staged.as_file().set_permissions(permissions)?;
    staged.as_file().sync_all()?;
    let after = regular(source)?;
    ensure!(
        same_file(&input.metadata()?, metadata)
            && same_file(&after, metadata)
            && identity(&after) == identity(metadata),
        "AppImage source changed while copying"
    );
    Ok(staged)
}

/// A previous self-install can already have duplicated a manager's image.
/// A bound build record is required before retiring its launcher: older
/// installers must still see the newer build and refuse to downgrade it.
pub(crate) fn recorded_install(home: &Path, image: &Path) -> bool {
    paths(home).is_ok_and(|(managed, _)| managed == image)
        && owned(image).is_ok()
        && committed_build(image).is_some()
}

/// The kernel refuses `exec` of `directory` (a `noexec` mount, or a directory
/// that cannot be searched). A mode `0755` probe that is not a program returns
/// `ENOEXEC` when exec is allowed and `EACCES` when it is not. Never exec the
/// AppImage itself: a real image would start.
fn directory_exec_denied(directory: &Path) -> Result<bool> {
    let mut probe = tempfile::NamedTempFile::new_in(directory)?;
    probe.write_all(b"okilum-exec-probe")?;
    probe
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    probe.as_file().sync_all()?;
    let probe = probe.into_temp_path();
    let started = Instant::now();
    let denied = loop {
        match Command::new(&probe).status() {
            Ok(_) => break false,
            Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) => {
                if started.elapsed() >= Duration::from_secs(1) {
                    anyhow::bail!(
                        "Installed AppImage destination stayed busy; not publishing it ({error})"
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                let errno = error.raw_os_error();
                let denied = matches!(errno, Some(libc::EACCES | libc::EPERM))
                    || error.kind() == std::io::ErrorKind::PermissionDenied;
                if errno == Some(libc::ENOEXEC) {
                    break false;
                } else if denied {
                    break true;
                }
                anyhow::bail!("Cannot confirm the installed AppImage can be executed ({error})")
            }
        }
    };
    drop(probe);
    Ok(denied)
}

/// `true` when handing off to `image` would fail with `EACCES`. A replacement
/// is written mode `0755`, so only the mount matters; an existing file also
/// has to be executable.
fn handoff_exec_denied(image: &Path, replacing: bool) -> Result<bool> {
    if !replacing {
        if let Ok(metadata) = fs::symlink_metadata(image) {
            if metadata.is_file() && metadata.permissions().mode() & 0o111 == 0 {
                return Ok(true);
            }
        }
    }
    directory_exec_denied(image.parent().context("Missing installation directory")?)
}

/// Publish bytes before changing the launchers; keep arbitrary downloaded copies.
/// Only the exact legacy ~/Applications/Okilum.AppImage is removed after success.
/// `build` is the build of `source` (the running process). An external copy
/// never replaces a managed install already at the same or a newer build: a
/// launcher pinned to an old download must not undo self-updates (#2455).
pub fn install(home: &Path, source: &Path, build: u64) -> Result<PathBuf> {
    install_with_desktop_changed(home, source, build).map(|(path, _)| path)
}

pub(crate) fn install_with_desktop_changed(
    home: &Path,
    source: &Path,
    build: u64,
) -> Result<(PathBuf, bool)> {
    ensure!(source.is_absolute(), "AppImage source must be absolute");
    let metadata = regular(source)?;
    ensure!(
        metadata.permissions().mode() & 0o111 != 0,
        "AppImage is not executable"
    );
    if crate::desktop::external_launcher(home, source)?.is_some() {
        if let Ok((image, _)) = paths(home) {
            if source == image && owned(&image).is_ok() {
                if let Ok(Some(_install_lock)) = lock_install_if_managed(&image) {
                    if let Ok(_update_lock) = crate::update_lock(&image) {
                        if regular(&image).is_ok_and(|current| {
                            same_file(&current, &metadata)
                                && identity(&current) == identity(&metadata)
                                && running_identity_verified(&image, build, &current)
                        }) {
                            let _ = write_build(&image, build, &image);
                        }
                    }
                }
            }
        }
        let desktop_changed = crate::desktop::install_if_changed(home, source)?;
        return Ok((source.to_path_buf(), desktop_changed));
    }
    let (image, command) = paths(home)?;
    // A symlinked install directory could redirect writes outside the user's
    // named installation. Shared XDG parent directories may themselves be user
    // configured, but the owned leaf must be an actual directory.
    if let Ok(meta) = fs::symlink_metadata(image.parent().unwrap()) {
        ensure!(
            meta.is_dir() && meta.uid() == unsafe { libc::geteuid() },
            "Refusing redirected or foreign installation directory"
        );
    }
    fs::create_dir_all(image.parent().unwrap())?;
    fs::create_dir_all(command.parent().unwrap())?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(image.with_file_name(".install-lock"))?;
    lock.lock()?;
    let old = default_image(home);
    let launcher = crate::recovery::launcher_path(&image);
    let old_launcher = crate::recovery::launcher_path(&old);
    let linked = fs::read_link(&command).ok();
    // A dangling legacy link is recoverable when both ownership markers and
    // the active image survived an interrupted migration. A symlink or other
    // foreign file at the old image path never proves ownership.
    let retired = old != image && missing(&old) && regular(&image).is_ok() && owned(&image).is_ok();
    let old_launcher_valid = linked.as_deref() == Some(old_launcher.as_path())
        && (missing(&old_launcher)
            || crate::recovery::validate_owned_launcher(&old_launcher).is_ok());
    let previous_command = (linked.as_deref() == Some(old.as_path()) || old_launcher_valid)
        && owned(&old).is_ok()
        && (regular(&old).is_ok() || retired);
    let current_command =
        linked.as_deref() == Some(image.as_path()) || linked.as_deref() == Some(launcher.as_path());
    // A foreign command (a hand-written wrapper, another package) is never
    // replaced. It blocks installing other bytes, but not an ordinary launch
    // of the managed image itself: that launch still records its owner marker
    // and build, or a delivered or self-updated build stays unknown (#3248).
    let foreign_command =
        command.symlink_metadata().is_ok() && !current_command && !previous_command;
    let already_running_managed =
        source == image || regular(&image).is_ok_and(|current| same_file(&current, &metadata));
    ensure!(
        !foreign_command || already_running_managed,
        "Refusing to replace unowned okilum command"
    );
    let foreign_launcher = launcher.symlink_metadata().is_ok()
        && crate::recovery::validate_owned_launcher(&launcher).is_err();
    ensure!(
        !foreign_launcher || already_running_managed,
        "Refusing to replace unowned okilum launcher"
    );
    let migrated = migrate_owned_default(&old, &image)?;
    let running_managed = already_running_managed
        || migrated
            .as_ref()
            .is_some_and(|old_metadata| same_file(old_metadata, &metadata));
    let legacy = home.join("Applications/Okilum.AppImage");
    // A new download can retire a previous install too. Do not infer ownership
    // from the filename alone: require our old launcher or the running image.
    let legacy_metadata = if source == legacy {
        Some(metadata.clone())
    } else if crate::desktop::points_to(home, &legacy)? {
        regular(&legacy).ok()
    } else {
        None
    };
    let mut preserve_installed = false;
    if image.symlink_metadata().is_ok() {
        regular(&image)?;
        // Running a manually downloaded image at the final path is an explicit
        // adoption; another source may only replace our marked installation.
        if !running_managed || marker(&image).symlink_metadata().is_ok() {
            owned(&image)?;
        }
        if !running_managed {
            use crate::recovery::RecoveryOutcome;
            match crate::recovery::recover_for_managed_handoff(&image)? {
                RecoveryOutcome::ProbeStillRunning { previous, pid, .. } => {
                    anyhow::bail!(
                        "An AppImage update is still starting (PID {pid}) and has not confirmed; restore {} or run with {} first.",
                        previous.display(),
                        crate::RESTORE_FLAG
                    );
                }
                RecoveryOutcome::HelperStarting => {
                    anyhow::bail!("The AppImage update is still starting")
                }
                RecoveryOutcome::Unverified => preserve_installed = true,
                _ => {}
            }
        }
    }
    let current = if image.symlink_metadata().is_ok() {
        recorded_build(&image)
    } else {
        None
    };
    let mut replace = !preserve_installed
        && !running_managed
        && current.is_none_or(|installed| build > installed);
    let mut record_managed = running_managed;
    // Exclude the self-updater: from download through the apply helper it
    // holds this lock, and the installed bytes may be newer than the record.
    let _update = if (replace || running_managed) && image.symlink_metadata().is_ok() {
        match crate::update_lock(&image) {
            Ok(lock) => Some(lock),
            Err(_) => {
                replace = false;
                record_managed = false;
                None
            }
        }
    } else {
        None
    };
    // #3308: confirm the destination can be executed before publishing it or
    // removing the image the user just launched. A noexec home accepts the
    // copy and the mode bits, then exec returns EACCES. Leave every previous
    // entry point in place and keep running `source`.
    if !running_managed && handoff_exec_denied(&image, replace)? {
        anyhow::bail!(
            "Installed AppImage cannot be executed (EACCES); leaving the current image and its launchers unchanged"
        );
    }
    if replace {
        stage_copy(source, &image, &metadata, fs::Permissions::from_mode(0o755))?
            .persist(&image)?;
    }
    // Ownership is explicit, independent of the changing update payload hash.
    write_owner(&image)?;
    if replace
        || (record_managed
            && regular(&image).is_ok_and(|current| {
                same_file(&current, &metadata)
                    && identity(&current) == identity(&metadata)
                    && running_identity_verified(&image, build, &current)
            }))
    {
        write_build(&image, build, &image)?;
    }
    if !foreign_launcher {
        crate::recovery::write_launcher(&launcher, &image)?;
    }
    fs::File::open(image.parent().unwrap())?.sync_all()?;
    let command_target = if !foreign_launcher { &launcher } else { &image };
    if missing(&command) {
        std::os::unix::fs::symlink(command_target, &command)?;
    } else if !foreign_command && !foreign_launcher && linked.as_deref() != Some(launcher.as_path())
    {
        let staged = tempfile::tempdir_in(command.parent().unwrap())?;
        let replacement = staged.path().join("okilum");
        std::os::unix::fs::symlink(command_target, &replacement)?;
        ensure!(
            fs::read_link(&command).ok() == linked,
            "The okilum command changed during installation"
        );
        fs::rename(replacement, &command)?;
        let _ = fs::File::open(command.parent().unwrap()).and_then(|dir| dir.sync_all());
    }
    // Publish both the launcher and folder action before removing their old
    // executable. A failed refresh leaves the legacy installation launchable.
    let desktop_changed = crate::desktop::install_if_changed(home, &image)?;
    if (migrated.is_some() || (retired && previous_command)) && owned(&old).is_ok() {
        if regular(&build_record(&old)).is_ok() {
            fs::remove_file(build_record(&old))?;
        }
        if regular(&incoming_build_record(&old)).is_ok() {
            fs::remove_file(incoming_build_record(&old))?;
        }
        if old_launcher.symlink_metadata().is_ok()
            && crate::recovery::validate_owned_launcher(&old_launcher).is_ok()
        {
            fs::remove_file(&old_launcher)?;
        }
        fs::remove_file(marker(&old))?;
    }
    if let Some(before) = legacy_metadata {
        let current = regular(&legacy)?;
        ensure!(
            current.dev() == before.dev() && identity(&current) == identity(&before),
            "Legacy AppImage changed during migration"
        );
        fs::remove_file(&legacy)?;
        // An absent/empty legacy directory may go; foreign files always survive.
        let _ = fs::remove_dir(legacy.parent().unwrap());
    }
    // The unpack itself runs after the first frame
    // ([`publish_managed_unpacked`], #4018). The bound build record already
    // keeps a start from running another build's tree (#4238). An active
    // record that disagrees with it is dropped for launchers of older builds.
    if image.file_name() == Some(std::ffi::OsStr::new("Okilum.AppImage")) && owned(&image).is_ok() {
        if let Ok(Some(active)) = crate::unpacked::read_active_build(&image) {
            if committed_build(&image).is_some_and(|committed| committed != active) {
                let _ = crate::unpacked::remove_active(&image);
                let _ = fs::File::open(image.parent().unwrap()).and_then(|dir| dir.sync_all());
            }
        }
    }
    Ok((image, desktop_changed))
}

/// True when the current process runs from `unpacked/<build>` beside `image`.
/// Replacing that tree would unlink the running executable (#4272).
fn running_from_unpacked_tree(image: &Path, build: u64) -> bool {
    let Ok(tree) =
        crate::unpacked::version_dir(image, build).and_then(|dir| Ok(fs::canonicalize(dir)?))
    else {
        return false;
    };
    let Ok(exe) = fs::canonicalize("/proc/self/exe") else {
        return false;
    };
    exe.starts_with(tree)
}

/// Unpack the managed image this process runs from into `unpacked/<build>`
/// (#3910), meant for a background thread after the first frame (#4018).
///
/// The extract runs without locks at the lowest CPU/IO priority into a
/// private staging directory, whose files are then synced; nothing waits for
/// that (#4238). Publishing then takes the install and update
/// locks without waiting, re-checks that the image is the same inode with
/// the same size and mtime as before the extract, and renames the staging
/// tree into place before writing the active record. A busy lock or a
/// changed image discards the staging tree; the next start tries again.
/// Returns the published tree, or `None` when there was nothing to do.
pub fn publish_managed_unpacked(home: &Path, source: &Path, build: u64) -> Result<Option<PathBuf>> {
    let (image, _) = paths(home)?;
    if source != image
        || image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage"))
        || owned(&image).is_err()
        || !crate::unpacked::looks_like_type2_appimage(&image)
    {
        return Ok(None);
    }
    let before = regular(&image)?;
    let publish_build = committed_build(&image).unwrap_or(build);
    let previous_active = crate::unpacked::read_active_build(&image).ok().flatten();
    // After a restore the tree is there and at most the selection is missing.
    let tree_ready = crate::unpacked::tree_intact(&image, publish_build);
    if previous_active == Some(publish_build) && tree_ready {
        return Ok(None);
    }
    if !tree_ready && running_from_unpacked_tree(&image, publish_build) {
        return Ok(None);
    }
    let staging = if tree_ready {
        None
    } else {
        Some(crate::unpacked::extract_to_staging(&image, publish_build)?)
    };
    let install_lock = open_install_lock(&image)?;
    match install_lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let Ok(_update) = crate::update_lock(&image) else {
        return Ok(None);
    };
    let after = regular(&image)?;
    if !same_file(&before, &after)
        || identity(&before) != identity(&after)
        || committed_build(&image).unwrap_or(build) != publish_build
        || crate::unpacked::read_active_build(&image).ok().flatten() != previous_active
    {
        return Ok(None);
    }
    let Some(staging) = staging else {
        crate::unpacked::write_active_record(&image, publish_build)?;
        return Ok(None);
    };
    let tree = crate::unpacked::activate_staging(&image, staging, publish_build)?;
    let mut retain = vec![publish_build];
    if let Some(previous) = previous_active.filter(|active| *active != publish_build) {
        retain.push(previous);
    }
    let _ = crate::unpacked::prune_versions(&image, &retain);
    Ok(Some(tree))
}

/// Locks and ownership proof taken before uninstall deletes anything else.
struct UninstallGuard {
    image: PathBuf,
    _install: fs::File,
    _update: fs::File,
}

/// AppImage uninstall that has already checked the install lock, the update
/// lock, ownership, and backup hard links. Dropping it releases the locks.
/// [`PreparedUninstall::finish`] removes the desktop entry and the image.
pub struct PreparedUninstall {
    home: PathBuf,
    guard: Option<UninstallGuard>,
}
impl PreparedUninstall {
    /// Refuse a busy update lock, a backup hard link, or an unowned image
    /// before any file is removed. A missing image is fine.
    pub fn prepare(home: &Path) -> Result<Self> {
        Ok(Self {
            home: home.to_path_buf(),
            guard: lock_owned(home)?,
        })
    }
    pub fn finish(self) -> Result<()> {
        crate::desktop::remove(&self.home)?;
        if let Some(guard) = self.guard {
            delete_owned(&self.home, guard)?;
        }
        Ok(())
    }
}

fn validate_owned(image: &Path, command: &Path) -> Result<()> {
    regular(image)?;
    owned(image)?;
    let launcher = crate::recovery::launcher_path(image);
    if command.symlink_metadata().is_ok() {
        ensure!(
            fs::read_link(command).is_ok_and(|path| path == image || path == launcher),
            "Refusing to remove unowned okilum command"
        );
    }
    if launcher.symlink_metadata().is_ok() {
        crate::recovery::validate_owned_launcher(&launcher)?;
    }
    let state = crate::recovery::apply_state_path(image)?;
    if state.symlink_metadata().is_ok() {
        crate::recovery::validate_owned_apply_state(&state)?;
        ensure!(
            !crate::recovery::has_live_unconfirmed_probe(image)?,
            "An AppImage update probe is still running"
        );
    }
    Ok(())
}

fn open_install_lock(image: &Path) -> Result<fs::File> {
    Ok(fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(image.with_file_name(".install-lock"))?)
}

pub(crate) fn lock_install_if_managed(image: &Path) -> Result<Option<fs::File>> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) || owned(image).is_err() {
        return Ok(None);
    }
    let lock = open_install_lock(image)?;
    lock.lock()?;
    Ok(Some(lock))
}

/// Rewrite the owned `okilum-launch` beside a managed `Okilum.AppImage` when
/// it differs from this build's script, under the install lock. Returns
/// whether it was rewritten.
///
/// Only an ordinary start of the image itself reaches
/// [`install`](install_with_desktop_changed). Unpacked installs made before
/// #3910 F1 start through a launcher that unsets `APPIMAGE`, and update
/// receipts skip that path, so their launcher would never be refreshed
/// (#3910 F5). A missing or foreign launcher, or an unowned image, is left
/// alone. The write is atomic: a shell still running the old script keeps
/// its inode. A busy install lock skips the refresh instead of delaying
/// startup; the next launch tries again.
pub fn refresh_managed_launcher(image: &Path) -> Result<bool> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) || owned(image).is_err() {
        return Ok(false);
    }
    let install_lock = open_install_lock(image)?;
    match install_lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(false),
        Err(fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    refresh_managed_launcher_locked(image)
}

/// Before an update is armed: `okilum-launch` must know how this build decides
/// which build starts, or it could start a failed one after an interrupted
/// rollback (#4238). The caller holds the update lock, so a busy install lock
/// is waited for only briefly. A foreign launcher is not ours to change.
pub(crate) fn require_current_launcher(image: &Path) -> Result<()> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) || owned(image).is_err() {
        return Ok(());
    }
    let launcher = crate::recovery::launcher_path(image);
    if fs::read(&launcher).is_ok_and(|bytes| {
        crate::recovery::launcher_script(image).is_ok_and(|script| script.as_bytes() == bytes)
    }) {
        return Ok(());
    }
    let install_lock = open_install_lock(image)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match install_lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => {
                ensure!(
                    Instant::now() < deadline,
                    "Another AppImage installation is active"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    refresh_managed_launcher_locked(image).map(|_| ())
}

/// [`refresh_managed_launcher`] for a caller that holds the install lock.
pub(crate) fn refresh_managed_launcher_locked(image: &Path) -> Result<bool> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) {
        return Ok(false);
    }
    regular(image)?;
    owned(image)?;
    let launcher = crate::recovery::launcher_path(image);
    // Missing, or foreign (a user's own wrapper): never ours to write.
    if launcher.symlink_metadata().is_err()
        || crate::recovery::validate_owned_launcher(&launcher).is_err()
    {
        return Ok(false);
    }
    let current = crate::recovery::launcher_script(image)?;
    if fs::read(&launcher)? == current.as_bytes() {
        return Ok(false);
    }
    crate::recovery::write_launcher(&launcher, image)?;
    Ok(true)
}

/// The managed image an unpacked runtime belongs to: `exe` must be
/// `<data>/unpacked/<build>/usr/bin/okilum` inside `appdir`, and
/// `<data>/Okilum.AppImage` must be an owned managed image.
pub fn managed_image_for_unpacked_runtime(appdir: &Path, exe: &Path) -> Option<PathBuf> {
    if !appdir.is_absolute() || crate::unpacked::runtime_binary(appdir) != exe {
        return None;
    }
    let build = appdir.file_name()?.to_str()?;
    if build.is_empty() || !build.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let unpacked = appdir.parent()?;
    if unpacked.file_name() != Some(std::ffi::OsStr::new("unpacked")) {
        return None;
    }
    let image = unpacked.parent()?.join("Okilum.AppImage");
    (regular(&image).is_ok() && owned(&image).is_ok()).then_some(image)
}

/// Refresh the launcher of the managed install this unpacked runtime runs
/// from (#3910 F5). The current process keeps its environment; the next
/// launch through `okilum-launch` gets `APPIMAGE`. No re-exec, so no loop.
pub fn refresh_launcher_for_unpacked_runtime(appdir: &Path, exe: &Path) -> Result<bool> {
    match managed_image_for_unpacked_runtime(appdir, exe) {
        Some(image) => refresh_managed_launcher(&image),
        None => Ok(false),
    }
}

/// `Ok(None)` when there is no managed image. On `Ok(Some)` the locks are held
/// and the image is a regular owned file with no backup hard link.
fn lock_owned(home: &Path) -> Result<Option<UninstallGuard>> {
    let (image, command) = paths(home)?;
    if image.symlink_metadata().is_err() {
        return Ok(None);
    }
    validate_owned(&image, &command)?;
    let install_lock = open_install_lock(&image)?;
    install_lock.lock()?;
    let update_lock = crate::update_lock(&image)?;
    validate_owned(&image, &command)?;
    Ok(Some(UninstallGuard {
        image,
        _install: install_lock,
        _update: update_lock,
    }))
}

fn delete_owned(home: &Path, guard: UninstallGuard) -> Result<()> {
    let (image, command) = paths(home)?;
    ensure!(
        image == guard.image,
        "install path changed during uninstall"
    );
    let launcher = crate::recovery::launcher_path(&image);
    if command.symlink_metadata().is_ok() {
        ensure!(
            fs::read_link(&command).is_ok_and(|path| path == image || path == launcher),
            "Refusing to remove unowned okilum command"
        );
        fs::remove_file(&command)?;
    }
    for stage in crate::owned_stages(&image)? {
        fs::remove_dir_all(stage)?;
    }
    fs::remove_file(&image)?;
    fs::remove_file(marker(&image))?;
    let _ = fs::remove_file(build_record(&image));
    let _ = fs::remove_file(incoming_build_record(&image));
    let _ = fs::remove_file(image.with_file_name(".install-lock"));
    fs::remove_file(crate::update_lock_path(&image)?)?;
    if launcher.symlink_metadata().is_ok() {
        crate::recovery::validate_owned_launcher(&launcher)?;
        fs::remove_file(&launcher)?;
    }
    let state = crate::recovery::apply_state_path(&image)?;
    if state.symlink_metadata().is_ok() {
        crate::recovery::validate_owned_apply_state(&state)?;
        fs::remove_file(&state)?;
    }
    let _ = fs::remove_dir(image.parent().context("Missing install directory")?);
    drop(guard);
    Ok(())
}

pub fn remove(home: &Path) -> Result<()> {
    if let Some(guard) = lock_owned(home)? {
        delete_owned(home, guard)?;
    }
    Ok(())
}

fn missing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// Move an owned install when the active data root is elsewhere. The caller
/// holds the active install lock; the old updater must also be idle.
fn migrate_owned_default(old: &Path, image: &Path) -> Result<Option<fs::Metadata>> {
    if !missing(image) || regular(old).is_err() || owned(old).is_err() {
        return Ok(None);
    }
    match crate::recovery::recover_for_managed_handoff(old)? {
        crate::recovery::RecoveryOutcome::Ready
        | crate::recovery::RecoveryOutcome::Unverified
        | crate::recovery::RecoveryOutcome::RestoredPrevious { .. } => {}
        crate::recovery::RecoveryOutcome::HelperActive
        | crate::recovery::RecoveryOutcome::HelperStarting => {
            anyhow::bail!("Another AppImage updater is active on the previous install");
        }
        crate::recovery::RecoveryOutcome::ProbeStillRunning { previous, pid, .. } => {
            anyhow::bail!(
                "An AppImage update is still starting (PID {pid}) and has not confirmed; restore {} or run with {} first.",
                previous.display(),
                crate::RESTORE_FLAG
            );
        }
    }
    let _update = crate::update_lock(old)?;
    let metadata = regular(old)?;
    owned(old)?;
    if handoff_exec_denied(image, false)? || metadata.mode() & 0o111 == 0 {
        anyhow::bail!("Cannot execute the migrated AppImage; leaving the legacy install in place");
    }
    if missing(&marker(image)) {
        write_owner(image)?;
    } else {
        owned(image)?;
    }
    // Keep the old ownership marker until the new launchers have been
    // published, so an interrupted move can still repair the old command.
    relocate_image(old, image, &metadata, |from, to| fs::rename(from, to))?;
    Ok(Some(metadata))
}

fn relocate_image(
    from: &Path,
    to: &Path,
    metadata: &fs::Metadata,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<()> {
    let build = recorded_build(from);
    if let Some(build) = build {
        write_build(to, build, from)?;
    }
    match rename(from, to) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
            let staged = stage_copy(from, to, metadata, metadata.permissions())?;
            if let Some(build) = build {
                write_build(to, build, staged.path())?;
            }
            staged.persist_noclobber(to)?;
            fs::File::open(to.parent().context("Missing parent")?)?.sync_all()?;
            fs::remove_file(from)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn externally_integrated_images_stay_in_place_across_updates() {
        for name in [
            "gearlever_okilum.desktop",
            "appimagekit_deadbeef-Okilum.desktop",
        ] {
            let home = tempfile::tempdir().unwrap();
            let source = home.path().join("Applications/Okilum managed.AppImage");
            executable(&source, b"old manager image");
            let applications = home.path().join(".local/share/applications");
            fs::create_dir_all(&applications).unwrap();
            let entry = format!("[Desktop Entry]\nType=Application\nName=Okilum\nExec=env DESKTOPINTEGRATION=1 '{}' %u\nTryExec={}\nIcon=/manager/icon.svg\nStartupWMClass=okilum\nX-AppImage-Name=Okilum\n", source.display(), source.display());
            let launcher = applications.join(name);
            fs::write(&launcher, &entry).unwrap();
            let (image, command) = paths(home.path()).unwrap();
            let (desktop, icon) = crate::desktop::paths(home.path()).unwrap();
            for (build, bytes) in [
                (100, b"old manager image".as_slice()),
                (101, b"updated manager image".as_slice()),
            ] {
                // The updater replaces the manager's exact path, as in production.
                let stage = source.with_extension("stage");
                executable(&stage, bytes);
                fs::rename(stage, &source).unwrap();
                assert_eq!(install(home.path(), &source, build).unwrap(), source);
                crate::desktop::install(home.path(), &source).unwrap();
                assert!(!image.exists() && !command.exists());
                assert!(!desktop.exists() && !icon.exists());
                assert_eq!(fs::read_to_string(&launcher).unwrap(), entry);
                assert_eq!(fs::read(&source).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn update_of_a_previous_duplicate_retires_our_launcher_and_keeps_manager_target() {
        let home = tempfile::tempdir().unwrap();
        let manager_image = home.path().join("AppImages/okilum.appimage");
        executable(&manager_image, b"old manager image");
        // Reproduce the pre-fix self-install before Gear Lever's entry is seen.
        let managed = install(home.path(), &manager_image, 100).unwrap();
        let (desktop, icon) = crate::desktop::paths(home.path()).unwrap();
        let manager = desktop.with_file_name("okilum.desktop");
        let entry = format!("[Desktop Entry]\nType=Application\nName=Okilum\nExec=env DESKTOPINTEGRATION=1 '{}' %u\nTryExec={}\nIcon=/manager/icon.svg\nX-AppImage-Name=Okilum\n", manager_image.display(), manager_image.display());
        fs::write(&manager, &entry).unwrap();
        // An actual update replaces the old self-installed image in place.
        let staged = managed.with_extension("stage");
        executable(&staged, b"updated self-installed image");
        note_incoming(&managed, &staged, 101).unwrap();
        fs::rename(staged, &managed).unwrap();
        assert_eq!(install(home.path(), &managed, 101).unwrap(), managed);
        assert!(!desktop.exists() && !icon.exists());
        assert_eq!(fs::read_to_string(&manager).unwrap(), entry);
        assert_eq!(fs::read(&manager_image).unwrap(), b"old manager image");
        assert_eq!(fs::read(&managed).unwrap(), b"updated self-installed image");
        assert_eq!(recorded_build(&managed), Some(101));
        // Do not adopt unrelated launchers or missing manager targets by name.
        fs::write(
            &manager,
            entry.replace("X-AppImage-Name=Okilum", "X-AppImage-Name=Other"),
        )
        .unwrap();
        crate::desktop::install(home.path(), &managed).unwrap();
        assert!(desktop.exists());
        fs::write(&manager, &entry).unwrap();
        fs::remove_file(&manager_image).unwrap();
        crate::desktop::install(home.path(), &managed).unwrap();
        assert!(desktop.exists());
        executable(&manager_image, b"old manager image");
        fs::write(build_record(&managed), b"101 stale identity").unwrap();
        crate::desktop::install(home.path(), &managed).unwrap();
        assert!(
            desktop.exists(),
            "an unbound build must not lose its launcher"
        );
        write_build(&managed, 101, &managed).unwrap();
        fs::remove_file(marker(&managed)).unwrap();
        crate::desktop::install(home.path(), &managed).unwrap();
        assert!(
            desktop.exists(),
            "an unowned install must not lose its launcher"
        );
    }

    #[test]
    fn fresh_install_and_legacy_migration_publish_both_launchers_before_removal() {
        for other_file in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let legacy = home.path().join("Applications/Okilum.AppImage");
            executable(&legacy, b"legacy image");
            if other_file {
                fs::write(legacy.parent().unwrap().join("other.AppImage"), b"keep").unwrap();
            }
            crate::desktop::install(home.path(), &legacy).unwrap();
            let (desktop, _) = crate::desktop::paths(home.path()).unwrap();
            let launch = crate::desktop::launcher(home.path()).unwrap();
            assert!(fs::read_to_string(&launch)
                .unwrap()
                .contains("Applications/"));
            let image = install(home.path(), &legacy, 7547).unwrap();
            assert_eq!(
                image,
                home.path().join(".local/share/okilum/Okilum.AppImage")
            );
            let command = home.path().join(".local/bin/okilum");
            let launcher = crate::recovery::launcher_path(&image);
            assert_eq!(fs::read_link(&command).unwrap(), launcher);
            let entry = fs::read_to_string(&desktop).unwrap();
            assert!(!entry.contains("Applications/"));
            assert_eq!(
                entry.matches(&launch.to_string_lossy().to_string()).count(),
                4
            );
            assert!(entry.contains("--vault %f"));
            assert!(entry.contains("--new-draft"));
            assert!(fs::read_to_string(&launch)
                .unwrap()
                .contains("Okilum.AppImage"));
            assert!(!legacy.exists());
            assert_eq!(legacy.parent().unwrap().exists(), other_file);
            crate::desktop::remove(home.path()).unwrap();
            remove(home.path()).unwrap();
            assert!(!image.parent().unwrap().exists());
            assert!(!command.exists());
            assert!(!desktop.exists());
            if other_file {
                assert_eq!(
                    fs::read(legacy.parent().unwrap().join("other.AppImage")).unwrap(),
                    b"keep"
                );
            }
        }
    }

    #[test]
    fn new_download_retires_only_a_legacy_image_referenced_by_our_launcher() {
        for owned_launcher in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let legacy = home.path().join("Applications/Okilum.AppImage");
            executable(&legacy, b"legacy");
            if owned_launcher {
                crate::desktop::install(home.path(), &legacy).unwrap();
            }
            let download = home.path().join("Downloads/new.AppImage");
            executable(&download, b"new");
            let image = install(home.path(), &download, 7548).unwrap();
            assert_eq!(fs::read(&image).unwrap(), b"new");
            assert_eq!(fs::read(&download).unwrap(), b"new");
            assert_eq!(legacy.exists(), !owned_launcher);
            assert!(crate::desktop::points_to(home.path(), &image).unwrap());
        }
    }

    #[test]
    fn failed_desktop_refresh_preserves_the_launchable_legacy_image() {
        let home = tempfile::tempdir().unwrap();
        let legacy = home.path().join("Applications/Okilum.AppImage");
        executable(&legacy, b"legacy");
        let (desktop, _) = crate::desktop::paths(home.path()).unwrap();
        fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        fs::write(&desktop, b"foreign launcher").unwrap();
        assert!(install(home.path(), &legacy, 7547).is_err());
        assert_eq!(fs::read(&legacy).unwrap(), b"legacy");
        assert_eq!(fs::read(desktop).unwrap(), b"foreign launcher");
    }

    #[test]
    fn uninstall_removes_completed_updates_but_refuses_an_active_transaction() {
        if crate::tests::run_in_child(concat!(
            "installation::tests::",
            "uninstall_removes_completed_updates_but_refuses_an_active_transaction"
        )) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("download.AppImage");
        executable(&download, b"old");
        let image = install(home.path(), &download, 7547).unwrap();
        let update = crate::update_lock(&image).unwrap();
        let stage = crate::stage_directory(&image).unwrap().keep();
        fs::write(stage.join("previous.AppImage"), b"rollback").unwrap();
        assert!(remove(home.path()).is_err());
        assert_eq!(fs::read(&image).unwrap(), b"old");
        assert!(stage.exists());
        drop(update);
        crate::desktop::remove(home.path()).unwrap();
        remove(home.path()).unwrap();
        remove(home.path()).unwrap();
        assert!(!image.parent().unwrap().exists());
        assert!(download.exists());
    }

    #[test]
    fn migrates_legacy_updates_and_removes_only_owned_payload() {
        let home = tempfile::tempdir().unwrap();
        let legacy = home.path().join("Applications/Okilum.AppImage");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(legacy.parent().unwrap().join("foreign"), "keep").unwrap();
        fs::write(&legacy, b"old").unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o755)).unwrap();
        let image = install(home.path(), &legacy, 7464).unwrap();
        crate::desktop::install(home.path(), &image).unwrap();
        let (desktop, _) = crate::desktop::paths(home.path()).unwrap();
        let launch = crate::desktop::launcher(home.path()).unwrap();
        let launcher = crate::recovery::launcher_path(&image);
        let entry = fs::read_to_string(&desktop).unwrap();
        assert_eq!(
            entry.matches(&launch.to_string_lossy().to_string()).count(),
            4
        );
        assert!(entry.contains("--vault %f") && entry.contains("--single-file %f"));
        assert!(entry.contains("--new-draft"));
        assert!(!entry.contains("Applications/"));
        assert!(fs::read_to_string(&launch)
            .unwrap()
            .contains(&image.to_string_lossy().to_string()));
        assert!(!legacy.exists());
        assert_eq!(fs::read(&image).unwrap(), b"old");
        let update = home.path().join("new.AppImage");
        fs::write(&update, b"new").unwrap();
        fs::set_permissions(&update, fs::Permissions::from_mode(0o755)).unwrap();
        install(home.path(), &update, 7538).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"new");
        assert_eq!(
            fs::read_link(paths(home.path()).unwrap().1).unwrap(),
            launcher
        );
        crate::desktop::remove(home.path()).unwrap();
        remove(home.path()).unwrap();
        assert!(!desktop.exists());
        assert!(!image.exists());
        assert!(update.exists());
        assert_eq!(
            fs::read(legacy.parent().unwrap().join("foreign")).unwrap(),
            b"keep"
        );
    }
    #[test]
    fn refuses_foreign_image_and_command() {
        let home = tempfile::tempdir().unwrap();
        let (image, command) = paths(home.path()).unwrap();
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::write(&image, b"foreign").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        let candidate = home.path().join("candidate");
        fs::write(&candidate, b"candidate").unwrap();
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(install(home.path(), &candidate, 7538).is_err());
        assert!(remove(home.path()).is_err());
        assert_eq!(fs::read(&image).unwrap(), b"foreign");
        fs::remove_file(&image).unwrap();
        fs::create_dir_all(command.parent().unwrap()).unwrap();
        fs::write(&command, b"foreign").unwrap();
        let source = home.path().join("download");
        fs::write(&source, b"app").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(install(home.path(), &source, 7538).is_err());
        assert!(!image.exists());
    }

    #[test]
    fn managed_launch_records_its_build_beside_a_foreign_command() {
        // #3248: muninn's ~/.local/bin/okilum was a shell wrapper, so every
        // launch of the managed image refused before writing its build record.
        let home = tempfile::tempdir().unwrap();
        let (image, command) = paths(home.path()).unwrap();
        executable(&image, b"7963");
        let image_meta = regular(&image).unwrap();
        note_verified_running(&image, 7963, image_meta.dev(), image_meta.ino());
        let wrapper = b"#!/bin/sh\nexec \"$HOME/.local/share/okilum/Okilum.AppImage\" \"$@\"\n";
        executable(&command, wrapper);
        assert_eq!(install(home.path(), &image, 7963).unwrap(), image);
        assert_eq!(recorded_build(&image), Some(7963));
        assert!(recorded_install(home.path(), &image));
        assert_eq!(fs::read(&command).unwrap(), wrapper);
        assert_eq!(fs::read(&image).unwrap(), b"7963");
        // Control: other bytes are still never installed beside that command.
        let download = home.path().join("download");
        executable(&download, b"7999");
        assert!(install(home.path(), &download, 7999).is_err());
        assert_eq!(fs::read(&image).unwrap(), b"7963");
        assert_eq!(recorded_build(&image), Some(7963));
        assert_eq!(fs::read(&command).unwrap(), wrapper);
    }

    fn executable(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn older_external_launcher_never_downgrades_a_self_updated_install() {
        // #2455: the launcher runs ~/AppImages/okilum.appimage (7464); the
        // managed copy self-updates to 7538; the next launch must keep 7538.
        let home = tempfile::tempdir().unwrap();
        let external = home.path().join("AppImages/okilum.appimage");
        executable(&external, b"7464");
        let image = install(home.path(), &external, 7464).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"7464");
        // Applied self-update replaces the managed bytes; the new process records itself.
        let staged = image.with_extension("stage");
        executable(&staged, b"7538");
        note_incoming(&image, &staged, 7538).unwrap();
        fs::rename(&staged, &image).unwrap();
        record_running(home.path(), &image, 7538).unwrap();
        assert_eq!(install(home.path(), &external, 7464).unwrap(), image);
        assert_eq!(fs::read(&image).unwrap(), b"7538");
        assert_eq!(recorded_build(&image), Some(7538));
        // The same build from the launcher is not a reason to copy either.
        executable(&external, b"7538");
        install(home.path(), &external, 7538).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"7538");
        // A strictly newer manual download still replaces the install.
        executable(&external, b"7539");
        install(home.path(), &external, 7539).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"7539");
        assert_eq!(recorded_build(&image), Some(7539));
        assert_eq!(fs::read(&external).unwrap(), b"7539"); // never written
    }

    #[test]
    fn unknown_installed_build_keeps_the_previous_replacement_behaviour() {
        let home = tempfile::tempdir().unwrap();
        let external = home.path().join("AppImages/okilum.appimage");
        executable(&external, b"old");
        let image = install(home.path(), &external, 7464).unwrap();
        fs::remove_file(build_record(&image)).unwrap(); // installed before #2455
        executable(&external, b"new");
        install(home.path(), &external, 7465).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"new");
    }

    #[test]
    fn running_record_ignores_foreign_paths() {
        let home = tempfile::tempdir().unwrap();
        let external = home.path().join("AppImages/okilum.appimage");
        executable(&external, b"x");
        let image = install(home.path(), &external, 7464).unwrap();
        record_running(home.path(), &external, 9999).unwrap();
        assert_eq!(recorded_build(&image), Some(7464));
    }

    #[test]
    fn active_self_update_blocks_external_replacement() {
        if crate::tests::run_in_child(
            "installation::tests::active_self_update_blocks_external_replacement",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let external = home.path().join("AppImages/okilum.appimage");
        executable(&external, b"7538");
        let image = install(home.path(), &external, 7538).unwrap();
        // The updater holds its transaction lock while staging/applying 7540.
        let lock = crate::update_lock(&image).unwrap();
        let staged = home
            .path()
            .join(".local/share/okilum/.okilum-update-x/new.AppImage");
        executable(&staged, b"7540");
        note_incoming(&image, &staged, 7540).unwrap();
        assert_eq!(recorded_build(&image), Some(7538)); // committed build intact before rename
        executable(&external, b"7539");
        assert_eq!(install(home.path(), &external, 7539).unwrap(), image);
        assert_eq!(fs::read(&image).unwrap(), b"7538");
        // Applied (the helper's mv) before startup confirmation: 7539 must not win.
        fs::rename(&staged, &image).unwrap();
        drop(lock);
        assert_eq!(recorded_build(&image), Some(7540));
        install(home.path(), &external, 7539).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"7540");
        // Not our managed install: nothing recorded.
        note_incoming(&external, &staged, 9999).unwrap();
        assert!(!build_record(&external).exists());
        assert!(!incoming_build_record(&external).exists());
    }

    /// #3308: exec denial (the kernel error a noexec mount returns) must not
    /// publish the managed path or remove the legacy image and launchers.
    /// The child thread blocks execve; the parent still allows it, and the
    /// exec-allowed migration is `fresh_install_and_legacy_migration_publish_both_launchers_before_removal`.
    #[test]
    fn exec_denial_preserves_legacy_source_and_entry_points() {
        const NAME: &str =
            "installation::tests::exec_denial_preserves_legacy_source_and_entry_points";
        if std::env::var_os("OKILUM_EXEC_DENIED").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([NAME, "--exact", "--nocapture"])
                .env("OKILUM_EXEC_DENIED", "1")
                .status()
                .expect("re-exec");
            assert!(
                status.success(),
                "EACCES destination must keep the legacy image and launchers ({status})"
            );
            return;
        }
        deny_execve_in_this_thread();
        let home = tempfile::tempdir().unwrap();
        let legacy = home.path().join("Applications/Okilum.AppImage");
        executable(&legacy, b"legacy image");
        crate::desktop::install(home.path(), &legacy).unwrap();
        let (desktop, _) = crate::desktop::paths(home.path()).unwrap();
        let desktop_before = fs::read(&desktop).unwrap();
        let launch = crate::desktop::launcher(home.path()).unwrap();
        assert!(fs::read_to_string(&launch)
            .unwrap()
            .contains("Applications/"));
        let (image, command) = paths(home.path()).unwrap();
        let error = install(home.path(), &legacy, 7547).unwrap_err();
        assert!(
            error.to_string().contains("EACCES"),
            "exec denial must fail closed before publish: {error:#}"
        );
        assert_eq!(fs::read(&legacy).unwrap(), b"legacy image");
        assert_eq!(fs::read(&desktop).unwrap(), desktop_before);
        assert!(!command.exists());
        assert!(!image.exists());
        // A managed copy that cannot be executed must not steal a later launch.
        executable(&image, b"stuck");
        fs::write(marker(&image), OWNER).unwrap();
        write_build(&image, 8000, &image).unwrap();
        fs::create_dir_all(command.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&image, &command).unwrap();
        let download = home.path().join("Downloads/newer.AppImage");
        executable(&download, b"newer");
        let error = install(home.path(), &download, 8001).unwrap_err();
        assert!(error.to_string().contains("EACCES"), "{error:#}");
        assert_eq!(fs::read(&legacy).unwrap(), b"legacy image");
        assert_eq!(fs::read(&download).unwrap(), b"newer");
        assert_eq!(fs::read(&image).unwrap(), b"stuck");
        assert_eq!(fs::read(&desktop).unwrap(), desktop_before);
        assert_eq!(fs::read_link(&command).unwrap(), image);
    }

    fn deny_execve_in_this_thread() {
        use libc::{sock_filter, sock_fprog};
        let mut filter = [
            sock_filter {
                code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
                jt: 0,
                jf: 0,
                k: 0,
            },
            sock_filter {
                code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                jt: 2,
                jf: 0,
                k: libc::SYS_execve as u32,
            },
            sock_filter {
                code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                jt: 1,
                jf: 0,
                k: libc::SYS_execveat as u32,
            },
            sock_filter {
                code: (libc::BPF_RET | libc::BPF_K) as u16,
                jt: 0,
                jf: 0,
                k: 0x7fff_0000,
            },
            sock_filter {
                code: (libc::BPF_RET | libc::BPF_K) as u16,
                jt: 0,
                jf: 0,
                k: 0x0005_0000 | (libc::EACCES as u32),
            },
        ];
        let prog = sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        unsafe {
            assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
            assert_eq!(
                libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &prog as *const sock_fprog,
                    0,
                    0
                ),
                0,
                "seccomp: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    #[test]
    fn bytes_replaced_by_an_older_okilum_make_the_record_unknown() {
        // #2455 live check: a pre-fix 7543 launcher copied itself over a
        // recorded 7544; the fixed 7544 launcher must then reinstall itself.
        let home = tempfile::tempdir().unwrap();
        let external = home.path().join("AppImages/okilum.appimage");
        executable(&external, b"7544");
        let image = install(home.path(), &external, 7544).unwrap();
        assert_eq!(recorded_build(&image), Some(7544));
        let old = home.path().join(".local/share/okilum/tmp-old");
        executable(&old, b"7543-old-code");
        fs::rename(&old, &image).unwrap(); // what the old copy-and-persist does
        assert_eq!(recorded_build(&image), None);
        install(home.path(), &external, 7544).unwrap();
        assert_eq!(fs::read(&image).unwrap(), b"7544");
        assert_eq!(recorded_build(&image), Some(7544));
        // A legacy record without identity is unknown too.
        fs::write(build_record(&image), "7544").unwrap();
        assert_eq!(recorded_build(&image), None);
    }

    /// #3324: a busy updater or a live backup link must fail before app state,
    /// the desktop entry, or the command symlink is removed.
    #[test]
    fn busy_update_or_backup_link_refuses_before_any_deletion() {
        for backup_link in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let download = home.path().join("download.AppImage");
            executable(&download, b"old");
            let image = install(home.path(), &download, 7547).unwrap();
            let (desktop, _) = crate::desktop::paths(home.path()).unwrap();
            let (_, command) = paths(home.path()).unwrap();
            let marker = home.path().join("app-state");
            fs::write(&marker, b"state").unwrap();
            let _lock = if backup_link {
                let stage = image.parent().unwrap().join(".okilum-update-live");
                fs::create_dir(&stage).unwrap();
                fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
                fs::hard_link(&image, stage.join("previous.AppImage")).unwrap();
                None
            } else {
                Some(crate::update_lock(&image).unwrap())
            };
            let mut purged = false;
            let outcome = PreparedUninstall::prepare(home.path()).and_then(|prepared| {
                purged = true;
                fs::remove_file(&marker)?;
                prepared.finish()
            });
            assert!(outcome.is_err(), "backup_link={backup_link}");
            assert!(!purged, "purge ran before the refusal");
            assert!(marker.exists(), "app state deleted");
            assert!(desktop.exists(), "desktop entry deleted");
            assert!(command.exists(), "command symlink deleted");
            assert!(image.exists(), "image deleted");
            let error = outcome.unwrap_err().to_string();
            if backup_link {
                assert!(error.contains("linked"), "{error}");
            } else {
                assert!(error.contains("updater"), "{error}");
            }
        }
    }

    #[test]
    fn prepare_holds_the_update_lock_until_finish_removes_the_payload() {
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("download.AppImage");
        executable(&download, b"old");
        let image = install(home.path(), &download, 7547).unwrap();
        let (desktop, icon) = crate::desktop::paths(home.path()).unwrap();
        let (_, command) = paths(home.path()).unwrap();
        let prepared = PreparedUninstall::prepare(home.path()).unwrap();
        assert!(
            crate::update_lock(&image).is_err(),
            "uninstall must hold the update lock before deletion"
        );
        assert!(desktop.exists() && icon.exists() && command.exists() && image.exists());
        prepared.finish().unwrap();
        assert!(!desktop.exists() && !icon.exists() && !command.exists() && !image.exists());
        assert!(download.exists());
    }

    #[test]
    fn manager_entry_under_xdg_data_home_does_not_copy_the_image() {
        const NAME: &str =
            "installation::tests::manager_entry_under_xdg_data_home_does_not_copy_the_image";
        if std::env::var_os("OKILUM_XDG_TEST_CASE").is_none() {
            let sandbox = tempfile::tempdir().unwrap();
            crate::xdg::in_test_process(
                NAME,
                "manager",
                &sandbox.path().join("home"),
                &sandbox.path().join("xdg"),
            );
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let data = crate::xdg::data_home(&home);
        let source = home.join("Gear/Okilum.AppImage");
        executable(&source, b"manager");
        let applications = data.join("applications");
        fs::create_dir_all(&applications).unwrap();
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Okilum\nExec=env '{}' %u\nTryExec={}\nX-AppImage-Name=Okilum\n",
            source.display(),
            source.display()
        );
        let shortcut = applications.join("gearlever_okilum.desktop");
        fs::write(&shortcut, &entry).unwrap();
        let (image, command) = paths(&home).unwrap();
        assert_eq!(install(&home, &source, 100).unwrap(), source);
        assert!(!image.exists() && !command.exists());
        assert_eq!(fs::read_to_string(shortcut).unwrap(), entry);
    }

    #[test]
    fn cross_filesystem_migration_preserves_mode_build_and_source_on_failure() {
        let home = tempfile::tempdir().unwrap();
        let old = default_image(home.path());
        let image = home.path().join("xdg/okilum/Okilum.AppImage");
        executable(&old, b"previous");
        write_build(&old, 11, &old).unwrap();
        fs::create_dir_all(image.parent().unwrap()).unwrap();

        let cross_device = |_: &Path, _: &Path| Err(io::Error::from_raw_os_error(libc::EXDEV));
        let metadata = regular(&old).unwrap();
        fs::create_dir(&image).unwrap();
        assert!(relocate_image(&old, &image, &metadata, cross_device).is_err());
        assert!(image.is_dir());
        assert_eq!(fs::read(&old).unwrap(), b"previous");
        assert_eq!(recorded_build(&old), Some(11));

        fs::remove_dir(&image).unwrap();
        relocate_image(&old, &image, &metadata, cross_device).unwrap();
        assert!(!old.exists());
        assert_eq!(fs::read(&image).unwrap(), b"previous");
        assert_eq!(regular(&image).unwrap().mode() & 0o777, 0o755);
        assert_eq!(recorded_build(&image), Some(11));
    }

    #[test]
    fn owned_default_install_moves_to_xdg_data_home_and_foreign_bytes_stay() {
        const NAME: &str = "installation::tests::owned_default_install_moves_to_xdg_data_home_and_foreign_bytes_stay";
        let Ok(case) = std::env::var("OKILUM_XDG_TEST_CASE") else {
            for case in [
                "running-legacy",
                "stale-migration",
                "older-download",
                "stale-command",
                "foreign",
                "foreign-link",
            ] {
                let sandbox = tempfile::tempdir().unwrap();
                crate::xdg::in_test_process(
                    NAME,
                    case,
                    &sandbox.path().join("home"),
                    &sandbox.path().join("xdg"),
                );
            }
            return;
        };
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let old = default_image(&home);
        let (image, command) = paths(&home).unwrap();
        assert_ne!(image, old);
        let download = home.join("download.AppImage");
        executable(&download, b"download");
        executable(&old, b"previous");

        if case == "foreign" {
            assert_eq!(install(&home, &download, 10).unwrap(), image);
            assert_eq!(fs::read(&old).unwrap(), b"previous");
            return;
        }

        fs::write(marker(&old), OWNER).unwrap();
        fs::create_dir_all(command.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&old, &command).unwrap();
        let (source, expected_build) = match case.as_str() {
            "older-download" => {
                write_build(&old, 11, &old).unwrap();
                (&download, 11)
            }
            "running-legacy" => {
                let old_meta = regular(&old).unwrap();
                note_verified_running(&image, 10, old_meta.dev(), old_meta.ino());
                (&old, 10)
            }
            "stale-migration" => {
                // Replacement at `old` carries its own build record (11); a stale
                // process (10) migrating it must preserve 11 and never stamp 10.
                write_build(&old, 11, &old).unwrap();
                (&old, 11)
            }
            "stale-command" => {
                fs::remove_file(&old).unwrap();
                executable(&image, b"previous");
                fs::write(marker(&image), OWNER).unwrap();
                write_build(&image, 10, &image).unwrap();
                (&image, 10)
            }
            "foreign-link" => {
                fs::remove_file(&old).unwrap();
                std::os::unix::fs::symlink(&download, &old).unwrap();
                assert!(install(&home, &download, 10).is_err());
                assert!(!image.exists());
                assert_eq!(fs::read_link(&command).unwrap(), old);
                assert_eq!(fs::read_link(&old).unwrap(), download);
                return;
            }
            _ => unreachable!(),
        };
        assert_eq!(install(&home, source, 10).unwrap(), image);
        assert_eq!(fs::read(&image).unwrap(), b"previous");
        assert_eq!(recorded_build(&image), Some(expected_build));
        assert!(!old.exists());
        assert_eq!(
            fs::read_link(&command).unwrap(),
            crate::recovery::launcher_path(&image)
        );
        assert!(crate::desktop::paths(&home).unwrap().0.is_file());
    }

    #[test]
    fn uninstall_removes_only_stages_bound_to_managed_image_and_preserves_other_and_legacy_stages()
    {
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("download.AppImage");
        executable(&download, b"old");
        let image = install(home.path(), &download, 7547).unwrap();
        let install_dir = image.parent().unwrap();

        let owned_stage = crate::stage_directory(&image).unwrap().keep();
        fs::write(owned_stage.join("completed"), b"committed").unwrap();
        fs::write(owned_stage.join("previous.AppImage"), b"owned backup").unwrap();

        let other = image.with_file_name("Other.AppImage");
        let other_stage = crate::stage_directory(&other).unwrap().keep();
        fs::write(other_stage.join("new.AppImage"), b"other payload").unwrap();

        let legacy_stage = install_dir.join(".okilum-update-legacy");
        fs::create_dir(&legacy_stage).unwrap();
        fs::set_permissions(&legacy_stage, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(legacy_stage.join("previous.AppImage"), b"legacy backup").unwrap();

        let digest = crate::StageTarget::for_target(&image).unwrap().name_sha256;
        let incomplete_stage =
            install_dir.join(format!("{}{digest}-incomplete", crate::STAGE_PREFIX));
        fs::create_dir(&incomplete_stage).unwrap();
        fs::set_permissions(&incomplete_stage, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            incomplete_stage.join("previous.AppImage"),
            b"incomplete backup",
        )
        .unwrap();

        crate::desktop::remove(home.path()).unwrap();
        PreparedUninstall::prepare(home.path())
            .unwrap()
            .finish()
            .unwrap();

        assert!(!image.exists());
        assert!(!owned_stage.exists());
        assert_eq!(
            fs::read(other_stage.join("new.AppImage")).unwrap(),
            b"other payload"
        );
        assert_eq!(
            fs::read(legacy_stage.join("previous.AppImage")).unwrap(),
            b"legacy backup"
        );
        assert_eq!(
            fs::read(incomplete_stage.join("previous.AppImage")).unwrap(),
            b"incomplete backup"
        );
        assert!(install_dir.is_dir());
    }
    #[test]
    fn next_command_launch_after_helper_sigkill_restores_previous_image() {
        if crate::tests::run_in_child(
            "installation::tests::next_command_launch_after_helper_sigkill_restores_previous_image",
        ) {
            return;
        }
        use std::os::fd::AsRawFd;
        use std::os::unix::process::ExitStatusExt;

        let home = tempfile::tempdir().unwrap();
        let original = b"#!/bin/sh\nprintf 'previous image launched\\n'\n";
        let replacement = b"#!/bin/sh\nexit 42\n";
        let download = home.path().join("download.AppImage");
        executable(&download, original);
        let image = install(home.path(), &download, 7547).unwrap();
        let (_, command) = paths(home.path()).unwrap();
        let stage = crate::stage_directory(&image).unwrap();
        let next = stage.path().join("new.AppImage");
        executable(&next, replacement);
        fs::hard_link(&image, stage.path().join("previous.AppImage")).unwrap();

        // Intercept sync immediately after the actual rename and fsync. The
        // checkpoint is shared with main's APPLY, so the same test fails there.
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        executable(
            &bin.join("sync"),
            br#"#!/bin/sh
"$REAL_SYNC" "$@" || exit
if [ "${2-}" = "$UPDATE_TARGET" ]; then kill -KILL "$PPID"; fi
"#,
        );
        let system_path = std::env::var_os("PATH").unwrap();
        let real_sync = std::env::split_paths(&system_path)
            .map(|directory| directory.join("sync"))
            .find(|path| path.is_file())
            .unwrap();
        let test_path =
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&system_path)))
                .unwrap();
        let lock = crate::update_lock(&image).unwrap();
        let mut helper = crate::helper_command(crate::apply_script());
        helper
            .env("PATH", test_path)
            .env("REAL_SYNC", real_sync)
            .env("UPDATE_TARGET", &image)
            .arg(i32::MAX.to_string())
            .arg(&image)
            .arg(stage.path())
            .arg(crate::sha(&next).unwrap())
            .arg(crate::sha(&image).unwrap());
        let (mut helper, _) = crate::start_helper(helper, lock.as_raw_fd(), false).unwrap();
        drop(lock);
        assert_eq!(helper.wait().unwrap().signal(), Some(libc::SIGKILL));
        assert_eq!(fs::read(&image).unwrap(), replacement);
        assert_eq!(
            fs::read(stage.path().join("previous.AppImage")).unwrap(),
            original
        );

        let launch = Command::new(command).output().unwrap();
        assert!(
            launch.status.success(),
            "next launch failed ({}): {}",
            launch.status,
            String::from_utf8_lossy(&launch.stderr)
        );
        assert_eq!(launch.stdout, b"previous image launched\n");
        assert_eq!(fs::read(&image).unwrap(), original);
    }

    #[test]
    fn auto_rollback_preserves_committed_build_metadata_against_older_download() {
        let home = tempfile::tempdir().unwrap();
        let v1 = home.path().join("Downloads/v1.AppImage");
        executable(&v1, b"v1-7600");
        let image = install(home.path(), &v1, 7600).unwrap();
        assert_eq!(recorded_build(&image), Some(7600));

        // Arm v2 (7700): hard-link backup and note incoming build.
        let stage = crate::stage_directory(&image).unwrap();
        let previous = stage.path().join("previous.AppImage");
        let staged_new = stage.path().join("new.AppImage");
        fs::hard_link(&image, &previous).unwrap();
        executable(&staged_new, b"v2-7700");
        note_incoming(&image, &staged_new, 7700).unwrap();

        // Before rename, committed build must still identify the installed v1.
        assert_eq!(
            recorded_build(&image),
            Some(7600),
            "note_incoming must not clobber the committed build before apply"
        );

        // After rename and before confirmation, downgrade protection must see 7700.
        fs::rename(&staged_new, &image).unwrap();
        assert_eq!(recorded_build(&image), Some(7700));

        // Auto-rollback restores the previous inode; even before relaunching v1,
        // the committed build record must still identify v1 (7600), never unknown.
        fs::rename(&previous, &image).unwrap();
        assert_eq!(
            recorded_build(&image),
            Some(7600),
            "auto-rollback must leave committed build 7600 intact without waiting for relaunch"
        );

        // An unrelated older downloaded AppImage must not overwrite the restored v1.
        let older = home.path().join("Downloads/older-7400.AppImage");
        executable(&older, b"older-7400");
        assert_eq!(install(home.path(), &older, 7400).unwrap(), image);
        assert_eq!(fs::read(&image).unwrap(), b"v1-7600");
        assert_eq!(recorded_build(&image), Some(7600));

        // When an update does confirm, incoming build is promoted and cleaned up.
        let staged_v3 = stage.path().join("v3.AppImage");
        executable(&staged_v3, b"v3-7800");
        note_incoming(&image, &staged_v3, 7800).unwrap();
        assert!(incoming_build_record(&image).is_file());
        fs::rename(&staged_v3, &image).unwrap();
        assert_eq!(recorded_build(&image), Some(7800));
        promote_incoming_build(&image).unwrap();
        assert!(!incoming_build_record(&image).exists());
        assert_eq!(recorded_build(&image), Some(7800));
    }

    #[test]
    fn record_running_does_not_overwrite_different_recorded_build_or_active_update() {
        if crate::tests::run_in_child(concat!(
            "installation::tests::",
            "record_running_does_not_overwrite_different_recorded_build_or_active_update"
        )) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let v1 = home.path().join("Downloads/v1.AppImage");
        executable(&v1, b"v1-7600");
        let image = install(home.path(), &v1, 7600).unwrap();
        let v2 = home.path().join("Downloads/v2.AppImage");
        executable(&v2, b"v2-7700");
        install(home.path(), &v2, 7700).unwrap();
        assert_eq!(recorded_build(&image), Some(7700));

        // A stale process from build 7600 calling record_running must never
        // bind its stale build number to the newer installed inode.
        record_running(home.path(), &image, 7600).unwrap();
        assert_eq!(
            recorded_build(&image),
            Some(7700),
            "stale record_running must not overwrite a different recorded build"
        );

        // Holding the update lock prevents record_running from promoting incoming metadata.
        // Another test's fork can hold the lock for a moment after its release.
        let lock = crate::recovery::acquire_lock_wait(&image, std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let staged = home.path().join(".local/share/okilum/tmp-incoming");
        executable(&staged, b"v3-7800");
        note_incoming(&image, &staged, 7800).unwrap();
        fs::rename(&staged, &image).unwrap();
        assert_eq!(committed_build(&image), None);
        assert_eq!(recorded_build(&image), Some(7800));
        record_running(home.path(), &image, 7800).unwrap();
        assert_eq!(
            committed_build(&image),
            None,
            "record_running must not promote metadata while update_lock is held"
        );
        drop(lock);
        // Another test's fork can hold the lock for a moment after its release,
        // and record_running skips a busy lock.
        let deadline = Instant::now() + Duration::from_secs(5);
        while committed_build(&image).is_none() && Instant::now() < deadline {
            record_running(home.path(), &image, 7800).unwrap();
        }
        assert_eq!(committed_build(&image), Some(7800));

        // commit_build_for_identity refuses to stamp an old build onto a replaced inode.
        let v3_meta = fs::symlink_metadata(&image).unwrap();
        let v4 = home.path().join("Downloads/v4.AppImage");
        executable(&v4, b"v4-7900");
        install(home.path(), &v4, 7900).unwrap();
        commit_build_for_identity(&image, 7800, v3_meta.dev(), v3_meta.ino()).unwrap();
        assert_eq!(recorded_build(&image), Some(7900));
    }

    #[test]
    fn stale_record_running_does_not_stamp_unrecorded_replacement_inode() {
        let home = tempfile::tempdir().unwrap();
        let v1 = home.path().join("Downloads/v1.AppImage");
        executable(&v1, b"v1-7600");
        let image = install(home.path(), &v1, 7600).unwrap();
        assert_eq!(recorded_build(&image), Some(7600));

        // Replace managed image with an unrecorded replacement inode (no matching
        // .appimage-build or .appimage-build-incoming).
        let unrecorded = home.path().join(".local/share/okilum/tmp-manual-replace");
        executable(&unrecorded, b"manual-unrecorded");
        fs::rename(&unrecorded, &image).unwrap();
        assert_eq!(recorded_build(&image), None);

        // A stale process calling record_running must NOT stamp its old build onto
        // an unverified/unrecorded replacement inode.
        record_running(home.path(), &image, 7600).unwrap();
        assert_eq!(
            recorded_build(&image),
            None,
            "stale record_running must not stamp build 7600 onto an unrecorded replacement inode"
        );
    }

    #[test]
    fn managed_install_does_not_stamp_stale_build_onto_already_replaced_image() {
        let home = tempfile::tempdir().unwrap();
        let v1 = home.path().join("Downloads/v1.AppImage");
        executable(&v1, b"v1-7600");
        let image = install(home.path(), &v1, 7600).unwrap();
        assert_eq!(recorded_build(&image), Some(7600));

        // Replace managed image BEFORE install() enters (unrecorded replacement inode).
        let unrecorded = home.path().join(".local/share/okilum/tmp-replaced");
        executable(&unrecorded, b"manual-unrecorded");
        fs::rename(&unrecorded, &image).unwrap();
        assert_eq!(recorded_build(&image), None);

        // Stale managed process calling install(home, &image, 7600) must NOT stamp
        // its old build onto the already-replaced unrecorded inode.
        assert_eq!(install(home.path(), &image, 7600).unwrap(), image);
        assert_eq!(
            recorded_build(&image),
            None,
            "running_managed install must not stamp stale build onto an already-replaced image"
        );

        // Same check on the external_launcher early-return route.
        let applications = home.path().join(".local/share/applications");
        fs::create_dir_all(&applications).unwrap();
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Okilum\nExec=env DESKTOPINTEGRATION=1 '{}' %u\nTryExec={}\nX-AppImage-Name=Okilum\n",
            image.display(),
            image.display()
        );
        fs::write(applications.join("gearlever_okilum.desktop"), &entry).unwrap();
        assert_eq!(install(home.path(), &image, 7600).unwrap(), image);
        assert_eq!(
            recorded_build(&image),
            None,
            "external_launcher install must not stamp stale build onto an already-replaced image"
        );
    }

    fn type2_image(path: &Path, tag: &[u8]) {
        let mut bytes = vec![0u8; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[8..11].copy_from_slice(b"AI\x02");
        bytes.extend_from_slice(tag);
        executable(path, &bytes);
    }

    fn staging_leftovers(image: &Path) -> Vec<String> {
        fs::read_dir(image.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".unpack-staging-") || n.starts_with(".tmp"))
            .collect()
    }

    /// #4018: an ordinary managed start no longer unpacks during startup;
    /// the tree appears only through the after-first-frame publish, and a
    /// replaced image never keeps pointing at the previous build's tree.
    #[test]
    fn managed_start_defers_unpack_to_background_publish() {
        if crate::tests::run_in_child(
            "installation::tests::managed_start_defers_unpack_to_background_publish",
        ) {
            return;
        }
        let _env = crate::unpacked::test_support::unpack_env_lock();
        let home = tempfile::tempdir().unwrap();
        let fixture = home.path().join("fixture");
        executable(
            &crate::unpacked::runtime_binary(&fixture.join("squashfs-root")),
            b"#!/bin/sh\n",
        );
        unsafe {
            std::env::set_var("OKILUM_TEST_UNPACK_ROOT", &fixture);
        }
        let result = std::panic::catch_unwind(|| {
            let download = home.path().join("Okilum-8615.AppImage");
            type2_image(&download, b"8615");
            let image = install(home.path(), &download, 8615).unwrap();
            assert!(
                !crate::unpacked::unpacked_root(&image).unwrap().exists(),
                "install must not unpack synchronously"
            );
            assert_eq!(crate::unpacked::read_active_build(&image).unwrap(), None);

            // Only the process running the managed image publishes.
            assert_eq!(
                publish_managed_unpacked(home.path(), &download, 8615).unwrap(),
                None
            );
            let tree = publish_managed_unpacked(home.path(), &image, 8615)
                .unwrap()
                .expect("published");
            assert_eq!(tree, crate::unpacked::version_dir(&image, 8615).unwrap());
            assert_eq!(
                crate::unpacked::read_active_build(&image).unwrap(),
                Some(8615)
            );
            assert_eq!(
                publish_managed_unpacked(home.path(), &image, 8615).unwrap(),
                None,
                "the next start has nothing to unpack"
            );

            // A newer download replaces the image: the 8615 tree must not run
            // for it, before any unpack of 8616 has happened.
            let newer = home.path().join("Okilum-8616.AppImage");
            type2_image(&newer, b"8616");
            install(home.path(), &newer, 8616).unwrap();
            assert_eq!(crate::unpacked::read_active_build(&image).unwrap(), None);

            // A busy install lock skips the publish and leaves no staging.
            let lock = open_install_lock(&image).unwrap();
            lock.lock().unwrap();
            assert_eq!(
                publish_managed_unpacked(home.path(), &image, 8616).unwrap(),
                None
            );
            drop(lock);
            assert_eq!(crate::unpacked::read_active_build(&image).unwrap(), None);
            assert!(staging_leftovers(&image).is_empty());

            let tree = publish_managed_unpacked(home.path(), &image, 8616)
                .unwrap()
                .expect("published");
            assert_eq!(tree, crate::unpacked::version_dir(&image, 8616).unwrap());
            assert_eq!(
                crate::unpacked::read_active_build(&image).unwrap(),
                Some(8616)
            );
            assert!(staging_leftovers(&image).is_empty());
        });
        unsafe {
            std::env::remove_var("OKILUM_TEST_UNPACK_ROOT");
        }
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
