//! Fixture entry points for the code operations integration harnesses
//! (`tests/reader.rs` (`reader_editor::code_operations::file_chrome`),
//! `tests/reader.rs` (`reader_editor::code_operations`), and
//! `tests/reader.rs` (`reader_editor::code_operations`), #3982, #3985, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` and
//! `FileChrome` stay private to the app and are reached through borrowed views
//! that expose what those tests assert.
use super::file_chrome::{FileChrome, DRAWN_FORMAT, DRAWN_STATUS, FORMAT_POPUP};
use super::{JobGate, State};
use crate::reader_code_file::{PresentationState, View};
use crate::reader_viewer_chrome::ViewerChrome;
use crate::{reader_features, reader_layout, reader_ui_state, Opts, Reader};
use gpui::{
    App, AppContext, Context, Entity, EntityId, Subscription, TestAppContext, VisualTestContext,
    WeakEntity, Window,
};
use gpui_component::input::EditorState;
use gpui_component::menu::PopupMenu;
use gpui_component::Root;
use okilum_shell_viewers::reader_file_outline::JsonSnapshot;
use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub use crate::reader_viewer_chrome::fixture::{header_renders, CachedPanels};
pub use okilum_shell_kit::code_operation_status::{status_text, Action};
pub use okilum_shell_viewers::reader_code_operations::indent_unit;

pub const PREVIEW_BYTES: usize = super::PREVIEW_BYTES;
pub const AUTOSAVE_PAUSE: std::time::Duration = crate::reader_editor::AUTOSAVE_PAUSE;
pub const EDIT_CODE_CHROME: bool = crate::reader_editor::EDIT_CODE_CHROME;
pub const FORMAT_CODE_KEY: &str = crate::FORMAT_CODE_KEY;
pub const REPAIR_CODE_KEY: &str = crate::REPAIR_CODE_KEY;
pub const VALIDATE_CODE_KEY: &str = crate::VALIDATE_CODE_KEY;

pub use okilum_shell_text::code_comforts as text_code_comforts;

pub fn take_source_work_bytes() -> usize {
    super::super::block_entry::take_source_work_bytes()
}

/// Installs `UnitTestDefaults`, app test globals, and key bindings.
pub fn unit_test_init(cx: &mut App) {
    cx.set_global(crate::reader_window_state::UnitTestDefaults);
    test_init(cx);
}

/// Opaque handle around a private `code_operations::Scope`.
#[derive(Clone)]
pub struct CodeScopeHandle {
    scope: super::Scope,
}

impl CodeScopeHandle {
    pub fn language(&self) -> &str {
        &self.scope.language
    }

    pub fn stamp(&self) -> okilum_shell_editor::projection::SourceStamp {
        self.scope.stamp
    }
}

pub fn preview_excerpt(text: &str) -> &str {
    super::preview_excerpt(text)
}

/// Installs the app's test globals and key bindings, as the app's own unit
/// tests do.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
    crate::bind_keys(cx);
}

/// Installs the UI state store under `directory` with the Reader registry.
pub fn install_ui_state(directory: &Path, cx: &mut App) {
    reader_ui_state::install(directory, cx);
}

/// Toggles the dormant fenced-code toolbar for the current test thread (#3695).
pub fn set_edit_code_chrome_for_test(on: bool) {
    crate::reader_editor::set_edit_code_chrome_for_test(on);
}

/// Whether the global code-operation `JobGate` is currently held.
pub fn job_gate_active(cx: &App) -> bool {
    cx.global::<JobGate>().0.load(Ordering::Acquire)
}

/// Drawn bottom-line status recorded for `input` by `file_chrome::bottom`.
pub fn drawn_status(input: EntityId) -> Option<(usize, String, Vec<&'static str>)> {
    DRAWN_STATUS.with(|all| all.borrow().get(&input).cloned())
}

