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
        "awk",
        "readlink",
        "grep",
        "tr",
        "mktemp",
        "dd",
        "mkdir",
        "rmdir",
        "env",
        "timeout",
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
    apply_script()
        .replace("display_poll_sleep=0.5", "display_poll_sleep=0.05")
        .replace("display_unknown_polls=20", "display_unknown_polls=4")
        .replace("display_active_polls=120", "display_active_polls=6")
}

/// Install a `python3` wrapper in `bin` that delegates to `/usr/bin/python3`
/// and touches `failed_marker` whenever the display probe exits 42 (refused).
fn install_python3_probe_wrapper(bin: &Path, failed_marker: &Path) {
    let real_py = if Path::new("/usr/bin/python3").exists() {
        "/usr/bin/python3"
    } else {
        "/bin/python3"
    };
    let wrapper = bin.join("python3");
    let _ = fs::remove_file(&wrapper);
    executable(
        &wrapper,
        format!(
            "#!/bin/sh\n\"{real_py}\" \"$@\"\nrc=$?\nif [ \"$rc\" -eq 42 ]; then : > \"{}\"; fi\nexit \"$rc\"\n",
            failed_marker.display()
        )
        .as_bytes(),
    );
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
    let first_check_failed = dir.path().join("first-check-failed");
    install_python3_probe_wrapper(&bin, &first_check_failed);

    // Deterministic sync (#4303 P3): bind the socket only AFTER the helper was
    // observed to fail its first display check (exit 42).
    let sock_for_thread = sock_path.clone();
    let marker_for_thread = first_check_failed.clone();
    let rebind = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marker_for_thread.exists() {
            assert!(
                Instant::now() < deadline,
                "helper never ran a failing display check"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        UnixListener::bind(&sock_for_thread).unwrap()
    });

    let script = apply_script()
        .replace("display_poll_sleep=0.5", "display_poll_sleep=0.1")
        .replace("display_unknown_polls=20", "display_unknown_polls=15");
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

#[test]
fn stale_session_id_unknown_or_closing_at_start_does_not_block_update() {
    for (label, loginctl_script) in [
        (
            "unknown-id",
            "#!/bin/sh\nif [ \"$1\" = show-session ]; then echo 'Failed to get session path: No session known' >&2; exit 1; fi\nexit 0\n",
        ),
        (
            "closing-at-start",
            "#!/bin/sh\necho 'State=closing'\nexit 0\n",
        ),
    ] {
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

        let bin = fake_bin_dir(dir.path(), &dialog_marker, Some(loginctl_script), None);
        let path_env = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );

        let log = File::create(stage.path().join("apply.log")).unwrap();
        let status = Command::new("/bin/sh")
            .env("PATH", &path_env)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("WAYLAND_DISPLAY", "wayland-0")
            .env("XDG_SESSION_ID", "stale-77")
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
            "{label}: stale XDG_SESSION_ID with live display must not block update; log:\n{apply_log}"
        );
    }
}

#[test]
fn broken_python3_exit_127_and_crash_1_with_live_display_still_updates() {
    for (label, exit_code) in [("pyenv-shim-127", 127), ("crash-1", 1)] {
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
        executable(
            &bin.join("python3"),
            format!("#!/bin/sh\nexit {exit_code}\n").as_bytes(),
        );
        let path_env = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );

        let log = File::create(stage.path().join("apply.log")).unwrap();
        let status = Command::new("/bin/sh")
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
            .status()
            .unwrap();
        let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
        assert!(
            status.success() && stage.path().join("completed").exists(),
            "{label}: failing python3 with live display must fall back and commit; log:\n{apply_log}"
        );
    }
}

#[test]
fn wayland_session_ignores_unrelated_x11_socket_on_logout() {
    // GPUI picks Wayland whenever WAYLAND_DISPLAY is non-empty and never falls
    // back to X11. If WAYLAND_DISPLAY is gone while DISPLAY points to a live
    // (or remote) X11 server, the helper must still stop before replacement.
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let new_marker = dir.path().join("new-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let orig_bytes = fs::read(&target).unwrap();
    let orig_sha = sha(&target).unwrap();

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

    let bin = fake_bin_dir(dir.path(), &dialog_marker, None, None);
    let path_env = path_without_systemd(&bin);

    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-gone")
        // Remote/other X11 DISPLAY that would return reachable if checked.
        .env("DISPLAY", "other-host:0")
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
        .arg(&orig_sha)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .status()
        .unwrap();
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success() && fs::read(&target).unwrap() == orig_bytes,
        "dead WAYLAND_DISPLAY must stop before swap even when DISPLAY is set; log:\n{apply_log}"
    );
    assert!(!new_marker.exists(), "must not start new build");
    assert!(!apply_log.contains("Applied;"));
}

#[test]
fn hanging_loginctl_and_systemctl_are_bounded_by_timeout_and_never_block() {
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

    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some("#!/bin/sh\nsleep 15\n"),
        Some("#!/bin/sh\nsleep 15\n"),
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let start = Instant::now();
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
    let elapsed = start.elapsed();
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success() && stage.path().join("completed").exists(),
        "hanging loginctl/systemctl must time out as unknown and let update finish; log:\n{apply_log}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "hanging bus commands were not bounded by timeout (took {:?})",
        elapsed
    );

    // Subcase B (P3): when `timeout` is absent from PATH, loginctl and systemctl
    // must NOT be called at all; session control is "unknown" and update commits.
    let dir2 = tempfile::tempdir().unwrap();
    let target2 = dir2.path().join("Okilum.AppImage");
    let bus_called = dir2.path().join("bus-called");
    let dialog_marker2 = dir2.path().join("dialog-ran-2");
    executable(&target2, b"#!/bin/sh\nexit 0\n");
    let orig_sha2 = sha(&target2).unwrap();
    let stage2 = stage_directory(&target2).unwrap();
    fs::hard_link(&target2, stage2.path().join("previous.AppImage")).unwrap();
    executable(
        &stage2.path().join("new.AppImage"),
        b"#!/bin/sh\nprintf 'ok\\n' > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\nexit 0\n",
    );
    let new_sha2 = sha(&stage2.path().join("new.AppImage")).unwrap();

    let bin2 = fake_bin_dir(
        dir2.path(),
        &dialog_marker2,
        Some(&format!(
            "#!/bin/sh\n: > \"{}\"\nsleep 15\n",
            bus_called.display()
        )),
        Some(&format!(
            "#!/bin/sh\n: > \"{}\"\nsleep 15\n",
            bus_called.display()
        )),
    );
    let path_no_timeout = path_without_systemd(&bin2);
    let _ = fs::remove_file(bin2.join("timeout"));

    let log2 = File::create(stage2.path().join("apply.log")).unwrap();
    let status2 = Command::new("/bin/sh")
        .env("PATH", &path_no_timeout)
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
        status2.success() && stage2.path().join("completed").exists(),
        "without timeout, update must still commit; log:\n{apply_log2}"
    );
    assert!(
        !bus_called.exists(),
        "without timeout, loginctl/systemctl must never be called"
    );
}

