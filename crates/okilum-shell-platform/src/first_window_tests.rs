use super::*;
use ::core::prelude::v1::test;

#[test]
fn the_message_gives_a_plain_reason_and_names_the_log() {
    for (cause, reason) in [
        (
            "Creating DirectX render pipelines: The parameter is incorrect. (0x80070057)",
            "the graphics system of this computer did not start",
        ),
        (
            "failed to initialize graphics: Getting DXGI adapter",
            "the graphics system of this computer did not start",
        ),
        (
            "no display server: neither WAYLAND_DISPLAY nor DISPLAY is set",
            "it could not connect to the desktop",
        ),
        (
            "Access is denied. (0x80070005)",
            "the system did not create it",
        ),
    ] {
        let text = message(cause, true);
        assert!(text.contains(reason), "{cause}: {text}");
        assert!(!text.contains(cause), "technical text: {text}");
        assert!(text.contains(LOG_FILE), "{text}");
    }
    assert!(!message("", false).contains("Technical details"));
}

/// Whole launches, each in a process of its own: without a display server the
/// real GPUI platform runs here with no GPU.
#[cfg(target_os = "linux")]
mod launches {
    use super::*;
    use crate::reader_instance::{connect_reserved, open_lock, Instance, LaunchIntent};
    use gpui::AppContext as _;
    use std::path::PathBuf;
    use std::time::Instant;

    const STATE: &str = "OKILUM_FIRST_WINDOW_TEST";

