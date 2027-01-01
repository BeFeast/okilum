//! Reader file and external-data drop regressions (#1615, #3074, #3078, #4086).
use ::core::prelude::v1::test;
use gpui::{
    point, px, size, ExternalPaths, Modifiers, Pixels, Point, SharedString, TestAppContext,
    VisualTestContext,
};
use okilum_shell::reader_editor_paste_jobs_fixture::{install_paste_ask_above_mb, PasteJobsReader};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use std::path::PathBuf;

const NOTE: &str = "# Title\n\nFirst paragraph.\n\n## Next\n\nBody.\n";

fn reader_on_note(
    cx: &mut TestAppContext,
) -> (PasteJobsReader, &mut VisualTestContext, tempfile::TempDir) {
    reader_on(cx, NOTE)
}

fn reader_on<'a>(
    cx: &'a mut TestAppContext,
    note: &str,
) -> (
    PasteJobsReader,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("note.md"), note).unwrap();
    std::fs::write(root.join("docs/spec.txt"), "spec").unwrap();
    let (reader, visual) =
        PasteJobsReader::open_note_path(cx, Some(root), None, Some("note.md".into()), temp.path());
    visual.simulate_resize(size(px(1000.), px(700.)));
    visual.run_until_parked();
    (reader, visual, temp)
}

/// A native drop at `position`: the real FileDropEvent path.
fn drop_at(visual: &mut VisualTestContext, position: Point<Pixels>, path: PathBuf) {
    visual.simulate_event(gpui::FileDropEvent::Entered {
        position,
        paths: ExternalPaths(vec![path].into_iter().collect()),
    });
    visual.simulate_event(gpui::FileDropEvent::Submit { position });
    visual.run_until_parked();
}

/// #1615: a file dropped onto a rendered block in Read switches the note
/// to Edit and goes in at that block's start, as its own paragraph.
#[gpui::test]
fn a_drop_in_read_opens_edit_before_the_block_under_the_pointer(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let (next, first) = visual.read(|cx| {
        assert!(
            !reader.editing_is_some(cx),
            "positive control: the note opens in Read"
        );
        (
            reader
                .list_item_bounds(2, cx)
                .expect("the `## Next` block is laid out"),
            reader
                .list_item_bounds(0, cx)
                .expect("the title block is laid out"),
        )
    });
    assert!(
        next.top() > first.bottom(),
        "positive control: distinct blocks"
    );
    let spec = temp.path().join("vault/docs/spec.txt");
    drop_at(visual, next.center(), spec);
    visual.read(|cx| {
        let source = reader
            .source_input(cx)
            .expect("the drop switched the note to Edit")
            .read(cx)
            .value()
            .to_string();
        let link = source
            .lines()
            .find(|line| line.contains("spec.txt"))
            .unwrap_or_else(|| panic!("the dropped file's link is in the note: {source:?}"))
            .to_string();
        assert_eq!(
            source,
            format!("# Title\n\nFirst paragraph.\n\n{link}\n\n## Next\n\nBody.\n"),
            "before the block under the pointer, on its own paragraph"
        );
    });
}

/// Below the last block, the drop goes to the end of the note.
#[gpui::test]
fn a_drop_below_the_last_block_appends(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let below = visual.read(|cx| {
        let last = reader
            .list_item_bounds(3, cx)
            .expect("the last block is laid out");
        let viewport = reader.list_viewport_bounds(cx);
        assert!(
            viewport.bottom() > last.bottom() + px(8.),
            "positive control: room below the last block"
        );
        point(last.center().x, last.bottom() + px(4.))
    });
    drop_at(visual, below, temp.path().join("vault/docs/spec.txt"));
    visual.read(|cx| {
        let source = reader
            .source_input(cx)
            .unwrap()
            .read(cx)
            .value()
            .to_string();
        assert!(
            source.starts_with(NOTE) && source.contains("spec.txt"),
            "appended after the last block: {source:?}"
        );
    });
}

