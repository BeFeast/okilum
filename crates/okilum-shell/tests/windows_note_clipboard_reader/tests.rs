//! Reader integration tests for WindowsNoteClipboard (moved from
//! `platform::windows_note_clipboard::tests` during #3234 split).
use gpui_component::input::clipboard::ClipboardReadError as Error;
use okilum_shell::windows_note_clipboard_reader_fixture::{self as harness, ClipboardReader};
use okilum_shell_platform::note_paste;
use okilum_shell_platform::platform::windows_note_clipboard::{Snapshot, WindowsNoteClipboard};

fn cf_html(fragment: &str) -> String {
    let header = |start, end, frag_start, frag_end| {
        format!(
            "Version:1.0\r\nStartHTML:{start:010}\r\nEndHTML:{end:010}\r\nStartFragment:{frag_start:010}\r\nEndFragment:{frag_end:010}\r\nSourceURL:https://example.org/chat/room\r\n"
        )
    };
    let before = "<html><body>שלום<!--StartFragment-->";
    let after = "<!--EndFragment--></body></html>";
    let start = header(0, 0, 0, 0).len();
    let frag_start = start + before.len();
    let frag_end = frag_start + fragment.len();
    format!(
        "{}{before}{fragment}{after}",
        header(start, frag_end + after.len(), frag_start, frag_end)
    )
}

/// Exercise the actual note-specific async provider in a real isolated editor.
/// Only the OS acquisition function is replaced by an immutable public fixture.
#[gpui::test]
fn cfhtml_provider_preserves_link_selection_and_one_undo(cx: &mut gpui::TestAppContext) {
    slack_editor_paste(cx, false);
}

#[gpui::test]
fn slack_paste_live_preview_preserves_links_save_and_undo(cx: &mut gpui::TestAppContext) {
    slack_editor_paste(cx, true);
}

fn slack_editor_paste(cx: &mut gpui::TestAppContext, live: bool) {
    use gpui_component::input::clipboard::{ClipboardReadRequest, ExactClipboardProvider};
    use gpui_component::input::{EditorState, Paste, Redo, Undo};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };
    struct Plain;
    impl ExactClipboardProvider for Plain {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            _: &gpui::App,
        ) -> gpui::Task<Result<Option<String>, Error>> {
            gpui::Task::ready(Ok(Some("plain label\r\n".into())))
        }
    }
    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let original = "before target after\n";
    std::fs::write(root.join("note.md"), original).unwrap();
    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("note.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    if live {
        visual.update(|w, cx| reader.toggle_live_preview(w, cx));
        visual.run_until_parked();
    }
    assert_eq!(visual.update(|_, cx| reader.live_preview_shown(cx)), live);
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    // Keep the real Slack anchor markup; substitute only its public label/URL.
    let slack = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../okilum-paste/tests/fixtures/slack.html"
    ));
    let start = slack.find("<a target=").unwrap();
    let end = start + slack[start..].find("</a>").unwrap() + 4;
    let anchor = slack[start..end]
        .replace(">https://ci.example.com/run/42</a>", ">Docs label</a>")
        .replace(
            "href=\"https://ci.example.com/run/42\"",
            "href=\"https://example.org/deep\"",
        );
    let raw = cf_html(&anchor);
    let payload = Arc::new(Mutex::new(Snapshot {
        plain: Some("Docs label".into()),
        html: Some(raw.clone()),
        native: None,
    }));
    let fixture = payload.clone();
    let provider = WindowsNoteClipboard::with_reader(
        Arc::new(Plain),
        root.clone(),
        "note.md".into(),
        Arc::new(Mutex::new(None)),
        Arc::new(Mutex::new(Default::default())),
        Arc::new(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(fixture.lock().unwrap().clone())
        }),
    );
    input.update(visual, |i, cx| {
        i.set_exact_clipboard_provider(Some(Arc::new(provider)), cx);
        i.set_selected_range(7..13, cx);
    });
    visual.run_until_parked();
    for menu in [false, true] {
        let (label, destination) = if menu {
            ("https://example.org/deep", "https://example.org/deep/")
        } else {
            ("Docs label", "https://example.org/deep")
        };
        *payload.lock().unwrap() = Snapshot {
            plain: Some(label.into()),
            html: Some(cf_html(
                &anchor
                    .replace(">Docs label</a>", &format!(">{label}</a>"))
                    .replace(
                        "href=\"https://example.org/deep\"",
                        &format!("href=\"{destination}\""),
                    ),
            )),
            native: None,
        };
        input.update(visual, |i, cx| i.set_selected_range(7..13, cx));
        if menu {
            visual.dispatch_action(note_paste::PasteFromMenu);
        } else {
            visual.dispatch_action(Paste);
        }
        visual.run_until_parked();
        let expected = format!("before [{label}]({destination}) after\n");
        assert_eq!(
            input.read_with(visual, |i, _| i.value().to_string()),
            expected
        );
        visual.update(|_, cx| assert!(reader.save_source(cx)));
        assert_eq!(
            std::fs::read_to_string(root.join("note.md")).unwrap(),
            expected
        );
        visual.dispatch_action(Undo);
        visual.run_until_parked();
        assert_eq!(
            input.read_with(visual, |i, _| i.value().to_string()),
            original,
            "single Undo restores the replaced selection"
        );
        visual.dispatch_action(Redo);
        visual.run_until_parked();
        assert_eq!(
            input.read_with(visual, |i, _| i.value().to_string()),
            expected
        );
        visual.dispatch_action(Undo);
        visual.run_until_parked();
        visual.update(|_, cx| assert!(reader.save_source(cx)));
        assert_eq!(
            std::fs::read_to_string(root.join("note.md")).unwrap(),
            original
        );
    }
    assert_eq!(
        reads.load(Ordering::SeqCst),
        2,
        "both paste entry points acquired the fixture"
    );
    *payload.lock().unwrap() = Snapshot {
        plain: Some("Docs label".into()),
        html: Some(raw),
        native: None,
    };
    input.update(visual, |i, cx| i.set_selected_range(0..0, cx));
    visual.run_until_parked();
    visual.dispatch_action(note_paste::PasteAsPlainText);
    visual.run_until_parked();
    assert_eq!(
        reads.load(Ordering::SeqCst),
        3,
        "plain command acquires metadata; router skips CF_HTML bytes"
    );
    assert_eq!(
        input.read_with(visual, |i, _| i.value().to_string()),
        "Docs labelbefore target after\n"
    );
    visual.dispatch_action(Undo);
    visual.run_until_parked();
    input.update_in(visual, |i, window, cx| {
        i.set_value("```\n", window, cx);
        i.set_selected_range(4..4, cx);
    });
    visual.run_until_parked();
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    assert_eq!(
        reads.load(Ordering::SeqCst),
        4,
        "fenced code acquires metadata; router skips CF_HTML bytes"
    );
    assert_eq!(
        input.read_with(visual, |i, _| i.value().to_string()),
        "```\nDocs label"
    );
}

