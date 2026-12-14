//! App-crate adapter wiring `Reader` into `okilum_shell_brain::workspace::Workspace` (epic #3241).
use super::{Opts, Reader};
use gpui::*;
pub use okilum_shell_brain::workspace::Workspace;
use okilum_shell_brain::workspace::{OpenControlsPresentation, WorkspaceHost, WorkspaceLaunch};
use std::path::PathBuf;

fn host() -> WorkspaceHost {
    WorkspaceHost {
        open_reader: |slot, root, window, cx| {
            let opts = Opts {
                vault: Some(root),
                ..Opts::default()
            };
            if let Some(reader) = slot
                .as_ref()
                .and_then(|view| view.clone().downcast::<Reader>().ok())
            {
                reader.update(cx, |reader, cx| reader.start_loading(opts, window, cx));
            } else {
                let reader = cx.new(|cx| Reader::new(opts, window, cx).embedded_in_workspace());
                *slot = Some(reader.into());
            }
        },
        focus_reader_document: |view, window, cx| {
            if let Ok(reader) = view.clone().downcast::<Reader>() {
                reader.update(cx, |reader, cx| reader.focus_document(window, cx));
            }
        },
        open_controls: |presentation| match presentation {
            OpenControlsPresentation::Entry => {
                super::reader_open::controls(super::reader_open::ControlsPresentation::Entry)
                    .into_any_element()
            }
            OpenControlsPresentation::Toolbar => {
                super::reader_open::controls(super::reader_open::ControlsPresentation::Toolbar)
                    .into_any_element()
            }
        },
        appearance_label: super::appearance_label,
        cycle_appearance: super::cycle_appearance,
        reveal_file: super::reader_files::reveal,
    }
}

fn launch(opts: Opts, window: &mut Window, cx: &mut App) -> WorkspaceLaunch {
    let initial_reader = opts.vault.as_ref().or(opts.open_path.as_ref()).map(|_| {
        cx.new(|cx| Reader::new(opts.clone(), window, cx).embedded_in_workspace())
            .into()
    });
    WorkspaceLaunch {
        initial_reader,
        vault: opts.vault,
        defer_saved_connection: opts.defer_saved_connection,
    }
}

pub fn new(mut opts: Opts, window: &mut Window, cx: &mut Context<Workspace>) -> Workspace {
    if super::reader_recovery::is_recovering(cx) {
        opts.defer_saved_connection = true;
    }
    let launch = launch(opts, window, cx);
    Workspace::new(launch, host(), window, cx)
}

