//! Fixture entry points for autosave, mode navigation, external block editing
//! and rendered image metadata integration harnesses (#4093, #4113,
//! epic #3241). Also used by the layout, move picker, tree preview and
//! encoding harnesses (#4138). Compiled only into the `reader-test-support`
//! library; `Reader` and `Editing` stay private to the app and are reached
//! through `EditorReader`.
//!
//! `test_init` installs `UnitTestDefaults` so Readers start with the same
//! `cfg(test)` defaults as the former in-app suites.
use super::*;
use gpui::{Subscription, TestAppContext, VisualTestContext};
use std::ops::Range;
use std::path::{Path, PathBuf};

pub use super::ime_guard::{allows as ime_policy, Trigger as ImeTrigger, IME_SETTLE};
pub use crate::reader_image_actions::metadata::fixture as image_hover;
use crate::reader_image_actions::{ImageCommand, Target, TargetExt};
pub use crate::reader_open_drafts::{rendered_open_drafts, RenderedOpenDraftRow};
pub use okilum_core::source_projection::revision::Text as DraftText;

/// The notice of a recovery draft that could not be written.
pub const DRAFT_WRITE_NOTICE: &str = super::DRAFT_WRITE_NOTICE;
/// The notice of an autosave whose worker could not start.
pub const AUTOSAVE_START_NOTICE: &str = super::AUTOSAVE_START_NOTICE;

/// Installs test globals and the app's unit-test Reader defaults.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    cx.set_global(crate::reader_window_state::UnitTestDefaults);
}

/// The keys an editor binds when it first opens.
pub fn bind_editor_keys(cx: &mut App) {
    super::code_comforts::ensure_keys(cx);
    super::tables::ensure_keys(cx);
    super::spelling::ensure_keys(cx);
}

pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

/// Installs the UI state store under `directory` with the Reader registry.
pub fn install_ui_state(directory: &std::path::Path, cx: &mut App) {
    crate::reader_ui_state::install(directory, cx);
}

/// The app's View menu.
pub fn view_menu(cx: &App) -> gpui::Menu {
    crate::view_menu(cx)
}

pub fn edit_error_text(error: &anyhow::Error) -> String {
    super::edit_error_text(error)
}

pub fn paste_failure_text(error: &ClipboardReadError, image: bool) -> Option<&'static str> {
    crate::note_paste::paste_failure_text(error, image)
}

pub fn protect_all_for_quit(cx: &mut App) -> bool {
    super::protect_all_for_quit(cx)
}

/// Live Preview block preparations on this thread so far.
pub fn live_prepares() -> usize {
    LIVE_PREPARES.with(|n| n.get())
}

/// Finished rereads of an open note on this thread that changed nothing.
pub fn unchanged_rereads() -> usize {
    UNCHANGED_REREADS.with(|n| n.get())
}

/// The next autosave fails to copy its text and so never starts.
pub fn fail_next_autosave_copy() {
    FAIL_AUTOSAVE_COPY.with(|fail| fail.set(true));
}

pub fn set_panel_cache(cached: bool) {
    okilum_shell_kit::reader_side_panel::set_cache_in_tests(cached);
}

pub fn record_closes_with_drawn_controls(state: &std::path::Path, cx: &mut App) {
    crate::reader_diagnostics::record_closes_with_drawn_controls(state, cx);
}

pub fn logged(state: &std::path::Path, phase: &str) -> Vec<serde_json::Value> {
    crate::reader_diagnostics::logged(state, phase)
}

/// Launch options used by the editor tests; every other `Opts` field keeps
/// its default.
#[derive(Default)]
pub struct Opts {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub open_path: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub defer_loading: bool,
    pub panel_settings_override: Option<PathBuf>,
}

impl From<Opts> for crate::Opts {
    fn from(opts: Opts) -> Self {
        crate::Opts {
            vault: opts.vault,
            note: opts.note,
            open_path: opts.open_path,
            index_dir: opts.index_dir,
            session_directory: opts.session_directory,
            defer_loading: opts.defer_loading,
            panel_settings_override: opts.panel_settings_override,
            ..Default::default()
        }
    }
}