/// Lines typed above the target while the block mapping still runs move
/// the drop with its block; the old line number would now be another
/// block (here the title).
#[gpui::test]
fn edits_during_the_block_mapping_do_not_move_the_drop(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let next = visual.read(|cx| reader.list_item_bounds(2, cx).unwrap());
    visual.simulate_mouse_move(next.center(), None, Modifiers::default());
    let spec = temp.path().join("vault/docs/spec.txt");
    let typed = "Typed above.\n\nMore typed.\n\n";
    visual.update(|window, cx| {
        reader.drop_paths_on_reader(vec![spec], window, cx);
        let input = reader.source_input(cx).expect("Edit opens at the drop");
        assert_eq!(
            input.read(cx).value().as_ref(),
            NOTE,
            "positive control: the block mapping has not finished"
        );
        input.update(cx, |state, cx| {
            assert!(state.replace_source_range(0..0, typed, window, cx));
        });
    });
    visual.run_until_parked();
    visual.read(|cx| {
        let source = reader
            .source_input(cx)
            .unwrap()
            .read(cx)
            .value()
            .to_string();
        let link = source
            .lines()
            .find(|line| line.contains("spec.txt"))
            .unwrap_or_else(|| panic!("the dropped file's link is in the note: {source:?}"))
            .to_string();
        assert_eq!(
            source,
            format!("{typed}# Title\n\nFirst paragraph.\n\n{link}\n\n## Next\n\nBody.\n"),
            "still before the block under the pointer"
        );
    });
}

/// The note's source, and the line of it that holds `needle`.
fn source_and_line(
    reader: &PasteJobsReader,
    visual: &mut VisualTestContext,
    needle: &str,
) -> (String, Option<String>) {
    visual.read(|cx| {
        let source = reader
            .source_input(cx)
            .unwrap()
            .read(cx)
            .value()
            .to_string();
        let line = source
            .lines()
            .find(|line| line.contains(needle))
            .map(str::to_string);
        (source, line)
    })
}

/// Review of #3074: a file copied into the vault in the background goes
/// in only when the copy is done, in one edit with its blank lines; one
/// Undo restores the note byte for byte.
#[gpui::test]
fn a_copied_drop_goes_in_once_and_one_undo_restores_the_note(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let next = visual.read(|cx| reader.list_item_bounds(2, cx).unwrap());
    let outside = temp.path().join("outside.pdf");
    std::fs::write(&outside, b"%PDF-1.4 dropped").unwrap();
    drop_at(visual, next.center(), outside);
    let (source, link) = source_and_line(&reader, visual, "outside");
    let link = link.unwrap_or_else(|| panic!("the copied file is linked: {source:?}"));
    assert_eq!(
        source,
        format!("# Title\n\nFirst paragraph.\n\n{link}\n\n## Next\n\nBody.\n")
    );
    fn copied(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                copied(&path)
            } else {
                entry.file_name().to_string_lossy().starts_with("outside")
            }
        })
    }
    assert!(
        copied(&temp.path().join("vault")),
        "positive control: the file was copied into the vault"
    );
    visual.dispatch_action(gpui_component::input::Undo);
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "outside");
    assert_eq!(source, NOTE, "one Undo: byte-identical, no empty slot left");
}

/// Review of #3074: above the ask threshold, the note is untouched while
/// the question is open, and Cancel leaves it byte-identical.
#[gpui::test]
fn a_cancelled_drop_leaves_the_note_byte_identical(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let ui_state = temp.path().join("ui-state");
    std::fs::create_dir_all(&ui_state).unwrap();
    visual.update(|_, cx| install_paste_ask_above_mb(&ui_state, 1, cx));
    let next = visual.read(|cx| reader.list_item_bounds(2, cx).unwrap());
    let large = temp.path().join("large.bin");
    std::fs::write(&large, vec![7u8; 2 * 1024 * 1024]).unwrap();
    drop_at(visual, next.center(), large);
    assert!(
        visual.has_pending_prompt(),
        "positive control: Copy into Vault? is asked"
    );
    let (source, _) = source_and_line(&reader, visual, "large");
    assert_eq!(source, NOTE, "no edit while the question is open");
    visual.simulate_prompt_answer("Cancel");
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "large");
    assert_eq!(source, NOTE, "Cancel: byte-identical");
    assert!(
        visual.read(|cx| reader.editing_is_some(cx)),
        "the note stays in Edit"
    );
}

/// A drop onto a rendered block whose source line cannot be told: the
/// Reader's blocks no longer match the note's (here, the rendered text
/// is replaced by a one-block document). Nothing is inserted; the note
/// is not appended to.
#[gpui::test]
fn an_unmappable_block_refuses_instead_of_appending(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let next = visual.update(|_, cx| {
        let bounds = reader.list_item_bounds(2, cx).unwrap();
        reader.set_note_source("# Only one block\n".to_string(), cx);
        bounds
    });
    drop_at(
        visual,
        next.center(),
        temp.path().join("vault/docs/spec.txt"),
    );
    let (source, link) = source_and_line(&reader, visual, "spec.txt");
    assert!(link.is_none(), "nothing was inserted: {source:?}");
    assert_eq!(source, NOTE, "and nothing was appended");
}

