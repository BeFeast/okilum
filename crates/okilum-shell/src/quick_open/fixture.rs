//! Fixture entry points for the Quick Open and content search integration
//! harness (`tests/reader.rs` (`quick_open`), #4006, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use crate::{
    bind_keys, reader_feedback, reader_files, reader_layout, reader_link_navigation,
    reader_properties, reader_sidebar, Opts, Reader,
};
use gpui::{App, AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use gpui_component::Root;
use okilum_core::document_links::prepared::LinkStatus;
use okilum_core::properties::PropertyValue;
use okilum_core::quick_open::FileFilter;
use okilum_core::search_snippet::PlainSnippet;
use okilum_core::vault::{Resolution, Vault};
use okilum_core::SearchHit;
use okilum_shell_kit::quick_open::{Line, PaletteItem};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub fn test_init_and_bind_keys(cx: &mut App) {
    crate::reader_features::test_init(cx);
    bind_keys(cx);
}

pub fn install_feedback(cx: &mut App) {
    reader_feedback::install(cx);
}

pub fn sidebar_now() -> u64 {
    reader_sidebar::now()
}

#[derive(Default)]
pub struct QuickOpenReaderOpts {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub single_file: bool,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
    pub cache_base_override: Option<PathBuf>,
}

#[derive(Clone)]
pub struct QuickOpenReader {
    entity: Entity<Reader>,
}

impl QuickOpenReader {
    pub fn open(
        cx: &mut TestAppContext,
        opts: QuickOpenReaderOpts,
    ) -> (Self, &mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: opts.vault,
                        note: opts.note,
                        single_file: opts.single_file,
                        index_dir: opts.index_dir,
                        session_directory: opts.session_directory,
                        panel_settings_override: opts.panel_settings_override,
                        cache_base_override: opts.cache_base_override,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                // The app's unit tests start with both side panels closed (#321,
                // `cfg!(not(test))` in the Reader's construction). This library is
                // built without cfg(test), so apply the same default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        (
            Self {
                entity: reader.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn link_url_for_target(&self, target: &str, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |v, _| {
            v.pane
                .link_identities
                .iter()
                .find(|l| l.target == target)
                .map(|l| l.url.clone())
        })
    }

    pub fn prepared_link_status(
        &self,
        url: &str,
        visual: &VisualTestContext,
    ) -> Option<LinkStatus> {
        self.entity.read_with(visual, |v, _| {
            v.pane.prepared_links.get(url).map(|s| s.status)
        })
    }

    pub fn handle_link(&self, url: &str, visual: &mut VisualTestContext) {
        visual.update(|window, cx| {
            reader_link_navigation::handle_link(&self.entity.downgrade(), url, window, cx)
        });
    }

    pub fn current_rel(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |v, _| v.pane.current_rel.clone())
    }

    pub fn selected_file(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |v, _| v.selected_file().to_string())
    }

    pub fn single_file(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| v.single_file)
    }

    pub fn vault_root(&self, visual: &VisualTestContext) -> PathBuf {
        self.entity.read_with(visual, |v, _| v.vault_root.clone())
    }

    pub fn set_vault_root(&self, root: PathBuf, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, _| {
            v.vault_root = root;
        });
    }

    pub fn properties_summary(&self, visual: &VisualTestContext) -> String {
        self.entity.read_with(visual, |v, _| {
            let props = v.pane.properties.as_ref().unwrap();
            reader_properties::summary(props)
        })
    }

    pub fn property_value(&self, key: &str, visual: &VisualTestContext) -> Option<PropertyValue> {
        self.entity.read_with(visual, |v, _| {
            v.pane
                .properties
                .as_ref()
                .ok()
                .and_then(|props| props.iter().find(|p| p.key == key))
                .map(|p| p.value.clone())
        })
    }

    pub fn open_note(&self, rel: &str, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, window, cx| v.open_note(rel, None, window, cx));
    }

    pub fn open_note_at(&self, rel: &str, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            v.open_note_at(rel, None, None, window, cx);
        });
    }

    pub fn apply_vault_changes(
        &self,
        changes: okilum_core::Changes,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |v, window, cx| {
            v.apply_vault_changes(changes, window, cx);
        });
    }

    pub fn wait_and_apply_watcher_changes(
        &self,
        timeout: Duration,
        visual: &mut VisualTestContext,
    ) -> okilum_core::Changes {
        self.entity.update_in(visual, |v, window, cx| {
            let changes = v
                .watcher
                .as_mut()
                .expect("live watcher")
                .wait(timeout)
                .expect("directory arrival must trigger reconciliation");
            let copy = changes.clone();
            v.apply_vault_changes(changes, window, cx);
            copy
        })
    }

    pub fn open_quick_open(&self, full_text: bool, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            v.open_quick_open(full_text, window, cx);
        });
    }

    pub fn close_quick_open(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, window, cx| v.close_quick_open(window, cx));
    }

    pub fn set_query_and_refresh(&self, query: &str, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            v.quick_open
                .input
                .update(cx, |i, cx| i.set_value(query, window, cx));
            v.refresh_quick_open(cx);
        });
    }

    pub fn refresh_quick_open(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, cx| v.refresh_quick_open(cx));
    }

    pub fn accept_quick_open(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, window, cx| v.accept_quick_open(window, cx));
    }

    pub fn open_quick_open_row(&self, row: usize, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            v.open_quick_open_row(row, window, cx);
        });
    }

    pub fn set_palette_filter(&self, filter: FileFilter, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            v.set_palette_filter(filter, window, cx);
        });
    }

    pub fn hold_next_query(
        &self,
        hold: async_channel::Receiver<()>,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update(visual, |v, _| {
            v.quick_open.hold_query = Some(hold);
        });
    }

    pub fn is_open(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| v.quick_open.open)
    }

    pub fn is_full_text(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.full_text)
    }

    pub fn is_running(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.is_running())
    }

    pub fn has_accept_when_ready(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.quick_open.accept_when_ready.is_some())
    }

    pub fn has_inventory(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.quick_open.inventory.is_some())
    }

    pub fn scope_filter(&self, visual: &VisualTestContext) -> FileFilter {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.scope.filter())
    }

    pub fn message(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.message.clone())
    }

    pub fn result_query(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.result_query.clone())
    }

    pub fn result_root(&self, visual: &VisualTestContext) -> Option<PathBuf> {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.result_root.clone())
    }

    pub fn selected(&self, visual: &VisualTestContext) -> usize {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.selected)
    }

    pub fn set_selected(&self, ix: usize, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, _| {
            v.quick_open.model.selected = ix;
        });
    }

    pub fn input_value(&self, visual: &VisualTestContext) -> String {
        self.entity.read_with(visual, |v, cx| {
            v.quick_open.input.read(cx).value().to_string()
        })
    }

    pub fn input_is_focused(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.update_in(visual, |v, window, cx| {
            v.quick_open
                .input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
    }

    pub fn reader_is_focused(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .update_in(visual, |v, window, _| v.focus_handle.is_focused(window))
    }

    pub fn focus_reader(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            window.focus(&v.focus_handle, cx);
        });
    }

    pub fn rows(&self, visual: &VisualTestContext) -> Vec<SearchHit> {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.rows.clone())
    }

    pub fn snippets(&self, visual: &VisualTestContext) -> Vec<PlainSnippet> {
        self.entity
            .read_with(visual, |v, _| v.quick_open.model.snippets.clone())
    }

    pub fn palette_rows(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |v, _| {
            v.palette_items()
                .iter()
                .map(|(section, item)| {
                    let what = match item {
                        PaletteItem::Note(entry) => entry.path.clone(),
                        PaletteItem::Project(row) => row.project.name.clone(),
                        PaletteItem::CopyAsMarkdown => "Copy as Markdown".into(),
                        PaletteItem::CopyWithFormatting => "Copy as Rich Text".into(),
                        PaletteItem::CopyAsJira => "Copy as Jira".into(),
                        PaletteItem::CopyForAgent => "Copy for agent".into(),
                        PaletteItem::CopyLinkToBlock => "Copy link to block".into(),
                        PaletteItem::ShareNote => "Share note".into(),
                        PaletteItem::AgentQueueEdit => "Agent: Queue edit…".into(),
                        PaletteItem::PasteFromJira => "Paste as Markdown from Jira".into(),
                        PaletteItem::CheckNote => "Check note".into(),
                        PaletteItem::SwitchWindowMode => v.window_mode_label().into(),
                        PaletteItem::OpenTerminal => "Open terminal".into(),
                        PaletteItem::OpenInTerminal => reader_files::TERMINAL_LABEL.into(),
                        PaletteItem::TerminalSettings => "Terminal settings".into(),
                        PaletteItem::ClearRecent => "Clear recent notes".into(),
                        PaletteItem::AllProjects => "All projects…".into(),
                        PaletteItem::VaultDashboard => {
                            okilum_shell_kit::quick_open::VAULT_DASHBOARD_LABEL.into()
                        }
                        PaletteItem::File(ix) => v.quick_open.model.rows[*ix].path.clone(),
                    };
                    format!("{}: {what}", section.label())
                })
                .collect()
        })
    }

    pub fn palette_rendered_selectors(
        &self,
        visual: &VisualTestContext,
    ) -> (Vec<String>, usize, usize) {
        self.entity.read_with(visual, |v, _| {
            let items = v.palette_items();
            let rows = v.quick_open.model.rows.len();
            let selectors = items
                .iter()
                .enumerate()
                .take(8)
                .map(|(ix, (_, item))| match item {
                    PaletteItem::File(row) => format!("quick-open-result-{row}"),
                    _ => format!("quick-open-item-{ix}"),
                })
                .collect();
            (selectors, rows, items.len())
        })
    }

    pub fn files_hint(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |v, _| {
            let items = v.palette_items();
            v.palette_lines(&items, "here".into())
                .into_iter()
                .find_map(|line| match line {
                    Line::Hint(text) => Some(text),
                    _ => None,
                })
        })
    }

    pub fn has_searcher(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| v.searcher.is_some())
    }

    pub fn search_raw(
        &self,
        query: &str,
        limit: usize,
        visual: &VisualTestContext,
    ) -> Vec<SearchHit> {
        self.entity.read_with(visual, |v, _| {
            v.searcher.as_ref().unwrap().search(query, limit).unwrap()
        })
    }

    pub fn install_synthetic_notes(
        &self,
        paths: impl Iterator<Item = String>,
        remember: &str,
        visual: &mut VisualTestContext,
    ) {
        let vault = Arc::new(Vault::from_note_paths(paths));
        self.entity.update_in(visual, |v, window, cx| {
            v.loading = None;
            v.vault = vault;
            v.quick_open.model.remember(remember);
            v.open_quick_open(false, window, cx);
        });
    }

    pub fn bump_watcher_generation(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, _| {
            v.watcher_generation += 1;
        });
    }

    pub fn vault_has_note(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.vault.notes.iter().any(|n| n.path == path))
    }

    pub fn vault_has_note_ending_with(&self, suffix: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| {
            v.vault.notes.iter().any(|n| n.path.ends_with(suffix))
        })
    }

    pub fn vault_has_backlink(&self, target: &str, from: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| {
            v.vault
                .backlinks(target)
                .iter()
                .any(|link| link.path == from)
        })
    }

    pub fn vault_resolves(&self, stem: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| {
            matches!(v.vault.resolve(stem), Resolution::Resolved { .. })
        })
    }

    pub fn vault_ptr(&self, visual: &VisualTestContext) -> usize {
        self.entity
            .read_with(visual, |v, _| Arc::as_ptr(&v.vault) as usize)
    }

    pub fn sync_tree(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, _| v.sync_tree());
    }

    pub fn tree_show_hidden(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| v.tree.show_hidden())
    }

    pub fn toggle_hidden_files(&self, visual: &mut VisualTestContext) {
        self.entity
            .update(visual, |v, cx| v.toggle_hidden_files(cx));
    }

    pub fn tree_is_directory(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.tree.is_directory(path))
    }

    pub fn tree_row_paths(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |v, _| {
            v.tree.rows.iter().map(|r| r.path.clone()).collect()
        })
    }

    pub fn expand_tree_ancestors(&self, path: &str, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, _| {
            let mut directory = String::new();
            let components: Vec<_> = path.split('/').collect();
            for component in &components[..components.len() - 1] {
                if !directory.is_empty() {
                    directory.push('/');
                }
                directory.push_str(component);
                let row = v
                    .tree
                    .rows
                    .iter()
                    .find(|row| row.path == directory)
                    .expect("every hidden ancestor must be browsable");
                if !row.expanded {
                    v.tree.toggle(&directory);
                }
            }
        });
    }

    pub fn file_preview_state(&self, visual: &VisualTestContext) -> Option<(String, bool, bool)> {
        self.entity.read_with(visual, |v, _| {
            v.pane
                .file_preview
                .as_ref()
                .map(|p| (p.rel.clone(), p.log.is_some(), p.text.is_some()))
        })
    }

    pub fn content_search_count_and_scroll(&self, visual: &VisualTestContext) -> (usize, usize) {
        self.entity.read_with(visual, |v, cx| {
            let content = v.pane.content.read(cx);
            (
                content.search_status().1,
                content.list_state().logical_scroll_top().item_ix,
            )
        })
    }

    pub fn set_sidebar_pinned_and_recent(
        &self,
        pinned: Vec<String>,
        recent: Vec<(String, u64)>,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update(visual, |v, _| {
            v.sidebar.pinned = pinned;
            v.sidebar.recent = recent;
        });
    }

    pub fn sidebar_pinned(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity
            .read_with(visual, |v, _| v.sidebar.pinned.clone())
    }

    pub fn sidebar_recent_paths(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |v, _| {
            v.sidebar.recent.iter().map(|(p, _)| p.clone()).collect()
        })
    }

    pub fn sidebar_recent_t3_projects(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity
            .read_with(visual, |v, _| v.sidebar.recent_t3_projects.clone())
    }

    pub fn fixture_t3_projects(&self, projects: &[(&str, &str)], visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, cx| {
            v.fixture_t3_projects(projects, cx);
        });
    }

    pub fn t3_project_count(&self, visual: &VisualTestContext) -> usize {
        self.entity
            .read_with(visual, |v, _| v.project_navigation.t3.entries.len())
    }

    pub fn active_project_folder(&self, visual: &VisualTestContext) -> Option<PathBuf> {
        self.entity.read_with(visual, |v, _| {
            v.project_navigation
                .active
                .as_ref()
                .map(|p| p.folder.clone())
        })
    }

    pub fn switcher_open_and_query(&self, visual: &VisualTestContext) -> (bool, Option<String>) {
        self.entity.read_with(visual, |v, cx| {
            (
                v.title_nav.switcher_open,
                v.project_navigation
                    .switcher
                    .as_ref()
                    .map(|s| s.read(cx).model().query().to_string()),
            )
        })
    }
}
