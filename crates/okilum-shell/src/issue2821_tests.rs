//! Reader-hosted cross-surface check using the same public synthetic fixture as core.
//! Standalone tree, attachment, template, and language precedence tests live in
//! `okilum_shell_text::issue2821_tests` (#3241).
use super::*;
use ::core::prelude::v1::test;
#[path = "../../okilum-core/tests/support/at_vault.rs"]
mod fixture;

#[gpui::test]
fn at_root_header_and_mixed_folder_activation_use_actual_index(cx: &mut gpui::TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    fixture::populate(&root);
    cx.update(|cx| {
        crate::test_init(cx);
        bind_keys(cx);
    });
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Area/Links.md".into()),
                    index_dir: Some(temp.path().join("cache")),
                    session_directory: Some(temp.path().join("state")),
                    panel_settings_override: Some(temp.path().join("panels.json")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    let reader = reader.unwrap();
    visual.simulate_resize(size(px(1400.), px(860.)));
    visual.run_until_parked();
    reader.update(visual, |view, cx| {
        view.sidebar.left_mode = reader_sidebar::LeftMode::Tree;
        view.panels.open(reader_layout::Panel::Notes);
        view.sync_tree();
        Arc::make_mut(&mut view.backlink_titles)
            .insert("Legacy/_index.md".into(), "Ordinary note".into());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("tree-vault-index").is_some(),
        "root index header must be rendered"
    );
    let header = visual.debug_bounds("tree-vault-index").unwrap();
    visual.simulate_click(header.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |view, _| {
        assert_eq!(view.pane.current_rel, "@Index.md");
        assert_eq!(view.vault_index_path().as_deref(), Some("@Index.md"));
        assert_eq!(view.backlink_title("Area/@index.md").0, "Area");
        assert_eq!(view.backlink_title("Legacy/_index.md").0, "Ordinary note");
    });
    reader.update_in(visual, |view, window, cx| {
        view.sync_tree();
        let row = view
            .tree
            .rows
            .iter()
            .find(|row| row.path == "Mixed")
            .unwrap()
            .clone();
        view.activate_tree_row(&row, window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |view, _| {
        assert_eq!(view.pane.current_rel, "Mixed/@index.md");
        assert!(
            view.link_notice.is_none(),
            "one @ index must suppress legacy ambiguity"
        );
    });
    reader.update(visual, |view, _| {
        let asset = "@Assets/Clippings/Nested/clip.md".to_owned();
        let note = "@Private/y.md".to_owned();
        view.sidebar.recent = vec![(asset.clone(), 1), (note.clone(), 1)];
        view.sidebar.pinned = vec![asset.clone(), note.clone()];
        view.tree.set_show_hidden(true);
        for menu in [
            reader_title_nav::Menu::Recent,
            reader_title_nav::Menu::Pinned,
        ] {
            let listed = view.nav_entries(menu, 2);
            assert!(
                listed.iter().all(|entry| entry.path != asset),
                "history cannot turn a Markdown asset into a note"
            );
            assert!(
                listed.iter().any(|entry| entry.path == note),
                "ordinary @ notes remain available with Show hidden on"
            );
        }
    });
}