/// Open the copy question for a drop onto block 2 (ask threshold 1 MB,
/// a 2 MB file): the result is still pending.
fn pending_copy(
    reader: &PasteJobsReader,
    visual: &mut VisualTestContext,
    temp: &tempfile::TempDir,
) {
    let next = visual.read(|cx| reader.list_item_bounds(2, cx).unwrap());
    pending_copy_at(visual, temp, next.center());
}

/// The same question for a drop at `position` (in Edit: onto the editor).
fn pending_copy_at(
    visual: &mut VisualTestContext,
    temp: &tempfile::TempDir,
    position: Point<Pixels>,
) {
    let ui_state = temp.path().join("ui-state");
    std::fs::create_dir_all(&ui_state).unwrap();
    visual.update(|_, cx| install_paste_ask_above_mb(&ui_state, 1, cx));
    let large = temp.path().join("large.bin");
    std::fs::write(&large, vec![7u8; 2 * 1024 * 1024]).unwrap();
    drop_at(visual, position, large);
    assert!(
        visual.has_pending_prompt(),
        "positive control: Copy into Vault? is asked"
    );
}

fn copied_into_vault(temp: &tempfile::TempDir) -> bool {
    fn walk(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                walk(&path)
            } else {
                entry.file_name().to_string_lossy().starts_with("large")
            }
        })
    }
    walk(&temp.path().join("vault"))
}

/// The note was rewritten while the copy question was open: the drop
/// point is gone, so the copied file is not inserted anywhere (never at
/// the caret, which could be inside any block); it stays saved.
#[gpui::test]
fn a_lost_drop_point_inserts_nothing(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    pending_copy(&reader, visual, &temp);
    let rewritten = "Rewritten.\n\nAnother paragraph.\n";
    visual.update(|window, cx| {
        let input = reader.source_input(cx).unwrap();
        input.update(cx, |state, cx| {
            let end = state.value().len();
            assert!(state.replace_source_range(0..end, rewritten, window, cx));
        });
    });
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "large");
    assert_eq!(source, rewritten, "nothing was inserted");
    assert!(
        copied_into_vault(&temp),
        "the file was saved (the toast names it)"
    );
}

/// The note left Edit and came back while the copy question was open:
/// the result belonged to the closed editor and goes nowhere.
#[gpui::test]
fn a_reopened_editor_does_not_take_a_pending_drop(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    pending_copy(&reader, visual, &temp);
    let first = visual.read(|cx| reader.source_input(cx).unwrap());
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    let second = visual.read(|cx| reader.source_input(cx).unwrap());
    assert!(
        first != second,
        "positive control: a new editor of the same note"
    );
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "large");
    assert_eq!(source, NOTE, "the reopened editor got nothing");
}

/// The target block was deleted while the copy question was open: the
/// text before it is still there, but the file must not go before the
/// next block.
#[gpui::test]
fn a_deleted_target_block_inserts_nothing(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    pending_copy(&reader, visual, &temp);
    let without = "# Title\n\nFirst paragraph.\n\nBody.\n";
    visual.update(|window, cx| {
        let input = reader.source_input(cx).unwrap();
        input.update(cx, |state, cx| {
            let at = state.value().find("## Next\n\n").unwrap();
            assert!(state.replace_source_range(at..at + 9, "", window, cx));
            assert_eq!(state.value().as_ref(), without);
        });
    });
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "large");
    assert_eq!(source, without, "not before another block");
    assert!(
        copied_into_vault(&temp),
        "the file was saved (the toast names it)"
    );
}

/// In Edit, the drop point of the editor (not the Reader).
fn editor_point(reader: &PasteJobsReader, visual: &mut VisualTestContext) -> Point<Pixels> {
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    visual.read(|cx| {
        assert_eq!(
            reader
                .source_input(cx)
                .expect("positive control: Edit")
                .read(cx)
                .value()
                .as_ref(),
            NOTE
        );
        reader.body_bounds_center(cx)
    })
}

/// A drop in Edit, pending in the copy question, while the note leaves
/// Edit and comes back: the reopened editor gets nothing.
#[gpui::test]
fn an_edit_drop_does_not_go_to_a_reopened_editor(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let point = editor_point(&reader, visual);
    pending_copy_at(visual, &temp, point);
    let first = visual.read(|cx| reader.source_input(cx).unwrap());
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    let second = visual.read(|cx| reader.source_input(cx).unwrap());
    assert!(
        first != second,
        "positive control: a new editor of the same note"
    );
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "large");
    assert_eq!(source, NOTE, "the reopened editor got nothing");
}

