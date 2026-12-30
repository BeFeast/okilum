use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::RopeExt as _;
use okilum_core::deep_link::Position;
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use std::{path::Path, time::Duration};

fn at(line: u32, column: Option<u32>) -> Position {
    Position {
        line: Some(line),
        column,
        ..Default::default()
    }
}

#[gpui::test]
fn copy_link_to_heading_names_the_heading_under_the_pointer(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("Notes");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("Plan.md"),
        "# Plan\n\nIntro paragraph.\n\n## Next steps & risks\n\nBody.\n",
    )
    .unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("Plan.md".into()),
            index_dir: Some(temp.join("cache")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1000.), px(600.)));
    visual.run_until_parked();
    let (heading, paragraph) = reader.read_with(visual, |v, _| {
        let heading = v.outline_block("Next steps & risks").unwrap();
        (v.block_center(heading), v.block_center(1))
    });
    reader.read_with(visual, |v, _| {
        assert_eq!(v.heading_at(heading).as_deref(), Some("Next steps & risks"));
        assert_eq!(
            v.heading_at(paragraph),
            None,
            "positive control: a paragraph"
        );
    });
    // #943: over a link inside the heading, only the link's menu opens.
    reader.update_visual(visual, |v| {
        v.set_pointer_link(Some("okilum://open/Other.md".into()));
        assert_eq!(
            v.view().heading_at(heading),
            None,
            "a link claims the right-click"
        );
        v.set_pointer_link(None);
        assert!(
            v.view().heading_at(heading).is_some(),
            "positive control: off the link"
        );
    });
    let identity = root.join(okilum_core::vault_link_identity::FILE);
    assert!(
        !root.join(".okilum").exists(),
        "finding the heading writes nothing"
    );
    reader.update_visual(visual, |v| {
        v.copy_heading_link("Next steps & risks".into());
        let link = v.clipboard_text();
        // #1414: the folder name for older Okilum, the identity for this one.
        let id = okilum_core::vault_link_identity::read(&root)
            .unwrap()
            .expect("the first Copy creates the identity");
        assert_eq!(
            link,
            format!("okilum://v/Notes/Plan.md?vault_id={id}#Next%20steps%20%26%20risks")
        );
        let parsed = okilum_core::deep_link::parse(&link).unwrap();
        assert_eq!(
            parsed.position.heading.as_deref(),
            Some("Next steps & risks")
        );
        // Broken identity metadata: refused, clipboard and bytes kept.
        std::fs::write(&identity, "broken identity").unwrap();
        v.write_clipboard("keep clipboard".into());
        v.copy_heading_link("Plan".into());
        v.copy_document_link();
        assert_eq!(v.clipboard_contents().as_deref(), Some("keep clipboard"));
        assert_eq!(
            std::fs::read_to_string(&identity).unwrap(),
            "broken identity"
        );
    });
}

/// #1439: every Copy in a single-file view (the note, a heading, the
/// caret, a link's address) copies `okilum://file/…` for this folder's
/// files, which resolves to the file on its own; in a vault the same
/// Copies carry the vault's identity. Nothing is written beside the file.
#[gpui::test]
fn every_copy_names_the_file_in_a_single_file_view_and_the_vault_otherwise(
    cx: &mut TestAppContext,
) {
    use okilum_core::deep_link::{parse, resolve, Address, Resolution};
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let folder = temp.join("Outside");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(
        folder.join("Landing.md"),
        "# Landing\n\nSee [[Other]].\n\n## Distant checkpoint\n\nBody.\n",
    )
    .unwrap();
    std::fs::write(folder.join("Other.md"), "# Other\n").unwrap();
    let folder = folder.canonicalize().unwrap();
    fn open<'a>(
        cx: &'a mut TestAppContext,
        folder: &Path,
        state: &Path,
        single_file: bool,
    ) -> (OpenReader, &'a mut gpui::VisualTestContext) {
        let (reader, visual) = OpenReader::mount(
            cx,
            Opts {
                vault: Some(folder.to_path_buf()),
                note: Some("Landing.md".into()),
                single_file,
                index_dir: Some(state.join(format!("cache-{single_file}"))),
                session_directory: Some(state.join(format!("state-{single_file}"))),
                ..Default::default()
            },
        );
        visual.simulate_resize(size(px(1000.), px(600.)));
        visual.run_until_parked();
        (reader, visual)
    }
    // Every Copy entry point, as its menu item or command calls it.
    let copies = |reader: &OpenReader, visual: &mut gpui::VisualTestContext| {
        reader.update_visual(visual, |v| {
            let mut copied = Vec::new();
            v.copy_document_link();
            copied.push(("note", v.clipboard_text()));
            v.copy_heading_link("Distant checkpoint".into());
            copied.push(("heading", v.clipboard_text()));
            v.copy_link_target("Other.md".into());
            copied.push(("link address", v.clipboard_text()));
            v.toggle_source();
            copied
        })
    };
    let caret = |reader: &OpenReader, visual: &mut gpui::VisualTestContext| {
        visual.run_until_parked();
        reader.update_visual(visual, |v| {
            assert!(v.editing(), "the caret needs the editor");
            v.copy_link_to_line();
            v.clipboard_text()
        })
    };

    let (reader, visual) = open(cx, &folder, &temp, true);
    assert!(reader.read_with(visual, |v, _| v.single_file()));
    let mut copied = copies(&reader, &mut *visual);
    copied.push(("caret", caret(&reader, &mut *visual)));
    for (entry, link) in &copied {
        let parsed = parse(link).unwrap_or_else(|e| panic!("{entry}: {link}: {e:?}"));
        assert!(
            matches!(parsed.address, Address::File(_)),
            "{entry}: {link}"
        );
        let want = if *entry == "link address" {
            "Other.md"
        } else {
            "Landing.md"
        };
        match resolve(&parsed, &[], &|p| p.is_file()) {
            Resolution::SingleFile { file, position } => {
                assert_eq!(file, folder.join(want), "{entry}");
                match *entry {
                    "heading" => {
                        assert_eq!(position.heading.as_deref(), Some("Distant checkpoint"))
                    }
                    "caret" => assert!(position.line.is_some(), "{link}"),
                    _ => assert_eq!(position, Default::default(), "{entry}"),
                }
            }
            other => panic!("{entry}: {link}: {other:?}"),
        }
    }
    assert!(
        !folder.join(".okilum").exists(),
        "a single-file view writes nothing beside its file"
    );

    // Positive control: the same Copies in a vault window carry its identity.
    let (reader, visual) = open(cx, &folder, &temp, false);
    let mut copied = copies(&reader, &mut *visual);
    copied.push(("caret", caret(&reader, &mut *visual)));
    let id = okilum_core::vault_link_identity::read(&folder)
        .unwrap()
        .unwrap();
    for (entry, link) in &copied {
        match parse(link).unwrap().address {
            Address::VaultId {
                id: copied_id,
                vault,
                ..
            } => {
                assert_eq!(
                    (copied_id.as_str(), vault.as_str()),
                    (id.as_str(), "Outside"),
                    "{entry}"
                )
            }
            other => panic!("{entry}: {link}: {other:?}"),
        }
    }
}

