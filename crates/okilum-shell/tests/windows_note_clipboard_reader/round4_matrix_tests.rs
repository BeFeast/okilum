//! Round 4 matrix tests for #4532: every case runs on BOTH ways
//! (`quick` = read inside the paste command like Linux/macOS, and
//! `async` = background read like Windows).
use gpui::EntityInputHandler as _;
use gpui_component::input::clipboard::{
    ClipboardReadError as Error, ClipboardReadRequest, ExactClipboardProvider, PasteContext,
};
use gpui_component::input::{Backspace, EditorState, Paste, Redo, Undo};
use okilum_shell::windows_note_clipboard_reader_fixture::{self as harness, ClipboardReader};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_platform::note_paste;
use std::path::Path;
use std::sync::{Arc, Mutex};

type ClipboardResult = Result<Option<String>, Error>;

struct MatrixProvider {
    quick: bool,
    outbox: note_paste::PasteOutbox,
    immediate: Mutex<Option<ClipboardResult>>,
    follow_up: Mutex<Option<note_paste::router::FollowUp>>,
    receiver: Mutex<Option<futures::channel::oneshot::Receiver<ClipboardResult>>>,
}

impl MatrixProvider {
    fn quick(
        outbox: note_paste::PasteOutbox,
        immediate: ClipboardResult,
        follow_up: Option<note_paste::router::FollowUp>,
    ) -> Arc<Self> {
        Arc::new(Self {
            quick: true,
            outbox,
            immediate: Mutex::new(Some(immediate)),
            follow_up: Mutex::new(follow_up),
            receiver: Mutex::new(None),
        })
    }

    fn delayed(
        outbox: note_paste::PasteOutbox,
        follow_up: Option<note_paste::router::FollowUp>,
    ) -> (
        Arc<Self>,
        futures::channel::oneshot::Sender<ClipboardResult>,
    ) {
        let (tx, rx) = futures::channel::oneshot::channel();
        (
            Arc::new(Self {
                quick: false,
                outbox,
                immediate: Mutex::new(None),
                follow_up: Mutex::new(follow_up),
                receiver: Mutex::new(Some(rx)),
            }),
            tx,
        )
    }
}

impl ExactClipboardProvider for MatrixProvider {
    fn read_paste_now(&self, _: &PasteContext, _: &gpui::App) -> Option<ClipboardResult> {
        if !self.quick {
            return None;
        }
        if let Ok(mut slot) = self.outbox.lock() {
            slot.request = None;
            slot.follow_up = self.follow_up.lock().unwrap().take();
        }
        Some(self.immediate.lock().unwrap().take().unwrap_or(Ok(None)))
    }

    fn read_text(
        &self,
        request: ClipboardReadRequest,
        cx: &gpui::App,
    ) -> gpui::Task<ClipboardResult> {
        let rx = self.receiver.lock().unwrap().take().unwrap();
        let outbox = self.outbox.clone();
        let follow_up = self.follow_up.lock().unwrap().take();
        cx.foreground_executor().spawn(async move {
            let res = rx.await.unwrap();
            if let Ok(mut slot) = outbox.lock() {
                slot.request = Some(request);
                slot.follow_up = follow_up;
            }
            res
        })
    }
}

fn route_file(
    root: &Path,
    note_rel: &str,
    source: &str,
    selection: std::ops::Range<usize>,
    file: &Path,
    ask_above: Option<u64>,
) -> note_paste::router::Routed {
    note_paste::router::route(
        &note_paste::DroppedFiles(vec![file.to_path_buf()]),
        &note_paste::router::RouteContext {
            image_options: note_paste::image_import::Options::disabled(),
            mode: note_paste::router::Mode::Smart,
            source,
            selection,
            vault_root: root,
            note_rel: Some(note_rel),
            stamp: "20261229120000",
            ask_above,
            attachment_folder: None,
        },
    )
    .unwrap()
}

fn open_note<'a>(
    initial: &str,
    cx: &'a mut gpui::TestAppContext,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    ClipboardReader,
    &'a mut gpui::VisualTestContext,
    gpui::Entity<EditorState>,
) {
    cx.update(|cx| {
        harness::init(cx);
        note_paste::install_menu(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), initial).unwrap();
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
    (temp, root, reader, visual, input)
}

type PendingAsyncRead = (
    futures::channel::oneshot::Sender<ClipboardResult>,
    Option<String>,
);

/// Start a file paste on `quick` (read_paste_now returns Ok(None) for caret,
/// Ok(Some("")) for non-empty selection) or `async` (held on oneshot, then
/// released with the exact same `Ok(routed.insert)`).
fn start_file_paste(
    quick: bool,
    routed: note_paste::router::Routed,
    reader: &ClipboardReader,
    input: &gpui::Entity<EditorState>,
    visual: &mut gpui::VisualTestContext,
) -> Option<PendingAsyncRead> {
    let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
    if quick {
        // Quick path returns routed.insert directly (None for file at caret!).
        let provider = MatrixProvider::quick(outbox, Ok(routed.insert), routed.follow_up);
        input.update(visual, |s, cx| {
            s.set_exact_clipboard_provider(Some(provider), cx)
        });
        visual.update(|w, cx| {
            w.dispatch_action(Box::new(Paste), cx);
        });
        None
    } else {
        // Mirror `windows_note_clipboard.rs:422`: async providers turn
        // `insert: None` with a follow-up into `Some("")` so `Outbox::take_for_event`
        // commits on `Applied`.
        let insert = if routed.insert.is_none() && routed.follow_up.is_some() {
            Some(String::new())
        } else {
            routed.insert
        };
        let (provider, tx) = MatrixProvider::delayed(outbox, routed.follow_up);
        input.update(visual, |s, cx| {
            s.set_exact_clipboard_provider(Some(provider), cx)
        });
        visual.update(|w, cx| {
            w.dispatch_action(Box::new(Paste), cx);
        });
        Some((tx, insert))
    }
}

fn finish_paste(pending: Option<PendingAsyncRead>, visual: &mut gpui::VisualTestContext) {
    if let Some((tx, insert)) = pending {
        let _ = tx.send(Ok(insert));
    }
    visual.run_until_parked();
}

fn fg_type(text: &str, input: &gpui::Entity<EditorState>, visual: &mut gpui::VisualTestContext) {
    visual.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.replace_text_in_range(None, text, w, cx);
        });
    });
}