/// A drop in Edit whose place is gone when its file is copied: nothing
/// goes in at the caret (a paste would, with a notice).
#[gpui::test]
fn an_edit_drop_that_lost_its_place_inserts_nothing(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let point = editor_point(&reader, visual);
    pending_copy_at(visual, &temp, point);
    let rewritten = "Rewritten.\n\nAnother paragraph.\n";
    visual.update(|window, cx| {
        let input = reader.source_input(cx).unwrap();
        input.update(cx, |state, cx| {
            let end = state.value().len();
            assert!(state.replace_source_range(0..end, rewritten, window, cx));
        });
    });
    visual.simulate_prompt_answer("Copy into Vault");
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "large");
    assert_eq!(source, rewritten, "nothing at the caret");
    assert!(
        copied_into_vault(&temp),
        "the file was saved (the toast names it)"
    );
}

/// Review of #3074: the Reader showed one revision (A) while the editor
/// opens another with the two sections swapped (B; as a recovered draft
/// would be), same block count. A drop onto heading B as shown goes
/// before heading B in the opened text, not before heading A.
#[gpui::test]
fn a_reader_drop_follows_the_shown_block_into_the_opened_text(cx: &mut TestAppContext) {
    let shown = "# A\n\nParagraph A.\n\n# B\n\nParagraph B.\n";
    let opened = "# B\n\nParagraph B.\n\n# A\n\nParagraph A.\n";
    let (reader, visual, temp) = reader_on(cx, opened);
    let heading = visual.update(|_, cx| {
        let bounds = reader.list_item_bounds(2, cx).unwrap();
        // What the Reader showed differs from what the editor opens.
        reader.set_shown_sources(shown, shown.to_string(), cx);
        bounds
    });
    drop_at(
        visual,
        heading.center(),
        temp.path().join("vault/docs/spec.txt"),
    );
    let (source, link) = source_and_line(&reader, visual, "spec.txt");
    let link = link.unwrap_or_else(|| panic!("the link is in the note: {source:?}"));
    assert_eq!(
        source,
        format!("{link}\n\n{opened}"),
        "before heading B, its start"
    );
}

/// Review of #3074 (83378): through a real FileDropEvent, a drop onto a
/// title gone from the recovered draft leaves the opened text byte-identical.
#[gpui::test]
fn a_reader_drop_on_a_title_gone_from_the_draft_leaves_it_untouched(cx: &mut TestAppContext) {
    let shown = "---\ntags: [a]\n---\n# Title\n\nBody.\n";
    let opened = "---\ntags: [a] # label\n---\nBody.\n";
    let (reader, visual, temp) = reader_on(cx, opened);
    let first = visual.update(|_, cx| {
        let bounds = reader.list_item_bounds(0, cx).unwrap();
        // The Reader showed the title; the editor opens the draft.
        reader.set_shown_sources(shown, "# Title\n\nBody.\n".to_string(), cx);
        bounds
    });
    drop_at(
        visual,
        first.center(),
        temp.path().join("vault/docs/spec.txt"),
    );
    let (source, link) = source_and_line(&reader, visual, "spec.txt");
    assert!(link.is_none(), "nothing was inserted: {source:?}");
    assert_eq!(source, opened, "the frontmatter is untouched");
}

/// Review of #3078: image data dropped onto a rendered block is saved
/// in the background (converted to WebP) and goes in once, as its own
/// paragraph; one Undo restores the note byte for byte.
#[gpui::test]
fn a_dropped_image_goes_in_once_and_one_undo_restores_the_note(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    let next = visual.read(|cx| reader.list_item_bounds(2, cx).unwrap());
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    drop_data_at(visual, next.center(), &[("public.png", &png)]);
    let (source, embed) = source_and_line(&reader, visual, "![[");
    let embed = embed.unwrap_or_else(|| panic!("the saved image is embedded: {source:?}"));
    assert_eq!(
        source,
        format!("# Title\n\nFirst paragraph.\n\n{embed}\n\n## Next\n\nBody.\n")
    );
    fn webp(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                webp(&path)
            } else {
                path.extension().is_some_and(|e| e == "webp")
            }
        })
    }
    assert!(
        webp(&temp.path().join("vault")),
        "positive control: the background image import saved a WebP"
    );
    visual.dispatch_action(gpui_component::input::Undo);
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "![[");
    assert_eq!(source, NOTE, "one Undo: byte-identical, no empty slot left");
}

