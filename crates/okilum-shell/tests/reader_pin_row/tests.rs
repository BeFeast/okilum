use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::WindowExt as _;
use okilum_shell::reader_pin_row_fixture::{self as harness, PinReader, PIN_ROW_HEIGHT};
use std::path::{Path, PathBuf};

const FILES: [(&str, &str); 5] = [
    ("A.md", "# Alpha\n\nalpha body\n"),
    ("B.md", "# Beta\n\nbeta body\n"),
    ("Docs/C.md", "# Gamma\n\ngamma body\n"),
    ("notes.txt", "plain notes\n"),
    ("Folder/inner.md", "# Inner\n"),
];

fn vault(fixture: &Path) -> PathBuf {
    let root = fixture.join("vault");
    for (path, body) in FILES {
        std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        std::fs::write(root.join(path), body).unwrap();
    }
    root
}

fn init(cx: &mut TestAppContext) {
    cx.update(harness::init);
}

/// One Reader window on `root`, its state in `fixture` so a second launch
/// with the same arguments is a relaunch.
fn launch<'a>(
    cx: &'a mut TestAppContext,
    fixture: &Path,
    root: &Path,
    note: &str,
) -> (PinReader, &'a mut VisualTestContext) {
    PinReader::launch(cx, fixture, root, note)
}

/// Bounds from a freshly drawn frame: cached views do not replay debug bounds.
fn bounds(visual: &mut VisualTestContext, selector: &'static str) -> Option<Bounds<Pixels>> {
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.debug_bounds(selector)
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let target = bounds(visual, selector).unwrap_or_else(|| panic!("{selector} is drawn"));
    visual.simulate_click(target.center(), Modifiers::default());
    visual.run_until_parked();
}

/// Chooses Pin or Unpin in the open document's ⋯ menu. From no selection,
/// Up selects the last item (Close), then Move to Trash, then Pin.
fn pin_from_document_menu(visual: &mut VisualTestContext) {
    click(visual, "document-more");
    visual.simulate_keystrokes("up up up enter");
    visual.run_until_parked();
}

fn open(reader: &PinReader, visual: &mut VisualTestContext, rel: &str) {
    visual.update(|window, cx| reader.open_note(rel, window, cx));
    visual.run_until_parked();
    visual.update(|_, cx| assert_eq!(reader.selected_file(cx), rel));
}

