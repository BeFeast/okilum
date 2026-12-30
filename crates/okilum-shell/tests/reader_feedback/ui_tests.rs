//! Feedback window tests mounted on a Reader, moved from
//! `okilum-shell/src/reader_feedback/ui_tests.rs` with unchanged names and
//! assertions (#3977, epic #3241).
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::WindowExt;
use okilum_shell::reader_feedback_fixture::{self as harness, show, show_mode};
use okilum_shell_feedback::{
    identity,
    model::{placeholder, report_text, video_hint, Receipt, Report},
};
use okilum_shell_platform::reader_feedback::{
    backing_scale, Drafts, FeedbackView, ImageInput, SendFeedback, SendState, TEST_DRAFT_ROOT,
};
use okilum_shell_platform::{own_window_capture, reader_owned_windows};
use std::sync::Arc;

#[gpui::test]
fn feedback2749_description_precedes_name_and_keeps_initial_focus(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let (_, mut feedback) = open_from_button(reader);
        feedback.simulate_resize(size(px(600.), px(900.)));
        feedback.run_until_parked();
        feedback.update(|window, cx| window.draw(cx).clear(cx));
        let description = feedback.debug_bounds("feedback-description").unwrap();
        let name = feedback.debug_bounds("feedback-reporter").unwrap();
        assert!(
            description.bottom() <= name.top(),
            "description precedes name"
        );
    });
}

#[gpui::test]
fn feedback2749_description_keys_send_once_and_name_enter_does_not_send(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        let calls = Arc::new(std::sync::Mutex::new(Vec::<Report>::new()));
        let sent = calls.clone();
        view.update(&mut feedback, |view, _| {
            view.include_log = false;
            view.sender = Arc::new(move |report| {
                sent.lock().unwrap().push(report);
                anyhow::bail!("synthetic offline retry")
            });
        });
        feedback.simulate_input("First line");
        feedback.simulate_keystrokes("secondary-enter");
        feedback.simulate_input("Second line");
        feedback.run_until_parked();
        assert!(calls.lock().unwrap().is_empty(), "newline must not send");
        view.read_with(&feedback, |view, cx| {
            assert_eq!(view.text.read(cx).value(), "First line\nSecond line");
        });
        feedback.simulate_keystrokes("enter");
        feedback.run_until_parked();
        assert_eq!(calls.lock().unwrap().len(), 1, "one Enter, one report");
        assert_eq!(calls.lock().unwrap()[0].text, "First line\nSecond line");
        view.update_in(&mut feedback, |view, window, cx| {
            view.reporter
                .update(cx, |input, cx| input.focus(window, cx));
        });
        feedback.simulate_input("synthetic-reporter-2749");
        feedback.simulate_keystrokes("enter secondary-enter");
        feedback.run_until_parked();
        assert_eq!(calls.lock().unwrap().len(), 1, "name keys cannot send");
        view.read_with(&feedback, |view, cx| {
            assert_eq!(view.reporter.read(cx).value(), "synthetic-reporter-2749");
        });
        view.update_in(&mut feedback, |view, window, cx| {
            view.remount(window, cx);
            view.text.update(cx, |input, cx| input.focus(window, cx));
        });
        feedback.run_until_parked();
        feedback.simulate_keystrokes("enter");
        feedback.run_until_parked();
        assert_eq!(
            calls.lock().unwrap().len(),
            2,
            "remounted description sends"
        );
        assert_eq!(
            calls.lock().unwrap()[1].identity.reporter_name,
            "synthetic-reporter-2749"
        );
    });
}

#[gpui::test]
fn feedback2749_composition_settle_and_busy_guards(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        let calls = Arc::new(std::sync::Mutex::new(Vec::<Report>::new()));
        let sent = calls.clone();
        view.update_in(&mut feedback, |view, window, cx| {
            view.include_log = false;
            view.sender = Arc::new(move |report| {
                sent.lock().unwrap().push(report);
                anyhow::bail!("synthetic offline retry")
            });
            view.text.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "か", None, window, cx);
                assert!(input.ime_composing(), "real marked-text positive control");
            });
        });
        feedback.run_until_parked();
        feedback.simulate_keystrokes("enter secondary-enter");
        feedback.run_until_parked();
        assert!(calls.lock().unwrap().is_empty(), "composition cannot send");
        view.update_in(&mut feedback, |view, window, cx| {
            view.text.update(cx, |input, cx| {
                assert_eq!(input.value(), "か", "candidate remains intact");
                let marked = input.marked_text_range(window, cx);
                assert!(marked.is_some());
                input.replace_text_in_range(marked, "漢", window, cx);
                assert!(!input.ime_composing());
                assert!(
                    input.ime_settling(cx),
                    "real commit-settle positive control"
                );
            });
        });
        feedback.run_until_parked();
        feedback.simulate_keystrokes("enter");
        feedback.run_until_parked();
        assert!(
            calls.lock().unwrap().is_empty(),
            "candidate-confirming Enter cannot send"
        );
        view.read_with(&feedback, |view, cx| {
            assert_eq!(view.text.read(cx).value(), "漢")
        });
        feedback
            .executor()
            .advance_clock(std::time::Duration::from_millis(600));
        for sending in [false, true] {
            view.update(&mut feedback, |view, cx| {
                view.attaching = !sending;
                view.state = if sending {
                    SendState::Sending
                } else {
                    SendState::Compose
                };
                cx.notify();
            });
            feedback.run_until_parked();
            feedback.simulate_keystrokes("enter");
            feedback.run_until_parked();
            assert!(
                calls.lock().unwrap().is_empty(),
                "busy/attachment work cannot send"
            );
        }
        view.update_in(&mut feedback, |view, window, cx| {
            view.attaching = false;
            view.state = SendState::Compose;
            view.text.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
        });
        feedback.run_until_parked();
        feedback.simulate_keystrokes("enter");
        feedback.run_until_parked();
        assert_eq!(calls.lock().unwrap().len(), 1, "guard cleared, Enter sends");
        assert_eq!(calls.lock().unwrap()[0].text, "漢");
    });
}

