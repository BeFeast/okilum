//! Optional modules are application preferences, never vault metadata.
use super::*;
use okilum_t3::NetworkAccess;
use serde::{Deserialize, Serialize};

/// Settings → Features names the route to Now (#3513). Now is remembered per
/// vault in sidebar state and is independent of the Second brain module.
pub(crate) const NOW_GUIDANCE: &str = "Select Now beside Tree in a vault's sidebar. \
     Okilum remembers that choice for each vault. The Second brain switch above \
     only opens the managed workspace and does not change Now.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Feature {
    Agents,
    SecondBrain,
    Sync,
    /// Remote log sources (#3598). Local log files open without it.
    Logs,
}
impl Feature {
    pub(crate) const ALL: [Self; 4] = [Self::Agents, Self::SecondBrain, Self::Sync, Self::Logs];
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::SecondBrain => "second_brain",
            Self::Sync => "sync",
            Self::Logs => "logs",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Agents => "Agents",
            Self::SecondBrain => "Second brain",
            Self::Sync => "Sync",
            Self::Logs => "Logs",
        }
    }
    pub(crate) fn available(self) -> bool {
        match self {
            Self::Agents => true,
            Self::SecondBrain => cfg!(all(unix, feature = "brain")),
            Self::Sync => cfg!(any(target_os = "linux", target_os = "macos", windows)),
            Self::Logs => true,
        }
    }
    pub(crate) fn description(self) -> &'static str {
        if !self.available() {
            return "This module is not available on this platform yet.";
        }
        match self {
            Self::Agents => "Projects, Manager and T3. Set up a connection when you first use it.",
            Self::SecondBrain => {
                "Open a managed workspace in its own window. Your notes remain available in the editor."
            }
            Self::Sync => {
                "Keep folders in sync. Choose and connect a folder when you first use it."
            }
            Self::Logs => {
                "Remote log sources: Kibana and HTTPS log files. Local log files always open."
            }
        }
    }
    fn index(self) -> usize {
        match self {
            Self::Agents => 0,
            Self::SecondBrain => 1,
            Self::Sync => 2,
            Self::Logs => 3,
        }
    }
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    agents: bool,
    second_brain: bool,
    sync: bool,
    logs: bool,
}
impl Saved {
    fn get(self, feature: Feature) -> bool {
        match feature {
            Feature::Agents => self.agents,
            Feature::SecondBrain => self.second_brain,
            Feature::Sync => self.sync,
            Feature::Logs => self.logs,
        }
    }
    fn set(&mut self, feature: Feature, value: bool) {
        match feature {
            Feature::Agents => self.agents = value,
            Feature::SecondBrain => self.second_brain = value,
            Feature::Sync => self.sync = value,
            Feature::Logs => self.logs = value,
        }
    }
}
/// Observe this global to update UI/lifecycle immediately, including future Now.
#[derive(Clone)]
pub(crate) struct Features {
    saved: Saved,
    permits: [NetworkAccess; 4],
    path: Option<PathBuf>,
    error: Option<String>,
}
impl Global for Features {}
impl Features {
    fn new(saved: Saved, path: Option<PathBuf>) -> Self {
        Self {
            saved,
            permits: Feature::ALL.map(|feature| NetworkAccess::new(saved.get(feature))),
            path,
            error: None,
        }
    }
}
pub(crate) fn install_defaults(cx: &mut App) {
    let mut state = Features::new(Saved::default(), None);
    state.error =
        Some("Application preferences are unavailable. Optional modules remain off.".into());
    cx.set_global(state);
}

pub(crate) struct Prepared {
    state: Features,
}

impl Prepared {
    pub(crate) fn load(directory: &Path) -> Self {
        // Publish fail-closed defaults even when the profile is unreadable.
        let path = directory.join("features.json");
        let saved = if path.exists() {
            std::fs::symlink_metadata(&path)
                .ok()
                .filter(|m| m.is_file() && m.len() <= 16 * 1024)
                .and_then(|_| std::fs::read(&path).ok())
                .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
        } else {
            Some(Saved::default())
        };
        let mut state = Features::new(saved.unwrap_or_default(), Some(path));
        if saved.is_none() {
            state.error = Some(
                "Could not read module preferences. The original file is preserved; modules are off."
                    .into(),
            );
        }
        Self { state }
    }
}