fn fg_backspace(input: &gpui::Entity<EditorState>, visual: &mut gpui::VisualTestContext) {
    visual.update(|w, cx| {
        w.dispatch_action(Box::new(Backspace), cx);
    });
    let _ = input;
}

fn fg_undo(visual: &mut gpui::VisualTestContext) {
    visual.update(|w, cx| {
        w.dispatch_action(Box::new(Undo), cx);
    });
}

fn fg_redo(visual: &mut gpui::VisualTestContext) {
    visual.update(|w, cx| {
        w.dispatch_action(Box::new(Redo), cx);
    });
}

fn run_case_file_caret_type_after(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "Hi\nnext line";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let routed = route_file(&root, "note.md", initial, 2..2, &file, None);
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    fg_type("X", &input, visual);
    finish_paste(tx, visual);
    let text = input.read_with(visual, |s, _| s.value().to_string());
    if quick {
        assert_eq!(text, "Hi[[clip.txt]]X\nnext line", "quick=true");
    } else {
        // Edit is DURING the background read: read tracks the place before X.
        let hi = text.find("Hi").unwrap();
        let link = text
            .find("[[clip.txt]]")
            .unwrap_or_else(|| panic!("quick=false: link lost: {text:?}"));
        let x = text.find('X').unwrap();
        let next = text.find("next line").unwrap();
        assert!(hi < link && link < x && x < next, "quick=false: {text:?}");
    }
}

#[gpui::test]
fn matrix_01_file_caret_type_after_quick(cx: &mut gpui::TestAppContext) {
    run_case_file_caret_type_after(true, cx);
}
#[gpui::test]
fn matrix_01_file_caret_type_after_async(cx: &mut gpui::TestAppContext) {
    run_case_file_caret_type_after(false, cx);
}

fn run_case_file_caret_type_before(quick: bool, cx: &mut gpui::TestAppContext) {
    let (temp, root, reader, visual, input) = open_note("alpha beta", cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let routed = route_file(&root, "note.md", "alpha beta", 6..6, &file, None);
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    input.update(visual, |s, cx| s.set_selected_range(0..0, cx));
    fg_type("HEAD ", &input, visual);
    finish_paste(tx, visual);
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(text, "HEAD alpha [[clip.txt]]beta", "quick={quick}");
}

#[gpui::test]
fn matrix_02_file_caret_type_before_quick(cx: &mut gpui::TestAppContext) {
    run_case_file_caret_type_before(true, cx);
}
#[gpui::test]
fn matrix_02_file_caret_type_before_async(cx: &mut gpui::TestAppContext) {
    run_case_file_caret_type_before(false, cx);
}

fn run_case_file_caret_backspace_and_type(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "Meeting notes for today ";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| {
        s.set_selected_range(initial.len()..initial.len(), cx)
    });
    let routed = route_file(
        &root,
        "note.md",
        initial,
        initial.len()..initial.len(),
        &file,
        None,
    );
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    fg_backspace(&input, visual);
    fg_type("X", &input, visual);
    finish_paste(tx, visual);
    let text = input.read_with(visual, |s, _| s.value().to_string());
    if quick {
        assert_eq!(text, "Meeting notes for today[[clip.txt]]X", "quick=true");
    } else {
        // Edit is DURING the background read: link lands before X.
        let today = text.find("today").unwrap();
        let link = text
            .find("[[clip.txt]]")
            .unwrap_or_else(|| panic!("quick=false: link lost: {text:?}"));
        let x = text.find('X').unwrap();
        assert!(today < link && link < x, "quick=false: {text:?}");
    }
}

#[gpui::test]
fn matrix_03_file_caret_backspace_and_type_quick(cx: &mut gpui::TestAppContext) {
    run_case_file_caret_backspace_and_type(true, cx);
}
#[gpui::test]
fn matrix_03_file_caret_backspace_and_type_async(cx: &mut gpui::TestAppContext) {
    run_case_file_caret_backspace_and_type(false, cx);
}

fn run_case_image_type_after(quick: bool, cx: &mut gpui::TestAppContext) {
    // Line end + text after the caret so `709dbe4c`'s missing quick anchor fails here.
    let initial = "Hi\nnext line";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let image = ::image::DynamicImage::ImageRgba8(::image::RgbaImage::from_pixel(
        2,
        2,
        ::image::Rgba([10, 20, 30, 255]),
    ));
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, ::image::ImageFormat::Png).unwrap();
    let follow_up = note_paste::router::FollowUp::Image {
        image: note_paste::offer::PastedImage {
            bytes: png.into_inner(),
            kind: note_paste::offer::ImageKind::Png,
            source: None,
        },
        vault_root: root.clone(),
        note_rel: "note.md".into(),
        stamp: "20261229120000".into(),
        image_options: note_paste::image_import::Options::disabled(),
        attachment_folder: None,
        anchor: note_paste::anchor::Anchor::at(initial, 2),
    };
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
    let tx = if quick {
        let provider = MatrixProvider::quick(outbox, Ok(None), Some(follow_up));
        input.update(visual, |s, cx| {
            s.set_exact_clipboard_provider(Some(provider), cx)
        });
        visual.update(|w, cx| w.dispatch_action(Box::new(Paste), cx));
        None
    } else {
        let (provider, tx) = MatrixProvider::delayed(outbox, Some(follow_up));
        input.update(visual, |s, cx| {
            s.set_exact_clipboard_provider(Some(provider), cx)
        });
        visual.update(|w, cx| w.dispatch_action(Box::new(Paste), cx));
        Some((tx, Some(String::new())))
    };
    fg_type("X", &input, visual);
    finish_paste(tx, visual);
    let _ = temp;
    let text = input.read_with(visual, |s, _| s.value().to_string());
    if quick {
        assert_eq!(
            text, "Hi![[Pasted image 20261229120000.png]]X\nnext line",
            "quick=true"
        );
    } else {
        // Edit is DURING the background read: image embed lands before X.
        let hi = text.find("Hi").unwrap();
        let embed = text
            .find("![[")
            .unwrap_or_else(|| panic!("quick=false: image embed lost: {text:?}"));
        let x = text.find('X').unwrap();
        let next = text.find("next line").unwrap();
        assert!(hi < embed && embed < x && x < next, "quick=false: {text:?}");
    }
}

