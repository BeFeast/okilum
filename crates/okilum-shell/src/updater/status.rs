//! The latest update check's outcome, shown inline next to the check button
//! in Settings and About (#995). Nothing to do never opens a modal.
// Each platform constructs a different subset: Ready only on Windows,
// none outside the settings harness on Linux.
#![allow(dead_code)]
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Extraction is not cancellable on every backend. Bound it here so every UI
/// reaches a final state; the separate 15-second freshness watch fits the
/// remaining acceptance budget. A slow download cannot extend preparation past
/// 60 seconds from the check that started it.
pub(crate) const PREPARING_TIMEOUT: Duration = Duration::from_secs(45);
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const PREPARING_TIMEOUT_MESSAGE: &str =
    "Preparing the update is taking too long. Nothing was installed.";
pub(crate) const PREPARING_STUCK_RETRY_MESSAGE: &str =
    "The previous update is still finishing. Quit and reopen Okilum to check again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Attempt(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CheckStatus {
    Idle,
    Checking,
    Downloading(Option<u8>),
    Preparing,
    Restarting,
    /// Sparkle is waiting for application termination; another guarded attempt is available.
    RestartRetry(String),
    Relaunched,
    UpToDate(SystemTime),
    /// A newer version on the selected channel; installing is a separate action.
    Available(String),
    /// Windows: downloaded and waiting for a restart.
    Ready,
    /// A plain fact, e.g. nothing published on the channel yet.
    Note(String),
    Failed(String),
}

#[derive(Debug)]
pub(crate) struct UpdateState {
    generation: u64,
    attempt: u64,
    active_attempt: Option<u64>,
    attempt_started: Option<Instant>,
    preparing_since: Option<Instant>,
    preparing_timed_out: bool,
    pub status: CheckStatus,
    fallback_dns: bool,
    failed_last_time: bool,
}
impl UpdateState {
    pub const fn new() -> Self {
        Self {
            generation: 0,
            attempt: 0,
            active_attempt: None,
            attempt_started: None,
            preparing_since: None,
            preparing_timed_out: false,
            status: CheckStatus::Idle,
            fallback_dns: false,
            failed_last_time: false,
        }
    }

    fn publish_at(&mut self, status: CheckStatus, now: Instant) {
        self.generation += 1;
        if matches!(status, CheckStatus::Idle | CheckStatus::Checking) {
            self.fallback_dns = false;
            self.failed_last_time = false;
        }
        if matches!(status, CheckStatus::Preparing) {
            if !matches!(self.status, CheckStatus::Preparing) {
                self.preparing_since = Some(now);
            }
        } else {
            self.preparing_since = None;
        }
        if matches!(status, CheckStatus::Downloading(_)) && self.attempt_started.is_none() {
            self.attempt_started = Some(now);
        }
        if matches!(
            status,
            CheckStatus::Idle
                | CheckStatus::UpToDate(_)
                | CheckStatus::Available(_)
                | CheckStatus::Ready
                | CheckStatus::Note(_)
                | CheckStatus::Failed(_)
                | CheckStatus::Restarting
                | CheckStatus::RestartRetry(_)
                | CheckStatus::Relaunched
        ) {
            self.attempt_started = None;
        }
        self.status = status;
    }

    fn begin_attempt_at(&mut self, now: Instant) -> Attempt {
        self.attempt = self.attempt.wrapping_add(1);
        self.active_attempt = Some(self.attempt);
        self.attempt_started = Some(now);
        self.preparing_timed_out = false;
        self.publish_at(CheckStatus::Checking, now);
        Attempt(self.attempt)
    }

    pub fn set(&mut self, status: CheckStatus) {
        self.set_at(status, Instant::now());
    }

