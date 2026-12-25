//! Toolbar path (#3669, #3720): vault, project, then Pinned; Everywhere sits
//! at the right edge, before Feedback.
use super::*;
use okilum_shell_kit::quick_open::disambiguate;
pub(super) use okilum_shell_kit::quick_open::{in_folder, location, NavEntry as Entry};
#[allow(unused_imports)]
pub(super) use okilum_shell_text::reader_title_nav::{
    bind_menu_keys, switcher_face, Menu, NavMenuCycleNext, NavMenuCyclePrevious, NavMenuNext,
    NavMenuOpen, NavMenuPrevious, Scope, State, TitleNavHost, COMPACT_BELOW, SWITCHER_AVATAR,
};

impl Reader {
    /// The active project's folder, vault-relative.
    pub(super) fn project_folder(&self) -> Option<String> {
        let project = self.project_navigation.active.as_ref()?;
        let relative = project.folder.strip_prefix(&self.vault_root).ok()?;
        Some(okilum_core::vault::note_path(relative))
    }

    /// `None` outside a project, where the menus are the whole vault.
    pub(super) fn nav_scope(&self) -> Option<Scope> {
        let folder = self.project_folder()?;
        Some(if self.sidebar.nav_all_vault.contains(&folder) {
            Scope::Vault
        } else {
            Scope::Project
        })
    }

