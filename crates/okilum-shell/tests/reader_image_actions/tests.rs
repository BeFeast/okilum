//! Mounted image action test, moved from
//! `okilum-shell/src/reader_image_actions.rs`.
use ::core::prelude::v1::test;
use gpui::{px, size, ClipboardEntry, ClipboardItem, Modifiers, MouseButton, TestAppContext};
use gpui_component::native_menu::NativeMenu;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use okilum_shell::reader_image_actions_fixture::{Command, ImageCommand, SourceFacts};

fn png() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(2, 3)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[gpui::test]
fn image_actions_copy_and_reveal_the_image_and_reject_a_different_note(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let state = fixture.path().join("state");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("image.png"), png()).unwrap();
    let source = "# Images\n\n![[image.png]]\n";
    std::fs::write(root.join("note.md"), source).unwrap();
    std::fs::write(root.join("other.md"), "# Other\n").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            session_directory: Some(state),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    visual.run_until_parked();
    let captured = reader.read_with(visual, |reader| {
        reader.capture_image(Some(
            url::Url::from_file_path(root.join("image.png"))
                .unwrap()
                .as_str(),
        ))
    });
    let outside = fixture.path().join("private.png");
    std::fs::write(&outside, png()).unwrap();
    reader.read_with(visual, |reader| {
        let external =
            reader.capture_image(Some(url::Url::from_file_path(&outside).unwrap().as_str()));
        assert!(external.url.is_none() && external.relative.is_none());
        assert!(external.entries().iter().all(|(_, _, disabled)| *disabled));
        assert!(external.notice().unwrap().contains("outside this vault"));
        assert!(
            captured.url.is_some(),
            "positive control: in-vault image stays enabled"
        );
    });
    let bounds = visual.debug_bounds("image-action-surface").unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader| {
        assert!(
            reader.file_menu_open(),
            "rendered image opens its context menu"
        )
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| {
        reader.image_command(
            &ImageCommand {
                target: captured.clone(),
                command: Command::CopyPath,
            },
            window,
        )
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            okilum_core::vault::display_path(&root.join("image.png"))
        )
    });
    reader.update_in(visual, |reader, window| {
        reader.image_command(
            &ImageCommand {
                target: captured.clone(),
                command: Command::CopyImage,
            },
            window,
        )
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(cx
            .read_from_clipboard()
            .unwrap()
            .entries()
            .iter()
            .any(|entry| matches!(entry, ClipboardEntry::Image(_))))
    });
    reader.update_in(visual, |reader, window| reader.toggle_source(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |reader| reader.source_input().unwrap());
    let offset = source.find("image.png").unwrap();
    input.update(visual, |input, cx| {
        input.set_selected_range(offset..offset, cx)
    });
    visual.run_until_parked();
    let facts = SourceFacts::default();
    reader.read_with(visual, |reader| {
        facts.refresh(reader, input.read(reader.cx()), true)
    });
    let source_target = facts.selected().expect("source caret has an image");
    assert_eq!(source_target.url, captured.url);
    // Constructing the native source menu while its editor is updating may
    // use only the observed snapshot, never another read of EditorState.
    input.update(visual, |_, _| {
        let _ = facts.menu(NativeMenu::new());
    });
    input.update(visual, |input, cx| input.set_selected_range(0..0, cx));
    visual.run_until_parked();
    reader.read_with(visual, |reader| {
        facts.refresh(reader, input.read(reader.cx()), true)
    });
    assert!(
        facts.selected().is_none(),
        "moving the caret outside the embed clears its image actions"
    );
    input.update(visual, |input, cx| {
        input.set_selected_range(offset..offset, cx)
    });
    visual.run_until_parked();
    reader.read_with(visual, |reader| {
        facts.refresh(reader, input.read(reader.cx()), true)
    });
    assert_eq!(
        facts.selected().unwrap().url,
        captured.url,
        "returning to the embed restores its captured image, without a text edit"
    );
    input.update(visual, |input, cx| input.set_selected_range(0..0, cx));
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| reader.toggle_live_preview(window));
    visual.run_until_parked();
    let image_bounds = visual
        .debug_bounds("image-action-surface")
        .expect("Live Preview keeps image actions");
    visual.simulate_mouse_down(
        image_bounds.center(),
        MouseButton::Right,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        image_bounds.center(),
        MouseButton::Right,
        Modifiers::default(),
    );
    visual.run_until_parked();
    reader.read_with(visual, |reader| assert!(reader.file_menu_open()));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| reader.toggle_source(window));
    visual.run_until_parked();
    let current = reader.read_with(visual, |reader| {
        reader.capture_image(captured.url.as_deref())
    });
    reader.update_in(visual, |reader, window| {
        // Edit/Read invalidates the old image menu even in the same note.
        assert!(!reader.view().image_target_matches(&captured));
        let before = reader.view().tree_cursor();
        reader.image_command(
            &ImageCommand {
                target: captured.clone(),
                command: Command::Sidebar,
            },
            window,
        );
        assert_eq!(reader.view().tree_cursor(), before);
        // A menu opened from the current rendered image captures a fresh
        // generation, just as decorate() does for a real right-click.
        assert!(reader.view().image_target_matches(&current));
        reader.image_command(
            &ImageCommand {
                target: current.clone(),
                command: Command::Sidebar,
            },
            window,
        );
        assert_eq!(reader.view().tree_cursor().as_deref(), Some("image.png"));
        reader.open_note("other.md", window);
    });
    visual.run_until_parked();
    visual.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into())));
    reader.update_in(visual, |reader, window| {
        reader.image_command(
            &ImageCommand {
                target: current,
                command: Command::CopyPath,
            },
            window,
        )
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            "sentinel"
        )
    });
    assert_eq!(
        std::fs::read_to_string(root.join("note.md")).unwrap(),
        source
    );
}
