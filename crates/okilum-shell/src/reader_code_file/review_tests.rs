//! Regressions from the independent review of the complete CodePreview header.
use super::view_tests::settle;
use super::*;
use ::core::prelude::v1::test;

#[gpui::test]
fn file2811_pending_read_restore_yields_to_a_new_view_choice(cx: &mut TestAppContext) {
    let source = format!("{{\"payload\":\"{}\"}}", "x".repeat(120_000));
    for choice in [None, Some(View::Raw), Some(View::Tree)] {
        cx.executor().allow_parking();
        let (reader, visual, _temp) = reader_viewer_chrome::tests::fixture_with_files(
            cx,
            "data.json",
            &[("data.json", &source)],
        );
        settle(visual);
        let previous = reader.read_with(visual, |reader, _| {
            reader
                .pane
                .file_preview
                .as_ref()
                .unwrap()
                .code
                .clone()
                .unwrap()
        });
        previous.update_in(visual, |code, window, cx| {
            code.set_view(View::Formatted, window, cx)
        });
        settle(visual);
        assert_eq!(
            previous.read_with(visual, |code, _| code.view),
            View::Formatted
        );
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx)
        });
        settle(visual);
        assert!(reader.read_with(visual, |reader, _| reader.pane.editing.is_some()));

        let (release, gate) = futures::channel::oneshot::channel();
        let restored = reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx);
            assert!(reader.pane.editing.is_none());
            let code = reader
                .pane
                .file_preview
                .as_ref()
                .unwrap()
                .code
                .clone()
                .unwrap();
            code.update(cx, |code, _| code.format_gate = Some(gate));
            code
        });
        assert_ne!(previous.entity_id(), restored.entity_id());
        settle(visual);
        restored.read_with(visual, |code, _| {
            assert!(
                code.json.as_ref().unwrap().formatting,
                "restore worker is delayed"
            );
            assert!(code.json.as_ref().unwrap().pretty.is_none());
            assert!(code.restored_presentation.is_some());
            assert_eq!(code.view, View::Raw);
        });
        if let Some(choice) = choice {
            let action = restored.read_with(visual, |code, cx| {
                code.chrome(restored.clone(), cx)
                    .views
                    .into_iter()
                    .find(|view| view.action.id == choice.id())
                    .expect("available header view choice")
                    .action
            });
            visual.update(|window, cx| (action.invoke)(window, cx));
            settle(visual);
            restored.read_with(visual, |code, _| {
                assert_eq!(
                    code.view, choice,
                    "new choice ran before the worker finished"
                );
                assert!(code.json.as_ref().unwrap().formatting);
            });
        }
        release.send(()).unwrap();
        settle(visual);
        restored.read_with(visual, |code, _| {
            let json = code.json.as_ref().unwrap();
            assert!(!json.formatting);
            assert!(
                json.pretty.as_ref().unwrap().is_ok(),
                "worker actually completed"
            );
            assert_eq!(
                code.view,
                choice.unwrap_or(View::Formatted),
                "pending Read restoration never overrides a newer header view choice"
            );
            assert!(code.restored_presentation.is_none());
        });
    }
}

#[gpui::test]
fn code2809_async_format_cannot_change_the_hidden_preview_after_real_edit_entry(
    cx: &mut TestAppContext,
) {
    let source = format!("{{\"payload\":\"{}\"}}", "x".repeat(120_000));
    let (reader, visual, _temp) =
        reader_viewer_chrome::tests::fixture_with_files(cx, "data.json", &[("data.json", &source)]);
    settle(visual);
    let code = reader.read_with(visual, |reader, _| {
        reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap()
    });
    let (release, gate) = futures::channel::oneshot::channel();
    code.update_in(visual, |code, window, cx| {
        code.format_gate = Some(gate);
        code.set_view(View::Formatted, window, cx);
        assert_eq!(code.view, View::Tree);
    });
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx)
    });
    settle(visual);
    reader.update_in(visual, |reader, window, cx| {
        assert!(reader
            .pane
            .editing
            .as_ref()
            .unwrap()
            .input()
            .focus_handle(cx)
            .is_focused(window));
    });
    release.send(()).unwrap();
    settle(visual);
    code.read_with(visual, |code, _| {
        assert_eq!(code.view, View::Tree, "pending view is not applied in Edit")
    });
    reader.update_in(visual, |reader, window, cx| {
        assert!(
            reader
                .pane
                .editing
                .as_ref()
                .unwrap()
                .input()
                .focus_handle(cx)
                .is_focused(window),
            "source editor keeps native focus"
        );
    });
}