/// Drawn Format button disabled reason recorded for `input`.
pub fn drawn_format(input: EntityId) -> Option<Option<String>> {
    DRAWN_FORMAT.with(|all| all.borrow().get(&input).cloned())
}

/// Clears the last recorded Format split popup.
pub fn clear_format_popup() {
    FORMAT_POPUP.with(|m| *m.borrow_mut() = None);
}

/// Recorded Format split popup and its item labels/disabled flags.
pub type FormatPopupRecord = (WeakEntity<PopupMenu>, Vec<(String, bool)>);

/// Returns the last recorded Format split popup and its item labels/disabled flags.
pub fn format_popup() -> Option<FormatPopupRecord> {
    FORMAT_POPUP.with(|m| m.borrow().clone())
}

/// Launch options of a Reader window; unset fields keep the app default.
#[derive(Default)]
pub struct Launch {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub open_path: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
}

/// Snapshot of a pending code repair preview.
pub struct PreviewSnapshot {
    pub target_text_len: usize,
    pub proposed_len: usize,
    pub before_len: usize,
    pub after_len: usize,
    pub explanation: String,
    pub validation: String,
    pub edits_len: usize,
}

/// Opaque observer keeping side-panel observation subscriptions alive.
pub struct PanelObserver {
    _subscriptions: Vec<Subscription>,
}

/// Handle around a private `FileChrome` entity.
#[derive(Clone)]
pub struct FileChromeHandle {
    entity: Entity<FileChrome>,
}

/// Weak handle around a private `FileChrome` entity for teardown tests.
pub struct WeakFileChromeHandle {
    weak: WeakEntity<FileChrome>,
}

impl WeakFileChromeHandle {
    pub fn is_alive(&self) -> bool {
        self.weak.upgrade().is_some()
    }
}

impl FileChromeHandle {
    pub fn scans(&self, cx: &App) -> usize {
        self.entity.read(cx).scans.load(Ordering::SeqCst)
    }

    pub fn parses(&self, cx: &App) -> usize {
        self.entity.read(cx).parses.load(Ordering::SeqCst)
    }

    pub fn installs(&self, cx: &App) -> usize {
        self.entity.read(cx).installs
    }

    pub fn parsing(&self, cx: &App) -> bool {
        self.entity.read(cx).parsing
    }

    pub fn has_pending_task(&self, cx: &App) -> bool {
        self.entity.read(cx).task.is_some()
    }

    pub fn current(&self, cx: &App) -> Option<Arc<JsonSnapshot>> {
        self.entity.read(cx).current.clone()
    }

    pub fn last_valid(&self, cx: &App) -> Option<Arc<JsonSnapshot>> {
        self.entity.read(cx).last_valid.clone()
    }

    pub fn set_worker_gate(&self, rx: futures::channel::oneshot::Receiver<()>, cx: &mut App) {
        self.entity.update(cx, |s, _| s.worker_gate = Some(rx));
    }

    pub fn find_count(&self, cx: &App) -> (usize, usize) {
        let find = self.entity.read(cx).find.clone();
        find.read(cx).count(cx)
    }

    pub fn downgrade(&self) -> WeakFileChromeHandle {
        WeakFileChromeHandle {
            weak: self.entity.downgrade(),
        }
    }
}

/// Handle around a private `Reader` entity for code operations tests.
#[derive(Clone)]
pub struct CodeOpsReader {
    entity: Entity<Reader>,
}

