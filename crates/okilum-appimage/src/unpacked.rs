//! One-time AppImage unpack into a versioned profile tree (#3910).
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

pub const ACTIVE_FILE: &str = ".unpacked-active";
pub const STAGE_PREVIOUS_BUILD_FILE: &str = "previous-unpacked-build";
pub const STAGE_NEXT_DIR: &str = "unpacked-next";

pub fn data_root(image: &Path) -> Result<PathBuf> {
    let parent = image.parent().context("Managed AppImage has no parent")?;
    Ok(parent.to_path_buf())
}

pub fn unpacked_root(image: &Path) -> Result<PathBuf> {
    Ok(data_root(image)?.join("unpacked"))
}

pub fn version_dir(image: &Path, build: u64) -> Result<PathBuf> {
    Ok(unpacked_root(image)?.join(build.to_string()))
}

pub fn runtime_binary(tree: &Path) -> PathBuf {
    tree.join("usr/bin/okilum")
}

pub fn active_record_path(image: &Path) -> Result<PathBuf> {
    Ok(data_root(image)?.join(ACTIVE_FILE))
}

/// Type-2 AppImages are ELF binaries with `AI\x02` at offset 8 (not at offset 0).
pub(crate) fn looks_like_type2_appimage(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 11];
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    file.read_exact(&mut header).is_ok()
        && header.starts_with(b"\x7fELF")
        && header[8..11] == *b"AI\x02"
}

pub fn read_active_build(image: &Path) -> Result<Option<u64>> {
    let path = active_record_path(image)?;
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return Ok(None);
    };
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o7777 == 0o600,
        "Refusing unsafe unpacked active record: {}",
        path.display()
    );
    let text = fs::read_to_string(&path)?;
    let build = text
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .parse::<u64>()
        .ok();
    Ok(build.filter(|b| *b > 0))
}

fn verify_tree(tree: &Path) -> Result<()> {
    let root = fs::symlink_metadata(tree)
        .with_context(|| format!("Missing unpack tree {}", tree.display()))?;
    ensure!(
        root.is_dir() && root.uid() == unsafe { libc::geteuid() },
        "Unpacked tree is not an owned directory: {}",
        tree.display()
    );
    let lib = tree.join("usr/lib");
    if let Ok(lib_meta) = fs::symlink_metadata(&lib) {
        ensure!(
            lib_meta.is_dir() && !lib_meta.file_type().is_symlink(),
            "Unpacked usr/lib must be a directory, not a symlink"
        );
    }
    let binary = runtime_binary(tree);
    let meta = fs::symlink_metadata(&binary)
        .with_context(|| format!("Unpacked runtime missing at {}", binary.display()))?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() },
        "Unpacked runtime is not a regular file: {}",
        binary.display()
    );
    ensure!(
        meta.permissions().mode() & 0o111 != 0 && meta.len() > 0,
        "Unpacked runtime is empty or not executable"
    );
    Ok(())
}

/// Written last into a tree, once its files are on disk: the build with the
/// number and size of the files a start needs, then the same for all files. It
/// proves that the tree was published completely (#4238). `okilum-launch`
/// compares only the first line, to start as fast as before. The shell twins
/// are `describe_tree_sh` and `seal_unpacked_build_sh`.
const TREE_PROOF: &str = ".okilum-tree";
/// First published Linux build that seals unpacked trees with `.okilum-tree`
/// (PR #4327 / `437a79ef0`, merging #4248). Older builds (`< 8785`) never
/// wrote a proof and remain usable without one when selected or proven by a
/// stage; newer builds (`>= 8785`) require `.okilum-tree` (#4272).
pub(crate) const FIRST_SEALED_BUILD: u64 = 8785;
/// Whether `APPIMAGE_EXTRACT_AND_RUN` can extract into the runtime's temp base
/// (`TMPDIR` when set, else `/tmp`, matching `runtime.c`). Called only when a
/// build `>= FIRST_SEALED_BUILD` has no `.okilum-tree` at all. Use the launcher's
/// probe so missing tools and exec denials make the same choice (#4567).
fn appimage_can_extract() -> bool {
    #[cfg(test)]
    if std::env::var_os("OKILUM_TEST_EXTRACT_NOEXEC").is_some() {
        return false;
    }
    #[cfg(test)]
    if let Some(kib) = std::env::var_os("OKILUM_TEST_EXTRACT_FREE_KIB")
        .and_then(|v| v.to_str().and_then(|s| s.parse::<u64>().ok()))
    {
        return kib >= 512 * 1024;
    }
    extraction_probe()
        .status()
        .is_ok_and(|status| status.success())
}

fn extraction_probe() -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", &format!("{SHELL_HELPERS}\nappimage_can_extract_sh")]);
    command
}

/// Files and links below `tree`, and its directories.
fn walk_tree(tree: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let (mut files, mut directories) = (Vec::new(), vec![tree.to_path_buf()]);
    let mut next = 0;
    while next < directories.len() {
        for entry in fs::read_dir(&directories[next])? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                directories.push(entry.path());
            } else if next > 0 || entry.file_name() != TREE_PROOF {
                files.push(entry.path());
            }
        }
        next += 1;
    }
    Ok((files, directories))
}

fn describe_tree(tree: &Path, files: &[PathBuf], build: u64) -> Result<String> {
    let needed = ["usr/bin", "usr/lib", "usr/lib/x86_64-linux-gnu"].map(|d| tree.join(d));
    let (mut start, mut all) = ((0, 0), (0, 0));
    for file in files {
        let size = fs::symlink_metadata(file)?.len();
        all = (all.0 + 1, all.1 + size);
        let hidden = file
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
        if !hidden && needed.iter().any(|dir| file.parent() == Some(dir)) {
            start = (start.0 + 1, start.1 + size);
        }
    }
    Ok(format!(
        "{build} {} {}\n{} {}\n",
        start.0, start.1, all.0, all.1
    ))
}

/// Put the files on disk, then the proof. This takes seconds for a real tree:
/// only the background unpack may call it.
pub(crate) fn seal_tree(tree: &Path, build: u64) -> Result<()> {
    let (files, directories) = walk_tree(tree)?;
    for path in files.iter().chain(directories.iter().rev()) {
        if !path.is_symlink() {
            File::open(path)?.sync_all()?;
        }
    }
    let proof = describe_tree(tree, &files, build)?;
    write_private_atomic(&tree.join(TREE_PROOF), proof.as_bytes())
}

/// `None` for an older build (`< FIRST_SEALED_BUILD`) without a proof, or a
/// newer build without a proof when the AppImage has no room to extract.
fn tree_complete(tree: &Path, build: u64) -> Option<bool> {
    let proof = tree.join(TREE_PROOF);
    if proof.symlink_metadata().is_err() {
        return (build >= FIRST_SEALED_BUILD && appimage_can_extract()).then_some(false);
    }
    let found = walk_tree(tree).and_then(|(files, _)| describe_tree(tree, &files, build));
    Some(matches!((found, fs::read_to_string(proof)), (Ok(a), Ok(b)) if a == b))
}

/// Whether a start may run `unpacked/<build>`. Without that file the proof is what
/// it was for older builds: the selection, written last, or that the caller
/// knows the tree to be good. The shell twin is `unpacked_ready_sh`.
fn tree_usable(image: &Path, build: u64, proven: bool) -> bool {
    version_dir(image, build).is_ok_and(|tree| {
        verify_tree(&tree).is_ok()
            && tree_complete(&tree, build)
                .unwrap_or_else(|| proven || read_active_build(image).ok().flatten() == Some(build))
    })
}

