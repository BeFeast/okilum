//! Graceful quit on SIGTERM and SIGINT (moved from the app crate's
//! `reader_recovery`, #3241). The quit hook that protects drafts stays there.
use anyhow::Result;
use gpui::{App, Global};
use std::sync::Arc;

/// Signal callbacks do only atomic stores. Saving, marker cleanup and GPUI
/// shutdown always run on the normal application thread, never in a handler.
struct TerminationSignals {
    requested: Arc<std::sync::atomic::AtomicBool>,
    registrations: Vec<signal_hook_registry::SigId>,
}
impl Global for TerminationSignals {}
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
                    crate::reader_instance::session_ended();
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
impl Drop for TerminationSignals {
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) {
            signal_hook_registry::unregister(registration);
        }
    }
}

pub fn install_termination(cx: &mut App) {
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
mod tests {
    use super::*;
    use crate::launch_marker::Run;
    use ::core::prelude::v1::test;
    use std::path::PathBuf;

    // The real signal is delivered only to this subprocess, never to the test runner.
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

    #[test]
    fn termination_signals_are_graceful_but_sigkill_retains_crash_evidence() {
        use rustix::process::{kill_process, Pid, Signal};
        use std::io::{BufRead, BufReader, Read};
        use std::process::{Command, Stdio};
        for signal in [Signal::TERM, Signal::INT, Signal::KILL] {
            let directory = tempfile::tempdir().unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "termination::tests::signal_child", "--nocapture"])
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
}