#[gpui::test]
fn matrix_04_image_type_after_quick(cx: &mut gpui::TestAppContext) {
    run_case_image_type_after(true, cx);
}
#[gpui::test]
fn matrix_04_image_type_after_async(cx: &mut gpui::TestAppContext) {
    run_case_image_type_after(false, cx);
}

fn run_case_reload_elsewhere(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let routed = route_file(&root, "note.md", initial, 6..6, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    visual.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.set_value("alpha beta gamma\n\nAppended paragraph.\n", w, cx);
        });
    });
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    let link = text
        .find("[[clip.txt]]")
        .unwrap_or_else(|| panic!("quick={quick}: reload elsewhere lost link: {text:?}"));
    let after = text.find("beta gamma").unwrap();
    assert!(
        text.starts_with("alpha ") && link >= "alpha ".len() && link < after,
        "quick={quick}: reload elsewhere misplaced link: {text:?}"
    );
}

#[gpui::test]
fn matrix_05_reload_elsewhere_quick(cx: &mut gpui::TestAppContext) {
    run_case_reload_elsewhere(true, cx);
}
#[gpui::test]
fn matrix_05_reload_elsewhere_async(cx: &mut gpui::TestAppContext) {
    run_case_reload_elsewhere(false, cx);
}

fn run_case_reload_at_place(quick: bool, cx: &mut gpui::TestAppContext) {
    // Both first and last lines change in one reload, while the 48-byte
    // surrounding context around `at` stays recognizable in the reloaded note.
    let mid_before = "context before the paste point in the middle: alpha ";
    let mid_after = "beta gamma :context after the paste point in the middle\n";
    let initial = format!("first line here\n{mid_before}{mid_after}last line here\n");
    let at = initial.find("beta gamma").unwrap();
    let (temp, root, reader, visual, input) = open_note(&initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(at..at, cx));
    let routed = route_file(&root, "note.md", &initial, at..at, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    let reloaded = format!("CHANGED FIRST\n{mid_before}{mid_after}CHANGED LAST\n");
    visual.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.set_value(reloaded, w, cx);
        });
    });
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert!(
        text.contains("alpha [[clip.txt]]beta gamma"),
        "quick={quick}: reload around place lost link: {text:?}"
    );
}

#[gpui::test]
fn matrix_06_reload_at_place_quick(cx: &mut gpui::TestAppContext) {
    run_case_reload_at_place(true, cx);
}
#[gpui::test]
fn matrix_06_reload_at_place_async(cx: &mut gpui::TestAppContext) {
    run_case_reload_at_place(false, cx);
}

fn run_case_two_files_first_ends_first(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let f1 = temp.path().join("one.txt");
    let f2 = temp.path().join("two.txt");
    std::fs::write(&f1, b"12345").unwrap();
    std::fs::write(&f2, b"12345").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let r1 = route_file(&root, "note.md", initial, 6..6, &f1, Some(1));
    let r2 = route_file(&root, "note.md", initial, 6..6, &f2, Some(1));
    let tx1 = start_file_paste(quick, r1, &reader, &input, visual);
    finish_paste(tx1, visual);
    let tx2 = start_file_paste(quick, r2, &reader, &input, visual);
    finish_paste(tx2, visual);
    // Both follow-ups are now in flight at offset 6; let f1 finish first, then f2.
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha [[one.txt]][[two.txt]]beta gamma",
        "quick={quick}"
    );
}

#[gpui::test]
fn matrix_07_two_files_first_ends_first_quick(cx: &mut gpui::TestAppContext) {
    run_case_two_files_first_ends_first(true, cx);
}
#[gpui::test]
fn matrix_07_two_files_first_ends_first_async(cx: &mut gpui::TestAppContext) {
    run_case_two_files_first_ends_first(false, cx);
}

fn run_case_two_files_second_ends_first(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let f1 = temp.path().join("one.txt");
    let f2 = temp.path().join("two.txt");
    std::fs::write(&f1, b"12345").unwrap();
    std::fs::write(&f2, b"2").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    // f1 asks for confirmation (`ask_above: Some(1)`), so f2 finishes BEFORE f1!
    let r1 = route_file(&root, "note.md", initial, 6..6, &f1, Some(1));
    let r2 = route_file(&root, "note.md", initial, 6..6, &f2, None);
    let tx1 = start_file_paste(quick, r1, &reader, &input, visual);
    finish_paste(tx1, visual);
    let tx2 = start_file_paste(quick, r2, &reader, &input, visual);
    finish_paste(tx2, visual);
    // Now answer "Copy into Vault" on f1's prompt!
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha [[one.txt]][[two.txt]]beta gamma",
        "quick={quick}: paste order must survive reversed completion"
    );
}

#[gpui::test]
fn matrix_08_two_files_second_ends_first_quick(cx: &mut gpui::TestAppContext) {
    run_case_two_files_second_ends_first(true, cx);
}
#[gpui::test]
fn matrix_08_two_files_second_ends_first_async(cx: &mut gpui::TestAppContext) {
    run_case_two_files_second_ends_first(false, cx);
}

