//! The banner of a pending agent edit proposal (#3963): which one is shown, its diff, and whether
//! it can be accepted. The app crate owns the note and carries out the [`Action`]s.
//!
//! The diff and the version that Accept needs come from the same bytes of the note. While the note
//! is not the version the edit was made for, or cannot be shown, there is no Accept.
use crate::brand;
use gpui::prelude::*;
use gpui::{div, px, AnyElement, App, FontWeight, Window};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{h_flex, v_flex, ActiveTheme as _, Sizable as _};
use okilum_core::agent_write::{
    compute_line_diff, AgentProposal, AgentWriteStore, DiffLine, ShownProposal,
};
use std::rc::Rc;

const LINES_SHOWN: usize = 12;

/// What a button of the banner asks for.
pub enum Action {
    Accept(ShownProposal),
    /// The id of the proposal.
    Reject(String),
    CheckAgain,
    Dismiss,
}

#[derive(Default)]
pub struct State {
    fingerprint: Vec<(String, u64, u128)>,
    note_rel: String,
    note_stamp: Option<(u64, std::time::SystemTime)>,
    pub pending: Vec<AgentProposal>,
    /// The pending proposal on screen, and its diff or why it cannot be accepted now.
    current: usize,
    preview: Option<Result<Preview, String>>,
    pub notice: Option<String>,
}

struct Preview {
    shown: ShownProposal,
    diff: Vec<DiffLine>,
}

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

impl State {
    /// Reads the proposals of `rel` and the note again if either changed. Returns whether it did.
    pub fn refresh(&mut self, store: &AgentWriteStore, rel: &str) -> bool {
        // Both stamps are older than what is read below, so a later change is seen again.
        let fingerprint = store.proposals_fingerprint();
        let stamp = std::fs::metadata(store.vault_root().join(rel))
            .and_then(|meta| Ok((meta.len(), meta.modified()?)))
            .ok();
        let same_note = self.pending.is_empty() || stamp == self.note_stamp;
        if fingerprint == self.fingerprint && rel == self.note_rel && same_note {
            return false;
        }
        let pending = store.pending_proposals_for_path(rel).unwrap_or_default();
        let (current, preview) = if pending.is_empty() {
            (0, None)
        } else {
            let note = store
                .read_exact_bytes_optional(rel)
                .map_err(|err| err.message);
            let bytes = note.as_ref().ok().map(|bytes| bytes.as_deref());
            // One that cannot be accepted now does not hold up the others.
            let current = pending
                .iter()
                .position(|proposal| bytes.is_some_and(|b| proposal.shown_on(b).is_some()))
                .unwrap_or(0);
            (current, Some(Preview::new(&pending[current], &note)))
        };
        let notice = self.notice.take().filter(|_| rel == self.note_rel);
        *self = Self {
            fingerprint,
            note_rel: rel.to_owned(),
            note_stamp: stamp,
            pending,
            current,
            preview,
            notice,
        };
        true
    }

    /// The next `refresh` reads everything again.
    pub fn invalidate(&mut self) {
        self.fingerprint.clear();
    }

    /// The version behind the Accept button and the diff beside it; `None` without the button.
    pub fn acceptable(&self) -> Option<(&ShownProposal, &[DiffLine])> {
        let preview = self.preview.as_ref()?.as_ref().ok()?;
        Some((&preview.shown, &preview.diff))
    }