fn deferred_offer_reaches_editor(cx: &mut gpui::TestAppContext, data_image: bool) {
    use gpui_component::input::clipboard::{ClipboardReadRequest, ExactClipboardProvider};
    use gpui_component::input::{Paste, Undo};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Plain;
    impl ExactClipboardProvider for Plain {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            _: &gpui::App,
        ) -> gpui::Task<Result<Option<String>, Error>> {
            gpui::Task::ready(Ok(Some("Docs label".into())))
        }
    }
    cx.update(harness::init);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let original = "seed\n";
    std::fs::write(root.join("note.md"), original).unwrap();
    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("note.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    let input = visual.update(|_, cx| reader.source_input(cx).unwrap());
    let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
    let raw = if data_image {
        use base64::Engine as _;
        let image = ::image::DynamicImage::ImageRgba8(::image::RgbaImage::from_pixel(
            1,
            1,
            ::image::Rgba([0, 0, 0, 255]),
        ));
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, ::image::ImageFormat::Png).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        cf_html(&format!(
            "<p><a href='https://example.org/deferred'>Docs label</a><img alt='dot' src='data:image/png;base64,{data}'></p>"
        ))
    } else {
        cf_html(&format!(
            "<p><a href='https://example.org/deferred'>Docs label</a> {}</p>",
            "a".repeat(512 * 1024)
        ))
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let provider = WindowsNoteClipboard::with_reader(
        Arc::new(Plain),
        root.clone(),
        "note.md".into(),
        Arc::new(std::sync::Mutex::new(None)),
        outbox.clone(),
        Arc::new(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(Snapshot {
                plain: Some("Docs label".into()),
                html: Some(raw.clone()),
                native: None,
            })
        }),
    );
    input.update(visual, |input, cx| {
        input.set_exact_clipboard_provider(Some(Arc::new(provider)), cx);
        input.set_selected_range(original.len()..original.len(), cx);
    });
    visual.run_until_parked();
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "actual acquisition positive control"
    );
    let text = input.read_with(visual, |input, _| input.value().to_string());
    assert!(
        text.contains("[Docs label](https://example.org/deferred)"),
        "accepted deferred paste must reach event drain and insertion"
    );
    if data_image {
        assert!(text.contains("![["), "data image is stored and embedded");
    } else {
        assert!(
            text.len() > 512 * 1024,
            "large fragment is not lost or silently replaced by plain fallback"
        );
    }
    assert!(
        outbox.lock().unwrap().follow_up.is_none(),
        "the actual Reader subscriber drained this request's work"
    );
    visual.dispatch_action(Undo);
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |input, _| input.value().to_string()),
        original,
        "one Undo restores the empty-caret paste"
    );
}

#[gpui::test]
fn empty_caret_large_html_commits_deferred_paste(cx: &mut gpui::TestAppContext) {
    deferred_offer_reaches_editor(cx, false);
}
#[gpui::test]
fn empty_caret_data_image_commits_deferred_paste(cx: &mut gpui::TestAppContext) {
    deferred_offer_reaches_editor(cx, true);
}

#[gpui::test]
fn async_paste_while_typing_at_caret_lands_before_typed_text_and_keeps_caret(
    cx: &mut gpui::TestAppContext,
) {
    use gpui_component::input::clipboard::{
        ClipboardPasteEvent, ClipboardReadRequest, ExactClipboardProvider,
    };
    use gpui_component::input::{EditorState, Paste, Redo, Undo};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldClipboard {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
        calls: AtomicUsize,
    }
    impl ExactClipboardProvider for HeldClipboard {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<Result<Option<String>, Error>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let rx = self
                .receiver
                .lock()
                .unwrap()
                .take()
                .expect("held clipboard called once");
            cx.background_executor()
                .spawn(async move { rx.await.unwrap() })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), "alpha beta\n").unwrap();
    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("note.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());
    let (tx, rx) = futures::channel::oneshot::channel();
    let provider = Arc::new(HeldClipboard {
        receiver: Mutex::new(Some(rx)),
        calls: AtomicUsize::new(0),
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = events.clone();
    let _sub = visual.update(|_, cx| {
        cx.subscribe(&input, move |_, event: &ClipboardPasteEvent, _| {
            captured.borrow_mut().push(event.clone());
        })
    });
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(6..6, cx);
    });
    visual.run_until_parked();

    // Press Paste: clipboard read is held open on the oneshot channel.
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

    // Type immediately at the caret while the clipboard read is still in flight.
    visual.simulate_input("TYPED ");
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "alpha TYPED beta\n"
    );

    // Release the clipboard answer.
    tx.send(Ok(Some("PASTED ".into()))).unwrap();
    visual.run_until_parked();

    // Rule 1: pasted text lands first, typed text stays after it, caret stays after typed text.
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "alpha PASTED TYPED beta\n",
        "events: {:?}",
        events.borrow()
    );
    assert_eq!(
        input.read_with(visual, |s, _| s.selected_range()),
        19..19,
        "caret must stay after the typed text"
    );

    // Rule 4: one Undo takes back the paste alone; Redo brings it back.
    visual.dispatch_action(Undo);
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "alpha TYPED beta\n",
        "one Undo must remove only the paste, keeping typed text"
    );
    visual.dispatch_action(Redo);
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "alpha PASTED TYPED beta\n",
        "one Redo must restore only the paste without doubling typed text"
    );
}

