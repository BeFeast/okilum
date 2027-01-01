//! Fixture entry points for the inline creation and undo integration harness
//! (`tests/reader.rs` (`reader_create`), #4006, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use super::CreatedUndo;
use crate::{bind_keys, reader_layout, reader_templates, NewFolder, Opts, Reader, SideItem};
use anyhow::Result;
use gpui::{App, AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use gpui_component::Root;
use okilum_core::vault::EntryKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn test_init_and_bind_keys(cx: &mut App, reduce_motion: bool) {
    if reduce_motion {
        cx.set_reduce_motion(true);
    }
    crate::reader_features::test_init(cx);
    bind_keys(cx);
}

pub fn save_templates_folder(root: &Path, state: &Path, folder: &Path) -> Result<String> {
    reader_templates::save(root, state, folder)
}

pub fn templates_preferences_path(root: &Path, state: &Path) -> Result<PathBuf> {
    okilum_shell_text::reader_templates::preferences_path(root, state)
}

pub fn dispatch_new_folder(visual: &mut VisualTestContext) {
    visual.dispatch_action(NewFolder);
}

#[derive(Clone)]
pub struct CreatedUndoHandle(Arc<CreatedUndo>);

impl CreatedUndoHandle {
    pub fn capture(root: &Path, relative: &str, source: Option<String>) -> Result<Self> {
        Ok(Self(Arc::new(CreatedUndo::capture(
            root, relative, source,
        )?)))
    }

    pub fn verify(&self) -> Result<()> {
        self.0.verify()
    }

    pub fn relative(&self) -> &str {
        &self.0.relative
    }

    pub fn pointer_clicks(&self) -> usize {
        self.0
            .pointer_clicks
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Default)]
pub struct CreateReaderOpts {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub open_path: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
}

#[derive(Clone)]
pub struct CreateReader {
    entity: Entity<Reader>,
}

impl CreateReader {
    pub fn open(cx: &mut TestAppContext, opts: CreateReaderOpts) -> (Self, &mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: opts.vault,
                        note: opts.note,
                        open_path: opts.open_path,
                        index_dir: opts.index_dir,
                        session_directory: opts.session_directory,
                        panel_settings_override: opts.panel_settings_override,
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
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        (
            Self {
                entity: entity.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn selected_file(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.selected_file().to_string())
    }

    pub fn current_rel(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.pane.current_rel.clone())
    }

    pub fn single_file(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.single_file)
    }

    pub fn toggle_source(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.toggle_source(window, cx));
    }

    pub fn leave_source(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.update_in(visual, |r, _, cx| r.leave_source(cx))
    }

    pub fn is_editing(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.pane.editing.is_some())
    }

    pub fn source_is_dirty(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, cx| r.source_is_dirty(cx))
    }

    pub fn source_live_preview(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.source_live_preview())
    }

    pub fn ui_state_live_preview(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.ui_state.live_preview)
    }

    pub fn set_editing_value(&self, text: &str, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            r.pane.editing.as_ref().unwrap().set_value(text, window, cx);
        });
    }

    pub fn verify_dirty_source_blocks_undo_then_restore_and_focus_tree(
        &self,
        root: &Path,
        relative: &str,
        original: &str,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            let input = r.pane.editing.as_ref().unwrap().input().clone();
            input.update(cx, |input, cx| input.set_value("Unsaved work", window, cx));
            assert!(r.source_is_dirty(cx));
            r.undo_creation(None, window, cx);
            assert!(
                root.join(relative).exists(),
                "dirty Source must survive Undo"
            );
            assert!(r.creation_undo.is_some());
            input.update(cx, |input, cx| input.set_value(original, window, cx));
            r.tree_focus.focus(window, cx);
        });
        visual.run_until_parked();
        self.entity.update_in(visual, |r, _, cx| {
            assert!(r.save_source(cx));
        });
    }

    pub fn editing_value(&self, visual: &VisualTestContext) -> String {
        self.entity.read_with(visual, |r, cx| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .input()
                .read(cx)
                .value()
                .to_string()
        })
    }

    pub fn reveal_in_tree(&self, path: &str, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.reveal_in_tree(path, window, cx));
    }

    pub fn tree_has_row(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.tree.rows.iter().any(|row| row.path == path)
        })
    }

    pub fn tree_row_paths(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |r, _| {
            r.tree.rows.iter().map(|e| e.path.clone()).collect()
        })
    }

    pub fn vault_entry_paths(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |r, _| {
            r.vault.entries.iter().map(|e| e.path.clone()).collect()
        })
    }

    pub fn vault_has_entry(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.vault.entries.iter().any(|entry| entry.path == path)
        })
    }

    pub fn vault_has_directory(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.vault
                .entries
                .iter()
                .any(|entry| entry.path == path && entry.kind == EntryKind::Directory)
        })
    }

    pub fn vault_has_note(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.vault.notes.iter().any(|note| note.path == path)
        })
    }

    pub fn refresh_source_from_disk(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            r.refresh_source_from_disk(window, cx)
        });
    }

    pub fn has_deleted_current(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.deleted_current().is_some())
    }

    pub fn apply_vault_changes(
        &self,
        changes: okilum_core::Changes,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            r.apply_vault_changes(changes, window, cx);
        });
    }

    pub fn open_note(&self, rel: &str, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.open_note(rel, None, window, cx));
    }

    pub fn link_notice(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity
            .read_with(visual, |r, _| r.link_notice.as_deref().map(str::to_owned))
    }

    pub fn new_note(&self, folder: Option<&str>, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.new_note(folder, window, cx));
    }

    pub fn new_folder(&self, folder: Option<&str>, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.new_folder(folder, window, cx));
    }

    pub fn begin_create(
        &self,
        folder: Option<&str>,
        directory: bool,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            r.begin_create(folder, directory, window, cx);
        });
    }

    pub fn new_from_template(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.new_from_template(window, cx));
    }

    pub fn choose_creation_template(
        &self,
        template: Option<String>,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            r.choose_creation_template(template, window, cx);
        });
    }

    pub fn set_creation_input(&self, text: &str, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            let input = r.creation.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        });
    }

    pub fn creation_input_value(&self, visual: &VisualTestContext) -> String {
        self.entity.read_with(visual, |r, cx| {
            r.creation
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .value()
                .to_string()
        })
    }

    pub fn creation_input_is_focused(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.update_in(visual, |r, window, cx| {
            r.creation
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
    }

    pub fn commit_creation(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.commit_creation(window, cx));
    }

    pub fn cancel_creation(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.cancel_creation(window, cx));
    }

    pub fn has_creation(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.creation.is_some())
    }

    pub fn creation_folder(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.creation.as_ref().unwrap().folder.clone())
    }

    pub fn creation_is_directory(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.creation.as_ref().unwrap().directory)
    }

    pub fn creation_has_error(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.creation.as_ref().unwrap().error.is_some())
    }

    pub fn creation_selected_template(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |r, _| {
            r.creation.as_ref().unwrap().selected_template.clone()
        })
    }

    pub fn creation_templates_missing(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.creation_templates()
                .is_ok_and(|catalog| catalog.missing())
        })
    }

    pub fn has_file_menu(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.file_menu.is_some())
    }

    pub fn focus_reader(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.focus_handle.focus(window, cx));
    }

    pub fn focus_tree(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.tree_focus.focus(window, cx));
    }

    pub fn tree_contains_focused(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.update_in(visual, |r, window, cx| {
            r.tree_focus.contains_focused(window, cx)
        })
    }

    pub fn quick_open_is_open(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.quick_open.open)
    }

    pub fn quick_open_has_row(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.quick_open.model.rows.iter().any(|row| row.path == path)
        })
    }

    pub fn open_notes_panel(&self, width: Option<f32>, visual: &mut VisualTestContext) {
        self.entity.update(visual, |r, cx| {
            r.panels.open(reader_layout::Panel::Notes);
            if let Some(width) = width {
                r.panel_widths.set(reader_layout::Panel::Notes, width);
            }
            cx.notify();
        });
    }

    pub fn notes_panel_visible(&self, visual: &VisualTestContext) -> (bool, bool) {
        self.entity.read_with(visual, |r, _| {
            let available = f32::from(r.body_bounds.size.width);
            (
                reader_layout::overlay(available),
                r.panels.visible(reader_layout::Panel::Notes, available),
            )
        })
    }

    pub fn load_quick_folder(&self, path: &str, visual: &mut VisualTestContext) {
        self.entity.update(visual, |r, cx| {
            r.load_quick_folder(path.into(), cx);
            cx.notify();
        });
    }

    pub fn tree_cursor(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |r, _| r.tree.cursor.clone())
    }

    pub fn set_tree_cursor(&self, cursor: Option<&str>, visual: &mut VisualTestContext) {
        self.entity.update(visual, |r, _| {
            r.tree.cursor = cursor.map(str::to_owned);
        });
    }

    pub fn tree_scope(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.tree.scope().to_string())
    }

    pub fn creation_undo(&self, visual: &VisualTestContext) -> Option<CreatedUndoHandle> {
        self.entity.read_with(visual, |r, _| {
            r.creation_undo.clone().map(CreatedUndoHandle)
        })
    }

    pub fn undo_creation(
        &self,
        expected: Option<&CreatedUndoHandle>,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            r.undo_creation(expected.map(|h| &h.0), window, cx);
        });
    }

    pub fn undo_last_trash(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.undo_last_trash(window, cx));
    }

    pub fn trash_pending(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.trash_pending)
    }

    pub fn loading_active(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.loading.as_ref().is_some_and(|l| l.active))
    }

    pub fn loading_generation(&self, visual: &VisualTestContext) -> u64 {
        self.entity
            .read_with(visual, |r, _| r.loading.as_ref().unwrap().generation)
    }

    pub fn set_vault_root(&self, root: PathBuf, visual: &mut VisualTestContext) {
        self.entity.update(visual, |r, _| {
            r.vault_root = root;
        });
    }

    pub fn searcher_ptr(&self, visual: &VisualTestContext) -> usize {
        self.entity.read_with(visual, |v, _| {
            Arc::as_ptr(v.searcher.as_ref().unwrap()) as usize
        })
    }

    pub fn search_count(&self, query: &str, limit: usize, visual: &VisualTestContext) -> usize {
        self.entity.read_with(visual, |v, _| {
            v.searcher
                .as_ref()
                .unwrap()
                .search(query, limit)
                .unwrap()
                .len()
        })
    }

    pub fn navigation_history(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity
            .read_with(visual, |r, _| r.pane.navigation.history.paths().to_vec())
    }

    pub fn sidebar_has_create(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.sidebar_items_named("")
                .iter()
                .any(|item| matches!(item, SideItem::Create(..)))
        })
    }

    pub fn sidebar_first_is_create(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            matches!(
                r.sidebar_items_named("").first(),
                Some(SideItem::Create(..))
            )
        })
    }

    pub fn sidebar_has_create_after_tree_path(
        &self,
        path: &str,
        visual: &VisualTestContext,
    ) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.sidebar_items_named("").windows(2).any(|rows| {
                matches!(&rows[0], SideItem::Tree(row) if row.path == path)
                    && matches!(&rows[1], SideItem::Create(..))
            })
        })
    }

    pub fn creation_destination(&self, visual: &VisualTestContext) -> Option<(String, String)> {
        self.entity.read_with(visual, |r, _| {
            r.sidebar_items_named("")
                .into_iter()
                .find_map(|item| match item {
                    SideItem::CreateOptions(.., (label, tip)) => {
                        Some((label.to_string(), tip.to_string()))
                    }
                    _ => None,
                })
        })
    }

    pub fn enter_vault_project(&self, project_folder: &Path, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            let project = okilum_t3::projects::Project::read(project_folder).unwrap();
            r.enter_vault_project(project, window, cx);
        });
    }

    pub fn active_project_folder(&self, visual: &VisualTestContext) -> Option<PathBuf> {
        self.entity.read_with(visual, |r, _| {
            r.project_navigation
                .active
                .as_ref()
                .map(|p| p.folder.clone())
        })
    }

    pub fn listed_notes(&self, visual: &mut VisualTestContext) -> Vec<String> {
        self.entity.update(visual, |r, cx| r.listed_notes(cx))
    }
}
