//! Moves, Trash, and the editors of the notes they touch, in every pane of
//! every window on the folder (#4440, #4463). A pane that is not active is
//! swapped in for the call, so its editor is seen, saved, parked and reopened
//! like the active one.
use super::*;
use explicit_save::{ExplicitSave, SLOW_SAVE_PAUSE};
use okilum_core::link_rewrite::{moved_path, Applied, Operation, Preview};
use okilum_shell_platform::reader_instance::close_wait::SaveWait;
use okilum_shell_text::reader_move::{display_name, same_move_root, touches, unsaved_edits};
use std::collections::BTreeSet;

struct MovePane<R> {
    reader: WeakEntity<Reader>,
    owner: AnyWindowHandle,
    pane: reader_panes::PaneId,
    found: R,
}

/// Live Preview or Source, for an editor that is opened anew after a move.
fn mode(editing: &Editing) -> Option<bool> {
    (editing.store.owns_lock()).then_some(editing.live_preview.enabled)
}

impl Reader {
    fn for_each_vault_pane<R>(
        &mut self,
        cx: &mut Context<Self>,
        mut f: impl FnMut(&mut Self, &mut Context<Self>) -> R,
    ) -> Vec<MovePane<R>> {
        let root = self.vault_root.clone();
        let mut panes = vec![];
        for (reader, _) in cx.default_global::<Editors>().0.clone() {
            let mut visit = |r: &mut Self, cx: &mut Context<Self>| {
                if !same_move_root(&r.vault_root, &root) {
                    return;
                }
                let owner = r.reader_window;
                let found = r.for_each_pane(cx, |r, cx| (r.pane.id(), f(r, cx)));
                panes.extend(found.into_iter().map(|(pane, found)| MovePane {
                    reader: reader.clone(),
                    owner,
                    pane,
                    found,
                }));
            };
            if reader.entity_id() == cx.entity_id() {
                visit(self, cx);
            } else {
                let _ = reader.update(cx, visit);
            }
        }
        panes
    }

    fn follow_listed_notes(
        &mut self,
        from: &str,
        to: &str,
        files: &[String],
        cx: &mut Context<Self>,
    ) {
        // A deleted child can still have a recovery draft at its old path.
        // Only follow files included in this move, even for a whole folder.
        let files: std::collections::HashSet<_> = files.iter().collect();
        let mut seen = std::collections::HashSet::new();
        self.for_each_vault_pane(cx, |r, cx| {
            if r.has_open_vault_notes() && seen.insert(cx.entity_id()) {
                r.remap_open_vault_notes(|path| {
                    if files.contains(&*path) {
                        *path = moved_path(path, from, to);
                    }
                });
                cx.notify();
            }
        });
    }

    /// Removes trashed notes from Open / Drafts in every window on `root`,
    /// keeping rows for notes still retained as deleted in a pane of that window.
    pub(crate) fn remove_trashed_listed_notes(
        &mut self,
        root: &Path,
        trashed: &std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) -> Vec<reader_open_drafts::TrashedListedWindow> {
        let mut removed = Vec::new();
        for (reader, _) in cx.default_global::<Editors>().0.clone() {
            let mut visit = |r: &mut Self, cx: &mut Context<Self>| {
                if !same_move_root(&r.vault_root, root) || !r.has_open_vault_notes() {
                    return;
                }
                let retained: std::collections::HashSet<_> = r
                    .for_each_pane(cx, |r, _| {
                        r.deleted_current().map(|_| r.pane.current_rel.clone())
                    })
                    .into_iter()
                    .flatten()
                    .collect();
                let taken = r.take_open_vault_notes(|path| {
                    trashed.contains(path) && !retained.contains(path)
                });
                if !taken.is_empty() {
                    removed.push(reader_open_drafts::TrashedListedWindow {
                        reader: reader.clone(),
                        notes: taken,
                    });
                    cx.notify();
                }
            };
            if reader.entity_id() == cx.entity_id() {
                visit(self, cx);
            } else {
                let _ = reader.update(cx, visit);
            }
        }
        removed
    }

