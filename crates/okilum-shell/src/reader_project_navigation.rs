//! Reader-coupled workspace/tree glue for
//! `okilum_shell_project::reader_project_navigation` (#3401, epic #3241). Its
//! Reader workspace tests run from `tests/reader_project_navigation.rs` (#3983).
use super::*;
use gpui_component::menu::PopupMenu;
use okilum_shell_project::reader_project_navigation::{
    discover_projects, open_project_icon_dialog, open_project_menu, palette_projects, pickers,
    record_recent_project, refresh_project_icon, refresh_project_statuses, release_picker_focus,
    show_app_section, show_project_switcher, sync_projects_picker, Host,
};
pub(super) use okilum_shell_project::reader_project_navigation::{
    t3_gateways, t3_picker, Gateways, Section,
};
use okilum_t3::projects::Project;

#[cfg(test)]
use okilum_shell_project::reader_project_navigation::{
    cached_project_icons, merge_icon_links, refresh_project_icons, save_project_icon,
    store_project_icons, t3_probe,
};
#[cfg(test)]
use okilum_t3::projects::icon::{Counterpart, ProjectIcon};

/// Entry points for the Project workspace integration harness (#3983, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

/// Reader normalizes vault roots; macOS's /var alias must not change fixture identity.
#[cfg(test)]
fn canonical_tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}

pub(super) type State = okilum_shell_project::reader_project_navigation::State<Saved>;

pub(super) struct Saved {
    pub(super) tree: reader_tree::Tree,
    pub(super) panels: reader_layout::Panels,
    pub(super) widths: reader_layout::Widths,
    pub(super) tree_offset: Point<Pixels>,
}

impl Host for Reader {
    type Saved = Saved;

    fn navigation(&self) -> &State {
        &self.project_navigation
    }

    fn navigation_mut(&mut self) -> &mut State {
        &mut self.project_navigation
    }

    fn is_single_file(&self) -> bool {
        self.single_file
    }

    fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    fn vault(&self) -> &Arc<Vault> {
        &self.vault
    }

    fn open_vault_roots(&self, cx: &Context<Self>) -> Vec<PathBuf> {
        let mut roots = reader_open::open_vault_roots_except(Some(cx.entity_id()), cx);
        if !self.single_file && !roots.contains(&self.vault_root) {
            roots.push(self.vault_root.clone());
        }
        roots
    }

    fn open_project_vault(&mut self, root: PathBuf, _window: &mut Window, cx: &mut Context<Self>) {
        let opts = Opts {
            vault: Some(root),
            session_directory: self.session_directory.clone(),
            #[cfg(any(test, feature = "reader-test-support"))]
            cache_base_override: self
                .session_directory
                .as_ref()
                .map(|state| state.join("cache")),
            ..Default::default()
        };
        let weak = cx.entity().downgrade();
        // Opening a window reads the registered Readers, including this one,
        // so defer until this Reader update ends (#3466).
        cx.defer(move |cx| {
            reader_open::focused(weak, cx);
            reader_startup::supersede(cx);
            if let Err(error) = reader_open::open_window(opts, cx) {
                diagnostic_error!("Cannot open project vault: {error:#}");
            }
        });
    }

    fn session_directory(&self) -> Option<&Path> {
        self.session_directory.as_deref()
    }

    fn project_request(&self) -> u64 {
        self.project_request
    }

    fn project_view(&self) -> Option<&Entity<project::ProjectView>> {
        self.project.as_ref()
    }

    fn sidebar(&self) -> &reader_sidebar::State {
        &self.sidebar
    }

    fn sidebar_mut(&mut self) -> &mut reader_sidebar::State {
        &mut self.sidebar
    }

    fn save_sidebar(&self, cx: &mut Context<Self>) {
        Reader::save_sidebar(self, cx);
    }

    fn file_menu_mut(&mut self) -> &mut Option<(Entity<PopupMenu>, Point<Pixels>)> {
        &mut self.file_menu
    }

    fn default_new_project_folder(&self) -> String {
        Reader::default_new_project_folder(self)
    }

    fn project_picker_open(&self) -> bool {
        self.title_nav.switcher_open || self.quick_open.open
    }

    fn pointer_on_switcher(&self, position: Point<Pixels>) -> bool {
        self.title_nav.on_switcher(position)
    }

    fn cancel_workspace_restore(&mut self) {
        Reader::cancel_workspace_restore(self);
    }

    fn close_project_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::close_project_switcher(self, window, cx);
    }

    fn restore_document_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::restore_document_focus(self, window, cx);
    }

    fn refresh_palette_sections(&mut self, cx: &mut Context<Self>) {
        Reader::refresh_palette_sections(self, cx);
    }

    fn refresh_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::refresh_waiting(self, window, cx);
    }

    fn finish_enter_t3_project(
        &mut self,
        project: Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_workspace_restore();
        self.finish_enter_vault_project(project, window, cx);
    }

    fn leave_vault_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Reader::leave_vault_project(self, window, cx);
    }

    fn open_project_files(
        &mut self,
        folder: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_vault_files(window, cx);
        if let Some(folder) = folder {
            self.reveal_in_tree(folder, window, cx);
        }
    }

    fn dashboard_note_preview(&self, row: Stateful<Div>, path: &str, label: String) -> AnyElement {
        reader_recent::list_hover(row, &self.vault_root, self.list_preview_entry(path, label))
            .into_any_element()
    }

    fn open_dashboard_note(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_vault_project(window, cx);
        self.open_note(path, None, window, cx);
    }

    fn open_dashboard_note_at_top(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_vault_project(window, cx);
        self.open_note_landing(
            path,
            None,
            None,
            Some(prepared_links::Landing::Top),
            window,
            cx,
        );
    }

    fn open_outside_file(&mut self, path: &Path, _window: &mut Window, cx: &mut Context<Self>) {
        let path = path.to_path_buf();
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            reader_open::focused(weak, cx);
            reader_open::open_outside_file_read_only(&path, cx);
        });
    }

    fn set_backlinks_panel_open(&mut self, open: bool) {
        if open {
            self.panels.open(reader_layout::Panel::Backlinks);
        } else {
            self.panels.close(reader_layout::Panel::Backlinks);
        }
    }

    fn show_dashboard_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_backlinks_panel_open(true);
        #[cfg(native_manager)]
        if let Some(project) = &self.project {
            let available = if self.body_bounds.size.width > px(0.) {
                f32::from(
                    (self.body_bounds.size.width + window.viewport_size().width
                        - self.body_viewport_width)
                        .max(px(0.)),
                )
            } else {
                f32::from(window.viewport_size().width)
            };
            let visible = self.project_open
                && self.project_navigation.active.is_some()
                && self
                    .workspace_panels()
                    .visible(reader_layout::Panel::Backlinks, available);
            project.update(cx, |project, cx| {
                project.manager_surface_visible(visible, cx)
            });
        }
    }

    fn open_t3_settings(&mut self, cx: &mut Context<Self>) {
        reader_settings::show_t3(cx);
    }

    fn set_link_notice(&mut self, notice: String) {
        self.link_notice = Some(notice.into());
    }

    fn open_okilum_link(&mut self, link: &str, _window: &mut Window, cx: &mut Context<Self>) {
        let link = link.to_owned();
        cx.defer(move |cx| reader_open::open_deep_link(&link, cx));
    }

    fn window_handle(&self) -> gpui::AnyWindowHandle {
        self.reader_window
    }
}

impl Reader {
    /// Metadata notifications invalidate project models, never the note index.
    pub(super) fn refresh_service_metadata(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !reader_features::enabled(reader_features::Feature::Agents, cx) {
            return;
        }
        self.project_navigation.generation = self.project_navigation.generation.wrapping_add(1);
        let generation = self.project_navigation.generation;
        if let Some(project) = self.project.clone() {
            project.update(cx, |project, cx| {
                project.service_metadata_changed(window, cx)
            });
        }
        discover_projects(self, generation, window, cx);
    }

    /// Project workspace never allocates a second folder browser, even if an
    /// older layout or another command leaves Notes enabled in raw panel state.
    pub(super) fn workspace_panels(&self) -> reader_layout::Panels {
        let project = self.project_navigation.active.is_some();
        let mut panels = self.panels.workspace(project);
        // The Grove root Пульт without a bound Manager has no Manager pane;
        // only this derived view changes, never the saved layout (#3993).
        if project && t3_picker::hides_t3_dashboard_manager(self) {
            panels.backlinks = false;
            if panels.active == reader_layout::Panel::Backlinks {
                panels.active = reader_layout::Panel::Closed;
            }
        }
        panels
    }

    pub(super) fn active_project_folder_in_vault(&self) -> Option<String> {
        self.project_navigation
            .active
            .as_ref()
            .and_then(|project| project.folder.strip_prefix(&self.vault_root).ok())
            .map(okilum_core::vault::note_path)
    }