/// A Reader's shared session, passed to a sibling window.
#[derive(Clone)]
pub struct SharedSession(crate::reader_session::Shared);

/// Handle around a private `Reader` entity.
#[derive(Clone)]
pub struct EditorReader {
    entity: Entity<Reader>,
}

/// Read access inside `EditorReader::read_with`.
pub struct EditorRef<'a> {
    pub(crate) reader: &'a Reader,
    cx: &'a App,
}

/// Mutable access inside `EditorReader::update_in` and `update`.
pub struct EditorMut<'a, 'b> {
    pub(crate) reader: &'a mut Reader,
    pub(crate) cx: &'a mut Context<'b, Reader>,
}

impl EditorReader {
    /// A Reader window with `opts`, wrapped in `Root`.
    pub fn open(opts: Opts, cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        Self::open_with(opts, None, cx)
    }

    /// A Reader window that attaches `session` on `note`, as a duplicate
    /// window of the same vault does.
    pub fn open_attached(
        opts: Opts,
        session: SharedSession,
        note: String,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        Self::open_with(opts, Some((session, note)), cx)
    }

    fn open_with(
        opts: Opts,
        attach: Option<(SharedSession, String)>,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Reader::new(opts.into(), window, cx));
            if let Some((session, note)) = attach {
                view.update(cx, |r, cx| {
                    r.attach_session(session.0, (note, None), false, window, cx)
                });
            }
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

    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    pub fn read_with<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&EditorRef<'_>) -> R,
    ) -> R {
        self.entity
            .read_with(visual, |reader, cx| f(&EditorRef { reader, cx }))
    }

    pub fn update_in<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut EditorMut<'_, '_>, &mut Window) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut EditorMut { reader, cx }, window)
        })
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut EditorMut<'_, '_>) -> R,
    ) -> R {
        self.entity
            .update(visual, |reader, cx| f(&mut EditorMut { reader, cx }))
    }

    /// Starts an input method composition at the start of the note.
    pub fn compose(&self, visual: &mut VisualTestContext, live: bool, text: &str) {
        self.entity.update_in(visual, |reader, window, cx| {
            reader.editing_compose(live, text, window, cx)
        });
    }

    /// Calls `f` on every notification of the Reader entity.
    pub fn observe(
        &self,
        visual: &mut VisualTestContext,
        mut f: impl FnMut() + 'static,
    ) -> Subscription {
        let entity = self.entity.clone();
        visual.update(|_, cx| cx.observe(&entity, move |_, _| f()))
    }

    /// Calls `f` on every notification of the sidebar's Open drafts view.
    pub fn observe_open_drafts(
        &self,
        visual: &mut VisualTestContext,
        mut f: impl FnMut() + 'static,
    ) -> Subscription {
        let view = self.entity.read_with(visual, |reader, _| {
            reader
                .open_drafts_view()
                .expect("Reader initializes OpenDraftsView")
        });
        visual.update(|_, cx| cx.observe(&view, move |_, _| f()))
    }

    pub fn range_to_bounds(
        &self,
        visual: &VisualTestContext,
        range: &Range<usize>,
    ) -> Option<Bounds<Pixels>> {
        self.with_editing(visual, |editing, cx| editing.range_to_bounds(range, cx))
    }

    pub fn scroll_offset(&self, visual: &VisualTestContext) -> Point<Pixels> {
        self.with_editing(visual, |editing, cx| editing.scroll_offset(cx))
    }

    pub fn input_bounds(&self, visual: &VisualTestContext) -> Bounds<Pixels> {
        self.with_editing(visual, |editing, cx| editing.input_bounds(cx))
    }

    fn with_editing<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&Editing, &App) -> R,
    ) -> R {
        self.entity.read_with(visual, |reader, cx| {
            f(reader.pane.editing.as_ref().expect("editing"), cx)
        })
    }
}