fn run_case_reload_during_two_copies(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let f1 = temp.path().join("one.txt");
    let f2 = temp.path().join("two.txt");
    std::fs::write(&f1, b"12345").unwrap();
    std::fs::write(&f2, b"12345").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let r1 = route_file(&root, "note.md", initial, 6..6, &f1, Some(1));
    let r2 = route_file(&root, "note.md", initial, 6..6, &f2, Some(1));
    let tx1 = start_file_paste(quick, r1, &reader, &input, visual);
    finish_paste(tx1, visual);
    let tx2 = start_file_paste(quick, r2, &reader, &input, visual);
    finish_paste(tx2, visual);
    visual.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.set_value("alpha beta gamma\n\nTail.\n", w, cx);
        });
    });
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    let p1 = text
        .find("[[one.txt]]")
        .unwrap_or_else(|| panic!("quick={quick}: reload during two copies lost one: {text:?}"));
    let p2 = text
        .find("[[two.txt]]")
        .unwrap_or_else(|| panic!("quick={quick}: reload during two copies lost two: {text:?}"));
    let after = text.find("beta gamma").unwrap();
    assert!(
        text.starts_with("alpha ") && p1 >= "alpha ".len() && p1 < p2 && p2 < after,
        "quick={quick}: reload during two copies wrong order/place: {text:?}"
    );
}

#[gpui::test]
fn matrix_09_reload_during_two_copies_quick(cx: &mut gpui::TestAppContext) {
    run_case_reload_during_two_copies(true, cx);
}
#[gpui::test]
fn matrix_09_reload_during_two_copies_async(cx: &mut gpui::TestAppContext) {
    run_case_reload_during_two_copies(false, cx);
}

fn run_case_paste_over_selection_and_undo_during_copy(
    quick: bool,
    undo: bool,
    cx: &mut gpui::TestAppContext,
) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..10, cx)); // "beta"
    let routed = route_file(&root, "note.md", initial, 6..10, &file, undo.then_some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    if undo {
        fg_undo(visual);
        visual.simulate_prompt_answer("Copy into Vault");
        visual.run_until_parked();
    }
    let text = input.read_with(visual, |s, _| s.value().to_string());
    if undo {
        assert_eq!(
            text, "alpha beta[[clip.txt]] gamma",
            "quick={quick}: undo of paste over selection must put link after restored beta"
        );
    } else {
        assert_eq!(text, "alpha [[clip.txt]] gamma", "quick={quick}");
    }
}

#[gpui::test]
fn matrix_10_paste_over_selection_quick(cx: &mut gpui::TestAppContext) {
    run_case_paste_over_selection_and_undo_during_copy(true, false, cx);
}
#[gpui::test]
fn matrix_10_paste_over_selection_async(cx: &mut gpui::TestAppContext) {
    run_case_paste_over_selection_and_undo_during_copy(false, false, cx);
}
#[gpui::test]
fn matrix_11_undo_during_copy_quick(cx: &mut gpui::TestAppContext) {
    run_case_paste_over_selection_and_undo_during_copy(true, true, cx);
}
#[gpui::test]
fn matrix_11_undo_during_copy_async(cx: &mut gpui::TestAppContext) {
    run_case_paste_over_selection_and_undo_during_copy(false, true, cx);
}

fn run_case_place_deleted_by_user(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let routed = route_file(&root, "note.md", initial, 6..6, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    input.update(visual, |s, cx| s.set_selected_range(4..8, cx));
    fg_backspace(&input, visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(text, "alphta gamma", "quick={quick}");
    assert!(visual.debug_bounds("reader-error-toast").is_some());
}

#[gpui::test]
fn matrix_12_place_deleted_by_user_quick(cx: &mut gpui::TestAppContext) {
    run_case_place_deleted_by_user(true, cx);
}
#[gpui::test]
fn matrix_12_place_deleted_by_user_async(cx: &mut gpui::TestAppContext) {
    run_case_place_deleted_by_user(false, cx);
}

fn run_case_two_carets(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "first line here\nsecond line here";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| {
        s.set_selected_range(initial.len()..initial.len(), cx);
        s.add_selection(5..5, cx);
    });
    let routed = route_file(
        &root,
        "note.md",
        initial,
        initial.len()..initial.len(),
        &file,
        None,
    );
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "first line here\nsecond line here[[clip.txt]]",
        "quick={quick}: two carets must land at active caret (line 2)"
    );
}

#[gpui::test]
fn matrix_13_two_carets_quick(cx: &mut gpui::TestAppContext) {
    run_case_two_carets(true, cx);
}
#[gpui::test]
fn matrix_13_two_carets_async(cx: &mut gpui::TestAppContext) {
    run_case_two_carets(false, cx);
}

fn run_case_block_rewrite_around_place(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "| a | b |\n| --- | --- |\n| one | two |\n";
    let at = initial.find("two").unwrap();
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(at..at, cx));
    let routed = route_file(&root, "note.md", initial, at..at, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    // Whole table rewritten in one edit (padding changed around `| one | two |`).
    visual.update(|w, cx| {
        input.update(cx, |s, cx| {
            assert!(s.replace_source_range(
                0..initial.len(),
                "| a   | b   |\n| --- | --- |\n| one | two |\n",
                w,
                cx,
            ));
        });
    });
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    // Post-read block rewrite matches ef0ecc208 (caret fallback at end of table).
    assert_eq!(
        text, "| a   | b   |\n| --- | --- |\n| one | two |\n[[clip.txt]]",
        "quick={quick}: post-read whole block rewrite matches ef0ecc208"
    );
}

#[gpui::test]
fn matrix_14_block_rewrite_around_place_quick(cx: &mut gpui::TestAppContext) {
    run_case_block_rewrite_around_place(true, cx);
}
#[gpui::test]
fn matrix_14_block_rewrite_around_place_async(cx: &mut gpui::TestAppContext) {
    run_case_block_rewrite_around_place(false, cx);
}

