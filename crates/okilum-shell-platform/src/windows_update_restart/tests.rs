use super::*;

/// The process that chose Restart now, as Update.exe's `WaitPid` names it.
const ARMING: u32 = 4242;
const NOW: u64 = 1_800_000_000;
/// The id Restart now passed in the relaunch's arguments.
const ATTEMPT: &str = "attempt1";
/// Normalized install identity for the installed copy under test.
const INSTALL: &str = "install-a";

/// Lines as Velopack 1.2.161's Update.exe writes them: `[update:<pid>]`
/// prefix, banner, `Command: Apply` and `Wait: WaitPid(..)` first.
fn session(updater: u32, waited: u32, body: &[&str]) -> String {
    let mut text = String::new();
    for line in [
        format!("[ INFO] {BANNER} (1.2.161)"),
        "[ INFO] Command: Apply".to_owned(),
        format!("[ INFO]     Wait: WaitPid({waited})"),
    ]
    .iter()
    .map(String::as_str)
    .chain(body.iter().copied())
    {
        text.push_str(&format!("[update:{updater}] [09:00:01] {line}\n"));
    }
    text
}

const FINAL_ERROR: &str = "[ERROR] An error has occurred: Error applying package: Unable to start the update, because one or more running processes prevented it. Try again later, or if the issue persists, restart your computer.";
const RETRY: &str = r#"[ WARN] Retrying operation in 1000ms... (error was: Os { code: 32, kind: Uncategorized, message: "The process cannot access the file because it is being used by another process." })"#;
/// `{:?}` of a path doubles every backslash.
const DEBUG_PATH: &str = r#"[ WARN] Failed to remove temp dir "C:\\Users\\Someone\\AppData\\Local\\Example.App\\packages\\VelopackTemp\\x" after 3ms: denied"#;
/// Unquoted, outside %LOCALAPPDATA%.
const PROFILE_PATH: &str =
    r"[ WARN] Deleting package D:\Profiles\someone\Downloads\pkg.nupkg to prevent update loop";
const UNC_PATH: &str = r#"[ERROR] Hook failed for "\\fileserver\homes\someone\app.exe": denied"#;
const SLASH_PATH: &str = r#"[ WARN] Skipping 'C:/Users/Someone/Desktop/Okilum.lnk': missing"#;
/// Apostrophe and backtick are valid in Windows names.
const APOSTROPHE_PATH: &str = r#"[ WARN] Failed to remove temp dir "C:\\Users\\Fi'xture\\AppData\\Local\\x" after 1ms: denied"#;
const BACKTICK_PATH: &str = r"[ERROR] Hook failed: C:/Users/Back`tick/AppData/Local/x.exe: denied";

struct Fixture {
    _dir: tempfile::TempDir,
    state: PathBuf,
    log: PathBuf,
}

fn fixture(before_restart: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let log = dir.path().join("velopack_Example.App.log");
    std::fs::write(&log, before_restart).unwrap();
    Fixture {
        _dir: dir,
        state,
        log,
    }
}

fn arm_with(f: &Fixture, attempt: &str, armed_at: u64) {
    prepare_at(
        &f.state,
        "0.1.1",
        "0.1.2",
        ARMING,
        attempt,
        INSTALL,
        armed_at,
        Some(&f.log),
    )
    .unwrap()
    .finish(Ok::<(), ()>(()))
    .unwrap();
}

fn arm_at(f: &Fixture, armed_at: u64) {
    arm_with(f, ATTEMPT, armed_at);
}

fn published(f: &Fixture, attempt: &str) -> bool {
    record_path(&f.state, attempt).unwrap().exists()
}

fn arm(f: &Fixture) {
    arm_at(f, NOW);
}

fn append(log: &Path, text: &str) {
    let mut all = std::fs::read(log).unwrap_or_default();
    all.extend_from_slice(text.as_bytes());
    std::fs::write(log, all).unwrap();
}

fn take_waiting(f: &Fixture, running: &str, wait: &mut dyn FnMut()) -> Option<Outcome> {
    take_at(
        &f.state,
        (Some(ATTEMPT), running, Some(INSTALL)),
        &|| NOW + 20,
        &|| false,
        Some(&f.log),
        wait,
    )
}

fn take_as(f: &Fixture, attempt: Option<&str>) -> Option<Outcome> {
    let wait = &mut || ();
    take_at(
        &f.state,
        (attempt, "0.1.1", Some(INSTALL)),
        &|| NOW + 20,
        &|| false,
        Some(&f.log),
        wait,
    )
}

