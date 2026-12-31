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
        // Edit is AFTER the quick read: matches ef0ecc208 (caret fallback puts link after X).
        assert_eq!(text, "HiX[[clip.txt]]\nnext line", "quick=true");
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
        // Edit is AFTER the quick read: matches ef0ecc208.
        assert_eq!(text, "Meeting notes for todayX[[clip.txt]]", "quick=true");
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
        // Edit is AFTER the quick read: matches ef0ecc208.
        assert_eq!(
            text, "HiX![[Pasted image 20261229120000.png]]\nnext line",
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
    // Post-read order matches ef0ecc208 (main itself reverses when second finishes first).
    assert_eq!(
        text, "alpha [[two.txt]][[one.txt]]beta gamma",
        "quick={quick}: post-read order matches ef0ecc208"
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
    // Post-read deletion matches ef0ecc208 (caret fallback inserts at caret).
    assert_eq!(
        text, "alph[[clip.txt]]ta gamma",
        "quick={quick}: post-read deletion matches ef0ecc208"
    );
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
    // Edit is AFTER the read (during the copy): matches ef0ecc208.
    assert_eq!(text, "HiX[[clip.txt]]\nnext line");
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
    // Edit is AFTER the read (during the copy): matches ef0ecc208.
    assert_eq!(text, "Meeting notes for todayX[[clip.txt]]");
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

// --- Round 8 (#4542): exact CopyPlace tracking for unambiguous edits ---

fn start_pending_paste(
    reader: &ClipboardReader,
    input: &gpui::Entity<EditorState>,
    track: bool,
    visual: &mut gpui::VisualTestContext,
) -> harness::PendingPaste {
    // Populate `last_exact_paste_active_range` at the current caret via a no-op
    // quick exact paste, matching what a real file/image paste does before
    // `run_follow_up` creates `CopyPlace`.
    let outbox = note_paste::PasteOutbox::default();
    let provider = MatrixProvider::quick(outbox, Ok(None), None);
    input.update(visual, |s, cx| {
        s.set_exact_clipboard_provider(Some(provider), cx)
    });
    visual.update(|w, cx| w.dispatch_action(Box::new(Paste), cx));
    visual.run_until_parked();
    visual.update(|_, cx| reader.begin_pending_paste(input.clone(), track, cx))
}

#[gpui::test]
fn r8_01_row1_type_after_paste_red_on_main_green_after_fix(cx: &mut gpui::TestAppContext) {
    // Baseline (`main`, place = None): typing `X` after paste at `Hi` with a
    // newline after it lands the link AFTER `X` (RED on `main`).
    let (_temp_m, _root_m, reader_m, visual_m, input_m) = open_note("Hi\nNext", cx);
    input_m.update(visual_m, |s, cx| s.set_selected_range(2..2, cx));
    let pending_m = start_pending_paste(&reader_m, &input_m, true, visual_m);
    fg_type("X", &input_m, visual_m);
    visual_m.run_until_parked();
    assert!(visual_m.update(|w, cx| pending_m.insert_as_main("[[clip.txt]]", false, false, w, cx)));
    assert_eq!(
        input_m.read_with(visual_m, |s, _| s.value().to_string()),
        "HiX[[clip.txt]]\nNext"
    );

    // Fix (real `start_file_paste` -> `paste_jobs::insert_at_anchor`): lands BEFORE `X`.
    let (temp, root, reader, visual, input) = open_note("Hi\nNext", cx);
    let src = temp.path().join("clip.txt");
    std::fs::write(&src, "hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let routed = route_file(&root, "note.md", "Hi\nNext", 2..2, &src, None);
    start_file_paste(true, routed, &reader, &input, visual);
    fg_type("X", &input, visual);
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "Hi[[clip.txt]]X\nNext"
    );
}

#[gpui::test]
fn r8_02_row2_backspace_then_type_red_on_main_green_after_fix(cx: &mut gpui::TestAppContext) {
    let initial = "This is a longer line.";
    let end = initial.len();

    // Baseline (`main`): Backspace + type `X` lands link AFTER `X` (RED on `main`).
    let (_temp_m, _root_m, reader_m, visual_m, input_m) = open_note(initial, cx);
    input_m.update(visual_m, |s, cx| s.set_selected_range(end..end, cx));
    let pending_m = start_pending_paste(&reader_m, &input_m, true, visual_m);
    fg_backspace(&input_m, visual_m);
    fg_type("X", &input_m, visual_m);
    visual_m.run_until_parked();
    assert!(visual_m.update(|w, cx| pending_m.insert_as_main("[[clip.txt]]", false, false, w, cx)));
    assert_eq!(
        input_m.read_with(visual_m, |s, _| s.value().to_string()),
        "This is a longer lineX[[clip.txt]]"
    );

    // Fix (real `start_file_paste`): lands BEFORE `X`.
    let (temp, root, reader, visual, input) = open_note(initial, cx);
    let src = temp.path().join("clip.txt");
    std::fs::write(&src, "hello").unwrap();
    input.update(visual, |s, cx| s.set_selected_range(end..end, cx));
    let routed = route_file(&root, "note.md", initial, end..end, &src, None);
    start_file_paste(true, routed, &reader, &input, visual);
    fg_backspace(&input, visual);
    fg_type("X", &input, visual);
    visual.run_until_parked();
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "This is a longer line[[clip.txt]]X"
    );

    // Duplicate sentence: single-char Backspace + type `X` stays on the first line.
    let dup = "Same sentence here.\nSame sentence here.";
    let (temp2, root2, reader2, visual2, input2) = open_note(dup, cx);
    let src2 = temp2.path().join("clip.txt");
    std::fs::write(&src2, "hello").unwrap();
    input2.update(visual2, |s, cx| s.set_selected_range(19..19, cx));
    let routed2 = route_file(&root2, "note.md", dup, 19..19, &src2, None);
    start_file_paste(true, routed2, &reader2, &input2, visual2);
    fg_backspace(&input2, visual2);
    fg_type("X", &input2, visual2);
    visual2.run_until_parked();
    assert_eq!(
        input2.read_with(visual2, |s, _| s.value().to_string()),
        "Same sentence here[[clip.txt]]X\nSame sentence here."
    );
}

#[gpui::test]
fn r8_03_row3_two_files_out_of_order_red_on_main_green_after_fix(cx: &mut gpui::TestAppContext) {
    // Baseline (`main`): second copy finishing first reverses paste order (RED on `main`).
    let (_temp_m, _root_m, reader_m, visual_m, input_m) = open_note("Hi\nNext", cx);
    input_m.update(visual_m, |s, cx| s.set_selected_range(2..2, cx));
    let p1_m = start_pending_paste(&reader_m, &input_m, true, visual_m);
    let p2_m = start_pending_paste(&reader_m, &input_m, true, visual_m);
    assert!(visual_m.update(|w, cx| p2_m.insert_as_main("[[2.txt]]", false, false, w, cx)));
    visual_m.run_until_parked();
    assert!(visual_m.update(|w, cx| p1_m.insert_as_main("[[1.txt]]", false, false, w, cx)));
    assert_eq!(
        input_m.read_with(visual_m, |s, _| s.value().to_string()),
        "Hi[[2.txt]][[1.txt]]\nNext"
    );

    // Fix: three files finishing in order 3, 1, 2 keep paste order 1, 2, 3.
    let (_temp, _root, reader, visual, input) = open_note("Hi\nNext", cx);
    input.update(visual, |s, cx| s.set_selected_range(2..2, cx));
    let p1 = start_pending_paste(&reader, &input, true, visual);
    let p2 = start_pending_paste(&reader, &input, true, visual);
    let p3 = start_pending_paste(&reader, &input, true, visual);
    assert!(visual.update(|w, cx| p3.insert("[[3.txt]]", false, false, w, cx)));
    visual.run_until_parked();
    assert!(visual.update(|w, cx| p1.insert("[[1.txt]]", false, false, w, cx)));
    visual.run_until_parked();
    assert!(visual.update(|w, cx| p2.insert("[[2.txt]]", false, false, w, cx)));
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "Hi[[1.txt]][[2.txt]][[3.txt]]\nNext"
    );

    // Rich text paste first (untracked) followed by file paste at the same spot.
    let (_temp2, _root2, reader2, visual2, input2) = open_note("Intro\nNext", cx);
    input2.update(visual2, |s, cx| s.set_selected_range(5..5, cx));
    let rich = start_pending_paste(&reader2, &input2, false, visual2);
    let file = start_pending_paste(&reader2, &input2, true, visual2);
    assert!(visual2.update(|w, cx| rich.insert(" RICH", false, false, w, cx)));
    visual2.run_until_parked();
    assert!(visual2.update(|w, cx| file.insert("[[f.txt]]", false, false, w, cx)));
    assert_eq!(
        input2.read_with(visual2, |s, _| s.value().to_string()),
        "Intro RICH[[f.txt]]\nNext"
    );
}

