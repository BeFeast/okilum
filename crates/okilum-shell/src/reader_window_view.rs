use super::*;

pub(crate) use okilum_shell_kit::reader_window_chrome::reader_titlebar_options;
#[cfg(not(target_os = "linux"))]
use okilum_shell_kit::reader_window_chrome::ReaderPanelDrag;
pub(super) use okilum_shell_kit::reader_window_chrome::{
    note_gutter, READER_HEADER_HEIGHT, READER_SIDE_PADDING,
};

pub(super) use okilum_shell_kit::reader_chrome::{preserve_reader_selection, reader_icon_button};

/// More (⋯): every application command in named groups, with one search over
/// them (#3107). Themes are picked in Settings (#349).
pub(super) fn reader_more_menu(
    vault: PathBuf,
    _selected: String,
    show_hidden: bool,
    mode_label: Option<&'static str>,
    reader: WeakEntity<Reader>,
    _cx: &App,
) -> impl IntoElement {
    okilum_shell_kit::command_menu::CommandMenuButton::new("reader-more", "More", move |_, cx| {
        more_menu_rows(&vault, show_hidden, mode_label, &reader, cx)
    })
}

fn more_menu_rows(
    vault: &Path,
    show_hidden: bool,
    mode_label: Option<&'static str>,
    reader: &WeakEntity<Reader>,
    cx: &App,
) -> Vec<okilum_shell_kit::command_menu::Row> {
    use gpui_component::ThemeMode;
    use okilum_shell_kit::command_menu::{Command, Row};
    use reader_project_navigation::Section;
    let in_vault = cfg!(any(unix, windows)) && mode_label.is_some();
    let feature = |feature| reader_features::enabled(feature, cx);

    let mut new: Vec<Row> = Vec::new();
    if in_vault {
        new.extend([
            Command::action("Note…", NewNote)
                .full("New note…")
                .words("create")
                .into(),
            Command::action("Note from template…", NewFromTemplate)
                .full("New note from template…")
                .words("create")
                .into(),
            Command::action("Today's note", OpenDailyNote)
                .words("daily journal")
                .into(),
            Command::new("Quick capture…", {
                reader_capture::command(reader.clone(), vault.to_owned(), cx)
            })
            .words("inbox")
            .into(),
            Row::Separator,
            Command::action("Untitled file", NewUntitled)
                .full("New untitled file")
                .words("create draft")
                .into(),
            Command::action("Draft of type…", reader_untitled::types::NewDraftOfType)
                .full(reader_untitled::types::NEW_LABEL)
                .words("create code json")
                .into(),
            Command::action("Folder", NewFolder)
                .full("New folder")
                .words("create")
                .into(),
            Row::Separator,
        ]);
    }
    new.push(
        Command::action("Window", reader_open::NewWindow)
            .full("New window")
            .into(),
    );

    let mut open: Vec<Row> = vec![
        Command::action("Recent (all vaults)…", ShowRecentFiles)
            .words("everywhere history files")
            .into(),
        Command::action("File…", reader_open::OpenFile)
            .full("Open file…")
            .into(),
        Command::action("Folder…", reader_open::OpenFolder)
            .full("Open folder…")
            .words("vault")
            .into(),
    ];
    if let Some(label) = mode_label {
        open.push(Row::Separator);
        open.push(Command::action(label, SwitchWindowMode).into());
    }

    let go = |label: &'static str, section| {
        let reader = reader.clone();
        Row::from(Command::new(label, move |window, cx| {
            let _ = reader.update(cx, |this, cx| this.show_app_section(section, window, cx));
        }))
    };
    let mut go_to = vec![go("Reader", Section::Reader), go("Inbox", Section::Inbox)];
    if feature(reader_features::Feature::Agents) {
        go_to.push(go("Projects", Section::Projects));
    }
    if feature(reader_features::Feature::Logs) {
        go_to.push(go("Logs", Section::Logs));
    }
    #[cfg(all(unix, feature = "brain"))]
    if feature(reader_features::Feature::SecondBrain) {
        go_to.push(
            Command::new("Second brain…", |_, cx| {
                reader_features::open_second_brain(cx)
            })
            .into(),
        );
    }

    let current = cx.try_global::<AppearancePreference>().and_then(|p| p.0);
    let appearance = |label: &'static str, mode: Option<ThemeMode>| {
        let vault = vault.to_owned();
        Row::from(
            Command::new(label, move |window, cx| {
                set_appearance(mode, Some(&vault), window, cx)
            })
            .full(format!("Appearance: {label}"))
            .words("theme mode")
            .checked(current == mode),
        )
    };
    let hidden_reader = reader.clone();
    let wrap_reader = reader.clone();
    let view = vec![
        Command::action("Maximize note", MaximizeNote)
            .words("full screen")
            .into(),
        Command::action("Collapse all folders", CollapseFolders)
            .words("tree sidebar")
            .into(),
        Command::new(HIDDEN_FILES_MENU, move |_, cx| {
            let _ = hidden_reader.update(cx, |this, cx| this.toggle_hidden_files(cx));
        })
        .words("dotfiles tree")
        .key_of(ToggleHiddenFiles)
        .checked(show_hidden)
        .into(),
        Command::new("Wrap long lines", move |window, cx| {
            let _ = wrap_reader.update(cx, |this, cx| this.toggle_code_soft_wrap(window, cx));
        })
        .words("soft code")
        .key_of(ToggleSoftWrap)
        .checked(reader_ui_state::code_soft_wrap(cx))
        .into(),
        Row::Separator,
        Row::Note("Appearance".into()),
        appearance("System", None),
        appearance("Light", Some(ThemeMode::Light)),
        appearance("Dark", Some(ThemeMode::Dark)),
    ];

    let mut recover: Vec<Row> = Vec::new();
    if in_vault {
        recover.extend([
            Command::action("Notes…", RecoverUnsavedNotes)
                .full("Recover notes…")
                .words("unsaved lost restore")
                .into(),
            Command::action("Link moves…", RecoverLinkMoves)
                .full("Recover link moves…")
                .words("restore rename")
                .into(),
        ]);
    }
    if mode_label.is_some() {
        recover.push(
            Command::action(
                "Project service storage…",
                reader_service_storage::OpenServiceStorage,
            )
            .words("space disk clean")
            .into(),
        );
    }

    let group = |label, icon: Icon, rows| Row::Group {
        label,
        icon: Box::new(icon),
        rows,
    };
    let mut rows = vec![
        group("New", Icon::new(IconName::Plus), new),
        group("Open", Icon::new(IconName::FolderOpen), open),
        group(
            "Go to",
            Icon::default().path(brand::READER_OPEN_ICON),
            go_to,
        ),
        group("View", Icon::new(IconName::Eye), view),
    ];
    if !recover.is_empty() {
        rows.push(group("Recover", Icon::new(IconName::Undo2), recover));
    }
    rows.push(Row::Separator);
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        let reader = reader.clone();
        rows.push(
            Command::new(reader_settings::SHARE_SYNC_LABEL, move |_, cx| {
                reader_settings::share_sync(reader.clone(), cx)
            })
            .words("sync pair device")
            .into(),
        );
    }
    let settings_reader = reader.clone();
    rows.extend([
        Command::action("Keyboard shortcuts", ToggleShortcutSheet)
            .words("keys hotkeys")
            .into(),
        Command::new("Settings…", move |_, cx| {
            reader_settings::show(Some(settings_reader.clone()), cx)
        })
        .words("preferences options")
        .key_of(reader_settings::OpenSettings)
        .into(),
        Row::Separator,
    ]);
    desktop_app_menu::append(&mut rows);
    rows
}

impl Reader {
    /// Left and right margins of the note text across the whole document
    /// pane: Reader's centred column (reading width) with its gutter and right
    /// padding. The editor fills the pane, so wheel scrolling works over the
    /// margins, and uses these so text keeps its x and line width between
    /// Reader, Source and Live Preview.
    pub(super) fn note_text_margins(&self, window: &Window, cx: &App) -> (Pixels, Pixels) {
        let available = f32::from(self.body_bounds.size.width);
        let pane = if reader_layout::overlay(available) {
            available
        } else {
            let widths = self
                .workspace_panels()
                .widths(&self.panel_widths, available);
            available - widths.notes - widths.backlinks
        };
        let offset = ((pane - reader_ui_state::note_column_width(cx)) / 2.).max(0.);
        // The editor keeps 10 px between its wrap width and its right padding.
        (
            px(offset) + note_gutter(window),
            px(offset + READER_SIDE_PADDING - 10.),
        )
    }