fn take(f: &Fixture, running: &str) -> Option<Outcome> {
    take_waiting(f, running, &mut || {
        panic!("a complete session needs no wait")
    })
}

fn lines(outcome: &Outcome) -> &[String] {
    match outcome {
        Outcome::NotInstalled {
            log: Some(lines), ..
        } => lines,
        other => panic!("expected NotInstalled with lines, got {other:?}"),
    }
}

#[test]
fn not_installed_reports_only_this_attempts_path_free_lines() {
    // Before Restart now: an older failure, also for this process id.
    let f = fixture(&session(
        1,
        ARMING,
        &["[ERROR] An error has occurred: older failure"],
    ));
    arm(&f);
    let long = format!(
        r#"[ WARN] {} "C:\\Users\\Someone\\AppData\\Local\\Example.App\\current" busy"#,
        "x".repeat(LINE_CHARS - 40)
    );
    let mut ours = session(
        4100,
        ARMING,
        &[
            RETRY,
            DEBUG_PATH,
            PROFILE_PATH,
            UNC_PATH,
            SLASH_PATH,
            APOSTROPHE_PATH,
            BACKTICK_PATH,
            &long,
            FINAL_ERROR,
        ],
    );
    // Another updater writing at the same time, inside our session.
    let other = "[update:5000] [09:00:02] [ERROR] interleaved other updater\n";
    let middle = ours.find(DEBUG_PATH).unwrap();
    ours.insert_str(middle - "[update:4100] [09:00:01] ".len(), other);
    append(&f.log, &session(77, 999, &["[ERROR] other app's apply"]));
    append(&f.log, &ours);
    // A later helper session that is not an apply for this process.
    append(
        &f.log,
        &format!(
            "[update:6000] [09:05:00] [ INFO] {BANNER}\n[update:6000] [09:05:00] [ERROR] later helper\n"
        ),
    );

    let outcome = take(&f, "0.1.1").unwrap();
    let kept = lines(&outcome);
    assert_eq!(kept.len(), 9, "{kept:#?}");
    assert!(kept[0].contains("used by another process"));
    assert!(kept[8].contains("Unable to start the update"));
    let diagnostic = outcome.diagnostic();
    for foreign in ["older failure", "other app", "interleaved", "later helper"] {
        assert!(!diagnostic.contains(foreign), "{foreign}: {diagnostic}");
    }
    let private = [
        "Someone",
        "someone",
        "fileserver",
        "Profiles",
        "Users",
        "xture",
        "tick",
        "AppData",
        ":\\",
        ":/",
    ];
    for private in private {
        assert!(!diagnostic.contains(private), "{private}: {diagnostic}");
    }
    // The long line's marker is itself cut; the cut leaves no path text.
    assert!(diagnostic.matches(PATH).count() >= 4, "{diagnostic}");
    assert!(kept.iter().all(|line| line.chars().count() <= LINE_CHARS));
    let message = outcome.message().unwrap();
    assert!(message.contains("0.1.2 was not installed"), "{message}");
    assert!(message.contains("in use"), "{message}");
    assert_eq!(outcome.name(), "not_installed");
}

