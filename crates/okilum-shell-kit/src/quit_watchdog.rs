//! Bounds how long a quitting app can stay alive (#4193).
//!
//! GPUI limits only the futures its quit observers return. Closing the windows
//! (GPU driver and compositor calls), dropping views and the C exit handlers
//! all run on the main thread without a limit, and one that never returns
//! leaves a process without a window. The watchdog ends such a process, but
//! never before every save is done: each live [`Saving`] guard holds it back.
//!
//! GPUI runs the quit observers one after another, in registration order, and
//! there is no callback after the last one. So an observer that saves takes its
//! guard when it is registered, not when it runs: the save phase is over only
//! once each of them has run (or was unsubscribed) and dropped its guard.
//!
//! Only std is used here, so the module can be tested without GPUI.
#[cfg(target_os = "linux")]
use std::time::Duration;
use std::{
    sync::{Mutex, MutexGuard},
    time::Instant,
};

// Only Linux arms the watchdog; elsewhere the guards are just counted.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct State {
    /// Saves still to be done: observers yet to run, and writes in progress.
    saving: usize,
    /// When the quit began, or a save last began or ended.
    progress: Option<Instant>,
}
static STATE: Mutex<State> = Mutex::new(State {
    saving: 0,
    progress: None,
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// The status of a process the watchdog ended, as `timeout` uses. No save was
/// lost, but the quit was not clean.
pub const FORCED_EXIT: i32 = 124;

/// Holds the watchdog back until a save is done. Take it when registering the
/// quit observer, move it into the callback and drop it once that has written:
///
/// ```ignore
/// let mut saving = Some(quit_watchdog::saving());
/// cx.on_app_quit(move |cx| {
///     let _saving = saving.take();
/// ```
///
/// A write handed to another thread needs its own guard, owned by that thread.
/// A guard only holds back the watchdog, not an ordinary exit: the observer must
/// also block until that write is done. Neither belongs in the future it returns:
/// GPUI polls that after closing windows, and may drop it unfinished.
#[must_use]
pub struct Saving(());

pub fn saving() -> Saving {
    let mut state = state();
    state.saving += 1;
    state.progress = Some(Instant::now());
    Saving(())
}

impl Drop for Saving {
    fn drop(&mut self) {
        let mut state = state();
        state.saving -= 1;
        state.progress = Some(Instant::now());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stall {
    /// A save is still running or waiting for its turn. It is reported and never interrupted.
    Saving,
    /// Every save is done and the process is about to be ended.
    Teardown,
}

/// Start the limit: once every save is done and `grace` passes, the process
/// ends with [`FORCED_EXIT`] and without exit handlers, which can be what hangs.
/// `report` gets the state of every thread first, for at most a second.
#[cfg(target_os = "linux")]
pub fn arm(
    grace: Duration,
    report: impl Fn(Stall, Vec<String>) + Send + Sync + 'static,
) -> std::io::Result<()> {
    extern "C" {
        fn _exit(code: std::ffi::c_int) -> !;
    }
    state().progress = Some(Instant::now());
    let report = std::sync::Arc::new(report);
    let report = move |stall| {
        // The log itself may be what is stuck, so it is not waited for.
        let (done, wait) = std::sync::mpsc::channel();
        let report = report.clone();
        let started = std::thread::Builder::new()
            .name("quit-report".into())
            .spawn(move || {
                report(stall, threads());
                let _ = done.send(());
            });
        if started.is_ok() {
            let _ = wait.recv_timeout(Duration::from_secs(1));
        }
    };
    let stalled = move |state: &State| {
        state
            .progress
            .is_some_and(|progress| progress.elapsed() >= grace)
    };
    std::thread::Builder::new()
        .name("quit-watchdog".into())
        .spawn(move || {
            let mut reported_save = false;
            loop {
                std::thread::sleep(Duration::from_millis(50));
                let (late, saving) = {
                    let state = state();
                    (stalled(&state), state.saving > 0)
                };
                if !late || (saving && reported_save) {
                    continue;
                }
                if saving {
                    reported_save = true;
                    report(Stall::Saving);
                    continue;
                }
                report(Stall::Teardown);
                // A save may have begun meanwhile. Keep the lock while exiting,
                // so that another one cannot begin.
                let state = state();
                if state.saving == 0 && stalled(&state) {
                    // SAFETY: `_exit` has no preconditions.
                    unsafe { _exit(FORCED_EXIT) }
                }
            }
        })?;
    Ok(())
}

/// Name, state, kernel wait and system call of each thread, the main one first.
#[cfg(target_os = "linux")]
fn threads() -> Vec<String> {
    let mut ids: Vec<u32> = std::fs::read_dir("/proc/self/task")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    ids.sort_by_key(|id| (*id != std::process::id(), *id));
    ids.into_iter()
        .take(64)
        .map(|id| {
            let read = |file: &str| {
                std::fs::read_to_string(format!("/proc/self/task/{id}/{file}")).unwrap_or_default()
            };
            let stat = read("stat");
            // The name in `stat` may hold spaces and parentheses.
            let status = stat
                .rsplit_once(") ")
                .and_then(|(_, rest)| rest.split(' ').next())
                .unwrap_or("?");
            format!(
                "{id} {} {status} wchan={} syscall={}",
                read("comm").trim(),
                read("wchan").trim(),
                read("syscall").trim()
            )
        })
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{
        path::{Path, PathBuf},
        process::{Command, Stdio},
    };

    const CASE: &str = "OKILUM_QUIT_WATCHDOG_CASE";
    const DIRECTORY: &str = "OKILUM_QUIT_WATCHDOG_DIRECTORY";
    const GRACE: Duration = Duration::from_millis(300);

    /// Runs only as a subprocess: a quitting app whose main thread is stuck.
    #[test]
    fn stuck_quit_child() {
        let Ok(case) = std::env::var(CASE) else {
            return;
        };
        let directory = PathBuf::from(std::env::var_os(DIRECTORY).unwrap());
        let log = directory.join("report");
        // Registered before the watchdog starts, as the app's observers are.
        let mut observer = (case == "pending-observer").then(saving);
        if case != "unarmed" {
            arm(GRACE, move |stall, threads| {
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log)
                    .unwrap();
                writeln!(file, "{stall:?}\n{}", threads.join("\n")).unwrap();
                if case == "stuck-report" {
                    std::thread::sleep(Duration::from_secs(60));
                }
            })
            .unwrap();
        }
        if std::env::var(CASE).unwrap() == "slow-save" {
            let _saving = saving();
            std::thread::sleep(GRACE * 5);
            std::fs::write(directory.join("saved"), "complete").unwrap();
        }
        if observer.is_some() {
            // The quit stalls before this observer gets its turn.
            std::thread::sleep(GRACE * 5);
            let _saving = observer.take();
            std::fs::write(directory.join("saved"), "complete").unwrap();
        }
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(9);
    }

    /// The child's exit code, or None if it was still alive after `limit`.
    fn run(case: &str, directory: &Path, limit: Duration) -> Option<i32> {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["stuck_quit_child", "--test-threads=1"])
            .env(CASE, case)
            .env(DIRECTORY, directory)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while start.elapsed() < limit {
            if let Some(status) = child.try_wait().unwrap() {
                return Some(status.code().unwrap_or(-1));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        None
    }

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("okilum-quit-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_stuck_teardown_ends_and_reports_its_threads() {
        // Control: without the watchdog the same process stays alive.
        let control = directory("control");
        assert_eq!(run("unarmed", &control, Duration::from_secs(3)), None);
        let armed = directory("armed");
        assert_eq!(
            run("stuck", &armed, Duration::from_secs(20)),
            Some(FORCED_EXIT)
        );
        let report = std::fs::read_to_string(armed.join("report")).unwrap();
        assert!(report.starts_with("Teardown\n"), "{report}");
        assert!(report.contains(" quit-watchdog "), "{report}");
        for path in [control, armed] {
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn a_save_longer_than_the_limit_is_finished_first() {
        finishes_its_save("slow-save");
    }

    #[test]
    fn an_observer_still_to_run_is_waited_for() {
        finishes_its_save("pending-observer");
    }

    fn finishes_its_save(case: &str) {
        let path = directory(case);
        assert_eq!(run(case, &path, Duration::from_secs(20)), Some(FORCED_EXIT));
        assert_eq!(
            std::fs::read_to_string(path.join("saved")).unwrap(),
            "complete"
        );
        let report = std::fs::read_to_string(path.join("report")).unwrap();
        assert_eq!(report.matches("Saving\n").count(), 1, "{report}");
        assert_eq!(report.matches("Teardown\n").count(), 1, "{report}");
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn a_stuck_report_does_not_keep_the_process_alive() {
        let path = directory("report");
        assert_eq!(
            run("stuck-report", &path, Duration::from_secs(20)),
            Some(FORCED_EXIT)
        );
        std::fs::remove_dir_all(path).unwrap();
    }
}
