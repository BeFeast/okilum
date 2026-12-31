//! AppImage uses the same Settings/About and protected restart flow as Windows.
use super::status::{self, CheckStatus};
use okilum_appimage::{
    channel::Channel, failed_update::RECORD_FILE, BeginCheck, CheckNotice, FailedUpdateTracker,
    LaunchNotice, RefusalGuard, RefuseStatus, RESTORED_MESSAGE,
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Duration,
};

const CHECK_TIMEOUT: Duration = Duration::from_secs(12);
const METADATA_TIMEOUT: Duration = Duration::from_secs(10);

static BUSY: AtomicBool = AtomicBool::new(false);
static STARTUP_CONFIRMED: AtomicBool = AtomicBool::new(false);
static CHANNEL: Mutex<Option<Channel>> = Mutex::new(None);
static LAUNCH_NOTICE: Mutex<Option<LaunchNotice>> = Mutex::new(None);
static FAILED: FailedUpdateTracker = FailedUpdateTracker::new();
// Lock order: SCHEDULE -> AUTO_CHECK_HOLD -> GUARD (never take earlier locks in GUARD callbacks).
static GUARD: RefusalGuard<okilum_appimage::Staged> = RefusalGuard::new();
static RESTART: super::restart_intent::RestartIntent = super::restart_intent::RestartIntent::new();

fn preference() -> anyhow::Result<PathBuf> {
    Ok(crate::reader_history::state_directory()?.join("appimage-update-channel"))
}
fn failed_path() -> Option<PathBuf> {
    crate::reader_history::state_directory()
        .ok()
        .map(|d| d.join(RECORD_FILE))
}
pub(super) fn acknowledge_restored_notice() {
    acknowledge_restored_state();
    super::note_explicit_update_action();
}
fn acknowledge_restored_state() {
    FAILED.acknowledge(failed_path().as_deref());
    super::restart_feedback::acknowledge_restored();
}
fn activate_restored_notice(hold_auto_checks: bool) {
    if hold_auto_checks {
        super::hold_automatic_checks();
    }
    status::set(CheckStatus::Note(RESTORED_MESSAGE.into()));
    super::restart_feedback::restored_at_launch(RESTORED_MESSAGE);
}
pub(super) fn packaged() -> bool {
    crate::linux_sprint::allows_updates() && std::env::var_os("APPIMAGE").is_some()
}
pub(super) fn channel() -> &'static str {
    okilum_appimage::channel_label(&CHANNEL, preference())
}
pub(super) fn set_beta(enabled: bool) {
    // Serialize channel changes with checks/downloads/restart. A stale channel
    // must never replace a newer user choice or apply its pending payload.
    if BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        status::set(CheckStatus::Note(
            "Wait for the current update operation before changing channels.".into(),
        ));
        return;
    }
    let result = (|| -> anyhow::Result<()> {
        let chosen = okilum_appimage::save_channel_choice(&preference()?, enabled)?;
        acknowledge_restored_notice();
        RESTART.cancel();
        super::restart_feedback::clear_pending();
        *CHANNEL.lock().unwrap() = Some(chosen);
        drop(GUARD.take_pending());
        status::set(CheckStatus::Idle);
        Ok(())
    })();
    if let Err(error) = result {
        status::set(CheckStatus::Failed(error.to_string()));
    }
    BUSY.store(false, Ordering::SeqCst);
}
pub(super) fn ready_package() -> Option<String> {
    okilum_appimage::ready_package_key(&GUARD)
}
pub(super) fn ready() -> bool {
    GUARD.is_ready()
}
/// The record is in the tracker already, so a check decides by it from here on;
/// GUARD then stops the one that decided before. No file is read under GUARD.
fn apply_rollback_event(ev: okilum_appimage::RollbackEventOutcome) {
    let failed = FAILED.current().filter(|_| ev.identity_known);
    let load = || (failed, ev);
    if okilum_appimage::handle_rollback_event(&GUARD, RESTART.requested(), load, |o, ev| {
        let message = ev.notice_message();
        match o.status {
            RefuseStatus::Keep => {}
            RefuseStatus::RestoreReady => status::set(CheckStatus::Ready),
            RefuseStatus::Refused => status::set(if ev.show_notice {
                CheckStatus::Note(message.into())
            } else {
                CheckStatus::Idle
            }),
        }
        if o.clear_other_windows {
            super::restart_feedback::clear_update_windows();
        }
        if ev.show_notice {
            super::restart_feedback::restored_at_launch(message);
        }
    }) {
        super::hold_automatic_checks();
    }
}
fn start_rolled_back(stage: Option<PathBuf>) {
    apply_rollback_event(FAILED.record_rollback(stage.as_deref(), failed_path().as_deref()));
}
pub(crate) fn start_rolled_back_forwarded(stage: Option<&str>, manual_restore: bool) {
    if let Some(ev) =
        FAILED.reload_after_forwarded_rollback(stage, manual_restore, failed_path().as_deref())
    {
        apply_rollback_event(ev);
    }
}

