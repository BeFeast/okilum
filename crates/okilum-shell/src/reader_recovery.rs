//! A durable launch marker, separate from draft journals and disposable indexes.
#[cfg(unix)]
use anyhow::Result;
use gpui::App;
#[cfg(unix)]
use gpui::Global;
use std::{path::Path, sync::Arc};

/// The session or an administrator ended this process (SIGTERM, SIGINT).
pub(crate) static TERMINATED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Signal callbacks do only atomic stores. Saving, marker cleanup and GPUI
/// shutdown always run on the normal application thread, never in a handler.
#[cfg(unix)]
struct TerminationSignals {
    requested: Arc<std::sync::atomic::AtomicBool>,
    registrations: Vec<signal_hook_registry::SigId>,
}
#[cfg(unix)]
impl Global for TerminationSignals {}
#[cfg(unix)]
impl TerminationSignals {
    fn install() -> Result<Self> {
        let mut signals = Self {
            requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            registrations: vec![],
        };
        for signal in [rustix::process::Signal::TERM, rustix::process::Signal::INT] {
            let requested = signals.requested.clone();
            // SAFETY: these lock-free atomic stores are the entire signal handler.
            let registration = unsafe {
                signal_hook_registry::register(signal.as_raw(), move || {
                    requested.store(true, std::sync::atomic::Ordering::SeqCst);
                    TERMINATED.store(true, std::sync::atomic::Ordering::SeqCst);
                })?
            };
            signals.registrations.push(registration);
        }
        Ok(signals)
    }
    #[cfg(test)]
    fn requested(&self) -> bool {
        self.requested.load(std::sync::atomic::Ordering::SeqCst)
    }
}
#[cfg(unix)]
impl Drop for TerminationSignals {
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) {
            signal_hook_registry::unregister(registration);
        }
    }
}

#[cfg(unix)]
fn install_termination(cx: &mut App) {
    let signals = match TerminationSignals::install() {
        Ok(signals) => signals,
        Err(error) => {
            diagnostic_error!("Cannot install graceful termination handlers: {error}");
            return;
        }
    };
    let requested = signals.requested.clone();
    cx.set_global(signals);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            if requested.load(std::sync::atomic::Ordering::SeqCst) {
                // Use the same native quit path as the application/OS menu. Its
                // on_app_quit observers flush editors and window preferences.
                cx.update(|cx| cx.quit());
                break;
            }
        }
    })
    .detach();
}

#[cfg(test)]
use okilum_shell_platform::launch_marker::Run;
pub(crate) use okilum_shell_platform::launch_marker::{is_recovering, Prepared, RecoveryStartup};

