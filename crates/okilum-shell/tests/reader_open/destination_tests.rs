use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::Root;
use okilum_shell::reader_open_fixture::*;
use std::path::PathBuf;

/// #3144: Windows lists Cancel last; macOS and GNOME list it first.
#[test]
fn cancel_is_last_only_where_the_platform_puts_it_last() {
    use Destination::*;
    assert_eq!(destination_order(true), [Current, New, Cancel]);
    assert_eq!(destination_order(false), [Cancel, Current, New]);
}

/// #3144 review: under Linux client-side decorations gpui-kit's frame
/// keeps a 20 px shadow and a 1 px border inside the viewport and clips
/// below them. The fitted height must leave the padding inside that
/// frame. The test window reports server decorations only, so the
/// client cases are checked on the height function itself.
#[test]
fn the_fitted_height_keeps_the_padding_inside_a_client_side_frame() {
    use gpui::{Decorations, Tiling};
    let bottom = px(140.);
    let shadow = px(20.);
    // Server decorations (Windows, macOS, X11 SSD): no frame inside.
    assert_eq!(fitted_height(bottom, px(0.), Decorations::Server), px(156.));
    // Floating CSD window: the visible frame ends shadow + border above
    // the viewport's bottom, and the last control's padding is inside it.
    let floating = Decorations::Client {
        tiling: Tiling::default(),
    };
    let height = fitted_height(bottom, shadow, floating);
    let visible_bottom = height - shadow - FRAME_BORDER;
    assert!(visible_bottom >= bottom + DESTINATION_PADDING, "{height:?}");
    assert_eq!(height, px(177.));
    // Control: the server formula would clip the buttons' bottom 5 px.
    assert!(fitted_height(bottom, px(0.), Decorations::Server) - shadow - FRAME_BORDER < bottom);
    // Bottom edge tiled: gpui-kit draws neither shadow nor border there.
    let tiled = Decorations::Client {
        tiling: Tiling {
            bottom: true,
            ..Tiling::default()
        },
    };
    assert_eq!(fitted_height(bottom, px(0.), tiled), px(156.));
}

/// #3144 (Windows 11, tester screenshot): the prompt was 600×400 around
/// four controls, Cancel came first and the checkbox sat on its own row.
/// The test text system gives every glyph 0.6 em, wider than Segoe UI.
#[gpui::test]
fn the_destination_prompt_is_as_tall_as_its_controls_with_the_checkbox_on_the_button_row(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        // The app's 14 px chrome font, not gpui-component's 16 px default.
        brand::apply_theme(cx);
    });
    let opts = Opts {
        vault: Some(PathBuf::from("/vaults/Obsidian Vaults")),
        ..Default::default()
    };
    let (_, visual) = cx.add_window_view(|window, cx| {
        // A dropped source: the prompt shows its extra «window was closed» line.
        let view = dropped_source_destination(opts, cx);
        Root::new(view, window, cx)
    });
    // The opening width and the narrowest the window allows, each from
    // the old 400 px height the prompt inherited.
    for width in [DESTINATION_WIDTH, DESTINATION_MIN_WIDTH] {
        visual.simulate_resize(size(width, px(400.)));
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        let mut bounds = |id: &'static str| {
            visual
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} at {width:?}"))
        };
        let question = bounds("vault-destination-question");
        let remember = bounds("vault-destination-remember");
        let [cancel, current, new] = [
            "vault-destination-cancel",
            "vault-destination-current",
            "vault-destination-new",
        ]
        .map(&mut bounds);

        // Every control, label included, stays inside the padding.
        for control in [question, remember, cancel, current, new] {
            assert!(
                control.left() >= DESTINATION_PADDING
                    && control.right() <= width - DESTINATION_PADDING,
                "{control:?} outside a {width:?} window"
            );
        }

        // Order follows the platform: on Windows Cancel is the rightmost.
        let mut by_x = [
            (cancel.left(), Destination::Cancel),
            (current.left(), Destination::Current),
            (new.left(), Destination::New),
        ];
        by_x.sort_by_key(|(x, _)| *x);
        assert_eq!(
            by_x.map(|(_, choice)| choice),
            destination_order(cfg!(windows))
        );
        // The buttons stay one row, right-aligned.
        for button in [cancel, current] {
            assert_eq!(button.center().y, new.center().y);
        }
        let rightmost = cancel.right().max(current.right()).max(new.right());
        assert!(
            rightmost >= width - DESTINATION_PADDING - px(1.),
            "{rightmost:?}"
        );

        // The checkbox lines up with the text on the left.
        assert_eq!(remember.left(), question.left());
        if width == DESTINATION_WIDTH {
            // At the opening width it shares the buttons' row.
            for button in [cancel, current, new] {
                assert!(remember.right() < button.left(), "{remember:?} {button:?}");
                assert!(
                    (remember.center().y - button.center().y).abs() <= px(1.),
                    "checkbox {remember:?} off the button row {button:?}"
                );
            }
        }

        // The window ends one padding below the last control.
        let size_now = visual.update(|window, _| window.bounds().size);
        let bottom = cancel.bottom().max(current.bottom()).max(new.bottom());
        let expected = visual.update(|window, _| {
            fitted_height(
                bottom,
                gpui_component::window_paddings(window).bottom,
                window.window_decorations(),
            )
        });
        assert_eq!(size_now.height, expected);
        assert!(size_now.height >= bottom + DESTINATION_PADDING);
        assert!(size_now.height < px(300.), "{size_now:?}");
    }
}

