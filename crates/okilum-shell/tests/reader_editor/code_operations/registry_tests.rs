use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::{EditorState, Redo, Undo};
use okilum_shell::reader_editor_code_operations_fixture::{self as fixture, CodeOpsReader, Launch};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use std::rc::Rc;
use std::time::Duration;

struct Fixture {
    reader: CodeOpsReader,
    input: Entity<EditorState>,
    directory: tempfile::TempDir,
}

fn open_file<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
    name: &str,
) -> (Fixture, &'a mut VisualTestContext) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let file = root.join(name);
    std::fs::write(&file, text).unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install_ui_state(&directory.path().join("state"), cx);
    });
    let (reader, visual) = CodeOpsReader::open(
        Launch {
            vault: Some(root),
            note: Some(name.into()),
            index_dir: Some(directory.path().join("index")),
            session_directory: Some(directory.path().join("session")),
            panel_settings_override: Some(directory.path().join("panels.json")),
            ..Launch::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1100.), px(800.)));
    visual.run_until_parked();
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    let input = visual.update(|_, cx| reader.source_input(cx).expect("source editor"));
    (
        Fixture {
            reader,
            input,
            directory,
        },
        visual,
    )
}

/// A new editor can get the memory of a released one. Replacing the state in
/// place makes that certain, instead of leaving it to the allocator (#4178).
#[gpui::test]
fn source_stamp_of_a_new_editor_differs_in_reused_memory(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let visual = cx.add_empty_window();
    let input = visual.update(|window, cx| cx.new(|cx| EditorState::new(window, cx)));
    input.update_in(visual, |input, window, cx| {
        let old = input.source_stamp();
        *input = EditorState::new(window, cx);
        let new = input.source_stamp();
        assert_eq!(new.generation, old.generation);
        assert_ne!(new.document, old.document);
    });
}

#[gpui::test]
fn edit2804_read_releases_editor_before_focus_lookup_and_preserves_history(
    cx: &mut TestAppContext,
) {
    let original = format!(
        "<html>\r\n<script>function value() {{ return 1; }}</script>\r\n{}\r\n</html>\r\n",
        "<p>שלום🙂 e\u{301} keeps exact source bytes</p>\r\n".repeat(7_000)
    );
    assert!(original.len() > 256 * 1024);
    let (f, visual) = open_file(cx, &original, "registry.html");
    visual.executor().advance_clock(Duration::from_millis(200));
    visual.run_until_parked();
    let prefix = "<!-- local שלום🙂 -->\r\n";
    f.input.update_in(visual, |input, window, cx| {
        assert!(input.replace_source_edits(&[(0..0, prefix.into())], 0..0, window, cx));
        let at = prefix.find("שלום").unwrap();
        input.set_selected_range(at..at + "שלום".len(), cx);
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(2100));
    visual.run_until_parked();
    let prepared = format!("{prefix}{original}");
    assert_eq!(
        f.input.read_with(visual, |i, _| i.value().to_string()),
        prepared
    );
    assert!(!f.input.read_with(visual, |i, _| i.highlighting_pending()));
    let selected = f.input.read_with(visual, |i, _| i.selected_range());
    let stamp = f.input.read_with(visual, |i, _| i.source_stamp());
    let released = Rc::new(std::cell::Cell::new(0));
    let seen = released.clone();
    let _release = f.input.update(visual, |_, cx| {
        cx.on_release(move |_, _| seen.set(seen.get() + 1))
    });
    let Fixture {
        reader,
        input,
        directory,
    } = f;
    let old_id = input.entity_id();
    let weak = input.downgrade();
    drop(input);
    visual.update(|window, cx| reader.toggle_source(window, cx));
    for _ in 0..3 {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(!reader.editing_is_some(cx));
        assert!(reader.retained_edit_is_some(cx));
    });
    // Do not call focused_input(): the getter used to hide the owning cache
    // by clearing it. Normal unmount/effect cleanup must release the entity.
    assert!(
        weak.upgrade().is_none(),
        "removed source editor retained before focus lookup"
    );
    weak.assert_released();
    assert_eq!(
        released.get(),
        1,
        "actual editor release callback must fire"
    );
    let path = directory.path().join("vault/registry.html");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), prepared);

    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(200));
    visual.run_until_parked();
    let next = visual.update(|_, cx| {
        let input = reader.source_input(cx).unwrap();
        assert_ne!(input.entity_id(), old_id);
        assert_ne!(input.read(cx).source_stamp().document, stamp.document);
        assert_eq!(input.read(cx).value().as_ref(), prepared);
        assert_eq!(input.read(cx).selected_range(), selected);
        input
    });
    visual.dispatch_action(Undo);
    visual.run_until_parked();
    assert_eq!(
        next.read_with(visual, |i, _| i.value().to_string()),
        original
    );
    visual.dispatch_action(Redo);
    visual.run_until_parked();
    assert_eq!(
        next.read_with(visual, |i, _| i.value().to_string()),
        prepared
    );
}
