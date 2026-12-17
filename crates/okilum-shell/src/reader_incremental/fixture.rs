//! Fixture entry points for the incremental reconcile integration harness
//! (`tests/reader_incremental.rs`, #4001, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through borrowed views that expose what those tests assert.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use okilum_core::vault::warm::incremental::State;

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