    fn set_at(&mut self, status: CheckStatus, now: Instant) {
        match status {
            CheckStatus::Checking
                if self.preparing_timed_out
                    || self.attempt_started.is_none()
                    || !matches!(
                        self.status,
                        CheckStatus::Checking
                            | CheckStatus::Downloading(_)
                            | CheckStatus::Preparing
                    ) =>
            {
                self.begin_attempt_at(now);
            }
            CheckStatus::Idle => {
                self.preparing_timed_out = false;
                self.active_attempt = None;
                self.publish_at(CheckStatus::Idle, now);
            }
            _ if self.preparing_timed_out => {}
            _ => self.publish_at(status, now),
        }
    }

    fn set_for_attempt_at(&mut self, attempt: Attempt, status: CheckStatus, now: Instant) -> bool {
        if self.active_attempt != Some(attempt.0) || self.preparing_timed_out {
            return false;
        }
        self.publish_at(status, now);
        true
    }

    fn is_current(&self, attempt: Attempt) -> bool {
        self.active_attempt == Some(attempt.0) && !self.preparing_timed_out
    }

    fn expire_preparing_at(&mut self, now: Instant) -> bool {
        if !matches!(self.status, CheckStatus::Preparing) {
            return false;
        }
        let preparing_expired = self
            .preparing_since
            .is_some_and(|since| now.saturating_duration_since(since) >= PREPARING_TIMEOUT);
        let check_expired = self
            .attempt_started
            .is_some_and(|since| now.saturating_duration_since(since) >= CHECK_TIMEOUT);
        if !preparing_expired && !check_expired {
            return false;
        }
        // Invalidate the attempt before publishing Failure. A worker or native
        // callback holding the old id cannot resurrect Preparing or Ready.
        self.active_attempt = None;
        self.preparing_timed_out = true;
        self.publish_at(CheckStatus::Failed(PREPARING_TIMEOUT_MESSAGE.into()), now);
        true
    }

    fn note_retry_blocked_at(&mut self, now: Instant) -> bool {
        if !self.preparing_timed_out {
            return false;
        }
        // Keep `preparing_timed_out` set so late callbacks from the abandoned
        // cycle stay dropped until a fresh Checking attempt begins (#3708).
        self.publish_at(CheckStatus::Note(PREPARING_STUCK_RETRY_MESSAGE.into()), now);
        true
    }

    #[cfg(target_os = "linux")]
    fn set_fallback_dns(&mut self, used: bool) {
        if self.fallback_dns != used {
            self.generation += 1;
            self.fallback_dns = used;
        }
    }
    pub fn begin_restart(&mut self) -> bool {
        if !matches!(
            self.status,
            CheckStatus::Ready | CheckStatus::RestartRetry(_)
        ) {
            return false;
        }
        self.set(CheckStatus::Restarting);
        true
    }
    pub fn relaunched(&mut self) -> bool {
        if self.status != CheckStatus::Restarting {
            return false;
        }
        self.set(CheckStatus::Relaunched);
        true
    }
}
static STATUS: Mutex<UpdateState> = Mutex::new(UpdateState::new());

