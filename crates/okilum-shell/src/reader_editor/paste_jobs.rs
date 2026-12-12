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
use crate::note_paste::download::{self, DownloadError};
use crate::note_paste::files::{self, FileAction, FilePlan};
use crate::note_paste::router::{self, FollowUp, RemoteImage, RichJob, RouteContext, Routed};
use crate::note_paste::{attachments, fetch, title, DroppedData, DroppedFiles};
use gpui_component::input::clipboard::PasteMode;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// A background paste job shows its progress toast after this long.
const PROGRESS_AFTER: Duration = Duration::from_millis(300);

/// What was dropped onto a note: files, or (#1615) text, rich text, a URL or
/// image data from another application.
pub(crate) enum Dropped {
    Files(Vec<PathBuf>),
    Data(gpui::ExternalData),
}

impl From<&ExternalPaths> for Dropped {
    fn from(paths: &ExternalPaths) -> Self {
        Self::Files(paths.0.to_vec())
    }
}

impl From<&gpui::ExternalData> for Dropped {
    fn from(data: &gpui::ExternalData) -> Self {
        Self::Data(data.clone())
    }
}

impl Dropped {
    fn is_empty(&self) -> bool {
        match self {
            Self::Files(paths) => paths.is_empty(),
            Self::Data(data) => data.types().is_empty(),
        }
    }
}

/// Where a drop goes in the note's source.
#[derive(Clone, Copy, Debug)]
enum DropAt {
    /// At this offset, as a paste there (a drop onto the editor).
    Inline(usize),
    /// Before the block starting at this offset, as its own paragraph (a
    /// drop onto the rendered note, #1615).
    Block(usize),
}

/// Point a background result at `anchor` (#1615: a block drop's result
/// goes before the block in the note as it is, not into a slot).
fn retarget(follow_up: &mut FollowUp, anchor: Anchor) {
    match follow_up {
        FollowUp::Files { anchor: at, .. }
        | FollowUp::Title { anchor: at, .. }
        | FollowUp::Image { anchor: at, .. }
        | FollowUp::Rich { anchor: at, .. } => *at = anchor,
        // Remote images replace text inserted now; they never come alone.
        FollowUp::RemoteImages { .. } => {}
    }
}

/// Where a drop onto rendered block `block` goes in the editor's text
/// `opened`: placed in the revision the Reader showed (`shown`), then found
/// in `opened` by the block's unique text. `None` when the block cannot be
/// placed, or is not in the opened text as it was shown (a recovered draft
/// that changed it).
fn shown_block_offset(
    shown: Option<&str>,
    opened: &str,
    rendered: &str,
    block: Option<usize>,
) -> Option<usize> {
    let Some(shown) = shown.filter(|shown| *shown != opened) else {
        return block_drop_offset(opened, rendered, block);
    };
    if block.is_none() {
        // Below the last block: the end of the note.
        return Some(opened.len());
    }
    let at = block_drop_offset(shown, rendered, block)?;
    Anchor::at_block(shown, at).locate_block(opened)
}

/// Where a drop onto rendered block `block` goes in the editor's `source`:
/// the start of the block's first line, the end of the note below the last
/// block (`block == None`), or `None` when the Reader's blocks and the
/// note's do not match and the block cannot be placed.
fn block_drop_offset(source: &str, rendered: &str, block: Option<usize>) -> Option<usize> {
    match block {
        None => Some(source.len()),
        Some(block) => okilum_core::deep_link::block_line(source, rendered, block)
            .and_then(|line| line_start(source, line)),
    }
}