pub(crate) fn install_prepared(prepared: Prepared, cx: &mut App) {
    cx.set_global(prepared.state);
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn install(directory: &Path, cx: &mut App) {
    install_prepared(Prepared::load(directory), cx);
}
/// Absent or unreadable application preferences never grant module access.
pub(crate) fn enabled(feature: Feature, cx: &App) -> bool {
    cx.try_global::<Features>()
        .is_some_and(|state| state.saved.get(feature))
}
pub(crate) fn access(feature: Feature, cx: &App) -> NetworkAccess {
    cx.try_global::<Features>()
        .map(|state| state.permits[feature.index()].clone())
        .unwrap_or_else(|| NetworkAccess::new(false))
}
pub(crate) fn set_enabled(feature: Feature, enabled: bool, cx: &mut App) {
    let mut state = cx
        .try_global::<Features>()
        .cloned()
        .unwrap_or_else(|| Features::new(Saved::default(), None));
    if state.saved.get(feature) == enabled {
        return;
    }
    if state.error.is_some() && enabled {
        return;
    }
    let mut saved = state.saved;
    saved.set(feature, enabled);
    if let Some(path) = &state.path {
        let result = save(path, feature, enabled);
        if let Err(error) = result {
            state.error = Some(format!("Could not save module preferences: {error}"));
            // Refusing persistence must never prevent an immediate local stop.
            if !enabled {
                state.permits[feature.index()].revoke();
                state.permits[feature.index()] = NetworkAccess::new(false);
                state.saved.set(feature, false);
            }
            cx.set_global(state);
            if !enabled {
                suspend(feature, cx);
            }
            cx.refresh_windows();
            return;
        }
    }
    state.permits[feature.index()].revoke();
    state.permits[feature.index()] = NetworkAccess::new(enabled);
    state.saved = saved;
    cx.set_global(state);
    if enabled {
        resume(feature, cx);
    } else {
        suspend(feature, cx);
    }
    cx.refresh_windows();
}
/// Write one module flag under the profile's preferences lock, keeping keys
/// written by newer builds.
fn save(path: &Path, feature: Feature, enabled: bool) -> anyhow::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing profile directory"))?;
    std::fs::create_dir_all(parent)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join("features.lock"))?;
    lock.try_lock()?;
    let mut latest: serde_json::Value = if path.exists() {
        anyhow::ensure!(
            std::fs::symlink_metadata(path)?.is_file()
                && std::fs::metadata(path)?.len() <= 16 * 1024,
            "Invalid module preferences file"
        );
        serde_json::from_slice(&std::fs::read(path)?)?
    } else {
        serde_json::json!({})
    };
    let _: Saved = serde_json::from_value(latest.clone())?;
    latest[feature.key()] = serde_json::Value::Bool(enabled);
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&serde_json::to_vec(&latest)?)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}
/// Headless consent (#2589): `okilum sync` pairing turns the Sync module on,
/// like an opened pairing link, so the next app start keeps serving the pair.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn enable_saved(directory: &Path, feature: Feature) -> anyhow::Result<()> {
    let path = directory.join("features.json");
    if path.exists() {
        anyhow::ensure!(
            std::fs::symlink_metadata(&path)?.is_file()
                && std::fs::metadata(&path)?.len() <= 16 * 1024,
            "Invalid module preferences file"
        );
        let saved: Saved = serde_json::from_slice(&std::fs::read(&path)?)?;
        if saved.get(feature) {
            return Ok(());
        }
    }
    save(&path, feature, true)
}
/// Turning Sync back on serves paired computers again without Settings (#2589).
fn resume(feature: Feature, cx: &mut App) {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if feature == Feature::Sync {
        reader_settings_sync::serve_paired(cx);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let _ = (feature, cx);
}
fn suspend(feature: Feature, cx: &mut App) {
    if feature == Feature::Logs {
        okilum_shell_logs::hooks::suspend(cx);
    }
    if feature == Feature::Agents {
        reader_t3_settings::suspend(cx);
        cx.set_global(okilum_shell_kit::project_avatar::ProjectIcons::default());
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if feature == Feature::Sync {
        reader_settings_sync::suspend(cx);
    }
}

pub(crate) fn error(cx: &App) -> Option<String> {
    cx.try_global::<Features>().and_then(|s| s.error.clone())
}

impl Reader {
    pub(super) fn features_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !enabled(Feature::Agents, cx) {
            self.leave_vault_project(window, cx);
            self.title_nav.close();
            self.release_picker_focus(window, cx);
            self.project_navigation.generation = self.project_navigation.generation.wrapping_add(1);
            self.project_navigation.loading = false;
            self.project_navigation.t3.stop();
            self.project_navigation.t3.entries.clear();
            self.sync_projects_picker(cx);
            self.project_navigation.discovered = false;
            self.project_navigation.discovery = Default::default();
            self.project_navigation.t3_gateways.clear();
            self.project_navigation.statuses.clear();
            self.project_navigation.activity.clear();
            self.project_navigation.status_managers.clear();
            self.waiting.cancel();

            for project in self.project_views.values() {
                project.update(cx, |view, cx| view.suspend_module(window, cx));
            }
            if self.project_navigation.section == reader_project_navigation::Section::Projects {
                self.project_navigation.section = reader_project_navigation::Section::Reader;
            }
        }
        if enabled(Feature::Logs, cx) {
            self.logs_link_offer = None;
        } else if self.project_navigation.section == reader_project_navigation::Section::Logs {
            self.project_navigation.section = reader_project_navigation::Section::Reader;
        }
        self.refresh_palette_sections(cx);
        cx.notify();
    }
}

#[cfg(all(unix, feature = "brain"))]
pub(crate) fn open_second_brain(cx: &mut App) {
    open_brain_window(None, cx);
}

#[cfg(all(unix, feature = "brain"))]
pub(crate) fn open_brain_window(inbox: Option<(PathBuf, String)>, cx: &mut App) {
    if !enabled(Feature::SecondBrain, cx) {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(window_state::default_bounds(
            size(px(1200.), px(800.)),
            cx,
        ))),
        ..TitleBar::window_options()
    };
    let _ = cx.open_window(options, |window, cx| {
        window.set_window_title("Okilum — Second brain");
        let view = cx.new(|cx| match inbox {
            Some((root, path)) => workspace::Workspace::for_inbox(root, path, window, cx),
            None => workspace::Workspace::new(
                Opts {
                    managed_workspace: true,
                    ..Opts::default()
                },
                window,
                cx,
            ),
        });
        cx.new(|cx| Root::new(view, window, cx))
    });
}

