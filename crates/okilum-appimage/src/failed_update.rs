//! Persistent record of an AppImage update build that failed to start and was
//! rolled back (#4314).
//!
//! Reads the failed build identity directly from the rolled-back stage's
//! `expected.json` (which `Staged::record_transaction` already writes before
//! swap), and persists it in the app state directory so:
//! - an unread restored-version notice survives restarts until closed or acted
//!   on;
//! - automatic checks skip the exact failed build (by build number, sha256 and
//!   source commit) without downloading or offering it;
//! - manual checks still offer it with a plain sentence noting the previous
//!   failure;
//! - a newer/different build or a later successful start of the remembered
//!   build clears the record;
//! - a damaged, missing or unwritable record never blocks startup or updates.
use crate::{hex, is_private_stage_dir, Release, STAGE_PREFIX};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};

pub const RESTORED_MESSAGE: &str =
    "The update could not open, so Okilum restored the previous version.";
pub const MANUAL_RESTORED_MESSAGE: &str = "Okilum restored the previous version.";
pub const FAILED_LAST_TIME_SENTENCE: &str = "This update failed to open last time.";
pub const RECORD_FILE: &str = "appimage-failed-update.json";

const MAX_EXPECTED_JSON_BYTES: u64 = 8192;
const MAX_RECORD_BYTES: u64 = 4096;

/// Minimal signed identity of an AppImage release, used to match in-flight
/// checks and staged updates against a remembered failed build (#4314).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildIdentity {
    pub build: u64,
    pub sha256: String,
    pub source: String,
}

impl BuildIdentity {
    pub fn from_release(release: &Release) -> Self {
        Self {
            build: release.build,
            sha256: release.sha256.clone(),
            source: release.source.clone(),
        }
    }
}

/// Outcome of recording or reloading a rollback event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RollbackEventOutcome {
    /// True when the failed build identity was extracted or loaded.
    pub identity_known: bool,
    /// True when the restored-version notice should be shown (false when this
    /// exact rollback event was already acknowledged by the user).
    pub show_notice: bool,
    /// True when the user manually restored a build that had already opened
    /// and confirmed (`--restore-previous-update` on a completed stage) (#4568).
    pub manual_restore: bool,
}