#[gpui::test]
fn feedback2683_mounted_reporter_persists_privately_and_clears_without_changing_install(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_DRAFT_ROOT.with(|root| *root.borrow_mut() = None);
        }
    }
    let _reset = Reset;
    TEST_DRAFT_ROOT.with(|root| *root.borrow_mut() = Some(temp.path().join("drafts")));
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        assert!(feedback.debug_bounds("feedback-reporter").is_some());
        let install = view.read_with(&feedback, |view, _| view.identity.install_id);
        view.update_in(&mut feedback, |view, window, cx| {
            view.reporter.update(cx, |input, cx| {
                input.set_value("synthetic-reporter-2683", window, cx)
            });
            view.text.update(cx, |input, cx| {
                input.set_value("Public synthetic feedback", window, cx)
            });
            assert!(view.checkpoint(cx));
            let report = view.report_without_log(cx);
            assert_eq!(report.identity.reporter_name, "synthetic-reporter-2683");
            assert!(!report.copy_text().contains("synthetic-reporter-2683"));
            view.remount(window, cx);
            assert_eq!(
                view.reporter.read(cx).value().as_ref(),
                "synthetic-reporter-2683"
            );
        });
        let path = temp.path().join("feedback-identity.json");
        let store = identity::Store::open(path.clone()).unwrap();
        assert_eq!(store.data.install_id, install);
        assert_eq!(store.data.reporter_name, "synthetic-reporter-2683");
        view.update_in(&mut feedback, |view, window, cx| {
            view.reporter
                .update(cx, |input, cx| input.set_value("", window, cx));
            assert!(view.checkpoint(cx));
            assert!(view
                .report_without_log(cx)
                .identity
                .reporter_name
                .is_empty());
        });
        let store = identity::Store::open(path).unwrap();
        assert_eq!(store.data.install_id, install);
        assert!(store.data.reporter_name.is_empty());
    });
}

fn with_reader(cx: &mut TestAppContext, check: impl FnOnce(&mut VisualTestContext)) {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(
        state.join("reader-diagnostic.log"),
        "synthetic feedback diagnostic\n",
    )
    .unwrap();
    cx.update(|cx| {
        harness::init(state, cx);
        cx.set_reduce_motion(true);
    });
    let vault = dir.path().join("vault");
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(vault.join("start.md"), "# Feedback\nA normal note.\n").unwrap();
    let (_, visual) = cx.add_window_view(|window, cx| {
        harness::root(
            vault,
            "start.md",
            dir.path().join("state"),
            dir.path().join("index"),
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1200.), px(900.)));
    visual.run_until_parked();
    visual.update(|window, _| window.activate_window());
    check(visual);
}
fn get_draft(visual: &mut VisualTestContext) -> Entity<FeedbackView> {
    visual.update(|window, cx| {
        let id = window.window_handle().window_id();
        cx.global::<Drafts>()
            .0
            .iter()
            .find_map(|(owner, draft)| {
                (*owner == id || draft.window.window_id() == id).then(|| draft.view.clone())
            })
            .expect("Feedback draft")
    })
}
fn feedback_context(reader: &mut VisualTestContext) -> VisualTestContext {
    let handle = reader
        .update(|window, cx| cx.global::<Drafts>().0[&window.window_handle().window_id()].window);
    VisualTestContext::from_window(handle.into(), &reader.cx)
}
fn open_from_button(reader: &mut VisualTestContext) -> (Entity<FeedbackView>, VisualTestContext) {
    let button = reader
        .debug_bounds("reader-feedback")
        .expect("always-visible header button");
    reader.simulate_click(button.center(), Modifiers::default());
    reader.run_until_parked();
    reader.update(|window, cx| {
        assert!(
            !window.has_active_dialog(cx),
            "Feedback never opens a modal in the main window"
        )
    });
    let mut visual = feedback_context(reader);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("feedback-form").is_some());
    assert!(
        visual.debug_bounds("feedback-public-notice").is_some(),
        "public visibility is disclosed in the actual form"
    );
    let view = get_draft(&mut visual);
    visual.update(|window, cx| {
        assert!(
            Focusable::focus_handle(view.read(cx).text.read(cx), cx).is_focused(window),
            "opening feedback focuses its text field for immediate paste"
        );
    });
    (view, visual)
}
fn png() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        12,
        8,
        image::Rgb([230, 40, 20]),
    ))
    .write_to(&mut bytes, image::ImageFormat::Png)
    .unwrap();
    bytes.into_inner()
}

