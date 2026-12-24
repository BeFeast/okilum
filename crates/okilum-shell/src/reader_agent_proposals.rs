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
    compute_line_diff, editor_buffer_matches_revision, AgentProposal, AgentWriteErrorCode,
    AgentWriteStore, DiffLine, ShownProposal,
};

#[derive(Default)]
pub(super) struct State {
    fingerprint: Vec<(String, u64, u128)>,
    note_rel: String,
    pub(super) pending: Vec<AgentProposal>,
    note_stamp: Option<(u64, std::time::SystemTime)>,
    /// The pending proposal on screen, and its diff or why it cannot be accepted now.
    current: usize,
    preview: Option<Result<Preview, String>>,
    notice: Option<String>,
}

struct Preview {
    shown: ShownProposal,
    diff: Vec<DiffLine>,
}

const LINES_SHOWN: usize = 12;

impl Preview {
    /// `note` is what one read of the note returned; `Ok(None)` is no such file.
    fn new(
        proposal: &AgentProposal,
        note: &Result<Option<Vec<u8>>, String>,
    ) -> Result<Self, String> {
        let bytes = match note {
            Ok(bytes) => bytes.as_deref(),
            Err(error) => return Err(format!("The note cannot be read: {error}")),
        };
        if bytes.is_none() && proposal.expected_revision.is_some() {
            return Err("The note is not on disk.".into());
        }
        let shown = proposal.shown_on(bytes).ok_or(
            "The note is not the version this edit was made for, so it cannot be accepted now.",
        )?;
        let current = std::str::from_utf8(bytes.unwrap_or_default())
            .map_err(|_| "The note is not UTF-8 text, so the edit cannot be shown.")?;
        let proposed = proposal
            .proposed_text()
            .ok_or("The proposed note is not UTF-8 text, so the edit cannot be shown.")?;
        let diff = compute_line_diff(current, &proposed);
        Ok(Self { shown, diff })
    }
}

