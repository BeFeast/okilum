//! What the user sees when Okilum cannot write its own files (#4232): one
//! notice in an app that opened, or a window with the reason when a safety
//! check (the instance lock, Sprint isolation) refused the start.
use crate::reader_owned_windows;
use gpui::*;
use gpui_component::{
    button::Button, notification::Notification, v_flex, ActiveTheme as _, Root, Theme, TitleBar,
    WindowExt as _,
};
use okilum_shell_kit::{
    brand,
    storage_failure::{self, Outage, Reason},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

/// Show each outage of Okilum's own storage once, in the front window, whenever
/// it begins. It stays until the user closes it: if its window closes first, it
/// moves to the main window (#4244). It also goes away with the outage, that is
/// with the next successful save (#4347). Nothing is polled before that.
pub fn install_unsaved_notice(cx: &mut App) {
    let (send, failed) = async_channel::bounded(1);
    storage_failure::listen(move || {
        let _ = send.try_send(());
    });
    cx.on_window_closed(|cx, id| {
        let open = cx.try_global::<Open>();
        if let Some(open) = open.filter(|open| open.window.window_id() == id) {
            if !storage_failure::tell_again(open.outage, !cx.windows().is_empty()) {
                cx.remove_global::<Open>();
            }
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while failed.recv().await.is_ok() {
            // The endpoint and markers fail before any window exists. An outage
            // that ended meanwhile is not shown.
            while !cx.update(|cx| match storage_failure::outage() {
                Some(outage) => show_unsaved_notice(outage.reason.message(), Some(outage), cx),
                None => {
                    if cx.has_global::<Open>() {
                        let open = cx.remove_global::<Open>();
                        close_notice(open.window, cx);
                    }
                    true
                }
            }) {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        }
    })
    .detach();
}

/// The list of open windows could not be read at the start (#4240). A disk
/// outage already on screen explains more, and a later one replaces this.
pub fn show_unread_session(cx: &mut App) {
    cx.spawn(async move |cx| {
        while !cx.update(|cx| {
            storage_failure::outage().is_some()
                || show_unsaved_notice(
                    "Okilum couldn’t read which windows were open last time, so it didn’t \
                     reopen them. The saved list is kept, and Okilum tries again at the \
                     next start.",
                    None,
                    cx,
                )
        }) {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
    })
    .detach();
}

/// A repeated notice replaces the one still open instead of stacking.
struct Unsaved;

/// Where the notice is, until the user closes it.
#[derive(Clone, Copy)]
struct Open {
    outage: Outage,
    window: AnyWindowHandle,
    /// The window itself, or the one a tool such as Settings belongs to.
    main: AnyWindowHandle,
}
impl Global for Open {}

fn close_notice(window: AnyWindowHandle, cx: &mut App) {
    let _ = window.update(cx, |_, window, cx| {
        window.defer(cx, |window, cx| window.remove_notification::<Unsaved>(cx));
    });
}

/// `outage` is `None` for a notice that is not about the disk: it stays with its
/// window.
fn show_unsaved_notice(message: &'static str, outage: Option<Outage>, cx: &mut App) -> bool {
    let all = cx.windows();
    let previous = cx.try_global::<Open>().copied();
    // Only the same outage keeps its window; a new one goes to the front.
    let kept = previous.filter(|open| Some(open.outage) == outage);
    let kept = kept.and_then(|open| {
        let mut places = [open.window, open.main].into_iter();
        places.find(|window| all.contains(window))
    });
    // The window that has just closed may still be named the active one.
    let active = cx.active_window().filter(|window| all.contains(window));
    let windows = kept.into_iter().chain(active).chain(all);
    let Some(window) = windows.into_iter().find_map(|w| w.downcast::<Root>()) else {
        return false;
    };
    let main = reader_owned_windows::owner(window.into(), cx);
    let shown = window
        .update(cx, |_, window, cx| {
            // The root is on loan here, and the toast is pushed into it.
            window.defer(cx, move |window, cx| {
                let notice = Notification::new()
                    .id::<Unsaved>()
                    .message(message)
                    .placement(Anchor::BottomRight)
                    .py_2()
                    .autohide(false)
                    .on_close(move |_, cx| {
                        let open = cx.try_global::<Open>();
                        if open.is_some_and(|open| Some(open.outage) == outage) {
                            cx.remove_global::<Open>();
                        }
                    });
                window.push_notification(notice, cx);
            });
        })
        .is_ok();
    if let Some(outage) = outage.filter(|_| shown) {
        let window = window.into();
        cx.set_global(Open {
            outage,
            window,
            main,
        });
        // The notice of an earlier outage may still be open elsewhere.
        if let Some(old) = previous.map(|open| open.window).filter(|w| *w != window) {
            close_notice(old, cx);
        }
    }
    shown
}

fn refusal(error: &anyhow::Error) -> &'static str {
    if let Some(reason) = error.downcast_ref::<crate::reader_instance::NotHandedOver>() {
        return reason.message();
    }
    match storage_failure::reason(error) {
        Some(Reason::Full) => {
            "The disk is full. Okilum could not prepare its data folder, so it did not open. \
             Free up some space, then start Okilum again."
        }
        _ => {
            "Okilum could not open its data folder safely, so it did not start. If Okilum is \
             already running, switch to its window. Otherwise check the folder’s disk and \
             permissions, then start it again."
        }
    }
}

/// Okilum runs, or did a moment ago, if the start could not hand over.
fn title(error: &anyhow::Error) -> &'static str {
    if error.is::<crate::reader_instance::NotHandedOver>() {
        "Nothing was opened"
    } else {
        "Okilum could not start"
    }
}

/// Run a minimal app with only this window, until it is closed. The caller
/// holds no instance lock, so nothing here may read or write Okilum's state.
/// Returns whether the window was there to be read.
pub fn show(error: &anyhow::Error) -> bool {
    // An update can also start while an ordinary launch is inside the SDK.
    #[cfg(windows)]
    if crate::reader_instance::show_update_notice(error) {
        return true;
    }
    show_then(error, |_, _| {})
}

fn show_then(
    error: &anyhow::Error,
    then: impl FnOnce(WindowHandle<Root>, &mut App) + 'static,
) -> bool {
    crate::first_window::refuse(refusal(error));
    let shown = Arc::new(AtomicBool::new(false));
    let opened = shown.clone();
    let view = Refused {
        title: title(error),
        message: refusal(error),
        details: format!("{error:#}"),
    };
    crate::platform::text_platform::application()
        .with_assets(brand::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            if let Err(error) = brand::load_fonts(cx) {
                diagnostic_error!("Embedded typography unavailable: {error}");
            }
            Theme::sync_system_appearance(None, cx);
            brand::apply_theme(cx);
            let window = open(view, cx);
            cx.spawn(async move |cx| {
                let window = window.await;
                cx.update(|cx| match window {
                    Ok(window) => {
                        opened.store(true, Ordering::SeqCst);
                        cx.activate(true);
                        then(window, cx);
                    }
                    Err(error) => {
                        diagnostic_error!("Cannot show why Okilum did not start: {error:#}");
                        cx.quit();
                    }
                });
            })
            .detach();
        });
    shown.load(Ordering::SeqCst)
}

fn open(view: Refused, cx: &mut App) -> Task<Result<WindowHandle<Root>>> {
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
    let bounds = Bounds::centered(None, size(px(520.), px(260.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        app_id: Some("okilum".into()),
        ..TitleBar::window_options()
    };
    cx.open_window(options, move |window, cx| {
        window.set_window_title(view.title);
        let view = cx.new(|_| view);
        cx.new(|cx| Root::new(view, window, cx))
    })
}

struct Refused {
    title: &'static str,
    message: &'static str,
    details: String,
}

impl Render for Refused {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .p_4()
            .gap_3()
            .child(TitleBar::new().child(self.title))
            .child(self.message)
            .child(
                div()
                    .debug_selector(|| "startup-failure-details".into())
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.details.clone()),
            )
            .child(
                Button::new("startup-failure-quit")
                    .label("Quit")
                    .on_click(|_, _, cx| cx.quit()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[gpui::test]
    fn a_refused_start_opens_a_window_with_the_reason(cx: &mut TestAppContext) {
        let error = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::StorageFull));
        assert!(refusal(&error).starts_with("The disk is full."));
        assert_eq!(title(&error), "Okilum could not start");
        let view = Refused {
            title: title(&error),
            message: refusal(&error),
            details: format!("{error:#}"),
        };
        let opened = cx.update(|cx| {
            gpui_component::init(cx);
            open(view, cx)
        });
        cx.run_until_parked();
        let window = cx.update(|cx| cx.windows()[0]);
        drop(opened);
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();
        assert!(visual.debug_bounds("startup-failure-details").is_some());
    }

    #[test]
    fn a_start_that_could_not_hand_over_does_not_say_that_okilum_did_not_start() {
        use crate::reader_instance::NotHandedOver::{Closing, Silent};
        for reason in [Closing, Silent] {
            let error = anyhow::anyhow!("refused").context(reason);
            assert_eq!(title(&error), "Nothing was opened");
            assert_eq!(refusal(&error), reason.message());
        }
    }

    /// A process of its own on the real platform, without a display: only the
    /// closed window ends it. The update helper relies on the answer (#4254).
    #[cfg(target_os = "linux")]
    #[test]
    fn closing_the_window_returns_that_it_was_shown() {
        const NAME: &str = "startup_failure::tests::closing_the_window_returns_that_it_was_shown";
        const CHILD: &str = "OKILUM_TEST_REFUSAL_WINDOW";
        if std::env::var_os(CHILD).is_some() {
            let shown = show_then(&anyhow::anyhow!("refused"), |window, cx| {
                window
                    .update(cx, |_, window, _| window.remove_window())
                    .unwrap();
            });
            std::process::exit(if shown { 76 } else { 1 });
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact"])
            .env(CHILD, "1")
            .env("GPUI_HEADLESS", "1")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        let ended = loop {
            let ended = child.try_wait().unwrap();
            if ended.is_some() || started.elapsed() > Duration::from_secs(30) {
                break ended;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let _ = child.kill();
        assert_eq!(ended.and_then(|status| status.code()), Some(76));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_full_disk_starts_with_one_notice_keeps_state_and_saves_again(cx: &mut TestAppContext) {
        use crate::full_disk::{in_child, snapshot, FullDisk};
        use crate::launch_marker::Prepared;
        use crate::reader_instance::{connect_reserved, Instance, LaunchIntent};
        use okilum_shell_kit::reader_history::ReadingHistory;
        use okilum_shell_kit::reader_open_windows::{load_recorded_windows, write_modes};
        use okilum_shell_kit::reader_sidebar;
        use okilum_shell_kit::reader_ui_state as ui;

        if !in_child(
            "startup_failure::tests::a_full_disk_starts_with_one_notice_keeps_state_and_saves_again",
        ) {
            return;
        }
        let intent = || LaunchIntent {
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
        };
        // State of an earlier, finished session.
        let fixture = crate::full_disk::directory();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("vault");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("note.md"), "# Note\n").unwrap();
        std::fs::write(state.join("reader-instance.json"), "{\"earlier\":1}").unwrap();
        std::fs::write(
            state.join("reader-ui.json"),
            serde_json::json!({ "version": 1, "toolbar_labels": true }).to_string(),
        )
        .unwrap();
        let windows = [(vault.clone(), Some("note.md".to_owned()))];
        write_modes(&state, &windows, &[false]).unwrap();
        ReadingHistory::record_usable_document(&state, &vault, "note.md").unwrap();
        let sidebar_path = reader_sidebar::State::path(&state, &vault);
        let mut sidebar = reader_sidebar::State::default();
        sidebar.record_open("note.md", 1);
        sidebar.save(&sidebar_path).unwrap();
        for run in Prepared::begin(&state, None).runs {
            run.clean().unwrap();
        }
        // Lock files exist after any earlier session.
        drop(crate::reader_instance::open_lock(&state).unwrap());
        // The endpoint of an earlier owner is no user state: it is withdrawn.
        let endpoint = state.join("reader-instance.json");
        let saved = || {
            let mut files = snapshot(fixture.path());
            files.remove(&endpoint);
            files
        };
        let before = saved();
        assert!(before.len() >= 5, "{:?}", before.keys());

        let disk = FullDisk::fill();
        let Ok(Instance::Primary(_lock, requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("a full disk stopped the start");
        };
        let markers = Prepared::begin(&state, None);
        assert!(!markers.recovering, "a full disk is not a crash");
        cx.update(|cx| {
            gpui_component::init(cx);
            install_unsaved_notice(cx);
            ui::install(&state, cx);
            assert!(ui::toolbar_labels(cx), "saved settings are read");
        });
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|_| Refused {
                title: "",
                message: "",
                details: String::new(),
            });
            Root::new(view, window, cx)
        });
        let save_everything = |cx: &mut TestAppContext, sidebar: &mut reader_sidebar::State| {
            cx.update(|cx| {
                ui::set_shortcut_toast(true, cx);
                ui::flush(cx);
            });
            sidebar.record_open("other.md", 2);
            [
                write_modes(&state, &[], &[]).is_ok(),
                sidebar.save(&sidebar_path).is_ok(),
                ReadingHistory::record_usable_document(&state, &vault, "other.md").is_ok(),
            ]
        };
        for _ in 0..3 {
            assert_eq!(save_everything(cx, &mut sidebar), [false; 3]);
            cx.executor().advance_clock(Duration::from_secs(10));
            cx.run_until_parked();
        }
        let notices = window
            .update(cx, |_, window, cx| window.notifications(cx).len())
            .unwrap();
        assert_eq!(notices, 1, "one lasting notice for every refused file");
        assert_eq!(
            saved(),
            before,
            "saved files changed or partial files were left behind"
        );

        // The endpoint can be the last to recover: its own thread then ends the
        // outage (#4382), which the test scheduler refuses by default.
        cx.executor().allow_parking();
        disk.free();
        assert_eq!(save_everything(cx, &mut sidebar), [true; 3]);
        cx.update(|cx| assert!(ui::flush_is_current(cx)));
        assert!(load_recorded_windows(&state).is_empty());
        let ui: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state.join("reader-ui.json")).unwrap()).unwrap();
        assert_eq!(ui["toolbar_labels"], true, "earlier settings are kept");
        assert_eq!(ui["shortcut_toast"], true, "new settings are saved");
        // The endpoint follows on its own, so later launches reach this one.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !endpoint.exists() || storage_failure::outage().is_some() {
            assert!(std::time::Instant::now() < deadline, "endpoint not retried");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(matches!(
            connect_reserved(state.clone(), intent(), None).unwrap(),
            Instance::Forwarded
        ));
        requests.try_recv().unwrap();

        // Dismissed, recovered, and full once more: that is news again.
        let shown = |cx: &mut TestAppContext| {
            cx.executor().advance_clock(Duration::from_secs(10));
            cx.run_until_parked();
            window
                .update(cx, |_, window, cx| window.notifications(cx).len())
                .unwrap()
        };
        window
            .update(cx, |_, window, cx| crate::reader_toast::dismiss(window, cx))
            .unwrap();
        assert_eq!(shown(cx), 0, "control: dismissed");
        let disk = FullDisk::fill();
        for _ in 0..2 {
            assert!(sidebar.save(&sidebar_path).is_err());
            assert_eq!(shown(cx), 1, "the later outage is shown");
        }
        disk.free();
    }

    // The notice tests' windows (#4244).
    fn open_window(cx: &mut TestAppContext) -> WindowHandle<Root> {
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|_| Refused {
                title: "",
                message: "",
                details: String::new(),
            });
            Root::new(view, window, cx)
        });
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        window
    }
    fn settings(main: WindowHandle<Root>, cx: &mut TestAppContext) -> WindowHandle<Root> {
        let tool = open_window(cx);
        let close = std::rc::Rc::new(|window: &mut Window, _: &mut App| window.remove_window());
        cx.update(|cx| reader_owned_windows::register(Some(main.into()), tool.into(), close, cx));
        tool
    }
    fn close(window: WindowHandle<Root>, cx: &mut TestAppContext) {
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    }
    fn shown(windows: &[WindowHandle<Root>], cx: &mut TestAppContext) -> Vec<usize> {
        for _ in 0..20 {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(100));
        }
        cx.run_until_parked();
        windows
            .iter()
            .map(|window| {
                window
                    .update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap()
            })
            .collect()
    }
    fn refuse() {
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(storage_failure::report("settings", &full.into()));
    }
    fn two_windows(cx: &mut TestAppContext) -> [WindowHandle<Root>; 2] {
        cx.update(|cx| {
            gpui_component::init(cx);
            install_unsaved_notice(cx);
        });
        [open_window(cx), open_window(cx)]
    }

    /// #4244: the notice belongs to the outage, not to the window it opened in.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn the_notice_outlives_settings_and_stays_dismissed_for_its_outage(cx: &mut TestAppContext) {
        // The outage is process-wide state.
        if !crate::full_disk::in_child(
            "startup_failure::tests::the_notice_outlives_settings_and_stays_dismissed_for_its_outage",
        ) {
            return;
        }
        let [main, other] = two_windows(cx);
        let tool = settings(main, cx);
        refuse();
        assert_eq!(shown(&[main, other, tool], cx), [0, 0, 1], "in front");

        close(tool, cx);
        assert_eq!(
            shown(&[main, other], cx),
            [1, 0],
            "moved to its main window"
        );
        refuse();
        assert_eq!(shown(&[main, other], cx), [1, 0], "once");

        // Dismissed: neither a failure nor a closing window brings it back.
        main.update(cx, |_, window, cx| crate::reader_toast::dismiss(window, cx))
            .unwrap();
        assert_eq!(shown(&[main, other], cx), [0, 0]);
        let tool = settings(main, cx);
        refuse();
        assert_eq!(shown(&[main, other, tool], cx), [0, 0, 0]);
        close(tool, cx);
        assert_eq!(shown(&[main, other], cx), [0, 0], "the same outage");

        // A new outage is news, but one that ended does not follow its window.
        storage_failure::saved("settings");
        let tool = settings(main, cx);
        refuse();
        assert_eq!(shown(&[main, other, tool], cx), [0, 0, 1], "a new outage");
        storage_failure::saved("settings");
        close(tool, cx);
        assert_eq!(shown(&[main, other], cx), [0, 0], "the outage is over");
    }

    /// The disk recovers after Settings closed and before the move is shown.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_queued_notice_is_dropped_when_the_disk_recovers_first(cx: &mut TestAppContext) {
        if !crate::full_disk::in_child(
            "startup_failure::tests::a_queued_notice_is_dropped_when_the_disk_recovers_first",
        ) {
            return;
        }
        let [main, other] = two_windows(cx);
        let tool = settings(main, cx);
        refuse();
        assert_eq!(shown(&[main, other, tool], cx), [0, 0, 1], "control");
        close(tool, cx);
        storage_failure::saved("settings");
        assert_eq!(shown(&[main, other], cx), [0, 0], "the outage is over");

        // Another outage begins before the move is shown: it goes to the front.
        let tool = settings(main, cx);
        refuse();
        assert_eq!(shown(&[main, other, tool], cx), [0, 0, 1], "control");
        close(tool, cx);
        storage_failure::saved("settings");
        other
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        refuse();
        assert_eq!(shown(&[main, other], cx), [0, 1], "a new outage");
    }

    /// #4347: a successful save closes the notice, in whichever window it is.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn the_notice_goes_away_when_saving_works_again(cx: &mut TestAppContext) {
        if !crate::full_disk::in_child(
            "startup_failure::tests::the_notice_goes_away_when_saving_works_again",
        ) {
            return;
        }
        let [main, other] = two_windows(cx);
        let tool = settings(main, cx);
        refuse();
        assert_eq!(shown(&[main, other, tool], cx), [0, 0, 1], "control");
        storage_failure::saved("settings");
        assert_eq!(shown(&[main, other, tool], cx), [0, 0, 0], "in Settings");

        // Space is free, but nothing was saved before Settings closed.
        refuse();
        assert_eq!(shown(&[main, other, tool], cx), [0, 0, 1], "control");
        close(tool, cx);
        assert_eq!(shown(&[main, other], cx), [1, 0], "control: it moved");
        storage_failure::saved("another file");
        assert_eq!(shown(&[main, other], cx), [1, 0], "that one never failed");
        storage_failure::saved("settings");
        assert_eq!(shown(&[main, other], cx), [0, 0], "in the main window");

        refuse();
        let front: usize = shown(&[main, other], cx).into_iter().sum();
        assert_eq!(front, 1, "a later outage is news");
    }

    /// The first notice was never dismissed and its window is behind.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_new_outage_is_shown_in_the_active_window(cx: &mut TestAppContext) {
        if !crate::full_disk::in_child(
            "startup_failure::tests::a_new_outage_is_shown_in_the_active_window",
        ) {
            return;
        }
        let [other, main] = two_windows(cx);
        refuse();
        assert_eq!(shown(&[main, other], cx), [1, 0], "control");
        storage_failure::saved("settings");
        other
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        refuse();
        assert_eq!(shown(&[main, other], cx), [0, 1], "only in front");
        // The first notice took nothing of the second with it.
        close(other, cx);
        assert_eq!(shown(&[main], cx), [1], "still the same outage");
    }

    #[test]
    fn a_lock_that_cannot_be_created_still_refuses_the_start() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        std::fs::write(&state, b"not a folder").unwrap();
        assert!(crate::reader_instance::open_lock(&state).is_err());
    }
}
