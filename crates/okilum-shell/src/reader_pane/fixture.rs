//! Fixture entry points for the split-pane integration harness
//! (`tests/reader.rs` (`reader_pane`), #3980, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the accessors below.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use okilum_shell_kit::reader_ui_state::{Layout, SplitLayout};

pub use super::{Destination, PaneExit, Ticket, EDITED_ELSEWHERE};
pub use reader_panes::PaneId;

pub fn dropped_for_closed_pane() -> Vec<PaneId> {
    DROPPED_FOR_CLOSED_PANE.with(|dropped| dropped.borrow().clone())
}

pub fn request_quit(retry: fn(&mut App), cx: &mut App) -> bool {
    reader_editor::confirm_deleted_for_quit(retry, cx) && reader_editor::save_all_for_quit(cx)
}

pub fn install_and_record_ui_state(directory: &Path, root: &Path, layout: Layout, cx: &mut App) {
    reader_ui_state::install(directory, cx);
    reader_ui_state::record(root, layout, true, cx);
    reader_ui_state::flush(cx);
    reader_ui_state::install(directory, cx);
}

pub struct PaneReader {
    entity: Entity<Reader>,
}

impl PaneReader {
    pub fn open(
        cx: &mut TestAppContext,
        vault: PathBuf,
        note: Option<String>,
        session_directory: PathBuf,
        index_dir: PathBuf,
        with_keys: bool,
    ) -> (Self, &mut VisualTestContext) {
        assert!(
            okilum_write_authority::test_isolation::active(),
            "the harness runs only inside write-authority test isolation"
        );
        cx.update(|cx| {
            crate::reader_features::test_init(cx);
            if with_keys {
                bind_keys(cx);
            }
        });
        DROPPED_FOR_CLOSED_PANE.with(|dropped| dropped.borrow_mut().clear());
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note,
                        session_directory: Some(session_directory),
                        index_dir: Some(index_dir),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                // The app's unit tests start with both side panels closed (#321,
                // `cfg!(not(test))` in `Reader::new`); this library is built
                // without cfg(test), so apply the same default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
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

    pub fn current_rel(&self, visual: &mut VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.pane.current_rel.clone())
    }

