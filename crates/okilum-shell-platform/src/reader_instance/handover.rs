//! Launches during an update restart (#4255). The old version announces the
//! restart, a launch that waited for its quit leaves its request in the state
//! directory, and the version that the update helper starts collects it.
use super::Request;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

const ANNOUNCED: &str = "reader-update-restart";
const LEFT: &str = "reader-handover";
/// The AppImage helper waits 120 s for the old process, then verifies and
/// unpacks the new version.
const ANNOUNCEMENT: Duration = Duration::from_secs(5 * 60);
/// An older request is no surprise any more, only an unexpected window.
const REQUEST: Duration = Duration::from_secs(10 * 60);

/// A time in the future counts as recent: the clock was changed.
fn recent(path: &Path, limit: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| {
            modified.elapsed().is_ok_and(|age| age < limit) || modified.elapsed().is_err()
        })
}

pub(super) fn announce_update(directory: &Path) -> std::io::Result<()> {
    std::fs::write(directory.join(ANNOUNCED), b"")
}

pub(super) fn withdraw_update(directory: &Path) {
    let _ = std::fs::remove_file(directory.join(ANNOUNCED));
}

pub(super) fn update_announced(directory: &Path) -> bool {
    recent(&directory.join(ANNOUNCED), ANNOUNCEMENT)
}

/// Call only with the instance lock: the next owner has not collected yet.
pub(super) fn leave(directory: &Path, request: &Request) -> anyhow::Result<()> {
    let folder = directory.join(LEFT);
    std::fs::create_dir_all(&folder)?;
    let mut file = tempfile::NamedTempFile::new_in(&folder)?;
    file.write_all(&serde_json::to_vec(request)?)?;
    file.persist(folder.join(format!("{}.json", uuid::Uuid::new_v4())))?;
    Ok(())
}

/// Requests left for this owner, oldest first. The restart is over.
pub(super) fn collect(directory: &Path) -> Vec<Request> {
    withdraw_update(directory);
    let folder = directory.join(LEFT);
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };
    let mut left: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let request = recent(&path, REQUEST)
                .then(|| std::fs::read(&path).ok())
                .flatten()
                .and_then(|bytes| serde_json::from_slice::<Request>(&bytes).ok());
            let modified = entry.metadata().and_then(|m| m.modified()).ok();
            // One that cannot be removed would open again at every start.
            std::fs::remove_file(&path).ok()?;
            if request.is_none() {
                diagnostic_error!("Dropped an old or unreadable request left during an update");
            }
            Some((modified, request?))
        })
        .collect();
    let _ = std::fs::remove_dir(&folder);
    left.sort_by_key(|(modified, _)| *modified);
    left.into_iter().map(|(_, request)| request).collect()
}