#[test]
fn every_path_form_is_replaced_before_shortening() {
    assert_eq!(
        sanitize(r#"dir "C:\\Users\\A B\\x" after"#),
        r#"dir "<path>" after"#
    );
    assert_eq!(sanitize(r"at D:\x\y z and more"), "at <path>");
    assert_eq!(sanitize(r"\\?\C:\x"), PATH);
    // Outside a Debug string a path hides the rest of the line.
    assert_eq!(sanitize("'c:/x/y' ok"), "'<path>");
    assert_eq!(
        sanitize(r#"in "C:\\a\\Fi'xture\\b`c\\\"q\" d\\e" then"#),
        r#"in "<path>" then"#
    );
    assert_eq!(sanitize("at C:/x/a`b/y' more"), "at <path>");
    assert_eq!(
        sanitize("code: 32, ratio 3:2 ABC:\\"),
        "code: 32, ratio 3:2 ABC:\\"
    );
    // A path starting just before the cut leaves no drive or folder text.
    // Shortening first would keep `C:\U` at characters 396..400.
    let line = format!("[ WARN] {}C:\\Users\\Someone", "x ".repeat(194));
    let kept = excerpt_line(&line);
    assert!(kept.chars().count() <= LINE_CHARS);
    assert!(!kept.contains("C:") && !kept.contains("Some"), "{kept}");
}

#[test]
fn relaunch_before_the_final_error_waits_for_it() {
    let f = fixture("");
    arm(&f);
    append(&f.log, &session(4100, ARMING, &[RETRY]));
    let mut waits = 0;
    let outcome = take_waiting(&f, "0.1.1", &mut || {
        waits += 1;
        append(&f.log, &format!("[update:4100] [09:00:13] {FINAL_ERROR}\n"));
    })
    .unwrap();
    assert_eq!(waits, 1);
    assert!(lines(&outcome)
        .last()
        .unwrap()
        .contains("Unable to start the update"));
}

#[test]
fn a_session_without_its_final_line_stops_after_bounded_waits() {
    let f = fixture("");
    arm(&f);
    append(&f.log, &session(4100, ARMING, &[RETRY]));
    let mut waits = 0;
    let outcome = take_waiting(&f, "0.1.1", &mut || waits += 1).unwrap();
    assert_eq!(waits, FLUSH_TRIES - 1);
    assert_eq!(lines(&outcome).len(), 1);
}

#[test]
fn an_uncorrelated_log_attaches_nothing() {
    let f = fixture("");
    arm(&f);
    append(&f.log, &session(77, 999, &[FINAL_ERROR]));
    let outcome = take_waiting(&f, "0.1.1", &mut || ()).unwrap();
    assert!(matches!(
        outcome,
        Outcome::NotInstalled {
            log: None,
            in_use: false,
            ..
        }
    ));
    assert!(outcome.diagnostic().contains("was not found"));
    assert!(outcome.message().unwrap().contains("restart Windows"));
}

#[test]
fn rotated_missing_and_utf16_logs_attach_nothing() {
    let f = fixture(&"x".repeat(4096));
    arm(&f);
    // Rotated: shorter than at arming, even though it holds a matching session.
    std::fs::write(&f.log, session(4100, ARMING, &[FINAL_ERROR])).unwrap();
    let outcome = take_waiting(&f, "0.1.1", &mut || ()).unwrap();
    assert!(matches!(outcome, Outcome::NotInstalled { log: None, .. }));

    let f = fixture("");
    arm(&f);
    let wide: Vec<u8> = session(4100, ARMING, &[FINAL_ERROR])
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(&f.log, wide).unwrap();
    let outcome = take_waiting(&f, "0.1.1", &mut || ()).unwrap();
    assert!(matches!(outcome, Outcome::NotInstalled { log: None, .. }));

    let f = fixture("");
    arm(&f);
    std::fs::remove_file(&f.log).unwrap();
    let outcome = take_waiting(&f, "0.1.1", &mut || ()).unwrap();
    assert!(matches!(outcome, Outcome::NotInstalled { log: None, .. }));
}

#[test]
fn the_log_read_is_capped() {
    let f = fixture("before\n");
    std::fs::write(
        &f.log,
        format!("before\n{}", "y".repeat(4 * READ_CAP as usize)),
    )
    .unwrap();
    let text = read_since(&f.log, 7).unwrap();
    assert_eq!(text.len() as u64, READ_CAP);
    assert!(text.starts_with('y'));
    assert_eq!(read_since(&f.log, 1 << 40), None);
}

#[test]
fn concurrent_starts_claim_the_record_once() {
    let f = fixture("");
    arm(&f);
    append(&f.log, &session(4100, ARMING, &[FINAL_ERROR]));
    let reports: Vec<bool> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| take(&f, "0.1.1").is_some()))
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    assert_eq!(reports.iter().filter(|reported| **reported).count(), 1);
    assert_eq!(take(&f, "0.1.1"), None);
    assert_eq!(
        std::fs::read_dir(&f.state).unwrap().count(),
        0,
        "no leftovers"
    );
}

#[test]
fn expired_and_future_records_do_not_report() {
    for armed_at in [NOW - LIFETIME.as_secs() - 60, NOW + 3600] {
        let f = fixture("");
        arm_at(&f, armed_at);
        let outcome = take(&f, "0.1.1").unwrap();
        assert_eq!(outcome.name(), "expired");
        assert_eq!(outcome.message(), None);
    }
}