#[gpui::test]
fn async_paste_rules_1_to_5_move_caret_cancel_ime_busy_and_modes(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler as _;
    use gpui_component::input::clipboard::{
        ClipboardPasteEvent, ClipboardReadRequest, ExactClipboardProvider, PasteMode,
    };
    use gpui_component::input::{EditorState, Paste};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldClipboard {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
        calls: AtomicUsize,
    }
    impl HeldClipboard {
        fn new() -> (
            Arc<Self>,
            futures::channel::oneshot::Sender<Result<Option<String>, Error>>,
        ) {
            let (tx, rx) = futures::channel::oneshot::channel();
            (
                Arc::new(Self {
                    receiver: Mutex::new(Some(rx)),
                    calls: AtomicUsize::new(0),
                }),
                tx,
            )
        }
    }
    impl ExactClipboardProvider for HeldClipboard {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<Result<Option<String>, Error>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let rx = self
                .receiver
                .lock()
                .unwrap()
                .take()
                .expect("held clipboard called once");
            cx.background_executor()
                .spawn(async move { rx.await.unwrap() })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), "alpha beta\n").unwrap();
    std::fs::write(root.join("other.md"), "other note\n").unwrap();
    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("note.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = events.clone();
    let _sub = visual.update(|_, cx| {
        cx.subscribe(&input, move |_, event: &ClipboardPasteEvent, _| {
            captured.borrow_mut().push(event.clone());
        })
    });

    // Rule 1b: Move caret to end right after Paste (the #4532 Ctrl+End repro).
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(6..6, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    let end = input.read_with(visual, |s, _| s.value().len());
    input.update(visual, |state, cx| state.set_selected_range(end..end, cx));
    tx.send(Ok(Some("URL ".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "alpha URL beta\n"
    );
    let expected_end = "alpha URL beta\n".len();
    assert_eq!(
        input.read_with(visual, |s, _| s.selected_range()),
        expected_end..expected_end
    );

    // Rule 1c: Type before a non-empty selection while Paste is in flight;
    // the untouched selection is still replaced and the caret stays where typed.
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(10..14, cx); // "beta"
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    input.update(visual, |state, cx| state.set_selected_range(0..0, cx));
    visual.simulate_input("HEAD ");
    visual.run_until_parked();
    tx.send(Ok(Some("GAMMA".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "HEAD alpha URL GAMMA\n"
    );
    assert_eq!(input.read_with(visual, |s, _| s.selected_range()), 5..5);

    // Rule 2a: Editing inside the selection to be replaced cancels the paste.
    events.borrow_mut().clear();
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(15..20, cx); // "GAMMA"
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    visual.simulate_input("DELTA");
    visual.run_until_parked();
    tx.send(Ok(Some("SHOULD_NOT_LAND".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "HEAD alpha URL DELTA\n"
    );
    assert!(events
        .borrow()
        .contains(&ClipboardPasteEvent::Failed(Error::Cancelled)));

    // Rule 2b: Read-only editor cancels the paste.
    events.borrow_mut().clear();
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(0..0, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    input.update(visual, |state, cx| state.set_readonly(true, cx));
    tx.send(Ok(Some("READONLY".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "HEAD alpha URL DELTA\n"
    );
    assert!(events
        .borrow()
        .contains(&ClipboardPasteEvent::Failed(Error::Cancelled)));
    input.update(visual, |state, cx| state.set_readonly(false, cx));

    // Rule 3: Running IME composition is neither broken nor committed unfinished.
    events.borrow_mut().clear();
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(5..5, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    visual.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.replace_and_mark_text_in_range(None, "ni", None, window, cx);
        });
    });
    assert!(input.read_with(visual, |s, _| s.is_composing()));
    tx.send(Ok(Some("DURING_IME".into()))).unwrap();
    visual.run_until_parked();
    assert!(
        input.read_with(visual, |s, _| s.is_composing()),
        "running IME composition must stay active"
    );
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "HEAD nialpha URL DELTA\n"
    );
    assert!(events
        .borrow()
        .contains(&ClipboardPasteEvent::Failed(Error::Cancelled)));
    // Finish IME composition cleanly.
    visual.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.replace_text_in_range(None, "你", window, cx);
        });
    });
    assert!(!input.read_with(visual, |s, _| s.is_composing()));

    // Rule 4 (second paste while busy) + Rule 5 (PasteMode::Plain & TitledLink).
    events.borrow_mut().clear();
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(0..0, cx);
    });
    visual.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.paste_with_mode(PasteMode::TitledLink, window, cx);
            state.paste_with_mode(PasteMode::Plain, window, cx);
        });
    });
    visual.run_until_parked();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(events
        .borrow()
        .contains(&ClipboardPasteEvent::Failed(Error::Busy)));
    tx.send(Ok(Some("FIRST ".into()))).unwrap();
    visual.run_until_parked();
    assert!(input
        .read_with(visual, |s, _| s.value().to_string())
        .starts_with("FIRST HEAD "));
}