impl CodeOpsReader {
    /// Opens a Reader window with both side panels closed as in unit tests (#321).
    pub fn open(launch: Launch, cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: launch.vault,
                        note: launch.note,
                        open_path: launch.open_path,
                        index_dir: launch.index_dir,
                        session_directory: launch.session_directory,
                        panel_settings_override: launch.panel_settings_override,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                reader.panels = reader_layout::Panels::default();
                reader
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        (
            Self {
                entity: entity.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    pub fn selected_file(&self, cx: &App) -> String {
        self.entity.read(cx).selected_file().to_owned()
    }

    pub fn set_current_rel(&self, rel: &str, cx: &mut App) {
        self.entity.update(cx, |r, _| {
            r.pane.current_rel = rel.into();
        });
    }

    pub fn visible_outline_texts(&self, cx: &App) -> Vec<String> {
        self.entity
            .read(cx)
            .visible_outline()
            .iter()
            .map(|h| h.text.clone())
            .collect()
    }

    pub fn toggle_source(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.toggle_source(window, cx));
    }

    pub fn preview_file(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.preview_file(rel, window, cx));
    }

    pub fn source_input(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.entity.read(cx).source_input()
    }

    pub fn editing_is_some(&self, cx: &App) -> bool {
        self.entity.read(cx).pane.editing.is_some()
    }

    pub fn retained_edit_is_some(&self, cx: &App) -> bool {
        self.entity.read(cx).retained_edit.is_some()
    }

    pub fn file_chrome(&self, cx: &App) -> Option<FileChromeHandle> {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .and_then(|e| e.file_chrome.clone())
            .map(|entity| FileChromeHandle { entity })
    }

    pub fn open_source_find(&self, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.open_source_find(cx));
    }

