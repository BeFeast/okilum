//! Project picker, T3 directory/dashboard, icon cache, and status sweeps below
//! the app crate (#3401, epic #3241). Nothing here knows `Reader`.
use crate::prelude::*;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use okilum_shell_kit::projects_picker::{
    picker::PickerModel, ConnectionAction, LeaveProject, NewProject, OpenInT3, Presentation,
    ProjectMenu, ProjectsPicker, Selected,
};
use okilum_shell_kit::reader_sidebar;
use okilum_t3::projects::{
    icon::{Counterpart, ProjectIcon, Saved as IconSaved},
    Discovery, Project,
};

pub mod t3_picker;

#[cfg(test)]
mod token_tests;

pub type Gateways = std::collections::BTreeMap<String, Arc<dyn okilum_t3::ManagerGateway>>;

/// Local metadata and logo paths are available before any network operation.
pub fn cached_project_icons(
    state: Option<&Path>,
    projects: &[Project],
) -> std::collections::BTreeMap<PathBuf, Counterpart> {
    let Some(state) = state else {
        return Default::default();
    };
    let origins = project::browser_connections(state, projects).unwrap_or_default();
    okilum_t3::projects::icon::cache::load(&state.join("project-logos"), projects, &origins)
}

/// Drop cached metadata of this vault's renamed, deleted or rebound projects
/// (#1948). `projects` is the vault's whole discovery; a one-project refresh
/// never collects. Without readable T3 connections nothing is collected.
pub fn collect_project_icons(state: Option<&Path>, vault: &Path, projects: &[Project]) {
    let Some(state) = state else { return };
    let Ok(origins) = project::browser_connections(state, projects) else {
        return;
    };
    let cache = state.join("project-logos");
    if let Err(error) = okilum_t3::projects::icon::cache::collect(&cache, vault, projects, &origins)
    {
        diagnostic_error!("Project icon cache: {error:#}");
    }
}

pub fn store_project_icons(
    state: Option<&Path>,
    projects: &[Project],
    refresh: &okilum_t3::projects::icon::CounterpartRefresh,
) {
    let Some(state) = state else { return };
    let origins = project::browser_connections(state, projects).unwrap_or_default();
    if let Err(error) = okilum_t3::projects::icon::cache::store(
        &state.join("project-logos"),
        projects,
        &origins,
        refresh,
    ) {
        diagnostic_error!("Project icon cache: {error:#}");
    }
}

pub fn refresh_project_icons(
    vault: &Path,
    projects: &[Project],
    gateways: &Gateways,
    state: Option<&Path>,
) -> okilum_t3::projects::icon::CounterpartRefresh {
    let logos = state.map(|state| state.join("project-logos"));
    let refresh = okilum_t3::projects::icon::refresh_counterparts(
        vault,
        projects,
        gateways,
        logos.as_deref(),
    );
    store_project_icons(state, projects, &refresh);
    refresh
}

/// A project's icon as shown before a save, put back if the save fails.
pub struct ShownIcon {
    pub link: Option<Counterpart>,
    pub manifest: Option<ProjectIcon>,
}

/// Read the two separate OS credential audiences on the UI thread, then build
/// the shared gateway off-thread. Merely reading never pairs or opens a browser.
/// A saved but invalid native bearer is an error, never an MCP fallback.
pub fn restore_gateway(
    env: okilum_t3::Environment,
    mcp: Option<Arc<dyn okilum_t3::ManagerGateway>>,
    access: okilum_t3::NetworkAccess,
    cx: &App,
) -> Task<anyhow::Result<Arc<dyn okilum_t3::ManagerGateway>>> {
    project::credentials::Store::default().gateway(env, mcp, access, cx)
}

/// Projects, icons and read-only summaries use the native bearer on
/// Linux and macOS. MCP remains available when no native credential exists.
#[cfg(any(test, feature = "test-support"))]
pub fn manager_gateway(
    env: okilum_t3::Environment,
    mcp: Arc<dyn okilum_t3::ManagerGateway>,
    native: Option<okilum_t3::stream::NativeToken>,
    access: okilum_t3::NetworkAccess,
) -> anyhow::Result<Arc<dyn okilum_t3::ManagerGateway>> {
    project::credentials::manager_gateway(env, mcp, native, access)
}

