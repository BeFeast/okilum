//! Outline clicks target the visible document surface, including Source/Live.
use super::*;
use okilum_core::document_links::HeadingEntry;

use okilum_shell_text::reader_outline::{DraftCache, Snapshot};

/// Entry points for the Reader outline integration harness (#3517).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

#[derive(Default)]
pub(super) struct DraftOutline {
    pub(super) snapshot: Snapshot,
    cache: Option<DraftCache>,
    worker: Option<Task<()>>,
}

const STALE_HEADING: &str = "The outline is updating. Click the heading again when it refreshes.";

/// Held outline publication: source text plus its release and resume signals.
#[cfg(feature = "reader-test-support")]
type OutlinePublicationHold = (
    String,
    futures::channel::oneshot::Sender<()>,
    futures::channel::oneshot::Receiver<()>,
);

#[cfg(feature = "reader-test-support")]
thread_local! {
    static OUTLINE_PUBLICATION_HOLD: std::cell::RefCell<Option<OutlinePublicationHold>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "reader-test-support")]
async fn hold_outline_publication(source: &str) {
    let hold = OUTLINE_PUBLICATION_HOLD.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|(expected, _, _)| expected == source)
        {
            slot.take()
        } else {
            None
        }
    });
    if let Some((_, reached, release)) = hold {
        let _ = reached.send(());
        let _ = release.await;
    }
}

impl Reader {
    pub(super) fn visible_outline(&self) -> &[HeadingEntry] {
        if self.pane.editing.is_some() {
            self.draft_outline.snapshot.entries()
        } else {
            &self.pane.outline
        }
    }

