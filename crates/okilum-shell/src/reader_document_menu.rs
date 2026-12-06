//! Actions and empty selection for the document, separate from app controls.
use super::*;
use crate::platform::labels::Os;

impl Reader {
    #[cfg(test)]
    fn document_at_top(&self, cx: &App) -> bool {
        if let Some(offset) = self.source_scroll_offset(cx) {
            return offset.y >= px(-0.5);
        }
        let offset = self.pane.content.read(cx).list_state().logical_scroll_top();
        offset.item_ix == 0 && offset.offset_in_item <= px(0.5)
    }

    pub(super) fn render_document_surface(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.project_navigation.section != reader_project_navigation::Section::Reader {
            return self.render_app_section(cx);
        }
        if self.project_open && self.project_navigation.active.is_none() {
            if let Some(project) = &self.project {
                return div().size_full().child(project.clone()).into_any_element();
            }
            return div()
                .size_full()
                .p_4()
                .child("Loading project…")
                .into_any_element();
        }
        // Pinned files stay above whatever the Reader shows (#2789).
        let pins = self.render_pin_row(cx);
        let surface = self.render_reader_surface(window, cx);
        // A split window draws the inactive pane beside the active one (#773).
        let surface = self.render_split(surface, window, cx);
        match pins {
            Some(pins) => pinned_surface(pins, surface),
            None => surface,
        }
    }

    #[inline(never)]
    fn render_reader_surface(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Nested file/note draws start from this small frame; the surrounding
        // builders get their own frames before or after it (#2825).
        if self.pane.file_preview.is_some() {
            let status = self.file_surface_status(cx);
            let main = self.render_main(window, cx);
            return file_surface(main, status);
        }
        if self.active_timeline().is_some_and(|t| t.selected.is_some()) {
            return self.render_main(window, cx);
        }
        let header = self.note_surface_header(window, cx);
        let main = self.render_main(window, cx);
        note_surface(header, main)
    }