/// Real `--appimage-extract` writes `squashfs-root/` beneath the destination cwd.
fn normalize_extract_layout(destination: &Path) -> Result<()> {
    let nested = destination.join("squashfs-root");
    if nested.is_dir() {
        ensure!(
            !nested
                .symlink_metadata()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(true),
            "squashfs-root extract path is a symlink"
        );
        if verify_tree(&nested).is_ok() {
            let promote = destination.join(".squashfs-promote");
            if promote.exists() {
                fs::remove_dir_all(&promote)?;
            }
            fs::rename(&nested, &promote)?;
            for entry in fs::read_dir(&promote)? {
                let entry = entry?;
                fs::rename(entry.path(), destination.join(entry.file_name()))?;
            }
            fs::remove_dir(&promote)?;
        }
    }
    verify_tree(destination)
}

const IOPRIO_WHO_PROCESS: libc::c_int = 1;
const IOPRIO_CLASS_IDLE: libc::c_int = 3;
const IOPRIO_CLASS_SHIFT: libc::c_int = 13;
/// Lowest CPU priority for the unpack child (`nice -n 19`).
pub const UNPACK_NICE: libc::c_int = 19;

/// Run the child at the lowest CPU priority and in the idle IO class, the
/// equivalent of `nice -n 19 ionice -c3` (#4018). The 326 MiB unpack is
/// a burst of about a hundred new executables; on an encrypted disk with
/// an on-access scanner that burst must not compete with the desktop.
/// Both calls are best effort: a kernel that refuses them still unpacks.
/// The child also dies with the thread that waits for it, so a quit
/// during a background unpack does not leave the extractor writing.
fn low_priority(command: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: only async-signal-safe syscalls run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setpriority(libc::PRIO_PROCESS, 0, UNPACK_NICE);
            libc::syscall(
                libc::SYS_ioprio_set,
                IOPRIO_WHO_PROCESS,
                0,
                IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT,
            );
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    command
}

/// Extract `appimage` into an empty destination with the official `--appimage-extract` flag.
pub fn extract_appimage(appimage: &Path, destination: &Path) -> Result<()> {
    ensure!(appimage.is_absolute(), "AppImage path must be absolute");
    ensure!(
        destination.is_absolute(),
        "Unpack destination must be absolute"
    );
    if !destination.exists() {
        fs::create_dir_all(destination)?;
    }
    ensure!(
        fs::read_dir(destination)?.next().is_none(),
        "Unpack destination must be empty"
    );
    #[cfg(test)]
    if let Some(source) = test_support::unpack_root_override() {
        copy_tree(&source, destination)?;
        return normalize_extract_layout(destination);
    }
    let status = low_priority(&mut Command::new(appimage))
        .arg("--appimage-extract")
        .current_dir(destination)
        .status()
        .with_context(|| format!("Run AppImage extract for {}", appimage.display()))?;
    ensure!(status.success(), "AppImage extract failed with {}", status);
    normalize_extract_layout(destination)
}

#[cfg_attr(not(test), allow(dead_code))]
fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// A record that already names `build` is left alone, so a full disk cannot
/// lose a selection that is right (#4238).
pub(crate) fn write_active_record(image: &Path, build: u64) -> Result<()> {
    if read_active_build(image).ok().flatten() == Some(build) {
        return Ok(());
    }
    let path = active_record_path(image)?;
    let parent = path.parent().context("active record parent")?.to_path_buf();
    fs::create_dir_all(&parent)?;
    let mut temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(&parent)?;
    writeln!(temp, "{build}")?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(&parent)?.sync_all()?;
    Ok(())
}

/// Unpack `appimage` into a temp directory, verify, then rename to `unpacked/<build>/`.
pub fn publish_from_appimage(appimage: &Path, build: u64) -> Result<PathBuf> {
    let root = unpacked_root(appimage)?;
    fs::create_dir_all(&root)?;
    let final_dir = version_dir(appimage, build)?;
    if tree_intact(appimage, build) {
        write_active_record(appimage, build)?;
        return Ok(final_dir);
    }
    let staging = extract_to_staging(appimage, build)?;
    activate_staging(appimage, staging, build)
}

const STAGING_PREFIX: &str = ".unpack-staging-";

/// Unpack `appimage` into a private staging directory beside it. Nothing
/// reads a staging directory: only [`activate_staging`] renames it into
/// `unpacked/<build>`. A staging directory left by a process that died
/// mid-unpack is removed here (#4018). The tree is on disk and sealed on return.
pub(crate) fn extract_to_staging(appimage: &Path, build: u64) -> Result<tempfile::TempDir> {
    let parent = data_root(appimage)?;
    remove_stale_staging(&parent);
    let staging = tempfile::Builder::new()
        .prefix(&format!("{STAGING_PREFIX}{}-", std::process::id()))
        .tempdir_in(&parent)?;
    extract_appimage(appimage, staging.path())?;
    seal_tree(staging.path(), build)?;
    Ok(staging)
}

/// Publish a verified staging tree as `unpacked/<build>` and make it active.
/// An existing usable tree wins; the staging copy is then discarded. Any other
/// tree of that build is replaced.
pub(crate) fn activate_staging(
    appimage: &Path,
    staging: tempfile::TempDir,
    build: u64,
) -> Result<PathBuf> {
    verify_tree(staging.path())?;
    let root = unpacked_root(appimage)?;
    fs::create_dir_all(&root)?;
    let final_dir = version_dir(appimage, build)?;
    if tree_intact(appimage, build) {
        staging.close().ok();
    } else {
        let retired = root.join(format!("{build}.retiring.{}", std::process::id()));
        let replaced = final_dir.symlink_metadata().is_ok();
        if replaced {
            fs::rename(&final_dir, &retired)?;
        }
        let staged = staging.keep();
        if let Err(error) = fs::rename(&staged, &final_dir) {
            if replaced {
                let _ = fs::rename(&retired, &final_dir);
            }
            let _ = fs::remove_dir_all(&staged);
            return Err(error)
                .with_context(|| format!("Activate unpacked tree at {}", final_dir.display()));
        }
        if replaced {
            let _ = fs::remove_dir_all(&retired);
        }
    }
    write_active_record(appimage, build)?;
    File::open(&root)?.sync_all()?;
    Ok(final_dir)
}

fn remove_stale_staging(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let own = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(STAGING_PREFIX)) else {
            continue;
        };
        let Some(pid) = rest
            .split('-')
            .next()
            .and_then(|pid| pid.parse::<libc::pid_t>().ok())
            .filter(|pid| *pid > 0)
        else {
            continue;
        };
        if pid as u32 == own || !process_gone(pid) {
            continue;
        }
        let Ok(meta) = entry.path().symlink_metadata() else {
            continue;
        };
        if meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn process_gone(pid: libc::pid_t) -> bool {
    let failed = unsafe { libc::kill(pid, 0) } == -1;
    failed && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// The build a start of `image` runs (docs/linux-appimage-update.md, #4238):
/// the one in the record bound to the installed file. Only without a bound
/// record does the stage of a restore decide, if this start has one, or the
/// active selection, and never for the build that the restore has replaced.
/// The shell twin is `select_build_sh`.
pub(crate) fn selected_build(image: &Path, restored_from: Option<&Path>) -> Option<u64> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) {
        return None;
    }
    let recorded = crate::installation::recorded_build_for(image);
    if recorded.is_none() && restored_from.is_some_and(crate::recovery::receipts_disagree) {
        return None;
    }
    recorded
        .or_else(|| {
            read_previous_unpacked_build(restored_from?)
                .filter(|build| tree_usable(image, *build, true))
        })
        .or_else(|| {
            let replaced = restored_from.and_then(stage_build);
            read_active_build(image)
                .ok()
                .flatten()
                .filter(|active| Some(*active) != replaced)
        })
}