#[gpui::test]
fn code2809_header_mouse_and_view_keys_keep_live_reader_focus(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = reader_viewer_chrome::tests::fixture(cx, "data.json");
    visual.simulate_resize(size(px(1600.), px(900.)));
    settle(visual);
    let code = reader.read_with(visual, |reader, _| {
        reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap()
    });
    reader.update_in(visual, |reader, window, cx| {
        reader.focus_handle.focus(window, cx)
    });
    let raw = reader_viewer_chrome::tests::measured_bounds(visual, "code-view-raw")
        .expect("actual Raw segment");
    visual.simulate_click(raw.center(), Modifiers::default());
    settle(visual);
    reader.update_in(visual, |reader, window, cx| {
        assert!(
            reader.focus_handle.is_focused(window),
            "Raw click preserves Reader commands gated on !Input"
        );
        assert!(!code
            .read(cx)
            .input()
            .unwrap()
            .focus_handle(cx)
            .is_focused(window));
        assert_eq!(code.read(cx).view, View::Raw);
    });
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("ctrl-3");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("alt-3");
    settle(visual);
    reader.update_in(visual, |reader, window, cx| {
        assert_eq!(
            code.read(cx).view,
            View::Formatted,
            "real Reader action listener ran"
        );
        assert!(reader.focus_handle.is_focused(window));
    });
    let tree = reader_viewer_chrome::tests::measured_bounds(visual, "code-view-tree")
        .expect("Tree is actually available");
    visual.simulate_click(tree.center(), Modifiers::default());
    settle(visual);
    code.update_in(visual, |code, window, cx| {
        assert_eq!(code.view, View::Tree);
        assert!(
            code.focus.is_focused(window),
            "Tree has a mounted non-Input keyboard target"
        );
        assert_eq!(code.availability(View::Tree), Availability::Available);
        cx.bind_keys([gpui::key_binding("f9", FindInNote, Some("ReaderCode"))]);
    });
    visual.simulate_keystrokes("f9");
    settle(visual);
    code.update_in(visual, |code, window, cx| {
        assert!(code.find.focus_handle(cx).is_focused(window))
    });
}

#[gpui::test]
fn code2809_table_switch_does_not_focus_an_unmounted_text_input(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = reader_viewer_chrome::tests::fixture_with_files(
        cx,
        "array.json",
        &[("array.json", "[{\"value\":1}]")],
    );
    visual.simulate_resize(size(px(1600.), px(900.)));
    settle(visual);
    let code = reader.read_with(visual, |reader, _| {
        reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap()
    });
    reader.update_in(visual, |reader, window, cx| {
        reader.focus_handle.focus(window, cx)
    });
    for selector in ["code-view-raw", "code-view-table"] {
        let bounds = reader_viewer_chrome::tests::measured_bounds(visual, selector).unwrap();
        visual.simulate_click(bounds.center(), Modifiers::default());
        settle(visual);
        reader.update_in(visual, |reader, window, cx| {
            assert!(
                reader.focus_handle.is_focused(window),
                "view switch preserves Reader focus"
            );
            assert!(!code
                .read(cx)
                .input()
                .unwrap()
                .focus_handle(cx)
                .is_focused(window));
        });
    }
    assert!(reader_viewer_chrome::tests::measured_bounds(visual, "delimited-viewport").is_some());
}

