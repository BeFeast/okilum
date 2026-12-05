//! Shared product introduction and release information on every desktop platform.
use super::*;

pub(crate) const PROJECT_URL: &str = "https://git.oklabs.uk/BeFeast/okilum";
const TAGLINE: &str = "Your notes. Clearly connected.";
const DESCRIPTION: &str =
    "A fast Markdown reader and editor for notes that stay plain files on your disk.";
const FEATURES: [&str; 4] = [
    "Read rich notes, tables, code and diagrams.",
    "Find the right passage with full-text search.",
    "Follow links, backlinks and note previews.",
    "Keep your Markdown files in your own folders.",
];

#[cfg(any(target_os = "macos", test))]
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

/// The generation whose "Copied" label is showing; 0 when none (#1097).
static COPIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NEXT_COPY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Copies the one-line bug-report version info; the label answers inline for
/// two seconds instead of a toast.
fn copy_version_button() -> Button {
    use std::sync::atomic::Ordering;
    let copied = COPIED.load(Ordering::Relaxed) != 0;
    Button::new("about-copy-version")
        .xsmall()
        .ghost()
        .label(if copied { "Copied" } else { "Copy" })
        .tooltip("Copy version info for a bug report")
        .accessibility_label("Copy version info")
        .debug_selector(move || {
            if copied {
                "about-version-copied".into()
            } else {
                "about-copy-version".into()
            }
        })
        .on_click(|_, _, cx| {
            crate::version_info::copy(cx);
            let generation = NEXT_COPY.fetch_add(1, Ordering::Relaxed);
            COPIED.store(generation, Ordering::Relaxed);
            cx.refresh_windows();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                if COPIED
                    .compare_exchange(generation, 0, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    cx.update(|cx| cx.refresh_windows());
                }
            })
            .detach();
        })
}

pub(crate) fn content(cx: &mut App) -> impl IntoElement {
    #[cfg(target_os = "linux")]
    crate::version_info::load_linux_install(cx);
    let channel = about_channel();
    let palette = brand::palette(cx);
    let mut links = h_flex().flex_wrap().gap_1();
    for (id, label, suffix) in [
        ("about-repo", "Repository", ""),
        ("about-releases", "Release notes", "/releases"),
        ("about-license", "MIT License", "/src/branch/main/LICENSE"),
        (
            "about-notices",
            "Third-party notices",
            "/src/branch/main/THIRD_PARTY_NOTICES.md",
        ),
    ] {
        let url = format!("{PROJECT_URL}{suffix}");
        links = links.child(
            Button::new(id)
                .ghost()
                .label(label)
                .on_click(move |_, _, cx| cx.open_url(&url)),
        );
    }
    links = links.child(
        Button::new("about-whats-new")
            .ghost()
            .label("What's new in this build")
            .on_click(|_, window, cx| updater::whats_new::show_current(window, cx)),
    );
    v_flex()
        .debug_selector(|| "desktop-about".into())
        .gap_3()
        .text_color(palette.text)
        .child(
            h_flex()
                .gap_4()
                .items_center()
                .child(brand::logo(64., cx))
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Okilum"),
                        )
                        .child(TAGLINE),
                ),
        )
        .child(div().text_sm().child(DESCRIPTION))
        .child(
            v_flex()
                .gap_1()
                .text_sm()
                .children(FEATURES.map(|text| div().child(format!("• {text}")))),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(palette.text_muted)
                        .child(format!(
                            "Version {}{} · Build {}{} · {}",
                            env!("OKILUM_RELEASE_VERSION"),
                            crate::version_info::package_part(),
                            env!("OKILUM_BUILD_VERSION"),
                            if channel.is_empty() {
                                String::new()
                            } else {
                                format!(" · {channel}")
                            },
                            crate::version_info::platform(),
                        )),
                )
                .child(copy_version_button())
                .when(updater::available(), |row| {
                    row.child(
                        reader_icon_button(
                            "about-check-updates",
                            IconName::RotateCw,
                            updater::action_label(),
                            cx,
                        )
                        .accessibility_label(updater::action_label())
                        .on_click(|_, _, cx| updater::activate(cx)),
                    )
                }),
        )
        .children(reader_settings::update_status_row("about", cx))
        .when(
            crate::app_footprint::settings_uninstall_available(),
            |view| {
                view.child(
                    h_flex().child(
                        Button::new("about-uninstall")
                            .ghost()
                            .small()
                            .label("Uninstall Okilum…")
                            .on_click(|_, _window, _cx| {
                                #[cfg(any(target_os = "macos", windows))]
                                crate::app_footprint::uninstall_from_settings(_window, _cx);
                            }),
                    ),
                )
            },
        )
        .child(links)
        .when(cfg!(target_os = "linux"), |view| {
            view.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child({
                        #[cfg(target_os = "linux")]
                        {
                            linux_update_source()
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            String::new()
                        }
                    }),
            )
        })
        .when(cfg!(windows) && !updater::available(), |view| {
            view.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child("To update, download the latest Windows ZIP."),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child("Okilum links open in the installed version."),
            )
        })
}
