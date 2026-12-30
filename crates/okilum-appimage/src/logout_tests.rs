//! Tests for Linux AppImage updater logout handling (#4303, Part 1).
use crate::{
    apply_script,
    failed_update::FailedUpdate,
    recovery::{self, RecoveryOutcome},
    sha, stage_directory, Target,
};
use std::{
    fs::{self, File},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

fn executable(path: &Path, contents: &[u8]) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Build a fake bin directory with `zenity`, `kdialog`, `notify-send`, `xmessage`
/// that record any invocation to `dialog_marker`, plus optional fake `loginctl`
/// and `systemctl`.
fn fake_bin_dir(
    root: &Path,
    dialog_marker: &Path,
    loginctl_body: Option<&str>,
    systemctl_body: Option<&str>,
) -> PathBuf {
    let bin = root.join("fake-bin");
    fs::create_dir_all(&bin).unwrap();
    let marker = dialog_marker.display();
    for tool in ["zenity", "kdialog", "notify-send", "xmessage"] {
        executable(
            &bin.join(tool),
            format!("#!/bin/sh\nprintf '%s\\n' \"{tool}\" >> \"{marker}\"\nexit 0\n").as_bytes(),
        );
    }
    if let Some(body) = loginctl_body {
        executable(&bin.join("loginctl"), body.as_bytes());
    }
    if let Some(body) = systemctl_body {
        executable(&bin.join("systemctl"), body.as_bytes());
    }
    bin
}

/// Build a PATH that has `bin` first, followed by standard system dirs, optionally
/// excluding any directory that contains `loginctl` or `systemctl` by symlinking
/// only the core utilities needed by APPLY into `bin`.
fn path_without_systemd(bin: &Path) -> String {
    for tool in [
        "sh",
        "cat",
        "mv",
        "rm",
        "sync",
        "sleep",
        "stat",
        "id",
        "sha256sum",
        "base64",
        "dirname",
        "grep",
        "tr",
        "mktemp",
        "dd",
        "mkdir",
        "rmdir",
        "python3",
        "flock",
        "nice",
        "ionice",
        "tee",
        "mkfifo",
    ] {
        for dir in ["/usr/bin", "/bin"] {
            let src = Path::new(dir).join(tool);
            if src.exists() {
                let dst = bin.join(tool);
                if !dst.exists() {
                    let _ = std::os::unix::fs::symlink(&src, &dst);
                }
                break;
            }
        }
    }
    bin.display().to_string()
}

fn short_grace_script() -> String {
    apply_script().replace("display_poll_sleep=0.5", "display_poll_sleep=0.05")
}

#[test]
fn logout_before_replacement_stops_helper_keeps_installed_and_no_failed_record() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let orig_marker = dir.path().join("orig-ran");
    let new_marker = dir.path().join("new-ran");
    let dialog_marker = dir.path().join("dialog-ran");

    executable(
        &target,
        format!(
            "#!/bin/sh\nprintf 'orig\\n' >> \"{}\"\nexit 0\n",
            orig_marker.display()
        )
        .as_bytes(),
    );
    let original_bytes = fs::read(&target).unwrap();
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        format!(
            "#!/bin/sh\nprintf 'new\\n' >> \"{}\"\nexit 101\n",
            new_marker.display()
        )
        .as_bytes(),
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some("#!/bin/sh\necho 'State=closing'\nexit 0\n"),
        None,
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // Simulate logout: close and unlink the Wayland socket before the old process exits.
    drop(listener);
    let _ = fs::remove_file(&sock_path);

    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "42")
        .env_remove("DISPLAY")
        .args([
            "-c",
            &short_grace_script(),
            "okilum-appimage-update",
            "2147483647",
        ])
        .arg(&target)
        .arg(stage.path())
        .arg(&new_sha)
        .arg(&original_sha)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .status()
        .unwrap();

    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success(),
        "helper should stop cleanly on logout before swap; log:\n{apply_log}"
    );
    assert_eq!(
        fs::read(&target).unwrap(),
        original_bytes,
        "installed AppImage must stay intact; log:\n{apply_log}"
    );
    assert_eq!(
        fs::metadata(&target).unwrap().nlink(),
        1,
        "unapplied backup hardlink must be removed; log:\n{apply_log}"
    );
    assert!(
        !stage.path().join("previous.AppImage").exists(),
        "previous.AppImage link must be cleaned up"
    );
    assert!(
        !recovery::apply_state_path(&target).unwrap().exists(),
        "no apply-state should remain after pre-swap logout"
    );
    assert!(
        !new_marker.exists(),
        "new AppImage must never be started without a display"
    );
    assert!(
        !orig_marker.exists(),
        "old AppImage must not be relaunched without a display"
    );
    assert!(
        !dialog_marker.exists(),
        "no recovery dialog may be attempted on logout"
    );
    Target::open(&target).unwrap();
    assert_eq!(
        recovery::recover_startup(&target).unwrap(),
        RecoveryOutcome::Ready
    );
    // Stage has no expected.json / no rollback launch, so #4314 is untouched.
    assert!(FailedUpdate::from_rolled_back_stage(stage.path()).is_none());
}