    /// docs/design/reader.md §Layout: icon controls, breadcrumbs, loading status.
    /// Title navigation is built first, from this small frame; the header
    /// row's own builder temporaries live in a separate frame (#2825).
    pub(super) fn render_header(
        &self,
        available: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title_nav = self.render_title_nav(available, cx).into_any_element();
        let everywhere = self.render_title_everywhere(available, cx);
        self.render_header_row(available, title_nav, everywhere, window, cx)
    }

    #[inline(never)]
    fn render_header_row(
        &self,
        available: f32,
        title_nav: AnyElement,
        everywhere: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let notes_open = self
            .workspace_panels()
            .visible(reader_layout::Panel::Notes, available);
        let backlinks_open = self
            .panels
            .visible(reader_layout::Panel::Backlinks, available);
        let show_single_switch = self.single_file && self.can_switch_window_mode();
        let quick_viewer_vault = show_single_switch
            .then(|| {
                self.quick_viewer_vault.as_ref().map(|vault| {
                    (
                        reader_archive_vault::open_in_vault_label(&vault.name),
                        vault_name::path_tooltip(&vault.root),
                    )
                })
            })
            .flatten();
        let r = cx.entity().downgrade();
        let (r_notes, r_open_vault, r_switch, r_backlinks) = (r.clone(), r.clone(), r.clone(), r);
        okilum_shell_kit::reader_window_chrome::render_header_row(
            okilum_shell_kit::reader_window_chrome::HeaderRowProps {
                embedded_in_workspace: self.embedded_in_workspace,
                show_notes_toggle: self.project_navigation.active.is_none(),
                notes_open,
                notes_tooltip: reader_shortcuts::hint("Notes", &ToggleNotes, cx),
                backlinks_open,
                backlinks_tooltip: reader_shortcuts::hint(
                    self.visible_right_dock_panel().label(),
                    &ToggleBacklinks,
                    cx,
                ),
                right_panel: self.visible_right_dock_panel(),
                show_archive_badge: !self.single_file && self.archive_state.is_archive(),
                archive_badge_label: reader_archive_vault::READ_ONLY_ARCHIVE_LABEL,
                show_open_folder_as_vault: show_single_switch && quick_viewer_vault.is_none(),
                quick_viewer_vault,
            },
            okilum_shell_kit::reader_window_chrome::HeaderRowElements {
                title_nav,
                toolbar_search: self.render_toolbar_search(
                    self.single_file || available < reader_title_nav::COMPACT_BELOW,
                    cx,
                ),
                loading: self.render_loading(cx).into_any_element(),
                everywhere,
                feedback: reader_feedback::button(cx).into_any_element(),
                more_menu: reader_more_menu(
                    self.vault_root.clone(),
                    self.selected_file().to_owned(),
                    self.sidebar.show_hidden,
                    self.can_switch_window_mode()
                        .then(|| self.window_mode_label()),
                    cx.entity().downgrade(),
                    cx,
                )
                .into_any_element(),
            },
            okilum_shell_kit::reader_window_chrome::HeaderRowCallbacks {
                on_toggle_notes: Rc::new(move |window, cx| {
                    let _ = r_notes.update(cx, |this, cx| {
                        this.toggle_panel(reader_layout::Panel::Notes, window, cx)
                    });
                }),
                on_open_in_vault: Rc::new(move |window, cx| {
                    let _ = r_open_vault
                        .update(cx, |this, cx| this.open_quick_viewer_in_vault(window, cx));
                }),
                on_switch_window_mode: Rc::new(move |window, cx| {
                    let _ = r_switch.update(cx, |this, cx| this.switch_window_mode(window, cx));
                }),
                on_toggle_backlinks: Rc::new(move |window, cx| {
                    let _ = r_backlinks.update(cx, |this, cx| {
                        this.toggle_panel(reader_layout::Panel::Backlinks, window, cx)
                    });
                }),
            },
            window,
            cx,
        )
    }

    #[inline(never)]
    fn render_toolbar_search(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let hint = reader_shortcuts::hint("Search in vault", &FullTextSearch, cx);
        let vault_label = if compact {
            String::new()
        } else {
            vault_name::shown(&self.vault_root, cx)
        };
        let reader = cx.entity().downgrade();
        okilum_shell_kit::reader_window_chrome::render_toolbar_search(
            compact,
            hint,
            vault_label,
            self.single_file,
            &self.sidebar_search_focus,
            Rc::new(move |full_text, window, cx| {
                let _ = reader.update(cx, |this, cx| this.open_quick_open(full_text, window, cx));
            }),
            cx,
        )
    }

    pub(super) fn render_breadcrumbs(
        &self,
        collapse_parents: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_breadcrumbs_with_state(collapse_parents, None, cx)
    }

