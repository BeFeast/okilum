//! Shared product introduction and release information on every desktop platform.
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, IconName, Sizable as _,
};
use okilum_shell_kit::{brand, reader_chrome::reader_icon_button};

pub const PROJECT_URL: &str = "https://git.oklabs.uk/BeFeast/okilum";
const TAGLINE: &str = "Your notes. Clearly connected.";
const DESCRIPTION: &str =
    "A fast Markdown reader and editor for notes that stay plain files on your disk.";
const FEATURES: [&str; 4] = [
    "Read rich notes, tables, code and diagrams.",
    "Find the right passage with full-text search.",
    "Follow links, backlinks and note previews.",
    "Keep your Markdown files in your own folders.",
];

/// App-supplied release details and action callbacks for the About pane.
pub struct AboutProps {
    pub release_version: &'static str,
    pub package_part: String,
    pub build_version: &'static str,
    pub channel: String,
    pub platform: String,
    pub copy_version: fn(&mut App),
    pub updater_available: bool,
    pub updater_action_label: &'static str,
    pub updater_activate: fn(&mut App),
    pub update_status_row: Option<AnyElement>,
    pub uninstall_available: bool,
    pub uninstall: fn(&mut Window, &mut App),
    pub show_whats_new: fn(&mut Window, &mut App),
    pub linux_update_source: Option<String>,
    pub show_windows_zip_hint: bool,
}

/// The generation whose "Copied" label is showing; 0 when none (#1097).
static COPIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static NEXT_COPY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Copies the one-line bug-report version info; the label answers inline for
/// two seconds instead of a toast.
fn copy_version_button(copy_version: fn(&mut App)) -> Button {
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
        .on_click(move |_, _, cx| {
            copy_version(cx);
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

pub fn content(props: AboutProps, cx: &mut App) -> impl IntoElement {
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
    let show_whats_new = props.show_whats_new;
    links = links.child(
        Button::new("about-whats-new")
            .ghost()
            .label("What's new in this build")
            .on_click(move |_, window, cx| show_whats_new(window, cx)),
    );
    let updater_activate = props.updater_activate;
    let uninstall = props.uninstall;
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
                            props.release_version,
                            props.package_part,
                            props.build_version,
                            if props.channel.is_empty() {
                                String::new()
                            } else {
                                format!(" · {}", props.channel)
                            },
                            props.platform,
                        )),
                )
                .child(copy_version_button(props.copy_version))
                .when(props.updater_available, |row| {
                    row.child(
                        reader_icon_button(
                            "about-check-updates",
                            IconName::RotateCw,
                            props.updater_action_label,
                            cx,
                        )
                        .accessibility_label(props.updater_action_label)
                        .on_click(move |_, _, cx| updater_activate(cx)),
                    )
                }),
        )
        .children(props.update_status_row)
        .when(props.uninstall_available, |view| {
            view.child(
                h_flex().child(
                    Button::new("about-uninstall")
                        .ghost()
                        .small()
                        .label("Uninstall Okilum…")
                        .on_click(move |_, window, cx| uninstall(window, cx)),
                ),
            )
        })
        .child(links)
        .when_some(props.linux_update_source, |view, source| {
            view.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child(source),
            )
        })
        .when(props.show_windows_zip_hint, |view| {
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