fn run_case_titled_link_type_after(quick: bool, cx: &mut gpui::TestAppContext) {
    // Local loopback HTTP server returning `<title>Demo Page</title>` so the
    // real FollowUp::Title fetch completes deterministically with no internet.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/page");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_srv = stop.clone();
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !stop_srv.load(std::sync::atomic::Ordering::Acquire)
            && std::time::Instant::now() < deadline
        {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let body = "<html><head><title>Demo Page</title></head><body>ok</body></html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let (_temp, _root, reader, visual, input) = open_note("Hi", cx);
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let follow_up = note_paste::router::FollowUp::Title {
        url: url.clone(),
        anchor: note_paste::anchor::Anchor::at("Hi", 2),
    };
    let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
    let tx = if quick {
        let provider = MatrixProvider::quick(outbox, Ok(Some(url.clone())), Some(follow_up));
        input.update(visual, |s, cx| {
            s.set_exact_clipboard_provider(Some(provider), cx)
        });
        visual.update(|w, cx| w.dispatch_action(Box::new(Paste), cx));
        None
    } else {
        let (provider, tx) = MatrixProvider::delayed(outbox, Some(follow_up));
        input.update(visual, |s, cx| {
            s.set_exact_clipboard_provider(Some(provider), cx)
        });
        visual.update(|w, cx| w.dispatch_action(Box::new(Paste), cx));
        Some(tx)
    };
    fg_type(" X", &input, visual);
    if let Some(tx) = tx {
        let _ = tx.send(Ok(Some(url.clone())));
    }
    visual.run_until_parked();
    stop.store(true, std::sync::atomic::Ordering::Release);
    let _ = server.join();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert!(
        text == format!("Hi[Demo Page]({url}) X"),
        "quick={quick}: titled link paste + typing expected [Demo Page]({url}) before ' X', got: {text:?}"
    );
}

#[gpui::test]
fn matrix_15_titled_link_type_after_quick(cx: &mut gpui::TestAppContext) {
    run_case_titled_link_type_after(true, cx);
}
#[gpui::test]
fn matrix_15_titled_link_type_after_async(cx: &mut gpui::TestAppContext) {
    run_case_titled_link_type_after(false, cx);
}

// --- Round 5: async edits DURING the copy (rows 01-03) and Undo/Redo rules ---

#[gpui::test]
fn r5_async_during_copy_01_type_after(cx: &mut gpui::TestAppContext) {
    let initial = "Hi\nnext line";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let routed = route_file(&root, "note.md", initial, 2..2, &file, Some(1));
    let tx = start_file_paste(false, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    // Edit DURING the copy (after clipboard read finished, before copy completes).
    fg_type("X", &input, visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(text, "Hi[[clip.txt]]X\nnext line");
}

#[gpui::test]
fn r5_async_during_copy_02_type_before(cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let routed = route_file(&root, "note.md", initial, 6..6, &file, Some(1));
    let tx = start_file_paste(false, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    input.update(visual, |s, cx| s.set_selected_range(0..0, cx));
    fg_type("HEAD ", &input, visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(text, "HEAD alpha [[clip.txt]]beta");
}

#[gpui::test]
fn r5_async_during_copy_03_backspace_and_type(cx: &mut gpui::TestAppContext) {
    let initial = "Meeting notes for today ";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| {
        s.set_selected_range(initial.len()..initial.len(), cx)
    });
    let routed = route_file(
        &root,
        "note.md",
        initial,
        initial.len()..initial.len(),
        &file,
        Some(1),
    );
    let tx = start_file_paste(false, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    fg_backspace(&input, visual);
    fg_type("X", &input, visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(text, "Meeting notes for today[[clip.txt]]X");
}

fn run_r5_delete_after_place_then_undo(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let routed = route_file(&root, "note.md", initial, 6..6, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    // Delete `beta ` right after the place, then Undo during the copy.
    input.update(visual, |s, cx| s.set_selected_range(6..11, cx));
    fg_backspace(&input, visual);
    fg_undo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha [[clip.txt]]beta gamma",
        "quick={quick}: undo of deletion after place must keep link before restored text"
    );
}

#[gpui::test]
fn r5_01_delete_after_place_then_undo_quick(cx: &mut gpui::TestAppContext) {
    run_r5_delete_after_place_then_undo(true, cx);
}
#[gpui::test]
fn r5_01_delete_after_place_then_undo_async(cx: &mut gpui::TestAppContext) {
    run_r5_delete_after_place_then_undo(false, cx);
}

fn run_r5_delete_line_at_caret_then_undo(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "first\nsecond\n";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let routed = route_file(&root, "note.md", initial, 6..6, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    // Delete line 2 (`second\n`), then Undo during the copy.
    input.update(visual, |s, cx| s.set_selected_range(6..initial.len(), cx));
    fg_backspace(&input, visual);
    fg_undo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "first\n[[clip.txt]]second\n",
        "quick={quick}: link must stay before restored line 2"
    );
}

#[gpui::test]
fn r5_02_delete_line_at_caret_then_undo_quick(cx: &mut gpui::TestAppContext) {
    run_r5_delete_line_at_caret_then_undo(true, cx);
}
#[gpui::test]
fn r5_02_delete_line_at_caret_then_undo_async(cx: &mut gpui::TestAppContext) {
    run_r5_delete_line_at_caret_then_undo(false, cx);
}

fn run_r5_two_files_first_in_undo_redo_second_in(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let f1 = temp.path().join("one.txt");
    let f2 = temp.path().join("two.txt");
    std::fs::write(&f1, b"12345").unwrap();
    std::fs::write(&f2, b"12345").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let r1 = route_file(&root, "note.md", initial, 6..6, &f1, Some(1));
    let r2 = route_file(&root, "note.md", initial, 6..6, &f2, Some(1));
    let tx1 = start_file_paste(quick, r1, &reader, &input, visual);
    finish_paste(tx1, visual);
    let tx2 = start_file_paste(quick, r2, &reader, &input, visual);
    finish_paste(tx2, visual);
    // First link in -> Undo -> Redo -> second link in.
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    fg_undo(visual);
    fg_redo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha [[one.txt]][[two.txt]]beta gamma",
        "quick={quick}: Undo+Redo of first link must keep [[one.txt]][[two.txt]] order"
    );
}

#[gpui::test]
fn r5_03_two_files_first_in_undo_redo_second_in_quick(cx: &mut gpui::TestAppContext) {
    run_r5_two_files_first_in_undo_redo_second_in(true, cx);
}
#[gpui::test]
fn r5_03_two_files_first_in_undo_redo_second_in_async(cx: &mut gpui::TestAppContext) {
    run_r5_two_files_first_in_undo_redo_second_in(false, cx);
}

fn run_r5_two_files_first_in_undo_second_in_redo(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let f1 = temp.path().join("one.txt");
    let f2 = temp.path().join("two.txt");
    std::fs::write(&f1, b"12345").unwrap();
    std::fs::write(&f2, b"12345").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let r1 = route_file(&root, "note.md", initial, 6..6, &f1, Some(1));
    let r2 = route_file(&root, "note.md", initial, 6..6, &f2, Some(1));
    let tx1 = start_file_paste(quick, r1, &reader, &input, visual);
    finish_paste(tx1, visual);
    let tx2 = start_file_paste(quick, r2, &reader, &input, visual);
    finish_paste(tx2, visual);
    // First link in -> Undo -> second link in -> Redo (redo stack was cleared by second insert).
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    fg_undo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    fg_redo(visual);
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha [[two.txt]]beta gamma",
        "quick={quick}: Undo then second link then Redo must not lose or double text"
    );
}

#[gpui::test]
fn r5_04_two_files_first_in_undo_second_in_redo_quick(cx: &mut gpui::TestAppContext) {
    run_r5_two_files_first_in_undo_second_in_redo(true, cx);
}
#[gpui::test]
fn r5_04_two_files_first_in_undo_second_in_redo_async(cx: &mut gpui::TestAppContext) {
    run_r5_two_files_first_in_undo_second_in_redo(false, cx);
}

fn run_r5_undo_redo_several_times_and_merged_typing(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let routed = route_file(&root, "note.md", initial, 6..6, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    // Merged typing burst at offset 6, then Undo/Redo several times.
    fg_type("a", &input, visual);
    fg_type("b", &input, visual);
    fg_type("c", &input, visual);
    fg_undo(visual);
    fg_redo(visual);
    fg_undo(visual);
    fg_redo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    // Post-read merged typing + Undo/Redo matches ef0ecc208.
    assert_eq!(text, "alpha abc[[clip.txt]]beta", "quick={quick}");
}

#[gpui::test]
fn r5_05_undo_redo_several_times_and_merged_typing_quick(cx: &mut gpui::TestAppContext) {
    run_r5_undo_redo_several_times_and_merged_typing(true, cx);
}
#[gpui::test]
fn r5_05_undo_redo_several_times_and_merged_typing_async(cx: &mut gpui::TestAppContext) {
    run_r5_undo_redo_several_times_and_merged_typing(false, cx);
}

fn run_r5_delete_across_place_then_undo_revives(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let routed = route_file(&root, "note.md", initial, 6..6, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    // Delete across offset 6 (`ha b`), marking the place Deleted, then Undo to revive it.
    input.update(visual, |s, cx| s.set_selected_range(4..8, cx));
    fg_backspace(&input, visual);
    fg_undo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha [[clip.txt]]beta gamma",
        "quick={quick}: Undo must revive a user-deleted place while its copy runs"
    );
}

#[gpui::test]
fn r5_06_delete_across_place_then_undo_revives_quick(cx: &mut gpui::TestAppContext) {
    run_r5_delete_across_place_then_undo_revives(true, cx);
}
#[gpui::test]
fn r5_06_delete_across_place_then_undo_revives_async(cx: &mut gpui::TestAppContext) {
    run_r5_delete_across_place_then_undo_revives(false, cx);
}

fn run_r5_two_carets_delete_and_undo(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "first\nsecond\n";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| {
        s.set_selected_range(6..6, cx);
        s.add_selection(0..0, cx);
    });
    let routed = route_file(&root, "note.md", initial, 6..6, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    input.update(visual, |s, cx| s.set_selected_range(6..initial.len(), cx));
    fg_backspace(&input, visual);
    fg_undo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "first\n[[clip.txt]]second\n",
        "quick={quick}: two carets delete+undo must keep link at active caret before line 2"
    );
}

#[gpui::test]
fn r5_07_two_carets_delete_and_undo_quick(cx: &mut gpui::TestAppContext) {
    run_r5_two_carets_delete_and_undo(true, cx);
}
#[gpui::test]
fn r5_07_two_carets_delete_and_undo_async(cx: &mut gpui::TestAppContext) {
    run_r5_two_carets_delete_and_undo(false, cx);
}

// --- Round 6: three sequences from PR #4536 comment #143631 + Undo/Redo during read ---

fn run_r6_type_before_paste_undo_redo(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    fg_type("see ", &input, visual);
    let after_type = input.read_with(visual, |s, _| s.value().to_string());
    let routed = route_file(&root, "note.md", &after_type, 10..10, &file, Some(1));
    let tx = start_file_paste(quick, routed, &reader, &input, visual);
    finish_paste(tx, visual);
    fg_undo(visual);
    fg_redo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha see [[clip.txt]]beta gamma",
        "quick={quick}: Undo+Redo of text typed before paste must keep link after 'see '"
    );
}

#[gpui::test]
fn r6_01_type_before_paste_undo_redo_quick(cx: &mut gpui::TestAppContext) {
    run_r6_type_before_paste_undo_redo(true, cx);
}
#[gpui::test]
fn r6_01_type_before_paste_undo_redo_async(cx: &mut gpui::TestAppContext) {
    run_r6_type_before_paste_undo_redo(false, cx);
}

fn run_r6_reading_mode_and_back_undo(quick: bool, cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma\nlast line here";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let fa = temp.path().join("a.txt");
    let fb = temp.path().join("b.txt");
    std::fs::write(&fa, b"12345").unwrap();
    std::fs::write(&fb, b"12345").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    let ra = route_file(&root, "note.md", initial, 6..6, &fa, Some(1));
    let txa = start_file_paste(quick, ra, &reader, &input, visual);
    finish_paste(txa, visual);
    input.update(visual, |s, cx| s.set_selected_range(0..0, cx));
    fg_type("X", &input, visual);
    // Switch to reading mode while copy runs, let it end, then switch back to edit.
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual.run_until_parked();
    let input2 = visual.update(|_, cx| reader.source_input(cx).unwrap());
    let text2 = input2.read_with(visual, |s, _| s.value().to_string());
    let at_b = text2.find("line here").unwrap();
    input2.update(visual, |s, cx| s.set_selected_range(at_b..at_b, cx));
    let rb = route_file(&root, "note.md", &text2, at_b..at_b, &fb, Some(1));
    let txb = start_file_paste(quick, rb, &reader, &input2, visual);
    finish_paste(txb, visual);
    fg_undo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let final_text = input2.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        final_text, "alpha beta gamma\nlast [[b.txt]]line here",
        "quick={quick}: Undo after reading mode roundtrip must not jump b.txt to a.txt's spot"
    );
}

#[gpui::test]
fn r6_02_reading_mode_and_back_undo_quick(cx: &mut gpui::TestAppContext) {
    run_r6_reading_mode_and_back_undo(true, cx);
}
#[gpui::test]
fn r6_02_reading_mode_and_back_undo_async(cx: &mut gpui::TestAppContext) {
    run_r6_reading_mode_and_back_undo(false, cx);
}

#[gpui::test]
fn r6_03_paste_during_composition_then_undo_quick(cx: &mut gpui::TestAppContext) {
    let initial = "alpha beta gamma";
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let file = temp.path().join("clip.txt");
    std::fs::write(&file, b"hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    visual.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "ни", None, w, cx);
        });
    });
    let during_ime = input.read_with(visual, |s, _| s.value().to_string());
    let sel = input.read_with(visual, |s, _| s.selected_range());
    let routed = route_file(&root, "note.md", &during_ime, sel, &file, Some(1));
    let _ = start_file_paste(true, routed, &reader, &input, visual);
    visual.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.replace_text_in_range(None, "них", w, cx);
        });
    });
    fg_undo(visual);
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha [[clip.txt]]beta gamma",
        "quick=true: Undo of composition after paste must keep link at alpha |beta gamma"
    );
}