/// One gateway per T3 connection saved on this machine (t3-connections.json,
/// written when the Manager panel connects): native bearer reads and icon
/// writes, with the separate MCP fallback. `None` once the host is gone.
pub async fn t3_gateways<H: Host>(
    this: &WeakEntity<H>,
    state: Option<PathBuf>,
    cx: &mut AsyncWindowContext,
) -> Option<Gateways> {
    let access = this
        .update_in_own_window(cx, |_, _, cx| {
            reader_features::access(reader_features::Feature::Agents, cx)
        })
        .ok()?;
    if !access.allowed() {
        return None;
    }
    #[cfg(any(test, feature = "test-support"))]
    let probe = t3_probe::sweep().await;
    let projects = this
        .update_in_own_window(cx, |host, _, _| {
            host.navigation().discovery.projects.clone()
        })
        .ok()?;
    let connections = cx
        .background_executor()
        .spawn(async move {
            match state {
                Some(state) => project::browser_connections(&state, &projects),
                None => Ok(std::collections::BTreeMap::<String, String>::new()),
            }
        })
        .await;
    let mut gateways = Gateways::new();
    if let Ok(connections) = connections {
        for (alias, origin) in connections {
            let Ok(env) = okilum_t3::Environment::new(&alias, &origin) else {
                continue;
            };
            #[cfg(any(test, feature = "test-support"))]
            if let Some(gateway) = probe.as_ref().and_then(|p| p.connect(&alias, &origin)) {
                gateways.insert(alias.clone(), gateway);
                continue;
            }
            #[cfg(any(test, feature = "test-support"))]
            let mcp = probe.as_ref().and_then(|p| p.token.clone()).map(|token| {
                Arc::new(
                    okilum_t3::McpGateway::new(env.clone(), Some(token))
                        .unwrap()
                        .with_access(access.clone()),
                ) as Arc<dyn okilum_t3::ManagerGateway>
            });
            #[cfg(not(any(test, feature = "test-support")))]
            let mcp = None;
            let task = this
                .update_in_own_window(cx, |_, _, cx| restore_gateway(env, mcp, access.clone(), cx))
                .ok()?;
            let gateway = task.await;
            match gateway {
                Ok(gateway) => {
                    gateways.insert(alias, gateway);
                }
                Err(error) => {
                    diagnostic_error!("okilum: T3 connection {alias} unusable: {error:#}")
                }
            }
        }
    }
    Some(gateways)
}

/// Test-only instrument (#1521): every attempt this module makes to reach T3
/// is counted, also those that would fail, and a probed connection gets a
/// fake gateway in place of the native bearer and MCP transports.
#[cfg(any(test, feature = "test-support"))]
pub mod t3_probe {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Probe {
        /// `t3_gateways` entries: status sweeps and on-demand icon connects.
        pub sweeps: AtomicUsize,
        /// The (alias, origin) of every T3 connection a sweep opened.
        pub connects: Mutex<Vec<(String, String)>>,
        /// Manager transports built through `manager_gateway`.
        pub manager_gateways: AtomicUsize,
        /// What every probed connection gets instead of a real transport;
        /// without one, the real transports are built.
        pub gateway: Option<Arc<dyn okilum_t3::ManagerGateway>>,
        /// The stored token real transports get, as the keychain would
        /// give it; the test platform's keychain is always empty.
        pub token: Option<okilum_t3::StoredToken>,
        /// While set, a sweep waits here before it reads any connection.
        pub gate: Mutex<Option<async_channel::Receiver<()>>>,
        /// While set, a sweep blocks its thread this long, as a hung T3
        /// connect would.
        pub delay: Mutex<Option<std::time::Duration>>,
    }

    impl Probe {
        pub fn connect(
            &self,
            alias: &str,
            origin: &str,
        ) -> Option<Arc<dyn okilum_t3::ManagerGateway>> {
            self.connects
                .lock()
                .unwrap()
                .push((alias.into(), origin.into()));
            self.gateway.clone()
        }
    }

    thread_local! {
        static CURRENT: std::cell::RefCell<Option<Arc<Probe>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// The probe of this test thread, until the returned guard drops.
    pub fn install(probe: Arc<Probe>) -> Installed {
        crate::hooks::install_manager_gateway_probe(record_manager_gateway);
        CURRENT.with(|current| *current.borrow_mut() = Some(probe));
        Installed
    }

    pub struct Installed;
    impl Drop for Installed {
        fn drop(&mut self) {
            CURRENT.with(|current| current.borrow_mut().take());
        }
    }

    fn current() -> Option<Arc<Probe>> {
        CURRENT.with(|current| current.borrow().clone())
    }

    pub async fn sweep() -> Option<Arc<Probe>> {
        let probe = current()?;
        probe.sweeps.fetch_add(1, SeqCst);
        let delay = *probe.delay.lock().unwrap();
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
        let gate = probe.gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            let _ = gate.recv().await;
        }
        Some(probe)
    }