    pub(super) fn render_breadcrumbs_with_state(
        &self,
        collapse_parents: bool,
        state: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(any(unix, windows))]
        if let Some(rename) = self.renaming.as_ref().filter(|r| r.in_header) {
            return okilum_shell_kit::reader_window_chrome::render_inline_rename(
                &rename.input,
                rename.error.clone(),
                cx,
            );
        }
        let current = self.selected_file().to_owned();
        let current_menu = current.clone();
        let file_root = self.vault_root.clone();
        let crumb_root = self.vault_root.clone();
        let link_scope = self.link_scope();
        let reader = cx.entity().downgrade();
        let title_reader = reader.clone();
        let click_reader = reader.clone();
        let deleted_reader = reader.clone();
        let deleted = self
            .deleted_current()
            .is_some_and(|deleted| deleted.disk == reader_deleted_note::Disk::Missing);
        okilum_shell_kit::reader_window_chrome::render_breadcrumbs_row(
            self.selected_file(),
            self.selected_title(),
            collapse_parents,
            deleted,
            state,
            okilum_shell_kit::reader_window_chrome::BreadcrumbsCallbacks {
                on_reveal_in_tree: Rc::new(move |path, window, cx| {
                    let _ = reader.update(cx, |this, cx| this.reveal_in_tree(path, window, cx));
                }),
                on_crumb_context_menu: Rc::new(move |menu, path, window, cx| {
                    reader_files::menu(menu, crumb_root.clone(), path, link_scope, window, cx)
                }),
                on_title_click: Rc::new(move |window, cx| {
                    let _ = click_reader.update(cx, |this, cx| {
                        #[cfg(any(unix, windows))]
                        if this.pane.file_preview.is_none() {
                            this.rename_note_title(window, cx);
                            return;
                        }
                        this.reveal_in_tree(&current, window, cx)
                    });
                }),
                on_title_context_menu: Rc::new(move |menu, window, cx| {
                    let pin = reader_pin_row::pin_menu_item(&title_reader, &current_menu, cx);
                    reader_files::menu(
                        menu,
                        file_root.clone(),
                        current_menu.clone(),
                        link_scope,
                        window,
                        cx,
                    )
                    .when_some(pin, |menu, pin| menu.separator().item(pin))
                }),
                on_reshow_deleted: Rc::new(move |cx| {
                    let _ = deleted_reader.update(cx, |this, cx| this.reshow_deleted_notice(cx));
                }),
            },
            cx,
        )
    }

    /// The right panel's header: its title only.
    fn render_panel_header(
        &self,
        panel: reader_layout::Panel,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if panel == reader_layout::Panel::Notes {
            return self.render_sidebar_header(width, window, cx);
        }
        let title = if self.project_navigation.active.is_some() {
            "Manager"
        } else {
            "Note history"
        };
        // The Manager panel says whose manager it is with the avatar (#1627).
        let avatar = self
            .project_navigation
            .active
            .as_ref()
            .map(|project| okilum_shell_kit::project_avatar::project_avatar(project, 16., cx));
        okilum_shell_kit::reader_window_chrome::render_panel_header(title, avatar, cx)
    }

    fn render_dock_strip(&self, available: f32, cx: &mut Context<Self>) -> AnyElement {
        use okilum_shell_kit::reader_chrome::{render_dock_strip, DockStripCallbacks};
        use reader_layout::DockPanelId::*;
        let callbacks =
            DockStripCallbacks::new(cx, Self::click_dock_tab, Self::toggle_dock_panel_auto_hide);
        render_dock_strip(
            self.dock_context(),
            &self.workspace_panels(),
            available,
            |id| match id {
                Vault => reader_shortcuts::hint(id.label(), &ToggleNotes, cx),
                NoteHistory => reader_shortcuts::hint(id.label(), &NoteSourceHistory, cx),
                OnThisPage | Manager => reader_shortcuts::hint(id.label(), &ToggleBacklinks, cx),
            },
            self.dock_tab_bounds.clone(),
            callbacks,
            cx,
        )
    }

    pub(super) fn render_main(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.pane.typed_navigation.active.set(false);
        self.pane.query_navigation.begin_frame();
        if let Some(preview) = self.render_tree_quick_look() {
            return preview;
        }
        if let Some(preview) = self.render_timeline_preview(window, cx) {
            return preview;
        }
        if self.empty_vault_shown() {
            return self.render_empty_vault(cx);
        }
        if let Some(preview) = &self.pane.file_preview {
            return self.render_file_preview(preview, window, cx);
        }
        if self.pane.editing.is_some() {
            return self.render_source(window, cx);
        }
        if let Some(view) = reader_typed_view::render(self, window, cx) {
            return view;
        }
        self.render_note_column(window, cx)
    }

    /// The rendered document of either pane of a split: a note, the `page` of an
    /// area or topic, or the `page` of a query view. The panes share it, so that
    /// moving the focus between them moves no text (#4350).
    #[inline(never)]
    pub(super) fn document_view(
        &self,
        text: &Entity<TextViewState>,
        page: Option<&reader_view_query::Content>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TextView {
        use okilum_shell_kit::reading_density::ReadingDensity;
        use okilum_shell_text::markdown_style::{with_density, with_reading_density};
        let style = reader_text_zoom::document_style(cx);
        // A note stands in for its area or topic page, so their blocks are equally high.
        let mut style = if page.is_some_and(|page| page.home_links.is_none()) {
            with_density(style, ReadingDensity::Compact)
        } else {
            with_reading_density(style, cx)
        };
        style.heading_base_font_size = px(reader_ui_state::font_size(cx));
        style.top_padding = px(44.);
        style.bottom_padding = reader_toast::bottom_space(window, cx);
        TextView::new(text)
            .style(style)
            .font_family(reader_fonts::note(cx))
            .text_size(px(reader_ui_state::font_size(cx)))
            .inline_code_style(reader_text_zoom::inline_code_style(cx))
            .scrollable(true)
            // The element pushes its flags into the state every frame
            // (same trap as `scrollable`): the state-side
            // selection_format is clobbered unless set here too.
            .selection_format(self.sel_format)
            .pl(note_gutter(window))
            .pr(px(READER_SIDE_PADDING))
            .w_full()
    }

    /// The note of `surface` as written. A pane without the focus needs the same
    /// plugins: they decide how the note is parsed.
    #[inline(never)]
    pub(super) fn note_view(
        &self,
        surface: &reader_pane::Surface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TextView {
        let entity = cx.entity().downgrade();
        let (content, identities) = surface.typed.or(&surface.content, &surface.link_identities);
        reader_plugins(
            self.vault_root.clone(),
            self.document_view(content, None, window, cx),
            entity.clone(),
            self.sel_format,
            surface.link_presentations.clone(),
            identities,
            self.agent_document_in(surface, cx),
        )
        .table_actions(move |data, _, _| {
            // #368: only a table wider than the column offers it.
            let entity = entity.clone();
            let markdown = data.markdown.clone();
            h_flex().justify_end().when(data.overflows, move |d| {
                d.child(
                    Button::new("expand-table")
                        .small()
                        .icon(IconName::Maximize)
                        .label(format!("{} columns", data.headers.len()))
                        .ghost()
                        .debug_selector(|| "expand-table-badge".into())
                        .tooltip("Show the whole table")
                        .on_click(move |_, window, cx| {
                            let markdown = markdown.clone();
                            let _ = entity.update(cx, |this, cx| {
                                this.open_table_overlay(&markdown, window, cx)
                            });
                        }),
                )
            })
        })
    }

    /// The rendered note's builder temporaries stay out of the dispatch frame
    /// that every nested file/source draw passes through (#2825).
    #[inline(never)]
    fn render_note_column(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity().downgrade();
        let column_bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds::default()));
        let measured_column = column_bounds.clone();
        h_flex()
            .id("reader-scroll-surface")
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                // The TextView handles events in its own column. Only forward
                // the surrounding document margins, never double-scroll text.
                let body = this.body_bounds;
                let widths = this
                    .workspace_panels()
                    .widths(&this.panel_widths, f32::from(body.size.width));
                let outside_panels = event.position.x >= body.left() + px(widths.notes)
                    && event.position.x < body.right() - px(widths.backlinks);
                if outside_panels && !column_bounds.get().contains(&event.position) {
                    this.pane
                        .content
                        .read(cx)
                        .list_state()
                        .scroll_by(-event.delta.pixel_delta(px(20.)).y);
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .flex_1()
            .h_full()
            .min_w(px(0.))
            .overflow_hidden()
            .justify_center()
            .child(
                v_flex()
                    .id("reader-column")
                    .debug_selector(|| "reader-column".into())
                    .relative()
                    .child(
                        canvas(
                            move |bounds, _, _| measured_column.set(bounds),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .h_full()
                    .w_full()
                    .max_w(px(reader_ui_state::note_column_width(cx)))
                    .when_some(
                        self.render_properties_strip(&self.pane, cx),
                        |column, strip| column.child(strip),
                    )
                    .child({
                        let menu_entity = entity.clone();
                        // The vendored TextView has no selection menu of its own, so
                        // this container offers context actions for the selected text.
                        v_flex()
                            .id("reader-text")
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            // #1615: files and data dropped onto the rendered
                            // note go into Edit, before the block under the
                            // pointer.
                            .drag_over::<ExternalPaths>(|style, _, _, cx| {
                                style.bg(brand::palette(cx).selected.opacity(0.12))
                            })
                            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                                this.drop_on_reader(paths.into(), window, cx)
                            }))
                            .drag_over::<ExternalData>(|style, _, _, cx| {
                                style.bg(brand::palette(cx).selected.opacity(0.12))
                            })
                            .on_drop(cx.listener(|this, data: &ExternalData, window, cx| {
                                this.drop_on_reader(data.into(), window, cx)
                            }))
                            // The TextView drops link clicks while text is
                            // selected, so a right-click on a link would open
                            // nothing; open the link's menu here (#943).
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                    let Some(url) = this.hovered_link_with_selection(cx) else {
                                        return;
                                    };
                                    this.file_link_menu(&url, event.position, window, cx);
                                }),
                            )
                            .context_menu(move |menu, window, cx| {
                                reader_context_menu::menu(menu, &menu_entity, window, cx)
                            })
                            .children(self.render_landing_flash(cx))
                            .child(
                                self.note_view(&self.pane, window, cx)
                                    .selectable(true)
                                    .flex_1()
                                    .min_h_0(),
                            )
                            .when(
                                self.pane.loading_indicator_for
                                    == Some(self.pane.content.entity_id())
                                    && self.content_is_preparing(cx),
                                |view| {
                                    let muted = cx.theme().muted_foreground;
                                    view.child(
                                        h_flex()
                                            .id("reader-note-loading")
                                            .debug_selector(|| "reader-note-loading".into())
                                            .absolute()
                                            .top_0()
                                            .left_0()
                                            .items_center()
                                            .gap_2()
                                            .pl(note_gutter(window))
                                            .pr(px(READER_SIDE_PADDING))
                                            .pt(px(44.))
                                            .text_sm()
                                            .text_color(muted)
                                            .child(
                                                gpui_component::spinner::Spinner::new()
                                                    .xsmall()
                                                    .color(muted),
                                            )
                                            .child("Loading note…"),
                                    )
                                },
                            )
                    }),
            )
            .into_any_element()
    }

    pub(super) fn open_table_overlay(
        &mut self,
        markdown: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.entity().downgrade();
        let configured = reader_plugins(
            self.vault_root.clone(),
            TextView::new(&self.pane.content),
            entity,
            self.sel_format,
            self.pane.link_presentations.clone(),
            &self.pane.link_identities,
            false,
        );
        let markdown = markdown.to_owned();
        let sel_format = self.sel_format;
        let state = cx.new(|cx| {
            let mut state = TextViewState::markdown("", cx)
                .scrollable(true)
                .selectable(true)
                .selection_format(sel_format);
            configured.prepare_state(&mut state, cx);
            state.set_text(&markdown, cx);
            state
        });
        let focus = state.read(cx).focus_handle().clone();
        self.pane.table_overlay = Some(state);
        focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close_table_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pane.table_overlay = None;
        let focus = self.pane.content.read(cx).focus_handle().clone();
        focus.focus(window, cx);
        cx.notify();
    }

    /// #368: the table at window width over the document, which stays where
    /// it was. Columns take their natural width, long cells wrap, and the
    /// table scrolls sideways only when it still does not fit.
    fn render_table_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.pane.table_overlay.clone()?;
        let mut style = reader_text_zoom::document_style(cx);
        style.heading_base_font_size = px(reader_ui_state::font_size(cx));
        let entity = cx.entity().downgrade();
        let close_reader = entity.clone();
        let body = reader_plugins(
            self.vault_root.clone(),
            TextView::new(&state)
                .font_family(reader_fonts::note(cx))
                .scrollable(true)
                .selectable(true)
                .selection_format(self.sel_format)
                .style(style)
                .text_size(px(reader_ui_state::font_size(cx)))
                .inline_code_style(reader_text_zoom::inline_code_style(cx))
                .px(px(24.))
                .py(px(16.))
                .size_full(),
            entity,
            self.sel_format,
            self.pane.link_presentations.clone(),
            &self.pane.link_identities,
            false,
        )
        .into_any_element();
        Some(
            okilum_shell_kit::reader_window_chrome::render_table_overlay_shell(
                reader_shortcuts::hint("Close", &Dismiss, cx),
                body,
                Rc::new(move |window, cx| {
                    let _ =
                        close_reader.update(cx, |this, cx| this.close_table_overlay(window, cx));
                }),
                cx,
            ),
        )
    }

    /// Advance the opt-in timing probe after a painted frame (#653).
    fn drive_perf_probe(
        &mut self,
        document_ready: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.perf_probe.is_none() {
            return;
        }
        let elapsed_ms = reader_diagnostics::trace(cx).map_or(0., |trace| trace.elapsed_ms());
        let list = self.pane.content.read(cx).list_state().clone();
        let blocks = if document_ready { list.item_count() } else { 0 };
        let top = list.logical_scroll_top().item_ix;
        let targets: Vec<usize> = self
            .visible_outline()
            .iter()
            .map(|heading| heading.target.block)
            .collect();
        let content = self.pane.content.clone();
        let reader = cx.entity().downgrade();
        let Some(probe) = self.perf_probe.as_mut() else {
            return;
        };
        match probe.painted(blocks, top, &targets, elapsed_ms) {
            reader_perf_probe::Step::Idle => {}
            reader_perf_probe::Step::ScrollBy(distance) => window.on_next_frame(move |_, cx| {
                // As a wheel event does: move the list, notify its view.
                list.scroll_by(distance);
                content.update(cx, |_, cx| cx.notify());
                let _ = reader.update(cx, |_, cx| cx.notify());
            }),
            reader_perf_probe::Step::Jump(row) => window.on_next_frame(move |window, cx| {
                // As a click on the «On this page» row does.
                let _ = reader.update(cx, |this, cx| {
                    if let Some(heading) = this.visible_outline().get(row).cloned() {
                        this.open_outline_heading(heading, window, cx);
                    }
                    cx.notify();
                });
            }),
            reader_perf_probe::Step::StartTimed => {
                // Input on a wall-clock schedule, independent of paint (#3154):
                // the probe only counts the frames these steps cause.
                cx.spawn(async move |reader, cx| {
                    let interval = Duration::from_millis(reader_perf_probe::TIMED_INTERVAL_MS);
                    for _ in 0..reader_perf_probe::TIMED_STEPS {
                        cx.background_executor().timer(interval).await;
                        let scrolled = reader.update(cx, |_, cx| {
                            list.scroll_by(reader_perf_probe::STEP);
                            content.update(cx, |_, cx| cx.notify());
                            cx.notify();
                        });
                        if scrolled.is_err() {
                            return;
                        }
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(reader_perf_probe::TIMED_SETTLE_MS))
                        .await;
                    let _ = reader.update(cx, |this, cx| {
                        if let Some(probe) = this.perf_probe.as_mut() {
                            probe.finish_timed();
                        }
                        this.finish_perf_probe(targets.len(), cx);
                    });
                })
                .detach();
            }
        }
    }

    /// Write the probe's report and quit.
    fn finish_perf_probe(&mut self, outline_rows: usize, cx: &mut Context<Self>) {
        // What the run was drawn with, so a theme A/B can check it (#3156).
        let theme = serde_json::json!({
            "key": brand::theme_id(cx).key(),
            "dark": Theme::global(cx).is_dark(),
            "syntax": Theme::global(cx).highlight_theme.name,
        });
        if let Some(probe) = self.perf_probe.as_ref() {
            if let Err(error) = probe.write_report(outline_rows, theme) {
                diagnostic_error!("{}: {error}", reader_perf_probe::ENV);
            }
        }
        cx.quit();
    }
}

