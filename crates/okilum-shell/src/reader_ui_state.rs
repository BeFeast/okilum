//! Reader side of the UI state (#3233, epic #3241): the per-window `Session`,
//! restoring and recording a Reader's layout, and the registry of open Readers
//! that quit and update restart record. Persistence lives in
//! `okilum_shell_kit::reader_ui_state`, re-exported here under the same path.
use super::*;
use crate::reader_project_navigation::t3_picker;
pub(crate) use okilum_shell_kit::reader_ui_state::*;
// Names the root also defines: the kit's store functions win here, as they
// did when this module defined them.
pub(crate) use okilum_shell_kit::reader_ui_state::{set_appearance, set_theme, Position};

/// Open Readers and the vault each active window shows (#1338).
#[derive(Default)]
struct Readers {
    readers: Vec<WeakEntity<Reader>>,
    active_roots: std::collections::HashMap<gpui::EntityId, PathBuf>,
}
impl Global for Readers {}

/// Installs a pre-loaded kit store, then the Reader registry and its hook: quit
/// and `prepare_for_restart` record every open Reader first.
pub(crate) fn install_prepared(
    prepared: okilum_shell_kit::reader_ui_state::Prepared,
    cx: &mut App,
) {
    okilum_shell_kit::reader_ui_state::install_prepared(prepared, cx);
    cx.set_global(Readers::default());
    set_record_open_windows(record_open_readers, cx);
}

/// Installs the kit store, then the Reader registry and its hook: quit and
/// `prepare_for_restart` record every open Reader first.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn install(directory: &Path, cx: &mut App) {
    install_prepared(
        okilum_shell_kit::reader_ui_state::Prepared::load(directory),
        cx,
    );
}

fn record_open_readers(cx: &mut App) {
    let readers = cx
        .try_global::<Readers>()
        .map(|r| r.readers.clone())
        .unwrap_or_default();
    for reader in readers {
        let _ = reader.update(cx, |reader, cx| {
            reader.record_ui_state(reader.ui_state.active, cx)
        });
    }
}

#[derive(Default)]
pub(crate) struct Session {
    root: PathBuf,
    pub(crate) workspace: Option<(WorkspaceRestore, u64)>,
    pub(super) restoring_workspace: bool,
    pub(super) now_page: bool,
    last: Option<Layout>,
    active: bool,
    tree: Option<Layout>,
    pub(super) tree_focused: bool,
    source: Option<[f32; 2]>,
    pub(super) live_preview: bool,
    /// This window keeps its chosen editing mode across Markdown file choices.
    /// Session restoration still uses the existing saved source/LP fields.
    pub(super) source_mode: bool,
    /// The note on which the person explicitly chose Read: the Settings
    /// default that opens notes in Edit (#2817) does not reopen it until
    /// another note is opened.
    pub(super) read_chosen: Option<String>,
    /// The open editor came from that Settings default, not from a choice:
    /// it owns nothing until the first edit and is never saved as the
    /// session's editing mode (#2817).
    pub(super) auto_edit: bool,
    /// `toggle_source` is opening an automatic editor.
    pub(super) opening_by_default: bool,
    /// The automatic editor was refused for a reason the person should see
    /// (another window edits the note, or it has an unsaved draft).
    pub(super) default_edit_notice: bool,
    /// The window's first note was published before its saved state was
    /// restored; the Settings default still applies to it (#2817).
    default_edit_pending: bool,
    source_position_pending: bool,
    source_reader_position: Option<Position>,
    pub(crate) source_highlight_pending: bool,
    reader_position_pending: bool,
    /// The saved second pane, reopened once the active pane is restored (#3522).
    pub(crate) split_restore: Option<reader_pane::SplitRestore>,
    pub(super) dashboard_restore_pending: Option<u64>,
    pub(crate) ready: bool,
    pub(crate) interacted: bool,
}