    pub fn record_manager_gateway() {
        if let Some(probe) = current() {
            probe.manager_gateways.fetch_add(1, SeqCst);
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Reader,
    Projects,
    Inbox,
    Logs,
}

pub struct State<S> {
    pub section: Section,
    pub t3: t3_picker::Directory,
    pub discovery: Discovery,
    pub status_managers: std::collections::BTreeMap<PathBuf, okilum_t3::projects::Manager>,
    pub statuses: std::collections::BTreeMap<PathBuf, okilum_t3::projects::Status>,
    /// Latest T3 activity per project folder, from the same status sweep.
    /// Empty while T3 cannot be read; Now then orders by folder activity.
    pub activity: std::collections::BTreeMap<PathBuf, u64>,
    pub loading: bool,
    /// The T3 connections of the last status sweep, kept for icon writes.
    pub t3_gateways: Gateways,
    /// Credential changes invalidate remote results without cancelling discovery.
    pub gateway_generation: u64,
    /// `discovery` holds this vault's scan, possibly empty (#1518).
    pub discovered: bool,
    pub generation: u64,
    pub active: Option<Project>,
    pub dashboard_visible: bool,
    pub saved: Option<S>,
    /// Shared Project presentation for this vault, persisted independently of Tree.
    pub layout: Option<reader_layout::ViewLayout>,
    /// The shared #1520 picker is the Projects section surface.
    pub picker: Option<Entity<ProjectsPicker>>,
    /// The same picker as the title-bar switcher's popover (#1519), fed by
    /// the same discovery and status sync.
    pub switcher: Option<Entity<ProjectsPicker>>,
}

impl<S> Default for State<S> {
    fn default() -> Self {
        Self {
            section: Section::default(),
            t3: t3_picker::Directory::default(),
            discovery: Discovery::default(),
            status_managers: Default::default(),
            statuses: Default::default(),
            activity: Default::default(),
            loading: false,
            t3_gateways: Gateways::default(),
            gateway_generation: 0,
            discovered: false,
            generation: 0,
            active: None,
            dashboard_visible: false,
            saved: None,
            layout: None,
            picker: None,
            switcher: None,
        }
    }
}

/// App-level hooks implemented by `Reader` so the Projects picker, T3
/// directory/dashboard, icon picker, and New Project flows live outside
/// `okilum-shell`.
pub trait Host: Sized + 'static {
    type Saved: 'static;

    fn navigation(&self) -> &State<Self::Saved>;
    fn navigation_mut(&mut self) -> &mut State<Self::Saved>;
    fn is_single_file(&self) -> bool;
    fn vault_root(&self) -> &Path;
    fn vault(&self) -> &Arc<Vault>;
    fn open_vault_roots(&self, cx: &Context<Self>) -> Vec<PathBuf>;
    fn open_project_vault(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>);
    fn session_directory(&self) -> Option<&Path>;
    fn project_request(&self) -> u64;
    fn project_view(&self) -> Option<&Entity<project::ProjectView>>;
    fn sidebar(&self) -> &reader_sidebar::State;
    fn sidebar_mut(&mut self) -> &mut reader_sidebar::State;
    fn save_sidebar(&self, cx: &mut Context<Self>);
    fn file_menu_mut(&mut self) -> &mut Option<(Entity<PopupMenu>, Point<Pixels>)>;
    fn default_new_project_folder(&self) -> String;
    fn project_picker_open(&self) -> bool;
    fn pointer_on_switcher(&self, position: Point<Pixels>) -> bool;
    fn cancel_workspace_restore(&mut self);
    fn close_project_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn restore_document_focus(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn refresh_palette_sections(&mut self, cx: &mut Context<Self>);
    fn refresh_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn finish_enter_t3_project(
        &mut self,
        project: Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn leave_vault_project(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn open_project_files(
        &mut self,
        folder: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn dashboard_note_preview(
        &self,
        row: gpui::Stateful<gpui::Div>,
        path: &str,
        label: String,
    ) -> gpui::AnyElement;
    fn open_dashboard_note(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>);
    fn open_dashboard_note_at_top(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn open_outside_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>);
    fn set_backlinks_panel_open(&mut self, open: bool);
    fn show_dashboard_manager(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn open_t3_settings(&mut self, cx: &mut Context<Self>);
    fn set_link_notice(&mut self, notice: String);
    /// Opens an `okilum://` link (a vault note or file) as an external link would.
    fn open_okilum_link(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>);
    /// The window this host renders in.
    fn window_handle(&self) -> gpui::AnyWindowHandle;
}

pub fn show_app_section<H: Host>(
    host: &mut H,
    section: Section,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    // Logs is its own module (#3598): the caller checks that switch, so its
    // section opens with Agents off. Every other section belongs to Agents.
    if section != Section::Logs && !reader_features::enabled(reader_features::Feature::Agents, cx) {
        return;
    }
    host.cancel_workspace_restore();
    let nav = host.navigation_mut();
    nav.section = section;
    nav.generation = nav.generation.wrapping_add(1);
    nav.loading = false;
    if section != Section::Projects {
        release_picker_focus(host, window, cx);
    }
    if section == Section::Projects {
        let generation = host.navigation().generation;
        host.navigation_mut().loading = true;
        ensure_projects_picker(host, window, cx);
        let loading = host.navigation().t3.loading;
        let active = host.navigation().active.as_ref().map(|p| p.folder.clone());
        if let Some(picker) = host.navigation().picker.clone() {
            picker.update(cx, |picker, cx| {
                picker.set_loading(loading, cx);
                picker.set_active(active, cx);
                picker.focus_input(window, cx);
            });
        }
        t3_picker::ensure_t3_picker(host, cx);
        if !host.navigation().discovered {
            discover_projects(host, generation, window, cx);
        }
    }
    cx.notify();
}

/// Rescan manifests off the UI thread and feed every mounted picker.
pub fn discover_projects<H: Host>(
    host: &mut H,
    generation: u64,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if !reader_features::enabled(reader_features::Feature::Agents, cx) {
        return;
    }
    let vault = host.vault_root().to_path_buf();
    let state = host.session_directory().map(Path::to_path_buf);
    cx.spawn_in(window, async move |this, cx| {
        let (discovery, icons) = cx
            .background_executor()
            .spawn(async move {
                let discovery = okilum_t3::projects::discover(&vault);
                let icons = cached_project_icons(state.as_deref(), &discovery.projects);
                collect_project_icons(state.as_deref(), &vault, &discovery.projects);
                (discovery, icons)
            })
            .await;
        let _ = this.update_in(cx, |this, window, cx| {
            if generation != this.navigation().generation {
                return;
            }
            let folders = discovery
                .projects
                .iter()
                .map(|p| p.folder.clone())
                .collect();
            merge_icon_links(this, folders, icons, cx);
            let nav = this.navigation_mut();
            nav.discovery = discovery;
            nav.discovered = true;
            nav.loading = false;
            this.refresh_waiting(window, cx);
            cx.notify();
        });
    })
    .detach();
}

/// «<project> ▾» opens the shared picker below the switcher (#1519).
/// Opening does not cancel an entry in flight: no generation bump.
pub fn show_project_switcher<H: Host>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if !reader_features::enabled(reader_features::Feature::Agents, cx) {
        return;
    }
    let picker = ensure_switcher_picker(host, window, cx);
    let active = host.navigation().active.as_ref().map(|p| p.folder.clone());
    let loading = host.navigation().t3.loading;
    picker.update(cx, |picker, cx| {
        picker.set_query(String::new(), window, cx);
        picker.set_loading(loading, cx);
        picker.set_active(active, cx);
        picker.focus_input(window, cx);
    });
    t3_picker::ensure_t3_picker(host, cx);
}

pub fn palette_projects<H: Host>(
    host: &H,
    query: &str,
    limit: usize,
) -> Vec<okilum_shell_kit::projects_picker::picker::Row> {
    let mut model = projects_picker_model(host);
    model.set_query(query);
    let mut seen = std::collections::BTreeSet::new();
    model
        .groups()
        .into_iter()
        .flat_map(|group| group.rows)
        .filter(|row| seen.insert(row.key.t3_id.clone()))
        .take(limit)
        .collect()
}

pub fn refresh_project_statuses<H: Host>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if !reader_features::enabled(reader_features::Feature::Agents, cx) {
        return;
    }
    let projects = host.navigation().discovery.projects.clone();
    let state = host.session_directory().map(Path::to_path_buf);
    let generation = host.navigation().generation;
    let gateway_generation = host.navigation().gateway_generation;
    let vault = host.vault_root().to_path_buf();
    cx.spawn_in(window, async move |this, cx| {
        let Some(gateways) = t3_gateways(&this, state.clone(), cx).await else {
            return;
        };
        let managers = projects
            .iter()
            .map(|p| (p.folder.clone(), p.manager.clone()))
            .collect();
        let kept = gateways.clone();
        let scan = vault.clone();
        let icon_projects = projects.clone();
        let icon_gateways = gateways.clone();
        let refresh = cx
            .background_executor()
            .spawn(async move {
                refresh_project_icons(&scan, &icon_projects, &icon_gateways, state.as_deref())
            })
            .await;
        let current = this
            .update_in_own_window(cx, |this, _, cx| {
                if this.vault_root() != vault
                    || this.navigation().generation != generation
                    || this.navigation().gateway_generation != gateway_generation
                {
                    return false;
                }
                this.navigation_mut().t3_gateways = kept;
                merge_icon_links(
                    this,
                    refresh.confirmed.into_iter().collect(),
                    refresh.links,
                    cx,
                );
                true
            })
            .unwrap_or(false);
        if !current {
            return;
        }
        let (statuses, activity) = cx
            .background_executor()
            .spawn(async move { okilum_t3::projects::observe(&projects, &gateways) })
            .await;
        let _ = this.update_in_own_window(cx, |this, _, cx| {
            if this.vault_root() == vault
                && this.navigation().generation == generation
                && this.navigation().gateway_generation == gateway_generation
            {
                let nav = this.navigation_mut();
                nav.statuses = statuses;
                nav.activity = activity;
                nav.status_managers = managers;
                cx.notify();
            }
        });
    })
    .detach();
}

/// T3's word on these projects' icons replaces what was known of them.
pub fn merge_icon_links<H: Host>(
    host: &mut H,
    folders: Vec<PathBuf>,
    links: std::collections::BTreeMap<PathBuf, Counterpart>,
    cx: &mut Context<H>,
) {
    let icons = cx.default_global::<okilum_shell_kit::project_avatar::ProjectIcons>();
    for folder in folders {
        icons.links.remove(&folder);
    }
    icons.links.extend(links);
    for picker in pickers(host) {
        picker.update(cx, |_, cx| cx.notify());
    }
    cx.notify();
}

/// The entered project's T3 icon, without the full status sweep.
pub fn refresh_project_icon<H: Host>(
    host: &mut H,
    project: Project,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if project.environment.is_none() {
        return;
    }
    let state = host.session_directory().map(Path::to_path_buf);
    let vault = host.vault_root().to_path_buf();
    let known = host.navigation().t3_gateways.clone();
    let gateway_generation = host.navigation().gateway_generation;
    cx.spawn_in(window, async move |this, cx| {
        let gateways = if known.is_empty() {
            match t3_gateways(&this, state.clone(), cx).await {
                Some(gateways) => gateways,
                None => return,
            }
        } else {
            known
        };
        let kept = gateways.clone();
        let scan = vault.clone();
        let refresh = cx
            .background_executor()
            .spawn(async move {
                refresh_project_icons(
                    &scan,
                    std::slice::from_ref(&project),
                    &gateways,
                    state.as_deref(),
                )
            })
            .await;
        let _ = this.update_in_own_window(cx, |this, _, cx| {
            if this.vault_root() != vault
                || this.navigation().gateway_generation != gateway_generation
            {
                return;
            }
            if this.navigation().t3_gateways.is_empty() {
                this.navigation_mut().t3_gateways = kept;
            }
            merge_icon_links(
                this,
                refresh.confirmed.into_iter().collect(),
                refresh.links,
                cx,
            );
        });
    })
    .detach();
}

/// Right-click on a project (#1627): «Change icon…» at the pointer.
pub fn open_project_menu<H: Host>(
    host: &mut H,
    project: Project,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    host.close_project_switcher(window, cx);
    let weak = cx.entity().downgrade();
    let local_weak = weak.clone();
    let local_project = project.clone();
    let local_request = host.project_request();
    let popup = PopupMenu::build(window, cx, move |menu, _, _| {
        let weak = weak.clone();
        let project = project.clone();
        menu.item(
            PopupMenuItem::new("Change icon…").on_click(move |_, window, cx| {
                let project = project.clone();
                let _ = weak.update(cx, |this, cx| {
                    open_project_icon_dialog(this, project, window, cx)
                });
            }),
        )
        .item(
            PopupMenuItem::new("Connect / reconnect existing local T3 project…").on_click({
                let weak = local_weak.clone();
                let project = local_project.clone();
                move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.project_request() != local_request
                            || !reader_project_create::local_binding_target_current(this, &project)
                        {
                            return;
                        }
                        reader_project_create::open_local_project_binding(
                            this,
                            project.clone(),
                            window,
                            cx,
                        );
                    });
                }
            }),
        )
    });
    cx.subscribe(&popup, |this: &mut H, dismissed, _: &DismissEvent, cx| {
        if this
            .file_menu_mut()
            .as_ref()
            .is_some_and(|(menu, _)| menu.entity_id() == dismissed.entity_id())
        {
            *this.file_menu_mut() = None;
            cx.notify();
        }
    })
    .detach();
    popup.focus_handle(cx).focus(window, cx);
    *host.file_menu_mut() = Some((popup, window.mouse_position()));
    cx.notify();
}

/// T3 Code's «Choose project icon»; Save and Reset store the choice.
pub fn open_project_icon_dialog<H: Host>(
    host: &mut H,
    project: Project,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    use gpui_component::WindowExt as _;
    use okilum_shell_kit::project_icon_dialog::{IconDialogEvent, ProjectIconDialog, TITLE};
    *host.file_menu_mut() = None;
    let current = okilum_shell_kit::project_avatar::manual_icon(&project, cx);
    let name = project.name.clone();
    let dialog = cx.new(|cx| ProjectIconDialog::new(&name, current.as_ref(), window, cx));
    let weak = cx.entity().downgrade();
    dialog.update(cx, |dialog, _| {
        dialog.on_choice(move |event, window, cx| {
            let icon = match event {
                IconDialogEvent::Cancel => {
                    window.close_dialog(cx);
                    return;
                }
                IconDialogEvent::Reset => None,
                IconDialogEvent::Save(icon) => Some(icon.clone()),
            };
            window.close_dialog(cx);
            let project = project.clone();
            if weak
                .update(cx, |this, cx| {
                    save_project_icon(this, project, icon, window, cx)
                })
                .is_err()
            {
                diagnostic_error!("Project icon: the window that asked for the icon is gone");
            }
        })
    });
    let content = dialog.clone();
    window.open_dialog(cx, move |d, _, _| {
        d.title(TITLE)
            .width(px(520.))
            .on_ok(|_, _, _| false)
            .child(content.clone())
    });
    // The dialog takes the focus as it opens; the search gets it after.
    window.defer(cx, move |window, cx| {
        dialog.update(cx, |dialog, cx| {
            let tab = dialog.draft().tab;
            dialog.set_tab(tab, window, cx)
        });
    });
    cx.notify();
}

/// Where T3 logos of repositories checked out elsewhere are kept.
fn project_logo_cache<H: Host>(host: &H) -> Option<PathBuf> {
    host.session_directory()
        .map(|state| state.join("project-logos"))
}

/// In T3 for a project T3 has, in project.yaml otherwise (#1627). The
/// project shows the choice at once; T3 or project.yaml confirms it,
/// and a failure puts the old icon back and says why in a toast.
pub fn save_project_icon<H: Host>(
    host: &mut H,
    project: Project,
    icon: Option<ProjectIcon>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let kind = icon.as_ref().map_or("reset", ProjectIcon::kind);
    let target = match project.environment.as_deref() {
        Some(alias) => format!("t3:{alias}"),
        None => "project manifest".into(),
    };
    diagnostic_error!(
        "Project icon: saving project={:?} folder={} kind={kind} target={target}",
        project.name,
        project.folder.display()
    );
    let shown = shown_project_icon(host, &project.folder, cx);
    show_project_icon(host, &project.folder, icon.as_ref(), cx);
    let vault = host.vault_root().to_path_buf();
    let known = host.navigation().t3.gateway_for(&project).or_else(|| {
        project
            .environment
            .as_ref()
            .and_then(|alias| host.navigation().t3_gateways.get(alias).cloned())
    });
    let connect = known.is_none()
        && project.environment.is_some()
        && host.navigation().t3_gateways.is_empty();
    let state = host.session_directory().map(Path::to_path_buf);
    let logos = project_logo_cache(host);
    cx.spawn_in(window, async move |this, cx| {
        let gateway = match known {
            Some(gateway) => Some(gateway),
            None if connect => {
                let gateways = t3_gateways(&this, state.clone(), cx)
                    .await
                    .unwrap_or_default();
                project
                    .environment
                    .as_ref()
                    .and_then(|alias| gateways.get(alias).cloned())
            }
            None => None,
        };
        let target = project.clone();
        let scan = vault.clone();
        let saved = cx
            .background_executor()
            .spawn(async move {
                let saved = okilum_t3::projects::icon::save_icon_with_logos(
                    &scan,
                    &target,
                    gateway.as_deref(),
                    icon.as_ref(),
                    logos.as_deref(),
                );
                if let Ok(IconSaved::T3(link)) = &saved {
                    let refresh = okilum_t3::projects::icon::CounterpartRefresh {
                        confirmed: [target.folder.clone()].into_iter().collect(),
                        links: [(target.folder.clone(), link.clone())]
                            .into_iter()
                            .collect(),
                    };
                    store_project_icons(state.as_deref(), std::slice::from_ref(&target), &refresh);
                }
                saved
            })
            .await;
        let result = match &saved {
            Ok(IconSaved::T3(link)) => format!("ok t3 project={}", link.project_id),
            Ok(IconSaved::Manifest(_)) => "ok project manifest".into(),
            Err(error) => format!("error: {error:#}"),
        };
        diagnostic_error!(
            "Project icon: saved project={:?} kind={kind} result={result}",
            project.name
        );
        let delivered = this.update_in_own_window(cx, |this, window, cx| {
            if this.vault_root() == vault {
                finish_project_icon(this, project, saved, shown, window, cx);
            }
        });
        if let Err(error) = delivered {
            diagnostic_error!("Project icon: the result did not reach the window: {error:#}");
        }
    })
    .detach();
}

/// What a project shows now: its T3 link and its project.yaml icon.
fn shown_project_icon<H: Host>(host: &H, folder: &Path, cx: &App) -> ShownIcon {
    let navigation = host.navigation();
    ShownIcon {
        link: cx
            .try_global::<okilum_shell_kit::project_avatar::ProjectIcons>()
            .and_then(|icons| icons.links.get(folder).cloned()),
        manifest: navigation
            .active
            .iter()
            .chain(navigation.discovery.projects.iter())
            .find(|p| p.folder == folder)
            .and_then(|p| p.appearance.icon.clone()),
    }
}

/// Shows `icon` on the project before T3 or project.yaml has it.
fn show_project_icon<H: Host>(
    host: &mut H,
    folder: &Path,
    icon: Option<&ProjectIcon>,
    cx: &mut Context<H>,
) {
    let linked = match cx
        .default_global::<okilum_shell_kit::project_avatar::ProjectIcons>()
        .links
        .get_mut(folder)
    {
        Some(link) => {
            link.icon = icon.cloned();
            true
        }
        None => false,
    };
    if linked {
        refresh_project_avatars(host, cx);
    } else {
        set_manifest_icon(host, folder, icon.cloned(), cx);
    }
}

/// Puts back what the project showed before a failed save.
fn restore_project_icon<H: Host>(
    host: &mut H,
    folder: &Path,
    shown: ShownIcon,
    cx: &mut Context<H>,
) {
    let icons = cx.default_global::<okilum_shell_kit::project_avatar::ProjectIcons>();
    match shown.link {
        Some(link) => {
            icons.links.insert(folder.to_owned(), link);
        }
        None => {
            icons.links.remove(folder);
        }
    }
    set_manifest_icon(host, folder, shown.manifest, cx);
}

fn set_manifest_icon<H: Host>(
    host: &mut H,
    folder: &Path,
    icon: Option<ProjectIcon>,
    cx: &mut Context<H>,
) {
    let navigation = host.navigation_mut();
    for known in navigation
        .discovery
        .projects
        .iter_mut()
        .chain(navigation.active.iter_mut())
        .filter(|p| p.folder == folder)
    {
        known.appearance.icon = icon.clone();
    }
    sync_projects_picker(host, cx);
    refresh_project_avatars(host, cx);
}

/// Every avatar redraws: the pickers and the sidebar header.
fn refresh_project_avatars<H: Host>(host: &mut H, cx: &mut Context<H>) {
    for picker in pickers(host) {
        picker.update(cx, |_, cx| cx.notify());
    }
    cx.notify();
}

fn finish_project_icon<H: Host>(
    host: &mut H,
    project: Project,
    saved: anyhow::Result<IconSaved>,
    shown: ShownIcon,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let folder = project.folder.clone();
    match saved {
        Ok(IconSaved::T3(counterpart)) => {
            let links = std::collections::BTreeMap::from([(folder.clone(), counterpart)]);
            merge_icon_links(host, vec![folder], links, cx);
        }
        Ok(IconSaved::Manifest(read_back)) => {
            let appearance = read_back.appearance.clone();
            let navigation = host.navigation_mut();
            for known in navigation
                .discovery
                .projects
                .iter_mut()
                .chain(navigation.active.iter_mut())
                .filter(|p| p.folder == folder)
            {
                known.appearance = appearance.clone();
            }
            sync_projects_picker(host, cx);
            merge_icon_links(host, vec![folder], Default::default(), cx);
        }
        Err(error) => {
            restore_project_icon(host, &folder, shown, cx);
            reader_toast::error(
                format!("Cannot change the icon of {}: {error:#}", project.name),
                window,
                cx,
            );
        }
    }
    cx.notify();
}

/// Every mounted picker: the Projects section and the title-bar switcher.
pub fn pickers<H: Host>(host: &H) -> Vec<Entity<ProjectsPicker>> {
    let navigation = host.navigation();
    navigation
        .picker
        .iter()
        .chain(navigation.switcher.iter())
        .cloned()
        .collect()
}

/// The hidden picker's search must not keep keyboard focus from the note.
pub fn release_picker_focus<H: Host>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    let focused = pickers(host)
        .iter()
        .any(|picker| picker.read(cx).contains_focus(window, cx));
    if focused {
        host.restore_document_focus(window, cx);
    }
}

