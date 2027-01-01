//! Search palette. At most one query runs; intervening edits are coalesced.
//!
//! ⌘K is one palette with the sections Pinned, Recent, Projects and Files
//! (#1518, the keyboard path of #1508). One query matches all four; ↑ ↓ move
//! through every row, Tab jumps to the next section and ⌘1…⌘4 to a given
//! one. Content search (⇧⌘F) stays a single list of matches.
use super::*;

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
use okilum_core::quick_open::FileFilter;
use okilum_shell_kit::layout_search::LayoutSearch;
use okilum_shell_kit::quick_open::{
    assemble_items, exact_note_fragment, next_section_item, palette_footer, palette_key,
    palette_lines, render_note_row, result_folder, Line, LineState, PaletteCommandContext,
    PROJECTS_SHOWN,
};
pub(super) use okilum_shell_kit::quick_open::{
    drawing_title, result_location, PaletteItem, PaletteSection, Sections,
};
use okilum_shell_kit::quick_open_model::{PaletteModel, QueryIdentity, QuerySources};
use okilum_shell_kit::quick_open_results_ui as quick_open_ui;

gpui::actions!(
    quick_open,
    [
        PaletteNextSection,
        PalettePreviousSection,
        PalettePinned,
        PaletteRecent,
        PaletteProjects,
        PaletteFiles
    ]
);

const PALETTE_KEYS: &str = "QuickOpen > Input";
const NAMES_PLACEHOLDER: &str = "Go to note, project or file";
const LAYOUT_SEARCH_PLACEHOLDER: &str = "Search notes and files…";

pub(super) fn bind_palette_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::key_binding("tab", PaletteNextSection, Some(PALETTE_KEYS)),
        gpui::key_binding("shift-tab", PalettePreviousSection, Some(PALETTE_KEYS)),
        gpui::key_binding("secondary-1", PalettePinned, Some(PALETTE_KEYS)),
        gpui::key_binding("secondary-2", PaletteRecent, Some(PALETTE_KEYS)),
        gpui::key_binding("secondary-3", PaletteProjects, Some(PALETTE_KEYS)),
        gpui::key_binding("secondary-4", PaletteFiles, Some(PALETTE_KEYS)),
    ]);
}

fn section_jump_hint(section: PaletteSection, cx: &App) -> Option<String> {
    match section {
        PaletteSection::Pinned => reader_shortcuts::shortcut(&PalettePinned, cx),
        PaletteSection::Recent => reader_shortcuts::shortcut(&PaletteRecent, cx),
        PaletteSection::Projects => reader_shortcuts::shortcut(&PaletteProjects, cx),
        PaletteSection::Files => reader_shortcuts::shortcut(&PaletteFiles, cx),
    }
}

pub(super) struct Palette {
    pub open: bool,
    read_copy: Option<reader_read_menu::Snapshot>,
    pub(super) model: PaletteModel,
    pub(super) input: Entity<InputState>,
    pub inventory: Option<Arc<Vec<okilum_core::vault::Note>>>,
    layout_search: LayoutSearch,
    _subscription: Subscription,
    /// Enter typed ahead of the current query's results (#1005): accept the
    /// top row in this window once they arrive, if the palette still shows
    /// what Enter was pressed for.
    accept_when_ready: Option<HeldEnter>,
    scroll: ScrollHandle,
    #[cfg(any(test, feature = "reader-test-support"))]
    hold_query: Option<async_channel::Receiver<()>>,
}

/// What an early Enter was pressed for. A later change of text, mode, filter
/// or vault (Escape, a keystroke, reopening, the chip, a vault switch) makes it
/// stale.
pub(super) struct HeldEnter {
    window: gpui::AnyWindowHandle,
    identity: QueryIdentity,
}

