//! Smart paste in the note editor (#1611): the paste commands, a drop of
//! files onto the note, and the work a paste leaves for the background
//! (copying files, a large image, a page title, large rich text, the remote
//! images of rich text).
//!
//! Background results go to the paste position, found again after edits
//! ([`Anchor`]); when it cannot be found they go to the caret, with a toast.
//! A file's link is inserted only after the file is complete on disk. They
//! go into the note they were pasted into ([`Target`]): its editor while
//! that editing session lasts, or the note's new editor when it was opened
//! again; never into an editor that was closed.
use super::*;
use crate::note_paste::anchor::{Anchor, Region};
use crate::note_paste::block_drop::BlockSlot;
use crate::note_paste::download::DownloadError;
use crate::note_paste::files::{self, FileAction, FilePlan};
use crate::note_paste::router::{self, FollowUp, RemoteImage, RichJob, RouteContext, Routed};
use crate::note_paste::{attachments, fetch, title, DroppedData, DroppedFiles};
use gpui_component::input::clipboard::PasteMode;
pub(crate) use okilum_shell_platform::reader_paste_jobs::Dropped;
use okilum_shell_platform::reader_paste_jobs::{
    retarget, shown_block_offset, spawn_downloads, window_gone, Downloads, DropAt, Leftovers,
    Pending, PendingLeftovers,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// A background paste job shows its progress toast after this long.
const PROGRESS_AFTER: Duration = Duration::from_millis(300);

/// The note a background paste result belongs to (#1611).
#[derive(Clone)]
pub(super) struct Target {
    reader: WeakEntity<Reader>,
    input: Entity<EditorState>,
    root: PathBuf,
    /// The note's file, to find its editor again after it was reopened.
    path: Option<PathBuf>,
    /// #1615: a drop (onto the editor or the rendered note). Its result goes
    /// only into the editor it was dropped on, and never to the caret when
    /// its place is gone; a paste may go to a reopened editor or the caret.
    /// Its remote images are downloaded before its text goes in, so the
    /// whole drop is one edit (one Undo).
    drop: bool,
    /// #1615: a drop onto a rendered block, whose result has not gone in
    /// yet. It goes in as its own paragraph before the block at the anchor,
    /// in one edit with its blank lines; until then the note is untouched.
    slot: bool,
    /// Whether this paste uploads (#1073), decided when it happened.
    upload: Option<reader_ui_state::UploadDecision>,
    /// Edit-tracked position inside `self.input` for a deferred paste follow-up (#4532).
    tracked: Option<gpui_component::input::clipboard::TrackedPasteAnchor>,
}

impl Target {
    pub(super) fn upload_decision(&self) -> Option<reader_ui_state::UploadDecision> {
        self.upload
    }

    fn files_saved(&self, paths: &[PathBuf], window: &mut Window, cx: &mut App) {
        if let Some(reader) = self.reader.upgrade() {
            reader.update(cx, |reader, cx| {
                if reader.vault_root == self.root {
                    reader.publish_saved_attachments(paths, window, cx);
                }
            });
        }
    }
    /// The editor to insert into now: the one pasted into while its session
    /// lasts, else the same note's current editor. `None` once the note is
    /// no longer being edited (left for Reader, another note, parked).
    pub(super) fn live(&self, cx: &App) -> Option<Entity<EditorState>> {
        let reader = self.reader.upgrade()?;
        let editing = reader.read(cx).pane.editing.as_ref()?;
        let same_note = self
            .path
            .as_deref()
            .is_some_and(|path| editing.store.path() == path);
        // A drop's place belongs to the editor it was dropped on (#1615): a
        // reopened editor of the same note gets nothing.
        (editing.input == self.input || (same_note && !self.drop)).then(|| editing.input.clone())
    }

    pub(super) fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Release the edit-tracked paste anchor when a follow-up fails, is
    /// declined, or is cancelled without inserting anything (#4532).
    fn release_tracked(&self, cx: &mut App) {
        if let Some(id) = self.tracked {
            self.input.update(cx, |state, _| {
                state.release_paste_anchor(id);
            });
        }
    }

    /// #1073: as [`Self::upload_inserted`], but only tracked now; the caller
    /// starts it later.
    fn track_inserted(
        &self,
        region: &Region,
        saved: &[PathBuf],
        window: &mut Window,
        cx: &mut App,
    ) -> Option<super::paste_upload::Pending> {
        let input = self.live(cx)?;
        let text = input.read(cx).value().to_string();
        let span = region.locate(&text)?;
        super::paste_upload::track(self.clone(), &input, span, saved, window, cx)
    }

    /// #1073: after text went into this note at `region`, upload the saved
    /// files it links (only when the setting is on). Never another note.
    fn upload_inserted(
        &self,
        region: &Region,
        saved: &[PathBuf],
        window: &mut Window,
        cx: &mut App,
    ) {
        if saved.is_empty() {
            return;
        }
        let Some(input) = self.live(cx) else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let Some(span) = region.locate(&text) else {
            return;
        };
        super::paste_upload::start(self.clone(), &input, span, saved, window, cx);
    }
}

/// Why a background result was not inserted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Missed {
    /// The note is no longer being edited (or its editor is read-only).
    Closed,
    /// #1615: a block drop's place in the note could no longer be found.
    Moved,
}

/// Say why a background result was not inserted, naming what was saved.
fn not_inserted(missed: Missed, drop: bool, saved: &str, window: &mut Window, cx: &mut App) {
    match missed {
        Missed::Closed => note_closed(saved, window, cx),
        Missed::Moved => {
            let kind = if drop { "drop" } else { "paste" };
            let text = if saved.is_empty() {
                format!("The note changed where the {kind} went, so nothing was inserted.")
            } else {
                format!(
                    "The note changed where the {kind} went, so nothing was inserted. Saved: {saved}"
                )
            };
            reader_toast::error(text, window, cx);
        }
    }
}

/// A background result that found no editor for its note: say so, and name
/// what was saved so it can still be linked by hand.
fn note_closed(saved: &str, window: &mut Window, cx: &mut App) {
    let text = if saved.is_empty() {
        "The note was closed before the paste finished, so nothing was inserted.".to_string()
    } else {
        format!("The note was closed before the paste finished, so nothing was inserted. Saved: {saved}")
    };
    reader_toast::error(text, window, cx);
}

