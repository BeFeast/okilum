use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::menu::PopupMenuItem;
use okilum_shell::project_terminal_fixture::{self as project_terminal, row_items};
use okilum_shell::reader_editor_fixture::{bind_keys, test_init};
use okilum_shell::reader_editor_live_preview_fixture::set_test_session_directory;
use okilum_shell::reader_file_viewer_fixture::{
    self as reader_viewer_chrome, Launch, PreviewMetadata as FilePreview,
};
use okilum_shell_kit::{
    reader_actions::{CopyVaultPath, RevealFile},
    reader_ui_state,
};
use okilum_shell_platform::{open_in, platform::labels::Os};
use okilum_shell_viewers::{
    reader_code_file, reader_delimited,
    reader_files::{
        checked_path, direct_image_source as image_source, image_error_message, FileAction,
        LinkScope, TERMINAL_LABEL,
    },
};
use std::path::PathBuf;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn issue2984_heic_and_heif_open_the_image_viewer_and_embed_decoder() {
    let directory = tempfile::tempdir().unwrap();
    for name in ["photo.heic", "photo.HEIF"] {
        let path = directory.path().join(name);
        std::fs::write(&path, b"dispatch checks only; not decoded here").unwrap();
        let preview = FilePreview::load(directory.path(), name).unwrap();
        assert!(preview.image, "HEIC must open the existing image viewer");
        assert!(matches!(image_source(path), ImageSource::Custom(_)));
    }
    let unknown = anyhow::anyhow!("decoder failed").into();
    assert_eq!(
        image_error_message(&unknown),
        "This image couldn’t be read."
    );
    assert!(matches!(
        image_source(directory.path().join("ordinary.png")),
        ImageSource::Resource(_)
    ));
}

