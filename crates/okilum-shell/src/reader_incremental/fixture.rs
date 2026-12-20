//! Fixture entry points for the incremental reconcile integration harness
//! (`tests/reader_incremental.rs`, #4001, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through borrowed views that expose what those tests assert.
use super::*;
use gpui::{App, TestAppContext, VisualTestContext};
use okilum_core::vault::attachment_index_builds;
use okilum_core::vault::warm::incremental::State;
use std::sync::Arc;

pub fn ui_render(vault: &okilum_core::Vault, source: &str) -> String {
    okilum_core::render::reader_document_from_source(vault, "message.md", source).rendered
}

pub fn attachment_builds() -> usize {
    attachment_index_builds()
}

#[derive(Clone, Copy, Debug)]
pub struct EditorWork {
    pub nanos: u128,
    pub frees: usize,
}

pub fn reset_editor_work() {
    reader_editor::work::reset();
}

pub fn take_editor_work() -> EditorWork {
    let work = reader_editor::work::take();
    EditorWork {
        nanos: work.nanos,
        frees: work.frees,
    }
}

/// Installs the app's test globals and key bindings, as the app's own unit
/// tests do.
pub fn init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
}

/// A Reader window opened by [`IncrementalReader::open`].
#[derive(Clone)]
pub struct IncrementalReader {
    entity: Entity<Reader>,
}

impl IncrementalReader {
    /// A Reader on `vault` showing `note`, its cache in `index_dir` and its
    /// state in `session_directory`.
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: PathBuf,
        note: &str,
        index_dir: PathBuf,
        session_directory: PathBuf,
    ) -> (Self, &'a mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some(note.into()),
                        index_dir: Some(index_dir),
                        session_directory: Some(session_directory),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                // The app's unit tests start with both side panels closed
                // (#321, `cfg!(not(test))` in the Reader's construction). This
                // library is built without cfg(test), so apply the same
                // default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let entity = entity.expect("Reader view was created");
        (Self { entity }, visual)
    }

    pub fn read_with<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&ReaderRef<'_>) -> R,
    ) -> R {
        self.entity
            .read_with(visual, |reader, _| f(&ReaderRef { reader }))
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut ReaderMut<'_, '_>) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut ReaderMut { reader, window, cx })
        })
    }

    /// Waits until `predicate` holds for the Reader.
    pub async fn condition(
        &self,
        visual: &mut VisualTestContext,
        mut predicate: impl FnMut(&ReaderRef<'_>) -> bool,
    ) {
        visual
            .condition(&self.entity, move |reader, _| {
                predicate(&ReaderRef { reader })
            })
            .await;
    }

    pub fn incremental_state_present(&self, cx: &App) -> bool {
        self.entity.read(cx).incremental_state.is_some()
    }

    pub fn attachment_index_ready(&self, cx: &App) -> bool {
        self.entity.read(cx).vault.attachment_index_ready()
    }

    pub fn attachment_index_identity(&self, cx: &App) -> Option<usize> {
        self.entity.read(cx).vault.attachment_index_identity()
    }

    pub fn vault(&self, cx: &App) -> Arc<okilum_core::Vault> {
        self.entity.read(cx).vault.clone()
    }

    pub fn toggle_source(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.toggle_source(window, cx));
    }

    pub fn set_editing_value(&self, text: &str, visual: &mut VisualTestContext) {
        let text = text.to_owned();
        self.entity.update_in(visual, |r, window, cx| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .set_value(&text, window, cx);
        });
    }

    pub fn save_source(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.update(visual, |r, cx| r.save_source(cx))
    }

    pub fn incremental_active(&self, cx: &App) -> bool {
        self.entity.read(cx).incremental_active
    }

    pub fn queue_vault_mutation(
        &self,
        changes: okilum_core::Changes,
        visual: &mut VisualTestContext,
    ) {
        self.entity
            .update(visual, |r, cx| r.queue_vault_mutation(changes, cx));
    }

    pub fn backlinks_len(&self, path: &str, cx: &App) -> usize {
        self.entity.read(cx).vault.backlinks(path).len()
    }

    pub fn quick_open_len(&self, cx: &App) -> usize {
        self.quick_open_inventory(cx).len()
    }

    pub fn quick_open_inventory(&self, cx: &App) -> Arc<Vec<okilum_core::vault::Note>> {
        self.entity
            .read(cx)
            .quick_open
            .inventory
            .as_ref()
            .unwrap()
            .clone()
    }

    pub fn inventory_has_note(&self, path: &str, cx: &App) -> bool {
        self.quick_open_inventory(cx)
            .iter()
            .any(|note| note.path == path)
    }

    pub fn backlink_titles_len(&self, cx: &App) -> usize {
        self.entity.read(cx).backlink_titles.len()
    }

    pub fn backlink_title(&self, path: &str, cx: &App) -> String {
        self.entity.read(cx).backlink_titles[path].clone()
    }

    pub fn weak_inventory(&self, cx: &App) -> std::sync::Weak<Vec<okilum_core::vault::Note>> {
        Arc::downgrade(self.entity.read(cx).quick_open.inventory.as_ref().unwrap())
    }

    pub fn weak_titles(
        &self,
        cx: &App,
    ) -> std::sync::Weak<std::collections::HashMap<String, String>> {
        Arc::downgrade(&self.entity.read(cx).backlink_titles)
    }

    pub fn weak_workbench(&self, cx: &App) -> std::sync::Weak<okilum_core::workbench::Index> {
        Arc::downgrade(&self.entity.read(cx).workbench)
    }

    pub fn start_incremental(&self, changes: okilum_core::Changes, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            r.start_incremental(changes, window, cx)
        });
    }
}

