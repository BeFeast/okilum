//! AppImage uses the same Settings/About and protected restart flow as Windows.
use super::status::{self, CheckStatus};
use okilum_appimage::{
    channel::{self, Channel},
    LaunchNotice,
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    },
    time::{Duration, Instant},
};

const CHECK_TIMEOUT: Duration = Duration::from_secs(12);
const METADATA_TIMEOUT: Duration = Duration::from_secs(10);

static BUSY: AtomicBool = AtomicBool::new(false);
static STARTUP_CONFIRMED: AtomicBool = AtomicBool::new(false);
static CHANNEL: Mutex<Option<Channel>> = Mutex::new(None);
static LAUNCH_NOTICE: Mutex<Option<LaunchNotice>> = Mutex::new(None);
static PENDING: Mutex<Option<okilum_appimage::Staged>> = Mutex::new(None);
static RESTART: super::restart_intent::RestartIntent = super::restart_intent::RestartIntent::new();

fn preference() -> anyhow::Result<PathBuf> {
    Ok(crate::reader_history::state_directory()?.join("appimage-update-channel"))
}
pub(super) fn packaged() -> bool {
    crate::linux_sprint::allows_updates() && std::env::var_os("APPIMAGE").is_some()
}
pub(super) fn channel() -> &'static str {
    let mut current = CHANNEL.lock().unwrap();
    if current.is_none() {
        *current = preference()
            .ok()
            .and_then(|p| channel::read(&p).ok().flatten());
    }
    current.map_or("Not determined", Channel::label)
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
        let chosen = if enabled {
            Channel::Beta
        } else {
            Channel::Stable
        };
        channel::save(&preference()?, chosen)?;
        RESTART.cancel();
        super::restart_feedback::clear_pending();
        *CHANNEL.lock().unwrap() = Some(chosen);
        *PENDING.lock().unwrap() = None;
        status::set(CheckStatus::Idle);
        Ok(())
    })();
    if let Err(error) = result {
        status::set(CheckStatus::Failed(error.to_string()));
    }
    BUSY.store(false, Ordering::SeqCst);
}
fn gpgv() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing AppDir"))?
        .join("gpgv"))
}
pub(super) fn ready_package() -> Option<String> {
    PENDING.lock().unwrap().as_ref().map(|staged| {
        let release = staged.release();
        format!("{}:{}:{}", release.channel, release.build, release.sha256)
    })
}
pub(super) fn ready() -> bool {
    PENDING.lock().unwrap().is_some()
}
fn start_rolled_back() {
    let message = "The update could not open, so Okilum restored the previous version.";
    status::set(CheckStatus::Note(message.into()));
    super::restart_feedback::offer(message);
}

/// The helper refused the update before the swap: the installed version simply
/// started again (#4235). The hold keeps an automatic check from downloading
/// the same update and replacing this notice with "Update ready".
fn start_refused(refusal: okilum_appimage::Refusal) {
    super::hold_automatic_checks();
    super::restart_feedback::record("refused_before_swap", refusal.code());
    status::set(CheckStatus::Note(refusal.message().into()));
    super::restart_feedback::refused_at_launch(refusal.message());
}

/// Take the helper's one-launch notice out of the environment; only as the first
/// statement of `run`. Returns the refusal the managed handoff passes on.
pub(crate) fn take_launch_notice() -> Option<okilum_appimage::Refusal> {
    let notice = okilum_appimage::take_launch_notice();
    *LAUNCH_NOTICE.lock().unwrap() = notice;
    match notice {
        Some(LaunchNotice::Refused(refusal)) => Some(refusal),
        _ => None,
    }
}

