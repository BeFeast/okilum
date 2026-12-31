//! Coordinates in-flight Linux AppImage update checks and the waiting staged
//! update against a late refusal arriving from the helper's relaunch (#4289).
//!
//! Every transition runs under one mutex so an automatic check that is already
//! past its last poll of the hold cannot slip through and overwrite the refusal
//! status or notice, and a manual click arriving while a suppressed check is
//! still winding down is never lost.
use crate::failed_update::{
    decide_release, BuildIdentity, FailedUpdate, FailedUpdateTracker, ReleasePolicy,
    RollbackEventOutcome,
};
use crate::Release;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

/// Result of deciding how an active check handles a discovered release under
/// [`RefusalGuard`]'s lock (#4314).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardDecision {
    /// Suppressed or skipped a remembered failed build on an automatic check.
    Done,
    /// Proceed with the discovered release.
    Proceed {
        should_download: bool,
        failed_last_time: bool,
    },
}

/// A manual check wish queued while a suppressed automatic check winds down.
/// Carries the policy download mode and explicit download permission separately
/// so a queued Background "Check for Updates" does not auto-download a failed
/// build (#4314).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueuedManual {
    pub download: bool,
    pub explicit_download: bool,
}

/// Identifies one in-flight update check within [`RefusalGuard`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckId(u64);

/// Outcome of requesting a check under [`RefusalGuard`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeginCheck {
    /// This caller claimed the busy gate and must run the check.
    Started(CheckId),
    /// A suppressed automatic check is winding down; this manual wish was
    /// queued and will start once the worker calls [`RefusalGuard::end`].
    Queued,
    /// Another non-suppressed operation already owns the busy gate.
    Busy,
}

/// What status the UI should hold right after a launch refusal arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefuseStatus {
    /// Keep the current status (a user-requested check, queued manual check,
    /// or user-clicked Restart is in progress).
    Keep,
    /// Restore `Ready` (a user-requested stage is still waiting, and a
    /// suppressed automatic check had overwritten the status with `Checking`).
    RestoreReady,
    /// Show the refusal reason (no user-requested work or stage remains).
    Refused,
}

/// Derived UI action passed to [`RefusalGuard::refuse`]'s callback under the lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefuseOutcome {
    pub status: RefuseStatus,
    /// True when no user-requested update remains, so stale "Update ready"
    /// notices from a dropped automatic stage must be cleared in other windows.
    pub clear_other_windows: bool,
}

/// Outcome of checking whether a discovered release matches the waiting stage.
pub enum StageClaim<S> {
    /// This automatic check was suppressed by a refusal.
    Suppressed,
    /// The waiting stage already matches the discovered release.
    Unchanged,
    /// Same build number with a different signed identity.
    BuildConflict,
    /// Proceed with `previous` (if any) as the superseded stage.
    Replace(Option<S>),
}

/// UI status/feedback transition emitted under [`RefusalGuard`]'s lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckNotice {
    Checking,
    Available { version: String, replacing: bool },
    AvailableFailedLastTime { version: String, replacing: bool },
    StartDownload { replacing: bool },
    Progress(u8),
    Cancelled { replacing: bool },
    Ready { replacing: bool },
    ReadyFailedLastTime { replacing: bool },
    SkippedFailed,
    UpToDate { had_pending: bool },
    Failed { reason: String, replacing: bool },
}

impl CheckNotice {
    pub fn failed_last_time(&self) -> bool {
        matches!(
            self,
            Self::AvailableFailedLastTime { .. } | Self::ReadyFailedLastTime { .. }
        )
    }

    /// Optional user-facing offer/cancellation message when replacing a stage.
    pub fn offer_message(&self) -> Option<String> {
        match self {
            Self::Available {
                version,
                replacing: true,
            } => Some(format!(
                "An update ({version}) is available. Download it to update."
            )),
            Self::AvailableFailedLastTime { version, .. } => Some(format!(
                "An update ({version}) is available. {}",
                crate::failed_update::FAILED_LAST_TIME_SENTENCE
            )),
            Self::Cancelled { replacing: true } => {
                Some("Update cancelled. Nothing was installed.".into())
            }
            Self::UpToDate { had_pending: true } => {
                Some("The update offer changed. No newer update is currently available.".into())
            }
            _ => None,
        }
    }
}

struct ActiveCheck {
    id: u64,
    manual: bool,
    explicit_download: bool,
    /// True once the worker has already chosen its post-discovery outcome
    /// without starting a download (e.g. SkipFailedAuto or Available-only),
    /// so a late manual/Download click queues a follow-up instead of being lost.
    decided: bool,
    suppressed: bool,
    release: Option<BuildIdentity>,
    download: Option<Arc<AtomicBool>>,
}

struct Inner<S> {
    next_id: u64,
    active: Option<ActiveCheck>,
    /// A manual check requested while a suppressed automatic check was still
    /// finishing; download mode and explicit download permission merge
    /// independently.
    queued_manual: Option<QueuedManual>,
    /// The waiting staged update and whether it was requested by the user
    /// (manual check, explicit download, or clicked Restart).
    pending: Option<(S, bool)>,
}

/// Serializes check publication, download cancellation, queued manual retries
/// and late launch refusals under one lock. Discarded stages are always dropped
/// outside the lock.
pub struct RefusalGuard<S> {
    inner: Mutex<Inner<S>>,
}