impl EditorRef<'_> {
    pub fn stignore_status(&self) -> Option<okilum_core::syncthing_ignore::Status> {
        self.reader
            .stignore
            .as_ref()
            .map(|(_, status)| status.clone())
    }

    pub fn stignore_declined(&self) -> bool {
        self.reader.sidebar.stignore_declined
    }

    pub fn cx(&self) -> &App {
        self.cx
    }

    fn editing(&self) -> &Editing {
        self.reader.pane.editing.as_ref().unwrap()
    }

    pub fn is_editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }

    pub fn source_is_dirty(&self) -> bool {
        self.reader.source_is_dirty(self.cx)
    }

    pub fn link_notice(&self) -> Option<String> {
        self.reader.link_notice.as_ref().map(|s| s.to_string())
    }

    /// The editor of the open Source mode.
    pub fn input(&self) -> Entity<EditorState> {
        self.editing().input.clone()
    }

    pub fn conflict_detected(&self) -> bool {
        self.editing().conflict_detected
    }

    pub fn conflict(&self) -> Option<String> {
        self.editing().conflict.disk().map(str::to_owned)
    }

    pub fn save_asked(&self) -> bool {
        self.editing().save_asked()
    }

    pub fn save_failed(&self) -> bool {
        self.editing().save_failed
    }

    pub fn protecting(&self) -> bool {
        self.editing().protecting
    }

    pub fn recovery_epoch(&self) -> u64 {
        self.editing().recovery_epoch
    }

    /// The text of the editor's file store.
    pub fn store_text(&self) -> String {
        self.editing().store.text().to_string()
    }

    pub fn store_path(&self) -> PathBuf {
        self.editing().store.path().to_path_buf()
    }

    /// The live presentation epoch of the editor's Live Preview host.
    pub fn live_presentation_epoch(&self) -> u64 {
        self.editing().live_host.read(self.cx).presentation_epoch()
    }

    /// The editor's block context expanding `block` with the note's
    /// reference definitions.
    pub fn with_definitions(&self, block: String) -> SharedString {
        self.editing()
            .block_context
            .borrow()
            .with_definitions(block)
    }

    pub fn note_canonical_source(&self) -> Option<String> {
        self.reader
            .pane
            .note_canonical_source
            .as_deref()
            .map(Into::into)
    }

    pub fn vault(&self) -> Arc<okilum_core::Vault> {
        self.reader.vault.clone()
    }

    pub fn vault_root(&self) -> PathBuf {
        self.reader.vault_root.clone()
    }

    pub fn session_directory(&self) -> Option<PathBuf> {
        self.reader.session_directory.clone()
    }

    pub fn shared_session(&self) -> Option<SharedSession> {
        self.reader.shared_session.clone().map(SharedSession)
    }

    pub fn selected_file(&self) -> String {
        self.reader.selected_file().to_owned()
    }

    pub fn source_live_preview(&self) -> bool {
        self.reader.source_live_preview()
    }

    pub fn current_rel(&self) -> String {
        self.reader.pane.current_rel.clone()
    }

    /// A file view (text, CSV, code or an unsupported file) is open.
    pub fn file_preview(&self) -> bool {
        self.reader.pane.file_preview.is_some()
    }

    /// The open file view is the code view.
    pub fn file_preview_code(&self) -> bool {
        self.reader
            .pane
            .file_preview
            .as_ref()
            .is_some_and(|preview| preview.code.is_some())
    }

    pub fn renaming(&self) -> bool {
        self.reader.renaming.is_some()
    }

    pub fn notes_panel(&self) -> bool {
        self.reader.panels.notes
    }

    pub fn has_open_vault_notes(&self) -> bool {
        self.reader.has_open_vault_notes()
    }
}

impl EditorMut<'_, '_> {
    pub fn check_stignore(&mut self, window: &mut Window) {
        self.reader.check_stignore(window, self.cx);
    }