/// Review of #3078: HTML with a remote image dropped onto a rendered
/// block. The image is downloaded first and the text goes in once with
/// its embed; one Undo restores the note byte for byte.
#[gpui::test]
fn a_dropped_remote_image_goes_in_once_with_the_text(cx: &mut TestAppContext) {
    use std::io::{Read as _, Write as _};
    let (reader, visual, temp) = reader_on_note(cx);
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let responder = std::thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        let mut request = [0; 4096];
        assert!(
            stream.read(&mut request).unwrap() > 0,
            "actual HTTP request"
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            png.len()
        )
        .unwrap();
        stream.write_all(&png).unwrap();
    });
    let next = visual.read(|cx| reader.list_item_bounds(2, cx).unwrap());
    let html = format!("<p>Look <img alt=\"cat\" src=\"http://{address}/cat.png\"></p>");
    drop_data_at(
        visual,
        next.center(),
        &[
            ("public.html", html.as_bytes()),
            ("public.utf8-plain-text", b"Look"),
        ],
    );
    responder.join().unwrap();
    visual.run_until_parked();
    let (source, line) = source_and_line(&reader, visual, "Look");
    let line = line.unwrap_or_else(|| panic!("the dropped text is in the note: {source:?}"));
    assert!(
        line.contains("![[") && !line.contains("http://"),
        "the downloaded image's embed, not the remote link: {line:?}"
    );
    assert_eq!(
        source,
        format!("# Title\n\nFirst paragraph.\n\n{line}\n\n## Next\n\nBody.\n")
    );
    fn saved(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                saved(&path)
            } else {
                entry.file_name().to_string_lossy().starts_with("cat")
            }
        })
    }
    assert!(
        saved(&temp.path().join("vault")),
        "positive control: the image was saved into the vault"
    );
    visual.dispatch_action(gpui_component::input::Undo);
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "Look");
    assert_eq!(source, NOTE, "one Undo: byte-identical");
}

/// Review of #3078: HTML with a `data:` image and a remote one. Its
/// `data:` image is saved while the text is converted, before the remote
/// download. A drop that never goes in (here: the note left Edit before
/// the conversion and download were done) removes it again instead of
/// leaving it unlinked in the vault.
#[gpui::test]
fn a_closed_note_removes_the_images_its_drop_saved(cx: &mut TestAppContext) {
    use base64::Engine as _;
    let (reader, visual, temp) = reader_on_note(cx);
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    // Port 1 refuses at once: the remote download fails fast.
    let html = format!(
        "<p>Two <img alt=\"local\" src=\"data:image/png;base64,{data}\"> \
         <img alt=\"remote\" src=\"http://127.0.0.1:1/remote.png\"></p>"
    );
    let dropped = gpui::ExternalData::with_contents(
        [
            SharedString::from("public.html"),
            SharedString::from("public.utf8-plain-text"),
        ],
        [
            (SharedString::from("public.html"), html.as_bytes().into()),
            (
                SharedString::from("public.utf8-plain-text"),
                b"Two"[..].into(),
            ),
        ],
    );
    fn images(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    images(&path)
                } else {
                    usize::from(path.extension().is_some_and(|e| e == "png" || e == "webp"))
                }
            })
            .sum()
    }
    let vault = temp.path().join("vault");
    // Positive control: with the note open, the same drop saves its
    // data: image and goes in with its embed.
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    visual.update(|window, cx| reader.drop_data_on_editor(&dropped, window, cx));
    visual.run_until_parked();
    let saved = images(&vault);
    let (source, line) = source_and_line(&reader, visual, "Two");
    assert!(saved >= 1, "positive control: the data: image was saved");
    assert!(
        line.is_some_and(|line| line.contains("![[")),
        "positive control: the drop went in with its embed: {source:?}"
    );
    // The same drop, and the note leaves Edit before it is done.
    visual.update(|window, cx| {
        reader.drop_data_on_editor(&dropped, window, cx);
        reader.toggle_source(window, cx);
        assert!(!reader.editing_is_some(cx));
    });
    visual.run_until_parked();
    assert_eq!(
        images(&vault),
        saved,
        "the second drop never went in: no image of it is left behind"
    );
}