#[gpui::test]
fn r8_04_word_deleted_then_pasted_elsewhere_matches_main(cx: &mut gpui::TestAppContext) {
    // Deleting a whole word (>= 2 chars) adjacent to the paste offset drops to
    // `Place::Search`. Later pasting that same word in another paragraph never
    // teleports the link there; result matches `main` identically.
    let initial = "Hello world\nSecond paragraph.";
    let out_tracked = {
        let (_temp, _root, reader, visual, input) = open_note(initial, cx);
        input.update(visual, |s, cx| s.set_selected_range(11..11, cx));
        let pending = start_pending_paste(&reader, &input, true, visual);

        input.update_in(visual, |s, w, cx| {
            s.replace_source_range(6..11, "", w, cx);
            let end = s.value().len();
            s.replace_source_range(end..end, " world", w, cx);
            s.set_selected_range(6..6, cx);
        });
        visual.run_until_parked();
        assert_eq!(
            visual.update(|_, cx| pending.resolved_place(cx)),
            note_paste::copy_place::Place::Search
        );
        assert!(visual.update(|w, cx| pending.insert("[[clip.txt]]", false, false, w, cx)));
        input.read_with(visual, |s, _| s.value().to_string())
    };

    let out_main = {
        let (_temp_m, _root_m, reader_m, visual_m, input_m) = open_note(initial, cx);
        input_m.update(visual_m, |s, cx| s.set_selected_range(11..11, cx));
        let pending_m = start_pending_paste(&reader_m, &input_m, true, visual_m);
        input_m.update_in(visual_m, |s, w, cx| {
            s.replace_source_range(6..11, "", w, cx);
            let end = s.value().len();
            s.replace_source_range(end..end, " world", w, cx);
            s.set_selected_range(6..6, cx);
        });
        visual_m.run_until_parked();
        assert!(visual_m.update(|w, cx| pending_m.insert_as_main(
            "[[clip.txt]]",
            false,
            false,
            w,
            cx
        )));
        input_m.read_with(visual_m, |s, _| s.value().to_string())
    };

    assert_eq!(out_tracked, out_main);
}