/// The helper refused the update before the swap: the installed version simply
/// started again (#4235). The hold keeps an automatic check from downloading
/// the same update and replacing this notice with "Update ready".
pub(crate) fn start_refused(refusal: okilum_appimage::Refusal) {
    super::hold_automatic_checks();
    GUARD.refuse(RESTART.requested(), |outcome| {
        super::restart_feedback::record("refused_before_swap", refusal.code());
        match outcome.status {
            RefuseStatus::Keep => {}
            RefuseStatus::RestoreReady => status::set(CheckStatus::Ready),
            RefuseStatus::Refused => status::set(CheckStatus::Note(refusal.message().into())),
        }
        super::restart_feedback::refused_at_launch(refusal.message(), outcome.clear_other_windows);
    });
}

/// Take the helper's one-launch notice out of the environment; only as the first
/// statement of `run`. Returns the refusal the managed handoff passes on.
pub(crate) fn take_launch_notice() -> Option<okilum_appimage::Refusal> {
    let notice = okilum_appimage::take_launch_notice();
    if let Some(LaunchNotice::RolledBack(stage)) = &notice {
        FAILED.record_rollback(stage.as_deref(), failed_path().as_deref());
    }
    let refusal = notice.as_ref().and_then(LaunchNotice::refusal);
    *LAUNCH_NOTICE.lock().unwrap() = notice;
    refusal
}
pub(crate) fn refused_code() -> Option<String> {
    Some(
        LAUNCH_NOTICE
            .lock()
            .unwrap()
            .as_ref()?
            .refusal_code()?
            .into(),
    )
}
pub(crate) fn rolled_back_at_launch() -> bool {
    matches!(
        *LAUNCH_NOTICE.lock().unwrap(),
        Some(LaunchNotice::RolledBack(_))
    )
}
pub(crate) fn rolled_back_stage() -> Option<String> {
    match LAUNCH_NOTICE.lock().unwrap().as_ref()? {
        LaunchNotice::RolledBack(Some(stage)) => {
            FailedUpdateTracker::stored_event_id(stage, failed_path().as_deref())
        }
        _ => None,
    }
}
pub(crate) fn rolled_back_manually() -> bool {
    matches!(
        LAUNCH_NOTICE.lock().unwrap().as_ref(),
        Some(LaunchNotice::RolledBack(Some(stage)))
            if okilum_appimage::FailedUpdate::is_completed_stage(stage)
    )
}

