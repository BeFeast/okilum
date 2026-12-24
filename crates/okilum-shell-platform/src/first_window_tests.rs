use super::*;
use ::core::prelude::v1::test;

#[test]
fn the_message_gives_a_plain_reason_and_the_place_of_the_log() {
    let log = Path::new("state/reader-diagnostic.log");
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
        let text = message(cause, Some(log));
        assert!(text.contains(reason), "{cause}: {text}");
        assert!(!text.contains(cause), "technical text: {text}");
        assert!(text.contains(&log.display().to_string()), "{text}");
    }
    assert!(!message("", None).contains("Technical details"));
}

/// Whole launches, each in a process of its own: without a display server the
/// real GPUI platform runs here with no GPU.
#[cfg(target_os = "linux")]
mod launches {
    use super::*;
    use crate::reader_instance::{connect_reserved, open_lock, Instance, LaunchIntent};
    use gpui::{AppContext as _, TestAppContext};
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

    /// The part of the app's `run` that opens the first window.
    fn start(state: PathBuf) {
        let intent = LaunchIntent {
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
        };
        let Ok(Instance::Primary(_lock, _requests)) = connect_reserved(state.clone(), intent, None)
        else {
            panic!("control: this launch owns the state");
        };
        guard(Some(Trace::new(Some(state), None)));
        crate::platform::text_platform::application().run(|cx| {
            watch(cx);
            cx.open_window(Default::default(), |_, cx| cx.new(|_| Empty))
                .detach();
        });
    }

    #[test]
    fn a_window_that_nobody_can_see_ends_the_launch_with_a_message() {
        if let Some(state) = child() {
            return start(state);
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
            return start(state);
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
            return crate::startup_failure::show(&full.into());
        }
        run(
            "a_refused_start_without_a_window_still_gives_its_reason",
            &[],
        )
        .assert_told("The disk is full.", "no display server");
    }

    /// Controls: a failed window before one that opens, a panic on another
    /// thread, and any failure once a window is there end nothing.
    #[gpui::test]
    fn a_launch_that_gets_a_window_goes_on(cx: &mut TestAppContext) {
        let Some(state) = child() else {
            let launched = run(
                "a_launch_that_gets_a_window_goes_on",
                &[("GPUI_HEADLESS", "1")],
            );
            let output = String::from_utf8_lossy(&launched.output.stdout).into_owned();
            assert!(launched.output.status.success(), "{output}");
            assert!(output.contains("1 passed"), "{output}");
            assert!(launched.log().contains("window_open_failed"), "control");
            assert!(!launched.log().contains("first_window_failed"));
            assert_eq!(launched.shown(), None);
            return;
        };
        let trace = Trace::new(Some(state), None);
        guard(Some(trace.clone()));
        cx.update(watch);
        let failed = || attempted::<()>(Err(anyhow::anyhow!("Creating DirectX devices")));
        assert!(failed().is_err());
        cx.run_until_parked();
        assert!(std::thread::spawn(|| panic!("a worker")).join().is_err());
        attempted(Ok(())).unwrap();
        cx.executor().advance_clock(GRACE * 2);
        cx.run_until_parked();
        assert!(failed().is_err());
        cx.executor().advance_clock(GRACE * 2);
        cx.run_until_parked();
        assert!(std::panic::catch_unwind(|| panic!("later")).is_err());
        trace.flush();
    }
}