pub(super) fn reveal_form_control(
    visual: &mut VisualTestContext,
    selector: &'static str,
) -> Bounds<Pixels> {
    let form = visual.debug_bounds("feedback-form").unwrap();
    // Half a form at a time: a longer step jumps past a control in a low window.
    let half = (form.size.height / 2.).as_f32().min(300.);
    for _ in 0..24 {
        let bounds = visual.debug_bounds(selector).unwrap();
        if bounds.top() >= form.top() && bounds.bottom() <= form.bottom() {
            break;
        }
        let above = bounds.top() < form.top();
        let step = if above { half } else { -half };
        visual.simulate_event(ScrollEvent {
            position: point(form.center().x, form.top() + px(4.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(step))),
            touch_phase: TouchPhase::Moved,
            modifiers: Modifiers::default(),
            source: Default::default(),
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    let bounds = visual.debug_bounds(selector).unwrap();
    let viewport = visual.update(|window, _| window.viewport_size());
    assert!(bounds.size.height > px(0.) && bounds.size.width > px(0.));
    assert!(
        bounds.top() >= form.top() && bounds.bottom() <= form.bottom(),
        "{selector} must be visible in the form"
    );
    assert!(
        bounds.left() >= form.left() && bounds.right() <= form.right(),
        "{selector} must not be cut off at the side of the form: {bounds:?} in {form:?}"
    );
    assert!(bounds.top() >= px(0.) && bounds.bottom() <= viewport.height);
    bounds
}

#[gpui::test]
fn feedback_window_pastes_text_and_image_and_remove_omits_the_attachment(cx: &mut TestAppContext) {
    with_reader(cx, |visual| {
        visual.simulate_resize(size(px(600.), px(900.)));
        visual.run_until_parked();
        let button = visual.debug_bounds("reader-feedback").unwrap();
        assert!(
            button.left() >= px(0.) && button.right() <= px(600.),
            "feedback stays visible in a narrow window"
        );
        let reader = visual;
        let (view, mut feedback) = open_from_button(reader);
        let visual = &mut feedback;
        visual
            .update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("Report text".into())));
        visual.simulate_keystrokes("secondary-v");
        visual.run_until_parked();
        view.read_with(visual, |view, cx| {
            assert_eq!(view.text.read(cx).value(), "Report text");
            assert!(view.include_log);
            assert!(view.images.is_empty());
        });
        view.update(visual, |view, _| view.include_log = false);
        visual.update(|_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image {
                format: gpui::ImageFormat::Png,
                bytes: png(),
                id: 1,
            }))
        });
        visual.simulate_keystrokes("secondary-v");
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual.debug_bounds("feedback-preview").is_some(),
            "positive control: real image preview"
        );
        view.read_with(visual, |view, cx| {
            assert_eq!(view.text.read(cx).value(), "Report text");
            assert!(view.report(cx).unwrap().screenshot.is_some());
            assert!(view.report(cx).unwrap().log.is_none());
        });
        let remove = reveal_form_control(visual, "feedback-remove");
        visual.simulate_click(remove.center(), Modifiers::default());
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("feedback-preview").is_none());
        view.read_with(visual, |view, cx| {
            assert!(view.report(cx).unwrap().screenshot.is_none())
        });
    });
}

#[gpui::test]
fn feedback4356_remove_is_reachable_in_the_default_and_the_minimum_window(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        let default = feedback.update(|window, _| window.viewport_size());
        for window_size in [default, size(px(400.), px(360.))] {
            feedback.simulate_resize(window_size);
            view.update(&mut feedback, |view, cx| {
                view.image_input(ImageInput::Clipboard(png()), cx)
            });
            feedback.run_until_parked();
            feedback.update(|window, cx| window.draw(cx).clear(cx));
            view.read_with(&feedback, |view, cx| {
                assert!(
                    view.report(cx).unwrap().screenshot.is_some(),
                    "positive control: the screenshot would be sent"
                );
            });
            let remove = reveal_form_control(&mut feedback, "feedback-remove");
            feedback.simulate_click(remove.center(), Modifiers::default());
            feedback.run_until_parked();
            view.read_with(&feedback, |view, cx| {
                assert!(
                    view.report(cx).unwrap().screenshot.is_none(),
                    "Remove takes the screenshot out of the report at {window_size:?}"
                );
            });
        }
    });
}

#[gpui::test]
fn picker_and_native_file_drop_attach_images_and_invalid_replacement_keeps_the_preview(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("screenshot.png");
    std::fs::write(&path, png()).unwrap();
    with_reader(cx, |visual| {
        let reader = visual;
        let (view, mut feedback) = open_from_button(reader);
        let visual = &mut feedback;
        let attach = reveal_form_control(visual, "feedback-attach");
        visual.simulate_click(attach.center(), Modifiers::default());
        visual.run_until_parked();
        visual.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && options.multiple);
            Some(vec![path.clone()])
        });
        visual.run_until_parked();
        assert!(
            view.read_with(visual, |view, _| !view.images.is_empty()),
            "picker positive control"
        );
        view.update(visual, |view, cx| view.remove_image(cx));
        visual.run_until_parked();
        let center = visual.debug_bounds("feedback-form").unwrap().center();
        visual.simulate_event(FileDropEvent::Entered {
            position: center,
            paths: ExternalPaths([path.clone()].into_iter().collect()),
        });
        visual.simulate_event(FileDropEvent::Submit { position: center });
        visual.run_until_parked();
        assert!(
            view.read_with(visual, |view, _| !view.images.is_empty()),
            "native drop positive control"
        );
        view.update(visual, |view, cx| {
            view.image_input(ImageInput::Clipboard(b"invalid".to_vec()), cx)
        });
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert!(view.image_error.is_some());
            assert!(!view.images.is_empty());
            assert!(!view.attaching);
        });
    });
}