#[test]
fn logout_after_replacement_not_recorded_as_failed_build_while_real_failure_is() {
    use crate::{
        failed_update::{decide_release, FailedUpdateTracker, ReleasePolicy},
        Release, FINGERPRINT,
    };

    let sample_release = |sha256: String| Release {
        schema: 1,
        platform: "linux-appimage".into(),
        channel: "beta".into(),
        build: 8901,
        version: "0.1.8901".into(),
        source: "1".repeat(40),
        filename: "Okilum-x86_64.AppImage".into(),
        sha256,
        size: 1024,
        key: "okilum/linux/builds/8901/Okilum-x86_64.AppImage".into(),
        fingerprint: FINGERPRINT.into(),
        provenance_sha256: "c".repeat(64),
    };

    // Case A: Logout after replacement -> `stopped-on-logout` marker written,
    // launcher restores previous WITHOUT OKILUM_APPIMAGE_ROLLED_BACK, #4314 does
    // NOT record a failed build, and automatic check offers the build again.
    {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir(&runtime_dir).unwrap();
        let sock_path = runtime_dir.join("wayland-0");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let target = dir.path().join("Okilum.AppImage");
        let rolled_back_seen = dir.path().join("rolled-back-seen");
        let dialog_marker = dir.path().join("dialog-ran");
        let probe_started = dir.path().join("probe-started");
        let allow_probe_exit = dir.path().join("allow-probe-exit");

        executable(
            &target,
            format!(
                "#!/bin/sh\nprintf '%s' \"${{OKILUM_APPIMAGE_ROLLED_BACK-UNSET}}\" > \"{}\"\nexit 0\n",
                rolled_back_seen.display()
            )
            .as_bytes(),
        );
        let original_sha = sha(&target).unwrap();

        let stage = stage_directory(&target).unwrap();
        fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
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
        let release = sample_release(new_sha.clone());
        fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();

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
            assert!(Instant::now() < deadline, "probe did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(listener);
        let _ = fs::remove_file(&sock_path);
        File::create(&allow_probe_exit).unwrap();
        assert!(helper.wait().unwrap().success());
        assert!(
            stage.path().join("apply-interrupted").is_file(),
            "post-swap logout must keep apply-interrupted marker"
        );
        // Even if inspected directly, #4314 must NOT record it as a failed build.
        assert_eq!(FailedUpdate::from_rolled_back_stage(stage.path()), None);
        assert_eq!(
            decide_release(
                FailedUpdate::from_rolled_back_stage(stage.path()).as_ref(),
                &release,
                false,
                true
            ),
            ReleasePolicy::Proceed
        );

        // Next login: okilum-launch recovers previous build without OKILUM_APPIMAGE_ROLLED_BACK.
        let launcher = recovery::launcher_path(&target);
        recovery::write_launcher(&launcher, &target).unwrap();
        let launch_status = Command::new(&launcher)
            .env("PATH", &path_env)
            .env_remove("OKILUM_APPIMAGE_ROLLED_BACK")
            .status()
            .unwrap();
        assert!(launch_status.success());
        assert_eq!(
            fs::read_to_string(&rolled_back_seen).unwrap(),
            "UNSET",
            "next start after post-swap logout must not set OKILUM_APPIMAGE_ROLLED_BACK"
        );
    }

    // Case B (control): Real startup failure on a live display -> NO
    // `stopped-on-logout` marker, #4314 records the failed build, and automatic
    // check skips it.
    {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir(&runtime_dir).unwrap();
        let sock_path = runtime_dir.join("wayland-0");
        let _listener = UnixListener::bind(&sock_path).unwrap();

        let target = dir.path().join("Okilum.AppImage");
        let rolled_back_seen = dir.path().join("rolled-back-seen");
        let dialog_marker = dir.path().join("dialog-ran");

        executable(
            &target,
            format!(
                "#!/bin/sh\nprintf '%s' \"${{OKILUM_APPIMAGE_ROLLED_BACK-UNSET}}\" > \"{}\"\nexit 0\n",
                rolled_back_seen.display()
            )
            .as_bytes(),
        );
        let original_sha = sha(&target).unwrap();

        let stage = stage_directory(&target).unwrap();
        fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
        executable(&stage.path().join("new.AppImage"), b"#!/bin/sh\nexit 101\n");
        let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();
        let release = sample_release(new_sha.clone());
        fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();

        let bin = fake_bin_dir(dir.path(), &dialog_marker, None, None);
        let path_env = path_without_systemd(&bin);

        let log = File::create(stage.path().join("apply.log")).unwrap();
        let status = Command::new("/bin/sh")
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
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!stage.path().join("apply-interrupted").exists());
        assert_eq!(
            fs::read_to_string(&rolled_back_seen).unwrap(),
            stage.path().display().to_string(),
            "real failure on live display must still pass OKILUM_APPIMAGE_ROLLED_BACK"
        );
        let tracker = FailedUpdateTracker::new();
        let record_path = dir.path().join("failed.json");
        let ev = tracker.record_rollback(Some(stage.path()), Some(&record_path));
        assert!(ev.identity_known && ev.show_notice);
        assert_eq!(
            tracker.decide(&release, false, true),
            ReleasePolicy::SkipFailedAuto
        );
    }
}