    pub(super) fn refresh_draft_outline(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.draft_outline.snapshot.mark_pending();
        // One parser in flight, with no queue of intermediate drafts. Every
        // completion either publishes its exact revision or reads the latest.
        if self.draft_outline.worker.is_some() {
            return;
        }
        let mut cache = self.draft_outline.cache.take().unwrap_or_default();
        self.draft_outline.worker = Some(cx.spawn(async move |this, cx| {
            // Keep heading edits off the hot typing frame (#3564).
            if debounce {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
            }
            loop {
                let Ok(Some((input, stamp, source))) = this.update(cx, |this, cx| {
                    #[cfg(test)]
                    let _work = crate::reader_editor::work::scope();
                    let Some(editing) = &this.pane.editing else {
                        this.draft_outline.worker = None;
                        return None;
                    };
                    let input = editing.input().clone();
                    let state = input.read(cx);
                    Some((
                        input.clone(),
                        state.source_stamp(),
                        state.source_snapshot().text,
                    ))
                }) else {
                    return;
                };
                let (snapshot, next_cache) = cx
                    .background_executor()
                    .spawn(async move {
                        let snapshot = Snapshot::with_cache(&source, &mut cache);
                        (snapshot, cache)
                    })
                    .await;
                #[cfg(feature = "reader-test-support")]
                hold_outline_publication(snapshot.source()).await;
                cache = next_cache;
                let Ok(done) = this.update(cx, |this, cx| {
                    if this
                        .pane
                        .editing
                        .as_ref()
                        .is_none_or(|editing| editing.input() != &input)
                        || input.read(cx).source_stamp() != stamp
                    {
                        return false;
                    }
                    let labels_changed = !this.draft_outline.snapshot.labels_match(&snapshot);
                    let entry_count = snapshot.entries().len();
                    this.draft_outline.cache = Some(std::mem::take(&mut cache));
                    let retired = std::mem::replace(&mut this.draft_outline.snapshot, snapshot);
                    cx.background_executor()
                        .spawn(async move {
                            drop(retired);
                        })
                        .detach();
                    this.draft_outline.worker = None;
                    if this.outline_list.item_count() != entry_count {
                        this.outline_list
                            .reset_with_uniform_height(entry_count, px(OUTLINE_ROW_HEIGHT));
                    }
                    let right_panel_shown = !this.panels.maximized()
                        && (this.panels.revealed_right.is_some()
                            || (this.panels.backlinks && !this.panels.auto_hide_right));
                    if labels_changed && right_panel_shown {
                        // Only the right panel displays the outline; notifying the
                        // whole Reader rebuilds both side panels and the editor
                        // shell on the first heading edit (#3564).
                        if let Some(panel) = this.side_panels[1].clone() {
                            panel.update(cx, |_, cx| cx.notify());
                        } else {
                            cx.notify();
                        }
                    }
                    true
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
    }

    pub(super) fn open_outline_heading(
        &mut self,
        heading: HeadingEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = &self.pane.editing else {
            self.jump_to_block(heading.target.block, cx);
            self.visible_markdown()
                .read(cx)
                .focus_handle()
                .clone()
                .focus(window, cx);
            return;
        };
        let input = editing.input().clone();
        let current = input.read(cx).value();
        let line = self
            .draft_outline
            .snapshot
            .line_for(&current, &heading)
            .ok_or(STALE_HEADING);
        let untouched = (
            input.read(cx).source_stamp(),
            input.read(cx).selected_range(),
        );
        let root = self.vault_root.clone();
        let rel = self.pane.current_rel.clone();
        self.cancel_pending_landing();
        let request = self.pane.navigation.landing.generation();
        input.read(cx).focus_handle(cx).focus(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = line;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if this.pane.navigation.landing.generation() != request
                    || this.vault_root != root
                    || this.pane.current_rel != rel
                    || this
                        .pane
                        .editing
                        .as_ref()
                        .is_none_or(|editing| editing.input() != &input)
                    || (
                        input.read(cx).source_stamp(),
                        input.read(cx).selected_range(),
                    ) != untouched
                {
                    return;
                }
                let line = match result {
                    Ok(line) => line,
                    Err(reason) => {
                        this.link_notice = Some(reason.into());
                        cx.notify();
                        return;
                    }
                };
                this.link_notice = None;
                if let Some(editing) = this.pane.editing.as_ref() {
                    place(editing, line, window, cx);
                }
                let after = (
                    input.read(cx).source_stamp(),
                    input.read(cx).selected_range(),
                );
                // A caret can scroll only after layout. A subsequent click,
                // note/mode change, typed edit or caret move cancels this handoff.
                let reader = cx.weak_entity();
                window.on_next_frame(move |window, cx| {
                    let _ = reader.update(cx, |reader, cx| {
                        if reader.pane.navigation.landing.generation() != request
                            || reader.vault_root != root
                            || reader.pane.current_rel != rel
                            || reader
                                .pane
                                .editing
                                .as_ref()
                                .is_none_or(|editing| editing.input() != &input)
                            || (
                                input.read(cx).source_stamp(),
                                input.read(cx).selected_range(),
                            ) != after
                        {
                            return;
                        }
                        if let Some(editing) = reader.pane.editing.as_ref() {
                            place(editing, line, window, cx);
                        }
                    });
                });
                cx.notify();
            });
        })
        .detach();
    }
}

/// Put the caret at the start of `line` and that line at the top of the
/// painted viewport (the Live Preview host or the native input).
fn place(editing: &crate::reader_editor::Editing, line: u32, window: &mut Window, cx: &mut App) {
    editing.input().update(cx, |input, cx| {
        input.set_cursor_position(
            gpui_component::input::Position { line, character: 0 },
            window,
            cx,
        )
    });
    editing.scroll_line_to_top(line as usize, cx);
}

#[cfg(test)]
mod tests {
    // The GPUI Reader outline tests run in the separate integration harness
    // tests/reader.rs (reader_outline) (#3517) through the `fixture` entry points.
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn draft_outline_tracks_added_renamed_removed_and_duplicate_headings() {
        let old = "---\ntitle: Note\n---\n# Old\n\nBody\n";
        let before = Snapshot::with_cache(old, &mut DraftCache::default());
        assert_eq!(before.entries().len(), 1, "inventory positive control");
        let draft = old.replace("# Old", "## QA heading\n\n# Renamed\n\n# Same\n\n# Same");
        let after = Snapshot::with_cache(&draft, &mut DraftCache::default());
        assert_eq!(
            after
                .entries()
                .iter()
                .map(|h| h.text.as_str())
                .collect::<Vec<_>>(),
            ["QA heading", "Renamed", "Same", "Same"]
        );
        assert_eq!(after.current(0), None);
        assert_eq!(after.current(3), Some(0));
        assert_eq!(after.current(9), Some(3));
        for (heading, line) in after.entries().iter().zip([3, 5, 7, 9]) {
            assert_eq!(after.line_for(&draft, heading), Some(line));
        }
        let removed = Snapshot::with_cache("Body only\n", &mut DraftCache::default());
        assert!(removed.entries().is_empty());
        assert_eq!(removed.current(0), None);
    }
}