#[gpui::test]
fn dropped_video_goes_to_the_video_slot_beside_the_screenshot_and_remove_omits_it(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("screenshot.png");
    std::fs::write(&image, png()).unwrap();
    let video = dir.path().join("recording.MOV");
    std::fs::write(&video, b"moov").unwrap();
    let second = dir.path().join("second.webm");
    std::fs::write(&second, b"webm").unwrap();
    with_reader(cx, |visual| {
        let reader = visual;
        let (view, mut feedback) = open_from_button(reader);
        let visual = &mut feedback;
        assert!(visual.debug_bounds("feedback-video-hint").is_some());
        let center = visual.debug_bounds("feedback-form").unwrap().center();
        visual.simulate_event(FileDropEvent::Entered {
            position: center,
            paths: ExternalPaths([video.clone(), image.clone()].into_iter().collect()),
        });
        visual.simulate_event(FileDropEvent::Submit { position: center });
        visual.run_until_parked();
        view.read_with(visual, |view, cx| {
            let report = view.report(cx).unwrap();
            let attached = report.video.expect("dropped video is attached");
            assert_eq!(attached.mime, "video/quicktime");
            assert_eq!(attached.path, video);
            assert!(
                report.screenshot.is_some(),
                "the PNG still goes to the screenshot"
            );
            assert!(view.video_error.is_none() && view.image_error.is_none());
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("feedback-video").is_some());

        // Two videos at once are refused and the attached one stays.
        view.update(visual, |view, cx| {
            view.attach_paths(&[second.clone(), video.clone()], cx)
        });
        view.read_with(visual, |view, _| {
            assert!(view.image_error.is_some());
            assert_eq!(view.video.as_ref().unwrap().path, video);
        });
        // A rejected replacement keeps the previous video.
        view.update(visual, |view, cx| {
            view.attach_video(&dir.path().join("missing.mp4"), cx)
        });
        view.read_with(visual, |view, _| {
            assert!(view.video_error.is_some());
            assert_eq!(view.video.as_ref().unwrap().path, video);
        });

        // The next good drop clears both stale reasons (review: 1630).
        view.update(visual, |view, cx| {
            view.attach_paths(std::slice::from_ref(&video), cx)
        });
        view.read_with(visual, |view, _| {
            assert!(view.image_error.is_none() && view.video_error.is_none());
        });
        view.update(visual, |view, cx| {
            view.attach_video(&dir.path().join("missing.mp4"), cx)
        });
        view.update(visual, |view, cx| {
            view.attach_paths(std::slice::from_ref(&image), cx)
        });
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert!(
                view.video_error.is_none(),
                "screenshot drop clears the old video reason"
            );
            assert!(!view.images.is_empty() && view.video.is_some());
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));

        // Authored identity/disclosure and both media slots can overflow the
        // normal form. Reach the real control through its scroll viewport;
        // debug bounds alone do not prove that an offscreen click can fire.
        let remove = reveal_form_control(visual, "feedback-remove-video");
        visual.simulate_click(remove.center(), Modifiers::default());
        visual.run_until_parked();
        view.read_with(visual, |view, cx| {
            assert!(view.report(cx).unwrap().video.is_none());
            assert!(view.video_error.is_none());
        });
    });
}

#[gpui::test]
fn failed_send_retains_draft_on_reopen_copy_and_retry_then_shows_the_issue_link(
    cx: &mut TestAppContext,
) {
    with_reader(cx, |visual| {
        let reader = visual;
        let (view, mut feedback) = open_from_button(reader);
        let mut visual = &mut feedback;
        let sent = Arc::new(std::sync::Mutex::new(Vec::<Report>::new()));
        let calls = sent.clone();
        view.update_in(visual, |view, window, cx| {
            view.text
                .update(cx, |text, cx| text.set_value("Keep my draft", window, cx));
            view.include_log = false;
            view.log_path = None; // Off means no log access is needed to send.
            view.sender = Arc::new(move |report| {
                calls.lock().unwrap().push(report);
                anyhow::bail!("Network unavailable")
            });
            view.send(cx);
            view.send(cx); // Double click must not post a second request.
        });
        visual.run_until_parked();
        view.read_with(visual, |view, cx| {
            assert!(matches!(view.state, SendState::Failed(_)));
            assert_eq!(view.text.read(cx).value(), "Keep my draft");
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert!(
                !view.visible,
                "Escape closes the window without dropping the failed draft"
            )
        });
        reader.update(|window, _| window.activate_window());
        reader.dispatch_action(SendFeedback);
        reader.run_until_parked();
        feedback = feedback_context(reader);
        visual = &mut feedback;
        assert_eq!(
            get_draft(visual).entity_id(),
            view.entity_id(),
            "same failed draft"
        );
        view.update(visual, |view, cx| view.copy(cx));
        visual.update(|_, cx| {
            assert!(cx
                .read_from_clipboard()
                .unwrap()
                .text()
                .unwrap()
                .contains("Keep my draft"))
        });
        let calls = sent.clone();
        view.update(visual, |view, cx| {
            view.sender = Arc::new(move |report| {
                calls.lock().unwrap().push(report);
                Ok(Receipt {
                    issue_number: 123,
                    issue_url: "https://git.oklabs.uk/BeFeast/okilum/issues/123".into(),
                    delivery_endpoint: None,
                })
            });
            view.send(cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("feedback-issue").is_some());
        let calls = sent.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].copy_text(), calls[1].copy_text());
        assert!(calls[0].log.is_none());
    });
}

#[gpui::test]
fn copy_report_keeps_text_and_metadata_when_the_opted_in_log_is_unavailable(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let valid = dir.path().join("valid.log");
    let invalid = dir.path().join("invalid.log");
    std::fs::write(&valid, "LOG-POSITIVE-CONTROL\n").unwrap();
    std::fs::write(&invalid, [0xff]).unwrap();
    with_reader(cx, |visual| {
        let reader = visual;
        let (view, mut feedback) = open_from_button(reader);
        let visual = &mut feedback;
        view.update_in(visual, |view, window, cx| {
            view.text.update(cx, |text, cx| {
                text.set_value("Keep this feedback draft", window, cx)
            });
            view.include_log = true;
            view.log_path = Some(valid.clone());
            view.sender = Arc::new(|_| panic!("Copy report must not send feedback"));
            cx.notify();
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let copy = visual.debug_bounds("feedback-copy").unwrap();
        visual.simulate_click(copy.center(), Modifiers::default());
        visual.update(|_, cx| {
            assert!(cx
                .read_from_clipboard()
                .unwrap()
                .text()
                .unwrap()
                .contains("LOG-POSITIVE-CONTROL"));
        });
        for path in [
            None,
            Some(dir.path().join("missing.log")),
            Some(invalid.clone()),
        ] {
            view.update(visual, |view, cx| {
                view.log_path = path.clone();
                cx.notify();
            });
            visual.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string("COPY-CANARY".into()))
            });
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let copy = visual.debug_bounds("feedback-copy").unwrap();
            visual.simulate_click(copy.center(), Modifiers::default());
            visual.update(|_, cx| {
                let copied = cx.read_from_clipboard().unwrap().text().unwrap();
                assert!(copied.contains("Keep this feedback draft"));
                assert!(copied.contains(&view.read(cx).meta.summary()));
                assert!(copied.contains("Diagnostic log could not be included"));
                assert!(!copied.contains("LOG-POSITIVE-CONTROL"));
            });
            view.read_with(visual, |view, cx| {
                assert_eq!(view.text.read(cx).value(), "Keep this feedback draft");
                assert!(view.include_log, "Copy must retain the attachment choice for Retry");
                assert_eq!(view.log_path, path);
                assert!(matches!(&view.state, SendState::Failed(message) if message.contains("Copied report without the diagnostic log")));
            });
        }
    });
}

