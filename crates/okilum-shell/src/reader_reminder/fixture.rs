//! Fixture entry points for reminder selection and visual tests
//! (#3980, #4113, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the accessors below.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use std::cell::RefCell;

#[cfg(any(unix, windows))]
pub use super::selection::test_hooks::{Harness, Hooks};
pub use okilum_shell_text::reader_reminder_dates::{date_at, date_at_caret, MAX_DATE_BYTES};
pub use okilum_shell_text::reader_reminder_menu::date_label;
pub use okilum_shell_text::reader_reminder_settings::DEFAULT_NOTE as NOTE;

#[cfg(any(unix, windows))]
thread_local! {
    /// `Some` only while a test waits for the editor menu's request. A request
    /// holds entity handles; one retained here would outlive the test app and
    /// fail its leak check (#3039).
    static EDITOR_REQUEST: RefCell<Option<Option<selection::Request>>> = const { RefCell::new(None) };
}

#[cfg(any(unix, windows))]
pub(super) fn record_editor_request(request: Option<selection::Request>) {
    EDITOR_REQUEST.with(|slot| {
        if let Some(armed) = slot.borrow_mut().as_mut() {
            *armed = request;
        }
    });
}

#[cfg(any(unix, windows))]
pub fn arm_editor_request() {
    EDITOR_REQUEST.with(|slot| *slot.borrow_mut() = Some(None));
}

#[cfg(any(unix, windows))]
#[derive(Clone)]
pub struct EditorReminderAction(RemindOnSelection);

#[cfg(any(unix, windows))]
impl EditorReminderAction {
    pub fn dispatch(&self, visual: &mut VisualTestContext) {
        visual.dispatch_action(self.0.clone());
    }
}

#[cfg(any(unix, windows))]
pub fn take_editor_action() -> Option<EditorReminderAction> {
    let request = EDITOR_REQUEST.with(|slot| slot.borrow_mut().take().flatten())?;
    Some(EditorReminderAction(RemindOnSelection {
        request: Some(request),
    }))
}

pub fn menu_builds() -> usize {
    MENU_BUILDS.with(|count| count.get())
}

pub fn load_reminder_note_setting(state: &Path, root: &Path) -> String {
    reader_reminder_settings::load(state, root).note
}

#[cfg(any(unix, windows))]
pub fn completed(cx: &App, root: &Path, count: usize) -> bool {
    cx.global::<Harness>()
        .completed
        .get(root)
        .is_some_and(|results| results.len() >= count)
}

pub struct ReminderReader {
    entity: Entity<Reader>,
}