impl Palette {
    pub fn new(window: &mut Window, cx: &mut Context<Reader>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(NAMES_PLACEHOLDER));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.refresh_quick_open(cx),
                InputEvent::PressEnter { .. } => this.accept_quick_open(window, cx),
                _ => {}
            });
        Self {
            open: false,
            read_copy: None,
            model: PaletteModel::default(),
            input,
            inventory: None,
            layout_search: LayoutSearch::default(),
            _subscription: subscription,
            accept_when_ready: None,
            scroll: ScrollHandle::new(),
            #[cfg(any(test, feature = "reader-test-support"))]
            hold_query: None,
        }
    }

    pub fn invalidate(&mut self) {
        self.model.invalidate();
    }
}

impl Reader {
    fn uses_layout_search(&self) -> bool {
        LayoutSearch::enabled(self.single_file, &self.vault)
    }

    fn layout_results_first(&self) -> bool {
        self.quick_open
            .model
            .prioritize_files(self.uses_layout_search())
    }

    pub(super) fn open_quick_open(
        &mut self,
        full_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.find_open {
            self.close_find(window, cx);
        }
        // The title-bar menus are drawn above the palette and would keep
        // Escape for themselves: ⌘K from an open menu replaces it (#1508).
        self.close_recent_gallery(window, cx);
        self.close_nav_menu(window, cx);
        self.close_project_switcher(window, cx);
        self.shortcut_sheet.open = false;
        self.quick_open.read_copy = self
            .read_copy_available()
            .then(|| reader_read_menu::snapshot(self, cx))
            .flatten();
        self.quick_open.open = true;
        let layout = self.uses_layout_search();
        let full_text = full_text && !layout;
        self.quick_open.model.full_text = full_text;
        self.quick_open.model.scope.open();
        self.quick_open.input.update(cx, |input, cx| {
            input.set_placeholder(
                if layout {
                    LAYOUT_SEARCH_PLACEHOLDER
                } else if full_text {
                    "Search note contents…"
                } else {
                    NAMES_PLACEHOLDER
                },
                window,
                cx,
            );
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        // An explicit open starts clean, also when it switches the mode.
        self.quick_open.invalidate();
        if !full_text {
            self.ensure_palette_projects(cx);
        }
        self.refresh_quick_open(cx);
    }

    pub(super) fn close_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_hover(cx);
        self.quick_open.open = false;
        self.quick_open.read_copy = None;
        self.quick_open.accept_when_ready = None;
        self.quick_open.invalidate();
        self.restore_document_focus(window, cx);
        cx.notify();
    }

    /// Clicking outside the non-modal search popup dismisses it without
    /// stealing focus from whatever control received the click (#3959).
    fn close_quick_open_outside_click(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.quick_open.open {
            return;
        }
        let restore_focus = self
            .quick_open
            .input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            || window.focused(cx).is_none();
        self.clear_hover(cx);
        self.quick_open.open = false;
        self.quick_open.read_copy = None;
        self.quick_open.accept_when_ready = None;
        self.quick_open.invalidate();
        if restore_focus {
            self.restore_document_focus(window, cx);
        }
        cx.notify();
    }

    /// Focus returns to the document as drawn (`focus_document`): the editor
    /// while editing, the file viewer, the note, or the Reader when none is
    /// shown.
    pub(super) fn restore_document_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_document(window, cx);
    }

    pub(super) fn refresh_quick_open(&mut self, cx: &mut Context<Self>) {
        self.clear_hover(cx);
        if !self.quick_open.open {
            self.quick_open.invalidate();
            return;
        }
        let query = self.quick_open_query(cx);
        self.quick_open.model.queue_query(query, &self.vault_root);
        self.quick_open.model.sections = self.palette_sections();
        self.start_quick_open_query(cx);
        cx.notify();
    }