    pub(crate) fn restore_trashed_listed_notes(
        &mut self,
        root: &Path,
        entries: Vec<reader_open_drafts::TrashedListedWindow>,
        cx: &mut Context<Self>,
    ) {
        for reader_open_drafts::TrashedListedWindow { reader, notes } in entries {
            let visit = |r: &mut Self, cx: &mut Context<Self>| {
                if same_move_root(&r.vault_root, root) {
                    r.restore_open_vault_notes(notes);
                    cx.notify();
                }
            };
            if reader.entity_id() == cx.entity_id() {
                visit(self, cx);
            } else {
                let _ = reader.update(cx, visit);
            }
        }
    }

    fn shows_moved(&self, paths: &[String]) -> bool {
        touches(paths, self.selected_file()) || touches(paths, &self.pane.current_rel)
    }

    /// The editor of another file shown over a moved note stays as it is.
    fn take_moved_editor(&mut self, paths: &[String]) -> Option<Editing> {
        let moved = touches(paths, self.selected_file());
        self.pane.editing.take_if(|_| moved)
    }

    fn editor_unsaved(&self, cx: &mut Context<Self>) -> bool {
        let editing = self.pane.editing.as_ref();
        editing.is_some_and(|editing| editing.is_dirty(cx) || editing.table_pending(cx))
    }

    /// Not saved for the person here: it may be a draft just brought back.
    pub(crate) fn check_active_editor(
        &self,
        from: &str,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let note = self.selected_file();
        anyhow::ensure!(
            !touches(&[from.to_owned()], note) || !self.editor_unsaved(cx),
            unsaved_edits(note, "this pane")
        );
        Ok(())
    }

    pub(crate) fn edited_in_any_pane(&mut self, rel: &str, cx: &mut Context<Self>) -> bool {
        self.for_each_vault_pane(cx, |r, _| {
            r.pane.editing.is_some() && r.selected_file() == rel
        })
        .iter()
        .any(|pane| pane.found)
    }