/// #2789: Pin from the file's ⋯ menu puts the file in the row above the
/// document; it stays there while other notes and files open, a click opens
/// it, unsaved edits follow ordinary navigation, and the pins come back after
/// a relaunch.
///
/// Without the feature the first failing assertion is «Pin from the note
/// menu pins A.md»: the ⋯ menu has no Pin item, so Up Up Up Enter chooses
/// another item and nothing is pinned; with only the old store the row
/// assertions (`reader-pin-row`) fail as nothing draws it.
#[gpui::test]
fn pin_from_file_menu_keeps_the_file_in_the_row_across_navigation_and_relaunch(
    cx: &mut TestAppContext,
) {
    init(cx);
    let fixture = tempfile::tempdir().unwrap();
    let root = vault(fixture.path());
    {
        let (reader, visual) = launch(cx, fixture.path(), &root, "A.md");
        assert!(
            bounds(visual, "reader-pin-row").is_none(),
            "control: no pins, no row"
        );
        assert!(
            bounds(visual, "document-header").is_some(),
            "note header drawn"
        );

        // Pin the open note from its ⋯ menu.
        pin_from_document_menu(visual);
        visual.update(|_, cx| {
            assert!(
                reader.is_pinned("A.md", cx),
                "Pin from the note menu pins A.md"
            );
            assert_eq!(reader.selected_file(cx), "A.md", "pinning opens nothing");
        });
        let row = bounds(visual, "reader-pin-row").expect("the pinned row is drawn");
        let chip = bounds(visual, "reader-pin-A.md").expect("A.md is in the row");
        let header = bounds(visual, "document-header").unwrap();
        assert!(
            row.bottom() <= header.top() + px(0.5),
            "row sits above the header"
        );
        assert!(row.contains(&chip.center()));
        assert_eq!(row.size.height, px(PIN_ROW_HEIGHT));

        // Navigate elsewhere: the pin stays one click away.
        open(&reader, visual, "B.md");
        assert!(
            bounds(visual, "reader-pin-A.md").is_some(),
            "A stays pinned on B"
        );
        open(&reader, visual, "notes.txt");
        assert!(
            bounds(visual, "reader-pin-A.md").is_some(),
            "A stays on a file"
        );

        // A plain file is pinned from the file viewer's ⋯ menu.
        pin_from_document_menu(visual);
        visual.update(|_, cx| {
            assert!(reader.is_pinned("notes.txt", cx), "Pin from the file menu");
            assert_eq!(
                reader
                    .pinned_files(cx)
                    .iter()
                    .map(|p| p.path.as_str())
                    .collect::<Vec<_>>(),
                ["A.md", "notes.txt"],
                "pin order"
            );
        });

        // A click on a pin opens it; the row is the same afterwards.
        click(visual, "reader-pin-A.md");
        visual.update(|_, cx| assert_eq!(reader.selected_file(cx), "A.md"));
        click(visual, "reader-pin-notes.txt");
        visual.update(|_, cx| assert_eq!(reader.selected_file(cx), "notes.txt"));

        // Unsaved edits: leaving B through a pin is ordinary navigation, so
        // the edit is saved as on any other switch and nothing is discarded.
        #[cfg(any(unix, windows))]
        {
            open(&reader, visual, "B.md");
            visual.update(|window, cx| reader.edit_source(window, cx));
            visual.run_until_parked();
            visual.simulate_input("pinned draft sentinel ");
            visual.run_until_parked();
            visual.update(|_, cx| assert!(reader.source_is_dirty(cx), "control: dirty"));
            assert!(
                !std::fs::read_to_string(root.join("B.md"))
                    .unwrap()
                    .contains("pinned draft sentinel"),
                "control: the edit is not on disk yet"
            );
            click(visual, "reader-pin-A.md");
            let on_disk = std::fs::read_to_string(root.join("B.md"))
                .unwrap()
                .contains("pinned draft sentinel");
            let kept = visual
                .update(|_, cx| reader.selected_file(cx) == "B.md" && reader.source_is_dirty(cx));
            assert!(on_disk || kept, "the unsaved edit is saved or still open");
            if on_disk {
                visual.update(|_, cx| assert_eq!(reader.selected_file(cx), "A.md"));
            }
        }

        // The Pinned menu (#1517) reads the same pins.
        visual.update(|_, cx| {
            let listed = reader.pinned_menu(cx);
            assert!(listed.contains(&"A.md".to_owned()), "{listed:?}");
        });
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
    }

    // Relaunch on the same vault and state: the pins and the row are back.
    let (reader, visual) = launch(cx, fixture.path(), &root, "B.md");
    visual.update(|_, cx| {
        assert!(reader.is_pinned("A.md", cx) && reader.is_pinned("notes.txt", cx));
    });
    assert!(
        bounds(visual, "reader-pin-row").is_some(),
        "row after relaunch"
    );
    assert!(bounds(visual, "reader-pin-A.md").is_some());
    click(visual, "reader-pin-A.md");
    visual.update(|_, cx| assert_eq!(reader.selected_file(cx), "A.md"));

    // Unpin from the open note's ⋯ menu, then from the row's ×.
    pin_from_document_menu(visual);
    visual.update(|_, cx| assert!(!reader.is_pinned("A.md", cx), "Unpin"));
    assert!(bounds(visual, "reader-pin-A.md").is_none());
    click(visual, "reader-unpin-notes.txt");
    visual.update(|_, cx| assert!(reader.pins(cx).is_empty()));
    assert!(
        bounds(visual, "reader-pin-row").is_none(),
        "no pins, no row"
    );
    visual.update(|_, cx| assert_eq!(reader.selected_file(cx), "A.md"));
}

