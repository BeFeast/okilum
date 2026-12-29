//! The refusal code each pre-swap failure hands to the relaunched app (#4235).
use super::*;

/// Records the environment of its launch, then quits like a user would.
const REPORTING_IMAGE: &[u8] = br#"#!/bin/sh
printf '%s|%s\n' "${OKILUM_APPIMAGE_UPDATE_REFUSED-unset}" "${OKILUM_APPIMAGE_ROLLED_BACK-unset}" > "$OUT/launched"
exit 0
"#;

/// The real error text of a full disk, from the real tool.
const FULL_DISK_DD: &[u8] =
    b"#!/bin/sh\nexec /usr/bin/dd if=/dev/zero of=/dev/full bs=4096 count=1\n";

fn foreign_state(root: &Path, _stage: &Path) {
    let state = apply_state_path(&root.join("Okilum.AppImage")).unwrap();
    fs::write(&state, b"foreign").unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o644)).unwrap();
}

fn missing_download(_root: &Path, stage: &Path) {
    fs::remove_file(stage.join("new.AppImage")).unwrap();
}

/// The same bytes under a new inode: still safe to start again.
fn same_file_replaced(root: &Path, _stage: &Path) {
    let copy = root.join("copy");
    executable(&copy, REPORTING_IMAGE);
    fs::rename(copy, root.join("Okilum.AppImage")).unwrap();
}

fn full_disk(root: &Path, _stage: &Path) {
    executable(&root.join("dd"), FULL_DISK_DD);
}

fn probe_files(stage: &Path) -> Vec<String> {
    fs::read_dir(stage)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("space-check"))
        .collect()
}

type Mutate = fn(&Path, &Path);

fn check_every_reason(script: &str) {
    let cases: [(&str, Mutate, Refusal, &str); 8] = [
        (
            "",
            tamper_staged_image,
            Refusal::DownloadDamaged,
            "Staged AppImage checksum mismatch",
        ),
        (
            "",
            missing_download,
            Refusal::DownloadDamaged,
            "Staged AppImage missing",
        ),
        (
            "",
            foreign_state,
            Refusal::UnsafeFiles,
            "Unsafe apply state",
        ),
        (
            "",
            same_file_replaced,
            Refusal::InstalledUnverified,
            "Original changed",
        ),
        (
            "state-sync",
            |_, _| {},
            Refusal::WriteFailed,
            "Could not write apply state",
        ),
        (
            "mv",
            |_, _| {},
            Refusal::WriteFailed,
            "Could not replace AppImage",
        ),
        (
            "state-sync",
            full_disk,
            Refusal::DiskFull,
            "No free disk space. Could not write apply state",
        ),
        (
            "mv",
            full_disk,
            Refusal::DiskFull,
            "No free disk space. Could not replace AppImage",
        ),
    ];
    for (fault, mutate, refusal, reason) in cases {
        let (dir, stage) = apply_pre_swap_refusal_with(script, REPORTING_IMAGE, fault, mutate);
        let launched = fs::read_to_string(dir.path().join("launched")).unwrap();
        assert_eq!(launched, format!("{}|unset\n", refusal.code()), "{reason}");
        assert!(!dir.path().join("dialog").exists(), "{reason}");
        assert_eq!(probe_files(&stage), Vec::<String>::new(), "{reason}");
        for log in [stage.join("apply.log"), dir.path().join("journal")] {
            let text = fs::read_to_string(&log).unwrap();
            assert!(text.contains(reason), "{reason:?} missing: {text}");
            assert_eq!(
                text.contains("No free disk space"),
                refusal == Refusal::DiskFull,
                "{text}"
            );
        }
    }
}

#[test]
fn every_pre_swap_refusal_passes_its_code_to_the_relaunched_app() {
    check_every_reason(crate::apply_script());
}

/// `/bin/sh` is bash on some build hosts and dash on Debian and Ubuntu.
#[test]
fn every_pre_swap_refusal_passes_its_code_under_dash() {
    if !Path::new("/usr/bin/dash").exists() {
        eprintln!("SKIPPED: no dash on this host");
        return;
    }
    let script = shell_words::quote(crate::apply_script()).into_owned();
    check_every_reason(&format!("exec /usr/bin/dash -c {script} \"$0\" \"$@\""));
}

/// Whatever already has the probe's name is neither written, waited for nor
/// removed, and the installed version still starts.
#[test]
fn the_disk_probe_does_not_follow_an_existing_link() {
    let link: Mutate = |root, stage| {
        fs::write(root.join("victim"), b"precious").unwrap();
        symlink(root.join("victim"), stage.join("space-check")).unwrap();
    };
    let (dir, stage) =
        apply_pre_swap_refusal_with(crate::apply_script(), REPORTING_IMAGE, "mv", link);
    assert_eq!(fs::read(dir.path().join("victim")).unwrap(), b"precious");
    assert!(stage.join("space-check").is_symlink());
    let launched = fs::read_to_string(dir.path().join("launched")).unwrap();
    assert_eq!(launched, "write-failed|unset\n");
}

