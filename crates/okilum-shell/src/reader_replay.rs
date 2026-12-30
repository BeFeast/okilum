//! FSEvents replay cursors are operational state, separate from disposable indexes.
use std::path::Path;

/// Directory events require the metadata walk that startup already performs.
/// They do not prove that every descendant note's bytes changed. Retain exact
/// file invalidations and let revision checks detect unreported child edits.
#[cfg(any(target_os = "macos", all(feature = "reader-test-support", not(test))))]
pub fn record_path(
    relative: &Path,
    directory: bool,
    dirty: &mut Vec<String>,
    directories: &mut Vec<String>,
) {
    let path = okilum_core::vault::note_path(relative);
    if directory || path.is_empty() {
        directories.push(path);
    } else {
        dirty.push(path);
    }
}

#[cfg(target_os = "macos")]
#[path = "reader_replay_macos.rs"]
mod native;
#[cfg(target_os = "macos")]
pub use native::prepare;

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
pub struct Replay {
    pub force_all: bool,
    pub dirty: Vec<String>,
    pub directories: Vec<String>,
}
#[cfg(not(target_os = "macos"))]
pub fn prepare(_: &Path, _: Option<&Path>, _: Option<&str>) -> Replay {
    Replay::default()
}
#[cfg(not(target_os = "macos"))]
impl Replay {
    pub fn save(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}