#[test]
fn compositor_away_for_8s_in_active_session_still_updates() {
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

    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some("#!/bin/sh\necho 'State=active'\nexit 0\n"),
        None,
    );
    let first_check_failed = dir.path().join("first-check-failed");
    install_python3_probe_wrapper(&bin, &first_check_failed);
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let sock_for_thread = sock_path.clone();
    let marker_for_thread = first_check_failed.clone();
    let rebind = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marker_for_thread.exists() {
            assert!(
                Instant::now() < deadline,
                "helper never observed initial display outage"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_secs(8));
        UnixListener::bind(&sock_for_thread).unwrap()
    });

    // Use real production apply_script() (60 s active-session window).
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "11")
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
    let _listener = rebind.join().unwrap();
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success() && stage.path().join("completed").exists(),
        "8s compositor outage in an active session must still commit; log:\n{apply_log}"
    );
}

#[test]
fn other_session_ends_while_display_lives_still_updates() {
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

    // First call (initial snapshot after fd 8 gate) returns State=active;
    // subsequent calls return State=closing while the display stays live.
    let init_seen = dir.path().join("init-seen");
    let loginctl_script = format!(
        "#!/bin/sh\nif [ ! -f \"{}\" ]; then : > \"{}\"; echo 'State=active'; else echo 'State=closing'; fi\nexit 0\n",
        init_seen.display(),
        init_seen.display()
    );
    let bin = fake_bin_dir(dir.path(), &dialog_marker, Some(&loginctl_script), None);
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let script = apply_script()
        .replace("display_poll_sleep=0.5", "display_poll_sleep=0.05")
        .replace("display_ended_live_polls=10", "display_ended_live_polls=4");
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "12")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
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
        "another session ending while the display stays live must let the update proceed; log:\n{apply_log}"
    );
}

#[test]
fn active_session_with_display_that_never_returns_stops_before_swap() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let new_marker = dir.path().join("new-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let orig_bytes = fs::read(&target).unwrap();
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        format!("#!/bin/sh\n: > \"{}\"\nexit 101\n", new_marker.display()).as_bytes(),
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some("#!/bin/sh\necho 'State=active'\nexit 0\n"),
        None,
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "13")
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
        status.success() && fs::read(&target).unwrap() == orig_bytes,
        "active session with permanently gone display must stop before swap; log:\n{apply_log}"
    );
    assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
    assert!(!new_marker.exists());
    assert!(!dialog_marker.exists());
    assert!(!apply_log.contains("Applied;"));
}

#[test]
fn unpack_failure_after_logout_restores_without_launching_or_recording_failure() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let orig_marker = dir.path().join("orig-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(
        &target,
        format!("#!/bin/sh\n: > \"{}\"\nexit 0\n", orig_marker.display()).as_bytes(),
    );
    let orig_bytes = fs::read(&target).unwrap();
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    // Write a fake Type-2 AppImage header (\x7fELF....AI\x02) that fails --appimage-extract.
    let mut bad_appimage = b"\x7fELF0000AI\x02".to_vec();
    bad_appimage.extend_from_slice(b"not-a-real-elf-will-fail-extract");
    executable(&stage.path().join("new.AppImage"), &bad_appimage);
    crate::atomic_receipt(&stage.path().join("expected-build"), b"8902\n").unwrap();
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let bin = fake_bin_dir(dir.path(), &dialog_marker, None, None);
    let path_env = path_without_systemd(&bin);

    // Drop the display right before unpack fails by injecting a hook right after `mv`.
    let drop_hook = format!(
        "mv -f -- \"$stage/new.AppImage\" \"$target\"\nrm -f -- \"{}\"\n",
        sock_path.display()
    );
    let script = short_grace_script().replace(
        "mv -f -- \"$stage/new.AppImage\" \"$target\" || refuse_failed_write 'Could not replace AppImage; refusing apply' \"$@\"",
        &drop_hook,
    );
    let _listener = listener;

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
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success(),
        "unpack failure after logout must exit cleanly; log:\n{apply_log}"
    );
    assert_eq!(fs::read(&target).unwrap(), orig_bytes);
    assert!(
        !orig_marker.exists(),
        "relaunch_previous must not launch old build without a display; log:\n{apply_log}"
    );
    assert!(!dialog_marker.exists());
    assert!(stage.path().join("apply-interrupted").is_file());
    assert_eq!(FailedUpdate::from_rolled_back_stage(stage.path()), None);
}