#[test]
fn backing_scale_uses_the_actual_window_without_assuming_every_mac_is_retina() {
    assert_eq!(backing_scale(Some(2.), 1.), 2.);
    assert_eq!(backing_scale(Some(1.), 2.), 1.);
    for invalid in [
        None,
        Some(0.),
        Some(-1.),
        Some(f32::NAN),
        Some(f32::INFINITY),
    ] {
        assert_eq!(backing_scale(invalid, 1.5), 1.5);
    }
}

#[gpui::test]
fn feedback_keeps_the_main_window_interactive_and_metadata_belongs_to_its_source(
    cx: &mut TestAppContext,
) {
    with_reader(cx, |reader| {
        reader.update(|window, _| window.set_scale_factor(2.));
        let (view, mut feedback) = open_from_button(reader);
        let owner = reader.update(|window, _| window.window_handle().window_id());
        let feedback_id = feedback.update(|window, _| window.window_handle().window_id());
        assert_ne!(
            owner, feedback_id,
            "Feedback is an independent native window"
        );
        view.read_with(reader, |view, _| {
            assert_eq!(
                view.meta.scale, 2.,
                "originating window scale, not the Feedback window"
            );
            assert_eq!(
                (view.meta.window_width, view.meta.window_height),
                (1200., 900.)
            );
        });
        feedback.simulate_input("Draft: ");
        // Real main-window keyboard actions and text copying while Feedback stays open.
        reader.update(|window, _| window.activate_window());
        reader.simulate_keystrokes("secondary-f");
        reader.run_until_parked();
        reader.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
            assert!(
                harness::find_open(window, cx),
                "main-window Find received its shortcut"
            );
        });
        reader.simulate_input("COPY-FROM-MAIN");
        reader.simulate_keystrokes("secondary-a secondary-c");
        reader.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("COPY-FROM-MAIN")
            )
        });
        feedback.update(|window, cx| {
            window.activate_window();
            Focusable::focus_handle(view.read(cx).text.read(cx), cx).focus(window, cx);
        });
        feedback.simulate_keystrokes("secondary-v");
        view.read_with(&feedback, |view, cx| {
            assert_eq!(view.text.read(cx).value(), "Draft: COPY-FROM-MAIN")
        });
        // Help in Feedback must raise this window, not create another draft/window.
        let count = feedback.update(|_, cx| cx.windows().len());
        feedback.dispatch_action(SendFeedback);
        feedback.run_until_parked();
        feedback.update(|window, cx| {
            assert_eq!(cx.windows().len(), count);
            assert_eq!(window.window_handle().window_id(), feedback_id);
        });
        feedback.simulate_keystrokes("secondary-w");
        reader.run_until_parked();
        reader.update(|_, cx| {
            assert!(!cx
                .windows()
                .iter()
                .any(|window| window.window_id() == feedback_id))
        });
        reader.update(|window, _| window.activate_window());
        reader.dispatch_action(SendFeedback);
        reader.run_until_parked();
        feedback = feedback_context(reader);
        assert_eq!(get_draft(&mut feedback).entity_id(), view.entity_id());
        // The remounted field has working keyboard/focus subscriptions in its new window.
        feedback.simulate_keystrokes("secondary-v");
        view.read_with(&feedback, |view, cx| {
            assert_eq!(
                view.text.read(cx).value(),
                "Draft: COPY-FROM-MAINCOPY-FROM-MAIN"
            )
        });
    });
}

#[gpui::test]
fn one_click_sprint_send_reuses_the_non_modal_feedback_draft(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        let original_window = feedback.window_handle();
        let sent = Arc::new(std::sync::Mutex::new(Vec::<Report>::new()));
        let calls = sent.clone();
        view.update_in(&mut feedback, |view, window, cx| {
            view.text
                .update(cx, |text, cx| text.set_value("Sprint result", window, cx));
            view.include_log = false; // The mock has no native report collector.
            view.sender = Arc::new(move |report| {
                calls.lock().unwrap().push(report);
                Ok(Receipt {
                    issue_number: 42,
                    issue_url: "https://git.oklabs.uk/BeFeast/okilum/issues/42".into(),
                    delivery_endpoint: None,
                })
            });
        });
        reader.update(|window, cx| show_mode(window, cx, true));
        reader.run_until_parked();
        feedback.run_until_parked();
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert_eq!(sent.lock().unwrap()[0].text, "Sprint result");
        assert_eq!(feedback_context(reader).window_handle(), original_window);
        view.read_with(&feedback, |view, _| {
            assert!(matches!(view.state, SendState::Sent(_)))
        });
        reader.update(|window, cx| assert!(!window.has_active_dialog(cx)));
    });
}

// Use the geometry actually painted by the input, including its scroll offset.
// Focus alone would miss a caret below the clipped viewport (#1574).
fn feedback_caret_in_view(view: &Entity<FeedbackView>, visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let text = view.read(cx).text.read(cx);
        assert!(
            text.focus_handle(cx).is_focused(window),
            "typing keeps focus"
        );
        assert_eq!(
            text.painted_cursor(),
            Some(text.cursor()),
            "painted caret follows the edit"
        );
        let (mut caret, _) = text
            .cursor_layout()
            .expect("laid-out caret positive control");
        caret.origin.y += text.scroll_offset().y;
        let bounds = text.input_bounds();
        assert!(
            caret.top() >= bounds.top() && caret.bottom() <= bounds.bottom(),
            "caret must be fully visible: {caret:?} in {bounds:?}, scroll {:?}",
            text.scroll_offset()
        );
    });
}