#[gpui::test]
fn r6_04_undo_redo_during_async_read_moves_pending_target(cx: &mut gpui::TestAppContext) {
    let (_temp, _root, reader, visual, input) = open_note("alpha beta", cx);
    // Type "HEAD " at start, then move to after "alpha " and start async text paste.
    input.update(visual, |s, cx| s.set_selected_range(0..0, cx));
    fg_type("HEAD ", &input, visual);
    input.update(visual, |s, cx| s.set_selected_range(11..11, cx)); // "HEAD alpha |beta"
    let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
    let (provider, tx) = MatrixProvider::delayed(outbox, None);
    input.update(visual, |s, cx| {
        s.set_exact_clipboard_provider(Some(provider), cx)
    });
    visual.update(|w, cx| w.dispatch_action(Box::new(Paste), cx));
    // Undo "HEAD " during the read (moves target from 11 to 6), then finish read.
    fg_undo(visual);
    let _ = tx.send(Ok(Some("PASTED".into())));
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha PASTEDbeta",
        "Undo during async read must shift pending paste target cleanly"
    );
}

// --- Round 7: Undo+Redo at a pending place during async read cancels ---

fn run_r7_undo_redo_at_pending_place_during_read_cancels(
    live_preview: bool,
    cx: &mut gpui::TestAppContext,
) {
    let (_temp, _root, reader, visual, input) = open_note("alpha beta gamma", cx);
    if live_preview {
        visual.update(|w, cx| reader.toggle_live_preview(w, cx));
        visual.run_until_parked();
        assert!(visual.update(|_, cx| reader.live_preview_shown(cx)));
    }
    input.update(visual, |s, cx| s.set_selected_range(6..6, cx));
    fg_type("see ", &input, visual);
    let outbox = visual.update(|_, cx| reader.source_paste_outbox(cx));
    let (provider, tx) = MatrixProvider::delayed(outbox, None);
    input.update(visual, |s, cx| {
        s.set_exact_clipboard_provider(Some(provider), cx)
    });
    visual.update(|w, cx| w.dispatch_action(Box::new(Paste), cx));
    // Undo and Redo `see ` while the background clipboard read is still in flight.
    fg_undo(visual);
    fg_redo(visual);
    let _ = tx.send(Ok(Some("PP ".into())));
    visual.run_until_parked();
    let text = input.read_with(visual, |s, _| s.value().to_string());
    assert_eq!(
        text, "alpha see beta gamma",
        "live_preview={live_preview}: Undo+Redo at pending place during read must cancel paste"
    );
    assert!(
        visual.debug_bounds("reader-error-toast").is_some(),
        "live_preview={live_preview}: cancelled paste must show error toast"
    );
}