pub(crate) fn for_inbox(
    root: PathBuf,
    path: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Workspace {
    Workspace::for_inbox(root, path, host(), window, cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_shell_brain::workspace_profile::{
        save_profile, ConnectionAttempt, EntryPage, Profile,
    };
    use serde_json::json;

    fn profile() -> Profile {
        Profile {
            label: "Fixture".into(),
            endpoint: "127.0.0.1:24161".parse().unwrap(),
            identity: json!({"brain_id":"01000000-0000-4000-8000-000000000001","root":"/tmp/brain","records_dir":"records","managed":true}),
        }
    }
    fn fixture_workspace(window: &mut Window, cx: &mut Context<Workspace>) -> Workspace {
        Workspace::fixture_for_tests(host(), window, cx)
    }
    #[gpui::test]
    fn late_file_delivery_never_connects_saved_brain_until_explicit_action(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            super::super::reader_open::install(cx);
        });
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut saved = profile();
        saved.endpoint = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = requests.clone();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let probe = std::thread::spawn(move || {
            use std::io::Write as _;
            while !stopped.load(std::sync::atomic::Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let _ = stream.write_all(b"{}\n"); // deliberately invalid identity; no installation/write
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(1))
                    }
                    Err(error) => panic!("synthetic endpoint failed: {error}"),
                }
            }
        });
        let expected = saved.clone();
        let (view, visual) = cx.add_window_view(|window, cx| {
            Workspace::with_loaded_profile(
                WorkspaceLaunch {
                    defer_saved_connection: true,
                    ..WorkspaceLaunch::default()
                },
                host(),
                Ok(Some(saved)),
                window,
                cx,
            )
        });
        visual.run_until_parked();
        let fixture = std::env::temp_dir().join(format!("okilum-late327-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&fixture).unwrap();
        let file = fixture.join("exact.md");
        std::fs::write(&file, "# Exact\n").unwrap();
        view.update_in(visual, |view, _, cx| {
            assert!(!view.busy);
            assert!(view.brain.is_none());
            assert!(
                view.attempt.is_none(),
                "no capabilities/provider/import attempt before late event"
            );
            super::super::reader_open::dispatch_urls(
                vec![url::Url::from_file_path(&file).unwrap().into()],
                cx,
            );
        });
        visual.run_until_parked();
        view.update_in(visual, |view, window, cx| {
            assert!(!view.busy);
            assert!(view.brain.is_none());
            assert!(view.attempt.is_none());
            assert_eq!(view.profile, Some(expected.clone()));
            assert_eq!(
                requests.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "late file event must not contact the synthetic backend"
            );
            // Positive control: the existing explicit action still selects exactly
            // the saved identity, even if editable connection fields differ.
            view.endpoint
                .update(cx, |s, cx| s.set_value("127.0.0.1:9", window, cx));
            view.connect(false, window, cx);
            assert!(view.busy);
            assert_eq!(
                view.attempt.as_ref().unwrap().expected,
                Some(expected.clone())
            );
            assert_eq!(
                view.attempt.as_ref().unwrap().endpoint,
                expected.endpoint.to_string()
            );
        });
        visual.run_until_parked();
        assert_eq!(
            requests.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "explicit-connect positive control must contact exactly the saved endpoint"
        );
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        probe.join().unwrap();
        std::fs::remove_dir_all(fixture).unwrap();
    }
    #[gpui::test]
    fn local_entry_native_pickers_open_exact_results_and_cancel_neutrally(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            super::super::reader_open::install(cx);
        });
        let root =
            std::env::temp_dir().join(format!("okilum-onboarding327-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Заметка space.md");
        std::fs::write(&file, "# Exact\n").unwrap();
        let (view, visual) = cx.add_window_view(fixture_workspace);
        view.update_in(visual, |view, window, cx| {
            view.choose_entry(EntryPage::Local, window, cx)
        });
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert!(view.error.is_none());
            assert!(!view.connection_details);
        });
        let original_windows = visual.windows().len();
        let click = |visual: &mut VisualTestContext, id: &'static str| {
            let bounds = visual
                .debug_bounds(id)
                .expect("native picker action visible on local entry");
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.run_until_parked();
            assert!(
                visual.did_prompt_for_paths(),
                "positive control: real path prompt requested"
            );
        };
        click(visual, "reader-open-file");
        visual.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            None
        });
        visual.run_until_parked();
        assert_eq!(visual.windows().len(), original_windows);
        view.read_with(visual, |view, _| assert!(view.error.is_none()));
        click(visual, "reader-open-file");
        visual.simulate_path_prompt_response(|_| Some(vec![file.clone()]));
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(
                super::super::reader_open::reader_locations(cx),
                vec![(root.clone(), "Заметка space.md".into())]
            )
        });
        click(visual, "reader-open-folder");
        visual.simulate_path_prompt_response(|options| {
            assert!(!options.files && options.directories);
            Some(vec![root.clone()])
        });
        visual.run_until_parked();
        visual.update(|_, cx| assert_eq!(super::super::reader_open::reader_locations(cx).len(), 2));
        view.read_with(visual, |view, _| {
            assert!(view.reader.is_none());
            assert!(view.brain.is_none());
            assert!(view.error.is_none());
            assert_eq!(view.entry_page, EntryPage::Local);
        });
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "# Exact\n");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[gpui::test]
    fn pending_connection_cannot_hide_settings_or_replace_retained_reader(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
        let (view, cx) = cx.add_window_view(fixture_workspace);
        view.update(cx, |view, cx| {
            view.show_surface(false, cx);
            assert!(!view.settings); // Positive control: ordinary navigation succeeds.
            view.busy = true;
            view.settings = true;
            view.show_surface(true, cx);
            assert!(view.settings);
            assert!(!view.showing_brain);
            assert!(view.profile.is_none());
            view.busy = false;
            view.show_surface(true, cx);
            assert!(!view.settings);
            assert!(view.showing_brain);
        });
    }

    #[gpui::test]
    fn secondary_forms_restore_feedback_focus_and_respect_busy(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
        let (view, cx) = cx.add_window_view(fixture_workspace);
        view.update_in(cx, |view, window, cx| {
            assert_eq!(view.entry_page, EntryPage::Overview);
            assert!(view.profile.is_none());
            view.profile = Some(profile());
            view.attempt =
                Some(ConnectionAttempt::new(false, view.profile.as_ref(), "", "").unwrap());
            view.error = Some("Saved endpoint unavailable".into());
            let invoker = cx.focus_handle();
            window.focus(&invoker, cx);
            view.choose_entry(EntryPage::Managed, window, cx);
            assert!(view.label.read(cx).focus_handle(cx).is_focused(window));
            assert!(view.error.is_none());
            view.label
                .update(cx, |input, cx| input.set_value("Unsaved label", window, cx));
            view.choose_entry(EntryPage::Local, window, cx);
            assert!(view.local_form_focus.is_focused(window));
            view.busy = true;
            view.choose_entry(EntryPage::Overview, window, cx);
            assert_eq!(view.entry_page, EntryPage::Local);
            view.busy = false;
            view.choose_entry(EntryPage::Overview, window, cx);
            assert!(!invoker.is_focused(window));
            assert_eq!(view.error.as_deref(), Some("Saved endpoint unavailable"));
            assert_eq!(
                view.attempt.as_ref().unwrap().expected.as_ref(),
                view.profile.as_ref()
            );
            assert_eq!(view.label.read(cx).value().as_ref(), "Unsaved label");
        });
    }

    #[gpui::test]
    fn cold_entry_actions_work_before_any_pointer_input(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
        for saved in [false, true] {
            let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
            let capture = slot.clone();
            let (_, cx) = cx.add_window_view(move |window, cx| {
                let workspace = cx.new(|cx| {
                    let mut view = fixture_workspace(window, cx);
                    if saved {
                        let mut p = profile();
                        p.endpoint = "127.0.0.1:0".parse().unwrap();
                        view.profile = Some(p);
                    }
                    view
                });
                *capture.borrow_mut() = Some(workspace.clone());
                gpui_component::Root::new(workspace, window, cx)
            });
            let view = slot.borrow().clone().unwrap();
            cx.run_until_parked();
            let enter = |cx: &mut VisualTestContext| {
                let keystroke = Keystroke::parse("enter").unwrap();
                cx.simulate_event(KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                    prefer_character_input: false,
                });
                cx.simulate_event(KeyUpEvent { keystroke });
                cx.run_until_parked();
            };
            // Initial focus is an enabled action, not an inert container. Enter
            // proves first choice / saved retry can activate without a pointer.
            enter(cx);
            if saved {
                view.read_with(cx, |view, _| {
                    assert!(view.attempt.as_ref().unwrap().expected.is_some());
                    assert!(view.error.is_some()); // known-unreachable target, no writes
                });
                cx.simulate_keystrokes("tab");
                cx.run_until_parked();
                enter(cx);
                view.read_with(cx, |view, _| {
                    assert_eq!(view.entry_page, EntryPage::Managed)
                });
            } else {
                view.read_with(cx, |view, _| {
                    assert_eq!(view.entry_page, EntryPage::Managed)
                });
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                cx.simulate_keystrokes("tab");
                cx.run_until_parked();
                enter(cx);
                view.read_with(cx, |view, _| assert_eq!(view.entry_page, EntryPage::Local));
            }
        }
    }

    #[gpui::test]
    fn mouse_choice_escape_returns_to_choice_instead_of_previous_appearance_focus(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::test_init);
        let (view, cx) = cx.add_window_view(fixture_workspace);
        cx.run_until_parked();
        // Appearance is the first tab stop. Pointer activation must not capture it
        // as the return destination merely because the toolkit leaves it focused.
        view.update_in(cx, |view, window, cx| {
            view.entry_focus.focus(window, cx);
            window.focus_next(cx);
        });
        let previous = cx.update(|window, cx| window.focused(cx).unwrap());
        for (id, page) in [
            ("choose-managed-brain", EntryPage::Managed),
            ("choose-local-vault", EntryPage::Local),
        ] {
            cx.update(|window, cx| window.focus(&previous, cx));
            let bounds = cx
                .debug_bounds(id)
                .expect("positive control: choice is visible");
            cx.simulate_click(bounds.center(), Modifiers::default());
            cx.run_until_parked();
            view.read_with(cx, |view, _| assert_eq!(view.entry_page, page));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert_eq!(view.entry_page, EntryPage::Overview)
            });
            cx.update(|window, _| assert!(!previous.is_focused(window)));
            // Enter proves the restored focus belongs to the exact visible invoker,
            // rather than a hidden field, an anchor, or another entry control.
            let keystroke = Keystroke::parse("enter").unwrap();
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(KeyUpEvent { keystroke });
            cx.run_until_parked();
            view.read_with(cx, |view, _| assert_eq!(view.entry_page, page));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn failed_connection_retains_entities_and_profile_then_same_identity_opens(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::test_init);
        let (view, cx) = cx.add_window_view(fixture_workspace);
        let directory =
            std::env::temp_dir().join(format!("workspace-recovery-{}", uuid::Uuid::new_v4()));
        let path = directory.join("workspace.json");
        let mut saved = profile();
        // Port zero cannot address an existing backend during scheduled startup reads.
        saved.endpoint = "127.0.0.1:0".parse().unwrap();
        save_profile(&path, &saved).unwrap();
        let original = std::fs::read(&path).unwrap();
        view.update_in(cx, |view, window, cx| {
            view.profile = Some(saved.clone());
            view.install_brain(&saved, window, cx);
            let retained = view.brain.clone().unwrap();
            view.busy = true;
            view.finish_connection(Err("Transport failed".into()), &path, window, cx);
            assert!(!view.busy);
            assert!(view.settings);
            assert_eq!(view.brain.as_ref().unwrap(), &retained);
            assert_eq!(view.profile.as_ref(), Some(&saved));
            assert_eq!(std::fs::read(&path).unwrap(), original);
            view.show_surface(true, cx);
            assert!(!view.settings);
            assert_eq!(view.brain.as_ref().unwrap(), &retained);
            let accepted = ConnectionAttempt::new(false, Some(&saved), "", "")
                .unwrap()
                .accept(&json!({"workspace":saved.identity,"workspace_guard":true}));
            view.finish_connection(accepted, &path, window, cx);
            assert!(!view.settings);
            assert!(view.showing_brain);
            assert!(view.error.is_none());
            assert_eq!(view.profile.as_ref(), Some(&saved));
            assert_eq!(std::fs::read(&path).unwrap(), original);
        });
        std::fs::remove_dir_all(directory).unwrap();
    }
}
