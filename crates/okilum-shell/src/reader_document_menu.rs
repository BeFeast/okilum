//! Actions and empty selection for the document, separate from app controls.
use super::*;

#[cfg(all(feature = "reader-test-support", not(test)))]
#[path = "reader_document_menu/fixture.rs"]
pub mod fixture;
use crate::platform::labels::Os;
use gpui_component::menu::PopupMenuItem;
use okilum_shell_kit::reader_document_menu::{NoteMenuItem, NoteMenuState, NoteToolbar};
use okilum_shell_text::reader_empty_vault_ui::{
    document_more_button, file_surface, header_icon_button, note_surface, pinned_surface,
};

impl Reader {
    #[cfg(any(test, feature = "reader-test-support"))]
    #[cfg_attr(test, allow(dead_code))]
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
    ) -> [Option<AnyElement>; 9] {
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
        let notice = if self.pane.outside_link {
            Some(
                div()
                    .px_4()
                    .py_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(okilum_core::note_symlink::OUTSIDE_READ_ONLY)
                    .into_any_element(),
            )
        } else {
            self.note_encoding
                .read_only()
                .then(|| self.note_encoding_notice(cx))
        };
        let archive_notice = self.render_archive_lookup_banner(cx);
        #[cfg(any(unix, windows))]
        let missed_reminders = self.render_missed_reminders_banner(cx);
        #[cfg(not(any(unix, windows)))]
        let missed_reminders = None;
        #[cfg(any(unix, windows))]
        let agent_proposal = self.render_agent_proposal_banner(cx);
        #[cfg(not(any(unix, windows)))]
        let agent_proposal = None;
        #[cfg(any(unix, windows))]
        let agent_queue = self.render_agent_edit_queue_panel(cx);
        #[cfg(any(unix, windows))]
        let agent_queue_prompt = self.render_agent_queue_prompt(window, cx);
        #[cfg(not(any(unix, windows)))]
        let (agent_queue, agent_queue_prompt) = (None, None);
        [
            Some(header),
            self.render_inbox_action(cx),
            banner,
            notice,
            archive_notice,
            missed_reminders,
            agent_queue_prompt,
            agent_queue,
            agent_proposal,
        ]
    }

    #[inline(never)]
    fn note_encoding_notice(&self, cx: &mut Context<Self>) -> AnyElement {
        okilum_shell_text::encoding_notice::render(
            self.note_encoding,
            self.encoding_repair_pending.is_some(),
            self.move_applying,
            cx.listener(|reader, _, window, cx| reader.repair_note_encoding(window, cx)),
            cx,
        )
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
            .disabled(self.note_encoding.read_only() && self.pane.file_preview.is_none())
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
        let editing = self.pane.editing.is_some();
        let allow_find = !self.pane.outside_link;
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
        let archive_action = self.archive_successor_action(cx);
        let archive_action_width = archive_action.as_ref().map_or(0., |action| {
            toolbar_text_width(&action.label, FontWeight::MEDIUM, window) + 28.
        });
        let fixed_width = 208. + if dirty { 32. } else { 0. } + archive_action_width;
        let live = self.live_preview_shown();
        let toolbar = NoteToolbar::layout(
            document_width - fixed_width - title_width,
            parent_width,
            editing,
            dirty,
            allow_find,
            |presentation| {
                reader_ui_state::toolbar_labels(cx).then(|| {
                    [if editing { "Read" } else { "Edit" }]
                        .into_iter()
                        .chain(presentation.then_some(if live { "Source" } else { "Live Preview" }))
                        .map(|label| toolbar_text_width(label, FontWeight::MEDIUM, window) + 12.)
                        .sum()
                })
            },
            || open_in::toolbar_widths(cx, window),
        );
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
                self.pane.navigation.history.index() == 0,
                false,
                cx.listener(|this, _, window, cx| this.history_move(-1, window, cx)),
                cx,
            ))
            .child(header_icon_button(
                "reader-history-forward",
                IconName::ArrowRight,
                reader_shortcuts::hint("Forward", &HistoryForward, cx),
                self.pane.navigation.history.index() + 1
                    >= self.pane.navigation.history.paths().len(),
                false,
                cx.listener(|this, _, window, cx| this.history_move(1, window, cx)),
                cx,
            ))
            .when(toolbar.reveal, |row| {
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
            .child(self.render_breadcrumbs(toolbar.collapse_parents, cx));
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
        if !self.read_only && !self.pane.outside_link {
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
            row = row.child(self.render_note_mode_button(id, label, icon, toolbar.labels, cx));
            if editing {
                if toolbar.presentation {
                    row = row.child(self.render_live_preview_control(toolbar.labels, cx));
                }
                if dirty {
                    row = row.child(self.render_save_status(cx));
                    if toolbar.save {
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
        if toolbar.find {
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
        if toolbar.width {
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
        if toolbar.open_in {
            row = row.children(open_in::toolbar_button(
                root.clone(),
                rel.clone(),
                toolbar.open_in_labelled,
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
        let width_label = note_width_label(cx);
        let reader = cx.entity().downgrade();
        let draft = self
            .current_draft()
            .and_then(|folder| reader_untitled::document(&folder));
        let items = NoteMenuState {
            writable: cfg!(any(unix, windows)) && !self.read_only,
            editing,
            dirty,
            live,
            allow_find,
            can_check: self.can_check_note(),
            draft: draft.is_some(),
        }
        .items(&toolbar);
        row.child(document_more_button(
            move |menu, window, cx| {
                let menu = menu
                    .scrollable(true)
                    .max_h((window.viewport_size().height - px(80.)).max(px(40.)));
                let file_item = |label, action| {
                    let (root, rel) = (root.clone(), rel.clone());
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        reader_files::run(action, &root, &rel, window, cx);
                    })
                };
                items.iter().fold(menu, |menu, item| {
                    use NoteMenuItem::*;
                    match item {
                        RevealInSidebar => menu.menu_with_icon(
                            "Reveal in sidebar",
                            Icon::default().path(brand::READER_FOCUS_ICON),
                            Box::new(FocusCurrentFolder),
                        ),
                        Separator => menu.separator(),
                        ToggleWidth => menu.menu(width_label, Box::new(ToggleNoteWidth)),
                        ZoomIn => menu.menu("Zoom In", Box::new(reader_text_zoom::ZoomIn)),
                        ZoomOut => menu.menu("Zoom Out", Box::new(reader_text_zoom::ZoomOut)),
                        ResetZoom => menu.menu("Actual Size", Box::new(reader_text_zoom::Reset)),
                        ZoomInUi => menu.menu("Zoom In UI", Box::new(ui_zoom::ZoomIn)),
                        ZoomOutUi => menu.menu("Zoom Out UI", Box::new(ui_zoom::ZoomOut)),
                        ResetZoomUi => menu.menu("Actual UI Size", Box::new(ui_zoom::Reset)),
                        Find => menu.menu_with_icon(
                            "Find in note",
                            Icon::default().path("icons/text-search.svg"),
                            Box::new(FindInNote),
                        ),
                        Save => menu.menu("Save", Box::new(SaveSource)),
                        LivePreview => menu.menu("Live Preview", Box::new(OpenLivePreview)),
                        FocusMode => menu.menu_with_check(
                            "Focus mode",
                            reader_ui_state::focus_mode(cx),
                            Box::new(ToggleFocusMode),
                        ),
                        TypewriterMode => menu.menu_with_check(
                            "Typewriter mode",
                            reader_ui_state::typewriter_mode(cx),
                            Box::new(ToggleTypewriterMode),
                        ),
                        Source => menu.item(note_menu_click(
                            PopupMenuItem::new("Source"),
                            &reader,
                            |this, window, cx| this.set_live_preview(false, window, cx),
                        )),
                        Rename => menu.item(note_menu_click(
                            PopupMenuItem::new("Rename").action(Box::new(RenameNote)),
                            &reader,
                            Reader::rename_note_title,
                        )),
                        MoveToFolder => {
                            menu.menu("Move to…", Box::new(reader_move_picker::MoveToFolder))
                        }
                        History => menu.menu("Note history", Box::new(NoteSourceHistory)),
                        Check => menu.item(note_menu_click(
                            PopupMenuItem::new(okilum_shell_text::note_check::LABEL),
                            &reader,
                            Reader::check_note,
                        )),
                        RevealFile => menu.item(file_item(
                            Os::CURRENT.reveal(),
                            reader_files::FileAction::Reveal,
                        )),
                        Terminal => menu.item(file_item(
                            reader_files::TERMINAL_LABEL,
                            reader_files::FileAction::Terminal,
                        )),
                        CopyPath => {
                            menu.item(file_item("Copy path", reader_files::FileAction::Absolute))
                        }
                        CopyLink => menu.item(note_menu_click(
                            PopupMenuItem::new("Copy Okilum link"),
                            &reader,
                            |this, window, cx| this.copy_document_link(window, cx),
                        )),
                        Share => menu.item(note_menu_click(
                            PopupMenuItem::new(reader_note_share::SHARE_LABEL)
                                .action(Box::new(reader_note_share::ShareNote)),
                            &reader,
                            Reader::share_note,
                        )),
                        OpenIn => open_in::submenu(menu, root.clone(), rel.clone(), window, cx),
                        Split => {
                            let note = rel.clone();
                            menu.item(note_menu_click(
                                PopupMenuItem::new("Open in Split"),
                                &reader,
                                move |this, window, cx| this.open_beside(&note, None, window, cx),
                            ))
                        }
                        NewWindow => {
                            menu.menu("Open in new window", Box::new(reader_open::NewWindow))
                        }
                        Pin => match reader_pin_row::pin_menu_item(&reader, &rel, cx) {
                            Some(pin) => menu.item(pin),
                            None => menu,
                        },
                        SaveAs => menu.menu("Save As…", Box::new(SaveSource)),
                        ChangeDraftType => menu.menu(
                            reader_untitled::types::CHANGE_LABEL,
                            Box::new(reader_untitled::types::ChangeDraftType),
                        ),
                        DiscardDraft => match &draft {
                            Some(file) => menu.item(reader_untitled::discard::menu_item(
                                reader.clone(),
                                file.clone(),
                            )),
                            None => menu,
                        },
                        Trash => {
                            let rel = rel.clone();
                            menu.item(note_menu_click(
                                PopupMenuItem::new(Os::CURRENT.move_to_trash()),
                                &reader,
                                move |this, window, cx| this.delete_path(rel.clone(), window, cx),
                            ))
                        }
                        Close => menu.menu("Close note", Box::new(CloseNote)),
                    }
                })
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
        let place = self.retained_document_position(cx);
        let navigation = &mut self.pane.navigation;
        navigation.history.save_position(place);
        if let Some(index) = navigation.history_nav {
            navigation.history.select(index);
        } else {
            navigation.history.record_visit("", false);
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
        self.pane.outside_link = false;
        self.pane.built_in_document = false;
        self.note_encoding = Default::default();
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
        let scratch = self.discarded_scratch_folder();
        let name = if scratch {
            "Scratch".into()
        } else {
            super::vault_name::shown(&self.vault_root, cx)
        };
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
        let root = self.vault_root.clone();
        let open_reader = cx.entity().downgrade();
        let clear_reader = cx.entity().downgrade();
        let preview_reader = cx.entity().downgrade();
        let previews: std::collections::HashMap<String, reader_title_nav::Entry> = shown
            .iter()
            .map(|(label, rel)| (rel.clone(), self.list_preview_entry(rel, label.clone())))
            .collect();
        let _ = preview_reader;
        okilum_shell_text::reader_empty_vault_ui::render_empty_vault(
            okilum_shell_text::reader_empty_vault_ui::EmptyVaultProps {
                scratch,
                name,
                empty_new_vault: !scratch
                    && self.vault.notes.is_empty()
                    && self.vault.inventory_scanned,
                has_notes: !self.vault.notes.is_empty(),
                shown,
                decorate_recent: std::rc::Rc::new(move |row, rel, label| {
                    let preview = previews
                        .get(rel)
                        .cloned()
                        .unwrap_or_else(|| reader_title_nav::Entry::file(rel, label.to_owned()));
                    reader_recent::list_hover(row, &root, preview).into_any_element()
                }),
                on_open: std::rc::Rc::new(move |rel, window, cx| {
                    let _ =
                        open_reader.update(cx, |this, cx| this.open_note(&rel, None, window, cx));
                }),
                on_clear_recents: std::rc::Rc::new(move |window, cx| {
                    let _ = clear_reader.update(cx, |this, cx| this.clear_recents(window, cx));
                }),
            },
            cx,
        )
    }
}

fn note_menu_click(
    item: PopupMenuItem,
    reader: &WeakEntity<Reader>,
    click: impl Fn(&mut Reader, &mut Window, &mut Context<Reader>) + 'static,
) -> PopupMenuItem {
    let reader = reader.clone();
    item.on_click(move |_, window, cx| {
        let _ = reader.update(cx, |this, cx| click(this, window, cx));
    })
}