impl Render for Reader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pane.editing.is_some() {
            reader_editor::SOURCE_READER_RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(all(target_os = "linux", feature = "project-ui-harness"))]
        let _work = project::performance::Work::start(30);
        #[cfg(target_os = "linux")]
        {
            let _ = self.layout_signal.read(cx);
            if self.resizing_panel.is_some() && self.panel_capture.get() != window.captured_hitbox()
            {
                self.resizing_panel = None;
            }
            if self.resizing_panel.is_none() {
                self.release_panel_pointer(window);
            }
        }
        if let Some(probe) = &mut self.perf_probe {
            probe.render_started();
        }
        let _render_timing =
            platform::text_diagnostics::time(platform::text_diagnostics::Work::UiRender);
        platform::shaped_line_cache::ShapedLineCache::note_scale_factor(window, cx);
        self.sync_notice_toast(window, cx);
        // Kit 1.0.0 Root renders sheet, dialog and notification layers itself.
        let sheet_layer: Option<AnyElement> = None;
        let dialog_layer: Option<AnyElement> = None;
        let notification_layer: Option<AnyElement> = None;
        let sync_started = std::time::Instant::now();
        let sync_timing =
            platform::text_diagnostics::time(platform::text_diagnostics::Work::ReaderUiSync);
        if self
            .tree
            .set_note_titles(reader_ui_state::tree_note_titles(cx))
        {
            self.tree_sticky.clear();
            self.tree_earlier_roots.clear();
            self.tree_revealed.clear();
        }
        self.prepare_tree_follow(cx);
        self.sync_tree();
        self.schedule_tree_follow(cx);
        self.sync_sidebar(cx);
        self.ensure_now_feed(cx);
        self.ensure_now_waiting(window, cx);
        self.sync_agent_document(cx);
        self.sync_reader_spellcheck(cx);
        let restore_tree_focus = self.restore_ui_tree();
        self.restore_ui_source(window, cx);
        self.restore_workspace_mode(window, cx);
        self.restore_ui_split(window, cx);
        self.sync_dock_panel_auto_hide(window, cx);
        if restore_tree_focus
            && self.project_navigation.active.is_none()
            && self.panels.visible(
                reader_layout::Panel::Notes,
                window.viewport_size().width.into(),
            )
        {
            self.tree_focus.focus(window, cx);
        }
        self.ui_state.tree_focused = self.tree_focus.is_focused(window);
        self.record_ui_state(window.is_window_active(), cx);
        {
            let _timing =
                platform::text_diagnostics::time(platform::text_diagnostics::Work::BacklinkTitles);
            self.sync_backlink_titles();
        }
        self.sync_outline_section(cx);
        drop(sync_timing);
        let diagnostics = self
            .loading
            .as_ref()
            .and_then(|load| load.opts.diagnostics.clone());
        let document_ready = self.document_ready();
        let inventory_ready = self.vault.inventory_scanned;
        let note_count = self.vault.notes.len();
        if let Some(trace) = &diagnostics {
            trace.once(if inventory_ready { "inventory_ui_sync" } else { "bootstrap_ui_sync" }, serde_json::json!({ "duration_ms": sync_started.elapsed().as_secs_f64() * 1000., "notes": note_count }));
        }
        let available = if self.body_bounds.size.width > px(0.) {
            f32::from(
                (self.body_bounds.size.width + window.viewport_size().width
                    - self.body_viewport_width)
                    .max(px(0.)),
            )
        } else {
            f32::from(window.viewport_size().width)
        };
        let overlay = reader_layout::overlay(available);
        self.panels
            .viewport_changed(f32::from(self.body_bounds.size.width), available);
        let workspace_panels = self.workspace_panels();
        let panel_widths = workspace_panels.widths(&self.panel_widths, available);
        #[cfg(native_manager)]
        if let Some(project) = &self.project {
            let visible = self.project_open
                && self.project_navigation.active.is_some()
                && workspace_panels.visible(reader_layout::Panel::Backlinks, available);
            project.update(cx, |project, cx| {
                project.manager_surface_visible(visible, cx)
            });
        }
        let frame = RenderFrame {
            sheet_layer: sheet_layer.map(IntoElement::into_any_element),
            dialog_layer: dialog_layer.map(IntoElement::into_any_element),
            notification_layer: notification_layer.map(IntoElement::into_any_element),
            diagnostics,
            document_ready,
            inventory_ready,
            note_count,
            available,
            overlay,
            workspace_panels,
            panel_widths,
        };
        // The nested document draw starts from this small frame. The window
        // composition below has its own frame and receives the finished
        // element, so its builder temporaries are not reserved underneath
        // every nested file/source render on the native main stack (#2825).
        let center = self.render_project_center(window, cx);
        let header = self.render_window_header(frame.available, window, cx);
        self.compose_reader_window(frame, center, header, window, cx)
    }
}