pub(crate) fn tree_ready(image: &Path, build: u64) -> bool {
    tree_usable(image, build, false)
}

/// Whether the tree needs no new unpack. Unlike a start, this never lets a
/// missing proof pass for want of room: the running AppImage takes that room
/// itself, and the tree would never be repaired (#4272).
pub(crate) fn tree_intact(image: &Path, build: u64) -> bool {
    tree_ready(image, build)
        && (build < FIRST_SEALED_BUILD
            || version_dir(image, build)
                .is_ok_and(|tree| tree.join(TREE_PROOF).symlink_metadata().is_ok()))
}

/// The build a start of `image` runs from its unpacked tree.
pub(crate) fn runnable_build(image: &Path) -> Option<u64> {
    selected_build(image, None).filter(|build| tree_ready(image, *build))
}

pub fn runtime_for_image(image: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    runtime_after_restore(image, None)
}

pub(crate) fn runtime_after_restore(
    image: &Path,
    restored_from: Option<&Path>,
) -> Result<Option<(PathBuf, PathBuf)>> {
    let Some(build) = selected_build(image, restored_from) else {
        return Ok(None);
    };
    // The stage names the build that was usable when its update was armed.
    let proven = restored_from.and_then(read_previous_unpacked_build) == Some(build);
    let tree = version_dir(image, build)?;
    ensure!(
        tree_usable(image, build, proven),
        "Unpacked build {build} is missing or incomplete"
    );
    Ok(Some((runtime_binary(&tree), tree)))
}