pub(crate) fn set(status: CheckStatus) {
    STATUS.lock().unwrap().set(status);
}
pub(crate) fn begin_attempt() -> Attempt {
    STATUS.lock().unwrap().begin_attempt_at(Instant::now())
}
pub(crate) fn set_for_attempt(attempt: Attempt, status: CheckStatus) -> bool {
    STATUS
        .lock()
        .unwrap()
        .set_for_attempt_at(attempt, status, Instant::now())
}
pub(crate) fn is_current(attempt: Attempt) -> bool {
    STATUS.lock().unwrap().is_current(attempt)
}
pub(crate) fn expire_preparing() -> bool {
    STATUS.lock().unwrap().expire_preparing_at(Instant::now())
}
#[cfg(any(target_os = "macos", test))]
pub(crate) fn note_retry_blocked() -> bool {
    STATUS.lock().unwrap().note_retry_blocked_at(Instant::now())
}
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn force_preparing_timeout_for_test() {
    let mut state = STATUS.lock().unwrap();
    let start = Instant::now();
    let attempt = state.begin_attempt_at(start);
    let _ = state.set_for_attempt_at(attempt, CheckStatus::Preparing, start);
    let _ = state.expire_preparing_at(start + PREPARING_TIMEOUT);
}
#[cfg(windows)]
pub(crate) fn preparing_timed_out() -> bool {
    STATUS.lock().unwrap().preparing_timed_out
}
pub(crate) fn get() -> CheckStatus {
    STATUS.lock().unwrap().status.clone()
}
#[cfg(target_os = "linux")]
pub(crate) fn set_fallback_dns(used: bool) {
    STATUS.lock().unwrap().set_fallback_dns(used);
}
pub(crate) fn fallback_dns() -> bool {
    STATUS.lock().unwrap().fallback_dns
}
#[cfg(target_os = "linux")]
pub(crate) fn set_failed_last_time(failed: bool) {
    let mut state = STATUS.lock().unwrap();
    if state.failed_last_time != failed {
        state.generation += 1;
        state.failed_last_time = failed;
    }
}
pub(crate) fn failed_last_time() -> bool {
    STATUS.lock().unwrap().failed_last_time
}
pub(crate) fn begin_restart() -> bool {
    STATUS.lock().unwrap().begin_restart()
}
pub(crate) fn relaunched() -> bool {
    STATUS.lock().unwrap().relaunched()
}
/// Changes whenever the status does; the UI polls it to refresh.
pub(crate) fn generation() -> u64 {
    STATUS.lock().unwrap().generation
}

/// The inline line for a status, or None while no check has run.
pub(crate) fn text(status: &CheckStatus, now: SystemTime) -> Option<String> {
    Some(match status {
        CheckStatus::Idle => return None,
        CheckStatus::Checking => "Checking for updates…".into(),
        CheckStatus::UpToDate(at) => {
            let ago = now.duration_since(*at).unwrap_or_default();
            format!("Up to date · checked {}", elapsed(ago))
        }
        CheckStatus::Available(version) => format!("Okilum {version} is available — download?"),
        CheckStatus::Downloading(Some(percent)) => format!("Downloading update · {percent}%"),
        CheckStatus::Downloading(None) => "Downloading update…".into(),
        CheckStatus::Preparing => "Preparing update…".into(),
        CheckStatus::Restarting => "Restarting to install update…".into(),
        CheckStatus::RestartRetry(reason) => {
            if reason.is_empty() {
                "Waiting for Okilum to quit. You can try Restart now again.".into()
            } else {
                reason.clone()
            }
        }
        CheckStatus::Relaunched => "Update installed".into(),
        CheckStatus::Ready => "Update ready to install".into(),
        CheckStatus::Note(note) => note.clone(),
        CheckStatus::Failed(error) => format!("Couldn’t check for updates: {error}"),
    })
}

/// The inline status line, annotated when the check/download resolved via DoH fallback (#3472).
pub(crate) fn text_with_dns(
    status: &CheckStatus,
    used_fallback_dns: bool,
    now: SystemTime,
) -> Option<String> {
    let mut line = text(status, now)?;
    if failed_last_time() && matches!(status, CheckStatus::Available(_) | CheckStatus::Ready) {
        line.push_str(" This update failed to open last time.");
    }
    if used_fallback_dns
        && matches!(
            status,
            CheckStatus::UpToDate(_)
                | CheckStatus::Available(_)
                | CheckStatus::Downloading(_)
                | CheckStatus::Preparing
                | CheckStatus::Ready
                | CheckStatus::Restarting
        )
    {
        line.push_str(" · via fallback DNS");
    }
    Some(line)
}

pub(crate) fn in_flight() -> bool {
    matches!(
        get(),
        CheckStatus::Checking
            | CheckStatus::Downloading(_)
            | CheckStatus::Preparing
            | CheckStatus::Restarting
    )
}

pub(crate) fn can_retry(status: &CheckStatus) -> bool {
    matches!(status, CheckStatus::Failed(_))
}