#[gpui::test]
fn r7_01_undo_redo_at_pending_place_during_read_cancels_source(cx: &mut gpui::TestAppContext) {
    run_r7_undo_redo_at_pending_place_during_read_cancels(false, cx);
}

#[gpui::test]
fn r7_02_undo_redo_at_pending_place_during_read_cancels_live_preview(
    cx: &mut gpui::TestAppContext,
) {
    run_r7_undo_redo_at_pending_place_during_read_cancels(true, cx);
}

/// The prompt keeps the actual copy pending while we drive the editor.
fn hold_copy(
    name: &str,
    root: &Path,
    reader: &ClipboardReader,
    input: &gpui::Entity<EditorState>,
    visual: &mut gpui::VisualTestContext,
) -> note_paste::anchor::Anchor {
    let file = root.parent().unwrap().join(name);
    std::fs::write(&file, b"hello").unwrap();
    let (source, sel) = input.read_with(visual, |s, _| (s.value(), s.selected_range()));
    let anchor = note_paste::anchor::Anchor::at(&source, sel.start);
    let routed = route_file(root, "note.md", &source, sel, &file, Some(1));
    let pending = start_file_paste(true, routed, reader, input, visual);
    finish_paste(pending, visual);
    anchor
}

fn finish_copy(input: &gpui::Entity<EditorState>, visual: &mut gpui::VisualTestContext) -> String {
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    input.read_with(visual, |s, _| s.value().to_string())
}

