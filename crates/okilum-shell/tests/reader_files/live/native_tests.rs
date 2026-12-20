use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_fixture::{test_init, EditorReader, EditorRef, Opts};
use okilum_shell_platform::pdf_engine;
use std::{path::Path, time::Duration};

fn reader_window<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (EditorReader, &'a mut VisualTestContext) {
    cx.executor().allow_parking();
    cx.update(test_init);
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.to_path_buf()),
            defer_loading: true,
            session_directory: Some(root.join("state")),
            panel_settings_override: Some(root.join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    (reader, visual)
}
#[track_caller]
fn settle(
    visual: &mut VisualTestContext,
    reader: &EditorReader,
    done: impl Fn(&EditorRef<'_>, &App, &std::collections::HashMap<&str, Bounds<Pixels>>) -> bool,
) {
    let start = std::time::Instant::now();
    loop {
        // OS notifications run on a real thread; the debounce timer uses
        // GPUI's independently controlled test clock.
        visual.executor().advance_clock(Duration::from_millis(50));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        let bounds: std::collections::HashMap<_, _> = [
            "reader-block-image",
            "reader-image-unreadable",
            "reader-file-unavailable",
        ]
        .into_iter()
        .filter_map(|id| visual.debug_bounds(id).map(|bounds| (id, bounds)))
        .collect();
        if reader.read_with(visual, |reader| done(reader, reader.cx(), &bounds)) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "native preview update did not arrive; bounds={bounds:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn replace(root: &Path, name: &str, bytes: &[u8]) {
    let temp = root.join("incoming.tmp");
    std::fs::write(&temp, bytes).unwrap();
    // std::fs::rename cannot overwrite on Windows; the gap also models Sync.
    std::fs::remove_file(root.join(name)).unwrap();
    std::fs::rename(temp, root.join(name)).unwrap();
}

#[gpui::test]
fn native_pdf_notifications_reload_corruption_replacement_and_restore(cx: &mut TestAppContext) {
    fn center_pixel(image: &RenderImage) -> &[u8] {
        let size = image.size(0);
        let offset = ((size.height.0 / 2 * size.width.0 + size.width.0 / 2) * 4) as usize;
        &image.as_bytes(0).unwrap()[offset..offset + 4]
    }
    let dir = crate::reader_temp::directory(cx);
    let path = dir.join("doc.pdf");
    let one = pdf_engine::fixture::pdf(&[(300., 300., [1., 0., 0.])]);
    std::fs::write(&path, &one).unwrap();
    let (reader, visual) = reader_window(cx, &dir);
    // #4058: without a staged PDFium the viewer only shows its unreadable
    // state, and the first wait timed out as a missing notification.
    if let Err(error) = pdf_engine::with_engine(|_| ()) {
        panic!(
            "PDFium is not available ({error:?}); searched {:?}. Stage it with \
             `python3 scripts/pdfium-setup.py linux-x64 <target>/debug \
             <target>/debug/pdfium-licenses` and set OKILUM_PDFIUM_TEST_LIBRARY \
             to that libpdfium.so, as scripts/ci/shell-full.sh does",
            pdf_engine::library_location().search_paths()
        );
    }
    reader.update_in(visual, |reader, window| {
        reader.preview_file("doc.pdf", window)
    });
    settle(visual, &reader, |r, cx, _| {
        let pdf = r.pdf_viewer().unwrap().read(cx);
        pdf.page_count() == Some(1) && pdf.cached_page_image(0).is_some()
    });
    let viewer = reader.read_with(visual, |r| r.pdf_viewer().unwrap().clone());
    let old_image = viewer.read_with(visual, |v, _| v.cached_page_image(0).unwrap());
    assert_eq!(center_pixel(&old_image), [0, 0, 255, 255]);
    visual.update(|window, _| {
        assert!(
            window.has_image_atlas_entry(&old_image),
            "painted PDF positive control"
        );
    });
    reader.read_with(visual, |r| {
        assert!(!r.has_watcher(), "works without a recursive vault watcher");
        assert!(r.has_subscription(), "native subscription positive control");
    });
    // The replacement has the same page count, byte size and mtime. Frame
    // polling cannot discover it through the old metadata revision check;
    // native notification must evict the red pixels and paint blue pixels.
    let blue = pdf_engine::fixture::pdf(&[(300., 300., [0., 0., 1.])]);
    assert_eq!(blue.len(), one.len());
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    let replacement = dir.join("same-count.tmp");
    std::fs::write(&replacement, &blue).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp);
    settle(visual, &reader, |r, cx, _| {
        let pdf = r.pdf_viewer().unwrap().read(cx);
        pdf.page_count() == Some(1)
            && pdf.cached_page_image(0).is_some_and(|image| {
                image.id != old_image.id && center_pixel(&image) == [255, 0, 0, 255]
            })
    });
    visual.update(|window, _| {
        assert!(
            !window.has_image_atlas_entry(&old_image),
            "replaced PDF pixels leave atlas"
        );
    });
    std::fs::write(&path, b"corrupt incoming PDF").unwrap();
    settle(visual, &reader, |r, cx, _| {
        !r.pdf_viewer().unwrap().read(cx).is_available()
    });
    let two = pdf_engine::fixture::pdf(&[(300., 300., [0., 1., 0.]), (300., 300., [0., 0., 1.])]);
    replace(&dir, "doc.pdf", &two);
    settle(visual, &reader, |r, cx, _| {
        r.pdf_viewer().unwrap().read(cx).page_count() == Some(2)
    });
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    let fresh = dir.join("incoming.tmp");
    std::fs::write(&fresh, vec![b'x'; two.len()]).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&fresh)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&fresh, &path).unwrap();
    settle(visual, &reader, |r, cx, _| {
        !r.pdf_viewer().unwrap().read(cx).is_available()
    });
    std::fs::remove_file(&path).unwrap();
    settle(visual, &reader, |r, _, _| r.unavailable());
    std::fs::write(&path, &one).unwrap();
    settle(visual, &reader, |r, cx, _| {
        !r.unavailable() && r.pdf_viewer().unwrap().read(cx).page_count() == Some(1)
    });
    reader.read_with(visual, |r| {
        assert_eq!(r.selected_file(), "doc.pdf");
        assert_eq!(r.history(), ["doc.pdf"]);
        assert_eq!(
            *r.pdf_viewer().unwrap(),
            viewer,
            "refresh preserves the selected viewer"
        );
    });
    assert_eq!(std::fs::read(path).unwrap(), one);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[gpui::test]
