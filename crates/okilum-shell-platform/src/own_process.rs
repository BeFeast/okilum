//! Test support: a test that needs a process of its own.
use std::process::Command;

pub(crate) const CHILD: &str = "OKILUM_FULL_DISK_CHILD";

/// Some tests change state of the whole process, so the named one runs again in
/// its own.
/// Returns true in that child, false in the parent once the child has passed.
pub fn in_child(test: &str) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