#[test]
fn logout_after_replacement_leaves_apply_state_and_next_start_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let orig_marker = dir.path().join("orig-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    let probe_started = dir.path().join("probe-started");
    let allow_probe_exit = dir.path().join("allow-probe-exit");

    executable(
        &target,
        format!(
            "#!/bin/sh\nprintf 'orig\\n' >> \"{}\"\nexit 0\n",
            orig_marker.display()
        )
        .as_bytes(),
    );
    let original_bytes = fs::read(&target).unwrap();
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    // New build starts while display is alive, signals probe_started, waits for
    // the test to simulate logout (closing the socket), then exits 101 without
    // writing the startup receipt.
    executable(
        &stage.path().join("new.AppImage"),
        format!(
            "#!/bin/sh\n: > \"{}\"\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 101\n",
            probe_started.display(),
            allow_probe_exit.display()
        )
        .as_bytes(),
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let bin = fake_bin_dir(dir.path(), &dialog_marker, None, None);
    let path_env = path_without_systemd(&bin);

    let log = File::create(stage.path().join("apply.log")).unwrap();
    let mut helper = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("DISPLAY")
        .env_remove("XDG_SESSION_ID")
        .args([
            "-c",
            &short_grace_script(),
            "okilum-appimage-update",
            "2147483647",
        ])
        .arg(&target)
        .arg(stage.path())
        .arg(&new_sha)
        .arg(&original_sha)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !probe_started.exists() {
        assert!(Instant::now() < deadline, "new build probe did not start");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Now simulate logout AFTER replacement: compositor socket disappears, then
    // the new build exits 101.
    drop(listener);
    let _ = fs::remove_file(&sock_path);
    File::create(&allow_probe_exit).unwrap();

    let status = helper.wait().unwrap();
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success(),
        "helper should exit cleanly on post-swap logout; log:\n{apply_log}"
    );
    assert!(
        !orig_marker.exists(),
        "must not relaunch previous version without a display; log:\n{apply_log}"
    );
    assert!(
        !dialog_marker.exists(),
        "must not attempt a dialog on logout; log:\n{apply_log}"
    );
    assert!(
        recovery::apply_state_path(&target).unwrap().exists(),
        "apply-state must stay on disk so next start recovers as after power cut; log:\n{apply_log}"
    );

    // Next start after login recovers using the existing apply-state.
    let outcome = recovery::recover_startup(&target).unwrap();
    assert!(
        matches!(outcome, RecoveryOutcome::RestoredPrevious { .. }),
        "expected next start to restore previous version, got {outcome:?}"
    );
    assert_eq!(fs::read(&target).unwrap(), original_bytes);
}

#[test]
fn short_display_hiccup_is_not_treated_as_logout() {
    // Subcase A: brief display hiccup (socket gone for ~150 ms, then back within grace window)
    // must NOT cancel the update.
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");

    let target = dir.path().join("Okilum.AppImage");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        b"#!/bin/sh\nprintf 'ok\\n' > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\nexit 0\n",
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let bin = fake_bin_dir(dir.path(), &dialog_marker, None, None);
    let path_env = path_without_systemd(&bin);

    // Socket is initially absent (hiccup) and reappears after 120 ms.
    let sock_for_thread = sock_path.clone();
    let rebind = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        UnixListener::bind(&sock_for_thread).unwrap()
    });

    let script = apply_script().replace("display_poll_sleep=0.5", "display_poll_sleep=0.1");
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("DISPLAY")
        .env_remove("XDG_SESSION_ID")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
        .arg(&target)
        .arg(stage.path())
        .arg(&new_sha)
        .arg(&original_sha)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .status()
        .unwrap();
    let _listener = rebind.join().unwrap();
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success() && stage.path().join("completed").exists(),
        "short display hiccup must not cancel the update; log:\n{apply_log}"
    );

    // Subcase B (control): socket stays gone past the grace window -> stops before swap.
    let dir2 = tempfile::tempdir().unwrap();
    let runtime_dir2 = dir2.path().join("runtime");
    fs::create_dir(&runtime_dir2).unwrap();
    let target2 = dir2.path().join("Okilum.AppImage");
    let new_marker2 = dir2.path().join("new-ran-2");
    executable(&target2, b"#!/bin/sh\nexit 0\n");
    let orig_bytes2 = fs::read(&target2).unwrap();
    let orig_sha2 = sha(&target2).unwrap();
    let stage2 = stage_directory(&target2).unwrap();
    fs::hard_link(&target2, stage2.path().join("previous.AppImage")).unwrap();
    executable(
        &stage2.path().join("new.AppImage"),
        format!(
            "#!/bin/sh\nprintf 'new\\n' >> \"{}\"\nexit 101\n",
            new_marker2.display()
        )
        .as_bytes(),
    );
    let new_sha2 = sha(&stage2.path().join("new.AppImage")).unwrap();
    let log2 = File::create(stage2.path().join("apply.log")).unwrap();
    let status2 = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir2)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("DISPLAY")
        .env_remove("XDG_SESSION_ID")
        .args([
            "-c",
            &short_grace_script(),
            "okilum-appimage-update",
            "2147483647",
        ])
        .arg(&target2)
        .arg(stage2.path())
        .arg(&new_sha2)
        .arg(&orig_sha2)
        .stdout(log2.try_clone().unwrap())
        .stderr(log2)
        .status()
        .unwrap();
    let apply_log2 = fs::read_to_string(stage2.path().join("apply.log")).unwrap_or_default();
    assert!(
        status2.success() && fs::read(&target2).unwrap() == orig_bytes2,
        "persistent missing display must stop before swap; log:\n{apply_log2}"
    );
    assert!(
        !new_marker2.exists(),
        "persistent missing display must not launch new build; log:\n{apply_log2}"
    );
    assert!(
        !apply_log2.contains("Applied;"),
        "persistent missing display must stop BEFORE replacement; log:\n{apply_log2}"
    );
}