    /// Refuses, with the note's name, while one of `paths` (or a note below it)
    /// has text in an editor that its file does not have. In another pane it is
    /// saved now if possible, so the next try can pass.
    pub(crate) fn check_move_editors(
        &mut self,
        paths: &[String],
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.move_applying,
            "A move is already being applied in this window"
        );
        let own = (cx.entity_id(), self.pane.id());
        let unsaved = self.for_each_vault_pane(cx, |r, cx| {
            (touches(paths, r.selected_file()) && (r.move_applying || r.editor_unsaved(cx)))
                .then(|| r.selected_file().to_owned())
        });
        let Some((pane, note)) = unsaved
            .iter()
            .find_map(|pane| pane.found.as_ref().map(|note| (pane, note)))
        else {
            return Ok(());
        };
        let place = match (pane.reader.entity_id() == own.0, pane.pane == own.1) {
            (true, true) => "this pane",
            (true, false) => "the other pane",
            _ => "another window",
        };
        if place != "this pane" {
            self.save_editors_for_move(true, cx);
        }
        anyhow::bail!(unsaved_edits(note, place))
    }

    /// Saves every unsaved editor of the folder on its worker: a move also
    /// rewrites links in notes that are known only later. True while one of
    /// these saves runs; `first` is false when asked again.
    pub(crate) fn save_editors_for_move(&mut self, first: bool, cx: &mut Context<Self>) -> bool {
        self.for_each_vault_pane(cx, |r, cx| r.save_for_wait(first, false, cx).is_busy())
            .into_iter()
            .any(|p| p.found)
    }

    pub(super) fn save_panes_for_close(&mut self, first: bool, cx: &mut Context<Self>) -> SaveWait {
        SaveWait::fold(self.for_each_pane(cx, |r, cx| {
            let s = r.save_for_wait(first, true, cx);
            if s == SaveWait::StartedNew || (first && s == SaveWait::Running) {
                r.explain_waiting(SLOW_SAVE_PAUSE, cx);
            }
            s
        }))
    }

    fn save_for_wait(&mut self, first: bool, closing: bool, cx: &mut Context<Self>) -> SaveWait {
        let skip = self.read_only || self.move_applying || self.pane.deleted_note.is_some();
        if skip || !self.editor_unsaved(cx) {
            return SaveWait::Idle;
        }
        let Some(e) = self.pane.editing.as_ref() else {
            return SaveWait::Idle;
        };
        // A move waits for a Save or an exit. A close waits for any save but takes
        // over from an exit, which saves by itself: typing would not count.
        let theirs = !closing && e.save_asked();
        if e.autosaving.is_some() && (theirs || closing != e.exit.is_some()) {
            if closing && first && !e.save_asked() {
                self.pane.editing.as_mut().unwrap().explicit_save = ExplicitSave::Close;
            }
            return SaveWait::Running;
        }
        // These need the person, and a failed save is not repeated by itself.
        let blocked = e.conflict_detected || e.composing(cx) || (e.save_failed && !first);
        if blocked || e.table_pending(cx) || !self.own_modified_buffer(cx) {
            return SaveWait::Idle;
        }
        let Some(e) = self.pane.editing.as_mut() else {
            return SaveWait::Idle;
        };
        let snap = e.input.read(cx).source_snapshot();
        let text = DraftText::from_identified_rope(snap.text.rope().clone(), snap.text.id());
        e.draft_stamp = snap.stamp;
        if !e.store.snapshot().same(&text) {
            e.store.queue_reset_snapshot(text);
        }
        if !e.is_dirty(cx) {
            return SaveWait::Idle;
        }
        if !e.store.has_pending_revision() && (closing || !first) {
            return SaveWait::Running; // Saved; its recovery copy is still being written.
        }
        // Takes over from an automatic save that still runs: the core lets this
        // one write only after that one, on top of what that one wrote.
        e.saves = e.saves.wrapping_add(1);
        if !e.save_asked() {
            use ExplicitSave::{Close, Move};
            e.explicit_save = if closing { Close } else { Move };
        }
        e.exit = None;
        let input = e.input.entity_id();
        self.start_save(input, cx);
        let e = self.pane.editing.as_ref();
        SaveWait::started(e.is_some_and(|e| e.autosaving.is_some()), first)
    }

    pub(crate) fn finish_move_editor(&mut self, cx: &mut Context<Self>) {
        self.move_applying = false;
        self.for_each_pane(cx, |r, cx| {
            if let Some(editing) = &r.pane.editing {
                let input = editing.input.clone();
                input.update(cx, |input, cx| input.set_disabled(false, cx));
            }
            r.resume_live_preview(cx);
        });
        self.resume_saving_in_every_pane(cx);
    }

    /// `pane` after a move or its undo: `to` says where a path is now. The
    /// editor of a note that stayed is given back; the one of a moved note is
    /// opened at the new place, in an inactive pane when that is active again.
    #[allow(clippy::too_many_arguments)]
    fn follow_move(
        &mut self,
        pane: reader_panes::PaneId,
        shown: &str,
        editing: Option<Editing>,
        reopen: Option<bool>,
        to: impl Fn(&str) -> String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.is_active_pane(pane);
        if self.surface_mut(pane).is_none() {
            return;
        }
        if !active {
            self.swap_panes();
        }
        let frozen = std::mem::replace(&mut self.move_applying, false);
        for path in &mut self.pane.navigation.history {
            *path = to(path);
        }
        let note = to(&self.pane.current_rel);
        if note != self.pane.current_rel {
            // A title from the text stays; the index does not know the path yet.
            if self.pane.current_title == display_name(&self.pane.current_rel) {
                self.pane.current_title = display_name(&note);
            }
            self.pane.current_rel = note;
        }
        let next = to(shown);
        let parked = editing.is_some();
        if parked {
            self.pane.editing = editing.filter(|_| next == shown);
        }
        let file = self.pane.file_preview.is_some();
        if let Some(file) = self.pane.file_preview.as_mut() {
            file.rel.clone_from(&next); // The next move looks for it there.
        }
        if let Some(editing) = self.pane.editing.as_mut().filter(|_| parked) {
            let input = editing.input.clone();
            input.update(cx, |input, cx| input.set_disabled(false, cx));
            editing.sync_input_to_store(window, cx);
            self.resume_live_preview(cx);
            if !active {
                self.show_typed_text(cx); // The move may have rewritten its links.
            }
        } else if !file {
            self.prepare_document(&self.pane.current_rel.clone(), None, None, window, cx);
        }
        let open = self.pane.editing.is_none() && (reopen.is_some() || (file && next != shown));
        if !active {
            self.swap_panes();
        }
        if open {
            self.run_for_pane(pane, window, cx, move |r, window, cx| {
                if r.selected_file() != next {
                    // Moved again, or replaced, before the pane was active.
                } else if file {
                    r.preview_file(&next, window, cx);
                } else if r.pane.editing.is_none() {
                    r.toggle_source(window, cx);
                    r.set_live_preview(reopen.unwrap_or_default(), window, cx);
                }
            });
        }
        self.move_applying = frozen;
        cx.notify();
    }

    pub(crate) fn apply_link_move(
        &mut self,
        preview: &Preview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Task<anyhow::Result<Applied>>> {
        let mut paths = preview.editor_paths();
        paths.push(preview.from.clone());
        self.check_move_editors(&paths, cx)?;
        let state = self
            .session_directory
            .clone()
            .ok_or_else(|| anyhow::anyhow!("No recovery storage"))?;
        let own = (cx.entity_id(), self.pane.id());
        let mut stores = vec![];
        let parked = self.for_each_vault_pane(cx, |r, cx| {
            if !r.shows_moved(&paths) {
                return None;
            }
            r.move_applying = true;
            r.pane.navigation.preparation_generation =
                r.pane.navigation.preparation_generation.wrapping_add(1);
            cx.notify();
            let shown = r.selected_file().to_owned();
            let (store, ui) = r.take_moved_editor(&paths).map(|e| e.park(cx)).unzip();
            stores.push((shown.clone(), store));
            Some((shown, ui))
        });
        let root = self.vault_root.clone();
        let preview = preview.clone();
        self.move_applying = true;
        self.pane.navigation.preparation_generation =
            self.pane.navigation.preparation_generation.wrapping_add(1);
        let worker_preview = preview.clone();
        let worker = cx.background_executor().spawn(async move {
            let result = (|| -> anyhow::Result<_> {
                let mut open = std::collections::BTreeMap::new();
                for (path, store) in &mut stores {
                    // One opened by default owns nothing until it is typed in.
                    if let Some(store) = store.as_mut().filter(|store| store.owns_lock()) {
                        anyhow::ensure!(open.insert(path.clone(), store).is_none(), "{path} is open in multiple source editors; close duplicate editors before moving");
                    }
                }
                open.values_mut()
                    .try_for_each(|store| store.refresh_from_disk().map(|_| ()))?;
                worker_preview.apply(&root, &state, &mut open)
            })();
            for store in stores.iter_mut().filter_map(|(_, store)| store.as_mut()) {
                if !store.owns_lock() {
                    // Fails for the moved note, whose editor is opened anew.
                    let _ = store.refresh_from_disk();
                }
            }
            (result, stores, root)
        });
        Ok(cx.spawn_in(window, async move |this, cx| {
            let (result, stores, root) = worker.await;
            let moved = result.as_ref().is_ok_and(|a| a.moved);
            if moved {
                let _ = this.update(cx, |r, cx| {
                    if r.vault_root == root {
                        r.follow_listed_notes(&preview.from, &preview.to, &paths, cx);
                    }
                });
            }
            let reopen = result.as_ref().is_ok_and(|a| a.warning.is_none());
            let to = |path: &str| {
                if moved {
                    moved_path(path, &preview.from, &preview.to)
                } else {
                    path.to_owned()
                }
            };
            let parked = parked.into_iter().filter_map(|p| {
                let (shown, ui) = p.found?;
                Some((p.reader, p.owner, p.pane, shown, ui))
            });
            for ((reader, owner, pane, shown, ui), (_, store)) in parked.zip(stores) {
                let editing = ui.zip(store).map(|(ui, store)| ui(store));
                let _ = owner.update(cx, |_, window, cx| {
                    reader.update(cx, |r, cx| {
                        let mine = cx.entity_id() == own.0;
                        if mine && pane == own.1 && r.is_active_pane(pane) {
                            // Stays frozen until complete_move has replaced it.
                            r.pane.editing = editing.or(r.pane.editing.take());
                            cx.notify();
                            return;
                        }
                        if !mine {
                            r.move_applying = false;
                            if moved {
                                r.tree.note_moved(&preview.from, &preview.to);
                                r.remap_move_sidebar(&preview.from, &preview.to, cx);
                            }
                        }
                        let mode = editing.as_ref().and_then(mode).filter(|_| reopen);
                        r.follow_move(pane, &shown, editing, mode, to, window, cx);
                        if !mine {
                            r.resume_saving_in_every_pane(cx);
                        }
                    })
                });
            }
            result
        }))
    }

    pub(crate) fn revert_link_move(
        &mut self,
        path: &Path,
        state: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(!self.read_only, "This vault is read-only.");
        let operation = Operation::load(path)?;
        anyhow::ensure!(
            same_move_root(&operation.root, &self.vault_root),
            "Recovery belongs to a different folder"
        );
        let (from, to) = (&operation.from, &operation.to);
        let paths: Vec<_> = operation
            .files
            .keys()
            .flat_map(|p| [p.clone(), moved_path(p, from, to)])
            .chain([from.clone(), to.clone()])
            .collect();
        self.check_move_editors(&paths, cx)?;
        // The files are reopened by the undo, so their editors let go of them.
        let closed = self.for_each_vault_pane(cx, |r, _| {
            r.shows_moved(&paths).then(|| {
                let mode = r.take_moved_editor(&paths).as_ref().and_then(mode);
                (r.selected_file().to_owned(), mode)
            })
        });
        let result = Operation::revert(path, state);
        let undone = result.is_ok();
        let back = |path: &str| {
            if undone {
                moved_path(path, to, from)
            } else {
                path.to_owned()
            }
        };
        for closed in closed {
            let Some((shown, mode)) = closed.found else {
                continue;
            };
            if closed.reader.entity_id() == cx.entity_id() {
                self.follow_move(closed.pane, &shown, None, mode, back, window, cx);
            } else {
                let _ = closed.owner.update(cx, |_, window, cx| {
                    closed.reader.update(cx, |r, cx| {
                        r.follow_move(closed.pane, &shown, None, mode, back, window, cx)
                    })
                });
            }
        }
        if undone {
            self.follow_listed_notes(to, from, &paths, cx);
            if let Some(opened) = self.inbox_opened.as_mut() {
                opened.undo_move(&operation.root, from, to);
            }
            self.for_each_vault_pane(cx, |r, cx| {
                r.tree.note_moved(to, from);
                r.remap_move_sidebar(to, from, cx);
                cx.notify();
            });
            let mut changes = okilum_core::Changes {
                changed: operation.files.keys().cloned().collect(),
                removed: std::collections::BTreeSet::from([to.clone()]),
                ..Default::default()
            };
            if operation.directory.is_some() {
                changes.directories.extend([from.clone(), to.clone()]);
            }
            changes.changed.insert(from.clone());
            self.queue_vault_mutation(changes, cx);
        }
        result
    }

    fn hits_trash(rel: &str, reader: &Self) -> bool {
        Self::editor_in_trash(rel, reader) || touches(&[rel.to_owned()], &reader.pane.current_rel)
    }

    /// The editor of another file shown over a trashed note stays as it is.
    fn editor_in_trash(rel: &str, reader: &Self) -> bool {
        touches(&[rel.to_owned()], reader.selected_file())
    }

    pub(crate) fn trash_paths(&mut self, rel: &str, cx: &mut Context<Self>) -> BTreeSet<PathBuf> {
        let root = self.vault_root.clone();
        self.for_each_vault_pane(cx, |r, _| {
            (r.pane.editing.is_some() && Self::editor_in_trash(rel, r))
                .then(|| root.join(r.selected_file()))
        })
        .into_iter()
        .filter_map(|pane| pane.found)
        .collect()
    }

    /// `paths` keeps those no taken editor holds the lock of: the caller reserves them.
    pub(crate) fn take_trash_editors(
        &mut self,
        rel: &str,
        paths: &mut BTreeSet<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Vec<(reader_panes::PaneId, String, Editing)> {
        let taken = self.for_each_vault_pane(cx, |r, _| {
            let within = Self::editor_in_trash(rel, r);
            let editing = r.pane.editing.take_if(|_| within)?;
            Some((r.pane.id(), r.selected_file().to_owned(), editing))
        });
        let held: Vec<_> = taken.into_iter().filter_map(|pane| pane.found).collect();
        let locked = held.iter().filter(|(.., e)| e.store.owns_lock());
        let locked: Vec<_> = locked.map(|(_, n, _)| self.vault_root.join(n)).collect();
        paths.retain(|path| !locked.contains(path));
        held
    }

    /// Back to the panes that still show the same file.
    pub(crate) fn restore_trash_editors(
        &mut self,
        mut held: Vec<(reader_panes::PaneId, String, Editing)>,
        cx: &mut Context<Self>,
    ) {
        self.for_each_vault_pane(cx, |r, _| {
            let shown = |(pane, note, _): &(_, String, _)| {
                *pane == r.pane.id() && note == r.selected_file() && r.pane.editing.is_none()
            };
            if let Some(ix) = held.iter().position(shown) {
                r.pane.editing = Some(held.swap_remove(ix).2);
            }
        });
    }

    /// Closes every pane that showed the trashed path, in every window.
    pub(crate) fn close_trash_panes(
        &mut self,
        rel: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_own_trash_panes(rel, window, cx);
        let own = cx.entity_id();
        for pane in self.for_each_vault_pane(cx, |r, _| Self::hits_trash(rel, r)) {
            if pane.found && pane.reader.entity_id() != own {
                let _ = pane.owner.update(cx, |_, w, cx| {
                    let _ = pane
                        .reader
                        .update(cx, |r, cx| r.close_own_trash_panes(rel, w, cx));
                });
            }
        }
    }

    fn close_own_trash_panes(&mut self, rel: &str, window: &mut Window, cx: &mut Context<Self>) {
        // An already retained external version is still the only copy
        // of that displayed text. Explicit Trash must not discard it.
        if self.deleted_current().is_some() && Self::hits_trash(rel, self) {
            self.show_empty_vault(window, cx);
        } else {
            self.close_trash_pane(rel, window, cx);
        }
        if self.split.is_none() {
            return;
        }
        let (focus, encoding) = (window.focused(cx), self.note_encoding);
        self.swap_panes();
        // Its question would be about a note that is not the active one: a
        // retained copy stays here and asks when the person leaves it.
        let closed = self.deleted_current().is_none() && self.close_trash_pane(rel, window, cx);
        self.swap_panes();
        if closed {
            // The title, Contents, encoding and session record belong to the
            // window; closing the inactive pane has just emptied them.
            self.note_encoding = encoding;
            self.pane.last_recorded_document = None;
            self.pane_activated(window, cx);
            if let Some(focus) = focus {
                window.focus(&focus, cx);
            }
        }
    }

    fn close_trash_pane(&mut self, rel: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !Self::hits_trash(rel, self) {
            return false;
        }
        if self.pane.file_preview.is_some() && !Self::editor_in_trash(rel, self) {
            self.pane.current_rel.clear();
            self.pane.current_title.clear();
            return false;
        }
        self.pane.editing = None;
        self.pane.deleted_note = None;
        self.continue_deleted_navigation(
            Box::new(|this, window, cx| this.show_empty_vault(window, cx)),
            window,
            cx,
        );
        true
    }
}