#[test]
fn the_disk_probe_does_not_wait_for_an_existing_fifo() {
    let fifo: Mutate = |_root, stage| {
        let path = stage.join("space-check");
        let made = Command::new("mkfifo").arg(&path).status().unwrap();
        assert!(made.success());
        // Frees a helper that does open it, so a failure is not a hung test.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(8));
            let reader = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path);
            std::thread::sleep(Duration::from_secs(2));
            drop(reader);
        });
    };
    let started = Instant::now();
    let (dir, stage) =
        apply_pre_swap_refusal_with(crate::apply_script(), REPORTING_IMAGE, "mv", fifo);
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "the helper waited on the FIFO"
    );
    assert_eq!(probe_files(&stage), ["space-check"]);
    let launched = fs::read_to_string(dir.path().join("launched")).unwrap();
    assert_eq!(launched, "write-failed|unset\n");
}

/// The managed handoff passes the refusal on; a restoration replaces it.
#[test]
fn the_managed_handoff_forwards_only_a_refusal() {
    let sent = |stage, refused| {
        handoff_command(Path::new("/x/Okilum.AppImage"), &[], stage, refused)
            .get_envs()
            .find(|(name, _)| *name == UPDATE_REFUSED_ENV)
            .and_then(|(_, value)| value.map(|value| value.to_owned()))
    };
    let refused = Some(Refusal::DiskFull);
    assert_eq!(sent(None, refused), Some("disk-full".into()));
    assert_eq!(sent(None, None), None);
    assert_eq!(sent(Some(Path::new("/stage")), refused), None);
}

/// An exit no refusal names still reaches the app, as an unexpected problem.
#[test]
fn an_unnamed_exit_before_the_swap_is_an_unexpected_refusal() {
    let script = crate::apply_script().replace(
        "write_state applying 0 0 ||",
        "false\nwrite_state applying 0 0 ||",
    );
    assert_ne!(script, crate::apply_script());
    let (dir, _stage) = apply_pre_swap_refusal_with(&script, REPORTING_IMAGE, "", |_, _| {});
    assert_eq!(
        fs::read_to_string(dir.path().join("launched")).unwrap(),
        format!("{}|unset\n", Refusal::Unexpected.code())
    );
}

