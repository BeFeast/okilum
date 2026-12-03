//! Re-exports the tree model and keeps Reader-hosted integration tests.

pub(crate) use okilum_shell_kit::reader_tree::*;

#[cfg(test)]
mod tests {
    use super::Tree;
    use std::collections::BTreeSet;

    #[gpui::test]
    fn sidebar_titles_follow_reconciled_sources_and_keep_note_identity(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::*;
        cx.update(crate::test_init);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        for (name, text) in [
            ("24q4.md", "---\ntitle: Old title\n---\n# Quarterly plans\n"),
            ("legacy.md", "---\ntitle: Legacy title\n---\nBody\n"),
            ("plain.md", "No heading or metadata.\n"),
            ("duplicate.md", "# Quarterly plans\n"),
            ("Upper.MD", "# Upper title\n"),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        cx.update(|cx| {
            crate::reader_ui_state::install(&temp.path().join("state"), cx);
            crate::reader_ui_state::set_tree_note_titles(true, cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("24q4.md".into()),
                        index_dir: Some(temp.path().join("index")),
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
        visual.simulate_resize(size(px(1200.), px(800.)));
        visual.run_until_parked();
        reader.update(visual, |reader, cx| {
            reader.sidebar.left_mode = reader_sidebar::LeftMode::Tree;
            reader.panels.open(reader_layout::Panel::Notes);
            assert_eq!(
                reader.backlink_titles.get("24q4.md").map(String::as_str),
                Some("Quarterly plans"),
                "reconciled title positive control"
            );
            // Recent and Pinned (title bar, #1508) label notes the same way.
            assert_eq!(reader.note_label("24q4.md"), "Quarterly plans");
            assert_eq!(reader.note_label("Upper.MD"), "Upper title");
            assert!(!reader.tree.is_directory("Upper.MD"));
            assert_eq!(reader.note_label("legacy.md"), "Legacy title");
            assert_eq!(
                reader
                    .tree
                    .rows
                    .iter()
                    .map(|r| (r.path.as_str(), r.label.as_str()))
                    .collect::<Vec<_>>(),
                [
                    ("legacy.md", "Legacy title"),
                    ("plain.md", "plain"),
                    ("24q4.md", "Quarterly plans"),
                    ("duplicate.md", "Quarterly plans"),
                    ("Upper.MD", "Upper title"),
                ]
            );
            cx.notify();
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.simulate_next_frame(cx));
        let row = visual
            .debug_bounds("tree-row-duplicate.md")
            .expect("rendered title row positive control");
        visual.simulate_click(row.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert_eq!(reader.pane.current_rel, "duplicate.md")
        });

        // Updating metadata and adding a sibling exercises the topology refresh
        // that must retain titles belonging to the same root.
        std::fs::write(
            root.join("legacy.md"),
            "---\ntitle: A revised title\n---\nBody\n",
        )
        .unwrap();
        std::fs::write(root.join("added.md"), "# Added title\n").unwrap();
        reader.update_in(visual, |reader, window, cx| {
            reader.apply_vault_changes(
                okilum_core::Changes {
                    changed: BTreeSet::from(["legacy.md".into(), "added.md".into()]),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert_eq!(reader.note_label("legacy.md"), "A revised title");
            assert_eq!(reader.note_label("24q4.md"), "Quarterly plans");
            assert_eq!(reader.tree.rows[0].label, "A revised title");
            assert_eq!(reader.pane.current_rel, "duplicate.md");
        });
        assert_eq!(
            std::fs::read_to_string(root.join("24q4.md")).unwrap(),
            "---\ntitle: Old title\n---\n# Quarterly plans\n"
        );
    }

    #[test]
    fn issue2844_templates_follow_hidden_preference_and_remain_available() {
        use okilum_core::{note_templates::Catalog, vault::Vault};
        for folder in [
            "@Schema/Templates",
            "_Assets/Templates",
            ".templates/Notes",
            "Ordinary/Templates",
        ] {
            let root = tempfile::tempdir().unwrap();
            let state = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(root.path().join(folder)).unwrap();
            std::fs::write(root.path().join(folder).join("Note.md"), "# {{title}}\n").unwrap();
            crate::reader_templates::save(root.path(), state.path(), &root.path().join(folder))
                .unwrap();
            let configured = crate::reader_templates::load(root.path(), state.path()).unwrap();
            assert_eq!(configured, folder, "Settings retains the configured path");
            let catalog = Catalog::load_with_folder(root.path(), Some(&configured)).unwrap();
            assert_eq!(
                catalog.files,
                ["Note.md"],
                "New note still has the template"
            );
            let vault = Vault::scan(root.path()).unwrap();
            let mut tree = Tree::default();
            tree.refresh(root.path(), &vault.entries);
            let ancestor = folder.split('/').next().unwrap();
            tree.set_subtree(ancestor, true);
            let special = folder.starts_with(['@', '.']);
            for path in [
                ancestor.to_owned(),
                folder.into(),
                format!("{folder}/Note.md"),
            ] {
                assert_eq!(tree.hidden_by_preference(&path), special, "{path}");
                assert_eq!(tree.rows.iter().any(|r| r.path == path), !special, "{path}");
            }
            tree.set_show_hidden(true);
            tree.set_subtree(ancestor, true);
            for path in [
                ancestor.to_owned(),
                folder.into(),
                format!("{folder}/Note.md"),
            ] {
                let row = tree.rows.iter().find(|r| r.path == path).unwrap();
                assert_eq!(row.hidden, special, "marker on {path}");
                assert!(!tree.hidden_by_preference(&path));
            }
            tree.set_show_hidden(false);
            assert_eq!(tree.rows.iter().any(|r| r.path == ancestor), !special);
        }
    }
}
