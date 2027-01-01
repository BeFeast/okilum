//! Fixture entry points for the Live Preview editor integration harness
//! (`tests/reader.rs` (`reader_editor::live_preview`), #4073, epic #3241). Compiled only
//! into the `reader-test-support` library; `Reader`, `Opts` and `LivePreview`
//! internals stay private to the app and are reached through `LivePreviewReader`.
//!
//! `test_init` installs `UnitTestDefaults` so Readers start with the same
//! `cfg(test)` defaults (closed side panels, `TestSessionDirectory` fallback,
//! asynchronous first publication) as the former in-app suite.
use crate::{
    reader_diagnostics, reader_features, reader_history, reader_layout, reader_ui_state,
    reader_window_state, Reader,
};
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, EntityId, Pixels, Point, SharedString,
    Subscription, Task, TestAppContext, VisualTestContext, Window,
};
use gpui_component::{
    input::{EditorState, InputEvent},
    text::TextViewState,
    Root, ThemeMode,
};
use okilum_shell_editor::projection::SourceSnapshot;
use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub use okilum_shell_kit::brand;
pub use okilum_shell_text::reader_fonts;
pub use okilum_shell_text::source_presentation::{
    navigation_inventory as nav, CachedProvider, ProjectionColors,
};

/// Launch options used by the Live Preview tests; every other `Opts` field
/// keeps its default.
#[derive(Default, Clone)]
pub struct Opts {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub open_path: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
}

/// Snapshot of a held `BlockFocus` (`block`, `caret`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockFocusSnapshot {
    pub block: Range<usize>,
    pub caret: usize,
}

/// Installs test globals and the app's unit-test Reader defaults (#321).
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
    cx.set_global(reader_window_state::UnitTestDefaults);
}

pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

pub fn projection_colors(cx: &App) -> ProjectionColors {
    Reader::live_preview_projection_colors(cx)
}

pub fn install_ui_state(state: &Path, cx: &mut App) {
    reader_ui_state::install(state, cx);
}

pub fn set_test_session_directory(dir: PathBuf, cx: &mut App) {
    cx.set_global(reader_history::TestSessionDirectory(dir));
}

pub fn set_toolbar_labels(enabled: bool, cx: &mut App) {
    reader_ui_state::set_toolbar_labels(enabled, cx);
}

pub fn set_selected_font(role: reader_fonts::Role, font: &str, cx: &mut App) {
    reader_ui_state::set_selected_font(role, font, cx);
}

pub fn set_typewriter_mode(enabled: bool, cx: &mut App) {
    reader_ui_state::set_typewriter_mode(enabled, cx);
}

pub fn typewriter_mode(cx: &App) -> bool {
    reader_ui_state::typewriter_mode(cx)
}

pub fn set_appearance(
    mode: Option<ThemeMode>,
    vault: Option<&Path>,
    window: &mut Window,
    cx: &mut App,
) {
    crate::set_appearance(mode, vault, window, cx);
}

pub fn take_source_work_bytes() -> usize {
    Reader::live_preview_take_source_work_bytes()
}

pub fn ime_settle() -> Duration {
    Reader::live_preview_ime_settle()
}

/// Handle around a private `Reader` entity for Live Preview integration tests.
pub struct LivePreviewReader {
    entity: Entity<Reader>,
}

/// Read-only view of a `Reader` inside `LivePreviewReader::read_with`.
pub struct ReaderView<'a> {
    reader: &'a Reader,
    entity_id: EntityId,
}

/// Mutable handle to a `Reader` inside `LivePreviewReader::update_in`.
pub struct ReaderMut<'a, 'b> {
    reader: &'a mut Reader,
    cx: &'a mut Context<'b, Reader>,
}

