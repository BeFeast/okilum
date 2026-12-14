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
    if std::env::var_os("OKILUM_TEST_UNPACK_ROOT").is_some() {
        let source = std::env::var_os("OKILUM_TEST_UNPACK_ROOT").map(PathBuf::from);
        let source = source.context("OKILUM_TEST_UNPACK_ROOT unset")?;
        copy_tree(&source, destination)?;
        return Ok(());
    }
    let status = Command::new(appimage)
        .arg("--appimage-extract")
        .current_dir(destination)
        .status()
        .with_context(|| format!("Run AppImage extract for {}", appimage.display()))?;
    ensure!(status.success(), "AppImage extract failed with {}", status);
    verify_tree(destination)
}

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

fn write_active_record(image: &Path, build: u64) -> Result<()> {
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
    rm -rf "$_aub_dest"
    mv -- "$_aub_src" "$_aub_dest" || return 1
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
    ) || return 1
    test -x "$_uts_stage/unpacked-next/usr/bin/okilum"
}
restore_previous_unpacked_active_sh() {
    _rpus_stage=$1
    if ! is_owned_regular_0600 "$_rpus_stage/previous-unpacked-build"; then
        return 0
    fi
    _rpus_build=$(cat -- "$_rpus_stage/previous-unpacked-build" | tr -d '[:space:]')
    case $_rpus_build in
        *[!0-9]*) return 1 ;;
        '') return 1 ;;
    esac
    if test ! -x "$parent/unpacked/$_rpus_build/usr/bin/okilum"; then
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
    if final_dir.exists() {
        fs::remove_dir_all(&final_dir)?;
    }
    fs::create_dir_all(unpacked_root(image)?)?;
    fs::rename(&staged, &final_dir)?;
    write_active_record(image, build)?;
    Ok(())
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
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    static UNPACK_ENV_LOCK: Mutex<()> = Mutex::new(());

    fn unpack_env_lock() -> MutexGuard<'static, ()> {
        UNPACK_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fixture_tree(home: &Path) -> PathBuf {
        let tree = home.join("fixture-unpack");
        let binary = runtime_binary(&tree);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        tree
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
        fixture_tree(home.path());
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
        fixture_tree(home.path());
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
        fixture_tree(home.path());
        fs::create_dir_all(tree.parent().unwrap()).unwrap();
        copy_tree(&home.path().join("fixture-unpack"), &tree).unwrap();
        restore_active_build(&image, 9).unwrap();
    }
}
