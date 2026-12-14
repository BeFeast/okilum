//! Explicit feedback drafts. Attachments are chosen by the user; nothing is
//! captured or transmitted until Send. Failed reports survive closing the independent Feedback window.
//!
//! The Feedback window and form live in `okilum_shell_platform::reader_feedback`
//! (epic #3241). This module wires app-level build/diagnostic/sprint hooks and
//! keeps the `Reader`-mounted integration tests.
use super::*;
pub(crate) mod sprint;

#[cfg(test)]
use okilum_shell_feedback::{
    identity,
    model::{self, placeholder, report_text, video_hint, Receipt, Report},
};
#[cfg(test)]
use okilum_shell_platform::reader_feedback::{
    backing_scale, Drafts, FeedbackView, ImageInput, SendHold, SendState, TEST_DRAFT_ROOT,
    TEST_SEND_HOLD,
};
pub(crate) use okilum_shell_platform::reader_feedback::{button, SendFeedback, SendSprintReport};

fn hooks() -> okilum_shell_platform::reader_feedback::FeedbackUiHooks {
    okilum_shell_platform::reader_feedback::FeedbackUiHooks {
        release_version: env!("OKILUM_RELEASE_VERSION"),
        build_version: env!("OKILUM_BUILD_VERSION"),
        source_commit: env!("OKILUM_SOURCE_COMMIT"),
        channel: updater::channel,
        os_version: version_info::os,
        network_failure: crate::reader_diagnostics::network_failure,
        feedback_delivery: crate::reader_diagnostics::feedback_delivery,
        window_close_requested: crate::reader_diagnostics::window_close_requested,
        feedback_log_path: crate::reader_diagnostics::feedback_log_path,
        reveal_folder: crate::reader_files::reveal,
        sprint_enabled: sprint::enabled,
        sprint_context: sprint::context,
        sprint_title: sprint::title,
        sprint_enrich: sprint::enrich,
    }
}

pub(crate) fn install(cx: &mut App) {
    okilum_shell_platform::reader_feedback::install(hooks(), cx);
}

#[cfg(test)]
fn show(window: &mut Window, cx: &mut App) {
    okilum_shell_platform::reader_feedback::install_hooks(hooks());
    okilum_shell_platform::reader_feedback::show(window, cx);
}

#[cfg(test)]
fn show_mode(window: &mut Window, cx: &mut App, send_immediately: bool) {
    okilum_shell_platform::reader_feedback::install_hooks(hooks());
    okilum_shell_platform::reader_feedback::show_mode(window, cx, send_immediately);
}

#[cfg(test)]
#[path = "reader_feedback/ui_tests.rs"]
mod ui_tests;

#[cfg(test)]
mod recovery_mounted_tests {
    use super::*;
    use ::core::prelude::v1::test;
    use futures_util::FutureExt;

    struct TestRoots;
    impl Drop for TestRoots {
        fn drop(&mut self) {
            TEST_SEND_HOLD.with(|slot| slot.borrow_mut().take());
            TEST_DRAFT_ROOT.with(|slot| slot.borrow_mut().take());
        }
    }

    struct Fixture {
        _roots: TestRoots,
        directory: tempfile::TempDir,
        drafts: PathBuf,
        note: PathBuf,
    }

    fn draw(visual: &mut VisualTestContext) {
        visual.run_until_parked();
        for _ in 0..2 {
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
        }
    }

    fn click(visual: &mut VisualTestContext, selector: &'static str) {
        let bounds = visual
            .debug_bounds(selector)
            .expect("real Feedback control painted");
        visual.simulate_click(bounds.center(), Modifiers::default());
        draw(visual);
    }