    pub(super) fn set_nav_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let Some(folder) = self.project_folder() else {
            return;
        };
        self.sidebar
            .chose(reader_sidebar::recovery::Choice::NavVault, &folder);
        let all = &mut self.sidebar.nav_all_vault;
        let changed = match scope {
            Scope::Vault => all.insert(folder),
            Scope::Project => all.remove(&folder),
        };
        if changed {
            self.title_nav.selected = 0;
            self.title_nav.show_all = false;
            self.save_sidebar(cx);
            cx.notify();
        }
    }

    /// Everything the menu lists, before «Show all» trims Recent.
    pub(super) fn nav_entries(&self, menu: Menu, now: u64) -> Vec<Entry> {
        self.nav_entries_with_agents(menu, now, false)
    }

    pub(super) fn nav_entries_with_agents(
        &self,
        menu: Menu,
        now: u64,
        agent_files: bool,
    ) -> Vec<Entry> {
        self.nav_entries_in_scope(menu, now, agent_files, self.nav_scope())
    }

    pub(super) fn nav_entries_in_scope(
        &self,
        menu: Menu,
        now: u64,
        agent_files: bool,
        scope: Option<Scope>,
    ) -> Vec<Entry> {
        let folder = match scope {
            Some(Scope::Project) => self.project_folder().unwrap_or_default(),
            _ => String::new(),
        };
        // Hidden notes follow Show hidden files, as in the tree (#635). The
        // Agent files view lists agent documents anyway; the root contract is
        // an `@` entry but still one of them (#2940).
        let shown = |path: &str| {
            in_folder(path, &folder)
                && !self.vault.folders().markdown_asset(path)
                && (!self.tree.hidden_by_preference(path)
                    || (agent_files
                        && okilum_core::agent_imports::is_agent_document(path)
                        && (path == okilum_core::agent_imports::ROOT_CONTRACT
                            || !crate::reader_tree::hidden(path))))
        };
        let entry = |path: &str, at: Option<u64>| Entry {
            path: path.to_owned(),
            label: self.shortcut_label(path),
            location: location(path, &folder),
            age: at.map(|at| reader_sidebar::age_label(at, now)),
            at,
            folder: self.tree.is_directory(path),
            ..Entry::default()
        };
        let mut entries: Vec<_> = match menu {
            Menu::Recent => self
                .sidebar
                .recent
                .iter()
                .filter(|(path, _)| shown(path))
                .map(|(path, at)| entry(path, (*at > 0).then_some(*at)))
                .collect(),
            // A pin gone from the inventory stays listed only in the pinned
            // row, which says it is missing (#2789).
            Menu::Pinned => self
                .sidebar
                .pinned
                .iter()
                .filter(|path| {
                    shown(path)
                        && (!self.pin_missing(path) || self.sidebar.moved_uncertain.contains(*path))
                })
                .map(|path| entry(path, None))
                .collect(),
        };
        // Notes of one name tell their folders apart (the archive rows below
        // carry their own labels).
        disambiguate(&mut entries, &folder);
        if folder.is_empty() {
            if let Some(archive) = &self.sidebar.archive_shortcuts {
                let archived = |path: &str, at: Option<u64>| Entry {
                    path: archive.root.join(path).to_string_lossy().into_owned(),
                    vault_root: Some(archive.root.clone()),
                    label: format!("(moved?) {}", self.note_label(path)),
                    location: Some(vault_name::folder_name(&archive.root)),
                    age: at.map(|at| reader_sidebar::age_label(at, now)),
                    at,
                    ..Entry::default()
                };
                match menu {
                    Menu::Recent => entries.extend(
                        archive
                            .recent
                            .iter()
                            .map(|(path, at)| archived(path, (*at > 0).then_some(*at))),
                    ),
                    Menu::Pinned => {
                        entries.extend(archive.pinned.iter().map(|path| archived(path, None)))
                    }
                }
            }
        }
        entries
    }

    fn nav_visible(&self, menu: Menu) -> (Vec<Entry>, bool) {
        let mut entries = self.nav_entries(menu, reader_sidebar::now());
        let more = menu == Menu::Recent
            && !self.title_nav.show_all
            && entries.len() > reader_sidebar::RECENT_SHOWN;
        if more {
            entries.truncate(reader_sidebar::RECENT_SHOWN);
        }
        (entries, more)
    }

    pub(super) fn toggle_nav_menu(
        &mut self,
        menu: Menu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if menu == Menu::Recent {
            self.toggle_recent_gallery(window, cx);
            return;
        }
        if self.title_nav.menu == Some(menu) {
            self.close_nav_menu(window, cx);
            return;
        }
        self.close_project_switcher(window, cx);
        self.title_nav.menu = Some(menu);
        self.title_nav.selected = 0;
        self.title_nav.show_all = false;
        self.focus_nav_menu(window, cx);
        cx.notify();
    }

    fn focus_nav_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.title_nav
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .focus(window, cx);
    }

    pub(super) fn close_nav_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.title_nav.menu.take().is_some() {
            self.title_nav.show_all = false;
            self.restore_document_focus(window, cx);
            cx.notify();
        }
    }

    /// Arrows stop at the ends; ⌃Tab cycling (`wrap`) goes round.
    fn move_nav_menu(&mut self, delta: isize, wrap: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.title_nav.menu else {
            return;
        };
        let len = self.nav_visible(menu).0.len();
        if len == 0 {
            return;
        }
        let current = self.title_nav.selected.min(len - 1);
        let next = if wrap {
            (current as isize + delta).rem_euclid(len as isize) as usize
        } else {
            current.saturating_add_signed(delta).min(len - 1)
        };
        self.title_nav.selected = next;
        self.title_nav.scroll.scroll_to_item(next);
        cx.notify();
    }

    fn open_nav_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.title_nav.menu else {
            return;
        };
        let Some(entry) = self.nav_visible(menu).0.into_iter().nth(index) else {
            return;
        };
        self.close_nav_menu(window, cx);
        if self.open_archive_shortcut(&entry.path, cx) {
            return;
        }
        if entry.folder {
            self.reveal_in_tree(&entry.path, window, cx);
        } else {
            self.open_note(&entry.path, None, window, cx);
        }
    }

    pub(super) fn toggle_project_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.title_nav.switcher_open {
            self.close_project_switcher(window, cx);
            return;
        }
        self.close_nav_menu(window, cx);
        let bounds = self.title_nav.triggers.get().switcher;
        self.title_nav.switcher_origin = point(bounds.left(), bounds.bottom() + px(4.));
        self.title_nav.switcher_open = true;
        self.show_project_switcher(window, cx);
        cx.notify();
    }

    pub(super) fn close_project_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.title_nav.switcher_open) {
            self.release_picker_focus(window, cx);
            cx.notify();
        }
    }

    pub(super) fn render_title_nav(&self, available: f32, cx: &mut Context<Self>) -> Div {
        okilum_shell_text::reader_title_nav::render_title_nav(self, available, cx)
    }

    /// Everywhere: recent across all vaults, the rightmost menu (#3720).
    pub(super) fn render_title_everywhere(
        &self,
        available: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        okilum_shell_text::reader_title_nav::render_title_everywhere(self, available, cx)
    }

    /// The open switcher popover or menu, mounted over the window.
    pub(super) fn render_title_nav_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        okilum_shell_text::reader_title_nav::render_title_nav_overlay(self, cx)
    }
}

