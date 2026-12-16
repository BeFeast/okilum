use super::*;
use ::core::prelude::v1::test;
use gpui::TestAppContext;
use keymap::{adopt, context, key_label, Document, Keymap, Override};

gpui::actions!(keymap_fixture, [First, Second]);

fn setup(cx: &mut App, path: &Path) {
    crate::test_init(cx);
    cx.bind_keys([
        gpui::key_binding("f8", First, None),
        gpui::key_binding("f9", First, Some("ReaderRead && !Input && !ReaderTree")),
        gpui::key_binding("f10", First, Some("ReaderSource > Input")),
    ]);
    install_at(Some(path.to_owned()), cx);
}

fn override_for(scope: &str, key: &str, action: Option<&str>) -> Override {
    Override {
        context: scope.into(),
        key: key.into(),
        action: action.map(String::from),
        args: None,
    }
}

fn bytes(entries: Vec<Override>) -> Vec<u8> {
    serde_json::to_vec(&Document {
        version: 1,
        bindings: entries,
    })
    .unwrap()
}

fn actions(key: &str, context: &[&str], cx: &App) -> Vec<String> {
    let key = gpui::Keystroke::parse_with_os(key, okilum_shell_editor::host_os()).unwrap();
    let contexts: Vec<_> = context
        .iter()
        .map(|v| gpui::KeyContext::parse(v).unwrap())
        .collect();
    cx.key_bindings()
        .borrow()
        .bindings_for_input(&[key], &contexts)
        .0
        .iter()
        .map(|binding| binding.action().name().into())
        .collect()
}

#[gpui::test]
fn quote_2625_editor_binding_can_be_disabled_rebound_and_reset(cx: &mut TestAppContext) {
    use crate::reader_editor::format::{self, ToggleQuote};
    let directory = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        crate::test_init(cx);
        format::bind_keys(cx);
        install_at(Some(directory.path().join("keymap.json")), cx);
        let quote = ToggleQuote::name_for_type();
        assert_eq!(
            actions("ctrl-shift-q", &["ReaderSource", "Input"], cx),
            [quote]
        );
        #[cfg(target_os = "macos")]
        assert!(
            actions("cmd-shift-q", &["ReaderSource", "Input"], cx).is_empty(),
            "macOS reserves Shift+Command+Q for logout"
        );
        assert!(actions("ctrl-shift-q", &["ReaderRead"], cx).is_empty());
        assert!(actions("ctrl-shift-q", &["Input"], cx).is_empty());
        adopt(
            Ok(Some(bytes(vec![
                override_for("Editor", "ctrl-shift-q", None),
                override_for("Editor", "f7", Some(quote)),
            ]))),
            cx,
        );
        assert!(actions("ctrl-shift-q", &["ReaderSource", "Input"], cx).is_empty());
        assert_eq!(actions("f7", &["ReaderSource", "Input"], cx), [quote]);
        let row = cx
            .global::<Keymap>()
            .rows
            .iter()
            .find(|row| row.action == quote && row.context == context("Editor").unwrap().unwrap())
            .unwrap();
        assert!(row.changed);
        assert_eq!(row.keys, ["f7"]);
        let global = cx
            .global::<Keymap>()
            .rows
            .iter()
            .find(|row| row.action == quote && row.context == "Global")
            .unwrap();
        assert!(!global.changed);
        assert!(global.keys.is_empty());
        adopt(Ok(None), cx);
        assert_eq!(
            actions("ctrl-shift-q", &["ReaderSource", "Input"], cx),
            [quote]
        );
    });
}

#[gpui::test]
fn keymap_2626_context_menu_hints_and_parameterized_input_actions_follow_overrides(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("keymap.json");
    cx.update(|cx| {
        setup(cx, &path);
        cx.bind_keys([
            gpui::key_binding(
                "f6",
                reader_read_menu::CopyAsMarkdown,
                Some("ReaderRead && !Input && !ReaderTree"),
            ),
            gpui::key_binding(
                "f7",
                reader_read_menu::CopyAsMarkdown,
                Some("ReaderSource > Input"),
            ),
        ]);
        install_at(Some(path), cx);
        let enter = Override {
            context: "Input".into(),
            key: "f12".into(),
            action: Some(gpui_component::input::Enter::name_for_type().into()),
            args: Some(serde_json::json!({"secondary": false, "shift": true})),
        };
        adopt(
            Ok(Some(bytes(vec![
                override_for("Editor", "f7", None),
                override_for(
                    "Editor",
                    "f8",
                    Some(reader_read_menu::CopyAsMarkdown::name_for_type()),
                ),
                enter,
            ]))),
            cx,
        );
        assert_eq!(
            reader_shortcuts::content_shortcuts(&reader_read_menu::CopyAsMarkdown, false, cx),
            key_label("f6")
        );
        assert_eq!(
            reader_shortcuts::content_shortcuts(&reader_read_menu::CopyAsMarkdown, true, cx),
            key_label("f8")
        );
        let map = cx.key_bindings();
        let map = map.borrow();
        let key = gpui::Keystroke::parse("f12").unwrap();
        let (bindings, _) =
            map.bindings_for_input(&[key], &[gpui::KeyContext::parse("Input").unwrap()]);
        let enter = bindings[0]
            .action()
            .as_any()
            .downcast_ref::<gpui_component::input::Enter>()
            .unwrap();
        assert!(
            enter.shift && !enter.secondary,
            "parameterized input semantics survive remapping"
        );
    });
}