    #[inline(never)]
    fn file_surface_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.viewer_chrome(cx)
            .status
            .as_ref()
            .map(|status| reader_status_line::render(status, "file-status", None, cx))
    }

    #[inline(never)]
    fn note_surface_header(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Option<AnyElement>; 7] {
        let header = div()
            .debug_selector(|| "document-header-viewport".into())
            .flex_none()
            .overflow_hidden()
            .h(px(48.))
            .child(self.render_document_header(window, cx))
            .into_any_element();
        #[cfg(target_os = "linux")]
        let banner = self.render_sync_conflict_banner(cx);
        #[cfg(not(target_os = "linux"))]
        let banner = None;
        let notice = self
            .note_encoding_damaged
            .then(|| self.note_encoding_notice(cx));
        let archive_notice = self.render_archive_lookup_banner(cx);
        #[cfg(any(unix, windows))]
        let missed_reminders = self.render_missed_reminders_banner(cx);
        #[cfg(not(any(unix, windows)))]
        let missed_reminders = None;
        [
            self.note_location()
                .map(|header| self.render_note_location(header, cx)),
            Some(header),
            self.render_inbox_action(cx),
            banner,
            notice,
            archive_notice,
            missed_reminders,
        ]
    }

    pub(super) fn note_location(&self) -> Option<&okilum_core::records::note_header::Header> {
        if self.showing_now_feed() || self.pane.file_preview.is_some() {
            return None;
        }
        self.note_location_for(self.selected_file())
    }

    pub(super) fn note_location_for(
        &self,
        path: &str,
    ) -> Option<&okilum_core::records::note_header::Header> {
        if self.single_file {
            return None;
        }
        self.view_query_index.as_ref()?.headers.as_ref()?.get(path)
    }

    #[inline(never)]
    pub(super) fn render_note_location(
        &self,
        header: &okilum_core::records::note_header::Header,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = brand::palette(cx);
        let mut line = h_flex()
            .id("note-location")
            .w_full()
            .flex_none()
            .overflow_hidden()
            .px_4()
            .pt_1()
            .gap_2()
            .text_sm()
            .text_color(colors.text_muted);
        for (index, crumb) in header.area.iter().chain(header.context.iter()).enumerate() {
            if index > 0 {
                line = line.child("›");
            }
            line = line.child(
                div()
                    .id(("note-location-home", index))
                    .child(crumb.label.clone())
                    .when_some(crumb.home.clone(), |crumb, home| {
                        crumb
                            .cursor_pointer()
                            .hover(|style| style.underline())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_note(&home, None, window, cx);
                            }))
                    }),
            );
        }
        if let Some(layer) = header.layer {
            if header.area.is_some() || header.context.is_some() {
                line = line.child("›");
            }
            line = line.child(
                div()
                    .id("note-location-layer")
                    .cursor_pointer()
                    .hover(|style| style.underline())
                    .child(layer)
                    .on_click(cx.listener(|this, _, _, cx| this.reveal_note_in_areas(cx))),
            );
        }
        if let Some(purpose) = &header.purpose {
            line = line.child(
                div()
                    .min_w_0()
                    .ml_2()
                    .truncate()
                    .child(format!("Purpose: {purpose}")),
            );
        }
        line.into_any_element()
    }

    #[inline(never)]
    fn note_encoding_notice(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .debug_selector(|| "note-encoding-notice".into())
            .px_4()
            .py_1()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(reader_loading::ENCODING_NOTICE),
            )
            .child(
                Button::new("note-encoding-repair")
                    .debug_selector(|| "note-encoding-repair".into())
                    .small()
                    .label(if self.encoding_repair_pending.is_some() {
                        "Repairing…"
                    } else {
                        "Repair"
                    })
                    .disabled(self.encoding_repair_pending.is_some() || self.move_applying)
                    .on_click(
                        cx.listener(|reader, _, window, cx| {
                            reader.repair_note_encoding(window, cx)
                        }),
                    ),
            )
            .into_any_element()
    }

    // Keep Button's large debug temporaries out of the document-header frame.
    // The initial frame can use this note header while a file is opening.
    #[inline(never)]
    fn render_note_mode_button(
        &self,
        id: &'static str,
        label: &'static str,
        icon: Icon,
        labels: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        Button::new(id)
            .ghost()
            .small()
            .icon(icon)
            .h(px(28.))
            .when(!labels, |b| b.w(px(28.)))
            .when(labels, |button| button.label(label))
            .accessibility_label(label)
            .tooltip(reader_shortcuts::hint(label, &ToggleSource, cx))
            .disabled(self.note_encoding_damaged && self.pane.file_preview.is_none())
            .debug_selector(move || id.into())
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_source(window, cx);
            }))
            .into_any_element()
    }

    pub(super) fn render_document_header(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if self.pane.file_preview.is_some() {
            return self.render_file_header(window, cx);
        }
        use gpui_component::menu::PopupMenuItem;
        let is_file = self.pane.file_preview.is_some();
        let file_editable = self
            .pane
            .file_preview
            .as_ref()
            .is_some_and(|p| reader_delimited::editable(&p.rel))
            && self.code_file_editable(cx);
        #[cfg(any(unix, windows))]
        let editing = self.pane.editing.is_some();
        #[cfg(any(unix, windows))]
        let reader = cx.entity().downgrade();
        let available = if self.body_bounds.size.width > px(0.) {
            self.body_bounds.size.width.as_f32()
        } else {
            window.viewport_size().width.as_f32()
        };
        let widths = self.panels.widths(&self.panel_widths, available);
        let document_width = available
            - if reader_layout::overlay(available) {
                0.
            } else {
                widths.notes + widths.backlinks
            };
        let title_width = toolbar_text_width(&self.selected_title(), FontWeight::MEDIUM, window);
        #[cfg(any(unix, windows))]
        let dirty = self.source_indicator_dirty(cx);
        #[cfg(not(any(unix, windows)))]
        let dirty = false;
        // Reserve padding, gaps, navigation, the Read or Edit button, menu and
        // the dirty dot. Optional controls yield before the parent path or title.
        let parent_width = self
            .selected_file()
            .rsplit_once('/')
            .map_or(0., |(dir, _)| {
                dir.split('/')
                    .map(|part| toolbar_text_width(part, FontWeight::NORMAL, window) + 24.)
                    .sum::<f32>()
            });
        let compact_parent = if parent_width > 0. { 32. } else { 0. };
        let archive_action = self.archive_successor_action(cx);
        let archive_action_width = archive_action.as_ref().map_or(0., |action| {
            toolbar_text_width(&action.label, FontWeight::MEDIUM, window) + 28.
        });
        let fixed_width = 208. + if dirty { 32. } else { 0. } + archive_action_width;
        let mut spare = document_width - fixed_width - title_width - compact_parent;
        // Reveal also lives in Document actions. Let it yield its toolbar slot
        // before the title, while Maximize remains directly available (#1909).
        let show_reveal = spare >= 32.;
        if show_reveal {
            spare -= 32.;
        }
        // One toggle to the other editor mode (#992).
        let show_presentation = !is_file && self.pane.editing.is_some() && spare >= 32.;
        if show_presentation {
            spare -= 32.;
        }
        let show_save = dirty && spare >= 32.;
        if show_save {
            spare -= 32.;
        }
        let show_find = spare >= 32.;
        if show_find {
            spare -= 32.;
        }
        // Normal or full note width, wherever the page is text.
        let width_applies = self
            .pane
            .file_preview
            .as_ref()
            .is_none_or(|p| p.code.is_some() || p.text.is_some());
        let show_width = width_applies && spare >= 32.;
        if show_width {
            spare -= 32.;
        }
        // What the page shows now; Find from Live Preview shows Source until it
        // closes, and the mode toggle offers Live Preview meanwhile.
        #[cfg(any(unix, windows))]
        let live = self.live_preview_shown();
        #[cfg(any(unix, windows))]
        let labels_width = [if editing { "Read" } else { "Edit" }]
            .into_iter()
            .chain(show_presentation.then_some(if live { "Source" } else { "Live Preview" }))
            .map(|label| toolbar_text_width(label, FontWeight::MEDIUM, window) + 12.)
            .sum::<f32>();
        #[cfg(any(unix, windows))]
        let labels = reader_ui_state::toolbar_labels(cx) && spare >= labels_width;
        #[cfg(any(unix, windows))]
        if labels {
            spare -= labels_width;
        }
        // «Open in <Editor>» (#1400) yields first; Document actions keep
        // every editor under «Open in ▸». Its label needs room of its own.
        let mut open_in_labelled = false;
        let show_open_in = match open_in::toolbar_widths(cx, window) {
            Some((wide, narrow)) if spare >= narrow + 4. => {
                spare -= narrow + 4.;
                #[cfg(any(unix, windows))]
                if labels && spare >= wide - narrow {
                    spare -= wide - narrow;
                    open_in_labelled = true;
                }
                #[cfg(not(any(unix, windows)))]
                let _ = wide;
                true
            }
            _ => false,
        };
        let collapse_parents = parent_width > compact_parent + spare.max(0.);
        let root = self.vault_root.clone();
        let rel = self.selected_file().to_owned();
        let mut row = h_flex()
            .id("document-header")
            .debug_selector(|| "document-header".into())
            .flex_none()
            .h(px(48.))
            .w_full()
            .min_w_0()
            .px_4()
            .gap_1()
            .child(header_icon_button(
                "reader-history-back",
                IconName::ArrowLeft,
                reader_shortcuts::hint("Back", &HistoryBack, cx),
                self.pane.navigation.history_ix == 0,
                false,
                cx.listener(|this, _, window, cx| this.history_move(-1, window, cx)),
                cx,
            ))
            .child(header_icon_button(
                "reader-history-forward",
                IconName::ArrowRight,
                reader_shortcuts::hint("Forward", &HistoryForward, cx),
                self.pane.navigation.history_ix + 1 >= self.pane.navigation.history.len(),
                false,
                cx.listener(|this, _, window, cx| this.history_move(1, window, cx)),
                cx,
            ))
            .when(show_reveal, |row| {
                row.child(header_icon_button(
                    "reader-reveal-current",
                    Icon::default().path(brand::READER_FOCUS_ICON),
                    reader_shortcuts::hint("Reveal in sidebar", &FocusCurrentFolder, cx),
                    !self.tree.can_reveal(self.selected_file()),
                    false,
                    cx.listener(|this, _, window, cx| this.focus_current_folder(window, cx)),
                    cx,
                ))
            })
            .child(self.render_breadcrumbs(collapse_parents, cx));
        if rel.is_empty() {
            return row;
        }
        if let Some(action) = archive_action {
            let selector_id = action.id;
            row = row.child(
                Button::new(action.id)
                    .debug_selector(move || selector_id.into())
                    .small()
                    .label(action.label)
                    .tooltip(action.tooltip)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.invoke_archive_successor_action(window, cx);
                    })),
            );
        }
        #[cfg(any(unix, windows))]
        if !self.read_only && (!is_file || file_editable) {
            // Only the action that leaves the current mode is offered (#992):
            // Reader shows Edit (pencil, #871), the editor shows Read.
            let (id, label, icon): (&'static str, &'static str, Icon) = if editing {
                ("reader-read", "Read", Icon::new(IconName::BookOpen))
            } else {
                (
                    "reader-edit",
                    "Edit",
                    Icon::default().path("icons/pencil.svg"),
                )
            };
            row = row.child(self.render_note_mode_button(id, label, icon, labels, cx));
            if editing {
                if show_presentation && !is_file {
                    row = row.child(self.render_live_preview_control(labels, cx));
                }
                if dirty {
                    row = row.child(self.render_save_status(cx));
                    if show_save {
                        let is_draft = self.current_draft().is_some();
                        row = row.child(header_icon_button(
                            "source-save",
                            Icon::default().path("icons/save.svg"),
                            reader_shortcuts::hint(
                                if is_draft { "Save As…" } else { "Save" },
                                &SaveSource,
                                cx,
                            ),
                            false,
                            false,
                            cx.listener(|this, _, window, cx| {
                                if this.current_draft().is_some() {
                                    this.save_draft_as(window, cx);
                                } else {
                                    this.request_source_save(cx);
                                }
                            }),
                            cx,
                        ));
                    }
                }
            }
        }
        if (!is_file || editing) && show_find {
            row = row.child(header_icon_button(
                "note-find",
                Icon::default().path("icons/text-search.svg"),
                reader_shortcuts::hint("Find in note", &FindInNote, cx),
                false,
                false,
                cx.listener(|this, _, window, cx| this.open_find(window, cx)),
                cx,
            ));
        }
        if show_width {
            let full = reader_ui_state::full_note_width(cx);
            let icon = if full {
                brand::NOTE_WIDTH_NORMAL_ICON
            } else {
                brand::NOTE_WIDTH_FULL_ICON
            };
            row = row.child(header_icon_button(
                "note-width",
                Icon::default().path(icon),
                reader_shortcuts::hint(note_width_label(cx), &ToggleNoteWidth, cx),
                false,
                full,
                |_, _, cx| toggle_note_width(cx),
                cx,
            ));
        }
        if show_open_in {
            row = row.children(open_in::toolbar_button(
                root.clone(),
                rel.clone(),
                open_in_labelled,
                cx,
            ));
        }
        row = row.child(preserve_reader_selection(
            "reader-maximize-note-preserve",
            header_icon_button(
                "reader-maximize-note",
                IconName::Maximize,
                reader_shortcuts::hint(
                    if self.panels.maximized() {
                        "Restore panels"
                    } else {
                        "Maximize note"
                    },
                    &MaximizeNote,
                    cx,
                ),
                false,
                self.panels.maximized(),
                cx.listener(|this, _, window, cx| this.maximize_note(window, cx)),
                cx,
            ),
        ));
        let width_label = (width_applies && !show_width).then(|| note_width_label(cx));
        let read_only = self.read_only;
        let pin_reader = cx.entity().downgrade();
        let draft_file = self
            .current_draft()
            .and_then(|folder| reader_untitled::document(&folder));
        row.child(document_more_button(
            move |mut menu: gpui_component::menu::PopupMenu,
                  window: &mut Window,
                  cx: &mut Context<gpui_component::menu::PopupMenu>| {
                menu = menu
                    .scrollable(true)
                    .max_h((window.viewport_size().height - px(80.)).max(px(40.)))
                    .menu_with_icon(
                        "Reveal in sidebar",
                        Icon::default().path(brand::READER_FOCUS_ICON),
                        Box::new(FocusCurrentFolder),
                    )
                    .separator();
                // The ⋯ menu holds what the toolbar does not show right now (#992).
                if let Some(label) = width_label {
                    menu = menu.menu(label, Box::new(ToggleNoteWidth));
                }
                // Linux and Windows have no menu bar: View zoom lives here
                // too, with its shortcuts (#1652).
                if width_applies {
                    menu = menu
                        .menu("Zoom In", Box::new(reader_text_zoom::ZoomIn))
                        .menu("Zoom Out", Box::new(reader_text_zoom::ZoomOut))
                        .menu("Actual Size", Box::new(reader_text_zoom::Reset))
                        .separator();
                }
                // Linux and Windows have no menu bar, so interface zoom lives
                // here as well as in the View menu (#2848).
                menu = menu
                    .menu("Zoom In UI", Box::new(ui_zoom::ZoomIn))
                    .menu("Zoom Out UI", Box::new(ui_zoom::ZoomOut))
                    .menu("Actual UI Size", Box::new(ui_zoom::Reset))
                    .separator();
                if (!is_file || editing) && !show_find {
                    menu = menu.menu_with_icon(
                        "Find in note",
                        Icon::default().path("icons/text-search.svg"),
                        Box::new(FindInNote),
                    );
                }
                if !is_file {
                    #[cfg(any(unix, windows))]
                    if !read_only {
                        if editing && dirty && !show_save {
                            menu = menu.menu("Save", Box::new(SaveSource));
                        }
                        // Shows ⌘⇧E / Ctrl+Shift+E and works from Reader too (#916).
                        if !editing || (!live && !show_presentation) {
                            menu = menu.menu("Live Preview", Box::new(OpenLivePreview));
                        }
                        // #1643: here too, for Linux and Windows,
                        // which have no menu bar.
                        if editing {
                            menu = menu
                                .menu_with_check(
                                    "Focus mode",
                                    reader_ui_state::focus_mode(cx),
                                    Box::new(ToggleFocusMode),
                                )
                                .menu_with_check(
                                    "Typewriter mode",
                                    reader_ui_state::typewriter_mode(cx),
                                    Box::new(ToggleTypewriterMode),
                                );
                        }
                        if editing && live && !show_presentation {
                            let reader = reader.clone();
                            menu = menu.item(PopupMenuItem::new("Source").on_click(
                                move |_, window, cx| {
                                    let _ = reader.update(cx, |this, cx| {
                                        this.set_live_preview(false, window, cx);
                                    });
                                },
                            ));
                        }
                        menu = menu
                            .item(
                                PopupMenuItem::new("Rename")
                                    .action(Box::new(RenameNote))
                                    .on_click({
                                        let reader = reader.clone();
                                        move |_, window, cx| {
                                            let _ = reader.update(cx, |this, cx| {
                                                this.rename_note_title(window, cx)
                                            });
                                        }
                                    }),
                            )
                            .menu("Move to…", Box::new(reader_move_picker::MoveToFolder))
                            .menu("Note history", Box::new(NoteSourceHistory))
                            .separator();
                    }
                    for (label, action) in [
                        (Os::CURRENT.reveal(), reader_files::FileAction::Reveal),
                        (
                            reader_files::TERMINAL_LABEL,
                            reader_files::FileAction::Terminal,
                        ),
                        ("Copy path", reader_files::FileAction::Absolute),
                    ] {
                        let root = root.clone();
                        let rel = rel.clone();
                        menu =
                            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                reader_files::run(action, &root, &rel, window, cx)
                            }));
                    }
                    // #1439: a single-file view copies the file's own link.
                    let link_reader = reader.clone();
                    menu = menu.item(PopupMenuItem::new("Copy Okilum link").on_click(
                        move |_, window, cx| {
                            let _ = link_reader
                                .update(cx, |this, cx| this.copy_document_link(window, cx));
                        },
                    ));
                } else {
                    for (label, action) in [
                        ("Copy vault path", reader_files::FileAction::Relative),
                        ("Copy wikilink", reader_files::FileAction::Wiki),
                    ] {
                        let root = root.clone();
                        let rel = rel.clone();
                        menu =
                            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                reader_files::run(action, &root, &rel, window, cx)
                            }));
                    }
                }
                // Installed editors for this note or file (#873).
                menu = super::open_in::submenu(menu, root.clone(), rel.clone(), window, cx);
                if !is_file {
                    let reader = pin_reader.clone();
                    let note = rel.clone();
                    menu = menu
                        .item(
                            PopupMenuItem::new("Open in Split").on_click(move |_, window, cx| {
                                let _ = reader.update(cx, |this, cx| {
                                    this.open_beside(&note, None, window, cx)
                                });
                            }),
                        )
                        .menu("Open in new window", Box::new(reader_open::NewWindow));
                }
                // Keeps this file in the pinned row; last before Trash (#2789).
                if let Some(pin) = reader_pin_row::pin_menu_item(&pin_reader, &rel, cx) {
                    menu = menu.item(pin);
                }
                if draft_file.is_some() {
                    menu = menu
                        .separator()
                        .menu("Save As…", Box::new(SaveSource))
                        .menu(
                            reader_untitled::types::CHANGE_LABEL,
                            Box::new(reader_untitled::types::ChangeDraftType),
                        );
                }
                #[cfg(any(unix, windows))]
                if !read_only {
                    menu = menu.separator().item(if let Some(file) = &draft_file {
                        reader_untitled::discard::menu_item(reader.clone(), file.clone())
                    } else {
                        let reader = reader.clone();
                        let rel = rel.clone();
                        PopupMenuItem::new(platform::labels::Os::CURRENT.move_to_trash()).on_click(
                            move |_, window, cx| {
                                let _ = reader.update(cx, |this, cx| {
                                    this.delete_path(rel.clone(), window, cx);
                                });
                            },
                        )
                    });
                }
                menu.separator().menu(
                    if is_file { "Close file" } else { "Close note" },
                    Box::new(CloseNote),
                )
            },
            cx,
        ))
    }

    pub(super) fn close_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_file().is_empty() {
            if self.save_source(cx) {
                reader_diagnostics::window_close_requested(
                    window,
                    cx,
                    "Close note command on empty window",
                );
                window.remove_window();
            }
        } else {
            self.show_empty_vault(window, cx);
        }
    }

    pub(super) fn show_empty_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.leaving_deleted_note(None, cx) {
            self.ask_leaving_deleted_note(
                Box::new(|this, window, cx| this.show_empty_vault(window, cx)),
                window,
                cx,
            );
            return;
        }
        self.tree_preview.close();
        if !self.save_source(cx) {
            return;
        }
        if let Some(position) = self
            .pane
            .navigation
            .history_positions
            .get_mut(self.pane.navigation.history_ix)
        {
            *position = self.pane.content.read(cx).list_state().logical_scroll_top();
        }
        if let Some(index) = self.pane.navigation.history_nav {
            self.pane.navigation.history_ix = index;
        } else if self
            .pane
            .navigation
            .history
            .get(self.pane.navigation.history_ix)
            .is_none_or(|entry| !entry.is_empty())
        {
            self.pane.navigation.push_history(String::new(), None);
        }
        self.close_quick_open(window, cx);
        self.clear_hover(cx);
        self.cancel_pending_landing();
        self.pane.navigation.preparation_generation =
            self.pane.navigation.preparation_generation.wrapping_add(1);
        self.pane.navigation.generation = self.pane.navigation.generation.wrapping_add(1);
        self.pane.pending_open_document = None;
        self.pane.timeline = None;
        self.pane.current_rel.clear();
        self.pane.current_title.clear();
        self.pane.draft_title = None;
        self.pane.note_source.clear();
        self.pane.note_canonical_source = None;
        self.pane.built_in_document = false;
        self.note_encoding_damaged = false;
        self.pane.file_preview = None;
        self.pane.editing = None;
        self.pane.table_overlay = None;
        self.pane.find_open = false;
        self.pane.usable_document = false;
        self.pane.outline.clear();
        self.outline_list.reset(0);
        // Through set_backlinks: the cards' ranges and the list must change with it (#1313).
        self.set_backlinks(Vec::new(), true);
        self.pane.properties = Ok(Vec::new());
        self.link_notice = None;
        self.pane.link_choices.clear();
        self.invalidate_links();
        self.pane.link_presentations = Arc::default();
        self.pane.link_original_source = None;
        self.pane.link_rendered_source = None;
        self.pane.link_identities = Arc::default();
        self.pane.last_recorded_document = None;
        if let Some(send) = &self.session_records {
            let _ = send.try_send(reader_loading::SessionRecord {
                root: self.vault_root.clone(),
                document: String::new(),
                single_file: self.single_file,
                cache: None,
                cache_lease: None,
                diagnostics: None,
            });
        }
        self.show_window_title(None, window, cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_empty_vault(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = brand::palette(cx);
        let scratch = self.discarded_scratch_folder();
        let name = if scratch {
            "Scratch".into()
        } else {
            super::vault_name::shown(&self.vault_root, cx)
        };
        let mut recent = v_flex().w_full().min_w_0().gap_1();
        let shown: Vec<(String, String)> = self
            .sidebar
            .recent
            .iter()
            .filter(|(rel, _)| {
                !self.tree.hidden_by_preference(rel) && !self.vault.folders().markdown_asset(rel)
            })
            .take(10)
            .map(|(rel, _)| (self.vault.note_title(rel), rel.clone()))
            .collect();
        let has_recent = !shown.is_empty();
        // Notes of one name show enough of their folders to tell them apart.
        let folders = reader_title_nav::contexts(
            &shown
                .iter()
                .map(|(label, rel)| (label.as_str(), rel.as_str()))
                .collect::<Vec<_>>(),
            "",
        );
        for (ix, ((label, rel), folder)) in shown.into_iter().zip(folders).enumerate() {
            recent = recent.child(
                Button::new(("empty-recent", ix))
                    .ghost()
                    .w_full()
                    .h(px(44.))
                    .px_3()
                    .rounded_md()
                    .accessibility_label(label.clone())
                    .debug_selector(move || format!("empty-recent-{ix}"))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_3()
                            .child(
                                Icon::new(IconName::FileText)
                                    .small()
                                    .text_color(p.text_muted),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .when_some(folder, |row, folder| {
                                row.child(
                                    div()
                                        .max_w(relative(0.4))
                                        .min_w_0()
                                        .truncate()
                                        .text_right()
                                        .text_size(px(12.))
                                        .text_color(p.text_muted)
                                        .child(folder),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_note(&rel, None, window, cx)
                    })),
            );
        }
        let page = v_flex()
            .w_full()
            .min_w_0()
            .max_w(px(560.))
            .items_start()
            .text_left()
            .gap_6()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .size(px(48.))
                            .flex_none()
                            .justify_center()
                            .rounded_lg()
                            .bg(p.selected)
                            .child(
                                Icon::new(IconName::FolderOpen)
                                    .size_6()
                                    .text_color(p.accent),
                            ),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .debug_selector(|| "empty-vault-title".into())
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(name.clone()),
                            )
                            .child(div().text_sm().text_color(p.text_muted).child(if scratch {
                                "Open Recent or create a new scratch draft."
                            } else {
                                "Create a note or pick up where you left off."
                            })),
                    ),
            )
            // A vault without notes yet is new, not broken (#1123).
            .when(
                !scratch && self.vault.notes.is_empty() && self.vault.inventory_scanned,
                |view| {
                    view.child(
                        div()
                            .debug_selector(|| "reader-empty-vault-new".into())
                            .text_sm()
                            .text_color(p.text_muted)
                            .child("This folder has no notes yet. Create the first one."),
                    )
                },
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .when(scratch, |actions| {
                        actions.child(empty_action(
                            "empty-new-scratch",
                            "New scratch",
                            IconName::Plus,
                            Box::new(NewUntitled),
                            cx,
                        ))
                    })
                    .when(!scratch && cfg!(any(unix, windows)), |actions| {
                        actions.child(empty_action(
                            "empty-new-note",
                            "New note",
                            IconName::Plus,
                            Box::new(NewNote),
                            cx,
                        ))
                    })
                    .when(!scratch && !self.vault.notes.is_empty(), |actions| {
                        actions.child(empty_action(
                            "empty-search-notes",
                            "Search notes",
                            IconName::Search,
                            Box::new(QuickOpen),
                            cx,
                        ))
                    })
                    .child(empty_action(
                        "empty-shortcuts",
                        "Keyboard shortcuts",
                        IconName::BookOpen,
                        Box::new(ToggleShortcutSheet),
                        cx,
                    )),
            )
            .when(has_recent, |view| {
                view.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_3()
                        .child(
                            h_flex()
                                .debug_selector(|| "empty-recent-heading".into())
                                .w_full()
                                .items_center()
                                .gap_2()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_muted)
                                .child(Icon::default().path(brand::READER_CLOCK_ICON).small())
                                .child(div().flex_1().child(if scratch {
                                    "Recent".to_owned()
                                } else {
                                    format!("Recent in {name}")
                                }))
                                .child(
                                    Button::new("empty-recent-clear")
                                        .ghost()
                                        .small()
                                        .label("Clear")
                                        .tooltip("Clear recent notes")
                                        .debug_selector(|| "empty-recent-clear".into())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.clear_recents(window, cx)
                                        })),
                                ),
                        )
                        .child(recent),
                )
            });
        v_flex()
            .id("reader-empty-vault")
            .debug_selector(|| "reader-empty-vault".into())
            .size_full()
            .overflow_y_scroll()
            .items_center()
            .px_6()
            .pt_10()
            .pb_8()
            .child(page)
            .into_any_element()
    }
}