fn issue2984_native_heic_preview_reports_errors_and_refreshes_assets(cx: &mut TestAppContext) {
    let dir = crate::reader_temp::directory(cx);
    let path = dir.join("image.HEIF");
    let first = include_bytes!("../../../../okilum-core/tests/fixtures/viewers/images/still.heic");
    let rotated =
        include_bytes!("../../../../okilum-core/tests/fixtures/viewers/images/rotated.heic");
    std::fs::write(&path, first).unwrap();
    let (reader, visual) = reader_window(cx, &dir);
    reader.update_in(visual, |r, window| r.preview_file("image.HEIF", window));
    settle(visual, &reader, |_, _, bounds| {
        bounds
            .get("reader-block-image")
            .is_some_and(|b| (b.size.height - px(48.)).abs() < px(1.))
    });
    reader.read_with(visual, |r| {
        // #3064: a macOS Quick Look thumbnail would draw the same 48 px
        // block, then never show the decoder's unreadable-image message.
        assert!(
            !r.has_thumbnail(),
            "HEIC uses the image viewer's decoder, not Quick Look"
        );
    });
    std::fs::write(&path, b"broken HEIC").unwrap();
    settle(visual, &reader, |_, _, bounds| {
        bounds.contains_key("reader-image-unreadable")
    });
    replace(&dir, "image.HEIF", rotated);
    settle(visual, &reader, |_, _, bounds| {
        !bounds.contains_key("reader-image-unreadable")
            && bounds
                .get("reader-block-image")
                .is_some_and(|b| (b.size.height - px(64.)).abs() < px(1.))
    });
    assert_eq!(std::fs::read(&path).unwrap(), rotated);
    std::fs::remove_file(&path).unwrap();
    settle(visual, &reader, |r, _, _| r.unavailable());
    std::fs::write(&path, first).unwrap();
    settle(visual, &reader, |r, _, bounds| {
        !r.unavailable()
            && bounds
                .get("reader-block-image")
                .is_some_and(|b| (b.size.height - px(48.)).abs() < px(1.))
    });
}