/// Read access to the Reader state the tests assert. The same accessors are
/// available on [`ReaderMut`].
pub struct ReaderRef<'a> {
    reader: &'a Reader,
}

/// Mutable access to a Reader inside its window, for test actions.
pub struct ReaderMut<'a, 'w> {
    reader: &'a mut Reader,
    window: &'a mut Window,
    cx: &'a mut Context<'w, Reader>,
}

macro_rules! read_accessors {
    ($($ty:ty),+) => {$(
        impl $ty {
            /// The committed incremental state, once a batch has finished.
            pub fn incremental_state(&self) -> Option<&State> {
                self.reader.incremental_state.as_ref()
            }
            pub fn incremental_initializing(&self) -> bool {
                self.reader.incremental_initializing
            }
            pub fn incremental_active(&self) -> bool {
                self.reader.incremental_active
            }
            pub fn tasks_index(&self) -> Option<&Arc<okilum_core::tasks::Index>> {
                self.reader.tasks_index.as_ref()
            }
            pub fn projects(&self) -> &Arc<okilum_core::projects::Index> {
                &self.reader.projects
            }
            pub fn workbench(&self) -> &Arc<okilum_core::workbench::Index> {
                &self.reader.workbench
            }
            pub fn searcher(&self) -> Option<&Arc<Searcher>> {
                self.reader.searcher.as_ref()
            }
        }
    )+};
}

read_accessors!(ReaderRef<'_>, ReaderMut<'_, '_>);

impl ReaderMut<'_, '_> {
    /// Read access, for helpers shared with [`IncrementalReader::read_with`].
    pub fn view(&self) -> ReaderRef<'_> {
        ReaderRef {
            reader: &*self.reader,
        }
    }
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    /// Stops the vault watcher, so only the test's own changes arrive.
    pub fn stop_watcher(&mut self) {
        self.reader.watcher.take();
    }
    pub fn set_tasks_index(&mut self, index: Option<Arc<okilum_core::tasks::Index>>) {
        self.reader.tasks_index = index;
    }
    pub fn set_projects(&mut self, projects: Arc<okilum_core::projects::Index>) {
        self.reader.projects = projects;
    }
    /// Replaces the Now index and forgets its last completed build.
    pub fn retire_workbench(&mut self) {
        self.reader.workbench = Arc::default();
        self.reader.workbench_ready = None;
    }
    /// The next incremental worker waits until `hold` receives.
    pub fn hold_incremental(&mut self, hold: async_channel::Receiver<()>) {
        self.reader.incremental_hold = Some(hold);
    }
    /// Starts an incremental batch for `changes`, as a watcher hint does.
    pub fn start_incremental(&mut self, changes: okilum_core::Changes) {
        self.reader.start_incremental(changes, self.window, self.cx);
    }
}

// The own-save and warm-reopen tests use the common launch options and defaults.
use crate::reader_open::fixture::{Opts as LaunchOpts, ReaderMut as OpenMut, ReaderView};

impl<'a> ReaderView<'a> {
    pub fn vault_arc(&self) -> &'a Arc<okilum_core::Vault> {
        &self.reader.vault
    }
    pub fn backlink_title(&self, path: &str) -> Option<&'a str> {
        self.reader.backlink_titles.get(path).map(String::as_str)
    }
    pub fn source_stamp(&self) -> okilum_shell_editor::projection::SourceStamp {
        self.reader
            .pane
            .editing
            .as_ref()
            .unwrap()
            .input()
            .read(self.cx)
            .source_stamp()
    }
    pub fn loading_generation(&self) -> u64 {
        self.reader.loading.as_ref().unwrap().generation
    }
    pub fn loading_active(&self) -> bool {
        self.reader.loading.as_ref().unwrap().active
    }
    pub fn search_index(&self) -> Option<&'a Arc<Searcher>> {
        self.reader.searcher.as_ref()
    }
    pub fn has_incremental_state(&self) -> bool {
        self.reader.incremental_state.is_some()
    }
    pub fn incremental_active(&self) -> bool {
        self.reader.incremental_active
    }
}

impl OpenMut<'_, '_> {
    pub fn share_session(&mut self) -> bool {
        self.reader.share_session().is_some()
    }
    pub fn set_source_value(&mut self, value: &str) {
        self.reader
            .pane
            .editing
            .as_ref()
            .unwrap()
            .set_value(value, self.window, self.cx);
    }
    pub fn start_loading(&mut self, opts: LaunchOpts) {
        self.reader.start_loading(opts.into(), self.window, self.cx);
    }
    pub fn refresh_inventory(&mut self, changes: okilum_core::Changes) {
        self.reader.refresh_inventory(changes, self.window, self.cx);
    }
    pub fn hold_incremental(&mut self, hold: async_channel::Receiver<()>) {
        self.reader.incremental_hold = Some(hold);
    }
    pub fn change_deferred(&self, path: &str) -> bool {
        self.reader.deferred_vault_changes.changed.contains(path)
    }
}
