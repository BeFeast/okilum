#[path = "install_guard.rs"]
mod install_guard;
use super::status::{self, CheckStatus};
use okilum_shell_platform::reader_instance;
use std::ffi::{c_char, c_int, CStr, CString};

extern "C" {
    fn okilum_updater_start();
    fn okilum_updater_set_report(report: extern "C" fn(c_int, *const c_char));
    fn okilum_updater_set_automatic_admission(admit: extern "C" fn(bool) -> bool);
    fn okilum_updater_available() -> bool;
    fn okilum_updater_check(download: bool, foreground: bool) -> bool;
    fn okilum_updater_set_mode(mode: c_int);
    fn okilum_updater_can_cancel() -> bool;
    fn okilum_updater_cancel();
    fn okilum_updater_abandon_preparing();
    fn okilum_updater_install_authorized() -> bool;
    fn okilum_updater_restart() -> bool;
    fn okilum_updater_finish_restart() -> bool;
    fn okilum_updater_ready() -> bool;
    fn okilum_updater_guard_requested() -> bool;
    fn okilum_updater_restart_relaunches() -> bool;
    fn okilum_updater_refuse_restart(reason: *const c_char);
    fn okilum_updater_beta() -> bool;
    fn okilum_updater_set_beta(enabled: bool);
    fn okilum_updater_terminating() -> bool;
    #[cfg(test)]
    fn okilum_updater_forget_beta();
    #[cfg(test)]
    fn okilum_updater_set_terminating_for_test(terminating: bool);
}

/// Sparkle calls this on the main thread with a probe's outcome.
extern "C" fn report(kind: c_int, text: *const c_char) {
    match kind {
        12 => return super::run_check(super::Trigger::Focus),
        15 => {
            status::note_retry_blocked();
            return;
        }
        _ => {}
    }
    let text = if text.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    };
    super::restart_feedback::report(kind, &text);
    if matches!(kind, 2 | 7 | 16) && !unsafe { okilum_updater_terminating() } {
        reader_instance::native_restart::cancel_sparkle();
    }
    if kind == 5 && !text.is_empty() {
        // The ready package's version keys the single update notice (#2679).
        *READY_PACKAGE.lock().unwrap() = Some(text.clone());
    }
    status::set(match kind {
        0 => CheckStatus::UpToDate(std::time::SystemTime::now()),
        1 => CheckStatus::Available(text),
        2 => {
            if !unsafe { okilum_updater_terminating() } {
                reader_instance::update_failed();
            }
            CheckStatus::Failed(text)
        }
        3 => CheckStatus::Downloading(text.parse::<u8>().ok().map(|p| p.min(100))),
        4 => CheckStatus::Preparing,
        5 => CheckStatus::Ready,
        6 => {
            status::begin_restart();
            return;
        }
        7 => CheckStatus::Note("Update cancelled. Nothing was installed.".into()),
        8 => {
            status::relaunched();
            return;
        }
        9 => CheckStatus::Checking,
        10 => CheckStatus::RestartRetry(text),
        13 => return,
        16 => return reader_instance::quit_cancelled(),
        _ => CheckStatus::Failed(text),
    });
}

extern "C" fn admit_automatic(automatic: bool) -> bool {
    super::admit_sparkle_check(automatic)
}

