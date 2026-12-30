//! Fixture entry points for the Tree integration harnesses
//! (`tests/reader.rs` (`reader_tree_breadcrumbs`), `tests/reader.rs` (`reader_batch`), #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays
//! private and is reached through [`TreeView`], which exposes what the tests
//! drive and assert.
use super::*;
use gpui::{px, size, TestAppContext, UniformListScrollHandle, VisualTestContext};
use okilum_shell_kit::reader_layout::Widths;

/// A Reader window opened by [`open`] or [`fixture_with_branch`].
#[derive(Clone)]
pub struct TreeReader(Entity<Reader>);

impl TreeReader {
    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut TreeView<'_, '_>) -> R,
    ) -> R {
        self.0.update_in(visual, |reader, window, cx| {
            f(&mut TreeView { reader, window, cx })
        })
    }
}

/// Mutable access to a Reader inside its window, for Tree test actions.
pub struct TreeView<'a, 'w> {
    reader: &'a mut Reader,
    window: &'a mut Window,
    cx: &'a mut Context<'w, Reader>,
}

macro_rules! fields {
    ($($name:ident: $ty:ty = $($path:ident).+;)*) => {
        impl TreeView<'_, '_> {
            $(pub fn $name(&mut self) -> &mut $ty { &mut self.reader.$($path).+ })*
        }
    };
}

fields! {
    tree: reader_tree::Tree = tree;
    tree_scroll: UniformListScrollHandle = tree_scroll;
    tree_sticky: Vec<reader_tree::Row> = tree_sticky;
    tree_earlier_roots: Vec<reader_tree::Row> = tree_earlier_roots;
    vault: Arc<Vault> = vault;
    vault_root: PathBuf = vault_root;
    session_directory: Option<PathBuf> = session_directory;
    sidebar: reader_sidebar::State = sidebar;
    sidebar_path: Option<PathBuf> = sidebar_path;
    panel_widths: Widths = panel_widths;
    source_publication_epoch: u64 = source_publication_epoch;
}

impl TreeView<'_, '_> {
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    pub fn current_rel(&self) -> &str {
        &self.reader.pane.current_rel
    }
    pub fn editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }
    pub fn section(&self) -> reader_project_navigation::Section {
        self.reader.project_navigation.section
    }
    pub fn creation_folder(&self) -> Option<&str> {
        Some(self.reader.creation.as_ref()?.folder.as_str())
    }
    pub fn selected_file(&self) -> &str {
        self.reader.selected_file()
    }
    pub fn sidebar_items_named(&self, vault: &str) -> Vec<SideItem> {
        self.reader.sidebar_items_named(vault)
    }
    pub fn sync_tree(&mut self) {
        self.reader.sync_tree();
    }
    pub fn refresh_tree_rules(&mut self) {
        self.reader.refresh_tree_rules(self.cx);
    }
    pub fn scroll_to_tree_ancestor(&mut self, path: &str) {
        self.reader.scroll_to_tree_ancestor(path, self.cx);
    }
    pub fn show_app_section(&mut self, section: reader_project_navigation::Section) {
        self.reader.show_app_section(section, self.window, self.cx);
    }
    pub fn open_note(&mut self, rel: &str) {
        self.reader.open_note(rel, None, self.window, self.cx);
    }
    pub fn open_daily_note(&mut self) {
        self.reader.open_daily_note(self.window, self.cx);
    }
    pub fn cancel_creation(&mut self) {
        self.reader.cancel_creation(self.window, self.cx);
    }
    pub fn reveal_in_tree(&mut self, rel: &str) {
        self.reader.reveal_in_tree(rel, self.window, self.cx);
    }
}

/// Turns an optional module on or off, as Settings does.
pub fn set_feature(feature: reader_features::Feature, enabled: bool, cx: &mut App) {
    reader_features::set_enabled(feature, enabled, cx);
}

/// Opens `note` of `vault` in a new Reader window, with index and session
/// state below `state`.
pub fn open<'a>(
    cx: &'a mut TestAppContext,
    vault: PathBuf,
    note: &str,
    state: &Path,
) -> (TreeReader, &'a mut VisualTestContext) {
    let opts = Opts {
        vault: Some(vault),
        note: Some(note.to_owned()),
        index_dir: Some(state.join("index")),
        session_directory: Some(state.join("state")),
        ..Default::default()
    };
    open_with(cx, opts)
}

fn open_with(cx: &mut TestAppContext, opts: Opts) -> (TreeReader, &mut VisualTestContext) {
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| Reader::new(opts, window, cx));
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    (TreeReader(reader.expect("Reader view was created")), visual)
}

pub fn fixture(cx: &mut TestAppContext) -> (TreeReader, &mut VisualTestContext, tempfile::TempDir) {
    fixture_with_branch(cx, "Area/LongDeepDirectory/Leaf", &[])
}

pub fn fixture_with_branch<'a>(
    cx: &'a mut TestAppContext,
    branch: &str,
    roots: &[&str],
) -> (TreeReader, &'a mut VisualTestContext, tempfile::TempDir) {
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
        let note = vault.join(format!("{branch}/Note {index:02}.md"));
        std::fs::write(note, "# Note\n").unwrap();
    }
    crate::reader_outline::fixture::init(cx, false);
    cx.update(|cx| {
        reader_ui_state::install(&temp.path().join("state"), cx);
        let history = temp.path().join("history");
        cx.set_global(reader_history::TestSessionDirectory(history));
    });
    let (reader, visual) = open_with(
        cx,
        Opts {
            vault: Some(vault),
            note: Some("Other.md".into()),
            index_dir: Some(temp.path().join("index")),
            panel_settings_override: Some(temp.path().join("panels.json")),
            session_directory: Some(temp.path().join("session")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    visual.simulate_resize(size(px(1400.), px(600.)));
    reader.update(visual, |view| {
        view.reader.panels.open(reader_layout::Panel::Notes);
        view.reader.panel_widths.notes = 225.;
        let top = branch.split('/').next().unwrap();
        view.reader.tree.set_subtree(top, true);
        view.reader.tree.cursor = None;
        view.notify();
    });
    visual.run_until_parked();
    (reader, visual, temp)
}
