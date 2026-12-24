//! A minimal `Host` for dashboard GPUI tests.
use super::*;
use okilum_shell_kit::reader_sidebar;
use okilum_t3::projects::{catalog, Kind};
use okilum_t3::ServerIdentity;

/// What a layout test draws in the host window.
pub(super) type Content = Box<dyn Fn(&TestHost, &mut Context<TestHost>) -> AnyElement>;

pub(super) struct TestHost {
    pub(super) vault_root: PathBuf,
    pub(super) vault: Arc<okilum_core::Vault>,
    pub(super) navigation: crate::reader_project_navigation::State<()>,
    pub(super) sidebar: reader_sidebar::State,
    pub(super) file_menu: Option<(Entity<gpui_component::menu::PopupMenu>, Point<Pixels>)>,
    pub(super) window: gpui::AnyWindowHandle,
    pub(super) link_notice: Option<String>,
    /// The durable session directory, when a test needs one.
    pub(super) state: Option<PathBuf>,
    /// What the window draws, when a test measures layout.
    pub(super) content: Option<Content>,
}

impl TestHost {
    pub(super) fn new(vault_root: PathBuf, window: gpui::AnyWindowHandle) -> Self {
        Self {
            vault_root,
            vault: Arc::new(okilum_core::Vault::from_note_paths(std::iter::empty())),
            navigation: Default::default(),
            sidebar: Default::default(),
            file_menu: None,
            window,
            link_notice: None,
            state: None,
            content: None,
        }
    }
}

impl Render for TestHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.content {
            Some(content) => content(self, cx),
            None => div().into_any_element(),
        }
    }
}

impl Host for TestHost {
    type Saved = ();

    fn navigation(&self) -> &crate::reader_project_navigation::State<()> {
        &self.navigation
    }
    fn navigation_mut(&mut self) -> &mut crate::reader_project_navigation::State<()> {
        &mut self.navigation
    }
    fn is_single_file(&self) -> bool {
        false
    }
    fn vault_root(&self) -> &Path {
        &self.vault_root
    }
    fn vault(&self) -> &Arc<okilum_core::Vault> {
        &self.vault
    }
    fn open_vault_roots(&self, _cx: &Context<Self>) -> Vec<PathBuf> {
        vec![self.vault_root.clone()]
    }
    fn open_project_vault(
        &mut self,
        _root: PathBuf,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    fn session_directory(&self) -> Option<&Path> {
        self.state.as_deref()
    }
    fn project_request(&self) -> u64 {
        0
    }
    fn project_view(&self) -> Option<&Entity<crate::project::ProjectView>> {
        None
    }
    fn sidebar(&self) -> &reader_sidebar::State {
        &self.sidebar
    }
    fn sidebar_mut(&mut self) -> &mut reader_sidebar::State {
        &mut self.sidebar
    }
    fn save_sidebar(&self, _cx: &mut Context<Self>) {}
    fn file_menu_mut(
        &mut self,
    ) -> &mut Option<(Entity<gpui_component::menu::PopupMenu>, Point<Pixels>)> {
        &mut self.file_menu
    }
    fn default_new_project_folder(&self) -> String {
        String::new()
    }
    fn project_picker_open(&self) -> bool {
        false
    }
    fn pointer_on_switcher(&self, _position: Point<Pixels>) -> bool {
        false
    }
    fn cancel_workspace_restore(&mut self) {}
    fn close_project_switcher(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn restore_document_focus(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn refresh_palette_sections(&mut self, _cx: &mut Context<Self>) {}
    fn refresh_waiting(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn finish_enter_t3_project(
        &mut self,
        project: Project,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.navigation.active = Some(project);
    }
    fn leave_vault_project(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn open_project_files(
        &mut self,
        _folder: Option<&str>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    fn dashboard_note_preview(
        &self,
        row: gpui::Stateful<gpui::Div>,
        _path: &str,
        _label: String,
    ) -> gpui::AnyElement {
        row.into_any_element()
    }
    fn open_dashboard_note(&mut self, _path: &str, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn open_dashboard_note_at_top(
        &mut self,
        _path: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    fn open_outside_file(&mut self, _path: &Path, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn set_backlinks_panel_open(&mut self, _open: bool) {}
    fn show_dashboard_manager(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn open_t3_settings(&mut self, _cx: &mut Context<Self>) {}
    fn set_link_notice(&mut self, notice: String) {
        self.link_notice = Some(notice);
    }
    fn open_okilum_link(&mut self, _link: &str, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn window_handle(&self) -> gpui::AnyWindowHandle {
        self.window
    }
}

pub(super) fn make_entry(
    vault_root: &Path,
    id: &str,
    raw_project_id: &str,
    name: &str,
    peer: Option<ServerIdentity>,
) -> T3Entry {
    let folder = vault_root.join(name);
    T3Entry {
        id: id.to_owned(),
        peer,
        group: catalog::Group::Brain,
        vault_folder: Some(folder.clone()),
        vault_root: Some(vault_root.to_path_buf()),
        vault_name: None,
        linked_vault_issue: None,
        workspace_root: Some(folder.to_string_lossy().into_owned()),
        local_workspace: None,
        sort_name: None,
        cadence: None,
        archived: false,
        repository: None,
        activity: Default::default(),
        threads: Vec::new(),
        project: Project {
            folder,
            name: name.to_owned(),
            kind: Kind::Knowledge,
            manager_project: None,
            manager: okilum_t3::projects::Manager::NotStarted,
            environment: None,
            appearance: okilum_t3::projects::Appearance {
                executor_project: Some(raw_project_id.to_owned()),
                ..Default::default()
            },
        },
    }
}

pub(super) fn make_thread(id: &str, project_id: &str) -> Thread {
    Thread {
        id: id.to_owned(),
        project_id: project_id.to_owned(),
        title: format!("Thread {id}"),
        status: "idle".into(),
        ..Default::default()
    }
}