pub(super) fn start() {
    unsafe {
        okilum_updater_set_report(report);
        okilum_updater_set_automatic_admission(admit_automatic);
        configure_mode();
        okilum_updater_start()
    }
}
/// #2931: Sparkle replaces the bundle in place while the launchd Sync helper
/// keeps running its old image. Once this app runs, restart the helper the
/// previous app recorded before the update (see `restart_replaced_helper`),
/// off the launch path. Failures are logged and never affect app or updater.
#[cfg(not(test))]
pub(super) fn refresh_sync_helper(access: okilum_t3::NetworkAccess) {
    use crate::reader_settings_sync as sync;
    use okilum_sync_controller::sidecar::macos::{
        relocation::Outcome as Moved,
        replaced::{Kick, Outcome},
    };
    let spawned = std::thread::Builder::new().name("sync-helper-refresh".into()).spawn(move || {
        // Keep the cold launch free of launchd, process and signature reads.
        std::thread::sleep(std::time::Duration::from_secs(5));
        // A moved app takes Sync with it before anything else inspects the helper. It
        // registers the agent, so only while Sync is on in this Reader.
        if access.allowed() {
            let _scope = access.enter();
            match sync::relocate_moved_app() {
                Ok(Some(Moved::Relocated { from, approval_required })) => log::warn!(
                    "Sync moved with the app from {from}; agent registered from this bundle{}",
                    if approval_required { ", waiting for approval in System Settings → Login Items" } else { "" }
                ),
                Ok(Some(Moved::OtherCopy(helper))) => log::warn!("Sync stays with the Okilum copy whose helper is {helper}"),
                Ok(Some(Moved::NotNeeded) | None) => {}
                Err(error) => log::warn!("Sync relocation with the app failed: {error:#}"),
            }
        }
        match sync::restart_replaced_helper(&access) {
            Ok(Some(Outcome::Restarted { old, signalled, kick })) => {
                let how = if signalled {
                    "its runtime stopped, then SIGTERM so launchd restarts it from this bundle"
                } else {
                    "it exited before SIGTERM"
                };
                log::warn!("Sync helper pid {} (started {}) ran the replaced app; {how}", old.pid, old.started.0);
                if kick != Kick::Started {
                    log::warn!("Sync helper kickstart after update: {kick:?}; launchd restarts it by itself");
                }
            }
            Ok(Some(Outcome::RuntimeRunning { old })) => log::warn!("Sync helper pid {}: its runtime is still shutting down; helper not signalled, retried next launch", old.pid),
            Ok(Some(Outcome::LeftRunning { old })) => log::warn!("Sync helper pid {} still runs the replaced app after SIGTERM; left running, no SIGKILL, retried next launch", old.pid),
            Ok(Some(Outcome::Unknown(reason))) => log::warn!("Sync helper after update left running, retried next launch: {reason}"),
            Ok(Some(Outcome::Gone | Outcome::Current) | None) => {}
            Err(error) => log::warn!("Sync helper refresh after update failed: {error:#}"),
        }
    });
    if let Err(error) = spawned {
        log::warn!("Sync helper refresh after update not started: {error}");
    }
}

pub(super) fn available() -> bool {
    unsafe { okilum_updater_available() }
}
pub(super) fn check(download: bool, foreground: bool) -> bool {
    // A repeated check must not replace download progress or a ready action.
    if unsafe { okilum_updater_check(download, foreground) } {
        status::set(CheckStatus::Checking);
        true
    } else {
        false
    }
}
pub(super) fn configure_mode() {
    unsafe {
        okilum_updater_set_mode(match super::mode() {
            super::Mode::Background => 0,
            super::Mode::Ask => 1,
            super::Mode::Off => 2,
        })
    }
}
pub(super) fn beta() -> bool {
    unsafe { okilum_updater_beta() }
}
pub(super) fn set_beta(enabled: bool) {
    unsafe { okilum_updater_set_beta(enabled) }
}

pub(super) fn ready() -> bool {
    unsafe { okilum_updater_ready() }
}

static READY_PACKAGE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The version Sparkle last reported ready; a newer one replaces the notice.
pub(super) fn ready_package() -> Option<String> {
    READY_PACKAGE.lock().unwrap().clone()
}
pub(super) fn restart(_cx: &mut gpui::App) {
    super::restart_feedback::attempt();
    // Freshness is async; final save guards run in finish_requested_restart (#2679).
    unsafe { okilum_updater_restart() };
}

pub(super) fn finish_requested_restart(cx: &mut gpui::App) {
    if !unsafe { okilum_updater_guard_requested() } {
        return;
    }
    // A fresh guarded retry supersedes any deferred termination.
    reader_instance::native_restart::cancel_sparkle();
    let result = protect_verified_install(
        cx,
        unsafe { okilum_updater_restart_relaunches() },
        || {
            // #2931: record this bundle's running Sync helper before Sparkle
            // replaces the bundle; the next launch restarts exactly that one.
            #[cfg(not(test))]
            if let Err(error) = crate::reader_settings_sync::capture_helper_before_update() {
                log::warn!("Sync helper snapshot before update failed: {error:#}");
            }
            anyhow::ensure!(
                unsafe { okilum_updater_finish_restart() },
                "The update is no longer ready. Check for updates again."
            );
            Ok(())
        },
        || {},
    );
    if let Err(error) = result {
        // One text for the single update notice and the status in Settings.
        let folder = crate::reader_history::state_directory().ok();
        let reason = okilum_shell_kit::restart_refusal::text(&error, folder.as_deref());
        super::restart_feedback::record("error", &format!("{error:#}"));
        let shown = CString::new(reason.as_str()).unwrap_or_default();
        unsafe { okilum_updater_refuse_restart(shown.as_ptr()) };
        super::restart_feedback::refused(reason);
    }
}

