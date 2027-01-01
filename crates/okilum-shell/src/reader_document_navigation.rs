use super::*;

impl Reader {
    pub(super) fn open_note(
        &mut self,
        rel: &str,
        jump_term: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_note_at(rel, jump_term, None, window, cx);
    }

    /// `open_note`, scrolled to the heading `[[note#Heading]]` names (#49).
    /// A heading that is not in the note opens at the top, like Obsidian.
    pub(super) fn open_note_at(
        &mut self,
        rel: &str,
        jump_term: Option<&str>,
        heading: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_note_landing(rel, jump_term, heading, None, window, cx);
    }

    /// `open_note_at`, or at a file line from an external link (#1049).
    pub(super) fn open_note_landing(
        &mut self,
        rel: &str,
        jump_term: Option<&str>,
        heading: Option<&str>,
        landing: Option<prepared_links::Landing>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_note(rel, (jump_term, heading), landing, false, window, cx);
    }

    pub(super) fn open_selected_note(
        &mut self,
        rel: &str,
        jump: Option<&str>,
        heading: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_note(rel, (jump, heading), None, true, window, cx);
    }

    fn navigate_note(
        &mut self,
        rel: &str,
        location: (Option<&str>, Option<&str>),
        landing: Option<prepared_links::Landing>,
        explicit_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_link_click_notices(window, cx);
        self.cancel_workspace_restore();
        self.ui_state.now_page = false;
        #[cfg(target_os = "macos")]
        let logical = reader_icloud::logical_path(Path::new(rel));
        #[cfg(target_os = "macos")]
        let rel = logical.to_str().unwrap_or(rel);
        if self.project_navigation.active.is_none() {
            self.close_project(window, cx);
        }
        self.project_navigation.section = reader_project_navigation::Section::Reader;
        self.tree_preview.close();
        if rel.is_empty() {
            self.show_empty_vault(window, cx);
            return;
        }
        if okilum_core::excalidraw::is_drawing(rel) || !rel.to_lowercase().ends_with(".md") {
            self.preview_file(rel, window, cx);
            return;
        }
        self.clear_hover(cx);
        // A log or audio view takes its own focus along; the note gets it.
        self.refocus_if_lost |= self.pane.file_preview.is_some();
        self.pane.file_preview = None;
        if explicit_selection {
            self.prepare_selected_document(rel, location, window, cx);
        } else if let Some(landing) = landing {
            self.prepare_link_document(rel, landing, location.1, window, cx);
        } else {
            self.prepare_document(rel, location.0, location.1, window, cx);
        }
    }

    pub(super) fn accept_prepared_document(
        &mut self,
        request: prepared_links::DocumentRequest,
        document: anyhow::Result<prepared_links::PreparedDocument>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.accept_prepared_document_using(request, document, None, window, cx);
        #[cfg(any(unix, windows))]
        self.refresh_agent_proposals(cx);
    }

