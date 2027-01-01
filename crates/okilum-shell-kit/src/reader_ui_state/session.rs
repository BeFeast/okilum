use super::{Layout, Position, WorkspaceView};
use std::path::{Component, Path, PathBuf};

/// Per-window state. The app supplies its own split restore state and applies
/// the model's decisions to the window, editor and durable store.
pub struct Session<Split> {
    root: PathBuf,
    pub workspace: Option<(WorkspaceRestore, u64)>,
    pub restoring_workspace: bool,
    pub now_page: bool,
    last: Option<Layout>,
    active: bool,
    pub tree: Option<Layout>,
    pub tree_focused: bool,
    pub source: Option<[f32; 2]>,
    pub live_preview: bool,
    /// This window keeps its chosen editing mode across Markdown file choices.
    /// Session restoration still uses the existing saved source/LP fields.
    pub source_mode: bool,
    /// The note on which the person explicitly chose Read: the Settings
    /// default that opens notes in Edit (#2817) does not reopen it until
    /// another note is opened.
    pub read_chosen: Option<String>,
    /// The open editor came from that Settings default, not from a choice:
    /// it owns nothing until the first edit and is never saved as the
    /// session's editing mode (#2817).
    pub auto_edit: bool,
    /// `toggle_source` is opening an automatic editor.
    pub opening_by_default: bool,
    /// The automatic editor was refused for a reason the person should see
    /// (another window edits the note, or it has an unsaved draft).
    pub default_edit_notice: bool,
    default_edit_pending: bool,
    pub source_position_pending: bool,
    pub source_reader_position: Option<Position>,
    pub source_highlight_pending: bool,
    pub reader_position_pending: bool,
    /// The saved second pane, reopened once the active pane is restored (#3522).
    pub split_restore: Option<Split>,
    pub dashboard_restore_pending: Option<u64>,
    pub ready: bool,
    pub interacted: bool,
}

impl<Split> Default for Session<Split> {
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            workspace: None,
            restoring_workspace: false,
            now_page: false,
            last: None,
            active: false,
            tree: None,
            tree_focused: false,
            source: None,
            live_preview: false,
            source_mode: false,
            read_chosen: None,
            auto_edit: false,
            opening_by_default: false,
            default_edit_notice: false,
            default_edit_pending: false,
            source_position_pending: false,
            source_reader_position: None,
            source_highlight_pending: false,
            reader_position_pending: false,
            split_restore: None,
            dashboard_restore_pending: None,
            ready: false,
            interacted: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum WorkspaceRestore {
    Folder(PathBuf),
    Dashboard(String),
    T3Project { id: String, origin: Option<String> },
}

impl<Split> Session<Split> {
    /// Starts a session only for a newly published root, returning whether
    /// the person interacted before the saved layout became available.
    pub fn begin_restore(&mut self, root: &Path) -> Option<bool> {
        if self.root == root {
            return None;
        }
        let interacted = self.interacted;
        *self = Self {
            root: root.to_owned(),
            ready: true,
            default_edit_pending: true,
            ..Self::default()
        };
        Some(interacted)
    }

    pub fn restore_source_layout(&mut self, saved: &Layout, current_note: &str) {
        self.live_preview = saved.live_preview;
        if saved.source {
            let same_note = saved.note == current_note;
            self.source_reader_position = same_note.then_some(saved.position);
            self.source = Some(if same_note {
                saved.source_scroll
            } else {
                [0.; 2]
            });
        }
    }

    pub fn take_default_edit(&mut self) -> bool {
        std::mem::take(&mut self.default_edit_pending) && self.source.is_none()
    }

    pub fn retarget_restored_editor(&mut self) -> bool {
        if self.source.is_none() {
            return false;
        }
        self.source = Some([0.; 2]);
        self.source_reader_position = None;
        true
    }

    pub fn restoring_source(&self, editing: bool) -> bool {
        self.source.is_some()
            || self.source_position_pending
            || (editing && self.source_highlight_pending)
    }

    pub fn restoring_reader(&self, has_landing: bool) -> bool {
        self.reader_position_pending && has_landing
    }

    pub fn source_to_save(&self, editing: bool) -> bool {
        (editing && !self.auto_edit) || self.source.is_some()
    }

    pub fn workspace_from_layout(
        &mut self,
        saved: &Layout,
        legacy_now: bool,
        agents: bool,
    ) -> Option<WorkspaceRestore> {
        self.now_page = saved
            .workspace_view
            .as_ref()
            .map_or(legacy_now && saved.project.is_none(), |view| {
                view.shows_now(legacy_now)
            });
        if !agents {
            return None;
        }
        let target = match &saved.workspace_view {
            Some(WorkspaceView::Files { .. } | WorkspaceView::Now { .. }) => return None,
            Some(WorkspaceView::T3Project { id, origin }) => WorkspaceRestore::T3Project {
                id: id.clone(),
                origin: origin.clone(),
            },
            Some(WorkspaceView::VaultDashboard { name }) => {
                WorkspaceRestore::Dashboard(name.clone())
            }
            _ => {
                let folder = saved.project.as_ref().filter(|path| {
                    path.components()
                        .all(|part| matches!(part, Component::Normal(_)))
                })?;
                WorkspaceRestore::Folder(self.root.join(folder))
            }
        };
        Some(target)
    }

