use super::*;
use ::core::prelude::v1::test;
use okilum_shell_viewers::reader_quick_look::test_support::{
    decoder, image_notice, inject, permits, relative_path, selected_path, DecodeResult, Decoder,
};
use std::cell::RefCell;

struct Fixture {
    reader: Entity<Reader>,
    root: PathBuf,
    directory: tempfile::TempDir,
}

fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }
}

fn png(path: &Path) {
    image::RgbaImage::from_pixel(8, 8, image::Rgba([21, 34, 55, 255]))
        .save(path)
        .unwrap();
}

fn opts(f: &Fixture, root: &Path) -> Opts {
    Opts {
        vault: Some(root.to_owned()),
        note: Some("Start.md".into()),
        session_directory: Some(f.directory.path().join("state")),
        index_dir: Some(f.directory.path().join("index")),
        panel_settings_override: Some(f.directory.path().join("panels.json")),
        ..Default::default()
    }
}

fn mount(cx: &mut TestAppContext, broken: bool) -> (Fixture, &mut VisualTestContext) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Start.md"), "# Saved\n\nOriginal Ω\n").unwrap();
    if broken {
        std::fs::write(root.join("Alpha.png"), b"invalid PNG").unwrap();
    } else {
        png(&root.join("Alpha.png"));
    }
    png(&root.join("Beta.png"));
    cx.update(|cx| {
        crate::test_init(cx);
        bind_keys(cx);
        reader_fonts::install(cx);
        reader_ui_state::install(&directory.path().join("state"), cx);
    });
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Start.md".into()),
                    session_directory: Some(directory.path().join("state")),
                    index_dir: Some(directory.path().join("index")),
                    panel_settings_override: Some(directory.path().join("panels.json")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(1400.), px(900.)));
    draw(visual);
    let fixture = Fixture {
        reader: reader.unwrap(),
        root: root.canonicalize().unwrap(),
        directory,
    };
    fixture.reader.read_with(visual, |reader, _| {
        assert!(reader.document_ready());
        assert_eq!(reader.pane.current_rel, "Start.md");
    });
    (fixture, visual)
}

fn select(f: &Fixture, rel: &str, visual: &mut VisualTestContext) {
    f.reader.update_in(visual, |reader, window, cx| {
        reader.reveal_in_tree(rel, window, cx);
        reader.tree.cursor = Some(rel.into());
        reader.tree_focus.focus(window, cx);
        cx.notify();
    });
    draw(visual);
    let selector = match rel {
        "Alpha.png" => "tree-row-Alpha.png",
        "Beta.png" => "tree-row-Beta.png",
        _ => panic!("unexpected fixture Tree selection"),
    };
    assert!(
        visual.debug_bounds(selector).is_some(),
        "actual Tree item painted"
    );
}

fn preview(f: &Fixture, visual: &mut VisualTestContext) -> Entity<readonly::Preview> {
    f.reader.read_with(visual, |reader, _| {
        assert!(reader.tree_preview.is_open());
        reader.tree_preview.preview.as_ref().unwrap().1.clone()
    })
}