    /// The Agent files chip (#1589). The text stays; rows of the other view
    /// are dropped at once, so none of them can be clicked while the same
    /// text is searched again under the new filter.
    pub(super) fn set_palette_filter(
        &mut self,
        filter: FileFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quick_open.open
            || self.uses_layout_search()
            || self.quick_open.model.scope.filter() == filter
        {
            return;
        }
        self.quick_open.model.scope.set_filter(filter);
        self.quick_open.accept_when_ready = None;
        self.quick_open.invalidate();
        self.quick_open
            .input
            .update(cx, |input, cx| input.focus(window, cx));
        self.refresh_quick_open(cx);
    }

    /// Projects arrived or changed while the palette is open: only the
    /// synchronous sections are rebuilt, and the selection stays on the row
    /// it was on (the first row if that row is gone).
    pub(super) fn refresh_palette_sections(&mut self, cx: &mut Context<Self>) {
        if !self.quick_open.open || self.quick_open.model.full_text {
            return;
        }
        let before = self
            .palette_items()
            .get(self.quick_open.model.selected)
            .map(|item| self.palette_key(item));
        self.quick_open.model.sections = self.palette_sections();
        let items = self.palette_items();
        self.quick_open.model.selected = before
            .and_then(|key| items.iter().position(|item| self.palette_key(item) == key))
            .unwrap_or(0);
        cx.notify();
    }

    /// What a row stands for, independent of its place in the list.
    fn palette_key(&self, item: &(PaletteSection, PaletteItem)) -> (PaletteSection, String) {
        palette_key(item, &self.quick_open.model.rows)
    }

    /// Pinned, Recent and Projects for the palette's current text. Pinned and
    /// Recent are the title-bar lists (#1517), so they follow the project's
    /// This project / All vault switch and hide hidden notes alike. Recent
    /// leaves out the note on screen: ↵ on an empty palette goes back.
    /// Both follow the file filter (#1589) before their display cap; the
    /// stored pins and history stay as they are. Agent files lists no
    /// project navigation.
    fn palette_sections(&self) -> Sections {
        if self.quick_open.model.full_text || !self.quick_open.open {
            return Sections::default();
        }
        let palette = &self.quick_open.model;
        let agent_files = palette.scope.filter() == FileFilter::AgentFiles;
        let now = reader_sidebar::now();
        let mut sections = palette.navigation_sections(
            self.nav_entries_with_agents(reader_title_nav::Menu::Pinned, now, agent_files),
            self.nav_entries_with_agents(reader_title_nav::Menu::Recent, now, agent_files),
            self.selected_file(),
            &self.vault.aliases(),
        );
        if !self.single_file && !agent_files {
            sections.projects = self.palette_projects(&palette.query, PROJECTS_SHOWN);
            sections.any_project = self.project_navigation.t3.has_entries();
        }
        sections
    }

    /// Selectable palette rows in keyboard order.
    pub(super) fn palette_items(&self) -> Vec<(PaletteSection, PaletteItem)> {
        let palette = &self.quick_open.model;
        let commands = PaletteCommandContext {
            read_copy_available: self.read_copy_available(),
            can_check_note: self.can_check_note(),
            use_html: self.pane.use_html,
            markdown_editing: self.pane.editing.as_ref().is_some_and(|e| e.is_markdown()),
            read_only: !self.can_switch_window_mode(),
            single_file: self.single_file,
            has_selected_file: !self.selected_file().is_empty(),
            window_mode_label: self.window_mode_label(),
            has_active_project: self.project_navigation.active.is_some(),
            clear_recent_available: self.has_recents()
                && reader_recent_clear::command_matches(&palette.query),
            vault_dashboard: self.vault_dashboard_named(),
        };
        assemble_items(
            palette.full_text,
            self.layout_results_first(),
            &palette.query,
            &palette.sections,
            &palette.rows,
            &commands,
        )
    }

    /// The first row of `section`, if it has any (⌘1…⌘4).
    pub(super) fn jump_palette_section(&mut self, section: PaletteSection, cx: &mut Context<Self>) {
        if let Some(ix) = self.palette_items().iter().position(|(s, _)| *s == section) {
            self.select_palette_item(ix, cx);
        }
    }