#[gpui::test]
fn r8_05_cut_and_modified_paste_indented_blocks_and_ime_fallback(cx: &mut gpui::TestAppContext) {
    // 1. Cut text around the paste spot and paste back modified (renumbered):
    // drops to `Place::Search`, so surroundings search still finds it like `main`.
    let initial = "Intro line here\n1. alpha beta\nOutro line here";
    let (_temp, _root, reader, visual, input) = open_note(initial, cx);
    input.update(visual, |s, cx| s.set_selected_range(24..24, cx));
    let pending = start_pending_paste(&reader, &input, true, visual);
    input.update_in(visual, |s, w, cx| {
        s.replace_source_range(16..30, "", w, cx);
        s.replace_source_range(16..16, "2. alpha beta\n", w, cx);
    });
    visual.run_until_parked();
    assert_eq!(
        visual.update(|_, cx| pending.resolved_place(cx)),
        note_paste::copy_place::Place::Search
    );
    assert!(visual.update(|w, cx| pending.insert("[[clip.txt]]", false, false, w, cx)));
    assert_eq!(
        input.read_with(visual, |s, _| s.value().to_string()),
        "Intro line here\n2. alpha[[clip.txt]] beta\nOutro line here"
    );

    // 2. Indented `- item` at start of note stays a valid list item.
    let (_temp2, _root2, reader2, visual2, input2) = open_note("  ", cx);
    input2.update(visual2, |s, cx| s.set_selected_range(2..2, cx));
    let pending2 = start_pending_paste(&reader2, &input2, true, visual2);
    fg_type("- item", &input2, visual2);
    visual2.run_until_parked();
    assert!(visual2.update(|w, cx| pending2.insert("[[L]]", false, false, w, cx)));
    assert_eq!(
        input2.read_with(visual2, |s, _| s.value().to_string()),
        "  [[L]]\n- item"
    );

    // 3. Live Preview IME composition drops tracking to `Place::Search`.
    let (_temp3, _root3, reader3, visual3, input3) = open_note("alpha beta", cx);
    visual3.update(|w, cx| reader3.toggle_live_preview(w, cx));
    visual3.run_until_parked();
    input3.update(visual3, |s, cx| s.set_selected_range(5..5, cx));
    let pending3 = start_pending_paste(&reader3, &input3, true, visual3);
    input3.update_in(visual3, |s, w, cx| {
        s.replace_and_mark_text_in_range(None, "あ", None, w, cx);
    });
    visual3.run_until_parked();
    assert_eq!(
        visual3.update(|_, cx| pending3.resolved_place(cx)),
        note_paste::copy_place::Place::Search
    );
}

