//! Fixture for the tree breadcrumbs integration harness (`tests/reader_tree_breadcrumbs.rs`, #3241).
use crate::reader_actions::bind_keys;
use crate::*;
use gpui::{px, size, Entity, ScrollStrategy, TestAppContext, VisualTestContext};
use okilum_shell_text::reader_sidebar_actions::SideItem;

/// Reader window for GPUI tree-breadcrumb tests.
#[derive(Clone)]
pub struct TreeBreadcrumbsReader(pub(crate) Entity<Reader>);

impl TreeBreadcrumbsReader {
    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut Reader, &mut Context<Reader>) -> R,
    ) -> R {
        self.0.update(visual, f)
    }

    pub fn update_in<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut Reader, &mut Window, &mut Context<Reader>) -> R,
    ) -> R {
        self.0.update_in(visual, f)
    }

    pub fn read_with<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&Reader, &App) -> R,
    ) -> R {
        self.0.read_with(visual, f)
    }

    pub fn sidebar_items_named(&self, visual: &VisualTestContext, vault: &str) -> Vec<SideItem> {
        self.0
            .read_with(visual, |reader, _| reader.sidebar_items_named(vault))
    }
}

pub fn fixture(
    cx: &mut TestAppContext,
) -> (
    TreeBreadcrumbsReader,
    &mut VisualTestContext,
    tempfile::TempDir,
) {
    fixture_with_branch(cx, "Area/LongDeepDirectory/Leaf", &[])
}

pub fn fixture_with_branch<'a>(
    cx: &'a mut TestAppContext,
    branch: &str,
    roots: &[&str],
) -> (
    TreeBreadcrumbsReader,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    std::fs::create_dir_all(vault.join(branch)).unwrap();
    for folder in roots {
        std::fs::create_dir_all(vault.join(folder)).unwrap();
    }
    std::fs::write(vault.join("@Index.md"), "# Vault Index — Bird View\n").unwrap();
    std::fs::write(vault.join("Other.md"), "# Another document\n").unwrap();
    std::fs::write(vault.join("@hidden.md"), "# Hidden fixture\n").unwrap();
    for index in 0..50 {
        std::fs::write(
            vault.join(format!("{branch}/Note {index:02}.md")),
            "# Note\n",
        )
        .unwrap();
    }
    cx.update(|cx| {
        crate::test_init(cx);
        bind_keys(cx);
        reader_ui_state::install(&temp.path().join("state"), cx);
        cx.set_global(reader_history::TestSessionDirectory(
            temp.path().join("history"),
        ));
    });
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(vault),
                    note: Some("Other.md".into()),
                    index_dir: Some(temp.path().join("index")),
                    panel_settings_override: Some(temp.path().join("panels.json")),
                    session_directory: Some(temp.path().join("session")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    visual.simulate_resize(size(px(1400.), px(600.)));
    let reader = TreeBreadcrumbsReader(reader.unwrap());
    reader.update(visual, |view, cx| {
        view.panels.open(reader_layout::Panel::Notes);
        view.panel_widths.notes = 225.;
        view.tree
            .set_subtree(branch.split('/').next().unwrap(), true);
        view.tree.cursor = None;
        cx.notify();
    });
    visual.run_until_parked();
    (reader, visual, temp)
}

pub use SideItem;