/// Review of #3078: the window closes while the drop's text is converted
/// and its remote image downloaded. No editor takes the text, and the
/// image its conversion saved is removed, not left unnamed in the vault.
#[gpui::test]
fn a_closed_window_removes_the_images_its_drop_saved(cx: &mut TestAppContext) {
    use base64::Engine as _;
    let (reader, visual, temp) = reader_on_note(cx);
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    let html = format!(
        "<p>Two <img alt=\"local\" src=\"data:image/png;base64,{data}\"> \
         <img alt=\"remote\" src=\"http://127.0.0.1:1/remote.png\"></p>"
    );
    let dropped = gpui::ExternalData::with_contents(
        [
            SharedString::from("public.html"),
            SharedString::from("public.utf8-plain-text"),
        ],
        [
            (SharedString::from("public.html"), html.as_bytes().into()),
            (
                SharedString::from("public.utf8-plain-text"),
                b"Two"[..].into(),
            ),
        ],
    );
    fn images(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    images(&path)
                } else {
                    usize::from(path.extension().is_some_and(|e| e == "png" || e == "webp"))
                }
            })
            .sum()
    }
    let vault = temp.path().join("vault");
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    // Positive control: with the window open the drop saves its image.
    visual.update(|window, cx| reader.drop_data_on_editor(&dropped, window, cx));
    visual.run_until_parked();
    let saved = images(&vault);
    assert!(saved >= 1, "positive control: the data: image was saved");
    let on_disk = std::fs::read_to_string(vault.join("note.md")).unwrap();
    // The same drop, and the window closes before it is done.
    visual.update(|window, cx| {
        reader.drop_data_on_editor(&dropped, window, cx);
        window.remove_window();
    });
    visual.run_until_parked();
    assert_eq!(
        images(&vault),
        saved,
        "the second drop never went in: no image of it is left behind"
    );
    assert_eq!(
        std::fs::read_to_string(vault.join("note.md")).unwrap(),
        on_disk,
        "and the note on disk is as it was"
    );
}

/// A native drop of data at `position`: the real DataEntered/DataSubmit
/// path (#1615), types first, contents at the drop.
fn drop_data_at(visual: &mut VisualTestContext, position: Point<Pixels>, items: &[(&str, &[u8])]) {
    let types: Vec<SharedString> = items
        .iter()
        .map(|(kind, _)| SharedString::from(kind.to_string()))
        .collect();
    visual.simulate_event(gpui::FileDropEvent::DataEntered {
        position,
        data: gpui::ExternalData::new(types.clone()),
    });
    visual.simulate_event(gpui::FileDropEvent::DataSubmit {
        position,
        data: gpui::ExternalData::with_contents(
            types,
            items
                .iter()
                .map(|(kind, bytes)| (SharedString::from(kind.to_string()), (*bytes).into())),
        ),
    });
    visual.run_until_parked();
}

/// #1615: HTML dragged from a browser onto a rendered block in Read goes
/// in as Markdown before that block, as its own paragraph.
#[gpui::test]
fn dropped_html_in_read_goes_before_the_block_as_markdown(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = reader_on_note(cx);
    let next = visual.read(|cx| {
        assert!(
            !reader.editing_is_some(cx),
            "positive control: the note opens in Read"
        );
        reader.list_item_bounds(2, cx).unwrap()
    });
    drop_data_at(
        visual,
        next.center(),
        &[
            ("public.html", b"<p><b>Dropped</b> text</p>"),
            ("public.utf8-plain-text", b"Dropped text"),
        ],
    );
    visual.read(|cx| {
        let source = reader
            .source_input(cx)
            .expect("the drop switched the note to Edit")
            .read(cx)
            .value()
            .to_string();
        let middle = source
            .strip_prefix("# Title\n\nFirst paragraph.\n\n")
            .and_then(|rest| rest.strip_suffix("\n\n## Next\n\nBody.\n"))
            .unwrap_or_else(|| panic!("dropped between the blocks: {source:?}"));
        assert_eq!(middle.trim(), "**Dropped** text", "{source:?}");
    });
}

/// #4111: AppKit delivers a drag directly after keyboard editing, without
/// an ordinary mouse move in the destination. No fence or heading is needed.
#[gpui::test]
fn external_data_after_keyboard_in_live_preview(cx: &mut TestAppContext) {
    let note = "First paragraph.\n\nSecond paragraph.\n";
    let (reader, visual, _temp) = reader_on(cx, note);
    visual.update(|window, cx| reader.open_live_preview(window, cx));
    visual.run_until_parked();
    visual.simulate_keystrokes("home");
    let center = visual.update(|window, cx| {
        assert!(reader.source_live_preview(cx));
        assert!(window.last_input_was_keyboard());
        reader.body_bounds_center(cx)
    });
    drop_data_at(visual, center, &[("public.utf8-plain-text", b"DropMarker")]);
    let (source, line) = source_and_line(&reader, visual, "DropMarker");
    assert!(line.is_some(), "missing external data: {source:?}");
    assert_eq!(source.replacen("DropMarker", "", 1), note);
}

/// #1615: plain text dropped onto the editor goes in at the drop point
/// like a paste; nothing else changes.
#[gpui::test]
fn dropped_text_in_edit_is_inserted(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = reader_on_note(cx);
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    let center = visual.read(|cx| {
        let input = reader.source_input(cx).expect("positive control: Edit");
        assert_eq!(input.read(cx).value().as_ref(), NOTE);
        reader.body_bounds_center(cx)
    });
    drop_data_at(visual, center, &[("public.utf8-plain-text", b"XYZ")]);
    visual.read(|cx| {
        let source = reader
            .source_input(cx)
            .unwrap()
            .read(cx)
            .value()
            .to_string();
        assert!(
            source.contains("XYZ"),
            "the text was dropped in: {source:?}"
        );
        assert_eq!(source.replacen("XYZ", "", 1), NOTE);
    });
}