#[gpui::test]
fn feedback_textarea_grows_from_three_rows_then_scrolls_and_survives_remount(
    cx: &mut TestAppContext,
) {
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        feedback_caret_in_view(&view, &mut feedback);
        let (initial, line_height) = view.read_with(&feedback, |view, cx| {
            let text = view.text.read(cx);
            (
                text.input_bounds().size.height,
                text.cursor_layout().unwrap().1,
            )
        });
        assert!(
            initial >= 3. * line_height - px(1.),
            "three visible rows initially: {initial:?}"
        );
        feedback.simulate_input("one\ntwo\nthree\nfour\nfive\nsix");
        feedback_caret_in_view(&view, &mut feedback);
        let grown = view.read_with(&feedback, |view, cx| {
            view.text.read(cx).input_bounds().size.height
        });
        assert!(
            grown > initial + 2. * line_height,
            "field grows with multiline text"
        );
        feedback.simulate_input(&"\nnext".repeat(20));
        feedback_caret_in_view(&view, &mut feedback);
        let capped = view.read_with(&feedback, |view, cx| {
            let text = view.text.read(cx);
            assert!(
                text.scroll_offset().y < -line_height,
                "positive control: long draft actually scrolls"
            );
            text.input_bounds().size.height
        });
        assert!(
            capped <= 8. * line_height + px(1.),
            "sensible eight-row cap: {capped:?}"
        );
        feedback.simulate_input(&"\nmore".repeat(10));
        feedback_caret_in_view(&view, &mut feedback);
        assert_eq!(
            view.read_with(&feedback, |view, cx| view
                .text
                .read(cx)
                .input_bounds()
                .size
                .height),
            capped
        );
        // Reopening uses a fresh field and must preserve both its draft and sizing policy.
        let draft = view.read_with(&feedback, |view, cx| view.text.read(cx).value());
        feedback.simulate_keystrokes("secondary-w");
        reader.run_until_parked();
        reader.update(|window, _| window.activate_window());
        reader.dispatch_action(SendFeedback);
        reader.run_until_parked();
        feedback = feedback_context(reader);
        feedback_caret_in_view(&view, &mut feedback);
        view.read_with(&feedback, |view, cx| {
            let text = view.text.read(cx);
            assert_eq!(text.value(), draft);
            assert_eq!(text.input_bounds().size.height, capped);
        });
    });
}

#[gpui::test]
fn feedback_backspace_to_empty_keeps_caret_and_next_line_visible(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        // Cover the tester's last-character deletion and a previously scrolled draft.
        for source in [
            "x".to_string(),
            "writing a feedback\nsecond row of feedback".into(),
            "line\n".repeat(12) + "last",
        ] {
            feedback.simulate_input(&source);
            feedback_caret_in_view(&view, &mut feedback);
            view.read_with(&feedback, |view, cx| {
                assert_eq!(view.text.read(cx).value(), source)
            });
            for remaining in (0..source.len()).rev() {
                feedback.simulate_keystrokes("backspace");
                feedback_caret_in_view(&view, &mut feedback);
                view.read_with(&feedback, |view, cx| {
                    let text = view.text.read(cx);
                    assert_eq!(text.value(), &source[..remaining]);
                    assert_eq!(text.cursor(), remaining);
                });
            }
            view.read_with(&feedback, |view, cx| {
                assert_eq!(
                    view.text.read(cx).scroll_offset().y,
                    px(0.),
                    "empty field returns to the first line"
                );
            });
            feedback.simulate_keystrokes("secondary-enter");
            feedback.simulate_input("visible next line");
            feedback_caret_in_view(&view, &mut feedback);
            view.read_with(&feedback, |view, cx| {
                assert_eq!(view.text.read(cx).value(), "\nvisible next line")
            });
            feedback.simulate_keystrokes("secondary-a backspace");
            feedback_caret_in_view(&view, &mut feedback);
        }
    });
}

#[test]
fn sprint_default_text_is_a_placeholder_and_the_empty_send_fallback() {
    // #1597: the Sprint line was the starting value with the caret before it.
    assert_eq!(placeholder(true), "Sprint test report");
    assert_ne!(placeholder(false), "Sprint test report");
    assert_eq!(report_text("", true), "Sprint test report");
    assert_eq!(report_text("  \n", true), "Sprint test report");
    assert_eq!(
        report_text("", false),
        "",
        "empty release feedback is valid"
    );
    assert_eq!(report_text("ываы", true), "ываы");
    assert_eq!(report_text("Typed", false), "Typed");
}

#[gpui::test]
fn feedback_field_starts_empty_and_typing_is_the_whole_value(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        view.read_with(&feedback, |view, cx| {
            assert_eq!(view.text.read(cx).value(), "", "no prefilled text (#1597)");
            assert_eq!(
                view.text.read(cx).presentation().placeholder().as_ref(),
                placeholder(harness::sprint_enabled())
            );
        });
        feedback.simulate_input("ываы");
        feedback.run_until_parked();
        view.read_with(&feedback, |view, cx| {
            assert_eq!(view.text.read(cx).value(), "ываы");
            assert_eq!(view.report(cx).unwrap().text, "ываы");
        });
    });
}

#[gpui::test]
fn owned_feedback_center_single_instance_escape_and_close_with_owner(cx: &mut TestAppContext) {
    with_reader(cx, |owner| {
        let (draft, mut feedback) = open_from_button(owner);
        let handle = feedback.update(|window, cx| {
            let owner_handle = reader_owned_windows::owner(window.window_handle(), cx);
            let expected = owner_handle
                .update(cx, |_, owner, _| owner.bounds().center())
                .unwrap();
            assert_eq!(window.bounds().center(), expected);
            assert!(!window.is_minimizable());
            window.window_handle()
        });
        feedback.update(show);
        feedback.run_until_parked();
        assert_eq!(feedback.update(|window, _| window.window_handle()), handle);
        assert_eq!(feedback.update(|_, cx| cx.windows().len()), 2);
        feedback.simulate_keystrokes("escape");
        feedback.run_until_parked();
        assert!(!draft.read_with(owner, |draft, _| draft.visible));
        owner.update(|window, cx| {
            assert_eq!(cx.windows().len(), 1);
            show(window, cx);
        });
        owner.run_until_parked();
        let reopened = owner.update(|window, cx| {
            cx.global::<Drafts>().0[&window.window_handle().window_id()].window
        });
        owner.update(|window, _| window.remove_window());
        owner.run_until_parked();
        assert!(!owner.read(|cx| cx.windows().contains(&reopened.into())));
        assert!(
            !draft.read_with(owner, |draft, _| draft.visible),
            "closed content releases visible state"
        );
    });
}

