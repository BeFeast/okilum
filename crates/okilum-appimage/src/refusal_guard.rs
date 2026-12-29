//! Coordinates in-flight Linux AppImage update checks and the waiting staged
//! update against a late refusal arriving from the helper's relaunch (#4289).
//!
//! Every transition runs under one mutex so an automatic check that is already
//! past its last poll of the hold cannot slip through and overwrite the refusal
//! status or notice.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

/// Identifies one in-flight update check within [`RefusalGuard`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckId(u64);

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
    StartDownload { replacing: bool },
    Progress(u8),
    Cancelled { replacing: bool },
    Ready { replacing: bool },
    UpToDate { had_pending: bool },
    Failed { reason: String, replacing: bool },
}

impl CheckNotice {
    /// Optional user-facing offer/cancellation message when replacing a stage.
    pub fn offer_message(&self) -> Option<String> {
        match self {
            Self::Available {
                version,
                replacing: true,
            } => Some(format!(
                "An update ({version}) is available. Download it to update."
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
    suppressed: bool,
    download: Option<Arc<AtomicBool>>,
}

struct Inner<S> {
    next_id: u64,
    active: Option<ActiveCheck>,
    /// The waiting staged update and whether it was requested by the user
    /// (manual check, explicit download, or clicked Restart).
    pending: Option<(S, bool)>,
}

/// Serializes check publication, download cancellation and late launch refusals
/// under one lock. Discarded stages are always dropped outside the lock.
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
                pending: None,
            }),
        }
    }

    /// Start tracking a check and emit [`CheckNotice::Checking`] under the lock.
    pub fn begin(&self, manual: bool, publish: impl FnOnce(CheckNotice)) -> CheckId {
        let mut inner = self.inner.lock().unwrap();
        inner.next_id = inner.next_id.wrapping_add(1);
        let id = inner.next_id;
        inner.active = Some(ActiveCheck {
            id,
            manual,
            suppressed: false,
            download: None,
        });
        publish(CheckNotice::Checking);
        CheckId(id)
    }

    /// The user explicitly asked to check, download, or restart: keep any
    /// in-flight check or waiting stage from being suppressed by a late refusal.
    pub fn promote_to_manual(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(active) = inner.active.as_mut() {
            active.manual = true;
        }
        if let Some((_, manual)) = inner.pending.as_mut() {
            *manual = true;
        }
    }

    /// Finish tracking a check.
    pub fn end(&self, id: CheckId) {
        let mut inner = self.inner.lock().unwrap();
        if inner.active.as_ref().is_some_and(|c| c.id == id.0) {
            inner.active = None;
        }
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
        let mut inner = self.inner.lock().unwrap();
        if Self::is_suppressed(&inner, id) {
            return StageClaim::Suppressed;
        }
        let manual = inner.active.as_ref().is_some_and(|c| c.manual);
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
            publish(CheckNotice::Ready { replacing: false });
            return StageClaim::Unchanged;
        }
        if inner
            .pending
            .as_ref()
            .is_some_and(|(staged, _)| same_build(staged))
        {
            return StageClaim::BuildConflict;
        }
        StageClaim::Replace(inner.pending.take().map(|(staged, _)| staged))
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
                        publish(CheckNotice::Ready { replacing });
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
    /// - Preserves any in-flight or waiting user-requested check/stage.
    /// - Calls `publish(user_wins)` while holding the lock.
    pub fn refuse(&self, publish: impl FnOnce(bool)) {
        let dropped = {
            let mut inner = self.inner.lock().unwrap();
            let mut user_wins = false;
            if let Some(active) = inner.active.as_mut() {
                if active.manual {
                    user_wins = true;
                } else {
                    active.suppressed = true;
                    if let Some(token) = active.download.as_ref() {
                        token.store(true, Ordering::Release);
                    }
                }
            }
            let mut dropped = None;
            if let Some((_, manual)) = inner.pending.as_ref() {
                if *manual {
                    user_wins = true;
                } else {
                    dropped = inner.pending.take().map(|(s, _)| s);
                }
            }
            publish(user_wins);
            dropped
        };
        drop(dropped);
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
        status: Mutex<Status>,
        notices: Mutex<Vec<&'static str>>,
    }

    impl Harness {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                guard: RefusalGuard::new(),
                status: Mutex::new(Status::Idle),
                notices: Mutex::new(Vec::new()),
            })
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

        fn refuse(&self, message: &'static str) {
            self.guard.refuse(|user_wins| {
                if !user_wins {
                    *self.status.lock().unwrap() = Status::Refused(message);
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
            let id = h_w.guard.begin(false, |n| h_w.publish(n));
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
            h_w.guard.end(id);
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
            let id = h_w.guard.begin(false, |n| h_w.publish(n));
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
            h_w.guard.end(id);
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
            let id = h_w.guard.begin(false, |n| h_w.publish(n));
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
            h_w.guard.end(id);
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
        let id = h.guard.begin(false, |n| h.publish(n));
        let token = Arc::new(AtomicBool::new(false));
        assert!(h.guard.begin_download(id, token, false, |n| h.publish(n)));
        h.guard
            .finish_download::<&str>(id, Ok(stage), false, false, |n| h.publish(n));
        h.guard.end(id);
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
            let id = h_w.guard.begin(true, |n| h_w.publish(n));
            w1.wait();
            w2.wait();
            assert!(!h_w.guard.suppressed(id));
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token, false, |n| h_w.publish(n)));
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), false, false, |n| h_w.publish(n));
            h_w.guard.end(id);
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
            let id = h_w.guard.begin(true, |n| h_w.publish(n));
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token.clone(), false, |n| h_w.publish(n)));
            w1.wait();
            w2.wait();
            assert!(!token.load(Ordering::Acquire), "manual download cancelled");
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), false, false, |n| h_w.publish(n));
            h_w.guard.end(id);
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
            let id = h_w.guard.begin(true, |n| h_w.publish(n));
            let token = Arc::new(AtomicBool::new(false));
            assert!(h_w
                .guard
                .begin_download(id, token.clone(), false, |n| h_w.publish(n)));
            let cancelled = token.load(Ordering::Acquire);
            w1.wait();
            w2.wait();
            h_w.guard
                .finish_download::<&str>(id, Ok(stage), cancelled, false, |n| h_w.publish(n));
            h_w.guard.end(id);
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
        let id = h.guard.begin(false, |n| h.publish(n));
        let token = Arc::new(AtomicBool::new(false));
        assert!(h.guard.begin_download(id, token, false, |n| h.publish(n)));
        h.guard
            .finish_download::<&str>(id, Ok(stage), false, false, |n| h.publish(n));
        h.guard.end(id);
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
        let id = h.guard.begin(false, |n| h.publish(n));
        let token = Arc::new(AtomicBool::new(false));
        assert!(h
            .guard
            .begin_download(id, token.clone(), false, |n| h.publish(n)));
        token.store(true, Ordering::Release);
        h.guard
            .finish_download::<&str>(id, Ok(stage), true, false, |n| h.publish(n));
        h.guard.end(id);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(!h.guard.is_ready());
        assert_eq!(
            h.status(),
            Status::Notice(CheckNotice::Cancelled { replacing: false })
        );
    }
}
