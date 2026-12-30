use super::*;
use gpui_component::WindowExt as _;
#[allow(unused_imports)]
pub(super) use okilum_shell_text::reader_sidebar_actions::{
    sidebar_visible_actions, SideItem, SidebarAction, SidebarNameItem, TreeKey, HIDDEN_FILES_MENU,
    SIDEBAR_ACTION_SLOT, SIDEBAR_AVATAR, SIDEBAR_NAME_CHROME, SIDEBAR_NAME_GAP, SIDEBAR_NAME_MIN,
    VAULT_ACCENT_LINE,
};
pub(super) use reader_sidebar::tree_chrome::TREE_ROW_HEIGHT;

pub(super) use okilum_shell_text::reader_sidebar_menu::{
    sidebar_action_box, sidebar_action_tooltip,
};

pub(super) fn run_sidebar_action(
    action: SidebarAction,
    reader: &mut Reader,
    window: &mut Window,
    cx: &mut Context<Reader>,
) {
    match action {
        #[cfg(any(unix, windows))]
        SidebarAction::NewNote => reader.new_note(None, window, cx),
        #[cfg(any(unix, windows))]
        SidebarAction::DailyNote => reader.open_daily_note(window, cx),
        #[cfg(any(unix, windows))]
        SidebarAction::NewFolder => reader.new_folder(None, window, cx),
        SidebarAction::CollapseAll => reader.collapse_folders(cx),
        SidebarAction::ShowHidden => reader.toggle_hidden_files(cx),
        #[cfg(not(any(unix, windows)))]
        SidebarAction::NewNote | SidebarAction::DailyNote | SidebarAction::NewFolder => {}
    }
}

pub(super) fn sidebar_action_click(
    reader: WeakEntity<Reader>,
    action: SidebarAction,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| {
        let _ = reader.update(cx, |this, cx| run_sidebar_action(action, this, window, cx));
    }
}

pub(super) fn reader_item_menu(
    menu: gpui_component::menu::PopupMenu,
    reader: &Entity<Reader>,
    relative: String,
    window: &mut Window,
    cx: &mut Context<gpui_component::menu::PopupMenu>,
) -> gpui_component::menu::PopupMenu {
    use okilum_shell_text::reader_sidebar_item_menu::{sidebar_item_menu, SidebarItemMenuProps};
    let state = reader.read(cx);
    let selection: std::collections::BTreeSet<String> =
        state.tree.selected_paths().into_iter().collect();
    let weak = reader.downgrade();
    let root = state.vault_root.clone();
    let scope = state.link_scope();
    let is_directory = state
        .vault
        .entries
        .iter()
        .any(|e| e.path == relative && e.kind == okilum_core::vault::EntryKind::Directory);
    let is_markdown = state
        .vault
        .entries
        .iter()
        .any(|e| e.path == relative && e.kind == okilum_core::vault::EntryKind::Markdown);
    let menu = if is_markdown {
        let weak_agent = weak.clone();
        let note_rel = relative.clone();
        menu.item(
            gpui_component::menu::PopupMenuItem::new("Copy for agent").on_click(
                move |_, window, cx| {
                    let _ = weak_agent.update(cx, |reader, cx| {
                        reader.copy_for_agent_note(&note_rel, window, cx);
                    });
                },
            ),
        )
    } else if is_directory {
        let weak_agent = weak.clone();
        let folder = relative.clone();
        menu.item(
            gpui_component::menu::PopupMenuItem::new("Copy for agent").on_click(
                move |_, window, cx| {
                    let _ = weak_agent.update(cx, |reader, cx| {
                        reader.copy_for_agent_folder(&folder, window, cx);
                    });
                },
            ),
        )
    } else {
        menu
    };
    let rel = relative.clone();
    let files_menu = std::rc::Rc::new(
        move |menu: gpui_component::menu::PopupMenu,
              window: &mut Window,
              cx: &mut Context<gpui_component::menu::PopupMenu>| {
            reader_files::menu(menu, root.clone(), rel.clone(), scope, window, cx)
        },
    );
    let batch_reader = weak.clone();
    let movable = state
        .vault
        .entries
        .iter()
        .any(|e| e.path == relative && e.kind != okilum_core::vault::EntryKind::Attachment);
    let pin_item = reader_pin_row::pin_menu_item(&weak, &relative, cx);
    sidebar_item_menu(
        menu,
        SidebarItemMenuProps {
            read_only: state.read_only,
            relative,
            selection,
            files_menu,
            on_batch: std::rc::Rc::new(move |kind, window, cx| {
                let kind = match kind {
                    okilum_shell_text::reader_sidebar_menu::BatchMenuKind::Move => {
                        reader_batch::Kind::Move
                    }
                    okilum_shell_text::reader_sidebar_menu::BatchMenuKind::Rename => {
                        reader_batch::Kind::Rename
                    }
                    okilum_shell_text::reader_sidebar_menu::BatchMenuKind::Trash => {
                        reader_batch::Kind::Trash
                    }
                };
                let _ = batch_reader
                    .update(cx, |reader, cx| reader.open_batch_dialog(kind, window, cx));
            }),
            movable,
            pin_item,
            trash_label: crate::platform::labels::Os::CURRENT.move_to_trash(),
            on_rename: std::rc::Rc::new({
                let weak = weak.clone();
                move |path, window, cx| {
                    let _ = weak.update(cx, |this, cx| this.begin_rename(path, window, cx));
                }
            }),
            on_move: std::rc::Rc::new({
                let weak = weak.clone();
                move |path, window, cx| {
                    let _ = weak.update(cx, |r, cx| r.choose_move_folder(path, None, window, cx));
                }
            }),
            on_delete: std::rc::Rc::new(move |path, window, cx| {
                let _ = weak.update(cx, |this, cx| this.delete_path(path, window, cx));
            }),
        },
        window,
        cx,
    )
}

impl Reader {
    pub(super) fn render_inbox_action(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let opened_item = self.inbox_opened.as_ref()?;
        let path = opened_item.path.as_str();
        let sidebar = self.sidebar_path.clone()?;
        if self.selected_file() != path {
            return None;
        }
        let item = self.inbox.iter().find(|item| item.path == path)?.clone();
        let root = self.vault_root.clone();
        let ai_root = root.clone();
        let ai_path = path.to_owned();
        let manager_path = ai_path.clone();
        let mut actions = Vec::new();
        if !opened_item.moved {
            let move_root = root.clone();
            actions.push(
                okilum_shell_kit::reader_inbox_action_buttons_ui::move_inbox_button(cx.listener(
                    move |this, _, window, cx| {
                        if this.vault_root != move_root {
                            return;
                        }
                        let Some(opened) = this
                            .inbox_opened
                            .as_ref()
                            .filter(|o| o.path == this.selected_file())
                        else {
                            return;
                        };
                        match opened.move_revision(this.read_only) {
                            Ok(revision) => this.choose_move_folder(
                                opened.path.clone(),
                                Some(revision),
                                window,
                                cx,
                            ),
                            Err(error) => reader_toast::error(error.to_string(), window, cx),
                        }
                    },
                )),
            );
        }
        actions.extend([
            reader_project_navigation::t3_picker::inbox_manager_button(
                path,
                move |reader: &Reader| reader.selected_file() == manager_path,
                cx,
            ),
            okilum_shell_kit::reader_inbox_action_buttons_ui::ask_inbox_ai_button(cx.listener(
                move |this, _, window, cx| {
                    if this.vault_root == ai_root && this.selected_file() == ai_path {
                        this.ask_inbox_ai(window, cx);
                    }
                },
            )),
        ]);
        let click = cx.listener(move |this, _, window, cx| {
            if this.vault_root == root && this.selected_file() == item.path {
                this.change_inbox(
                    sidebar.clone(),
                    root.clone(),
                    item.clone(),
                    None,
                    window,
                    cx,
                );
            }
        });
        Some(
            okilum_shell_kit::reader_inbox_actions_ui::inbox_document_actions(
                actions,
                Rc::new(click),
            ),
        )
    }