pub(super) fn start() {
    #[cfg(feature = "appimage-acceptance-harness")]
    if crate::appimage_acceptance::active() {
        return;
    }
    let notice = LAUNCH_NOTICE.lock().unwrap().take();
    match notice {
        Some(LaunchNotice::RolledBack) => return start_rolled_back(),
        Some(LaunchNotice::Refused(refusal)) => return start_refused(refusal),
        None => {}
    }
    if packaged() && std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").is_none() {
        super::startup_check();
    }
}
pub(super) fn check(download: bool) -> bool {
    if !packaged()
        // A focus event can arrive before the receipt writer. Do not recover
        // an update that this process has not yet confirmed (#2387/#2455).
        || (std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").is_some()
            && !STARTUP_CONFIRMED.load(Ordering::SeqCst))
        || BUSY
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
    {
        return false;
    }
    let download = download || RESTART.requested();
    let deadline = Instant::now() + CHECK_TIMEOUT;
    status::set(CheckStatus::Checking);
    let worker = std::thread::Builder::new().spawn(move || {
        let mut replacing = false;
        let result = (|| -> anyhow::Result<()> {
            let metadata_deadline = deadline - (CHECK_TIMEOUT - METADATA_TIMEOUT);
            let allow_doh = super::policy::fallback_dns_enabled();
            let current = env!("OKILUM_BUILD_VERSION").parse()?;
            let verifier = gpgv()?;
            let preference = preference()?;
            let (target, http, resolution) = {
                let preference = preference.clone();
                let verifier = verifier.clone();
                check_before(deadline, move || {
                    // Local recovery holds the per-image transaction lock.
                    okilum_appimage::recover_interrupted()?;
                    let target = okilum_appimage::Target::detect()?;
                    let http = okilum_appimage::UpdateHttp::for_check(allow_doh, metadata_deadline)?;
                    let resolution = channel::discover(
                        &preference,
                        current,
                        env!("OKILUM_SOURCE_COMMIT"),
                        &verifier,
                        &http,
                        metadata_deadline,
                    )?;
                    Ok((target, http, resolution))
                })?
            };
            status::set_fallback_dns(http.used_fallback_dns());
            let chosen = resolution.commit(&preference)?;
            *CHANNEL.lock().unwrap() = Some(chosen);
            let beta = chosen == Channel::Beta;
            let release = {
                let verifier = verifier.clone();
                let http = http.clone();
                check_before(deadline, move || {
                    okilum_appimage::check(beta, current, &verifier, &http, metadata_deadline)
                })?
            };
            match release {
                Some(release) => {
                    // A retained stage owns the install lock. Rechecking an
                    // unchanged signed identity must neither acquire it again
                    // nor download the archive again (#2706).
                    if PENDING
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|staged| staged.release() == &release)
                    {
                        super::restart_feedback::clear_pending();
                        status::set(CheckStatus::Ready);
                        return Ok(());
                    }
                    let previous = {
                        let mut pending = PENDING.lock().unwrap();
                        replacing = pending.is_some();
                        // Keep the authenticated old identity as evidence of
                        // the conflict. Neither a retry nor a timer can silently
                        // choose different bytes for that same build.
                        anyhow::ensure!(
                            !pending.as_ref().is_some_and(|staged| staged.release().build == release.build),
                            "The signed identity for this update build changed. Check for updates again"
                        );
                        pending.take()
                    };
                    if !download {
                        // Dropping an unarmed superseded stage releases its lock.
                        drop(previous);
                        status::set(CheckStatus::Available(release.version.clone()));
                        if replacing {
                            super::restart_feedback::offer(format!(
                                "An update ({}) is available. Download it to update.",
                                release.version
                            ));
                        }
                        return Ok(());
                    }
                    if replacing {
                        super::restart_feedback::notify(
                            "downloading",
                            "Downloading the latest update…",
                        );
                    }
                    let token = super::policy::DOWNLOAD.begin();
                    status::set(CheckStatus::Downloading(Some(0)));
                    let progress = |percent| {
                        if !token.load(Ordering::Acquire) {
                            status::set(CheckStatus::Downloading(Some(percent)));
                        }
                    };
                    // Hand the held lock directly to the replacement stage so a
                    // concurrent child process before exec cannot block
                    // reacquiring it (#4460).
                    let staged = match previous {
                        Some(previous) => previous.replace_cancellable(
                            target,
                            release,
                            beta,
                            &verifier,
                            &http,
                            &token,
                            progress,
                        ),
                        None => okilum_appimage::Staged::prepare_cancellable(
                            target,
                            release,
                            beta,
                            &verifier,
                            &http,
                            &token,
                            progress,
                        ),
                    };
                    super::policy::DOWNLOAD.finish(|cancelled| {
                        if cancelled {
                            // Drop the unarmed stage before releasing BUSY.
                            drop(staged);
                            status::set(CheckStatus::Note(
                                "Update cancelled. Nothing was installed.".into(),
                            ));
                            if replacing {
                                super::restart_feedback::offer(
                                    "Update cancelled. Nothing was installed.",
                                );
                            }
                        } else {
                            match staged {
                                Ok(staged) => {
                                    *PENDING.lock().unwrap() = Some(staged);
                                    if replacing {
                                        super::restart_feedback::latest_ready();
                                    } else {
                                        super::restart_feedback::clear_pending();
                                    }
                                    status::set(CheckStatus::Ready);
                                }
                                Err(error) => {
                                    let reason = format!(
                                        "{error}. The original AppImage has been retained."
                                    );
                                    status::set(CheckStatus::Failed(reason.clone()));
                                    if replacing {
                                        super::restart_feedback::refused(reason);
                                    }
                                }
                            }
                        }
                    });
                }
                None => {
                    if PENDING.lock().unwrap().take().is_some() {
                        super::restart_feedback::offer(
                            "The update offer changed. No newer update is currently available.",
                        );
                    }
                    status::set(CheckStatus::UpToDate(std::time::SystemTime::now()));
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            let reason = format!("{error}. The original AppImage has been retained.");
            status::set(CheckStatus::Failed(reason.clone()));
            if replacing {
                super::restart_feedback::refused(reason);
            }
        }
        BUSY.store(false, Ordering::SeqCst);
    });
    if let Err(error) = worker {
        status::set(CheckStatus::Failed(format!(
            "The update check could not start: {error}"
        )));
        BUSY.store(false, Ordering::SeqCst);
        return false;
    }
    true
}

fn check_before<T: Send + 'static>(
    deadline: Instant,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    anyhow::ensure!(Instant::now() < deadline, "The update check timed out");
    let (finished, result) = mpsc::sync_channel(1);
    // Channel publication and staging stay on the caller. A late result
    // cannot start either operation, so a timeout can release BUSY immediately.
    std::thread::Builder::new().spawn(move || {
        let _ = finished.send(work());
    })?;
    let checked = result.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    match checked {
        Ok(result) if Instant::now() < deadline => result,
        Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => anyhow::bail!("The update check timed out"),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            anyhow::bail!("The update check stopped unexpectedly")
        }
    }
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
    super::restart_feedback::attempt();
    super::restart_feedback::notify("verifying", "Checking the latest update before restarting…");
    // Explicit restart authorizes downloading a superseding update, including
    // Ask/Off mode. The final editor/state guards still run on the UI thread.
    if !check(true) && !BUSY.load(Ordering::SeqCst) {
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
            check(true);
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
        #[allow(unused_mut)]
        let mut args = prepare_restart(cx)?;
        #[cfg(feature = "appimage-acceptance-harness")]
        crate::appimage_acceptance::restart_arguments(&mut args);
        let staged = PENDING
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| anyhow::anyhow!("Check for updates again"))?;
        folder = staged.folder().map(Into::into);
        let recovery = staged.arm(&args)?;
        okilum_shell_platform::reader_instance::stay_closed();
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
    if std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").is_none()
        || STARTED.swap(true, Ordering::SeqCst)
    {
        return;
    }
    std::thread::spawn(|| {
        let mut delayed = false;
        let confirmed = okilum_appimage::confirm_startup(
            env!("OKILUM_BUILD_VERSION"),
            env!("OKILUM_SOURCE_COMMIT"),
            |error| {
                delayed = true;
                let message = format!(
                    "Okilum could not record that this update works: {error:#}. It keeps trying. If you quit before that, the previous version may come back."
                );
                status::set(CheckStatus::Failed(message.clone()));
                super::restart_feedback::refused(message);
            },
        );
        if let Err(error) = confirmed {
            let message = format!(
                "Update startup confirmation failed: {error}. Run with {} or restore previous.AppImage beside this file.",
                okilum_appimage::RESTORE_FLAG
            );
            status::set(CheckStatus::Failed(message.clone()));
            super::restart_feedback::refused(message);
            return;
        }
        if delayed {
            super::restart_feedback::clear_pending();
            status::set(CheckStatus::Idle);
        }
        // The managed install now holds this build: an older launcher copy
        // must not replace it on the next ordinary launch (#2455).
        if let (Some(home), Some(image), Ok(build)) = (
            std::env::var_os("HOME"),
            std::env::var_os("APPIMAGE"),
            env!("OKILUM_BUILD_VERSION").parse::<u64>(),
        ) {
            if let Err(error) = okilum_appimage::installation::record_running(
                std::path::Path::new(&home),
                std::path::Path::new(&image),
                build,
            ) {
                diagnostic_error!("AppImage installation record: {error:#}");
            }
        }
        STARTUP_CONFIRMED.store(true, Ordering::SeqCst);
    });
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
        start_rolled_back();
        assert!(matches!(status::get(), CheckStatus::Note(ref msg) if msg.contains("restored")));
        assert!(super::super::restart_feedback::pending_message()
            .is_some_and(|msg| msg.contains("restored")));
        super::super::restart_feedback::clear_pending();
        status::set(CheckStatus::Idle);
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
        use super::super::restart_feedback::{clear_pending, pending_message, TEST_LOCK};
        let _guard = TEST_LOCK.lock().unwrap();
        let publish = |notice| {
            clear_pending();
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
            super::super::AUTO_CHECK_HOLD
                .lock()
                .unwrap()
                .on_user_action();
            // Taken: nothing is left for a second start in this process.
            clear_pending();
            start();
            assert_eq!(pending_message(), None);
        }
        assert!(publish(Some(LaunchNotice::RolledBack))
            .is_some_and(|message| message.contains("restored the previous version")));
        assert!(!super::super::automatic_checks_held());
        clear_pending();
        status::set(CheckStatus::Idle);
    }
}

#[cfg(feature = "appimage-acceptance-harness")]
pub(crate) fn acceptance_stage(staged: okilum_appimage::Staged) {
    *PENDING.lock().unwrap() = Some(staged);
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
        check(true);
        confirm_startup();
        assert_eq!(status::generation(), generation);
        assert!(!ready());
        assert_eq!(crate::updater::channel(), "Sprint");
    }
}