/// Refused twice, then installed, then rolled back; armed by an app that still
/// has an earlier refusal in its environment.
#[test]
fn a_refusal_is_reported_each_time_and_never_after_a_later_update() {
    use std::os::fd::AsRawFd;
    const TEST: &str = "recovery::tests::refusal_tests::a_refusal_is_reported_each_time_and_never_after_a_later_update";
    const CASE: &str = "OKILUM_TEST_REFUSED_CASE";
    if std::env::var_os(CASE).is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([TEST, "--exact", "--nocapture"])
            .env(CASE, "1")
            .env(UPDATE_REFUSED_ENV, "disk-full")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("test result: ok. 1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let target = root.join("Okilum.AppImage");
    let image = |name: &str, after: &str| {
        format!(
            "#!/bin/sh\nprintf '{name}|%s|%s\\n' \"${{{UPDATE_REFUSED_ENV}-unset}}\" \"${{{ROLLED_BACK_ENV}-unset}}\" > \"$OUT/seen\"\n{after}\n"
        )
    };
    let confirm = "touch \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"";
    executable(&target, image("v1", "exit 0").as_bytes());
    let apply = |payload: String, tamper: bool| {
        let stage = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        let new = stage.join("new.AppImage");
        executable(&new, payload.as_bytes());
        let new_sha = crate::sha(&new).unwrap();
        if tamper {
            fs::write(&new, b"tampered").unwrap();
        }
        let lock = crate::update_lock(&target).unwrap();
        let log = File::create(stage.join("apply.log")).unwrap();
        let mut command = crate::helper_command(crate::apply_script());
        command
            .env("OUT", root)
            .arg("2147483647")
            .arg(&target)
            .arg(&stage)
            .arg(new_sha)
            .arg(crate::sha(&target).unwrap())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        let (mut helper, _) = crate::start_helper(command, lock.as_raw_fd(), false).unwrap();
        drop(lock);
        helper.wait().unwrap();
        (stage, fs::read_to_string(root.join("seen")).unwrap())
    };
    for _ in 0..2 {
        assert_eq!(
            apply(image("v2", confirm), true).1,
            "v1|download-damaged|unset\n"
        );
    }
    assert_eq!(apply(image("v2", confirm), false).1, "v2|unset|unset\n");
    let (stage, seen) = apply(image("v3", "exit 42"), false);
    assert_eq!(seen, format!("v2|unset|{}\n", stage.display()));
}

/// APPLY as `old`, the process to wait for, armed it. With short limits.
fn apply_script_for(old: &str) -> String {
    let mut script = crate::apply_script().to_owned();
    for (real, short) in [
        ("close_limit=120", "close_limit=1"),
        ("close_give_up=3600", "close_give_up=6"),
    ] {
        assert_eq!(script.matches(real).count(), 1, "{real}");
        script = script.replace(real, short);
    }
    format!("shift; set -- {old} \"$@\"\n{script}")
}

/// A save keeps the old process alive beyond the limit (#4258). The installed
/// version starts once, unchanged, and only after that process has gone.
#[test]
fn a_close_beyond_the_limit_refuses_the_update_but_starts_okilum_again() {
    let mut old = Command::new("sleep").arg("3").spawn().unwrap();
    let script = apply_script_for(&process_identity(old.id()));
    let started = Instant::now();
    let (dir, stage) = apply_pre_swap_refusal_with(&script, STARTS_IMAGE, "", |_, _| {});
    assert!(started.elapsed() >= Duration::from_secs(2));
    // The helper waited for it: nothing else has.
    assert!(old.try_wait().unwrap().is_some());
    let launched = fs::read_to_string(dir.path().join("launched")).unwrap();
    assert_eq!(launched, "slow-close|path with spaces\n");
    let target = dir.path().join("Okilum.AppImage");
    assert_eq!(fs::read(&target).unwrap(), STARTS_IMAGE);
    assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
    assert!(!dir.path().join("dialog").exists());
    let log = fs::read_to_string(stage.join("apply.log")).unwrap();
    assert!(log.contains("Shutdown timed out"), "{log}");
}

const STARTS_IMAGE: &[u8] = br#"#!/bin/sh
printf '%s|%s\n' "${OKILUM_APPIMAGE_UPDATE_REFUSED-unset}" "$2" >> "$OUT/launched"
exit 0
"#;

/// Another process has the old one's PID before the helper looks for the first
/// time. The helper goes on at once instead of waiting for that process.
#[test]
fn a_pid_reused_before_the_first_look_is_not_waited_for() {
    let mut other = Command::new("sleep").arg("60").spawn().unwrap();
    let identity = process_identity(other.id());
    let (pid, start) = identity.split_once(':').unwrap();
    let old = format!("{pid}:{}", start.parse::<u64>().unwrap() - 1);
    let started = Instant::now();
    let (dir, stage) = apply_pre_swap_refusal_with(
        &apply_script_for(&old),
        STARTS_IMAGE,
        "",
        tamper_staged_image,
    );
    let elapsed = started.elapsed();
    let alive = other.try_wait().unwrap().is_none();
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(alive, "control: the other process ran all the time");
    let launched = fs::read_to_string(dir.path().join("launched")).unwrap();
    // The check that follows the wait, not the refusal for a slow close.
    assert_eq!(launched, "download-damaged|path with spaces\n");
    let log = fs::read_to_string(stage.join("apply.log")).unwrap();
    assert!(!log.contains("Shutdown timed out"), "{elapsed:?}: {log}");
}

/// The user quit within the watch and the quit limit ended a stuck teardown
/// (#4257). Any other status still shows the dialog, see
/// `apply_pre_swap_late_relaunch_exit_shows_dialog_promptly`.
#[test]
fn a_forced_quit_during_the_watch_is_logged_without_a_dialog() {
    let watchdog = include_str!("../../../../okilum-shell-kit/src/quit_watchdog.rs");
    assert!(watchdog.contains("pub const FORCED_EXIT: i32 = 124;"));
    assert!(crate::apply_script().contains("\nforced_exit=124\n"));
    let (dir, stage) =
        apply_pre_swap_refusal(b"#!/bin/sh\nsleep 1\nexit 124\n", "", tamper_staged_image);
    assert!(!dir.path().join("dialog").exists());
    let log = fs::read_to_string(stage.join("apply.log")).unwrap();
    assert!(log.contains("quit limit ended it (status 124)"), "{log}");
}

/// A process can end between the signal check and the look into /proc (#4445).
/// It counts as gone; one that runs while /proc says nothing counts as alive.
/// Both looks are stand-ins, so the moment is always the same.
#[test]
fn a_process_that_ends_between_the_two_looks_is_not_alive() {
    let look = |during: &str| {
        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            "{}\nkill() {{ test ! -e \"$GONE\"; }}\n\
             proc_stat_info() {{ {during} return 1; }}\n\
             if child_alive 4445 0; then echo alive; else echo gone; fi\n",
            crate::posix_recovery_helpers!()
        );
        let output = Command::new("/bin/sh")
            .args(["-c", &script])
            .env("GONE", dir.path().join("gone"))
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(look(""), "alive\n", "control: it runs all the time");
    assert_eq!(look(": > \"$GONE\";"), "gone\n");
}