#[test]
fn only_a_started_updater_publishes_the_record() {
    let f = fixture("");
    let failed = prepare_at(
        &f.state,
        "0.1.1",
        "0.1.2",
        ARMING,
        ATTEMPT,
        INSTALL,
        NOW,
        Some(&f.log),
    );
    let failed = failed.unwrap();
    assert_eq!(
        failed.finish(Err::<(), _>("spawn failed")),
        Err("spawn failed")
    );
    assert_eq!(take(&f, "0.1.1"), None);
    assert_eq!(std::fs::read_dir(&f.state).unwrap().count(), 0);

    // A process that ended before Update.exe started leaves only a temporary
    // file: nothing is reported, and a later arming sweeps it once stale.
    let crashed = prepare_at(
        &f.state,
        "0.1.1",
        "0.1.2",
        ARMING,
        ATTEMPT,
        INSTALL,
        NOW,
        Some(&f.log),
    );
    let crashed = crashed.unwrap();
    std::mem::forget(crashed);
    assert_eq!(take(&f, "0.1.1"), None);
    assert_eq!(std::fs::read_dir(&f.state).unwrap().count(), 1);
    sweep(&f.state, now() + LIFETIME.as_secs() + 60);
    assert_eq!(std::fs::read_dir(&f.state).unwrap().count(), 0);
}

#[test]
fn installed_unrelated_and_foreign_records_show_nothing() {
    let f = fixture("");
    arm(&f);
    let outcome = take(&f, "0.1.2").unwrap();
    assert_eq!(outcome, Outcome::Installed { to: "0.1.2".into() });
    assert_eq!(outcome.message(), None);
    arm(&f);
    assert_eq!(take(&f, "0.1.9").unwrap().name(), "unrelated");
    let foreign = record_path(&f.state, ATTEMPT).unwrap();
    std::fs::write(&foreign, "okilum-update-restart 1\nfrom=0.1.1\n").unwrap();
    assert_eq!(take(&f, "0.1.1"), None);
    assert!(!foreign.exists(), "a foreign record is consumed");
}

#[test]
fn report_logs_every_outcome_and_shows_only_a_failed_install() {
    let f = fixture("");
    let mut logged = Vec::new();
    let mut shown = Vec::new();
    let mut returned = Vec::new();
    for running in ["0.1.2", "0.1.1", "0.1.1"] {
        arm(&f);
        append(
            &f.log,
            &session(4100 + logged.len() as u32, ARMING, &[FINAL_ERROR]),
        );
        let outcome_message = report_with(
            &f.state,
            (Some(ATTEMPT), running, Some(INSTALL)),
            &|| NOW + 20,
            &|| false,
            Some(&f.log),
            &mut || (),
            |name, text| logged.push((name.to_owned(), text.to_owned())),
            |message| shown.push(message),
        );
        returned.push(outcome_message);
    }
    let names: Vec<_> = logged.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["installed", "not_installed", "not_installed"]);
    assert_eq!(shown.len(), 2);
    assert_eq!(returned[0], None);
    assert_eq!(returned[1].as_deref(), Some(shown[0].as_str()));
    assert_eq!(returned[2].as_deref(), Some(shown[1].as_str()));
    assert!(
        shown[0].contains("Okilum 0.1.1 started again"),
        "{}",
        shown[0]
    );
    assert_eq!(
        report_with(
            &f.state,
            (Some(ATTEMPT), "0.1.1", Some(INSTALL)),
            &|| NOW,
            &|| false,
            None,
            &mut || (),
            |_, _| panic!(),
            |_| panic!(),
        ),
        None
    );
}

#[test]
fn only_the_matching_relaunch_claims_a_live_record() {
    let f = fixture("");
    arm(&f);
    append(&f.log, &session(4100, ARMING, &[FINAL_ERROR]));
    // Opened by hand while Velopack still retries, or with another id.
    assert_eq!(take_as(&f, None), None);
    assert_eq!(take_as(&f, Some("attempt0")), None);
    assert!(published(&f, ATTEMPT), "the live record stays published");
    // Velopack's relaunch carries the id: one report, then nothing.
    assert_eq!(take_as(&f, Some(ATTEMPT)).unwrap().name(), "not_installed");
    assert_eq!(take_as(&f, Some(ATTEMPT)), None);
}

