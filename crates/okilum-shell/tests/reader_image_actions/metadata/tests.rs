use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_fixture::{
    bind_keys,
    image_hover::{arm, hold, take, Hover},
    test_init, EditorReader, Opts,
};
use okilum_shell_viewers::{
    reader_image_actions::{Command, ImageCommand, Target},
    reader_image_metadata::{size_label, Facts, State, HINT, LOADING, UNAVAILABLE},
};

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(width, height)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, height)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

/// Hovers the one rendered image of the current note through GPUI's own
/// tooltip path and returns the hover state its tooltip was built with.
fn show(visual: &mut VisualTestContext) -> Entity<Hover> {
    arm(visual);
    visual.simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::default());
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("image-action-surface")
        .expect("the note renders its image");
    visual.simulate_mouse_move(bounds.center(), None, Modifiers::default());
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(600));
    visual.run_until_parked();
    take(visual).expect("hovering the rendered image builds its tooltip")
}

fn open(reader: &EditorReader, visual: &mut VisualTestContext, note: &str) {
    reader.update_in(visual, |r, window| r.open_note(note, window));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_eq!(r.current_rel(), note));
}

fn ready(hover: &Entity<Hover>, visual: &mut VisualTestContext) -> Facts {
    match hover.read_with(visual, |hover, _| hover.state) {
        Some(State::Ready(facts)) => facts,
        other => panic!("expected image details, got {other:?}"),
    }
}

