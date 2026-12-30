//! Fixture entry points for the title-bar navigation integration harness
//! (`tests/reader.rs` (`reader_title_nav`), #3980, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the accessors below.
use super::*;
use gpui::{size, TestAppContext, VisualTestContext};

pub use okilum_shell_kit::quick_open::{
    contexts, disambiguate, in_folder, location, NavEntry as Entry,
};
pub use okilum_shell_kit::reader_sidebar;
pub use okilum_shell_text::reader_title_nav::{switcher_face, Menu, Scope};

pub struct TitleNavReader {
    entity: Entity<Reader>,
}

impl TitleNavReader {
    /// Opens `vault` on `note.md` at a desktop width, with keys bound.
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        fixture: &Path,
        vault: &Path,
    ) -> (Self, &'a mut VisualTestContext) {
        assert!(
            okilum_write_authority::test_isolation::active(),
            "the harness runs only inside write-authority test isolation"
        );
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::reader_features::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault.to_owned()),
                        note: Some("note.md".into()),
                        index_dir: Some(fixture.join("index")),
                        session_directory: Some(fixture.join("state")),
                        ..Opts::default()
                    },
                    window,
                    cx,
                );
                // The app's unit tests start with both side panels closed (#321,
                // `cfg!(not(test))` in `Reader::new`); this library is built
                // without cfg(test), so apply the same default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        (
            Self {
                entity: reader.unwrap(),
            },
            visual,
        )
    }

    pub fn set_recent(&self, visual: &mut VisualTestContext, recent: Vec<(String, u64)>) {
        self.entity.update(visual, |view, cx| {
            view.sidebar.recent = recent;
            cx.notify();
        });
    }

    pub fn set_recent_and_pinned(
        &self,
        visual: &mut VisualTestContext,
        recent: Vec<(String, u64)>,
        pinned: Vec<String>,
    ) {
        self.entity.update(visual, |view, cx| {
            view.sidebar.recent = recent;
            view.sidebar.pinned = pinned;
            cx.notify();
        });
    }

    pub fn set_archive_shortcuts(
        &self,
        visual: &mut VisualTestContext,
        shortcuts: reader_sidebar::cutover::ArchiveShortcuts,
    ) {
        self.entity.update(visual, |view, _| {
            view.sidebar.archive_shortcuts = Some(shortcuts);
        });
    }

    pub fn nav_scope(&self, visual: &mut VisualTestContext) -> Option<Scope> {
        self.entity.read_with(visual, |view, _| view.nav_scope())
    }

    pub fn set_nav_scope(&self, visual: &mut VisualTestContext, scope: Scope) {
        self.entity
            .update(visual, |view, cx| view.set_nav_scope(scope, cx));
    }

    pub fn nav_all_vault_empty(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |view, _| view.sidebar.nav_all_vault.is_empty())
    }

    pub fn toggle_hidden_files(&self, visual: &mut VisualTestContext) {
        self.entity
            .update(visual, |view, cx| view.toggle_hidden_files(cx));
    }

    pub fn nav_entries(&self, visual: &mut VisualTestContext, menu: Menu, now: u64) -> Vec<Entry> {
        self.entity
            .read_with(visual, |view, _| view.nav_entries(menu, now))
    }

    pub fn nav_paths(&self, visual: &mut VisualTestContext, menu: Menu) -> Vec<String> {
        self.entity.read_with(visual, |view, _| {
            view.nav_entries(menu, reader_sidebar::now())
                .into_iter()
                .map(|e| e.path)
                .collect()
        })
    }

    pub fn title_nav_menu(&self, visual: &mut VisualTestContext) -> Option<Menu> {
        self.entity.read_with(visual, |view, _| view.title_nav.menu)
    }

    pub fn switcher_open(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |view, _| view.title_nav.switcher_open)
    }

    pub fn quick_open_open(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |view, _| view.quick_open.open)
    }

    pub fn current_rel(&self, visual: &mut VisualTestContext) -> String {
        self.entity
            .read_with(visual, |view, _| view.pane.current_rel.clone())
    }

    pub fn vault_root(&self, visual: &mut VisualTestContext) -> PathBuf {
        self.entity
            .read_with(visual, |view, _| view.vault_root.clone())
    }

    pub fn sidebar_path(&self, visual: &mut VisualTestContext) -> Option<PathBuf> {
        self.entity
            .read_with(visual, |view, _| view.sidebar_path.clone())
    }

    pub fn recent_switcher_open(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |view, _| view.recent_switcher.open())
    }

    pub fn gallery_paths(&self, visual: &mut VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |view, _| {
            view.recent_switcher
                .gallery_paths()
                .into_iter()
                .map(str::to_owned)
                .collect()
        })
    }

    pub fn gallery_selection(&self, visual: &mut VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |view, cx| {
            view.recent_switcher.gallery_selection(cx)
        })
    }

    pub fn recent_gallery_entries(&self, visual: &mut VisualTestContext) -> Vec<Entry> {
        self.entity
            .read_with(visual, |view, _| view.recent_gallery_entries())
    }

    pub fn toggle_recent_gallery(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |view, window, cx| {
            view.toggle_recent_gallery(window, cx)
        });
    }

    pub fn enter_vault_project(
        &self,
        visual: &mut VisualTestContext,
        project: okilum_t3::projects::Project,
    ) {
        self.entity.update_in(visual, |view, window, cx| {
            view.enter_vault_project(project, window, cx)
        });
    }

    pub fn leave_vault_project(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |view, window, cx| {
            view.leave_vault_project(window, cx)
        });
    }

    pub fn fixture_t3_projects(&self, visual: &mut VisualTestContext, projects: &[(&str, &str)]) {
        self.entity
            .update(visual, |view, cx| view.fixture_t3_projects(projects, cx));
    }

    pub fn tree_row_paths(&self, visual: &mut VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |view, _| {
            view.tree.rows.iter().map(|r| r.path.clone()).collect()
        })
    }

    /// Shows the Folders tree in the left panel (#4003).
    pub fn show_tree(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |view, cx| {
            view.sidebar.left_mode = reader_sidebar::LeftMode::Tree;
            view.panels.open(reader_layout::Panel::Notes);
            view.sync_tree();
            cx.notify();
        });
    }

    /// Closes the left panel, as a narrow window or the user would.
    pub fn hide_tree(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |view, cx| {
            view.panels.close(reader_layout::Panel::Notes);
            cx.notify();
        });
    }

    /// The Folders tree is what the left panel shows and it has focus.
    pub fn tree_shown_and_focused(&self, visual: &mut VisualTestContext) -> (bool, bool) {
        self.entity.update_in(visual, |view, window, _| {
            (
                view.sidebar.left_mode == reader_sidebar::LeftMode::Tree
                    && view
                        .workspace_panels()
                        .visible(reader_layout::Panel::Notes, 1400.),
                view.tree_focus.is_focused(window),
            )
        })
    }

    /// Turns the left panel's auto-hide on, as the panel's pin toggle does,
    /// and leaves it hidden at the edge.
    /// `ui_state` holds the saved preference the window syncs from.
    pub fn auto_hide_tree(&self, visual: &mut VisualTestContext, ui_state: &Path) {
        self.entity.update(visual, |view, cx| {
            if !reader_ui_state::installed(cx) {
                reader_ui_state::install(ui_state, cx);
            }
            reader_ui_state::set_panel_auto_hide(reader_layout::DockPanelId::Vault, true, cx);
            view.panels.set_notes_auto_hide(true);
            view.panels
                .collapse_edge_reveal(reader_layout::DockEdge::Left);
            cx.notify();
        });
    }

    /// Pins or unpins `path` the way the folder's Pin menu item does.
    pub fn toggle_pin(&self, visual: &mut VisualTestContext, path: &str) {
        self.entity
            .update(visual, |view, cx| view.toggle_pin(path, cx));
    }

    /// Shows the sidebar state of another vault, as switching to it does.
    pub fn switch_sidebar(&self, visual: &mut VisualTestContext, root: &Path) {
        self.entity.update(visual, |view, cx| {
            view.vault_root = root.to_owned();
            view.load_sidebar_state(cx);
        });
    }

    pub fn is_pinned(&self, visual: &mut VisualTestContext, path: &str) -> bool {
        self.entity
            .read_with(visual, |view, _| view.sidebar.is_pinned(path))
    }

    /// The tree's cursor row and whether that row is an expanded folder.
    pub fn tree_cursor(&self, visual: &mut VisualTestContext) -> Option<(String, bool)> {
        self.entity.read_with(visual, |view, _| {
            let ix = view.tree.cursor_index()?;
            let row = &view.tree.rows[ix];
            Some((row.path.clone(), row.expanded))
        })
    }

    pub fn tree_scope(&self, visual: &mut VisualTestContext) -> String {
        self.entity
            .read_with(visual, |view, _| view.tree.scope().to_owned())
    }

    pub fn switcher_label(&self, visual: &mut VisualTestContext) -> String {
        self.entity.read_with(visual, |view, _| {
            switcher_face(view.project_navigation.active.as_ref())
                .0
                .to_string()
        })
    }

    pub fn active_project_folder(&self, visual: &mut VisualTestContext) -> Option<PathBuf> {
        self.entity.read_with(visual, |view, _| {
            view.project_navigation
                .active
                .as_ref()
                .map(|p| p.folder.clone())
        })
    }

    pub fn recent_t3_projects(&self, visual: &mut VisualTestContext) -> Vec<String> {
        self.entity
            .read_with(visual, |view, _| view.sidebar.recent_t3_projects.clone())
    }

    pub fn viewing_t3_dashboard(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |view, _| view.viewing_t3_dashboard())
    }

    pub fn switcher_group_labels_and_project_names(
        &self,
        visual: &mut VisualTestContext,
    ) -> (Vec<String>, Vec<String>) {
        let picker = self.entity.read_with(visual, |view, _| {
            view.project_navigation.switcher.clone().unwrap()
        });
        picker.read_with(visual, |picker, _| {
            let groups = picker.model().groups();
            let labels = groups.iter().map(|g| g.label.clone()).collect();
            let names = groups
                .iter()
                .flat_map(|g| &g.rows)
                .map(|r| r.project.name.clone())
                .collect();
            (labels, names)
        })
    }

    pub fn focus_window(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |view, window, cx| {
            view.focus_handle.focus(window, cx);
            window.activate_window();
        });
    }

    pub fn assert_underscore_notes_visibility(
        &self,
        visual: &mut VisualTestContext,
        paths: &[&str],
        now: u64,
    ) {
        self.entity.update(visual, |view, _| {
            assert!(!view.sidebar.show_hidden);
            view.sidebar.recent = paths.iter().map(|p| ((*p).into(), now)).collect();
            view.sidebar.pinned = paths.iter().map(|p| (*p).into()).collect();
            let inbox = reader_sidebar::compute_inbox(
                &view.vault,
                &mut std::collections::BTreeMap::new(),
                true,
                now,
                |_| Some(now),
            );
            for path in paths {
                let visible = !path.starts_with('@');
                for menu in [Menu::Recent, Menu::Pinned] {
                    assert_eq!(
                        view.nav_entries(menu, now)
                            .iter()
                            .any(|row| row.path == *path),
                        visible,
                        "navigation {path}"
                    );
                }
                assert_eq!(
                    inbox
                        .iter()
                        .any(|item| item.path == *path && !view.tree.hidden_by_preference(path)),
                    visible,
                    "inbox {path}"
                );
            }
            assert_eq!(view.tree.index_of("Legacy"), reader_tree::FolderIndex::None);
            assert!(view.tree.folders().contains(&"_Assets/Templates".into()));
            assert!(!view.tree.folders().contains(&"@Private".into()));
        });
    }
}