#[gpui::test]
fn r8_06_revision_counter_stays_strictly_in_sync_with_editor(cx: &mut gpui::TestAppContext) {
    let (_temp, _root, reader, visual, input) = open_note("alpha\nbeta\ngamma", cx);
    input.update(visual, |s, cx| s.set_selected_range(10..10, cx));
    let pending = start_pending_paste(&reader, &input, true, visual);

    let assert_rev_sync = |step: &str,
                           pending: &harness::PendingPaste,
                           input: &gpui::Entity<EditorState>,
                           visual: &mut gpui::VisualTestContext| {
        let editor_rev = input.read_with(visual, |s, _| s.document_revision());
        assert_eq!(
            pending.tracked_revision(),
            Some(editor_rev),
            "revision diverged after {step}"
        );
    };

    assert_rev_sync("start", &pending, &input, visual);

    // Single-caret typing before offset
    input.update(visual, |s, cx| s.set_selected_range(0..0, cx));
    fg_type("PRE ", &input, visual);
    visual.run_until_parked();
    assert_rev_sync("typing", &pending, &input, visual);

    // Single-char Backspace
    fg_backspace(&input, visual);
    visual.run_until_parked();
    assert_rev_sync("backspace", &pending, &input, visual);

    // Multi-edit batch (simulating multi-caret edit in one event)
    input.update_in(visual, |s, w, cx| {
        let len = s.value().len();
        assert!(s.replace_source_edits(&[(0..0, "A".into()), (len..len, "Z".into())], 0..0, w, cx));
    });
    visual.run_until_parked();
    assert_rev_sync("multi-edit batch", &pending, &input, visual);
    assert_eq!(
        visual.update(|_, cx| pending.resolved_place(cx)),
        note_paste::copy_place::Place::Exact(14)
    );

    // Undo and Redo stay in sync while dropping to `Place::Search`
    fg_undo(visual);
    visual.run_until_parked();
    assert_rev_sync("undo", &pending, &input, visual);
    assert_eq!(
        visual.update(|_, cx| pending.resolved_place(cx)),
        note_paste::copy_place::Place::Search
    );
    fg_redo(visual);
    visual.run_until_parked();
    assert_rev_sync("redo", &pending, &input, visual);

    // Silent reload (`set_value`) advances editor revision without an edit event,
    // which `resolve` detects and permanently treats as `Place::Search`.
    let (_temp2, _root2, reader2, visual2, input2) = open_note("one\ntwo", cx);
    input2.update(visual2, |s, cx| s.set_selected_range(3..3, cx));
    let pending2 = start_pending_paste(&reader2, &input2, true, visual2);
    assert_rev_sync("reload-start", &pending2, &input2, visual2);
    input2.update_in(visual2, |s, w, cx| s.set_value("reloaded\ntwo", w, cx));
    visual2.run_until_parked();
    let editor_rev2 = input2.read_with(visual2, |s, _| s.document_revision());
    assert_ne!(pending2.tracked_revision(), Some(editor_rev2));
    assert_eq!(
        visual2.update(|_, cx| pending2.resolved_place(cx)),
        note_paste::copy_place::Place::Search
    );
}