/// The byte offset where 1-based `line` starts in `text`; `None` past its
/// last line.
fn line_start(text: &str, line: u32) -> Option<usize> {
    let skip = usize::try_from(line.checked_sub(1)?).ok()?;
    if skip == 0 {
        return Some(0);
    }
    text.match_indices('\n').nth(skip - 1).map(|(at, _)| at + 1)
}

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
fn not_inserted(missed: Missed, saved: &str, window: &mut Window, cx: &mut App) {
    match missed {
        Missed::Closed => note_closed(saved, window, cx),
        Missed::Moved => {
            let text = if saved.is_empty() {
                "The note changed where the drop went, so nothing was inserted.".to_string()
            } else {
                format!(
                    "The note changed where the drop went, so nothing was inserted. Saved: {saved}"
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
        let Some(input) = self.source_input() else {
            cx.propagate();
            return;
        };
        if !input.focus_handle(cx).is_focused(window) {
            cx.propagate();
            return;
        }
        input.update(cx, |state, cx| state.paste_with_mode(mode, window, cx));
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
        input.update(cx, |state, cx| {
            state.replace_source_range(sel, &fitted, window, cx);
        });
    }

    /// Files dropped onto the note: the same router as a paste of their
    /// URLs, at the drop point (the caret when the point has no offset).
    /// Dropped text, rich text, URLs and image data (#1615): the same router
    /// as a paste of them.
    pub(crate) fn drop_on_editor(
        &mut self,
        dropped: Dropped,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.source_input() else {
            return;
        };
        if dropped.is_empty() {
            return;
        }
        let position = window.mouse_position();
        let offset = {
            let state = input.read(cx);
            state
                .source_offset_for_point(position)
                .unwrap_or_else(|| state.cursor())
        };
        self.route_dropped(input, dropped, DropAt::Inline(offset), window, cx);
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
            self.run_follow_up(input, follow_up, slot, true, upload_after, window, cx);
        }
    }

    /// The note a paste into `input` belongs to, for its background results.
    pub(super) fn paste_target(&self, input: Entity<EditorState>, cx: &Context<Self>) -> Target {
        self.follow_up_target(input, false, false, cx)
    }

    /// Start the background part of a paste. `upload_after` is the paste's
    /// upload (#1073), tracked since the insert; remote image downloads add
    /// their links to it and start it once they are done, never alongside.
    pub(super) fn run_paste_follow_up(
        &mut self,
        input: Entity<EditorState>,
        follow_up: FollowUp,
        upload_after: Option<super::paste_upload::Pending>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_follow_up(input, follow_up, false, false, upload_after, window, cx);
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
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_follow_up(
        &mut self,
        input: Entity<EditorState>,
        follow_up: FollowUp,
        slot: bool,
        drop: bool,
        upload_after: Option<super::paste_upload::Pending>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.follow_up_target(input, slot, drop, cx);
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
                    not_inserted(missed, "", window, cx);
                }
            }
            _ => diagnostic_error!("Paste: file copy cancelled"),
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
                    Err(missed) => not_inserted(missed, &links.join("  "), window, cx),
                }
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
                    Err(missed) => not_inserted(missed, &text, window, cx),
                }
            }
            Err(text) => reader_toast::error(text, window, cx),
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
            return;
        };
        let _ = cx.update_window(handle, |_, window, cx| {
            let Some(input) = input.live(cx) else {
                return;
            };
            input.update(cx, |state, cx| {
                let current = state.value().to_string();
                // Only the URL as pasted: one the user extended stays as typed.
                let at = anchor
                    .locate_text(&current, &url)
                    .filter(|at| title::url_ends_before(&current[at + url.len()..]));
                if let Some(at) = at {
                    let link = title::markdown_link(&title, &url);
                    state.replace_source_range(at..at + url.len(), &link, window, cx);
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
        diagnostic_error!(
            "Paste: background result not inserted (the note is no longer being edited)"
        );
        return Err(Missed::Closed);
    };
    let current = input.read(cx).value().to_string();
    // A block drop only while its block is still there (#1615).
    let located = if target.slot {
        anchor.locate_block(&current)
    } else {
        anchor.locate(&current)
    };
    if located.is_none() && target.drop {
        // A drop never goes to the caret: that could be inside any block of
        // the note (#1615). A paste does, and says so.
        diagnostic_error!("Drop: background result not inserted (the drop point is gone)");
        return Err(Missed::Moved);
    }
    let (moved, region) = input.update(cx, |state, cx| {
        let current = state.value().to_string();
        let (at, moved) = match located {
            Some(at) => (at, false),
            None => (state.cursor(), true),
        };
        // Typed at the paste position meanwhile: on its own line, not glued
        // to the typed text (`![[clip.mov]]# Trip`).
        let block = block || (!moved && anchor.typed_at(&current, at));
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
        let inserted = state.replace_source_range(at..at, &edit, window, cx);
        if !inserted {
            diagnostic_error!("Paste: background result not inserted (the editor is read-only)");
        }
        let region = inserted.then(|| Region::at(state.value().as_ref(), text_at, fitted.len()));
        (moved && inserted, region)
    });
    if moved {
        reader_toast::transient(
            "The pasted text went to the caret: the place it was pasted at changed.",
            window,
            cx,
        );
    }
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
                    not_inserted(missed, &kept, window, cx);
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

/// Files saved for text that may never go in (#1615): a background paste's
/// or drop's `data:`, `file://` and downloaded images. When the text does
/// not go in they are removed under their writer lease, also when the
/// window is gone; the ones that cannot be (the lease is held by a writer
/// drain, or the removal failed) are named instead of left unnamed.
#[derive(Default)]
struct Leftovers(Vec<(Option<okilum_write_authority::WriterLease>, Vec<PathBuf>)>);

impl Leftovers {
    fn new(lease: Option<okilum_write_authority::WriterLease>, files: Vec<PathBuf>) -> Self {
        let mut leftovers = Self::default();
        leftovers.add(lease, files);
        leftovers
    }

    fn add(&mut self, lease: Option<okilum_write_authority::WriterLease>, files: Vec<PathBuf>) {
        if !files.is_empty() {
            self.0.push((lease, files));
        }
    }

    /// Every file held, in order.
    fn paths(&self) -> Vec<PathBuf> {
        self.0
            .iter()
            .flat_map(|(_, files)| files.iter().cloned())
            .collect()
    }

    /// Remove the files; the names of those still there.
    fn remove(self) -> String {
        let mut kept = Vec::new();
        for (lease, files) in self.0 {
            let entered = match &lease {
                Some(lease) => lease.enter().map(Some),
                None => Ok(None),
            };
            match entered {
                Ok(_guard) => {
                    for file in files {
                        if std::fs::remove_file(&file).is_err() && file.exists() {
                            kept.push(file);
                        }
                    }
                }
                Err(error) => {
                    diagnostic_error!("Paste: saved files not removed ({error:#})");
                    kept.extend(files);
                }
            }
        }
        kept.iter()
            .filter_map(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("  ")
    }
}

/// What a background result's window update leaves to clean up: taken by
/// the update when it runs, else by the task itself (the window is gone).
type PendingLeftovers = std::rc::Rc<std::cell::RefCell<Option<Leftovers>>>;

/// The window is gone: no editor took the text and no toast can name what
/// is left, so remove it here and log what could not be.
fn window_gone(leftovers: &PendingLeftovers) {
    if let Some(leftovers) = leftovers.borrow_mut().take() {
        let kept = leftovers.remove();
        diagnostic_error!("Paste: the window closed before the result went in; kept: {kept:?}");
    }
}

/// Where and how remote images are saved.
struct Downloads {
    folder: PathBuf,
    vault_root: PathBuf,
    stamp: String,
    image_options: crate::note_paste::image_import::Options,
}

type DownloadResult = Result<(String, crate::note_paste::image_import::Imported), DownloadError>;

/// Download `images` in the background, [`download::PARALLEL`] at a time;
/// each result (its index, its link target and saved file) as it is done.
fn spawn_downloads(
    images: Arc<Vec<RemoteImage>>,
    downloads: Downloads,
    cx: &App,
) -> async_channel::Receiver<(usize, DownloadResult)> {
    let Downloads {
        folder,
        vault_root,
        stamp,
        image_options,
    } = downloads;
    let total = images.len();
    let next = Arc::new(AtomicUsize::new(0));
    // The vault's names before any download (every worker waits for this
    // scan before its first download): a name also found elsewhere is
    // linked by its path.
    let existing = Arc::new(std::sync::OnceLock::new());
    let folder_rel = folder
        .strip_prefix(&vault_root)
        .map(|rel| {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();
    let (sender, receiver) = async_channel::unbounded::<(usize, DownloadResult)>();
    for _ in 0..total.min(download::PARALLEL) {
        let images = images.clone();
        let next = next.clone();
        let sender = sender.clone();
        let folder = folder.clone();
        let stamp = stamp.clone();
        let existing = existing.clone();
        let vault_root = vault_root.clone();
        let folder_rel = folder_rel.clone();
        cx.background_executor()
            .spawn(async move {
                let existing: &std::collections::HashSet<String> =
                    existing.get_or_init(|| files::vault_names(&vault_root));
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(image) = images.get(index) else {
                        break;
                    };
                    let result = download::save_remote_image_with(
                        &image.url,
                        &vault_root,
                        &folder,
                        &stamp,
                        image_options,
                    )
                    .map(|saved| {
                        (
                            files::link_target(&saved.name, &folder_rel, existing),
                            saved,
                        )
                    });
                    if sender.send((index, result)).await.is_err() {
                        break;
                    }
                }
            })
            .detach();
    }
    drop(sender);
    receiver
}

/// A drop's text waiting for its remote images (#1615).
enum Pending {
    /// Already fitted where it goes (routed at the drop point).
    Prepared(String),
    /// Converted in the background; fitted when it goes in.
    Fit {
        text: String,
        block: bool,
        markdown: bool,
    },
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
                    not_inserted(missed, &kept, window, cx);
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

#[cfg(test)]
mod attachment_refresh_tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[gpui::test]
    fn webp_paste_and_import_links_survive_undo_redo_without_losing_files(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::create_dir(root.join("attachments")).unwrap();
        std::fs::write(root.join("note.md"), "# Note\n\n").unwrap();
        let png = crate::note_paste::image_import::fixture_png();
        let source = temp.path().join("import.png");
        std::fs::write(&source, &png).unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            reader.open_live_preview(window, cx)
        });
        visual.run_until_parked();
        for raw_clipboard in [true, false] {
            reader.update_in(visual, |reader, window, cx| {
                let input = reader.source_input().unwrap();
                input.focus_handle(cx).focus(window, cx);
                let source_text = input.read(cx).value().to_string();
                let anchor = Anchor::at(&source_text, source_text.len());
                let options = crate::note_paste::image_import::Options {
                    keep_original: true,
                    ..Default::default()
                };
                let follow_up = if raw_clipboard {
                    FollowUp::Image {
                        image: crate::note_paste::offer::PastedImage {
                            bytes: png.clone(),
                            kind: crate::note_paste::offer::ImageKind::Png,
                            source: None,
                        },
                        vault_root: root.clone(),
                        note_rel: "note.md".into(),
                        stamp: "1743".into(),
                        anchor,
                        image_options: options,
                        attachment_folder: None,
                    }
                } else {
                    let mut plan = files::plan(
                        std::slice::from_ref(&source),
                        &root,
                        "note.md",
                        "1743",
                        None,
                    );
                    plan.image_options = options;
                    FollowUp::Files { plan, anchor }
                };
                reader.run_paste_follow_up(input, follow_up, None, window, cx);
            });
            visual.run_until_parked();
            let (input, pasted) = reader.read_with(visual, |r, cx| {
                let input = r.source_input().unwrap();
                let value = input.read(cx).value().to_string();
                (input, value)
            });
            let last = pasted
                .rsplit("![[")
                .next()
                .unwrap()
                .split("]]")
                .next()
                .unwrap();
            assert!(last.ends_with(".webp"), "actual converted embed: {pasted}");
            let attachment = if last.contains('/') {
                root.join(last)
            } else {
                root.join("attachments").join(last)
            };
            let bytes = std::fs::read(&attachment).unwrap();
            assert_eq!(
                image::guess_format(&bytes).unwrap(),
                image::ImageFormat::WebP
            );
            visual.update(|window, cx| window.simulate_next_frame(cx));
            visual.run_until_parked();
            let relative = okilum_core::vault::note_path(attachment.strip_prefix(&root).unwrap());
            assert!(
                visual
                    .debug_bounds(format!("paste-saved-path-{relative}").leak())
                    .is_some(),
                "the actual converted/collision-safe path is visible after saving"
            );
            assert!(
                visual.debug_bounds("reveal-saved-attachment").is_some(),
                "the receipt offers the platform file-manager action"
            );
            visual.dispatch_action(gpui_component::input::Undo);
            visual.run_until_parked();
            assert_ne!(
                input.read_with(visual, |i, _| i.value().to_string()),
                pasted,
                "Undo changed the actual paste"
            );
            assert_eq!(
                std::fs::read(&attachment).unwrap(),
                bytes,
                "Undo must retain the image"
            );
            visual.dispatch_action(gpui_component::input::Redo);
            visual.run_until_parked();
            assert_eq!(
                input.read_with(visual, |i, _| i.value().to_string()),
                pasted
            );
            assert_eq!(
                std::fs::read(&source).unwrap(),
                png,
                "external import source is untouched"
            );
            assert_eq!(std::fs::read(&attachment).unwrap(), bytes);
        }
        assert_eq!(
            std::fs::read_dir(root.join("attachments")).unwrap().count(),
            4,
            "two WebP files and two requested originals"
        );
    }

    #[gpui::test]
    fn completed_drop_updates_inventory_without_waiting_for_native_events(cx: &mut TestAppContext) {
        check_drop(cx, false);
    }
    #[gpui::test]
    fn completed_quick_drop_updates_inventory_without_waiting_for_native_events(
        cx: &mut TestAppContext,
    ) {
        check_drop(cx, true);
    }
    fn check_drop(cx: &mut TestAppContext, quick: bool) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("attachments")).unwrap();
        std::fs::write(root.join("note.md"), "# Note\n\n").unwrap();
        let original = temp.path().join("dropped.png");
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&original, png.into_inner()).unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: (!quick).then(|| root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        let held_watcher = reader.update_in(visual, |reader, window, cx| {
            assert!(!reader.loading.as_ref().unwrap().active);
            let watcher = reader
                .watcher
                .take()
                .expect("native watcher positive control");
            // Withhold OS delivery: a completed local write must publish its
            // known endpoints, even if Syncthing/native notifications lag.
            reader.open_live_preview(window, cx);
            reader.drop_on_editor(
                (&ExternalPaths(vec![original.clone()].into())).into(),
                window,
                cx,
            );
            watcher
        });
        visual.run_until_parked();
        reader.read_with(visual, |reader, cx| {
            let source = reader.source_input().unwrap().read(cx).value();
            let copied: Vec<_> = std::fs::read_dir(root.join("attachments"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(copied.len(), 1, "DROP_CONTROL1742: real copy must complete");
            assert_eq!(copied[0].extension().unwrap(), "webp");
            let converted = image::open(&copied[0]).unwrap();
            assert_eq!((converted.width(), converted.height()), (2, 2));
            assert_eq!(image::open(&original).unwrap().width(), 2);
            assert!(
                source.contains("![["),
                "DROP_CONTROL1742: real drop must insert its embed"
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        loop {
            visual.run_until_parked();
            let ready = reader.read_with(visual, |reader, cx| {
                let source = reader.source_input().unwrap().read(cx).value();
                let has_file = std::fs::read_dir(root.join("attachments"))
                    .unwrap()
                    .next()
                    .is_some();
                let admitted = reader
                    .vault
                    .entries
                    .iter()
                    .any(|entry| entry.kind == okilum_core::vault::EntryKind::Attachment);
                has_file && source.contains("![[") && admitted
            });
            if ready {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "DROP_REFRESH1742: copied attachment was not published without native hints"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        reader.read_with(visual, |reader, cx| {
            assert_eq!(reader.single_file, quick);
            assert!(reader.source_live_preview());
            let source = reader.source_input().unwrap().read(cx).value();
            let rendered =
                okilum_core::render::reader_document_from_source(&reader.vault, "note.md", &source)
                    .rendered;
            assert!(
                rendered.contains("file://")
                    && !okilum_core::render::has_unavailable_images(&rendered)
            );
            assert_eq!(reader.pane.current_rel, "note.md");
        });
        drop(held_watcher);
    }
}

#[cfg(test)]
mod reader_drop_tests {
    use super::*;
    use ::core::prelude::v1::test;

    const NOTE: &str = "# Title\n\nFirst paragraph.\n\n## Next\n\nBody.\n";

    fn reader_on_note(
        cx: &mut TestAppContext,
    ) -> (Entity<Reader>, &mut VisualTestContext, tempfile::TempDir) {
        reader_on(cx, NOTE)
    }

    fn reader_on<'a>(
        cx: &'a mut TestAppContext,
        note: &str,
    ) -> (Entity<Reader>, &'a mut VisualTestContext, tempfile::TempDir) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("note.md"), note).unwrap();
        std::fs::write(root.join("docs/spec.txt"), "spec").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("note.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1000.), px(700.)));
        visual.run_until_parked();
        (entity.unwrap(), visual, temp)
    }

    /// A native drop at `position`: the real FileDropEvent path.
    fn drop_at(visual: &mut VisualTestContext, position: Point<Pixels>, path: PathBuf) {
        visual.simulate_event(gpui::FileDropEvent::Entered {
            position,
            paths: ExternalPaths(vec![path].into_iter().collect()),
        });
        visual.simulate_event(gpui::FileDropEvent::Submit { position });
        visual.run_until_parked();
    }

    /// #1615: a file dropped onto a rendered block in Read switches the note
    /// to Edit and goes in at that block's start, as its own paragraph.
    #[gpui::test]
    fn a_drop_in_read_opens_edit_before_the_block_under_the_pointer(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let (next, first) = reader.read_with(visual, |r, cx| {
            assert!(
                r.pane.editing.is_none(),
                "positive control: the note opens in Read"
            );
            let list = r.pane.content.read(cx).list_state();
            (
                list.bounds_for_item(2)
                    .expect("the `## Next` block is laid out"),
                list.bounds_for_item(0)
                    .expect("the title block is laid out"),
            )
        });
        assert!(
            next.top() > first.bottom(),
            "positive control: distinct blocks"
        );
        let spec = temp.path().join("vault/docs/spec.txt");
        drop_at(visual, next.center(), spec);
        reader.read_with(visual, |r, cx| {
            let source = r
                .source_input()
                .expect("the drop switched the note to Edit")
                .read(cx)
                .value()
                .to_string();
            let link = source
                .lines()
                .find(|line| line.contains("spec.txt"))
                .unwrap_or_else(|| panic!("the dropped file's link is in the note: {source:?}"))
                .to_string();
            assert_eq!(
                source,
                format!("# Title\n\nFirst paragraph.\n\n{link}\n\n## Next\n\nBody.\n"),
                "before the block under the pointer, on its own paragraph"
            );
        });
    }

    /// Below the last block, the drop goes to the end of the note.
    #[gpui::test]
    fn a_drop_below_the_last_block_appends(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let below = reader.read_with(visual, |r, cx| {
            let list = r.pane.content.read(cx).list_state();
            let last = list.bounds_for_item(3).expect("the last block is laid out");
            let viewport = list.viewport_bounds();
            assert!(
                viewport.bottom() > last.bottom() + px(8.),
                "positive control: room below the last block"
            );
            point(last.center().x, last.bottom() + px(4.))
        });
        drop_at(visual, below, temp.path().join("vault/docs/spec.txt"));
        reader.read_with(visual, |r, cx| {
            let source = r.source_input().unwrap().read(cx).value().to_string();
            assert!(
                source.starts_with(NOTE) && source.contains("spec.txt"),
                "appended after the last block: {source:?}"
            );
        });
    }

    /// Lines typed above the target while the block mapping still runs move
    /// the drop with its block; the old line number would now be another
    /// block (here the title).
    #[gpui::test]
    fn edits_during_the_block_mapping_do_not_move_the_drop(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let next = reader.read_with(visual, |r, cx| {
            r.pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap()
        });
        visual.simulate_mouse_move(next.center(), None, Modifiers::default());
        let spec = temp.path().join("vault/docs/spec.txt");
        let typed = "Typed above.\n\nMore typed.\n\n";
        reader.update_in(visual, |r, window, cx| {
            r.drop_on_reader(
                (&ExternalPaths(vec![spec].into_iter().collect())).into(),
                window,
                cx,
            );
            let input = r.source_input().expect("Edit opens at the drop");
            assert_eq!(
                input.read(cx).value().as_ref(),
                NOTE,
                "positive control: the block mapping has not finished"
            );
            input.update(cx, |state, cx| {
                assert!(state.replace_source_range(0..0, typed, window, cx));
            });
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let source = r.source_input().unwrap().read(cx).value().to_string();
            let link = source
                .lines()
                .find(|line| line.contains("spec.txt"))
                .unwrap_or_else(|| panic!("the dropped file's link is in the note: {source:?}"))
                .to_string();
            assert_eq!(
                source,
                format!("{typed}# Title\n\nFirst paragraph.\n\n{link}\n\n## Next\n\nBody.\n"),
                "still before the block under the pointer"
            );
        });
    }

    /// The note's source, and the line of it that holds `needle`.
    fn source_and_line(
        reader: &Entity<Reader>,
        visual: &mut VisualTestContext,
        needle: &str,
    ) -> (String, Option<String>) {
        reader.read_with(visual, |r, cx| {
            let source = r.source_input().unwrap().read(cx).value().to_string();
            let line = source
                .lines()
                .find(|line| line.contains(needle))
                .map(str::to_string);
            (source, line)
        })
    }

    /// Review of #3074: a file copied into the vault in the background goes
    /// in only when the copy is done, in one edit with its blank lines; one
    /// Undo restores the note byte for byte.
    #[gpui::test]
    fn a_copied_drop_goes_in_once_and_one_undo_restores_the_note(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let next = reader.read_with(visual, |r, cx| {
            r.pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap()
        });
        let outside = temp.path().join("outside.pdf");
        std::fs::write(&outside, b"%PDF-1.4 dropped").unwrap();
        drop_at(visual, next.center(), outside);
        let (source, link) = source_and_line(&reader, visual, "outside");
        let link = link.unwrap_or_else(|| panic!("the copied file is linked: {source:?}"));
        assert_eq!(
            source,
            format!("# Title\n\nFirst paragraph.\n\n{link}\n\n## Next\n\nBody.\n")
        );
        fn copied(dir: &std::path::Path) -> bool {
            std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    copied(&path)
                } else {
                    entry.file_name().to_string_lossy().starts_with("outside")
                }
            })
        }
        assert!(
            copied(&temp.path().join("vault")),
            "positive control: the file was copied into the vault"
        );
        visual.dispatch_action(gpui_component::input::Undo);
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "outside");
        assert_eq!(source, NOTE, "one Undo: byte-identical, no empty slot left");
    }

    /// Review of #3074: above the ask threshold, the note is untouched while
    /// the question is open, and Cancel leaves it byte-identical.
    #[gpui::test]
    fn a_cancelled_drop_leaves_the_note_byte_identical(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let ui_state = temp.path().join("ui-state");
        std::fs::create_dir_all(&ui_state).unwrap();
        visual.update(|_, cx| {
            crate::reader_ui_state::install(&ui_state, cx);
            crate::reader_ui_state::set_paste_ask_above_mb(1, cx);
        });
        let next = reader.read_with(visual, |r, cx| {
            r.pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap()
        });
        let large = temp.path().join("large.bin");
        std::fs::write(&large, vec![7u8; 2 * 1024 * 1024]).unwrap();
        drop_at(visual, next.center(), large);
        assert!(
            visual.has_pending_prompt(),
            "positive control: Copy into Vault? is asked"
        );
        let (source, _) = source_and_line(&reader, visual, "large");
        assert_eq!(source, NOTE, "no edit while the question is open");
        visual.simulate_prompt_answer("Cancel");
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "large");
        assert_eq!(source, NOTE, "Cancel: byte-identical");
        assert!(
            reader.read_with(visual, |r, _| r.pane.editing.is_some()),
            "the note stays in Edit"
        );
    }

    /// A drop onto a rendered block whose source line cannot be told: the
    /// Reader's blocks no longer match the note's (here, the rendered text
    /// is replaced by a one-block document). Nothing is inserted; the note
    /// is not appended to.
    #[gpui::test]
    fn an_unmappable_block_refuses_instead_of_appending(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let next = reader.update(visual, |r, cx| {
            let bounds = r
                .pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap();
            r.pane.note_source = "# Only one block\n".to_string();
            bounds
        });
        drop_at(
            visual,
            next.center(),
            temp.path().join("vault/docs/spec.txt"),
        );
        let (source, link) = source_and_line(&reader, visual, "spec.txt");
        assert!(link.is_none(), "nothing was inserted: {source:?}");
        assert_eq!(source, NOTE, "and nothing was appended");
    }

    /// Open the copy question for a drop onto block 2 (ask threshold 1 MB,
    /// a 2 MB file): the result is still pending.
    fn pending_copy(
        reader: &Entity<Reader>,
        visual: &mut VisualTestContext,
        temp: &tempfile::TempDir,
    ) {
        let next = reader.read_with(visual, |r, cx| {
            r.pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap()
        });
        pending_copy_at(visual, temp, next.center());
    }

    /// The same question for a drop at `position` (in Edit: onto the editor).
    fn pending_copy_at(
        visual: &mut VisualTestContext,
        temp: &tempfile::TempDir,
        position: Point<Pixels>,
    ) {
        let ui_state = temp.path().join("ui-state");
        std::fs::create_dir_all(&ui_state).unwrap();
        visual.update(|_, cx| {
            crate::reader_ui_state::install(&ui_state, cx);
            crate::reader_ui_state::set_paste_ask_above_mb(1, cx);
        });
        let large = temp.path().join("large.bin");
        std::fs::write(&large, vec![7u8; 2 * 1024 * 1024]).unwrap();
        drop_at(visual, position, large);
        assert!(
            visual.has_pending_prompt(),
            "positive control: Copy into Vault? is asked"
        );
    }

    fn copied_into_vault(temp: &tempfile::TempDir) -> bool {
        fn walk(dir: &std::path::Path) -> bool {
            std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path)
                } else {
                    entry.file_name().to_string_lossy().starts_with("large")
                }
            })
        }
        walk(&temp.path().join("vault"))
    }

    /// The note was rewritten while the copy question was open: the drop
    /// point is gone, so the copied file is not inserted anywhere (never at
    /// the caret, which could be inside any block); it stays saved.
    #[gpui::test]
    fn a_lost_drop_point_inserts_nothing(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        pending_copy(&reader, visual, &temp);
        let rewritten = "Rewritten.\n\nAnother paragraph.\n";
        reader.update_in(visual, |r, window, cx| {
            let input = r.source_input().unwrap();
            input.update(cx, |state, cx| {
                let end = state.value().len();
                assert!(state.replace_source_range(0..end, rewritten, window, cx));
            });
        });
        visual.simulate_prompt_answer("Copy into Vault");
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "large");
        assert_eq!(source, rewritten, "nothing was inserted");
        assert!(
            copied_into_vault(&temp),
            "the file was saved (the toast names it)"
        );
    }

    /// The note left Edit and came back while the copy question was open:
    /// the result belonged to the closed editor and goes nowhere.
    #[gpui::test]
    fn a_reopened_editor_does_not_take_a_pending_drop(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        pending_copy(&reader, visual, &temp);
        let first = reader.read_with(visual, |r, _| r.source_input().unwrap());
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        let second = reader.read_with(visual, |r, _| r.source_input().unwrap());
        assert!(
            first != second,
            "positive control: a new editor of the same note"
        );
        visual.simulate_prompt_answer("Copy into Vault");
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "large");
        assert_eq!(source, NOTE, "the reopened editor got nothing");
    }

    /// The target block was deleted while the copy question was open: the
    /// text before it is still there, but the file must not go before the
    /// next block.
    #[gpui::test]
    fn a_deleted_target_block_inserts_nothing(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        pending_copy(&reader, visual, &temp);
        let without = "# Title\n\nFirst paragraph.\n\nBody.\n";
        reader.update_in(visual, |r, window, cx| {
            let input = r.source_input().unwrap();
            input.update(cx, |state, cx| {
                let at = state.value().find("## Next\n\n").unwrap();
                assert!(state.replace_source_range(at..at + 9, "", window, cx));
                assert_eq!(state.value().as_ref(), without);
            });
        });
        visual.simulate_prompt_answer("Copy into Vault");
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "large");
        assert_eq!(source, without, "not before another block");
        assert!(
            copied_into_vault(&temp),
            "the file was saved (the toast names it)"
        );
    }

    /// In Edit, the drop point of the editor (not the Reader).
    fn editor_point(reader: &Entity<Reader>, visual: &mut VisualTestContext) -> Point<Pixels> {
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert_eq!(
                r.source_input()
                    .expect("positive control: Edit")
                    .read(cx)
                    .value()
                    .as_ref(),
                NOTE
            );
            r.body_bounds.center()
        })
    }

    /// A drop in Edit, pending in the copy question, while the note leaves
    /// Edit and comes back: the reopened editor gets nothing.
    #[gpui::test]
    fn an_edit_drop_does_not_go_to_a_reopened_editor(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let point = editor_point(&reader, visual);
        pending_copy_at(visual, &temp, point);
        let first = reader.read_with(visual, |r, _| r.source_input().unwrap());
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        let second = reader.read_with(visual, |r, _| r.source_input().unwrap());
        assert!(
            first != second,
            "positive control: a new editor of the same note"
        );
        visual.simulate_prompt_answer("Copy into Vault");
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "large");
        assert_eq!(source, NOTE, "the reopened editor got nothing");
    }

    /// A drop in Edit whose place is gone when its file is copied: nothing
    /// goes in at the caret (a paste would, with a notice).
    #[gpui::test]
    fn an_edit_drop_that_lost_its_place_inserts_nothing(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let point = editor_point(&reader, visual);
        pending_copy_at(visual, &temp, point);
        let rewritten = "Rewritten.\n\nAnother paragraph.\n";
        reader.update_in(visual, |r, window, cx| {
            let input = r.source_input().unwrap();
            input.update(cx, |state, cx| {
                let end = state.value().len();
                assert!(state.replace_source_range(0..end, rewritten, window, cx));
            });
        });
        visual.simulate_prompt_answer("Copy into Vault");
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "large");
        assert_eq!(source, rewritten, "nothing at the caret");
        assert!(
            copied_into_vault(&temp),
            "the file was saved (the toast names it)"
        );
    }

    /// Review of #3074: the Reader showed one revision (A) while the editor
    /// opens another with the two sections swapped (B; as a recovered draft
    /// would be), same block count. A drop onto heading B as shown goes
    /// before heading B in the opened text, not before heading A.
    #[gpui::test]
    fn a_reader_drop_follows_the_shown_block_into_the_opened_text(cx: &mut TestAppContext) {
        let shown = "# A\n\nParagraph A.\n\n# B\n\nParagraph B.\n";
        let opened = "# B\n\nParagraph B.\n\n# A\n\nParagraph A.\n";
        let (reader, visual, temp) = reader_on(cx, opened);
        let heading = reader.update(visual, |r, cx| {
            let bounds = r
                .pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap();
            // What the Reader showed differs from what the editor opens.
            r.pane.note_canonical_source = Some(std::sync::Arc::from(shown));
            r.pane.note_source = shown.to_string();
            bounds
        });
        drop_at(
            visual,
            heading.center(),
            temp.path().join("vault/docs/spec.txt"),
        );
        let (source, link) = source_and_line(&reader, visual, "spec.txt");
        let link = link.unwrap_or_else(|| panic!("the link is in the note: {source:?}"));
        assert_eq!(
            source,
            format!("{link}\n\n{opened}"),
            "before heading B, its start"
        );
    }

    /// Review of #3074: the editor opened a recovered draft with the two
    /// sections swapped (same block count). A drop onto heading B as the
    /// Reader showed it goes before heading B in the draft, not before the
    /// block at the same ordinal (heading A).
    #[test]
    fn a_drop_follows_the_shown_block_into_a_reordered_draft() {
        let shown = "# A\n\nParagraph A.\n\n# B\n\nParagraph B.\n";
        let draft = "# B\n\nParagraph B.\n\n# A\n\nParagraph A.\n";
        assert_eq!(
            block_drop_offset(draft, shown, Some(2)),
            draft.find("# A"),
            "positive control: the ordinal alone lands before heading A"
        );
        assert_eq!(
            shown_block_offset(Some(shown), draft, shown, Some(2)),
            Some(0)
        );
        assert_eq!(
            shown_block_offset(Some(shown), draft, shown, Some(0)),
            draft.find("# A")
        );
        assert_eq!(
            shown_block_offset(Some(shown), draft, shown, None),
            Some(draft.len())
        );
        // The shown block is gone from the draft: refused, not guessed.
        let without_b = "# A\n\nParagraph A.\n\nOther.\n\nMore.\n";
        assert_eq!(
            shown_block_offset(Some(shown), without_b, shown, Some(2)),
            None
        );
        // No draft: the editor's text is the shown one.
        assert_eq!(
            shown_block_offset(Some(shown), shown, shown, Some(2)),
            shown.find("# B")
        );
        assert_eq!(
            shown_block_offset(None, shown, shown, Some(2)),
            shown.find("# B")
        );
    }

    /// Review of #3074 (83378): the Reader showed a title the recovered
    /// draft no longer has; its `#` survives only in a YAML comment. The
    /// drop is refused instead of going into the frontmatter.
    #[test]
    fn a_drop_on_a_title_gone_from_the_draft_is_refused() {
        let shown = "---\ntags: [a]\n---\n# Title\n\nBody.\n";
        let opened = "---\ntags: [a] # label\n---\nBody.\n";
        let rendered = "# Title\n\nBody.\n";
        assert_eq!(
            block_drop_offset(shown, rendered, Some(0)),
            shown.find("# Title"),
            "positive control: the title is placed in the shown revision"
        );
        assert_eq!(
            shown_block_offset(Some(shown), opened, rendered, Some(0)),
            None
        );
    }

    /// The same through a real FileDropEvent: nothing goes in, and the
    /// opened text stays byte-identical.
    #[gpui::test]
    fn a_reader_drop_on_a_title_gone_from_the_draft_leaves_it_untouched(cx: &mut TestAppContext) {
        let shown = "---\ntags: [a]\n---\n# Title\n\nBody.\n";
        let opened = "---\ntags: [a] # label\n---\nBody.\n";
        let (reader, visual, temp) = reader_on(cx, opened);
        let first = reader.update(visual, |r, cx| {
            let bounds = r
                .pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(0)
                .unwrap();
            // The Reader showed the title; the editor opens the draft.
            r.pane.note_canonical_source = Some(std::sync::Arc::from(shown));
            r.pane.note_source = "# Title\n\nBody.\n".to_string();
            bounds
        });
        drop_at(
            visual,
            first.center(),
            temp.path().join("vault/docs/spec.txt"),
        );
        let (source, link) = source_and_line(&reader, visual, "spec.txt");
        assert!(link.is_none(), "nothing was inserted: {source:?}");
        assert_eq!(source, opened, "the frontmatter is untouched");
    }

    #[test]
    fn block_drop_offset_places_or_refuses() {
        let source = "---\ntags: [a]\n---\n# Title\n\nPara.\n";
        let rendered = "# Title\n\nPara.\n";
        assert_eq!(
            block_drop_offset(source, rendered, Some(0)),
            source.find("# Title")
        );
        assert_eq!(
            block_drop_offset(source, rendered, Some(1)),
            source.find("Para.")
        );
        assert_eq!(
            block_drop_offset(source, rendered, None),
            Some(source.len())
        );
        // Rendered blocks that do not match the note's: refused, not the end.
        assert_eq!(block_drop_offset(source, "# Title\n", Some(1)), None);
        assert_eq!(block_drop_offset(source, rendered, Some(9)), None);
    }

    /// Review of #3078: image data dropped onto a rendered block is saved
    /// in the background (converted to WebP) and goes in once, as its own
    /// paragraph; one Undo restores the note byte for byte.
    #[gpui::test]
    fn a_dropped_image_goes_in_once_and_one_undo_restores_the_note(cx: &mut TestAppContext) {
        let (reader, visual, temp) = reader_on_note(cx);
        let next = reader.read_with(visual, |r, cx| {
            r.pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap()
        });
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        drop_data_at(visual, next.center(), &[("public.png", &png)]);
        let (source, embed) = source_and_line(&reader, visual, "![[");
        let embed = embed.unwrap_or_else(|| panic!("the saved image is embedded: {source:?}"));
        assert_eq!(
            source,
            format!("# Title\n\nFirst paragraph.\n\n{embed}\n\n## Next\n\nBody.\n")
        );
        fn webp(dir: &std::path::Path) -> bool {
            std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    webp(&path)
                } else {
                    path.extension().is_some_and(|e| e == "webp")
                }
            })
        }
        assert!(
            webp(&temp.path().join("vault")),
            "positive control: the background image import saved a WebP"
        );
        visual.dispatch_action(gpui_component::input::Undo);
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "![[");
        assert_eq!(source, NOTE, "one Undo: byte-identical, no empty slot left");
    }

    /// Review of #3078: HTML with a remote image dropped onto a rendered
    /// block. The image is downloaded first and the text goes in once with
    /// its embed; one Undo restores the note byte for byte.
    #[gpui::test]
    fn a_dropped_remote_image_goes_in_once_with_the_text(cx: &mut TestAppContext) {
        use std::io::{Read as _, Write as _};
        let (reader, visual, temp) = reader_on_note(cx);
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let responder = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut request = [0; 4096];
            assert!(
                stream.read(&mut request).unwrap() > 0,
                "actual HTTP request"
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                png.len()
            )
            .unwrap();
            stream.write_all(&png).unwrap();
        });
        let next = reader.read_with(visual, |r, cx| {
            r.pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap()
        });
        let html = format!("<p>Look <img alt=\"cat\" src=\"http://{address}/cat.png\"></p>");
        drop_data_at(
            visual,
            next.center(),
            &[
                ("public.html", html.as_bytes()),
                ("public.utf8-plain-text", b"Look"),
            ],
        );
        responder.join().unwrap();
        visual.run_until_parked();
        let (source, line) = source_and_line(&reader, visual, "Look");
        let line = line.unwrap_or_else(|| panic!("the dropped text is in the note: {source:?}"));
        assert!(
            line.contains("![[") && !line.contains("http://"),
            "the downloaded image's embed, not the remote link: {line:?}"
        );
        assert_eq!(
            source,
            format!("# Title\n\nFirst paragraph.\n\n{line}\n\n## Next\n\nBody.\n")
        );
        fn saved(dir: &std::path::Path) -> bool {
            std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    saved(&path)
                } else {
                    entry.file_name().to_string_lossy().starts_with("cat")
                }
            })
        }
        assert!(
            saved(&temp.path().join("vault")),
            "positive control: the image was saved into the vault"
        );
        visual.dispatch_action(gpui_component::input::Undo);
        visual.run_until_parked();
        let (source, _) = source_and_line(&reader, visual, "Look");
        assert_eq!(source, NOTE, "one Undo: byte-identical");
    }

    /// Review of #3078: HTML with a `data:` image and a remote one. Its
    /// `data:` image is saved while the text is converted, before the remote
    /// download. A drop that never goes in (here: the note left Edit before
    /// the conversion and download were done) removes it again instead of
    /// leaving it unlinked in the vault.
    #[gpui::test]
    fn a_closed_note_removes_the_images_its_drop_saved(cx: &mut TestAppContext) {
        use base64::Engine as _;
        let (reader, visual, temp) = reader_on_note(cx);
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        // Port 1 refuses at once: the remote download fails fast.
        let html = format!(
            "<p>Two <img alt=\"local\" src=\"data:image/png;base64,{data}\"> \
             <img alt=\"remote\" src=\"http://127.0.0.1:1/remote.png\"></p>"
        );
        let dropped = gpui::ExternalData::with_contents(
            [
                SharedString::from("public.html"),
                SharedString::from("public.utf8-plain-text"),
            ],
            [
                (SharedString::from("public.html"), html.as_bytes().into()),
                (
                    SharedString::from("public.utf8-plain-text"),
                    b"Two"[..].into(),
                ),
            ],
        );
        fn images(dir: &std::path::Path) -> usize {
            std::fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|entry| {
                    let path = entry.path();
                    if path.is_dir() {
                        images(&path)
                    } else {
                        usize::from(path.extension().is_some_and(|e| e == "png" || e == "webp"))
                    }
                })
                .sum()
        }
        let vault = temp.path().join("vault");
        // Positive control: with the note open, the same drop saves its
        // data: image and goes in with its embed.
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.drop_on_editor((&dropped).into(), window, cx)
        });
        visual.run_until_parked();
        let saved = images(&vault);
        let (source, line) = source_and_line(&reader, visual, "Two");
        assert!(saved >= 1, "positive control: the data: image was saved");
        assert!(
            line.is_some_and(|line| line.contains("![[")),
            "positive control: the drop went in with its embed: {source:?}"
        );
        // The same drop, and the note leaves Edit before it is done.
        reader.update_in(visual, |r, window, cx| {
            r.drop_on_editor((&dropped).into(), window, cx);
            r.toggle_source(window, cx);
            assert!(r.pane.editing.is_none());
        });
        visual.run_until_parked();
        assert_eq!(
            images(&vault),
            saved,
            "the second drop never went in: no image of it is left behind"
        );
    }

    /// Review of #3078: the window closes while the drop's text is converted
    /// and its remote image downloaded. No editor takes the text, and the
    /// image its conversion saved is removed, not left unnamed in the vault.
    #[gpui::test]
    fn a_closed_window_removes_the_images_its_drop_saved(cx: &mut TestAppContext) {
        use base64::Engine as _;
        let (reader, visual, temp) = reader_on_note(cx);
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        let html = format!(
            "<p>Two <img alt=\"local\" src=\"data:image/png;base64,{data}\"> \
             <img alt=\"remote\" src=\"http://127.0.0.1:1/remote.png\"></p>"
        );
        let dropped = gpui::ExternalData::with_contents(
            [
                SharedString::from("public.html"),
                SharedString::from("public.utf8-plain-text"),
            ],
            [
                (SharedString::from("public.html"), html.as_bytes().into()),
                (
                    SharedString::from("public.utf8-plain-text"),
                    b"Two"[..].into(),
                ),
            ],
        );
        fn images(dir: &std::path::Path) -> usize {
            std::fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|entry| {
                    let path = entry.path();
                    if path.is_dir() {
                        images(&path)
                    } else {
                        usize::from(path.extension().is_some_and(|e| e == "png" || e == "webp"))
                    }
                })
                .sum()
        }
        let vault = temp.path().join("vault");
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        // Positive control: with the window open the drop saves its image.
        reader.update_in(visual, |r, window, cx| {
            r.drop_on_editor((&dropped).into(), window, cx)
        });
        visual.run_until_parked();
        let saved = images(&vault);
        assert!(saved >= 1, "positive control: the data: image was saved");
        let on_disk = std::fs::read_to_string(vault.join("note.md")).unwrap();
        // The same drop, and the window closes before it is done.
        reader.update_in(visual, |r, window, cx| {
            r.drop_on_editor((&dropped).into(), window, cx);
            window.remove_window();
        });
        visual.run_until_parked();
        assert_eq!(
            images(&vault),
            saved,
            "the second drop never went in: no image of it is left behind"
        );
        assert_eq!(
            std::fs::read_to_string(vault.join("note.md")).unwrap(),
            on_disk,
            "and the note on disk is as it was"
        );
    }

    /// Review of #3078: a missed drop's saved files are removed under their
    /// writer lease. When the lease cannot be entered (here: the vault folder
    /// was replaced at its path), they stay and are named, never left
    /// unnamed.
    #[test]
    fn leftovers_are_removed_or_named_when_the_lease_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        let authority = okilum_write_authority::Authority::for_root(&vault).unwrap();
        let lease = authority.admit().unwrap();
        let removed = vault.join("removed.png");
        std::fs::write(&removed, b"png").unwrap();
        assert_eq!(
            Leftovers::new(Some(lease.clone()), vec![removed.clone()]).remove(),
            ""
        );
        assert!(
            !removed.exists(),
            "positive control: removed under the lease"
        );
        // The folder replaced at the same path: the lease is refused.
        std::fs::rename(&vault, temp.path().join("vault.old")).unwrap();
        std::fs::create_dir(&vault).unwrap();
        let kept = vault.join("kept.png");
        std::fs::write(&kept, b"png").unwrap();
        assert!(
            lease.enter().is_err(),
            "positive control: the lease is refused"
        );
        assert_eq!(
            Leftovers::new(Some(lease), vec![kept.clone()]).remove(),
            "kept.png",
            "a refused lease: kept and named"
        );
        assert!(kept.exists());
    }

    #[test]
    fn line_start_is_the_offset_of_a_one_based_line() {
        let text = "a\nbc\r\n\nd";
        assert_eq!(line_start(text, 1), Some(0));
        assert_eq!(line_start(text, 2), Some(2));
        assert_eq!(line_start(text, 3), Some(6));
        assert_eq!(line_start(text, 4), Some(7));
        assert_eq!(line_start(text, 5), None);
        assert_eq!(line_start(text, 0), None);
    }

    /// A native drop of data at `position`: the real DataEntered/DataSubmit
    /// path (#1615), types first, contents at the drop.
    fn drop_data_at(
        visual: &mut VisualTestContext,
        position: Point<Pixels>,
        items: &[(&str, &[u8])],
    ) {
        let types: Vec<SharedString> = items
            .iter()
            .map(|(kind, _)| SharedString::from(kind.to_string()))
            .collect();
        visual.simulate_event(gpui::FileDropEvent::DataEntered {
            position,
            data: gpui::ExternalData::new(types.clone()),
        });
        visual.simulate_event(gpui::FileDropEvent::DataSubmit {
            position,
            data: gpui::ExternalData::with_contents(
                types,
                items
                    .iter()
                    .map(|(kind, bytes)| (SharedString::from(kind.to_string()), (*bytes).into())),
            ),
        });
        visual.run_until_parked();
    }

    /// #1615: HTML dragged from a browser onto a rendered block in Read goes
    /// in as Markdown before that block, as its own paragraph.
    #[gpui::test]
    fn dropped_html_in_read_goes_before_the_block_as_markdown(cx: &mut TestAppContext) {
        let (reader, visual, _temp) = reader_on_note(cx);
        let next = reader.read_with(visual, |r, cx| {
            assert!(
                r.pane.editing.is_none(),
                "positive control: the note opens in Read"
            );
            r.pane
                .content
                .read(cx)
                .list_state()
                .bounds_for_item(2)
                .unwrap()
        });
        drop_data_at(
            visual,
            next.center(),
            &[
                ("public.html", b"<p><b>Dropped</b> text</p>"),
                ("public.utf8-plain-text", b"Dropped text"),
            ],
        );
        reader.read_with(visual, |r, cx| {
            let source = r
                .source_input()
                .expect("the drop switched the note to Edit")
                .read(cx)
                .value()
                .to_string();
            let middle = source
                .strip_prefix("# Title\n\nFirst paragraph.\n\n")
                .and_then(|rest| rest.strip_suffix("\n\n## Next\n\nBody.\n"))
                .unwrap_or_else(|| panic!("dropped between the blocks: {source:?}"));
            assert_eq!(middle.trim(), "**Dropped** text", "{source:?}");
        });
    }

    /// #1615: plain text dropped onto the editor goes in at the drop point
    /// like a paste; nothing else changes.
    #[gpui::test]
    fn dropped_text_in_edit_is_inserted(cx: &mut TestAppContext) {
        let (reader, visual, _temp) = reader_on_note(cx);
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        let center = reader.read_with(visual, |r, cx| {
            let input = r.source_input().expect("positive control: Edit");
            assert_eq!(input.read(cx).value().as_ref(), NOTE);
            r.body_bounds.center()
        });
        drop_data_at(visual, center, &[("public.utf8-plain-text", b"XYZ")]);
        reader.read_with(visual, |r, cx| {
            let source = r.source_input().unwrap().read(cx).value().to_string();
            assert!(
                source.contains("XYZ"),
                "the text was dropped in: {source:?}"
            );
            assert_eq!(source.replacen("XYZ", "", 1), NOTE);
        });
    }
}