pub(super) fn start() {
    #[cfg(feature = "appimage-acceptance-harness")]
    if crate::appimage_acceptance::active() {
        return;
    }
    let is_receipt = std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").is_some();
    let build = env!("OKILUM_BUILD_VERSION").parse().ok();
    let notice = LAUNCH_NOTICE.lock().unwrap().take();
    match notice {
        Some(LaunchNotice::RolledBack(stage)) => {
            if stage
                .as_deref()
                .is_some_and(okilum_appimage::FailedUpdate::is_completed_stage)
            {
                let _ = FAILED.load_at_start(
                    failed_path().as_deref(),
                    is_receipt,
                    build,
                    env!("OKILUM_SOURCE_COMMIT"),
                );
            }
            return start_rolled_back(stage);
        }
        Some(LaunchNotice::Refused(refusal)) => return start_refused(refusal),
        None => {}
    }
    if FAILED.load_at_start(
        failed_path().as_deref(),
        is_receipt,
        build,
        env!("OKILUM_SOURCE_COMMIT"),
    ) {
        activate_restored_notice(false);
    }
    if packaged() && !is_receipt {
        super::startup_check();
    }
}
fn publish(notice: CheckNotice) {
    if let Some(offer) = notice.offer_message() {
        super::restart_feedback::offer(offer);
    }
    let failed = notice.failed_last_time();
    match notice {
        CheckNotice::Checking => status::set(CheckStatus::Checking),
        CheckNotice::Available { version, .. }
        | CheckNotice::AvailableFailedLastTime { version, .. } => {
            status::set_failed_last_time(failed);
            status::set(CheckStatus::Available(version));
        }
        CheckNotice::StartDownload { replacing } => {
            if replacing {
                super::restart_feedback::notify("downloading", "Downloading the latest update…");
            }
            status::set(CheckStatus::Downloading(Some(0)));
        }
        CheckNotice::Progress(percent) => status::set(CheckStatus::Downloading(Some(percent))),
        CheckNotice::Cancelled { .. } => {
            status::set(CheckStatus::Note(
                "Update cancelled. Nothing was installed.".into(),
            ));
        }
        CheckNotice::Ready { replacing } | CheckNotice::ReadyFailedLastTime { replacing } => {
            status::set_failed_last_time(failed);
            super::restart_feedback::ready_settled(replacing, failed);
            status::set(CheckStatus::Ready);
        }
        CheckNotice::SkippedFailed => {
            if !FAILED.notice_unread() {
                status::set(CheckStatus::Idle);
            } else {
                status::set(CheckStatus::Note(RESTORED_MESSAGE.into()));
            }
        }
        CheckNotice::UpToDate { .. } => {
            status::set(CheckStatus::UpToDate(std::time::SystemTime::now()));
        }
        CheckNotice::Failed { reason, replacing } => {
            status::set(CheckStatus::Failed(reason.clone()));
            if replacing {
                super::restart_feedback::refused(reason);
            }
        }
    }
}

pub(super) fn check(download: bool, manual: bool, explicit_download: bool) -> bool {
    if !packaged()
        // A focus event can arrive before the receipt writer. Do not recover
        // an update that this process has not yet confirmed (#2387/#2455).
        || (std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").is_some()
            && !STARTUP_CONFIRMED.load(Ordering::SeqCst))
    {
        return false;
    }
    let manual = manual || RESTART.requested();
    let explicit_download = explicit_download || RESTART.requested();
    let download = download || RESTART.requested();
    if manual {
        acknowledge_restored_state();
    }
    let id = match GUARD.begin_or_queue_with_explicit(
        download,
        manual,
        explicit_download,
        || {
            BUSY.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        },
        publish,
    ) {
        BeginCheck::Started(id) => id,
        BeginCheck::Queued => return true,
        BeginCheck::Busy => return false,
    };
    okilum_appimage::spawn_check_worker(
        id,
        &GUARD,
        &FAILED,
        &BUSY,
        preference(),
        env!("OKILUM_BUILD_VERSION"),
        env!("OKILUM_SOURCE_COMMIT"),
        super::policy::fallback_dns_enabled(),
        download,
        CHECK_TIMEOUT,
        METADATA_TIMEOUT,
        |chosen, fallback_dns| {
            status::set_fallback_dns(fallback_dns);
            *CHANNEL.lock().unwrap() = Some(chosen);
        },
        || super::policy::DOWNLOAD.begin(),
        |f| super::policy::DOWNLOAD.finish(f),
        publish,
        |q| {
            check(q.download, true, q.explicit_download);
        },
    )
}