#[test]
fn missing_loginctl_never_blocks_update_and_detects_display_loss() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");
    let _listener = UnixListener::bind(&sock_path).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        b"#!/bin/sh\nprintf 'ok\\n' > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\nexit 0\n",
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let bin = fake_bin_dir(dir.path(), &dialog_marker, None, None);
    let path_env = path_without_systemd(&bin);

    // Live display + XDG_SESSION_ID set + NO loginctl/systemctl in PATH -> must succeed.
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "99")
        .env_remove("DISPLAY")
        .args([
            "-c",
            &short_grace_script(),
            "okilum-appimage-update",
            "2147483647",
        ])
        .arg(&target)
        .arg(stage.path())
        .arg(&new_sha)
        .arg(&original_sha)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .status()
        .unwrap();
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success() && stage.path().join("completed").exists(),
        "missing loginctl must never block an update with a live display; log:\n{apply_log}"
    );

    // Now drop the listener and unlink the socket -> without loginctl, socket loss stops pre-swap.
    drop(_listener);
    let _ = fs::remove_file(&sock_path);

    let dir2 = tempfile::tempdir().unwrap();
    let target2 = dir2.path().join("Okilum.AppImage");
    let new_marker2 = dir2.path().join("new-ran-2");
    executable(&target2, b"#!/bin/sh\nexit 0\n");
    let orig_bytes2 = fs::read(&target2).unwrap();
    let orig_sha2 = sha(&target2).unwrap();
    let stage2 = stage_directory(&target2).unwrap();
    fs::hard_link(&target2, stage2.path().join("previous.AppImage")).unwrap();
    executable(
        &stage2.path().join("new.AppImage"),
        format!(
            "#!/bin/sh\nprintf 'new\\n' >> \"{}\"\nexit 101\n",
            new_marker2.display()
        )
        .as_bytes(),
    );
    let new_sha2 = sha(&stage2.path().join("new.AppImage")).unwrap();
    let log2 = File::create(stage2.path().join("apply.log")).unwrap();
    let status2 = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "99")
        .env_remove("DISPLAY")
        .args([
            "-c",
            &short_grace_script(),
            "okilum-appimage-update",
            "2147483647",
        ])
        .arg(&target2)
        .arg(stage2.path())
        .arg(&new_sha2)
        .arg(&orig_sha2)
        .stdout(log2.try_clone().unwrap())
        .stderr(log2)
        .status()
        .unwrap();
    let apply_log2 = fs::read_to_string(stage2.path().join("apply.log")).unwrap_or_default();
    assert!(
        status2.success() && fs::read(&target2).unwrap() == orig_bytes2,
        "without loginctl, dead display socket must stop before swap; log:\n{apply_log2}"
    );
    assert!(
        !new_marker2.exists(),
        "without loginctl, dead display socket must not launch new build; log:\n{apply_log2}"
    );
    assert!(
        !apply_log2.contains("Applied;"),
        "without loginctl, dead display socket must stop BEFORE replacement; log:\n{apply_log2}"
    );
}