#[test]
fn applying_and_probing_with_interrupted_marker_including_full_disk_and_term_not_recorded() {
    use crate::{
        failed_update::{FailedUpdateTracker, ReleasePolicy},
        Release, FINGERPRINT,
    };

    let sample_release = |sha256: String| Release {
        schema: 1,
        platform: "linux-appimage".into(),
        channel: "beta".into(),
        build: 8903,
        version: "0.1.8903".into(),
        source: "2".repeat(40),
        filename: "Okilum-x86_64.AppImage".into(),
        sha256,
        size: 1024,
        key: "okilum/linux/builds/8903/Okilum-x86_64.AppImage".into(),
        fingerprint: FINGERPRINT.into(),
        provenance_sha256: "d".repeat(64),
    };

    // Case 1: SIGTERM to helper during probing leaves apply-interrupted on disk;
    // next start via okilum-launch recovers previous WITHOUT OKILUM_APPIMAGE_ROLLED_BACK
    // and #4314 does not record a failed build.
    {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir(&runtime_dir).unwrap();
        let sock_path = runtime_dir.join("wayland-0");
        let _listener = UnixListener::bind(&sock_path).unwrap();

        let target = dir.path().join("Okilum.AppImage");
        let rolled_back_seen = dir.path().join("rolled-back-seen");
        let probe_started = dir.path().join("probe-started");
        let v1 = format!(
            "#!/bin/sh\nprintf '%s' \"${{OKILUM_APPIMAGE_ROLLED_BACK-UNSET}}\" > \"{}\"\nexit 0\n",
            rolled_back_seen.display()
        );
        executable(&target, v1.as_bytes());
        let old_sha = sha(&target).unwrap();

        let stage = stage_directory(&target).unwrap();
        fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
        executable(
            &stage.path().join("new.AppImage"),
            format!(
                "#!/bin/sh\n: > \"{}\"\nsleep 0.2\nexit 101\n",
                probe_started.display()
            )
            .as_bytes(),
        );
        let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();
        let release = sample_release(new_sha.clone());
        fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();

        let bin = fake_bin_dir(dir.path(), &dir.path().join("dialog"), None, None);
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
            .arg(&old_sha)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        while !probe_started.exists() {
            assert!(Instant::now() < deadline, "probe did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Send SIGTERM to the helper while probing.
        assert_eq!(unsafe { libc::kill(helper.id() as i32, libc::SIGTERM) }, 0);
        let _ = helper.wait().unwrap();
        // Wait for the short-lived probe child to exit.
        std::thread::sleep(Duration::from_millis(350));

        assert!(
            stage.path().join("apply-interrupted").is_file(),
            "SIGTERM during probe must leave apply-interrupted intact"
        );
        assert_eq!(FailedUpdate::from_rolled_back_stage(stage.path()), None);

        let launcher = recovery::launcher_path(&target);
        recovery::write_launcher(&launcher, &target).unwrap();
        let status = Command::new(&launcher)
            .env_remove("OKILUM_APPIMAGE_ROLLED_BACK")
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(&rolled_back_seen).unwrap(),
            "UNSET",
            "TERM during probe must recover without OKILUM_APPIMAGE_ROLLED_BACK"
        );
        assert_eq!(fs::read(&target).unwrap(), v1.as_bytes());
        let tracker = FailedUpdateTracker::new();
        assert_eq!(
            tracker.decide(&release, false, true),
            ReleasePolicy::Proceed
        );
    }

    // Case 2: Unwritable stage (simulating full disk) during post-swap logout in
    // phase=probing -> marker was already created before swap, so recovery still
    // treats it as interrupted (no rollback notice, no #4314 record).
    {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir(&runtime_dir).unwrap();
        let sock_path = runtime_dir.join("wayland-0");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let target = dir.path().join("Okilum.AppImage");
        let rolled_back_seen = dir.path().join("rolled-back-seen");
        let probe_started = dir.path().join("probe-started");
        let allow_probe_exit = dir.path().join("allow-probe-exit");
        let v1 = format!(
            "#!/bin/sh\nprintf '%s' \"${{OKILUM_APPIMAGE_ROLLED_BACK-UNSET}}\" > \"{}\"\nexit 0\n",
            rolled_back_seen.display()
        );
        executable(&target, v1.as_bytes());
        let old_sha = sha(&target).unwrap();

        let stage = stage_directory(&target).unwrap();
        fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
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
        let release = sample_release(new_sha.clone());
        fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();

        let bin = fake_bin_dir(dir.path(), &dir.path().join("dialog"), None, None);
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
            .arg(&old_sha)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        while !probe_started.exists() {
            assert!(Instant::now() < deadline, "probe did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Make stage read-only (no new files can be created, like ENOSPC) then log out.
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o500)).unwrap();
        drop(listener);
        let _ = fs::remove_file(&sock_path);
        File::create(&allow_probe_exit).unwrap();
        let status = helper.wait().unwrap();
        // Restore stage permissions so launcher can rename previous.AppImage back and tempdir cleans up.
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(status.success());
        assert!(stage.path().join("apply-interrupted").is_file());
        assert_eq!(FailedUpdate::from_rolled_back_stage(stage.path()), None);

        let launcher = recovery::launcher_path(&target);
        recovery::write_launcher(&launcher, &target).unwrap();
        let launch_status = Command::new(&launcher)
            .env_remove("OKILUM_APPIMAGE_ROLLED_BACK")
            .status()
            .unwrap();
        assert!(launch_status.success());
        assert_eq!(fs::read_to_string(&rolled_back_seen).unwrap(), "UNSET");
        assert_eq!(fs::read(&target).unwrap(), v1.as_bytes());
    }
}

#[test]
fn both_buses_hanging_with_missing_display_finishes_within_bound() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let new_marker = dir.path().join("new-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let orig_bytes = fs::read(&target).unwrap();
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        format!("#!/bin/sh\n: > \"{}\"\nexit 101\n", new_marker.display()).as_bytes(),
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    // First call (startup snapshot) returns active; every subsequent call hangs 15s.
    let lc_init = dir.path().join("lc-init");
    let sc_init = dir.path().join("sc-init");
    let lc_count = dir.path().join("lc-count");
    let sc_count = dir.path().join("sc-count");
    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some(&format!(
            "#!/bin/sh\nprintf 'x\\n' >> \"{}\"\nif [ ! -f \"{}\" ]; then : > \"{}\"; echo 'State=active'; exit 0; fi\nsleep 15\n",
            lc_count.display(),
            lc_init.display(),
            lc_init.display()
        )),
        Some(&format!(
            "#!/bin/sh\nprintf 'x\\n' >> \"{}\"\nif [ ! -f \"{}\" ]; then : > \"{}\"; echo 'active'; exit 0; fi\nsleep 15\n",
            sc_count.display(),
            sc_init.display(),
            sc_init.display()
        )),
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let script = apply_script()
        .replace("display_poll_sleep=0.5", "display_poll_sleep=0.1")
        .replace("display_unknown_polls=20", "display_unknown_polls=10");
    let start = Instant::now();
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "44")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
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
    assert!(
        status.success() && fs::read(&target).unwrap() == orig_bytes,
        "hanging buses with missing display must stop before swap; log:\n{apply_log}"
    );
    assert!(!new_marker.exists());
    // Each bus is called once at snapshot + once at first timeout (2 total), never retried!
    assert_eq!(
        fs::read_to_string(&lc_count).unwrap().lines().count(),
        2,
        "loginctl must not be called again after its first timeout"
    );
    assert_eq!(
        fs::read_to_string(&sc_count).unwrap().lines().count(),
        2,
        "systemctl must not be called again after its first timeout"
    );
    // 2s (loginctl) + 2s (systemctl) + 1s (10 * 0.1s unknown window) = ~5s, well under 10s.
    assert!(
        elapsed < Duration::from_secs(10),
        "hanging buses with missing display took {:?}, expected bounded (< 10s)",
        elapsed
    );
}