pub(super) fn restart(cx: &mut gpui::App) {
    if !crate::linux_sprint::allows_updates() {
        super::restart_feedback::refused(
            "Updates are disabled for this Sprint. Open the installed AppImage to update.",
        );
        return;
    }
    #[cfg(feature = "appimage-acceptance-harness")]
    if crate::appimage_acceptance::active() {
        // This explicit non-shipping fixture owns local disposable-key trust;
        // it must never make a production-feed request.
        super::restart_feedback::attempt();
        restart_verified(cx);
        return;
    }
    if !packaged() {
        super::restart_feedback::refused("Open the installed AppImage to update.");
        return;
    }
    if !RESTART.request() {
        return;
    }
    acknowledge_restored_notice();
    GUARD.promote_to_manual();
    super::restart_feedback::attempt();
    super::restart_feedback::notify("verifying", "Checking the latest update before restarting…");
    // Explicit restart authorizes downloading a superseding update, including
    // Ask/Off mode. The final editor/state guards still run on the UI thread.
    if !check(true, true, true) && !BUSY.load(Ordering::SeqCst) {
        RESTART.cancel();
        super::restart_feedback::refused(
            "The update could not be checked. Choose Restart now to retry.",
        );
        return;
    }
    finish_requested_restart(cx);
}

pub(super) fn finish_requested_restart(cx: &mut gpui::App) {
    use super::restart_intent::Next;
    match RESTART.poll(BUSY.load(Ordering::SeqCst), status::get()) {
        Next::Wait => {}
        Next::Download => {
            super::restart_feedback::notify("downloading", "Downloading the latest update…");
            check(true, true, true);
        }
        Next::Apply => restart_verified(cx),
        Next::Refuse(reason) => super::restart_feedback::refused(reason),
    }
}

pub(super) fn cancel_requested_restart() {
    let requested = RESTART.requested();
    RESTART.cancel();
    if requested {
        super::restart_feedback::offer("Restart cancelled. Nothing was installed.");
    }
}

fn restart_verified(cx: &mut gpui::App) {
    if !crate::linux_sprint::allows_updates() {
        super::restart_feedback::refused(
            "Updates are disabled for this Sprint. Open the installed AppImage to update.",
        );
        return;
    }
    if BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        super::restart_feedback::refused(
            "The updater is busy. Wait for it to finish, then choose Restart now again.",
        );
        return;
    }
    let mut folder = crate::reader_history::state_directory().ok();
    let result = (|| -> anyhow::Result<()> {
        let recovery = okilum_shell_platform::reader_instance::run_update_restart(
            cx,
            |cx| {
                #[allow(unused_mut)]
                let mut args = prepare_restart(cx)?;
                #[cfg(feature = "appimage-acceptance-harness")]
                crate::appimage_acceptance::restart_arguments(&mut args);
                Ok(args)
            },
            |args| okilum_appimage::arm_pending(&GUARD, args, &mut folder),
        )?;
        diagnostic_error!("AppImage update recovery directory: {}", recovery.display());
        super::restart_feedback::record(
            "accepted",
            "AppImage armed after editor protection and state persistence",
        );
        cx.quit();
        Ok(())
    })();
    if let Err(error) = result {
        let reason = okilum_shell_kit::restart_refusal::text(&error, folder.as_deref());
        super::restart_feedback::record("error", &format!("{error:#}"));
        super::restart_feedback::refused(reason.as_str());
        status::set(if ready() {
            CheckStatus::RestartRetry(reason)
        } else {
            CheckStatus::Failed(reason)
        });
    }
    BUSY.store(false, Ordering::SeqCst);
}

/// The first start of an update that has not confirmed yet. The update helper and
/// `okilum-launch` watch this very process, so it must end when it quits: were it
/// to start Okilum again in its place, that start would wait for itself (#4255).
pub(crate) fn unconfirmed_start() -> bool {
    okilum_appimage::is_update_start() && !STARTUP_CONFIRMED.load(Ordering::SeqCst)
}