/// The untracked path on main, including the caret fallback and line fitting.
fn original_result(
    source: &str,
    cursor: usize,
    anchor: &note_paste::anchor::Anchor,
    link: &str,
) -> String {
    let mut text = source.to_owned();
    let found = anchor.locate(source);
    let at = found.unwrap_or(cursor);
    let block = found.is_some() && anchor.typed_at(source, at);
    text.insert_str(at, &note_paste::context::fit(link, block, source, at..at));
    text
}

#[gpui::test]
fn reload_repeated_lines_uses_original_search(cx: &mut gpui::TestAppContext) {
    let (_temp, root, reader, visual, input) = open_note("Hi\nlast", cx);
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let anchor = hold_copy("clip.txt", &root, &reader, &input, visual);
    let reloaded = "Hi\nHi\nlast";
    visual.update(|w, cx| {
        input.update(cx, |s, cx| s.set_value(reloaded, w, cx));
    });
    assert_eq!(anchor.locate(reloaded), Some(5));
    let expected = original_result(reloaded, 0, &anchor, "[[clip.txt]]");
    assert_eq!(finish_copy(&input, visual), expected);
}

#[gpui::test]
fn reading_round_trip_during_copy_uses_original_search(cx: &mut gpui::TestAppContext) {
    let (_temp, root, reader, visual, input) = open_note("Hi\nlast", cx);
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let anchor = hold_copy("clip.txt", &root, &reader, &input, visual);
    for _ in 0..2 {
        visual.update(|w, cx| reader.toggle_source(w, cx));
        visual.run_until_parked();
    }
    let reopened = visual.update(|_, cx| reader.source_input(cx).unwrap());
    assert_ne!(input.entity_id(), reopened.entity_id());
    reopened.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    fg_type("X", &reopened, visual);
    let expected = original_result("HiX\nlast", 3, &anchor, "[[clip.txt]]");
    assert_eq!(finish_copy(&reopened, visual), expected);
}

#[gpui::test]
fn composition_started_during_copy_uses_original_search(cx: &mut gpui::TestAppContext) {
    let (_temp, root, reader, visual, input) = open_note("Hi\nlast", cx);
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let anchor = hold_copy("clip.txt", &root, &reader, &input, visual);
    visual.update(|w, cx| {
        input.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "ni", None, w, cx)
        });
    });
    fg_type("你", &input, visual);
    let expected = original_result("Hi你\nlast", 5, &anchor, "[[clip.txt]]");
    assert_eq!(finish_copy(&input, visual), expected);
}

#[gpui::test]
fn backspace_replaying_autoformat_uses_original_search(cx: &mut gpui::TestAppContext) {
    let (_temp, root, reader, visual, input) = open_note("x \nlast", cx);
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let anchor = hold_copy("clip.txt", &root, &reader, &input, visual);
    fg_type("(", &input, visual);
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "x ()\nlast"
    );
    fg_backspace(&input, visual);
    let expected = original_result("x (\nlast", 3, &anchor, "[[clip.txt]]");
    assert_eq!(finish_copy(&input, visual), expected);
}

/// Model the place as a separator between two strings. Undo and Redo are
/// performed by the real editor. After either one only the original search
/// decides the result, even if further ordinary edits follow.
#[gpui::test]
fn generated_copy_edits_and_history(cx: &mut gpui::TestAppContext) {
    let initial = "abcDEF";
    let (_temp, root, reader, visual, input) = open_note(initial, cx);
    for seed in 1..=24u32 {
        visual.update(|w, cx| {
            input.update(cx, |s, cx| {
                s.set_value(initial, w, cx);
                s.set_selected_range(3..3, cx);
            });
        });
        let name = format!("case{seed}.txt");
        let link = format!("[[{name}]]");
        let anchor = hold_copy(&name, &root, &reader, &input, visual);
        let mut left = "abc".to_string();
        let mut right = "DEF".to_string();
        let mut random = seed;
        for _ in 0..10 {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            let at = left.len();
            let (range, typed) = match random >> 30 {
                0 => {
                    left.insert(0, 'j');
                    (0..0, "j")
                }
                1 if !left.is_empty() => {
                    left.pop();
                    (at - 1..at, "")
                }
                2 if !right.is_empty() => {
                    right.remove(0);
                    (at..at + 1, "")
                }
                _ => {
                    right.insert(0, 'k');
                    (at..at, "k")
                }
            };
            input.update(visual, |s, cx| s.set_selected_range(range, cx));
            if typed.is_empty() {
                fg_backspace(&input, visual);
            } else {
                fg_type(typed, &input, visual);
            }
        }
        let current = input.read_with(visual, |s, _| s.value().to_string());
        assert_eq!(current, format!("{left}{right}"), "seed {seed}");
        let expected = if seed % 3 == 0 {
            format!("{left}{link}{right}")
        } else {
            fg_undo(visual);
            assert_ne!(
                input.read_with(visual, |s, _| s.value().to_string()),
                current
            );
            if seed % 3 == 1 {
                fg_redo(visual);
                assert_eq!(
                    input.read_with(visual, |s, _| s.value().to_string()),
                    current
                );
            }
            fg_type("z", &input, visual);
            input.read_with(visual, |s, _| {
                original_result(&s.value(), s.cursor(), &anchor, &link)
            })
        };
        assert_eq!(finish_copy(&input, visual), expected, "seed {seed}");
    }
}