#[cfg(unix)]
#[gpui::test]
fn code2809_real_edit_admission_distinguishes_vault_from_recovery_permissions(
    cx: &mut TestAppContext,
) {
    use std::os::unix::fs::PermissionsExt;
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }
    let (reader, visual, temp) = reader_viewer_chrome::tests::fixture(cx, "data.json");
    settle(visual);
    let vault = temp.path().join("vault");
    let original = std::fs::read(vault.join("data.json")).unwrap();
    let code = reader.read_with(visual, |reader, _| {
        reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap()
    });
    assert!(code.read_with(visual, |preview, cx| preview.editable()
        && preview.chrome(code.clone(), cx).state.is_none()));
    let _restore_vault = Restore(vault.clone());
    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o500)).unwrap();
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx)
    });
    settle(visual);
    reader.read_with(visual, |reader, _| {
        assert!(
            reader.pane.editing.is_none(),
            "real Edit is refused by unwritable vault directory"
        )
    });
    code.read_with(visual, |preview, cx| {
        assert!(!preview.editable());
        assert_eq!(
            preview
                .chrome(code.clone(), cx)
                .state
                .unwrap()
                .tooltip
                .as_ref(),
            "Read-only: this folder cannot be written"
        );
    });
    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(std::fs::read(vault.join("data.json")).unwrap(), original);
    // Reopening discards the failed attempt's location-specific capability.
    reader.update_in(visual, |reader, window, cx| {
        reader.preview_file("data.json", window, cx)
    });
    settle(visual);
    let code = reader.read_with(visual, |reader, _| {
        reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap()
    });
    let fresh_recovery = temp.path().join("fresh-recovery");
    reader.update(visual, |reader, _| {
        reader.session_directory = Some(fresh_recovery)
    });
    let recovery = reader.read_with(visual, |reader, _| {
        reader
            .session_directory
            .as_ref()
            .unwrap()
            .join("editor-drafts")
    });
    std::fs::create_dir_all(&recovery).unwrap();
    assert_eq!(
        std::fs::read_dir(&recovery).unwrap().count(),
        0,
        "the denied recovery fixture has no pre-existing writable lock file"
    );
    let _restore_recovery = Restore(recovery.clone());
    std::fs::set_permissions(&recovery, std::fs::Permissions::from_mode(0o500)).unwrap();
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx)
    });
    settle(visual);
    reader.read_with(visual, |reader, _| {
        assert!(
            reader.pane.editing.is_none(),
            "private recovery failure is real"
        )
    });
    code.read_with(visual, |preview, cx| {
        assert!(
            preview.editable(),
            "private recovery failure does not poison document capability"
        );
        assert!(preview.chrome(code.clone(), cx).state.is_none());
    });
    std::fs::set_permissions(&recovery, std::fs::Permissions::from_mode(0o700)).unwrap();
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx)
    });
    settle(visual);
    reader.read_with(visual, |reader, _| {
        assert!(
            reader.pane.editing.is_some(),
            "positive control: repaired private recovery permits Edit"
        )
    });
    assert_eq!(std::fs::read(vault.join("data.json")).unwrap(), original);
}

#[cfg(unix)]
#[gpui::test]
fn code2809_file_identity_admission_precedes_any_storage_probe(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }
    let (reader, visual, temp) = reader_viewer_chrome::tests::fixture(cx, "data.json");
    let vault = temp.path().join("vault");
    std::fs::hard_link(vault.join("data.json"), vault.join("alias.json")).unwrap();
    reader.update_in(visual, |reader, window, cx| {
        reader.preview_file("alias.json", window, cx)
    });
    settle(visual);
    let _restore = Restore(vault.clone());
    std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o500)).unwrap();
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx)
    });
    settle(visual);
    reader.read_with(visual, |reader, cx| {
        assert!(reader.pane.editing.is_none());
        assert!(
            reader
                .link_notice
                .as_ref()
                .unwrap()
                .contains("regular file"),
            "existing identity policy wins before a folder probe"
        );
        let code = reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .as_ref()
            .unwrap()
            .read(cx);
        assert!(
            code.storage_reason.is_none(),
            "identity failure cannot become a storage lock"
        );
    });
}