/// What the banner leaves out, if anything.
fn hidden(diff: &[DiffLine]) -> Option<String> {
    let rest = diff.get(LINES_SHOWN..).filter(|rest| !rest.is_empty())?;
    let removed = rest
        .iter()
        .filter(|line| matches!(line, DiffLine::Removed(_)));
    let added = rest
        .iter()
        .filter(|line| matches!(line, DiffLine::Added(_)));
    Some(format!(
        "\u{2026} {} more diff lines are not shown: {} removed, {} added",
        rest.len(),
        removed.count(),
        added.count()
    ))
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
        // Both stamps are older than what is read below, so a later change is seen again.
        let fp = store.proposals_fingerprint();
        let stamp = std::fs::metadata(store.vault_root().join(&rel))
            .and_then(|meta| Ok((meta.len(), meta.modified()?)))
            .ok();
        let same_note =
            self.agent_proposals.pending.is_empty() || stamp == self.agent_proposals.note_stamp;
        if fp == self.agent_proposals.fingerprint
            && rel == self.agent_proposals.note_rel
            && same_note
        {
            return;
        }
        let pending = store.pending_proposals_for_path(&rel).unwrap_or_default();
        let (current, preview) = if pending.is_empty() {
            (0, None)
        } else {
            let note = store
                .read_exact_bytes_optional(&rel)
                .map_err(|err| err.message);
            let bytes = note.as_ref().ok().map(|bytes| bytes.as_deref());
            // One that cannot be accepted now does not hold up the others.
            let current = pending
                .iter()
                .position(|proposal| bytes.is_some_and(|b| proposal.shown_on(b).is_some()))
                .unwrap_or(0);
            (current, Some(Preview::new(&pending[current], &note)))
        };
        if rel != self.agent_proposals.note_rel {
            self.agent_proposals.notice = None;
        }
        self.agent_proposals.fingerprint = fp;
        self.agent_proposals.note_rel = rel;
        self.agent_proposals.pending = pending;
        self.agent_proposals.note_stamp = stamp;
        self.agent_proposals.current = current;
        self.agent_proposals.preview = preview;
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

        let proposal = self
            .agent_proposals
            .pending
            .get(self.agent_proposals.current)?;
        let preview = self.agent_proposals.preview.as_ref()?;
        let total = self.agent_proposals.pending.len();
        let proposal_id_reject = proposal.proposal_id.clone();
        let title = if total > 1 {
            format!(
                "Proposed edit ({} of {total})",
                self.agent_proposals.current + 1
            )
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
                    .child(match preview {
                        Ok(preview) => {
                            let shown = preview.shown.clone();
                            Button::new("agent-proposal-accept")
                                .debug_selector(|| "agent-proposal-accept".into())
                                .small()
                                .outline()
                                .label("Accept")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.accept_agent_proposal(shown.clone(), window, cx);
                                }))
                        }
                        Err(_) => Button::new("agent-proposal-check")
                            .debug_selector(|| "agent-proposal-check".into())
                            .small()
                            .outline()
                            .label("Check again")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.agent_proposals.fingerprint.clear();
                                this.refresh_agent_proposals(cx);
                            })),
                    })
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

        let (diff, hidden, problem) = match preview {
            Ok(preview) => (preview.diff.as_slice(), hidden(&preview.diff), None),
            Err(problem) => (&[][..], None, Some(problem.clone())),
        };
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
            .children(diff.iter().take(LINES_SHOWN).map(|line| {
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
            .when_some(problem, |col, problem| {
                col.child(div().px_1().text_color(cx.theme().danger).child(problem))
            })
            .when_some(hidden, |col, hidden| {
                col.child(div().px_1().text_color(p.text_muted).child(hidden))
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

    struct Env {
        temp: tempfile::TempDir,
        note: PathBuf,
        store: AgentWriteStore,
    }

    impl Env {
        /// The note `source` with one proposal per edit.
        fn new(source: &str, edits: &[(usize, usize, &str)], cx: &mut TestAppContext) -> Self {
            cx.update(crate::test_init);
            let temp = tempfile::tempdir().unwrap();
            let vault = temp.path().join("vault");
            std::fs::create_dir_all(&vault).unwrap();
            let note = vault.join("n.md");
            std::fs::write(&note, source).unwrap();
            let store = AgentWriteStore::open(&vault, Some(&temp.path().join("state"))).unwrap();
            for (start, end, text) in edits {
                let edit = ByteRangeEdit {
                    byte_range: [*start, *end],
                    replacement: Some((*text).into()),
                    replacement_base64: None,
                };
                store
                    .propose_edit(ProposeEditRequest {
                        path: "n.md".into(),
                        expected_revision: Some(bytes_revision(source.as_bytes())),
                        content_base64: None,
                        edits: Some(vec![edit]),
                        rationale: String::new(),
                        sources: vec![],
                        operation_id: None,
                    })
                    .unwrap();
            }
            Self { temp, note, store }
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.note).unwrap()
        }

        fn open<'a>(
            &self,
            cx: &'a mut TestAppContext,
        ) -> (Entity<Reader>, &'a mut gpui::VisualTestContext) {
            let mut reader = None;
            let (_, visual) = cx.add_window_view(|window, cx| {
                let view = cx.new(|cx| {
                    Reader::new(
                        Opts {
                            vault: self.note.parent().map(Path::to_owned),
                            open_path: Some(self.note.clone()),
                            index_dir: Some(self.temp.path().join("index")),
                            session_directory: Some(self.temp.path().join("state")),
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
            (reader.unwrap(), visual)
        }
    }

    /// The version behind the Accept button and the diff beside it.
    fn banner(r: &Reader) -> Option<(ShownProposal, Vec<DiffLine>)> {
        let preview = r.agent_proposals.preview.as_ref()?.as_ref().ok()?;
        Some((preview.shown.clone(), preview.diff.clone()))
    }

    #[gpui::test]
    fn the_next_diff_is_ready_after_an_accept_and_an_outdated_one_is_not_written(
        cx: &mut TestAppContext,
    ) {
        let edits = [(0, 3, "1"), (4, 7, "2"), (8, 13, "3"), (14, 18, "4")];
        let env = Env::new("one two three four\n", &edits, cx);
        let (reader, visual) = env.open(cx);

        // Two Accepts in a row, with no refresh asked for in between.
        reader.update_in(visual, |r, window, cx| {
            r.refresh_agent_proposals(cx);
            assert_eq!(r.agent_proposals.pending.len(), 4);
            for _ in 0..2 {
                let (shown, diff) = banner(r).unwrap();
                assert!(diff.contains(&DiffLine::Removed(env.text().trim_end().into())));
                r.accept_agent_proposal(shown, window, cx);
                assert_eq!(r.agent_proposals.notice, None);
            }
        });
        assert_eq!(env.text(), "1 2 three four\n");

        // Another window accepts the last one while this diff is open.
        reader.update_in(visual, |r, window, cx| {
            let (shown, _) = banner(r).unwrap();
            let other = &r.agent_proposals.pending[1];
            let other = other.shown_on(Some(env.text().as_bytes())).unwrap();
            env.store.accept_proposal(&other).unwrap();
            r.accept_agent_proposal(shown.clone(), window, cx);
            assert_eq!(env.text(), "1 2 three 4\n");
            let notice = r.agent_proposals.notice.clone().unwrap();
            assert!(notice.contains("diff was updated"), "{notice}");
            assert_eq!(r.agent_proposals.pending.len(), 1);
            let (fresh, diff) = banner(r).unwrap();
            assert!(diff.contains(&DiffLine::Removed("1 2 three 4".into())));
            assert_ne!(fresh, shown);
            r.accept_agent_proposal(fresh, window, cx);
            assert_eq!(r.agent_proposals.notice, None);
        });
        assert_eq!(env.text(), "1 2 3 4\n");
    }

    #[gpui::test]
    fn a_diff_of_other_bytes_than_the_edit_was_made_for_has_no_accept(cx: &mut TestAppContext) {
        let edits = [(0, 3, "ONE"), (4, 14, "")];
        let env = Env::new("one\nimportant\nthree\n", &edits, cx);
        let original = env.store.pending_proposals_for_path("n.md").unwrap();
        let first = original[0].shown_on(Some(env.text().as_bytes())).unwrap();
        env.store.accept_proposal(&first).unwrap();
        assert_eq!(env.text(), "ONE\nimportant\nthree\n");

        // The window reads the note while an outside edit is in it for a moment.
        std::fs::write(&env.note, "ONE\nthree\n").unwrap();
        let (reader, visual) = env.open(cx);
        let deletion = DiffLine::Removed("important".into());
        reader.update_in(visual, |r, window, cx| {
            r.refresh_agent_proposals(cx);
            assert_eq!(r.agent_proposals.pending.len(), 1);
            std::fs::write(&env.note, "ONE\nimportant\nthree\n").unwrap();
            if let Some((shown, diff)) = banner(r) {
                r.accept_agent_proposal(shown, window, cx);
                assert!(
                    diff.contains(&deletion) || env.text().contains("important"),
                    "deleted a line that the diff did not show: {diff:?}"
                );
            }
            // The undone edit brings the diff back without any action.
            r.refresh_agent_proposals(cx);
            let (shown, diff) = banner(r).unwrap();
            assert!(diff.contains(&deletion), "{diff:?}");
            r.accept_agent_proposal(shown, window, cx);
        });
        assert_eq!(env.text(), "ONE\nthree\n");
    }

    #[gpui::test]
    fn a_note_that_cannot_be_shown_has_no_accept(cx: &mut TestAppContext) {
        let env = Env::new("one\n", &[(0, 3, "1")], cx);
        let (reader, visual) = env.open(cx);
        reader.update_in(visual, |r, _, cx| {
            r.refresh_agent_proposals(cx);
            assert!(banner(r).is_some());
            let problem = |r: &Reader| match &r.agent_proposals.preview {
                Some(Err(problem)) => problem.clone(),
                _ => panic!("Accept is offered"),
            };
            std::fs::remove_file(&env.note).unwrap();
            r.refresh_agent_proposals(cx);
            assert!(problem(r).contains("not on disk"), "{}", problem(r));
            std::fs::create_dir(&env.note).unwrap();
            r.refresh_agent_proposals(cx);
            assert!(problem(r).contains("cannot be read"), "{}", problem(r));
            std::fs::remove_dir(&env.note).unwrap();
            std::fs::write(&env.note, "one\n").unwrap();
            r.refresh_agent_proposals(cx);
            assert!(banner(r).is_some());
        });
        // Bytes that are the right version but not text.
        let mut proposal = env
            .store
            .pending_proposals_for_path("n.md")
            .unwrap()
            .remove(0);
        let binary = b"\xff\n".to_vec();
        proposal.expected_revision = Some(bytes_revision(&binary));
        let preview = Preview::new(&proposal, &Ok(Some(binary)));
        assert!(preview.is_err_and(|problem| problem.contains("not UTF-8")));
    }

    #[test]
    fn changes_beyond_the_shown_lines_are_counted() {
        let old: String = (0..10).map(|n| format!("old {n}\n")).collect();
        let diff = compute_line_diff(&old, "new\n");
        assert_eq!(diff.len(), 11);
        let mut diff = [diff, compute_line_diff("a\nb\n", "c\nb\n")].concat();
        assert_eq!(
            hidden(&diff).unwrap(),
            "\u{2026} 2 more diff lines are not shown: 0 removed, 1 added"
        );
        diff.truncate(LINES_SHOWN);
        assert_eq!(hidden(&diff), None);
    }
}