impl RollbackEventOutcome {
    pub fn notice_message(self) -> &'static str {
        if self.manual_restore {
            MANUAL_RESTORED_MESSAGE
        } else {
            RESTORED_MESSAGE
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FailedUpdate {
    pub schema: u64,
    pub build: u64,
    pub version: String,
    pub channel: String,
    pub source: String,
    pub sha256: String,
    pub notice_unread: bool,
    /// Stage directory basename (`.okilum-update-...`) identifying this exact
    /// rollback event so a second write or delayed forward never resurrects an
    /// already-acknowledged notice, while a real second rollback of the same
    /// build gets a fresh stage name and shows again (#4314).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleasePolicy {
    /// Automatic check saw the exact build that failed: neither download nor
    /// offer it.
    SkipFailedAuto,
    /// Manual check saw the exact build that failed: still offer it with a
    /// note that it failed to open last time. Only download when explicitly
    /// asked (`Download update` or `Restart`).
    OfferFailedManual { download: bool },
    /// Normal flow (no remembered failure, or a different/newer release).
    /// Looking at a release never erases the remembered failed build; it is
    /// retired only after a confirmed start of that build or a newer one.
    Proceed,
}

impl FailedUpdate {
    pub fn from_release(release: &Release) -> Self {
        Self {
            schema: 1,
            build: release.build,
            version: release.version.clone(),
            channel: release.channel.clone(),
            source: release.source.clone(),
            sha256: release.sha256.clone(),
            notice_unread: true,
            stage: None,
        }
    }

    /// Extract a safe, bounded event identifier from a stage directory path.
    pub fn stage_event_id(stage: &Path) -> Option<String> {
        let name = stage.file_name()?.to_str()?;
        (name.starts_with(STAGE_PREFIX)
            && name.len() <= 128
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')))
        .then(|| name.to_owned())
    }

    /// True when `stage` is a private stage directory of an update that had
    /// already opened and confirmed (restored manually via
    /// `--restore-previous-update`, not rolled back after a failed start) (#4568).
    pub fn is_completed_stage(stage: &Path) -> bool {
        is_private_stage_dir(stage).unwrap_or(false)
            && read_owned_regular_file(&stage.join("completed"), MAX_RECORD_BYTES).is_some()
    }

    /// Extract the failed build identity from a rolled-back stage directory
    /// left by APPLY or interrupted-update recovery.
    ///
    /// Returns `None` if the stage was a previously completed update (e.g.
    /// explicit `--restore-previous-update`), or if `expected.json` is
    /// missing, unsafe or damaged. Never fails or blocks startup.
    pub fn from_rolled_back_stage(stage: &Path) -> Option<Self> {
        if !is_private_stage_dir(stage).ok()? {
            return None;
        }
        // A stage with `completed`, `started`, or `apply-interrupted` was not a
        // confirmed failed start (#4303, #4314).
        if path_exists(&stage.join("completed"))
            || path_exists(&stage.join("started"))
            || path_exists(&stage.join("apply-interrupted"))
        {
            return None;
        }
        let bytes = read_owned_regular_file(&stage.join("expected.json"), MAX_EXPECTED_JSON_BYTES)?;
        let release: Release = serde_json::from_slice(&bytes).ok()?;
        release.validate(&release.channel).ok()?;
        let mut record = Self::from_release(&release);
        record.stage = Self::stage_event_id(stage);
        Some(record)
    }

    /// Load a previously persisted record. Missing, unsafe or damaged files
    /// return `None` so startup and updates proceed as normal.
    pub fn load(path: &Path) -> Option<Self> {
        let bytes = read_owned_regular_file(path, MAX_RECORD_BYTES)?;
        let record: Self = serde_json::from_slice(&bytes).ok()?;
        record.is_valid().then_some(record)
    }

    /// Atomically persist the record with 0600 permissions. Callers must treat
    /// errors as non-fatal so an unwritable state directory never blocks
    /// startup or updates.
    pub fn save(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("Missing failed-update parent")?;
        fs::create_dir_all(parent)?;
        let bytes = serde_json::to_vec(self)?;
        let mut file = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o600))
            .tempfile_in(parent)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    pub fn is_valid(&self) -> bool {
        self.schema == 1
            && self.build > 5000
            && self.version == format!("0.1.{}", self.build)
            && matches!(self.channel.as_str(), "beta" | "stable")
            && hex(&self.source, 40)
            && hex(&self.sha256, 64)
    }

    /// Matches the exact build identity (build number, payload SHA-256 and
    /// source commit).
    pub fn matches_release(&self, release: &Release) -> bool {
        self.build == release.build
            && self.sha256 == release.sha256
            && self.source == release.source
    }

    pub fn matches_identity(&self, identity: &BuildIdentity) -> bool {
        self.build == identity.build
            && self.sha256 == identity.sha256
            && self.source == identity.source
    }

    /// Matches the currently running binary's compiled identity.
    pub fn matches_running(&self, build: u64, source: &str) -> bool {
        self.build == build && self.source == source
    }

    /// Whether a confirmed/ordinary start of `(build, source)` clears this
    /// failure record (either the remembered build itself succeeded, or a
    /// newer build is now running).
    pub fn cleared_by_running(&self, build: u64, source: &str) -> bool {
        self.matches_running(build, source) || build > self.build
    }
}

/// Remove the persisted record if present. Callers must treat errors as
/// non-fatal.
pub fn clear(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Decide how an update check handles `release` given an optional remembered
/// failed update.
pub fn decide_release(
    failed: Option<&FailedUpdate>,
    release: &Release,
    manual: bool,
    explicit_download: bool,
) -> ReleasePolicy {
    let Some(failed) = failed else {
        return ReleasePolicy::Proceed;
    };
    if failed.matches_release(release) {
        if manual {
            ReleasePolicy::OfferFailedManual {
                download: explicit_download,
            }
        } else {
            ReleasePolicy::SkipFailedAuto
        }
    } else {
        ReleasePolicy::Proceed
    }
}

/// Process-wide tracker for a rolled-back AppImage build and its unread
/// restored-version notice (#4314). All filesystem errors are non-fatal.
pub struct FailedUpdateTracker {
    unread: AtomicBool,
    record: Mutex<Option<FailedUpdate>>,
}

impl Default for FailedUpdateTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl FailedUpdateTracker {
    pub const fn new() -> Self {
        Self {
            unread: AtomicBool::new(false),
            record: Mutex::new(None),
        }
    }

    pub fn notice_unread(&self) -> bool {
        self.unread.load(Ordering::Acquire)
    }

    /// Record a rollback launch once per event (keyed by stage directory name).
    /// If the same stage was already recorded on disk, preserves its existing
    /// `notice_unread` state so a second write or takeover never resurrects an
    /// acknowledged notice. A real second rollback of the same build has a new
    /// stage name and shows the notice again (#4314).
    pub fn record_rollback(
        &self,
        stage: Option<&Path>,
        path: Option<&Path>,
    ) -> RollbackEventOutcome {
        if stage.is_some_and(FailedUpdate::is_completed_stage) {
            if let Some(existing) = path.and_then(FailedUpdate::load) {
                *self.record.lock().unwrap() = Some(existing);
            }
            self.unread.store(true, Ordering::Release);
            return RollbackEventOutcome {
                identity_known: false,
                show_notice: true,
                manual_restore: true,
            };
        }
        if let Some(incoming) = stage.and_then(FailedUpdate::from_rolled_back_stage) {
            if let Some(existing) = path.and_then(FailedUpdate::load) {
                if incoming.stage.is_some() && existing.stage == incoming.stage {
                    let show_notice = existing.notice_unread;
                    *self.record.lock().unwrap() = Some(existing);
                    self.unread.store(show_notice, Ordering::Release);
                    return RollbackEventOutcome {
                        identity_known: true,
                        show_notice,
                        manual_restore: false,
                    };
                }
            }
            if let Some(path) = path {
                let _ = incoming.save(path);
            }
            *self.record.lock().unwrap() = Some(incoming);
            self.unread.store(true, Ordering::Release);
            RollbackEventOutcome {
                identity_known: true,
                show_notice: true,
                manual_restore: false,
            }
        } else {
            self.unread.store(true, Ordering::Release);
            RollbackEventOutcome {
                identity_known: false,
                show_notice: true,
                manual_restore: false,
            }
        }
    }

    /// Take over a rollback that a second launch forwarded. `None`: the record
    /// has moved on since, so the request is stale and nothing may change.
    /// Without a stage the sender could not store or name the event; it is
    /// real all the same, and the failed build is unknown (#4314).
    pub fn reload_after_forwarded_rollback(
        &self,
        expected_stage: Option<&str>,
        manual_restore: bool,
        path: Option<&Path>,
    ) -> Option<RollbackEventOutcome> {
        if manual_restore {
            if let Some(existing) = path.and_then(FailedUpdate::load) {
                *self.record.lock().unwrap() = Some(existing);
            }
            self.unread.store(true, Ordering::Release);
            return Some(RollbackEventOutcome {
                identity_known: false,
                show_notice: true,
                manual_restore: true,
            });
        }
        let Some(expected) = expected_stage else {
            self.unread.store(true, Ordering::Release);
            return Some(RollbackEventOutcome {
                identity_known: false,
                show_notice: true,
                manual_restore: false,
            });
        };
        let existing = path
            .and_then(FailedUpdate::load)
            .filter(|existing| existing.stage.as_deref() == Some(expected))?;
        let show_notice = existing.notice_unread;
        *self.record.lock().unwrap() = Some(existing);
        self.unread.store(show_notice, Ordering::Release);
        Some(RollbackEventOutcome {
            identity_known: true,
            show_notice,
            manual_restore: false,
        })
    }

    /// The event name to forward: only when the stored record is of this event.
    pub fn stored_event_id(stage: &Path, path: Option<&Path>) -> Option<String> {
        let id = FailedUpdate::stage_event_id(stage)?;
        let stored = path.and_then(FailedUpdate::load)?;
        (stored.stage.as_deref() == Some(id.as_str())).then_some(id)
    }

    /// Load a persisted failure record at startup. Returns `true` when an
    /// unread restored-version notice must be re-shown and automatic checks
    /// held until the user closes or acts on it.
    pub fn load_at_start(
        &self,
        path: Option<&Path>,
        is_receipt: bool,
        running_build: Option<u64>,
        running_source: &str,
    ) -> bool {
        let Some(failed) = path.and_then(FailedUpdate::load) else {
            return false;
        };
        if !is_receipt
            && running_build.is_some_and(|b| failed.cleared_by_running(b, running_source))
        {
            self.clear(path);
            return false;
        }
        let unread = failed.notice_unread;
        *self.record.lock().unwrap() = Some(failed);
        if !is_receipt && unread {
            self.unread.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub fn acknowledge(&self, path: Option<&Path>) {
        self.unread.store(false, Ordering::Release);
        let updated = {
            let mut guard = self.record.lock().unwrap();
            guard.as_mut().and_then(|failed| {
                if failed.notice_unread {
                    failed.notice_unread = false;
                    Some(failed.clone())
                } else {
                    None
                }
            })
        };
        if let (Some(failed), Some(path)) = (updated, path) {
            // Another start may have stored a newer rollback meanwhile, or a
            // confirmed update removed the record: this event is not theirs.
            let read = |stored: FailedUpdate| {
                let unread = stored.notice_unread;
                stored
                    == FailedUpdate {
                        notice_unread: unread,
                        ..failed.clone()
                    }
            };
            if FailedUpdate::load(path).is_some_and(read) {
                let _ = failed.save(path);
            }
        }
    }

    pub fn clear(&self, path: Option<&Path>) {
        self.unread.store(false, Ordering::Release);
        *self.record.lock().unwrap() = None;
        if let Some(path) = path {
            let _ = clear(path);
        }
    }

    /// Clear the remembered failure only when `running_build` / `running_source`
    /// is the remembered build itself or a newer build.
    pub fn clear_if_running(
        &self,
        running_build: Option<u64>,
        running_source: &str,
        path: Option<&Path>,
    ) {
        let should_clear = {
            let guard = self.record.lock().unwrap();
            guard.as_ref().is_some_and(|failed| {
                running_build.is_some_and(|b| failed.cleared_by_running(b, running_source))
            })
        };
        if should_clear {
            self.clear(path);
        }
    }

    pub fn decide(
        &self,
        release: &Release,
        manual: bool,
        explicit_download: bool,
    ) -> ReleasePolicy {
        let snapshot = self.record.lock().unwrap().clone();
        decide_release(snapshot.as_ref(), release, manual, explicit_download)
    }

    pub fn current(&self) -> Option<FailedUpdate> {
        self.record.lock().unwrap().clone()
    }
}

fn path_exists(path: &Path) -> bool {
    !matches!(
        fs::symlink_metadata(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

fn read_owned_regular_file(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.len() > max_bytes
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= max_bytes).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FINGERPRINT;

    fn sample_release(build: u64, sha_char: char, src_char: char) -> Release {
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
            fingerprint: FINGERPRINT.into(),
            provenance_sha256: std::iter::repeat_n('c', 64).collect(),
        }
    }

    #[test]
    fn extracts_failed_build_from_rolled_back_stage_and_ignores_completed_stage() {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let release = sample_release(8761, 'a', '1');
        fs::write(
            dir.path().join("expected.json"),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();

        let failed = FailedUpdate::from_rolled_back_stage(dir.path()).unwrap();
        assert_eq!(failed.build, 8761);
        assert_eq!(failed.sha256, release.sha256);
        assert_eq!(failed.source, release.source);
        assert!(failed.notice_unread);

        // A completed stage (e.g. --restore-previous-update) is not a failed start.
        fs::write(dir.path().join("completed"), b"committed\n").unwrap();
        assert_eq!(FailedUpdate::from_rolled_back_stage(dir.path()), None);
        assert!(FailedUpdate::is_completed_stage(dir.path()));

        let state = tempfile::tempdir().unwrap();
        let record_path = state.path().join(RECORD_FILE);
        let tracker = FailedUpdateTracker::new();
        let ev = tracker.record_rollback(Some(dir.path()), Some(&record_path));
        assert!(ev.manual_restore);
        assert!(!ev.identity_known);
        assert!(ev.show_notice);
        assert_eq!(ev.notice_message(), MANUAL_RESTORED_MESSAGE);
        assert!(!record_path.exists());
        assert_eq!(tracker.current(), None);

        // Symlinked `completed` is rejected so it cannot spoof a manual restore.
        let sym_dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let target_file = state.path().join("real-completed");
        fs::write(&target_file, b"committed\n").unwrap();
        std::os::unix::fs::symlink(&target_file, sym_dir.path().join("completed")).unwrap();
        assert!(!FailedUpdate::is_completed_stage(sym_dir.path()));
    }

    #[test]
    fn manual_restore_preserves_earlier_failed_update_record_on_disk() {
        let state = tempfile::tempdir().unwrap();
        let record_path = state.path().join(RECORD_FILE);
        let failed_c = sample_release(8902, 'b', '2');
        let mut stored_c = FailedUpdate::from_release(&failed_c);
        stored_c.notice_unread = false;
        stored_c.save(&record_path).unwrap();

        let completed_b = tempfile::Builder::new()
            .prefix(".okilum-update-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        fs::write(completed_b.path().join("completed"), b"committed\n").unwrap();

        // Fresh tracker at startup of manually restored A while C's failure record is on disk.
        let tracker = FailedUpdateTracker::new();
        let ev = tracker.record_rollback(Some(completed_b.path()), Some(&record_path));
        assert!(ev.manual_restore);
        assert!(!ev.identity_known);
        assert!(ev.show_notice);
        assert_eq!(ev.notice_message(), MANUAL_RESTORED_MESSAGE);
        assert_eq!(
            tracker.current(),
            Some(stored_c),
            "manual restore must keep an earlier genuine failed-build record loaded"
        );
        assert_eq!(
            tracker.decide(&failed_c, false, true),
            ReleasePolicy::SkipFailedAuto
        );
        assert_eq!(
            tracker.decide(&failed_c, true, false),
            ReleasePolicy::OfferFailedManual { download: false }
        );
    }

    #[test]
    fn decide_release_skips_same_build_auto_offers_manual_and_clears_on_newer_or_rebuilt() {
        let same = sample_release(8761, 'a', '1');
        let rebuilt_hash = sample_release(8761, 'b', '1');
        let rebuilt_source = sample_release(8761, 'a', '2');
        let newer = sample_release(8762, 'd', '3');
        let failed = FailedUpdate::from_release(&same);

        assert_eq!(
            decide_release(Some(&failed), &same, false, true),
            ReleasePolicy::SkipFailedAuto
        );
        assert_eq!(
            decide_release(Some(&failed), &same, true, false),
            ReleasePolicy::OfferFailedManual { download: false }
        );
        assert_eq!(
            decide_release(Some(&failed), &same, true, true),
            ReleasePolicy::OfferFailedManual { download: true }
        );
        // Newer build or changed hash/source proceeds automatically without clearing.
        for other in [&newer, &rebuilt_hash, &rebuilt_source] {
            assert_eq!(
                decide_release(Some(&failed), other, false, true),
                ReleasePolicy::Proceed
            );
        }
        assert_eq!(
            decide_release(None, &same, false, true),
            ReleasePolicy::Proceed
        );
    }

    #[test]
    fn running_remembered_or_newer_build_clears_record() {
        let same = sample_release(8761, 'a', '1');
        let failed = FailedUpdate::from_release(&same);
        assert!(!failed.cleared_by_running(8760, &same.source));
        assert!(!failed.cleared_by_running(8761, &"2".repeat(40)));
        assert!(failed.cleared_by_running(8761, &same.source));
        assert!(failed.cleared_by_running(8762, &"2".repeat(40)));
    }

    #[test]
    fn save_load_clear_and_resilience_to_missing_damaged_and_unwritable_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RECORD_FILE);

        // Missing record returns None and clear is a no-op.
        assert_eq!(FailedUpdate::load(&path), None);
        assert!(clear(&path).is_ok());

        // Round-trip save and load.
        let mut record = FailedUpdate::from_release(&sample_release(8761, 'a', '1'));
        record.save(&path).unwrap();
        assert_eq!(FailedUpdate::load(&path), Some(record.clone()));

        // Acknowledged notice stays persisted with the failed build.
        record.notice_unread = false;
        record.save(&path).unwrap();
        assert_eq!(FailedUpdate::load(&path), Some(record.clone()));

        // Damaged / invalid records return None without failing.
        for bad in [
            b"{not json".as_slice(),
            b"{}".as_slice(),
            br#"{"schema":2,"build":8761,"version":"0.1.8761","channel":"beta","source":"1111111111111111111111111111111111111111","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","notice_unread":true}"#.as_slice(),
            br#"{"schema":1,"build":8761,"version":"0.1.8761","channel":"beta","source":"short","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","notice_unread":true}"#.as_slice(),
        ] {
            fs::write(&path, bad).unwrap();
            assert_eq!(FailedUpdate::load(&path), None);
        }

        clear(&path).unwrap();
        assert!(!path.exists());

        // Unwritable directory: save returns Err (non-fatal to callers) and load returns None.
        let ro_dir = dir.path().join("readonly");
        fs::create_dir(&ro_dir).unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let ro_path = ro_dir.join(RECORD_FILE);
        assert!(record.save(&ro_path).is_err());
        assert_eq!(FailedUpdate::load(&ro_path), None);
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn tracker_persists_across_restarts_and_clears_on_newer_build_or_successful_start() {
        let state_dir = tempfile::tempdir().unwrap();
        let record_path = state_dir.path().join(RECORD_FILE);
        let stage = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let failed_rel = sample_release(8761, 'a', '1');
        let newer_rel = sample_release(8762, 'b', '2');
        fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&failed_rel).unwrap(),
        )
        .unwrap();

        // Process 1: rollback launch records build and marks notice unread.
        let t1 = FailedUpdateTracker::new();
        assert!(
            t1.record_rollback(Some(stage.path()), Some(&record_path))
                .identity_known
        );
        assert!(t1.notice_unread());
        assert_eq!(
            t1.decide(&failed_rel, false, true),
            ReleasePolicy::SkipFailedAuto
        );

        // Process 2: restart WITHOUT closing the notice -> notice comes back unread.
        let t2 = FailedUpdateTracker::new();
        assert!(t2.load_at_start(Some(&record_path), false, Some(8760), &"0".repeat(40)));
        assert!(t2.notice_unread());
        assert_eq!(
            t2.decide(&failed_rel, false, true),
            ReleasePolicy::SkipFailedAuto
        );

        // User closes or acts on the notice -> unread becomes false, build still remembered.
        t2.acknowledge(Some(&record_path));
        assert!(!t2.notice_unread());

        // Process 3: restart AFTER closing notice -> notice does not reappear,
        // automatic check still skips failed build, manual check offers it.
        let t3 = FailedUpdateTracker::new();
        assert!(!t3.load_at_start(Some(&record_path), false, Some(8760), &"0".repeat(40)));
        assert!(!t3.notice_unread());
        assert_eq!(
            t3.decide(&failed_rel, false, true),
            ReleasePolicy::SkipFailedAuto
        );
        assert_eq!(
            t3.decide(&failed_rel, true, false),
            ReleasePolicy::OfferFailedManual { download: false }
        );
        assert_eq!(
            t3.decide(&failed_rel, true, true),
            ReleasePolicy::OfferFailedManual { download: true }
        );

        // Unconfirmed update start (is_receipt = true) does NOT clear the record yet.
        let t_receipt = FailedUpdateTracker::new();
        assert!(!t_receipt.load_at_start(Some(&record_path), true, Some(8761), &failed_rel.source));
        assert!(record_path.exists());

        // Confirmed/ordinary start of the remembered build clears the record.
        let t_success = FailedUpdateTracker::new();
        assert!(!t_success.load_at_start(
            Some(&record_path),
            false,
            Some(8761),
            &failed_rel.source
        ));
        assert!(!record_path.exists());
        assert_eq!(t_success.current(), None);

        // Re-record and verify a newer build proceeds without erasing until confirmed start.
        assert!(
            t_success
                .record_rollback(Some(stage.path()), Some(&record_path))
                .identity_known
        );
        t_success.acknowledge(Some(&record_path));
        assert_eq!(
            t_success.decide(&newer_rel, false, true),
            ReleasePolicy::Proceed
        );
        assert!(record_path.exists());
        t_success.clear_if_running(Some(8760), &"0".repeat(40), Some(&record_path));
        assert!(record_path.exists());
        t_success.clear_if_running(Some(8762), &newer_rel.source, Some(&record_path));
        assert!(!record_path.exists());
        assert_eq!(t_success.current(), None);
    }

    #[test]
    fn tracker_with_unwritable_or_damaged_record_never_blocks_updates() {
        let dir = tempfile::tempdir().unwrap();
        let ro_dir = dir.path().join("ro");
        fs::create_dir(&ro_dir).unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let ro_path = ro_dir.join(RECORD_FILE);
        let rel = sample_release(8761, 'a', '1');

        let t = FailedUpdateTracker::new();
        assert!(!t.load_at_start(Some(&ro_path), false, Some(8760), &"0".repeat(40)));
        assert_eq!(t.decide(&rel, false, true), ReleasePolicy::Proceed);
        // Damaged file on disk also falls back cleanly.
        let rw_path = dir.path().join(RECORD_FILE);
        fs::write(&rw_path, b"corrupt{").unwrap();
        assert!(!t.load_at_start(Some(&rw_path), false, Some(8760), &"0".repeat(40)));
        assert_eq!(t.decide(&rel, false, true), ReleasePolicy::Proceed);
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn r2_different_release_or_newer_offer_does_not_erase_failed_record() {
        let state_dir = tempfile::tempdir().unwrap();
        let record_path = state_dir.path().join(RECORD_FILE);
        let stage = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let beta_103 = sample_release(8103, 'a', '1');
        let mut stable_102 = sample_release(8102, 'b', '2');
        stable_102.channel = "stable".into();
        let beta_104 = sample_release(8104, 'c', '3');
        fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&beta_103).unwrap(),
        )
        .unwrap();

        let t = FailedUpdateTracker::new();
        assert!(
            t.record_rollback(Some(stage.path()), Some(&record_path))
                .identity_known
        );
        t.acknowledge(Some(&record_path));

        // Switch to Stable 8102 and check: 8102 proceeds, 8103 stays remembered.
        assert_eq!(t.decide(&stable_102, false, true), ReleasePolicy::Proceed);
        assert!(
            record_path.exists(),
            "checking Stable 8102 must not erase failed Beta 8103"
        );
        // Switch back to Beta: automatic check must still skip 8103.
        assert_eq!(
            t.decide(&beta_103, false, true),
            ReleasePolicy::SkipFailedAuto
        );
        // Newer 8104 is offered automatically, and 8103 is still remembered until confirmed start.
        assert_eq!(t.decide(&beta_104, false, true), ReleasePolicy::Proceed);
        assert!(
            record_path.exists(),
            "offering newer 8104 must not erase failed 8103 before start"
        );
        assert_eq!(
            t.decide(&beta_103, false, true),
            ReleasePolicy::SkipFailedAuto
        );
    }

    #[test]
    fn r2_fifo_at_record_or_expected_json_does_not_block() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let fifo = dir.path().join("expected.json");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

        let p1 = fifo.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(FailedUpdate::load(&p1));
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(None),
            "FIFO at record path must not block load"
        );

        let stage_path = dir.path().to_path_buf();
        let (tx2, rx2) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx2.send(FailedUpdate::from_rolled_back_stage(&stage_path));
        });
        assert_eq!(
            rx2.recv_timeout(Duration::from_secs(2)),
            Ok(None),
            "FIFO at expected.json must not block from_rolled_back_stage"
        );
    }