#[gpui::test]
fn replace_vault_awaits_durable_flush_and_aborts_on_failure(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<_> = ["first", "second", "third"]
        .into_iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("note.md"), format!("# {name}")).unwrap();
            std::fs::write(root.join("other.md"), "# Other").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        reader_ui_state::install(&state, cx);
        reader_ui_state::set_vault_open("current", cx);
        finish_open(
            Ok(Opts {
                vault: Some(roots[0].clone()),
                note: Some("other.md".into()),
                ..Default::default()
            }),
            cx,
        );
    });
    cx.run_until_parked();
    let (source, original) = cx.update(|cx| {
        let r = readers(cx).pop().unwrap();
        (r.downgrade(), r.read(cx).reader_window())
    });
    let blocked = cx.update(|cx| reader_ui_state::block_flush_async_for_test(cx).unwrap());
    cx.update(|cx| {
        replace_vault(
            source.clone(),
            Opts {
                vault: Some(roots[1].clone()),
                ..Default::default()
            },
            cx,
        );
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let reader = source.upgrade().unwrap();
        assert_eq!(
            reader.read(cx).vault_root(),
            roots[0],
            "switch must not complete while outgoing UI state flush is blocked"
        );
        original
            .update(cx, |_, window, cx| {
                reader.update_in(window, cx, |reader| reader.open_note("note.md"));
            })
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            source.upgrade().unwrap().read(cx).selected_file(),
            "note.md"
        )
    });
    drop(blocked);
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            source.upgrade().unwrap().read(cx).vault_root(),
            roots[1],
            "switch completes once outgoing flush commits"
        );
        assert_eq!(source.upgrade().unwrap().read(cx).reader_window(), original);
    });
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state.join("reader-ui.json")).unwrap()).unwrap();
    assert_eq!(
        saved["vaults"][roots[0].to_string_lossy().as_ref()]["note"],
        "note.md",
        "the note opened during the blocked flush reached disk before the debounce fired"
    );
    // Failed flush must show an error window and refuse to replace the outgoing vault.
    let lock = state.join("reader-ui.lock");
    let _ = std::fs::remove_file(&lock);
    std::fs::create_dir(&lock).unwrap();
    let before_windows = cx.update(|cx| cx.windows().len());
    cx.update(|cx| {
        reader_ui_state::set_vault_open("window", cx);
        replace_vault(
            source.clone(),
            Opts {
                vault: Some(roots[2].clone()),
                ..Default::default()
            },
            cx,
        );
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            source.upgrade().unwrap().read(cx).vault_root(),
            roots[1],
            "failed durable flush must not replace the outgoing vault"
        );
        assert!(
            cx.windows().len() > before_windows,
            "failed flush must display an error window"
        );
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    });
}

#[gpui::test]
fn replace_vault_reports_uninitialized_ui_state_store(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(state.join("reader-ui.json"), "invalid JSON").unwrap();
    let first = fixture.path().join("first");
    let second = fixture.path().join("second");
    for root in [&first, &second] {
        std::fs::create_dir(root).unwrap();
        std::fs::write(root.join("note.md"), "# Note").unwrap();
    }
    let first = first.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        reader_ui_state::install(&state, cx);
        assert!(reader_ui_state::block_flush_async_for_test(cx).is_none());
        finish_open(
            Ok(Opts {
                vault: Some(first.clone()),
                ..Default::default()
            }),
            cx,
        );
    });
    cx.run_until_parked();
    let (source, before_windows) = cx.update(|cx| {
        let reader = readers(cx).pop().unwrap();
        assert_eq!(reader.read(cx).vault_root(), first);
        let before_windows = cx.windows().len();
        replace_vault(
            reader.downgrade(),
            Opts {
                vault: Some(second.canonicalize().unwrap()),
                ..Default::default()
            },
            cx,
        );
        (reader, before_windows)
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            cx.windows().len() > before_windows,
            "uninitialized UI state must display a switch error"
        );
        assert_eq!(source.read(cx).vault_root(), first);
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    });
}