/// Called after GPUI has a window, without requiring focus, outside rendering.
pub(super) fn confirm_startup() {
    if !crate::linux_sprint::allows_updates() {
        return;
    }
    static STARTED: AtomicBool = AtomicBool::new(false);
    okilum_appimage::spawn_confirm_startup(
        &STARTED,
        &STARTUP_CONFIRMED,
        &FAILED,
        failed_path(),
        env!("OKILUM_BUILD_VERSION"),
        env!("OKILUM_SOURCE_COMMIT"),
        |message| {
            status::set(CheckStatus::Failed(message.clone()));
            super::restart_feedback::refused(message);
        },
        || {
            super::restart_feedback::clear_pending();
            status::set(CheckStatus::Idle);
        },
        |error| diagnostic_error!("AppImage installation record: {error:#}"),
    );
}

/// Shared by the production Restart action and real-editor regression tests.
pub(crate) fn prepare_restart(cx: &mut gpui::App) -> anyhow::Result<Vec<std::ffi::OsString>> {
    crate::reader_update_restart::prepare(cx)
}

#[cfg(all(test, not(feature = "linux-sprint")))]
mod restart_tests {
    use super::*;

    #[gpui::test]
    fn busy_verified_restart_reports_a_retry_reason_without_arming_or_quitting(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = super::super::restart_feedback::TEST_LOCK.lock().unwrap();
        cx.update(crate::test_init);
        assert!(!BUSY.swap(true, Ordering::SeqCst));
        // The final install guard still refuses a competing operation. The
        // public Restart entry now carries consent through discovery first;
        // its queued/busy behavior is covered by restart_intent controls.
        cx.update(restart_verified);
        BUSY.store(false, Ordering::SeqCst);
        assert!(super::super::restart_feedback::pending_message()
            .is_some_and(|reason| reason.contains("busy") && reason.contains("Restart now again")));
        assert!(!ready());
    }