    /// Tab / ⇧Tab: the first row of the next or previous section that has
    /// rows, wrapping around.
    pub(super) fn cycle_palette_section(&mut self, delta: isize, cx: &mut Context<Self>) {
        let items = self.palette_items();
        if let Some(ix) = next_section_item(&items, self.quick_open.model.selected, delta) {
            self.select_palette_item(ix, cx);
        }
    }

    fn select_palette_item(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.quick_open.model.selected = ix;
        let line = self
            .palette_lines(&self.palette_items(), String::new())
            .iter()
            .position(|line| matches!(line, Line::Item(i) if *i == ix))
            .unwrap_or(ix);
        self.quick_open.scroll.scroll_to_item(line);
        cx.notify();
    }

    /// Section headers and hints around the rows (names mode); content
    /// search is the bare list of matches.
    fn palette_lines(&self, items: &[(PaletteSection, PaletteItem)], scope: String) -> Vec<Line> {
        let palette = &self.quick_open.model;
        palette_lines(
            items,
            &LineState {
                full_text: palette.full_text,
                files_first: self.layout_results_first(),
                scope: &scope,
                filter: palette.scope.filter(),
                query: &palette.query,
                idle: !palette.is_busy() && palette.message.is_empty(),
                rows_empty: palette.rows.is_empty(),
            },
        )
    }