    pub fn complete_dashboard_restore(
        &mut self,
        generation: u64,
        current_generation: u64,
        name: Option<String>,
    ) -> bool {
        if self.dashboard_restore_pending != Some(generation) {
            return false;
        }
        self.dashboard_restore_pending = None;
        if current_generation == generation && !self.interacted {
            self.workspace = name.map(|name| (WorkspaceRestore::Dashboard(name), generation));
        }
        true
    }

    /// Cancel before dispatching a newer intent, making old callbacks inert.
    pub fn cancel_workspace_restore(&mut self, generation: &mut u64) {
        let dashboard = self.dashboard_restore_pending.take().is_some();
        let saved = self.workspace.take().is_some();
        if dashboard || saved || self.restoring_workspace {
            self.restoring_workspace = false;
            *generation = generation.wrapping_add(1);
        }
    }

    pub fn take_workspace_restore(
        &mut self,
        editing: bool,
        generation: u64,
        agents: bool,
    ) -> Option<(WorkspaceRestore, u64)> {
        if self.dashboard_restore_pending.is_some()
            || self.tree.is_some()
            || self.restoring_source(editing)
        {
            return None;
        }
        self.workspace.take().filter(|(_, saved_generation)| {
            *saved_generation == generation && !self.interacted && agents
        })
    }

    pub fn can_record(&mut self, root: &Path, has_landing: bool) -> bool {
        if !has_landing {
            self.reader_position_pending = false;
        }
        self.dashboard_restore_pending.is_none()
            && self.workspace.is_none()
            && !self.restoring_workspace
            && self.ready
            && self.root == root
    }

    pub fn remember_layout(&mut self, saved: &Layout, active: bool) -> bool {
        if self.last.as_ref() == Some(saved) && (!active || self.active) {
            return false;
        }
        self.last = Some(saved.clone());
        true
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    pub fn was_active(&self) -> bool {
        self.active
    }
}

pub fn tree_scroll_offset(offset: f32) -> f32 {
    if offset.is_finite() {
        offset.min(0.)
    } else {
        0.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_restore_carries_positions_only_for_the_saved_note() {
        let mut session = Session::<()>::default();
        let saved = Layout {
            note: "saved.md".into(),
            source: true,
            source_scroll: [0., -240.],
            position: Position {
                item: 3,
                ..Position::default()
            },
            ..Layout::default()
        };
        let root = Path::new("vault");
        session.interacted = true;
        assert_eq!(session.begin_restore(root), Some(true));
        assert_eq!(session.begin_restore(root), None);
        session.restore_source_layout(&saved, &saved.note);
        assert_eq!(session.source, Some(saved.source_scroll));
        assert_eq!(session.source_reader_position, Some(saved.position));
        assert!(!session.take_default_edit());
        assert!(session.retarget_restored_editor());
        assert_eq!(session.source, Some([0.; 2]));
        assert_eq!(session.source_reader_position, None);

        session.restore_source_layout(&saved, "other.md");
        assert_eq!(session.source, Some([0.; 2]));
        assert_eq!(session.source_reader_position, None);
    }

    #[test]
    fn workspace_restore_prefers_the_explicit_view_over_the_legacy_folder() {
        let mut session = Session::<()>::default();
        let root = Path::new("vault");
        session.begin_restore(root);
        let mut saved = Layout {
            project: Some("projects/alpha".into()),
            ..Layout::default()
        };
        assert_eq!(
            session.workspace_from_layout(&saved, true, true),
            Some(WorkspaceRestore::Folder(root.join("projects/alpha")))
        );
        assert!(!session.now_page);
        saved.project = Some("../outside".into());
        assert_eq!(session.workspace_from_layout(&saved, true, true), None);
        saved.workspace_view = Some(WorkspaceView::Now { sidebar_tab: None });
        assert_eq!(session.workspace_from_layout(&saved, false, true), None);
        assert!(session.now_page);
    }

    #[test]
    fn cancelling_workspace_restore_invalidates_pending_callbacks() {
        let mut session = Session::<()>::default();
        let mut generation = 7;
        session.dashboard_restore_pending = Some(generation);
        assert!(!session.complete_dashboard_restore(6, generation, Some("old".into())));
        assert_eq!(session.dashboard_restore_pending, Some(7));
        session.cancel_workspace_restore(&mut generation);
        assert_eq!(generation, 8);
        assert!(!session.complete_dashboard_restore(7, generation, Some("old".into())));
        assert!(session.workspace.is_none());
        session.cancel_workspace_restore(&mut generation);
        assert_eq!(generation, 8);
    }

    #[test]
    fn remembering_an_unchanged_layout_still_records_newly_active_windows() {
        let mut session = Session::<()>::default();
        let saved = Layout::default();
        assert!(session.remember_layout(&saved, false));
        assert!(!session.remember_layout(&saved, false));
        assert!(session.remember_layout(&saved, true));
        session.set_active(true);
        assert!(!session.remember_layout(&saved, true));
    }
}