#[test]
fn any_launch_removes_an_expired_record() {
    let f = fixture("");
    arm_at(&f, NOW - LIFETIME.as_secs() - 60);
    assert_eq!(take_as(&f, None).unwrap().name(), "expired");
    assert!(!published(&f, ATTEMPT));
}

#[test]
fn removing_an_expired_attempt_never_touches_a_fresh_one() {
    let f = fixture("");
    arm_with(&f, "old", NOW - LIFETIME.as_secs() - 60);
    // A newer Restart now published while the old record was still there.
    arm_with(&f, "new", NOW);
    append(&f.log, &session(4100, ARMING, &[FINAL_ERROR]));
    assert_eq!(take_as(&f, None).unwrap().name(), "expired");
    assert!(!published(&f, "old"));
    assert!(published(&f, "new"), "the fresh attempt is intact");
    // The old relaunch, arriving late, finds nothing; the new one reports.
    assert_eq!(take_as(&f, Some("old")), None);
    assert_eq!(take_as(&f, Some("new")).unwrap().name(), "not_installed");
    assert_eq!(take_as(&f, Some("new")), None);
}

#[test]
fn cleanup_never_removes_an_attempt_published_while_it_scans() {
    let f = fixture("");
    append(&f.log, &session(4100, ARMING, &[FINAL_ERROR]));
    // Cleanup sampled the clock at NOW; Restart now publishes 61 s later,
    // before the scan reads the file.
    arm_with(&f, "fresh", NOW + 61);
    let samples = std::cell::Cell::new(0);
    let clock = || {
        samples.set(samples.get() + 1);
        if samples.get() == 1 {
            NOW
        } else {
            NOW + 61
        }
    };
    let wait = &mut || ();
    assert_eq!(
        take_at(
            &f.state,
            (None, "0.1.1", Some(INSTALL)),
            &clock,
            &|| false,
            Some(&f.log),
            wait
        ),
        None
    );
    // Even a stale sample never deletes a record from its future.
    assert_eq!(
        take_at(
            &f.state,
            (None, "0.1.1", Some(INSTALL)),
            &|| NOW,
            &|| false,
            Some(&f.log),
            wait
        ),
        None
    );
    assert!(published(&f, "fresh"));
    let launch = (Some("fresh"), "0.1.1", Some(INSTALL));
    let outcome = take_at(
        &f.state,
        launch,
        &|| NOW + 70,
        &|| false,
        Some(&f.log),
        wait,
    )
    .unwrap();
    assert_eq!(outcome.name(), "not_installed");
    assert_eq!(
        take_at(
            &f.state,
            launch,
            &|| NOW + 70,
            &|| false,
            Some(&f.log),
            wait
        ),
        None
    );
}

#[test]
fn the_restart_arguments_name_the_published_record() {
    let f = fixture("");
    let pending = prepare(&f.state, "0.1.1", "0.1.2", "Example.App", INSTALL).unwrap();
    let [option, attempt] = pending.arguments();
    assert_eq!(option, ATTEMPT_ARGUMENT);
    let attempt = attempt.into_string().unwrap();
    pending.finish(Ok::<(), ()>(())).unwrap();
    assert!(published(&f, &attempt));
    let wait = &mut || ();
    let launch = (Some(attempt.as_str()), "0.1.2", Some(INSTALL));
    let outcome = take_at(&f.state, launch, &now, &|| false, None, wait).unwrap();
    assert_eq!(outcome.name(), "installed");
    // Ids that could name another file are refused.
    for bad in ["", "../x", "a-b", "a.b", &"a".repeat(65)] {
        assert_eq!(record_path(&f.state, bad), None, "{bad}");
        assert_eq!(take_as(&f, Some(bad)), None);
    }
}

#[test]
fn velopack_log_matches_update_exe_naming() {
    assert_eq!(
        velopack_log(Path::new("L"), "Example.App"),
        Path::new("L")
            .join("velopack")
            .join("velopack_Example.App.log")
    );
}