pub(crate) fn install_prepared(prepared: Prepared, cx: &mut App) {
    // Tests install their own isolated signal handlers in subprocesses.
    #[cfg(unix)]
    if !cfg!(test) {
        install_termination(cx);
    }
    cx.set_global(RecoveryStartup(prepared.recovering));
    let runs = prepared.runs;
    let mut saving = Some(okilum_shell_kit::quit_watchdog::saving());
    cx.on_app_quit(move |cx| {
        let _saving = saving.take();
        // A canonical conflict with a durable draft is a clean quit. Failed
        // draft persistence (or an in-flight move) must retain the safety marker.
        // Not in the returned future: a stuck window teardown would keep it from
        // running, and the next launch would take this quit for a crash (#4193).
        if super::reader_editor::protect_all_for_quit(cx) {
            for run in &runs {
                if let Err(error) = run.clean() {
                    diagnostic_error!("Cannot finish Reader launch marker: {error}");
                }
            }
        }
        async {}
    })
    .detach();
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn install(directory: &Path, config_directory: Option<&Path>, cx: &mut App) {
    install_prepared(Prepared::begin(directory, config_directory), cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};
    #[gpui::test]
    fn os_quit_cleans_both_launch_markers(cx: &mut gpui::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("bundle");
        let config = root.path().join("config");
        let ran = std::rc::Rc::new(std::cell::Cell::new(false));
        let observed = ran.clone();
        cx.update(|cx| {
            install(&state, Some(&config), cx);
            for directory in [&state, &config] {
                assert_eq!(
                    fs::read_dir(directory.join("reader-runs")).unwrap().count(),
                    1
                );
            }
            // The next observer runs before GPUI closes windows and polls futures.
            let directories = [state.clone(), config.clone()];
            cx.on_app_quit(move |_| {
                for directory in &directories {
                    let mut markers = fs::read_dir(directory.join("reader-runs")).unwrap();
                    assert!(markers.next().is_none(), "marker outlived its observer");
                }
                observed.set(true);
                async {}
            })
            .detach();
            cx.shutdown();
        });
        assert!(ran.get(), "the checking observer ran");
        for directory in [&state, &config] {
            let next = Run::begin(directory).unwrap();
            assert!(next.stale.is_empty());
            next.clean().unwrap();
        }
    }

    // The real signal is delivered only to this subprocess, never to the test runner.
    #[cfg(unix)]
    #[test]
    fn signal_child() {
        let Some(directory) = std::env::var_os("OKILUM_SIGNAL_TEST_DIRECTORY") else {
            return;
        };
        let directory = PathBuf::from(directory);
        let signals = TerminationSignals::install().unwrap();
        let run = Run::begin(&directory).unwrap();
        use std::io::Write;
        diagnostic_println!("SIGNALS_READY");
        std::io::stdout().flush().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !signals.requested() {
            assert!(
                std::time::Instant::now() < deadline,
                "termination was not delivered"
            );
            std::thread::park_timeout(std::time::Duration::from_millis(10));
        }
        run.clean().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn termination_signals_are_graceful_but_sigkill_retains_crash_evidence() {
        use rustix::process::{kill_process, Pid, Signal};
        use std::io::{BufRead, BufReader, Read};
        use std::process::{Command, Stdio};
        for signal in [Signal::TERM, Signal::INT, Signal::KILL] {
            let directory = tempfile::tempdir().unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "reader_recovery::tests::signal_child",
                    "--nocapture",
                ])
                .env("OKILUM_SIGNAL_TEST_DIRECTORY", directory.path())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            let ready = output
                .by_ref()
                .lines()
                .any(|line| line.unwrap().contains("SIGNALS_READY"));
            assert!(ready, "child exited before installing signal handlers");
            kill_process(Pid::from_raw(child.id() as i32).unwrap(), signal).unwrap();
            // Keep stdout open and drain the test harness footer after readiness.
            // Dropping the pipe at the handshake would manufacture a BrokenPipe exit.
            std::io::copy(&mut output, &mut std::io::sink()).unwrap();
            let status = child.wait().unwrap();
            assert_eq!(status.success(), signal != Signal::KILL);
            let next = Run::begin(directory.path()).unwrap();
            assert_eq!(!next.stale.is_empty(), signal == Signal::KILL);
            next.clean().unwrap();
        }
    }

    #[gpui::test]
    fn either_state_location_can_trigger_safe_startup(cx: &mut gpui::TestAppContext) {
        for stale_config in [false, true] {
            let root =
                std::env::temp_dir().join(format!("okilum-two-roots-{}", uuid::Uuid::new_v4()));
            let state = root.join("com.befeast.okilum");
            let config = root.join("okilum");
            drop(Run::begin(if stale_config { &config } else { &state }).unwrap());
            cx.update(|cx| {
                install(&state, Some(&config), cx);
                assert!(is_recovering(cx));
            });
            // Both locations now carry the live launch, while all other files remain untouched.
            assert!(state.join("reader-runs").is_dir());
            assert!(config.join("reader-runs").is_dir());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn crash_marker_survives_drop_and_live_launches_are_not_crashes() {
        let directory =
            std::env::temp_dir().join(format!("okilum-run-test-{}", uuid::Uuid::new_v4()));
        let first = Run::begin(&directory).unwrap();
        assert!(first.stale.is_empty());
        let concurrent = Run::begin(&directory).unwrap();
        assert!(concurrent.stale.is_empty());
        concurrent.clean().unwrap();
        #[cfg(unix)]
        let inherited = first.lock().try_clone().unwrap();
        drop(first); // Release synchronously even while a duplicated descriptor exists.
        let recovered = Run::begin(&directory).unwrap();
        assert_eq!(recovered.stale.len(), 1);
        #[cfg(unix)]
        drop(inherited);
        recovered.clean().unwrap();
        let clean = Run::begin(&directory).unwrap();
        assert!(clean.stale.is_empty());
        clean.clean().unwrap();
        fs::remove_dir_all(directory).unwrap();
    }

    #[gpui::test]
    fn prepared_markers_install_detect_crashes_and_clean_on_shutdown(
        cx: &mut gpui::TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("bundle");
        let config = root.path().join("config");
        let crashed = Prepared::begin(&state, Some(&config));
        assert!(!crashed.recovering);
        drop(crashed);
        let prepared = Prepared::begin(&state, Some(&config));
        assert!(prepared.recovering);
        cx.update(|cx| {
            install_prepared(prepared, cx);
            assert!(is_recovering(cx));
            cx.shutdown();
        });
        let next = Prepared::begin(&state, Some(&config));
        assert!(!next.recovering);
        for run in &next.runs {
            run.clean().unwrap();
        }
    }
}