const DROP_NOTE: &str =
    "---\ncategory: example\n---\n\nFirst paragraph.\n\nSecond paragraph.\n\nFinal paragraph.\n";

fn live_target(
    reader: &PasteJobsReader,
    visual: &mut VisualTestContext,
    needle: &str,
) -> Point<Pixels> {
    visual.update(|window, cx| reader.open_live_preview(window, cx));
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-home");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.read(|cx| {
        reader.live_point(
            reader
                .source_input(cx)
                .unwrap()
                .read(cx)
                .value()
                .find(needle)
                .unwrap(),
            cx,
        )
    })
}

#[gpui::test]
fn live_drop_uses_the_painted_byte_in_a_later_paragraph(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = reader_on(cx, DROP_NOTE);
    let target = live_target(&reader, visual, " paragraph.\n\nFinal");
    drop_data_at(visual, target, &[("public.utf8-plain-text", b"Marker")]);
    let (source, _) = source_and_line(&reader, visual, "Marker");
    assert_eq!(source, DROP_NOTE.replace("Second", "SecondMarker"));
}

#[gpui::test]
fn live_drop_over_frontmatter_appends_after_the_body(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = reader_on(cx, DROP_NOTE);
    let target = live_target(&reader, visual, "example");
    drop_data_at(visual, target, &[("public.utf8-plain-text", b"Marker")]);
    let (source, _) = source_and_line(&reader, visual, "Marker");
    assert_eq!(source, format!("{DROP_NOTE}\nMarker\n"));
}

#[gpui::test]
fn live_drop_png_uses_the_same_painted_byte(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = reader_on(cx, DROP_NOTE);
    let target = live_target(&reader, visual, " paragraph.\n\nFinal");
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    drop_data_at(visual, target, &[("public.png", png.get_ref())]);
    let (source, _) = source_and_line(&reader, visual, "![[");
    let (before, rest) = source.split_once("![[").expect("image embedded");
    let (_, after) = rest.split_once("]]").unwrap();
    assert!(before.ends_with("Second"), "{source:?}");
    assert_eq!(format!("{before}{after}"), DROP_NOTE);
}

#[gpui::test]
fn live_drop_after_unterminated_last_line(cx: &mut TestAppContext) {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    for body in [
        "Final paragraph.",
        "```rs\ncode\n```",
        "| a | b |\n|---|---|\n| c | d |",
    ] {
        let note = format!("---\ncategory: example\n---\n\n{body}");
        for (kind, data) in [
            ("public.utf8-plain-text", b"Marker".as_slice()),
            ("public.png", png.get_ref().as_slice()),
        ] {
            let (reader, visual, _temp) = reader_on(cx, &note);
            let target = live_target(&reader, visual, "example");
            drop_data_at(visual, target, &[(kind, data)]);
            let (source, _) = source_and_line(&reader, visual, "Marker");
            let inserted = source
                .strip_prefix(&format!("{note}\n\n"))
                .unwrap_or_else(|| panic!("{source:?}"));
            if kind == "public.png" {
                assert!(
                    inserted.starts_with("![[") && inserted.ends_with("]]\n"),
                    "{source:?}"
                );
            } else {
                assert_eq!(inserted, "Marker\n");
            }
        }
    }
}

#[gpui::test]
fn live_drop_on_metadata_only(cx: &mut TestAppContext) {
    for note in [
        "+++\ncategory = 'example'\n+++",
        "---\ncategory: example\n---",
        "---\ncategory: example\n...",
    ] {
        let (reader, visual, _temp) = reader_on(cx, note);
        let target = live_target(&reader, visual, "example");
        drop_data_at(visual, target, &[("public.utf8-plain-text", b"Marker")]);
        let (source, _) = source_and_line(&reader, visual, "Marker");
        assert_eq!(source, format!("{note}\n\nMarker\n"));
    }
}

#[gpui::test]
fn live_drop_on_upper_rendered_block_after_metadata(cx: &mut TestAppContext) {
    let note = "---\ncategory: example\n---\n\n```rs\ncode\nmore\n```\n\nFinal paragraph.";
    let (reader, visual, _temp) = reader_on(cx, note);
    live_target(&reader, visual, "example");
    let target = visual.read(|cx| reader.live_block_top(note.find("code").unwrap(), cx));
    drop_data_at(visual, target, &[("public.utf8-plain-text", b"Marker")]);
    let (source, _) = source_and_line(&reader, visual, "Marker");
    assert_eq!(source, note.replacen("```rs", "Marker\n\n```rs", 1));
}