    /// In its own process: the receipt is an environment variable.
    #[test]
    fn only_an_unconfirmed_first_start_never_starts_okilum_again() {
        const NAME: &str = "updater::appimage::restart_tests::only_an_unconfirmed_first_start_never_starts_okilum_again";
        const CHILD: &str = "OKILUM_TEST_UNCONFIRMED_START";
        if let Some(update) = std::env::var_os(CHILD) {
            assert_eq!(unconfirmed_start(), update == "1");
            STARTUP_CONFIRMED.store(true, Ordering::SeqCst);
            assert!(!unconfirmed_start());
            return;
        }
        for update in ["0", "1"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([NAME, "--exact"])
                .env(CHILD, update)
                .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT");
            if update == "1" {
                child.env("OKILUM_APPIMAGE_UPDATE_RECEIPT", "/stage");
            }
            let output = child.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("test result: ok. 1 passed"),
                "{update}: {stdout}"
            );
        }
        let run = include_str!("../lib.rs");
        let (_, end) = run
            .split_once("if updater::appimage::unconfirmed_start() {")
            .unwrap();
        assert!(end.trim_start().starts_with("return;") && end.contains("queue.restart();"));
    }

    #[test]
    fn rolled_back_launch_publishes_restore_notice_and_note_status() {
        let _guard = super::super::restart_feedback::TEST_LOCK.lock().unwrap();
        start_rolled_back(None);
        assert!(matches!(status::get(), CheckStatus::Note(ref msg) if msg.contains("restored")));
        assert!(super::super::restart_feedback::pending_message()
            .is_some_and(|msg| msg.contains("restored")));
        acknowledge_restored_notice();
        super::super::restart_feedback::clear_all_pending();
        status::set(CheckStatus::Idle);
    }

    #[test]
    fn manual_restore_of_completed_stage_shows_neutral_notice_while_failed_rollback_keeps_error_text(
    ) {
        use std::os::unix::fs::PermissionsExt as _;

        let _guard = super::super::restart_feedback::TEST_LOCK.lock().unwrap();
        let make_stage = |completed: bool| {
            let dir = tempfile::Builder::new()
                .prefix(".okilum-update-")
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let release = serde_json::json!({
                "schema": 1,
                "platform": "linux-appimage",
                "channel": "beta",
                "build": 8901,
                "version": "0.1.8901",
                "source": "1".repeat(40),
                "filename": "Okilum-x86_64.AppImage",
                "sha256": "a".repeat(64),
                "size": 1024,
                "key": "okilum/linux/builds/8901/Okilum-x86_64.AppImage",
                "fingerprint": okilum_appimage::FINGERPRINT,
                "provenance_sha256": "c".repeat(64),
            });
            std::fs::write(
                dir.path().join("expected.json"),
                serde_json::to_vec(&release).unwrap(),
            )
            .unwrap();
            if completed {
                std::fs::write(dir.path().join("completed"), b"committed\n").unwrap();
            }
            dir
        };

        // 1. Manual restore of a confirmed build: neutral message, nothing recorded as failed.
        let record_path = failed_path();
        FAILED.clear(record_path.as_deref());
        super::super::restart_feedback::clear_all_pending();
        status::set(CheckStatus::Idle);
        let completed = make_stage(true);
        start_rolled_back(Some(completed.path().to_path_buf()));
        assert_eq!(
            super::super::restart_feedback::pending_message().as_deref(),
            Some("Okilum restored the previous version."),
        );
        assert_eq!(
            status::get(),
            CheckStatus::Note("Okilum restored the previous version.".into()),
        );
        assert_eq!(FAILED.current(), None);
        acknowledge_restored_notice();

        // 2. Automatic rollback of an unconfirmed build: keeps error text and records failure.
        super::super::restart_feedback::clear_all_pending();
        status::set(CheckStatus::Idle);
        let failed = make_stage(false);
        start_rolled_back(Some(failed.path().to_path_buf()));
        assert_eq!(
            super::super::restart_feedback::pending_message().as_deref(),
            Some(RESTORED_MESSAGE),
        );
        assert_eq!(status::get(), CheckStatus::Note(RESTORED_MESSAGE.into()));
        assert_eq!(FAILED.current().map(|f| f.build), Some(8901));
        FAILED.clear(record_path.as_deref());
        acknowledge_restored_notice();
        super::super::restart_feedback::clear_all_pending();
        status::set(CheckStatus::Idle);
        // 3. Manual restore while an earlier genuine failure C is on disk (not cleared
        // before): neutral notice is shown AND C stays loaded so it is not offered as normal.
        if let Some(path) = record_path.as_deref() {
            let earlier_failed = okilum_appimage::FailedUpdate {
                schema: 1,
                build: 8902,
                version: "0.1.8902".into(),
                channel: "beta".into(),
                source: "2".repeat(40),
                sha256: "b".repeat(64),
                notice_unread: false,
                stage: Some(".okilum-update-earlier".into()),
            };
            earlier_failed.save(path).unwrap();
            FAILED.clear(None);
            super::super::restart_feedback::clear_all_pending();
            status::set(CheckStatus::Idle);
            start_rolled_back(Some(completed.path().to_path_buf()));
            assert_eq!(
                super::super::restart_feedback::pending_message().as_deref(),
                Some("Okilum restored the previous version."),
            );
            assert_eq!(FAILED.current().map(|f| f.build), Some(8902));
            FAILED.clear(Some(path));
            acknowledge_restored_notice();
            super::super::restart_feedback::clear_all_pending();
            status::set(CheckStatus::Idle);
        }
    }

    #[test]
    fn forwarded_manual_restore_keeps_neutral_notice_instead_of_failed_text() {
        use std::os::unix::fs::PermissionsExt as _;

        let _guard = super::super::restart_feedback::TEST_LOCK.lock().unwrap();
        let record_path = failed_path();
        FAILED.clear(record_path.as_deref());
        super::super::restart_feedback::clear_all_pending();
        status::set(CheckStatus::Idle);

        let completed = tempfile::Builder::new()
            .prefix(".okilum-update-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        std::fs::write(completed.path().join("completed"), b"committed\n").unwrap();

        *LAUNCH_NOTICE.lock().unwrap() = Some(LaunchNotice::RolledBack(Some(
            completed.path().to_path_buf(),
        )));
        let stage = rolled_back_stage();
        let manual = rolled_back_manually();
        *LAUNCH_NOTICE.lock().unwrap() = None;
        assert!(manual);

        start_rolled_back_forwarded(stage.as_deref(), manual);
        let shown = super::super::restart_feedback::pending_message();
        acknowledge_restored_notice();
        FAILED.clear(record_path.as_deref());
        super::super::restart_feedback::clear_all_pending();
        status::set(CheckStatus::Idle);

        assert_eq!(
            shown.as_deref(),
            Some("Okilum restored the previous version.")
        );
    }

    /// The environment may change only while the process has a single thread.
    #[test]
    fn the_launch_notice_leaves_the_environment_before_anything_else_runs() {
        fn first_statement<'a>(source: &'a str, entry: &str) -> &'a str {
            let (_, body) = source.split_once(entry).unwrap();
            body.lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with("#["))
                .unwrap()
        }
        let main = include_str!("../main.rs");
        assert_eq!(first_statement(main, "fn main() {"), "okilum_shell::run();");
        let run = include_str!("../lib.rs");
        assert_eq!(
            first_statement(run, "pub fn run() {"),
            "let refused_update = updater::appimage::take_launch_notice();"
        );
        assert_eq!(run.matches("take_launch_notice").count(), 1);
    }

    #[test]
    fn each_launch_notice_is_published_once_and_an_ordinary_start_has_none() {
        use super::super::restart_feedback::{clear_all_pending, pending_message, TEST_LOCK};
        let _guard = TEST_LOCK.lock().unwrap();
        let publish = |notice| {
            clear_all_pending();
            status::set(CheckStatus::Idle);
            *LAUNCH_NOTICE.lock().unwrap() = notice;
            start();
            pending_message()
        };
        assert_eq!(publish(None), None);
        for refusal in okilum_appimage::Refusal::ALL {
            let message = publish(Some(LaunchNotice::Refused(refusal)));
            assert_eq!(message.as_deref(), Some(refusal.message()));
            assert_eq!(
                status::get(),
                CheckStatus::Note(refusal.message().to_owned())
            );
            assert!(super::super::automatic_checks_held());
            assert_eq!(FAILED.current(), None);
            super::super::AUTO_CHECK_HOLD
                .lock()
                .unwrap()
                .on_user_action();
            // Taken: nothing is left for a second start in this process.
            clear_all_pending();
            start();
            assert_eq!(pending_message(), None);
        }
        assert!(publish(Some(LaunchNotice::RolledBack(None)))
            .is_some_and(|message| message.contains("restored the previous version")));
        assert!(super::super::automatic_checks_held());
        acknowledge_restored_notice();
        assert!(!super::super::automatic_checks_held());
        clear_all_pending();
        status::set(CheckStatus::Idle);
    }

    #[test]
    fn r2_manual_and_download_checks_do_not_deadlock_via_run_check() {
        const NAME: &str = "updater::appimage::restart_tests::r2_manual_and_download_checks_do_not_deadlock_via_run_check";
        if std::env::var_os("OKILUM_TEST_R2_DEADLOCK").is_some() {
            super::super::run_check(super::super::scheduler::Trigger::Manual);
            super::super::run_check(super::super::scheduler::Trigger::Download);
            return;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact"])
            .env("OKILUM_TEST_R2_DEADLOCK", "1")
            .env("APPIMAGE", "/nonexistent-appimage-for-deadlock-test")
            .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT")
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "child failed: {status}");
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("run_check(Manual/Download) deadlocked on AUTO_CHECK_HOLD");
    }
}

#[cfg(feature = "appimage-acceptance-harness")]
pub(crate) fn acceptance_stage(staged: okilum_appimage::Staged) {
    GUARD.set_pending(staged, true);
    status::set(CheckStatus::Ready);
}

#[cfg(all(test, feature = "linux-sprint"))]
mod sprint_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn sprint_distribution_refuses_before_engine_or_status_work() {
        let generation = status::generation();
        assert!(!packaged());
        assert!(!crate::updater::available());
        start();
        check(true, true, true);
        confirm_startup();
        assert_eq!(status::generation(), generation);
        assert!(!ready());
        assert_eq!(crate::updater::channel(), "Sprint");
    }
}