    /// Read access to the same Reader.
    pub fn view(&self) -> EditorRef<'_> {
        EditorRef {
            reader: &*self.reader,
            cx: &*self.cx,
        }
    }

    pub fn cx(&mut self) -> &mut App {
        self.cx
    }

    fn editing_mut(&mut self) -> &mut Editing {
        self.reader.pane.editing.as_mut().unwrap()
    }

    pub fn toggle_source(&mut self, window: &mut Window) {
        self.reader.toggle_source(window, self.cx);
    }

    pub fn set_live_preview(&mut self, enabled: bool, window: &mut Window) {
        self.reader.set_live_preview(enabled, window, self.cx);
    }

    pub fn open_live_preview(&mut self, window: &mut Window) {
        self.reader.open_live_preview(window, self.cx);
    }

    /// Turns on the editor's native layout diagnostics.
    pub fn enable_layout_diagnostics(&mut self) {
        let input = self.view().input();
        input.update(self.cx, |i, _| i.enable_layout_diagnostics());
    }

    /// Shares the Reader's session; whether one is now shared.
    pub fn share_session(&mut self) -> bool {
        self.reader.share_session().is_some()
    }

    pub fn poll_shared_session(&mut self, window: &mut Window) {
        self.reader.poll_shared_session(window, self.cx);
    }

    pub fn apply_vault_changes(&mut self, changes: okilum_core::Changes, window: &mut Window) {
        self.reader.apply_vault_changes(changes, window, self.cx);
    }

    pub fn refresh_source_from_disk(&mut self, window: &mut Window) {
        self.reader.refresh_source_from_disk(window, self.cx);
    }

    pub fn park_source(&mut self, window: &mut Window) {
        self.reader.park_source(window, self.cx);
    }

    pub fn save_source(&mut self) -> bool {
        self.reader.save_source(self.cx)
    }

    /// What Ctrl+S does after its short delay. The worker it starts has not
    /// run yet when this returns.
    pub fn save_explicit(&mut self) {
        self.reader.save_explicit(self.cx);
    }

    pub fn set_move_applying(&mut self) {
        self.reader.move_applying = true;
    }

    pub fn resolve_source(&mut self, reload: bool, window: &mut Window) {
        self.reader.resolve_source(reload, window, self.cx);
    }

    pub fn live_host(&self) -> Entity<okilum_shell_editor::live_preview_host::LivePreviewHost> {
        self.reader.pane.editing.as_ref().unwrap().live_host.clone()
    }

    /// Ctrl+S / ⌘S.
    pub fn request_source_save(&mut self) {
        self.reader.request_source_save(self.cx);
    }

    pub fn save_source_in_background(&mut self, window: &mut Window) {
        self.reader.save_source_in_background(window, self.cx);
    }

    /// Drops the open editor without a save or close flush, as a crash does.
    pub fn drop_editing(&mut self) {
        self.reader.pane.editing = None;
    }

    /// The copy an autosave worker would save.
    pub fn store_copy(&mut self) -> okilum_core::file_editor::FileEditor {
        self.editing_mut().store.save_copy().unwrap()
    }

    /// Marks an autosave of `text` as writing on a worker; returns the
    /// editor's UI-thread save count.
    pub fn set_autosaving(&mut self, text: &str) -> u64 {
        let editing = self.editing_mut();
        editing.autosaving = Some(text.into());
        editing.saves
    }

    /// An autosave worker's result arrives.
    pub fn autosaved(
        &mut self,
        input_id: EntityId,
        saves: u64,
        text: DraftText,
        result: anyhow::Result<Save>,
        stamp: Option<DiskStamp>,
    ) {
        self.reader
            .autosaved_observed(input_id, saves, text, result, stamp, None, self.cx);
    }

    /// The answer to the save that runs now: `disk` is in the file instead.
    pub fn save_met_a_conflict(&mut self, disk: &str) {
        let editing = self.editing_mut();
        let (input, saves) = (editing.input.entity_id(), editing.saves);
        let text = editing.autosaving.clone().expect("a running save");
        self.reader.autosaved_observed(
            input,
            saves,
            text,
            Ok(Save::Conflict),
            None,
            Some(disk.into()),
            self.cx,
        );
    }

    pub fn focus_tree(&mut self, window: &mut Window) {
        self.reader.tree_focus.focus(window, self.cx);
    }

    pub fn tree_focused(&self, window: &Window) -> bool {
        self.reader.tree_focus.is_focused(window)
    }

    pub fn new_note(&mut self, window: &mut Window) {
        self.reader.new_note(None, window, self.cx);
    }

    pub fn open_note(&mut self, rel: &str, window: &mut Window) {
        self.reader.open_note(rel, None, window, self.cx);
    }

    pub fn reveal_in_tree(&mut self, rel: &str, window: &mut Window) {
        self.reader.reveal_in_tree(rel, window, self.cx);
    }

    pub fn set_notes_panel(&mut self, open: bool) {
        self.reader.panels.notes = open;
    }

    pub fn notify(&mut self) {
        self.cx.notify();
    }
}