#[gpui::test]
fn keymap_2626_record_cancel_reassign_dispatch_reset_and_search_use_the_live_map(
    cx: &mut TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("keymap.json");
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    cx.update(|cx| {
        setup(cx, &path);
        let first = events.clone();
        cx.on_action(move |_: &First, _| first.lock().unwrap().push("first"));
        let second = events.clone();
        cx.on_action(move |_: &Second, _| second.lock().unwrap().push("second"));
    });
    let mut panel = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| panel::new(None, window, cx));
        panel = Some(view.clone());
        Root::new(view, window, cx)
    });
    let panel = panel.unwrap();
    visual.simulate_resize(size(px(1000.), px(760.)));
    panel.update_in(visual, |panel, window, cx| {
        panel.search.update(cx, |input, cx| {
            input.set_value(Second::name_for_type(), window, cx)
        })
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let record = visual
        .debug_bounds("keymap-record-0")
        .expect("search finds the actual unbound action");
    visual.simulate_click(record.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("f8");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("keymap-conflict").is_some());
    assert!(
        events.lock().unwrap().is_empty(),
        "recording cannot dispatch the existing shortcut"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!path.exists(), "Cancel never saves a recorded assignment");
    visual.simulate_click(record.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("f8");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let confirm = visual.debug_bounds("keymap-confirm").unwrap();
    visual.simulate_click(confirm.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(path.exists());
    visual.simulate_keystrokes("f8");
    visual.run_until_parked();
    assert_eq!(*events.lock().unwrap(), ["second"]);
    panel.update_in(visual, |panel, window, cx| {
        let row = cx
            .global::<Keymap>()
            .rows
            .iter()
            .find(|r| r.action == Second::name_for_type() && r.context == "Global")
            .unwrap()
            .clone();
        assert!(row.changed && panel::matches_query(&row, "f8"));
        panel.reset_row(row, window, cx);
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("f8");
    visual.run_until_parked();
    assert_eq!(*events.lock().unwrap(), ["second", "first"]);
}

#[gpui::test]
fn code2809_view_and_bracket_bindings_keep_source_editing_context_and_follow_overrides(
    cx: &mut TestAppContext,
) {
    use reader_code_file::{
        CopyNode, FoldAll, ShowFormatted, ShowRaw, ShowTable, ShowTree, UnfoldAll,
    };
    let directory = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        crate::test_init(cx);
        crate::bind_keys(cx);
        let modifier = if cfg!(target_os = "macos") {
            "ctrl"
        } else {
            "alt"
        };
        for (n, expected) in [
            (1, ShowTable::name_for_type()),
            (2, ShowTree::name_for_type()),
            (3, ShowFormatted::name_for_type()),
            (4, ShowRaw::name_for_type()),
        ] {
            let key = format!("{modifier}-{n}");
            assert_eq!(actions(&key, &["Reader ReaderCode"], cx)[0], expected);
            assert_eq!(
                actions(&key, &["Reader", "ReaderCode", "Input"], cx)[0],
                expected
            );
            assert!(!actions(&key, &["Reader", "ReaderSource", "Input"], cx)
                .iter()
                .any(|a| a == expected));
        }
        for (key, expected) in [
            ("ctrl-{", FoldAll::name_for_type()),
            ("ctrl-}", UnfoldAll::name_for_type()),
        ] {
            assert_eq!(actions(key, &["ReaderCode", "Input"], cx)[0], expected);
        }
        #[cfg(not(target_os = "macos"))]
        for (key, expected) in [
            ("ctrl-shift-[", FoldAll::name_for_type()),
            ("ctrl-shift-]", UnfoldAll::name_for_type()),
        ] {
            assert_eq!(actions(key, &["ReaderCode", "Input"], cx)[0], expected);
        }
        assert_eq!(
            actions("ctrl-shift-c", &["ReaderCode", "Input"], cx)[0],
            CopyNode::name_for_type()
        );
        install_at(Some(directory.path().join("keymap.json")), cx);
        adopt(
            Ok(Some(bytes(vec![override_for(
                "ReaderCode",
                "f7",
                Some(ShowTree::name_for_type()),
            )]))),
            cx,
        );
        assert_eq!(
            actions("f7", &["ReaderCode"], cx)[0],
            ShowTree::name_for_type()
        );
    });
}
