//! Reopening a vault restores its split layout (#3522): the inactive pane's
//! note, navigation, scroll and mode, the active side and the divider. The
//! active pane is restored by the ordinary per-vault UI state first; only
//! then does the other note open beside it, so its own restore (editor,
//! draft recovery, landing) never runs on the wrong surface.
use super::*;
use reader_ui_state::{Position, SplitLayout, Visit, SPLIT_LAYOUT_VERSION};

/// Where a split restore is. Each stage waits for the one before it to settle
/// and gives up as soon as the window no longer looks the way it left it.
#[derive(Debug)]
pub(crate) enum SplitRestore {
    /// The active pane is still restoring its own note, mode or position.
    Waiting(SplitLayout),
    /// The other note is opening in `pane`, active for now; `first` is the
    /// pane that was active when the vault was closed.
    Opening {
        saved: SplitLayout,
        pane: PaneId,
        first: PaneId,
    },
    /// `pane` is landing at its saved position.
    Landing {
        saved: SplitLayout,
        pane: PaneId,
        first: PaneId,
    },
}

impl SplitRestore {
    fn saved(&self) -> &SplitLayout {
        match self {
            Self::Waiting(saved) | Self::Opening { saved, .. } | Self::Landing { saved, .. } => {
                saved
            }
        }
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn stage_label(&self) -> &'static str {
        match self {
            Self::Waiting(_) => "waiting",
            Self::Opening { .. } => "opening",
            Self::Landing { .. } => "landing",
        }
    }
}

/// A saved split this build can restore: the current version, a vault note
/// path and a file that still exists. Anything else restores one pane.
fn restorable(saved: &SplitLayout, root: &Path) -> bool {
    saved.version == SPLIT_LAYOUT_VERSION
        && !saved.note.is_empty()
        && reader_ui_state::valid_note(&saved.note)
        && root.join(&saved.note).is_file()
}

fn visits(navigation: &reader_navigation::State, position: Position) -> Vec<Visit> {
    navigation
        .history
        .iter()
        .enumerate()
        .map(|(index, note)| Visit {
            note: note.clone(),
            position: if index == navigation.history_ix {
                position
            } else {
                let saved = navigation.history_positions.get(index);
                saved.copied().unwrap_or_default()
            },
        })
        .collect()
}