/// Comparative generated test running through the real `EditorState` and real
/// `paste_jobs::insert_at_anchor`: exercises typing, Backspace, replacements,
/// deleting a whole word + pasting it in another paragraph, multi-caret edits,
/// and Undo/Redo, comparing directly against real `main` (`insert_as_main`).
#[gpui::test]
fn r8_07_generated_comparative_editor_sequences_never_worse_than_main(
    cx: &mut gpui::TestAppContext,
) {
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 32) as usize
        }
    }

    let docs = [
        "Hi\nNext",
        "alpha\nbeta\ngamma",
        "Hello world\nSecond paragraph.",
        "Same line here.\nSame line here.",
        "  \nBody",
        "Заголовок\r\nПривет мир\r\nКонец",
    ];
    let mut rng = Lcg(0x4542_cafe_beef);

    for seed in 0..40usize {
        let initial = docs[seed % docs.len()];
        let boundaries: Vec<usize> = initial
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(initial.len()))
            .collect();
        let paste_at = boundaries[rng.next() % boundaries.len()];
        let seq_seed = rng.0;

        let run_sequence = |use_main: bool, cx: &mut gpui::TestAppContext| {
            let mut local_rng = Lcg(seq_seed);
            let (_t, _r, reader, visual, input) = open_note(initial, cx);
            input.update(visual, |s, cx| s.set_selected_range(paste_at..paste_at, cx));
            let pending = start_pending_paste(&reader, &input, true, visual);

            let mut used_history = false;
            let steps = 2 + (local_rng.next() % 5);
            for _ in 0..steps {
                let cur = input.read_with(visual, |s, _| s.value().to_string());
                let bounds: Vec<usize> = cur
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain(std::iter::once(cur.len()))
                    .collect();
                let op = local_rng.next() % 8;
                match op {
                    0 => {
                        let at = bounds[local_rng.next() % bounds.len()];
                        let tokens = ["X", "ab", "\n", "## H", "- i", "ж"];
                        let tok = tokens[local_rng.next() % tokens.len()];
                        input.update(visual, |s, cx| s.set_selected_range(at..at, cx));
                        fg_type(tok, &input, visual);
                    }
                    1 if bounds.len() > 1 => {
                        let at = bounds[1 + (local_rng.next() % (bounds.len() - 1))];
                        input.update(visual, |s, cx| s.set_selected_range(at..at, cx));
                        fg_backspace(&input, visual);
                    }
                    2 if bounds.len() > 2 => {
                        let i = local_rng.next() % (bounds.len() - 1);
                        let j = i + 1 + (local_rng.next() % (bounds.len() - 1 - i));
                        let (a, b) = (bounds[i], bounds[j]);
                        let repl = ["REP", "x", "новая"][local_rng.next() % 3];
                        input.update_in(visual, |s, w, cx| {
                            s.replace_source_range(a..b, repl, w, cx);
                        });
                    }
                    3 if bounds.len() > 3 => {
                        let i = local_rng.next() % (bounds.len() - 2);
                        let j = (i + 2 + (local_rng.next() % 3)).min(bounds.len() - 1);
                        let (a, b) = (bounds[i], bounds[j]);
                        let word = cur[a..b].to_string();
                        input.update_in(visual, |s, w, cx| {
                            s.replace_source_range(a..b, "", w, cx);
                        });
                        let cur2 = input.read_with(visual, |s, _| s.value().to_string());
                        let b2: Vec<usize> = cur2
                            .char_indices()
                            .map(|(k, _)| k)
                            .chain(std::iter::once(cur2.len()))
                            .collect();
                        let dst = b2[local_rng.next() % b2.len()];
                        input.update_in(visual, |s, w, cx| {
                            s.replace_source_range(dst..dst, &word, w, cx);
                        });
                    }
                    4 if bounds.len() > 3 => {
                        let i = local_rng.next() % (bounds.len() - 1);
                        let j = i + 1 + (local_rng.next() % (bounds.len() - 1 - i));
                        let (a, b) = (bounds[i], bounds[j]);
                        let edits = vec![(a..a, "1".to_string()), (b..b, "2".to_string())];
                        input.update_in(visual, |s, w, cx| {
                            let _ = s.replace_source_edits(&edits, a..a, w, cx);
                        });
                    }
                    5 => {
                        let rev = input.read_with(visual, |s, _| s.document_revision());
                        fg_undo(visual);
                        if input.read_with(visual, |s, _| s.document_revision()) != rev {
                            used_history = true;
                        }
                    }
                    6 => {
                        let rev = input.read_with(visual, |s, _| s.document_revision());
                        fg_redo(visual);
                        if input.read_with(visual, |s, _| s.document_revision()) != rev {
                            used_history = true;
                        }
                    }
                    _ => {
                        let at = bounds[local_rng.next() % bounds.len()];
                        input.update(visual, |s, cx| s.set_selected_range(at..at, cx));
                    }
                }
                visual.run_until_parked();
                assert_eq!(
                    pending.tracked_revision(),
                    Some(input.read_with(visual, |s, _| s.document_revision())),
                    "seed {seed}: revision counter out of sync"
                );
            }

            let resolved = visual.update(|_, cx| pending.resolved_place(cx));
            let ok = if use_main {
                visual.update(|w, cx| pending.insert_as_main("[[L]]", false, false, w, cx))
            } else {
                visual.update(|w, cx| pending.insert("[[L]]", false, false, w, cx))
            };
            assert!(ok);
            let out = input.read_with(visual, |s, _| s.value().to_string());
            (out, resolved, used_history, local_rng.0)
        };

        let (out_tracked, resolved, used_history, next_seed) = run_sequence(false, cx);
        let (out_main, _, _, _) = run_sequence(true, cx);
        rng.0 = next_seed;

        if used_history {
            assert_eq!(
                resolved,
                note_paste::copy_place::Place::Search,
                "seed {seed}: Undo/Redo must drop tracking to Search"
            );
        }
        if resolved == note_paste::copy_place::Place::Search {
            assert_eq!(
                out_tracked, out_main,
                "seed {seed}: Place::Search must match main identically"
            );
        } else {
            assert_eq!(
                out_tracked.matches("[[L]]").count(),
                1,
                "seed {seed}: link must be inserted once"
            );
            for line in out_tracked.lines() {
                let trimmed = line.trim_start_matches([' ', '\t', '>']).trim_start();
                if let Some(after) = trimmed.strip_prefix("[[L]]") {
                    assert!(
                        !after.starts_with("## ") && !after.starts_with("- "),
                        "seed {seed}: link glued in front of block starter on line {line:?}"
                    );
                }
            }
        }
    }
}