#[test]
fn conflicting_signals_active_graphical_target_beats_ended_other_session() {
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

    // loginctl transitions active -> closing, while graphical-session.target stays active.
    // Display is away for 2s (> 1s ended window) -> must stay in active window and commit!
    let lc_init = dir.path().join("lc-init");
    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some(&format!(
            "#!/bin/sh\nif [ ! -f \"{}\" ]; then : > \"{}\"; echo 'State=active'; else echo 'State=closing'; fi\nexit 0\n",
            lc_init.display(),
            lc_init.display()
        )),
        Some("#!/bin/sh\necho 'active'\nexit 0\n"),
    );
    let first_check_failed = dir.path().join("first-check-failed");
    install_python3_probe_wrapper(&bin, &first_check_failed);
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let sock_for_thread = sock_path.clone();
    let marker_for_thread = first_check_failed.clone();
    let rebind = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marker_for_thread.exists() {
            assert!(Instant::now() < deadline, "no failed display check seen");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_secs(2));
        UnixListener::bind(&sock_for_thread).unwrap()
    });

    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "45")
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
    let _listener = rebind.join().unwrap();
    let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
    assert!(
        status.success() && stage.path().join("completed").exists(),
        "active graphical-session.target must beat ended other session during 2s outage; log:\n{apply_log}"
    );
}

fn write_expected_release(stage: &Path, new_sha: String) {
    let release = crate::Release {
        schema: 1,
        platform: "linux-appimage".into(),
        channel: "beta".into(),
        build: 9001,
        version: "0.1.9001".into(),
        source: "1".repeat(40),
        filename: "Okilum-x86_64.AppImage".into(),
        sha256: new_sha,
        size: 1024,
        key: "okilum/linux/builds/9001/Okilum-x86_64.AppImage".into(),
        fingerprint: crate::FINGERPRINT.into(),
        provenance_sha256: "c".repeat(64),
    };
    fs::write(
        stage.join("expected.json"),
        serde_json::to_vec(&release).unwrap(),
    )
    .unwrap();
}

fn write_0600(path: &Path, contents: &[u8]) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn logout_crossing_probe_timeout_gives_no_notice_and_no_4314_launcher_and_rust() {
    if let Ok(home_str) = std::env::var("OKILUM_TEST_R5_ENTER_MANAGED_HOME") {
        let home = PathBuf::from(home_str);
        let target = PathBuf::from(std::env::var("OKILUM_TEST_R5_ENTER_MANAGED_TARGET").unwrap());
        let _outcome = recovery::enter_managed(&home, &target, 9001, None);
        panic!("expected enter_managed to exec restored target");
    }

    let _guard = recovery::shell_test_lock();

    // Part A: APPLY hits the probe timeout while the session has ended ->
    // must stop on logout BEFORE clearing apply-interrupted or writing timed_out.
    {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir(&runtime_dir).unwrap();
        let sock_path = runtime_dir.join("wayland-0");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let target = dir.path().join("Okilum.AppImage");
        let rolled_back_seen = dir.path().join("rolled-back-seen");
        let probe_started = dir.path().join("probe-started");
        let dialog_marker = dir.path().join("dialog-ran");
        let v1 = format!(
            "#!/bin/sh\nprintf '%s' \"${{OKILUM_APPIMAGE_ROLLED_BACK:-UNSET}}\" > \"{}\"\nexit 0\n",
            rolled_back_seen.display()
        );
        executable(&target, v1.as_bytes());
        let original_sha = sha(&target).unwrap();

        let stage = stage_directory(&target).unwrap();
        fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
        executable(
            &stage.path().join("new.AppImage"),
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"{}\"\nsleep 30\n",
                probe_started.display()
            )
            .as_bytes(),
        );
        let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();
        write_expected_release(stage.path(), new_sha.clone());

        let logged_out = dir.path().join("logged-out");
        let bin = fake_bin_dir(
            dir.path(),
            &dialog_marker,
            Some(&format!(
                "#!/bin/sh\nif [ -f \"{}\" ]; then echo 'State=closing'; else echo 'State=active'; fi\nexit 0\n",
                logged_out.display()
            )),
            None,
        );
        let path_env = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );

        let script = short_grace_script().replace("test \"$n\" -le 60", "test \"$n\" -le 2");
        let log = File::create(stage.path().join("apply.log")).unwrap();
        let mut child = Command::new("/bin/sh")
            .env("PATH", &path_env)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("WAYLAND_DISPLAY", "wayland-0")
            .env("XDG_SESSION_ID", "51")
            .env_remove("DISPLAY")
            .args(["-c", &script, "okilum-appimage-update", "2147483647"])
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
            assert!(Instant::now() < deadline, "probe never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(listener);
        let _ = fs::remove_file(&sock_path);
        fs::write(&logged_out, b"1").unwrap();

        let status = child.wait().unwrap();
        let probe_pid: i32 = fs::read_to_string(&probe_started)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        unsafe {
            libc::kill(probe_pid, libc::SIGKILL);
        }
        let apply_log = fs::read_to_string(stage.path().join("apply.log")).unwrap_or_default();
        assert!(
            status.success(),
            "helper must stop cleanly on logout at timeout; log:\n{apply_log}"
        );
        assert!(
            !dialog_marker.exists(),
            "no recovery dialog on logout at timeout; log:\n{apply_log}"
        );
        assert!(
            stage.path().join("apply-interrupted").exists(),
            "apply-interrupted must survive logout at timeout; log:\n{apply_log}"
        );
        let state_text =
            fs::read_to_string(dir.path().join(".Okilum.AppImage.apply-state")).unwrap();
        assert!(
            state_text.contains("phase=probing\n"),
            "logout at timeout must stop before writing timed_out; state:\n{state_text}"
        );
        assert_eq!(FailedUpdate::from_rolled_back_stage(stage.path()), None);

        // Part B: Even if phase=timed_out is on disk with apply-interrupted present,
        // launcher_body must recover without OKILUM_APPIMAGE_ROLLED_BACK and without #4314.
        let timed_out_state = state_text.replace("phase=probing\n", "phase=timed_out\n");
        write_0600(
            &dir.path().join(".Okilum.AppImage.apply-state"),
            timed_out_state.as_bytes(),
        );
        let launcher = recovery::launcher_path(&target);
        recovery::write_launcher(&launcher, &target).unwrap();
        let launch_status = Command::new(&launcher)
            .env_remove("OKILUM_APPIMAGE_ROLLED_BACK")
            .status()
            .unwrap();
        assert!(launch_status.success());
        assert_eq!(
            fs::read_to_string(&rolled_back_seen).unwrap(),
            "UNSET",
            "launcher must not pass OKILUM_APPIMAGE_ROLLED_BACK when apply-interrupted is present even in timed_out"
        );
        assert_eq!(FailedUpdate::from_rolled_back_stage(stage.path()), None);
        assert_eq!(fs::read(&target).unwrap(), v1.as_bytes());
    }

    // Part C: Rust enter_managed recovery with phase=timed_out + apply-interrupted
    // must restore without OKILUM_APPIMAGE_ROLLED_BACK and without #4314.
    {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let app_dir = home.join(".local/share/okilum");
        fs::create_dir_all(&app_dir).unwrap();

        let target = app_dir.join("Okilum.AppImage");
        let rolled_back_seen = dir.path().join("rust-rolled-back-seen");
        let v1 = format!(
            "#!/bin/sh\nprintf '%s' \"${{OKILUM_APPIMAGE_ROLLED_BACK:-UNSET}}\" > \"{}\"\nexit 0\n",
            rolled_back_seen.display()
        );
        executable(&target, v1.as_bytes());
        let old_sha = sha(&target).unwrap();

        let stage = stage_directory(&target).unwrap();
        fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
        // Unlink target before writing the new image so the hard-linked
        // previous.AppImage keeps the original v1 inode and bytes.
        fs::remove_file(&target).unwrap();
        executable(&target, b"#!/bin/sh\nexit 101\n");
        let new_sha = sha(&target).unwrap();
        write_expected_release(stage.path(), new_sha.clone());
        write_0600(&stage.path().join("apply-interrupted"), b"pending\n");

        let stage_name = stage.path().file_name().unwrap().to_str().unwrap();
        let state_text = format!(
            "version=1\nstage={stage_name}\nnew_sha256={new_sha}\nold_sha256={old_sha}\nphase=timed_out\nprobe_pid=0\nprobe_start=0\n"
        );
        write_0600(
            &app_dir.join(".Okilum.AppImage.apply-state"),
            state_text.as_bytes(),
        );

        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "logout_tests::logout_crossing_probe_timeout_gives_no_notice_and_no_4314_launcher_and_rust",
                "--nocapture",
            ])
            .env("OKILUM_TEST_R5_ENTER_MANAGED_HOME", &home)
            .env("OKILUM_TEST_R5_ENTER_MANAGED_TARGET", &target)
            .env_remove("XDG_DATA_HOME")
            .env_remove("OKILUM_APPIMAGE_ROLLED_BACK")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "enter_managed child exited {}; stdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(&rolled_back_seen).unwrap(),
            "UNSET",
            "enter_managed must not pass OKILUM_APPIMAGE_ROLLED_BACK when apply-interrupted is present in timed_out"
        );
        assert_eq!(FailedUpdate::from_rolled_back_stage(stage.path()), None);
        assert_eq!(fs::read(&target).unwrap(), v1.as_bytes());
    }
}

