//! Optional modules are application preferences, never vault metadata.
//! Core preference storage and network-access permits live in
//! `okilum_shell_kit::reader_features` (epic #3241).
use super::*;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) use okilum_shell_kit::reader_features::enable_saved;
#[cfg(any(test, feature = "reader-test-support"))]
pub(crate) use okilum_shell_kit::reader_features::enable_test_modules;
#[cfg(test)]
pub(crate) use okilum_shell_kit::reader_features::error;
#[cfg(test)]
pub(crate) use okilum_shell_kit::reader_features::install;
pub(crate) use okilum_shell_kit::reader_features::{
    access, enabled, install_defaults, install_prepared, Feature, Features, Prepared,
};

pub(crate) fn set_enabled(feature: Feature, enabled: bool, cx: &mut App) {
    okilum_shell_kit::reader_features::set_enabled_with(feature, enabled, resume, suspend, cx);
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
    cx.open_window(options, |window, cx| {
        window.set_window_title("Okilum — Second brain");
        let view = cx.new(|cx| match inbox {
            Some((root, path)) => workspace::for_inbox(root, path, window, cx),
            None => workspace::new(
                Opts {
                    managed_workspace: true,
                    ..Opts::default()
                },
                window,
                cx,
            ),
        });
        cx.new(|cx| Root::new(view, window, cx))
    })
    .detach();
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