#[test]
fn ordinary_restart_with_live_display_completes_without_delay() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");
    let _listener = UnixListener::bind(&sock_path).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        b"#!/bin/sh\nprintf 'ok\\n' > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\nexit 0\n",
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let loginctl_marker = dir.path().join("loginctl-checked");
    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some(&format!(
            "#!/bin/sh\nprintf 'checked\\n' >> \"{}\"\necho 'State=active'\nexit 0\n",
            loginctl_marker.display()
        )),
        Some("#!/bin/sh\necho 'active'\nexit 0\n"),
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // Use the unmodified production apply_script() (full 3s grace window) to prove
    // an ordinary restart hits the fast path with zero grace-window sleeps.
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let start = Instant::now();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "7")
        .env_remove("DISPLAY")
        .args(["-c", apply_script(), "okilum-appimage-update", "2147483647"])
        .arg(&target)
        .arg(stage.path())
        .arg(&new_sha)
        .arg(&original_sha)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .status()
        .unwrap();
    let elapsed = start.elapsed();
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    eprintln!("ORDINARY_RESTART_ELAPSED_MS={}", elapsed.as_millis());
    assert!(
        status.success() && stage.path().join("completed").exists(),
        "ordinary restart must commit; log:\n{apply_log}"
    );
    assert!(!dialog_marker.exists(), "no dialog on ordinary restart");
    assert!(
        loginctl_marker.exists(),
        "ordinary restart must perform the live session check"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "ordinary restart took {:?}, expected fast path (< 2s)",
        elapsed
    );
}