#[gpui::test]
fn close_keys_preserve_compose_drafts_and_close_the_unfocused_sent_screen(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        for key in ["escape", "secondary-w"] {
            let (view, mut feedback) = open_from_button(reader);
            feedback.simulate_input("Keep this draft");
            let handle = feedback.window_handle();
            feedback.simulate_keystrokes(key);
            reader.run_until_parked();
            reader.update(|_, cx| {
                assert!(!cx.windows().contains(&handle), "{key} closes compose");
                assert_eq!(view.read(cx).text.read(cx).value(), "Keep this draft");
            });
            reader.update(|window, _| window.activate_window());
            reader.dispatch_action(SendFeedback);
            reader.run_until_parked();
            feedback = feedback_context(reader);
            assert_eq!(get_draft(&mut feedback).entity_id(), view.entity_id());
            view.update(&mut feedback, |view, cx| {
                view.state = SendState::Sent(Receipt {
                    issue_number: 1703,
                    issue_url: "https://git.oklabs.uk/BeFeast/okilum/issues/1703".into(),
                    delivery_endpoint: None,
                });
                cx.notify();
            });
            feedback.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                feedback.debug_bounds("feedback-issue").is_some(),
                "sent screen rendered"
            );
            let handle = feedback.window_handle();
            feedback.simulate_keystrokes(key);
            reader.run_until_parked();
            reader.update(|_, cx| {
                assert!(!cx.windows().contains(&handle), "{key} closes sent");
            });
            reader.update(|window, _| window.activate_window());
        }
    });
}

#[gpui::test]
fn close_keys_wait_while_feedback_is_sending(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        view.update(&mut feedback, |view, cx| {
            view.state = SendState::Sending;
            cx.notify();
        });
        feedback.update(|window, cx| window.draw(cx).clear(cx));
        let handle = feedback.window_handle();
        for key in ["escape", "secondary-w"] {
            feedback.simulate_keystrokes(key);
            reader.run_until_parked();
            reader.update(|_, cx| {
                assert!(cx.windows().contains(&handle), "{key} waits for send");
                assert!(view.read(cx).visible);
                assert!(matches!(view.read(cx).state, SendState::Sending));
            });
        }
    });
}

#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn insert_clipboard_shortcuts_work_in_feedback_and_source_editor(cx: &mut TestAppContext) {
    use gpui_component::input::clipboard::{
        ClipboardReadError, ClipboardReadRequest, ExactClipboardProvider,
    };
    // The test platform owns an in-memory clipboard; it has no OS exact provider.
    struct TestClipboard;
    impl ExactClipboardProvider for TestClipboard {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            cx: &App,
        ) -> Task<Result<Option<String>, ClipboardReadError>> {
            Task::ready(Ok(cx.read_from_clipboard().and_then(|item| item.text())))
        }
    }
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        feedback.simulate_input("Feedback clipboard");
        for shortcut in ["ctrl-c", "ctrl-insert"] {
            feedback.simulate_keystrokes("ctrl-a");
            feedback.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string("COPY-CANARY".into()));
            });
            feedback.simulate_keystrokes(shortcut);
            feedback.update(|_, cx| {
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("Feedback clipboard")
                );
            });
        }
        for (shortcut, text) in [
            ("ctrl-v", "Control paste"),
            ("shift-insert", "Insert paste"),
        ] {
            feedback.simulate_keystrokes("ctrl-a");
            feedback.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
            });
            feedback.simulate_keystrokes(shortcut);
            view.read_with(&feedback, |view, cx| {
                assert_eq!(view.text.read(cx).value(), text);
            });
        }
        feedback.simulate_keystrokes("escape");
        reader.run_until_parked();
        reader.update(|window, cx| {
            window.activate_window();
            harness::toggle_source(window, cx);
        });
        reader.run_until_parked();
        for (copy, paste) in [("ctrl-c", "ctrl-v"), ("ctrl-insert", "shift-insert")] {
            reader.update(|window, cx| {
                harness::source_input(window, cx)
                    .unwrap()
                    .update(cx, |input, cx| {
                        input.set_exact_clipboard_provider(
                            Some(std::sync::Arc::new(TestClipboard)),
                            cx,
                        );
                        input.set_value("Editor copy source", window, cx);
                        input.focus_handle(cx).focus(window, cx);
                    });
            });
            reader.run_until_parked();
            reader.simulate_keystrokes("ctrl-a");
            reader.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string("COPY-CANARY".into()))
            });
            reader.simulate_keystrokes(copy);
            reader.update(|_, cx| {
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("Editor copy source")
                );
                cx.write_to_clipboard(ClipboardItem::new_string("Editor pasted result".into()));
            });
            reader.simulate_keystrokes(paste);
            reader.run_until_parked();
            reader.update(|window, cx| {
                assert_eq!(
                    harness::source_input(window, cx)
                        .unwrap()
                        .read(cx)
                        .value()
                        .as_ref(),
                    "Editor pasted result"
                );
            });
        }
    });
}