#[gpui::test]
fn round2_bom_preserved_on_delayed_ctrl_a_and_zero_paste_and_span_excludes_bom(
    cx: &mut gpui::TestAppContext,
) {
    use gpui_component::input::clipboard::{ClipboardReadRequest, ExactClipboardProvider};
    use gpui_component::input::{EditorState, Paste};
    use std::sync::{Arc, Mutex};

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldClipboard {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
    }
    impl HeldClipboard {
        fn new() -> (
            Arc<Self>,
            futures::channel::oneshot::Sender<ClipboardResult>,
        ) {
            let (tx, rx) = futures::channel::oneshot::channel();
            (
                Arc::new(Self {
                    receiver: Mutex::new(Some(rx)),
                }),
                tx,
            )
        }
    }
    impl ExactClipboardProvider for HeldClipboard {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<ClipboardResult> {
            let rx = self.receiver.lock().unwrap().take().unwrap();
            cx.background_executor()
                .spawn(async move { rx.await.unwrap() })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("bom.md"), "\u{feff}hello\n").unwrap();
    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("bom.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());

    // 1a: Delayed paste over Ctrl+A must keep leading BOM intact.
    let (provider, tx) = HeldClipboard::new();
    let len = input.read_with(visual, |s, _| s.value().len());
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(0..len, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    input.update(visual, |state, cx| state.set_selected_range(len..len, cx));
    tx.send(Ok(Some("PASTED".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "\u{feff}PASTED",
        "delayed paste over Ctrl+A must keep the UTF-8 BOM"
    );
    assert_eq!(
        input.read_with(visual, |s, _| s.last_exact_paste_range()),
        Some(3..9),
        "pasted range must start after the 3-byte BOM"
    );

    // 1b: Delayed paste at byte 0 must insert after the BOM, not before it.
    let (provider, tx) = HeldClipboard::new();
    let len = input.read_with(visual, |s, _| s.value().len());
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(0..0, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    input.update(visual, |state, cx| state.set_selected_range(len..len, cx));
    tx.send(Ok(Some("TOP ".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "\u{feff}TOP PASTED",
        "delayed paste at byte 0 must insert after the BOM"
    );
    assert_eq!(
        input.read_with(visual, |s, _| s.last_exact_paste_range()),
        Some(3..7)
    );

    // 1c: No-movement fast path at byte 0 must also report span starting after the BOM.
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(0..0, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    tx.send(Ok(Some("NOW ".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "\u{feff}NOW TOP PASTED"
    );
    assert_eq!(
        input.read_with(visual, |s, _| s.last_exact_paste_range()),
        Some(3..7),
        "fast path pasted range must start after the BOM"
    );
}

#[gpui::test]
fn round2_multicursor_delayed_paste_tracks_all_carets_redo_and_cancels_on_partial_edit(
    cx: &mut gpui::TestAppContext,
) {
    use gpui_component::input::clipboard::{
        ClipboardPasteEvent, ClipboardReadRequest, ExactClipboardProvider,
    };
    use gpui_component::input::{EditorState, Paste, Redo, Undo};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldClipboard {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
    }
    impl HeldClipboard {
        fn new() -> (
            Arc<Self>,
            futures::channel::oneshot::Sender<ClipboardResult>,
        ) {
            let (tx, rx) = futures::channel::oneshot::channel();
            (
                Arc::new(Self {
                    receiver: Mutex::new(Some(rx)),
                }),
                tx,
            )
        }
    }
    impl ExactClipboardProvider for HeldClipboard {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<ClipboardResult> {
            let rx = self.receiver.lock().unwrap().take().unwrap();
            cx.background_executor()
                .spawn(async move { rx.await.unwrap() })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("multi.md"), "aa\nbb\n").unwrap();
    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("multi.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = events.clone();
    let _sub = visual.update(|_, cx| {
        cx.subscribe(&input, move |_, event: &ClipboardPasteEvent, _| {
            captured.borrow_mut().push(event.clone());
        })
    });

    // 2a: Two carets, type at both while reading, paste lands at both; Undo & Redo keep both carets.
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(1..1, cx);
        state.add_selection(4..4, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    visual.simulate_input("x");
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "axa\nbxb\n"
    );
    tx.send(Ok(Some("PP".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "aPPxa\nbPPxb\n",
        "delayed paste must insert at every caret present when Paste was pressed"
    );
    let carets_after: Vec<_> = input
        .read_with(visual, |s, _| s.selections())
        .into_iter()
        .map(|(r, _)| r)
        .collect();
    assert_eq!(carets_after, vec![4..4, 10..10]);
    visual.dispatch_action(Undo);
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "axa\nbxb\n"
    );
    visual.dispatch_action(Redo);
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "aPPxa\nbPPxb\n"
    );
    let carets_after_redo: Vec<_> = input
        .read_with(visual, |s, _| s.selections())
        .into_iter()
        .map(|(r, _)| r)
        .collect();
    assert_eq!(
        carets_after_redo,
        vec![4..4, 10..10],
        "Redo must restore all carets, not only the active one"
    );

    // 2b: A caret added during the read gets no pasted text.
    let (provider, tx) = HeldClipboard::new();
    visual.update(|w, cx| {
        input.update(cx, |state, cx| {
            state.set_value("aa\nbb\n", w, cx);
            state.set_exact_clipboard_provider(Some(provider.clone()), cx);
            state.set_selected_range(1..1, cx);
        });
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    input.update(visual, |state, cx| state.add_selection(4..4, cx));
    tx.send(Ok(Some("PP".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "aPPa\nbb\n",
        "caret added during read must not receive pasted text"
    );

    // 2c: Editing one of two remembered selections cancels the whole paste (no partial paste).
    events.borrow_mut().clear();
    let (provider, tx) = HeldClipboard::new();
    visual.update(|w, cx| {
        input.update(cx, |state, cx| {
            state.set_value("aa\nbb\n", w, cx);
            state.set_exact_clipboard_provider(Some(provider.clone()), cx);
            state.set_selected_range(0..2, cx);
            state.add_selection(3..5, cx);
        });
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    // Collapse to second selection and edit it.
    input.update(visual, |state, cx| state.set_selected_range(3..4, cx));
    visual.simulate_input("Z");
    visual.run_until_parked();
    tx.send(Ok(Some("PP".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "aa\nZb\n",
        "changing one of several selections must cancel the whole paste"
    );
    assert!(events
        .borrow()
        .contains(&ClipboardPasteEvent::Failed(Error::Cancelled)));
}

#[gpui::test]
fn round2_deferred_file_paste_retargets_to_tracked_position_not_moved_caret(
    cx: &mut gpui::TestAppContext,
) {
    use gpui_component::input::clipboard::{ClipboardReadRequest, ExactClipboardProvider};
    use gpui_component::input::{EditorState, Paste};
    use std::sync::{Arc, Mutex};

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldFilePaste {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
        outbox: note_paste::PasteOutbox,
        follow_up: Mutex<Option<note_paste::router::FollowUp>>,
    }
    impl ExactClipboardProvider for HeldFilePaste {
        fn read_text(
            &self,
            request: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<ClipboardResult> {
            let rx = self.receiver.lock().unwrap().take().unwrap();
            let outbox = self.outbox.clone();
            let follow_up = self.follow_up.lock().unwrap().take();
            cx.background_executor().spawn(async move {
                let result = rx.await.unwrap();
                if let Ok(mut slot) = outbox.lock() {
                    slot.request = Some(request);
                    slot.follow_up = follow_up;
                }
                result
            })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("short.md"), "ab").unwrap();
    let ext_file = temp.path().join("clip.txt");
    std::fs::write(&ext_file, b"hello").unwrap();
    let routed = note_paste::router::route(
        &note_paste::DroppedFiles(vec![ext_file]),
        &note_paste::router::RouteContext {
            image_options: note_paste::image_import::Options::disabled(),
            mode: note_paste::router::Mode::Smart,
            source: "ab",
            selection: 1..1,
            vault_root: &root,
            note_rel: Some("short.md"),
            stamp: "20261229120000",
            ask_above: None,
            attachment_folder: None,
        },
    )
    .unwrap();
    assert!(matches!(
        routed.follow_up,
        Some(note_paste::router::FollowUp::Files { .. })
    ));

    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("short.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());
    let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
    let (tx, rx) = futures::channel::oneshot::channel();
    let provider = Arc::new(HeldFilePaste {
        receiver: Mutex::new(Some(rx)),
        outbox,
        follow_up: Mutex::new(routed.follow_up),
    });
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(1..1, cx); // a|b
    });
    visual.run_until_parked();

    // Paste a small file at a|b while clipboard read is held.
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    // Type X at a|b -> aX|b, then move caret to end -> aXb|.
    visual.simulate_input("X");
    visual.run_until_parked();
    input.update(visual, |state, cx| state.set_selected_range(3..3, cx));
    assert_eq!(input.read_with(visual, |s, _| s.value().to_string()), "aXb");

    // Release the clipboard read (empty immediate insert + FollowUp::Files) and let copy finish.
    tx.send(Ok(Some(String::new()))).unwrap();
    visual.run_until_parked();

    let text = input.read_with(visual, |s, _| s.value().to_string());
    let link_pos = text
        .find("[[clip.txt]]")
        .unwrap_or_else(|| panic!("expected copied file link in {text:?}"));
    let x_pos = text.find('X').expect("typed X must remain");
    assert!(
        link_pos < x_pos,
        "deferred file paste must land before typed X (where Paste was pressed), not at moved end caret: {text:?}"
    );
}

#[gpui::test]
fn round3_ime_composition_in_live_preview_and_source_before_and_during_read(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    use gpui_component::input::clipboard::{
        ClipboardPasteEvent, ClipboardReadRequest, ExactClipboardProvider,
    };
    use gpui_component::input::{EditorState, Paste};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldClipboard {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
    }
    impl HeldClipboard {
        fn new() -> (
            Arc<Self>,
            futures::channel::oneshot::Sender<ClipboardResult>,
        ) {
            let (tx, rx) = futures::channel::oneshot::channel();
            (
                Arc::new(Self {
                    receiver: Mutex::new(Some(rx)),
                }),
                tx,
            )
        }
    }
    impl ExactClipboardProvider for HeldClipboard {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<ClipboardResult> {
            let rx = self.receiver.lock().unwrap().take().unwrap();
            cx.background_executor()
                .spawn(async move { rx.await.unwrap() })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    for live in [true, false] {
        for started_before in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("vault");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("ime.md"), "Kilo lima mike").unwrap();
            let (reader, visual) = ClipboardReader::open(
                root.clone(),
                root.join("ime.md"),
                temp.path().join("index"),
                temp.path().join("state"),
                cx,
            );
            visual.run_until_parked();
            visual.update(|w, cx| reader.toggle_source(w, cx));
            visual.run_until_parked();
            if live {
                visual.update(|w, cx| reader.toggle_live_preview(w, cx));
                visual.run_until_parked();
            }
            let input: gpui::Entity<EditorState> =
                visual.update(|_, cx| reader.source_input(cx).unwrap());
            let host = visual.update(|_, cx| reader.live_host(cx).unwrap());
            let events = Rc::new(RefCell::new(Vec::new()));
            let captured = events.clone();
            let _sub = visual.update(|_, cx| {
                cx.subscribe(&input, move |_, event: &ClipboardPasteEvent, _| {
                    captured.borrow_mut().push(event.clone());
                })
            });

            let (provider, tx) = HeldClipboard::new();
            let end = input.read_with(visual, |s, _| s.value().len());
            input.update(visual, |state, cx| {
                state.set_exact_clipboard_provider(Some(provider.clone()), cx);
                state.set_selected_range(end..end, cx);
            });
            visual.run_until_parked();

            let mark = |visual: &mut gpui::VisualTestContext, text: &str| {
                visual.update(|w, cx| {
                    if live {
                        host.update(cx, |h, cx| {
                            h.replace_and_mark_text_in_range(None, text, None, w, cx);
                        });
                    } else {
                        input.update(cx, |s, cx| {
                            s.replace_and_mark_text_in_range(None, text, None, w, cx);
                        });
                    }
                });
            };
            let commit = |visual: &mut gpui::VisualTestContext, text: &str| {
                visual.update(|w, cx| {
                    if live {
                        host.update(cx, |h, cx| {
                            h.replace_text_in_range(None, text, w, cx);
                        });
                    } else {
                        input.update(cx, |s, cx| {
                            s.replace_text_in_range(None, text, w, cx);
                        });
                    }
                });
            };

            if started_before {
                mark(visual, "ni");
                visual.run_until_parked();
            }
            visual.dispatch_action(Paste);
            visual.run_until_parked();
            if !started_before {
                mark(visual, "ni");
                visual.run_until_parked();
            }

            // Clipboard answers while composition is active.
            tx.send(Ok(Some("PP".into()))).unwrap();
            visual.run_until_parked();

            assert!(
                events
                    .borrow()
                    .contains(&ClipboardPasteEvent::Failed(Error::Cancelled)),
                "live={live} started_before={started_before}: expected Cancelled, got {:?}",
                events.borrow()
            );
            // Continue composing and commit.
            mark(visual, "nih");
            commit(visual, "你");
            visual.run_until_parked();
            assert_eq!(
                input.read_with(visual, |s, _| s.value().to_string()),
                "Kilo lima mike你",
                "live={live} started_before={started_before}: composition must stay undisturbed"
            );
        }
    }
}

#[gpui::test]
fn round3_tracked_follow_up_survives_edits_undo_and_cancels_when_deleted_or_switched(
    cx: &mut gpui::TestAppContext,
) {
    use gpui_component::input::clipboard::{ClipboardReadRequest, ExactClipboardProvider};
    use gpui_component::input::{Backspace, EditorState, Paste, Undo};
    use std::sync::{Arc, Mutex};

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldFilePaste {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
        outbox: note_paste::PasteOutbox,
        follow_up: Mutex<Option<note_paste::router::FollowUp>>,
    }
    impl ExactClipboardProvider for HeldFilePaste {
        fn read_text(
            &self,
            request: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<ClipboardResult> {
            let rx = self.receiver.lock().unwrap().take().unwrap();
            let outbox = self.outbox.clone();
            let follow_up = self.follow_up.lock().unwrap().take();
            cx.background_executor().spawn(async move {
                let res = rx.await.unwrap();
                if let Ok(mut slot) = outbox.lock() {
                    slot.request = Some(request);
                    slot.follow_up = follow_up;
                }
                res
            })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });

    let run_case = |initial: &str,
                    caret: usize,
                    name: &str,
                    edit_during_copy: &dyn Fn(
        &ClipboardReader,
        &gpui::Entity<EditorState>,
        &mut gpui::VisualTestContext,
    ),
                    cx: &mut gpui::TestAppContext|
     -> (String, bool) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("note.md"), initial).unwrap();
        std::fs::write(root.join("other.md"), "other note").unwrap();
        let ext_file = temp.path().join(name);
        std::fs::write(&ext_file, b"hello").unwrap();
        let routed = note_paste::router::route(
            &note_paste::DroppedFiles(vec![ext_file]),
            &note_paste::router::RouteContext {
                image_options: note_paste::image_import::Options::disabled(),
                mode: note_paste::router::Mode::Smart,
                source: initial,
                selection: caret..caret,
                vault_root: &root,
                note_rel: Some("note.md"),
                stamp: "20261229120000",
                ask_above: None,
                attachment_folder: None,
            },
        )
        .unwrap();
        let (reader, visual) = ClipboardReader::open(
            root.clone(),
            root.join("note.md"),
            temp.path().join("index"),
            temp.path().join("state"),
            cx,
        );
        visual.run_until_parked();
        visual.update(|w, cx| reader.toggle_source(w, cx));
        visual.run_until_parked();
        let input = visual.update(|_, cx| reader.source_input(cx).unwrap());
        let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
        let (tx, rx) = futures::channel::oneshot::channel();
        let provider = Arc::new(HeldFilePaste {
            receiver: Mutex::new(Some(rx)),
            outbox,
            follow_up: Mutex::new(routed.follow_up),
        });
        input.update(visual, |state, cx| {
            state.set_exact_clipboard_provider(Some(provider.clone()), cx);
            state.set_selected_range(caret..caret, cx);
        });
        visual.run_until_parked();

        // Dispatch Paste (held on oneshot), run edits deterministically, then release.
        visual.dispatch_action(Paste);
        visual.run_until_parked();
        edit_during_copy(&reader, &input, visual);
        visual.run_until_parked();
        tx.send(Ok(Some(String::new()))).unwrap();
        visual.run_until_parked();
        let text = visual
            .update(|_, cx| {
                reader
                    .source_input(cx)
                    .map(|i| i.read(cx).value().to_string())
            })
            .unwrap_or_default();
        let has_error_toast = visual.debug_bounds("reader-error-toast").is_some();
        (text, has_error_toast)
    };

    // 2a: `Hi|` + typed `X` -> link between `Hi` and `X`.
    let (text, err) = run_case(
        "Hi",
        2,
        "clip.txt",
        &|_, _, v| {
            v.simulate_input("X");
        },
        cx,
    );
    assert!(!err, "unexpected error toast for Hi| + X: {text:?}");
    let hi = text.find("Hi").unwrap();
    let link = text
        .find("[[clip.txt]]")
        .unwrap_or_else(|| panic!("Hi| + X lost link: {text:?}"));
    let x = text.find('X').unwrap();
    assert!(
        hi < link && link < x,
        "expected Hi ... [[clip.txt]] ... X, got {text:?}"
    );

    // 2b: Backspace + typing at the end of a longer note.
    let (text, err) = run_case(
        "Meeting notes for today ",
        24,
        "clip.txt",
        &|_, _, v| {
            v.dispatch_action(Backspace);
            v.simulate_input("X");
        },
        cx,
    );
    assert!(!err, "unexpected error toast for Backspace+X: {text:?}");
    let today = text.find("today").unwrap();
    let link = text
        .find("[[clip.txt]]")
        .unwrap_or_else(|| panic!("Backspace + X lost link: {text:?}"));
    let x = text.find('X').unwrap();
    assert!(
        today < link && link < x,
        "expected today ... [[clip.txt]] ... X, got {text:?}"
    );

    // 2c: Typing before the place.
    let (text, err) = run_case(
        "alpha beta",
        6,
        "clip.txt",
        &|_, input, v| {
            input.update(v, |s, cx| s.set_selected_range(0..0, cx));
            v.simulate_input("HEAD ");
        },
        cx,
    );
    assert!(!err);
    assert!(
        text.contains("HEAD alpha ") && text.contains("[[clip.txt]]") && text.contains("beta"),
        "typing before place failed: {text:?}"
    );
    assert!(text.find("alpha ").unwrap() < text.find("[[clip.txt]]").unwrap());
    assert!(text.find("[[clip.txt]]").unwrap() < text.find("beta").unwrap());

    // 2d: Undo of typed text during the copy.
    let (text, err) = run_case(
        "Hi",
        2,
        "clip.txt",
        &|_, _, v| {
            v.simulate_input("X");
            v.dispatch_action(Undo);
        },
        cx,
    );
    assert!(!err);
    assert!(
        text.contains("Hi") && text.contains("[[clip.txt]]") && !text.contains('X'),
        "undo during copy failed: {text:?}"
    );

    // 2e: Deleting across the place -> nothing inserted, error toast shown.
    let (text, err) = run_case(
        "alpha beta",
        6,
        "clip.txt",
        &|_, input, v| {
            input.update(v, |s, cx| s.set_selected_range(4..8, cx));
            v.dispatch_action(Backspace);
        },
        cx,
    );
    assert!(
        !text.contains("[[clip.txt]]"),
        "deleted place must not insert: {text:?}"
    );
    assert!(err, "deleted place must show error toast");

    // 2f: Switching to another note and back during the read cancels the old editor's paste with toast.
    let (text, err) = run_case(
        "Meeting notes for today ",
        24,
        "clip.txt",
        &|reader, _, v| {
            v.update(|w, cx| reader.open_note("other.md", w, cx));
            v.update(|w, cx| reader.open_note("note.md", w, cx));
            v.update(|w, cx| reader.toggle_source(w, cx));
        },
        cx,
    );
    assert!(
        !text.contains("[[clip.txt]]") && err,
        "switching away drops old editor and must show cancelled toast without inserting: {text:?} err={err}"
    );
}

#[gpui::test]
fn round3_multicursor_follow_up_goes_to_active_caret_not_first(cx: &mut gpui::TestAppContext) {
    use gpui_component::input::clipboard::{ClipboardReadRequest, ExactClipboardProvider};
    use gpui_component::input::{EditorState, Paste};
    use std::sync::{Arc, Mutex};

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldFilePaste {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
        outbox: note_paste::PasteOutbox,
        follow_up: Mutex<Option<note_paste::router::FollowUp>>,
    }
    impl ExactClipboardProvider for HeldFilePaste {
        fn read_text(
            &self,
            request: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<ClipboardResult> {
            let rx = self.receiver.lock().unwrap().take().unwrap();
            let outbox = self.outbox.clone();
            let follow_up = self.follow_up.lock().unwrap().take();
            cx.background_executor().spawn(async move {
                let res = rx.await.unwrap();
                if let Ok(mut slot) = outbox.lock() {
                    slot.request = Some(request);
                    slot.follow_up = follow_up;
                }
                res
            })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let initial = "first line here\nsecond line here";
    std::fs::write(root.join("two.md"), initial).unwrap();
    let ext_file = temp.path().join("clip.txt");
    std::fs::write(&ext_file, b"hello").unwrap();
    let routed = note_paste::router::route(
        &note_paste::DroppedFiles(vec![ext_file]),
        &note_paste::router::RouteContext {
            image_options: note_paste::image_import::Options::disabled(),
            mode: note_paste::router::Mode::Smart,
            source: initial,
            selection: initial.len()..initial.len(),
            vault_root: &root,
            note_rel: Some("two.md"),
            stamp: "20261229120000",
            ask_above: None,
            attachment_folder: None,
        },
    )
    .unwrap();

    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("two.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());
    let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
    let (tx, rx) = futures::channel::oneshot::channel();
    let provider = Arc::new(HeldFilePaste {
        receiver: Mutex::new(Some(rx)),
        outbox,
        follow_up: Mutex::new(routed.follow_up),
    });
    // Active caret at end of line 2, secondary caret added in line 1.
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(initial.len()..initial.len(), cx);
        state.add_selection(5..5, cx);
    });
    visual.run_until_parked();
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    tx.send(Ok(Some(String::new()))).unwrap();
    visual.run_until_parked();

    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert!(
        text.starts_with("first line here\nsecond line here[[clip.txt]]"),
        "follow-up must land at active caret (line 2), not first caret (line 1): {text:?}"
    );
}

#[gpui::test]
fn round3_replaced_selection_collapses_after_paste_even_after_background_edit(
    cx: &mut gpui::TestAppContext,
) {
    use gpui_component::input::clipboard::{ClipboardReadRequest, ExactClipboardProvider};
    use gpui_component::input::{EditorState, Paste};
    use okilum_shell_editor::editor_ext::EditorSourceExt as _;
    use std::sync::{Arc, Mutex};

    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldClipboard {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
    }
    impl HeldClipboard {
        fn new() -> (
            Arc<Self>,
            futures::channel::oneshot::Sender<ClipboardResult>,
        ) {
            let (tx, rx) = futures::channel::oneshot::channel();
            (
                Arc::new(Self {
                    receiver: Mutex::new(Some(rx)),
                }),
                tx,
            )
        }
    }
    impl ExactClipboardProvider for HeldClipboard {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<ClipboardResult> {
            let rx = self.receiver.lock().unwrap().take().unwrap();
            cx.background_executor()
                .spawn(async move { rx.await.unwrap() })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("sel.md"), "alpha beta").unwrap();
    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("sel.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());

    // 4a: Select `beta`, Paste, background edit inserts `T ` at 0..0, Paste lands, type `z`.
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(6..10, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    visual.update(|w, cx| {
        input.update(cx, |state, cx| {
            assert!(state.replace_source_range(0..0, "T ", w, cx));
        });
    });
    tx.send(Ok(Some("PASTED".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.selected_range()),
        14..14,
        "replaced selection must collapse to a caret after PASTED"
    );
    visual.simulate_input("z");
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "T alpha PASTEDz"
    );

    // 4b: Control — a selection the user made elsewhere during the read stays selected.
    let (provider, tx) = HeldClipboard::new();
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(8..14, cx); // "PASTED"
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    input.update(visual, |state, cx| state.set_selected_range(2..7, cx)); // "alpha"
    tx.send(Ok(Some("NEW".into()))).unwrap();
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.selected_range()),
        2..7,
        "user selection made elsewhere during read must stay selected"
    );
}

#[gpui::test]
fn round3_quick_path_bom_with_several_carets_and_leaving_editor_shows_toast(
    cx: &mut gpui::TestAppContext,
) {
    use gpui_component::input::clipboard::{ClipboardReadRequest, ExactClipboardProvider};
    use gpui_component::input::{EditorState, Paste};
    use std::sync::{Arc, Mutex};

    struct QuickPaste(&'static str);
    impl ExactClipboardProvider for QuickPaste {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            _: &gpui::App,
        ) -> gpui::Task<Result<Option<String>, Error>> {
            panic!("QuickPaste uses read_paste_now")
        }
        fn read_paste_now(
            &self,
            _: &gpui_component::input::clipboard::PasteContext,
            _: &gpui::App,
        ) -> Option<Result<Option<String>, Error>> {
            Some(Ok(Some(self.0.into())))
        }
    }
    type ClipboardResult = Result<Option<String>, Error>;
    struct HeldClipboard {
        receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
    }
    impl ExactClipboardProvider for HeldClipboard {
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            cx: &gpui::App,
        ) -> gpui::Task<ClipboardResult> {
            let rx = self.receiver.lock().unwrap().take().unwrap();
            cx.background_executor()
                .spawn(async move { rx.await.unwrap() })
        }
    }

    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("bom2.md"), "\u{feff}aa\nbb\n").unwrap();
    let (reader, visual) = ClipboardReader::open(
        root.clone(),
        root.join("bom2.md"),
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    );
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input: gpui::Entity<EditorState> = visual.update(|_, cx| reader.source_input(cx).unwrap());

    // 5: Quick path with BOM and carets at byte 0 and line 2.
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(Arc::new(QuickPaste("PP"))), cx);
        state.set_selected_range(0..0, cx);
        state.add_selection(6..6, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "\u{feff}PPaa\nPPbb\n",
        "quick multi-caret paste must never insert before the UTF-8 BOM"
    );
    assert_eq!(
        input.read_with(visual, |s, _| s.last_exact_paste_range()),
        Some(3..10),
        "quick multi-caret paste range must start after the BOM"
    );

    // 6: Leaving editor to Reading mode during async read shows cancelled toast.
    let (tx, rx) = futures::channel::oneshot::channel();
    let provider = Arc::new(HeldClipboard {
        receiver: Mutex::new(Some(rx)),
    });
    input.update(visual, |state, cx| {
        state.set_exact_clipboard_provider(Some(provider.clone()), cx);
        state.set_selected_range(3..3, cx);
    });
    visual.dispatch_action(Paste);
    visual.run_until_parked();
    // Leave Edit mode -> Reading mode (drops EditorState).
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    tx.send(Ok(Some("LATE".into()))).unwrap();
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("reader-error-toast").is_some(),
        "leaving editor during async read must show cancelled toast"
    );
}

mod round4_matrix_tests;