/// Values computed before the document center is built, consumed by the
/// window composition in the same draw.
struct RenderFrame {
    sheet_layer: Option<AnyElement>,
    dialog_layer: Option<AnyElement>,
    notification_layer: Option<AnyElement>,
    diagnostics: Option<reader_diagnostics::Trace>,
    document_ready: bool,
    inventory_ready: bool,
    note_count: usize,
    available: f32,
    overlay: bool,
    workspace_panels: reader_layout::Panels,
    panel_widths: reader_layout::Widths,
}

impl Reader {
    #[inline(never)]
    fn render_window_header(
        &self,
        available: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(target_os = "linux")]
        if self.project_manager_header_cache(available)
            || (self.pane.editing.is_some() && reader_side_panel::cache_panels())
        {
            let viewport_width = f32::from(window.viewport_size().width);
            let scale_factor = window.scale_factor();
            let theme_mode = cx.theme().mode;
            self.header_cache.update(cx, |header, cx| {
                header.sync(available, viewport_width, scale_factor, theme_mode, cx)
            });
            return self
                .header_cache
                .clone()
                .cached(
                    gpui::StyleRefinement::default()
                        .w_full()
                        .h(px(READER_HEADER_HEIGHT))
                        .flex_shrink_0(),
                )
                .into_any_element();
        }
        self.render_header(available, window, cx)
    }

    /// The document column and its overlays, in their own frame (#2825).
    #[inline(never)]
    fn render_document_column(
        &self,
        center: AnyElement,
        overlay: bool,
        panel_widths: &reader_layout::Widths,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_logs_link_offer = self.show_logs_link_offer(cx);
        v_flex()
            .id("reader-document")
            .map(|view| reader_text_zoom::document(view, cx))
            .debug_selector(|| "reader-document".into())
            .ml(px(if overlay { 0. } else { panel_widths.notes }))
            .mr(px(if overlay { 0. } else { panel_widths.backlinks }))
            .flex_1()
            .h_full()
            .min_w(px(0.))
            .overflow_hidden()
            .relative()
            .children(self.render_logs_link_offer(cx))
            .child(
                div()
                    .w_full()
                    .when(!has_logs_link_offer, |view| view.h_full())
                    // Reveal only a positioned document. Source needs one
                    // layout; a prepared reader is positioned before layout.
                    .when(self.restoring_source() || self.restoring_reader(), |view| {
                        view.opacity(0.)
                    })
                    .when(
                        has_logs_link_offer
                            || (self.agent_document.is_some()
                                && !self.project_navigation.dashboard_visible),
                        |view| view.flex_1().min_h_0(),
                    )
                    .child(center),
            )
            .children(self.render_agent_document(cx))
            .when(
                self.project_open || self.project_navigation.active.is_some(),
                |view| view.children(self.render_agents_rules_offer(cx)),
            )
            .when(self.pane.find_open, |s| s.child(self.render_find_bar(cx)))
            .children(reader_text_zoom::hud(self, cx))
            .into_any_element()
    }

    #[inline(never)]
    fn compose_reader_window(
        &mut self,
        frame: RenderFrame,
        center: AnyElement,
        window_header: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RenderFrame {
            sheet_layer,
            dialog_layer,
            notification_layer,
            diagnostics,
            document_ready,
            inventory_ready,
            note_count,
            available,
            overlay,
            workspace_panels,
            panel_widths,
        } = frame;
        let bounds_view = cx.entity().downgrade();
        let dock_tab_bounds = self.dock_tab_bounds.clone();
        let right_auto_hide_panel = {
            let selected = self.dock_context().selected(&self.panels);
            reader_ui_state::panel_auto_hide(selected, cx).then_some(selected)
        };
        let docked_widths = workspace_panels.docked_widths(&self.panel_widths, available);
        let main = self.render_document_column(center, overlay, &docked_widths, cx);
        let mut panel_bodies =
            [reader_layout::Panel::Notes, reader_layout::Panel::Backlinks].map(|panel| {
                workspace_panels.visible(panel, available).then(|| {
                    if panel == reader_layout::Panel::Backlinks
                        && self.project_navigation.active.is_some()
                    {
                        self.render_manager_panel(cx)
                    } else {
                        self.side_panel(panel == reader_layout::Panel::Notes, window, cx)
                    }
                })
            });
        // A mounted native conversation supplies its own identity/status/actions.
        // Do not stack the Reader's generic Manager title above that header.
        let manager_headerless = self.project_navigation.active.is_some()
            && ((self.project_open && self.project.is_some()) || self.has_t3_dashboard_manager());
        let panels: Vec<_> = [reader_layout::Panel::Notes, reader_layout::Panel::Backlinks]
            .into_iter()
            .filter(|panel| workspace_panels.visible(*panel, available))
            .map(|panel| {
                let left = panel == reader_layout::Panel::Notes;
                let resize_view = cx.entity().downgrade();
                let contextual_header = self.project_navigation.active.is_some()
                    || self.visible_right_dock_panel() == reader_layout::DockPanelId::NoteHistory;
                let header = (left || (!manager_headerless && contextual_header))
                    .then(|| self.render_panel_header(panel, panel_widths.get(panel), window, cx));
                let floating = workspace_panels.is_floating(panel, available);
                v_flex()
                    .id(if left {
                        "reader-notes-panel"
                    } else {
                        "reader-backlinks-panel"
                    })
                    .debug_selector(move || {
                        if left {
                            "reader-notes-panel".into()
                        } else {
                            "reader-backlinks-panel".into()
                        }
                    })
                    // Overlay panel clicks must not reach the dismiss backdrop.
                    .occlude()
                    .w(px(panel_widths.get(panel)))
                    .absolute()
                    .top_0()
                    .h_full()
                    .when(left, |p| p.left_0().border_r_1())
                    .when(!left, |p| p.right_0().border_l_1())
                    .bg(if left {
                        brand::palette(cx).sidebar
                    } else {
                        cx.theme().background
                    })
                    .border_color(brand::palette(cx).border_subtle)
                    .when(floating, |p| p.shadow_lg())
                    .children(header)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .children(panel_bodies[usize::from(!left)].take()),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            .w(px(0.))
                            .debug_selector(move || {
                                if left {
                                    "reader-notes-splitter-anchor".into()
                                } else {
                                    "reader-backlinks-splitter-anchor".into()
                                }
                            })
                            .when(left, |handle| handle.right_0())
                            .when(!left, |handle| handle.left_0())
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    |bounds, _, window, cx| {
                                        gpui_base::TextSelection::preserve_on_pointer_down(
                                            bounds, window, cx,
                                        );
                                    },
                                )
                                .absolute()
                                .left(px(-4.))
                                .w(px(8.))
                                .h_full(),
                            )
                            .child({
                                let id = if left {
                                    "reader-notes-resize"
                                } else {
                                    "reader-backlinks-resize"
                                };
                                #[cfg(target_os = "linux")]
                                let handle = reader_panel_resize::handle(
                                    id,
                                    self.resizing_panel == Some(panel),
                                    self.panel_capture.clone(),
                                    move |_, _, cx| {
                                        let _ = resize_view.update(cx, |this, cx| {
                                            this.resizing_panel = Some(panel);
                                            cx.notify();
                                        });
                                    },
                                );
                                #[cfg(not(target_os = "linux"))]
                                let handle = gpui_base::resize_handle(id, Axis::Horizontal)
                                    .on_drag(ReaderPanelDrag, move |drag, _, _, cx| {
                                        let _ = resize_view.update(cx, |this, cx| {
                                            this.resizing_panel = Some(panel);
                                            cx.notify();
                                        });
                                        cx.new(|_| drag.clone())
                                    });
                                handle
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .relative()
            .key_context(
                if self.file_editor_active() && !self.quick_open.open && !self.shortcut_sheet.open {
                    "Reader ReaderCode ReaderFileEdit"
                } else if self.pane.editing.is_none()
                    && !self.quick_open.open
                    && !self.shortcut_sheet.open
                    && self.project_navigation.section == reader_project_navigation::Section::Reader
                    && self
                        .pane
                        .file_preview
                        .as_ref()
                        .is_some_and(|preview| preview.code.is_some())
                {
                    "Reader ReaderCode"
                } else if self
                    .active_timeline()
                    .is_some_and(|t| t.selected.is_some() || self.pane.editing.is_none())
                    && !self.quick_open.open
                    && !self.shortcut_sheet.open
                {
                    if self.read_copy_available() {
                        "Reader ReaderHistory ReaderRead"
                    } else {
                        "Reader ReaderHistory"
                    }
                } else if self.read_copy_available() {
                    "Reader ReaderRead"
                } else {
                    READER_CONTEXT
                },
            )
            .track_focus(&self.focus_handle)
            .child(okilum_shell_kit::reader_actions::mouse_history::<
                reader_log::InvestigationBack,
            >())
            .map(|view| self.code_action_listeners(view, cx))
            .on_action(
                cx.listener(|this, _: &reader_read_menu::CopyAsMarkdown, window, cx| {
                    this.copy_read_markdown(window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &reader_read_menu::CopyWithFormatting, window, cx| {
                    this.copy_read_formatted(window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &reader_read_menu::CopyAsJira, window, cx| {
                    this.copy_as_jira(window, cx)
                }),
            )
            .on_action(|action: &reader_read_menu::SearchTheWeb, _, cx| cx.open_url(&action.url))
            .on_action(
                cx.listener(|this, _: &reader_agent_context::CopyForAgent, window, cx| {
                    this.copy_for_agent(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &reader_block_link::CopyLinkToBlock, window, cx| {
                    this.copy_link_to_block(None, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &reader_note_share::ShareNote, window, cx| {
                    this.share_note(window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &reader_agent_edit_queue::QueueAgentEdit, window, cx| {
                    this.begin_queue_agent_edit(window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &reader_agent_edit_queue::SendAgentEditBatch, window, cx| {
                    this.send_agent_edit_batch(window, cx)
                },
            ))
            .map(|view| reader_text_zoom::reader(view, cx))
            .on_action(cx.listener(
                |reader, action: &reader_image_actions::ImageCommand, window, cx| {
                    reader.image_command(action, window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &reader_reminder::CopyLinkToLine, window, cx| {
                    this.copy_link_to_line(window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, action: &reader_reminder::RemindOnSelection, window, cx| {
                    #[cfg(any(unix, windows))]
                    this.remind_on_editor_selection(action, window, cx);
                    #[cfg(not(any(unix, windows)))]
                    let _ = (this, action, window, cx);
                },
            ))
            .on_action(cx.listener(
                |this, action: &crate::reader_editor::ApplySpellingCorrection, window, cx| {
                    this.apply_spelling_correction(action, window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, action: &crate::reader_editor::IgnoreSpellingMatch, _, cx| {
                    this.ignore_spelling_match(action, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::reader_editor::ShowSpellingCorrections, window, cx| {
                    this.show_spelling_corrections(window, cx)
                },
            ))
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| {
                this.open_quick_open(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SwitchWindowMode, window, cx| {
                this.switch_window_mode(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FullTextSearch, window, cx| {
                this.open_quick_open(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleShortcutSheet, window, cx| {
                this.toggle_shortcut_sheet(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &RecentOlder, window, cx| this.cycle_recent(1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &RecentNewer, window, cx| this.cycle_recent(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &PaletteNext, _, cx| this.move_quick_open(1, cx)))
            .on_action(cx.listener(|this, _: &PalettePrevious, _, cx| this.move_quick_open(-1, cx)))
            .on_action(cx.listener(|this, _: &NewNote, window, cx| this.new_note(None, window, cx)))
            .on_action(
                cx.listener(|this, _: &NewFolder, window, cx| this.new_folder(None, window, cx)),
            )
            .on_action(cx.listener(|this, _: &RenameNote, window, cx| this.rename_note(window, cx)))
            .map(|view| {
                #[cfg(any(unix, windows))]
                let view = view.on_action(cx.listener(
                    |this, _: &reader_move_picker::MoveToFolder, window, cx| {
                        if this.tree_focus.contains_focused(window, cx)
                            && this.tree.selected_paths().len() > 1
                        {
                            this.open_batch_dialog(reader_batch::Kind::Move, window, cx);
                        } else {
                            this.choose_move_folder(
                                this.selected_file().to_owned(),
                                None,
                                window,
                                cx,
                            );
                        }
                    },
                ));
                view
            })
            .when(cfg!(any(unix, windows)), |view| {
                #[cfg(any(unix, windows))]
                let view = view.on_action(cx.listener(|this, _: &RenameTreeNote, window, cx| {
                    this.rename_tree_note(window, cx)
                }));
                view
            })
            .on_action(cx.listener(|this, _: &HistoryVersionNext, window, cx| {
                this.step_timeline(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &HistoryVersionPrevious, window, cx| {
                this.step_timeline(false, window, cx)
            }))
            .when(cfg!(any(unix, windows)), |view| {
                #[cfg(any(unix, windows))]
                let view = view.on_action(
                    cx.listener(|this, _: &DeleteNote, window, cx| this.delete_note(window, cx)),
                );
                view
            })
            .on_action(cx.listener(|this, _: &NoteSourceHistory, window, cx| {
                this.source_history(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RecoverUnsavedNotes, window, cx| {
                this.source_history(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RecoverLinkMoves, window, cx| {
                this.recover_link_moves(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleSource, window, cx| this.toggle_source(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleSoftWrap, window, cx| {
                this.toggle_code_soft_wrap(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleTask, window, cx| {
                    this.toggle_task_at_caret(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &OpenLivePreview, window, cx| {
                this.open_live_preview(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SaveSource, window, cx| {
                // An untitled draft has no place yet: Save asks for one (#1528).
                if this.current_draft().is_some() {
                    this.save_draft_as(window, cx);
                } else {
                    this.request_source_save(cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &NewUntitled, window, cx| this.new_untitled(window, cx)),
            )
            .on_action(cx.listener(
                |this, _: &reader_untitled::types::NewDraftOfType, window, cx| {
                    this.choose_new_draft_type(window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &reader_untitled::types::ChangeDraftType, window, cx| {
                    this.choose_draft_type(window, cx)
                },
            ))
            .on_action(cx.listener(|this, _: &ShowRecentFiles, window, cx| {
                this.toggle_recent_gallery(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &reader_editor::FormatCode, window, cx| {
                    this.run_format_code(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &reader_editor::ValidateCode, window, cx| {
                    this.run_validate_code(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &reader_editor::RepairCode, window, cx| {
                    this.repair_code_entry(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &RevealFile, window, cx| {
                this.file_action(reader_files::FileAction::Reveal, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyVaultPath, window, cx| {
                this.file_action(reader_files::FileAction::Relative, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyFileContent, window, cx| {
                this.copy_file_content(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyFilePath, window, cx| {
                this.file_action(reader_files::FileAction::Absolute, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyFileWikilink, window, cx| {
                this.file_action(reader_files::FileAction::Wiki, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &project_terminal::OpenInTerminal, window, cx| {
                    this.file_action(reader_files::FileAction::Terminal, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &OpenFileDefault, window, cx| {
                this.file_action(reader_files::FileAction::Open, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &open_in::OpenInDefaultEditor, window, cx| {
                    this.open_in_default_editor(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &QuickLookFile, window, cx| {
                this.file_action(reader_files::FileAction::QuickLook, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CanvasFit, window, cx| {
                this.invoke_viewer_action("canvas-fit", window, cx)
            }))
            .on_action(cx.listener(|this, _: &CanvasZoomIn, window, cx| {
                this.invoke_viewer_action("canvas-plus", window, cx)
            }))
            .on_action(cx.listener(|this, _: &CanvasZoomOut, window, cx| {
                this.invoke_viewer_action("canvas-minus", window, cx)
            }))
            .on_action(cx.listener(|this, _: &ArchiveExtractSelected, window, cx| {
                this.invoke_viewer_action("archive-extract-selected", window, cx)
            }))
            .on_action(cx.listener(|this, _: &ArchiveExtractAll, window, cx| {
                this.invoke_viewer_action("archive-extract-all", window, cx)
            }))
            .on_action(cx.listener(|this, _: &ExpandDrawing, window, cx| {
                this.invoke_viewer_action("drawing-expand", window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenDrawingExternally, window, cx| {
                this.invoke_viewer_action("drawing-edit", window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowDrawingDetails, window, cx| {
                this.invoke_viewer_action("drawing-diagnostic-details", window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyDrawingDetails, window, cx| {
                this.invoke_viewer_action("drawing-copy-details", window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyViewerImage, window, cx| {
                this.copy_preview_image(window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindInNote, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &ReaderScrollDown, window, cx| {
                this.scroll_reader_key(1., false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReaderScrollUp, window, cx| {
                this.scroll_reader_key(-1., false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReaderPageDown, window, cx| {
                this.scroll_reader_key(1., true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReaderPageUp, window, cx| {
                this.scroll_reader_key(-1., true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.find_step(1, cx)))
            .on_action(cx.listener(|this, _: &FindPrev, _, cx| this.find_step(-1, cx)))
            .on_action(cx.listener(|this, _: &UndoTrash, window, cx| {
                if this.tree_focus.contains_focused(window, cx) && this.creation_undo.is_some() {
                    this.undo_creation(None, window, cx);
                } else {
                    #[cfg(any(unix, windows))]
                    this.undo_last_trash(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RedoTrash, window, cx| {
                #[cfg(any(unix, windows))]
                this.redo_last_trash(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(
                cx.listener(|this, _: &TreePreview, window, cx| {
                    this.toggle_tree_preview(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &TreeDown, w, cx| this.tree_key(TreeKey::Down, w, cx)))
            .on_action(cx.listener(|this, _: &TreeUp, w, cx| this.tree_key(TreeKey::Up, w, cx)))
            .on_action(
                cx.listener(|this, _: &TreeRight, w, cx| this.tree_key(TreeKey::Right, w, cx)),
            )
            .on_action(cx.listener(|this, _: &TreeLeft, w, cx| this.tree_key(TreeKey::Left, w, cx)))
            .on_action(cx.listener(|this, _: &TreeOpen, w, cx| this.tree_key(TreeKey::Open, w, cx)))
            .on_action(cx.listener(|this, _: &TreeReturn, w, cx| this.tree_return(w, cx)))
            .on_action(cx.listener(|this, _: &TreeExpandSubtree, w, cx| {
                this.tree_key(TreeKey::ExpandSubtree, w, cx)
            }))
            .on_action(cx.listener(|this, _: &TreeCollapseSubtree, w, cx| {
                this.tree_key(TreeKey::CollapseSubtree, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleLeftMode, window, cx| {
                    this.toggle_left_mode(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &CollapseFolders, _, cx| this.collapse_folders(cx)))
            .on_action(
                cx.listener(|this, _: &FocusCurrentFolder, w, cx| this.focus_current_folder(w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleHiddenFiles, _, cx| this.toggle_hidden_files(cx)),
            )
            .on_action(cx.listener(|this, _: &NewFromTemplate, window, cx| {
                #[cfg(any(unix, windows))]
                this.new_from_template(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenDailyNote, window, cx| {
                #[cfg(any(unix, windows))]
                this.open_daily_note(window, cx);
                #[cfg(not(any(unix, windows)))]
                let _ = (this, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &reader_vaults::RevealVault, window, cx| {
                    reader_files::reveal(&this.vault_root, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &reader_vaults::ShowVaultSettings, _, cx| {
                    if !this.single_file {
                        reader_settings::show_vault(Some(cx.entity().downgrade()), cx);
                    }
                }),
            )
            .on_action(
                cx.listener(|this, _: &reader_vaults::ShowAllVaults, window, cx| {
                    reader_vaults::show_all(this, window, cx);
                }),
            )
            .on_action(cx.listener(|_, _: &reader_settings::OpenSettings, _, cx| {
                reader_settings::show(Some(cx.entity().downgrade()), cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(
                |this, _: &reader_service_storage::OpenServiceStorage, window, cx| {
                    this.open_service_storage(window, cx);
                    cx.stop_propagation();
                },
            ))
            .on_action(
                cx.listener(|this, _: &project_terminal::OpenTerminal, window, cx| {
                    this.open_project_terminal(window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleProject, window, cx| {
                if this.project_navigation.active.is_some() {
                    this.leave_vault_project(window, cx);
                } else {
                    this.show_app_section(reader_project_navigation::Section::Projects, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenVaultDashboard, window, cx| {
                this.open_vault_dashboard(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleNotes, window, cx| {
                this.toggle_panel(reader_layout::Panel::Notes, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleSplit, window, cx| this.toggle_split(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FocusOtherPane, window, cx| {
                    this.focus_other_pane(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &FocusLeftPane, window, cx| {
                this.focus_pane_side(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusRightPane, window, cx| {
                this.focus_pane_side(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBacklinks, window, cx| {
                this.toggle_panel(reader_layout::Panel::Backlinks, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &MaximizeNote, window, cx| this.maximize_note(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CloseNote, window, cx| this.close_note(window, cx)))
            .on_action(
                cx.listener(|this, _: &HistoryBack, window, cx| this.history_move(-1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &HistoryForward, window, cx| {
                    this.history_move(1, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ListNext, window, cx| this.list_move(1, window, cx)))
            .on_action(cx.listener(|this, _: &ListPrev, window, cx| this.list_move(-1, window, cx)))
            .on_action(cx.listener(|this, _: &ScrollTop, _, cx| {
                let visible = this.visible_markdown();
                if this.pane.navigation.pending_landing.is_some() {
                    this.cancel_pending_landing();
                }
                visible.read(cx).list_state().scroll_to_reveal_item(0);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ScrollBottom, _, cx| {
                let visible = this.visible_markdown();
                if this.pane.navigation.pending_landing.is_some() {
                    this.cancel_pending_landing();
                }
                visible.read(cx).list_state().scroll_to_end();
                cx.notify();
            }))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(reader_view_query::watch_scrolling(cx))
            .map(|view| {
                let header = window_header;
                let view = if self.embedded_in_workspace {
                    // Workspace owns the window title bar; this is a plain row.
                    view.child(
                        div()
                            .w_full()
                            .flex_none()
                            .border_b_1()
                            .border_color(brand::palette(cx).border_subtle)
                            .child(header),
                    )
                } else {
                    // The vault colour tints the whole bar (#1050), fading when
                    // the window is not focused.
                    let tint = reader_ui_state::title_tint(&self.vault_root, cx).map(|color| {
                        color.title_tint(
                            brand::palette(cx).surface,
                            cx.theme().is_dark(),
                            window.is_window_active(),
                        )
                    });
                    // GNOME draws our own close button; it closes like the
                    // platform request, never by bare removal (#2805).
                    let close_target = cx.entity().downgrade();
                    view.child(
                        TitleBar::new()
                            .on_close_window(move |_, window, cx| {
                                if reader_open::request_reader_close(
                                    &close_target,
                                    "title bar close button",
                                    window,
                                    cx,
                                ) {
                                    window.remove_window();
                                }
                            })
                            .h(px(READER_HEADER_HEIGHT))
                            .when_some(tint, |bar, tint| bar.bg(tint))
                            // Traffic lights are hidden in full screen; drop
                            // the space the toolkit reserves for them (#365).
                            .when(window.is_fullscreen(), |bar| bar.pl(px(10.)))
                            .child(header),
                    )
                };
                let accent =
                    reader_ui_state::vault_color(&self.vault_root, cx).map(|color| color.color(cx));
                view.when_some(accent, |view, color| {
                    // Drawn over the top edge, so the layout never moves (#774).
                    view.child(
                        div()
                            .debug_selector(|| "vault-accent-line".into())
                            .absolute()
                            .top_0()
                            .left_0()
                            .w_full()
                            .h(px(VAULT_ACCENT_LINE))
                            .bg(color),
                    )
                })
            })
            .children({
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                {
                    Some(reader_settings_sync::presentation::approval_banner(cx))
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
                {
                    None::<AnyElement>
                }
            })
            .child(
                h_flex()
                    .id("reader-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    // Keep this child and its TextView entity mounted across panel/width changes.
                    .child(main)
                    .when(
                        overlay && (panel_widths.notes > 0. || panel_widths.backlinks > 0.),
                        |body| {
                            body.child(
                                div()
                                    .id("reader-panel-backdrop")
                                    .debug_selector(|| "reader-panel-backdrop".into())
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            let panel = this.panels.dismiss_target(f32::from(
                                                this.body_bounds.size.width,
                                            ));
                                            this.close_panel(panel, window, cx);
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .on_scroll(|_, _, cx| cx.stop_propagation()),
                            )
                        },
                    )
                    .children(panels)
                    .children(self.render_table_overlay(cx))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, cx| {
                                if let Some(trace) = &diagnostics {
                                    trace.once("reader_first_paint", serde_json::json!({}));
                                    if document_ready {
                                        trace.once(
                                            "document_first_paint",
                                            serde_json::json!({ "notes": note_count }),
                                        );
                                    }
                                    if document_ready && inventory_ready {
                                        trace.once(
                                            "inventory_first_paint",
                                            serde_json::json!({ "notes": note_count }),
                                        );
                                    }
                                }
                                let view = bounds_view.clone();
                                let _ = view.update(cx, |this, cx| {
                                    this.body_viewport_width = window.viewport_size().width;
                                    if this.body_bounds != bounds {
                                        this.resizing_panel = None;
                                        this.body_bounds = bounds;
                                        if !this.panels.visible(
                                            reader_layout::Panel::Notes,
                                            f32::from(bounds.size.width),
                                        ) && this.sidebar_search_focus.is_focused(window)
                                        {
                                            this.focus_document(window, cx);
                                        }
                                        cx.defer_in(window, |_, window, cx| {
                                            cx.notify();
                                            window.refresh();
                                        });
                                    }
                                    if this.perf_probe.is_some() {
                                        this.drive_perf_probe(document_ready, window, cx);
                                    }
                                    this.document_painted |= document_ready;
                                });
                                let dock_config =
                                    okilum_shell_kit::reader_chrome::DockPointerConfig {
                                        body_bounds: bounds,
                                        left_width: panel_widths.notes,
                                        right_width: panel_widths.backlinks,
                                        left_auto_hide: workspace_panels.auto_hide_left,
                                        right_auto_hide_panel,
                                        revealed_left: workspace_panels
                                            .revealed(reader_layout::DockEdge::Left),
                                        revealed_right: workspace_panels
                                            .revealed(reader_layout::DockEdge::Right),
                                        tab_bounds: dock_tab_bounds.clone(),
                                    };
                                let reveal_view = view.clone();
                                let collapse_view = view.clone();
                                okilum_shell_kit::reader_chrome::track_dock_pointer(
                                    dock_config,
                                    window,
                                    move |panel, window, cx| {
                                        let _ = reveal_view.update(cx, |this, cx| {
                                            this.hover_reveal_dock_panel(panel, window, cx);
                                        });
                                    },
                                    move |edge, window, cx| {
                                        let _ = collapse_view.update(cx, |this, cx| {
                                            this.collapse_dock_reveal(edge, window, cx);
                                        });
                                    },
                                );
                                let drag_view = view.clone();
                                window.on_mouse_event(
                                    move |event: &MouseMoveEvent, phase, window, cx| {
                                        #[cfg(not(target_os = "linux"))]
                                        let _ = window;
                                        if !phase.bubble() {
                                            return;
                                        }
                                        let _ = drag_view.update(cx, |this, cx| {
                                            let Some(panel) = this.resizing_panel else {
                                                return;
                                            };
                                            #[cfg(target_os = "linux")]
                                            let dragging =
                                                event.pressed_button == Some(MouseButton::Left);
                                            #[cfg(not(target_os = "linux"))]
                                            let dragging = event.dragging() && cx.has_active_drag();
                                            if !dragging
                                                || !this.panels.visible(
                                                    panel,
                                                    f32::from(this.body_bounds.size.width),
                                                )
                                            {
                                                this.resizing_panel = None;
                                                #[cfg(target_os = "linux")]
                                                {
                                                    this.release_panel_pointer(window);
                                                    cx.notify();
                                                }
                                                return;
                                            }
                                            let requested = if panel == reader_layout::Panel::Notes
                                            {
                                                event.position.x - this.body_bounds.left()
                                            } else {
                                                this.body_bounds.right() - event.position.x
                                            };
                                            let width = this.workspace_panels().resize_width(
                                                panel,
                                                f32::from(requested),
                                                &this.panel_widths,
                                                f32::from(this.body_bounds.size.width),
                                            );
                                            this.set_panel_width(panel, width);
                                            #[cfg(target_os = "linux")]
                                            if this.project_manager_header_cache(f32::from(
                                                this.body_bounds.size.width,
                                            )) {
                                                // Geometry changed; Reader source observers and
                                                // the fixed header have no new presentation data.
                                                this.layout_signal.update(cx, |_, cx| cx.notify());
                                            } else {
                                                cx.notify();
                                            }
                                            #[cfg(not(target_os = "linux"))]
                                            cx.notify();
                                        });
                                    },
                                );
                                #[cfg(target_os = "linux")]
                                {
                                    let exit_view = view.clone();
                                    window.on_mouse_event(
                                        move |_: &gpui::MouseExitEvent, phase, window, cx| {
                                            if phase.capture() {
                                                let _ = exit_view.update(cx, |this, cx| {
                                                    if this.resizing_panel.take().is_some() {
                                                        this.release_panel_pointer(window);
                                                        cx.notify();
                                                    }
                                                });
                                            }
                                        },
                                    );
                                }
                                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                                    if !phase.bubble() {
                                        return;
                                    }
                                    let _ = view.update(cx, |this, cx| {
                                        let Some(panel) = this.resizing_panel.take() else {
                                            return;
                                        };
                                        this.persist_panel_width(panel);
                                        cx.notify();
                                    });
                                });
                            },
                        )
                        .absolute()
                        .size_full(),
                    ),
            )
            .child(self.render_dock_strip(available, cx))
            .when(self.recent_switcher.visible(), |view| {
                view.child(self.render_recent(cx))
            })
            .when(self.quick_open.open, |view| {
                view.child(self.render_quick_open(cx))
            })
            .when(reader_ui_state::installed(cx), |view| {
                view.child(reader_ui_state::capture_scroll(cx.entity().downgrade()))
            })
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                reader_ui_state::capture_next_frame(cx.entity().downgrade(), window);
                // Control is still held during the MRU gesture, so the plain
                // Escape action binding does not match this physical key.
                if this.recent_switcher.open() && event.keystroke.key == "escape" {
                    this.recent_switcher.cancel();
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .when(self.shortcut_sheet.open, |view| {
                view.child(self.render_shortcut_sheet(cx))
            })
            .on_modifiers_changed(cx.listener(
                |this, event: &gpui::ModifiersChangedEvent, window, cx| {
                    this.hover_modifiers(window, cx);
                    if !event.modifiers.control {
                        this.queue_recent_release(window, cx);
                    } else {
                        this.recent_switcher.invalidate_release();
                    }
                },
            ))
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if this.pane.hover_preview.is_active()
                    && !this.pane.hover_preview.contains(event.position)
                {
                    this.clear_hover(cx);
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                if this.pane.link_card.is_active()
                    || this.pane.hover_preview.is_active()
                        && !this.pane.hover_preview.contains(event.position)
                {
                    this.clear_hover(cx);
                }
            }))
            .children(self.render_hover_preview(window, cx))
            .children(self.render_link_card(window, cx))
            .map(|view| {
                #[cfg(any(unix, windows))]
                let view = view.children(self.render_move_picker());
                view
            })
            .children(self.render_draft_type_picker(window))
            .children(sheet_layer)
            .children(dialog_layer)
            .children(notification_layer)
            .children(self.file_menu.as_ref().map(|(menu, position)| {
                deferred(anchored().position(*position).child(menu.clone()))
                    .with_priority(gpui_base::POPUP_PRIORITY)
            }))
            .children(self.render_title_nav_overlay(cx))
            .map(|view| {
                #[cfg(all(target_os = "linux", feature = "project-ui-harness"))]
                let view = project::performance::Trace::new(view.into_any_element(), 2);
                view
            })
            .into_any_element()
    }
}