fn recent_project_folders<H: Host>(host: &H) -> Vec<PathBuf> {
    let root = host.vault_root();
    host.sidebar()
        .recent_projects
        .iter()
        .map(|rel| root.join(rel))
        .collect()
}

/// One picker per vault generation; `reset_vault_projects` drops it.
fn ensure_projects_picker<H: Host>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.navigation().picker.is_some() {
        return;
    }
    let picker = new_projects_picker(host, Presentation::Page, window, cx);
    host.navigation_mut().picker = Some(picker);
}

/// The switcher's popover: the same component, discovery and recents.
fn ensure_switcher_picker<H: Host>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) -> Entity<ProjectsPicker> {
    if let Some(picker) = &host.navigation().switcher {
        return picker.clone();
    }
    let picker = new_projects_picker(host, Presentation::Popover, window, cx);

    cx.subscribe_in(
        &picker,
        window,
        |this: &mut H, _, _: &DismissEvent, window, cx| {
            // Esc closes. A press on the switcher itself is its own toggle
            // click, so the outside-press dismissal leaves it to that click.
            if window.last_input_was_keyboard()
                || !this.pointer_on_switcher(window.mouse_position())
            {
                this.close_project_switcher(window, cx);
            }
        },
    )
    .detach();
    cx.subscribe_in(
        &picker,
        window,
        |this: &mut H, _, _: &LeaveProject, window, cx| {
            this.close_project_switcher(window, cx);
            this.leave_vault_project(window, cx);
        },
    )
    .detach();
    cx.subscribe_in(
        &picker,
        window,
        |this: &mut H, _, _: &OpenInT3, window, cx| {
            this.close_project_switcher(window, cx);
            t3_picker::open_t3_project_in_desktop(this, cx);
        },
    )
    .detach();
    host.navigation_mut().switcher = Some(picker.clone());
    picker
}