impl TitleNavHost for Reader {
    fn title_nav_state(&self) -> &State {
        &self.title_nav
    }

    fn title_nav_state_mut(&mut self) -> &mut State {
        &mut self.title_nav
    }

    fn single_file(&self) -> bool {
        self.single_file
    }

    fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    fn agents_enabled(&self, cx: &App) -> bool {
        reader_features::enabled(reader_features::Feature::Agents, cx)
    }

    fn active_project(&self) -> Option<&okilum_t3::projects::Project> {
        self.project_navigation.active.as_ref()
    }

    fn active_t3_id_present(&self) -> bool {
        self.project_navigation.t3.active_id.is_some()
    }

    fn active_t3_linked(&self) -> bool {
        self.project_navigation.t3.active_is_linked()
    }

    fn switcher_picker(&self) -> Option<Entity<okilum_shell_kit::projects_picker::ProjectsPicker>> {
        self.project_navigation.switcher.clone()
    }

    fn wrap_entry_hover(&self, element: Stateful<Div>, entry: Entry) -> AnyElement {
        reader_recent::list_hover(element, &self.vault_root, entry).into_any_element()
    }

    fn return_to_files_tooltip(&self, cx: &App) -> SharedString {
        reader_shortcuts::hint("Return to Files", &ToggleNotes, cx)
    }

    fn show_project_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::show_project_files(self, window, cx)
    }

    fn build_vault_menu(
        weak: WeakEntity<Self>,
        menu: gpui_component::menu::PopupMenu,
        window: &mut Window,
        cx: &mut Context<gpui_component::menu::PopupMenu>,
    ) -> gpui_component::menu::PopupMenu {
        reader_vaults::menu(menu, weak, window, cx)
    }

    fn toggle_project_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::toggle_project_switcher(self, window, cx)
    }

    fn open_project_menu(
        &mut self,
        project: okilum_t3::projects::Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Reader::open_project_menu(self, project, window, cx)
    }

    fn toggle_nav_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        Reader::toggle_nav_menu(self, menu, window, cx)
    }

    fn close_nav_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::close_nav_menu(self, window, cx)
    }

    fn move_nav_menu(&mut self, delta: isize, wrap: bool, cx: &mut Context<Self>) {
        Reader::move_nav_menu(self, delta, wrap, cx)
    }

    fn open_nav_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        Reader::open_nav_entry(self, index, window, cx)
    }

    fn nav_visible(&self, menu: Menu) -> (Vec<Entry>, bool) {
        Reader::nav_visible(self, menu)
    }

    fn nav_scope(&self) -> Option<Scope> {
        Reader::nav_scope(self)
    }

    fn set_nav_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        Reader::set_nav_scope(self, scope, cx)
    }

    fn focus_nav_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::focus_nav_menu(self, window, cx)
    }

    fn vault_dashboard(&self, cx: &App) -> Option<bool> {
        self.vault_dashboard_available(cx)
            .then(|| self.project_navigation.t3.viewing_vault_dashboard())
    }

    fn vault_dashboard_tooltip(&self, cx: &App) -> SharedString {
        reader_shortcuts::hint("Open the vault dashboard", &OpenVaultDashboard, cx)
    }

    fn open_vault_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::open_vault_dashboard(self, window, cx)
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