impl Reader {
    /// Present only actual completed files, after the existing paste guards.
    pub(super) fn publish_saved_attachments(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pasted_attachments_saved(paths, cx);
        reader_toast::saved_attachments(&self.vault_root, paths, window, cx);
    }

    /// Paste as Plain Text and Paste as Titled Link, from keys and menus.
    pub(super) fn paste_with_mode(
        &mut self,
        mode: PasteMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.pane.editing.as_ref() else {
            cx.propagate();
            return;
        };
        if !editing.is_editor_focused(window, cx) {
            cx.propagate();
            return;
        }
        let input = editing.input.clone();
        let live_host_active = editing.live_preview.enabled && editing.markdown;
        input.update(cx, |state, cx| {
            if live_host_active {
                state.paste_with_mode_for_host(mode, window, cx);
            } else {
                state.paste_with_mode(mode, window, cx);
            }
        });
    }

    /// Explicit "Paste as Markdown from Jira" (#3291): always converts
    /// clipboard text from Jira Server/DC wiki markup to Markdown.
    pub(crate) fn paste_from_jira(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.source_input() else {
            cx.propagate();
            return;
        };
        if !self.pane.editing.as_ref().is_some_and(|e| e.markdown) {
            return;
        }
        let raw = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .or_else(|| {
                cx.try_global::<crate::note_paste::ManagedNoteClipboard>()
                    .and_then(
                        |clipboard| match clipboard.0.read_chat_offer_in_command(cx) {
                            Ok(crate::note_paste::offer::PasteOffer::Text(text)) => Some(text),
                            _ => None,
                        },
                    )
            });
        let Some(raw) = raw.filter(|text| !text.is_empty()) else {
            reader_toast::error("Nothing to paste: the clipboard has no text.", window, cx);
            return;
        };
        let converted = okilum_paste::jira_to_markdown(&raw);
        let block = converted.contains('\n')
            || converted.starts_with('#')
            || converted.starts_with('>')
            || converted.starts_with("---")
            || converted.starts_with('|');
        let (source, sel) = {
            let state = input.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let fitted =
            crate::note_paste::context::fit_markdown(&converted, block, &source, sel.clone());
        let pasted = input.update(cx, |state, cx| {
            state.paste_source_range(sel, &fitted, window, cx)
        });
        if let Some(editing) = self.pane.editing.as_ref().filter(|_| pasted) {
            editing.reveal_caret(cx);
        }
    }

    /// Files dropped onto the note: the same router as a paste of their
    /// URLs, at the drop point or the end of the note if layout is unavailable.
    /// Dropped text, rich text, URLs and image data (#1615): the same router
    /// as a paste of them.
    pub(crate) fn drop_on_editor(
        &mut self,
        dropped: Dropped,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.pane.editing.as_ref() else {
            return;
        };
        if dropped.is_empty() {
            return;
        }
        let input = editing.input.clone();
        let position = window.mouse_position();
        let at = if editing.live_host_painted() {
            use okilum_shell_editor::live_preview_host::SourceHit;
            editing
                .live_host
                .read(cx)
                .drop_target(position, cx)
                .map(|hit| match hit {
                    SourceHit::Text(offset) => DropAt::Inline(offset),
                    SourceHit::Block(offset) => DropAt::Block(offset),
                })
        } else {
            input
                .read(cx)
                .source_offset_for_point(position)
                .map(DropAt::Inline)
        }
        .unwrap_or_else(|| DropAt::Block(input.read(cx).text().len()));
        self.route_dropped(input, dropped, at, window, cx);
    }

    /// #1615: files dropped onto the rendered note. The note switches to
    /// Edit and they go in at the start of the block under the pointer, as
    /// their own paragraph (the end of the note below the last block). A
    /// note that cannot be edited explains why, as Edit does.
    pub(crate) fn drop_on_reader(
        &mut self,
        dropped: Dropped,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dropped.is_empty() || self.pane.editing.is_some() {
            return;
        }
        let block = self.reader_block_at(window.mouse_position(), cx);
        let rendered = self.pane.note_source.clone();
        // The revision the Reader showed: the editor may open a recovered
        // draft that differs from it.
        let shown = self.pane.note_canonical_source.clone();
        self.toggle_source(window, cx);
        let Some(input) = self.source_input() else {
            return;
        };
        diagnostic_error!("Drop: onto the Reader, block={block:?}");
        // The block is placed in the revision the Reader showed, then found
        // in the editor's text by its own unique text (a recovered draft may
        // have the sections moved). Mapping parses the note, so it runs off
        // the UI thread (as place_editor_at_reader does); text edited
        // meanwhile is followed by an anchor, never by the old line number.
        let (snapshot, stamp) = {
            let state = input.read(cx);
            (state.value().to_string(), state.source_stamp())
        };
        cx.spawn_in(window, async move |this, cx| {
            let (snapshot, offset) = cx
                .background_executor()
                .spawn(async move {
                    let offset = shown_block_offset(shown.as_deref(), &snapshot, &rendered, block);
                    (snapshot, offset)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this
                    .pane
                    .editing
                    .as_ref()
                    .is_none_or(|editing| editing.input != input)
                {
                    diagnostic_error!("Drop: not inserted (the editor closed first)");
                    return;
                }
                let Some(offset) = offset else {
                    // The Reader's blocks and the note's no longer match (a
                    // rewritten note): the block cannot be told reliably.
                    diagnostic_error!("Drop: not inserted (block {block:?} has no source line)");
                    reader_toast::error(
                        "Okilum couldn’t tell where that block starts in the note, so nothing \
                         was inserted. Drop it in Edit at the place you want.",
                        window,
                        cx,
                    );
                    return;
                };
                let offset = {
                    let state = input.read(cx);
                    if state.source_stamp() == stamp {
                        Some(offset)
                    } else {
                        Anchor::at_block(&snapshot, offset).locate_block(state.value().as_ref())
                    }
                };
                let Some(offset) = offset else {
                    diagnostic_error!("Drop: not inserted (the note changed at the drop point)");
                    reader_toast::error(
                        "The note changed where the drop went, so nothing was inserted.",
                        window,
                        cx,
                    );
                    return;
                };
                this.route_dropped(input, dropped, DropAt::Block(offset), window, cx);
            });
        })
        .detach();
    }

    /// The rendered block under `position`: the first laid-out block that
    /// ends below it. `None` below the last block.
    fn reader_block_at(&self, position: Point<Pixels>, cx: &App) -> Option<usize> {
        let content = self.pane.content.read(cx);
        let list = content.list_state();
        let count = list.item_count();
        (list.logical_scroll_top().item_ix..count)
            .map_while(|ix| list.bounds_for_item(ix).map(|bounds| (ix, bounds)))
            .find(|(_, bounds)| position.y < bounds.bottom())
            .map(|(ix, _)| ix)
    }

    fn route_dropped(
        &mut self,
        input: Entity<EditorState>,
        dropped: Dropped,
        at: DropAt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match dropped {
            Dropped::Files(paths) => {
                let failure = "The dropped files couldn’t be read.";
                self.route_drop(input, &DroppedFiles(paths), at, failure, window, cx)
            }
            Dropped::Data(data) => {
                let failure = "The dropped content couldn’t be read.";
                self.route_drop(input, &DroppedData(data), at, failure, window, cx)
            }
        }
    }

    /// Route a drop through the paste router and insert it.
    fn route_drop(
        &mut self,
        input: Entity<EditorState>,
        board: &impl crate::note_paste::offer::Pasteboard,
        at: DropAt,
        failure: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plain_file = self
            .pane
            .file_preview
            .as_ref()
            .is_some_and(|p| reader_delimited::editable(&p.rel));
        let note_rel = (!plain_file).then(|| self.selected_file().to_owned());
        let original = input.read(cx).value().to_string();
        // Never insert into a painted metadata leaf, including the closing
        // delimiter of a metadata-only note without a final newline.
        let (DropAt::Inline(offset) | DropAt::Block(offset)) = at;
        let at = if self
            .pane
            .editing
            .as_ref()
            .is_some_and(|editing| editing.live_host_painted())
            && okilum_core::source_fences::frontmatter_range(&original)
                .is_some_and(|range| range.contains(&offset) || range.end == original.len())
        {
            DropAt::Block(original.len())
        } else {
            at
        };
        let source = original.clone();
        let (source, offset, slot) = match at {
            DropAt::Inline(offset) => (source, offset, None),
            DropAt::Block(offset) => {
                let slot = BlockSlot::new(&source, offset);
                (
                    slot.routing_source(&source),
                    slot.route_offset(),
                    Some(slot),
                )
            }
        };
        let stamp = attachments::stamp_now();
        let attachment_folder = crate::reader_ui_state::attachment_folder(&self.vault_root, cx);
        let context = RouteContext {
            // A plain file takes the paths as text.
            mode: if plain_file {
                router::Mode::Plain
            } else {
                router::Mode::Smart
            },
            source: &source,
            selection: offset..offset,
            vault_root: &self.vault_root,
            note_rel: note_rel.as_deref(),
            stamp: &stamp,
            image_options: crate::reader_ui_state::image_import_options(cx),
            ask_above: crate::note_paste::ask_above_bytes(cx),
            attachment_folder: attachment_folder.as_deref(),
        };
        let started = std::time::Instant::now();
        match router::route(board, &context) {
            Ok(mut routed) => {
                diagnostic_error!(
                    "Drop: route={:?} offset={} block={} follow_up={} ms={:.1} {}",
                    routed.route,
                    offset,
                    slot.is_some(),
                    routed.follow_up.is_some(),
                    started.elapsed().as_secs_f64() * 1000.0,
                    routed.detail
                );
                // Rich text with remote images: they are downloaded first and
                // the text goes in once, with them, so one Undo restores the
                // note (a paste replaces them after inserting it).
                if routed.insert.is_some()
                    && matches!(routed.follow_up, Some(FollowUp::RemoteImages { .. }))
                {
                    let text = routed.insert.take().unwrap_or_default();
                    let Some(FollowUp::RemoteImages {
                        images,
                        folder,
                        vault_root,
                        stamp,
                        image_options,
                        saved,
                        admission,
                        ..
                    }) = routed.follow_up.take()
                    else {
                        return;
                    };
                    self.publish_saved_attachments(&routed.saved_files, window, cx);
                    if let Some(notice) = routed.notice {
                        show_notice(&notice, window, cx);
                    }
                    let (at, is_slot) = slot.map_or((offset, false), |slot| (slot.at, true));
                    let target = self.follow_up_target(input, is_slot, true, cx);
                    download_then_insert(
                        target,
                        if is_slot {
                            Anchor::at_block(&original, at)
                        } else {
                            Anchor::at(&original, at)
                        },
                        Pending::Prepared(text),
                        images,
                        Downloads {
                            folder,
                            vault_root,
                            stamp,
                            image_options,
                        },
                        Leftovers::new(admission, saved),
                        routed.saved_files.clone(),
                        window,
                        cx,
                    );
                    return;
                }
                let (offset, pending_slot) = match slot {
                    // One edit: the slot's empty line with the routed text in
                    // it, which is the routing source the anchors were taken on.
                    Some(slot) if routed.insert.is_some() => {
                        routed.insert = Some(slot.edit(routed.insert.as_deref().unwrap_or("")));
                        (slot.at, false)
                    }
                    // Only a background result (copied files, a saved image,
                    // converted rich text): nothing goes in now. The result
                    // takes the slot in one edit when it is ready; a Cancel
                    // leaves the note as it was.
                    Some(slot) => {
                        if let Some(follow_up) = routed.follow_up.as_mut() {
                            retarget(follow_up, Anchor::at_block(&original, slot.at));
                        }
                        (slot.at, true)
                    }
                    None => (offset, false),
                };
                self.apply_routed(input, routed, offset, pending_slot, window, cx);
            }
            Err(error) => {
                diagnostic_error!("Drop: not inserted ({error:?})");
                reader_toast::error(failure, window, cx);
            }
        }
    }

    /// Insert a routed result at `offset` (a drop) and start its follow-up;
    /// `slot`: the follow-up's result goes in as a block drop's paragraph.
    fn apply_routed(
        &mut self,
        input: Entity<EditorState>,
        routed: Routed,
        offset: usize,
        slot: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.publish_saved_attachments(&routed.saved_files, window, cx);
        // #1073: remote image downloads replace text inside this insert, so
        // its upload is decided and tracked now but runs after them.
        let downloads = matches!(routed.follow_up, Some(FollowUp::RemoteImages { .. }));
        let mut upload_after = None;
        if let Some(text) = &routed.insert {
            let inserted = input.update(cx, |state, cx| {
                state.replace_source_range(offset..offset, text, window, cx)
            });
            if inserted {
                // Exactly the dropped text, in this note.
                let target = self.follow_up_target(input.clone(), false, true, cx);
                let span = offset..offset + text.len();
                if downloads {
                    upload_after = super::paste_upload::track(
                        target,
                        &input,
                        span,
                        &routed.saved_files,
                        window,
                        cx,
                    );
                } else {
                    super::paste_upload::start(
                        target,
                        &input,
                        span,
                        &routed.saved_files,
                        window,
                        cx,
                    );
                }
            }
        }
        if let Some(notice) = routed.notice {
            show_notice(&notice, window, cx);
        }
        if let Some(follow_up) = routed.follow_up {
            // Only drops come here.
            self.run_follow_up(input, follow_up, slot, true, None, upload_after, window, cx);
        }
    }

    /// The note a paste into `input` belongs to, for its background results.
    pub(super) fn paste_target(&self, input: Entity<EditorState>, cx: &Context<Self>) -> Target {
        self.follow_up_target(input, false, false, cx)
    }

    /// Start the background part of a paste. `upload_after` is the paste's
    /// upload (#1073), tracked since the insert; remote image downloads add
    /// their links to it and start it once they are done, never alongside.
    pub(crate) fn run_paste_follow_up(
        &mut self,
        input: Entity<EditorState>,
        follow_up: FollowUp,
        tracked: Option<gpui_component::input::clipboard::TrackedPasteAnchor>,
        upload_after: Option<super::paste_upload::Pending>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_follow_up(
            input,
            follow_up,
            false,
            false,
            tracked,
            upload_after,
            window,
            cx,
        );
    }

    /// The editor a background result goes into.
    fn follow_up_target(
        &self,
        input: Entity<EditorState>,
        slot: bool,
        drop: bool,
        cx: &Context<Self>,
    ) -> Target {
        let path = self
            .pane
            .editing
            .as_ref()
            .filter(|editing| editing.input == input)
            .map(|editing| editing.store.path().to_path_buf());
        Target {
            reader: cx.entity().downgrade(),
            input,
            root: self.vault_root.clone(),
            path,
            drop,
            slot,
            // Read at the paste: later background results carry it.
            upload: reader_ui_state::upload_decision(cx),
            tracked: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_follow_up(
        &mut self,
        input: Entity<EditorState>,
        follow_up: FollowUp,
        slot: bool,
        drop: bool,
        tracked: Option<gpui_component::input::clipboard::TrackedPasteAnchor>,
        upload_after: Option<super::paste_upload::Pending>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut input = self.follow_up_target(input, slot, drop, cx);
        input.tracked = tracked;
        match follow_up {
            FollowUp::Files { plan, anchor } => {
                if plan.ask {
                    ask_then_copy(input, plan, anchor, window, cx);
                } else {
                    copy_files(input, plan, anchor, window, cx);
                }
            }
            FollowUp::Title { url, anchor } => fetch_title(input, url, anchor, window, cx),
            FollowUp::Image {
                image,
                vault_root,
                note_rel,
                stamp,
                image_options,
                attachment_folder,
                anchor,
            } => {
                let work = move || {
                    attachments::save_pasted_image_with_folder(
                        &vault_root,
                        &note_rel,
                        &image,
                        &stamp,
                        image_options,
                        attachment_folder.as_deref(),
                    )
                    .map(|saved| (saved.embed, saved.paths))
                    .map_err(|error| error.user_text())
                };
                run_job(input, anchor, "Saving the pasted image…", work, window, cx);
            }
            FollowUp::RemoteImages {
                images,
                region,
                folder,
                vault_root,
                stamp,
                image_options,
                ..
            } => download_images(
                input,
                images,
                region,
                folder,
                vault_root,
                stamp,
                image_options,
                upload_after,
                window,
                cx,
            ),
            FollowUp::Rich { job, anchor } => convert_in_background(input, job, anchor, window, cx),
        }
    }
}

pub(super) fn show_notice(notice: &router::Notice, window: &mut Window, cx: &mut App) {
    if notice.error {
        reader_toast::error(notice.text.clone(), window, cx);
    } else {
        reader_toast::transient(notice.text.clone(), window, cx);
    }
}

/// Above the size threshold: Copy into vault, Link to original file, or
/// Cancel.
fn ask_then_copy(
    input: Target,
    plan: FilePlan,
    anchor: Anchor,
    window: &mut Window,
    cx: &mut Context<Reader>,
) {
    let largest = plan
        .items
        .iter()
        .filter(|item| matches!(item.action, FileAction::Copy { .. }))
        .max_by_key(|item| item.size);
    let message = match (plan.copies(), largest) {
        (1, Some(item)) => format!(
            "Copy “{}” ({}) into the vault?",
            item.source
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            files::size_text(item.size)
        ),
        (count, _) => format!(
            "Copy {count} files ({}) into the vault?",
            files::size_text(plan.copy_bytes)
        ),
    };
    let detail = "A copy goes into the attachment folder and syncs with the vault. \
                  A link to the original file works only on this computer.";
    let answer = window.prompt(
        PromptLevel::Info,
        &message,
        Some(detail),
        &["Copy into Vault", "Link to Original File", "Cancel"],
        cx,
    );
    cx.spawn_in(window, async move |_, cx| {
        let choice = answer.await.ok();
        let _ = cx.update(|window, cx| match choice {
            Some(0) => copy_files(input, plan, anchor, window, cx),
            Some(1) => {
                let text = plan
                    .items
                    .iter()
                    .map(|item| match &item.action {
                        FileAction::Link { text } => text.clone(),
                        FileAction::Copy { .. } => files::original_link(&item.source),
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let block = plan.items.len() > 1;
                if let Err(missed) =
                    insert_at_anchor(&input, &anchor, &text, block, false, window, cx)
                {
                    not_inserted(missed, input.drop, "", window, cx);
                }
            }
            _ => {
                input.release_tracked(cx);
                diagnostic_error!("Paste: file copy cancelled");
            }
        });
    })
    .detach();
}

/// Copy the plan's files in the background, then insert every link at once.
fn copy_files(input: Target, plan: FilePlan, anchor: Anchor, window: &mut Window, cx: &mut App) {
    let total = plan.copy_bytes.max(1);
    let done = Arc::new(AtomicU64::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let label = if plan.copies() == 1 {
        "Copying the file into the vault".to_string()
    } else {
        format!("Copying {} files into the vault", plan.copies())
    };
    progress_toast(label, done.clone(), total, finished.clone(), window, cx);
    let started = std::time::Instant::now();
    let work_plan = plan.clone();
    let progress = done.clone();
    let task = cx.background_executor().spawn(async move {
        // The vault's names before the copies, so a copy's link is its path
        // when its name alone would also match another file.
        let _admission = match okilum_write_authority::operation(&work_plan.vault_root) {
            Ok(admission) => admission,
            Err(error) => {
                return (
                    vec![None; work_plan.copies()],
                    vec![error.to_string()],
                    vec![],
                );
            }
        };
        let existing = files::vault_names(&work_plan.vault_root);
        let mut copied = Vec::new();
        let mut errors = Vec::new();
        let mut saved_files = Vec::new();
        let mut base = 0u64;
        for item in &work_plan.items {
            let FileAction::Copy { file_name, folder } = &item.action else {
                continue;
            };
            let result = crate::note_paste::image_import::import_file(
                &item.source,
                &work_plan.vault_root,
                folder,
                file_name,
                work_plan.image_options,
            )
            .and_then(|imported| match imported {
                Some(saved) => Ok((saved.name, saved.paths)),
                None => files::copy_into(
                    &item.source,
                    &work_plan.vault_root,
                    folder,
                    file_name,
                    &mut |n| progress.store(base + n, Ordering::Relaxed),
                )
                .map(|name| {
                    let paths = vec![folder.join(&name)];
                    (name, paths)
                })
                .map_err(|error| error.user_text(file_name)),
            });
            base += item.size;
            progress.store(base, Ordering::Relaxed);
            match result {
                Ok((name, paths)) => {
                    saved_files.extend(paths);
                    copied.push(Some(files::link_target(
                        &name,
                        &files::slash_path(
                            folder.strip_prefix(&work_plan.vault_root).unwrap_or(folder),
                        ),
                        &existing,
                    )));
                }
                Err(error) => {
                    errors.push(error);
                    copied.push(None);
                }
            }
        }
        (copied, errors, saved_files)
    });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let (copied, errors, saved_files) = task.await;
        finished.store(true, Ordering::Relaxed);
        diagnostic_error!(
            "Paste: copied {} of {} files, {} bytes, ms={}",
            copied.iter().filter(|c| c.is_some()).count(),
            copied.len(),
            plan.copy_bytes,
            started.elapsed().as_millis()
        );
        let _ = cx.update_window(handle, |_, window, cx| {
            input.files_saved(&saved_files, window, cx);
            let links = files::links(&plan, &copied);
            if !links.is_empty() {
                let block = links.len() > 1;
                let text = links.join("\n");
                match insert_at_anchor(&input, &anchor, &text, block, false, window, cx) {
                    Ok(region) => input.upload_inserted(&region, &saved_files, window, cx),
                    Err(missed) => not_inserted(missed, input.drop, &links.join("  "), window, cx),
                }
            } else {
                input.release_tracked(cx);
            }
            if !errors.is_empty() {
                reader_toast::error(errors.join("\n"), window, cx);
            }
        });
    })
    .detach();
}

/// Run `work` in the background and insert its text at `anchor`.
fn run_job(
    input: Target,
    anchor: Anchor,
    label: &'static str,
    work: impl FnOnce() -> Result<(String, Vec<PathBuf>), String> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let finished = Arc::new(AtomicBool::new(false));
    progress_toast(
        label.to_string(),
        Arc::new(AtomicU64::new(0)),
        0,
        finished.clone(),
        window,
        cx,
    );
    let task = cx.background_executor().spawn(async move { work() });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let result = task.await;
        finished.store(true, Ordering::Relaxed);
        let _ = cx.update_window(handle, |_, window, cx| match result {
            Ok((text, files)) => {
                input.files_saved(&files, window, cx);
                match insert_at_anchor(&input, &anchor, &text, false, false, window, cx) {
                    Ok(region) => input.upload_inserted(&region, &files, window, cx),
                    Err(missed) => not_inserted(missed, input.drop, &text, window, cx),
                }
            }
            Err(text) => {
                input.release_tracked(cx);
                reader_toast::error(text, window, cx);
            }
        });
    })
    .detach();
}

/// Paste as Titled Link without a title on the clipboard: the page title,
/// fetched in the background, replaces the bare URL if it is still intact.
fn fetch_title(input: Target, url: String, anchor: Anchor, window: &mut Window, cx: &mut App) {
    let fetched_url = url.clone();
    let task = cx
        .background_executor()
        .spawn(async move { fetch::page_title(&fetched_url) });
    let handle = window.window_handle();
    let started = std::time::Instant::now();
    cx.spawn(async move |cx| {
        let title = task.await;
        diagnostic_error!(
            "Paste: title fetch {} ms={}",
            if title.is_some() { "found" } else { "failed" },
            started.elapsed().as_millis()
        );
        let Some(title) = title else {
            let _ = cx.update_window(handle, |_, _, cx| {
                input.release_tracked(cx);
            });
            return;
        };
        let _ = cx.update_window(handle, |_, window, cx| {
            let Some(live_input) = input.live(cx) else {
                input.release_tracked(cx);
                return;
            };
            let tracked = (live_input == input.input)
                .then_some(input.tracked)
                .flatten();
            live_input.update(cx, |state, cx| {
                let current = state.value().to_string();
                // Only the URL as pasted: one the user extended stays as typed.
                let at = if let Some(id) = tracked {
                    use gpui_component::input::clipboard::TrackedAnchorResolution;
                    match state.take_paste_anchor(id) {
                        Some(TrackedAnchorResolution::Exact(range)) => (current.get(range.clone())
                            == Some(url.as_str())
                            && title::url_ends_before(&current[range.end..]))
                        .then_some(range.start),
                        Some(TrackedAnchorResolution::FallbackSearch {
                            old_text,
                            old_offset,
                        }) => Anchor::at(old_text.as_ref(), old_offset)
                            .locate_text(&current, &url)
                            .filter(|at| title::url_ends_before(&current[at + url.len()..])),
                        Some(TrackedAnchorResolution::Deleted) | None => None,
                    }
                } else {
                    anchor
                        .locate_text(&current, &url)
                        .filter(|at| title::url_ends_before(&current[at + url.len()..]))
                };
                if let Some(at) = at {
                    let link = title::markdown_link(&title, &url);
                    state.set_inserting_paste_anchor(tracked);
                    state.replace_source_range(at..at + url.len(), &link, window, cx);
                    state.set_inserting_paste_anchor(None);
                }
            });
        });
    })
    .detach();
}

/// Insert finished text where the paste was; at the caret, with a toast,
/// when that place can no longer be found. `markdown`: converted Markdown,
/// fitted like a paste of it (blank lines around a block). The region of the
/// inserted text, if it went in; otherwise why not ([`Missed`]), and the
/// caller says so.
fn insert_at_anchor(
    target: &Target,
    anchor: &Anchor,
    text: &str,
    block: bool,
    markdown: bool,
    window: &mut Window,
    cx: &mut App,
) -> Result<Region, Missed> {
    let Some(input) = target.live(cx) else {
        target.release_tracked(cx);
        diagnostic_error!(
            "Paste: background result not inserted (the note is no longer being edited)"
        );
        return Err(Missed::Closed);
    };
    let current = input.read(cx).value().to_string();
    // Prefer the edit-tracked position inside the same editor (#4532); fall
    // back to text-context search on note reload / whole-block rewrite, or
    // when the place cannot be tracked (drops, or a reopened editor).
    let same_editor = input == target.input;
    let located = if same_editor {
        if let Some(id) = target.tracked {
            use gpui_component::input::clipboard::TrackedAnchorResolution;
            match input.update(cx, |state, _| state.take_paste_anchor(id)) {
                Some(TrackedAnchorResolution::Exact(r)) => Some(r.start),
                Some(TrackedAnchorResolution::FallbackSearch {
                    old_text,
                    old_offset,
                }) => Anchor::at(old_text.as_ref(), old_offset).locate(&current),
                Some(TrackedAnchorResolution::Deleted) | None => None,
            }
        } else if target.slot {
            anchor.locate_block(&current)
        } else {
            anchor.locate(&current)
        }
    } else if target.slot {
        anchor.locate_block(&current)
    } else {
        anchor.locate(&current)
    };
    let Some(at) = located else {
        diagnostic_error!(
            "{}: background result not inserted (the target place is gone)",
            if target.drop { "Drop" } else { "Paste" }
        );
        return Err(Missed::Moved);
    };
    let inserting_id = same_editor.then_some(target.tracked).flatten();
    let region = input.update(cx, |state, cx| {
        let current = state.value().to_string();
        // Typed at the paste position meanwhile: on its own line, not glued
        // to the typed text (`![[clip.mov]]# Trip`). Do not treat another
        // follow-up's link inserted at the same spot as user typing.
        let followed_by_link = current
            .get(at..)
            .is_some_and(|rest| rest.starts_with("[[") || rest.starts_with("![["));
        let block = block || (!followed_by_link && anchor.typed_at(&current, at));
        // A block drop (#1615): fitted to an empty line before the block,
        // then that line and the text go in as one edit.
        let slot = target.slot.then(|| BlockSlot::new(&current, at));
        let (context, fit_at) = match &slot {
            Some(slot) => (slot.routing_source(&current), slot.route_offset()),
            None => (current.clone(), at),
        };
        let fitted = if markdown {
            crate::note_paste::context::fit_markdown(text, block, &context, fit_at..fit_at)
        } else {
            crate::note_paste::context::fit(text, block, &context, fit_at..fit_at)
        };
        let (at, edit, text_at) = match &slot {
            Some(slot) => (slot.at, slot.edit(&fitted), slot.at + slot.before.len()),
            None => (at, fitted.clone(), at),
        };
        state.set_inserting_paste_anchor(inserting_id);
        let inserted = state.replace_source_range(at..at, &edit, window, cx);
        state.set_inserting_paste_anchor(None);
        if !inserted {
            diagnostic_error!("Paste: background result not inserted (the editor is read-only)");
        }
        inserted.then(|| Region::at(state.value().as_ref(), text_at, fitted.len()))
    });
    region.ok_or(Missed::Closed)
}

/// Rich text too large for the UI thread (#1611): converted (and its
/// `data:`/`file://` images saved) in the background, then inserted at the
/// paste position; its remote images are downloaded after that.
fn convert_in_background(
    input: Target,
    job: RichJob,
    anchor: Anchor,
    window: &mut Window,
    cx: &mut App,
) {
    let finished = Arc::new(AtomicBool::new(false));
    progress_toast(
        "Converting the pasted text".to_string(),
        Arc::new(AtomicU64::new(0)),
        0,
        finished.clone(),
        window,
        cx,
    );
    let vault_root = job.vault_root.clone();
    let stamp = job.stamp.clone();
    let image_options = job.image_options;
    let html_bytes = job.html.len();
    let started = std::time::Instant::now();
    let task = cx
        .background_executor()
        .spawn(async move { router::run_rich_job(job) });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let mut done = task.await;
        finished.store(true, Ordering::Relaxed);
        diagnostic_error!(
            "Paste: background rich text bytes={html_bytes} inserted={} convert_ms={:.1} \
             images_saved={} images_failed={} images_deferred={} images_remote={} ms={}",
            done.text.len(),
            done.convert_ms,
            done.saved,
            done.failed,
            done.deferred,
            done.remote.len(),
            started.elapsed().as_millis()
        );
        // Its saved images, removed again if the text never goes in: by the
        // window update, or here when the window is gone.
        // #1073: the same files upload once the text is in.
        let files = done.files.clone();
        let pending_leftovers: PendingLeftovers = std::rc::Rc::new(std::cell::RefCell::new(Some(
            Leftovers::new(done.admission.take(), std::mem::take(&mut done.files)),
        )));
        let taken = pending_leftovers.clone();
        let shown = cx.update_window(handle, move |_, window, cx| {
            let leftovers = taken.borrow_mut().take().unwrap_or_default();
            if done.text.is_empty() {
                input.release_tracked(cx);
                return;
            }
            if let Some(refusal) = done.refusal.take() {
                reader_toast::error(refusal, window, cx);
            } else if done.failed > 0 {
                reader_toast::transient(router::failed_images_text(done.failed), window, cx);
            }
            if let (true, false, Some(folder)) =
                (input.drop, done.remote.is_empty(), done.folder.clone())
            {
                // A drop: its remote images first, then the text once.
                download_then_insert(
                    input,
                    anchor,
                    Pending::Fit {
                        text: done.text,
                        block: done.block,
                        markdown: done.markdown,
                    },
                    done.remote,
                    Downloads {
                        folder,
                        vault_root,
                        stamp,
                        image_options,
                    },
                    leftovers,
                    Vec::new(),
                    window,
                    cx,
                );
                return;
            }
            let region = insert_at_anchor(
                &input,
                &anchor,
                &done.text,
                done.block,
                done.markdown,
                window,
                cx,
            );
            let region = match region {
                // In the note: its saved images stay.
                Ok(region) => {
                    drop(leftovers);
                    region
                }
                Err(missed) => {
                    // Not inserted: its saved images would be linked from nowhere.
                    let kept = leftovers.remove();
                    not_inserted(missed, input.drop, &kept, window, cx);
                    return;
                }
            };
            // #1073: the images saved from `data:`/`file://` sources upload
            // now, or after the remote downloads that rewrite this region;
            // either way their links are tracked from this insert on.
            let upload_after = if done.remote.is_empty() {
                input.upload_inserted(&region, &files, window, cx);
                None
            } else {
                input.track_inserted(&region, &files, window, cx)
            };
            if let (Some(folder), false) = (done.folder, done.remote.is_empty()) {
                download_images(
                    input,
                    done.remote,
                    region,
                    folder,
                    vault_root,
                    stamp,
                    image_options,
                    upload_after,
                    window,
                    cx,
                );
            }
        });
        if shown.is_err() {
            window_gone(&pending_leftovers);
        }
    })
    .detach();
}