fn new_projects_picker<H: Host>(
    host: &mut H,
    presentation: Presentation,
    window: &mut Window,
    cx: &mut Context<H>,
) -> Entity<ProjectsPicker> {
    let model = projects_picker_model(host);
    let picker = cx.new(|cx| ProjectsPicker::new(model, presentation, window, cx));
    cx.subscribe_in(
        &picker,
        window,
        |this: &mut H, _, action: &ConnectionAction, window, cx| match action {
            ConnectionAction::RetryLocal => t3_picker::retry_t3_picker(this, cx),
            ConnectionAction::RetryLinked => {
                if !this.navigation_mut().t3.retry_linked() {
                    t3_picker::retry_t3_picker(this, cx);
                }
            }
            ConnectionAction::Settings => {
                this.close_project_switcher(window, cx);
                this.open_t3_settings(cx);
            }
        },
    )
    .detach();
    let active_id = host.navigation().t3.active_id.clone();
    picker.update(cx, |picker, cx| picker.set_active_t3(active_id, cx));
    cx.subscribe_in(
        &picker,
        window,
        |this: &mut H, _, event: &Selected, window, cx| {
            this.close_project_switcher(window, cx);
            if let Some(id) = &event.1 {
                if let Some(thread_id) = &event.2 {
                    t3_picker::enter_t3_project_thread(this, id, thread_id, window, cx);
                } else {
                    t3_picker::enter_t3_project(this, id, window, cx);
                }
            }
        },
    )
    .detach();
    cx.subscribe_in(
        &picker,
        window,
        |this: &mut H, _, event: &ProjectMenu, window, cx| {
            open_project_menu(this, event.0.clone(), window, cx);
        },
    )
    .detach();
    // «+ New project…» asks for the folder (#1475).
    cx.subscribe_in(
        &picker,
        window,
        |this: &mut H, _, _: &NewProject, window, cx| {
            reader_project_create::open_new_project_dialog(this, None, window, cx);
        },
    )
    .detach();
    picker
}