#[gpui::test]
fn hovering_a_rendered_image_reads_its_exact_details_off_the_ui_thread(cx: &mut TestAppContext) {
    let fixture = crate::reader_temp::directory(cx);
    let root = fixture.join("vault");
    std::fs::create_dir_all(root.join("attachments")).unwrap();
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::create_dir_all(root.join("b")).unwrap();
    let root = root.canonicalize().unwrap();
    // Lowercase: before path reconciliation, Vault::resolve_asset_path
    // lowercases the target but compares it ASCII-case-insensitively, so
    // an uppercase non-ASCII asset name does not render yet (pre-existing).
    let unicode = "attachments/привет image.png";
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("root.png", png(2, 3)),
        (unicode, png(5, 7)),
        ("attachments/photo.jpg", jpeg(4, 6)),
        ("a/same.png", png(8, 9)),
        ("b/same.png", png(10, 11)),
        ("trunc.png", png(3, 3)[..16].to_vec()),
        ("root.md", b"# Root\n\n![[root.png]]\n".to_vec()),
        (
            "unicode.md",
            format!("# U\n\n![[{unicode}]]\n").into_bytes(),
        ),
        ("jpeg.md", b"# J\n\n![[attachments/photo.jpg]]\n".to_vec()),
        ("a.md", b"# A\n\n![[a/same.png]]\n".to_vec()),
        ("b.md", b"# B\n\n![[b/same.png]]\n".to_vec()),
        ("ambiguous.md", b"# Ambiguous\n\n![[same.png]]\n".to_vec()),
        ("missing.md", b"# Missing\n\n![[missing.png]]\n".to_vec()),
        ("trunc.md", b"# Truncated\n\n![[trunc.png]]\n".to_vec()),
    ];
    for (relative, bytes) in &files {
        std::fs::write(root.join(relative), bytes).unwrap();
    }
    let len = |relative: &str| std::fs::metadata(root.join(relative)).unwrap().len();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("root.md".into()),
            session_directory: Some(fixture.join("state")),
            index_dir: Some(fixture.join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    visual.run_until_parked();
    let observe = |visual: &mut VisualTestContext| reader.image_navigation(visual);

    // The path is shown while the held read is pending; the details
    // replace the loading line once the background read completes.
    let before = observe(visual);
    let release = hold(visual);
    let hover = show(visual);
    assert!(
        visual.debug_bounds("image-tooltip").is_some(),
        "the hover tooltip is on screen"
    );
    hover.read_with(visual, |hover, _| {
        assert_eq!(hover.state, Some(State::Loading));
        assert_eq!(hover.lines(), ["root.png", LOADING, HINT]);
        assert_eq!(hover.target.relative.as_deref(), Some("root.png"));
        assert_eq!(hover.target.local.as_deref(), Some(&*root.join("root.png")));
    });
    release.send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(
        ready(&hover, visual),
        Facts {
            bytes: len("root.png"),
            pixels: Some((2, 3)),
        },
        "positive control: the local image's header was actually read"
    );
    hover.read_with(visual, |hover, _| {
        assert_eq!(
            hover.lines()[1],
            format!("{} · 2 × 3 px", size_label(len("root.png")))
        )
    });
    assert_eq!(observe(visual), before, "hover leaves navigation and focus");
    // The hovered target is the one Copy path still copies.
    let target = hover.read_with(visual, |hover, _| hover.target.clone());
    reader.update_in(visual, |reader, window| {
        reader.image_command(
            &ImageCommand {
                target,
                command: Command::CopyPath,
            },
            window,
        )
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            okilum_core::vault::display_path(&root.join("root.png"))
        )
    });

    // A new revision at the same path, written after the held read, is
    // what the tooltip reports; the stale header is not.
    let release = hold(visual);
    let hover = show(visual);
    std::fs::write(root.join("root.png"), png(12, 13)).unwrap();
    release.send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(
        ready(&hover, visual),
        Facts {
            bytes: len("root.png"),
            pixels: Some((12, 13)),
        }
    );
    assert_ne!(len("root.png"), files[0].1.len() as u64);
    let hover = show(visual);
    assert_eq!(ready(&hover, visual).pixels, Some((12, 13)));

    open(&reader, visual, "unicode.md");
    let hover = show(visual);
    assert_eq!(
        ready(&hover, visual),
        Facts {
            bytes: len(unicode),
            pixels: Some((5, 7)),
        }
    );
    hover.read_with(visual, |hover, _| assert_eq!(hover.lines()[0], unicode));

    open(&reader, visual, "jpeg.md");
    let hover = show(visual);
    assert_eq!(ready(&hover, visual).pixels, Some((4, 6)));
    hover.read_with(visual, |hover, _| {
        assert_eq!(hover.lines()[0], "attachments/photo.jpg")
    });

    // Two files share a basename; each tooltip reports its own file, and
    // a read held across a note switch is rejected when it completes.
    open(&reader, visual, "a.md");
    let hover = show(visual);
    assert_eq!(ready(&hover, visual).pixels, Some((8, 9)));
    hover.read_with(visual, |hover, _| {
        assert_eq!(hover.lines()[0], "a/same.png")
    });
    let release = hold(visual);
    let held = show(visual);
    assert_eq!(
        held.read_with(visual, |hover, _| hover.state),
        Some(State::Loading)
    );
    open(&reader, visual, "b.md");
    release.send(()).unwrap();
    visual.run_until_parked();
    held.read_with(visual, |hover, _| {
        assert_eq!(hover.state, Some(State::Unavailable));
        assert_eq!(hover.lines(), ["a/same.png", UNAVAILABLE, HINT]);
    });
    let hover = show(visual);
    assert_eq!(
        ready(&hover, visual),
        Facts {
            bytes: len("b/same.png"),
            pixels: Some((10, 11)),
        }
    );
    hover.read_with(visual, |hover, _| {
        assert_eq!(hover.lines()[0], "b/same.png")
    });

    // Unresolved images keep their notice and are never read.
    for note in ["ambiguous.md", "missing.md"] {
        open(&reader, visual, note);
        let hover = show(visual);
        visual.run_until_parked();
        hover.read_with(visual, |hover, _| {
            assert_eq!(hover.state, None, "{note}");
            assert_eq!(
                hover.lines(),
                [
                    if note == "ambiguous.md" {
                        "same.png"
                    } else {
                        "missing.png"
                    },
                    "File not found, outside this vault, or ambiguous."
                ]
            );
        });
    }

    // A truncated header keeps the path and size, never zero dimensions.
    open(&reader, visual, "trunc.md");
    let hover = show(visual);
    assert_eq!(
        ready(&hover, visual),
        Facts {
            bytes: 16,
            pixels: None,
        }
    );
    hover.read_with(visual, |hover, _| {
        assert_eq!(
            hover.lines(),
            ["trunc.png", "16 bytes · dimensions unavailable", HINT]
        )
    });
    std::fs::remove_file(root.join("trunc.png")).unwrap();
    let hover = show(visual);
    hover.read_with(visual, |hover, _| {
        assert_eq!(hover.state, Some(State::Unavailable));
        assert_eq!(hover.lines(), ["trunc.png", UNAVAILABLE, HINT]);
    });

    // Remote and iCloud placeholder images are not read, fetched or
    // revealed by a hover; the same local file without the placeholder
    // flag is read through the same tooltip builder.
    let local = reader.read_with(visual, |reader| {
        reader.capture_image(Some(
            url::Url::from_file_path(root.join("root.png"))
                .unwrap()
                .as_str(),
        ))
    });
    let remote = reader.read_with(visual, |reader| {
        reader.capture_image(Some("https://example.invalid/remote.png"))
    });
    let placeholder = Target {
        placeholder: true,
        ..local.clone()
    };
    visual.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into())));
    let before = observe(visual);
    let build = |target: Target, visual: &mut VisualTestContext| {
        arm(visual);
        reader.image_tooltip(visual, target);
        let hover = take(visual).unwrap();
        visual.run_until_parked();
        hover
    };
    let hover = build(remote, visual);
    hover.read_with(visual, |hover, _| {
        assert_eq!(hover.state, None);
        assert_eq!(hover.lines(), [HINT]);
    });
    let hover = build(placeholder, visual);
    hover.read_with(visual, |hover, _| {
        assert_eq!(hover.state, None);
        assert_eq!(
            hover.lines(),
            [
                "root.png",
                "Download this image from iCloud before opening or copying it."
            ]
        );
    });
    let hover = build(local, visual);
    assert_eq!(ready(&hover, visual).pixels, Some((12, 13)));
    assert_eq!(observe(visual), before);
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            "sentinel"
        )
    });

    // Rendered Live Preview uses the same tooltip and leaves the source
    // text, selection and focus alone.
    open(&reader, visual, "root.md");
    reader.update_in(visual, |reader, window| reader.toggle_source(window));
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| reader.toggle_live_preview(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |reader| reader.input());
    let editor = |visual: &mut VisualTestContext| {
        input.read_with(visual, |input, _| {
            (input.text().to_string(), input.selected_range())
        })
    };
    let (text, selection) = editor(visual);
    let before = observe(visual);
    let hover = show(visual);
    assert_eq!(ready(&hover, visual).pixels, Some((12, 13)));
    assert_eq!(editor(visual), (text, selection));
    assert_eq!(observe(visual), before);
    for (relative, bytes) in &files {
        if relative.ends_with(".md") {
            assert_eq!(&std::fs::read(root.join(relative)).unwrap(), bytes);
        }
    }
}