#[test]
fn manual_relaunch_after_grace_reports_elevation_failure_once_with_reinstall_guidance() {
    const ACCESS_DENIED: &str = r#"[ERROR] An error has occurred: Error applying package: Os { code: 5, kind: PermissionDenied, message: "Access is denied." }"#;
    let f = fixture("");
    arm(&f);
    append(&f.log, &session(4100, ARMING, &[ACCESS_DENIED]));
    let wait = &mut || ();
    // Update.exe exited without relaunching Okilum; user opens Okilum manually
    // after the relaunch grace window.
    let outcome = take_at(
        &f.state,
        (None, "0.1.1", Some(INSTALL)),
        &|| NOW + 90,
        &|| false,
        Some(&f.log),
        wait,
    )
    .expect("manual launch after grace should report failed update");
    assert_eq!(outcome.name(), "not_installed");
    let message = outcome
        .message()
        .expect("failed update must surface a message");
    assert!(message.contains("0.1.2 was not installed"), "{message}");
    assert!(
        message.to_ascii_lowercase().contains("permission"),
        "{message}"
    );
    assert!(
        message.to_ascii_lowercase().contains("reinstall okilum"),
        "{message}"
    );
    assert!(!published(&f, ATTEMPT), "attempt must be consumed");
    // A third launch is clean and does not repeat the error.
    assert_eq!(
        take_at(
            &f.state,
            (None, "0.1.1", Some(INSTALL)),
            &|| NOW + 120,
            &|| false,
            Some(&f.log),
            wait
        ),
        None
    );
}

#[test]
fn unreadable_helper_after_grace_keeps_the_report_for_the_installer() {
    let f = fixture("");
    arm(&f);
    let probed = std::cell::Cell::new(false);
    let running = || {
        reporting_helper_running(Some(&f.state), |root, allow_unknown| {
            probed.set(true);
            helper_matches(root, None, allow_unknown)
        })
    };
    let outcome = take_at(
        &f.state,
        (None, "0.1.1", Some(INSTALL)),
        &|| NOW + 61,
        &running,
        None,
        &mut || (),
    );
    assert!(probed.get());
    assert_eq!(outcome, None);
    assert!(published(&f, ATTEMPT));
}

#[test]
fn still_running_helper_after_grace_preserves_record_until_helper_exits() {
    let f = fixture("");
    arm(&f);
    append(&f.log, &session(4100, ARMING, &[FINAL_ERROR]));
    let wait = &mut || ();
    // Even past RELAUNCH_GRACE (e.g. an elevated apply waiting up to 10 min),
    // a still-running Update.exe helper must preserve the record.
    assert_eq!(
        take_at(
            &f.state,
            (None, "0.1.1", Some(INSTALL)),
            &|| NOW + 90,
            &|| true,
            Some(&f.log),
            wait,
        ),
        None
    );
    assert!(
        published(&f, ATTEMPT),
        "record must stay published while Update.exe is still running"
    );
    // Once Update.exe has exited without a tagged relaunch, the manual launch
    // reconciles and reports the failure once.
    let outcome = take_at(
        &f.state,
        (None, "0.1.1", Some(INSTALL)),
        &|| NOW + 120,
        &|| false,
        Some(&f.log),
        wait,
    )
    .expect("exited helper past grace should report NotInstalled");
    assert_eq!(outcome.name(), "not_installed");
    assert!(!published(&f, ATTEMPT));
}

#[test]
fn portable_or_other_install_launch_never_claims_live_record() {
    let f = fixture("");
    arm(&f);
    append(&f.log, &session(4100, ARMING, &[FINAL_ERROR]));
    let wait = &mut || ();
    // Portable ZIP (no install id) with a different or same version must never
    // claim or delete the installed copy's live record, during or after grace.
    for (running, time) in [("0.1.9", NOW + 20), ("0.1.1", NOW + 90)] {
        assert_eq!(
            take_at(
                &f.state,
                (None, running, None),
                &|| time,
                &|| false,
                Some(&f.log),
                wait,
            ),
            None
        );
        assert!(
            published(&f, ATTEMPT),
            "portable launch ({running} at {time}) must not touch installed record"
        );
    }
    // A different installation root also leaves the armed install's record alone.
    for (running, time) in [("0.1.9", NOW + 20), ("0.1.1", NOW + 90)] {
        assert_eq!(
            take_at(
                &f.state,
                (None, running, Some("install-other")),
                &|| time,
                &|| false,
                Some(&f.log),
                wait,
            ),
            None
        );
        assert!(published(&f, ATTEMPT));
    }
    // The armed installation's tagged relaunch still claims its record.
    assert_eq!(take(&f, "0.1.1").unwrap().name(), "not_installed");
}

