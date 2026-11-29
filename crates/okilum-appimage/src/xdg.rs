//! XDG Base Directory data root for the AppImage install and its desktop payload.
//! One resolver for install, manager detection, re-entry and removal.
use std::path::{Path, PathBuf};

/// `$XDG_DATA_HOME` when the caller passes the process home and the variable is
/// non-empty and absolute. Otherwise `home/.local/share`.
///
/// The Base Directory Specification ignores an empty or relative value. A
/// caller that passes some other absolute home (unit tests, a sandbox) keeps
/// that home's `.local/share`: the pool exports `XDG_DATA_HOME` for the slot
/// account, and those tests must not write there. Production passes the
/// process `HOME`, so a desktop that moved its data root is honored.
pub fn data_home(home: &Path) -> PathBuf {
    if process_home_is(home) {
        if let Some(root) = absolute_data_home() {
            return root;
        }
    }
    default_data_home(home)
}

/// Historical default, also the place a previous build wrote before this
/// process started honoring `XDG_DATA_HOME`.
pub(crate) fn default_data_home(home: &Path) -> PathBuf {
    home.join(".local/share")
}

fn absolute_data_home() -> Option<PathBuf> {
    let value = std::env::var_os("XDG_DATA_HOME")?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

fn process_home_is(home: &Path) -> bool {
    match std::env::var_os("HOME") {
        Some(process_home) => Path::new(&process_home) == home,
        // No process home: an absolute `XDG_DATA_HOME` is the only root we have.
        None => true,
    }
}

#[cfg(test)]
pub(crate) fn with_process_dirs<T>(
    home: &Path,
    data: Option<&Path>,
    body: impl FnOnce() -> T,
) -> T {
    let previous_home = std::env::var_os("HOME");
    let previous_data = std::env::var_os("XDG_DATA_HOME");
    std::env::set_var("HOME", home);
    match data {
        Some(path) => std::env::set_var("XDG_DATA_HOME", path),
        None => std::env::remove_var("XDG_DATA_HOME"),
    }
    let _restore = ProcessDirsRestore {
        home: previous_home,
        data: previous_data,
    };
    body()
}

#[cfg(test)]
struct ProcessDirsRestore {
    home: Option<std::ffi::OsString>,
    data: Option<std::ffi::OsString>,
}

#[cfg(test)]
impl Drop for ProcessDirsRestore {
    fn drop(&mut self) {
        restore("HOME", &self.home);
        restore("XDG_DATA_HOME", &self.data);
    }
}

#[cfg(test)]
fn restore(key: &str, value: &Option<std::ffi::OsString>) {
    match value {
        Some(value) => std::env::set_var(key, value),
        None => std::env::remove_var(key),
    }
}