#[test]
fn probe_timeout_on_live_display_clears_marker_and_records_4314_on_recovery() {
    let _guard = recovery::shell_test_lock();
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");
    let _listener = UnixListener::bind(&sock_path).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let rolled_back_seen = dir.path().join("rolled-back-seen");
    let probe_started = dir.path().join("probe-started");
    let dialog_marker = dir.path().join("dialog-ran");
    let v1 = format!(
        "#!/bin/sh\nprintf '%s' \"${{OKILUM_APPIMAGE_ROLLED_BACK:-UNSET}}\" > \"{}\"\nexit 0\n",
        rolled_back_seen.display()
    );
    executable(&target, v1.as_bytes());
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"{}\"\nsleep 30\n",
            probe_started.display()
        )
        .as_bytes(),
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();
    write_expected_release(stage.path(), new_sha.clone());

    // Fake zenity declines immediate rollback ("Keep waiting", exit 1).
    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some("#!/bin/sh\necho 'State=active'\nexit 0\n"),
        None,
    );
    executable(
        &bin.join("zenity"),
        format!(
            "#!/bin/sh\nprintf 'zenity\\n' >> \"{}\"\nexit 1\n",
            dialog_marker.display()
        )
        .as_bytes(),
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let script = short_grace_script().replace("test \"$n\" -le 60", "test \"$n\" -le 2");
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "52")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
        .arg(&target)
        .arg(stage.path())
        .arg(&new_sha)
        .arg(&original_sha)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .status()
        .unwrap();

    let probe_pid: i32 = fs::read_to_string(&probe_started)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    unsafe {
        libc::kill(probe_pid, libc::SIGKILL);
    }
    assert!(!status.success(), "live timeout must exit non-zero");
    assert!(
        !stage.path().join("apply-interrupted").exists(),
        "live display timeout must clear apply-interrupted"
    );
    let state_text = fs::read_to_string(dir.path().join(".Okilum.AppImage.apply-state")).unwrap();
    assert!(state_text.contains("phase=timed_out\n"));

    let record = FailedUpdate::from_rolled_back_stage(stage.path())
        .expect("live display timeout must still record #4314 failed build");
    assert_eq!(record.build, 9001);

    let launcher = recovery::launcher_path(&target);
    recovery::write_launcher(&launcher, &target).unwrap();
    let launch_status = Command::new(&launcher)
        .env_remove("OKILUM_APPIMAGE_ROLLED_BACK")
        .status()
        .unwrap();
    assert!(launch_status.success());
    assert_eq!(
        fs::read_to_string(&rolled_back_seen).unwrap(),
        stage.path().display().to_string(),
        "launcher must pass OKILUM_APPIMAGE_ROLLED_BACK after live display timeout"
    );
}

