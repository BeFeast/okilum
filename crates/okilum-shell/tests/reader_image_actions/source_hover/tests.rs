//! Source image hover test (#1622), moved from
//! `okilum-shell/src/reader_image_actions/source_hover.rs`.
use ::core::prelude::v1::test;
use gpui::{px, size, Modifiers, MouseButton, TestAppContext};
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use okilum_shell::reader_image_actions_fixture::{Command, ImageCommand};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use std::rc::Rc;
use std::time::Duration;

#[gpui::test]
fn issue1622_source_hover_and_live_caption_use_the_captured_file(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(root.join("attachments")).unwrap();
    let root = root.canonicalize().unwrap();
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(4, 7)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    for path in ["root.png", "attachments/photo.png"] {
        std::fs::write(root.join(path), png.get_ref()).unwrap();
    }
    std::fs::write(root.join("attachments/manual.pdf"), b"synthetic pdf").unwrap();
    let source = "# Files\n\n![[root.png]]\n\n![[attachments/photo.png]]\n\n![[attachments/manual.pdf]]\n\n![[missing.png]]\n\n`![[ignored.png]]`\n";
    std::fs::write(root.join("note.md"), source).unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            session_directory: Some(fixture.path().join("state")),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(1100.)));
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| reader.toggle_source(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |reader| reader.source_input().unwrap());
    for (path, expected) in [
        ("root.png", "4 × 7 px"),
        ("attachments/photo.png", "4 × 7 px"),
        ("attachments/manual.pdf", "13 bytes"),
        ("missing.png", "File not found"),
    ] {
        let result = Rc::new(std::cell::RefCell::new(None));
        let output = result.clone();
        visual.update(|window, cx| {
            let (provider, text) = {
                let state = input.read(cx);
                (
                    state
                        .lsp()
                        .hover_provider
                        .clone()
                        .expect("Source installs native hover"),
                    state.source_snapshot().text.rope().clone(),
                )
            };
            let task = provider.hover(&text, source.find(path).unwrap(), window, cx);
            cx.spawn(async move |_| {
                *output.borrow_mut() = Some(task.await.unwrap());
            })
            .detach();
        });
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(500));
        visual.run_until_parked();
        let result = result.borrow();
        let hover = result
            .as_ref()
            .expect("hover task ran")
            .as_ref()
            .expect("embed has a hover");
        let lsp_types::HoverContents::Markup(content) = &hover.contents else {
            panic!("plain hover");
        };
        assert!(content.value.contains(path), "{}", content.value);
        assert!(content.value.contains(expected), "{}", content.value);
    }
    let hover_point = input.read_with(visual, |input, _| {
        let at = source.find("attachments/photo.png").unwrap();
        input
            .range_to_bounds(&(at..at + 5))
            .expect("source embed has native bounds")
            .center()
    });
    visual.simulate_mouse_move(hover_point, None, Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(500));
    visual.run_until_parked();
    for _ in 0..3 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    input.read_with(visual, |input, _| {
        assert!(
            input.hover_popover().is_some(),
            "native mouse hover reaches the provider"
        )
    });
    // The toolkit popover has no debug selector. Native screenshot
    // acceptance checks its painted content; here assert the actual
    // mouse lifecycle rather than a direct provider-only invocation.

    // Copy path acts on the clicked attachment, and never changes the note.
    reader.update_in(visual, |reader, window| {
        let reference = okilum_core::render::image_reference::references(
            source,
            &reader.view().vault(),
            &reader.view().current_rel(),
        )
        .into_iter()
        .find(|image| image.target == "attachments/manual.pdf")
        .unwrap();
        reader.image_command(
            &ImageCommand {
                target: reader.view().image_reference(&reference),
                command: Command::CopyRelative,
            },
            window,
        );
    });
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            "attachments/manual.pdf"
        )
    });
    reader.update_in(visual, |reader, window| reader.toggle_live_preview(window));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("embed-path-caption").is_some(),
        "Live shows a file path caption"
    );
    assert!(
        visual.debug_bounds("live-image-unavailable").is_some(),
        "broken embed stays visible beside real images"
    );
    // Use a real rendered surface for right-click and modified-click.
    let surface = visual.debug_bounds("image-action-surface").unwrap();
    visual.simulate_mouse_down(surface.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(surface.center(), MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader| assert!(reader.file_menu_open()));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    let modifiers = if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Default::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Default::default()
        }
    };
    let image = visual
        .debug_bounds("reader-block-image")
        .expect("positive control: a real image renders");
    visual.simulate_mouse_down(image.center(), MouseButton::Left, modifiers);
    visual.simulate_mouse_up(image.center(), MouseButton::Left, modifiers);
    visual.run_until_parked();
    assert!(
        visual.opened_url().is_some_and(|url| url.ends_with(".png")),
        "modified rendered click opens the image"
    );
    // Source dispatch also opens non-image attachments in the default app.
    reader.update_in(visual, |reader, window| {
        assert!(reader.open_source_image_at(source, source.find("manual.pdf").unwrap(), window));
    });
    visual.run_until_parked();
    assert_eq!(
        visual.opened_url(),
        Some(
            url::Url::from_file_path(root.join("attachments/manual.pdf"))
                .unwrap()
                .into()
        )
    );
    reader.update(visual, |reader| reader.open_source_find());
    visual.run_until_parked();
    input.read_with(visual, |input, _| {
        assert!(
            input.lsp().hover_provider.is_some(),
            "Find exposes Source hover"
        )
    });
    reader.update_in(visual, |reader, window| reader.open_live_preview(window));
    visual.run_until_parked();
    input.read_with(visual, |input, _| {
        assert!(
            input.lsp().hover_provider.is_none(),
            "Live restores projection after Find"
        )
    });
    reader.update_in(visual, |reader, window| reader.toggle_live_preview(window));
    visual.run_until_parked();
    input.read_with(visual, |input, _| {
        assert!(
            input.lsp().hover_provider.is_some(),
            "Source hover returns after leaving Live"
        )
    });
    assert_eq!(
        std::fs::read_to_string(root.join("note.md")).unwrap(),
        source
    );
}