impl EditorReader {
    pub fn cursor_layout(&self, visual: &VisualTestContext) -> Option<(Bounds<Pixels>, Pixels)> {
        self.with_editing(visual, |editing, cx| editing.cursor_layout(cx))
    }

    pub fn republish_projection(&self, visual: &mut VisualTestContext) {
        let provider = self.with_editing(visual, |editing, _| {
            editing.live_preview.accepted_provider().unwrap()
        });
        let host = self.with_editing(visual, |editing, _| editing.live_host.clone());
        host.update(visual, |h, cx| {
            h.set_projection_provider(Some(provider), cx)
        });
    }
}

impl EditorRef<'_> {
    pub fn live_enabled(&self) -> bool {
        self.editing().live_preview.enabled
    }
    pub fn concealed_text(&self) -> Option<String> {
        self.editing().live_preview.concealed_text()
    }
    pub fn live_typewriter(&self) -> bool {
        self.editing().live_host.read(self.cx).is_typewriter()
    }
}

impl EditorMut<'_, '_> {
    pub fn toggle_live_preview(&mut self, window: &mut Window) {
        self.reader.toggle_live_preview(window, self.cx);
    }
}

impl EditorRef<'_> {
    /// Read the same demand-driven facts as opening the menu.
    pub fn code_block(&self) -> Option<bool> {
        self.editing().menu_facts().code_block(self.cx)
    }

    pub fn external_sessions(&self) -> usize {
        self.reader
            .pane
            .editing
            .as_ref()
            .map_or(0, |e| e.external.0.len())
    }
}

impl EditorMut<'_, '_> {
    pub fn start_external_block(
        &mut self,
        launch: impl FnOnce(&Path) -> anyhow::Result<String>,
        window: &mut Window,
    ) -> Option<u64> {
        self.reader.start_external_block(launch, window, self.cx)
    }

    pub fn stop_block_externally(&mut self, window: &mut Window) {
        self.reader.stop_block_externally(window, self.cx);
    }
}

impl EditorReader {
    pub fn image_navigation(
        &self,
        visual: &mut VisualTestContext,
    ) -> (String, Option<String>, u64, Option<FocusHandle>) {
        visual.update(|window, cx| {
            let reader = self.entity.read(cx);
            (
                reader.pane.current_rel.clone(),
                reader.tree.cursor.clone(),
                reader.pane.navigation.preparation_generation,
                window.focused(cx),
            )
        })
    }

    pub fn image_tooltip(&self, visual: &mut VisualTestContext, target: Target) {
        visual.update(|window, cx| {
            image_hover::build(self.entity.downgrade(), target, window, cx);
        });
    }
}

impl EditorRef<'_> {
    pub fn ime_allows(&self, trigger: ImeTrigger) -> bool {
        self.reader.ime_allows(trigger, self.cx)
    }
    pub fn capture_image(&self, url: Option<&str>) -> Target {
        Target::captured(self.reader, url)
    }
}

impl EditorMut<'_, '_> {
    pub fn image_command(&mut self, action: &ImageCommand, window: &mut Window) {
        self.reader.image_command(action, window, self.cx);
    }
}