#[test]
fn unpack_activation_failure_on_live_display_records_4314_and_opens_old_with_notice() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");
    let _listener = UnixListener::bind(&sock_path).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let rolled_back_seen = dir.path().join("rolled-back-seen");
    let dialog_marker = dir.path().join("dialog-ran");
    let v1 = format!(
        "#!/bin/sh\nprintf '%s' \"${{OKILUM_APPIMAGE_ROLLED_BACK:-UNSET}}\" > \"{}\"\nexit 0\n",
        rolled_back_seen.display()
    );
    executable(&target, v1.as_bytes());
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    // Damaged Type-2 AppImage header (\x7fELF....AI\x02) that fails `--appimage-extract`.
    executable(
        &stage.path().join("new.AppImage"),
        b"\x7fELF\0\0\0\0AI\x02broken",
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();
    write_expected_release(stage.path(), new_sha.clone());
    write_0600(&stage.path().join("expected-build"), b"9001\n");

    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some("#!/bin/sh\necho 'State=active'\nexit 0\n"),
        None,
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "53")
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
        "unpack failure on live display must restore and relaunch old build; log:\n{apply_log}"
    );
    assert_eq!(fs::read(&target).unwrap(), v1.as_bytes());
    assert!(
        !stage.path().join("apply-interrupted").exists(),
        "unpack failure on live display must clear apply-interrupted; log:\n{apply_log}"
    );
    assert_eq!(
        fs::read_to_string(&rolled_back_seen).unwrap(),
        stage.path().display().to_string(),
        "old build must open with OKILUM_APPIMAGE_ROLLED_BACK=<stage>"
    );
    let record = FailedUpdate::from_rolled_back_stage(stage.path())
        .expect("unpack failure on live display must record #4314 failed build");
    assert_eq!(record.build, 9001);
}

#[test]
fn unpack_activation_failure_after_logout_records_nothing_and_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();
    let sock_path = runtime_dir.join("wayland-0");
    let _listener = UnixListener::bind(&sock_path).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let old_ran = dir.path().join("old-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    let v1 = format!("#!/bin/sh\n: > \"{}\"\nexit 0\n", old_ran.display());
    executable(&target, v1.as_bytes());
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        b"\x7fELF\0\0\0\0AI\x02broken",
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();
    write_expected_release(stage.path(), new_sha.clone());
    write_0600(&stage.path().join("expected-build"), b"9001\n");

    let logged_out = dir.path().join("logged-out");
    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        Some(&format!(
            "#!/bin/sh\nif [ -f \"{}\" ]; then echo 'State=closing'; else echo 'State=active'; fi\nexit 0\n",
            logged_out.display()
        )),
        None,
    );
    // Trigger logout right when unpack runs (via `nice`, called by `low_priority_sh`).
    executable(
        &bin.join("nice"),
        format!(
            "#!/bin/sh\nrm -f \"{}\"\n: > \"{}\"\nexit 1\n",
            sock_path.display(),
            logged_out.display()
        )
        .as_bytes(),
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("XDG_SESSION_ID", "54")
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
        "unpack failure after logout must restore and exit cleanly; log:\n{apply_log}"
    );
    assert_eq!(fs::read(&target).unwrap(), v1.as_bytes());
    assert!(
        !old_ran.exists(),
        "old build must NOT be started after logout; log:\n{apply_log}"
    );
    assert!(!dialog_marker.exists());
    assert!(
        stage.path().join("apply-interrupted").exists(),
        "unpack failure after logout must keep apply-interrupted; log:\n{apply_log}"
    );
    assert_eq!(FailedUpdate::from_rolled_back_stage(stage.path()), None);
}

#[test]
fn graphical_target_inactive_with_live_display_waits_only_once() {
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

    // graphical-session.target is active at startup snapshot, then inactive while display stays live.
    let sc_init = dir.path().join("sc-init");
    let sc_count = dir.path().join("sc-count");
    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        None,
        Some(&format!(
            "#!/bin/sh\nprintf 'x\\n' >> \"{}\"\nif [ ! -f \"{}\" ]; then : > \"{}\"; echo 'active'; else echo 'inactive'; fi\nexit 0\n",
            sc_count.display(),
            sc_init.display(),
            sc_init.display()
        )),
    );
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // session_ended_sh is called twice (before swap and after swap).
    // With had_graphical_target=0 reset after the first live wait, systemctl is
    // called only twice total (snapshot + first check), never on the second call.
    let script = apply_script()
        .replace("display_poll_sleep=0.5", "display_poll_sleep=0.1")
        .replace("display_ended_live_polls=10", "display_ended_live_polls=5");
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("XDG_SESSION_ID")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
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
        "update must commit when display stays live; log:\n{apply_log}"
    );
    assert_eq!(
        fs::read_to_string(&sc_count).unwrap().lines().count(),
        2,
        "systemctl must only be queried at snapshot and first live-wait, not on later session_ended_sh calls"
    );
}

#[test]
fn hanging_python3_probe_is_disabled_after_first_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let new_marker = dir.path().join("new-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let orig_bytes = fs::read(&target).unwrap();
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        format!("#!/bin/sh\n: > \"{}\"\nexit 101\n", new_marker.display()).as_bytes(),
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let bin = fake_bin_dir(dir.path(), &dialog_marker, None, None);
    let py_count = dir.path().join("py-count");
    executable(
        &bin.join("python3"),
        format!(
            "#!/bin/sh\nprintf 'x\\n' >> \"{}\"\nsleep 15\n",
            py_count.display()
        )
        .as_bytes(),
    );
    let path_env = path_without_systemd(&bin);

    let script = apply_script()
        .replace("display_poll_sleep=0.5", "display_poll_sleep=0.1")
        .replace("display_unknown_polls=20", "display_unknown_polls=6");
    let start = Instant::now();
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("XDG_SESSION_ID")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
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
    assert!(
        status.success() && fs::read(&target).unwrap() == orig_bytes,
        "hanging python3 with missing display must stop before swap; log:\n{apply_log}"
    );
    assert!(!new_marker.exists());
    assert_eq!(
        fs::read_to_string(&py_count).unwrap().lines().count(),
        1,
        "hanging python3 probe must be called only once and disabled after its first timeout"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "hanging python3 probe took {:?}, expected bounded (< 6s)",
        elapsed
    );
}

