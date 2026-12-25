//! In-place agent edit proposal diff with Accept / Reject in the Reader (#3963).
//!
//! Reads pending proposals for the active note from `okilum_core::agent_write::AgentWriteStore`.
//! - Accept checks the active editor/disk revision, saves through Okilum's safe atomic path
//!   (`okilum-safe-write` + `okilum-write-authority`), reloads the note, and surfaces conflict UI
//!   without overwriting when the note changed since the proposal was created. It names the
//!   version on screen: a proposal that moved meanwhile is shown again instead of written.
//! - The diff and the right to accept it come from the same bytes of the note. While the note is not
//!   the version the edit was made for, or cannot be shown, there is no Accept.
//! - Reject marks the proposal rejected without touching the note.

use super::*;
use okilum_core::agent_write::{
    editor_buffer_matches_revision, AgentWriteErrorCode, AgentWriteStore, ShownProposal,
};
use okilum_shell_project::reader_agent_proposals::Action;
pub(super) use okilum_shell_project::reader_agent_proposals::State;

impl Reader {
    fn agent_write_store(&self, cx: &App) -> Option<AgentWriteStore> {
        if self.single_file || self.read_only || self.pane.outside_link {
            return None;
        }
        let state_dir = self
            .session_directory
            .clone()
            .or_else(|| reader_ui_state::state_directory(cx).ok());
        AgentWriteStore::open(&self.vault_root, state_dir.as_deref()).ok()
    }

    /// Refresh pending proposals for the currently open note if the proposals dir or active note changed.
    pub(super) fn refresh_agent_proposals(&mut self, cx: &mut Context<Self>) {
        let rel = self.pane.current_rel.clone();
        if rel.is_empty() {
            if !self.agent_proposals.pending.is_empty() || self.agent_proposals.notice.is_some() {
                self.agent_proposals = State::default();
                cx.notify();
            }
            return;
        }
        let Some(store) = self.agent_write_store(cx) else {
            return;
        };
        if self.agent_proposals.refresh(&store, &rel) {
            cx.notify();
        }
    }

    pub(super) fn accept_agent_proposal(
        &mut self,
        shown: ShownProposal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.agent_write_store(cx) else {
            return;
        };
        let Some(proposal) = self
            .agent_proposals
            .pending
            .iter()
            .find(|p| p.proposal_id == shown.proposal_id())
            .cloned()
        else {
            return;
        };

        // If the note is open in Edit mode with unsaved changes, compare the live editor buffer
        // in the same exact byte representation as disk (preserving CRLF / UTF-8 BOM) so we never
        // overwrite unsaved user edits and never falsely conflict on encoding normalization.
        // Do not permanently mark the proposal `Conflict` for an unsaved editor-side mismatch.
        if let Some(editing) = &self.pane.editing {
            if editing.is_dirty(cx) {
                let live_text = editing.input().read(cx).value().to_string();
                let disk_bytes = store
                    .read_exact_bytes_optional(&proposal.path)
                    .ok()
                    .flatten();
                if !editor_buffer_matches_revision(
                    disk_bytes.as_deref(),
                    &live_text,
                    proposal.expected_revision.as_deref(),
                ) {
                    self.agent_proposals.notice = Some(
                        "Conflict: the note has unsaved edits since this proposal was created. Your version was kept."
                            .into(),
                    );
                    self.link_notice = self.agent_proposals.notice.clone().map(Into::into);
                    cx.notify();
                    return;
                }
            }
        }

        match store.accept_proposal(&shown) {
            Ok(_result) => {
                self.agent_proposals.notice = None;
                self.agent_proposals.invalidate();
                let rel = proposal.path.clone();
                self.refresh_agent_proposals(cx);
                self.open_note(&rel, None, window, cx);
            }
            Err(err) if err.code == AgentWriteErrorCode::Conflict => {
                self.agent_proposals.notice = Some(
                    "Conflict: the note changed since this proposal was created. Your version was kept."
                        .into(),
                );
                self.link_notice = self.agent_proposals.notice.clone().map(Into::into);
                self.agent_proposals.invalidate();
                self.refresh_agent_proposals(cx);
            }
            Err(err) if err.code == AgentWriteErrorCode::ProposalChanged => {
                self.agent_proposals.notice = Some(
                    "The note changed, so this diff was updated. Check it, then accept again."
                        .into(),
                );
                self.agent_proposals.invalidate();
                self.refresh_agent_proposals(cx);
            }
            Err(err) => {
                self.agent_proposals.notice =
                    Some(format!("Could not accept proposal: {}", err.message));
                self.link_notice = self.agent_proposals.notice.clone().map(Into::into);
                cx.notify();
            }
        }
    }

    pub(super) fn reject_agent_proposal(&mut self, proposal_id: String, cx: &mut Context<Self>) {
        let Some(store) = self.agent_write_store(cx) else {
            return;
        };
        match store.reject_proposal(&proposal_id) {
            Ok(_) => {
                self.agent_proposals.notice = None;
                self.agent_proposals.invalidate();
                self.refresh_agent_proposals(cx);
            }
            Err(err) => {
                self.agent_proposals.notice =
                    Some(format!("Could not reject proposal: {}", err.message));
                cx.notify();
            }
        }
    }

    pub(super) fn render_agent_proposal_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let reader = cx.weak_entity();
        let act = move |action, window: &mut Window, cx: &mut App| {
            let _ = reader.update(cx, |this, cx| match action {
                Action::Accept(shown) => this.accept_agent_proposal(shown, window, cx),
                Action::Reject(id) => this.reject_agent_proposal(id, cx),
                Action::CheckAgain => {
                    this.agent_proposals.invalidate();
                    this.refresh_agent_proposals(cx);
                }
                Action::Dismiss => {
                    this.agent_proposals.notice = None;
                    cx.notify();
                }
            });
        };
        self.agent_proposals.banner(act, cx)
    }
}

/// Entry points for `tests/reader.rs` (`reader_agent_proposals`).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    pub struct ProposalReader(Entity<Reader>);

    impl ProposalReader {
        /// Opens `note` of `vault`, with the state and the index in `scratch`.
        pub fn open<'a>(
            vault: PathBuf,
            note: PathBuf,
            scratch: &Path,
            cx: &'a mut TestAppContext,
        ) -> (Self, &'a mut VisualTestContext) {
            cx.update(reader_features::test_init);
            let opts = Opts {
                vault: Some(vault),
                open_path: Some(note),
                index_dir: Some(scratch.join("index")),
                session_directory: Some(scratch.join("state")),
                ..Default::default()
            };
            let mut reader = None;
            let (_, visual) = cx.add_window_view(|window, cx| {
                let view = cx.new(|cx| Reader::new(opts, window, cx));
                reader = Some(view.clone());
                Root::new(view, window, cx)
            });
            visual.run_until_parked();
            (Self(reader.expect("Reader view was created")), visual)
        }

        pub fn state<R>(&self, cx: &mut App, read: impl FnOnce(&State) -> R) -> R {
            self.0.update(cx, |reader, cx| {
                reader.refresh_agent_proposals(cx);
                read(&reader.agent_proposals)
            })
        }

        /// Accepts `shown`, then reads the banner without asking for a refresh.
        pub fn accept<R>(
            &self,
            shown: ShownProposal,
            window: &mut Window,
            cx: &mut App,
            read: impl FnOnce(&State) -> R,
        ) -> R {
            self.0.update(cx, |reader, cx| {
                reader.accept_agent_proposal(shown, window, cx);
                read(&reader.agent_proposals)
            })
        }
    }
}