#[cfg(any(unix, windows))]
impl ReminderReader {
    pub fn mount<'a>(
        cx: &'a mut TestAppContext,
        temp: &tempfile::TempDir,
        source: &str,
        dashboard: &str,
    ) -> (Self, &'a mut VisualTestContext) {
        assert!(
            okilum_write_authority::test_isolation::active(),
            "the harness runs only inside write-authority test isolation"
        );
        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::reader_features::test_init(cx);
            bind_keys(cx);
            cx.set_global(Harness::default());
        });
        let root = temp.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Source.md"), source).unwrap();
        std::fs::write(root.join("Dashboard.md"), dashboard).unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Source.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        panel_settings_override: Some(temp.path().join("panels.json")),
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
        visual.simulate_resize(size(px(1400.), px(960.)));
        (
            Self {
                entity: reader.unwrap(),
            },
            visual,
        )
    }

    pub async fn ready(&self, visual: &mut VisualTestContext) {
        visual
            .condition(&self.entity, |reader, _| {
                reader.pane.current_rel == "Source.md"
                    && reader.document_ready()
                    && reader.tasks_index.is_some()
                    && !reader.incremental_initializing
            })
            .await;
        self.entity.update(visual, |reader, _| {
            reader.watcher.take();
        });
        visual.run_until_parked();
    }

    pub fn paragraph_origin(
        &self,
        visual: &mut VisualTestContext,
        paragraph: usize,
    ) -> Point<Pixels> {
        self.entity.read_with(visual, |reader, cx| {
            crate::reader_paragraph_geometry::paragraph_origin(reader, cx, paragraph)
        })
    }

    pub fn select_all_content(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |reader, cx| {
            reader
                .pane
                .content
                .update(cx, |content, cx| content.select_all(cx))
        });
    }

    pub fn selected_text(&self, visual: &mut VisualTestContext) -> String {
        self.entity.read_with(visual, |reader, cx| {
            reader.pane.content.read(cx).selected_text()
        })
    }

    pub fn reminder_for_selection(
        &self,
        visual: &mut VisualTestContext,
    ) -> Option<(String, time::Date)> {
        self.entity
            .read_with(visual, |reader, cx| reader.reminder_for_selection(cx))
    }

    pub async fn wait_added(
        &self,
        visual: &mut VisualTestContext,
        root: &Path,
        note: &str,
        count: usize,
        tasks: usize,
    ) {
        visual
            .condition(&self.entity, |reader, cx| {
                completed(cx, root, count)
                    && reader
                        .tasks_index
                        .as_ref()
                        .is_some_and(|index| index.note_tasks(note).len() == tasks)
            })
            .await;
    }

    pub async fn wait_undone(
        &self,
        visual: &mut VisualTestContext,
        expected: &[bool],
        note_tasks: Option<(&str, usize)>,
    ) {
        visual
            .condition(&self.entity, |reader, cx| {
                cx.global::<Harness>().undone == expected
                    && note_tasks.is_none_or(|(note, count)| {
                        reader
                            .tasks_index
                            .as_ref()
                            .is_some_and(|index| index.note_tasks(note).len() == count)
                    })
            })
            .await;
    }

    pub async fn wait_completed(&self, visual: &mut VisualTestContext, root: &Path, count: usize) {
        visual
            .condition(&self.entity, |_, cx| completed(cx, root, count))
            .await;
    }

    pub async fn open_note_and_wait(&self, visual: &mut VisualTestContext, rel: &str) {
        self.entity.update_in(visual, |reader, window, cx| {
            reader.open_note(rel, None, window, cx)
        });
        visual
            .condition(&self.entity, |reader, _| {
                reader.pane.current_rel == rel && reader.document_ready()
            })
            .await;
    }

    pub fn note_task_due(
        &self,
        visual: &mut VisualTestContext,
        note: &str,
        index: usize,
    ) -> Option<time::Date> {
        self.entity.read_with(visual, |reader, _| {
            reader.tasks_index.as_ref().unwrap().note_tasks(note)[index].due
        })
    }

    pub fn toggle_source(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx)
        });
    }

    pub fn editor_input(&self, visual: &mut VisualTestContext) -> Entity<EditorState> {
        self.entity.read_with(visual, |reader, _| {
            reader.pane.editing.as_ref().unwrap().input().clone()
        })
    }

    pub fn editor_menu_facts_state(
        &self,
        visual: &mut VisualTestContext,
    ) -> (Option<time::Date>, bool) {
        self.entity.read_with(visual, |reader, _| {
            let facts = reader.pane.editing.as_ref().unwrap().menu_facts();
            (facts.date(), facts.3.borrow().is_some())
        })
    }

    pub fn source_is_dirty(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |reader, cx| reader.source_is_dirty(cx))
    }

    pub fn bump_navigation_generation(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |reader, cx| {
            reader.pane.navigation.generation += 1;
            cx.notify();
        });
    }

    pub fn rebind_vault_root(&self, visual: &mut VisualTestContext, root: PathBuf) {
        self.entity.update(visual, |reader, cx| {
            reader.vault_root = root;
            reader.pane.navigation.generation += 1;
            cx.notify();
        });
    }

    pub fn set_session_directory(&self, visual: &mut VisualTestContext, dir: Option<PathBuf>) {
        self.entity
            .update(visual, |reader, _| reader.session_directory = dir);
    }

    pub fn set_reminder_note_prefs(&self, visual: &mut VisualTestContext, note: &str) {
        self.entity.update(visual, |reader, cx| {
            let mut prefs = reader.reminder_prefs.clone();
            prefs.note = note.into();
            reader.set_reminder_prefs(prefs, cx);
        });
    }

    pub fn set_reminder_note_only(&self, visual: &mut VisualTestContext, note: &str) {
        self.entity
            .update(visual, |reader, _| reader.reminder_prefs.note = note.into());
    }

    pub fn replace_displayed_content(&self, visual: &mut VisualTestContext, text: &str) {
        self.entity.update(visual, |reader, cx| {
            reader
                .pane
                .content
                .update(cx, |content, cx| content.set_text(text, cx));
            cx.notify();
        });
    }

    pub fn set_archive_state(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |reader, cx| {
            reader.archive_state = okilum_core::vault_descriptor::ArchiveState::Archive {
                successor: None,
                path_map: None,
            };
            cx.notify();
        });
    }

    pub fn add_reminder(&self, visual: &mut VisualTestContext, selection: &str, date: time::Date) {
        self.entity.update_in(visual, |reader, window, cx| {
            reader.add_reminder(selection.into(), date, None, window, cx);
        });
    }
}

#[cfg(any(unix, windows))]
pub use super::selected_date;

#[cfg(any(unix, windows))]
impl ReminderReader {
    pub fn mount_visual<'a>(
        cx: &'a mut TestAppContext,
        root: &Path,
        state: &Path,
    ) -> (Self, &'a mut VisualTestContext) {
        assert!(okilum_write_authority::test_isolation::active());
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::reader_features::test_init(cx);
            cx.set_global(crate::reader_window_state::UnitTestDefaults);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.to_owned()),
                        note: Some("start.md".into()),
                        session_directory: Some(state.to_owned()),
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
        (
            Self {
                entity: reader.unwrap(),
            },
            visual,
        )
    }

    pub fn receipt(&self, visual: &VisualTestContext) -> Option<Arc<Receipt>> {
        self.entity
            .read_with(visual, |v, _| v.reminder_undo.clone())
    }

    pub fn undo_reminder(
        &self,
        visual: &mut VisualTestContext,
        receipt: &Arc<Receipt>,
        root: &Path,
        drafts: &Path,
    ) {
        self.entity.update_in(visual, |v, window, cx| {
            v.undo_reminder(receipt, root, drafts, window, cx)
        });
    }

    pub fn content_bounds(&self, visual: &VisualTestContext) -> Bounds<Pixels> {
        self.entity
            .read_with(visual, |v, cx| v.pane.content.read(cx).bounds())
    }

    pub fn pointer_on_link(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| v.pointer_on_link())
    }

    pub fn has_file_menu(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| v.file_menu.is_some())
    }

    pub fn shift_preparation(&self, visual: &mut VisualTestContext, delta: i64) {
        self.entity.update(visual, |v, _| {
            let generation = &mut v.pane.navigation.preparation_generation;
            *generation = generation.wrapping_add_signed(delta);
        });
    }

    pub fn dispatch_editor_request(&self, visual: &mut VisualTestContext) {
        let request = self.entity.read_with(visual, |v, _| {
            v.pane
                .editing
                .as_ref()
                .unwrap()
                .menu_facts()
                .3
                .borrow()
                .clone()
        });
        visual.dispatch_action(RemindOnSelection { request });
    }
}