    pub fn note_source(&self, visual: &mut VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.pane.note_source.clone())
    }

    pub fn vault_root(&self, visual: &mut VisualTestContext) -> PathBuf {
        self.entity.read_with(visual, |r, _| r.vault_root.clone())
    }

    pub fn pane_id(&self, visual: &mut VisualTestContext) -> PaneId {
        self.entity.read_with(visual, |r, _| r.pane.id())
    }

    pub fn refused(&self, visual: &mut VisualTestContext) -> Vec<Ticket> {
        self.entity.read_with(visual, |r, _| r.pane.refused.clone())
    }

    pub fn preparation_ticket(&self, visual: &mut VisualTestContext) -> Ticket {
        self.entity
            .read_with(visual, |r, _| r.pane.preparation_ticket())
    }

    pub fn navigation_ticket(&self, visual: &mut VisualTestContext) -> Ticket {
        self.entity
            .read_with(visual, |r, _| r.pane.navigation_ticket())
    }

    pub fn holds_navigation(&self, visual: &mut VisualTestContext, ticket: Ticket) -> bool {
        self.entity
            .update(visual, |r, _| r.pane.holds_navigation(ticket))
    }

    pub fn bump_navigation_generation(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |r, _| {
            r.pane.navigation.generation = r.pane.navigation.generation.wrapping_add(1);
        });
    }

    pub fn reopen_as_new_pane_checking_generations(
        &self,
        visual: &mut VisualTestContext,
    ) -> Ticket {
        self.entity.update(visual, |r, _| {
            let generations = (
                r.pane.navigation.generation,
                r.pane.navigation.preparation_generation,
            );
            r.pane.reopen_as_new_pane();
            assert_eq!(
                generations,
                (
                    r.pane.navigation.generation,
                    r.pane.navigation.preparation_generation
                ),
                "same generations: only the pane identity differs",
            );
            r.pane.preparation_ticket()
        })
    }

    pub fn reopen_as_new_pane(&self, visual: &mut VisualTestContext) {
        self.entity
            .update(visual, |r, _| r.pane.reopen_as_new_pane());
    }

    pub fn open_note(&self, visual: &mut VisualTestContext, rel: &str) {
        self.entity
            .update_in(visual, |r, window, cx| r.open_note(rel, None, window, cx));
    }

    pub fn open_beside(&self, visual: &mut VisualTestContext, rel: &str) {
        self.entity
            .update_in(visual, |r, window, cx| r.open_beside(rel, None, window, cx));
    }

    pub fn open_note_held(
        &self,
        visual: &mut VisualTestContext,
        rel: &str,
        hold: async_channel::Receiver<()>,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            r.pane.preparation_hold = Some(hold);
            r.open_note(rel, None, window, cx);
        });
    }

    pub fn open_beside_held_and_focus_other(
        &self,
        visual: &mut VisualTestContext,
        rel: &str,
        hold: async_channel::Receiver<()>,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            r.open_beside("", None, window, cx);
            r.pane.preparation_hold = Some(hold);
            r.open_note(rel, None, window, cx);
            r.focus_other_pane(window, cx);
        });
    }

    pub fn focus_other_pane(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.focus_other_pane(window, cx));
    }

    /// The source the inactive pane draws, and the first block it shows.
    pub fn other_drawn(&self, visual: &mut VisualTestContext) -> (String, usize) {
        self.entity.read_with(visual, |r, cx| {
            let other = &r.split.as_ref().expect("two panes").other;
            let (content, _) = other.typed.or(&other.content, &other.link_identities);
            let state = content.read(cx);
            let top = state.list_state().logical_scroll_top().item_ix;
            (state.document_source().unwrap_or_default().to_string(), top)
        })
    }

    pub fn toggle_split(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.toggle_split(window, cx));
    }

    pub fn toggle_source(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.toggle_source(window, cx));
    }

    pub fn start_editing(&self, visual: &mut VisualTestContext, typed: &str) {
        self.entity.update_in(visual, |r, window, cx| {
            window.activate_window();
            r.toggle_source(window, cx);
            let input = r
                .pane
                .editing
                .as_ref()
                .expect("Edit opened")
                .input()
                .clone();
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..0), typed, window, cx)
            });
        });
    }

    pub fn resolve_source_and_insert(
        &self,
        visual: &mut VisualTestContext,
        use_disk: bool,
        text: &str,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            r.resolve_source(use_disk, window, cx);
            let input = r.pane.editing.as_ref().unwrap().input().clone();
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..0), text, window, cx)
            });
        });
    }

    /// Save, type `typed`, Save again and go to the other pane, all before the
    /// worker of the first Save has run.
    pub fn save_type_save_and_leave(&self, visual: &mut VisualTestContext, typed: Option<&str>) {
        self.entity.update_in(visual, |r, window, cx| {
            r.save_explicit(cx);
            if let Some(typed) = typed {
                let input = r.pane.editing.as_ref().unwrap().input().clone();
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(Some(0..0), typed, window, cx)
                });
                r.save_explicit(cx);
            }
            r.focus_other_pane(window, cx);
        });
    }

    /// Start an automatic save, type `typed` while it is writing, and go to
    /// the other pane, all before the worker answers.
    pub fn autosave_type_and_leave(&self, visual: &mut VisualTestContext, typed: Option<&str>) {
        self.entity.update_in(visual, |r, window, cx| {
            r.trigger_autosave(window, cx);
            if let Some(typed) = typed {
                let input = r.pane.editing.as_ref().unwrap().input().clone();
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(Some(0..0), typed, window, cx)
                });
            }
            r.focus_other_pane(window, cx);
        });
    }

    /// The other pane's note is shown as saved, with nothing left to protect.
    pub fn other_is_clean(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, cx| {
            let other = &r.split.as_ref().unwrap().other;
            !other.editing.as_ref().unwrap().is_dirty(cx)
        })
    }

    pub fn leave_source(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.update(visual, |r, cx| r.leave_source(cx))
    }

    pub fn editing_value(&self, visual: &mut VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |r, cx| {
            r.pane
                .editing
                .as_ref()
                .map(|editing| editing.input().read(cx).value().to_string())
        })
    }

    pub fn other_editing_value(&self, visual: &mut VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |r, cx| {
            r.split
                .as_ref()?
                .other
                .editing
                .as_ref()
                .map(|editing| editing.input().read(cx).value().to_string())
        })
    }

    pub fn editor_owner(&self, visual: &mut VisualTestContext, path: &Path) -> Option<PaneId> {
        self.entity.read_with(visual, |r, _| r.editor_owner(path))
    }

    pub fn claim_editor(
        &self,
        visual: &mut VisualTestContext,
        pane: PaneId,
        path: &Path,
    ) -> Result<(), PaneId> {
        self.entity
            .read_with(visual, |r, _| r.claim_editor(pane, path))
    }

    pub fn close_pane(&self, visual: &mut VisualTestContext, pane: PaneId) -> Result<(), PaneExit> {
        self.entity
            .update_in(visual, |r, window, cx| r.close_pane(pane, window, cx))
    }

    pub fn unsplit(&self, visual: &mut VisualTestContext) -> Result<(), PaneExit> {
        self.entity
            .update_in(visual, |r, window, cx| r.unsplit(window, cx))
    }

    pub fn guard_pane_exit(
        &self,
        visual: &mut VisualTestContext,
        pane: PaneId,
    ) -> Result<(), PaneExit> {
        self.entity
            .update(visual, |r, cx| r.guard_pane_exit(pane, cx))
    }

    pub fn prepare_window_close(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .update_in(visual, |r, window, cx| r.prepare_window_close(window, cx))
    }

    pub fn save_for_close_each_pane(
        &self,
        visual: &mut VisualTestContext,
    ) -> Vec<(PaneId, String, bool)> {
        self.entity.update(visual, |r, cx| {
            r.for_each_pane(cx, |r, cx| {
                (
                    r.pane.id(),
                    r.pane.current_rel.clone(),
                    r.save_source_for_close(cx),
                )
            })
        })
    }

    pub fn recent_switcher_open(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.recent_switcher.open())
    }

    pub fn has_split(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.split.is_some())
    }

    pub fn other_rel(&self, visual: &mut VisualTestContext) -> String {
        self.entity.read_with(visual, |r, _| {
            r.split
                .as_ref()
                .map(|split| split.other.current_rel.clone())
                .unwrap_or_default()
        })
    }

    pub fn split_active_left(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.split.as_ref().unwrap().active_left)
    }

    pub fn split_left_ratio(&self, visual: &mut VisualTestContext) -> f32 {
        self.entity
            .read_with(visual, |r, _| r.split.as_ref().unwrap().left_ratio)
    }

    pub fn history(&self, visual: &mut VisualTestContext) -> Vec<String> {
        self.entity
            .read_with(visual, |r, _| r.pane.navigation.history.clone())
    }

    pub fn other_history(&self, visual: &mut VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |r, _| {
            r.split.as_ref().unwrap().other.navigation.history.clone()
        })
    }

    pub fn other_deferred_empty(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.split.as_ref().unwrap().other.deferred.is_empty()
        })
    }

    /// What the window shows, both panes together.
    pub fn shown_notice(&self, visual: &mut VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |r, _| {
            reader_toast::notice_text(&[
                r.link_notice.clone(),
                r.split
                    .as_ref()
                    .and_then(|split| split.other.notice.clone()),
            ])
        })
    }

    /// A move of another note of this window runs, or is over.
    pub fn set_moving(&self, visual: &mut VisualTestContext, moving: bool) {
        self.entity.update(visual, |r, cx| {
            if moving {
                r.move_applying = true;
            } else {
                r.finish_move_editor(cx);
            }
        });
    }

    /// Rename or move, as the tree and the move dialog do.
    pub fn move_note(&self, visual: &mut VisualTestContext, from: &str, to: &str) {
        self.entity.update_in(visual, |r, window, cx| {
            let moved = r.start_move_preview(&r.vault_root.join(to), from, None, window, cx);
            if let Err(error) = moved {
                r.link_notice = Some(format!("{error:#}").into());
            }
        });
    }

    /// A file that is not a note, shown over the note of the active pane.
    pub fn show_file(&self, visual: &mut VisualTestContext, rel: &str) {
        self.entity
            .update_in(visual, |r, window, cx| r.preview_file(rel, window, cx));
    }

    pub fn selected_file(&self, visual: &mut VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.selected_file().to_owned())
    }

    pub fn moving(&self, visual: &mut VisualTestContext) -> (bool, bool) {
        self.entity
            .read_with(visual, |r, _| (r.note_move_pending, r.move_applying))
    }

    /// The panes change places as soon as the files are being moved.
    pub fn switch_during_move(&self, visual: &mut VisualTestContext) {
        let mut switched = false;
        self.entity.update_in(visual, |_, window, cx| {
            cx.observe_in(&cx.entity(), window, move |r, _, window, cx| {
                if r.move_applying && !std::mem::replace(&mut switched, true) {
                    r.focus_other_pane(window, cx);
                }
            })
            .detach();
        });
    }

    /// The other actions that ask about unsaved editors: undo of the last
    /// move, and a version of the active note from its history.
    pub fn undo_move(&self, visual: &mut VisualTestContext) -> anyhow::Result<()> {
        self.entity.update_in(visual, |r, window, cx| {
            let state = r.session_directory.clone().unwrap();
            let moves = okilum_core::link_rewrite::Operation::list(&state, &r.vault_root)?;
            r.revert_link_move(&moves.operations[0], &state, window, cx)
        })
    }

    pub fn restore(&self, visual: &mut VisualTestContext, bytes: bool) -> anyhow::Result<()> {
        self.entity.update_in(visual, |r, window, cx| {
            let now = std::fs::read_to_string(r.vault_root.join(&r.pane.current_rel))?;
            if bytes {
                return r.restore_source_bytes(now.as_bytes(), b"old", window, cx);
            }
            r.restore_source_version(&now, "old", window, cx)
        })
    }

    pub fn type_text(&self, visual: &mut VisualTestContext, typed: &str) {
        self.entity.update_in(visual, |r, window, cx| {
            let input = r.pane.editing.as_ref().expect("an editor").input().clone();
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..0), typed, window, cx)
            });
        });
    }

    /// The listing of the vault's folder is answered: refused, or in order.
    pub fn list_folder(&self, visual: &mut VisualTestContext, refused: bool) {
        self.entity
            .update(visual, |r, cx| r.answer_root_listing(refused, cx));
    }

    pub fn set_notice(&self, visual: &mut VisualTestContext, notice: &str) {
        self.entity.update(visual, |r, cx| {
            r.link_notice = Some(notice.into());
            cx.notify();
        });
    }

    pub fn request_save(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |r, cx| r.save_explicit(cx));
    }

    /// Starts an input method composition in the active pane's editor.
    pub fn compose(&self, visual: &mut VisualTestContext, live: bool, text: &str) {
        self.entity.update_in(visual, |r, window, cx| {
            r.editing_compose(live, text, window, cx);
        });
    }

    pub fn link_notice(&self, visual: &mut VisualTestContext) -> Option<String> {
        self.entity
            .read_with(visual, |r, _| r.link_notice.as_deref().map(str::to_owned))
    }

    pub fn link_url_for_target(
        &self,
        visual: &mut VisualTestContext,
        target: &str,
    ) -> Option<String> {
        self.entity.read_with(visual, |r, _| {
            r.pane
                .link_identities
                .iter()
                .find(|link| link.target == target)
                .map(|link| link.url.clone())
        })
    }

    pub fn handle_link_to(
        &self,
        visual: &mut VisualTestContext,
        url: &str,
        destination: Destination,
    ) {
        let weak = self.entity.downgrade();
        visual.update(|window, cx| {
            reader_link_navigation::handle_link_to(&weak, url, destination, window, cx)
        });
    }

    pub fn handle_link(&self, visual: &mut VisualTestContext, url: &str) {
        let weak = self.entity.downgrade();
        visual.update(|window, cx| reader_link_navigation::handle_link(&weak, url, window, cx));
    }

    pub fn scroll_and_mark_landing(
        &self,
        visual: &mut VisualTestContext,
        start: ListOffset,
        marker: ListOffset,
        reopen: bool,
    ) {
        self.entity.update(visual, |r, cx| {
            r.scroll_to_position(start, cx);
            r.pane.navigation.pending_landing = Some(marker.into());
            if reopen {
                r.pane.reopen_as_new_pane();
            } else {
                r.pane.navigation.generation = r.pane.navigation.generation.wrapping_add(1);
            }
        });
    }

    pub fn take_pending_landing_item(&self, visual: &mut VisualTestContext) -> Option<usize> {
        self.entity.update(visual, |r, _| {
            r.pane.navigation.pending_landing.take().map(|p| p.item)
        })
    }

    pub fn exercise_completion_routing(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            let ran = std::rc::Rc::new(std::cell::RefCell::new(Vec::<&str>::new()));
            let log = |label: &'static str| {
                let ran = ran.clone();
                move |_: &mut Reader, _: &mut Window, _: &mut Context<Reader>| {
                    ran.borrow_mut().push(label)
                }
            };
            r.run_for_pane(r.pane.id(), window, cx, log("active"));
            assert_eq!(*ran.borrow(), ["active"], "the active pane runs it now");
            let closed = reader_panes::PaneId::next();
            r.run_for_pane(closed, window, cx, log("closed"));
            let ran_cx = ran.clone();
            r.run_for_pane_without_window(closed, cx, move |_, _| {
                ran_cx.borrow_mut().push("closed")
            });
            assert_eq!(
                *ran.borrow(),
                ["active"],
                "a closed pane takes its results with it"
            );
            assert_eq!(
                DROPPED_FOR_CLOSED_PANE.with(|dropped| dropped.borrow().clone()),
                vec![closed, closed],
                "both closed-pane completions were seen at the boundary"
            );
            assert!(
                r.pane.deferred.is_empty(),
                "nothing is kept for the active pane"
            );

            // Work kept while the pane was inactive replays in order on
            // activation and still checks its own ticket.
            let stale = r.pane.navigation_ticket();
            r.pane.navigation.generation = r.pane.navigation.generation.wrapping_add(1);
            let fresh = r.pane.navigation_ticket();
            for (ticket, label) in [(stale, "stale"), (fresh, "fresh")] {
                let ran = ran.clone();
                r.pane.deferred.push(Box::new(move |this, _, _| {
                    if this.pane.holds_navigation(ticket) {
                        ran.borrow_mut().push(label);
                    }
                }));
            }
            r.resume_active_pane(window, cx);
            assert_eq!(
                *ran.borrow(),
                ["active", "fresh"],
                "a stale replay changes nothing"
            );
            assert!(r.pane.deferred.is_empty());
            assert_eq!(r.pane.refused, vec![stale]);
        });
    }

    pub fn outline_len(&self, visual: &mut VisualTestContext) -> usize {
        self.entity.read_with(visual, |r, _| r.pane.outline.len())
    }

    pub fn outline_list_count(&self, visual: &mut VisualTestContext) -> usize {
        self.entity
            .read_with(visual, |r, _| r.outline_list.item_count())
    }

    pub fn set_live_preview(&self, visual: &mut VisualTestContext, enabled: bool) {
        self.entity
            .update(visual, |r, _| r.ui_state.live_preview = enabled);
    }

    pub fn live_preview(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.ui_state.live_preview)
    }

    pub fn split_restore_pending(&self, visual: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.ui_state.split_restore.is_some())
    }

    pub fn scroll_top_item(&self, visual: &mut VisualTestContext) -> usize {
        self.entity.read_with(visual, |r, cx| {
            r.pane
                .content
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .item_ix
        })
    }

    pub fn other_scroll_top_item(&self, visual: &mut VisualTestContext) -> usize {
        self.entity.read_with(visual, |r, cx| {
            r.split
                .as_ref()
                .unwrap()
                .other
                .content
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .item_ix
        })
    }

    /// What the pane on the `left` or the right draws: the Markdown, the place it is
    /// scrolled to, and where each of its blocks near that place is in the window.
    pub fn drawn(
        &self,
        visual: &mut VisualTestContext,
        left: bool,
    ) -> (String, ListOffset, Vec<Bounds<Pixels>>) {
        self.entity.read_with(visual, |r, cx| {
            let split = r.split.as_ref().expect("a split");
            let surface = if split.active_left == left {
                &r.pane
            } else {
                &split.other
            };
            let page = surface.query_navigation.active.borrow();
            let text = page.as_ref().map_or(&surface.content, |page| &page.text);
            let text = text.read(cx);
            let top = text.list_state().logical_scroll_top();
            let blocks = (top.item_ix..)
                .map_while(|item| text.list_state().bounds_for_item(item))
                .collect();
            (text.rendered_text().source().to_owned(), top, blocks)
        })
    }

    pub fn scroll_active(&self, visual: &mut VisualTestContext, by: Pixels) {
        self.entity.update(visual, |r, cx| {
            let text = r.visible_markdown();
            text.read(cx).list_state().scroll_by(by);
            cx.notify();
        });
    }

    pub fn recorded_split(&self, visual: &mut VisualTestContext) -> Option<SplitLayout> {
        self.entity.read_with(visual, |r, cx| r.recorded_split(cx))
    }

    pub fn document_ready(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.document_ready())
    }

    pub fn listed_notes(&self, visual: &mut VisualTestContext) -> Vec<String> {
        self.entity.update(visual, |r, cx| r.listed_notes(cx))
    }

    pub fn title_note(&self, v: &mut VisualTestContext) -> Option<String> {
        self.entity.read_with(v, |r, _| r.title_note.clone())
    }
    pub fn delete_path(&self, v: &mut VisualTestContext, path: &str) {
        self.entity
            .update_in(v, |r, w, cx| r.delete_path(path.into(), w, cx));
    }
    pub fn track_deleted_note(&self, v: &mut VisualTestContext) -> bool {
        self.entity
            .update(v, |r, cx| r.track_deleted_note(&Default::default(), cx))
    }
    pub fn deleted_current(&self, v: &mut VisualTestContext) -> bool {
        self.entity
            .read_with(v, |r, _| r.deleted_current().is_some())
    }
    pub fn undo_last_trash(&self, v: &mut VisualTestContext) {
        self.entity
            .update_in(v, |r, w, cx| r.undo_last_trash(w, cx));
    }
    pub fn redo_last_trash(&self, v: &mut VisualTestContext) {
        self.entity
            .update_in(v, |r, w, cx| r.redo_last_trash(w, cx));
    }
}