/// The start page uses native button affordances and the live keymap's caps.
fn empty_action(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    action: Box<dyn Action>,
    cx: &App,
) -> Button {
    let p = brand::palette(cx);
    let tokens = brand::reader_palette(cx);
    let shortcut = reader_shortcuts::shortcut_caps(action.as_ref(), cx);
    Button::new(id)
        .secondary()
        .w_full()
        .h(px(56.))
        .px_4()
        .rounded_lg()
        .accessibility_label(label)
        .debug_selector(move || id.into())
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_3()
                .child(Icon::new(icon).small().text_color(p.text_muted))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when_some(shortcut, |row, keys| {
                    row.child(
                        h_flex().flex_none().gap_1().children(
                            keys.into_iter()
                                .map(|key| reader_shortcuts::key_cap(key, p, tokens)),
                        ),
                    )
                }),
        )
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[gpui::test]
    fn nested_note_title_keeps_space_before_optional_editor_controls(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let relative = "Projects/Research/Archive/A reasonably long note title.md";
        std::fs::create_dir_all(root.join("Projects/Research/Archive")).unwrap();
        std::fs::write(
            root.join(relative),
            "# A reasonably long note title\n\nBody\n",
        )
        .unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            reader_ui_state::install(&fixture.path().join("state"), cx);
            cx.set_global(reader_history::TestSessionDirectory(
                fixture.path().join("history"),
            ));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some(relative.into()),
                        index_dir: Some(fixture.path().join("index")),
                        panel_settings_override: Some(fixture.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        visual.simulate_resize(size(px(480.), px(900.)));
        visual.run_until_parked();
        let reader_title_width = visual
            .debug_bounds("reader-document-root")
            .unwrap()
            .size
            .width;
        reader.update_in(visual, |this, window, cx| {
            this.toggle_source(window, cx);
            this.set_live_preview(false, window, cx);
        });
        visual.run_until_parked();
        visual.simulate_input("Unsaved edits");
        for labels in [false, true] {
            visual.update(|_, cx| reader_ui_state::set_toolbar_labels(labels, cx));
            visual.run_until_parked();
            let title = visual.debug_bounds("reader-document-root").unwrap();
            let header = visual.debug_bounds("document-header").unwrap();
            assert!(
                title.size.width >= reader_title_width - px(40.),
                "dirty editor retains title space: {title:?}"
            );
            assert!(title.size.width > px(180.), "positive title-space control");
            assert!(visual.debug_bounds("reader-edit").is_none());
            assert!(visual.debug_bounds("reader-reveal-current").is_none());
            for id in [
                "reader-history-back",
                "reader-history-forward",
                "reader-read",
                "reader-maximize-note",
                "document-more",
            ] {
                let bounds = visual.debug_bounds(id).unwrap();
                assert!(
                    bounds.left() >= header.left() && bounds.right() <= header.right(),
                    "{id} clipped: {bounds:?}"
                );
                assert!(
                    bounds.right() <= title.left() || bounds.left() >= title.right(),
                    "{id} overlaps title"
                );
            }
            // Optional controls appear only where they fit beside the title.
            for id in ["reader-live-preview", "source-save"] {
                if let Some(bounds) = visual.debug_bounds(id) {
                    assert!(
                        bounds.right() <= title.left() || bounds.left() >= title.right(),
                        "{id} overlaps title"
                    );
                }
            }
            reader.read_with(visual, |this, cx| assert!(this.source_is_dirty(cx)));
        }
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("reader-reveal-current").is_some(),
            "Reveal returns when there is room beside the title"
        );
    }

    /// #1123: a folder without notes opens as an empty vault that invites
    /// the first note, not as a failure with Retry.
    #[gpui::test]
    fn an_empty_folder_opens_as_a_new_vault(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Fresh");
        std::fs::create_dir_all(&root).unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            cx.set_global(reader_history::TestSessionDirectory(
                fixture.path().join("state"),
            ));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(v.document_ready(), "the empty vault is published");
            assert!(v.pane.current_rel.is_empty());
            let load = v.loading.as_ref().unwrap();
            assert!(!load.phase.contains("no readable"), "{}", load.phase);
        });
        assert!(visual.debug_bounds("reader-empty-vault").is_some());
        assert!(visual.debug_bounds("reader-empty-vault-new").is_some());
        // #1348: the actions are buttons; with no notes, «New note» is
        // offered and «Search notes» is not. #1349: the side panel says what
        // it is for instead of showing dashes.
        assert!(visual.debug_bounds("empty-search-notes").is_none());
        assert!(visual.debug_bounds("empty-shortcuts").is_some());
        if cfg!(any(unix, windows)) {
            let new_note = visual
                .debug_bounds("empty-new-note")
                .expect("a New note button");
            visual.simulate_click(new_note.center(), gpui::Modifiers::default());
            visual.run_until_parked();
            reader.read_with(visual, |v, _| {
                assert!(v.creation.is_some(), "clicking New note starts a new note")
            });
            reader.update_in(visual, |v, window, cx| v.cancel_creation(window, cx));
            visual.run_until_parked();
        }
        if reader.read_with(visual, |v, _| {
            v.panels.visible(
                reader_layout::Panel::Backlinks,
                f32::from(v.body_bounds.size.width),
            )
        }) {
            assert!(visual.debug_bounds("right-panel-no-note").is_some());
        }
        // Positive control: a vault with a note does not say it has none.
        std::fs::write(root.join("First.md"), "# First").unwrap();
        reader.update_in(visual, |v, window, cx| {
            v.refresh_inventory(okilum_core::Changes::default(), window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| assert!(!v.vault.notes.is_empty()));
        assert!(visual.debug_bounds("reader-empty-vault-new").is_none());
        // Positive control: with notes, searching is offered again.
        assert!(visual.debug_bounds("empty-search-notes").is_some());
    }

    #[gpui::test]
    fn close_keeps_vault_back_restores_note_and_empty_selection_is_saved(cx: &mut TestAppContext) {
        let fixture = std::env::temp_dir().join(format!("okilum-close-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("vault");
        let state = fixture.join("state");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("One.md"), "# One\n\nExact text\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            cx.set_global(reader_history::TestSessionDirectory(state.clone()));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("One.md".into()),
                        index_dir: Some(fixture.join("index")),
                        panel_settings_override: Some(fixture.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |this, window, cx| {
            assert_eq!(
                this.pane.current_rel, "One.md",
                "loaded-note positive control"
            );
            this.focus_handle.focus(window, cx);
        });
        visual.simulate_keystrokes("secondary-w");
        reader.read_with(visual, |this, _| {
            assert!(this.pane.current_rel.is_empty());
            assert_eq!(this.vault_root, root);
            assert_eq!(this.pane.navigation.history, vec!["One.md", ""]);
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("reader-empty-vault").is_some());
        // #1858: the Recent heading, action controls and recent rows share
        // one column, including when the document area becomes narrow.
        let mut column_widths = Vec::new();
        for width in [480., 1600.] {
            visual.simulate_resize(size(px(width), px(1000.)));
            visual.run_until_parked();
            let heading = visual.debug_bounds("empty-recent-heading").unwrap();
            let recent = visual.debug_bounds("empty-recent-0").unwrap();
            column_widths.push(recent.size.width);
            assert!(recent.size.width > px(80.), "a visible full-width row");
            for action in ["empty-new-note", "empty-search-notes", "empty-shortcuts"] {
                let bounds = visual.debug_bounds(action).unwrap();
                assert!((bounds.left() - heading.left()).abs() < px(1.), "{action}");
                assert!((bounds.right() - recent.right()).abs() < px(1.), "{action}");
                assert!(bounds.bottom() < heading.top(), "{action} precedes Recent");
            }
            assert!((heading.left() - recent.left()).abs() < px(1.));
        }
        assert!(column_widths[0] < px(560.), "narrow column is constrained");
        assert!((column_widths[1] - px(560.)).abs() < px(1.));
        assert!(column_widths[0] < column_widths[1]);
        assert_eq!(
            reader_history::ReadingHistory::last_document(&state, &root)
                .unwrap()
                .as_deref(),
            Some("")
        );
        reader.update_in(visual, |this, window, cx| this.history_move(-1, window, cx));
        visual.run_until_parked();
        reader.update_in(visual, |this, _, _| {
            assert_eq!(this.pane.current_rel, "One.md")
        });
        assert!(visual.debug_bounds("reader-empty-vault").is_none());
        reader.update_in(visual, |this, window, cx| this.history_move(1, window, cx));
        visual.run_until_parked();
        assert!(visual.debug_bounds("reader-empty-vault").is_some());
        assert_eq!(
            std::fs::read_to_string(root.join("One.md")).unwrap(),
            "# One\n\nExact text\n"
        );
        assert!(
            visual.debug_bounds("reader-history-back").is_some(),
            "empty selection still offers document history navigation"
        );
        let before = visual.windows().len();
        visual.simulate_keystrokes("secondary-w");
        assert_eq!(
            visual.windows().len(),
            before - 1,
            "second Close closes the window"
        );
        let mut restored_reader = None;
        let (_, restored) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        index_dir: Some(fixture.join("index")),
                        panel_settings_override: Some(fixture.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            restored_reader = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        restored.run_until_parked();
        assert!(
            restored.debug_bounds("reader-empty-vault").is_some(),
            "restart retains explicit empty selection despite notes in vault"
        );
        restored_reader.unwrap().read_with(restored, |reader, _| {
            assert!(
                reader.link_notice.is_none(),
                "empty selection is not a missing document"
            );
        });
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[gpui::test]
    fn document_header_stays_pinned_while_reader_and_source_scroll(cx: &mut TestAppContext) {
        let fixture = std::env::temp_dir().join(format!("okilum-header-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Long.md"),
            format!("# Long\n\n{}", "Paragraph text.\n\n".repeat(150)),
        )
        .unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            cx.set_global(reader_history::TestSessionDirectory(fixture.join("state")));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Long.md".into()),
                        index_dir: Some(fixture.join("index")),
                        panel_settings_override: Some(fixture.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        visual.simulate_resize(size(px(1200.), px(860.)));
        visual.run_until_parked();
        let wheel = |visual: &mut VisualTestContext, delta| {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let body = visual.debug_bounds("reader-document").unwrap();
            visual.simulate_event(ScrollWheelEvent {
                position: point(body.center().x, body.top() + px(130.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                ..Default::default()
            });
            visual.run_until_parked();
        };
        for source in [false, true]
            .into_iter()
            .filter(|source| !source || cfg!(any(unix, windows)))
        {
            reader.update_in(visual, |this, window, cx| {
                this.pane
                    .content
                    .read(cx)
                    .list_state()
                    .scroll_to(ListOffset::default());
                if source {
                    this.toggle_source(window, cx);
                }
                cx.notify();
            });
            visual.run_until_parked();
            let header = visual.debug_bounds("document-header-viewport").unwrap();
            assert_eq!(header.size.height, px(48.));
            let back = visual.debug_bounds("reader-history-back").unwrap();
            let forward = visual.debug_bounds("reader-history-forward").unwrap();
            let title = visual.debug_bounds("reader-document-root").unwrap();
            assert!(back.left() < forward.left() && forward.right() <= title.left());
            assert!(back.top() >= header.top() && back.bottom() <= header.bottom());
            for delta in [-24., -400.] {
                wheel(visual, delta);
                assert_eq!(
                    visual.debug_bounds("document-header-viewport").unwrap(),
                    header,
                    "header stays pinned in source={source}"
                );
                reader.read_with(visual, |this, cx| {
                    assert!(
                        !this.document_at_top(cx),
                        "positive control: first wheel scrolls content"
                    );
                });
            }
            if !source {
                reader.update_in(visual, |r, window, cx| {
                    r.pane
                        .content
                        .read(cx)
                        .focus_handle()
                        .clone()
                        .focus(window, cx)
                });
                visual.run_until_parked();
                let before = reader.read_with(visual, |r, cx| {
                    r.pane.content.read(cx).list_state().logical_scroll_top()
                });
                visual.simulate_keystrokes("pagedown");
                visual.run_until_parked();
                let after = reader.read_with(visual, |r, cx| {
                    r.pane.content.read(cx).list_state().logical_scroll_top()
                });
                assert!(
                    after.item_ix > before.item_ix || after.offset_in_item > before.offset_in_item,
                    "positive control: Page Down moves the document"
                );
                assert_eq!(
                    visual.debug_bounds("document-header-viewport").unwrap(),
                    header
                );
            }
            wheel(visual, 10000.);
            wheel(visual, 100.);
            reader.read_with(visual, |r, cx| assert!(r.document_at_top(cx)));
            assert_eq!(
                visual.debug_bounds("document-header-viewport").unwrap(),
                header
            );
        }
        assert_eq!(
            std::fs::read_to_string(root.join("Long.md")).unwrap(),
            format!("# Long\n\n{}", "Paragraph text.\n\n".repeat(150))
        );
        std::fs::remove_dir_all(fixture).unwrap();
    }
}

#[cfg(test)]
#[path = "reader_document_menu/reveal_tests.rs"]
mod reveal_tests;

#[inline(never)]
fn file_surface(main: AnyElement, status: Option<AnyElement>) -> AnyElement {
    v_flex()
        .size_full()
        .min_h_0()
        .child(div().flex_1().min_h_0().child(main))
        .children(status)
        .into_any_element()
}

#[inline(never)]
fn pinned_surface(pins: AnyElement, surface: AnyElement) -> AnyElement {
    v_flex()
        .size_full()
        .min_h_0()
        .child(pins)
        .child(div().flex_1().min_h_0().child(surface))
        .into_any_element()
}

#[inline(never)]
fn note_surface(header: [Option<AnyElement>; 7], main: AnyElement) -> AnyElement {
    v_flex()
        .size_full()
        .min_h_0()
        .relative()
        .children(header.into_iter().flatten())
        .child(div().flex_1().min_h_0().child(main))
        .into_any_element()
}

/// One header icon button per short-lived frame. Unoptimized Button builder
/// temporaries otherwise stay reserved under every nested document draw on
/// the native main stack (#2825).
#[inline(never)]
fn header_icon_button(
    id: &'static str,
    icon: impl Into<Icon>,
    tooltip: SharedString,
    disabled: bool,
    selected: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    reader_icon_button(id, icon, tooltip, cx)
        .debug_selector(move || id.into())
        .disabled(disabled)
        .selected(selected)
        .on_click(on_click)
        .into_any_element()
}

#[inline(never)]
fn document_more_button(
    menu: impl Fn(
            gpui_component::menu::PopupMenu,
            &mut Window,
            &mut Context<gpui_component::menu::PopupMenu>,
        ) -> gpui_component::menu::PopupMenu
        + 'static,
    cx: &App,
) -> AnyElement {
    use gpui_component::menu::DropdownMenu as _;
    reader_icon_button("document-more", IconName::Ellipsis, "Document actions", cx)
        .debug_selector(|| "document-more".into())
        .dropdown_menu_with_anchor(Anchor::TopRight, menu)
        .into_any_element()
}