impl LivePreviewReader {
    pub fn open(opts: Opts, cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    crate::Opts {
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
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        (
            Self {
                entity: reader.unwrap(),
            },
            visual,
        )
    }

    pub fn read_with<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&ReaderView<'_>, &App) -> R,
    ) -> R {
        let entity_id = self.entity.entity_id();
        self.entity.read_with(visual, |reader, cx| {
            f(&ReaderView { reader, entity_id }, cx)
        })
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut ReaderMut<'_, '_>) -> R,
    ) -> R {
        self.entity
            .update(visual, |reader, cx| f(&mut ReaderMut { reader, cx }))
    }

    pub fn update_in<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut ReaderMut<'_, '_>, &mut Window) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut ReaderMut { reader, cx }, window)
        })
    }
}

impl ReaderView<'_> {
    pub fn is_editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }

    pub fn editing_input(&self) -> Entity<EditorState> {
        self.reader.live_preview_editing_input()
    }

    pub fn editing_live_host(
        &self,
    ) -> Entity<okilum_shell_editor::live_preview_host::LivePreviewHost> {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .live_host
            .clone()
    }

    pub fn editing_store_dirty(&self) -> bool {
        self.reader.live_preview_editing_store_dirty()
    }

    pub fn editing_store_path(&self) -> PathBuf {
        self.reader.live_preview_editing_store_path()
    }

    pub fn editing_conflict_detected(&self) -> bool {
        self.reader.live_preview_editing_conflict_detected()
    }

    pub fn editing_refresh_deferred(&self) -> bool {
        self.reader.live_preview_editing_refresh_deferred()
    }

    pub fn editing_presentation_epoch(&self, cx: &App) -> u64 {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .live_host
            .read(cx)
            .presentation_epoch()
    }

    pub fn editing_is_typewriter(&self, cx: &App) -> bool {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .live_host
            .read(cx)
            .is_typewriter()
    }

    pub fn editing_top_visible_line(&self, cx: &App) -> Option<usize> {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .top_visible_line(cx)
    }

    pub fn editing_scroll_offset(&self, cx: &App) -> Point<Pixels> {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .scroll_offset(cx)
    }

    pub fn editing_visible_row_range(&self, cx: &App) -> Option<Range<usize>> {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .visible_row_range(cx)
    }

    pub fn editing_input_bounds(&self, cx: &App) -> Bounds<Pixels> {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .input_bounds(cx)
    }

    pub fn editing_range_to_bounds(
        &self,
        range: &Range<usize>,
        cx: &App,
    ) -> Option<Bounds<Pixels>> {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .range_to_bounds(range, cx)
    }

    pub fn editing_cursor_layout(&self, cx: &App) -> Option<(Bounds<Pixels>, Pixels)> {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .cursor_layout(cx)
    }

    pub fn live_preview_enabled(&self) -> bool {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview_enabled()
    }

    pub fn live_preview_shown(&self) -> bool {
        self.reader.live_preview_shown()
    }

    pub fn source_live_preview(&self) -> bool {
        self.reader.source_live_preview()
    }

    pub fn ui_state_live_preview(&self) -> bool {
        self.reader.ui_state.live_preview
    }

    pub fn is_renaming(&self) -> bool {
        self.reader.renaming.is_some()
    }

    pub fn renaming_in_header(&self) -> bool {
        self.reader.renaming.as_ref().is_some_and(|r| r.in_header)
    }

    pub fn live_preview_accepted(&self) -> Option<Arc<CachedProvider>> {
        self.reader.live_preview_accepted_provider()
    }

    pub fn live_preview_code_font(&self) -> SharedString {
        self.reader.live_preview_code_font()
    }

    pub fn live_preview_syntax_theme(
        &self,
    ) -> Option<Arc<gpui_component::highlighter::HighlightTheme>> {
        self.reader.live_preview_syntax_theme()
    }

    pub fn live_preview_colors(&self) -> Option<ProjectionColors> {
        self.reader.live_preview_colors()
    }

    pub fn live_preview_rendered_blocks(&self, source: &SourceSnapshot) -> Vec<Range<usize>> {
        self.reader.live_preview_rendered_blocks(source)
    }

    pub fn live_preview_concealed_text(&self) -> Option<String> {
        self.reader.live_preview_concealed_text()
    }

    pub fn live_preview_in_flight(&self) -> bool {
        self.reader.live_preview_in_flight()
    }

    pub fn live_preview_queued(&self) -> bool {
        self.reader.live_preview_queued()
    }

    pub fn live_preview_completed_navigation_bytes(&self) -> Vec<u64> {
        self.reader.live_preview_completed_navigation_bytes()
    }

    pub fn live_preview_worker_reports(&self) -> &[okilum_core::open_diagnostics::Report] {
        self.reader.live_preview_worker_reports()
    }

    pub fn live_preview_checked_origin_provider(&self, cx: &App) -> Option<Arc<CachedProvider>> {
        self.reader.live_preview_checked_origin_provider(cx)
    }

    pub fn live_preview_checked_self_provider(&self, cx: &App) -> Option<Arc<CachedProvider>> {
        self.reader
            .live_preview_checked_self_provider(self.entity_id, cx)
    }

    pub fn live_preview_owner(&self) -> nav::Owner {
        self.reader.live_preview_owner()
    }

    pub fn source_is_dirty(&self, cx: &App) -> bool {
        self.reader.source_is_dirty(cx)
    }

    pub fn source_indicator_dirty(&self, cx: &App) -> bool {
        self.reader.source_indicator_dirty(cx)
    }

    pub fn valid_block_focus(&self, cx: &App) -> Option<BlockFocusSnapshot> {
        self.reader
            .live_preview_valid_block_focus(cx)
            .map(|(block, caret)| BlockFocusSnapshot { block, caret })
    }

    pub fn link_notice(&self) -> Option<String> {
        self.reader.link_notice.as_ref().map(|s| s.to_string())
    }

    pub fn has_displayed_notice(&self) -> bool {
        self.reader.displayed_notice != [None, None]
    }

    pub fn outline_block(&self, heading: &str) -> Option<usize> {
        self.reader
            .pane
            .outline
            .iter()
            .find(|h| h.text == heading)
            .map(|h| h.target.block)
    }

    pub fn has_pending_landing(&self) -> bool {
        self.reader.pane.navigation.landing.position().is_some()
    }

    pub fn content_scroll_top_item_ix(&self, cx: &App) -> usize {
        self.reader
            .pane
            .content
            .read(cx)
            .list_state()
            .logical_scroll_top()
            .item_ix
    }

    pub fn current_rel(&self) -> &str {
        &self.reader.pane.current_rel
    }
}