#[gpui::test]
fn json_files_show_pretty_or_raw_without_touching_the_file(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n").unwrap();
    let raw = r#"{"key":"ABC-1","fields":{"labels":["a","b"],"empty":{}}}"#;
    std::fs::write(root.join("ticket.json"), raw).unwrap();
    std::fs::write(root.join("broken.json"), "{\n  \"a\": 1,\n}").unwrap();
    std::fs::write(root.join("tool.py"), "print(1)\n").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = reader_viewer_chrome::open_with_test_defaults(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let shown = |visual: &mut VisualTestContext| {
        reader.update(visual, |r| {
            r.code_view_input()
                .expect("code view loaded")
                .read(r.cx())
                .value()
                .to_string()
        })
    };
    let open = |visual: &mut VisualTestContext, rel: &'static str| {
        reader.update(visual, |r| r.preview_file(rel));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };

    // Pretty by default: indented, keys in file order.
    open(visual, "ticket.json");
    let pretty = okilum_core::json_view::pretty(raw).unwrap();
    assert_eq!(shown(visual), pretty);
    assert!(shown(visual).starts_with("{\n  \"key\": \"ABC-1\",\n  \"fields\": {"));
    // Raw shows the original line.
    let raw_button =
        reader_viewer_chrome::measured_bounds(visual, "code-view-raw").expect("Raw button");
    visual.simulate_click(raw_button.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(shown(visual), raw);
    let pretty_button = reader_viewer_chrome::measured_bounds(visual, "code-view-formatted")
        .expect("Pretty button");
    visual.simulate_click(pretty_button.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(shown(visual), pretty);
    // Viewing never writes.
    assert_eq!(
        std::fs::read_to_string(root.join("ticket.json")).unwrap(),
        raw
    );

    // Invalid JSON stays raw and says where.
    open(visual, "broken.json");
    assert_eq!(shown(visual), "{\n  \"a\": 1,\n}");
    assert!(visual.debug_bounds("code-status").is_some());

    // Positive control: other code files get no Pretty/Raw switch.
    open(visual, "tool.py");
    assert_eq!(shown(visual), "print(1)\n");
    assert!(visual.debug_bounds("code-view-raw").is_none());
}

#[gpui::test]
fn code_file_view_is_read_only_finds_and_edits_within_the_cap(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n").unwrap();
    let code = "import os\n\ndef main() -> None:\n    print(os.getcwd())\n";
    std::fs::write(root.join("tool.py"), code).unwrap();
    let big = vec![b' '; reader_code_file::MAX_BYTES as usize + 1];
    std::fs::write(root.join("big.json"), big).unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = reader_viewer_chrome::open_with_test_defaults(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update(visual, |r| r.preview_file("tool.py"));
    visual.run_until_parked();
    reader.update(visual, |r| {
        let input = r.code_view_input().expect("code view loaded");
        assert_eq!(input.read(r.cx()).value().as_ref(), code);
        assert!(
            !input.read(r.cx()).is_editable(),
            "the code view is read-only"
        );
        assert!(!input.read(r.cx()).search_session().open);
        // The read-only file uses the shared header field, never a toolkit strip.
        r.open_find();
        let find = r.viewer_chrome().find.unwrap();
        assert!(find.input.focus_handle(r.cx()).is_focused(r.window()));
        assert!(!input.read(r.cx()).search_session().open);
        assert!(r.code_file_editable());
        r.toggle_source();
        let editor = r.editing_input().expect("Edit opens the file");
        assert_eq!(editor.read(r.cx()).value().as_ref(), code);
        assert!(editor.read(r.cx()).is_editable());
    });
    reader.update(visual, |r| {
        r.toggle_source();
        r.preview_file("big.json");
    });
    visual.run_until_parked();
    reader.update(visual, |r| {
        assert!(
            r.code_view_input().is_none(),
            "over the cap: a note, no editor"
        );
        assert!(!r.code_file_editable());
        r.toggle_source();
        assert!(r.editing_input().is_none(), "Edit stays off over the cap");
    });
}

#[gpui::test]
fn delimited_attachment_edit_saves_only_changed_bytes_and_conflicts_keep_drafts(
    cx: &mut TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let state = fixture.path().join("state");
    std::fs::create_dir(&root).unwrap();
    let note = "# Unrelated Markdown\n";
    std::fs::write(root.join("note.md"), note).unwrap();
    let source = "\u{feff}name,value\r\n\"שלום, world\",\"original\"\r\n\"line\r\nnext\",123\r\n";
    for name in ["sheet.csv", "sheet.tsv", "sheet.txt"] {
        std::fs::write(root.join(name), source).unwrap();
    }
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = reader_viewer_chrome::open_with_test_defaults(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    for name in ["sheet.csv", "sheet.tsv", "sheet.txt"] {
        reader.update(visual, |r| r.preview_file(name));
        // TXT now uses CodePreview's bounded asynchronous read. Chosen Edit
        // must resume once those bytes load, independently of AST indexing.
        visual.run_until_parked();
        reader.update(visual, |r| {
            // The previous file was left in Edit; that chosen mode carries
            // to the next editable file (GitHub #6).
            assert_eq!(r.editing_input().is_some(), name != "sheet.csv");
            if r.editing_input().is_none() {
                r.toggle_source();
            }
            let input = r.editing_input().unwrap();
            assert_eq!(input.read(r.cx()).value().as_ref(), source);
            let start = source.find("original").unwrap();
            input.update(r.app(), |s, cx| s.set_selected_range(start..start + 8, cx));
        });
        visual.simulate_input("changed");
        visual.run_until_parked();
        let changed = source.replacen("original", "changed", 1);
        reader.update(visual, |r| {
            assert!(r.save_source());
            r.toggle_source();
            assert!(r.editing_input().is_none());
        });
        visual.run_until_parked();
        assert_eq!(std::fs::read(root.join(name)).unwrap(), changed.as_bytes());
        assert_eq!(
            std::fs::read(root.join("note.md")).unwrap(),
            note.as_bytes()
        );
        reader.update(visual, |r| {
            if reader_delimited::eligible(name) {
                assert!(r.code().unwrap().read(r.cx()).table_view().is_some());
            }
            r.toggle_source();
            r.toggle_live_preview();
            assert!(!r.source_live_preview());
            r.open_find();
            let field = r.file_editor_find_target().expect("file Edit header Find");
            assert!(field.input.focus_handle(r.cx()).is_focused(r.window()));
            let input = r.editing_input().unwrap();
            let source = input.read(r.cx());
            assert!(
                !source.search_session().open,
                "the old toolkit strip stays closed"
            );
        });
        visual.simulate_input("changed");
        visual.run_until_parked();
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(70));
        visual.run_until_parked();
        reader.update(visual, |r| {
            assert_eq!(
                r.file_editor_find_target().unwrap().count.as_deref(),
                Some("1 of 1")
            );
            let input = r.editing_input().unwrap();
            let source = input.read(r.cx());
            assert!(source.search_session().external_presentation && !source.search_session().open);
            assert_eq!(
                r.editing_input().unwrap().read(r.cx()).value().as_ref(),
                changed,
                "typing the Find query never edits the file buffer"
            );
            r.set_editing_value("recoverable local draft");
        });
        visual.run_until_parked();
        std::fs::write(root.join(name), "external change").unwrap();
        reader.update(visual, |r| {
            assert!(!r.save_source());
            r.preview_file("note.md");
            assert_eq!(
                r.selected_file(),
                name,
                "navigation cannot discard a conflicted draft"
            );
            assert_eq!(
                r.editing_input().unwrap().read(r.cx()).value().as_ref(),
                "recoverable local draft"
            );
        });
        assert_eq!(
            std::fs::read_to_string(root.join(name)).unwrap(),
            "external change"
        );
        // Release the editor's real writer lock before simulating restart.
        reader.update(visual, |r| r.drop_editing());
        let store = okilum_core::file_editor::FileEditor::open(
            &root.join(name),
            &state.join("editor-drafts"),
        )
        .unwrap();
        assert_eq!(store.text(), "recoverable local draft");
        assert!(store.dirty());
        drop(store);
        reader.update(visual, |r| {
            r.preview_file("note.md");
        });
    }
    assert_eq!(std::fs::read_to_string(root.join("note.md")).unwrap(), note);
}

fn clipboard_text(visual: &mut VisualTestContext) -> Option<String> {
    visual.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
}

fn set_clipboard(visual: &mut VisualTestContext, text: &str) {
    let item = ClipboardItem::new_string(text.to_owned());
    visual.update(|_, cx| cx.write_to_clipboard(item));
}

/// #1733: «Copy vault path» in a sidebar row menu copies that row, so it must
/// not show the global shortcut, which copies the open note instead.
#[gpui::test]
fn row_copy_vault_path_copies_the_row_and_shows_no_open_note_shortcut(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let open = "Открытая заметка A.md";
    let row = "Папка с пробелами/Заметка B ✓.md";
    let (open_text, row_text) = ("# A\n", "# B — строка\n");
    std::fs::create_dir_all(root.join("Папка с пробелами")).unwrap();
    std::fs::write(root.join(open), open_text).unwrap();
    std::fs::write(root.join(row), row_text).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = reader_viewer_chrome::open_with_test_defaults(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some(open.into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_eq!(r.selected_file(), open));

    // The global shortcut exists, so a bound item would advertise it.
    visual.update(|_, cx| {
        let keymap = cx.key_bindings();
        assert!(
            keymap
                .borrow()
                .bindings_for_action(&CopyVaultPath)
                .next()
                .is_some(),
            "Copy vault path keeps its global shortcut"
        );
    });
    let items = row_items(&root, row, LinkScope::Vault);
    let bound = |label: &str| {
        items.iter().find_map(|item| match item {
            PopupMenuItem::Item {
                label: shown,
                action,
                handler,
                ..
            } if shown.as_ref() == label => {
                assert!(handler.is_some(), "{label} acts on the row");
                Some(action.as_ref().map(|a| a.name()))
            }
            _ => None,
        })
    };
    assert_eq!(
        bound("Copy vault path"),
        Some(None),
        "the row item shows no shortcut"
    );
    // Positive control: the inspection sees an item's bound action.
    assert_eq!(bound(Os::CURRENT.reveal()), Some(Some(RevealFile.name())));
    assert_eq!(
        bound(TERMINAL_LABEL),
        Some(Some(project_terminal::OpenInTerminal.name())),
        "#2837: the row offers its folder in the terminal with the shortcut hint"
    );

    // Choose «Copy vault path» in the production sidebar row menu for B.
    set_clipboard(visual, "clipboard sentinel");
    assert_eq!(
        clipboard_text(visual).as_deref(),
        Some("clipboard sentinel")
    );
    reader.show_row_menu(row, visual);
    visual.run_until_parked();
    // «Copy for agent» comes first for Markdown notes (#3967), then
    // «Open in ▸» when an editor is installed, then Reveal, Open in
    // terminal, Copy absolute path and Copy vault path.
    let before = 1 + usize::from(!open_in::editors().is_empty());
    let downs = vec!["down"; before + 4].join(" ");
    visual.simulate_keystrokes(&format!("{downs} enter"));
    visual.run_until_parked();
    assert_eq!(clipboard_text(visual).as_deref(), Some(row));
    reader.read_with(visual, |r| assert_eq!(r.selected_file(), open));

    // #1414: «Copy Okilum link» in the same production row menu. Building
    // and showing the menu writes nothing; the Copy creates the identity.
    let metadata = root.join(".okilum");
    reader.show_row_menu(row, visual);
    visual.run_until_parked();
    assert!(!metadata.exists(), "an open menu writes nothing");
    // Then Copy wikilink and Copy Okilum link.
    let downs = vec!["down"; before + 6].join(" ");
    visual.simulate_keystrokes(&format!("{downs} enter"));
    visual.run_until_parked();
    let link = clipboard_text(visual).unwrap();
    let id = okilum_core::vault_link_identity::read(&root)
        .unwrap()
        .expect("the Copy created the identity");
    assert_eq!(
        okilum_core::deep_link::parse(&link).unwrap().address,
        okilum_core::deep_link::Address::VaultId {
            id,
            vault: "vault".into(),
            path: row.into(),
        },
        "{link}"
    );

    // The global shortcut still copies the open note.
    reader.update(visual, |r| {
        r.dismiss_row_menu();
    });
    set_clipboard(visual, "clipboard sentinel");
    visual.simulate_keystrokes("alt-cmd-c");
    visual.run_until_parked();
    assert_eq!(clipboard_text(visual).as_deref(), Some(open));

    assert_eq!(std::fs::read_to_string(root.join(open)).unwrap(), open_text);
    assert_eq!(std::fs::read_to_string(root.join(row)).unwrap(), row_text);
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("okilum-files-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(path.join("vault")).unwrap();
        std::fs::write(path.join("vault/start.md"), "# Original note").unwrap();
        std::fs::write(path.join("vault/diagram.svg"), r#"<svg xmlns="http://www.w3.org/2000/svg" width="2600" height="862"><rect width="2600" height="862" fill="red"/></svg>"#).unwrap();
        std::fs::write(path.join("vault/report.pdf"), b"%PDF-fixture").unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn metadata_and_paths_do_not_modify_files() {
    let fixture = Fixture::new();
    let root = fixture.0.join("vault");
    let svg = FilePreview::load(&root, "diagram.svg").unwrap();
    assert!(svg.image);
    assert!(svg.details.contains("SVG"));
    let pdf = FilePreview::load(&root, "report.pdf").unwrap();
    assert!(!pdf.image);
    assert!(pdf.details.contains("12 bytes"));
    assert!(FilePreview::load(&root, "missing.svg").is_err());
    assert!(checked_path(&root, "../").is_err());
    assert_eq!(
        std::fs::read(root.join("report.pdf")).unwrap(),
        b"%PDF-fixture"
    );
}

#[gpui::test]
fn file_selection_stays_in_reader_and_copy_targets_the_file(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = fixture.0.join("vault");
    // A PDF selection starts the viewer's real worker thread.
    cx.executor().allow_parking();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        set_test_session_directory(fixture.0.join("state"), cx);
    });
    let (reader, visual) = reader_viewer_chrome::open_with_test_defaults(
        cx,
        Launch {
            vault: Some(root.clone()),
            index_dir: Some(fixture.0.join("index")),
            panel_settings_override: Some(fixture.0.join("panels.json")),
            ..Default::default()
        },
    );
    let drawing_source =
        include_str!("../../../okilum-core/tests/fixtures/excalidraw/elements.excalidraw.md");
    let literal = "# This is plain text\n[[No automatic navigation]]\n";
    for path in ["plain.txt", "plain.log", "plain.csv"] {
        std::fs::write(root.join(path), literal).unwrap();
    }
    for path in [
        "Схема.excalidraw.md",
        "Board.excalidraw",
        "Board.EXCALIDRAW.MD",
    ] {
        std::fs::write(root.join(path), drawing_source).unwrap();
    }
    visual.run_until_parked();
    reader.update(visual, |reader| {
        reader.preview_file("diagram.svg");
        assert_eq!(reader.selected_file(), "diagram.svg");
        assert!(reader.preview_image());
        reader.toggle_source();
        assert!(reader.editing_input().is_none());
        reader.file_action(FileAction::Relative);
        assert_eq!(
            reader.app().read_from_clipboard().unwrap().text().unwrap(),
            "diagram.svg"
        );
        reader.file_action(FileAction::Wiki);
        assert_eq!(
            reader.app().read_from_clipboard().unwrap().text().unwrap(),
            "[[diagram.svg|diagram]]"
        );
        // #1049, #1414: the external link names the vault by its folder
        // and by the identity the Copy created.
        reader.copy_document_link();
        let link = reader.app().read_from_clipboard().unwrap().text().unwrap();
        assert!(
            link.starts_with("okilum://v/vault/diagram.svg?vault_id="),
            "{link}"
        );
        let parsed = okilum_core::deep_link::parse(&link).unwrap();
        assert_eq!(
            okilum_core::deep_link::resolve(
                &parsed,
                std::slice::from_ref(&reader.vault_root().to_path_buf()),
                &|path| { path.is_file() }
            ),
            okilum_core::deep_link::Resolution::Open {
                root: reader.vault_root().to_path_buf(),
                rel: "diagram.svg".into(),
                position: Default::default(),
            },
            "the copied link opens this file"
        );
        reader.preview_file("report.pdf");
        assert!(!reader.preview_image());
        assert!(reader.pdf().is_some(), "a PDF opens inline");
        assert_eq!(reader.last_history_entry(), "report.pdf");
        reader.preview_file("plain.txt");
        assert_eq!(reader.selected_file(), "plain.txt");
        assert!(reader.code().is_some());
        reader.file_action(FileAction::Relative);
        assert_eq!(
            reader.app().read_from_clipboard().unwrap().text().unwrap(),
            "plain.txt"
        );
        assert!(!reader.single_file(), "vault-mode positive control");
        reader.preview_file("plain.csv");

        assert!(reader
            .code()
            .unwrap()
            .read(reader.cx())
            .table_view()
            .is_some());
        assert!(!reader.preview_has_text());
        assert!(
            !reader.preview_has_log(),
            "CSV attachments use the read-only table preview"
        );
        assert_eq!(reader.selected_file(), "plain.csv");
        assert_eq!(
            std::fs::read_to_string(root.join("plain.csv")).unwrap(),
            literal
        );
        reader.preview_file("plain.log");

        assert!(
            reader.preview_has_log(),
            "vault logs use the structured viewer"
        );
        assert!(!reader.preview_has_text());
        for (path, name) in [
            ("Схема.excalidraw.md", "Схема"),
            ("Board.excalidraw", "Board"),
            ("Board.EXCALIDRAW.MD", "Board"),
        ] {
            reader.preview_file(path);
            assert_eq!(reader.selected_title(), name);
            assert_eq!(reader.note_label(path), name);
            assert_eq!(reader.selected_file(), path);
            assert_eq!(reader.last_history_entry(), path);
            reader.file_action(FileAction::Relative);
            assert_eq!(
                reader.app().read_from_clipboard().unwrap().text().unwrap(),
                path
            );
            assert_eq!(
                std::fs::read_to_string(root.join(path)).unwrap(),
                drawing_source
            );
        }
    });
    // The title assertions above deliberately select drawings. Restore the
    // PDF before testing its real keyboard focus and zoom handlers.
    reader.update(visual, |reader| {
        reader.preview_file("report.pdf");
        assert!(reader.pdf().is_some(), "restore PDF for zoom checks");
    });
    // Zoom keys reach the viewer through the Reader's PDF key context.
    visual.run_until_parked();
    let zoom = |visual: &mut VisualTestContext| {
        reader.read_with(visual, |reader| {
            reader.pdf().unwrap().read(reader.cx()).zoom_step()
        })
    };
    let fit = zoom(visual);
    let note_zoom = visual.update(|_, cx| reader_ui_state::text_zoom(cx));
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-="
    } else {
        "ctrl-="
    });
    assert_eq!(zoom(visual), fit + 1);
    visual.update(|_, cx| {
        assert_eq!(
            reader_ui_state::text_zoom(cx),
            note_zoom,
            "PDF zoom never changes note text zoom"
        )
    });
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-0"
    } else {
        "ctrl-0"
    });
    assert_eq!(zoom(visual), fit);
    reader.update(visual, |reader| {
        reader.preview_file("diagram.svg");
        assert!(reader.pdf().is_none());
    });
    assert_eq!(visual.opened_url(), None);
    assert_eq!(
        std::fs::read_to_string(root.join("plain.txt")).unwrap(),
        literal
    );
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        "# Original note"
    );
}

// The «Open in terminal» Reader tests (#2837, #4004).
mod terminal_tests;