pub fn prune_versions(image: &Path, retain: &[u64]) -> Result<()> {
    let root = unpacked_root(image)?;
    if !root.is_dir() {
        return Ok(());
    }
    let retain: std::collections::HashSet<String> = retain.iter().map(|b| b.to_string()).collect();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            continue;
        };
        if text.parse::<u64>().is_ok() && !retain.contains(text) && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())
                .with_context(|| format!("Remove old unpacked {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Shell helpers included in `okilum-launch` and the APPLY script.
pub const SHELL_HELPERS: &str = r#"
looks_like_type2_appimage_sh() {
    _lat_target=$1
    test ! -L "$_lat_target" && test -f "$_lat_target" || return 1
    _lat_elf=$(dd if="$_lat_target" bs=1 count=4 2>/dev/null) || return 1
    test "$_lat_elf" = "$(printf '\177ELF')" || return 1
    _lat_magic=$(dd if="$_lat_target" bs=1 skip=8 count=3 2>/dev/null) || return 1
    test "$_lat_magic" = "$(printf 'AI\002')"
}
promote_squashfs_extract_sh() {
    _pse_root=$1
    if test ! -d "$_pse_root/squashfs-root"; then
        return 0
    fi
    test ! -L "$_pse_root/squashfs-root" || return 1
    test -x "$_pse_root/squashfs-root/usr/bin/okilum" || return 1
    _pse_dest=$(CDPATH= cd -- "$_pse_root" && pwd)
    mv -- "$_pse_dest/squashfs-root" "$_pse_dest/.squashfs-promote" || return 1
    (
        cd "$_pse_dest/.squashfs-promote" || exit 1
        for _pse_entry in * .[!.]* ..?*; do
            case $_pse_entry in
                .|..) continue ;;
            esac
            if test -e "$_pse_entry" || test -L "$_pse_entry"; then
                mv -- "$_pse_entry" "$_pse_dest/" || exit 1
            fi
        done
    ) || return 1
    rmdir "$_pse_dest/.squashfs-promote" 2>/dev/null || rm -rf -- "$_pse_dest/.squashfs-promote"
}
read_active_build_sh() {
    active="$parent/.unpacked-active"
    if ! is_owned_regular_0600 "$active"; then
        return 1
    fi
    build=
    read -r build < "$active" || :
    case $build in
        *[!0-9]*) return 1 ;;
        '') return 1 ;;
    esac
    return 0
}
# Which build starts (docs/linux-appimage-update.md, #4238). Reads only.
# The build in the record bound to the installed file, in $build; fails when no
# record is bound. The incoming record goes first: a commit moves it to the
# other name, so a reader without the lock finds it under one of them.
# The build in record $1, in $build, if it is bound to identity $2.
record_build_sh() {
    # The identity binds the record; its owner is enough beyond that, and this
    # check needs no process.
    test ! -L "$1" && test -f "$1" && test -O "$1" || return 1
    build=; _rb_identity=; _rb_rest=
    # The record has no final newline, so read reports end of file.
    { IFS=' ' read -r build _rb_identity || :; read -r _rb_rest || :; } < "$1" || return 1
    is_build_sh "$build" && test "$_rb_identity" = "$2" && test -z "$_rb_rest"
}
bound_build_sh() {
    test "$target_name" = Okilum.AppImage || return 1
    _bb_identity=$(file_identity_sh "$target") || return 1
    for _bb_record in "$parent/.appimage-build-incoming" "$parent/.appimage-build"; do
        if record_build_sh "$_bb_record" "$_bb_identity"; then return 0; fi
    done
    return 1
}
# Sets $build; empty means the AppImage itself. Without a bound record the
# stage of a transaction that this start has just finished decides, or the
# active selection, but never for a build that a restore has replaced.
select_build_sh() {
    if bound_build_sh; then
        :
    elif test -n "${known_build:-}"; then
        build=$known_build
    elif test -n "${unknown_build:-}" || test "$target_name" != Okilum.AppImage || ! read_active_build_sh ||
        test "$build" = "${replaced_build:-}"; then
        build=
    fi
    require_ready_sh
}
# The proof is part of the choice: a caller with the lock still holds it here.
require_ready_sh() {
    if test -n "$build" && ! unpacked_ready_sh "$build"; then build=; fi
}
# Collects what is below $1 (empty, or a directory with its slash), one name per
# line: files and links in $tree_files, directories in $tree_directories.
walk_tree_sh() {
    for _wt_entry in "$1"* "$1".[!.]* "$1"..?*; do
        if test -d "$_wt_entry" && test ! -L "$_wt_entry"; then
            tree_directories="$tree_directories$_wt_entry
"
            walk_tree_sh "$_wt_entry/"
        elif test "$_wt_entry" != .okilum-tree &&
            { test -e "$_wt_entry" || test -L "$_wt_entry"; }; then
            tree_files="$tree_files$_wt_entry
"
        fi
    done
}
# What a start needs: the programs and libraries, without their subdirectories.
start_files_sh() {
    tree_files=
    for _sf_entry in usr/bin/* usr/lib/* usr/lib/x86_64-linux-gnu/*; do
        if test -d "$_sf_entry" && test ! -L "$_sf_entry"; then continue; fi
        if test -e "$_sf_entry" || test -L "$_sf_entry"; then
            tree_files="$tree_files$_sf_entry
"
        fi
    done
}
# Prints the number of files in $tree_files and the sum of their sizes. Changes
# IFS and globbing: only for a subshell.
sum_files_sh() {
    set -f
    IFS='
'
    set -- $tree_files
    _su_total=0
    _su_sizes=$(stat -c '%s' -- "$@" 2>/dev/null) || return 1
    for _su_size in $_su_sizes; do _su_total=$((_su_total + _su_size)); done
    printf '%s %s\n' "$#" "$_su_total"
}
# A tree counts only with proof that it was published completely (#4238). Its
# publisher writes .okilum-tree last, after the files are on disk: the build
# with the number and size of the files a start needs, then the same for all.
describe_tree_sh() (
    cd -- "$1" || exit 1
    start_files_sh
    _dt_start=$(sum_files_sh) || exit 1
    tree_files=; tree_directories=
    walk_tree_sh ""
    _dt_all=$(sum_files_sh) || exit 1
    printf '%s %s\n%s\n' "$2" "$_dt_start" "$_dt_all"
)
# Every start of an unpacked build pays for this, so it compares only the first
# line. The background unpack compares both (`tree_complete`).
unpacked_complete_sh() {
    _uc_found=$(cd -- "$parent/unpacked/$1" && start_files_sh && sum_files_sh) || return 1
    _uc_published=
    read -r _uc_published < "$parent/unpacked/$1/.okilum-tree" || return 1
    test "$_uc_published" = "$1 $_uc_found"
}
# Whether APPIMAGE_EXTRACT_AND_RUN can extract into the runtime's temp base
# ($TMPDIR when set, else /tmp; runtime.c). Called only when a build >= 8785
# has no .okilum-tree at all. When we cannot prove extraction can run, keep
# using the selected tree (#4567).
appimage_can_extract_sh() (
    if test "${TMPDIR+x}" = x; then _ae_dir=$TMPDIR; else _ae_dir=/tmp; fi
    test -n "$_ae_dir" && test -d "$_ae_dir" && test -w "$_ae_dir" && test -x "$_ae_dir" || return 1
    _ae_out=$(LC_ALL=C df -kP -- "$_ae_dir" 2>/dev/null) || return 1
    _ae_line=${_ae_out##*'
'}
    set -f
    unset IFS
    set -- $_ae_line
    test "$#" -ge 6 || return 1
    shift
    _ae_avail=
    # The device and mount names may contain whitespace and percent signs.
    # Find the three block counts followed by capacity; reject ambiguous rows.
    while test "$#" -ge 5; do
        case $4 in
            [0-9]*%)
                case $1$2$3${4%?} in *[!0-9]*) shift; continue ;; esac
                test -z "$_ae_avail" || return 1
                _ae_avail=$3
                ;;
        esac
        shift
    done
    test "${_ae_avail:-0}" -ge 524288 2>/dev/null || return 1
    # The runtime runs the extracted AppRun from there: not on a noexec mount.
    command -v rm >/dev/null 2>&1 || return 1
    _ae_probe=$(mktemp -- "$_ae_dir/.okilum-exec.XXXXXX" 2>/dev/null) || return 1
    trap 'rm -f -- "$_ae_probe"' 0
    { printf '#!/bin/sh\n' > "$_ae_probe" && chmod 700 "$_ae_probe" && "$_ae_probe"; } 2>/dev/null
)
# Trees of older builds (< 8785) have no .okilum-tree proof. Their proof is
# what it was then: the selection, written last, or $proven_build, which this
# script knows to be good. Builds from 8785 onward must carry a proof unless
# the AppImage has no room to extract (#4272).
unpacked_ready_sh() {
    for _ur_dir in "$parent/unpacked/$1" "$parent/unpacked/$1/usr" "$parent/unpacked/$1/usr/bin"; do
        test ! -L "$_ur_dir" || return 1
    done
    test ! -L "$parent/unpacked/$1/usr/bin/okilum" &&
        test -f "$parent/unpacked/$1/usr/bin/okilum" &&
        test -s "$parent/unpacked/$1/usr/bin/okilum" &&
        test -x "$parent/unpacked/$1/usr/bin/okilum" || return 1
    if test -e "$parent/unpacked/$1/.okilum-tree" || test -L "$parent/unpacked/$1/.okilum-tree"; then
        unpacked_complete_sh "$1"
        return
    fi
    case $1 in
        ''|*[!0-9]*) return 1 ;;
    esac
    if test "$1" -ge 8785 && appimage_can_extract_sh; then
        return 1
    fi
    test "$1" != "${proven_build:-}" || return 0
    _ur_build=${build:-}
    if read_active_build_sh && test "$build" = "$1"; then
        build=$_ur_build
        return 0
    fi
    build=$_ur_build
    return 1
}
# The build of stage $1 has confirmed: put its files on disk, then the proof
# that the stage has held since the unpack. That needs no more space. It takes
# seconds, so it never comes before a start.
seal_unpacked_build_sh() {
    test "$target_name" = Okilum.AppImage && test -f "$1/unpacked-tree" || return 0
    read_stage_build_sh "$1"
    (
        cd -- "$parent/unpacked/$stage_build" || exit 1
        tree_files=; tree_directories=
        walk_tree_sh ""
        set -f
        IFS='
'
        set -- $tree_directories
        for _su_file in $tree_files; do
            test -L "$_su_file" || set -- "$@" "$_su_file"
        done
        sync -- "$@"
    ) &&
        mv -fT -- "$1/unpacked-tree" "$parent/unpacked/$stage_build/.okilum-tree" &&
        sync -- "$parent/unpacked/$stage_build"
}
# Start the chosen $build, or the AppImage itself: nothing was chosen, or the
# tree has been removed since.
exec_build_sh() {
    if test -n "$build" && test -x "$parent/unpacked/$build/usr/bin/okilum"; then
        root="$parent/unpacked/$build"
        export APPDIR="$root"
        export LD_LIBRARY_PATH="$root/usr/lib:$root/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
        unset APPIMAGE APPIMAGE_EXTRACT_AND_RUN
        # The AppImage runtime exports APPIMAGE; the updater, startup
        # recovery and managed-install handling key on it (#3910 F1).
        case $target in
            /*) export APPIMAGE="$target" ;;
        esac
        exec "$root/usr/bin/okilum" "$@"
    fi
    unset APPIMAGE APPDIR LD_LIBRARY_PATH APPIMAGE_EXTRACT_AND_RUN
    APPIMAGE_EXTRACT_AND_RUN=1 exec "$target" "$@"
}
runtime_exec() {
    select_build_sh
    exec_build_sh "$@"
}
# APPLY tests these functions in an if condition, so set -e does not
# propagate errors from individual commands inside them.
# The tree only: .unpacked-active changes when the build has confirmed (#4238).
publish_unpacked_build_sh() {
    _aub_build=$1
    _aub_stage=$2
    case $_aub_build in
        *[!0-9]*) return 1 ;;
        '') return 1 ;;
    esac
    _aub_src="$_aub_stage/unpacked-next"
    _aub_dest="$parent/unpacked/$_aub_build"
    test ! -L "$_aub_src" && test -x "$_aub_src/usr/bin/okilum" || return 1
    (umask 077; describe_tree_sh "$_aub_src" "$_aub_build" > "$_aub_stage/unpacked-tree") &&
        sync -- "$_aub_stage/unpacked-tree" || return 1
    # An old selection of this build must not vouch for the new files.
    if read_active_build_sh && test "$build" = "$_aub_build"; then
        drop_active_sh || return 1
    fi
    mkdir -p "$parent/unpacked" || return 1
    if test -e "$_aub_dest"; then
        _aub_retire="$_aub_dest.retiring.$$"
        mv -- "$_aub_dest" "$_aub_retire" || return 1
        if ! mv -- "$_aub_src" "$_aub_dest"; then
            mv -- "$_aub_retire" "$_aub_dest" || return 1
            return 1
        fi
        rm -rf -- "$_aub_retire"
    else
        mv -- "$_aub_src" "$_aub_dest" || return 1
    fi
    sync -- "$_aub_dest" "$parent/unpacked"
}
# `nice -n 19 ionice -c3` when available, like the Rust unpack (#4018).
low_priority_sh() {
    if command -v ionice >/dev/null 2>&1 && ionice -c3 true >/dev/null 2>&1; then
        set -- ionice -c3 "$@"
    fi
    if command -v nice >/dev/null 2>&1; then
        set -- nice -n 19 "$@"
    fi
    "$@"
}
unpack_target_into_stage_sh() {
    _uts_stage=$1
    _uts_appimage=$2
    rm -rf "$_uts_stage/unpacked-next" || return 1
    mkdir -p "$_uts_stage/unpacked-next" || return 1
    (
        cd "$_uts_stage/unpacked-next" || exit 1
        low_priority_sh "$_uts_appimage" --appimage-extract >/dev/null || exit 1
        promote_squashfs_extract_sh .
    ) || return 1
    test -x "$_uts_stage/unpacked-next/usr/bin/okilum"
}
# A file that is not ours alone stays: no start reads it.
drop_active_sh() {
    is_owned_regular_0600 "$parent/.unpacked-active" || return 0
    rm -f -- "$parent/.unpacked-active"
}
# A selection that already names $1 is left alone, so a full disk cannot lose it.
write_active_sh() {
    if read_active_build_sh && test "$build" = "$1"; then return 0; fi
    if (umask 077; printf '%s\n' "$1" > "$parent/.unpacked-active.tmp") &&
        sync -- "$parent/.unpacked-active.tmp" &&
        mv -fT -- "$parent/.unpacked-active.tmp" "$parent/.unpacked-active"; then
        sync -- "$parent" || :
        return 0
    fi
    rm -f -- "$parent/.unpacked-active.tmp" || :
    return 1
}
# The build a stage installs, in $stage_build; empty when unknown.
read_stage_build_sh() {
    stage_build=$(receipt_build_sh "$1" expected-build) || stage_build=
}
# The build of stage $1 has confirmed: select it. If that cannot be written,
# drop the selection of the build it replaced.
commit_active_sh() {
    read_stage_build_sh "$1"
    test "$target_name" = Okilum.AppImage && test -n "$stage_build" || return 0
    known_build=$stage_build
    if unpacked_ready_sh "$stage_build" && write_active_sh "$stage_build"; then return 0; fi
    drop_active_sh || :
}
# The build of stage $1 has been, or is about to be, replaced by the previous
# one. Fails if the selection could not be changed; select_build_sh gets the
# right build from $known_build and $replaced_build even then.
restore_active_sh() {
    known_build=
    test "$target_name" = Okilum.AppImage || return 0
    read_stage_build_sh "$1"
    replaced_build=$stage_build
    known_build=$(receipt_build_sh "$1" previous-unpacked-build) || known_build=
    # That build was usable when the update was armed.
    proven_build=$known_build
    if test -n "$known_build" && unpacked_ready_sh "$known_build"; then
        write_active_sh "$known_build"
        return
    fi
    known_build=
    read_active_build_sh || return 0
    test -z "$replaced_build" || test "$build" = "$replaced_build" || return 0
    drop_active_sh || return 1
    sync -- "$parent" || :
}
receipts_disagree_sh() {
    _rd_number=$(receipt_build_sh "$1" previous-build) &&
        _rd_record=$(receipt_build_sh "$1" previous-build-record) &&
        test "$_rd_number" != "$_rd_record"
}
# Tidy up once the previous image is back at $target. Which build starts does
# not depend on it, so a failure never stops the start: it keeps the apply
# state, and the next start repeats all of this.
finish_restore_sh() {
    _fr_failed=
    sync -- "$target" "$parent" || _fr_failed=1
    # Two well-formed receipts can name different builds. Then only a record
    # bound to the restored file counts; without one the build is unknown, and
    # the AppImage itself starts. The Rust twin is `restored_build`.
    if record_build_sh "$1/previous-build-record" "$(file_identity_sh "$target")"; then
        restore_previous_build_record_sh "$1" "$target" || :
    else
        clear_incoming_build_record_sh "$target"
    fi
    unknown_build=
    if receipts_disagree_sh "$1" && ! bound_build_sh; then
        unknown_build=1
        drop_active_sh || _fr_failed=1
    else
        restore_active_sh "$1" || _fr_failed=1
    fi
    if test -z "$_fr_failed" && rm -f -- "$state"; then
        sync -- "$parent" || :
        return 0
    fi
    printf '%s\n' 'The previous AppImage is back; the next start finishes the clean-up' >&2 || :
}
prune_unpacked_builds_sh() {
  test "$target_name" = Okilum.AppImage || return 0
  test -d "$parent/unpacked" || return 0
  _pup_keep=""
  if read_active_build_sh; then
      _pup_keep=" $build "
  fi
  read_stage_build_sh "$stage"
  _pup_keep="$_pup_keep $stage_build "
  if is_owned_regular_0600 "$stage/previous-unpacked-build"; then
      _pup_prev=$(cat -- "$stage/previous-unpacked-build" | tr -d '[:space:]')
      case $_pup_prev in
          ''|*[!0-9]*) ;;
          *) _pup_keep="$_pup_keep$_pup_prev " ;;
      esac
  fi
  for _pup_entry in "$parent/unpacked"/*; do
      test -d "$_pup_entry" || continue
      _pup_name=${_pup_entry##*/}
      case $_pup_name in *[!0-9]*) continue ;; esac
      case " $_pup_keep " in
          *" $_pup_name "*) continue ;;
      esac
      rm -rf -- "$_pup_entry"
  done
  sync -- "$parent/unpacked" "$parent"
}
"#;