fn projects_picker_model<H: Host>(host: &H) -> PickerModel {
    let nav = host.navigation();
    let mut model = PickerModel::new_with_folders(
        host.vault_root().to_path_buf(),
        Discovery::default(),
        recent_project_folders(host),
        host.vault().folders().clone(),
    );
    model.refresh_t3(
        nav.t3.picker_entries(),
        host.sidebar().recent_t3_projects.clone(),
        nav.t3.linked_groups(),
        nav.t3.error.clone(),
    );
    model
}

pub fn sync_projects_picker<H: Host>(host: &mut H, cx: &mut Context<H>) {
    let vault = host.vault_root().to_path_buf();
    host.navigation_mut().t3.update_portfolio_entries(&vault);
    let entries = host.navigation().t3.picker_entries();
    let linked_groups = host.navigation().t3.linked_groups();
    let error = host.navigation().t3.error.clone();
    let loading = host.navigation().t3.loading;
    let active_id = host.navigation().t3.active_id.clone();
    let recent_t3 = host.sidebar().recent_t3_projects.clone();
    for picker in pickers(host) {
        let entries = entries.clone();
        let recent_t3 = recent_t3.clone();
        let linked_groups = linked_groups.clone();
        let error = error.clone();
        let active_id = active_id.clone();
        picker.update(cx, |picker, cx| {
            picker.update_t3(entries, recent_t3, linked_groups, error, loading, cx);
            picker.set_active_t3(active_id, cx);
        });
    }
}

pub fn record_recent_project<H: Host>(host: &mut H, folder: &Path, cx: &mut Context<H>) {
    let Ok(relative) = folder.strip_prefix(host.vault_root()) else {
        return;
    };
    let relative = okilum_core::vault::note_path(relative);
    let changed = {
        let recent = &mut host.sidebar_mut().recent_projects;
        if recent.first() != Some(&relative) {
            recent.retain(|p| p != &relative);
            recent.insert(0, relative);
            recent.truncate(32);
            true
        } else {
            false
        }
    };
    if changed {
        host.save_sidebar(cx);
    }
    for picker in pickers(host) {
        let folder = folder.to_owned();
        picker.update(cx, |picker, cx| {
            picker.record_opened(&folder, cx);
            picker.set_active(Some(folder.clone()), cx);
        });
    }
}