impl Reader {
    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn split_restore_stage(&self) -> Option<&'static str> {
        self.ui_state
            .split_restore
            .as_ref()
            .map(SplitRestore::stage_label)
    }

    /// Called from `restore_ui_state` for the active pane's saved note.
    pub(crate) fn queue_split_restore(&mut self, saved: Option<SplitLayout>) {
        self.ui_state.split_restore = saved
            .filter(|_| self.split.is_none())
            .map(SplitRestore::Waiting);
    }

    /// What `record_ui_state` saves for the second pane. A restore still in
    /// progress keeps the saved record, so an early write cannot lose it.
    pub(crate) fn recorded_split(&self, cx: &App) -> Option<SplitLayout> {
        if let Some(pending) = &self.ui_state.split_restore {
            return Some(pending.saved().clone());
        }
        let split = self.split.as_ref()?;
        let other = &split.other;
        let note = other
            .file_preview
            .as_ref()
            .map(|preview| preview.rel.clone())
            .unwrap_or_else(|| other.current_rel.clone());
        if note.is_empty() || other.built_in_document {
            return None;
        }
        let position = other
            .navigation
            .pending_landing
            .unwrap_or_else(|| other.place(cx));
        Some(SplitLayout {
            version: SPLIT_LAYOUT_VERSION,
            note,
            history: visits(&other.navigation, position),
            history_index: other.navigation.history_ix,
            position,
            source: other.editing.is_some(),
            active_left: split.active_left,
            left_ratio: split.left_ratio,
        })
    }

    /// Advances a queued split restore by at most one stage; called every frame.
    pub(crate) fn restore_ui_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stage) = self.ui_state.split_restore.take() else {
            return;
        };
        match stage {
            SplitRestore::Waiting(saved) => {
                if self.split.is_some() {
                    return;
                }
                let settled = self.document_ready()
                    && !self.pane.current_rel.is_empty()
                    && !self.restoring_source()
                    && !self.restoring_reader()
                    && self.pane.navigation.pending_landing.is_none()
                    && self.pane.pending_open_document.is_none()
                    && self.ui_state.workspace.is_none()
                    && !self.ui_state.restoring_workspace;
                if !settled {
                    self.ui_state.split_restore = Some(SplitRestore::Waiting(saved));
                    return;
                }
                if !restorable(&saved, &self.vault_root) {
                    // A missing or unknown second note leaves the active one alone.
                    return;
                }
                let first = self.pane.id();
                self.open_beside(&saved.note, None, window, cx);
                let Some(split) = self.split.as_mut() else {
                    return;
                };
                // `active_left` describes the pane now active: the new one.
                split.active_left = !saved.active_left;
                if saved.left_ratio.is_finite() {
                    split.left_ratio = saved.left_ratio.clamp(0., 1.);
                }
                let pane = self.pane.id();
                self.ui_state.split_restore = Some(SplitRestore::Opening { saved, pane, first });
                cx.notify();
            }
            SplitRestore::Opening { saved, pane, first } => {
                if !self.restoring_split_pane(pane, first) {
                    if self.split.is_some() && self.selected_file() != saved.note {
                        self.ui_state.split_restore =
                            Some(SplitRestore::Opening { saved, pane, first });
                        return;
                    }
                    self.refocus_saved_active_pane(&saved, first, window, cx);
                    cx.notify();
                    return;
                }
                let opened = self.selected_file() == saved.note
                    && self.pane.pending_open_document.is_none()
                    && (self.pane.file_preview.is_some() || self.document_ready());
                if !opened {
                    self.ui_state.split_restore =
                        Some(SplitRestore::Opening { saved, pane, first });
                    return;
                }
                if self.pane.file_preview.is_none() {
                    self.restore_split_navigation(&saved, cx);
                }
                self.ui_state.split_restore = Some(SplitRestore::Landing { saved, pane, first });
                cx.notify();
            }
            SplitRestore::Landing { saved, pane, first } => {
                if !self.restoring_split_pane(pane, first) {
                    if self.split.is_some() && self.selected_file() != saved.note {
                        self.ui_state.split_restore =
                            Some(SplitRestore::Landing { saved, pane, first });
                        return;
                    }
                    self.refocus_saved_active_pane(&saved, first, window, cx);
                    cx.notify();
                    return;
                }
                // The 50 ms landing poll is independent of painting (#49). During
                // split restore the second note is open but not focused yet, so
                // nudge landing on each frame before returning focus (#4486).
                self.poll_pending_landing(cx);
                if self.pane.navigation.pending_landing.is_some() {
                    self.ui_state.split_restore =
                        Some(SplitRestore::Landing { saved, pane, first });
                    return;
                }
                self.refocus_saved_active_pane(&saved, first, window, cx);
                if saved.source {
                    // The editor and its draft recovery open with the pane, as
                    // when the person focuses it and chooses Edit.
                    if let Some(split) = self.split.as_mut().filter(|s| s.other.id == pane) {
                        split.other.deferred.push(Box::new(|this, window, cx| {
                            if this.pane.editing.is_none() && this.pane.file_preview.is_none() {
                                this.toggle_source(window, cx);
                            }
                        }));
                    }
                }
                cx.notify();
            }
        }
    }

    /// The split being restored is still the one this restore made.
    fn restoring_split_pane(&self, pane: PaneId, first: PaneId) -> bool {
        self.split
            .as_ref()
            .is_some_and(|split| split.other.id == first)
            && self.pane.id() == pane
    }

    /// The saved active pane after the second note has opened beside it.
    fn refocus_saved_active_pane(
        &mut self,
        saved: &SplitLayout,
        first: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.split.is_some() && self.selected_file() == saved.note {
            // The second note is active while landing; swap without pane-id
            // checks so a stale ticket cannot skip returning focus (#4486).
            self.swap_panes();
            self.pane_activated(window, cx);
        } else {
            self.focus_pane(first, window, cx);
        }
    }

    /// The other pane's history and scroll, as `restore_ui_state` does for
    /// the active pane: history only when it still ends at this note.
    fn restore_split_navigation(&mut self, saved: &SplitLayout, cx: &mut Context<Self>) {
        let visits: Vec<_> = saved
            .history
            .iter()
            .filter(|visit| reader_ui_state::valid_note(&visit.note))
            .cloned()
            .collect();
        if visits.len() == saved.history.len()
            && visits
                .get(saved.history_index)
                .is_some_and(|visit| visit.note == self.pane.current_rel)
        {
            self.pane.navigation.history = visits.iter().map(|visit| visit.note.clone()).collect();
            self.pane.navigation.history_positions =
                visits.iter().map(|visit| visit.position).collect();
            self.pane.navigation.history_ix = saved.history_index;
        }
        self.cancel_pending_landing();
        self.restore_place(saved.position, cx);
    }
}