impl<S> Default for RefusalGuard<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> RefusalGuard<S> {
    pub const fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                next_id: 0,
                active: None,
                queued_manual: None,
                pending: None,
            }),
        }
    }

    /// Start tracking a check, or queue a manual wish when a suppressed
    /// automatic check is still releasing the busy gate.
    pub fn begin_or_queue(
        &self,
        download: bool,
        manual: bool,
        claim_busy: impl FnOnce() -> bool,
        publish: impl FnOnce(CheckNotice),
    ) -> BeginCheck {
        self.begin_or_queue_with_explicit(download, manual, download, claim_busy, publish)
    }

    /// Same as [`Self::begin_or_queue`], carrying `download` (policy mode) and
    /// `explicit_download` (user clicked Download / Restart) separately (#4314).
    pub fn begin_or_queue_with_explicit(
        &self,
        download: bool,
        manual: bool,
        explicit_download: bool,
        claim_busy: impl FnOnce() -> bool,
        publish: impl FnOnce(CheckNotice),
    ) -> BeginCheck {
        let mut inner = self.inner.lock().unwrap();
        if manual {
            if let Some((_, pending_manual)) = inner.pending.as_mut() {
                *pending_manual = true;
            }
            if let Some(active) = inner.active.as_mut() {
                if active.suppressed || active.decided {
                    let prev = inner.queued_manual.unwrap_or(QueuedManual {
                        download: false,
                        explicit_download: false,
                    });
                    inner.queued_manual = Some(QueuedManual {
                        download: prev.download || download,
                        explicit_download: prev.explicit_download || explicit_download,
                    });
                    publish(CheckNotice::Checking);
                    return BeginCheck::Queued;
                }
                active.manual = true;
                active.explicit_download |= explicit_download;
                return BeginCheck::Busy;
            }
        }
        if !claim_busy() {
            return BeginCheck::Busy;
        }
        inner.next_id = inner.next_id.wrapping_add(1);
        let id = inner.next_id;
        inner.active = Some(ActiveCheck {
            id,
            manual,
            explicit_download,
            decided: false,
            suppressed: false,
            release: None,
            download: None,
        });
        publish(CheckNotice::Checking);
        BeginCheck::Started(CheckId(id))
    }

    /// The user explicitly asked to check, download, or restart: keep any
    /// non-suppressed in-flight check or waiting stage from being suppressed.
    pub fn promote_to_manual(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(active) = inner.active.as_mut() {
            if !active.suppressed {
                active.manual = true;
                active.explicit_download = true;
            }
        }
        if let Some((_, manual)) = inner.pending.as_mut() {
            *manual = true;
        }
    }

    /// Finish tracking a check and release the busy gate under the lock so no
    /// manual click can land between clearing `active` and freeing `busy`.
    /// Returns `Some(download)` when a manual check was queued while suppressed.
    pub fn end(&self, id: CheckId, release_busy: impl FnOnce()) -> Option<bool> {
        self.end_queued(id, release_busy).map(|q| q.download)
    }

    /// Same as [`Self::end`], preserving both `download` and `explicit_download`.
    pub fn end_queued(&self, id: CheckId, release_busy: impl FnOnce()) -> Option<QueuedManual> {
        let mut inner = self.inner.lock().unwrap();
        if inner.active.as_ref().is_some_and(|c| c.id == id.0) {
            inner.active = None;
        }
        let queued = inner.queued_manual.take();
        release_busy();
        queued
    }

    pub fn suppressed(&self, id: CheckId) -> bool {
        let inner = self.inner.lock().unwrap();
        Self::is_suppressed(&inner, id)
    }

    /// Compare a discovered release with the waiting stage under the lock.
    pub fn claim_stage(
        &self,
        id: CheckId,
        matches: impl FnOnce(&S) -> bool,
        same_build: impl FnOnce(&S) -> bool,
        publish: impl FnOnce(CheckNotice),
    ) -> StageClaim<S> {
        self.claim_stage_with_failure(id, false, matches, same_build, publish)
    }

    /// Same as [`Self::claim_stage`], publishing [`CheckNotice::ReadyFailedLastTime`]
    /// once under the lock when an unchanged stage previously failed to open (#4314).
    pub fn claim_stage_with_failure(
        &self,
        id: CheckId,
        failed_last_time: bool,
        matches: impl FnOnce(&S) -> bool,
        same_build: impl FnOnce(&S) -> bool,
        publish: impl FnOnce(CheckNotice),
    ) -> StageClaim<S> {
        let mut inner = self.inner.lock().unwrap();
        if Self::is_suppressed(&inner, id) {
            return StageClaim::Suppressed;
        }
        let manual = inner.active.as_ref().is_some_and(|c| c.manual);
        // A retained stage owns the install lock. Rechecking an unchanged signed
        // identity must neither acquire it again nor download the archive again (#2706).
        if inner
            .pending
            .as_ref()
            .is_some_and(|(staged, _)| matches(staged))
        {
            if manual {
                if let Some((_, pending_manual)) = inner.pending.as_mut() {
                    *pending_manual = true;
                }
            }
            publish(if failed_last_time {
                CheckNotice::ReadyFailedLastTime { replacing: false }
            } else {
                CheckNotice::Ready { replacing: false }
            });
            return StageClaim::Unchanged;
        }
        // Keep the authenticated old identity as evidence of the conflict. Neither
        // a retry nor a timer can silently choose different bytes for that same build.
        if inner
            .pending
            .as_ref()
            .is_some_and(|(staged, _)| same_build(staged))
        {
            return StageClaim::BuildConflict;
        }
        let previous = inner.pending.take();
        if let Some((_, true)) = previous {
            if let Some(active) = inner.active.as_mut() {
                active.manual = true;
            }
        }
        StageClaim::Replace(previous.map(|(staged, _)| staged))
    }

    /// Emit [`CheckNotice::Available`] under the lock if not suppressed.
    pub fn publish_available(
        &self,
        id: CheckId,
        version: String,
        replacing: bool,
        publish: impl FnOnce(CheckNotice),
    ) {
        let inner = self.inner.lock().unwrap();
        if !Self::is_suppressed(&inner, id) {
            publish(CheckNotice::Available { version, replacing });
        }
    }

    /// Emit [`CheckNotice::Available`] or [`CheckNotice::AvailableFailedLastTime`]
    /// under the lock if not suppressed.
    pub fn publish_available_outcome(
        &self,
        id: CheckId,
        version: String,
        replacing: bool,
        failed_last_time: bool,
        publish: impl FnOnce(CheckNotice),
    ) {
        let inner = self.inner.lock().unwrap();
        if !Self::is_suppressed(&inner, id) {
            publish(if failed_last_time {
                CheckNotice::AvailableFailedLastTime { version, replacing }
            } else {
                CheckNotice::Available { version, replacing }
            });
        }
    }

    /// Single decision point under `GUARD`'s lock for automatic, manual, and
    /// explicit-download checks against the remembered failed build (#4314).
    ///
    /// Records the discovered release on the active check so a late forwarded
    /// rollback can cancel an in-flight automatic download of the failed build,
    /// and marks non-downloading outcomes `decided` so a late click queues.
    pub fn decide_release(
        &self,
        id: CheckId,
        release: &Release,
        failed: &FailedUpdateTracker,
        policy_download: bool,
        stage_matches: impl Fn(&S, &FailedUpdate) -> bool,
        publish: impl FnOnce(CheckNotice),
    ) -> GuardDecision {
        let mut dropped: Option<S> = None;
        let decision = {
            let mut inner = self.inner.lock().unwrap();
            if Self::is_suppressed(&inner, id) {
                return GuardDecision::Done;
            }
            let (manual, explicit_download) = {
                let active = inner.active.as_mut().unwrap();
                active.release = Some(BuildIdentity::from_release(release));
                (active.manual, active.explicit_download)
            };
            let current_failed = failed.current();
            match decide_release(current_failed.as_ref(), release, manual, explicit_download) {
                ReleasePolicy::SkipFailedAuto => {
                    inner.active.as_mut().unwrap().decided = true;
                    if let Some(f) = current_failed.as_ref() {
                        if inner
                            .pending
                            .as_ref()
                            .is_some_and(|(s, m)| !*m && stage_matches(s, f))
                        {
                            dropped = inner.pending.take().map(|(s, _)| s);
                        }
                    }
                    publish(CheckNotice::SkippedFailed);
                    GuardDecision::Done
                }
                ReleasePolicy::OfferFailedManual { download } => {
                    if !download {
                        inner.active.as_mut().unwrap().decided = true;
                    }
                    GuardDecision::Proceed {
                        should_download: download,
                        failed_last_time: true,
                    }
                }
                ReleasePolicy::Proceed => {
                    let should_download = policy_download || explicit_download;
                    if !should_download {
                        inner.active.as_mut().unwrap().decided = true;
                    }
                    GuardDecision::Proceed {
                        should_download,
                        failed_last_time: false,
                    }
                }
            }
        };
        drop(dropped);
        decision
    }

    /// Record a rollback under `GUARD`'s lock: installs/reloads the failed-build
    /// record, suppresses and cancels any automatic in-flight check/download of
    /// that failed build, drops any automatic waiting stage of that failed build
    /// (preserving newer builds and user-requested work), and calls `publish`
    /// with the derived status/window outcome (#4314).
    pub fn rollback_failed_build(
        &self,
        restart_requested: bool,
        load_failed: impl FnOnce() -> (Option<FailedUpdate>, RollbackEventOutcome),
        stage_matches: impl Fn(&S, &FailedUpdate) -> bool,
        publish: impl FnOnce(RefuseOutcome, RollbackEventOutcome),
    ) {
        let dropped = {
            let mut inner = self.inner.lock().unwrap();
            let (failed, event) = load_failed();
            let mut suppressed_active = false;
            if let Some(active) = inner.active.as_mut() {
                if !active.manual {
                    let matches_active = match failed.as_ref() {
                        None => true,
                        Some(f) => active
                            .release
                            .as_ref()
                            .is_some_and(|r| f.matches_identity(r)),
                    };
                    if matches_active {
                        active.suppressed = true;
                        suppressed_active = true;
                        if let Some(token) = active.download.as_ref() {
                            token.store(true, Ordering::Release);
                        }
                    }
                }
            }
            let mut dropped = None;
            let should_drop_pending = inner.pending.as_ref().is_some_and(|(s, manual)| {
                !*manual && failed.as_ref().is_none_or(|f| stage_matches(s, f))
            });
            if should_drop_pending {
                dropped = inner.pending.take().map(|(s, _)| s);
            }
            let active_kept = inner.active.as_ref().is_some_and(|c| !c.suppressed);
            let pending_kept = inner.pending.is_some();
            let outcome = if active_kept || inner.queued_manual.is_some() || restart_requested {
                RefuseOutcome {
                    status: RefuseStatus::Keep,
                    clear_other_windows: false,
                }
            } else if pending_kept {
                RefuseOutcome {
                    status: if suppressed_active {
                        RefuseStatus::RestoreReady
                    } else {
                        RefuseStatus::Keep
                    },
                    clear_other_windows: false,
                }
            } else {
                RefuseOutcome {
                    status: RefuseStatus::Refused,
                    clear_other_windows: dropped.is_some(),
                }
            };
            publish(outcome, event);
            dropped
        };
        drop(dropped);
    }

    /// Automatic check skipped the remembered failed build without downloading
    /// or offering it (#4314).
    ///
    /// Returns `false`, without a notice, when the user asked for a check while
    /// this one was running: they must get an answer, so the caller offers it.
    pub fn publish_skipped_failed(&self, id: CheckId, publish: impl FnOnce(CheckNotice)) -> bool {
        let inner = self.inner.lock().unwrap();
        if Self::is_suppressed(&inner, id) {
            return true;
        }
        if inner
            .active
            .as_ref()
            .is_some_and(|c| c.id == id.0 && c.manual)
        {
            return false;
        }
        publish(CheckNotice::SkippedFailed);
        true
    }

    /// Attach a download cancellation token under the lock. Returns `false`
    /// (and cancels the token) if this check was already suppressed.
    pub fn begin_download(
        &self,
        id: CheckId,
        token: Arc<AtomicBool>,
        replacing: bool,
        publish: impl FnOnce(CheckNotice),
    ) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if Self::is_suppressed(&inner, id) {
            token.store(true, Ordering::Release);
            return false;
        }
        if let Some(active) = inner.active.as_mut() {
            active.download = Some(token);
        }
        publish(CheckNotice::StartDownload { replacing });
        true
    }

    /// Report download progress under the lock if active and not cancelled.
    pub fn progress(
        &self,
        id: CheckId,
        token: &AtomicBool,
        percent: u8,
        publish: impl FnOnce(CheckNotice),
    ) {
        let inner = self.inner.lock().unwrap();
        if !Self::is_suppressed(&inner, id) && !token.load(Ordering::Acquire) {
            publish(CheckNotice::Progress(percent));
        }
    }

    /// Publish or discard a finished download under the lock. If suppressed by
    /// a refusal, drops the stage silently without emitting any notice.
    pub fn finish_download<E: std::fmt::Display>(
        &self,
        id: CheckId,
        staged: Result<S, E>,
        cancelled: bool,
        replacing: bool,
        publish: impl FnOnce(CheckNotice),
    ) {
        self.finish_download_with_failure(id, staged, cancelled, replacing, false, publish);
    }

    /// Same as [`Self::finish_download`], noting when the downloaded build
    /// previously failed to open (#4314).
    pub fn finish_download_with_failure<E: std::fmt::Display>(
        &self,
        id: CheckId,
        staged: Result<S, E>,
        cancelled: bool,
        replacing: bool,
        failed_last_time: bool,
        publish: impl FnOnce(CheckNotice),
    ) {
        let mut discarded: Option<S> = None;
        {
            let mut inner = self.inner.lock().unwrap();
            let suppressed = Self::is_suppressed(&inner, id);
            let manual = inner.active.as_ref().is_some_and(|c| c.manual);
            if let Some(active) = inner.active.as_mut().filter(|c| c.id == id.0) {
                active.download = None;
            }
            if suppressed {
                discarded = staged.ok();
            } else if cancelled {
                discarded = staged.ok();
                publish(CheckNotice::Cancelled { replacing });
            } else {
                match staged {
                    Ok(staged) => {
                        discarded = inner.pending.replace((staged, manual)).map(|(s, _)| s);
                        publish(if failed_last_time {
                            CheckNotice::ReadyFailedLastTime { replacing }
                        } else {
                            CheckNotice::Ready { replacing }
                        });
                    }
                    Err(error) => publish(CheckNotice::Failed {
                        reason: format!("{error}. The original AppImage has been retained."),
                        replacing,
                    }),
                }
            }
        }
        drop(discarded);
    }

    /// Publish an up-to-date result under the lock, dropping any stale stage.
    pub fn publish_up_to_date(&self, id: CheckId, publish: impl FnOnce(CheckNotice)) {
        let discarded = {
            let mut inner = self.inner.lock().unwrap();
            if Self::is_suppressed(&inner, id) {
                return;
            }
            if let Some(active) = inner.active.as_mut().filter(|c| c.id == id.0) {
                active.decided = true;
            }
            let old = inner.pending.take().map(|(s, _)| s);
            publish(CheckNotice::UpToDate {
                had_pending: old.is_some(),
            });
            old
        };
        drop(discarded);
    }

    /// Publish an error under the lock if not suppressed.
    pub fn publish_error(
        &self,
        id: CheckId,
        reason: String,
        replacing: bool,
        publish: impl FnOnce(CheckNotice),
    ) {
        let inner = self.inner.lock().unwrap();
        if !Self::is_suppressed(&inner, id) {
            publish(CheckNotice::Failed { reason, replacing });
        }
    }

    /// Record a helper refusal under the lock:
    /// - Suppresses and cancels any in-flight automatic check.
    /// - Drops any waiting stage from an automatic check (releasing its lock).
    /// - Preserves any in-flight, queued, or waiting user-requested check/stage
    ///   and any user-clicked Restart (`restart_requested`).
    /// - Derives the true post-refusal status and calls `publish(outcome)`
    ///   while holding the lock.
    pub fn refuse(&self, restart_requested: bool, publish: impl FnOnce(RefuseOutcome)) {
        let dropped = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(active) = inner.active.as_mut() {
                if !active.manual {
                    active.suppressed = true;
                    if let Some(token) = active.download.as_ref() {
                        token.store(true, Ordering::Release);
                    }
                }
            }
            let mut dropped = None;
            if inner.pending.as_ref().is_some_and(|(_, manual)| !manual) {
                dropped = inner.pending.take().map(|(s, _)| s);
            }
            let outcome = Self::derive_refuse_outcome(&inner, restart_requested);
            publish(outcome);
            dropped
        };
        drop(dropped);
    }

    fn derive_refuse_outcome(inner: &Inner<S>, restart_requested: bool) -> RefuseOutcome {
        let active_manual = inner
            .active
            .as_ref()
            .is_some_and(|c| c.manual && !c.suppressed);
        let pending_manual = inner.pending.as_ref().is_some_and(|(_, manual)| *manual);
        if active_manual || inner.queued_manual.is_some() || restart_requested {
            RefuseOutcome {
                status: RefuseStatus::Keep,
                clear_other_windows: false,
            }
        } else if pending_manual {
            RefuseOutcome {
                status: RefuseStatus::RestoreReady,
                clear_other_windows: false,
            }
        } else {
            RefuseOutcome {
                status: RefuseStatus::Refused,
                clear_other_windows: true,
            }
        }
    }

    pub fn is_ready(&self) -> bool {
        self.inner.lock().unwrap().pending.is_some()
    }

    pub fn map_pending<R>(&self, f: impl FnOnce(&S) -> R) -> Option<R> {
        self.inner
            .lock()
            .unwrap()
            .pending
            .as_ref()
            .map(|(staged, _)| f(staged))
    }

    pub fn take_pending(&self) -> Option<S> {
        self.inner
            .lock()
            .unwrap()
            .pending
            .take()
            .map(|(staged, _)| staged)
    }

    pub fn set_pending(&self, staged: S, manual: bool) {
        let old = self
            .inner
            .lock()
            .unwrap()
            .pending
            .replace((staged, manual))
            .map(|(s, _)| s);
        drop(old);
    }

    fn is_suppressed(inner: &Inner<S>, id: CheckId) -> bool {
        inner
            .active
            .as_ref()
            .is_none_or(|c| c.id != id.0 || c.suppressed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    /// Tracks whether a staged update was dropped (releasing its install lock).
    struct Stage {
        dropped: Arc<AtomicBool>,
    }

    impl Stage {
        fn new() -> (Self, Arc<AtomicBool>) {
            let dropped = Arc::new(AtomicBool::new(false));
            (
                Self {
                    dropped: dropped.clone(),
                },
                dropped,
            )
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Status {
        Idle,
        Notice(CheckNotice),
        Refused(&'static str),
    }

    struct Harness {
        guard: RefusalGuard<Stage>,
        busy: AtomicBool,
        status: Mutex<Status>,
        notices: Mutex<Vec<&'static str>>,
        manual_runs: Mutex<Vec<bool>>,
    }

    impl Harness {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                guard: RefusalGuard::new(),
                busy: AtomicBool::new(false),
                status: Mutex::new(Status::Idle),
                notices: Mutex::new(Vec::new()),
                manual_runs: Mutex::new(Vec::new()),
            })
        }

        fn begin(&self, manual: bool) -> CheckId {
            match self.begin_or_queue(true, manual) {
                BeginCheck::Started(id) => id,
                other => panic!("expected Started, got {other:?}"),
            }
        }

        fn begin_or_queue(&self, download: bool, manual: bool) -> BeginCheck {
            self.guard.begin_or_queue(
                download,
                manual,
                || {
                    self.busy
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                },
                |n| self.publish(n),
            )
        }

        fn end(&self, id: CheckId) -> Option<bool> {
            self.guard
                .end(id, || self.busy.store(false, Ordering::SeqCst))
        }

        /// Mirrors `appimage::check`'s follow-up launch after `GUARD.end`.
        fn end_and_follow_up(&self, id: CheckId) {
            if let Some(download) = self.end(id) {
                self.run_manual(download);
            }
        }

        fn run_manual(&self, download: bool) {
            let BeginCheck::Started(id) = self.begin_or_queue(download, true) else {
                return;
            };
            self.manual_runs.lock().unwrap().push(download);
            if download {
                let (stage, _) = Stage::new();
                let token = Arc::new(AtomicBool::new(false));
                assert!(self
                    .guard
                    .begin_download(id, token, false, |n| self.publish(n)));
                self.guard
                    .finish_download::<&str>(id, Ok(stage), false, false, |n| self.publish(n));
            } else {
                self.guard
                    .publish_available(id, "0.1.999".into(), false, |n| self.publish(n));
            }
            assert_eq!(self.end(id), None);
        }

        fn publish(&self, notice: CheckNotice) {
            *self.status.lock().unwrap() = Status::Notice(notice);
        }

        fn status(&self) -> Status {
            self.status.lock().unwrap().clone()
        }

        fn notices(&self) -> Vec<&'static str> {
            self.notices.lock().unwrap().clone()
        }

        fn manual_runs(&self) -> Vec<bool> {
            self.manual_runs.lock().unwrap().clone()
        }

        fn refuse(&self, message: &'static str) {
            self.refuse_with_restart(false, message);
        }

        fn refuse_with_restart(&self, restart_requested: bool, message: &'static str) {
            self.guard.refuse(restart_requested, |outcome| {
                match outcome.status {
                    RefuseStatus::Keep => {}
                    RefuseStatus::RestoreReady => {
                        *self.status.lock().unwrap() =
                            Status::Notice(CheckNotice::Ready { replacing: false });
                    }
                    RefuseStatus::Refused => {
                        *self.status.lock().unwrap() = Status::Refused(message);
                    }
                }
                self.notices.lock().unwrap().push(message);
            });
        }
    }

    #[test]
    fn refusal_during_automatic_discovery_suppresses_download_and_keeps_refusal() {
        let h = Harness::new();
        let in_discovery = Arc::new(Barrier::new(2));
        let after_refusal = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), in_discovery.clone(), after_refusal.clone());
        let downloaded = Arc::new(AtomicBool::new(false));
        let dl = downloaded.clone();
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            b1.wait();
            b2.wait();
            if !h_w.guard.suppressed(id) {
                let token = Arc::new(AtomicBool::new(false));
                if h_w
                    .guard
                    .begin_download(id, token, false, |n| h_w.publish(n))
                {
                    dl.store(true, Ordering::SeqCst);
                }
            }
            assert_eq!(h_w.end(id), None);
        });
        in_discovery.wait();
        h.refuse("disk-full");
        after_refusal.wait();
        worker.join().unwrap();
        assert!(!downloaded.load(Ordering::SeqCst));
        assert!(!h.guard.is_ready());
        assert_eq!(h.status(), Status::Refused("disk-full"));
        assert_eq!(h.notices(), ["disk-full"]);
    }

    #[test]
    fn refusal_during_automatic_download_cancels_drops_stage_and_keeps_refusal() {
        let h = Harness::new();
        let in_download = Arc::new(Barrier::new(2));
        let after_refusal = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), in_download.clone(), after_refusal.clone());
        let (stage, dropped) = Stage::new();
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token.clone(), false, |n| h_w.publish(n)));
            b1.wait();
            b2.wait();
            let cancelled = token.load(Ordering::Acquire);
            // A late progress callback must not overwrite the refusal status.
            h_w.guard.progress(id, &token, 50, |n| h_w.publish(n));
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), cancelled, false, |n| h_w.publish(n));
            assert_eq!(h_w.end(id), None);
            cancelled
        });
        in_download.wait();
        h.refuse("disk-full");
        after_refusal.wait();
        assert!(worker.join().unwrap(), "download token must be cancelled");
        assert!(
            dropped.load(Ordering::SeqCst),
            "stage lock must be released"
        );
        assert!(!h.guard.is_ready());
        assert_eq!(h.status(), Status::Refused("disk-full"));
        assert_eq!(h.notices(), ["disk-full"]);
    }

    #[test]
    fn refusal_just_before_automatic_publish_drops_stage_without_slipping_through() {
        let h = Harness::new();
        let before_publish = Arc::new(Barrier::new(2));
        let after_refusal = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), before_publish.clone(), after_refusal.clone());
        let (stage, dropped) = Stage::new();
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token.clone(), false, |n| h_w.publish(n)));
            // Worker already saw cancelled == false before refusal arrived.
            let cancelled = token.load(Ordering::Acquire);
            assert!(!cancelled);
            b1.wait();
            b2.wait();
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), cancelled, false, |n| h_w.publish(n));
            assert_eq!(h_w.end(id), None);
        });
        before_publish.wait();
        h.refuse("disk-full");
        after_refusal.wait();
        worker.join().unwrap();
        assert!(
            dropped.load(Ordering::SeqCst),
            "stage lock must be released"
        );
        assert!(!h.guard.is_ready());
        assert_eq!(h.status(), Status::Refused("disk-full"));
        assert_eq!(h.notices(), ["disk-full"]);
    }

    #[test]
    fn refusal_after_automatic_ready_replaces_notice_and_drops_stage() {
        let h = Harness::new();
        let (stage, dropped) = Stage::new();
        let id = h.begin(false);
        let token = Arc::new(AtomicBool::new(false));
        assert!(h.guard.begin_download(id, token, false, |n| h.publish(n)));
        h.guard
            .finish_download::<&str>(id, Ok(stage), false, false, |n| h.publish(n));
        assert_eq!(h.end(id), None);
        assert!(h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );

        h.refuse("disk-full");
        assert!(dropped.load(Ordering::SeqCst), "waiting stage must drop");
        assert!(!h.guard.is_ready());
        assert_eq!(h.status(), Status::Refused("disk-full"));
        assert_eq!(h.notices(), ["disk-full"]);
    }

    #[test]
    fn manual_check_wins_across_discovery_download_publish_and_ready_while_refusal_is_told_once() {
        // 1. Refusal during manual discovery.
        let h = Harness::new();
        let b1 = Arc::new(Barrier::new(2));
        let b2 = Arc::new(Barrier::new(2));
        let (h_w, w1, w2) = (h.clone(), b1.clone(), b2.clone());
        let (stage, dropped) = Stage::new();
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(true);
            w1.wait();
            w2.wait();
            assert!(!h_w.guard.suppressed(id));
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token, false, |n| h_w.publish(n)));
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), false, false, |n| h_w.publish(n));
            assert_eq!(h_w.end(id), None);
        });
        b1.wait();
        h.refuse("disk-full");
        b2.wait();
        worker.join().unwrap();
        assert!(!dropped.load(Ordering::SeqCst));
        assert!(h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
        assert_eq!(h.notices(), ["disk-full"]);

        // 2. Refusal during manual download.
        let h = Harness::new();
        let b1 = Arc::new(Barrier::new(2));
        let b2 = Arc::new(Barrier::new(2));
        let (h_w, w1, w2) = (h.clone(), b1.clone(), b2.clone());
        let (stage, dropped) = Stage::new();
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(true);
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token.clone(), false, |n| h_w.publish(n)));
            w1.wait();
            w2.wait();
            assert!(!token.load(Ordering::Acquire), "manual download cancelled");
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), false, false, |n| h_w.publish(n));
            assert_eq!(h_w.end(id), None);
        });
        b1.wait();
        h.refuse("write-failed");
        b2.wait();
        worker.join().unwrap();
        assert!(!dropped.load(Ordering::SeqCst));
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
        assert_eq!(h.notices(), ["write-failed"]);

        // 3. Refusal just before manual publish.
        let h = Harness::new();
        let b1 = Arc::new(Barrier::new(2));
        let b2 = Arc::new(Barrier::new(2));
        let (h_w, w1, w2) = (h.clone(), b1.clone(), b2.clone());
        let (stage, dropped) = Stage::new();
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(true);
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token.clone(), false, |n| h_w.publish(n)));
            let cancelled = token.load(Ordering::Acquire);
            w1.wait();
            w2.wait();
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), cancelled, false, |n| h_w.publish(n));
            assert_eq!(h_w.end(id), None);
        });
        b1.wait();
        h.refuse("unsafe-files");
        b2.wait();
        worker.join().unwrap();
        assert!(!dropped.load(Ordering::SeqCst));
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
        assert_eq!(h.notices(), ["unsafe-files"]);

        // 4. Refusal after manual Ready.
        h.refuse("slow-close");
        assert!(!dropped.load(Ordering::SeqCst));
        assert!(h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
        assert_eq!(h.notices(), ["unsafe-files", "slow-close"]);
    }

    #[test]
    fn clicked_restart_promotes_automatic_stage_so_late_refusal_does_not_drop_it() {
        let h = Harness::new();
        let (stage, dropped) = Stage::new();
        let id = h.begin(false);
        let token = Arc::new(AtomicBool::new(false));
        assert!(h.guard.begin_download(id, token, false, |n| h.publish(n)));
        h.guard
            .finish_download::<&str>(id, Ok(stage), false, false, |n| h.publish(n));
        assert_eq!(h.end(id), None);
        // User clicks Restart before the late refusal arrives.
        h.guard.promote_to_manual();
        h.refuse("disk-full");
        assert!(!dropped.load(Ordering::SeqCst));
        assert!(h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
        assert_eq!(h.notices(), ["disk-full"]);
    }

    #[test]
    fn user_cancel_without_refusal_still_reports_cancelled_and_drops_stage() {
        let h = Harness::new();
        let (stage, dropped) = Stage::new();
        let id = h.begin(false);
        let token = Arc::new(AtomicBool::new(false));
        assert!(h
            .guard
            .begin_download(id, token.clone(), false, |n| h.publish(n)));
        token.store(true, Ordering::Release);
        h.guard
            .finish_download::<&str>(id, Ok(stage), true, false, |n| h.publish(n));
        assert_eq!(h.end(id), None);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(!h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Cancelled { replacing: false })
        );
    }

    #[test]
    fn manual_check_after_refusal_during_discovery_runs_once_and_shows_result() {
        let h = Harness::new();
        let in_discovery = Arc::new(Barrier::new(2));
        let after_click = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), in_discovery.clone(), after_click.clone());
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            b1.wait();
            b2.wait();
            assert!(h_w.guard.suppressed(id));
            h_w.end_and_follow_up(id);
        });
        in_discovery.wait();
        h.refuse("disk-full");
        assert_eq!(h.begin_or_queue(false, true), BeginCheck::Queued);
        assert_eq!(h.status(), Status::Notice(CheckNotice::Checking));
        after_click.wait();
        worker.join().unwrap();
        assert_eq!(h.manual_runs(), [false]);
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Available {
                version: "0.1.999".into(),
                replacing: false,
            })
        );
    }

    #[test]
    fn manual_check_after_refusal_during_cancelled_download_runs_once_and_shows_result() {
        let h = Harness::new();
        let in_download = Arc::new(Barrier::new(2));
        let after_click = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), in_download.clone(), after_click.clone());
        let (stage, dropped) = Stage::new();
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token.clone(), false, |n| h_w.publish(n)));
            b1.wait();
            b2.wait();
            let cancelled = token.load(Ordering::Acquire);
            assert!(cancelled);
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), cancelled, false, |n| h_w.publish(n));
            h_w.end_and_follow_up(id);
        });
        in_download.wait();
        h.refuse("disk-full");
        assert_eq!(h.begin_or_queue(true, true), BeginCheck::Queued);
        assert_eq!(h.status(), Status::Notice(CheckNotice::Checking));
        after_click.wait();
        worker.join().unwrap();
        assert!(dropped.load(Ordering::SeqCst), "suppressed stage dropped");
        assert_eq!(h.manual_runs(), [true]);
        assert!(h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
    }

    #[test]
    fn manual_check_after_refusal_just_before_end_runs_once_and_shows_result() {
        let h = Harness::new();
        let before_end = Arc::new(Barrier::new(2));
        let after_click = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), before_end.clone(), after_click.clone());
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            b1.wait();
            b2.wait();
            h_w.end_and_follow_up(id);
        });
        before_end.wait();
        h.refuse("disk-full");
        assert_eq!(h.begin_or_queue(true, true), BeginCheck::Queued);
        after_click.wait();
        worker.join().unwrap();
        assert_eq!(h.manual_runs(), [true]);
        assert!(h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
    }

    #[test]
    fn second_manual_click_during_suppressed_check_merges_stronger_wish_without_second_check() {
        let h = Harness::new();
        let in_discovery = Arc::new(Barrier::new(2));
        let after_clicks = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), in_discovery.clone(), after_clicks.clone());
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            b1.wait();
            b2.wait();
            h_w.end_and_follow_up(id);
        });
        in_discovery.wait();
        h.refuse("disk-full");
        // First click: Check (download = false); second click: Download/Restart (download = true).
        assert_eq!(h.begin_or_queue(false, true), BeginCheck::Queued);
        assert_eq!(h.begin_or_queue(true, true), BeginCheck::Queued);
        // A third click (download = false) must not downgrade the stronger download wish.
        assert_eq!(h.begin_or_queue(false, true), BeginCheck::Queued);
        after_clicks.wait();
        worker.join().unwrap();
        assert_eq!(h.manual_runs(), [true], "exactly one manual check");
        assert!(h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
    }

    #[test]
    fn waiting_manual_stage_with_suppressed_automatic_check_restores_ready() {
        let h = Harness::new();
        let (stage, dropped) = Stage::new();
        h.guard.set_pending(stage, true);
        let in_discovery = Arc::new(Barrier::new(2));
        let after_refusal = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), in_discovery.clone(), after_refusal.clone());
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            b1.wait();
            b2.wait();
            assert!(h_w.guard.suppressed(id));
            assert_eq!(h_w.end(id), None);
        });
        in_discovery.wait();
        assert_eq!(h.status(), Status::Notice(CheckNotice::Checking));
        h.refuse("disk-full");
        after_refusal.wait();
        worker.join().unwrap();
        assert!(!dropped.load(Ordering::SeqCst), "manual stage kept");
        assert!(h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: false })
        );
        assert_eq!(h.notices(), ["disk-full"]);
    }

    #[test]
    fn automatic_replacement_of_manual_stage_keeps_manual_mark_through_download_and_ready() {
        let h = Harness::new();
        let (stage_a, dropped_a) = Stage::new();
        let (stage_b, dropped_b) = Stage::new();
        h.guard.set_pending(stage_a, true);
        let in_download = Arc::new(Barrier::new(2));
        let after_refusal = Arc::new(Barrier::new(2));
        let (h_w, b1, b2) = (h.clone(), in_download.clone(), after_refusal.clone());
        let worker = std::thread::spawn(move || {
            let id = h_w.begin(false);
            let StageClaim::Replace(Some(old)) =
                h_w.guard
                    .claim_stage(id, |_| false, |_| false, |n| h_w.publish(n))
            else {
                panic!("expected Replace");
            };
            drop(old);
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token.clone(), true, |n| h_w.publish(n)));
            b1.wait();
            b2.wait();
            assert!(!token.load(Ordering::Acquire), "replacement not cancelled");
            h_w.guard
                .finish_download::<&str>(id, Ok(stage_b), false, true, |n| h_w.publish(n));
            assert_eq!(h_w.end(id), None);
        });
        in_download.wait();
        h.refuse("disk-full");
        after_refusal.wait();
        worker.join().unwrap();
        assert!(dropped_a.load(Ordering::SeqCst));
        assert!(!dropped_b.load(Ordering::SeqCst), "stage B kept");
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Ready { replacing: true })
        );
        // A later refusal after B is Ready still keeps B because it inherited manual.
        h.refuse("write-failed");
        assert!(!dropped_b.load(Ordering::SeqCst));
        assert!(h.guard.is_ready());
        assert_eq!(h.notices(), ["disk-full", "write-failed"]);
    }

    #[test]
    fn refusal_in_ask_mode_gap_after_available_keeps_status_for_clicked_restart() {
        let h = Harness::new();
        let id = h.begin(false);
        h.guard
            .publish_available(id, "0.1.999".into(), false, |n| h.publish(n));
        assert_eq!(h.end(id), None);
        // User clicked Restart; refusal arrives before the next poll.
        h.refuse_with_restart(true, "disk-full");
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Available {
                version: "0.1.999".into(),
                replacing: false,
            })
        );
        assert_eq!(h.notices(), ["disk-full"]);
    }

    #[test]
    fn failed_last_time_available_and_ready_carry_plain_sentence_and_skip_publishes_skipped() {
        let h = Harness::new();
        let id = h.begin(true);
        h.guard
            .publish_available_outcome(id, "0.1.8761".into(), false, true, |n| {
                assert!(n.failed_last_time());
                let msg = n.offer_message().expect("manual failed offer has message");
                assert!(msg.contains("0.1.8761"), "{msg}");
                assert!(
                    msg.contains(crate::failed_update::FAILED_LAST_TIME_SENTENCE),
                    "{msg}"
                );
                h.publish(n);
            });
        h.end(id);

        let id = h.begin(false);
        let skipped = h.guard.publish_skipped_failed(id, |n| {
            assert_eq!(n, CheckNotice::SkippedFailed);
            assert!(!n.failed_last_time());
            assert_eq!(n.offer_message(), None);
            h.publish(n);
        });
        assert!(skipped);
        h.end(id);

        let id = h.begin(true);
        let (stage, _) = Stage::new();
        h.guard
            .finish_download_with_failure::<&str>(id, Ok(stage), false, false, true, |n| {
                assert_eq!(n, CheckNotice::ReadyFailedLastTime { replacing: false });
                assert!(n.failed_last_time());
                h.publish(n);
            });
        h.end(id);
    }

    #[test]
    fn click_during_an_automatic_check_is_answered_for_the_failed_build() {
        // The startup check runs while the restored message is on screen.
        let h = Harness::new();
        let id = h.begin(false);
        assert_eq!(h.begin_or_queue(true, true), BeginCheck::Busy);
        assert!(!h
            .guard
            .publish_skipped_failed(id, |n| panic!("the click ends in silence: {n:?}")));
        h.end(id);
    }

    #[test]
    fn r2_queued_manual_check_in_background_mode_does_not_become_explicit_download() {
        let h = Harness::new();
        let id = h.begin(false);
        h.refuse("disk-full");
        // Background mode "Check for Updates": download=true, explicit_download=false.
        let queued = h.guard.begin_or_queue_with_explicit(
            true,
            true,
            false,
            || panic!("busy"),
            |n| h.publish(n),
        );
        assert_eq!(queued, BeginCheck::Queued);
        assert_eq!(
            h.guard
                .end_queued(id, || h.busy.store(false, Ordering::SeqCst)),
            Some(QueuedManual {
                download: true,
                explicit_download: false,
            })
        );

        // Merging a second click with explicit_download=true upgrades only that bit.
        let id2 = h.begin(false);
        h.refuse("disk-full");
        assert_eq!(
            h.guard.begin_or_queue_with_explicit(
                false,
                true,
                false,
                || panic!("busy"),
                |n| h.publish(n),
            ),
            BeginCheck::Queued
        );
        assert_eq!(
            h.guard.begin_or_queue_with_explicit(
                true,
                true,
                true,
                || panic!("busy"),
                |n| h.publish(n),
            ),
            BeginCheck::Queued
        );
        assert_eq!(
            h.guard
                .end_queued(id2, || h.busy.store(false, Ordering::SeqCst)),
            Some(QueuedManual {
                download: true,
                explicit_download: true,
            })
        );
    }

    #[test]
    fn r2_claim_stage_unchanged_publishes_failed_last_time_once_under_lock() {
        let h = Harness::new();
        let (stage, _) = Stage::new();
        h.guard.set_pending(stage, true);
        let id = h.begin(true);
        let mut emitted = Vec::new();
        let claim =
            h.guard
                .claim_stage_with_failure(id, true, |_| true, |_| true, |n| emitted.push(n));
        assert!(matches!(claim, StageClaim::Unchanged));
        assert_eq!(
            emitted,
            vec![CheckNotice::ReadyFailedLastTime { replacing: false }]
        );
        h.end(id);
    }

    fn test_release(build: u64, sha_char: char, src_char: char) -> Release {
        Release {
            schema: 1,
            platform: "linux-appimage".into(),
            channel: "beta".into(),
            build,
            version: format!("0.1.{build}"),
            source: std::iter::repeat_n(src_char, 40).collect(),
            filename: "Okilum-x86_64.AppImage".into(),
            sha256: std::iter::repeat_n(sha_char, 64).collect(),
            size: 1024,
            key: format!("okilum/linux/builds/{build}/Okilum-x86_64.AppImage"),
            fingerprint: crate::FINGERPRINT.into(),
            provenance_sha256: std::iter::repeat_n('c', 64).collect(),
        }
    }

    #[test]
    fn r3_forwarded_rollback_stops_in_flight_auto_download_and_drops_failed_stage_only() {
        struct BuildStage {
            build: u64,
            dropped: Arc<AtomicBool>,
        }
        impl Drop for BuildStage {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::SeqCst);
            }
        }
        let guard: RefusalGuard<BuildStage> = RefusalGuard::new();
        let failed_tracker = FailedUpdateTracker::new();
        let failed_rel = test_release(8761, 'a', '1');
        let newer_rel = test_release(8762, 'b', '2');
        let failed_rec = FailedUpdate::from_release(&failed_rel);
        let stage_matches = |s: &BuildStage, f: &FailedUpdate| s.build == f.build;

        // Case 1: automatic check has already passed decide_release and is downloading 8761.
        let id = match guard.begin_or_queue_with_explicit(true, false, false, || true, |_| {}) {
            BeginCheck::Started(id) => id,
            _ => panic!("expected Started"),
        };
        assert_eq!(
            guard.decide_release(
                id,
                &failed_rel,
                &failed_tracker,
                true,
                stage_matches,
                |_| {}
            ),
            GuardDecision::Proceed {
                should_download: true,
                failed_last_time: false,
            }
        );
        let token = Arc::new(AtomicBool::new(false));
        assert!(guard.begin_download(id, token.clone(), false, |_| {}));
        let mut outcome_seen = None;
        guard.rollback_failed_build(
            false,
            || {
                (
                    Some(failed_rec.clone()),
                    RollbackEventOutcome {
                        identity_known: true,
                        show_notice: true,
                        manual_restore: false,
                    },
                )
            },
            stage_matches,
            |outcome, _| outcome_seen = Some(outcome),
        );
        assert!(
            token.load(Ordering::Acquire),
            "in-flight auto download of failed build must cancel"
        );
        assert!(guard.suppressed(id));
        assert_eq!(
            outcome_seen,
            Some(RefuseOutcome {
                status: RefuseStatus::Refused,
                clear_other_windows: false,
            })
        );
        let dropped_late = Arc::new(AtomicBool::new(false));
        guard.finish_download::<&str>(
            id,
            Ok(BuildStage {
                build: 8761,
                dropped: dropped_late.clone(),
            }),
            true,
            false,
            |n| panic!("suppressed auto download must not publish {n:?}"),
        );
        assert!(dropped_late.load(Ordering::SeqCst));
        assert!(!guard.is_ready());
        guard.end_queued(id, || {});

        // Case 2: automatic Ready stage of failed build 8761 is dropped and other windows cleared.
        let dropped_8761 = Arc::new(AtomicBool::new(false));
        guard.set_pending(
            BuildStage {
                build: 8761,
                dropped: dropped_8761.clone(),
            },
            false,
        );
        let mut outcome_8761 = None;
        guard.rollback_failed_build(
            false,
            || {
                (
                    Some(failed_rec.clone()),
                    RollbackEventOutcome {
                        identity_known: true,
                        show_notice: true,
                        manual_restore: false,
                    },
                )
            },
            stage_matches,
            |outcome, _| outcome_8761 = Some(outcome),
        );
        assert!(dropped_8761.load(Ordering::SeqCst));
        assert!(!guard.is_ready());
        assert_eq!(
            outcome_8761,
            Some(RefuseOutcome {
                status: RefuseStatus::Refused,
                clear_other_windows: true,
            })
        );

        // Case 3: automatic Ready stage of a NEWER build 8762 stays Ready.
        let dropped_8762 = Arc::new(AtomicBool::new(false));
        guard.set_pending(
            BuildStage {
                build: newer_rel.build,
                dropped: dropped_8762.clone(),
            },
            false,
        );
        let mut outcome_8762 = None;
        guard.rollback_failed_build(
            false,
            || {
                (
                    Some(failed_rec.clone()),
                    RollbackEventOutcome {
                        identity_known: true,
                        show_notice: true,
                        manual_restore: false,
                    },
                )
            },
            stage_matches,
            |outcome, _| outcome_8762 = Some(outcome),
        );
        assert!(!dropped_8762.load(Ordering::SeqCst));
        assert!(guard.is_ready());
        assert_eq!(
            outcome_8762,
            Some(RefuseOutcome {
                status: RefuseStatus::Keep,
                clear_other_windows: false,
            })
        );
        drop(guard.take_pending());

        // Case 4: user-requested (manual) Ready stage of 8761 stays Ready.
        let dropped_manual = Arc::new(AtomicBool::new(false));
        guard.set_pending(
            BuildStage {
                build: 8761,
                dropped: dropped_manual.clone(),
            },
            true,
        );
        guard.rollback_failed_build(
            false,
            || {
                (
                    Some(failed_rec),
                    RollbackEventOutcome {
                        identity_known: true,
                        show_notice: true,
                        manual_restore: false,
                    },
                )
            },
            stage_matches,
            |outcome, _| {
                assert_eq!(outcome.status, RefuseStatus::Keep);
                assert!(!outcome.clear_other_windows);
            },
        );
        assert!(!dropped_manual.load(Ordering::SeqCst));
        assert!(guard.is_ready());
    }

    #[test]
    fn r3_explicit_download_during_auto_check_and_click_after_skip_are_honoured() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let stage = tempfile::Builder::new()
            .prefix(
                ".okilum-update-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-",
            )
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(dir.path())
            .unwrap();
        let failed_rel = test_release(8761, 'a', '1');
        std::fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&failed_rel).unwrap(),
        )
        .unwrap();
        let tracker = FailedUpdateTracker::new();
        tracker.record_rollback(Some(stage.path()), None);
        tracker.acknowledge(None);

        let h = Harness::new();
        // Automatic check starts; user clicks "Download update" before decide_release.
        let id = h.begin(false);
        assert_eq!(
            h.guard.begin_or_queue_with_explicit(
                true,
                true,
                true,
                || panic!("busy"),
                |n| h.publish(n),
            ),
            BeginCheck::Busy
        );
        assert_eq!(
            h.guard.decide_release(
                id,
                &failed_rel,
                &tracker,
                true,
                |_, _| false,
                |n| h.publish(n)
            ),
            GuardDecision::Proceed {
                should_download: true,
                failed_last_time: true,
            }
        );
        assert_eq!(
            h.guard
                .end_queued(id, || h.busy.store(false, Ordering::SeqCst)),
            None
        );

        // Automatic check decides SkipFailedAuto; user clicks Check for Updates before end_queued.
        let id2 = h.begin(false);
        assert_eq!(
            h.guard.decide_release(
                id2,
                &failed_rel,
                &tracker,
                true,
                |_, _| false,
                |n| h.publish(n)
            ),
            GuardDecision::Done
        );
        assert_eq!(
            h.guard.begin_or_queue_with_explicit(
                true,
                true,
                false,
                || panic!("busy"),
                |n| h.publish(n),
            ),
            BeginCheck::Queued
        );
        assert_eq!(
            h.guard
                .end_queued(id2, || h.busy.store(false, Ordering::SeqCst)),
            Some(QueuedManual {
                download: true,
                explicit_download: false,
            })
        );
    }
}