    #[inline(never)]
    pub fn banner(
        &self,
        act: impl Fn(Action, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Option<AnyElement> {
        let p = brand::palette(cx);
        let act = Rc::new(act);
        if self.pending.is_empty() {
            return self.notice.as_ref().map(|notice| {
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
                            .on_click(move |_, window, cx| act(Action::Dismiss, window, cx)),
                    )
                    .into_any_element()
            });
        }

        let proposal = self.pending.get(self.current)?;
        let preview = self.preview.as_ref()?;
        let total = self.pending.len();
        let proposal_id = proposal.proposal_id.clone();
        let title = if total > 1 {
            format!("Proposed edit ({} of {total})", self.current + 1)
        } else {
            "Proposed edit".to_owned()
        };
        let accept = act.clone();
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
                                .on_click(move |_, window, cx| {
                                    accept(Action::Accept(shown.clone()), window, cx)
                                })
                        }
                        Err(_) => Button::new("agent-proposal-check")
                            .debug_selector(|| "agent-proposal-check".into())
                            .small()
                            .outline()
                            .label("Check again")
                            .on_click(move |_, window, cx| accept(Action::CheckAgain, window, cx)),
                    })
                    .child(
                        Button::new("agent-proposal-reject")
                            .debug_selector(|| "agent-proposal-reject".into())
                            .small()
                            .outline()
                            .label("Reject")
                            .on_click(move |_, window, cx| {
                                act(Action::Reject(proposal_id.clone()), window, cx)
                            }),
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
                .when_some(self.notice.clone(), |col, notice| {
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
        _temp: tempfile::TempDir,
        note: std::path::PathBuf,
        store: AgentWriteStore,
    }

    impl Env {
        /// The note `source` with one proposal per edit.
        fn new(source: &str, edits: &[(usize, usize, &str)]) -> Self {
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
            Self {
                _temp: temp,
                note,
                store,
            }
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.note).unwrap()
        }
    }

    #[test]
    fn a_diff_of_other_bytes_than_the_edit_was_made_for_has_no_accept() {
        let edits = [(0, 3, "ONE"), (4, 14, ""), (14, 19, "3")];
        let env = Env::new("one\nimportant\nthree\n", &edits);
        let mut window = State::default();
        assert!(window.refresh(&env.store, "n.md"));
        env.store
            .accept_proposal(window.acceptable().unwrap().0)
            .unwrap();
        env.store
            .reject_proposal(&window.pending[2].proposal_id)
            .unwrap();
        assert_eq!(env.text(), "ONE\nimportant\nthree\n");

        // The window reads the note while an outside edit is in it for a moment.
        std::fs::write(&env.note, "ONE\nthree\n").unwrap();
        assert!(window.refresh(&env.store, "n.md"));
        std::fs::write(&env.note, "ONE\nimportant\nthree\n").unwrap();
        assert_eq!(window.pending.len(), 1);
        assert_eq!(window.acceptable(), None);
        // The undone edit brings the diff back without any action.
        assert!(window.refresh(&env.store, "n.md"));
        assert!(!window.refresh(&env.store, "n.md"));
        let (shown, diff) = window.acceptable().unwrap();
        assert!(diff.contains(&DiffLine::Removed("important".into())));
        env.store.accept_proposal(shown).unwrap();
        assert_eq!(env.text(), "ONE\nthree\n");
    }

    #[test]
    fn a_note_that_cannot_be_shown_has_no_accept() {
        let env = Env::new("one\n", &[(0, 3, "1")]);
        let mut state = State::default();
        let mut problem = || {
            state.refresh(&env.store, "n.md");
            assert_eq!(
                state.acceptable().is_none(),
                state.preview.as_ref().unwrap().is_err()
            );
            state.preview.as_ref().unwrap().as_ref().err().cloned()
        };
        assert_eq!(problem(), None);
        std::fs::remove_file(&env.note).unwrap();
        assert!(problem().unwrap().contains("not on disk"));
        std::fs::create_dir(&env.note).unwrap();
        assert!(problem().unwrap().contains("cannot be read"));
        std::fs::remove_dir(&env.note).unwrap();
        std::fs::write(&env.note, "one\n").unwrap();
        assert_eq!(problem(), None);
        // Bytes that are the right version but not text.
        let mut proposal = state.pending.remove(0);
        let binary = b"\xff\n".to_vec();
        proposal.expected_revision = Some(bytes_revision(&binary));
        let preview = Preview::new(&proposal, &Ok(Some(binary)));
        assert!(preview.is_err_and(|problem| problem.contains("not UTF-8")));
    }

    #[test]
    fn a_proposal_that_cannot_be_accepted_does_not_hold_up_the_next() {
        let env = Env::new("one two\n", &[(0, 3, "1"), (0, 3, "uno"), (4, 7, "2")]);
        let mut state = State::default();
        for expected in ["1 two\n", "1 2\n"] {
            state.refresh(&env.store, "n.md");
            env.store
                .accept_proposal(state.acceptable().unwrap().0)
                .unwrap();
            assert_eq!(env.text(), expected);
        }
        state.refresh(&env.store, "n.md");
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.acceptable(), None);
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