impl EditorRef<'_> {
    pub fn panels(&self) -> reader_layout::Panels {
        self.reader.panels.clone()
    }

    pub fn panel_widths(&self) -> reader_layout::Widths {
        self.reader.panel_widths.clone()
    }

    pub fn panels_maximized(&self) -> bool {
        self.reader.panels.maximized()
    }

    pub fn panel_layout_widths(&self, available: f32) -> reader_layout::Widths {
        self.reader
            .panels
            .widths(&self.reader.panel_widths, available)
    }

    pub fn editing_identity(
        &self,
    ) -> Option<(EntityId, okilum_shell_editor::projection::SourceStamp)> {
        self.reader.pane.editing.as_ref().map(|editing| {
            (
                editing.input().entity_id(),
                editing.input().read(self.cx).source_stamp(),
            )
        })
    }

    pub fn has_properties(&self) -> bool {
        self.reader.has_properties()
    }

    pub fn document_ready(&self) -> bool {
        self.reader.document_ready()
    }

    pub fn encoding_read_only(&self) -> bool {
        self.reader.note_encoding.read_only()
    }

    pub fn encoding_repair_pending(&self) -> bool {
        self.reader.encoding_repair_pending.is_some()
    }

    pub fn vault_entries_exclude(&self, path: &str) -> bool {
        self.reader
            .vault
            .entries
            .iter()
            .all(|entry| entry.path != path)
    }

    pub fn tree_has_row(&self, path: &str) -> bool {
        self.reader.tree.rows.iter().any(|row| row.path == path)
    }

    pub fn tree_rows_exclude(&self, path: &str) -> bool {
        self.reader.tree.rows.iter().all(|row| row.path != path)
    }

    pub fn quick_open_excludes(&self, path: &str) -> bool {
        self.reader
            .quick_open
            .inventory
            .as_ref()
            .unwrap()
            .iter()
            .all(|note| note.path != path)
    }

    pub fn source_input(&self) -> Option<Entity<EditorState>> {
        self.reader.source_input()
    }

    pub fn tree_preview_open(&self) -> bool {
        self.reader.tree_preview.is_open()
    }

    pub fn tree_quick_look_shown(&self) -> bool {
        self.reader.tree_quick_look_shown()
    }

    pub fn tree_preview_path(&self) -> Option<String> {
        self.reader.tree_preview.preview_path()
    }

    pub fn tree_cursor(&self) -> Option<String> {
        self.reader.tree.cursor.clone()
    }

    pub fn navigation_history(&self) -> Vec<String> {
        self.reader.pane.navigation.history.paths().to_vec()
    }

    pub fn notes_panel_visible(&self) -> bool {
        self.reader.panels.visible(
            reader_layout::Panel::Notes,
            f32::from(self.reader.body_bounds.size.width),
        )
    }

    pub fn tree_row_expanded(&self, path: &str) -> bool {
        self.reader
            .tree
            .rows
            .iter()
            .find(|row| row.path == path)
            .unwrap()
            .expanded
    }

    #[cfg(any(unix, windows))]
    pub fn move_picker_folders(&self) -> Vec<String> {
        self.reader
            .move_picker
            .active_picker()
            .unwrap()
            .read(self.cx)
            .folders
            .clone()
    }

    #[cfg(any(unix, windows))]
    pub fn move_picker_active(&self) -> bool {
        self.reader.move_picker.active_picker().is_some()
    }

    #[cfg(any(unix, windows))]
    pub fn move_picker_first_match(&self) -> String {
        self.reader
            .move_picker
            .active_picker()
            .unwrap()
            .read(self.cx)
            .matches
            .first()
            .unwrap()
            .clone()
    }

    pub fn vault_resolve_from(&self, target: &str, from_note: &str) -> Option<String> {
        self.reader
            .vault
            .resolve_from(target, from_note)
            .path()
            .map(str::to_owned)
    }

    pub fn creation_active(&self) -> bool {
        self.reader.creation.is_some()
    }
}