pub fn shell_helpers() -> &'static str {
    SHELL_HELPERS
}

pub fn restore_active_build(image: &Path, build: u64) -> Result<()> {
    let tree = version_dir(image, build)?;
    verify_tree(&tree)?;
    ensure!(
        tree_complete(&tree, build) != Some(false),
        "Unpacked build {build} is incomplete or missing proof"
    );
    write_active_record(image, build)
}

pub fn remove_active(image: &Path) -> Result<()> {
    let path = active_record_path(image)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && meta.uid() == unsafe { libc::geteuid() },
                "Refusing to remove foreign unpacked active record"
            );
            fs::remove_file(path)?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[allow(dead_code)] // APPLY shell path; kept for Rust tests and future consolidation.
pub(crate) fn prepare_stage_unpack(stage: &Path, appimage: &Path, build: u64) -> Result<PathBuf> {
    let destination = stage.join(STAGE_NEXT_DIR);
    if destination.exists() {
        fs::remove_dir_all(&destination)?;
    }
    fs::create_dir_all(stage)?;
    extract_appimage(appimage, &destination)?;
    write_stage_build(stage, build)?;
    Ok(destination)
}

#[allow(dead_code)]
pub(crate) fn write_stage_build(stage: &Path, build: u64) -> Result<()> {
    let path = stage.join(STAGE_NEXT_DIR);
    verify_tree(&path)?;
    write_private_atomic(&stage.join(format!("{build}-unpacked-ready")), b"1")
}