/// Download the remote images of pasted rich text (#1611), at most
/// [`download::PARALLEL`] at a time, and replace each one's `![alt](url)`
/// inside the pasted text with the saved file's embed as it arrives. Text the
/// user changed is left alone (the remote image stays), and so is a failed
/// download; a file whose text is gone is removed again. With the upload
/// setting on at paste time (#1073), `upload_after` tracks each embed written
/// and uploads once every download is done.
/// every download is done.
#[allow(clippy::too_many_arguments)]
fn download_images(
    input: Target,
    images: Vec<RemoteImage>,
    region: Region,
    folder: PathBuf,
    vault_root: PathBuf,
    stamp: String,
    image_options: crate::note_paste::image_import::Options,
    upload_after: Option<super::paste_upload::Pending>,
    window: &mut Window,
    cx: &mut App,
) {
    let total = images.len();
    if total == 0 {
        if let Some(upload) = upload_after {
            upload.start(cx);
        }
        return;
    }
    let done = Arc::new(AtomicU64::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let label = if total == 1 {
        "Downloading the pasted image".to_string()
    } else {
        format!("Downloading {total} pasted images")
    };
    progress_toast(
        label,
        done.clone(),
        total as u64,
        finished.clone(),
        window,
        cx,
    );
    let images = Arc::new(images);
    let receiver = spawn_downloads(
        images.clone(),
        Downloads {
            folder,
            vault_root,
            stamp,
            image_options,
        },
        cx,
    );
    let handle = window.window_handle();
    let started = std::time::Instant::now();
    cx.spawn(async move |cx| {
        let mut region = region;
        let mut save_error = None;
        let (mut saved, mut failed, mut replaced) = (0usize, 0usize, 0usize);
        // #1073: tracks each embed as it is written, uploads at the end.
        let upload = upload_after;
        while let Ok((index, result)) = receiver.recv().await {
            done.fetch_add(1, Ordering::Relaxed);
            let image = &images[index];
            let (target, name) = match result {
                Ok(saved) => saved,
                Err(error) => {
                    failed += 1;
                    diagnostic_error!("Paste: image download failed ({error})");
                    if let DownloadError::Save(message) = error {
                        save_error.get_or_insert(message);
                    }
                    continue;
                }
            };
            saved += 1;
            let embed = files::wikilink(&target);
            let hits = cx
                .update_window(handle, |_, window, cx| {
                    // The note closed: no editor to put the image in.
                    let Some(input) = input.live(cx) else {
                        return 0;
                    };
                    let hits = input.update(cx, |state, cx| {
                        let before = state.value().to_string();
                        let hits = region.occurrences(&before, &image.placeholder);
                        for hit in hits.iter().rev() {
                            if !state.replace_source_range(hit.clone(), &embed, window, cx) {
                                // Read-only: nothing was replaced.
                                return Vec::new();
                            }
                        }
                        if !hits.is_empty() {
                            let after = state.value().to_string();
                            region = region.after_replacing(&before, &hits, &embed, &after);
                        }
                        hits
                    });
                    // #1073: the embeds just written, at their exact places,
                    // in the editor the paste's upload follows.
                    if let Some(upload) = upload.as_ref().filter(|u| u.input() == &input) {
                        for (k, hit) in hits.iter().enumerate() {
                            let start = hit.start + k * embed.len() - k * hit.len();
                            upload.add(start..start + embed.len(), &name.paths, cx);
                        }
                    }
                    hits.len()
                })
                .unwrap_or(0);
            if hits == 0 {
                // The remote image was edited away: no file without a link.
                if let Ok(_admission) = name.admission.enter() {
                    for path in name.paths {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
            replaced += hits;
        }
        finished.store(true, Ordering::Relaxed);
        if let Some(upload) = upload {
            cx.update(|cx| upload.start(cx));
        }
        if let Some(error) = save_error {
            let _ = cx.update_window(handle, |_, window, cx| {
                reader_toast::error(error, window, cx)
            });
        }
        diagnostic_error!(
            "Paste: images downloaded={saved} failed={failed} replaced={replaced} ms={}",
            started.elapsed().as_millis()
        );
    })
    .detach();
}

/// A toast with progress for background work that takes longer than
/// [`PROGRESS_AFTER`]; removed when `finished` is set. `total == 0`: no
/// percentage.
pub(super) fn progress_toast(
    label: String,
    done: Arc<AtomicU64>,
    total: u64,
    finished: Arc<AtomicBool>,
    window: &mut Window,
    cx: &mut App,
) {
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(PROGRESS_AFTER).await;
        if finished.load(Ordering::Relaxed) {
            return;
        }
        let shown_done = done.clone();
        let key = cx.update_window(handle, |_, window, cx| {
            reader_toast::push(
                gpui_component::notification::Notification::new().content(move |_, _, _| {
                    let percent =
                        (shown_done.load(Ordering::Relaxed).min(total) * 100).checked_div(total);
                    let text = match percent {
                        Some(percent) => format!("{label}… {percent}%"),
                        None => format!("{label}…"),
                    };
                    div()
                        .debug_selector(|| "paste-progress-toast".into())
                        .text_sm()
                        .child(text)
                        .into_any_element()
                }),
                None,
                window,
                cx,
            )
        });
        let Ok(key) = key else {
            return;
        };
        while !finished.load(Ordering::Relaxed) {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            if cx
                .update_window(handle, |_, window, _| window.refresh())
                .is_err()
            {
                return;
            }
        }
        let _ = cx.update_window(handle, |_, window, cx| {
            reader_toast::remove(key, window, cx)
        });
    })
    .detach();
}

/// A drop's remote images are downloaded first; then its text goes in once,
/// each downloaded image's `![alt](url)` already replaced by its embed, so
/// the drop is one edit (one Undo). A failed download keeps its remote link.
/// Not inserted (note closed, drop point gone): the downloaded files and
/// `on_missed`'s are removed, and the toast says so. Inserted: they and
/// `saved_files` upload when the paste's upload setting says so (#1073).
#[allow(clippy::too_many_arguments)]
fn download_then_insert(
    input: Target,
    anchor: Anchor,
    pending: Pending,
    images: Vec<RemoteImage>,
    downloads: Downloads,
    leftovers: Leftovers,
    saved_files: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) {
    let total = images.len();
    let done = Arc::new(AtomicU64::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let label = if total == 1 {
        "Downloading the dropped image".to_string()
    } else {
        format!("Downloading {total} dropped images")
    };
    progress_toast(
        label,
        done.clone(),
        total as u64,
        finished.clone(),
        window,
        cx,
    );
    let images = Arc::new(images);
    let receiver = spawn_downloads(images.clone(), downloads, cx);
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let mut replacements = Vec::new();
        let mut saved = Vec::new();
        let mut failed = 0usize;
        let mut save_error = None;
        while let Ok((index, result)) = receiver.recv().await {
            done.fetch_add(1, Ordering::Relaxed);
            match result {
                Ok((target, name)) => {
                    replacements
                        .push((images[index].placeholder.clone(), files::wikilink(&target)));
                    saved.push(name);
                }
                Err(error) => {
                    failed += 1;
                    diagnostic_error!("Drop: image download failed ({error})");
                    if let DownloadError::Save(message) = error {
                        save_error.get_or_insert(message);
                    }
                }
            }
        }
        finished.store(true, Ordering::Relaxed);
        diagnostic_error!(
            "Drop: images downloaded={} failed={failed} before one insert",
            saved.len()
        );
        let replace = |text: String| {
            replacements
                .iter()
                .fold(text, |text, (placeholder, embed)| {
                    text.replace(placeholder, embed)
                })
        };
        let mut leftovers = leftovers;
        for name in saved {
            leftovers.add(Some(name.admission), name.paths);
        }
        let pending_leftovers: PendingLeftovers =
            std::rc::Rc::new(std::cell::RefCell::new(Some(leftovers)));
        let taken = pending_leftovers.clone();
        let shown = cx.update_window(handle, move |_, window, cx| {
            let leftovers = taken.borrow_mut().take().unwrap_or_default();
            let result = match pending {
                Pending::Prepared(text) => {
                    insert_prepared(&input, &anchor, &replace(text), window, cx)
                }
                Pending::Fit {
                    text,
                    block,
                    markdown,
                } => insert_at_anchor(&input, &anchor, &replace(text), block, markdown, window, cx),
            };
            match result {
                Err(missed) => {
                    let kept = leftovers.remove();
                    not_inserted(missed, input.drop, &kept, window, cx);
                }
                // In the note: its files stay, and upload (#1073).
                Ok(region) => {
                    let mut files = saved_files;
                    files.extend(leftovers.paths());
                    drop(leftovers);
                    input.upload_inserted(&region, &files, window, cx);
                    if let Some(error) = save_error {
                        reader_toast::error(error, window, cx);
                    } else if failed > 0 {
                        reader_toast::transient(router::failed_images_text(failed), window, cx);
                    }
                }
            }
        });
        if shown.is_err() {
            window_gone(&pending_leftovers);
        }
    })
    .detach();
}

/// Insert text already fitted for the drop point at `anchor`: as the
/// block's own paragraph for a block drop, as it is otherwise. A drop never
/// goes to the caret when its point is gone.
fn insert_prepared(
    target: &Target,
    anchor: &Anchor,
    text: &str,
    window: &mut Window,
    cx: &mut App,
) -> Result<Region, Missed> {
    let Some(input) = target.live(cx) else {
        return Err(Missed::Closed);
    };
    input.update(cx, |state, cx| {
        let current = state.value().to_string();
        // A block drop only while its block is still there.
        let located = if target.slot {
            anchor.locate_block(&current)
        } else {
            anchor.locate(&current)
        };
        let Some(at) = located else {
            diagnostic_error!("Drop: not inserted (the drop point is gone)");
            return Err(Missed::Moved);
        };
        let (at, edit, text_at) = if target.slot {
            let slot = BlockSlot::new(&current, at);
            (slot.at, slot.edit(text), slot.at + slot.before.len())
        } else {
            (at, text.to_string(), at)
        };
        if state.replace_source_range(at..at, &edit, window, cx) {
            Ok(Region::at(state.value().as_ref(), text_at, text.len()))
        } else {
            Err(Missed::Closed)
        }
    })
}