/// Legacy component fixtures exercise modules explicitly. Profile acceptance
/// tests install the production preferences and are never overridden here.
#[cfg(any(test, feature = "reader-test-support"))]
pub(crate) fn test_init(cx: &mut App) {
    gpui_component::init(cx);
    crate::reader_toast::init(cx);
    okilum_shell_platform::hooks::install(
        env!("OKILUM_RELEASE_VERSION"),
        okilum_shell_platform::hooks::PlatformHooks {
            toast_error: crate::reader_toast::error,
            checked_path: crate::reader_files::checked_path,
            prepare_open_note: crate::open_in::prepare_open_note,
            shortcut: crate::reader_shortcuts::shortcut,
            hint: crate::reader_shortcuts::hint,
            window_close_requested: crate::reader_diagnostics::window_close_requested,
        },
        cx,
    );
    okilum_shell_text::hooks::install(
        crate::reader_diagnostics::window_close_requested,
        |image, logical_size| {
            crate::reader_image::ReaderImage::new(image.into())
                .with_logical_size(logical_size)
                .into_any_element()
        },
        crate::reader_text_zoom::document_style,
        crate::reader_fonts::note,
        cx,
    );
    okilum_shell_viewers::hooks::install(
        okilum_shell_viewers::hooks::ViewerHooks {
            code_font: crate::reader_fonts::code,
            text_style: crate::reader_fonts::text_style,
            markdown_plugins: crate::reader_markdown::markdown_plugins,
            vault_name: crate::vault_name::shown,
            home_directory: crate::reader_untitled::home,
            note_font: crate::reader_fonts::note,
            toast_error: |message, window, cx| crate::reader_toast::error(message, window, cx),
            toast_transient: |message, window, cx| {
                crate::reader_toast::transient(message, window, cx)
            },
            toast_duckdb_error: |message, window, cx| {
                crate::reader_toast::duckdb_error(message, window, cx)
            },
            open_file: |root, rel, window, cx| {
                crate::reader_files::run(
                    crate::reader_files::FileAction::Open,
                    root,
                    rel,
                    window,
                    cx,
                )
            },
            image_source: crate::reader_files::image_source,
            #[cfg(target_os = "macos")]
            start_thumbnail: Some(crate::reader_thumbnail::native::start),
            #[cfg(not(target_os = "macos"))]
            start_thumbnail: None,
        },
        cx,
    );
    okilum_shell_logs::hooks::install(
        okilum_shell_logs::hooks::LogsHooks {
            release_version: env!("OKILUM_RELEASE_VERSION"),
            source_commit: env!("OKILUM_SOURCE_COMMIT"),
            access: |cx| access(Feature::Logs, cx),
            toast_error: |message, window, cx| crate::reader_toast::error(message, window, cx),
            toast_transient: |message, window, cx| {
                crate::reader_toast::transient(message, window, cx)
            },
            diagnostics_trace: |cx| {
                crate::reader_diagnostics::trace(cx).map(|trace| {
                    Arc::new(move |phase: &'static str, details: serde_json::Value| {
                        trace.event(phase, details);
                    }) as okilum_shell_logs::hooks::DiagnosticsEventFn
                })
            },
        },
        cx,
    );
    okilum_shell_sync::hooks::install(
        okilum_shell_sync::hooks::SyncHooks {
            is_portable_windows: || cfg!(windows) && crate::updater::channel() == "Portable",
            sync_enabled: |cx| enabled(Feature::Sync, cx),
            sync_access: |cx| access(Feature::Sync, cx),
            diagnostics_trace: |cx| {
                crate::reader_diagnostics::trace(cx).map(|trace| {
                    Arc::new(move |phase: &'static str, details: serde_json::Value| {
                        trace.event(phase, details);
                    }) as okilum_shell_sync::hooks::DiagnosticsEventFn
                })
            },
            remember_sync_vault_names: crate::vault_name::remember_sync,
            open_vault_in_new_window: crate::reader_open::open_vault_in_new_window,
            open_vaults: |cx| {
                crate::reader_open::readers(cx)
                    .into_iter()
                    .map(|reader| {
                        let reader = reader.read(cx);
                        okilum_shell_sync::hooks::OpenVault {
                            vault_root: reader.vault_root.clone(),
                            session_directory: reader.session_directory.clone(),
                            single_file: reader.single_file,
                        }
                    })
                    .collect()
            },
            any_dirty_reader: |root, cx| {
                crate::reader_open::readers(cx).iter().any(|reader| {
                    let reader = reader.read(cx);
                    reader.vault_root == root && reader.source_is_dirty(cx)
                })
            },
            show_sync_settings: crate::reader_settings::show_sync,
            code_font: crate::reader_fonts::code,
            toast_error: |message, window, cx| crate::reader_toast::error(message, window, cx),
            confirm: |window, cx, title, body, confirm_label| {
                crate::reader_confirm::confirm(
                    window,
                    cx,
                    title,
                    crate::reader_confirm::Body {
                        intro: body.intro,
                        items: body.items,
                        outro: body.outro,
                    },
                    confirm_label,
                )
            },
        },
        cx,
    );
    okilum_shell_project::hooks::install(
        okilum_shell_project::hooks::ProjectHooks {
            show_t3: crate::reader_settings::show_t3,
            agents_enabled: |cx| enabled(Feature::Agents, cx),
            agents_access: |cx| access(Feature::Agents, cx),
            set_agents_enabled: |value, cx| set_enabled(Feature::Agents, value, cx),
            code_font: crate::reader_fonts::code,
            toast_error: |message, window, cx| crate::reader_toast::error(message, window, cx),
            toast_transient: |message, window, cx| {
                crate::reader_toast::transient(message, window, cx)
            },
            diagnostics_trace: |cx| {
                crate::reader_diagnostics::trace(cx).map(|trace| {
                    Arc::new(move |phase: &'static str, details: serde_json::Value| {
                        trace.event(phase, details);
                    }) as okilum_shell_project::hooks::DiagnosticsEventFn
                })
            },
        },
        cx,
    );
    #[cfg(all(unix, feature = "brain"))]
    okilum_shell_brain::hooks::install(
        okilum_shell_brain::hooks::BrainHooks {
            build_menus: |cx| {
                vec![
                    Menu {
                        name: "Okilum".into(),
                        items: crate::updater::menu_items(MenuItem::action(
                            "Quit Okilum",
                            crate::brain::app_quit::Quit,
                        )),
                        disabled: false,
                    },
                    crate::reader_open::file_menu(),
                    crate::note_paste::edit_menu(),
                    crate::reader_editor::format::format_menu(),
                    crate::view_menu(cx),
                    crate::version_info::help_menu(),
                ]
            },
            confirm_deleted_for_quit: crate::reader_editor::confirm_deleted_for_quit,
            save_all_for_quit: crate::reader_editor::save_all_for_quit,
            save_window: crate::reader_editor::save_window,
            window_close_requested: crate::reader_diagnostics::window_close_requested,
            show_features: crate::reader_settings::show_features,
            text_menu: crate::reader_code_file::text_menu,
            second_brain_enabled: |cx| enabled(Feature::SecondBrain, cx),
            second_brain_access: |cx| access(Feature::SecondBrain, cx),
        },
        cx,
    );
    enable_test_modules(cx);
}