#[gpui::test]
fn minimum_feedback_window_keeps_actions_visible_and_submit_from_input(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        feedback.simulate_resize(size(px(400.), px(360.)));
        let calls = Arc::new(std::sync::Mutex::new(Vec::<Report>::new()));
        let sent = calls.clone();
        view.update_in(&mut feedback, |view, window, cx| {
            view.include_log = false;
            view.text.update(cx, |text, cx| {
                text.set_value("small-window feedback", window, cx)
            });
            view.state = SendState::Failed("long diagnostic ".repeat(300));
            view.sender = Arc::new(move |report| {
                sent.lock().unwrap().push(report);
                anyhow::bail!("offline fixture failure")
            });
            Focusable::focus_handle(view.text.read(cx), cx).focus(window, cx);
            cx.notify();
        });
        feedback.run_until_parked();
        feedback.update(|window, cx| window.draw(cx).clear(cx));
        let viewport = feedback.update(|window, _| window.viewport_size());
        for selector in [
            "feedback-export-report",
            "feedback-open-folder",
            "feedback-copy",
            "feedback-cancel",
            "feedback-send",
        ] {
            let bounds = feedback
                .debug_bounds(selector)
                .expect("footer action rendered");
            assert!(
                bounds.top() >= px(0.) && bounds.bottom() <= viewport.height,
                "{selector} must stay vertically visible at minimum size"
            );
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= viewport.width,
                "{selector} must stay horizontally visible at minimum size"
            );
        }
        feedback.simulate_keystrokes("enter");
        feedback.run_until_parked();
        assert_eq!(
            calls.lock().unwrap().len(),
            1,
            "focused input shortcut submits once"
        );
        assert_eq!(
            calls.lock().unwrap()[0].text,
            "small-window feedback",
            "submit shortcut must not insert a newline into the report"
        );
        for attaching in [true, false] {
            view.update_in(&mut feedback, |view, window, cx| {
                view.attaching = attaching;
                if !attaching {
                    view.text
                        .update(cx, |text, cx| text.set_value("", window, cx));
                }
                cx.notify();
            });
            feedback.simulate_keystrokes("enter");
            feedback.run_until_parked();
        }
        assert_eq!(
            calls.lock().unwrap().len(),
            2,
            "attachment work blocks duplicate sends; empty text is accepted"
        );
    });
}

#[gpui::test]
fn feedback2744_empty_report_sends_default_log_and_allows_opt_out(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("diagnostic.log");
    std::fs::write(&log, "synthetic feedback2744 diagnostic\n").unwrap();
    with_reader(cx, |reader| {
        let (view, mut feedback) = open_from_button(reader);
        feedback.simulate_resize(size(px(600.), px(900.)));
        feedback.run_until_parked();
        feedback.update(|window, cx| window.draw(cx).clear(cx));
        let sent = Arc::new(std::sync::Mutex::new(Vec::<Report>::new()));
        let calls = sent.clone();
        view.update(&mut feedback, |view, cx| {
            assert!(view.include_log, "logs default on for every OS");
            assert!(view.text.read(cx).value().is_empty());
            assert!(view.reporter.read(cx).value().is_empty());
            assert!(view.can_send(cx));
            view.log_path = Some(log);
            view.sender = Arc::new(move |report| {
                calls.lock().unwrap().push(report);
                anyhow::bail!("synthetic offline retry")
            });
        });
        let send = feedback.debug_bounds("feedback-send").unwrap();
        feedback.simulate_click(send.center(), Modifiers::default());
        feedback.run_until_parked();
        assert_eq!(
            sent.lock().unwrap().len(),
            1,
            "empty Send reached the sender"
        );
        view.read_with(&feedback, |view, _| {
            assert!(matches!(view.state, SendState::Failed(_)), "retry is ready");
        });
        // Repaint after async completion so the checkbox is enabled and its
        // hitbox belongs to the current layout, rather than the Sending frame.
        feedback.update(|window, cx| window.draw(cx).clear(cx));
        let log_choice = feedback.debug_bounds("feedback-log").unwrap();
        let viewport = feedback.update(|window, _| window.viewport_size());
        assert!(log_choice.top() >= px(0.) && log_choice.bottom() <= viewport.height);
        feedback.simulate_click(
            point(log_choice.left() + px(8.), log_choice.top() + px(8.)),
            Modifiers::default(),
        );
        feedback.run_until_parked();
        view.update(&mut feedback, |view, cx| {
            assert!(!view.include_log, "user can uncheck logs");
            view.log_path = None;
            view.send(cx);
        });
        feedback.run_until_parked();
        let calls = sent.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].text, "");
        assert_eq!(
            calls[0].log.as_deref(),
            Some("synthetic feedback2744 diagnostic")
        );
        assert!(!calls[0].meta.version.is_empty());
        assert!(!calls[0].meta.os.is_empty());
        assert!(calls[0].identity.reporter_name.is_empty());
        assert_eq!(calls[0].identity.install_id, calls[1].identity.install_id);
        assert!(calls[1].log.is_none());
    });
}

#[gpui::test]
fn feedback1502_capture_targets_only_the_owner_window(cx: &mut TestAppContext) {
    with_reader(cx, |reader| {
        let owner = reader.update(|window, _| window.window_handle());
        let (view, mut feedback) = open_from_button(reader);
        view.read_with(&feedback, |view, _| {
            assert_eq!(view.capture_target, Some(owner), "the Reader, not Feedback");
        });
        let button = feedback.debug_bounds("feedback-capture-window");
        if !cfg!(windows) {
            assert!(button.is_none(), "macOS and Linux stay attachment-only");
            return;
        }
        assert!(button.is_some(), "Windows offers own-window capture");
        let button = reveal_form_control(&mut feedback, "feedback-capture-window");
        feedback.simulate_click(button.center(), Modifiers::default());
        feedback.run_until_parked();
        // A TestPlatform window has no HWND: the click reaches the capture,
        // which fails visibly, attaches nothing and points to attaching.
        view.read_with(&feedback, |view, _| {
            assert!(view.images.is_empty() && !view.attaching);
            assert_eq!(
                view.image_error.as_deref(),
                Some(own_window_capture::Failure::NotOwn.to_string().as_str())
            );
        });
    });
}

#[test]
fn video_hint_names_the_90_mb_client_cap() {
    assert!(video_hint().contains("up to 90 MB"));
}