#[gpui::test]
fn links_land_on_lines_in_reader_and_editor(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    // Paragraph i is block i-1 at file line 2i+2 (three frontmatter lines).
    let body: String = (1..=60).map(|i| format!("Paragraph {i}.\n\n")).collect();
    let target = format!("---\ntitle: Target\n---\n{body}");
    std::fs::write(root.join("target.md"), &target).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\nFirst line.\n").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            index_dir: Some(temp.join("cache")),
            // Editing needs a draft-recovery directory.
            session_directory: Some(temp.join("state")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1000.), px(600.)));
    visual.run_until_parked();
    let settle = |visual: &mut gpui::VisualTestContext| {
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
    };

    // Reader: line 82 is paragraph 40, block 39.
    reader.update_visual(visual, |v| v.open_link("target.md", at(82, None)));
    settle(visual);
    reader.read_with(visual, |v, _| {
        assert_eq!(v.current_rel(), "target.md");
        assert!(!v.editing(), "a link never enters the editor");
        assert!(v.link_notice().is_none());
        assert_eq!(v.scroll_top_item(), 39);
        assert_eq!(v.flash_block(), Some(39), "landed block flashes");
    });
    assert!(
        visual.debug_bounds("reader-landing-flash").is_some(),
        "the highlight is drawn"
    );
    visual.executor().advance_clock(Duration::from_millis(1500));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(v.flash_block().is_none(), "it fades once")
    });
    // Positive control: the same note without a line opens at the top.
    reader.update_visual(visual, |v| v.open_link("start.md", Position::default()));
    settle(visual);
    reader.update_visual(visual, |v| v.open_link("target.md", Position::default()));
    settle(visual);
    reader.read_with(visual, |v, _| {
        assert_eq!(v.scroll_top_item(), 0);
        assert!(v.flash_block().is_none(), "a bare link highlights nothing");
    });

    // Editor, same note, unsaved edit: the caret moves, the edit stays.
    reader.update_visual(visual, |v| {
        v.toggle_source();
        let edited = target.replacen("Paragraph 1.", "Paragraph one.", 1);
        v.set_editor_value(&edited);
        v.open_link("target.md", at(10, Some(4)));
    });
    settle(visual);
    reader.read_with(visual, |v, cx| {
        assert_eq!(v.editing_caret_line(), Some(10));
        let input = v.source_input().unwrap();
        let input = input.read(cx);
        assert_eq!(
            input.cursor_position().character,
            3,
            "column counts characters"
        );
        assert!(
            input.value().contains("Paragraph one."),
            "unsaved edit kept"
        );
    });
    assert_eq!(
        std::fs::read_to_string(root.join("target.md")).unwrap(),
        target
    );
    // Out of range clamps to the last line.
    reader.update_visual(visual, |v| v.open_link("target.md", at(9999, None)));
    settle(visual);
    reader.read_with(visual, |v, cx| {
        let last = v.source_input().unwrap().read(cx).text().lines_len();
        assert_eq!(v.editing_caret_line(), Some(last));
    });

    // Another note while editing: saved, opened, still in the editor.
    reader.update_visual(visual, |v| v.open_link("start.md", at(3, Some(6))));
    settle(visual);
    reader.read_with(visual, |v, _| {
        assert_eq!(v.current_rel(), "start.md");
        assert!(v.editing(), "the editor stays the mode");
        assert_eq!(v.editing_caret_line(), Some(3));
    });
    assert!(std::fs::read_to_string(root.join("target.md"))
        .unwrap()
        .contains("Paragraph one."));
}
