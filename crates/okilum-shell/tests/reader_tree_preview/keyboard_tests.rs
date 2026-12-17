//! #2988: real key dispatch, not direct calls to activation/rename callbacks.
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_tree_preview_fixture::TreeKeyboardReader;
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

#[gpui::test]
fn issue2988_return_opens_focused_attachments_and_retains_note_folder_rename(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let (reader, visual) = TreeKeyboardReader::mount(cx, directory.path());
    reader.focus_reader(visual);
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-shift-l"
    } else {
        "ctrl-shift-l"
    });
    visual.run_until_parked();
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("Start.md"));
    visual.update(|window, cx| {
        assert!(
            reader.tree_focused_app(window, cx),
            "keyboard entry into the Tree"
        );
    });
    visual.simulate_keystrokes("up up");
    visual.run_until_parked();
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("Alpha.bmp"));
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("Beta.jpg"));
    assert_eq!(
        reader.current_rel(visual),
        "Start.md",
        "arrows only move the cursor"
    );
    assert!(reader.file_preview_none(visual));
    visual.update(|window, cx| {
        assert!(reader.tree_focused_app(window, cx));
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(reader.selected_file(visual), "Beta.jpg");
    assert!(reader.preview_is_image(visual));
    assert!(!reader.renaming_active(visual));
    visual.update(|window, cx| {
        assert!(reader.tree_focused_app(window, cx));
        assert!(reader.notifications_empty_app(window, cx));
    });
    reader.focus_tree_path("Unknown.bin", visual);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(reader.selected_file(visual), "Unknown.bin");
    assert!(reader.preview_is_not_image(visual));
    assert!(!reader.renaming_active(visual));
    assert!(
        visual.opened_url().is_none(),
        "activation never launches another app"
    );
    for path in ["Start.md", "Folder"] {
        reader.focus_tree_path(path, visual);
        for key in ["enter", "f2"] {
            visual.simulate_keystrokes(key);
            visual.run_until_parked();
            assert!(reader.renaming_active(visual));
            visual.simulate_keystrokes("space");
            visual.run_until_parked();
            assert!(reader.renaming_active(visual), "Input owns Space");
            assert!(!reader.tree_preview_open(visual));
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
        }
    }
    visual.simulate_keystrokes("right right left left");
    visual.run_until_parked();
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("Folder"));
    assert!(reader.folder_collapsed("Folder", visual));
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-down"
    } else {
        "ctrl-down"
    });
    visual.run_until_parked();
    assert_eq!(reader.selected_file(visual), "Folder/@index.md");
    assert_eq!(
        std::fs::read_to_string(directory.path().join("vault/Start.md")).unwrap(),
        "# Start"
    );
    reader.teardown(visual, directory);
}

#[gpui::test]
fn issue2988_system_quick_look_refusal_falls_back_and_arrows_preview_without_navigation(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let (reader, visual) = TreeKeyboardReader::mount(cx, directory.path());
    reader.focus_tree_path("Alpha.bmp", visual);
    let calls = Rc::new(Cell::new(0));
    let calls_hook = calls.clone();
    reader.set_native_presenter(
        visual,
        Rc::new(move |_| {
            calls_hook.set(calls_hook.get() + 1);
            anyhow::bail!("Quick Look could not load this file")
        }),
    );
    let history = reader.navigation_history(visual);
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert_eq!(
        calls.get(),
        1,
        "the refused system provider was actually called"
    );
    assert!(visual.debug_bounds("tree-readonly-quick-look").is_some());
    assert!(
        visual.debug_bounds("quick-look-image").is_some(),
        "actual BMP preview is painted"
    );
    visual.update(|window, cx| {
        assert!(reader.tree_preview_open_app(cx));
        assert!(reader.tree_focused_app(window, cx));
        assert_eq!(reader.current_rel_app(cx), "Start.md");
        assert!(reader.file_preview_none_app(cx));
        assert_eq!(reader.navigation_history_app(cx), history);
        assert!(reader.notifications_empty_app(window, cx));
    });
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("Beta.jpg"));
    assert_eq!(
        reader.tree_preview_path(visual).as_deref(),
        Some("Beta.jpg")
    );
    assert_eq!(reader.current_rel(visual), "Start.md");
    assert_eq!(reader.navigation_history(visual), history);
    assert_eq!(
        calls.get(),
        1,
        "fallback session does not retry the unavailable system per arrow"
    );
    assert!(
        visual.debug_bounds("quick-look-image").is_some(),
        "actual JPEG preview is painted"
    );
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert!(visual.debug_bounds("tree-readonly-quick-look").is_none());
    visual.simulate_keystrokes("space escape");
    visual.run_until_parked();
    assert_eq!(
        calls.get(),
        2,
        "a new explicit preview may retry the system"
    );
    visual.update(|window, cx| {
        assert!(!reader.tree_preview_open_app(cx));
        assert_eq!(reader.current_rel_app(cx), "Start.md");
        assert!(reader.tree_focused_app(window, cx));
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(reader.selected_file(visual), "Beta.jpg");
    assert!(!reader.tree_preview_open(visual));
    for (name, original) in [("Alpha.bmp", "bitmap.bmp"), ("Beta.jpg", "photo.jpg")] {
        assert_eq!(
            std::fs::read(directory.path().join("vault").join(name)).unwrap(),
            std::fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../okilum-core/tests/fixtures/viewers/images")
                    .join(original)
            )
            .unwrap()
        );
    }
    reader.teardown(visual, directory);
}