    pub fn open_find(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.open_find(window, cx));
    }

    pub fn viewer_chrome(&self, cx: &App) -> ViewerChrome {
        self.entity.read(cx).viewer_chrome(cx)
    }

    pub fn poll_vault(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.poll_vault(window, cx));
    }

    pub fn startup_publication(&self, cx: &App) -> Option<(u64, u64, u64)> {
        let reader = self.entity.read(cx);
        let current_rules = reader
            .tree_rules_source
            .as_ref()
            .is_some_and(|(vault, epoch)| {
                vault.ptr_eq(&Arc::downgrade(&reader.vault))
                    && *epoch == reader.source_publication_epoch
            });
        let ready = !reader.loading.as_ref().is_some_and(|load| load.active)
            && !reader.incremental_initializing
            && !reader.incremental_active
            && reader.incremental_state.is_some()
            && reader.deferred_vault_changes.is_empty()
            && reader.watcher.is_some()
            && !reader.watcher_poll_active
            && reader
                .workbench_ready
                .as_ref()
                .is_some_and(|ready| Arc::ptr_eq(ready, &reader.workbench))
            && !reader.tree_rules_running
            && current_rules
            && Arc::ptr_eq(&reader.pane.prepared_links, &reader.pane.link_presentations);
        ready.then_some((
            reader.source_publication_epoch,
            reader.workbench_pending,
            reader.pane.link_preparation_generation,
        ))
    }

    pub fn editing_autosave_idle(&self, cx: &App) -> bool {
        let editing = self.entity.read(cx).pane.editing.as_ref().unwrap();
        editing.autosave_schedule.deadline.is_none()
            && editing.autosaving.is_none()
            && !editing.store.has_pending_revision()
    }

    pub fn editing_saves(&self, cx: &App) -> u64 {
        self.entity.read(cx).pane.editing.as_ref().unwrap().saves
    }

    pub fn editing_autosaving(&self, cx: &App) -> bool {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .autosaving
            .is_some()
    }

    pub fn editing_save_failed(&self, cx: &App) -> bool {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .save_failed
    }

    pub fn editing_conflict_detected(&self, cx: &App) -> bool {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .conflict_detected
    }

    pub fn observe_side_panels(
        &self,
        counts: Rc<Cell<[usize; 2]>>,
        cx: &mut App,
    ) -> Entity<PanelObserver> {
        let panels = self.entity.read(cx).side_panels.clone();
        cx.new(|cx: &mut Context<PanelObserver>| PanelObserver {
            _subscriptions: panels
                .into_iter()
                .enumerate()
                .map(|(n, p)| {
                    let counts = counts.clone();
                    cx.observe(&p.unwrap(), move |_, _, _| {
                        let mut c = counts.get();
                        c[n] += 1;
                        counts.set(c);
                    })
                })
                .collect(),
        })
    }

    pub fn notify(&self, cx: &mut App) {
        self.entity.update(cx, |_, cx| cx.notify());
    }

    pub fn code_operation(&self, action: Action, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.code_operation(action, window, cx));
    }

    pub fn run_format_code(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.run_format_code(window, cx));
    }

    pub fn cancel_code_operation(&self, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.cancel_code_operation(cx));
    }

    pub fn apply_code_repair(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.apply_code_repair(window, cx));
    }

    pub fn save_source(&self, cx: &mut App) -> bool {
        self.entity.update(cx, |r, cx| r.save_source(cx))
    }

    fn with_ops<R>(&self, cx: &App, f: impl FnOnce(&State) -> R) -> R {
        f(&self
            .entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .operations)
    }

    pub fn operations_last_action(&self, cx: &App) -> Option<Action> {
        self.with_ops(cx, |ops| ops.last_action)
    }

    pub fn operations_busy(&self, cx: &App) -> bool {
        self.with_ops(cx, |ops| ops.busy)
    }

    pub fn operations_running_is_some(&self, cx: &App) -> bool {
        self.with_ops(cx, |ops| ops.running.is_some())
    }

    pub fn operations_running_cancelled(&self, cx: &App) -> bool {
        self.with_ops(cx, |ops| {
            ops.running.as_ref().is_some_and(|r| r.control.cancelled())
        })
    }

    pub fn operations_status_text(&self, cx: &App) -> Option<String> {
        self.with_ops(cx, |ops| ops.status.as_ref().map(|s| s.3.clone()))
    }

    pub fn operations_notice(&self, cx: &App) -> Option<String> {
        self.with_ops(cx, |ops| ops.notice.clone())
    }

    pub fn operations_preview(&self, cx: &App) -> Option<PreviewSnapshot> {
        self.with_ops(cx, |ops| {
            ops.preview.as_ref().map(|p| PreviewSnapshot {
                target_text_len: p.target.text.len(),
                proposed_len: p.proposed.len(),
                before_len: p.before.read(cx).value().len(),
                after_len: p.after.read(cx).value().len(),
                explanation: p.explanation.clone(),
                validation: p.validation.clone(),
                edits_len: p.edits.len(),
            })
        })
    }

    pub fn set_operations_worker_gate(
        &self,
        rx: futures::channel::oneshot::Receiver<()>,
        cx: &mut App,
    ) {
        self.entity.update(cx, |r, _| {
            r.pane.editing.as_mut().unwrap().operations.worker_gate = Some(rx);
        });
    }

    pub fn code_target(&self, cx: &App) -> Option<(Range<usize>, String)> {
        self.entity
            .read(cx)
            .code_target(cx)
            .map(|t| (t.range, t.text))
    }

    pub fn code_scope(&self, cx: &App) -> Option<(Range<usize>, String)> {
        self.entity
            .read(cx)
            .code_scope(cx)
            .map(|s| (s.range, s.language))
    }

    pub fn file_editor_find_query(&self, cx: &App) -> Option<String> {
        self.entity
            .read(cx)
            .file_editor_find_target(cx)
            .map(|f| f.input.read(cx).value().to_string())
    }

    pub fn code_file_editable(&self, cx: &App) -> bool {
        self.entity.read(cx).code_file_editable(cx)
    }

    pub fn code_view_input(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.entity.read(cx).code_view_input(cx)
    }

    pub fn code_view_set_view(&self, view: View, window: &mut Window, cx: &mut App) {
        let code = self
            .entity
            .read(cx)
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap();
        code.update(cx, |s, cx| s.set_view(view, window, cx));
    }

    pub fn code_view_set_find_query(&self, query: &str, window: &mut Window, cx: &mut App) {
        let code = self
            .entity
            .read(cx)
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap();
        let target = code.read(cx).find_target(code.clone(), cx);
        target.set_query(query, window, cx);
    }

    pub fn code_view_save_presentation(&self, cx: &App) -> PresentationState {
        let code = self
            .entity
            .read(cx)
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap();
        code.read(cx).save_presentation(cx)
    }

    pub fn park_and_restore_editing(&self, input: &Entity<EditorState>, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            let editing = r.pane.editing.take().unwrap();
            let (store, restore) = editing.park(cx);
            r.pane.editing = Some(restore(store));
            input.update(cx, |i, cx| i.set_disabled(false, cx));
        });
    }

    pub fn set_link_notice(&self, notice: Option<&str>, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.link_notice = notice.map(Into::into);
            cx.notify();
        });
    }

    pub fn leave_source(&self, cx: &mut App) -> bool {
        self.entity.update(cx, |r, cx| r.leave_source(cx))
    }

    pub fn open_notes_and_backlinks_live_preview(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.panels.open(reader_layout::Panel::Notes);
            r.panels.open(reader_layout::Panel::Backlinks);
            r.set_live_preview(true, window, cx);
            cx.notify();
        });
    }

    pub fn incremental_ready(&self, cx: &App) -> bool {
        let r = self.entity.read(cx);
        r.incremental_state.is_some() && !r.incremental_initializing
    }

    pub fn incremental_idle(&self, cx: &App) -> bool {
        let r = self.entity.read(cx);
        !r.incremental_active && r.incremental_state.is_some()
    }

    #[cfg(target_os = "linux")]
    pub fn header_render_calls(&self, cx: &App) -> usize {
        self.entity
            .read(cx)
            .header_cache
            .read(cx)
            .render_calls
            .get()
    }

    pub fn save_source_in_background(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.save_source_in_background(window, cx));
    }

    pub fn save_source_for_close(&self, cx: &mut App) -> bool {
        self.entity.update(cx, |r, cx| r.save_source_for_close(cx))
    }

    pub fn code_operation_target_key(&self, cx: &App) -> Option<(usize, String)> {
        self.entity.read(cx).code_operation_target_key(cx)
    }

    pub fn operations_preview_proposed_and_readonly(&self, cx: &App) -> Option<(String, bool)> {
        self.with_ops(cx, |ops| {
            ops.preview.as_ref().map(|p| {
                (
                    p.proposed.clone(),
                    !p.before.read(cx).is_editable() && !p.after.read(cx).is_editable(),
                )
            })
        })
    }

    pub fn code_scope_handle(&self, cx: &App) -> Option<CodeScopeHandle> {
        self.entity
            .read(cx)
            .code_scope(cx)
            .map(|scope| CodeScopeHandle { scope })
    }

    pub fn code_target_language(&self, cx: &App) -> Option<String> {
        self.entity.read(cx).code_target(cx).map(|t| t.language)
    }

    pub fn select_code_language(&self, scope: &CodeScopeHandle, language: &str, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.select_code_language(&scope.scope, language, cx)
        });
    }

    pub fn operations_language(&self, cx: &App) -> Option<(usize, String)> {
        self.with_ops(cx, |ops| ops.language.clone())
    }

    pub fn set_operations_language(&self, language: Option<(usize, String)>, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.pane.editing.as_mut().unwrap().operations.language = language;
            cx.notify();
        });
    }

    pub fn reset_and_schedule_code_inventory(&self, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            let state = &mut r.pane.editing.as_mut().unwrap().operations;
            state.inventory = None;
            state.inventory_requested = None;
            r.schedule_code_inventory(cx);
        });
    }

    pub fn operations_inventory_state(
        &self,
        cx: &App,
    ) -> (
        Option<okilum_shell_editor::projection::SourceStamp>,
        bool,
        bool,
    ) {
        self.with_ops(cx, |ops| {
            (
                ops.inventory_requested,
                ops.inventory_task.is_some(),
                ops.inventory.is_some(),
            )
        })
    }
}