fn svg(width: usize, height: usize, color: &str) -> Vec<u8> {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}"><rect width="{width}" height="{height}" fill="{color}"/></svg>"#).into_bytes()
}
#[gpui::test]
fn native_image_notifications_evict_cached_pixels_and_recover(cx: &mut TestAppContext) {
    let dir = crate::reader_temp::directory(cx);
    let path = dir.join("image.svg");
    let first = svg(300, 150, "red");
    std::fs::write(&path, &first).unwrap();
    let (reader, visual) = reader_window(cx, &dir);
    reader.update_in(visual, |r, window| r.preview_file("image.svg", window));
    settle(visual, &reader, |_, _, v| {
        v.get("reader-block-image")
            .is_some_and(|b| (b.size.height - px(150.)).abs() < px(1.))
    });
    let cache = reader.read_with(visual, |r| r.image_cache());
    assert_eq!(
        cache.read_with(visual, |c, _| c.len()),
        1,
        "decoded-image positive control"
    );
    std::fs::write(&path, b"not an image").unwrap();
    settle(visual, &reader, |_, _, v| {
        v.get("reader-image-unreadable").is_some()
    });
    let last = svg(400, 400, "blue");
    replace(&dir, "image.svg", &last);
    settle(visual, &reader, |_, _, v| {
        v.get("reader-block-image")
            .is_some_and(|b| (b.size.height - px(400.)).abs() < px(1.))
    });
    std::fs::remove_file(&path).unwrap();
    settle(visual, &reader, |r, _, _| r.unavailable());
    std::fs::write(&path, &first).unwrap();
    settle(visual, &reader, |r, _, v| {
        !r.unavailable()
            && v.get("reader-block-image")
                .is_some_and(|b| (b.size.height - px(150.)).abs() < px(1.))
    });
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_path = outside.path().join("outside.svg");
        std::fs::write(&outside_path, &last).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&outside_path, &path).unwrap();
        settle(visual, &reader, |r, _, _| r.unavailable());
        assert_eq!(std::fs::read(&outside_path).unwrap(), last);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, &first).unwrap();
        settle(visual, &reader, |r, _, v| {
            !r.unavailable()
                && v.get("reader-block-image")
                    .is_some_and(|b| (b.size.height - px(150.)).abs() < px(1.))
        });
    }
    let old_identity = reader.read_with(visual, |r| r.live_identity());
    std::fs::write(dir.join("other.svg"), &last).unwrap();
    reader.update_in(visual, |r, window| r.preview_file("other.svg", window));
    std::fs::write(&path, b"old selection changed").unwrap();
    settle(visual, &reader, |r, _, v| {
        r.selected_file() == "other.svg"
            && v.get("reader-block-image")
                .is_some_and(|b| (b.size.height - px(400.)).abs() < px(1.))
    });
    assert!(
        old_identity.upgrade().is_none(),
        "old selection and observer task released"
    );
    assert_eq!(std::fs::read(dir.join("other.svg")).unwrap(), last);
}