/// #2789: a pinned file deleted or moved out of the vault outside Okilum
/// stays in the row, marked missing, until removed. A rename inside the
/// vault is a verified move and the pin follows it. The Pinned menu leaves it out, and a click
/// on it opens nothing. Pinned folders stay out of the row.
///
/// Without the fix the pruning of a complete inventory drops the pin
/// silently: «the vanished pin stays» fails.
#[gpui::test]
fn a_pin_moved_or_deleted_elsewhere_shows_as_missing_until_removed(cx: &mut TestAppContext) {
    init(cx);
    let fixture = tempfile::tempdir().unwrap();
    let root = vault(fixture.path());
    let (reader, visual) = launch(cx, fixture.path(), &root, "A.md");
    visual.update(|_, cx| {
        assert!(reader.inventory_complete(cx), "control: complete inventory");
        reader.toggle_pin("Docs/C.md", cx);
        reader.toggle_pin("Folder", cx);
        reader.toggle_pin("B.md", cx);
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let pins = reader.pinned_files(cx);
        assert_eq!(
            pins.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(),
            ["Docs/C.md", "B.md"],
            "a pinned folder stays in the Pinned menu only"
        );
        assert!(pins.iter().all(|p| !p.missing), "control: all present");
    });

    // Renamed inside the vault outside Okilum: a verified move, so the pin
    // follows the file (docs/vault-move-map.md, 0c58d1565).
    std::fs::rename(root.join("Docs/C.md"), root.join("Docs/C renamed.md")).unwrap();
    visual.update(|window, cx| reader.refresh_inventory(window, cx));
    visual.run_until_parked();
    visual.update(|_, cx| {
        let pins = reader.pinned_files(cx);
        assert_eq!(
            pins.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(),
            ["Docs/C renamed.md", "B.md"],
            "the pin follows the rename"
        );
        assert!(pins.iter().all(|p| !p.missing), "{pins:?}");
    });

    // Moved out of the vault: nothing to follow, so the old path is gone
    // from the next inventory and the pin stays, marked missing (#2789).
    std::fs::rename(
        root.join("Docs/C renamed.md"),
        fixture.path().join("C renamed.md"),
    )
    .unwrap();
    visual.update(|window, cx| reader.refresh_inventory(window, cx));
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(
            !reader.in_inventory("Docs/C renamed.md", cx),
            "control: the inventory saw the move out"
        );
        assert!(
            reader.is_pinned("Docs/C renamed.md", cx),
            "the vanished pin stays"
        );
        let missing = reader.pinned_files(cx);
        assert!(
            missing
                .iter()
                .any(|p| p.path == "Docs/C renamed.md" && p.missing),
            "{missing:?}"
        );
        assert!(missing.iter().any(|p| p.path == "B.md" && !p.missing));
        let menu = reader.pinned_menu(cx);
        assert!(!menu.contains(&"Docs/C renamed.md".to_owned()), "{menu:?}");
        assert!(menu.contains(&"B.md".to_owned()), "control: {menu:?}");
    });
    assert!(
        bounds(visual, "reader-pin-Docs/C renamed.md").is_some(),
        "shown as missing"
    );
    click(visual, "reader-pin-Docs/C renamed.md");
    visual.update(|_, cx| assert_eq!(reader.selected_file(cx), "A.md"));
    visual.update(|window, cx| window.clear_notifications(cx));

    // Deleted outside Okilum: the same, and the × removes it.
    std::fs::remove_file(root.join("B.md")).unwrap();
    visual.update(|window, cx| reader.refresh_inventory(window, cx));
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(reader.pinned_files(cx).iter().all(|p| p.missing));
    });
    click(visual, "reader-unpin-B.md");
    click(visual, "reader-unpin-Docs/C renamed.md");
    visual.update(|_, cx| {
        assert_eq!(reader.pins(cx), ["Folder"], "only the folder pin is left");
        assert!(reader.pinned_files(cx).is_empty());
    });
    assert!(bounds(visual, "reader-pin-row").is_none());
}

/// #2789: many pins keep one row of fixed height that never pushes the
/// document off screen; the first pins stay clickable.
#[gpui::test]
fn many_pins_keep_one_usable_row(cx: &mut TestAppContext) {
    init(cx);
    let fixture = tempfile::tempdir().unwrap();
    let root = vault(fixture.path());
    for i in 0..40 {
        std::fs::write(
            root.join(format!("Many {i:02} with a long descriptive name.md")),
            "# Many\n",
        )
        .unwrap();
    }
    let (reader, visual) = launch(cx, fixture.path(), &root, "A.md");
    visual.update(|_, cx| {
        reader.toggle_pin("B.md", cx);
        for i in 0..40 {
            reader.toggle_pin(&format!("Many {i:02} with a long descriptive name.md"), cx);
        }
    });
    visual.run_until_parked();
    let row = bounds(visual, "reader-pin-row").unwrap();
    let header = bounds(visual, "document-header").unwrap();
    let window = visual.update(|window, _| window.viewport_size());
    assert_eq!(row.size.height, px(PIN_ROW_HEIGHT), "one row");
    assert!(row.right() <= window.width + px(0.5), "row fits the window");
    assert!(header.top() >= row.bottom() - px(0.5) && header.bottom() < window.height);
    click(visual, "reader-pin-B.md");
    visual.update(|_, cx| assert_eq!(reader.selected_file(cx), "B.md"));
}

/// #2789: a single file opened without its vault has no pins, so no Pin item
/// and no row, even when the folder's saved state lists pins.
#[gpui::test]
fn a_single_file_has_no_pins(cx: &mut TestAppContext) {
    init(cx);
    let fixture = tempfile::tempdir().unwrap();
    let root = vault(fixture.path());
    // Control: the same item exists for a vault.
    {
        let (reader, visual) = launch(cx, fixture.path(), &root, "A.md");
        visual.update(|_, cx| assert!(reader.has_pin_menu_item("A.md", cx)));
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
    }
    let (reader, visual) = PinReader::launch_single_file(
        cx,
        root.join("A.md"),
        fixture.path().join("single-state"),
        fixture.path().join("panels.json"),
    );
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(reader.single_file(cx), "control: single-file mode");
        reader.set_pins(vec!["A.md".into()], cx);
    });
    visual.update(|_, cx| assert!(!reader.has_pin_menu_item("A.md", cx)));
    visual.update(|_, cx| assert!(reader.pinned_files(cx).is_empty()));
    assert!(bounds(visual, "reader-pin-row").is_none());
}