#[gpui::test]
fn quicklook38_tree_space_arrows_close_preserve_dirty_source_and_undo(cx: &mut TestAppContext) {
    let (f, visual) = mount(cx, false);
    let original = std::fs::read_to_string(f.root.join("Start.md")).unwrap();
    let input = f.reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx);
        reader.pane.editing.as_ref().unwrap().input().clone()
    });
    draw(visual);
    input.update_in(visual, |input, window, cx| {
        input.replace_text_in_range(Some(0..0), "Draft Ω\n", window, cx);
    });
    draw(visual);
    let (history, history_ix, content, stamp, range) = f.reader.read_with(visual, |reader, cx| {
        assert!(reader.source_is_dirty(cx), "dirty draft positive control");
        assert!(reader.pane.file_preview.is_none());
        (
            reader.pane.navigation.history.clone(),
            reader.pane.navigation.history_ix,
            reader.pane.content.clone(),
            input.read(cx).source_stamp(),
            input.read(cx).selected_range(),
        )
    });
    select(&f, "Alpha.png", visual);
    visual.simulate_keystrokes("space");
    draw(visual);
    assert!(visual.debug_bounds("tree-readonly-quick-look").is_some());
    assert!(
        visual.debug_bounds("quick-look-image").is_some(),
        "real bounded PNG painted"
    );
    for (key, expected) in [("down", "Beta.png"), ("up", "Alpha.png")] {
        visual.simulate_keystrokes(key);
        draw(visual);
        f.reader.update_in(visual, |reader, window, cx| {
            assert_eq!(reader.tree.cursor.as_deref(), Some(expected));
            let (rel, preview) = reader.tree_preview.preview.as_ref().unwrap();
            assert_eq!(rel, expected);
            assert_eq!(selected_path(preview.read(cx)), f.root.join(expected));
            assert!(reader.tree_focus.is_focused(window));
        });
    }
    for key in ["space", "escape"] {
        visual.simulate_keystrokes(key);
        draw(visual);
        assert!(visual.debug_bounds("tree-readonly-quick-look").is_none());
        f.reader.update_in(visual, |reader, window, cx| {
            assert!(!reader.tree_preview.is_open());
            assert!(reader.tree_preview.preview.is_none());
            assert!(reader.tree_focus.is_focused(window));
            assert_eq!(reader.pane.current_rel, "Start.md");
            assert_eq!(reader.pane.navigation.history, history);
            assert_eq!(reader.pane.navigation.history_ix, history_ix);
            assert_eq!(reader.pane.content, content);
            assert!(reader.pane.file_preview.is_none());
            assert_eq!(reader.pane.editing.as_ref().unwrap().input(), &input);
            assert_eq!(
                input.read(cx).value().as_ref(),
                format!("Draft Ω\n{original}")
            );
            assert_eq!(input.read(cx).source_stamp(), stamp);
            assert_eq!(input.read(cx).selected_range(), range);
        });
        assert_eq!(
            std::fs::read_to_string(f.root.join("Start.md")).unwrap(),
            original
        );
        if key == "space" {
            visual.simulate_keystrokes("space");
            draw(visual);
            assert!(visual.debug_bounds("tree-readonly-quick-look").is_some());
        }
    }
    input.update_in(visual, |input, window, cx| {
        gpui::Focusable::focus_handle(input, cx).focus(window, cx);
    });
    visual.dispatch_action(gpui_component::input::Undo);
    draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.value().as_ref(), original)
    });
    visual.dispatch_action(gpui_component::input::Redo);
    draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.value().as_ref(), format!("Draft Ω\n{original}"));
    });
}

#[gpui::test]
fn quicklook38_actual_retry_click_uses_captured_path_without_navigation(cx: &mut TestAppContext) {
    let (f, visual) = mount(cx, true);
    let saved = std::fs::read(f.root.join("Start.md")).unwrap();
    let history = f
        .reader
        .read_with(visual, |reader, _| reader.pane.navigation.history.clone());
    let paths = Rc::new(RefCell::new(Vec::new()));
    let capture = paths.clone();
    let real = decoder();
    let record: Decoder = Rc::new(move |path, kind, ticket, cx| {
        capture.borrow_mut().push(path.clone());
        real(path, kind, ticket, cx)
    });
    let path = reader_files::checked_path(&f.root, "Alpha.png").unwrap();
    let _reset = inject(path.clone(), record);
    select(&f, "Alpha.png", visual);
    visual.simulate_keystrokes("space");
    draw(visual);
    let retry = visual
        .debug_bounds("quick-look-retry")
        .expect("actual decode failure exposes painted Retry");
    assert_eq!(&*paths.borrow(), std::slice::from_ref(&path));
    png(&path);
    // A changed Tree cursor is not a new preview selection. Retry must use
    // its captured selection, rather than read this unrelated cursor.
    f.reader.update_in(visual, |reader, _, cx| {
        reader.tree.cursor = Some("Beta.png".into());
        cx.notify();
    });
    visual.simulate_click(retry.center(), Modifiers::default());
    draw(visual);
    assert_eq!(&*paths.borrow(), &[path.clone(), path]);
    assert!(
        visual.debug_bounds("quick-look-image").is_some(),
        "real repaired PNG positive control"
    );
    assert!(visual.debug_bounds("quick-look-retry").is_none());
    preview(&f, visual).read_with(visual, |preview, _| {
        assert_eq!(relative_path(preview), "Alpha.png");
        assert!(image_notice(preview).is_some());
    });
    f.reader.read_with(visual, |reader, _| {
        assert_eq!(reader.pane.current_rel, "Start.md");
        assert_eq!(reader.pane.navigation.history, history);
        assert!(reader.pane.file_preview.is_none());
    });
    assert_eq!(std::fs::read(f.root.join("Start.md")).unwrap(), saved);
}

