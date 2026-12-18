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
            && metadata.mode() & 0o777 == 0o600,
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
        meta.permissions().mode() & 0o111 != 0,
        "Unpacked runtime is not executable"
    );
    Ok(())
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
    let status = Command::new(appimage)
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

pub(crate) fn write_active_record(image: &Path, build: u64) -> Result<()> {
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
    if final_dir.exists() {
        ensure!(
            verify_tree(&final_dir).is_ok(),
            "Existing unpacked version {} is corrupt",
            build
        );
        write_active_record(appimage, build)?;
        return Ok(final_dir);
    }
    let staging_parent = data_root(appimage)?;
    let staging = tempfile::tempdir_in(&staging_parent)?;
    extract_appimage(appimage, staging.path())?;
    fs::rename(staging.path(), &final_dir)
        .with_context(|| format!("Activate unpacked tree at {}", final_dir.display()))?;
    staging.close().ok();
    write_active_record(appimage, build)?;
    File::open(&root)?.sync_all()?;
    Ok(final_dir)
}

pub fn runtime_for_image(image: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    let Some(build) = read_active_build(image)? else {
        return Ok(None);
    };
    let tree = version_dir(image, build)?;
    verify_tree(&tree)?;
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
clear_unpacked_active_sh() {
    if is_owned_regular_0600 "$parent/.unpacked-active"; then
        rm -f -- "$parent/.unpacked-active"
        sync -- "$parent"
    fi
}
read_active_build_sh() {
    active="$parent/.unpacked-active"
    if ! is_owned_regular_0600 "$active"; then
        return 1
    fi
    build=$(head -n1 "$active" | tr -d '[:space:]') || return 1
    case $build in
        *[!0-9]*) return 1 ;;
        '') return 1 ;;
    esac
    return 0
}
runtime_payload_paths() {
    run="$parent/unpacked/$build/usr/bin/okilum"
    root="$parent/unpacked/$build"
}
runtime_exec() {
    if test "$target_name" = Okilum.AppImage && read_active_build_sh; then
        runtime_payload_paths
        if test ! -L "$run" && test -x "$run" && test -d "$root"; then
            export APPDIR="$root"
            export LD_LIBRARY_PATH="$root/usr/lib:$root/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
            unset APPIMAGE APPIMAGE_EXTRACT_AND_RUN
            # The AppImage runtime exports APPIMAGE; the updater, startup
            # recovery and managed-install handling key on it (#3910 F1).
            case $target in
                /*) export APPIMAGE="$target" ;;
            esac
            exec "$run" "$@"
        fi
    fi
    unset APPIMAGE APPDIR LD_LIBRARY_PATH APPIMAGE_EXTRACT_AND_RUN
    APPIMAGE_EXTRACT_AND_RUN=1 exec "$target" "$@"
}
activate_unpacked_build_sh() {
    _aub_build=$1
    _aub_stage=$2
    case $_aub_build in
        *[!0-9]*) return 1 ;;
        '') return 1 ;;
    esac
    _aub_src="$_aub_stage/unpacked-next"
    _aub_dest="$parent/unpacked/$_aub_build"
    test ! -L "$_aub_src" && test -x "$_aub_src/usr/bin/okilum" || return 1
    mkdir -p "$parent/unpacked"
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
    (
        umask 077
        printf '%s\n' "$_aub_build" > "$parent/.unpacked-active.tmp"
    )
    sync -- "$parent/.unpacked-active.tmp"
    mv -f -- "$parent/.unpacked-active.tmp" "$parent/.unpacked-active"
    sync -- "$parent/.unpacked-active" "$parent"
    return 0
}
unpack_target_into_stage_sh() {
    _uts_stage=$1
    _uts_appimage=$2
    rm -rf "$_uts_stage/unpacked-next"
    mkdir -p "$_uts_stage/unpacked-next"
    (
        cd "$_uts_stage/unpacked-next" || exit 1
        "$_uts_appimage" --appimage-extract >/dev/null 2>&1
        promote_squashfs_extract_sh .
    ) || return 1
    test -x "$_uts_stage/unpacked-next/usr/bin/okilum"
}
restore_previous_unpacked_active_sh() {
    _rpus_stage=$1
    if ! is_owned_regular_0600 "$_rpus_stage/previous-unpacked-build"; then
        clear_unpacked_active_sh
        return 0
    fi
    _rpus_build=$(cat -- "$_rpus_stage/previous-unpacked-build" | tr -d '[:space:]')
    case $_rpus_build in
        *[!0-9]*)
            clear_unpacked_active_sh
            return 1
            ;;
        '')
            clear_unpacked_active_sh
            return 1
            ;;
    esac
    if test ! -x "$parent/unpacked/$_rpus_build/usr/bin/okilum"; then
        clear_unpacked_active_sh
        return 1
    fi
    (
        umask 077
        printf '%s\n' "$_rpus_build" > "$parent/.unpacked-active.tmp"
    )
    sync -- "$parent/.unpacked-active.tmp"
    mv -f -- "$parent/.unpacked-active.tmp" "$parent/.unpacked-active"
    sync -- "$parent/.unpacked-active" "$parent"
}
prune_unpacked_builds_sh() {
  test "$target_name" = Okilum.AppImage || return 0
  test -d "$parent/unpacked" || return 0
  _pup_keep=""
  if read_active_build_sh; then
      _pup_keep=" $build "
  fi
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

#[allow(dead_code)] // Shell APPLY parity; exercised by unit tests.
pub(crate) fn restore_unpacked_active_from_stage(image: &Path, stage: &Path) -> Result<()> {
    let record = stage.join(STAGE_PREVIOUS_BUILD_FILE);
    if record.symlink_metadata().is_err() {
        return remove_active(image);
    }
    let metadata = record
        .symlink_metadata()
        .context("previous unpacked record")?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600,
        "Unsafe previous unpacked build record"
    );
    let text = fs::read_to_string(&record)?;
    let build_text = text.trim();
    let Some(build) = build_text
        .parse::<u64>()
        .ok()
        .filter(|build| *build > 0 && build_text.chars().all(|c| c.is_ascii_digit()))
    else {
        remove_active(image)?;
        anyhow::bail!("Invalid previous unpacked build record");
    };
    let tree = version_dir(image, build)?;
    if verify_tree(&tree).is_err() {
        remove_active(image)?;
        anyhow::bail!("Previous unpacked build {build} is missing or not runnable");
    }
    write_active_record(image, build)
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

#[allow(dead_code)]
pub(crate) fn read_previous_unpacked_build(stage: &Path) -> Option<u64> {
    let path = stage.join(STAGE_PREVIOUS_BUILD_FILE);
    fs::read_to_string(path).ok()?.trim().parse().ok()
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
mod test_support {
    use std::path::PathBuf;

    pub(super) fn unpack_root_override() -> Option<PathBuf> {
        std::env::var_os("OKILUM_TEST_UNPACK_ROOT").map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    static UNPACK_ENV_LOCK: Mutex<()> = Mutex::new(());

    fn unpack_env_lock() -> MutexGuard<'static, ()> {
        UNPACK_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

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
        assert!(restore_unpacked_active_from_stage(&image, &stage).is_err());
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
}