impl ReaderMut<'_, '_> {
    pub fn cx(&mut self) -> &mut App {
        self.cx
    }

    /// Opens or closes the Notes side panel beside the note.
    pub fn set_notes_panel(&mut self, open: bool) {
        self.reader.panels.notes = open;
        self.cx.notify();
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub fn set_diagnostics_trace(&mut self, trace: Option<(PathBuf, PathBuf)>) {
        self.reader.loading.as_mut().unwrap().opts.diagnostics =
            trace.map(|(state, vault)| reader_diagnostics::Trace::new(Some(state), Some(vault)));
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub fn install_editor_latency_diagnostics(&mut self, enabled: bool, window: &mut Window) {
        self.reader
            .live_preview_install_latency_diagnostics(enabled, window, self.cx);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub fn has_latency_subscriptions(&self) -> bool {
        self.reader.live_preview_has_latency_subscriptions()
    }

    pub fn is_editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }

    pub fn editing_input(&self) -> Entity<EditorState> {
        self.reader.live_preview_editing_input()
    }

    pub fn editing_conflict_detected(&self) -> bool {
        self.reader.live_preview_editing_conflict_detected()
    }

    pub fn editing_refresh_deferred(&self) -> bool {
        self.reader.live_preview_editing_refresh_deferred()
    }

    pub fn editing_store_path(&self) -> PathBuf {
        self.reader.live_preview_editing_store_path()
    }

    pub fn editing_presentation_epoch(&self) -> u64 {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .live_host
            .read(self.cx)
            .presentation_epoch()
    }

    pub fn editing_set_scroll_offset(&mut self, offset: Point<Pixels>) {
        let editing = self.reader.pane.editing.as_ref().expect("editing");
        editing.set_scroll_offset(offset, self.cx);
    }

    pub fn editing_scroll_line_to_top(&mut self, line: usize) {
        let editing = self.reader.pane.editing.as_ref().expect("editing");
        editing.scroll_line_to_top(line, self.cx);
    }

    pub fn live_preview_enabled(&self) -> bool {
        self.reader
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview_enabled()
    }

    pub fn source_live_preview(&self) -> bool {
        self.reader.source_live_preview()
    }

    pub fn ui_state_live_preview(&self) -> bool {
        self.reader.ui_state.live_preview
    }

    pub fn live_preview_accepted(&self) -> Option<Arc<CachedProvider>> {
        self.reader.live_preview_accepted_provider()
    }

    pub fn live_preview_in_flight(&self) -> bool {
        self.reader.live_preview_in_flight()
    }

    pub fn live_preview_queued(&self) -> bool {
        self.reader.live_preview_queued()
    }

    pub fn live_preview_running_is_some(&self) -> bool {
        self.reader.live_preview_running_is_some()
    }

    pub fn live_preview_pending_marker(&self) -> Option<Rc<Cell<bool>>> {
        self.reader.live_preview_pending_marker()
    }

    pub fn live_preview_running_key(&self) -> Option<nav::RequestKey> {
        self.reader.live_preview_running_key()
    }

    pub fn live_preview_input(&self) -> Option<nav::Input> {
        self.reader.live_preview_input(self.cx.entity_id(), self.cx)
    }

    pub fn live_preview_is_pending(
        &self,
        key: &nav::RequestKey,
        live: Option<&nav::Input>,
    ) -> bool {
        self.reader.live_preview_is_pending(key, live)
    }

    pub fn live_preview_checked_self_provider(&self) -> Option<Arc<CachedProvider>> {
        self.reader
            .live_preview_checked_self_provider(self.cx.entity_id(), self.cx)
    }

    pub fn live_preview_session_current_is_none(&mut self, live: Option<&nav::Input>) -> bool {
        self.reader.live_preview_session_current_is_none(live)
    }

    pub fn toggle_source(&mut self, window: &mut Window) {
        self.reader.toggle_source(window, self.cx);
    }

    pub fn leave_source(&mut self) -> bool {
        self.reader.leave_source(self.cx)
    }

    pub fn set_live_preview(&mut self, enabled: bool, window: &mut Window) {
        self.reader
            .live_preview_set_enabled(enabled, window, self.cx);
    }

    pub fn toggle_live_preview(&mut self, window: &mut Window) {
        self.reader.live_preview_toggle(window, self.cx);
    }

    pub fn open_live_preview(&mut self, window: &mut Window) {
        self.reader.live_preview_open(window, self.cx);
    }

    pub fn schedule_live_preview(&mut self) {
        self.reader.live_preview_schedule(self.cx);
    }

    pub fn open_source_find(&mut self) {
        self.reader.live_preview_open_source_find(self.cx);
    }

    pub fn open_find(&mut self, window: &mut Window) {
        self.reader.open_find(window, self.cx);
    }

    pub fn save_source(&mut self) -> bool {
        self.reader.save_source(self.cx)
    }

    pub fn source_is_dirty(&self) -> bool {
        self.reader.source_is_dirty(self.cx)
    }

    pub fn source_indicator_dirty(&self) -> bool {
        self.reader.source_indicator_dirty(self.cx)
    }

    pub fn enter_focused_block(&mut self, secondary: bool, shift: bool) {
        self.reader
            .live_preview_enter_focused_block(secondary, shift, self.cx);
    }

    pub fn close_rendered_block(&mut self) -> bool {
        self.reader.live_preview_close_rendered_block(self.cx)
    }

    pub fn open_notes_panel(&mut self, width: f32) {
        self.reader.panel_widths.notes = width;
        self.reader.panels.open(reader_layout::Panel::Notes);
        self.cx.notify();
    }

    pub fn apply_vault_changes(&mut self, changes: okilum_core::Changes, window: &mut Window) {
        self.reader.apply_vault_changes(changes, window, self.cx);
    }

    pub fn place_editor_at_reader_block(&mut self, block: usize, window: &mut Window) {
        self.reader
            .live_preview_place_editor_at_reader_block(block, window, self.cx);
    }

    pub fn set_link_notice(&mut self, notice: Option<String>) {
        self.reader.link_notice = notice.map(Into::into);
        self.cx.notify();
    }

    pub fn replace_pane_content_markdown(&mut self, note: &str) -> usize {
        let content = self
            .cx
            .new(|cx| TextViewState::markdown(note, cx).scrollable(true));
        self.reader.pane.content = content;
        self.reader
            .pane
            .content
            .read(self.cx)
            .list_state()
            .item_count()
    }

    pub fn scroll_to_block(&mut self, block: usize) {
        self.reader.scroll_to_block(block, self.cx);
    }

    pub fn open_note_at(&mut self, rel: &str, heading: Option<&str>, window: &mut Window) {
        self.reader
            .open_note_at(rel, None, heading, window, self.cx);
    }

    /// A click on the «On this page» row of `heading`.
    pub fn open_outline_heading(&mut self, heading: &str, window: &mut Window) {
        let entry = self
            .reader
            .visible_outline()
            .iter()
            .find(|entry| entry.text == heading)
            .unwrap()
            .clone();
        self.reader.open_outline_heading(entry, window, self.cx);
    }

    pub fn open_note(&mut self, rel: &str, window: &mut Window) {
        self.reader.open_note(rel, None, window, self.cx);
    }

    pub fn current_rel(&self) -> &str {
        &self.reader.pane.current_rel
    }

    pub fn set_current_rel(&mut self, rel: String) {
        self.reader.pane.current_rel = rel;
    }

    pub fn vault_root(&self) -> PathBuf {
        self.reader.vault_root.clone()
    }

    pub fn set_vault_root(&mut self, root: PathBuf) {
        self.reader.vault_root = root;
    }

    pub fn history_move(&mut self, delta: isize, window: &mut Window) {
        self.reader.history_move(delta, window, self.cx);
    }

    pub fn focus_sidebar_search(&mut self, window: &mut Window) {
        self.reader.focus_sidebar_search(window, self.cx);
    }

    pub fn sidebar_search_is_focused(&self, window: &Window) -> bool {
        self.reader.sidebar_search_focus.is_focused(window)
    }

    pub fn move_applying(&self) -> bool {
        self.reader.move_applying
    }

    pub fn apply_link_move(
        &mut self,
        preview: &okilum_core::link_rewrite::Preview,
        window: &mut Window,
    ) -> anyhow::Result<Task<anyhow::Result<bool>>> {
        let task = self.reader.apply_link_move(preview, window, self.cx)?;
        Ok(self.cx.spawn(async move |_, _| Ok(task.await?.moved)))
    }

    pub fn finish_move_editor(&mut self) {
        self.reader.finish_move_editor(self.cx);
    }

    pub fn sync_move_input(&mut self, window: &mut Window) {
        self.reader.sync_move_input(window, self.cx);
    }

    pub fn trigger_autosave(&mut self, window: &mut Window) -> Option<String> {
        self.reader.live_preview_trigger_autosave(window, self.cx)
    }

    pub fn reconcile_inventory_document(
        &mut self,
        sources: &HashMap<String, String>,
        window: &mut Window,
    ) {
        self.reader
            .reconcile_inventory_document(sources, window, self.cx);
    }

    pub fn rename_note_title(&mut self, window: &mut Window) {
        self.reader.rename_note_title(window, self.cx);
    }

    pub fn set_renaming_value(&mut self, value: &str, window: &mut Window) {
        let input = self.reader.renaming.as_ref().unwrap().input.clone();
        input.update(self.cx, |i, cx| i.set_value(value, window, cx));
    }

    pub fn subscribe_input_change(
        &mut self,
        input: &Entity<EditorState>,
        window: &mut Window,
        cb: impl Fn() + 'static,
    ) -> Subscription {
        self.cx
            .subscribe_in(input, window, move |_, _, event: &InputEvent, _, _| {
                if matches!(event, InputEvent::Change) {
                    cb();
                }
            })
    }
}
