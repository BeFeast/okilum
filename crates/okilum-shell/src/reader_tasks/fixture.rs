//! Fixture entry points for the Snooze calendar integration harness
//! (`tests/reader.rs` (`reader_tasks`), #3983, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the accessors below.
use super::*;
use gpui::{Global, TestAppContext, VisualTestContext};
use gpui_component::calendar::CalendarState;

pub use crate::reader_task_actions::test_hooks::{Harness, Hooks};
pub use okilum_core::tasks::Task;
pub use okilum_shell_text::reader_tasks::today;

/// Every Snooze calendar built while this global is installed.
#[derive(Default)]
pub struct Calendars(pub Vec<WeakEntity<CalendarState>>);
impl Global for Calendars {}

pub(super) fn record_calendar(cx: &mut App, calendar: &Entity<CalendarState>) {
    if cx.try_global::<Calendars>().is_none() {
        cx.set_global(Calendars::default());
    }
    cx.global_mut::<Calendars>().0.push(calendar.downgrade());
}

/// Installs the app's test globals and key bindings, as the app's own unit
/// tests do.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
}

/// A Reader window opened by [`TasksReader::open`].
pub struct TasksReader {
    entity: Entity<Reader>,
}

impl TasksReader {
    /// Opens `note` of `vault`, with the index, state and panel settings
    /// under `base`.
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: &Path,
        note: &str,
        base: &Path,
    ) -> (Self, &'a mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault.to_owned()),
                        note: Some(note.into()),
                        index_dir: Some(base.join("index")),
                        session_directory: Some(base.join("state")),
                        panel_settings_override: Some(base.join("panels.json")),
                        ..Default::default()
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
        (
            Self {
                entity: reader.unwrap(),
            },
            visual,
        )
    }

    pub async fn condition(
        &self,
        visual: &mut VisualTestContext,
        mut predicate: impl FnMut(&TasksRef<'_>, &App) -> bool,
    ) {
        visual
            .condition(&self.entity, |reader, cx| {
                predicate(&TasksRef { reader }, cx)
            })
            .await;
    }

    pub fn read_with<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&TasksRef<'_>, &App) -> R,
    ) -> R {
        self.entity
            .read_with(visual, |reader, cx| f(&TasksRef { reader }, cx))
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut TasksMut<'_, '_>) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut TasksMut { reader, window, cx })
        })
    }

    /// Stops the vault watcher, so only the test's own changes reach the index.
    pub fn drop_watcher(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |reader, _| {
            reader.watcher.take();
        });
    }
}

/// Read access to the Reader state the Snooze tests assert.
pub struct TasksRef<'a> {
    reader: &'a Reader,
}

impl TasksRef<'_> {
    pub fn tasks_index(&self) -> Option<&Arc<okilum_core::tasks::Index>> {
        self.reader.tasks_index.as_ref()
    }
    pub fn current_rel(&self) -> &str {
        &self.reader.pane.current_rel
    }
    pub fn incremental_active(&self) -> bool {
        self.reader.incremental_active
    }
}

/// Mutable access to a Reader inside its window, for test actions.
pub struct TasksMut<'a, 'w> {
    reader: &'a mut Reader,
    window: &'a mut Window,
    cx: &'a mut Context<'w, Reader>,
}

impl TasksMut<'_, '_> {
    pub fn vault_root(&self) -> PathBuf {
        self.reader.vault_root.clone()
    }
    pub fn set_vault_root(&mut self, root: PathBuf) {
        self.reader.vault_root = root;
    }
    pub fn tasks_index(&self) -> Option<Arc<okilum_core::tasks::Index>> {
        self.reader.tasks_index.clone()
    }
    pub fn set_tasks_index(&mut self, index: Option<Arc<okilum_core::tasks::Index>>) {
        self.reader.tasks_index = index;
    }
    /// Starts a new navigation generation, as any navigation does.
    pub fn bump_navigation(&mut self) {
        self.reader.pane.navigation.generation += 1;
    }
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    pub fn open_note(&mut self, rel: &str) {
        self.reader.open_note(rel, None, self.window, self.cx);
    }
    pub fn start_incremental(&mut self, changes: okilum_core::Changes) {
        self.reader.start_incremental(changes, self.window, self.cx);
    }
}
