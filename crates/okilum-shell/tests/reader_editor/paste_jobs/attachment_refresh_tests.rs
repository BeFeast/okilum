//! Attachment paste refresh and drop inventory tests (#1742, #1743, #4086).
use ::core::prelude::v1::test;
use gpui::TestAppContext;
use okilum_shell::reader_editor_paste_jobs_fixture::{image_import, PasteJobsReader};
use std::time::Duration;

#[gpui::test]
fn webp_paste_and_import_links_survive_undo_redo_without_losing_files(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::create_dir(root.join("attachments")).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n\n").unwrap();
    let png = image_import::fixture_png();
    let source = temp.path().join("import.png");
    std::fs::write(&source, &png).unwrap();
    let (reader, visual) = PasteJobsReader::open_note_path(
        cx,
        Some(root.clone()),
        Some(root.join("note.md")),
        None,
        temp.path(),
    );
    visual.run_until_parked();
    visual.update(|window, cx| reader.open_live_preview(window, cx));
    visual.run_until_parked();
    for raw_clipboard in [true, false] {
        visual.update(|window, cx| {
            reader.run_webp_paste_follow_up(raw_clipboard, &png, &source, &root, window, cx);
        });
        visual.run_until_parked();
        let (input, pasted) = visual.read(|cx| {
            let input = reader.source_input(cx).unwrap();
            let value = input.read(cx).value().to_string();
            (input, value)
        });
        let last = pasted
            .rsplit("![[")
            .next()
            .unwrap()
            .split("]]")
            .next()
            .unwrap();
        assert!(last.ends_with(".webp"), "actual converted embed: {pasted}");
        let attachment = if last.contains('/') {
            root.join(last)
        } else {
            root.join("attachments").join(last)
        };
        let bytes = std::fs::read(&attachment).unwrap();
        assert_eq!(
            image::guess_format(&bytes).unwrap(),
            image::ImageFormat::WebP
        );
        visual.update(|window, cx| window.simulate_next_frame(cx));
        visual.run_until_parked();
        let relative = okilum_core::vault::note_path(attachment.strip_prefix(&root).unwrap());
        assert!(
            visual
                .debug_bounds(format!("paste-saved-path-{relative}").leak())
                .is_some(),
            "the actual converted/collision-safe path is visible after saving"
        );
        assert!(
            visual.debug_bounds("reveal-saved-attachment").is_some(),
            "the receipt offers the platform file-manager action"
        );
        visual.dispatch_action(gpui_component::input::Undo);
        visual.run_until_parked();
        assert_ne!(
            input.read_with(visual, |i, _| i.value().to_string()),
            pasted,
            "Undo changed the actual paste"
        );
        assert_eq!(
            std::fs::read(&attachment).unwrap(),
            bytes,
            "Undo must retain the image"
        );
        visual.dispatch_action(gpui_component::input::Redo);
        visual.run_until_parked();
        assert_eq!(
            input.read_with(visual, |i, _| i.value().to_string()),
            pasted
        );
        assert_eq!(
            std::fs::read(&source).unwrap(),
            png,
            "external import source is untouched"
        );
        assert_eq!(std::fs::read(&attachment).unwrap(), bytes);
    }
    assert_eq!(
        std::fs::read_dir(root.join("attachments")).unwrap().count(),
        4,
        "two WebP files and two requested originals"
    );
}

#[gpui::test]
fn completed_drop_updates_inventory_without_waiting_for_native_events(cx: &mut TestAppContext) {
    check_drop(cx, false);
}

#[gpui::test]
fn completed_quick_drop_updates_inventory_without_waiting_for_native_events(
    cx: &mut TestAppContext,
) {
    check_drop(cx, true);
}

fn check_drop(cx: &mut TestAppContext, quick: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("attachments")).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n\n").unwrap();
    let original = temp.path().join("dropped.png");
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    std::fs::write(&original, png.into_inner()).unwrap();
    let (reader, visual) = PasteJobsReader::open_note_path(
        cx,
        (!quick).then(|| root.clone()),
        Some(root.join("note.md")),
        None,
        temp.path(),
    );
    visual.run_until_parked();
    // Withhold OS delivery: a completed local write must publish its
    // known endpoints, even if Syncthing/native notifications lag.
    let held_watcher = visual.update(|window, cx| {
        reader.take_watcher_open_live_and_drop_paths(vec![original.clone()], window, cx)
    });
    visual.run_until_parked();
    visual.read(|cx| {
        let source = reader.source_input(cx).unwrap().read(cx).value();
        let copied: Vec<_> = std::fs::read_dir(root.join("attachments"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(copied.len(), 1, "DROP_CONTROL1742: real copy must complete");
        assert_eq!(copied[0].extension().unwrap(), "webp");
        let converted = image::open(&copied[0]).unwrap();
        assert_eq!((converted.width(), converted.height()), (2, 2));
        assert_eq!(image::open(&original).unwrap().width(), 2);
        assert!(
            source.contains("![["),
            "DROP_CONTROL1742: real drop must insert its embed"
        );
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    loop {
        visual.run_until_parked();
        let ready = visual.read(|cx| {
            let source = reader.source_input(cx).unwrap().read(cx).value();
            let has_file = std::fs::read_dir(root.join("attachments"))
                .unwrap()
                .next()
                .is_some();
            let admitted = reader.has_admitted_attachment(cx);
            has_file && source.contains("![[") && admitted
        });
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "DROP_REFRESH1742: copied attachment was not published without native hints"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    visual.read(|cx| {
        assert_eq!(reader.single_file(cx), quick);
        assert!(reader.source_live_preview(cx));
        let source = reader.source_input(cx).unwrap().read(cx).value();
        let rendered = reader.render_source("note.md", &source, cx);
        assert!(
            rendered.contains("file://") && !okilum_core::render::has_unavailable_images(&rendered)
        );
        assert_eq!(reader.current_rel(cx), "note.md");
    });
    drop(held_watcher);
}
