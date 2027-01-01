//! Reader-coupled workspace/tree glue for
//! `okilum_shell_project::reader_project_navigation` (#3401, epic #3241). Its
//! Reader workspace, icon save and local-without-T3 tests run from
//! `tests/reader.rs` (`reader_project_navigation`) (#3983, #4008).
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

/// Entry points for the Project workspace integration harness (#3983, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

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
        self.sidebar.files_revealed = true;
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
            let now = self.render_workbench(window, cx);
            // The feed draws the handle itself, with its keys. Every other
            // state of Now draws it here, so it is never focused undrawn (#4317).
            if self.can_focus_now_feed() {
                return now;
            }
            let pane = div().size_full().track_focus(&self.now_feed_focus);
            pane.child(now).into_any_element()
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
                self.pane.navigation.history.remember_place(
                    &self.vault_root,
                    &self.pane.current_rel,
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