    fn ask_inbox_ai(&self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(all(unix, feature = "brain"))]
        if reader_features::enabled(reader_features::Feature::SecondBrain, cx) {
            let request = (self.vault_root.clone(), self.selected_file().to_owned());
            cx.defer(move |cx| reader_features::open_brain_window(Some(request), cx));
            return;
        }
        reader_toast::error(
            "Ask AI requires the Second brain module in Settings → Modules.",
            window,
            cx,
        );
    }

    fn change_inbox(
        &mut self,
        sidebar: PathBuf,
        root: PathBuf,
        item: reader_sidebar::InboxItem,
        undo: Option<reader_sidebar::inbox::Removal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use reader_sidebar::inbox;
        cx.spawn_in(window, async move |this, cx| {
            let task_path = sidebar.clone();
            let task_root = root.clone();
            let task_item = item.clone();
            let task = cx.background_executor().spawn(async move {
                match undo {
                    Some(removal) => {
                        inbox::undo(&task_path, &task_item.path, &removal).map(|()| None)
                    }
                    None => inbox::remove(&task_path, &task_root, &task_item).map(Some),
                }
            });
            let result = task.await;
            let weak = this.clone();
            let _ = this.update_in_own_window(cx, |this, window, cx| match result {
                Ok(removal) => {
                    cx.set_global(inbox::Changed(sidebar.clone()));
                    if let Some(removal) = removal.filter(|_| this.vault_root == root) {
                        reader_toast::push(
                            inbox::removed_notice(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.change_inbox(
                                        sidebar.clone(),
                                        root.clone(),
                                        item.clone(),
                                        Some(removal.clone()),
                                        window,
                                        cx,
                                    )
                                });
                            }),
                            Some(Duration::from_secs(8)),
                            window,
                            cx,
                        );
                    }
                }
                Err(error) => reader_toast::error(error.to_string(), window, cx),
            });
        })
        .detach();
    }

    pub(super) fn focus_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_navigation.active.is_some() {
            self.show_vault_files(window, cx);
        }
        self.tree.clear_selection();
        self.resizing_panel = None;
        self.panels.open(reader_layout::Panel::Notes);
        self.sidebar_search_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn scroll_tree_to(&self, ix: usize) {
        self.tree_scroll.scroll_to_item(ix, ScrollStrategy::Center);
    }

    pub(super) fn save_sidebar(&self, cx: &mut Context<Self>) {
        let Some(path) = self.sidebar_path.clone() else {
            return;
        };
        let saves = self.sidebar_saves.clone();
        let sequence = saves.next(&path);
        if self.sidebar.is_unread() {
            return Self::recover_sidebar(path, sequence, saves, cx);
        }
        let state = self.sidebar.clone();
        let root = self.vault_root.clone();
        let navigation = self.navigation_paths();
        let executor = cx.background_executor().clone();
        cx.background_executor()
            .spawn(async move {
                for pause in reader_sidebar::recovery::ATTEMPTS {
                    if !pause.is_zero() {
                        executor.timer(pause).await;
                    }
                    let (state, navigation) = (state.clone(), navigation.clone());
                    match reader_path_moves::save_sidebar(
                        state, &path, &root, navigation, sequence, &saves,
                    ) {
                        Ok(()) => return,
                        Err(error) => {
                            diagnostic_error!("Could not save sidebar state: {error:#}")
                        }
                    }
                }
            })
            .detach();
    }

    /// Nothing is saved over a state that was not read (#4245): commit this
    /// session's changes to the latest one, then go on with the result. A
    /// newer save takes the remaining attempts over.
    fn recover_sidebar(
        path: PathBuf,
        sequence: u64,
        saves: Arc<reader_sidebar::recovery::Saves>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            for pause in reader_sidebar::recovery::ATTEMPTS {
                if !pause.is_zero() {
                    cx.background_executor().timer(pause).await;
                }
                if !saves.is_latest(sequence) {
                    return;
                }
                let Ok(Some(snapshot)) = this.read_with(cx, |this, _| {
                    let current = this.sidebar_path.as_ref() == Some(&path);
                    current.then(|| this.sidebar.clone())
                }) else {
                    return;
                };
                let (state, file) = (snapshot.clone(), path.clone());
                let commit = cx
                    .background_executor()
                    .spawn(async move { state.try_commit(&file, sequence) });
                let Some(saved) = commit.await else {
                    continue;
                };
                let _ = this.update(cx, |this, cx| {
                    // `None`: the vault was left, even if it is open again.
                    if let Some(changed) = this.sidebar.settle(&snapshot, saved) {
                        if changed {
                            this.save_sidebar(cx);
                        } else {
                            this.sidebar_saves.settled();
                        }
                        // First sightings and removals come from the file.
                        this.inbox_source = None;
                        this.sync_sidebar(cx);
                        cx.notify();
                    }
                });
                return;
            }
        })
        .detach();
    }

    /// The window, the vault or the app closes: the last chance for a state
    /// that is still unread or whose latest save has not succeeded. Quit waits
    /// for this only as long as for any other observer.
    pub(super) fn finish_sidebar(&mut self, cx: &App) -> Task<()> {
        let path = self.sidebar_path.as_deref();
        let Some(last) = path.and_then(|path| self.sidebar.close(path, &self.sidebar_saves)) else {
            return Task::ready(());
        };
        self.sidebar_path = None;
        cx.background_executor().spawn(async move { last.commit() })
    }

    pub(super) fn note_opened(&mut self, cx: &mut Context<Self>) {
        if self.pane.current_rel.is_empty() {
            return;
        }
        if self.single_file
            && self.vault.inventory_scanned
            && !self
                .vault
                .notes
                .iter()
                .any(|note| note.path == self.pane.current_rel)
        {
            let parent = Path::new(&self.pane.current_rel)
                .parent()
                .unwrap_or(Path::new(""));
            self.load_quick_folder(okilum_core::vault::note_path(parent), cx);
        }
        self.load_sidebar_state(cx);
        let rel = self.pane.current_rel.clone();
        if self.sidebar.record_open(&rel, reader_sidebar::now()) {
            self.save_sidebar(cx);
        }
    }

    /// Switch sidebar state to the current root before anything records into
    /// it. Only the very first load keeps opens recorded before it.
    pub(super) fn load_sidebar_state(&mut self, cx: &App) {
        let path = self
            .session_directory
            .as_ref()
            .map(|directory| reader_sidebar::State::path(directory, &self.vault_root));
        if path == self.sidebar_path {
            return;
        }
        let first = self.sidebar_path.is_none();
        self.finish_sidebar(cx).detach();
        let mut state = path
            .as_deref()
            .map(reader_sidebar::State::open)
            .unwrap_or_default();
        if first {
            for (rel, at) in self.sidebar.recent.iter().rev() {
                if !state.recent.iter().any(|(p, _)| p == rel) {
                    state.record_open(rel, *at);
                }
            }
        }
        self.clear_open_vault_notes();
        self.sidebar = state;
        self.sidebar_path = path;
        self.sidebar_saves = Arc::default();
        self.workbench_scroll = ScrollHandle::new();
        self.inbox.clear();
        self.inbox_source = None;
        self.inbox_opened = None;
        self.recent_expanded = false;
        self.tree_revealed.clear();
    }

    /// Show hidden files (#395): per root, remembered with the sidebar.
    pub(super) fn toggle_hidden_files(&mut self, cx: &mut Context<Self>) {
        self.sidebar.show_hidden = !self.sidebar.show_hidden;
        self.sidebar
            .chose(reader_sidebar::recovery::Choice::Hidden, "");
        self.tree.set_show_hidden(self.sidebar.show_hidden);
        self.tree_revealed.clear();
        self.save_sidebar(cx);
        cx.notify();
    }

    pub(super) fn toggle_pin(&mut self, path: &str, cx: &mut Context<Self>) {
        self.sidebar.toggle_pin(path);
        self.save_sidebar(cx);
        cx.notify();
    }

    pub(super) fn toggle_section(
        &mut self,
        section: reader_sidebar::Section,
        cx: &mut Context<Self>,
    ) {
        self.sidebar.toggle_section(section);
        self.save_sidebar(cx);
        cx.notify();
    }

    /// Load this root's sidebar state and recompute Inbox when the published
    /// inventory changes. Birth times are read off the UI thread.
    pub(super) fn sync_sidebar(&mut self, cx: &mut Context<Self>) {
        if self.single_file {
            return;
        }
        self.load_sidebar_state(cx);
        self.refresh_agents_offer(cx);
        self.refresh_logs_offer(cx);
        self.refresh_tree_rules(cx);
        if self.tree.show_hidden() != self.sidebar.show_hidden {
            self.tree.set_show_hidden(self.sidebar.show_hidden);
            self.tree_revealed.clear();
        }
        if !self.vault.inventory_complete
            || self
                .inbox_source
                .as_ref()
                .is_some_and(|source| Arc::ptr_eq(source, &self.vault))
        {
            return;
        }
        self.inbox_source = Some(self.vault.clone());
        self.inbox_scan = self.inbox_scan.wrapping_add(1);
        let scan = self.inbox_scan;
        let vault = self.vault.clone();
        let sidebar = self.sidebar_path.clone();
        let mut first_seen = self.sidebar.first_seen.clone();
        let baseline = self.sidebar.baseline_taken;
        cx.spawn(async move |this, cx| {
            let compute_vault = vault.clone();
            let (items, first_seen) = cx
                .background_executor()
                .spawn(async move {
                    let items = reader_sidebar::inbox::inventory(
                        &compute_vault,
                        &mut first_seen,
                        baseline,
                        sidebar.as_deref(),
                    );
                    (items, first_seen)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // A newer inventory superseded this computation.
                if this.inbox_scan != scan
                    || !this
                        .inbox_source
                        .as_ref()
                        .is_some_and(|source| Arc::ptr_eq(source, &vault))
                {
                    return;
                }
                let inbox_changed =
                    this.inbox != items || this.inbox_ready_root.as_ref() != Some(&this.vault_root);
                this.inbox = items;
                if this.inbox_ready_root.as_ref() != Some(&this.vault_root) {
                    // Rows above the tree changed height; place the current
                    // note again once per root.
                    this.inbox_ready_root = Some(this.vault_root.clone());
                    this.tree_revealed.clear();
                }
                this.sidebar.first_seen = first_seen;
                this.sidebar.baseline_taken = true;
                this.sidebar.prune(&vault);
                this.save_sidebar(cx);
                if inbox_changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The left sidebar is the folder tree only (#1508): root folders and
    /// files sit directly under the sidebar header, with no Folders row that
    /// could fold the whole root away (#1512, #1474). Recent / Pinned live in
    /// the title bar. `vault` is what the vault is called in Inbox locations
    /// (#1327).
    pub(super) fn sidebar_items_named(&self, _vault: &str) -> Vec<SideItem> {
        use okilum_shell_text::reader_sidebar_tree_items_ui::{
            build_sidebar_tree_items, SidebarCreation, SidebarRename, SidebarTreeItemsInput,
        };
        #[cfg(any(unix, windows))]
        let creation = self.creation.as_ref().map(|create| SidebarCreation {
            folder: &create.folder,
            directory: create.directory,
            input: create.input.clone(),
            templates: create.templates.as_ref(),
            selected_template: create.selected_template.as_deref(),
        });
        #[cfg(any(unix, windows))]
        let renaming = self.renaming.as_ref().map(|rename| SidebarRename {
            in_header: rename.in_header,
            path: &rename.path,
            input: rename.input.clone(),
            error: rename.error.as_deref(),
        });
        let authoritative_draft = self
            .current_draft()
            .and_then(|folder| reader_untitled::authoritative_document_name(&folder));
        build_sidebar_tree_items(SidebarTreeItemsInput {
            tree_rows: &self.tree.rows,
            hints: !self.vault.notes.is_empty(),
            draft_title: self.pane.draft_title.as_ref(),
            authoritative_draft_path: authoritative_draft.as_deref(),
            #[cfg(any(unix, windows))]
            scope: self.tree.scope(),
            #[cfg(any(unix, windows))]
            creation,
            #[cfg(any(unix, windows))]
            renaming,
        })
    }

    pub(super) fn sync_tree(&mut self) {
        if !self
            .tree_source
            .as_ref()
            .is_some_and(|source| Arc::ptr_eq(source, &self.vault))
        {
            let same_root = self
                .tree_source
                .as_ref()
                .is_some_and(|source| source.root == self.vault.root);
            let listing = self.tree_listing.take().and_then(|(source, listing)| {
                std::ptr::eq(source.as_ptr(), Arc::as_ptr(&self.vault)).then_some(*listing)
            });
            self.tree
                .refresh_from_vault(&self.vault_root, &self.vault, listing);
            self.tree_sticky.clear();
            self.tree_earlier_roots.clear();
            self.tree_source = Some(self.vault.clone());
            // Reconciliation must not re-center a tree the user already scrolled.
            if !same_root || self.tree.cursor.is_none() {
                self.tree_revealed.clear();
            }
            // Titles belong to this inventory and root.
            if !same_root {
                Arc::make_mut(&mut self.backlink_titles).clear();
            }
            self.pane.backlinks_expanded.clear();
            // Collapsed cards are shorter: the list measures them again.
            self.backlinks_list.remeasure();
        }
        self.tree.set_titles(self.backlink_titles.clone());
        let selected = self.selected_file().to_owned();
        #[cfg(any(unix, windows))]
        let selected = self
            .creation
            .as_ref()
            .map_or(selected, |create| create.folder.clone());
        #[cfg(any(unix, windows))]
        let selected = self
            .renaming
            .as_ref()
            .map_or(selected, |rename| rename.path.clone());
        if self.tree_revealed != selected {
            // Another note is open: the index row's explicit entry is over.
            if self
                .tree_index_entry
                .as_ref()
                .is_some_and(|entry| *entry == self.tree_revealed && entry != self.selected_file())
            {
                self.tree_index_entry = None;
            }
            // An inline rename edits the row itself, whatever stands for it.
            let note = selected == self.selected_file();
            #[cfg(any(unix, windows))]
            let note = note && self.renaming.is_none();
            if note {
                self.follow_open_note_in_tree(&selected);
                return;
            }
            self.tree_revealed = selected.clone();
            if let Some(ix) = self.tree.reveal(&selected) {
                self.scroll_tree_to(ix);
            }
        }
    }

    /// The folder row that stands for `note` in the tree (#1512): `note` is
    /// that folder's index note and was not opened from its own row. The
    /// root and a project's own folder have no row; their index stays itself.
    pub(super) fn tree_index_folder(&self, note: &str) -> Option<String> {
        if self.tree_index_entry.as_deref() == Some(note) {
            return None;
        }
        let (folder, _) = note.rsplit_once('/')?;
        (folder != self.tree.scope() && self.tree.is_index_note(note)).then(|| folder.to_owned())
    }

    /// The tree row highlighted as the open note (#1512).
    pub(super) fn tree_current(&self) -> String {
        let current = self.selected_file();
        self.tree_index_folder(current)
            .unwrap_or_else(|| current.to_owned())
    }

    /// After revealing `note` (row `ix`), select its folder instead when the
    /// folder stands for it (#1512).
    pub(super) fn select_index_folder(&mut self, note: &str, ix: Option<usize>) -> Option<usize> {
        match (ix, self.tree_index_folder(note)) {
            (Some(_), Some(folder)) => {
                self.tree.cursor = Some(folder);
                self.tree.cursor_index()
            }
            _ => ix,
        }
    }

    /// Breadcrumb target (#366): show the tree and select
    /// `path`; a folder is also expanded, the current note is revealed.
    ///
    /// Pinned, Recent and Now folders land here too (#4003), so the tree has
    /// to become visible from wherever the request came: a vault project's
    /// workspace has no folder browser (leave it, as Files does), and an
    /// auto-hidden left panel shows only as an edge reveal.
    pub(super) fn reveal_in_tree(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_navigation.active.is_some() {
            self.leave_vault_project(window, cx);
        }
        self.tree.clear_selection();
        self.resizing_panel = None;
        self.sidebar.left_mode = reader_sidebar::LeftMode::Tree;
        self.sidebar.files_revealed = true;
        self.panels.open(reader_layout::Panel::Notes);
        if self.panels.auto_hide_left {
            self.panels.reveal_panel(reader_layout::DockPanelId::Vault);
        }
        if self
            .sidebar
            .collapsed
            .remove(&reader_sidebar::Section::Folders)
        {
            self.save_sidebar(cx);
        }
        self.sync_tree();
        if self.tree.reveal(path).is_some() {
            if self
                .tree
                .cursor_index()
                .map(|ix| &self.tree.rows[ix])
                .is_some_and(|row| {
                    row.kind == okilum_core::vault::EntryKind::Directory && !row.expanded
                })
            {
                self.expand_tree_folder(path, true, cx);
            }
            if let Some(ix) = self.tree.cursor_index() {
                self.scroll_tree_to(ix);
            }
        } else if self.vault.nested_boundary(path).is_some() {
            let folders = Path::new(path)
                .ancestors()
                .skip(1)
                .map(okilum_core::vault::note_path)
                .take_while(|folder| self.vault.nested_boundary(folder).is_some())
                .collect::<Vec<_>>();
            if !folders.is_empty() {
                self.load_nested_tree_folders(
                    folders.into_iter().rev().collect(),
                    Some(path.to_owned()),
                    cx,
                );
            }
        }
        self.tree_focus.focus(window, cx);
        cx.notify();
    }

    /// Folder link target (#4534): reuse [`Self::reveal_in_tree`] for visible
    /// vault folders, open the tree at its top for the vault root (`""`), and
    /// show an accurate notice when a folder is hidden or not yet in the tree.
    pub(super) fn reveal_folder_link(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.link_notice = None;
        self.pane.link_choices.clear();
        if path.is_empty() {
            if self.project_navigation.active.is_some() {
                self.leave_vault_project(window, cx);
            }
            self.tree.clear_selection();
            self.resizing_panel = None;
            self.sidebar.left_mode = reader_sidebar::LeftMode::Tree;
            self.sidebar.files_revealed = true;
            self.panels.open(reader_layout::Panel::Notes);
            if self.panels.auto_hide_left {
                self.panels.reveal_panel(reader_layout::DockPanelId::Vault);
            }
            if self
                .sidebar
                .collapsed
                .remove(&reader_sidebar::Section::Folders)
            {
                self.save_sidebar(cx);
            }
            self.sync_tree();
            self.tree.cursor = None;
            self.scroll_tree_to(0);
            self.tree_focus.focus(window, cx);
            cx.notify();
            return;
        }
        self.sync_tree();
        if self.tree.hidden_by_preference(path) {
            self.link_notice = Some("This folder is hidden from the tree.".into());
            cx.notify();
            return;
        }
        if !self.tree.contains(path) && self.vault.nested_boundary(path).is_none() {
            let notice = if okilum_core::vault::service_path(Path::new(path))
                || okilum_core::vault_conventions::hidden(path)
            {
                "This folder is hidden from the tree."
            } else {
                "This folder is not in the tree yet."
            };
            self.link_notice = Some(notice.into());
            cx.notify();
            return;
        }
        self.reveal_in_tree(path, window, cx);
    }

    pub(super) fn tree_return(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Return retains inline rename for notes/folders. Attachments cannot
        // be renamed here, so activate their viewer instead of refusing it.
        let attachment = self.tree.selected_paths().len() <= 1
            && self.tree.cursor_index().is_some_and(|index| {
                self.tree.rows[index].kind == okilum_core::vault::EntryKind::Attachment
            });
        if attachment {
            self.tree_key(TreeKey::Open, window, cx);
        } else {
            #[cfg(any(unix, windows))]
            self.rename_tree_note(window, cx);
            #[cfg(not(any(unix, windows)))]
            self.tree_key(TreeKey::Open, window, cx);
        }
    }

    pub(super) fn tree_key(&mut self, key: TreeKey, window: &mut Window, cx: &mut Context<Self>) {
        self.tree_typeahead.reset();
        self.tree.clear_selection();
        let previous_cursor = self.tree.cursor.clone();
        let lazy_folder = if matches!(key, TreeKey::Right | TreeKey::ExpandSubtree) {
            self.tree.cursor_folder()
        } else {
            None
        };
        let tree = &mut self.tree;
        match key {
            TreeKey::Down => tree.step(1),
            TreeKey::Up => tree.step(-1),
            TreeKey::Right => tree.right(),
            TreeKey::Left => tree.left(),
            TreeKey::ExpandSubtree | TreeKey::CollapseSubtree => {
                if let Some(folder) = tree.cursor_folder() {
                    tree.cursor = Some(folder.clone());
                    tree.set_subtree(&folder, key == TreeKey::ExpandSubtree);
                }
            }
            TreeKey::Open => {
                if let Some(ix) = tree.cursor_index() {
                    let row = tree.rows[ix].clone();
                    self.activate_tree_row(&row, window, cx);
                }
            }
        }
        if key != TreeKey::Open && self.tree.cursor != previous_cursor {
            self.follow_tree_preview(window, cx);
        }
        if let Some(folder) = lazy_folder {
            self.load_tree_folder(folder, cx);
        }
        if let Some(ix) = self.tree.cursor_index() {
            self.scroll_tree_to(ix);
        }
        cx.notify();
    }

    /// ⌥-click and the folder context menu (#410).
    pub(super) fn set_folder_subtree(
        &mut self,
        path: &str,
        expand: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tree = &mut self.tree;
        tree.cursor = Some(path.to_owned());
        tree.set_subtree(path, expand);
        if expand {
            self.load_tree_folder(path.to_owned(), cx);
        }
        self.tree_focus.focus(window, cx);
        cx.notify();
    }

    /// Whether `position` is in the tree's empty space under its `rows`.
    fn tree_space_below_rows(&self, position: Point<Pixels>, rows: usize) -> bool {
        let scroll = self.tree_scroll.0.borrow();
        let bounds = scroll.base_handle.bounds();
        let end = bounds.top() + scroll.base_handle.offset().y + px(TREE_ROW_HEIGHT * rows as f32);
        bounds.contains(&position) && position.y >= end
    }

    /// Type-ahead jump to the next matching visible folder or file (#4540).
    pub(super) fn tree_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree_focus.is_focused(window)
            || window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
        {
            return;
        }
        #[cfg(any(unix, windows))]
        if self.renaming.is_some() || self.creation.is_some() {
            return;
        }
        if event.keystroke.key == "space" && event.keystroke.modifiers == Modifiers::shift() {
            if self.scroll_tree_open_read(-1., cx) {
                cx.stop_propagation();
            }
            return;
        }
        let Some(text) = okilum_shell_kit::tree_typeahead::printable_key_text(&event.keystroke)
        else {
            return;
        };
        let now = cx.background_executor().now();
        let Some((prefix, advance)) = self.tree_typeahead.push(text, now) else {
            return;
        };
        let Some(ix) = okilum_shell_kit::tree_typeahead::find_tree_match(
            &self.tree.rows,
            self.tree.cursor_index(),
            prefix,
            advance,
        ) else {
            return;
        };
        self.tree.clear_selection();
        self.tree.cursor = Some(self.tree.rows[ix].path.clone());
        self.scroll_tree_to(ix);
        cx.stop_propagation();
        cx.notify();
    }

    /// Nothing selected in the tree: New note / New folder then create in
    /// the root (Esc in the tree, a click on its empty space; #1512). The
    /// open note keeps its highlight.
    pub(super) fn clear_tree_selection(&mut self, cx: &mut Context<Self>) {
        self.tree_typeahead.reset();
        self.tree.clear_selection();
        if self.tree.cursor.take().is_some() {
            self.tree_revealed = self.selected_file().to_owned();
            cx.notify();
        }
    }

    /// Sidebar header «Collapse all» (#410): folds every folder; the root
    /// entries stay listed (#1512).
    pub(super) fn collapse_folders(&mut self, cx: &mut Context<Self>) {
        self.tree.collapse_all();
        cx.notify();
    }

    /// Document toolbar «Reveal in sidebar» (#1756): only the path to the
    /// open note stays expanded, and the note is selected; a folder's index
    /// note selects its folder unless it was opened from its own row (#1512).
    pub(super) fn focus_current_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.selected_file().to_owned();
        if current.is_empty() {
            return;
        }
        self.sync_tree();
        if !self.tree.can_reveal(&current) {
            if self.vault.nested_boundary(&current).is_some() {
                self.tree.collapse_all();
                self.reveal_in_tree(&current, window, cx);
            }
            return;
        }
        self.resizing_panel = None;
        self.sidebar.left_mode = reader_sidebar::LeftMode::Tree;
        self.sidebar.files_revealed = true;
        self.panels.open(reader_layout::Panel::Notes);
        if self
            .sidebar
            .collapsed
            .remove(&reader_sidebar::Section::Folders)
        {
            self.save_sidebar(cx);
        }
        let ix = self.tree.focus(&current);
        if let Some(ix) = self.select_index_folder(&current, ix) {
            self.scroll_tree_to(ix);
        }
        self.tree_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn activate_tree_row(
        &mut self,
        row: &reader_tree::Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use okilum_core::vault::EntryKind;
        self.tree_preview.close();
        let tree = &mut self.tree;
        tree.cursor = Some(row.path.clone());
        match row.kind {
            EntryKind::Directory => {
                // A double click or Enter on a folder row (#1099, #1512): a
                // collapsed folder expands and opens its index note, an
                // expanded one collapses and its index stays open. The
                // selection stays on the folder either way. One click only
                // selects; the chevron only toggles.
                let expanded = self
                    .tree
                    .rows
                    .iter()
                    .find(|r| r.path == row.path)
                    .map_or(row.expanded, |r| r.expanded);
                if expanded {
                    self.expand_tree_folder(&row.path, false, cx);
                    // An index row hidden by the collapse hands the
                    // highlight to its folder.
                    let inside = format!("{}/", row.path);
                    if self
                        .tree_index_entry
                        .as_ref()
                        .is_some_and(|entry| entry.starts_with(&inside))
                    {
                        self.tree_index_entry = None;
                    }
                } else {
                    self.expand_tree_folder(&row.path, true, cx);
                    match reader_tree::folder_index(&row.path, &self.vault.entries) {
                        reader_tree::FolderIndex::One(index) => {
                            self.tree_index_entry = None;
                            if self.selected_file() != index {
                                self.open_note(&index, None, window, cx);
                            }
                        }
                        reader_tree::FolderIndex::Several => {
                            self.link_notice = Some(
                                "This folder has more than one index note, so none was opened."
                                    .into(),
                            );
                        }
                        reader_tree::FolderIndex::None => {}
                    }
                }
                self.tree.cursor = Some(row.path.clone());
            }
            EntryKind::Markdown => {
                // The index row itself: that row, not its folder, stays
                // selected for this open (#1512).
                self.tree_index_entry = row.index.then(|| row.path.clone());
                self.open_selected_note(&row.path, None, None, window, cx);
            }
            EntryKind::Attachment => {
                self.preview_file(&row.path, window, cx);
            }
        }
        // Tree activation keeps keyboard navigation/rename in the navigator.
        // Async document replacement only transfers focus from the old content.
        self.tree_focus.focus(window, cx);
        if row.kind != EntryKind::Directory {
            self.dismiss_sidebar_after_selection(window, cx);
        }
        cx.notify();
    }

    /// One click on a folder row, its name or its icon (#1512): select the
    /// folder and nothing else. It does not expand, collapse or open the
    /// folder's index; a double click does that (`activate_tree_row`).
    fn select_tree_folder(
        &mut self,
        row: &reader_tree::Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_preview.close();
        self.tree.cursor = Some(row.path.clone());
        self.tree_focus.focus(window, cx);
        cx.notify();
    }

    /// Expand or collapse a folder row, nothing else (the chevron, #1099):
    /// no note opens and the selection stays where it is (#1512).
    fn toggle_tree_folder(
        &mut self,
        row: &reader_tree::Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_preview.close();
        self.expand_tree_folder(&row.path, !row.expanded, cx);
        self.tree_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn expand_tree_folder(&mut self, path: &str, expand: bool, cx: &mut Context<Self>) {
        self.tree.set_expanded(path, expand);
        if expand {
            self.load_tree_folder(path.to_owned(), cx);
        }
    }

    fn load_tree_folder(&mut self, folder: String, cx: &mut Context<Self>) {
        if self.single_file {
            self.load_quick_folder(folder, cx);
        } else if self.vault.nested_boundary(&folder).is_some() {
            self.load_nested_tree_folders(vec![folder], None, cx);
        }
    }

    /// What the sidebar name's menu offers (#1512): the vault's own menu, or
    /// the project's inside a project. Vault settings needs a vault.
    pub(super) fn sidebar_name_menu(&self) -> Vec<SidebarNameItem> {
        if self.project_navigation.active.is_some() {
            return vec![
                SidebarNameItem::SwitchProject,
                SidebarNameItem::ChangeProjectIcon,
                SidebarNameItem::RevealProject,
                SidebarNameItem::LeaveProject,
            ];
        }
        let mut items = vec![SidebarNameItem::SwitchVault, SidebarNameItem::RevealVault];
        if !self.single_file {
            items.push(SidebarNameItem::VaultSettings);
        }
        items
    }

    /// Sidebar modes and file actions. A standalone file or project may
    /// still have its own header menu; the vault menu is in the toolbar.
    pub(super) fn render_sidebar_header(
        &self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_component::menu::PopupMenuItem;
        use okilum_shell_kit::reader_sidebar_header_ui::{
            render_sidebar_header, HeaderContextMenuFn, HeaderDropWrap, HeaderMenuFn,
            SidebarHeaderActionView, SidebarHeaderProps,
        };
        let project = self.project_navigation.active.clone();
        let title: SharedString = match &project {
            Some(project) => project.name.clone().into(),
            None if self.scratch_storage => "Drafts".into(),
            None if self.single_file => vault_name::shown(&self.vault_root, cx).into(),
            None => "".into(),
        };
        let has_name_menu = self.single_file || project.is_some();
        let avatar = project.as_ref().map(|project| {
            okilum_shell_kit::project_avatar::project_avatar(project, SIDEBAR_AVATAR, cx)
                .into_any_element()
        });
        let areas = self.shows_areas() || self.sidebar_undecided();
        let modes_visible = !self.single_file && project.is_none() && !areas;
        let modes_inline = modes_visible && width >= 260.;
        let actions = if areas {
            &SidebarAction::ALL[..0]
        } else if self.read_only {
            &SidebarAction::ALL[3..]
        } else if project.is_none() {
            &SidebarAction::ALL[..0]
        } else {
            SidebarAction::available()
        };
        let room = width - 24. - 2. * SIDEBAR_NAME_GAP - if modes_inline { 132. } else { 0. };
        let name = if has_name_menu {
            okilum_shell_kit::reader_chrome::toolbar_text_width(
                &title,
                FontWeight::SEMIBOLD,
                window,
            ) + SIDEBAR_NAME_CHROME
        } else {
            0.
        };
        let visible = if modes_inline {
            0
        } else {
            sidebar_visible_actions(room, name, actions)
        };
        let overflow = !modes_inline && visible < actions.len();
        let row_empty =
            !has_name_menu && project.is_none() && !modes_inline && visible == 0 && !overflow;
        let show_hidden = self.sidebar.show_hidden;
        let reader = cx.entity().downgrade();
        let name_items = self.sidebar_name_menu();
        let menu_root = project
            .as_ref()
            .map_or_else(|| self.vault_root.clone(), |p| p.folder.clone());
        let menu_reader = reader.clone();
        use okilum_shell_text::reader_sidebar_name_menu_ui::{
            build_sidebar_name_menu, SidebarNameMenuHooks,
        };
        let name_hooks = SidebarNameMenuHooks {
            on_reveal: Rc::new(move |root, window, cx| reader_files::reveal(&root, window, cx)),
            on_vault_settings: Rc::new({
                let menu_reader = menu_reader.clone();
                move |cx| reader_settings::show_vault(Some(menu_reader.clone()), cx)
            }),
            on_switch_project: Rc::new({
                let reader = reader.clone();
                move |window, cx| {
                    let _ = reader.update(cx, |this, cx| this.toggle_project_switcher(window, cx));
                }
            }),
            on_leave_project: Rc::new({
                let reader = reader.clone();
                move |window, cx| {
                    let _ = reader.update(cx, |this, cx| this.leave_vault_project(window, cx));
                }
            }),
            on_change_project_icon: Rc::new({
                let reader = reader.clone();
                move |window, cx| {
                    let _ = reader.update(cx, |this, cx| {
                        if let Some(project) = this.project_navigation.active.clone() {
                            this.open_project_icon_dialog(project, window, cx)
                        }
                    });
                }
            }),
        };
        let name_items = name_items.clone();
        let name_menu: HeaderMenuFn = Rc::new(move |menu, window, cx| {
            build_sidebar_name_menu(
                menu,
                &name_items,
                menu_root.clone(),
                &name_hooks,
                |menu, window, cx| reader_vaults::menu(menu, menu_reader.clone(), window, cx),
                window,
                cx,
            )
        });
        let action_view = |action: SidebarAction| {
            let toggled = action == SidebarAction::ShowHidden && show_hidden;
            let reader = reader.clone();
            SidebarHeaderActionView {
                id: action.id(),
                icon: action.icon(show_hidden),
                tooltip: sidebar_action_tooltip(action, cx),
                selected: toggled,
                on_click: Rc::new(move |window, cx| {
                    let _ = reader.update(cx, |this, cx| {
                        run_sidebar_action(action, this, window, cx);
                    });
                }),
            }
        };
        let visible_actions: Vec<_> = actions[..visible].iter().map(|&a| action_view(a)).collect();
        let spilled: Vec<SidebarAction> = actions[visible..].to_vec();
        let spill_reader = reader.clone();
        let overflow_menu: HeaderMenuFn = Rc::new(move |menu, _, _| {
            spilled.iter().fold(menu, |menu, &action| {
                let toggled = action == SidebarAction::ShowHidden && show_hidden;
                menu.item(
                    PopupMenuItem::new(action.label())
                        .checked(toggled)
                        .action(sidebar_action_box(action))
                        .on_click(sidebar_action_click(spill_reader.clone(), action)),
                )
            })
        });
        let in_vault = project.is_none() && !self.read_only;
        #[cfg(any(unix, windows))]
        let drop_root = self.vault_root.clone();
        let header_reader = reader.clone();
        let wrap_header_drop: HeaderDropWrap = Rc::new(move |row| {
            #[cfg(any(unix, windows))]
            if in_vault {
                return reader_move_picker::drop_target(
                    row,
                    reader.clone(),
                    drop_root.clone(),
                    String::new(),
                );
            }
            #[cfg(not(any(unix, windows)))]
            let _ = in_vault;
            row
        });
        let header_context_menu: HeaderContextMenuFn = Rc::new(move |menu| {
            if !in_vault || !cfg!(any(unix, windows)) {
                return menu;
            }
            let item = |label: &'static str, directory: bool| {
                let reader = header_reader.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = reader.update(cx, |this, cx| {
                        #[cfg(any(unix, windows))]
                        if directory {
                            this.new_folder(Some(""), window, cx);
                        } else {
                            this.new_note(Some(""), window, cx);
                        }
                        #[cfg(not(any(unix, windows)))]
                        let _ = (this, directory, window, cx);
                    });
                })
            };
            menu.item(item("New note in vault root", false))
                .when(actions.contains(&SidebarAction::NewFolder), |menu| {
                    menu.item(item("New folder in vault root", true))
                })
        });
        let left_modes_inline = modes_inline.then(|| self.render_left_modes(cx));
        let left_modes_stacked =
            (!modes_inline && modes_visible).then(|| self.render_left_modes(cx));
        let name_tooltip = project.as_ref().map_or_else(
            || vault_name::path_tooltip(&self.vault_root),
            |_| title.to_string(),
        );
        let now_offer = (modes_visible
            && !self.showing_now_feed()
            && self.sidebar.offer_now(
                self.workbench_ready
                    .as_ref()
                    .is_some_and(|index| index.view.suggest_now),
            ))
        .then(|| self.render_now_offer(cx));
        render_sidebar_header(
            SidebarHeaderProps {
                width,
                title,
                has_name_menu,
                avatar,
                modes_visible,
                modes_inline,
                row_empty,
                name_tooltip,
                name_menu,
                visible_actions,
                overflow_menu,
                has_overflow: overflow,
                left_modes_inline,
                left_modes_stacked,
                now_offer,
                wrap_header_drop,
                header_context_menu,
            },
            window,
            cx,
        )
    }
    /// Whether the left panel currently hosts the Notes sidebar (not a project
    /// workspace). Shared between `render_sidebar`, `side_panel`, and
    /// `OpenDraftsView` so the Open / Drafts section appears only where the
    /// Notes sidebar itself is shown.
    pub(super) fn shows_notes_sidebar(&self) -> bool {
        self.project_navigation.active.is_none()
    }

    /// `![alt](relative path)` → `![alt](file:///abs%20path)` via resolve_asset.
    pub(super) fn render_sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.shows_notes_sidebar() {
            return div().into_any_element();
        }
        let content = if self.shows_areas() {
            self.render_areas(window, cx)
        } else if self.sidebar_undecided() {
            div().into_any_element()
        } else {
            let tree = self.render_tree(window, cx);
            self.with_areas_footer(tree, cx)
        };
        okilum_shell_kit::reader_sidebar_shell_ui::render_sidebar_shell(
            self.contextual_offer_slot(cx),
            None,
            content,
            self.render_sync_offer(cx),
            self.render_contextual_offer(cx),
        )
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn render_sync_offer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.single_file
            || self.sidebar.sync_offer_answered
            || reader_features::enabled(reader_features::Feature::Sync, cx)
            || !self
                .loading
                .as_ref()
                .is_some_and(|load| !load.active && load.limited_external_refresh)
        {
            return None;
        }
        let note = self.selected_file();
        let note = (!note.is_empty()).then(|| note.to_owned());
        let session_directory = self.session_directory.clone();
        let reader = cx.entity().downgrade();
        Some(okilum_shell_kit::reader_sync_offer_ui::render_sync_offer(
            okilum_shell_kit::reader_sync_offer_ui::SyncOfferProps {
                vault_root: self.vault_root.clone(),
                drafts_home: crate::reader_untitled::home(),
                on_setup_sync: Rc::new({
                    let reader = reader.clone();
                    move |window, cx| {
                        let _ = reader.update(cx, |this, cx| {
                            this.answer_sync_offer(cx);
                            reader_settings::show_sync(window, cx);
                        });
                    }
                }),
                on_dismiss: Rc::new(move |cx| {
                    let _ = reader.update(cx, |this, cx| this.answer_sync_offer(cx));
                }),
                open_local_copy: Rc::new(move |root, setup_sync, cx| {
                    crate::reader_vaults::open_local_working_copy(
                        root,
                        note.clone(),
                        session_directory.clone(),
                        setup_sync,
                        cx,
                    )
                }),
            },
            cx,
        ))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn render_sync_offer(&self, _: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn answer_sync_offer(&mut self, cx: &mut Context<Self>) {
        self.sidebar.sync_offer_answered = true;
        self.save_sidebar(cx);
        cx.notify();
    }

    /// docs/design/reader.md §Sidebar: the real folder hierarchy only
    /// (#335, #1508); Recent and Pinned live in the title bar.
    fn render_tree(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.project_navigation.active.is_some() {
            return div().into_any_element();
        }
        use gpui_component::menu::PopupMenuItem;
        let entity = cx.entity().downgrade();
        let tree = &self.tree;
        let items = self.sidebar_items_named(&vault_name::shown(&self.vault_root, cx));
        // A folder's index note opened through the folder lights the folder.
        let tree_current = self.tree_current();
        // The selection stays visible when the tree loses focus: New note /
        // New folder go next to it, so it must never be invisible (#1512).
        let tree_focused = self.tree_focus.is_focused(window);
        let cursor = tree.cursor.clone();
        let selection = tree.selected_paths();
        let published_root = self.vault_root.clone();
        let published_generation = self.watcher_generation;
        let rules_root = self.vault_root.clone();
        use okilum_shell_text::reader_sidebar_tree_row_ui::{SidebarTreeRowHost, SidebarTreeRowOp};
        let palette = brand::palette(cx);
        let tokens = brand::reader_palette(cx);
        let pinned: Rc<std::collections::BTreeSet<String>> =
            Rc::new(self.sidebar.pinned.iter().cloned().collect());
        let selection: Rc<std::collections::BTreeSet<String>> =
            Rc::new(selection.into_iter().collect());
        // Every row action is bound to the inventory it was rendered from.
        let act =
            move |entity: &WeakEntity<Reader>,
                  window: &mut Window,
                  cx: &mut App,
                  f: &dyn Fn(&mut Reader, &mut Window, &mut Context<Reader>)| {
                if let Some(e) = entity.upgrade() {
                    e.update(cx, |this, cx| {
                        if this.vault_root == published_root
                            && this.watcher_generation == published_generation
                        {
                            f(this, window, cx)
                        }
                    });
                }
            };
        let act = Rc::new(act);
        #[cfg(any(unix, windows))]
        let drag_root = (!self.read_only).then(|| self.vault_root.clone());
        let dispatch = {
            let act = act.clone();
            let entity = entity.clone();
            Rc::new(
                move |op: SidebarTreeRowOp, window: &mut Window, cx: &mut App| {
                    act(&entity, window, cx, &|this, window, cx| match &op {
                        SidebarTreeRowOp::TogglePin(path) => this.toggle_pin(path, cx),
                        SidebarTreeRowOp::ChooseCreationTemplate(value) => {
                            this.choose_creation_template(value.clone(), window, cx)
                        }
                        SidebarTreeRowOp::ChooseCreationFolder => {
                            this.choose_creation_folder(window, cx)
                        }
                        SidebarTreeRowOp::TreeRowClick {
                            row,
                            directory,
                            control_or_platform,
                            shift,
                            alt_deep,
                            click_count,
                        } => {
                            if *control_or_platform || *shift {
                                this.tree
                                    .select_click(&row.path, *control_or_platform, *shift);
                                this.tree_focus.focus(window, cx);
                                cx.notify();
                                return;
                            }
                            this.tree.select_click(&row.path, false, false);
                            if *alt_deep {
                                this.set_folder_subtree(&row.path, !row.expanded, window, cx);
                            } else if *directory {
                                match click_count {
                                    1 => this.select_tree_folder(row, window, cx),
                                    2 => this.activate_tree_row(row, window, cx),
                                    _ => {}
                                }
                            } else {
                                this.activate_tree_row(row, window, cx)
                            }
                        }
                        SidebarTreeRowOp::OpenNewProject(folder) => {
                            this.open_new_project_dialog(Some(folder.clone()), window, cx)
                        }
                        SidebarTreeRowOp::SetFolderSubtree { folder, expand } => {
                            this.set_folder_subtree(folder, *expand, window, cx)
                        }
                        SidebarTreeRowOp::CreateInFolder { folder, directory } => {
                            if *directory {
                                this.new_folder(Some(folder), window, cx);
                            } else {
                                this.new_note(Some(folder), window, cx);
                            }
                        }
                    })
                },
            )
        };
        let folder_drop_target = {
            let entity = entity.clone();
            Rc::new(move |row: Stateful<Div>, root: PathBuf, folder: String| {
                reader_move_picker::drop_target(row, entity.clone(), root, folder)
            })
        };
        let toggle_disclosure = {
            let entity = entity.clone();
            Rc::new(
                move |row: &okilum_shell_kit::reader_tree::Row,
                      _event: &ClickEvent,
                      window: &mut Window,
                      cx: &mut App| {
                    let _ = entity.update(cx, |this, cx| this.toggle_tree_folder(row, window, cx));
                },
            )
        };
        let rules_badge = {
            let entity = entity.clone();
            let root = rules_root.clone();
            let generation = published_generation;
            Rc::new(move |path: String| {
                reader_tree_rules::badge(path, entity.clone(), root.clone(), generation)
                    .into_any_element()
            })
        };
        let file_row = Rc::new(
            move |row: Stateful<Div>,
                  root: &Path,
                  preview: okilum_shell_kit::quick_open::NavEntry,
                  ix: usize,
                  menu,
                  preview_enabled| {
                reader_recent::list_hover(row, root, preview)
                    .segment(ix)
                    .with_context_menu(menu, preview_enabled)
                    .into_any_element()
            },
        );
        let file_context_menu = {
            let entity = entity.clone();
            Rc::new(
                move |menu: gpui_component::menu::PopupMenu,
                      file_rel: String,
                      window: &mut Window,
                      cx: &mut Context<gpui_component::menu::PopupMenu>|
                      -> gpui_component::menu::PopupMenu {
                    let Some(view) = entity.upgrade() else {
                        return menu;
                    };
                    let menu = reader_item_menu(menu, &view, file_rel.clone(), window, cx);
                    let reader = view.read(cx);
                    let path = reader.vault_root.join(&file_rel);
                    match reader
                        .pane
                        .file_preview
                        .as_ref()
                        .and_then(|preview| preview.log.clone())
                    {
                        Some(log)
                            if okilum_core::log::is_log_path(&path)
                                && !log.read(cx).has_file(&path) =>
                        {
                            menu.separator()
                                .item(PopupMenuItem::new("Add to log view").on_click(
                                    move |_, _, cx| {
                                        log.update(cx, |log, cx| {
                                            log.add_file_paths(vec![path.clone()], cx)
                                        });
                                    },
                                ))
                        }
                        _ => menu,
                    }
                },
            )
        };
        let folder_context_menu = {
            let entity = entity.clone();
            let dispatch = dispatch.clone();
            Rc::new(
                move |menu: gpui_component::menu::PopupMenu,
                      folder: String,
                      window: &mut Window,
                      cx: &mut Context<gpui_component::menu::PopupMenu>|
                      -> gpui_component::menu::PopupMenu {
                    let make_project = entity.upgrade().is_some_and(|view| {
                        reader_features::enabled(reader_features::Feature::Agents, cx)
                            && view.read(cx).can_make_project(&folder)
                    });
                    let menu = if let Some(view) = entity.upgrade() {
                        reader_item_menu(menu, &view, folder.clone(), window, cx).separator()
                    } else {
                        menu
                    };
                    okilum_shell_text::reader_sidebar_folder_menu_ui::append_folder_tree_menu(
                        menu,
                        folder,
                        make_project,
                        reader_project_create::MAKE_PROJECT,
                        dispatch.clone(),
                    )
                },
            )
        };
        let host = SidebarTreeRowHost {
            palette,
            tokens,
            pinned,
            tree_current,
            active_file: self.selected_file().to_owned(),
            tree_focused,
            cursor,
            selection,
            rules_root,
            published_generation,
            drag_root,
            dispatch,
            folder_drop_target,
            toggle_disclosure,
            rules_badge,
            file_row,
            file_context_menu,
            folder_context_menu,
        };
        let rows: Vec<SideItem> = items;
        let count = rows.len();
        let observer = cx.entity().downgrade();
        let observed_root = self.vault_root.clone();
        let observed_generation = self.watcher_generation;
        let observed_tree_rows = self.tree.rows.clone();
        let wheel_observer = cx.entity().downgrade();
        let clear_observer = cx.entity().downgrade();
        let key_observer = cx.entity().downgrade();
        use okilum_shell_text::reader_sidebar_tree_column_ui::{
            render_sidebar_tree_column, SidebarTreeColumnProps,
        };
        render_sidebar_tree_column(
            SidebarTreeColumnProps {
                tree_header: self.render_tree_header(cx),
                batch: self.render_batch_selection(cx),
                rows,
                host,
                tree_focus: self.tree_focus.clone(),
                tree_scroll: self.tree_scroll.clone(),
                breadcrumbs: self.render_tree_breadcrumbs(window, cx),
                on_mouse_down: Rc::new(move |position, _, cx| {
                    let _ = clear_observer.update(cx, |this, cx| {
                        if this.tree_space_below_rows(position, count) {
                            this.clear_tree_selection(cx);
                        }
                    });
                }),
                on_key_down: Rc::new(move |event, window, cx| {
                    let _ = key_observer.update(cx, |this, cx| {
                        this.tree_key_down(event, window, cx);
                    });
                }),
                on_wheel_capture: Rc::new(move |cx| {
                    let _ = wheel_observer.update(cx, |this, cx| this.tree_wheel_scrolled(cx));
                }),
                on_sticky_scroll: Rc::new(move |first, sticky_source, cx| {
                    let observer = observer.clone();
                    let observed_root = observed_root.clone();
                    let observed_tree_rows = observed_tree_rows.clone();
                    let (sticky, earlier_roots) = sticky_source.context(first);
                    cx.defer(move |cx| {
                        let _ = observer.update(cx, |this, cx| {
                            if this.vault_root != observed_root
                                || this.watcher_generation != observed_generation
                                || !Rc::ptr_eq(&this.tree.rows, &observed_tree_rows)
                            {
                                return;
                            }
                            if this
                                .tree_sticky
                                .iter()
                                .map(|r| &r.path)
                                .ne(sticky.iter().map(|r| &r.path))
                                || this
                                    .tree_earlier_roots
                                    .iter()
                                    .map(|r| &r.path)
                                    .ne(earlier_roots.iter().map(|r| &r.path))
                            {
                                this.tree_sticky = sticky;
                                this.tree_earlier_roots = earlier_roots;
                                cx.notify();
                            }
                        });
                    });
                }),
            },
            cx,
        )
    }
}