    /// The state directory in the child, nothing in the parent. A launch that
    /// stays behind hidden fails its test instead of keeping it waiting.
    fn child() -> Option<PathBuf> {
        let state = std::env::var_os(STATE).map(PathBuf::from)?;
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(20));
            std::process::exit(77);
        });
        Some(state)
    }

    struct Launched {
        fixture: tempfile::TempDir,
        output: std::process::Output,
        took: Duration,
    }

    /// Run `test` again as a launch. Its `zenity` writes down what it was asked
    /// to show and then stays open like a message that nobody has read yet.
    fn run(test: &str, environment: &[(&str, &str)]) -> Launched {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = tempfile::tempdir().unwrap();
        let tools = fixture.path().join("bin");
        std::fs::create_dir(&tools).unwrap();
        let shown = fixture.path().join("shown");
        let zenity = tools.join("zenity");
        std::fs::write(
            &zenity,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >'{0}.part'\nmv '{0}.part' '{0}'\nexec sleep 20\n",
                shown.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&zenity, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        let started = Instant::now();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("first_window::tests::launches::{test}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("GPUI_HEADLESS")
            .env("PATH", format!("{}:{path}", tools.display()))
            .env(STATE, fixture.path().join("state"))
            .envs(environment.iter().copied())
            .output()
            .unwrap();
        Launched {
            fixture,
            output,
            took: started.elapsed(),
        }
    }

    impl Launched {
        fn log(&self) -> String {
            let log = self.fixture.path().join("state/reader-diagnostic.log");
            std::fs::read_to_string(log).unwrap_or_default()
        }

        fn shown(&self) -> Option<String> {
            std::fs::read_to_string(self.fixture.path().join("shown")).ok()
        }

        fn assert_nothing_told(&self) {
            assert!(!self.log().contains("first_window_failed"));
            assert_eq!(self.shown(), None);
        }

        /// It ended with [`EXIT`], says why, and is in nobody's way.
        fn assert_told(&self, reason: &str, cause: &str) {
            let text = String::from_utf8_lossy(&self.output.stderr);
            assert_eq!(self.output.status.code(), Some(EXIT), "{text}");
            assert!(self.took < Duration::from_secs(15), "it waited: {text}");
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.shown().is_none() {
                assert!(Instant::now() < deadline, "no message: {text}");
                std::thread::sleep(Duration::from_millis(20));
            }
            let shown = self.shown().unwrap();
            let state = self.fixture.path().join("state");
            assert!(!shown.contains(state.to_str().unwrap()), "a path: {shown}");
            assert!(shown.contains(TITLE) && shown.contains(reason), "{shown}");
            let line = self.log();
            let line = (line.lines())
                .find(|line| line.contains("\"first_window_failed\""))
                .unwrap_or_else(|| panic!("nothing logged: {line}"));
            assert!(line.contains(cause), "{line}");
            // The message is still open, and the next start is not swallowed.
            open_lock(&self.fixture.path().join("state"))
                .unwrap()
                .try_lock()
                .expect("the instance lock is free");
        }
    }

    struct Empty;
    impl gpui::Render for Empty {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::div()
        }
    }

    fn intent() -> LaunchIntent {
        LaunchIntent {
            vault: None,
            open_path: None,
            note: None,
            index_dir: None,
            query: None,
            use_html: false,
            copy_source: false,
            jump: false,
            link: None,
            single_file: false,
            new_draft: false,
            update_refused: None,
            update_rolled_back: false,
            update_rolled_back_stage: None,
            update_restored_manually: false,
        }
    }

    /// The part of the app's `run` that opens windows: like the start screen
    /// after a saved window, each next one is tried once `between` has passed.
    fn start(state: PathBuf, windows: usize, between: Duration) {
        let owner = connect_reserved(state.clone(), intent(), None);
        let Ok(Instance::Primary(_lock, _requests)) = owner else {
            panic!("control: this launch owns the state");
        };
        leak_lock();
        guard(Some(Trace::new(Some(state), None)));
        crate::platform::text_platform::application().run(move |cx| {
            let attempt = attempt();
            cx.spawn(async move |cx| {
                let _attempt = attempt;
                for window in 0..windows {
                    if window > 0 {
                        cx.background_executor().timer(between).await;
                    }
                    let opening = cx
                        .update(|cx| cx.open_window(Default::default(), |_, cx| cx.new(|_| Empty)));
                    if opening.await.is_ok() {
                        leave_with(0);
                    }
                }
            })
            .detach();
        });
    }

    fn leave_with(code: i32) -> ! {
        LAUNCH.lock().unwrap().iter().for_each(|launch| {
            launch.trace.iter().for_each(Trace::flush);
        });
        std::process::exit(code)
    }

    /// A library in this process that opens files without close-on-exec.
    fn leak_lock() {
        for entry in std::fs::read_dir("/proc/self/fd").unwrap() {
            let path = entry.unwrap().path();
            let file = std::fs::read_link(&path).unwrap_or_default();
            if file.ends_with("reader-instance.lock") {
                let descriptor = path.file_name().unwrap().to_str().unwrap();
                // SAFETY: duplicates a descriptor of this process.
                let copy = unsafe { libc::dup(descriptor.parse().unwrap()) };
                assert!(copy > 2, "control: leaked");
                return;
            }
        }
        panic!("control: the lock is open");
    }

    #[test]
    fn a_window_that_nobody_can_see_ends_the_launch_with_a_message() {
        if let Some(state) = child() {
            return start(state, 1, Duration::ZERO);
        }
        run(
            "a_window_that_nobody_can_see_ends_the_launch_with_a_message",
            &[],
        )
        .assert_told("it could not connect to the desktop", "no display server");
    }

    /// GPUI panics before the app's own code runs, as it does on Windows when
    /// the graphics do not start.
    #[test]
    fn a_platform_that_does_not_start_ends_the_launch_with_a_message() {
        if let Some(state) = child() {
            return start(state, 1, Duration::ZERO);
        }
        run(
            "a_platform_that_does_not_start_ends_the_launch_with_a_message",
            &[
                ("WAYLAND_DISPLAY", "okilum-no-such-socket"),
                ("XDG_RUNTIME_DIR", "/nonexistent"),
            ],
        )
        .assert_told("Okilum could not open its window", "\"error\"");
    }

    /// The process that says why a start was refused has no window either.
    #[test]
    fn a_refused_start_without_a_window_still_gives_its_reason() {
        if let Some(state) = child() {
            guard(Some(Trace::new(Some(state), None)));
            let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
            crate::startup_failure::show(&full.into());
            return;
        }
        run(
            "a_refused_start_without_a_window_still_gives_its_reason",
            &[],
        )
        .assert_told("The disk is full.", "no display server");
    }

    /// A fallback that loads for longer than any short grace still opens.
    #[test]
    fn a_slow_fallback_that_opens_is_waited_for() {
        if let Some(state) = child() {
            fail_next_windows(1);
            return start(state, 2, Duration::from_millis(2500));
        }
        let launched = run(
            "a_slow_fallback_that_opens_is_waited_for",
            &[("GPUI_HEADLESS", "1")],
        );
        let output = String::from_utf8_lossy(&launched.output.stderr).into_owned();
        assert_eq!(launched.output.status.code(), Some(0), "{output}");
        assert!(launched.log().contains("window_open_failed"), "control");
        launched.assert_nothing_told();
    }

    #[test]
    fn a_fallback_that_fails_too_ends_the_launch() {
        if let Some(state) = child() {
            fail_next_windows(2);
            return start(state, 2, Duration::from_millis(50));
        }
        let launched = run(
            "a_fallback_that_fails_too_ends_the_launch",
            &[("GPUI_HEADLESS", "1")],
        );
        launched.assert_told("the graphics system of this computer", "DirectX devices");
        assert_eq!(launched.log().matches("window_open_failed").count(), 2);
    }

    /// A second start is answered while the main thread still handles the only
    /// failed window. The request waits in the queue; its window can open.
    #[test]
    fn a_request_queued_before_the_last_attempt_ends_is_opened() {
        const TEST: &str = "a_request_queued_before_the_last_attempt_ends_is_opened";
        if let Some(state) = child() {
            let owner = connect_reserved(state.clone(), intent(), None);
            let Ok(Instance::Primary(_lock, requests)) = owner else {
                panic!("control: this launch owns the state");
            };
            let trace = Trace::new(Some(state.clone()), None);
            guard(Some(trace.clone()));
            fail_next_windows(1);
            return crate::platform::text_platform::application().run(move |cx| {
                let queue = requests.clone();
                // Like the app's own loop over this queue.
                cx.spawn(async move |cx| {
                    while queue.recv().await.is_ok() {
                        let opening = cx.update(|cx| {
                            let opening =
                                cx.open_window(Default::default(), |_, cx| cx.new(|_| Empty));
                            (attempt(), opening)
                        });
                        let trace = trace.clone();
                        cx.spawn(async move |cx| {
                            let (_attempt, opening) = opening;
                            opening.await.unwrap();
                            // It stays: nothing ends the launch any more.
                            cx.background_executor()
                                .timer(Duration::from_millis(500))
                                .await;
                            trace.flush();
                            std::process::exit(0);
                        })
                        .detach();
                    }
                })
                .detach();
                let last = attempt();
                let opening = cx.open_window(Default::default(), |_, cx| cx.new(|_| Empty));
                cx.spawn(async move |_| {
                    let _last = last;
                    assert!(opening.await.is_err(), "control: it fails");
                    std::thread::spawn(move || {
                        let second = connect_reserved(state, intent(), None);
                        assert!(matches!(second, Ok(Instance::Forwarded)), "control");
                    });
                    while requests.is_empty() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                })
                .detach();
            });
        }
        let launched = run(TEST, &[("GPUI_HEADLESS", "1")]);
        let output = String::from_utf8_lossy(&launched.output.stderr).into_owned();
        assert_eq!(launched.output.status.code(), Some(0), "{output}");
        assert!(launched.log().contains("window_open_failed"), "control");
        launched.assert_nothing_told();
    }

    /// Descriptors far above the usual limits are swept too, where the system
    /// allows them.
    #[test]
    fn the_sweep_reaches_the_highest_open_descriptor() {
        let file = std::fs::File::open("/dev/null").unwrap();
        let mut limits = rustix::process::getrlimit(rustix::process::Resource::Nofile);
        limits.current = limits.maximum;
        rustix::process::setrlimit(rustix::process::Resource::Nofile, limits).unwrap();
        let wanted = match limits.maximum {
            Some(maximum) if maximum <= 70_000 => maximum as i32 - 100,
            _ => 70_000,
        };
        let source = std::os::fd::AsRawFd::as_raw_fd(&file);
        // SAFETY: plain calls on descriptors of this test.
        let high = unsafe { libc::fcntl(source, libc::F_DUPFD, wanted) };
        assert!(
            high >= wanted,
            "control: {}",
            std::io::Error::last_os_error()
        );
        assert!(descriptor_limit() > high);
        // SAFETY: as above.
        unsafe { libc::close(high) };
    }

    /// An attempt that never ends does not keep a hidden process for ever.
    #[test]
    fn an_attempt_that_never_ends_is_given_up_at_last() {
        if let Some(state) = child() {
            drop(open_lock(&state).unwrap());
            guard(Some(Trace::new(Some(state), None)));
            std::mem::forget(attempt());
            fail_next_windows(1);
            assert!(attempted(|| Ok(())).is_err());
            give_up_after(Duration::from_millis(200));
            std::thread::sleep(Duration::from_secs(60));
        }
        run(
            "an_attempt_that_never_ends_is_given_up_at_last",
            &[("GPUI_HEADLESS", "1")],
        )
        .assert_told("the graphics system of this computer", "DirectX devices");
    }

    /// Once a window is there, its own panics are ordinary ones, also in the
    /// process that only says why a start was refused.
    #[test]
    fn a_panic_after_the_first_window_is_handled_as_usual() {
        if let Some(state) = child() {
            guard(Some(Trace::new(Some(state), None)));
            if std::env::var_os("REFUSED").is_some() {
                refuse("The start was refused.");
            }
            return crate::platform::text_platform::application().run(|cx| {
                let opening = cx.open_window(Default::default(), |_, cx| cx.new(|_| Empty));
                cx.spawn(async move |_| {
                    opening.await.unwrap();
                    panic!("after the first window");
                })
                .detach();
            });
        }
        for refused in [Some(("REFUSED", "1")), None] {
            let environment: Vec<_> = refused
                .into_iter()
                .chain([("GPUI_HEADLESS", "1")])
                .collect();
            let launched = run(
                "a_panic_after_the_first_window_is_handled_as_usual",
                &environment,
            );
            let output = String::from_utf8_lossy(&launched.output.stderr).into_owned();
            assert!(output.contains("after the first window"), "{output}");
            // The status of a failed test: the panic unwound to its end.
            assert_eq!(
                launched.output.status.code(),
                Some(101),
                "{refused:?}: {output}"
            );
            launched.assert_nothing_told();
        }
    }

    /// Controls: a failed window before one that opens, a panic on another
    /// thread, and any failure once a window is there end nothing.
    #[test]
    fn a_launch_that_gets_a_window_goes_on() {
        let Some(state) = child() else {
            let launched = run(
                "a_launch_that_gets_a_window_goes_on",
                &[("GPUI_HEADLESS", "1")],
            );
            let output = String::from_utf8_lossy(&launched.output.stdout).into_owned();
            assert!(launched.output.status.success(), "{output}");
            assert!(output.contains("1 passed"), "{output}");
            assert!(launched.log().contains("window_open_failed"), "control");
            launched.assert_nothing_told();
            return;
        };
        let trace = Trace::new(Some(state), None);
        guard(Some(trace.clone()));
        let failed = || attempted::<()>(|| Err(anyhow::anyhow!("Creating DirectX devices")));
        let first = attempt();
        assert!(failed().is_err());
        let fallback = attempt();
        drop(first);
        assert!(std::thread::spawn(|| panic!("a worker")).join().is_err());
        attempted(|| Ok(())).unwrap();
        drop(fallback);
        assert!(failed().is_err());
        drop(attempt());
        assert!(std::panic::catch_unwind(|| panic!("later")).is_err());
        trace.flush();
    }
}