#[cfg(any(test, feature = "reader-test-support"))]
pub(crate) fn enable_test_modules(cx: &mut App) {
    if !cx.has_global::<Features>() {
        cx.set_global(Features::new(
            Saved {
                agents: true,
                second_brain: true,
                sync: true,
                logs: true,
            },
            None,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[gpui::test]
    fn missing_application_preferences_never_grant_a_module(cx: &mut TestAppContext) {
        cx.update(|cx| {
            for feature in Feature::ALL {
                assert!(!enabled(feature, cx));
                assert!(!access(feature, cx).allowed());
            }
        });
    }

    #[gpui::test]
    fn new_profile_is_core_only_and_preferences_survive_reopen_without_touching_data(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let note = temp.path().join("note.md");
        let credential = temp.path().join("t3-connections.json");
        std::fs::write(&note, b"# Original\r\nExact bytes\0\xff").unwrap();
        std::fs::write(&credential, br#"{"project":"https://example.test"}"#).unwrap();
        let original = std::fs::read(&note).unwrap();
        let original_connection = std::fs::read(&credential).unwrap();
        cx.update(|cx| {
            install(temp.path(), cx);
            for feature in Feature::ALL {
                assert!(!enabled(feature, cx));
            }
            set_enabled(Feature::Agents, true, cx);
            set_enabled(Feature::SecondBrain, true, cx);
            let worker = access(Feature::Agents, cx);
            assert!(worker.allowed());
            set_enabled(Feature::Agents, false, cx);
            assert!(!worker.allowed());
            set_enabled(Feature::Agents, true, cx);
            assert!(access(Feature::Agents, cx).allowed());
            assert!(!worker.allowed(), "old workers never regain access");
            install(temp.path(), cx);
            assert!(enabled(Feature::Agents, cx));
            assert!(enabled(Feature::SecondBrain, cx));
            assert!(!enabled(Feature::Sync, cx));
        });
        assert_eq!(std::fs::read(&note).unwrap(), original);
        assert_eq!(std::fs::read(&credential).unwrap(), original_connection);
    }

    #[gpui::test]
    fn invalid_profile_is_preserved_and_disabling_still_revokes_when_storage_fails(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("features.json");
        std::fs::write(&path, b"{broken original").unwrap();
        cx.update(|cx| {
            install(temp.path(), cx);
            assert!(error(cx).is_some());
            for feature in Feature::ALL {
                assert!(!enabled(feature, cx));
            }
            set_enabled(Feature::Agents, true, cx);
            assert!(!enabled(Feature::Agents, cx));
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"{broken original");
        std::fs::remove_file(&path).unwrap();
        cx.update(|cx| {
            install(temp.path(), cx);
            set_enabled(Feature::Agents, true, cx);
            let worker = access(Feature::Agents, cx);
            std::fs::write(&path, b"{concurrent corruption").unwrap();
            set_enabled(Feature::Agents, false, cx);
            assert!(!enabled(Feature::Agents, cx));
            assert!(!worker.allowed());
            assert!(error(cx).is_some());
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"{concurrent corruption");
    }
}