impl EditorMut<'_, '_> {
    pub fn open_panel(&mut self, panel: reader_layout::Panel) {
        self.reader.panels.open(panel);
    }

    pub fn close_panel(&mut self, panel: reader_layout::Panel) {
        self.reader.panels.close(panel);
    }

    pub fn set_panel_width(&mut self, panel: reader_layout::Panel, width: f32) {
        self.reader.panel_widths.set(panel, width);
    }

    pub fn focus_document(&mut self, window: &mut Window) {
        if let Some(editing) = &self.reader.pane.editing {
            editing.input().focus_handle(self.cx).focus(window, self.cx);
        } else {
            self.reader
                .pane
                .content
                .read(self.cx)
                .focus_handle()
                .clone()
                .focus(window, self.cx);
        }
    }

    pub fn editing_focused(&self, window: &Window) -> bool {
        self.reader
            .pane
            .editing
            .as_ref()
            .is_some_and(|editing| editing.input().focus_handle(self.cx).is_focused(window))
    }

    pub fn record_ui_state(&mut self, active: bool) {
        self.reader.record_ui_state(active, self.cx);
    }

    pub fn set_tree_cursor(&mut self, rel: &str) {
        self.reader.tree.cursor = Some(rel.into());
    }

    #[cfg(any(unix, windows))]
    pub fn open_daily_note(&mut self, window: &mut Window) {
        self.reader.open_daily_note(window, self.cx);
    }

    #[cfg(any(unix, windows))]
    pub fn choose_move_folder(&mut self, from: String, window: &mut Window) {
        self.reader.choose_move_folder(from, None, window, self.cx);
    }

    pub fn set_note_move_pending(&mut self, pending: bool) {
        self.reader.note_move_pending = pending;
    }

    pub fn clear_link_notice(&mut self) {
        self.reader.link_notice = None;
    }

    pub fn begin_rename(&mut self, path: String, window: &mut Window) {
        self.reader.begin_rename(path, window, self.cx);
    }

    #[cfg(any(unix, windows))]
    pub fn move_to_folder(
        &mut self,
        root: &Path,
        from: &str,
        folder: &str,
        window: &mut Window,
    ) -> anyhow::Result<()> {
        self.reader
            .move_to_folder(root, from, folder, None, window, self.cx)
    }

    pub fn open_timeline(&mut self, window: &mut Window) {
        self.reader.open_timeline(window, self.cx);
    }

    #[cfg(any(unix, windows))]
    pub fn mount_move_arrow_picker(
        &mut self,
        root: PathBuf,
        window: &mut Window,
    ) -> Entity<okilum_shell_text::reader_move_picker::FolderPicker> {
        let reader = self.reader_entity();
        let picker = self.cx.new(|cx| {
            okilum_shell_text::reader_move_picker::FolderPicker::new(
                crate::reader_move_picker::picker_host(reader),
                root,
                okilum_shell_text::reader_move_picker::Purpose::Move("Source/Note.md".into(), None),
                vec!["Target".into(), "Target alternate".into()],
                0,
                window,
                cx,
            )
        });
        self.reader
            .move_picker
            .set_active(picker.clone(), point(px(20.), px(60.)));
        self.cx.notify();
        picker
    }

    fn reader_entity(&self) -> WeakEntity<Reader> {
        self.cx.weak_entity()
    }
}

impl EditorMut<'_, '_> {
    pub fn tree_focused_now(&self, window: &Window) -> bool {
        self.reader.tree_focus.is_focused(window)
    }
}

mod reader_views;

impl Reader {
    /// Starts an input method composition at the start of the note.
    pub(crate) fn editing_compose(
        &mut self,
        live: bool,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editing = self.pane.editing.as_ref().unwrap();
        let (host, input) = (editing.live_host.clone(), editing.input.clone());
        if live {
            host.update(cx, |h, cx| {
                h.replace_and_mark_text_in_range(Some(0..0), text, None, window, cx)
            });
        } else {
            input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(Some(0..0), text, None, window, cx)
            });
        }
    }
}