pub(crate) enum WorkspaceRestore {
    Folder(PathBuf),
    Dashboard(String),
    T3Project { id: String, origin: Option<String> },
}

impl Reader {
    /// Called once for a newly published canonical root, not for reconciliation.
    pub(crate) fn restore_ui_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui_state.root == self.vault_root || !installed(cx) {
            return;
        }
        let weak = cx.entity().downgrade();
        let readers = &mut cx.default_global::<Readers>().readers;
        readers
            .retain(|reader| reader.upgrade().is_some() && reader.entity_id() != weak.entity_id());
        readers.push(weak);
        let interacted = self.ui_state.interacted;
        self.ui_state = Session {
            root: self.vault_root.clone(),
            ready: true,
            default_edit_pending: true,
            ..Default::default()
        };
        if !self.single_file {
            t3_picker::load_vault_dashboard_name(self, cx);
        }
        let can_restore_workspace =
            !interacted && !self.single_file && self.pane.queued_open_note.is_none();
        let explicit = self.loading.as_ref().is_some_and(|load| {
            load.opts.note.is_some()
                || load
                    .opts
                    .open_path
                    .as_ref()
                    .is_some_and(|path| path.extension().is_some())
        });
        let replay = self
            .loading
            .as_ref()
            .is_some_and(|load| load.opts.restore_workspace);
        // An `okilum://dashboard` link that started the app (#4148): the first
        // vault window takes it, and it replaces the saved workspace exactly
        // as it does in a window that was already open. A note the user asked
        // for wins over it, as it wins over the saved workspace.
        if !self.single_file
            && crate::reader_open::take_pending_dashboard_link(cx)
            && can_restore_workspace
            && (!explicit || replay)
        {
            cx.defer_in(window, |reader, window, cx| {
                reader.open_vault_dashboard(window, cx)
            });
        }
        let Some((mut saved, known)) = layout(&self.vault_root, cx) else {
            if can_restore_workspace {
                self.ui_state.now_page = self.queue_vault_start(cx);
            }
            return;
        };
        if !self.single_file {
            self.load_sidebar_state();
            if let Some(tab) = saved
                .workspace_view
                .as_ref()
                .filter(|_| known && !interacted)
                .and_then(WorkspaceView::sidebar_tab)
            {
                self.sidebar.select_left_mode(tab);
            }
        }
        if !interacted {
            self.panels = saved.panels.clone();
            self.panel_widths
                .set(reader_layout::Panel::Notes, saved.widths.notes);
            self.panel_widths
                .set(reader_layout::Panel::Backlinks, saved.widths.backlinks);
        }
        self.project_navigation.layout = saved.project_layout.clone();
        // Reject legacy asynchronous width publication after this newer restore.
        self.panel_widths_revision = self.panel_widths_revision.wrapping_add(1);
        self.sidebar.collapsed = saved.collapsed.clone();
        self.sidebar.properties_collapsed = saved.properties_collapsed;
        self.sidebar.show_hidden = saved.show_hidden;
        self.recent_expanded = saved.recent_expanded;
        self.pane.properties_open = saved.properties_open;
        self.pane.show_hidden_properties = saved.hidden_properties;
        self.ui_state.live_preview = saved.live_preview;
        if saved.source {
            self.ui_state.source_reader_position =
                (saved.note == self.pane.current_rel).then_some(saved.position);
            self.ui_state.source = Some(if saved.note == self.pane.current_rel {
                saved.source_scroll
            } else {
                [0.; 2]
            });
        }
        let restore_workspace = can_restore_workspace && (!explicit || replay);
        saved.tree_focused &= known && restore_workspace;
        self.ui_state.tree = Some(saved.clone());
        if restore_workspace {
            if known {
                self.queue_workspace_restore(&saved, cx);
            } else {
                self.ui_state.now_page = self.queue_vault_start(cx);
            }
        }
        if known && saved.note.is_empty() && !explicit {
            self.show_empty_vault(window, cx);
        }
        if known
            && saved.note == self.pane.current_rel
            && !saved.note.is_empty()
            && (!explicit || replay)
            && !interacted
            && self.pane.queued_open_note.is_none()
        {
            self.queue_split_restore(saved.split.clone());
        }
        if known && saved.note == self.pane.current_rel {
            let visits: Vec<_> = saved
                .history
                .iter()
                .filter(|visit| valid_note(&visit.note))
                .cloned()
                .collect();
            if visits.len() == saved.history.len()
                && visits
                    .get(saved.history_index)
                    .is_some_and(|visit| visit.note == self.pane.current_rel)
            {
                self.pane.navigation.history =
                    visits.iter().map(|visit| visit.note.clone()).collect();
                self.pane.navigation.history_positions =
                    visits.iter().map(|visit| visit.position).collect();
                self.pane.navigation.history_ix = saved.history_index;
            }
            if !saved.note.is_empty() && !saved.source {
                self.cancel_pending_landing();
                self.ui_state.reader_position_pending = !self.restore_place(saved.position, cx);
            }
        }
        cx.notify();
    }

    fn queue_workspace_restore(&mut self, saved: &Layout, cx: &mut Context<Self>) {
        let legacy_now = self.sidebar.legacy_now();
        self.ui_state.now_page = saved
            .workspace_view
            .as_ref()
            .map_or(legacy_now && saved.project.is_none(), |view| {
                view.shows_now(legacy_now)
            });
        if matches!(
            saved.workspace_view,
            Some(WorkspaceView::Files { .. } | WorkspaceView::Now { .. })
        ) {
            return;
        }
        if !reader_features::enabled(reader_features::Feature::Agents, cx) {
            return;
        }
        let target = match &saved.workspace_view {
            Some(WorkspaceView::T3Project { id, origin }) => {
                t3_picker::ensure_t3_picker(self, cx);
                WorkspaceRestore::T3Project {
                    id: id.clone(),
                    origin: origin.clone(),
                }
            }
            Some(WorkspaceView::VaultDashboard { name }) => {
                WorkspaceRestore::Dashboard(name.clone())
            }
            _ => {
                let Some(folder) = saved.project.as_ref().filter(|path| {
                    path.components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                }) else {
                    return;
                };
                WorkspaceRestore::Folder(self.vault_root.join(folder))
            }
        };
        self.ui_state.workspace = Some((target, self.project_navigation.generation));
    }

    fn queue_vault_start(&mut self, cx: &mut Context<Self>) -> bool {
        if self.loading.as_ref().is_some_and(|load| {
            load.opts.landing.is_some()
                || (!load.opts.restore_workspace
                    && (load.opts.note.is_some()
                        || load
                            .opts
                            .open_path
                            .as_ref()
                            .is_some_and(|path| path != &self.vault_root)))
        }) {
            return false;
        }
        if !reader_features::enabled(reader_features::Feature::Agents, cx) {
            return true;
        }
        let root = self.vault_root.clone();
        let generation = self.project_navigation.generation;
        self.ui_state.dashboard_restore_pending = Some(generation);
        cx.spawn(async move |this, cx| {
            let read_root = root.clone();
            let name =
                cx.background_executor()
                    .spawn(async move {
                        okilum_core::vault_descriptor::start_project_dashboard(&read_root)
                    })
                    .await;
            let _ = this.update(cx, |reader, cx| {
                if reader.vault_root != root
                    || reader.ui_state.dashboard_restore_pending != Some(generation)
                {
                    return;
                }
                reader.ui_state.dashboard_restore_pending = None;
                if reader.project_navigation.generation == generation && !reader.ui_state.interacted
                {
                    reader.ui_state.workspace =
                        name.map(|name| (WorkspaceRestore::Dashboard(name), generation));
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    /// Cancel before dispatching a newer user intent, not after its async I/O.
    /// Advancing the project generation makes the old validation callback inert.
    pub(crate) fn cancel_workspace_restore(&mut self) {
        let dashboard = self.ui_state.dashboard_restore_pending.take().is_some();
        let saved = self.ui_state.workspace.take().is_some();
        if dashboard || saved || self.ui_state.restoring_workspace {
            self.ui_state.restoring_workspace = false;
            self.project_navigation.generation = self.project_navigation.generation.wrapping_add(1);
        }
    }

    pub(crate) fn restore_workspace_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui_state.dashboard_restore_pending.is_some()
            || self.ui_state.tree.is_some()
            || self.restoring_source()
        {
            return;
        }
        let Some((target, generation)) = self.ui_state.workspace.take() else {
            return;
        };
        if generation != self.project_navigation.generation
            || self.ui_state.interacted
            || !reader_features::enabled(reader_features::Feature::Agents, cx)
        {
            return;
        }
        match target {
            WorkspaceRestore::Folder(folder) => {
                self.ui_state.restoring_workspace = true;
                self.enter_project_folder(folder, window, cx);
            }
            WorkspaceRestore::Dashboard(name) => {
                t3_picker::start_vault_dashboard(self, name, window, cx);
            }
            WorkspaceRestore::T3Project { id, origin } => {
                if self.project_navigation.t3.workspace_project_available(
                    &id,
                    origin.as_deref(),
                    &self.vault_root,
                ) {
                    t3_picker::enter_t3_project(self, &id, window, cx);
                } else {
                    self.ui_state.workspace =
                        Some((WorkspaceRestore::T3Project { id, origin }, generation));
                }
            }
        }
    }

    pub(crate) fn restore_ui_tree(&mut self) -> bool {
        // Keep expanded unknown folders until complete inventory is published.
        if !self.vault.inventory_scanned {
            return false;
        }
        let Some(saved) = self.ui_state.tree.take() else {
            return false;
        };
        self.tree.restore_expanded(saved.folders, saved.tree_cursor);
        self.tree_revealed = self.selected_file().to_owned();
        self.inbox_ready_root = Some(self.vault_root.clone());
        let offset = if saved.tree_scroll.is_finite() {
            saved.tree_scroll.min(0.)
        } else {
            0.
        };
        let mut scroll = self.tree_scroll.0.borrow_mut();
        // sync_tree may have queued a reveal before the saved layout arrived.
        // That request runs during layout and would overwrite this offset.
        scroll.deferred_scroll_to_item = None;
        scroll.base_handle.set_offset(point(px(0.), px(offset)));
        saved.tree_focused
            && !self.ui_state.interacted
            && saved.note == self.selected_file()
            && self.tree.cursor_index().is_some()
    }

    pub(crate) fn restore_ui_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The selected document is usable before background search validation
        // finishes. The invisible Markdown preview need not finish laying out.
        if self
            .loading
            .as_ref()
            .is_some_and(|load| load.active && !load.published)
        {
            return;
        }
        // A saved editor restores itself below; otherwise the Settings
        // default may open the window's first note in Edit (#2817).
        if std::mem::take(&mut self.ui_state.default_edit_pending) && self.ui_state.source.is_none()
        {
            self.open_note_by_default(false, window, cx);
        }
        let Some(offset) = self.ui_state.source.take() else {
            return;
        };
        if self.pane.editing.is_none()
            && !self.pane.current_rel.is_empty()
            && self.pane.file_preview.is_none()
        {
            self.cancel_pending_landing();
            self.toggle_source(window, cx);
            if self.pane.editing.is_none() {
                if let Some(position) = self.ui_state.source_reader_position.take() {
                    // If draft recovery cannot open, preserve the preview landing
                    // as well as the existing error notice.
                    self.scroll_to_position(position, cx);
                }
            }
            // A fresh Source editor starts at the origin. Keep the frame gate
            // when a restored offset or a deep link still needs to be applied.
            let at_origin = offset == [0.; 2] && self.pending_link_edit.is_none();
            self.ui_state.source_position_pending = self.pane.editing.is_some() && !at_origin;
            if self.pane.editing.is_some() {
                self.ui_state.source_highlight_pending = self.source_highlighting_pending(cx);
            }
            if !at_origin {
                self.restore_source_position(offset, window, cx);
            }
            self.land_restored_source(window, cx);
            if self.ui_state.source_position_pending {
                let reader = cx.entity().downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = reader.update(cx, |reader, cx| {
                        reader.ui_state.source_position_pending = false;
                        cx.notify();
                    });
                });
            }
        }
    }

    /// A window about to restore its editor opens it for a link instead: at
    /// the top, not at the last session's scroll (#1049). False when the
    /// window is not restoring an editor.
    pub(crate) fn retarget_restored_editor(&mut self) -> bool {
        if self.ui_state.source.is_none() {
            return false;
        }
        self.ui_state.source = Some([0.; 2]);
        self.ui_state.source_reader_position = None;
        true
    }

    pub(crate) fn restoring_source(&self) -> bool {
        self.ui_state.source.is_some()
            || self.ui_state.source_position_pending
            || (self.pane.editing.is_some() && self.ui_state.source_highlight_pending)
    }

    pub(crate) fn restoring_reader(&self) -> bool {
        self.ui_state.reader_position_pending && self.pane.navigation.pending_landing.is_some()
    }

    pub(crate) fn record_ui_state(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.pane.navigation.pending_landing.is_none() {
            self.ui_state.reader_position_pending = false;
        }
        if self.ui_state.dashboard_restore_pending.is_some()
            || self.ui_state.workspace.is_some()
            || self.ui_state.restoring_workspace
            || !self.ui_state.ready
            || self.ui_state.root != self.vault_root
        {
            return;
        }
        // A background sibling must not replace the active window's viewport
        // when both show the same vault (including during quit).
        if !active && {
            let me = cx.entity_id();
            cx.try_global::<Readers>().is_some_and(|store| {
                store.readers.iter().any(|other| {
                    other.entity_id() != me
                        && other.upgrade().is_some()
                        && store.active_roots.get(&other.entity_id()) == Some(&self.vault_root)
                })
            })
        } {
            self.set_ui_active(false, cx);
            return;
        }
        if self.pane.editing.is_none() && self.ui_state.source.is_none() {
            self.ui_state.source_reader_position = None;
        }
        let pending = self.ui_state.tree.as_ref();
        let position = self
            .ui_state
            .source_reader_position
            .unwrap_or_else(|| self.retained_document_position(cx));
        let history = self
            .pane
            .navigation
            .history
            .iter()
            .enumerate()
            .map(|(index, note)| Visit {
                note: note.clone(),
                position: if index == self.pane.navigation.history_ix {
                    position
                } else {
                    let saved = self.pane.navigation.history_positions.get(index);
                    saved.copied().unwrap_or_default()
                },
            })
            .collect();
        let offset = self
            .source_scroll_offset(cx)
            .map(|p| [p.x.into(), p.y.into()])
            .or(self.ui_state.source)
            .unwrap_or([0.; 2]);
        let world = self.project_navigation.saved.as_ref();
        let tree = world.map_or(&self.tree, |saved| &saved.tree);
        let project = self
            .project_navigation
            .active
            .as_ref()
            .filter(|_| self.project_navigation.t3.active_id.is_none())
            .and_then(|project| project.folder.strip_prefix(&self.vault_root).ok())
            .map(Path::to_path_buf);
        let workspace_view = if self.single_file || project.is_some() {
            None
        } else if self.project_navigation.dashboard_visible {
            self.project_navigation.active.as_ref().and_then(|project| {
                self.project_navigation
                    .t3
                    .active_workspace_view(&project.name)
            })
        } else {
            Some(WorkspaceView::reader(
                self.ui_state.now_page,
                self.sidebar.tab_to_save(),
            ))
        };
        let saved = Layout {
            project,
            workspace_view,
            panels: world.map_or_else(
                || self.panels.preferences(),
                |saved| saved.panels.preferences(),
            ),
            widths: world.map_or_else(|| self.panel_widths.clone(), |saved| saved.widths.clone()),
            project_layout: if self.project_navigation.active.is_some() {
                Some(reader_layout::ViewLayout::capture(
                    &self.panels,
                    &self.panel_widths,
                ))
            } else {
                self.project_navigation.layout.clone()
            },
            collapsed: self.sidebar.collapsed.clone(),
            properties_collapsed: self.sidebar.properties_collapsed,
            show_hidden: self.sidebar.show_hidden,
            folders: pending
                .map(|state| state.folders.clone())
                .unwrap_or_else(|| tree.expanded_paths().clone()),
            tree_cursor: pending
                .and_then(|state| state.tree_cursor.clone())
                .or_else(|| tree.cursor.clone()),
            tree_focused: pending.map_or(self.ui_state.tree_focused, |state| state.tree_focused),
            tree_scroll: pending.map(|state| state.tree_scroll).unwrap_or_else(|| {
                world.map_or_else(
                    || self.tree_scroll.0.borrow().base_handle.offset().y.into(),
                    |saved| saved.tree_offset.y.into(),
                )
            }),
            recent_expanded: self.recent_expanded,
            properties_open: self.pane.properties_open,
            hidden_properties: self.pane.show_hidden_properties,
            note: self.selected_file().to_owned(),
            history,
            history_index: self.pane.navigation.history_ix,
            position,
            // An automatic Edit is the Settings default, not this session's
            // choice: relaunch applies the setting again, never as a choice
            // that would carry to text, data or code files (#2817).
            source: (self.pane.editing.is_some() && !self.ui_state.auto_edit)
                || self.ui_state.source.is_some(),
            live_preview: if self.pane.editing.is_some() {
                self.source_live_preview()
            } else {
                self.ui_state.live_preview
            },
            source_scroll: offset,
            split: self.recorded_split(cx),
        };
        if self.ui_state.last.as_ref() != Some(&saved) || (active && !self.ui_state.active) {
            self.ui_state.last = Some(saved.clone());
            record(&self.vault_root, saved, active && !self.scratch_storage, cx);
        }
        self.set_ui_active(active, cx);
    }

    fn set_ui_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.ui_state.active = active;
        let id = cx.entity_id();
        let root = self.vault_root.clone();
        let roots = &mut cx.default_global::<Readers>().active_roots;
        if active {
            roots.insert(id, root);
        } else {
            roots.remove(&id);
        }
    }
}

impl Session {
    pub(crate) fn was_active(&self) -> bool {
        self.active
    }
}
pub(crate) fn capture_next_frame(reader: WeakEntity<Reader>, window: &Window) {
    window.on_next_frame(move |window, cx| {
        let _ = reader.update(cx, |reader, cx| {
            reader.record_ui_state(window.is_window_active(), cx)
        });
    });
}
pub(crate) fn capture_scroll(reader: WeakEntity<Reader>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            let reader = reader.clone();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase.capture() {
                    let _ = reader.update(cx, |reader, cx| {
                        let now = cx.background_executor().now();
                        let pane = &mut reader.pane;
                        if pane.navigation.scrolling.left_over(event, now)
                            && pane.query_navigation.note_shown()
                        {
                            pane.query_navigation.excuse(&pane.content, cx);
                        }
                    });
                    if installed(cx) {
                        capture_next_frame(reader.clone(), window);
                    }
                }
            });
        },
    )
    .absolute()
    .size_full()
}

#[cfg(all(feature = "reader-test-support", not(test)))]
mod fixture;