struct Held {
    path: PathBuf,
    ticket: Arc<std::sync::atomic::AtomicBool>,
    complete: async_channel::Sender<DecodeResult>,
}

fn held() -> (Decoder, Rc<RefCell<Vec<Held>>>) {
    let requests = Rc::new(RefCell::new(Vec::new()));
    let capture = requests.clone();
    let decoder: Decoder = Rc::new(move |path, _, ticket, cx| {
        let (complete, result) = async_channel::bounded(1);
        capture.borrow_mut().push(Held {
            path,
            ticket,
            complete,
        });
        cx.background_executor()
            .spawn(async move { result.recv().await.unwrap() })
    });
    (decoder, requests)
}

fn image_result(label: &str) -> DecodeResult {
    Ok((
        Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(1, 1),
        )])),
        label.into(),
    ))
}

#[gpui::test]
fn quicklook38_held_decode_close_and_accepted_root_rebind_refuse_stale_reply(
    cx: &mut TestAppContext,
) {
    let (f, visual) = mount(cx, false);
    let (decoder, requests) = held();
    let path = reader_files::checked_path(&f.root, "Alpha.png").unwrap();
    let _reset = inject(path.clone(), decoder.clone());
    select(&f, "Alpha.png", visual);
    visual.simulate_keystrokes("space");
    draw(visual);
    assert_eq!(requests.borrow().len(), 1, "Tree action reached decoder");
    assert!(visual.debug_bounds("tree-readonly-quick-look").is_some());
    let closed = preview(&f, visual).downgrade();
    assert!(permits(&requests.borrow()[0].ticket));
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(
        closed.upgrade().is_none(),
        "close drops the actual Tree-owned entity"
    );
    assert!(!permits(&requests.borrow()[0].ticket));
    let _ = requests.borrow()[0]
        .complete
        .try_send(image_result("closed stale"));
    draw(visual);
    assert!(visual.debug_bounds("tree-readonly-quick-look").is_none());

    let _reset = inject(path, decoder.clone());
    visual.simulate_keystrokes("space");
    draw(visual);
    assert_eq!(requests.borrow().len(), 2);
    let rebound = preview(&f, visual).downgrade();
    let next_root = f.directory.path().join("other-vault");
    std::fs::create_dir(&next_root).unwrap();
    std::fs::write(next_root.join("Start.md"), "# New root\n").unwrap();
    png(&next_root.join("Alpha.png"));
    let next_root = next_root.canonicalize().unwrap();
    f.reader.update_in(visual, |reader, window, cx| {
        reader.start_loading(opts(&f, &next_root), window, cx);
    });
    draw(visual);
    f.reader.read_with(visual, |reader, _| {
        assert!(
            reader.document_ready(),
            "accepted new-root publication positive control"
        );
        assert_eq!(reader.vault_root, next_root);
        assert!(!reader.tree_preview.is_open());
        assert!(reader.tree_preview.preview.is_none());
    });
    assert!(rebound.upgrade().is_none());
    assert!(!permits(&requests.borrow()[1].ticket));
    let next_path = reader_files::checked_path(&next_root, "Alpha.png").unwrap();
    let _reset = inject(next_path.clone(), decoder);
    select(&f, "Alpha.png", visual);
    visual.simulate_keystrokes("space");
    draw(visual);
    assert_eq!(requests.borrow().len(), 3);
    assert_eq!(requests.borrow()[2].path, next_path);
    requests.borrow()[2]
        .complete
        .try_send(image_result("fresh new root"))
        .unwrap();
    draw(visual);
    assert!(visual.debug_bounds("quick-look-image").is_some());
    let _ = requests.borrow()[1]
        .complete
        .try_send(image_result("rebound stale"));
    draw(visual);
    preview(&f, visual).read_with(visual, |preview, _| {
        assert_eq!(selected_path(preview), next_root.join("Alpha.png"));
        assert!(image_notice(preview) == Some("fresh new root"));
    });
}