/// Both AppKit Quit and Restart reach this boundary only after freshness. The
/// callbacks isolate the irreversible continuation; editor protection is real
/// and always reads the current GPUI editor state before committing either path.
pub(crate) fn protect_verified_install(
    cx: &mut gpui::App,
    relaunch: bool,
    commit: impl FnOnce() -> anyhow::Result<()>,
    refuse: impl FnOnce(),
) -> anyhow::Result<()> {
    #[cfg(test)]
    let directory = cx
        .try_global::<crate::reader_history::TestSessionDirectory>()
        .map(|directory| Ok(directory.0.clone()))
        .unwrap_or_else(crate::reader_history::state_directory);
    #[cfg(not(test))]
    let directory = crate::reader_history::state_directory();
    install_guard::finish(
        cx,
        crate::reader_update_restart::protect_editors,
        |cx| {
            crate::reader_ui_state::prepare_for_restart(cx)?;
            if relaunch {
                let directory = directory
                    .as_ref()
                    .map_err(|error| anyhow::anyhow!("{error:#}"))?;
                crate::reader_update_restart::persist(directory, cx)?;
            }
            Ok(())
        },
        |cx| {
            if relaunch {
                let directory = directory.as_deref().map_err(|e| anyhow::anyhow!("{e:#}"))?;
                reader_instance::native_restart::sparkle(cx, directory, commit)
            } else {
                commit().inspect(|()| reader_instance::stay_closed())
            }
        },
        |_| {
            if let Ok(directory) = &directory {
                crate::reader_update_restart::clear(directory);
            }
            refuse();
        },
    )
}

pub(super) fn can_cancel() -> bool {
    unsafe { okilum_updater_can_cancel() }
}
pub(super) fn cancel() {
    unsafe { okilum_updater_cancel() }
}

pub(super) fn abandon_preparing() {
    unsafe { okilum_updater_abandon_preparing() }
}

pub(super) fn install_authorized() -> bool {
    unsafe { okilum_updater_install_authorized() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1307: an install that never chose a channel follows stable; an
    /// explicit choice either way stays. Beta was the default, so a stable
    /// install took the next every-merge beta.
    #[test]
    fn channel_defaults_to_stable_and_keeps_an_explicit_choice() {
        unsafe { okilum_updater_forget_beta() };
        assert!(!beta(), "a fresh install follows stable");
        set_beta(true);
        assert!(beta(), "an explicit Beta choice stays");
        set_beta(false);
        assert!(!beta(), "an explicit Stable choice stays");
        unsafe { okilum_updater_forget_beta() };
        assert!(!beta());
    }

    #[test]
    fn report_15_surfaces_reopen_note_while_preparing_is_timed_out() {
        status::force_preparing_timeout_for_test();
        report(15, std::ptr::null());
        assert_eq!(
            status::get(),
            CheckStatus::Note(status::PREPARING_STUCK_RETRY_MESSAGE.into())
        );
        // Late Ready from the abandoned cycle stays ignored.
        report(5, c"9.9.9".as_ptr());
        assert_eq!(
            status::get(),
            CheckStatus::Note(status::PREPARING_STUCK_RETRY_MESSAGE.into())
        );
        // Queued retry starting after cycle completion reopens Checking.
        report(9, std::ptr::null());
        assert_eq!(status::get(), CheckStatus::Checking);
        status::set(CheckStatus::Idle);
    }

    #[test]
    fn sparkle_error_clears_closing_mark_unless_terminating() {
        reader_instance::quit_cancelled();
        unsafe { okilum_updater_set_terminating_for_test(false) };
        reader_instance::stay_closed();
        report(2, c"installer failed".as_ptr());
        assert!(!reader_instance::closing_for_update());
        reader_instance::stay_closed();
        unsafe { okilum_updater_set_terminating_for_test(true) };
        report(2, c"late error".as_ptr());
        assert!(reader_instance::closing_for_update());
        unsafe { okilum_updater_set_terminating_for_test(false) };
        reader_instance::quit_cancelled();
        status::set(CheckStatus::Idle);
    }
}
