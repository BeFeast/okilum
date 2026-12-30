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

/// Install layout for an explicit `home` argument. In unit tests, a tempfile
/// home must not follow the process `XDG_DATA_HOME` when `HOME` is unset.
pub(crate) fn data_home_for_install(home: &Path) -> PathBuf {
    #[cfg(test)]
    {
        let process_home = std::env::var_os("HOME").map(PathBuf::from);
        if process_home.as_deref() != Some(home) {
            return default_data_home(home);
        }
    }
    data_home(home)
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

// Exercise the real resolver in a child without changing the test process's
// environment while other tests may be reading it.
#[cfg(test)]
pub(crate) fn in_test_process(name: &str, case: &str, home: &Path, data: &Path) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture"])
        .env("HOME", home)
        .env("XDG_DATA_HOME", data)
        .env("OKILUM_XDG_TEST_CASE", case)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{name} ({case}): {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