#[test]
fn stale_socket_without_python3_is_unreachable_while_live_listener_is_reachable() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();

    // Create a stale socket file: bind and drop listener without unlinking.
    let stale_sock = runtime_dir.join("wayland-stale");
    {
        let _listener = UnixListener::bind(&stale_sock).unwrap();
    }
    assert!(
        fs::symlink_metadata(&stale_sock).is_ok(),
        "control: stale socket node must remain on disk after listener closes"
    );

    // Positive control: a live listening socket on the same runtime_dir.
    let live_sock = runtime_dir.join("wayland-live");
    let _live_listener = UnixListener::bind(&live_sock).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let new_marker = dir.path().join("new-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let orig_bytes = fs::read(&target).unwrap();
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        format!("#!/bin/sh\n: > \"{}\"\nexit 0\n", new_marker.display()).as_bytes(),
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    let bin = fake_bin_dir(dir.path(), &dialog_marker, None, None);
    let path_env = path_without_systemd(&bin);
    // Remove python3 from PATH so display_reachable_sh uses its non-python3 fallback.
    let _ = fs::remove_file(bin.join("python3"));

    // 1. Stale socket without python3 must be detected as unreachable -> stop before swap.
    let script = apply_script()
        .replace("display_poll_sleep=0.5", "display_poll_sleep=0.05")
        .replace("display_unknown_polls=20", "display_unknown_polls=4");
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-stale")
        .env_remove("XDG_SESSION_ID")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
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
        status.success() && fs::read(&target).unwrap() == orig_bytes && !new_marker.exists(),
        "stale socket without python3 must stop before swap; log:\n{apply_log}"
    );

    // 2. Positive control: live listener without python3 must still count as reachable.
    let live_stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, live_stage.path().join("previous.AppImage")).unwrap();
    let live_new_marker = dir.path().join("live-new-ran");
    executable(
        &live_stage.path().join("new.AppImage"),
        format!(
            "#!/bin/sh\n: > \"{}\"\n: > \"{}\"\nexit 0\n",
            live_new_marker.display(),
            live_stage.path().join("started").display()
        )
        .as_bytes(),
    );
    let live_new_sha = sha(&live_stage.path().join("new.AppImage")).unwrap();
    let live_log = File::create(live_stage.path().join("apply.log")).unwrap();
    let live_status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-live")
        .env_remove("XDG_SESSION_ID")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
        .arg(&target)
        .arg(live_stage.path())
        .arg(&live_new_sha)
        .arg(&original_sha)
        .stdout(live_log.try_clone().unwrap())
        .stderr(live_log)
        .status()
        .unwrap();
    assert!(
        live_status.success() && live_new_marker.exists(),
        "live listener without python3 must remain reachable and complete update"
    );

    // 3. Doubt control: without python3 AND without awk, stale socket keeps today's
    // conservative answer (alive) so a missing tool never causes a false logout.
    let _ = fs::remove_file(bin.join("awk"));
    let doubt_target = dir.path().join("Okilum-doubt.AppImage");
    executable(&doubt_target, b"#!/bin/sh\nexit 0\n");
    let doubt_orig_sha = sha(&doubt_target).unwrap();
    let doubt_stage = stage_directory(&doubt_target).unwrap();
    fs::hard_link(&doubt_target, doubt_stage.path().join("previous.AppImage")).unwrap();
    let doubt_marker = dir.path().join("doubt-new-ran");
    executable(
        &doubt_stage.path().join("new.AppImage"),
        format!(
            "#!/bin/sh\n: > \"{}\"\n: > \"{}\"\nexit 0\n",
            doubt_marker.display(),
            doubt_stage.path().join("started").display()
        )
        .as_bytes(),
    );
    let doubt_new_sha = sha(&doubt_stage.path().join("new.AppImage")).unwrap();
    let doubt_log = File::create(doubt_stage.path().join("apply.log")).unwrap();
    let doubt_status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-stale")
        .env_remove("XDG_SESSION_ID")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
        .arg(&doubt_target)
        .arg(doubt_stage.path())
        .arg(&doubt_new_sha)
        .arg(&doubt_orig_sha)
        .stdout(doubt_log.try_clone().unwrap())
        .stderr(doubt_log)
        .status()
        .unwrap();
    assert!(
        doubt_status.success() && doubt_marker.exists(),
        "without python3 or awk, stale socket must fail open as alive"
    );
}

#[test]
fn slow_session_bus_respects_wall_clock_budget_during_display_wait() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("runtime");
    fs::create_dir(&runtime_dir).unwrap();

    let target = dir.path().join("Okilum.AppImage");
    let new_marker = dir.path().join("new-ran");
    let dialog_marker = dir.path().join("dialog-ran");
    executable(&target, b"#!/bin/sh\nexit 0\n");
    let orig_bytes = fs::read(&target).unwrap();
    let original_sha = sha(&target).unwrap();

    let stage = stage_directory(&target).unwrap();
    fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
    executable(
        &stage.path().join("new.AppImage"),
        format!("#!/bin/sh\n: > \"{}\"\nexit 0\n", new_marker.display()).as_bytes(),
    );
    let new_sha = sha(&stage.path().join("new.AppImage")).unwrap();

    // Fake systemctl: instant `active` on initial snapshot, then slow (0.35 s,
    // well below the 2 s timeout so it is not disabled) `active` on every poll.
    let sc_count = dir.path().join("sc-count");
    let sc_init = dir.path().join("sc-init");
    let bin = fake_bin_dir(
        dir.path(),
        &dialog_marker,
        None,
        Some(&format!(
            "#!/bin/sh\n\
             printf 'x\\n' >> \"{}\"\n\
             if [ ! -f \"{}\" ]; then\n\
                 : > \"{}\"\n\
                 echo active\n\
                 exit 0\n\
             fi\n\
             sleep 0.35\n\
             echo active\n\
             exit 0\n",
            sc_count.display(),
            sc_init.display(),
            sc_init.display(),
        )),
    );
    let path_env = path_without_systemd(&bin);

    // Budget = 12 * 0.1 s = 1.2 s. Counting 12 polls with a 0.35 s bus takes ~5.4 s;
    // a wall-clock budget stops near 1.2 s (well under 3 s).
    let script = apply_script()
        .replace("display_poll_sleep=0.5", "display_poll_sleep=0.1")
        .replace("display_active_polls=120", "display_active_polls=12");
    let start = Instant::now();
    let log = File::create(stage.path().join("apply.log")).unwrap();
    let status = Command::new("/bin/sh")
        .env("PATH", &path_env)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-missing")
        .env_remove("XDG_SESSION_ID")
        .env_remove("DISPLAY")
        .args(["-c", &script, "okilum-appimage-update", "2147483647"])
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
    assert!(
        status.success() && fs::read(&target).unwrap() == orig_bytes && !new_marker.exists(),
        "missing display with slow bus must stop before swap; log:\n{apply_log}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "slow session bus stretched 1.2s display wait to {elapsed:?}"
    );
}
