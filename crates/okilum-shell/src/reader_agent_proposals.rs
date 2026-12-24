//! In-place agent edit proposal diff with Accept / Reject in the Reader (#3963).
//!
//! Reads pending proposals for the active note from `okilum_core::agent_write::AgentWriteStore`.
//! - Accept checks the active editor/disk revision, saves through Okilum's safe atomic path
//!   (`okilum-safe-write` + `okilum-write-authority`), reloads the note, and surfaces conflict UI
//!   without overwriting when the note changed since the proposal was created. It names the
//!   version on screen: a proposal that moved meanwhile is shown again instead of written.
//! - Reject marks the proposal rejected without touching the note.

use super::*;
use okilum_core::agent_write::{
    compute_line_diff, editor_buffer_matches_revision, AgentProposal, AgentWriteErrorCode,
    AgentWriteStore, DiffLine, ShownProposal,
};

#[derive(Default)]
pub(super) struct State {
    fingerprint: Vec<(String, u64, u128)>,
    note_rel: String,
    pub(super) pending: Vec<AgentProposal>,
    current_text: String,
    notice: Option<String>,
}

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
        let fp = store.proposals_fingerprint();
        if fp == self.agent_proposals.fingerprint && rel == self.agent_proposals.note_rel {
            return;
        }
        let pending = store.pending_proposals_for_path(&rel).unwrap_or_default();
        let current_text = if pending.is_empty() {
            String::new()
        } else {
            store
                .read_exact_bytes_optional(&rel)
                .ok()
                .flatten()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default()
        };
        if rel != self.agent_proposals.note_rel {
            self.agent_proposals.notice = None;
        }
        self.agent_proposals.fingerprint = fp;
        self.agent_proposals.note_rel = rel;
        self.agent_proposals.pending = pending;
        self.agent_proposals.current_text = current_text;
        cx.notify();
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
            .find(|p| p.proposal_id == shown.proposal_id)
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
                    shown.expected_revision.as_deref(),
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
                self.agent_proposals.fingerprint.clear();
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
                self.agent_proposals.fingerprint.clear();
                self.refresh_agent_proposals(cx);
            }
            Err(err) if err.code == AgentWriteErrorCode::ProposalChanged => {
                self.agent_proposals.notice = Some(
                    "The note changed, so this diff was updated. Check it, then accept again."
                        .into(),
                );
                self.agent_proposals.fingerprint.clear();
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
                self.agent_proposals.fingerprint.clear();
                self.refresh_agent_proposals(cx);
            }
            Err(err) => {
                self.agent_proposals.notice =
                    Some(format!("Could not reject proposal: {}", err.message));
                cx.notify();
            }
        }
    }

    #[inline(never)]
    pub(super) fn render_agent_proposal_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = brand::palette(cx);
        if self.agent_proposals.pending.is_empty() {
            return self.agent_proposals.notice.as_ref().map(|notice| {
                h_flex()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(p.surface)
                    .border_b_1()
                    .border_color(p.border)
                    .debug_selector(|| "agent-proposal-conflict-banner".into())
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(notice.clone()),
                    )
                    .child(
                        Button::new("agent-proposal-dismiss-notice")
                            .small()
                            .ghost()
                            .label("Dismiss")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.agent_proposals.notice = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            });
        }

        let proposal = self.agent_proposals.pending.first()?;
        let total = self.agent_proposals.pending.len();
        let shown = proposal.shown();
        let proposal_id_reject = proposal.proposal_id.clone();
        let proposed_text = proposal
            .proposed_text()
            .unwrap_or_else(|| "<binary content>".to_owned());
        let diff_lines = compute_line_diff(&self.agent_proposals.current_text, &proposed_text);
        let max_preview_lines = 12usize;
        let truncated = diff_lines.len() > max_preview_lines;
        let title = if total > 1 {
            format!("Proposed edit (1 of {total})")
        } else {
            "Proposed edit".to_owned()
        };
        let rationale = proposal.rationale.clone();
        let sources_line = (!proposal.sources.is_empty())
            .then(|| format!("Sources: {}", proposal.sources.join(", ")));

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when(!rationale.is_empty(), |col| {
                        col.child(div().text_sm().text_color(p.text_muted).child(rationale))
                    })
                    .when_some(sources_line, |col, sources| {
                        col.child(div().text_xs().text_color(p.text_muted).child(sources))
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("agent-proposal-accept")
                            .debug_selector(|| "agent-proposal-accept".into())
                            .small()
                            .outline()
                            .label("Accept")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.accept_agent_proposal(shown.clone(), window, cx);
                            })),
                    )
                    .child(
                        Button::new("agent-proposal-reject")
                            .debug_selector(|| "agent-proposal-reject".into())
                            .small()
                            .outline()
                            .label("Reject")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reject_agent_proposal(proposal_id_reject.clone(), cx);
                            })),
                    ),
            );

        let diff_box = v_flex()
            .w_full()
            .p_2()
            .gap_0p5()
            .rounded(px(6.))
            .border_1()
            .border_color(p.border)
            .bg(p.canvas)
            .font_family(cx.theme().mono_font_family.clone())
            .text_sm()
            .children(diff_lines.into_iter().take(max_preview_lines).map(|line| {
                match line {
                    DiffLine::Removed(text) => div()
                        .px_1()
                        .text_color(cx.theme().danger)
                        .child(format!("- {text}")),
                    DiffLine::Added(text) => div()
                        .px_1()
                        .text_color(cx.theme().success)
                        .child(format!("+ {text}")),
                    DiffLine::Context(text) => div()
                        .px_1()
                        .text_color(p.text_muted)
                        .child(format!("  {text}")),
                }
            }))
            .when(truncated, |col| {
                col.child(
                    div()
                        .px_1()
                        .text_color(p.text_muted)
                        .child("… more diff lines omitted …"),
                )
            });

        Some(
            v_flex()
                .flex_none()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .bg(p.surface)
                .border_b_1()
                .border_color(p.border)
                .debug_selector(|| "agent-proposal-banner".into())
                .child(header)
                .child(diff_box)
                .when_some(self.agent_proposals.notice.clone(), |col, notice| {
                    col.child(div().text_sm().text_color(cx.theme().danger).child(notice))
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_core::agent_source::bytes_revision;
    use okilum_core::agent_write::{ByteRangeEdit, ProposeEditRequest};

    #[gpui::test]
    fn the_next_diff_is_ready_after_an_accept_and_an_outdated_one_is_not_written(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::test_init);
        let temp = tempfile::tempdir().unwrap();
        let (vault, state) = (temp.path().join("vault"), temp.path().join("state"));
        std::fs::create_dir_all(&vault).unwrap();
        let note = vault.join("n.md");
        std::fs::write(&note, "one two three four\n").unwrap();
        let store = AgentWriteStore::open(&vault, Some(&state)).unwrap();
        for (start, end, text) in [(0, 3, "1"), (4, 7, "2"), (8, 13, "3"), (14, 18, "4")] {
            let edit = ByteRangeEdit {
                byte_range: [start, end],
                replacement: Some(text.into()),
                replacement_base64: None,
            };
            store
                .propose_edit(ProposeEditRequest {
                    path: "n.md".into(),
                    expected_revision: Some(bytes_revision(b"one two three four\n")),
                    content_base64: None,
                    edits: Some(vec![edit]),
                    rationale: String::new(),
                    sources: vec![],
                    operation_id: None,
                })
                .unwrap();
        }
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        open_path: Some(note.clone()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(state.clone()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let text = || std::fs::read_to_string(&note).unwrap();

        // Two Accepts in a row, with no refresh asked for in between.
        reader.update_in(visual, |r, window, cx| {
            r.refresh_agent_proposals(cx);
            assert_eq!(r.agent_proposals.pending.len(), 4);
            for _ in 0..2 {
                let shown = r.agent_proposals.pending[0].shown();
                r.accept_agent_proposal(shown, window, cx);
                assert_eq!(r.agent_proposals.notice, None);
                assert_eq!(r.agent_proposals.current_text, text());
            }
        });
        assert_eq!(text(), "1 2 three four\n");

        // Another window accepts the last one while this diff is open.
        reader.update_in(visual, |r, window, cx| {
            let shown = r.agent_proposals.pending[0].shown();
            let other = r.agent_proposals.pending[1].shown();
            store.accept_proposal(&other).unwrap();
            r.accept_agent_proposal(shown.clone(), window, cx);
            assert_eq!(text(), "1 2 three 4\n");
            let notice = r.agent_proposals.notice.clone().unwrap();
            assert!(notice.contains("diff was updated"), "{notice}");
            assert_eq!(r.agent_proposals.pending.len(), 1);
            assert_eq!(r.agent_proposals.current_text, text());
            let fresh = r.agent_proposals.pending[0].shown();
            assert_ne!(fresh, shown);
            r.accept_agent_proposal(fresh, window, cx);
            assert_eq!(r.agent_proposals.notice, None);
        });
        assert_eq!(text(), "1 2 3 4\n");
    }
}