#[test]
fn manual_relaunch_with_expected_or_newer_version_clears_attempt_silently() {
    let f = fixture("");
    let wait = &mut || ();
    // Reached expected version without Velopack passing --update-restart-attempt.
    arm(&f);
    let outcome = take_at(
        &f.state,
        (None, "0.1.2", Some(INSTALL)),
        &|| NOW + 20,
        &|| false,
        Some(&f.log),
        wait,
    )
    .expect("expected version should clear pending attempt");
    assert_eq!(outcome, Outcome::Installed { to: "0.1.2".into() });
    assert_eq!(outcome.message(), None);
    assert!(!published(&f, ATTEMPT));

    // Exceeded expected version (e.g. user manually installed a newer build).
    arm(&f);
    let outcome = take_at(
        &f.state,
        (None, "0.1.9", Some(INSTALL)),
        &|| NOW + 20,
        &|| false,
        Some(&f.log),
        wait,
    )
    .expect("newer version should clear pending attempt");
    assert_eq!(outcome.message(), None);
    assert!(!published(&f, ATTEMPT));
}

#[test]
fn corrupt_pending_record_on_manual_launch_is_removed_safely() {
    let f = fixture("");
    std::fs::create_dir_all(&f.state).unwrap();
    let corrupt = record_path(&f.state, "corrupt1").unwrap();
    std::fs::write(&corrupt, b"not-a-valid-header\n\0garbage").unwrap();
    let wait = &mut || ();
    assert_eq!(
        take_at(
            &f.state,
            (None, "0.1.1", Some(INSTALL)),
            &|| NOW + 20,
            &|| false,
            Some(&f.log),
            wait
        ),
        None
    );
    assert!(!corrupt.exists(), "corrupt record must be cleaned up");
}

#[test]
fn generic_not_installed_message_includes_reinstall_guidance() {
    let f = fixture("");
    arm(&f);
    let outcome = take_waiting(&f, "0.1.1", &mut || ()).unwrap();
    let message = outcome.message().unwrap();
    assert!(
        message.to_ascii_lowercase().contains("reinstall okilum"),
        "{message}"
    );
}

#[test]
fn access_denied_ignores_path_text_and_other_error_codes_and_matches_exact_code_5() {
    // A quoted folder named "permission denied" must not trigger access_denied.
    let f = fixture("");
    arm(&f);
    let path_false_positive = r#"[ERROR] An error has occurred: Failed to open "C:\\Users\\permission denied\\requires elevation\\app.exe""#;
    append(&f.log, &session(4100, ARMING, &[path_false_positive]));
    let outcome = take(&f, "0.1.1").unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::NotInstalled {
                access_denied: false,
                ..
            }
        ),
        "path text should not classify as access_denied: {outcome:?}"
    );

    // Os { code: 50 } must not match the prefix "Os { code: 5".
    let f = fixture("");
    arm(&f);
    let code_50 = r#"[ERROR] An error has occurred: Os { code: 50, kind: Uncategorized, message: "The request is not supported." }"#;
    append(&f.log, &session(4101, ARMING, &[code_50]));
    let outcome = take(&f, "0.1.1").unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::NotInstalled {
                access_denied: false,
                ..
            }
        ),
        "code 50 should not classify as access_denied: {outcome:?}"
    );

    // Exact Os { code: 5, ... } without other phrases must match.
    let f = fixture("");
    arm(&f);
    let code_5 = r#"[ERROR] An error has occurred: Os { code: 5, kind: Uncategorized }"#;
    append(&f.log, &session(4102, ARMING, &[code_5]));
    let outcome = take(&f, "0.1.1").unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::NotInstalled {
                access_denied: true,
                ..
            }
        ),
        "exact code 5 must classify as access_denied: {outcome:?}"
    );

    // Plain "Access is denied." without code 5 must also match.
    let f = fixture("");
    arm(&f);
    let denied_text = "[ERROR] An error has occurred: Access is denied.";
    append(&f.log, &session(4103, ARMING, &[denied_text]));
    let outcome = take(&f, "0.1.1").unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::NotInstalled {
                access_denied: true,
                ..
            }
        ),
        "Access is denied must classify as access_denied: {outcome:?}"
    );
}

#[test]
fn only_an_unknown_path_can_use_the_short_helper_grace() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(helper_matches(root, None, true));
    assert!(!helper_matches(root, None, false));
    assert!(helper_matches(root, Some(&root.join("Update.exe")), false));
    assert!(!helper_matches(
        root,
        Some(&root.join("other/Update.exe")),
        true
    ));
}