#[allow(dead_code)]
pub(crate) fn activate_from_stage(image: &Path, stage: &Path, build: u64) -> Result<()> {
    let staged = stage.join(STAGE_NEXT_DIR);
    verify_tree(&staged)?;
    let final_dir = version_dir(image, build)?;
    fs::create_dir_all(unpacked_root(image)?)?;
    if final_dir.exists() {
        let retired = final_dir.with_extension(format!("retiring.{}", std::process::id()));
        fs::rename(&final_dir, &retired)?;
        if let Err(error) = fs::rename(&staged, &final_dir) {
            let _ = fs::rename(&retired, &final_dir);
            return Err(error.into());
        }
        fs::remove_dir_all(&retired)?;
    } else {
        fs::rename(&staged, &final_dir)?;
    }
    write_active_record(image, build)?;
    Ok(())
}

/// The build a stage installs.
pub(crate) fn stage_build(stage: &Path) -> Option<u64> {
    crate::recovery::receipt_build(stage, "expected-build", false)
}

/// The build of `stage` has confirmed: select it. If that cannot be written,
/// drop the selection of the build it replaced.
pub(crate) fn commit_active_from_stage(image: &Path, stage: &Path) {
    let Some(build) = stage_build(stage) else {
        return;
    };
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) {
        return;
    }
    if tree_ready(image, build) {
        let _ = write_active_record(image, build);
    }
    if read_active_build(image).ok().flatten() != Some(build) {
        let _ = remove_active(image);
    }
}

/// The build of `stage` has been, or is about to be, replaced by the previous
/// one. An error means the selection could not be changed; [`selected_build`]
/// gets the right build from the stage even then.
pub(crate) fn restore_unpacked_active_from_stage(image: &Path, stage: &Path) -> Result<()> {
    if image.file_name() != Some(std::ffi::OsStr::new("Okilum.AppImage")) {
        return Ok(());
    }
    let previous =
        read_previous_unpacked_build(stage).filter(|build| tree_usable(image, *build, true));
    if let Some(previous) = previous {
        return write_active_record(image, previous);
    }
    let Some(active) = read_active_build(image).ok().flatten() else {
        return Ok(());
    };
    if stage_build(stage).is_some_and(|replaced| replaced != active) {
        return Ok(());
    }
    remove_active(image)
}

#[allow(dead_code)] // Shell APPLY parity; exercised by unit tests.
pub(crate) fn retain_builds_for_prune(image: &Path, stage: &Path) -> Result<Vec<u64>> {
    let mut retain = Vec::new();
    if let Some(active) = read_active_build(image)? {
        retain.push(active);
    }
    if let Some(previous) = read_previous_unpacked_build(stage) {
        retain.push(previous);
    }
    retain.sort_unstable();
    retain.dedup();
    Ok(retain)
}

pub(crate) fn record_previous_unpacked_build(stage: &Path, build: u64) -> Result<()> {
    write_private_atomic(
        &stage.join(STAGE_PREVIOUS_BUILD_FILE),
        build.to_string().as_bytes(),
    )
}

