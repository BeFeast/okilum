//! GPUI batch tests, moved from `okilum-shell/src/reader_batch.rs`.
use gpui::{px, size, Modifiers, TestAppContext};
use okilum_shell::reader_integration_exports::{bind_keys, test_init, Opts, Reader, Root};

#[gpui::test]
fn issue2681_mounted_modified_clicks_select_without_opening_and_show_batch_actions(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    for path in ["A.md", "B.md", "C.md", "Home.md"] {
        std::fs::write(root.join(path), format!("# {path}\r\n")).unwrap();
    }
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Home.md".into()),
                    index_dir: Some(temp.path().join("index")),
                    session_directory: Some(temp.path().join("state")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    let reader = reader.unwrap();
    visual.simulate_resize(size(px(1200.), px(900.)));
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        r.reveal_in_tree("A.md", window, cx);
    });
    visual.run_until_parked();
    let toggle = Modifiers {
        control: !cfg!(target_os = "macos"),
        platform: cfg!(target_os = "macos"),
        ..Default::default()
    };
    let a = visual.debug_bounds("tree-row-A.md").expect("A visible");
    visual.simulate_click(a.center(), Modifiers::default());
    visual.run_until_parked();
    let b = visual.debug_bounds("tree-row-B.md").expect("B visible");
    visual.simulate_click(b.center(), toggle);
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.tree.selected_paths(), ["A.md", "B.md"]);
        assert_eq!(r.pane.current_rel, "A.md", "modified click must not open B");
    });
    for id in ["batch-move", "batch-rename", "batch-trash"] {
        assert!(visual.debug_bounds(id).is_some(), "missing {id}");
    }
    let c = visual.debug_bounds("tree-row-C.md").unwrap();
    visual.simulate_click(
        c.center(),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.tree.selected_paths(), ["B.md", "C.md"])
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.tree.selected_paths().is_empty()));
}