#[gpui::test]
fn live_drop_before_first_layout_appends_a_block(cx: &mut TestAppContext) {
    let note = "No trailing newline";
    let (reader, visual, _temp) = reader_on(cx, note);
    let kind = SharedString::from("public.utf8-plain-text");
    let data = gpui::ExternalData::with_contents([kind.clone()], [(kind, b"Marker"[..].into())]);
    visual.update(|window, cx| {
        reader.open_live_preview(window, cx);
        reader.drop_data_on_editor(&data, window, cx);
    });
    visual.run_until_parked();
    let (source, _) = source_and_line(&reader, visual, "Marker");
    assert_eq!(source, format!("{note}\n\nMarker\n"));
}

/// #3942: positive control — a mouse move clears keyboard modality before an
/// external file drop (`FileDropEvent::Entered` + `Submit`) in Live Preview.
#[gpui::test]
fn external_file_after_mouse_in_live_preview_control(cx: &mut TestAppContext) {
    let note = "First paragraph.\n\nSecond paragraph.\n";
    let (reader, visual, temp) = reader_on(cx, note);
    visual.update(|window, cx| reader.open_live_preview(window, cx));
    visual.run_until_parked();
    visual.simulate_keystrokes("home");
    let center = visual.update(|window, cx| {
        assert!(reader.source_live_preview(cx));
        assert!(window.last_input_was_keyboard());
        reader.body_bounds_center(cx)
    });
    visual.simulate_event(gpui::MouseMoveEvent {
        position: center,
        ..Default::default()
    });
    visual.update(|window, _| assert!(!window.last_input_was_keyboard()));
    drop_at(visual, center, temp.path().join("vault/docs/spec.txt"));
    let (source, line) = source_and_line(&reader, visual, "spec.txt");
    assert!(line.is_some(), "missing dropped file link: {source:?}");
}

/// #3942: Windows OLE `DoDragDrop` delivers `FileDropEvent::Entered` + `Submit`
/// directly after keyboard input without an intervening `WM_MOUSEMOVE`.
#[gpui::test]
fn external_file_after_keyboard_in_live_preview(cx: &mut TestAppContext) {
    let note = "First paragraph.\n\nSecond paragraph.\n";
    let (reader, visual, temp) = reader_on(cx, note);
    visual.update(|window, cx| reader.open_live_preview(window, cx));
    visual.run_until_parked();
    visual.simulate_keystrokes("home");
    let center = visual.update(|window, cx| {
        assert!(reader.source_live_preview(cx));
        assert!(window.last_input_was_keyboard());
        reader.body_bounds_center(cx)
    });
    drop_at(visual, center, temp.path().join("vault/docs/spec.txt"));
    let (source, line) = source_and_line(&reader, visual, "spec.txt");
    assert!(line.is_some(), "missing dropped file link: {source:?}");
}

/// #3942: external file drop directly after keyboard input in Source mode.
#[gpui::test]
fn external_file_after_keyboard_in_source(cx: &mut TestAppContext) {
    let note = "First paragraph.\n\nSecond paragraph.\n";
    let (reader, visual, temp) = reader_on(cx, note);
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    visual.simulate_keystrokes("home");
    let center = visual.update(|window, cx| {
        assert!(reader.editing_is_some(cx));
        assert!(!reader.source_live_preview(cx));
        assert!(window.last_input_was_keyboard());
        reader.body_bounds_center(cx)
    });
    drop_at(visual, center, temp.path().join("vault/docs/spec.txt"));
    let (source, line) = source_and_line(&reader, visual, "spec.txt");
    assert!(line.is_some(), "missing dropped file link: {source:?}");
}

/// #3942: external file drop directly after keyboard input in Read mode.
#[gpui::test]
fn external_file_after_keyboard_in_read(cx: &mut TestAppContext) {
    let (reader, visual, temp) = reader_on_note(cx);
    visual.simulate_keystrokes("home");
    let target = visual.update(|window, cx| {
        assert!(!reader.editing_is_some(cx));
        assert!(window.last_input_was_keyboard());
        reader
            .list_item_bounds(2, cx)
            .expect("the `## Next` block is laid out")
            .center()
    });
    drop_at(visual, target, temp.path().join("vault/docs/spec.txt"));
    let (source, line) = source_and_line(&reader, visual, "spec.txt");
    assert!(line.is_some(), "missing dropped file link: {source:?}");
}