    #[test]
    fn red_4314_rollback_keeps_restored_notice_and_skips_same_build_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let stage = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(dir.path())
            .unwrap();
        let rel = sample_release(8761, 'a', '1');
        fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&rel).unwrap(),
        )
        .unwrap();
        let record = dir.path().join(RECORD_FILE);
        let t1 = FailedUpdateTracker::new();
        assert!(
            t1.record_rollback(Some(stage.path()), Some(&record))
                .identity_known
        );
        assert!(t1.notice_unread());
        assert_eq!(t1.decide(&rel, false, true), ReleasePolicy::SkipFailedAuto);
        // After a restart without closing the notice, it returns unread and still skips the build.
        let t2 = FailedUpdateTracker::new();
        assert!(t2.load_at_start(Some(&record), false, Some(8760), &"0".repeat(40)));
        assert!(t2.notice_unread());
        assert_eq!(t2.decide(&rel, false, true), ReleasePolicy::SkipFailedAuto);
    }

    #[test]
    fn r3_acknowledged_rollback_is_not_resurrected_by_second_record_or_forward() {
        let dir = tempfile::tempdir().unwrap();
        let stage = tempfile::Builder::new()
            .prefix(
                ".okilum-update-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-",
            )
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(dir.path())
            .unwrap();
        let rel = sample_release(8761, 'a', '1');
        fs::write(
            stage.path().join("expected.json"),
            serde_json::to_vec(&rel).unwrap(),
        )
        .unwrap();
        let record = dir.path().join(RECORD_FILE);
        let t = FailedUpdateTracker::new();
        assert!(
            t.record_rollback(Some(stage.path()), Some(&record))
                .show_notice
        );
        t.acknowledge(Some(&record));
        assert!(!t.notice_unread());

        // Same stage recorded again (e.g. take_launch_notice then start()) must NOT resurrect unread.
        let t_takeover = FailedUpdateTracker::new();
        let ev = t_takeover.record_rollback(Some(stage.path()), Some(&record));
        assert!(ev.identity_known && !ev.show_notice);
        assert!(
            !t_takeover.notice_unread(),
            "same rollback event resurrected acknowledged notice on second record"
        );
        // Forwarded delivery after user already closed the notice must NOT resurrect unread.
        let stage_id = FailedUpdate::stage_event_id(stage.path());
        let t_fwd = FailedUpdateTracker::new();
        let ev_fwd = t_fwd
            .reload_after_forwarded_rollback(stage_id.as_deref(), false, Some(&record))
            .unwrap();
        assert!(ev_fwd.identity_known && !ev_fwd.show_notice);
        assert!(
            !t_fwd.notice_unread(),
            "forwarded rollback resurrected acknowledged notice"
        );

        // A real second rollback of the SAME build has a new stage directory and shows again.
        let stage2 = tempfile::Builder::new()
            .prefix(
                ".okilum-update-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-",
            )
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(dir.path())
            .unwrap();
        fs::write(
            stage2.path().join("expected.json"),
            serde_json::to_vec(&rel).unwrap(),
        )
        .unwrap();
        let ev2 = t.record_rollback(Some(stage2.path()), Some(&record));
        assert!(ev2.identity_known && ev2.show_notice);
        assert!(t.notice_unread());

        // A delayed forward for the older stage1 does not clobber stage2.
        let ev_stale = t.reload_after_forwarded_rollback(stage_id.as_deref(), false, Some(&record));
        assert_eq!(ev_stale, None);
        assert!(t.notice_unread());
    }

    #[test]
    fn closing_an_older_message_keeps_a_newer_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join(RECORD_FILE);
        let stage = |build, sha| {
            let stage = tempfile::Builder::new()
                .prefix(".okilum-update-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(dir.path())
                .unwrap();
            let release = serde_json::to_vec(&sample_release(build, sha, '1')).unwrap();
            fs::write(stage.path().join("expected.json"), release).unwrap();
            stage
        };
        let (a, b) = (stage(8761, 'a'), stage(8762, 'b'));
        let running = FailedUpdateTracker::new();
        running.record_rollback(Some(a.path()), Some(&record));
        // The start after rollback B stores it; A is closed before B arrives.
        FailedUpdateTracker::new().record_rollback(Some(b.path()), Some(&record));
        let id = FailedUpdateTracker::stored_event_id(b.path(), Some(&record));
        running.acknowledge(Some(&record));
        let event = running.reload_after_forwarded_rollback(id.as_deref(), false, Some(&record));
        assert!(event.is_some_and(|event| event.identity_known && event.show_notice));
        assert_eq!(running.current().unwrap().build, 8762);

        // A confirmed update removed the record: a late close or forward of B
        // neither writes it back nor counts as a new rollback.
        clear(&record).unwrap();
        running.acknowledge(Some(&record));
        assert!(!record.exists());
        let late = running.reload_after_forwarded_rollback(id.as_deref(), false, Some(&record));
        assert_eq!(late, None);
    }

    #[test]
    fn rollback_that_could_not_be_stored_is_still_told() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join(".okilum-update-x");
        let record = dir.path().join(RECORD_FILE);
        let mut older = FailedUpdate::from_release(&sample_release(8761, 'a', '1'));
        older.stage = Some(".okilum-update-older".into());
        older.notice_unread = false;
        older.save(&record).unwrap();
        let id = FailedUpdateTracker::stored_event_id(&stage, Some(&record));
        assert_eq!(id, None);
        let event =
            FailedUpdateTracker::new().reload_after_forwarded_rollback(None, false, Some(&record));
        assert!(event.is_some_and(|event| !event.identity_known && event.show_notice));

        // Forwarded manual restore preserves an earlier genuine failure record
        // while reporting manual_restore=true (#4568).
        let fwd_manual = FailedUpdateTracker::new();
        let manual_event = fwd_manual
            .reload_after_forwarded_rollback(None, true, Some(&record))
            .unwrap();
        assert!(
            manual_event.manual_restore && !manual_event.identity_known && manual_event.show_notice
        );
        assert_eq!(manual_event.notice_message(), MANUAL_RESTORED_MESSAGE);
        assert_eq!(fwd_manual.current().map(|f| f.build), Some(8761));
    }
}