    pub(super) fn show_project_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.active_project_folder_in_vault();
        let folder = folder.as_deref().filter(|path| !path.is_empty());
        self.open_project_files(folder, window, cx);
    }

    /// An explicit Files request leaves Project and opens the original tree,
    /// without revealing another path or resetting its scroll/width choices.
    pub(super) fn show_vault_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_vault_project(window, cx);
        self.sidebar.left_mode = reader_sidebar::LeftMode::Tree;
        self.resizing_panel = None;
        self.panels.open(reader_layout::Panel::Notes);
        self.tree_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn reset_vault_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_workspace_restore();
        self.close_project(window, cx);
        self.title_nav.close();
        self.waiting.cancel();
        let generation = self.project_navigation.generation.wrapping_add(1);
        self.project_navigation = State {
            generation,
            ..Default::default()
        };
        cx.set_global(okilum_shell_kit::project_avatar::ProjectIcons::default());
        self.tree_sticky.clear();
        self.tree_earlier_roots.clear();
    }

    pub(super) fn show_app_section(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let logs_off = section == Section::Logs
            && !reader_features::enabled(reader_features::Feature::Logs, cx);
        if !self.read_only && !logs_off {
            show_app_section(self, section, window, cx);
            if self.project_navigation.section == Section::Inbox {
                self.inbox_source = None;
                self.sync_sidebar(cx);
            }
        }
    }

    pub(super) fn show_project_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.read_only {
            show_project_switcher(self, window, cx);
        }
    }

    pub(super) fn ensure_palette_projects(&mut self, cx: &mut Context<Self>) {
        t3_picker::ensure_t3_picker(self, cx);
    }

    pub(super) fn palette_projects(
        &self,
        query: &str,
        limit: usize,
    ) -> Vec<okilum_shell_kit::projects_picker::picker::Row> {
        palette_projects(self, query, limit)
    }

    pub(super) fn refresh_project_statuses(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        refresh_project_statuses(self, window, cx);
    }

    #[cfg(test)]
    pub(super) fn merge_icon_links(
        &mut self,
        folders: Vec<PathBuf>,
        links: std::collections::BTreeMap<PathBuf, Counterpart>,
        cx: &mut Context<Self>,
    ) {
        merge_icon_links(self, folders, links, cx);
    }

    pub(super) fn open_project_menu(
        &mut self,
        project: Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        open_project_menu(self, project, window, cx);
    }

    pub(super) fn open_project_icon_dialog(
        &mut self,
        project: Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        open_project_icon_dialog(self, project, window, cx);
    }

    #[cfg(test)]
    pub(super) fn save_project_icon(
        &mut self,
        project: Project,
        icon: Option<ProjectIcon>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        save_project_icon(self, project, icon, window, cx);
    }

    pub(super) fn release_picker_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        release_picker_focus(self, window, cx);
    }

    pub(super) fn sync_projects_picker(&mut self, cx: &mut Context<Self>) {
        sync_projects_picker(self, cx);
    }

    pub(crate) fn resume_t3_picker_after_pairing(&mut self, cx: &mut Context<Self>) {
        t3_picker::resume_t3_picker_after_pairing(self, cx);
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn fixture_t3_projects(
        &mut self,
        projects: &[(&str, &str)],
        cx: &mut Context<Self>,
    ) {
        t3_picker::fixture_t3_projects(self, projects, cx);
    }

    pub(crate) fn enter_t3_project(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        t3_picker::enter_t3_project(self, id, window, cx);
    }

    /// The vault's Пульт from anywhere (#3582): the title-bar button,
    /// OpenVaultDashboard, Projects, Quick Open and `okilum://dashboard`.
    pub(crate) fn open_vault_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        t3_picker::open_vault_dashboard(self, window, cx);
    }

    /// `.okilum/vault.json` names a Пульт (read only while Agents is on).
    pub(crate) fn vault_dashboard_named(&self) -> bool {
        !self.single_file && !self.read_only && self.project_navigation.t3.start_dashboard.is_some()
    }

    /// The vault has a Пульт and Agents is on.
    pub(crate) fn vault_dashboard_available(&self, cx: &App) -> bool {
        self.vault_dashboard_named()
            && reader_features::enabled(reader_features::Feature::Agents, cx)
    }

    /// An `okilum://control-plane` topic link (#3578): the topic in its Пульт.
    pub(crate) fn open_control_plane_topic(
        &mut self,
        topic: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        t3_picker::open_t3_dashboard_topic(self, topic, window, cx);
    }

    pub(crate) fn enter_t3_project_thread(
        &mut self,
        id: &str,
        thread_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        t3_picker::enter_t3_project_thread(self, id, thread_id, window, cx);
    }

    pub(crate) fn reset_t3_dashboard(&mut self) {
        t3_picker::reset_t3_dashboard(self);
    }

    pub(crate) fn close_t3_dashboard_chat(&mut self) {
        t3_picker::close_t3_dashboard_chat(self);
    }

    pub(crate) fn sync_t3_dashboard_vault(
        &mut self,
        changes: Option<&okilum_core::Changes>,
        cx: &mut Context<Self>,
    ) {
        t3_picker::sync_t3_dashboard_vault(self, changes, cx);
    }

    pub(crate) fn note_t3_dashboard_rules_saved(&mut self, source: &Path, cx: &mut Context<Self>) {
        t3_picker::note_t3_dashboard_rules_saved(self, source, cx);
    }

    pub(crate) fn render_t3_dashboard_manager(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        t3_picker::render_t3_dashboard_manager(self, cx)
    }

    pub(crate) fn has_t3_dashboard_manager(&self) -> bool {
        t3_picker::has_t3_dashboard_manager(self)
    }

    pub(crate) fn viewing_t3_dashboard(&self) -> bool {
        t3_picker::viewing_t3_dashboard(self)
    }

    #[inline(never)]
    pub(super) fn render_project_center(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.viewing_t3_dashboard() {
            t3_picker::render_t3_dashboard(self, window, cx)
        } else if self.showing_now_feed() {
            self.render_workbench(window, cx)
        } else {
            self.render_document_surface(window, cx)
        }
    }

    pub(super) fn enter_vault_project(
        &mut self,
        project: Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_project_folder(project.folder, window, cx);
    }

    pub(super) fn enter_project_folder(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !reader_features::enabled(reader_features::Feature::Agents, cx) {
            return;
        }
        self.project_navigation.generation = self.project_navigation.generation.wrapping_add(1);
        let generation = self.project_navigation.generation;
        let vault = self.vault_root.clone();
        let restore_note = self
            .ui_state
            .restoring_workspace
            .then(|| self.pane.current_rel.clone());
        cx.spawn_in(window, async move |this, cx| {
            let root = vault.clone();
            let requested = folder.clone();
            let fresh = cx
                .background_executor()
                .spawn(async move {
                    anyhow::ensure!(
                        requested.canonicalize()?.starts_with(root.canonicalize()?),
                        "Project moved outside this vault"
                    );
                    Project::read(&requested)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.vault_root != vault || this.project_navigation.generation != generation {
                    return;
                }
                this.ui_state.restoring_workspace = false;
                // A delivered document that arrived during validation wins.
                if restore_note
                    .as_ref()
                    .is_some_and(|note| note != &this.pane.current_rel)
                {
                    return;
                }
                match fresh {
                    Ok(project) => {
                        this.project_navigation.t3.active_id = None;
                        this.reset_t3_dashboard();
                        this.finish_enter_vault_project(project, window, cx);
                    }
                    Err(error) => {
                        // The failed project becomes a muted problem row, not a recent.
                        let navigation = &mut this.project_navigation;
                        navigation.discovery.projects.retain(|p| p.folder != folder);
                        navigation
                            .discovery
                            .errors
                            .retain(|(path, _)| path != &folder);
                        navigation
                            .discovery
                            .errors
                            .push((folder, format!("{error:#}")));
                        navigation.section = Section::Projects;
                        this.sync_projects_picker(cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn finish_enter_vault_project(
        &mut self,
        mut project: Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !reader_features::enabled(reader_features::Feature::Agents, cx) {
            return;
        }
        if self.project_navigation.status_managers.get(&project.folder) == Some(&project.manager)
            && self
                .project_navigation
                .statuses
                .get(&project.folder)
                .is_some_and(|s| s.restartable())
        {
            project.manager = okilum_t3::projects::Manager::NotStarted;
        }
        let relative = project
            .folder
            .strip_prefix(&self.vault_root)
            .ok()
            .map(okilum_core::vault::note_path);
        if relative.is_none() && self.project_navigation.t3.active_id.is_none() {
            return;
        }
        if self.project_navigation.active.is_some() {
            self.project_navigation.layout = Some(reader_layout::ViewLayout::capture(
                &self.panels,
                &self.panel_widths,
            ));
        }
        if self.project_navigation.saved.is_none() {
            self.project_navigation.saved = Some(Saved {
                tree: self.tree.clone(),
                panels: self.panels.clone(),
                widths: self.panel_widths.clone(),
                tree_offset: self.tree_scroll.0.borrow().base_handle.offset(),
            });
        }
        self.project_navigation.dashboard_visible = self.project_navigation.t3.active_id.is_some();
        if self.project_navigation.dashboard_visible {
            // The retained document will not lay out behind the dashboard. A previous
            // landing must not keep polling its now-hidden TextView.
            if !self.pane.current_rel.is_empty() {
                let position = self.retained_document_position(cx);
                self.pane.navigation.places.insert(
                    (self.vault_root.clone(), self.pane.current_rel.clone()),
                    position,
                );
            }
            self.cancel_pending_landing();
            // A note requested before this explicit project selection cannot
            // replace the dashboard when its asynchronous preparation finishes later.
            self.pane.navigation.preparation_generation =
                self.pane.navigation.preparation_generation.wrapping_add(1);
        }
        if let Some(layout) = &self.project_navigation.layout {
            (self.panels, self.panel_widths) = layout.restore();
        } else {
            // Preserve the existing first-entry default when migrating profiles.
            self.panel_widths.backlinks = self.panel_widths.backlinks.max(560.);
            self.panels.close(reader_layout::Panel::Notes);
            self.panels.open(reader_layout::Panel::Backlinks);
        }
        self.panel_widths_revision = self.panel_widths_revision.wrapping_add(1);
        self.tree_sticky.clear();
        self.tree_earlier_roots.clear();
        self.project_navigation.active = Some(project.clone());
        self.project_navigation.section = Section::Reader;
        if let Some(id) = self.project_navigation.t3.active_id.clone() {
            let recent = &mut self.sidebar.recent_t3_projects;
            recent.retain(|entry| entry != &id);
            recent.insert(0, id);
            recent.truncate(32);
            self.save_sidebar(cx);
        } else {
            record_recent_project(self, &project.folder, cx);
            refresh_project_icon(self, project.clone(), window, cx);
        }
        self.sync_projects_picker(cx);
        self.release_picker_focus(window, cx);
        self.focus_handle.focus(window, cx);
        if relative.is_some() && self.project_navigation.t3.uses_local_manager() {
            self.open_project_area(project.folder, window, cx);
        } else {
            self.close_project(window, cx);
        }
        cx.notify();
    }

    pub(super) fn leave_vault_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_workspace_restore();
        if self.project_navigation.active.is_some() {
            self.project_navigation.layout = Some(reader_layout::ViewLayout::capture(
                &self.panels,
                &self.panel_widths,
            ));
            // The Manager composer is about to lose its place in the focus tree.
            self.focus_handle.focus(window, cx);
        }
        self.project_navigation.generation = self.project_navigation.generation.wrapping_add(1);
        self.close_project(window, cx);
        self.project_navigation.active = None;
        self.project_navigation.dashboard_visible = false;
        self.project_navigation.t3.active_id = None;
        self.reset_t3_dashboard();
        self.project_navigation.section = Section::Reader;
        for picker in pickers(self) {
            picker.update(cx, |picker, cx| {
                picker.set_active(None, cx);
                picker.set_active_t3(None, cx);
            });
        }
        if let Some(saved) = self.project_navigation.saved.take() {
            self.tree = saved.tree;
            // Refresh inventory while retaining the original expansion/cursor.
            self.tree.refresh_with_folders(
                &self.vault_root,
                &self.vault.entries,
                self.vault.folders().clone(),
            );
            self.tree_revealed = self.selected_file().to_owned();
            self.panels = saved.panels;
            self.panel_widths = saved.widths;
            self.panel_widths_revision = self.panel_widths_revision.wrapping_add(1);
            self.tree_sticky.clear();
            self.tree_earlier_roots.clear();
            self.tree_scroll
                .0
                .borrow()
                .base_handle
                .set_offset(saved.tree_offset);
        }
        cx.notify();
    }

    pub(super) fn render_app_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let section = self.project_navigation.section;
        let mut body = v_flex()
            .id("app-section")
            .debug_selector(|| "app-section".into())
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_3();
        match section {
            Section::Projects => {
                body = body.overflow_hidden().child(
                    h_flex()
                        .w_full()
                        .max_w(px(760.))
                        .justify_between()
                        .items_center()
                        .child(div().text_lg().child("Projects"))
                        .child(crate::reader_projects_help::entry()),
                );
                // The vault's Пульт first, one click away (#3582).
                if self.vault_dashboard_available(cx) {
                    let name = self
                        .project_navigation
                        .t3
                        .start_dashboard
                        .clone()
                        .unwrap_or_default();
                    body = body.child(
                        Button::new("projects-vault-dashboard")
                            .ghost()
                            .icon(IconName::LayoutDashboard)
                            .label(format!("{name} Dashboard"))
                            .tooltip(reader_shortcuts::hint(
                                "Open the vault dashboard",
                                &OpenVaultDashboard,
                                cx,
                            ))
                            .debug_selector(|| "projects-vault-dashboard".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_vault_dashboard(window, cx);
                            })),
                    );
                }
                body = match &self.project_navigation.picker {
                    Some(picker) => body.child(div().flex_1().min_h_0().child(picker.clone())),
                    None => body.child("Loading projects…"),
                };
            }
            Section::Inbox => {
                body = body.child(div().text_lg().child("Inbox"));
                for (index, item) in self.inbox.iter().enumerate() {
                    let path = item.path.clone();
                    let opened = reader_sidebar::inbox::Opened::new(item);
                    let preview = self.list_preview_entry(&path, self.note_label(&path));
                    let button = Button::new(("inbox-note", index))
                        .ghost()
                        .label(self.note_label(&path))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.project_navigation.section = Section::Reader;
                            this.inbox_opened = Some(opened.clone());
                            this.open_note(&path, None, window, cx);
                        }));
                    body = body.child(reader_recent::list_hover(
                        div().id(("inbox-note-hover", index)).child(button),
                        &self.vault_root,
                        preview,
                    ));
                }
            }
            Section::Logs => {
                body = body
                    .child(div().text_lg().child("Logs"))
                    .child(
                        Button::new("app-kibana-sources")
                            .ghost()
                            .label("Kibana sources…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                reader_log::remote::show(
                                    this.vault_root.clone(),
                                    crate::linux_sprint::app_id(),
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("app-kubernetes-workspace")
                            .ghost()
                            .label("Kubernetes workspace…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                kubernetes_workspace::show(this.vault_root.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new("app-kubernetes-logs")
                            .ghost()
                            .label("Kubernetes logs…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                reader_log_kubernetes::show(this.vault_root.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new("app-sftp-logs")
                            .ghost()
                            .label("SFTP logs…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                reader_log_sftp::show(this.vault_root.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new("app-virtual-logs")
                            .ghost()
                            .label("Virtual logs…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                reader_log::virtual_sources::show(
                                    this.vault_root.clone(),
                                    this.session_directory.clone(),
                                    cx,
                                )
                            })),
                    );
                for (index, entry) in self
                    .vault
                    .entries
                    .iter()
                    .filter(|entry| okilum_core::log::is_log_path(Path::new(&entry.path)))
                    .enumerate()
                {
                    let path = entry.path.clone();
                    let preview = self.list_preview_entry(&path, path.clone());
                    let button = Button::new(("app-log-file", index))
                        .ghost()
                        .label(path.clone())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.project_navigation.section = Section::Reader;
                            this.preview_file(&path, window, cx);
                        }));
                    body = body.child(reader_recent::list_hover(
                        div().id(("app-log-file-hover", index)).child(button),
                        &self.vault_root,
                        preview,
                    ));
                }
            }
            Section::Reader => {}
        }
        body.into_any_element()
    }
}