    pub(super) fn accept_prepared_document_using(
        &mut self,
        request: prepared_links::DocumentRequest,
        document: anyhow::Result<prepared_links::PreparedDocument>,
        prepared_content: Option<Entity<TextViewState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A note can disappear while the requested target is being prepared.
        // Root publications have already checked before changing vault_root.
        if prepared_content.is_none() {
            if self.leaving_deleted_note(Some(&request.rel), cx) {
                self.ask_leaving_deleted_note(
                    Box::new(move |this, window, cx| {
                        this.accept_prepared_document_using(
                            request,
                            document,
                            prepared_content,
                            window,
                            cx,
                        );
                    }),
                    window,
                    cx,
                );
                return;
            }
            if self.deleted_current().is_some() && request.rel == self.pane.current_rel {
                return;
            }
        }
        if self.pane.editing.is_some() {
            return;
        }
        self.clear_hover(cx);
        if request.rel != self.pane.current_rel {
            self.archive_lookup_notice = None;
            if self.single_file {
                self.refresh_quick_viewer_vault(cx);
            }
        }
        use okilum_core::note_symlink::{self, LinkKind, UnavailableNoteLink};
        let link = note_symlink::classify(&self.vault_root, &self.vault_root.join(&request.rel));
        let document = document.or_else(|error| match note_symlink::unavailable_reason(&error) {
            Some(reason) => Ok(prepared_links::PreparedDocument::unavailable(reason)),
            None => Err(error),
        });
        let prepared_links::PreparedDocument {
            unavailable_reason,
            outside_link,
            title,
            canonical_source,
            encoding,
            built_in,
            source,
            original: original_body,
            identities,
            frontmatter,
            outline: prepared_outline,
        } = match document {
            Ok(document) if document.outside_link && link != LinkKind::Outside => {
                prepared_links::PreparedDocument::unavailable(UnavailableNoteLink::OutsideVault)
            }
            _ if link == LinkKind::Outside
                && !document.as_ref().is_ok_and(|doc| doc.outside_link) =>
            {
                prepared_links::PreparedDocument::unavailable(UnavailableNoteLink::OutsideVault)
            }
            Ok(document) => document,
            Err(error) => {
                diagnostic_error!("Document unavailable: {error:#}");
                self.window_opened(None, cx);
                #[cfg(target_os = "macos")]
                if let Some(error) = error.downcast_ref::<reader_icloud::DownloadError>() {
                    self.link_notice = Some(error.to_string().into());
                    cx.notify();
                    return;
                }
                let notice = if matches!(link, LinkKind::Unavailable | LinkKind::Directory) {
                    note_symlink::UNAVAILABLE
                } else {
                    "This note couldn’t be opened. Check that it is available and you have permission to read it."
                };
                self.link_notice = Some(notice.into());
                cx.notify();
                return;
            }
        };
        let prepared_content = prepared_content.filter(|_| unavailable_reason.is_none());
        let rel = request.rel.as_str();
        let jump_term = request.jump.as_deref();
        let heading = request
            .heading
            .as_deref()
            .filter(|_| unavailable_reason.is_none());
        let heading_ix = if let Some(target) = heading {
            let result = if self.pane.use_html {
                Err("Heading navigation is unavailable in HTML mode.")
            } else {
                okilum_core::document_links::heading(&source, target).map(|h| h.block)
            };
            match result {
                Ok(ix) => Some(ix),
                Err(reason) => {
                    self.link_notice = Some(reason.into());
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        self.link_notice = unavailable_reason
            .map(UnavailableNoteLink::message)
            .map(Into::into);
        self.pane.link_choices.clear();
        let place = self.retained_document_position(cx);
        // A root publication clears history before replacing its old document;
        // do not attribute that old viewport to the newly published root.
        if self
            .pane
            .navigation
            .history
            .get(self.pane.navigation.history_ix)
            == Some(&self.pane.current_rel)
        {
            self.pane.navigation.places.insert(
                (self.vault_root.clone(), self.pane.current_rel.clone()),
                place,
            );
        }
        self.cancel_pending_landing();
        self.pane.navigation.generation = self.pane.navigation.generation.wrapping_add(1);
        if request.history_index.is_none() {
            if let Some(position) = self
                .pane
                .navigation
                .history_positions
                .get_mut(self.pane.navigation.history_ix)
            {
                *position = place;
            }
        }
        // Focus inside the table overlay returns to the document when a link
        // in the overlay navigates (#368).
        let content_had_focus = self
            .visible_markdown()
            .read(cx)
            .focus_handle()
            .is_focused(window)
            || self.pane.table_overlay.as_ref().is_some_and(|overlay| {
                overlay.read(cx).focus_handle().contains_focused(window, cx)
            });
        // The empty vault page draws no note, so `focus_document` gives the
        // Reader's own handle in its place; a note opened from there (a
        // compact navigator click, #677) takes that focus as it would from
        // the note it replaces (#2957). A root publication keeps the startup
        // focus on the Reader.
        let document_focus_held_by_reader = prepared_content.is_none()
            && self.empty_vault_shown()
            && self.focus_handle.is_focused(window);
        // A new state owns this document's parse/list. An old document's list
        // can never satisfy heading/Back readiness while replacement parses.
        let staged = prepared_content.is_some();
        self.pane.content = prepared_content.unwrap_or_else(|| {
            cx.new(|cx| {
                let state = if self.pane.use_html {
                    TextViewState::html("", cx)
                } else {
                    TextViewState::markdown("", cx)
                };
                state
                    .scrollable(true)
                    .selectable(true)
                    .selection_format(self.sel_format)
                    .retain_selection_on_layout(true)
            })
        });
        self.pane._content_sub = cx.observe(&self.pane.content, |this, _, cx| {
            this.record_usable_document(cx);
            this.content_changed(cx);
        });
        // Transfer focus only at replacement; asynchronous landing never steals it.
        if content_had_focus || document_focus_held_by_reader {
            window.focus(&self.pane.content.read(cx).focus_handle().clone(), cx);
        }
        self.invalidate_links();
        self.pane.link_presentations = Arc::default();
        self.pane.link_original_source = original_body.as_deref().map(Arc::from);
        self.pane.link_rendered_source = Some(Arc::from(source.as_str()));
        self.pane.link_identities = Arc::new(identities);
        self.pane.outside_link = outside_link;
        self.pane.find_open &= !outside_link;
        let configured = reader_plugins(
            self.vault_root.clone(),
            TextView::new(&self.pane.content),
            cx.entity().downgrade(),
            self.sel_format,
            self.pane.link_presentations.clone(),
            &self.pane.link_identities,
            self.agent_document_enabled(cx),
        );
        {
            let _phase = reader_diagnostics::phase(cx, "note_open_set_text");
            self.pane.content.update(cx, |s, cx| {
                configured.prepare_state(s, cx);
                s.set_search_query("", cx);
                s.set_text_with_source(&source, original_body.map(SharedString::from), cx);
                if let Some(term) = jump_term {
                    s.set_search_query(term, cx);
                }
            });
        }
        self.arm_loading_indicator(cx);
        self.trace_note_body(source.len(), window, cx);
        if self.pane.use_html {
            self.pane.outline = Vec::new();
            self.outline_list
                .reset_with_uniform_height(0, px(OUTLINE_ROW_HEIGHT));
        } else if let Some(outline) = prepared_outline {
            self.pane.outline = outline;
            self.outline_list
                .reset_with_uniform_height(self.pane.outline.len(), px(OUTLINE_ROW_HEIGHT));
        } else {
            self.pane.outline = Vec::new();
            self.outline_list
                .reset_with_uniform_height(0, px(OUTLINE_ROW_HEIGHT));
            let source_for_outline: Arc<str> = Arc::from(source.as_str());
            let generation = self.pane.navigation.generation;
            cx.spawn(async move |this, cx| {
                let outline_source = source_for_outline.clone();
                let outline =
                    cx.background_executor()
                        .spawn(async move {
                            std::panic::catch_unwind(|| note_outline(&outline_source))
                                .unwrap_or_else(|_| {
                                    diagnostic_error!("Note outline preparation panicked");
                                    Vec::new()
                                })
                        })
                        .await;
                let _ = this.update(cx, |this, cx| {
                    if this.pane.navigation.generation != generation
                        || this.pane.editing.is_some()
                        || this.pane.note_source.as_str() != source_for_outline.as_ref()
                    {
                        return;
                    }
                    let _phase = reader_diagnostics::phase(cx, "note_open_heading_inventory");
                    this.pane.outline = outline;
                    this.outline_list
                        .reset_with_uniform_height(this.pane.outline.len(), px(OUTLINE_ROW_HEIGHT));
                    cx.notify();
                });
            })
            .detach();
        }
        self.pane.properties = frontmatter
            .as_deref()
            .map(okilum_core::properties::parse)
            .unwrap_or_else(|| Ok(Vec::new()));
        self.pane.typed_navigation = Default::default();
        let same =
            self.pane.current_rel == rel && self.pane.note_canonical_source == canonical_source;
        self.pane.query_navigation.replace_document(same);
        self.pane.note_source = source;
        self.pane.note_canonical_source = canonical_source;
        self.pane.built_in_document = built_in;
        self.note_encoding = encoding;
        if !built_in && request.history_index.is_none() {
            self.quick_open.model.remember(rel);
        }
        if self.pane.current_rel != rel {
            self.pane.timeline = None;
        }
        // Every way of reaching another note (history, links, tree) ends up here:
        // the Tasks view of the reminders note ends when another note is shown.
        #[cfg(any(unix, windows))]
        if rel != self.reminder_prefs.note {
            self.reminders_view = false;
        }
        self.project_navigation.dashboard_visible = false; // Accepted note; all existing save/navigation guards have passed.
        self.close_t3_dashboard_chat();
        self.pane.current_rel = rel.to_string();
        self.pane.file_preview = if okilum_core::excalidraw::is_drawing(rel) {
            reader_files::FilePreview::load(&self.vault_root, rel)
                .ok()
                .map(|mut preview| {
                    let reader_edit = cx.entity().downgrade();
                    let reader_notify = reader_edit.clone();
                    preview.drawing = Some(cx.new(|_| {
                        reader_drawing::FileHandle::new(
                            Rc::new(move |path, window, cx| {
                                let _ = reader_edit
                                    .update(cx, |reader, cx| reader.edit_drawing(path, window, cx));
                            }),
                            Rc::new(move |cx| {
                                let _ = reader_notify.update(cx, |_, cx| cx.notify());
                            }),
                        )
                    }));
                    preview
                })
        } else {
            None
        };
        self.pane.table_overlay = None;
        self.discover_source_recovery(cx);
        if !built_in {
            self.note_opened(cx);
            self.remember_recent_document(cx);
        }
        self.pane.usable_document = true;
        self.record_usable_document(cx);
        self.refresh_link_preparation(cx);
        self.pane.draft_title = self
            .current_draft()
            .as_deref()
            .map(reader_untitled::default_label);
        self.pane.current_title = self.pane.draft_title.clone().unwrap_or_else(|| {
            quick_open::drawing_title(rel)
                .or(title)
                .unwrap_or_else(|| self.note_label(rel))
        });
        self.set_backlinks(self.vault.backlinks(rel), true);
        self.show_window_title(Some(self.pane.current_title.clone()), window, cx);
        if request.history_index.is_none()
            && (heading.is_some()
                || self
                    .pane
                    .navigation
                    .history
                    .get(self.pane.navigation.history_ix)
                    .map(String::as_str)
                    != Some(rel))
        {
            // A new branch: forward entries are dropped, like a browser.
            self.pane.navigation.push_history(rel.to_owned());
        }
        if self.pane.find_open {
            self.run_find(window, cx);
        }

        // Scroll to top now; if jumping, scroll again once the new text has
        // been parsed and the block list rebuilt (deferred, best-effort).
        self.pane
            .content
            .read(cx)
            .list_state()
            .scroll_to_reveal_item(0);
        // The reader's list has one item per top-level block, in source
        // order, so the heading's block index in the rendered source is its
        // item index. Plugins replace a block, never split or merge one.
        if let Some(ix) = heading_ix {
            self.scroll_to_block(ix, cx);
        }
        if let Some(index) = request.history_index {
            self.pane.navigation.history_ix = index;
        }
        if let Some(position) = request.restore_position {
            self.land_position(position, staged, cx);
        }
        if self.shared_session.is_some() {
            self.window_opened(Some(self.selected_file()), cx);
            self.restore_ui_state(window, cx);
        }
        cx.notify();
    }

    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.outside_link && self.pane.file_preview.is_none() {
            return;
        }
        if let Some(pdf) = self.pdf_viewer().cloned() {
            pdf.update(cx, |pdf, cx| pdf.open_find(window, cx));
            return;
        }

        if self.pane.editing.is_none() || self.pane.file_preview.is_some() {
            if let Some(target) = self.viewer_find_target(cx) {
                target.focus(window, cx);
                return;
            }
        }
        if self.pane.file_preview.is_some() && self.pane.editing.is_none() {
            if let Some(code) = self
                .pane
                .file_preview
                .as_ref()
                .and_then(|p| p.code.as_ref())
            {
                code.update(cx, |code, cx| {
                    code.open_paged_find(window, cx);
                });
            }
            return;
        }
        self.quick_open.open = false;
        self.quick_open.invalidate();
        if self.pane.editing.is_some() {
            self.open_source_find(cx);
            return;
        }
        self.resizing_panel = None;
        // Docked panels stay while finding; a compact overlay would cover
        // the matches, so it closes.
        let available = f32::from(self.body_bounds.size.width);
        if reader_layout::overlay(available) {
            let active = self.panels.dismiss_target(available);
            self.panels.close(active);
        }
        self.pane.find_open = true;
        self.pane.find_input.update(cx, |s, cx| s.focus(window, cx));
        self.run_find(window, cx);
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pane.find_open = false;
        self.visible_markdown()
            .update(cx, |s, cx| s.set_search_query("", cx));
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Recompute the matches for the find term and re-mark the note.
    pub(super) fn run_find(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.typed_navigation.active.get() {
            self.pane
                .typed_navigation
                .scroll
                .set_offset(point(px(0.), px(0.)));
            cx.notify();
            return;
        }
        let term = self.pane.find_input.read(cx).value().trim().to_string();
        let sensitive = reader_ui_state::find_case_sensitive(cx);
        self.visible_markdown().update(cx, |s, cx| {
            s.set_search_case_sensitive(sensitive, cx);
            s.set_search_query(term, cx);
        });
        cx.notify();
    }

    pub(super) fn find_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.pane.typed_navigation.active.get() {
            cx.notify();
            return;
        }
        let shown = self.visible_markdown();
        if self.pane.query_navigation.note_shown() && shown.read(cx).search_status().1 > 0 {
            self.cancel_pending_landing();
        }
        shown.update(cx, |s, cx| s.step_search_match(delta, cx));
        cx.notify();
    }

    /// Scroll the reader so top-level block `ix` is at the top of the view,
    /// once the new text has been parsed (deferred, best-effort). Used for
    /// heading targets, where "at the top" is what a reader expects (#49).
    pub(super) fn scroll_to_block(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.scroll_to_position(
            ListOffset {
                item_ix: ix,
                offset_in_item: px(0.),
            },
            cx,
        );
    }

    /// Land at a saved place, at once if the note is prepared. False if it lands later.
    pub(super) fn restore_place(
        &mut self,
        place: reader_ui_state::Position,
        cx: &mut Context<Self>,
    ) -> bool {
        let home = reader_typed_view::is_area_home(self);
        let content = &self.pane.content;
        if !home && content.update(cx, |s, cx| s.scroll_to_prepared_position(place.list(), cx)) {
            return true;
        }
        self.land_position(place, home, cx);
        self.pane.navigation.pending_landing.is_none()
    }

    pub(super) fn clear_landing_notice(&mut self) -> bool {
        if self.link_notice.as_deref().is_some_and(|notice| {
            notice.starts_with("The document did not finish rendering at the requested position.")
                || notice.starts_with("Could not render the requested position:")
        }) {
            self.link_notice = None;
            true
        } else {
            false
        }
    }

    pub(super) fn cancel_pending_landing(&mut self) {
        self.clear_landing_notice();
        self.pane.query_navigation.forget_stand_in();
        self.pane.navigation.pending_landing = None;
        self.pane.landing_poll_task = None;
        self.pane.navigation.landing_generation =
            self.pane.navigation.landing_generation.wrapping_add(1);
    }

    pub(super) fn scroll_to_position(
        &mut self,
        position: impl Into<reader_ui_state::Position>,
        cx: &mut Context<Self>,
    ) {
        self.land_position(position.into(), false, cx);
    }

    /// Scroll to top-level block `ix` as a click on an «On this page» row
    /// does: when the shown document is already prepared, the list moves now,
    /// so the frame drawn for the click already shows the heading on top.
    /// Otherwise it lands as [`Self::scroll_to_block`] does, once parsing
    /// finishes (#4052).
    pub(super) fn jump_to_block(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.land_position(
            reader_ui_state::Position {
                item: ix,
                ..Default::default()
            },
            true,
            cx,
        );
    }

    /// Record `position` as the pending landing and apply it once the shown
    /// document is prepared. `now` tries that before the first poll: the
    /// poll runs on a 50 ms timer, independent of painting, so without it a
    /// ready document kept showing the old place for one or more frames.
    fn land_position(
        &mut self,
        position: reader_ui_state::Position,
        now: bool,
        cx: &mut Context<Self>,
    ) {
        self.cancel_pending_landing();
        self.pane.navigation.pending_landing = Some(position);
        let landing = self.pane.navigation.landing_generation;
        let ticket = self.pane.navigation_ticket();
        let content = self.pane.content.entity_id();
        if now && self.try_land(landing, ticket, content, position, cx) {
            return;
        }
        self.spawn_landing_poll(landing, ticket, content, position, cx);
    }

    fn spawn_landing_poll(
        &mut self,
        landing: u64,
        ticket: reader_pane::Ticket,
        content: gpui::EntityId,
        position: reader_ui_state::Position,
        cx: &mut Context<Self>,
    ) {
        self.pane.landing_poll_task = Some(cx.spawn(async move |entity, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            let done = entity
                .update(cx, |this, cx| {
                    this.try_land(landing, ticket, content, position, cx)
                })
                .unwrap_or(true);
            if done {
                break;
            }
        }));
    }

    /// True while the current `TextViewState` is still parsing in the background.
    pub(super) fn content_is_preparing(&self, cx: &App) -> bool {
        self.pane.content_is_preparing(cx)
    }

    /// Wait ~250 ms before showing "Loading note…" for the current `content`
    /// entity so quick notes never flash a spinner (#4582). Replacing `content`
    /// drops the previous timer and starts a fresh one. Bound to `pane` so
    /// switching away and back still shows the indicator while it prepares.
    pub(super) fn arm_loading_indicator(&mut self, cx: &mut Context<Self>) {
        self.pane.loading_indicator_for = None;
        self.pane._loading_indicator_task = None;
        let pane = self.pane.id();
        let content = self.pane.content.entity_id();
        if !self.content_is_preparing(cx) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(surface) = this.surface_mut(pane) {
                    if surface.content.entity_id() == content && surface.content_is_preparing(cx) {
                        surface.loading_indicator_for = Some(content);
                        cx.notify();
                    }
                }
            });
        });
        self.pane._loading_indicator_task = Some(task);
    }

    /// Resume a pending landing when this pane becomes active again: land now
    /// if the parse finished while inactive, or restart the 50 ms retry loop
    /// that exited while another pane was active (#4582).
    pub(super) fn resume_pending_landing(&mut self, cx: &mut Context<Self>) {
        let Some(position) = self.pane.navigation.pending_landing else {
            return;
        };
        let landing = self.pane.navigation.landing_generation;
        let ticket = self.pane.navigation_ticket();
        let content = self.pane.content.entity_id();
        if !self.try_land(landing, ticket, content, position, cx) {
            self.spawn_landing_poll(landing, ticket, content, position, cx);
        }
    }

    /// Try to apply the current pending landing immediately, e.g. as soon as
    /// `TextViewState` finishes background parsing, without waiting for the
    /// 50 ms fallback timer.
    pub(super) fn try_land_pending(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(place) = self.pane.navigation.pending_landing else {
            return true;
        };
        let landing = self.pane.navigation.landing_generation;
        let ticket = self.pane.navigation_ticket();
        let content = self.pane.content.entity_id();
        self.try_land(landing, ticket, content, place, cx)
    }

    /// One attempt at a pending landing; `true` once it has landed or was
    /// abandoned.
    fn try_land(
        &mut self,
        landing: u64,
        ticket: reader_pane::Ticket,
        content: gpui::EntityId,
        place: reader_ui_state::Position,
        cx: &mut Context<Self>,
    ) -> bool {
        // Started for another pane: leave this one's landing alone.
        if !self.pane.owns(ticket) {
            return true;
        }
        if landing != self.pane.navigation.landing_generation
            || self.pane.navigation.pending_landing.is_none()
        {
            return true;
        }
        if !self.pane.holds_navigation(ticket) || content != self.pane.content.entity_id() {
            self.pane.navigation.pending_landing = None;
            return true;
        }
        if self.pane.typed_navigation.active.get() {
            self.pane.navigation.pending_landing = None;
            if let Err(reason) = reader_typed_view::land(self, place.item) {
                self.link_notice = Some(reason.into());
            }
            cx.notify();
            return true;
        }
        // Scrolling the note that stands in for a page is the newer wish (#4262).
        let navigation = &self.pane.query_navigation;
        if navigation.scrolled(&self.pane.content, cx) {
            self.cancel_pending_landing();
            return true;
        }
        if navigation.pending.get() {
            return false;
        }
        let query = self.pane.query_navigation.active.borrow().clone();
        let (visible, position) = if let Some(query) = &query {
            match query.landing(&self.pane.outline, place) {
                Ok(position) => (query.text.clone(), position),
                Err(reason) => {
                    self.pane.navigation.pending_landing = None;
                    self.link_notice = Some(reason.into());
                    cx.notify();
                    return true;
                }
            }
        } else {
            (self.pane.content.clone(), place.list())
        };
        // Parsing owns readiness. A hidden Reader (Source/Live
        // session restoration) never renders its list, so waiting
        // for item_count to grow can never finish. Publish the
        // prepared list's position before its first layout instead.
        if self.content_is_preparing(cx) {
            return false;
        }
        match visible.read(cx).preparation_status() {
            None => false,
            Some(Err(reason)) => {
                self.pane.navigation.pending_landing = None;
                self.pane.navigation.landing_generation =
                    self.pane.navigation.landing_generation.wrapping_add(1);
                if self.pane.editing.is_none() {
                    self.link_notice =
                        Some(format!("Could not render the requested position: {reason}").into());
                }
                cx.notify();
                true
            }
            Some(Ok(())) => {
                visible.update(cx, |s, cx| {
                    s.scroll_to_prepared_position(position, cx);
                });
                if reader_typed_view::is_area_home(self) {
                    self.pane.query_navigation.landed(place, &visible, cx);
                }
                self.pane.navigation.pending_landing = None;
                // Task text highlighting shares this request and runs after
                // the position is applied. Keep its generation valid.
                let flash = self.pane.navigation.flash_pending.take();
                if query.is_some() {
                    cx.notify();
                } else if flash == Some(position.item_ix) {
                    self.flash_block(position.item_ix, cx);
                }
                true
            }
        }
    }

    fn scroll_read_surface(&mut self, direction: f32, page: bool, cx: &mut Context<Self>) {
        if self.pane.typed_navigation.active.get() {
            let distance = if page {
                self.pane.typed_navigation.scroll.bounds().size.height * 0.9
            } else {
                px(reader_ui_state::font_size(cx) * 2.)
            };
            let offset = self.pane.typed_navigation.scroll.offset();
            self.pane.typed_navigation.scroll.set_offset(point(
                offset.x,
                (offset.y - distance * direction).min(px(0.)),
            ));
            cx.notify();
            return;
        }
        let visible = self.visible_markdown();
        if self.pane.navigation.pending_landing.is_some() {
            self.cancel_pending_landing();
        }
        let content = visible.read(cx);
        let distance = if page {
            (f32::from(content.list_state().viewport_bounds().size.height) * 0.9).max(40.)
        } else {
            reader_ui_state::font_size(cx) * 2.
        };
        content.list_state().scroll_by(px(direction * distance));
        cx.notify();
    }

    /// Scroll the active Read page when the tree cursor is a single Markdown row
    /// for the currently open note (#4553). Keeps focus in the tree.
    pub(super) fn scroll_tree_open_read(&mut self, direction: f32, cx: &mut Context<Self>) -> bool {
        let on_open_read = self.tree.selected_paths().len() <= 1
            && !self.tree_preview.is_open()
            && self.pane.editing.is_none()
            && self.pane.file_preview.is_none()
            && !self.pane.current_rel.is_empty()
            && self.tree.cursor_index().is_some_and(|i| {
                let row = &self.tree.rows[i];
                row.kind == okilum_core::vault::EntryKind::Markdown
                    && row.path == self.pane.current_rel
            });
        if on_open_read {
            self.scroll_read_surface(direction, true, cx);
        }
        on_open_read
    }

    pub(super) fn scroll_reader_key(
        &mut self,
        direction: f32,
        page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.typed_navigation.active.get() && self.focus_handle.is_focused(window) {
            self.scroll_read_surface(direction, page, cx);
            return;
        }
        if self.pane.editing.is_some()
            || self.pane.file_preview.is_some()
            || !self
                .visible_markdown()
                .read(cx)
                .focus_handle()
                .is_focused(window)
        {
            cx.propagate();
            return;
        }
        self.scroll_read_surface(direction, page, cx);
    }

    pub(super) fn history_move(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.pane.navigation.history_ix as isize + delta;
        if target < 0 || target as usize >= self.pane.navigation.history.len() {
            return;
        }
        self.pane.navigation.history_positions[self.pane.navigation.history_ix] =
            self.retained_document_position(cx);
        let rel = self.pane.navigation.history[target as usize].clone();
        self.pane.navigation.history_nav = Some(target as usize);
        self.open_note(&rel, None, window, cx);
        self.pane.navigation.history_nav = None;
    }

    /// Move through the visible folder tree and open the note under the cursor.
    pub(super) fn list_move(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_tree();
        let tree = &self.tree;
        let rels: Vec<String> = tree
            .rows
            .iter()
            .filter(|row| row.kind == okilum_core::vault::EntryKind::Markdown)
            .map(|row| row.path.clone())
            .collect();
        if rels.is_empty() {
            return;
        }
        let cur = rels.iter().position(|r| *r == self.pane.current_rel);
        let next = match cur {
            Some(ix) => (ix as isize + delta).clamp(0, rels.len() as isize - 1) as usize,
            None if delta < 0 => rels.len() - 1,
            None => 0,
        };
        if Some(next) != cur {
            if self
                .panels
                .dismiss_target(f32::from(self.body_bounds.size.width))
                == reader_layout::Panel::Closed
            {
                self.open_note(&rels[next], None, window, cx);
            } else {
                self.select_panel_note(reader_layout::Panel::Notes, &rels[next], None, window, cx);
            }
        }
    }

    pub(super) fn select_panel_note(
        &mut self,
        panel: reader_layout::Panel,
        rel: &str,
        jump: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_note(rel, jump, window, cx);
        if panel == reader_layout::Panel::Notes {
            self.dismiss_sidebar_after_selection(window, cx);
        }
        self.focus_document(window, cx);
        cx.notify();
    }

    /// Navigation dismisses a compact overlay without changing the wide layout.
    pub(super) fn dismiss_sidebar_after_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let width = f32::from(self.body_bounds.size.width);
        if reader_layout::overlay(width) && self.panels.visible(reader_layout::Panel::Notes, width)
        {
            self.panels.dismiss_notes_overlay();
            self.resizing_panel = None;
            self.focus_document(window, cx);
            cx.notify();
        }
    }

    pub(super) fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let native = self.pane.typed_navigation.active.get();
        let (current, total) = self.visible_markdown().read(cx).search_status();
        let count = if native {
            "Filter tasks".to_owned()
        } else if total == 0 {
            if self.pane.find_input.read(cx).value().trim().is_empty() {
                String::new()
            } else {
                "No matches".to_string()
            }
        } else {
            format!("{} of {}", current + 1, total)
        };
        let weak = cx.entity().downgrade();
        let case = weak.clone();
        let step = weak.clone();
        let target = reader_find_field::Target {
            input: self.pane.find_input.clone(),
            focus_override: None,
            scope: "Find in note…".into(),
            count: Some(count.into()),
            match_case: Some((
                reader_ui_state::find_case_sensitive(cx),
                std::rc::Rc::new(move |window, cx| {
                    let _ = case.update(cx, |this, cx| {
                        let sensitive = !reader_ui_state::find_case_sensitive(cx);
                        reader_ui_state::set_find_case_sensitive(sensitive, cx);
                        this.run_find(window, cx);
                    });
                }),
            )),
            step: Some(std::rc::Rc::new(move |direction, _, cx| {
                let _ = step.update(cx, |this, cx| this.find_step(direction as isize, cx));
            })),
            steps_visible: !native,
            close: std::rc::Rc::new(move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.close_find(window, cx));
            }),
            large_file: false,
        };
        reader_find_field::render(&target, reader_find_field::Presentation::Floating, cx)
    }
}