pub(crate) fn read_previous_unpacked_build(stage: &Path) -> Option<u64> {
    crate::recovery::receipt_build(stage, STAGE_PREVIOUS_BUILD_FILE, true)
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("missing parent")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::sync::{Mutex, MutexGuard};

    static UNPACK_ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Serialises every test that sets or relies on the unpack override.
    pub(crate) fn unpack_env_lock() -> MutexGuard<'static, ()> {
        UNPACK_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn unpack_root_override() -> Option<PathBuf> {
        std::env::var_os("OKILUM_TEST_UNPACK_ROOT").map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::unpack_env_lock;
    use super::*;

    fn fixture_unpack_source(home: &Path) -> PathBuf {
        let tree = home.join("fixture-unpack/squashfs-root");
        let binary = runtime_binary(&tree);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        home.join("fixture-unpack")
    }

    fn write_type2_appimage_header(path: &Path, extra: &[u8]) {
        let mut bytes = vec![0u8; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[8..11].copy_from_slice(b"AI\x02");
        bytes.extend_from_slice(extra);
        fs::write(path, &bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn managed_image(home: &Path) -> PathBuf {
        home.join(".local/share/okilum/Okilum.AppImage")
    }

    #[test]
    fn publish_and_runtime_round_trip() {
        let _lock = unpack_env_lock();
        let home = tempfile::tempdir().unwrap();
        let image = managed_image(home.path());
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::write(&image, b"not a real appimage").unwrap();
        fixture_unpack_source(home.path());
        unsafe {
            std::env::set_var(
                "OKILUM_TEST_UNPACK_ROOT",
                home.path().join("fixture-unpack"),
            );
        }
        let tree = publish_from_appimage(&image, 9001).unwrap();
        assert!(runtime_binary(&tree).exists());
        assert_eq!(read_active_build(&image).unwrap(), Some(9001));
        let (runtime, appdir) = runtime_for_image(&image).unwrap().unwrap();
        assert_eq!(runtime, runtime_binary(&tree));
        assert_eq!(appdir, tree);
        unsafe {
            std::env::remove_var("OKILUM_TEST_UNPACK_ROOT");
        }
    }

    #[test]
    fn verify_rejects_missing_binary() {
        let home = tempfile::tempdir().unwrap();
        let tree = home.path().join("empty");
        fs::create_dir_all(&tree).unwrap();
        assert!(verify_tree(&tree).is_err());
    }

    #[test]
    fn prune_keeps_retained_builds() {
        let home = tempfile::tempdir().unwrap();
        let image = managed_image(home.path());
        fs::create_dir_all(unpacked_root(&image).unwrap()).unwrap();
        fs::create_dir(version_dir(&image, 1).unwrap()).unwrap();
        fs::create_dir(version_dir(&image, 2).unwrap()).unwrap();
        prune_versions(&image, &[2]).unwrap();
        assert!(!version_dir(&image, 1).unwrap().exists());
        assert!(version_dir(&image, 2).unwrap().exists());
    }

    #[test]
    fn activate_from_stage_moves_tree() {
        let _lock = unpack_env_lock();
        let home = tempfile::tempdir().unwrap();
        let image = managed_image(home.path());
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::write(&image, b"x").unwrap();
        let stage = home.path().join("stage");
        fixture_unpack_source(home.path());
        unsafe {
            std::env::set_var(
                "OKILUM_TEST_UNPACK_ROOT",
                home.path().join("fixture-unpack"),
            );
        }
        fs::create_dir(&stage).unwrap();
        let staged = stage.join(STAGE_NEXT_DIR);
        extract_appimage(&image, &staged).unwrap();
        activate_from_stage(&image, &stage, 42).unwrap();
        assert_eq!(read_active_build(&image).unwrap(), Some(42));
        assert!(!staged.exists());
        unsafe {
            std::env::remove_var("OKILUM_TEST_UNPACK_ROOT");
        }
    }

    #[test]
    fn restore_active_requires_tree() {
        let home = tempfile::tempdir().unwrap();
        let image = managed_image(home.path());
        assert!(restore_active_build(&image, 9).is_err());
        let tree = version_dir(&image, 9).unwrap();
        let source = fixture_unpack_source(home.path());
        fs::create_dir_all(tree.parent().unwrap()).unwrap();
        copy_tree(&source.join("squashfs-root"), &tree).unwrap();
        restore_active_build(&image, 9).unwrap();
    }

    #[test]
    fn type2_appimage_magic_requires_elf_prefix() {
        let home = tempfile::tempdir().unwrap();
        let real = home.path().join("real.AppImage");
        write_type2_appimage_header(&real, b"\n");
        assert!(looks_like_type2_appimage(&real));
        let legacy = home.path().join("legacy.AppImage");
        fs::write(&legacy, b"AI\x02\x00").unwrap();
        assert!(!looks_like_type2_appimage(&legacy));
        let plain_elf = home.path().join("elf");
        write_type2_appimage_header(&plain_elf, b"\n");
        let mut bytes = fs::read(&plain_elf).unwrap();
        bytes[8..11].copy_from_slice(b"NON");
        fs::write(&plain_elf, bytes).unwrap();
        assert!(!looks_like_type2_appimage(&plain_elf));
        let text = home.path().join("text");
        fs::write(&text, b"not an appimage").unwrap();
        assert!(!looks_like_type2_appimage(&text));
    }

    #[test]
    fn promote_squashfs_extract_sh_posix_relative_root() {
        if crate::tests::run_in_child(
            "unpacked::tests::promote_squashfs_extract_sh_posix_relative_root",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("unpacked-next");
        let nested = root.join("squashfs-root");
        let binary = runtime_binary(&nested);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(nested.join(".DirIcon"), b"icon").unwrap();

        let helpers = shell_helpers();
        let script = format!(
            "set -eu\n{helpers}\ncd -- {root} || exit 1\npromote_squashfs_extract_sh .\n",
            root = shell_escape_single(&root.display().to_string())
        );
        let status = Command::new("/bin/sh")
            .args(["-eu", "-c", &script])
            .status()
            .expect("run promote_squashfs_extract_sh under /bin/sh");
        assert!(
            status.success(),
            "promote_squashfs_extract_sh failed: {status:?}"
        );
        assert!(runtime_binary(&root).exists());
        assert_eq!(fs::read_to_string(root.join(".DirIcon")).unwrap(), "icon");
        assert!(!nested.exists());
        assert!(!root.join(".squashfs-promote").exists());
    }

    fn shell_escape_single(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }

    #[test]
    fn extract_promotes_squashfs_root_layout() {
        let _lock = unpack_env_lock();
        let home = tempfile::tempdir().unwrap();
        let source = fixture_unpack_source(home.path());
        let destination = tempfile::tempdir_in(home.path()).unwrap();
        unsafe {
            std::env::set_var("OKILUM_TEST_UNPACK_ROOT", &source);
        }
        extract_appimage(&managed_image(home.path()), destination.path()).unwrap();
        assert!(runtime_binary(destination.path()).exists());
        unsafe {
            std::env::remove_var("OKILUM_TEST_UNPACK_ROOT");
        }
    }

    #[test]
    fn shell_and_rust_agree_on_first_sealed_build() {
        assert!(
            SHELL_HELPERS.contains(&format!(
                "if test \"$1\" -ge {FIRST_SEALED_BUILD} && appimage_can_extract_sh;"
            )),
            "SHELL_HELPERS must enforce FIRST_SEALED_BUILD ({FIRST_SEALED_BUILD})"
        );
    }

    #[test]
    fn extraction_probe_handles_unknown_space_and_device_names() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let temp = root.path().join("with spaces");
        fs::create_dir(&bin).unwrap();
        fs::create_dir(&temp).unwrap();
        for tool in ["mktemp", "chmod", "rm"] {
            let source = ["/usr/bin", "/bin"]
                .map(|prefix| Path::new(prefix).join(tool))
                .into_iter()
                .find(|path| path.is_file())
                .unwrap();
            std::os::unix::fs::symlink(source, bin.join(tool)).unwrap();
        }
        let df = bin.join("df");
        for (row, expected) in [
            (None, false),
            (Some("unreadable output"), false),
            (Some("device 100% 2000000 30 1048576 1% /mount path"), true),
            (Some("device 100% 2000000 30 1024 99% /mount path"), false),
            (Some("dev 2000000 30 524288 50% /mount 10 1 9 1% a"), false),
            (Some("dev 2000000 30 524287 50% /mount"), false),
            (Some("dev 2000000 30 524288 50% /mount"), true),
        ] {
            if let Some(row) = row {
                fs::write(&df, format!("#!/bin/sh\nprintf '%s\\n' header '{row}'\n")).unwrap();
                fs::set_permissions(&df, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let status = extraction_probe()
                .env("TMPDIR", &temp)
                .env("PATH", &bin)
                .status()
                .unwrap();
            assert_eq!(status.success(), expected, "{row:?}");
        }
        for tool in ["mktemp", "chmod"] {
            fs::rename(bin.join(tool), bin.join("disabled")).unwrap();
            let status = extraction_probe()
                .env("TMPDIR", &temp)
                .env("PATH", &bin)
                .status()
                .unwrap();
            assert!(!status.success(), "missing {tool}");
            fs::rename(bin.join("disabled"), bin.join(tool)).unwrap();
        }
        assert_eq!(fs::read_dir(&temp).unwrap().count(), 0);
    }

    #[test]
    fn generated_unpacked_scripts_parse_in_sh() {
        for script in [
            crate::recovery::launcher_body().as_str(),
            crate::apply_script(),
        ] {
            let status = Command::new("/bin/sh")
                .args(["-n", "-c", script])
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    #[test]
    fn test_unpack_env_is_cfg_test_only() {
        let source = include_str!("unpacked.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(
            !production.contains("OKILUM_TEST_UNPACK_ROOT"),
            "production unpacked.rs must not read OKILUM_TEST_UNPACK_ROOT"
        );
    }

    #[test]
    fn rollback_without_previous_unpacked_clears_active() {
        let home = tempfile::tempdir().unwrap();
        let image = managed_image(home.path());
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        write_active_record(&image, 9000).unwrap();
        let stage = home.path().join("stage");
        fs::create_dir(&stage).unwrap();
        restore_unpacked_active_from_stage(&image, &stage).unwrap();
        assert_eq!(read_active_build(&image).unwrap(), None);
    }

    #[test]
    fn rollback_invalid_previous_unpacked_clears_active() {
        let home = tempfile::tempdir().unwrap();
        let image = managed_image(home.path());
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        write_active_record(&image, 9000).unwrap();
        let stage = home.path().join("stage");
        fs::create_dir(&stage).unwrap();
        write_private_atomic(&stage.join(STAGE_PREVIOUS_BUILD_FILE), b"bad-build").unwrap();
        restore_unpacked_active_from_stage(&image, &stage).unwrap();
        assert_eq!(read_active_build(&image).unwrap(), None);
    }

    #[test]
    fn verify_tree_rejects_symlinked_usr_lib() {
        let home = tempfile::tempdir().unwrap();
        let tree = home.path().join("tree");
        let source = fixture_unpack_source(home.path());
        copy_tree(&source.join("squashfs-root"), &tree).unwrap();
        let lib = tree.join("usr/lib");
        if lib.exists() {
            fs::remove_dir_all(&lib).unwrap();
        } else {
            fs::create_dir_all(lib.parent().unwrap()).unwrap();
        }
        let other = home.path().join("other-lib");
        fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(&other, &lib).unwrap();
        assert!(verify_tree(&tree).is_err());
    }

    #[test]
    fn retain_builds_for_prune_keeps_active_and_previous() {
        let home = tempfile::tempdir().unwrap();
        let image = managed_image(home.path());
        fs::create_dir_all(unpacked_root(&image).unwrap()).unwrap();
        write_active_record(&image, 5).unwrap();
        let stage = home.path().join("stage");
        fs::create_dir(&stage).unwrap();
        record_previous_unpacked_build(&stage, 3).unwrap();
        let retain = retain_builds_for_prune(&image, &stage).unwrap();
        assert_eq!(retain, vec![3, 5]);
    }

    fn nice_of(pid: u32) -> i64 {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let rest = &stat[stat.rfind(')').unwrap() + 2..];
        // Fields after `comm`: state is field 3, nice is field 19.
        rest.split(' ').nth(16).unwrap().parse().unwrap()
    }

    fn io_class_of(pid: u32) -> libc::c_long {
        let prio =
            unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, pid as libc::c_int) };
        assert!(prio >= 0, "ioprio_get: {}", std::io::Error::last_os_error());
        prio >> IOPRIO_CLASS_SHIFT
    }

    /// #4018: the extractor runs at nice 19 in the idle IO class, while this
    /// process keeps its own priority. Fails if the child inherits ours.
    #[test]
    fn extract_child_runs_at_lowest_cpu_and_io_priority() {
        let own_nice = nice_of(std::process::id());
        if own_nice >= i64::from(UNPACK_NICE) || io_class_of(std::process::id()) == 3 {
            // Already at the floor: inheritance alone would pass. GitHub
            // runners start at nice 0, where this test proves the change.
            eprintln!("SKIP: test process already at nice {own_nice} or idle IO");
            return;
        }
        let mut command = Command::new("sleep");
        command.arg("30");
        let mut child = low_priority(&mut command).spawn().unwrap();
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default() != "sleep\n" {
            assert!(std::time::Instant::now() < deadline, "child never exec'd");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (nice, class) = (nice_of(pid), io_class_of(pid));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(nice, i64::from(UNPACK_NICE));
        assert_eq!(class, libc::c_long::from(IOPRIO_CLASS_IDLE));
        assert_eq!(nice_of(std::process::id()), own_nice, "parent unchanged");
    }

    /// The real `extract_appimage` path (no test override) uses that child.
    #[test]
    fn extract_appimage_runs_the_image_niced() {
        if crate::tests::run_in_child("unpacked::tests::extract_appimage_runs_the_image_niced") {
            return;
        }
        let _lock = unpack_env_lock();
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("fake.AppImage");
        fs::write(
            &image,
            "#!/bin/sh\n\
             test \"$1\" = --appimage-extract || exit 9\n\
             mkdir -p squashfs-root/usr/bin\n\
             printf '#!/bin/sh\\n' > squashfs-root/usr/bin/okilum\n\
             chmod 755 squashfs-root/usr/bin/okilum\n\
             set -- $(sed 's/.*) //' /proc/$$/stat)\n\
             printf '%s\\n' \"${17}\" > squashfs-root/nice\n",
        )
        .unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        let destination = home.path().join("out");
        extract_appimage(&image, &destination).unwrap();
        assert!(runtime_binary(&destination).is_file());
        assert_eq!(
            fs::read_to_string(destination.join("nice")).unwrap().trim(),
            UNPACK_NICE.to_string()
        );
    }

    /// The APPLY helper unpacks through `low_priority_sh` (#4018).
    #[test]
    fn shell_unpack_runs_the_image_niced() {
        if crate::tests::run_in_child("unpacked::tests::shell_unpack_runs_the_image_niced") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("fake.AppImage");
        fs::write(
            &image,
            "#!/bin/sh\n\
             mkdir -p squashfs-root/usr/bin\n\
             printf '#!/bin/sh\\n' > squashfs-root/usr/bin/okilum\n\
             chmod 755 squashfs-root/usr/bin/okilum\n\
             set -- $(sed 's/.*) //' /proc/$$/stat)\n\
             printf '%s\\n' \"${17}\" > squashfs-root/nice\n\
             if command -v ionice >/dev/null 2>&1; then ionice -p $$ > squashfs-root/ionice; fi\n",
        )
        .unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        let stage = home.path().join("stage");
        fs::create_dir(&stage).unwrap();
        let script = format!(
            "set -eu\n{helpers}\nunpack_target_into_stage_sh {stage} {image}\n",
            helpers = shell_helpers(),
            stage = shell_escape_single(&stage.display().to_string()),
            image = shell_escape_single(&image.display().to_string()),
        );
        let status = Command::new("/bin/sh")
            .args(["-eu", "-c", &script])
            .status()
            .unwrap();
        assert!(status.success(), "unpack_target_into_stage_sh: {status:?}");
        let next = stage.join(STAGE_NEXT_DIR);
        assert!(runtime_binary(&next).is_file());
        assert_eq!(fs::read_to_string(next.join("nice")).unwrap().trim(), "19");
        if let Ok(class) = fs::read_to_string(next.join("ionice")) {
            assert!(class.starts_with("idle"), "ionice -p: {class}");
        }
    }

    /// A staging directory of a process that died mid-unpack is removed by
    /// the next unpack; a live process's staging and foreign names stay.
    #[test]
    fn next_unpack_removes_dead_process_staging() {
        let _lock = unpack_env_lock();
        let home = tempfile::tempdir().unwrap();
        let image = managed_image(home.path());
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::write(&image, b"x").unwrap();
        let mut dead = Command::new("true").spawn().unwrap();
        let dead_pid = dead.id();
        dead.wait().unwrap();
        let data = image.parent().unwrap();
        let stale = data.join(format!("{STAGING_PREFIX}{dead_pid}-abc"));
        let live = data.join(format!("{STAGING_PREFIX}{}-abc", std::process::id()));
        let foreign = data.join(".tmp-foreign");
        for dir in [&stale, &live, &foreign] {
            fs::create_dir_all(dir.join("usr")).unwrap();
        }
        let source = fixture_unpack_source(home.path());
        unsafe {
            std::env::set_var("OKILUM_TEST_UNPACK_ROOT", &source);
        }
        let staging = extract_to_staging(&image, 77);
        unsafe {
            std::env::remove_var("OKILUM_TEST_UNPACK_ROOT");
        }
        let staging = staging.unwrap();
        assert!(!stale.exists(), "dead process staging removed");
        assert!(live.exists() && foreign.exists());
        let tree = activate_staging(&image, staging, 77).unwrap();
        assert!(runtime_binary(&tree).is_file());
        assert_eq!(read_active_build(&image).unwrap(), Some(77));
        let leftovers: Vec<_> = fs::read_dir(data)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(STAGING_PREFIX) && !live.ends_with(n))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