    fn mount(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
        let directory = tempfile::tempdir().unwrap();
        let vault = directory.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        let note = vault.join("start.md");
        std::fs::write(&note, "# Feedback fixture\n").unwrap();
        let drafts = directory.path().join("operational/feedback-drafts");
        TEST_DRAFT_ROOT.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(drafts.clone());
        });
        let state = directory.path().join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(
            state.join("reader-diagnostic.log"),
            "synthetic diagnostic\n",
        )
        .unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            cx.set_global(reader_diagnostics::LaunchTrace(
                reader_diagnostics::Trace::new(Some(state), None),
            ));
            version_info::install(cx);
            bind_keys(cx);
            cx.set_reduce_motion(true);
        });
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some("start.md".into()),
                        session_directory: Some(directory.path().join("state")),
                        index_dir: Some(directory.path().join("index")),
                        panel_settings_override: Some(directory.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1200.), px(900.)));
        draw(visual);
        (
            Fixture {
                _roots: TestRoots,
                directory,
                drafts,
                note,
            },
            visual,
        )
    }

    fn open(reader: &mut VisualTestContext) -> (Entity<FeedbackView>, VisualTestContext) {
        reader.update(|window, _| window.activate_window());
        draw(reader);
        click(reader, "reader-feedback");
        let (view, handle) = reader.update(|window, cx| {
            let draft = &cx.global::<Drafts>().0[&window.window_handle().window_id()];
            (draft.view.clone(), draft.window)
        });
        let mut feedback = VisualTestContext::from_window(handle.into(), &reader.cx);
        feedback.simulate_resize(size(px(600.), px(900.)));
        draw(&mut feedback);
        assert!(feedback.debug_bounds("feedback-form").is_some());
        feedback.update(|window, cx| {
            assert!(Focusable::focus_handle(view.read(cx).text.read(cx), cx).is_focused(window));
        });
        (view, feedback)
    }

    fn choose(visual: &mut VisualTestContext, path: &Path, video: bool) {
        click(
            visual,
            if video {
                "feedback-attach-video"
            } else {
                "feedback-attach"
            },
        );
        assert!(visual.did_prompt_for_paths(), "actual picker route reached");
        visual.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && options.multiple == !video);
            Some(vec![path.to_owned()])
        });
        draw(visual);
        assert!(visual
            .debug_bounds(if video {
                "feedback-video"
            } else {
                "feedback-preview"
            })
            .is_some());
    }

    fn hold(
        view: &Entity<FeedbackView>,
    ) -> (async_channel::Receiver<()>, async_channel::Sender<()>) {
        let (reached, started) = async_channel::bounded(1);
        let (release, wait) = async_channel::bounded(1);
        TEST_SEND_HOLD.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some((
                view.entity_id(),
                SendHold {
                    reached,
                    release: wait,
                },
            ));
        });
        (started, release)
    }

    fn receipt() -> Receipt {
        Receipt {
            issue_number: 2801,
            issue_url: "https://git.oklabs.uk/BeFeast/okilum/issues/2801".into(),
            delivery_endpoint: None,
        }
    }

    fn configure_limits(
        view: &Entity<FeedbackView>,
        visual: &mut VisualTestContext,
        limits: model::Limits,
    ) {
        if view.read_with(visual, |view, _| view.limit_inputs.is_none()) {
            click(visual, "feedback-limits");
        }
        let inputs = view.read_with(visual, |view, _| view.limit_inputs.clone().unwrap());
        for (input, value) in inputs.iter().zip(limits.fields()) {
            input.update_in(visual, |input, window, cx| {
                input.set_value(value, window, cx)
            });
        }
        draw(visual);
        click(visual, "feedback-apply-limits");
    }

    /// A report that cannot be checkpointed keeps its window on every close
    /// route (#2805): GNOME's drawn close button and the owner's closure.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn issue2805_failed_checkpoint_keeps_feedback_open_on_every_close(cx: &mut TestAppContext) {
        let (f, reader) = mount(cx);
        let state = f.directory.path().join("state");
        reader.update(|_, cx| reader_diagnostics::record_closes_with_drawn_controls(&state, cx));
        let (view, mut feedback) = open(reader);
        feedback.simulate_input("A report that must not be lost");
        let handle = feedback.update(|window, _| window.window_handle());
        let set_reporter = |feedback: &mut VisualTestContext, name: String| {
            feedback.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.reporter
                        .update(cx, |input, cx| input.set_value(name, window, cx))
                })
            });
        };
        // Longer than the identity store accepts: checkpoint fails.
        set_reporter(&mut feedback, "x".repeat(200));
        click(&mut feedback, "window-control-close");
        assert!(
            feedback.read(|cx| cx.windows().contains(&handle)),
            "close vetoed"
        );
        view.read_with(&feedback, |view, _| assert!(view.identity_error.is_some()));
        reader.update(|window, _| window.remove_window());
        feedback.run_until_parked();
        assert!(
            feedback.read(|cx| cx.windows().contains(&handle)),
            "the owner's closure cannot drop an unsaved report"
        );
        set_reporter(&mut feedback, "Tester".into());
        let close = feedback.debug_bounds("window-control-close").unwrap();
        feedback.simulate_click(close.center(), Modifiers::default());
        feedback.run_until_parked();
        assert!(!feedback.read(|cx| cx.windows().contains(&handle)));
        let origins: Vec<_> = reader_diagnostics::logged(&state, "window_close_requested")
            .iter()
            .map(|event| event["details"]["origin"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            origins,
            [
                "title bar close button",
                "owner window closed",
                "title bar close button"
            ]
        );
    }

    #[gpui::test]
    fn feedback1575_limits_controls_persist_caps_and_block_sender_before_upload(
        cx: &mut TestAppContext,
    ) {
        let (f, reader) = mount(cx);
        let path = f.directory.path().join("clip.webm");
        std::fs::write(&path, [0; 64]).unwrap();
        let screenshot = f.directory.path().join("screenshot.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]))
            .save(&screenshot)
            .unwrap();
        let (view, mut feedback) = open(reader);
        view.update(&mut feedback, |view, _| view.include_log = false);
        feedback.simulate_input("Keep this report while adjusting limits");
        choose(&mut feedback, &path, true);
        choose(&mut feedback, &screenshot, false);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let capture = calls.clone();
        view.update(&mut feedback, |view, _| {
            view.sender = Arc::new(move |report| {
                capture.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(report.text, "Keep this report while adjusting limits");
                assert!(report.video.is_some() && report.screenshot.is_some());
                Ok(receipt())
            });
        });
        let default = model::Limits::default();
        for (limits, reason) in [
            (
                model::Limits {
                    video_bytes: 32,
                    ..default
                },
                "Video",
            ),
            (
                model::Limits {
                    screenshot_bytes: 1,
                    ..default
                },
                "Screenshot",
            ),
            (
                model::Limits {
                    max_attachments: 1,
                    ..default
                },
                "attachments",
            ),
            (
                model::Limits {
                    total_bytes: 65,
                    ..default
                },
                "combined limit",
            ),
        ] {
            configure_limits(&view, &mut feedback, limits);
            assert!(feedback.debug_bounds("feedback-limit-error").is_some());
            view.read_with(&feedback, |view, cx| {
                assert!(!view.can_send(cx));
                assert!(view.selection_limits_error(cx).unwrap().contains(reason));
                assert!(!view.images.is_empty() && view.video.is_some());
            });
            click(&mut feedback, "feedback-send");
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        }
        configure_limits(
            &view,
            &mut feedback,
            model::Limits {
                video_bytes: 90_000_001,
                ..default
            },
        );
        assert!(view.read_with(&feedback, |view, _| view.limits_error.is_some()));
        let valid = model::Limits {
            video_bytes: 80,
            screenshot_bytes: 512,
            log_bytes: 64,
            total_bytes: 1000,
            max_attachments: 2,
            ..default
        };
        configure_limits(&view, &mut feedback, valid);
        assert!(view.read_with(&feedback, |view, cx| view.can_send(cx)));
        let stored = view.read_with(&feedback, |view, _| view.limits_path.clone().unwrap());
        assert_eq!(model::Limits::load(&stored).unwrap(), valid);
        click(&mut feedback, "feedback-send");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(feedback.debug_bounds("feedback-issue").is_some());
        feedback.simulate_keystrokes("escape");
        draw(reader);
        forget_closed_view(reader, view);
        let (fresh, feedback) = open(reader);
        fresh.read_with(&feedback, |view, cx| {
            assert_eq!(
                view.limits, valid,
                "new Feedback entity loads the saved limits"
            );
            assert!(view.text.read(cx).value().is_empty());
        });
    }

    #[gpui::test]
    fn feedback1575_limits_duration_is_rechecked_before_sender_and_reselection_recovers(
        cx: &mut TestAppContext,
    ) {
        fn movie(seconds: u32) -> Vec<u8> {
            let mut bytes = vec![
                0, 0, 0, 36, b'm', b'o', b'o', b'v', 0, 0, 0, 28, b'm', b'v', b'h', b'd',
            ];
            let mut timing = vec![0; 20];
            timing[12..16].copy_from_slice(&1000u32.to_be_bytes());
            timing[16..20].copy_from_slice(&(seconds * 1000).to_be_bytes());
            bytes.extend(timing);
            bytes
        }
        let (f, reader) = mount(cx);
        let path = f.directory.path().join("clip.mp4");
        std::fs::write(&path, movie(12)).unwrap();
        let (view, mut feedback) = open(reader);
        feedback.simulate_input("Duration validation retains my report");
        choose(&mut feedback, &path, true);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let capture = calls.clone();
        view.update(&mut feedback, |view, _| {
            view.sender = Arc::new(move |_| {
                capture.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(receipt())
            })
        });
        configure_limits(
            &view,
            &mut feedback,
            model::Limits {
                video_seconds: Some(5),
                ..Default::default()
            },
        );
        assert!(feedback.debug_bounds("feedback-limit-error").is_some());
        click(&mut feedback, "feedback-send");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        configure_limits(
            &view,
            &mut feedback,
            model::Limits {
                video_seconds: Some(20),
                ..Default::default()
            },
        );
        assert!(view.read_with(&feedback, |view, cx| view.can_send(cx)));
        // Same byte length: preflight must inspect timing, not infer duration
        // from file size or wait for a rejected upload.
        std::fs::write(&path, movie(30)).unwrap();
        click(&mut feedback, "feedback-send");
        view.read_with(&feedback, |view, cx| {
            assert!(matches!(view.state, SendState::Compose));
            assert!(view
                .preflight_error
                .as_ref()
                .unwrap()
                .contains("configured limit is 20 seconds"));
            assert_eq!(
                view.text.read(cx).value(),
                "Duration validation retains my report"
            );
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        std::fs::write(&path, movie(12)).unwrap();
        choose(&mut feedback, &path, true);
        click(&mut feedback, "feedback-send");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(feedback.debug_bounds("feedback-issue").is_some());
    }

    fn saved(
        view: &Entity<FeedbackView>,
        visual: &VisualTestContext,
    ) -> (model::draft::Store, model::draft::Saved) {
        let directory = view.read_with(visual, |view, _| {
            view.draft_store.as_ref().unwrap().directory.clone()
        });
        model::draft::load(directory).unwrap()
    }

    fn forget_closed_view(reader: &mut VisualTestContext, view: Entity<FeedbackView>) {
        reader.update(|window, cx| {
            let draft = cx
                .global_mut::<Drafts>()
                .0
                .remove(&window.window_handle().window_id())
                .unwrap();
            assert_eq!(draft.view, view);
        });
        drop(view);
        draw(reader);
    }

    #[gpui::test]
    fn feedback28_cancel_keeps_durable_draft_until_ack_and_retry_preserves_receipt(
        cx: &mut TestAppContext,
    ) {
        let (f, reader) = mount(cx);
        let path = f.directory.path().join("selected.webm");
        std::fs::write(&path, b"original video").unwrap();
        let (view, mut feedback) = open(reader);
        feedback.simulate_input("Keep this feedback Ω");
        choose(&mut feedback, &path, true);
        let selected = view.read_with(&feedback, |view, _| view.video.clone().unwrap());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = calls.clone();
        view.update(&mut feedback, |view, _| {
            let cancellation = view.send_cancel.clone();
            view.sender = Arc::new(move |_| {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let signal = cancellation.lock().unwrap().clone().expect("real send cancellation signal");
                assert!(matches!(signal.now_or_never(), Some(Err(_))), "real Cancel action aborted this attempt");
                anyhow::bail!("Sending cancelled. The server may already have received the report; check before retrying.")
            });
        });
        let (started, release) = hold(&view);
        click(&mut feedback, "feedback-send");
        started
            .try_recv()
            .expect("real Send reached worker scheduling boundary");
        assert!(saved(&view, &feedback)
            .1
            .status
            .contains("Delivery is uncertain"));
        click(&mut feedback, "feedback-cancel");
        view.read_with(&feedback, |view, cx| {
            assert!(matches!(view.state, SendState::Sending));
            assert!(view.send_abort.as_ref().unwrap().is_aborted());
            assert!(
                !view.can_send(cx),
                "Retry waits for transport acknowledgement"
            );
            assert_eq!(view.video.as_ref(), Some(&selected));
        });
        click(&mut feedback, "feedback-send");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        release.try_send(()).unwrap();
        draw(&mut feedback);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let (_, recovered) = saved(&view, &feedback);
        assert_eq!(recovered.contents.text, "Keep this feedback Ω");
        assert_eq!(recovered.contents.video.as_ref(), Some(&selected));
        assert!(recovered
            .status
            .contains("server may already have received"));
        let old_id = view.entity_id();
        feedback.simulate_keystrokes("escape");
        draw(reader);
        let (reopened, mut feedback) = open(reader);
        assert_eq!(
            reopened.entity_id(),
            old_id,
            "ordinary reopen retains this failed draft"
        );
        reopened.update(&mut feedback, |view, _| {
            view.sender = Arc::new(|report| {
                assert_eq!(report.text, "Keep this feedback Ω");
                Ok(receipt())
            });
        });
        click(&mut feedback, "feedback-send");
        assert!(feedback.debug_bounds("feedback-issue").is_some());
        let (_, sent) = saved(&reopened, &feedback);
        assert!(sent.sent && sent.status.contains(&receipt().issue_url));
        assert!(
            model::draft::discover(&f.drafts).unwrap().0.is_empty(),
            "sent receipt is retained and excluded from retry discovery"
        );
        assert_eq!(
            std::fs::read_to_string(&f.note).unwrap(),
            "# Feedback fixture\n"
        );
    }

    #[gpui::test]
    fn feedback28_changed_video_completion_blocks_retry_until_picker_reselection(
        cx: &mut TestAppContext,
    ) {
        let (f, reader) = mount(cx);
        let path = f.directory.path().join("selected.webm");
        std::fs::write(&path, b"original").unwrap();
        let (view, mut feedback) = open(reader);
        feedback.simulate_input("Keep exact selected video");
        choose(&mut feedback, &path, true);
        let selected = view.read_with(&feedback, |view, _| view.video.clone().unwrap());
        let requests = Arc::new(std::sync::Mutex::new(Vec::<Report>::new()));
        let record = requests.clone();
        view.update(&mut feedback, |view, _| {
            view.sender = Arc::new(move |report| {
                record.lock().unwrap().push(report);
                anyhow::bail!("offline provider failure")
            });
        });
        let (started, release) = hold(&view);
        click(&mut feedback, "feedback-send");
        started.try_recv().unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, b"replaced").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        release.try_send(()).unwrap();
        draw(&mut feedback);
        assert!(feedback.debug_bounds("feedback-video-error").is_some());
        view.read_with(&feedback, |view, cx| {
            assert!(matches!(view.state, SendState::Failed(_)));
            assert!(view.video_needs_reselect && !view.can_send(cx));
            assert_eq!(
                view.video.as_ref(),
                Some(&selected),
                "completion preserves authored identity"
            );
        });
        click(&mut feedback, "feedback-send");
        assert_eq!(
            requests.lock().unwrap().len(),
            1,
            "blocked Retry cannot call the provider"
        );
        assert_eq!(
            saved(&view, &feedback).1.contents.video.as_ref(),
            Some(&selected)
        );
        choose(&mut feedback, &path, true);
        let reselected = view.read_with(&feedback, |view, cx| {
            assert!(view.can_send(cx));
            assert!(!view.video_needs_reselect && view.video_error.is_none());
            view.video.clone().unwrap()
        });
        assert_ne!(reselected, selected);
        let record = requests.clone();
        view.update(&mut feedback, |view, _| {
            view.sender = Arc::new(move |report| {
                record.lock().unwrap().push(report);
                Ok(receipt())
            });
        });
        click(&mut feedback, "feedback-send");
        assert!(feedback.debug_bounds("feedback-issue").is_some());
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].video.as_ref(), Some(&selected));
        assert_eq!(requests[1].video.as_ref(), Some(&reselected));
        assert_eq!(
            std::fs::read_to_string(&f.note).unwrap(),
            "# Feedback fixture\n"
        );
    }

    #[gpui::test]
    fn feedback28_restart_missing_video_keeps_choice_until_actual_remove(cx: &mut TestAppContext) {
        let (f, reader) = mount(cx);
        let path = f.directory.path().join("selected.mov");
        std::fs::write(&path, b"original video").unwrap();
        let (view, mut feedback) = open(reader);
        feedback.simulate_input("Restart recovery Ω");
        choose(&mut feedback, &path, true);
        let selected = view.read_with(&feedback, |view, _| view.video.clone().unwrap());
        feedback.simulate_keystrokes("escape");
        draw(reader);
        forget_closed_view(reader, view);
        std::fs::remove_file(&path).unwrap();
        let (view, mut feedback) = open(reader);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let record = calls.clone();
        view.update(&mut feedback, |view, _| {
            view.sender = Arc::new(move |report| {
                record.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(report.text, "Restart recovery Ω");
                assert!(report.video.is_none());
                Ok(receipt())
            });
        });
        click(&mut feedback, "feedback-reopen-draft-0");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "explicit recovery never auto-sends"
        );
        view.read_with(&feedback, |view, cx| {
            assert_eq!(view.text.read(cx).value(), "Restart recovery Ω");
            assert_eq!(view.video.as_ref(), Some(&selected));
            assert!(view.video_needs_reselect && !view.can_send(cx));
        });
        click(&mut feedback, "feedback-send");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        click(&mut feedback, "feedback-remove-video");
        assert!(saved(&view, &feedback).1.contents.video.is_none());
        click(&mut feedback, "feedback-send");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(feedback.debug_bounds("feedback-issue").is_some());
        assert_eq!(
            std::fs::read_to_string(&f.note).unwrap(),
            "# Feedback fixture\n"
        );
    }

    #[gpui::test]
    fn feedback28_restart_changed_screenshot_keeps_identity_until_actual_remove(
        cx: &mut TestAppContext,
    ) {
        let (f, reader) = mount(cx);
        let path = f.directory.path().join("selected.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([30, 60, 90, 255]))
            .save(&path)
            .unwrap();
        let (view, mut feedback) = open(reader);
        feedback.simulate_input("Keep screenshot choice");
        choose(&mut feedback, &path, false);
        feedback.simulate_keystrokes("escape");
        draw(reader);
        let (store, before) = saved(&view, &feedback);
        let identity = before.screenshot.unwrap();
        forget_closed_view(reader, view);
        std::fs::write(store.directory.join(&identity), b"changed screenshot bytes").unwrap();
        let (view, mut feedback) = open(reader);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let record = calls.clone();
        view.update(&mut feedback, |view, _| {
            view.sender = Arc::new(move |report| {
                record.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(report.text, "Keep screenshot choice");
                assert!(report.screenshot.is_none());
                Ok(receipt())
            });
        });
        click(&mut feedback, "feedback-reopen-draft-0");
        view.read_with(&feedback, |view, cx| {
            assert_eq!(view.unavailable_screenshot.as_ref(), Some(&identity));
            assert!(view.images.is_empty() && view.image_error.is_some());
            assert!(!view.can_send(cx));
        });
        click(&mut feedback, "feedback-send");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        click(&mut feedback, "feedback-remove");
        assert!(saved(&view, &feedback).1.screenshot.is_none());
        click(&mut feedback, "feedback-send");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(feedback.debug_bounds("feedback-issue").is_some());
        assert_eq!(
            std::fs::read_to_string(&f.note).unwrap(),
            "# Feedback fixture\n"
        );
    }
}