#[cfg(test)]
mod icon_save_tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::TestAppContext;
    use okilum_t3::projects::icon::{Avatar, IconColor};
    use std::sync::Mutex;

    type GatewayResult<T> = std::result::Result<T, okilum_t3::GatewayError>;

    /// T3 with one project, `okilum`. `refuse` answers the icon update as
    /// T3 does for a client without full access.
    #[derive(Default)]
    struct IconT3 {
        refuse: bool,
        fail_list: bool,
        reads: std::sync::atomic::AtomicUsize,
        icon: Mutex<Option<ProjectIcon>>,
        writes: Mutex<Vec<Option<ProjectIcon>>>,
    }
    impl IconT3 {
        fn project(&self) -> okilum_t3::Project {
            okilum_t3::Project {
                id: "okilum".into(),
                title: "Okilum".into(),
                workspace_root: "/srv/t3-host/okilum".into(),
                project_icon: self.icon.lock().unwrap().clone(),
                ..Default::default()
            }
        }
    }
    impl okilum_t3::ManagerGateway for IconT3 {
        fn status(&self) -> okilum_t3::GatewayStatus {
            okilum_t3::GatewayStatus::Connected {
                expires_at: u64::MAX,
            }
        }
        fn server_identity(&self) -> GatewayResult<okilum_t3::ServerIdentity> {
            panic!("unused identity")
        }
        fn list_projects(&self) -> GatewayResult<Vec<okilum_t3::Project>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_list {
                return Err(okilum_t3::GatewayError::Unreachable("offline".into()));
            }
            Ok(vec![self.project()])
        }
        fn set_project_icon(
            &self,
            project_id: &str,
            icon: Option<&ProjectIcon>,
        ) -> GatewayResult<okilum_t3::Project> {
            assert_eq!(project_id, "okilum");
            self.writes.lock().unwrap().push(icon.cloned());
            if self.refuse {
                return Err(okilum_t3::GatewayError::Tool {
                    code: "capability_denied".into(),
                    message: "Changing projects needs a full-access client.".into(),
                });
            }
            *self.icon.lock().unwrap() = icon.cloned();
            Ok(self.project())
        }
        fn list_threads(&self, _: &str) -> GatewayResult<Vec<okilum_t3::ThreadSummary>> {
            panic!("unused threads")
        }
        fn read_thread(&self, _: &okilum_t3::ThreadQuery) -> GatewayResult<okilum_t3::ThreadPage> {
            panic!("unused read")
        }
        fn send_message(
            &self,
            _: &okilum_t3::OutgoingMessage,
        ) -> GatewayResult<okilum_t3::SendReceipt> {
            panic!("unused send")
        }
        fn pending_requests(&self, _: &str) -> GatewayResult<Vec<String>> {
            panic!("unused questions")
        }
        fn capabilities(&self) -> GatewayResult<okilum_t3::Capabilities> {
            panic!("unused catalog")
        }
        fn thread_configuration(&self, _: &str) -> GatewayResult<okilum_t3::ThreadConfiguration> {
            panic!("unused configuration")
        }
        fn configure_model(
            &self,
            _: &str,
            _: &okilum_t3::ModelSelection,
        ) -> GatewayResult<okilum_t3::ThreadConfiguration> {
            panic!("unused configure")
        }
    }

    fn connect(reader: &mut Reader, t3: &Arc<IconT3>) {
        let gateway: Arc<dyn okilum_t3::ManagerGateway> = t3.clone();
        reader.project_navigation.t3_gateways = Gateways::from([("test".to_owned(), gateway)]);
    }

    /// #1948: a vault's discovery drops cached metadata of its deleted
    /// projects, keeps the live one, and never touches another vault's.
    #[gpui::test]
    fn discovery_collects_metadata_of_deleted_projects_only(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = canonical_tempdir();
        let root = temp.path().join("vault");
        let state = temp.path().join("state");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("start.md"), "# Start\n").unwrap();
        let project_at = |folder: &Path, id: &str| {
            std::fs::create_dir_all(folder.join("ops")).unwrap();
            std::fs::write(
                folder.join("ops/project.yaml"),
                format!("name: {id}\nt3:\n  environment: test\n  origin: https://t3.example\n  executor: {{project_id: {id}}}\n"),
            )
            .unwrap();
            let project = Project::read(folder).unwrap();
            let refresh = okilum_t3::projects::icon::CounterpartRefresh {
                confirmed: [project.folder.clone()].into_iter().collect(),
                links: [(
                    project.folder.clone(),
                    Counterpart {
                        environment: "test".into(),
                        project_id: id.into(),
                        icon: Some(ProjectIcon::Emoji {
                            emoji: "🚀".into()
                        }),
                        logo: None,
                    },
                )]
                .into_iter()
                .collect(),
            };
            store_project_icons(Some(&state), std::slice::from_ref(&project), &refresh);
            project
        };
        let live = project_at(&root.join("Live"), "live");
        let deleted = project_at(&root.join("Deleted"), "deleted");
        let other_vault = project_at(&temp.path().join("other/Elsewhere"), "elsewhere");
        let entries = || {
            std::fs::read_dir(state.join("project-logos/counterparts-v1"))
                .unwrap()
                .count()
        };
        assert_eq!(entries(), 3, "positive control: every entry was written");
        std::fs::remove_dir_all(&deleted.folder).unwrap();

        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("start.md")),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(state.clone()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.refresh_service_metadata(window, cx)
        });
        visual.run_until_parked();

        assert_eq!(entries(), 2, "only the deleted project's entry is gone");
        assert!(
            cached_project_icons(Some(&state), std::slice::from_ref(&live))
                .contains_key(&live.folder)
        );
        assert!(
            cached_project_icons(Some(&state), std::slice::from_ref(&other_vault))
                .contains_key(&other_vault.folder),
            "another vault sharing the cache keeps its binding"
        );
    }

    #[gpui::test]
    fn cached_project_icon_is_shown_before_network_and_survives_an_offline_refresh(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = canonical_tempdir();
        let root = temp.path().join("vault");
        let state = temp.path().join("state");
        let folder = root.join("Dev/Areas/okilum");
        std::fs::create_dir_all(folder.join("ops")).unwrap();
        std::fs::write(root.join("start.md"), "# Start\n").unwrap();
        std::fs::write(folder.join("ops/project.yaml"), "name: Okilum\nt3:\n  environment: test\n  origin: https://t3.example\n  executor: {project_id: okilum}\n").unwrap();
        let project = Project::read(&folder).unwrap();
        let old_icon = ProjectIcon::Emoji {
            emoji: "🚀".into()
        };
        let initial = okilum_t3::projects::icon::CounterpartRefresh {
            confirmed: [folder.clone()].into_iter().collect(),
            links: [(
                folder.clone(),
                Counterpart {
                    environment: "test".into(),
                    project_id: "okilum".into(),
                    icon: Some(old_icon.clone()),
                    logo: None,
                },
            )]
            .into_iter()
            .collect(),
        };
        store_project_icons(Some(&state), std::slice::from_ref(&project), &initial);
        let t3 = Arc::new(IconT3 {
            icon: Mutex::new(Some(ProjectIcon::Lucide {
                name: "calculator".into(),
                color: IconColor::Green,
            })),
            ..Default::default()
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("start.md")),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(state.clone()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.refresh_service_metadata(window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |_, cx| {
            assert_eq!(
                okilum_shell_kit::project_avatar::avatar(&project, cx),
                Avatar::Icon(old_icon.clone())
            )
        });
        assert_eq!(
            t3.reads.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "cache displayed before any T3 request"
        );
        let gateway: Arc<dyn okilum_t3::ManagerGateway> = t3.clone();
        let gateways = Gateways::from([("test".into(), gateway)]);
        let fresh = refresh_project_icons(
            &root,
            std::slice::from_ref(&project),
            &gateways,
            Some(&state),
        );
        assert_eq!(
            t3.reads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "positive control: refresh really contacts T3"
        );
        reader.update_in(visual, |r, _, cx| {
            r.merge_icon_links(fresh.confirmed.into_iter().collect(), fresh.links, cx)
        });
        let refreshed = Avatar::Icon(t3.icon.lock().unwrap().clone().unwrap());
        reader.read_with(visual, |_, cx| {
            assert_eq!(
                okilum_shell_kit::project_avatar::avatar(&project, cx),
                refreshed
            )
        });
        let offline: Arc<dyn okilum_t3::ManagerGateway> = Arc::new(IconT3 {
            fail_list: true,
            ..Default::default()
        });
        let fresh = refresh_project_icons(
            &root,
            std::slice::from_ref(&project),
            &Gateways::from([("test".into(), offline)]),
            Some(&state),
        );
        assert!(fresh.confirmed.is_empty());
        reader.update_in(visual, |r, _, cx| {
            r.merge_icon_links(fresh.confirmed.into_iter().collect(), fresh.links, cx)
        });
        reader.read_with(visual, |_, cx| {
            assert_eq!(
                okilum_shell_kit::project_avatar::avatar(&project, cx),
                refreshed
            )
        });
        assert_eq!(
            cached_project_icons(Some(&state), &[project])[&folder].icon,
            t3.icon.lock().unwrap().clone()
        );
    }

    /// #1627: Save shows the icon at once and writes it to T3; a refusal
    /// puts the old icon back and is a toast, never silence, and nothing
    /// is written to project.yaml in T3's place.
    #[gpui::test]
    fn a_saved_icon_shows_at_once_and_a_refused_one_is_put_back_with_a_toast(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = canonical_tempdir();
        let root = temp.path().join("vault");
        let folder = root.join("Dev/Areas/okilum");
        std::fs::create_dir_all(folder.join("ops")).unwrap();
        std::fs::write(root.join("start.md"), "# Start\n").unwrap();
        let manifest = folder.join("ops/project.yaml");
        std::fs::write(
            &manifest,
            "name: Okilum\nt3:\n  environment: test\n  executor: {project_id: okilum}\n",
        )
        .unwrap();
        let project = Project::read(&folder).unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("start.md")),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();

        let icon = ProjectIcon::Lucide {
            name: "calculator".into(),
            color: IconColor::Green,
        };
        let t3 = Arc::new(IconT3::default());
        reader.update_in(visual, |r, window, cx| {
            connect(r, &t3);
            cx.default_global::<okilum_shell_kit::project_avatar::ProjectIcons>()
                .links
                .insert(
                    folder.clone(),
                    Counterpart {
                        environment: "test".into(),
                        project_id: "okilum".into(),
                        icon: None,
                        logo: None,
                    },
                );
            r.save_project_icon(project.clone(), Some(icon.clone()), window, cx);
            assert_eq!(
                okilum_shell_kit::project_avatar::avatar(&project, cx),
                Avatar::Icon(icon.clone()),
                "the icon shows before T3 answers"
            );
        });
        visual.run_until_parked();
        assert_eq!(*t3.writes.lock().unwrap(), [Some(icon.clone())]);
        reader.read_with(visual, |_, cx| {
            assert_eq!(
                okilum_shell_kit::project_avatar::avatar(&project, cx),
                Avatar::Icon(icon.clone())
            );
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("reader-error-toast").is_none());

        let refusing = Arc::new(IconT3 {
            refuse: true,
            icon: Mutex::new(Some(icon.clone())),
            ..Default::default()
        });
        let rocket = ProjectIcon::Emoji {
            emoji: "🚀".into()
        };
        reader.update_in(visual, |r, window, cx| {
            connect(r, &refusing);
            r.save_project_icon(project.clone(), Some(rocket.clone()), window, cx);
            assert_eq!(
                okilum_shell_kit::project_avatar::avatar(&project, cx),
                Avatar::Icon(rocket.clone())
            );
        });
        visual.run_until_parked();
        assert_eq!(*refusing.writes.lock().unwrap(), [Some(rocket.clone())]);
        reader.read_with(visual, |_, cx| {
            assert_eq!(
                okilum_shell_kit::project_avatar::avatar(&project, cx),
                Avatar::Icon(icon.clone()),
                "the icon T3 kept is back"
            );
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual.debug_bounds("reader-error-toast").is_some(),
            "the refusal is a toast"
        );
        assert!(!std::fs::read_to_string(&manifest)
            .unwrap()
            .contains("icon:"));
    }
}

/// Test-only libc boundary (#1521): every outbound socket, name lookup and
/// process spawn of a process goes through `connect`, `getaddrinfo`,
/// `posix_spawn`/`posix_spawnp` or `fork`, whichever crate opens it
/// (reqwest/hyper/mio for MCP and the T3 session over HTTP, tungstenite and
/// std sockets for T3 streams, std `Command` for helper processes).
///
/// The interposers are not linked into any test binary: `SHIM` is compiled
/// at test time with the system C compiler into a shared object that only
/// the re-executed child of `local_reader_flows_open_no_socket_lookup_or_process`
/// loads, through `LD_PRELOAD`. Each forwards to libc unchanged and appends
/// one line per call to the file named by `EVENTS`.
#[cfg(all(test, target_os = "linux"))]
mod libc_boundary {
    use std::path::{Path, PathBuf};

    /// The file the preloaded shim appends its events to.
    pub(super) const EVENTS: &str = "OKILUM_1521_LIBC_EVENTS";

    const SHIM: &str = include_str!("reader_project_navigation/libc_boundary.c");

    /// Compiles the shim into `directory`. A missing C compiler fails the
    /// test: without the shim, an empty event list would prove nothing.
    pub(super) fn build(directory: &Path) -> PathBuf {
        let source = directory.join("okilum-1521-shim.c");
        let shim = directory.join("okilum-1521-shim.so");
        std::fs::write(&source, SHIM).unwrap();
        let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
        let output = std::process::Command::new(&compiler)
            .args(["-shared", "-fPIC", "-O1", "-Wall", "-Werror", "-o"])
            .arg(&shim)
            .arg(&source)
            .arg("-ldl")
            .output()
            .unwrap_or_else(|error| panic!("cannot run the C compiler {compiler:?}: {error}"));
        assert!(
            output.status.success(),
            "the libc boundary shim does not compile\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        shim
    }

    fn path() -> PathBuf {
        std::env::var_os(EVENTS)
            .expect("the child runs with the libc boundary shim")
            .into()
    }

    /// Forgets what the child did before the flows under test.
    pub(super) fn arm() {
        std::fs::write(path(), "").unwrap();
    }

    /// What the child attempted since `arm`, failed attempts included.
    pub(super) fn events() -> Vec<String> {
        std::fs::read_to_string(path())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn spawns() -> usize {
        events()
            .iter()
            .filter(|event| event.starts_with("posix_spawn") || event.as_str() == "fork")
            .count()
    }
}

/// #1521: Projects and T3 are optional. A plain local Reader never contacts
/// them on its own; only an explicit Projects view does.
///
/// Two instruments, each with a positive control:
/// - `t3_probe` sees every entry into this file's T3 connection points
///   (`t3_gateways`, `manager_gateway`) and can block or gate them;
/// - on Linux, the `libc_boundary` shim, preloaded into a dedicated child
///   process only, sees every socket connect, name lookup and process
///   spawn of the same flows with the real T3 transports, so no path
///   elsewhere in the shell (MCP client, T3 session HTTP, T3 streams,
///   native clients, Kibana, link fetches, helper processes) can
///   reach out unnoticed.
#[cfg(test)]
mod local_reader_without_t3_tests {
    use super::t3_probe::{self, Probe};
    use super::*;
    use crate::quick_open::{PaletteItem, PaletteSection};
    use ::core::prelude::v1::test;
    use gpui::{TestAppContext, VisualTestContext};
    use std::sync::atomic::Ordering::SeqCst;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    type GatewayResult<T> = std::result::Result<T, okilum_t3::GatewayError>;

    const UNREACHABLE: &str = "test T3 endpoint is unreachable";
    /// How long the blocking fake T3 holds the thread that calls it.
    const HUNG_T3: Duration = Duration::from_secs(30);
    /// The least slack over the same-host baseline a blocked run gets; only
    /// a wait on `HUNG_T3` could use it up.
    const MARGIN: Duration = Duration::from_secs(5);
    /// How long the libc boundary child may run before it is killed.
    #[cfg(target_os = "linux")]
    const CHILD_DEADLINE: Duration = Duration::from_secs(60);
    /// How long a listener may take to report a connection made to it.
    const READY: Duration = Duration::from_secs(2);

    /// T3 that never answers: every attempted operation is recorded, then
    /// blocks for `delay`, if set, and fails as an unreachable server does.
    #[derive(Default)]
    struct UnreachableT3 {
        calls: Mutex<Vec<&'static str>>,
        delay: Mutex<Option<Duration>>,
        /// When set, pending questions answer with these ids (#2346).
        pending: Mutex<Option<Vec<String>>>,
    }
    impl UnreachableT3 {
        fn attempt(&self, operation: &'static str) {
            self.calls.lock().unwrap().push(operation);
            let delay = *self.delay.lock().unwrap();
            if let Some(delay) = delay {
                std::thread::sleep(delay);
            }
        }
        fn fail<T>(&self, operation: &'static str) -> GatewayResult<T> {
            self.attempt(operation);
            Err(okilum_t3::GatewayError::Unreachable(UNREACHABLE.into()))
        }
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
    }
    impl okilum_t3::ManagerGateway for UnreachableT3 {
        fn start_manager(&self, _: &str, _: &str, _: &str) -> GatewayResult<String> {
            self.fail("start_manager")
        }
        fn status(&self) -> okilum_t3::GatewayStatus {
            self.attempt("status");
            okilum_t3::GatewayStatus::NotConnected
        }
        fn token_expires_at(&self) -> Option<u64> {
            self.attempt("token_expires_at");
            None
        }
        fn server_identity(&self) -> GatewayResult<okilum_t3::ServerIdentity> {
            self.fail("server_identity")
        }
        fn list_projects(&self) -> GatewayResult<Vec<okilum_t3::Project>> {
            self.fail("list_projects")
        }
        fn read_project(&self, _: &str) -> GatewayResult<okilum_t3::Project> {
            self.fail("read_project")
        }
        fn set_project_icon(
            &self,
            _: &str,
            _: Option<&ProjectIcon>,
        ) -> GatewayResult<okilum_t3::Project> {
            self.fail("set_project_icon")
        }
        fn create_project(&self, _: &str, _: &str) -> GatewayResult<okilum_t3::Project> {
            self.fail("create_project")
        }
        fn list_threads(&self, _: &str) -> GatewayResult<Vec<okilum_t3::ThreadSummary>> {
            self.fail("list_threads")
        }
        fn read_thread(&self, _: &okilum_t3::ThreadQuery) -> GatewayResult<okilum_t3::ThreadPage> {
            self.fail("read_thread")
        }
        fn send_message(
            &self,
            _: &okilum_t3::OutgoingMessage,
        ) -> GatewayResult<okilum_t3::SendReceipt> {
            self.fail("send_message")
        }
        fn pending_requests(&self, _: &str) -> GatewayResult<Vec<String>> {
            let pending = self.pending.lock().unwrap().clone();
            match pending {
                Some(ids) => {
                    self.attempt("pending_requests");
                    Ok(ids)
                }
                None => self.fail("pending_requests"),
            }
        }
        fn capabilities(&self) -> GatewayResult<okilum_t3::Capabilities> {
            self.fail("capabilities")
        }
        fn thread_configuration(&self, _: &str) -> GatewayResult<okilum_t3::ThreadConfiguration> {
            self.fail("thread_configuration")
        }
        fn configure_model(
            &self,
            _: &str,
            _: &okilum_t3::ModelSelection,
        ) -> GatewayResult<okilum_t3::ThreadConfiguration> {
            self.fail("configure_model")
        }
    }

    /// The configured T3 origin: a loopback listener that only counts the
    /// connections something opened to it.
    struct Endpoint {
        listener: std::net::TcpListener,
        accepted: usize,
    }
    impl Endpoint {
        fn new() -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            Self {
                listener,
                accepted: 0,
            }
        }
        fn origin(&self) -> String {
            format!("http://{}", self.listener.local_addr().unwrap())
        }
        /// Connections accepted so far, waiting up to `READY` for `expected`.
        fn accepted_within(&mut self, expected: usize) -> usize {
            let deadline = Instant::now() + READY;
            loop {
                while let Ok((stream, _)) = self.listener.accept() {
                    drop(stream);
                    self.accepted += 1;
                }
                if self.accepted >= expected || Instant::now() >= deadline {
                    return self.accepted;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    fn probe(t3: &Arc<UnreachableT3>) -> Arc<Probe> {
        let gateway: Arc<dyn okilum_t3::ManagerGateway> = t3.clone();
        Arc::new(Probe {
            gateway: Some(gateway),
            ..Default::default()
        })
    }

    /// Nothing reached T3: no sweep, connection, transport or operation.
    fn assert_no_t3(probe: &Probe, t3: &UnreachableT3, reader: &Reader, after: &str) {
        assert_eq!(probe.sweeps.load(SeqCst), 0, "{after}: no T3 sweep");
        assert!(
            probe.connects.lock().unwrap().is_empty(),
            "{after}: no T3 connection"
        );
        assert_eq!(
            probe.manager_gateways.load(SeqCst),
            0,
            "{after}: no Manager transport"
        );
        assert_eq!(t3.calls(), [] as [&str; 0], "{after}: no T3 operation");
        assert_quiet_reader(reader, after);
    }

    /// No T3 state, status or panel anywhere in the Reader.
    fn assert_quiet_reader(reader: &Reader, after: &str) {
        let navigation = &reader.project_navigation;
        assert!(navigation.t3_gateways.is_empty(), "{after}");
        assert!(navigation.statuses.is_empty(), "{after}: no T3 status");
        assert!(!navigation.dashboard_visible, "{after}");
        assert!(navigation.active.is_none(), "{after}");
    }

    fn assert_no_error_toast(visual: &mut VisualTestContext, after: &str) {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual.debug_bounds("reader-error-toast").is_none(),
            "{after}: no T3 prompt or error"
        );
    }

    fn local_vault(root: &Path) {
        std::fs::create_dir_all(root.join("Notes")).unwrap();
        std::fs::write(root.join("start.md"), "# Start\n\nA plain local note.\n").unwrap();
        std::fs::write(
            root.join("Notes/Second.md"),
            "# Second\n\nmeridian lives here\n",
        )
        .unwrap();
        std::fs::write(
            root.join("app.log"),
            "2026-10-30T10:00:00Z INFO reader started\n2026-10-30T10:00:01Z WARN local only\n",
        )
        .unwrap();
    }

    /// A project with a manager thread, its T3 at `origin`, saved as a
    /// connection too.
    fn configured_project(root: &Path, state: &Path, origin: &str) {
        let folder = root.join("Dev/Areas/okilum");
        std::fs::create_dir_all(folder.join("ops")).unwrap();
        std::fs::write(
            folder.join("ops/project.yaml"),
            format!(
                "name: Okilum\nkind: knowledge\nt3:\n  schema_version: 1\n  environment: test\n  origin: {origin}\n  manager: {{project_id: okilum, thread_id: 'mcp:manager', workspace_mode: local}}\n"
            ),
        )
        .unwrap();
        std::fs::create_dir_all(state).unwrap();
        std::fs::write(
            state.join("t3-connections.json"),
            serde_json::to_vec(&std::collections::BTreeMap::from([("test", origin)])).unwrap(),
        )
        .unwrap();
    }

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
    }

    fn open_reader<'a>(
        cx: &'a mut TestAppContext,
        root: &Path,
        state: &Path,
    ) -> (Entity<Reader>, &'a mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.to_owned()),
                        open_path: Some(root.join("start.md")),
                        index_dir: Some(state.with_extension("index")),
                        session_directory: Some(state.to_owned()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        (entity.unwrap(), visual)
    }

    fn search(reader: &Entity<Reader>, visual: &mut VisualTestContext, text: &str) -> Vec<String> {
        reader.update_in(visual, |r, window, cx| {
            assert!(r.searcher.is_some(), "the index publishes before searching");
            r.open_quick_open(true, window, cx);
            let text = text.to_owned();
            r.quick_open
                .input
                .update(cx, |input, cx| input.set_value(text, window, cx));
            r.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            let rows = r
                .quick_open
                .rows
                .iter()
                .map(|hit| hit.path.clone())
                .collect();
            r.close_quick_open(window, cx);
            rows
        })
    }

    /// The ordinary local paths after startup, each through the Reader's own
    /// entry point: a note, search, Recent and Pinned in the command
    /// palette, and a log from the Logs section.
    fn use_local_reader(reader: &Entity<Reader>, visual: &mut VisualTestContext) {
        reader.update_in(visual, |r, window, cx| {
            r.open_note("Notes/Second.md", None, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.current_rel, "Notes/Second.md")
        });

        assert_eq!(search(reader, visual, "meridian"), ["Notes/Second.md"]);

        reader.update_in(visual, |r, window, cx| {
            r.open_note("start.md", None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.toggle_pin("Notes/Second.md", cx);
            r.open_quick_open(false, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert!(
                r.sidebar.recent.iter().any(|(p, _)| p == "Notes/Second.md"),
                "the opened note is a recent"
            );
            let notes: Vec<_> = r
                .palette_items()
                .into_iter()
                .enumerate()
                .filter_map(|(ix, (section, item))| match item {
                    PaletteItem::Note(entry) => Some((ix, section, entry.path)),
                    _ => None,
                })
                .collect();
            let pinned = notes
                .iter()
                .find(|(_, section, path)| {
                    *section == PaletteSection::Pinned && path == "Notes/Second.md"
                })
                .unwrap_or_else(|| panic!("the pin is in the palette: {notes:?}"));
            r.open_palette_item(pinned.0, window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(!r.quick_open.open);
            assert_eq!(r.pane.current_rel, "Notes/Second.md", "the pin opened");
        });

        reader.update_in(visual, |r, window, cx| {
            r.show_app_section(Section::Logs, window, cx)
        });
        visual.run_until_parked();
        // As the Logs section's row does.
        reader.update_in(visual, |r, window, cx| {
            r.project_navigation.section = Section::Reader;
            r.preview_file("app.log", window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            let preview = r.pane.file_preview.as_ref().expect("the log is open");
            assert_eq!(preview.rel, "app.log");
            assert!(preview.log.is_some(), "the log viewer reads it");
        });
    }

    /// Startup and the local paths of a fresh profile in `directory`: no
    /// project.yaml, no saved T3 connection. The T3 counters are checked
    /// after each stage; the elapsed time is returned for the backstop.
    fn fresh_local_run<'a>(
        cx: &'a mut TestAppContext,
        directory: &Path,
        probe: &Probe,
        t3: &UnreachableT3,
    ) -> (Entity<Reader>, &'a mut VisualTestContext, Duration) {
        let root = directory.join("vault");
        local_vault(&root);
        let state = directory.join("state");
        let started = Instant::now();
        let (reader, visual) = open_reader(cx, &root, &state);
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert_no_t3(probe, t3, r, "startup"));
        assert_no_error_toast(visual, "startup");
        use_local_reader(&reader, visual);
        let elapsed = started.elapsed();
        reader.read_with(visual, |r, _| {
            assert_no_t3(probe, t3, r, "local paths");
            let navigation = &r.project_navigation;
            assert!(
                navigation.t3.entries.is_empty(),
                "no connection means no projects"
            );
            assert!(navigation.discovery.projects.is_empty());
            assert!(navigation.picker.is_none() && navigation.switcher.is_none());
        });
        assert_no_error_toast(visual, "local paths");
        assert!(!state.join("t3-connections.json").exists());
        (reader, visual, elapsed)
    }

    /// A fresh profile never contacts T3, so it never waits on it either:
    /// the counters are the assertion. The backstop times the same flows on
    /// this host twice, first with a T3 that answers at once, then with one
    /// that blocks every sweep and call for `HUNG_T3`; the blocked run must
    /// stay within the baseline plus a generous margin and below `HUNG_T3`.
    #[gpui::test]
    fn a_fresh_local_profile_never_contacts_or_waits_on_t3(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let t3 = Arc::new(UnreachableT3::default());
        let probe = probe(&t3);
        let _installed = t3_probe::install(probe.clone());
        init(cx);

        let (_, _, baseline) = fresh_local_run(cx, &temp.path().join("baseline"), &probe, &t3);
        *probe.delay.lock().unwrap() = Some(HUNG_T3);
        *t3.delay.lock().unwrap() = Some(HUNG_T3);
        let (reader, visual, blocked) =
            fresh_local_run(cx, &temp.path().join("blocked"), &probe, &t3);
        let bound = baseline + baseline.max(MARGIN);
        diagnostic_error!(
            "#1521 same-host timing: baseline {baseline:?}, blocking T3 {blocked:?}, bound {bound:?}"
        );
        assert!(
            blocked < bound && blocked < HUNG_T3,
            "with T3 blocked the local paths took {blocked:?} (baseline {baseline:?}, bound {bound:?}): they waited on T3"
        );

        reader.update_in(visual, |r, window, cx| {
            r.show_app_section(Section::Projects, window, cx)
        });
        visual.run_until_parked();
        assert_eq!(probe.sweeps.load(SeqCst), 0, "no configured T3 connection");
        assert_eq!(t3.calls(), [] as [&str; 0]);
        reader.read_with(visual, |r, cx| {
            let picker = r.project_navigation.picker.as_ref().unwrap().read(cx);
            assert!(picker.model().connection_error().is_some());
            assert!(picker.model().groups().is_empty());
        });
        assert!(!temp
            .path()
            .join("blocked/state/t3-connections.json")
            .exists());
    }

    /// Projects configured, T3 unreachable: the Reader stays local and
    /// usable, also while the Projects view waits on a blocked T3, and the
    /// unreachable status shows in the Projects view only, once opened.
    #[gpui::test]
    fn configured_projects_stay_lazy_and_an_unreachable_t3_shows_only_in_projects(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        local_vault(&root);
        let mut endpoint = Endpoint::new();
        let origin = endpoint.origin();
        let state = temp.path().join("state");
        configured_project(&root, &state, &origin);
        let t3 = Arc::new(UnreachableT3::default());
        let probe = probe(&t3);
        let (release, gate) = async_channel::bounded(1);
        *probe.gate.lock().unwrap() = Some(gate);
        let _installed = t3_probe::install(probe.clone());
        init(cx);

        let (reader, visual) = open_reader(cx, &root, &state);
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert_no_t3(&probe, &t3, r, "startup"));
        assert_no_error_toast(visual, "startup");

        use_local_reader(&reader, visual);
        reader.read_with(visual, |r, _| {
            assert_eq!(
                probe.sweeps.load(SeqCst),
                1,
                "the names palette requests Projects"
            );
            assert!(
                r.palette_projects("", 8).is_empty(),
                "a manifest is not a T3 listing"
            );
            assert!(r.project_navigation.picker.is_none());
        });
        assert_no_error_toast(visual, "local paths");

        reader.update_in(visual, |r, window, cx| {
            r.show_app_section(Section::Projects, window, cx)
        });
        visual.run_until_parked();
        assert_eq!(
            probe.sweeps.load(SeqCst),
            1,
            "the page shares the palette request"
        );
        assert!(
            probe.connects.lock().unwrap().is_empty(),
            "T3 is still blocked"
        );

        // The blocked sweep does not hold up the local Reader.
        reader.update_in(visual, |r, window, cx| {
            r.open_note("start.md", None, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert_eq!(r.pane.current_rel, "start.md"));
        assert_eq!(search(&reader, visual, "meridian"), ["Notes/Second.md"]);
        reader.read_with(visual, |r, _| {
            assert!(
                r.project_navigation.statuses.is_empty(),
                "T3 is still blocked"
            );
        });
        assert_eq!(t3.calls(), [] as [&str; 0]);
        assert_no_error_toast(visual, "a blocked T3");

        release.try_send(()).unwrap();
        visual.run_until_parked();
        assert_eq!(
            *probe.connects.lock().unwrap(),
            [("test".to_owned(), origin.clone())]
        );
        // The picker reads the selected server identity when starting the directory.
        assert_eq!(t3.calls(), ["list_projects", "server_identity"]);
        assert_eq!(probe.manager_gateways.load(SeqCst), 0);
        reader.read_with(visual, |r, cx| {
            let navigation = &r.project_navigation;
            let picker = navigation.picker.as_ref().unwrap().read(cx);
            assert!(picker
                .model()
                .connection_error()
                .is_some_and(|detail| detail.contains(UNREACHABLE)));
            assert!(picker.model().groups().is_empty());
            assert!(navigation.active.is_none());
        });
        assert_no_error_toast(visual, "an unreachable T3");

        // No real transport bypassed the fake. Positive control: a
        // connection to the endpoint is counted once the listener has it.
        assert_eq!(
            endpoint.accepted_within(0),
            0,
            "nothing reached the T3 origin"
        );
        let _client =
            std::net::TcpStream::connect(endpoint.listener.local_addr().unwrap()).unwrap();
        assert_eq!(endpoint.accepted_within(1), 1);
    }

    #[gpui::test]
    fn disabled_agents_block_explicit_entries_and_revoke_a_running_module_without_restart(
        cx: &mut TestAppContext,
    ) {
        use reader_features::{set_enabled, Feature};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let state = temp.path().join("state");
        local_vault(&root);
        let endpoint = Endpoint::new();
        configured_project(&root, &state, &endpoint.origin());
        let original = std::fs::read(root.join("start.md")).unwrap();
        let t3 = Arc::new(UnreachableT3::default());
        let probe = probe(&t3);
        let _installed = t3_probe::install(probe.clone());
        init(cx);
        cx.update(|cx| reader_features::install(&state, cx));
        let (reader, visual) = open_reader(cx, &root, &state);
        visual.run_until_parked();
        assert!(visual.debug_bounds("title-switcher").is_none());
        reader.update_in(visual, |reader, window, cx| {
            reader.show_app_section(Section::Projects, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert_no_t3(&probe, &t3, reader, "disabled explicit Projects")
        });
        assert_eq!(search(&reader, visual, "meridian"), ["Notes/Second.md"]);
        visual.update(|_, cx| set_enabled(Feature::Agents, true, cx));
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("title-switcher").is_some(),
            "enabled UI appears without restart"
        );
        reader.update_in(visual, |reader, window, cx| {
            reader.show_app_section(Section::Projects, window, cx)
        });
        visual.run_until_parked();
        assert!(
            probe.sweeps.load(SeqCst) > 0,
            "positive control: the enabled entry reaches the real connection path"
        );
        assert!(
            !t3.calls().is_empty(),
            "positive control: T3 operations ran"
        );
        visual.update(|_, cx| set_enabled(Feature::Agents, false, cx));
        visual.run_until_parked();
        let before = t3.calls();
        reader.update_in(visual, |reader, window, cx| {
            reader.show_app_section(Section::Projects, window, cx)
        });
        visual.executor().advance_clock(Duration::from_secs(16));
        visual.run_until_parked();
        assert_eq!(
            t3.calls(),
            before,
            "disabled module cannot restart from a stale action/timer"
        );
        reader.read_with(visual, |reader, _| {
            assert!(reader.project_navigation.active.is_none());
            assert!(!reader.project_open);
        });
        assert_eq!(std::fs::read(root.join("start.md")).unwrap(), original);
    }

    #[cfg(target_os = "linux")]
    const BOUNDARY_CHILD: &str = "OKILUM_1521_LIBC_BOUNDARY_CHILD";

    /// The same flows with the real T3 transports and no fake, watched at
    /// the libc boundary (see `libc_boundary`) in a child process of their
    /// own, run with a deadline and killed and reaped past it: a fresh profile, then a configured project whose T3 refuses
    /// every connection. Neither opens a socket, looks up a name or spawns
    /// a process; the Projects view then really connects to the configured
    /// origin, and only there shows T3 as unreachable.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn local_reader_flows_open_no_socket_lookup_or_process(cx: &mut TestAppContext) {
        const NAME: &str = "reader_project_navigation::local_reader_without_t3_tests::local_reader_flows_open_no_socket_lookup_or_process";
        if std::env::var_os(BOUNDARY_CHILD).is_none() {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .env(BOUNDARY_CHILD, "1");
            // Loopback only: no proxy may stand between reqwest and the origin.
            for proxy in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ] {
                child.env_remove(proxy);
            }
            let scratch = tempfile::tempdir().unwrap();
            let shim = super::libc_boundary::build(scratch.path());
            let (stdout, stderr) = (scratch.path().join("stdout"), scratch.path().join("stderr"));
            child
                .env("LD_PRELOAD", &shim)
                .env(super::libc_boundary::EVENTS, scratch.path().join("events"))
                .stdin(std::process::Stdio::null())
                .stdout(std::fs::File::create(&stdout).unwrap())
                .stderr(std::fs::File::create(&stderr).unwrap());
            let mut running = child.spawn().expect("run the libc boundary child");
            let deadline = Instant::now() + CHILD_DEADLINE;
            let status = loop {
                if let Some(status) = running.try_wait().unwrap() {
                    break Some(status);
                }
                if Instant::now() >= deadline {
                    let _ = running.kill();
                    running.wait().expect("reap the killed child");
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            let stdout = std::fs::read_to_string(&stdout).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr).unwrap_or_default();
            let Some(status) = status else {
                panic!("libc boundary child killed after {CHILD_DEADLINE:?}\n{stdout}\n{stderr}");
            };
            assert!(
                status.success() && stdout.contains("test result: ok. 1 passed"),
                "libc boundary child failed: {status}\n{stdout}\n{stderr}"
            );
            return;
        }

        super::libc_boundary::arm();
        // Real transports, with the token a connected keychain would hold.
        let probe = Arc::new(Probe {
            token: Some(okilum_t3::StoredToken {
                access_token: "synthetic-1521".into(),
                expires_at: u64::MAX,
                scope: "mcp".into(),
                client_id: "okilum-test".into(),
            }),
            ..Default::default()
        });
        let _installed = t3_probe::install(probe.clone());
        init(cx);
        let temp = tempfile::tempdir().unwrap();

        let fresh = temp.path().join("fresh");
        local_vault(&fresh);
        let fresh_state = temp.path().join("fresh-state");
        {
            let (reader, visual) = open_reader(cx, &fresh, &fresh_state);
            visual.run_until_parked();
            use_local_reader(&reader, visual);
            reader.read_with(visual, |r, _| assert_quiet_reader(r, "fresh profile"));
            assert_no_error_toast(visual, "fresh profile");
        }
        assert_eq!(
            super::libc_boundary::events(),
            [] as [String; 0],
            "a fresh profile reaches out to nothing"
        );

        // T3 accepts and drops every connection, so each attempt fails fast.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server = {
            let (accepted, stop) = (accepted.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            drop(stream);
                            accepted.fetch_add(1, SeqCst);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            })
        };
        let configured = temp.path().join("configured");
        local_vault(&configured);
        let configured_state = temp.path().join("configured-state");
        configured_project(&configured, &configured_state, &format!("http://{address}"));
        let (reader, visual) = open_reader(cx, &configured, &configured_state);
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_quiet_reader(r, "configured project at startup");
            assert!(r.palette_projects("", 8).is_empty());
        });
        assert_no_error_toast(visual, "configured project");
        assert_eq!(
            super::libc_boundary::events(),
            [] as [String; 0],
            "a configured project is not contacted until asked"
        );
        assert_eq!(accepted.load(SeqCst), 0);
        assert_eq!(probe.sweeps.load(SeqCst), 0);

        // Positive control, same instrument: the Projects view connects to
        // the configured T3 through the real MCP and session transports.
        reader.update_in(visual, |r, window, cx| {
            r.show_app_section(Section::Projects, window, cx)
        });
        visual.run_until_parked();
        assert!(probe.sweeps.load(SeqCst) > 0, "the Projects view asks T3");
        assert_eq!(
            *probe.connects.lock().unwrap(),
            [("test".to_owned(), format!("http://{address}"))]
        );
        let events = super::libc_boundary::events();
        assert!(
            events.contains(&format!("connect {address}")),
            "the Projects view connects to T3: {events:?}"
        );
        assert!(
            events
                .iter()
                .all(|event| event == &format!("connect {address}")),
            "nothing but the configured T3: {events:?}"
        );
        let deadline = Instant::now() + READY;
        while accepted.load(SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            accepted.load(SeqCst) > 0,
            "the T3 origin saw the connection"
        );
        stop.store(true, SeqCst);
        server.join().unwrap();
        reader.read_with(visual, |r, cx| {
            let navigation = &r.project_navigation;
            let picker = navigation.picker.as_ref().unwrap().read(cx);
            assert!(picker.model().connection_error().is_some());
            assert!(navigation.active.is_none());
        });
        assert_no_error_toast(visual, "an unreachable T3");

        // Positive controls for the T3 stream transport, lookup and spawn.
        let before = super::libc_boundary::events().len();
        let _ = tungstenite::connect(format!("ws://{address}/"));
        assert!(super::libc_boundary::events()[before..].contains(&format!("connect {address}")));
        let before = super::libc_boundary::events().len();
        let _ = std::net::ToSocketAddrs::to_socket_addrs(&("localhost", 80));
        assert!(super::libc_boundary::events()[before..]
            .iter()
            .any(|event| event == "getaddrinfo localhost"));
        assert_eq!(super::libc_boundary::spawns(), 0);
        let _ = std::process::Command::new("true").status();
        assert!(super::libc_boundary::spawns() > 0, "a spawn is seen");
    }

    /// #2346: Waiting for me asks T3 for the bound manager's pending questions
    /// only while Now is shown, with the exact source identity. Disabling Now
    /// sends nothing, also for a read already waiting to connect.
    #[gpui::test]
    fn now_waiting_reads_pending_questions_only_while_now_is_shown(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        local_vault(&root);
        let endpoint = Endpoint::new();
        let state = temp.path().join("state");
        configured_project(&root, &state, &endpoint.origin());
        let t3 = Arc::new(UnreachableT3::default());
        *t3.pending.lock().unwrap() = Some(vec!["q1".into()]);
        let probe = probe(&t3);
        let _installed = t3_probe::install(probe.clone());
        init(cx);
        let (reader, visual) = open_reader(cx, &root, &state);
        visual.run_until_parked();
        let files = |root: &Path| {
            let mut files = Vec::new();
            let mut pending = vec![root.to_owned()];
            while let Some(dir) = pending.pop() {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let entry = entry.unwrap();
                    let metadata = entry.metadata().unwrap();
                    if metadata.is_dir() {
                        pending.push(entry.path());
                    } else {
                        files.push((entry.path(), metadata.len(), metadata.modified().ok()));
                    }
                }
            }
            files.sort();
            files
        };
        let before = files(&root);
        let asked = |t3: &UnreachableT3| {
            t3.calls()
                .iter()
                .filter(|call| **call == "pending_requests")
                .count()
        };

        reader.update_in(visual, |r, window, cx| {
            r.refresh_service_metadata(window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(r.project_navigation.discovered);
            assert_eq!(r.project_navigation.discovery.projects.len(), 1);
            assert_eq!(r.waiting.view().sources, 0);
        });
        assert_eq!(asked(&t3), 0, "Tree never reads Waiting");

        reader.update_in(visual, |r, window, cx| r.set_now_enabled(true, window, cx));
        visual.run_until_parked();
        assert_eq!(asked(&t3), 1, "showing Now reads once; no poller");
        reader.read_with(visual, |r, _| {
            let view = r.waiting.view();
            assert!(!view.partial(), "{view:?}");
            assert_eq!(view.rows.len(), 1, "{view:?}");
            let row = &view.rows[0];
            assert_eq!(row.request_id, "q1");
            assert_eq!(row.source.thread_id, "mcp:manager");
            assert_eq!(row.source.environment, "test");
            assert_eq!(row.source.project_id, "okilum");
            assert!(row.source.folder.ends_with("Dev/Areas/okilum"));
            assert!(!row.stale);
        });

        let (release, gate) = async_channel::bounded(1);
        *probe.gate.lock().unwrap() = Some(gate);
        reader.update_in(visual, |r, window, cx| r.refresh_waiting(window, cx));
        reader.update_in(visual, |r, window, cx| r.set_now_enabled(false, window, cx));
        release.try_send(()).unwrap();
        visual.run_until_parked();
        *probe.gate.lock().unwrap() = None;
        assert_eq!(asked(&t3), 1, "a disabled Now dispatches no Waiting read");
        reader.read_with(visual, |r, _| assert_eq!(r.waiting.view().sources, 0));

        reader.update_in(visual, |r, window, cx| {
            r.refresh_service_metadata(window, cx)
        });
        visual.run_until_parked();
        assert_eq!(asked(&t3), 1, "discovery with Now disabled reads nothing");
        assert_eq!(
            files(&root),
            before,
            "Now and Waiting never write to the vault"
        );
    }
}
