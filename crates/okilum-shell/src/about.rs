//! Shared product introduction and release information on every desktop platform.
//! The UI layout lives in `okilum_shell_platform::about` (epic #3241).
use super::*;

#[cfg(any(target_os = "macos", all(feature = "reader-test-support", not(test))))]
pub(crate) fn show_from_menu(cx: &mut App) {
    reader_settings::show_about(cx);
}

pub(crate) fn show_about(window: &mut Window, cx: &mut App) {
    reader_settings::show_about_in(window, cx);
}

#[cfg(windows)]
fn about_channel() -> String {
    okilum_shell_platform::windows_about::channel_label(updater::channel())
}

/// The update channel, named as one; never a bare «Beta» that could read as
/// the product stage (#995).
#[cfg(not(windows))]
fn about_channel() -> String {
    let channel = updater::channel();
    #[cfg(target_os = "linux")]
    let channel = crate::version_info::display_channel(channel);
    match channel {
        channel @ ("Beta" | "Stable") => format!("{channel} channel"),
        "Not determined" => "Update channel not determined".into(),
        // Linux: a package from an unidentified source says so below.
        _ if cfg!(target_os = "linux") => String::new(),
        other => other.into(),
    }
}

/// Where Linux updates come from (#1036): the pacman repository by name.
#[cfg(target_os = "linux")]
fn linux_update_source() -> String {
    if let Some(image) = std::env::var_os("APPIMAGE") {
        return format!(
            "This AppImage updates itself on the selected channel. Path: {:?}",
            std::path::PathBuf::from(image)
        );
    }
    use updater::linux_repo::Source;
    let Some(install) = crate::version_info::linux_install() else {
        return "Checking package ownership…".into();
    };
    match install.repo {
        Some(Source::Beta) => "Updates come from the okilum-beta pacman repository.".into(),
        Some(Source::Stable) => "Updates come from the okilum-stable pacman repository.".into(),
        Some(Source::Both) => {
            "Both okilum-beta and okilum-stable are enabled in pacman.conf; enable only one.".into()
        }
        Some(Source::Unknown) | None => install.kind.clone().into_owned(),
    }
}

fn uninstall_from_settings(_window: &mut Window, _cx: &mut App) {
    #[cfg(any(target_os = "macos", windows))]
    crate::app_footprint::uninstall_from_settings(_window, _cx);
}

pub(crate) fn content(cx: &mut App) -> impl IntoElement {
    #[cfg(target_os = "linux")]
    crate::version_info::load_linux_install(cx);
    let linux_update_source = {
        #[cfg(target_os = "linux")]
        {
            Some(linux_update_source())
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    };
    let props = okilum_shell_platform::about::AboutProps {
        release_version: env!("OKILUM_RELEASE_VERSION"),
        package_part: crate::version_info::package_part(),
        build_version: env!("OKILUM_BUILD_VERSION"),
        channel: about_channel(),
        platform: format!(
            "{}{}",
            crate::version_info::platform(),
            crate::version_info::test_build_part()
        ),
        copy_version: crate::version_info::copy,
        updater_available: updater::available(),
        updater_action_label: updater::action_label(),
        updater_activate: updater::activate,
        update_status_row: reader_settings::update_status_row("about", cx)
            .map(IntoElement::into_any_element),
        uninstall_available: crate::app_footprint::settings_uninstall_available(),
        uninstall: uninstall_from_settings,
        show_whats_new: updater::whats_new::show_current,
        linux_update_source,
        show_windows_zip_hint: cfg!(windows) && !updater::available(),
    };
    okilum_shell_platform::about::content(props, cx)
}