/// Visible progress and actions share this projection on every platform.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProgressView {
    pub percent: Option<u8>,
    pub restart: bool,
}
pub(crate) fn progress(status: &CheckStatus) -> Option<ProgressView> {
    match status {
        CheckStatus::Downloading(percent) => Some(ProgressView {
            percent: percent.map(|p| p.min(100)),
            restart: false,
        }),
        CheckStatus::Checking | CheckStatus::Preparing | CheckStatus::Restarting => {
            Some(ProgressView {
                percent: None,
                restart: false,
            })
        }
        CheckStatus::Ready | CheckStatus::RestartRetry(_) => Some(ProgressView {
            percent: Some(100),
            restart: true,
        }),
        _ => None,
    }
}

fn elapsed(ago: Duration) -> String {
    match ago.as_secs() {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", ago.as_secs() / 60),
        secs => format!("{} h ago", secs / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn lines_name_each_outcome_and_idle_shows_nothing() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
        let at = |secs| now - Duration::from_secs(secs);
        assert_eq!(text(&CheckStatus::Idle, now), None);
        for (status, line) in [
            (CheckStatus::Checking, "Checking for updates…"),
            (
                CheckStatus::UpToDate(at(5)),
                "Up to date · checked just now",
            ),
            (
                CheckStatus::UpToDate(at(600)),
                "Up to date · checked 10 min ago",
            ),
            (
                CheckStatus::UpToDate(at(7200)),
                "Up to date · checked 2 h ago",
            ),
            (
                CheckStatus::Available("0.1.9999".into()),
                "Okilum 0.1.9999 is available — download?",
            ),
            (CheckStatus::Ready, "Update ready to install"),
            (
                CheckStatus::Failed("offline".into()),
                "Couldn’t check for updates: offline",
            ),
        ] {
            assert_eq!(text(&status, now).as_deref(), Some(line));
        }
        // A clock that moved backwards still reads as just now.
        assert_eq!(
            text(&CheckStatus::UpToDate(now + Duration::from_secs(30)), now).as_deref(),
            Some("Up to date · checked just now")
        );
    }

    #[test]
    fn every_change_advances_the_generation() {
        let before = generation();
        set(CheckStatus::Checking);
        set(CheckStatus::Checking);
        assert_eq!(generation(), before + 2);
        assert_eq!(get(), CheckStatus::Checking);
        set(CheckStatus::Idle);
    }

    #[test]
    fn preparing_deadline_fails_with_retry_and_rejects_a_stale_ready() {
        let start = Instant::now();
        let mut state = UpdateState::new();
        let attempt = state.begin_attempt_at(start);
        assert!(state.set_for_attempt_at(attempt, CheckStatus::Downloading(Some(100)), start));
        assert!(state.set_for_attempt_at(
            attempt,
            CheckStatus::Preparing,
            start + Duration::from_secs(5),
        ));
        assert!(!state.expire_preparing_at(start + PREPARING_TIMEOUT));
        assert!(state.expire_preparing_at(start + Duration::from_secs(5) + PREPARING_TIMEOUT));
        assert_eq!(
            state.status,
            CheckStatus::Failed(PREPARING_TIMEOUT_MESSAGE.into())
        );
        assert!(can_retry(&state.status));
        assert_eq!(progress(&state.status), None);
        assert!(!state.begin_restart());

        assert!(!state.set_for_attempt_at(
            attempt,
            CheckStatus::Ready,
            start + Duration::from_secs(55),
        ));
        let retry = state.begin_attempt_at(start + Duration::from_secs(56));
        assert!(!state.set_for_attempt_at(
            attempt,
            CheckStatus::Ready,
            start + Duration::from_secs(57),
        ));
        assert_eq!(state.status, CheckStatus::Checking);
        assert!(
            state.set_for_attempt_at(retry, CheckStatus::Ready, start + Duration::from_secs(58),),
            "positive control: a fresh attempt can still become Ready"
        );
    }

    #[test]
    fn stuck_preparing_retry_shows_reopen_note_and_still_rejects_stale_callbacks() {
        let start = Instant::now();
        let mut state = UpdateState::new();
        assert!(
            !state.note_retry_blocked_at(start),
            "negative control: note_retry_blocked is a no-op outside preparing timeout"
        );

        let attempt = state.begin_attempt_at(start);
        assert!(state.set_for_attempt_at(
            attempt,
            CheckStatus::Preparing,
            start + Duration::from_secs(1),
        ));
        assert!(state.expire_preparing_at(start + Duration::from_secs(1) + PREPARING_TIMEOUT));
        assert!(can_retry(&state.status));

        let retry_at = start + Duration::from_secs(50);
        assert!(
            state.note_retry_blocked_at(retry_at),
            "retry behind a stuck cycle must surface visible guidance"
        );
        assert_eq!(
            state.status,
            CheckStatus::Note(PREPARING_STUCK_RETRY_MESSAGE.into())
        );
        assert!(text(&state.status, SystemTime::now())
            .unwrap()
            .contains("Quit and reopen Okilum to check again"));
        assert!(!can_retry(&state.status));
        assert_eq!(progress(&state.status), None);

        // Late callbacks from the abandoned cycle are still dropped.
        state.set_at(CheckStatus::Ready, retry_at + Duration::from_secs(1));
        assert!(!state.set_for_attempt_at(
            attempt,
            CheckStatus::Ready,
            retry_at + Duration::from_secs(2),
        ));
        assert_eq!(
            state.status,
            CheckStatus::Note(PREPARING_STUCK_RETRY_MESSAGE.into())
        );

        // Positive control: if the abandoned cycle eventually finishes and
        // starts the queued Retry (Checking), the state machine reopens.
        state.set_at(CheckStatus::Checking, retry_at + Duration::from_secs(3));
        assert_eq!(state.status, CheckStatus::Checking);
        state.set_at(CheckStatus::Ready, retry_at + Duration::from_secs(4));
        assert_eq!(state.status, CheckStatus::Ready);
    }

    #[test]
    fn slow_download_cannot_extend_preparing_past_the_check_deadline() {
        let start = Instant::now();
        let mut state = UpdateState::new();
        let attempt = state.begin_attempt_at(start);
        assert!(state.set_for_attempt_at(
            attempt,
            CheckStatus::Preparing,
            start + Duration::from_secs(30),
        ));
        assert!(!state.expire_preparing_at(start + Duration::from_secs(59)));
        assert!(state.expire_preparing_at(start + CHECK_TIMEOUT));
        assert_eq!(
            state.status,
            CheckStatus::Failed(PREPARING_TIMEOUT_MESSAGE.into())
        );
    }

    #[test]
    fn ask_mode_download_gets_a_fresh_deadline_after_available() {
        let start = Instant::now();
        let mut state = UpdateState::new();
        let attempt = state.begin_attempt_at(start);
        assert!(state.set_for_attempt_at(
            attempt,
            CheckStatus::Available("0.1.9999".into()),
            start + Duration::from_secs(1),
        ));
        // A later user action can continue in the native driver without a new
        // Checking callback. Its download clock starts here, not at discovery.
        state.set_at(
            CheckStatus::Downloading(Some(0)),
            start + Duration::from_secs(120),
        );
        state.set_at(CheckStatus::Preparing, start + Duration::from_secs(121));
        assert!(!state.expire_preparing_at(start + Duration::from_secs(121)));
        assert!(state.expire_preparing_at(start + Duration::from_secs(166)));
    }

    #[test]
    fn restarting_does_not_inherit_the_old_check_deadline() {
        let start = Instant::now();
        let mut state = UpdateState::new();
        state.set_at(CheckStatus::Checking, start);
        state.set_at(CheckStatus::Restarting, start + Duration::from_secs(90));
        state.set_at(CheckStatus::Preparing, start + Duration::from_secs(91));
        assert!(!state.expire_preparing_at(start + Duration::from_secs(91)));
        assert!(state.expire_preparing_at(start + Duration::from_secs(136)));
    }

    #[test]
    fn fallback_dns_annotation_appears_on_resolved_outcomes_only() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
        assert_eq!(
            text_with_dns(&CheckStatus::UpToDate(now), true, now).as_deref(),
            Some("Up to date · checked just now · via fallback DNS")
        );
        assert_eq!(
            text_with_dns(&CheckStatus::Available("0.1.9999".into()), true, now).as_deref(),
            Some("Okilum 0.1.9999 is available — download? · via fallback DNS")
        );
        assert_eq!(
            text_with_dns(&CheckStatus::Ready, true, now).as_deref(),
            Some("Update ready to install · via fallback DNS")
        );
        assert_eq!(
            text_with_dns(&CheckStatus::Failed("offline".into()), true, now).as_deref(),
            Some("Couldn’t check for updates: offline")
        );
        assert_eq!(
            text_with_dns(&CheckStatus::Checking, true, now).as_deref(),
            Some("Checking for updates…")
        );
        for status in [
            CheckStatus::Note("Update cancelled".into()),
            CheckStatus::RestartRetry("Restart was refused".into()),
            CheckStatus::Relaunched,
        ] {
            assert_eq!(text_with_dns(&status, true, now), text(&status, now));
        }
        assert_eq!(
            text_with_dns(&CheckStatus::UpToDate(now), false, now).as_deref(),
            Some("Up to date · checked just now")
        );
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;
    #[test]
    fn refused_restart_restores_progress_and_requires_another_explicit_action() {
        let mut state = UpdateState::new();
        state.set(CheckStatus::Ready);
        assert!(state.begin_restart());
        state.set(CheckStatus::RestartRetry(String::new()));
        assert_eq!(
            progress(&state.status),
            Some(ProgressView {
                percent: Some(100),
                restart: true
            })
        );
        assert!(text(&state.status, SystemTime::now())
            .unwrap()
            .contains("try Restart now again"));
        assert!(
            !state.relaunched(),
            "remaining open is not a completed installation"
        );
        assert!(state.begin_restart());
        assert!(
            !state.begin_restart(),
            "a double click cannot authorize another attempt"
        );
        state.set(CheckStatus::Note("Update cancelled".into()));
        assert!(!state.begin_restart());
        assert_eq!(progress(&state.status), None);
    }

    #[test]
    fn idle_download_prepare_ready_restart_and_relaunch_projection() {
        let mut state = UpdateState::new();
        assert!(!state.begin_restart());
        assert!(!state.relaunched());
        assert_eq!(progress(&state.status), None);
        for value in [0, 25, 99, 100] {
            state.set(CheckStatus::Downloading(Some(value)));
            assert!(!state.begin_restart());
            let status = state.status.clone();
            assert_eq!(
                progress(&status),
                Some(ProgressView {
                    percent: Some(value),
                    restart: false
                })
            );
            assert!(text(&status, SystemTime::now())
                .unwrap()
                .contains(&format!("{value}%")));
        }
        assert_eq!(
            progress(&CheckStatus::Preparing),
            Some(ProgressView {
                percent: None,
                restart: false
            })
        );
        assert_eq!(
            progress(&CheckStatus::Ready),
            Some(ProgressView {
                percent: Some(100),
                restart: true
            })
        );
        assert_eq!(
            progress(&CheckStatus::Restarting),
            Some(ProgressView {
                percent: None,
                restart: false
            })
        );
        state.set(CheckStatus::Preparing);
        assert!(!state.begin_restart());
        state.set(CheckStatus::Ready);
        assert!(state.begin_restart());
        assert!(
            !state.begin_restart(),
            "one explicit restart per ready package"
        );
        assert!(
            state.relaunched(),
            "the backend confirms relaunch after restart"
        );
        assert!(!state.relaunched());
        assert_eq!(progress(&state.status), None);
        assert_eq!(progress(&CheckStatus::Failed("offline".into())), None);
    }
}