    pub(super) fn sync_layout_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.uses_layout_search() {
            self.quick_open.layout_search = LayoutSearch::default();
            return;
        }
        if self.quick_open.open {
            // A startup query can open the palette before the vault layout is published.
            if self.quick_open.model.full_text
                || self.quick_open.model.scope.filter() != FileFilter::Default
            {
                self.quick_open.model.full_text = false;
                self.quick_open.model.scope.open();
                self.quick_open.invalidate();
                self.ensure_palette_projects(cx);
            }
            self.quick_open.input.update(cx, |input, cx| {
                input.set_placeholder(LAYOUT_SEARCH_PLACEHOLDER, window, cx)
            });
        }
        if self.index_dir.is_none() {
            self.quick_open.layout_search = LayoutSearch::default();
            return;
        }
        // Frame callbacks precede drawing. The second callback is after publication painted.
        cx.on_next_frame(window, |_, window, cx| {
            cx.on_next_frame(window, |this, _, cx| {
                if let Some(cache) = this
                    .index_dir
                    .as_deref()
                    .filter(|_| LayoutSearch::enabled(this.single_file, &this.vault))
                {
                    this.quick_open.layout_search.schedule(
                        &this.vault_root,
                        cache,
                        reader_loading::validate_external_cache,
                        Self::refresh_quick_open,
                        cx,
                    );
                }
            });
        });
    }

    fn start_quick_open_query(&mut self, cx: &mut Context<Self>) {
        let root = &self.vault_root;
        let Some(ticket) = self
            .quick_open
            .model
            .begin_query(root, self.watcher_generation)
        else {
            return;
        };
        let vault = self.vault.clone();
        let names = self.quick_open.inventory.clone();
        let searcher = self.searcher.clone();
        let layout = self.uses_layout_search();
        let layout_index = self.quick_open.layout_search.index(root);
        let prepared = self
            .loading
            .as_ref()
            .is_some_and(|load| !load.active && load.phase == "Ready");
        let recent = self.quick_open.model.recent.clone();
        // Inside a project its files rank first, then the rest (#1518).
        let first = self.project_folder().unwrap_or_default();
        #[cfg(any(test, feature = "reader-test-support"))]
        let hold = self.quick_open.hold_query.take();
        let identity = ticket.identity.clone();
        let titles = self.backlink_titles.clone();
        let task = cx.background_executor().spawn(async move {
            #[cfg(any(test, feature = "reader-test-support"))]
            if let Some(hold) = hold {
                let _ = hold.recv().await;
            }
            identity.search(QuerySources {
                vault: &vault,
                names: names.as_deref().map(Vec::as_slice),
                searcher: searcher.as_deref(),
                layout,
                layout_index: layout_index.as_deref(),
                prepared,
                titles: &titles,
                recent: &recent,
                first: &first,
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let accept = this.update(cx, |this, cx| {
                let live_query = this.quick_open_query(cx);
                let mut accept = None;
                if this.quick_open.model.finish_query(
                    ticket,
                    &live_query,
                    &this.vault_root,
                    this.watcher_generation,
                    this.quick_open.open,
                    result,
                ) {
                    if !this.quick_open.model.is_busy() {
                        let held = this.quick_open.accept_when_ready.take();
                        accept = held
                            .filter(|held| {
                                this.quick_open.model.matches(
                                    &held.identity,
                                    &live_query,
                                    &this.vault_root,
                                )
                            })
                            .map(|held| held.window);
                    }
                    this.quick_open.scroll.scroll_to_top_of_item(0);
                    cx.notify();
                }
                this.start_quick_open_query(cx);
                accept
            });
            if let Ok(Some(window)) = accept {
                let _ = cx.update_window(window, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.accept_quick_open(window, cx));
                });
            }
        })
        .detach();
    }

    pub(super) fn move_quick_open(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.palette_items().len();
        if !self.quick_open.open || len == 0 {
            return;
        }
        let next =
            (self.quick_open.model.selected as isize + delta).rem_euclid(len as isize) as usize;
        self.select_palette_item(next, cx);
    }

    fn quick_open_query(&self, cx: &App) -> String {
        self.quick_open.input.read(cx).value().trim().to_string()
    }

    fn accept_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.quick_open.open {
            return;
        }
        // Rows still belong to an earlier text: wait for this query (#1005).
        if self.quick_open.model.is_busy() {
            self.quick_open.model.selected = 0;
            self.quick_open.accept_when_ready = Some(HeldEnter {
                window: window.window_handle(),
                identity: self
                    .quick_open
                    .model
                    .identity(self.quick_open_query(cx), &self.vault_root),
            });
            return;
        }
        self.open_palette_item(self.quick_open.model.selected, window, cx);
    }

    /// Opens the row at `ix` across all sections, as shown.
    pub(super) fn open_palette_item(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.quick_open.accept_when_ready = None;
        let Some((_, item)) = self.palette_items().into_iter().nth(ix) else {
            return;
        };
        match item {
            PaletteItem::CopyAsMarkdown | PaletteItem::CopyWithFormatting => {
                let formatted = matches!(item, PaletteItem::CopyWithFormatting);
                let snapshot = self.quick_open.read_copy.take();
                self.close_quick_open(window, cx);
                if let Some(snapshot) = snapshot {
                    snapshot.copy_format(formatted, window, cx);
                }
            }
            PaletteItem::CopyAsJira => {
                let snapshot = self.quick_open.read_copy.take();
                self.close_quick_open(window, cx);
                if let Some(snapshot) = snapshot {
                    snapshot.copy_jira(window, cx);
                } else {
                    self.copy_as_jira(window, cx);
                }
            }
            PaletteItem::CopyForAgent => {
                self.close_quick_open(window, cx);
                self.copy_for_agent(window, cx);
            }
            PaletteItem::CopyLinkToBlock => {
                self.close_quick_open(window, cx);
                self.copy_link_to_block(None, window, cx);
            }
            PaletteItem::CheckNote => {
                self.close_quick_open(window, cx);
                self.check_note(window, cx);
            }
            PaletteItem::ShareNote => {
                self.close_quick_open(window, cx);
                self.share_note(window, cx);
            }
            PaletteItem::AgentQueueEdit => {
                self.close_quick_open(window, cx);
                self.begin_queue_agent_edit(window, cx);
            }
            PaletteItem::PasteFromJira => {
                self.close_quick_open(window, cx);
                self.paste_from_jira(window, cx);
            }
            PaletteItem::SwitchWindowMode => {
                self.close_quick_open(window, cx);
                self.switch_window_mode(window, cx);
            }
            PaletteItem::TerminalSettings => {
                self.close_quick_open(window, cx);
                if let Some(project) = self.project_navigation.active.clone() {
                    project_terminal::settings(project.folder, cx);
                }
            }
            PaletteItem::OpenTerminal => {
                self.close_quick_open(window, cx);
                self.open_project_terminal(window, cx);
            }
            PaletteItem::ClearRecent => {
                self.close_quick_open(window, cx);
                self.clear_recents(window, cx);
            }
            PaletteItem::OpenInTerminal => {
                self.close_quick_open(window, cx);
                let rel = self.selected_file().to_owned();
                reader_files::run(
                    reader_files::FileAction::Terminal,
                    &self.vault_root,
                    &rel,
                    window,
                    cx,
                );
            }
            PaletteItem::File(row) => self.open_quick_open_row(row, window, cx),
            PaletteItem::Note(entry) => {
                self.close_quick_open(window, cx);
                if entry.folder {
                    self.reveal_in_tree(&entry.path, window, cx);
                } else {
                    self.open_note(&entry.path, None, window, cx);
                }
            }
            PaletteItem::Project(row) => {
                self.close_quick_open(window, cx);
                if let Some(id) = row.key.t3_id.as_ref() {
                    if let Some(thread_id) = row.key.thread_id.as_ref() {
                        self.enter_t3_project_thread(id, thread_id, window, cx);
                    } else if self.project_navigation.t3.active_id.as_ref() != Some(id) {
                        self.enter_t3_project(id, window, cx);
                    }
                }
            }
            PaletteItem::VaultDashboard => {
                self.close_quick_open(window, cx);
                self.open_vault_dashboard(window, cx);
            }
            PaletteItem::AllProjects => {
                let query = self.quick_open.model.query.clone();
                self.close_quick_open(window, cx);
                if !self.title_nav.switcher_open {
                    self.toggle_project_switcher(window, cx);
                }
                if let Some(switcher) = self.project_navigation.switcher.clone() {
                    switcher.update(cx, |picker, cx| picker.set_query(query, window, cx));
                }
            }
        }
    }

    /// Opens the row as shown, which during a query may still belong to the
    /// previous text: clicking what is on screen opens it (#1006).
    fn open_quick_open_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_open.accept_when_ready = None;
        if self.quick_open.model.result_root.as_ref() != Some(&self.vault_root) {
            self.quick_open.invalidate();
            cx.notify();
            return;
        }
        let Some(hit) = self.quick_open.model.rows.get(ix).cloned() else {
            return;
        };
        let jump = if self.quick_open.model.full_text {
            okilum_core::quick_open::matched_text(&hit.snippet_html)
        } else {
            None
        };
        let fragment = if self.quick_open.model.full_text || self.vault.folders().layout().is_none()
        {
            None
        } else {
            exact_note_fragment(&self.quick_open.model.result_query)
                .filter(|(path, _)| *path == hit.path)
                .map(|(_, fragment)| fragment.to_owned())
        };
        self.close_quick_open(window, cx);
        self.open_selected_note(&hit.path, jump.as_deref(), fragment.as_deref(), window, cx);
    }

    /// The Agent files chip (#1589): a toggle in the palette's title line, so
    /// switching views never moves the list. Selected, it lists agent files
    /// only; otherwise they stay out of every section.
    fn render_agent_files_chip(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.quick_open.model.scope.filter() == FileFilter::AgentFiles;
        okilum_shell_kit::quick_open_agent_files_ui::agent_files_chip(
            active,
            cx.listener(|this, _, window, cx| {
                let filter = if this.quick_open.model.scope.filter() == FileFilter::AgentFiles {
                    FileFilter::Default
                } else {
                    FileFilter::AgentFiles
                };
                this.set_palette_filter(filter, window, cx);
            }),
        )
    }

    pub(super) fn render_quick_open(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = brand::palette(cx);
        let rows = self.quick_open.model.rows.clone();
        let snippets = self.quick_open.model.snippets.clone();
        let selected = self.quick_open.model.selected;
        let full_text = self.quick_open.model.full_text;
        let layout = self.uses_layout_search();
        let selected_bg = palette.selected;
        let muted = palette.text_muted;
        let mark = palette.accent.opacity(0.18);
        let entity = cx.entity().downgrade();
        let generation = self.quick_open.model.generation();
        let root = self.vault_root.clone();
        let inventory = self.watcher_generation;
        let vault_name = super::vault_name::shown(&self.vault_root, cx);
        let active_project = self.project_navigation.t3.active_id.clone();
        let scope = if layout {
            vault_name.clone()
        } else {
            self.project_navigation
                .active
                .as_ref()
                .map_or_else(|| vault_name.clone(), |project| project.name.clone())
        };
        let items = self.palette_items();
        let lines = self.palette_lines(&items, scope);
        // Results are capped at 100. Content-sized rows avoid reserving blank
        // snippet/reason lines, and keep the keyboard scroll target exact.
        let query = self.quick_open.model.result_query.clone();
        // One Files row (or content-search row): `ix` is its place among all
        // palette items, `row` its index in `rows`.
        let file_row = |ix: usize, row: usize| -> AnyElement {
            let hit = &rows[row];
            let location = if full_text {
                result_folder(&hit.path)
            } else {
                result_location(&vault_name, &hit.path)
            };
            let entity = entity.clone();
            let root = root.clone();
            let entry = self.list_preview_entry(&hit.path, hit.title.clone());
            let row = quick_open_ui::file_result(
                quick_open_ui::FileResult {
                    row,
                    selected: ix == selected,
                    title: hit.title.clone(),
                    location,
                    snippet: snippets.get(row).filter(|s| {
                        (full_text || hit.display_snippet.is_some())
                            && (!s.text.is_empty()
                                || s.hidden_match.is_some()
                                || s.property_match.is_some()
                                || s.name_match.is_some())
                    }),
                    full_text,
                    query: &query,
                    selected_bg,
                    muted,
                    mark,
                },
                move |_, window, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        if this.quick_open.open
                            && this.quick_open.model.generation() == generation
                            && this.vault_root == root
                            && this.watcher_generation == inventory
                        {
                            this.quick_open.model.selected = ix;
                            this.open_quick_open_row(row, window, cx);
                        }
                    });
                },
            );
            reader_recent::list_hover(row, &self.vault_root, entry)
                .escape_dismissible(&self.preview_escape)
                .into_any_element()
        };
        use okilum_shell_kit::quick_open_palette_rows_ui::{
            build_palette_children, palette_section_row_shell,
        };
        let section_row: Rc<dyn Fn(usize) -> Stateful<Div>> = Rc::new({
            let entity = entity.clone();
            let root = root.clone();
            move |ix: usize| {
                let entity = entity.clone();
                let root = root.clone();
                palette_section_row_shell(
                    ix,
                    selected,
                    selected_bg,
                    Rc::new(move |window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            if this.quick_open.open
                                && this.quick_open.model.generation() == generation
                                && this.vault_root == root
                            {
                                this.quick_open.model.selected = ix;
                                this.open_palette_item(ix, window, cx);
                            }
                        });
                    }),
                )
            }
        });
        let section_row_note = section_row.clone();
        let vault_root = self.vault_root.clone();
        let children = build_palette_children(
            &lines,
            &items,
            muted,
            active_project,
            SharedString::from(self.window_mode_label()),
            reader_files::TERMINAL_LABEL,
            section_jump_hint,
            move |ix| section_row(ix),
            file_row,
            move |ix, entry| {
                reader_recent::list_hover(
                    render_note_row(section_row_note(ix), entry, muted),
                    &vault_root,
                    entry.clone(),
                )
                .into_any_element()
            },
            |item| match item {
                PaletteItem::CopyAsMarkdown => Some(
                    reader_shortcuts::all_shortcuts(&reader_read_menu::CopyAsMarkdown, cx)
                        .into_any_element(),
                ),
                PaletteItem::CopyWithFormatting => Some(
                    reader_shortcuts::all_shortcuts(&reader_read_menu::CopyWithFormatting, cx)
                        .into_any_element(),
                ),
                PaletteItem::CopyAsJira => Some(
                    reader_shortcuts::all_shortcuts(&reader_read_menu::CopyAsJira, cx)
                        .into_any_element(),
                ),
                PaletteItem::CopyForAgent
                | PaletteItem::CopyLinkToBlock
                | PaletteItem::ShareNote
                | PaletteItem::CheckNote => None,
                PaletteItem::AgentQueueEdit => Some(
                    reader_shortcuts::all_shortcuts(&reader_agent_edit_queue::QueueAgentEdit, cx)
                        .into_any_element(),
                ),
                PaletteItem::PasteFromJira => Some(
                    reader_shortcuts::all_shortcuts(&note_paste::PasteFromJira, cx)
                        .into_any_element(),
                ),
                PaletteItem::OpenTerminal => Some(
                    reader_shortcuts::all_shortcuts(&project_terminal::OpenTerminal, cx)
                        .into_any_element(),
                ),
                PaletteItem::OpenInTerminal => Some(
                    reader_shortcuts::all_shortcuts(&project_terminal::OpenInTerminal, cx)
                        .into_any_element(),
                ),
                PaletteItem::VaultDashboard => Some(
                    reader_shortcuts::all_shortcuts(&OpenVaultDashboard, cx).into_any_element(),
                ),
                _ => None,
            },
            cx,
        );
        let t3_error = self.project_navigation.t3.error.as_ref().filter(|_| {
            !full_text
                && !self.single_file
                && self.quick_open.model.scope.filter() != FileFilter::AgentFiles
                && reader_features::enabled(reader_features::Feature::Agents, cx)
        });
        let footer = palette_footer(
            &self.quick_open.model.message,
            full_text,
            self.quick_open.input.read(cx).value().is_empty(),
            rows.len(),
            &items,
        );
        let hint = if layout {
            reader_shortcuts::hint("Search", &QuickOpen, cx)
        } else if full_text {
            reader_shortcuts::hint("Search contents", &FullTextSearch, cx)
        } else {
            reader_shortcuts::hint("Quick open", &QuickOpen, cx)
        };
        let chip = (!layout).then(|| self.render_agent_files_chip(cx));
        quick_open_ui::panel(
            quick_open_ui::Panel {
                hint,
                chip,
                input: &self.quick_open.input,
                t3_error: t3_error.map(|reason| format!("T3 unavailable · {reason}")),
                children,
                scroll: &self.quick_open.scroll,
                footer,
                muted,
            },
            |panel| {
                panel
                    .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                        this.close_quick_open_outside_click(window, cx)
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if this.quick_open.open {
                                let input_focus = this.quick_open.input.read(cx).focus_handle(cx);
                                if !input_focus.is_focused(window) {
                                    window.focus(&input_focus, cx);
                                }
                            }
                        }),
                    )
                    .on_action(cx.listener(|this, _: &PaletteNextSection, _, cx| {
                        this.cycle_palette_section(1, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PalettePreviousSection, _, cx| {
                        this.cycle_palette_section(-1, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PalettePinned, _, cx| {
                        this.jump_palette_section(PaletteSection::Pinned, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PaletteRecent, _, cx| {
                        this.jump_palette_section(PaletteSection::Recent, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PaletteProjects, _, cx| {
                        this.jump_palette_section(PaletteSection::Projects, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PaletteFiles, _, cx| {
                        this.jump_palette_section(PaletteSection::Files, cx)
                    }))
            },
            cx,
        )
    }
}
