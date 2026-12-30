//! Reader-hosted cross-surface check using the same public synthetic fixture as core.
//! Standalone tree, attachment, template, and language precedence tests live in
//! `okilum_shell_text::issue2821_tests` (#3241).
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::document_link_landing_fixture::{self as harness, Launch};
use okilum_shell_kit::{reader_layout, reader_sidebar};

#[path = "../../../okilum-core/tests/support/at_vault.rs"]
mod fixture;

#[gpui::test]
fn at_root_header_and_mixed_folder_activation_use_actual_index(cx: &mut gpui::TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    fixture::populate(&root);
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some("Area/Links.md".into()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(temp.path().join("state")),
            panel_settings_override: Some(temp.path().join("panels.json")),
            ..Launch::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(860.)));
    visual.run_until_parked();
    reader.update(visual, |view| {
        view.sidebar_mut().left_mode = reader_sidebar::LeftMode::Tree;
        view.panels_mut().open(reader_layout::Panel::Notes);
        view.sync_tree();
        view.insert_backlink_title("Legacy/_index.md".into(), "Ordinary note".into());
        view.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("tree-vault-index").is_some(),
        "root index header must be rendered"
    );
    let header = visual.debug_bounds("tree-vault-index").unwrap();
    visual.simulate_click(header.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |view| {
        assert_eq!(view.current_rel(), "@Index.md");
        assert_eq!(view.vault_index_path().as_deref(), Some("@Index.md"));
        assert_eq!(view.backlink_title("Area/@index.md"), "Area");
        assert_eq!(view.backlink_title("Legacy/_index.md"), "Ordinary note");
    });
    reader.update(visual, |view| {
        view.sync_tree();
        let row = view
            .tree()
            .rows
            .iter()
            .find(|row| row.path == "Mixed")
            .unwrap()
            .clone();
        view.activate_tree_row(&row);
    });
    visual.run_until_parked();
    reader.read_with(visual, |view| {
        assert_eq!(view.current_rel(), "Mixed/@index.md");
        assert!(
            !view.link_notice_shown(),
            "one @ index must suppress legacy ambiguity"
        );
    });
    reader.update(visual, |view| {
        let asset = "@Assets/Clippings/Nested/clip.md".to_owned();
        let note = "@Private/y.md".to_owned();
        view.sidebar_mut().recent = vec![(asset.clone(), 1), (note.clone(), 1)];
        view.sidebar_mut().pinned = vec![asset.clone(), note.clone()];
        view.tree_mut().set_show_hidden(true);
        for listed in [
            view.recent_nav_entry_paths(2),
            view.pinned_nav_entry_paths(2),
        ] {
            assert!(
                listed.iter().all(|path| path != &asset),
                "history cannot turn a Markdown asset into a note"
            );
            assert!(
                listed.iter().any(|path| path == &note),
                "ordinary @ notes remain available with Show hidden on"
            );
        }
    });
}
