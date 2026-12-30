//! Settings → Updates section and the inline update status row (#995) below
//! the okilum app crate (epic #3241). The updater stays in the app crate:
//! callers pass its current values and the actions to run.
#![allow(clippy::type_complexity)]
use crate::{brand, settings_row::setting_row};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    button::{Button, ButtonGroup, ButtonVariants as _},
    h_flex,
    switch::Switch,
    v_flex, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
};
use std::rc::Rc;

pub type Action = Rc<dyn Fn(&mut App)>;

/// One update mode choice (Background, Ask, Off).
pub struct ModeChoice {
    /// The mode's `Debug` name, used in its element id.
    pub key: String,
    pub label: &'static str,
    pub selected: bool,
    pub on_select: Action,
}

/// Channel, check, mode and DNS controls, shown when updates are available.
pub struct UpdateControls {
    pub beta: Option<bool>,
    pub in_flight: bool,
    pub action_label: &'static str,
    pub on_channel: Rc<dyn Fn(&bool, &mut Window, &mut App)>,
    pub on_check: Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
    pub modes: Vec<ModeChoice>,
    /// Read by the caller only on Linux, where the row is shown.
    pub fallback_dns: bool,
    pub on_fallback_dns: Rc<dyn Fn(bool, &mut App)>,
    pub status_row: Option<AnyElement>,
}

pub struct UpdatesSection {
    pub version_line: String,
    /// What a test build is made of; `None` in a published build.
    pub test_build: Option<&'static str>,
    /// `None` when updates are not available in this build.
    pub controls: Option<UpdateControls>,
    /// Only read when `controls` is `None`.
    pub repair: Option<String>,
    pub on_retry_repair: Action,
}

/// The "Test build" tag over what the build is made of (#4182), worded and
/// coloured as in OK Player.
fn test_build_mark(mark: &'static str, cx: &App) -> impl IntoElement {
    let p = brand::palette(cx);
    v_flex()
        .debug_selector(|| "settings-test-build".into())
        .gap_1()
        .items_start()
        .child(
            div()
                .px_2()
                .py(px(2.))
                .rounded_full()
                .border_1()
                .border_color(p.warning.opacity(0.45))
                .bg(p.warning.opacity(0.14))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.warning)
                .child("Test build"),
        )
        .child(
            div()
                .w_full()
                .text_size(px(12.))
                .text_color(p.text_muted)
                .child(mark),
        )
}

pub fn updates_section(content: Div, section: UpdatesSection, cx: &App) -> AnyElement {
    let p = brand::palette(cx);
    let content = content.child(
        div()
            .text_sm()
            .text_color(p.text_muted)
            .child(section.version_line),
    );
    let content = content.children(section.test_build.map(|mark| test_build_mark(mark, cx)));
    if let Some(controls) = section.controls {
        let UpdateControls {
            beta,
            in_flight,
            action_label,
            on_channel,
            on_check,
            modes,
            fallback_dns,
            on_fallback_dns,
            status_row,
        } = controls;
        content
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ButtonGroup::new("settings-update-channel")
                            .flex_none()
                            .children(
                                [
                                    (
                                        "settings-stable",
                                        "Stable",
                                        false,
                                        "icons/channel-stable.svg",
                                    ),
                                    ("settings-beta", "Beta", true, "icons/channel-beta.svg"),
                                ]
                                .map(|(id, label, value, icon)| {
                                    let selected = beta == Some(value);
                                    let on_channel = on_channel.clone();
                                    Button::new(id)
                                        .ghost()
                                        .debug_selector(move || id.into())
                                        .label(label)
                                        .icon(Icon::default().path(icon))
                                        .selected(selected)
                                        .disabled(in_flight)
                                        .when(selected, |button| button.primary())
                                        .tooltip(if value {
                                            "Beta: preview new features and fixes"
                                        } else {
                                            "Stable: receive approved releases"
                                        })
                                        .on_click(move |_, window, cx| {
                                            on_channel(&value, window, cx)
                                        })
                                }),
                            ),
                    )
                    .child(
                        Button::new("settings-check-updates")
                            .debug_selector(|| "settings-check-updates".into())
                            .flex_none()
                            .icon(IconName::RotateCw)
                            .ghost()
                            .accessibility_label(action_label)
                            .tooltip(action_label)
                            .on_click(move |event, window, cx| on_check(event, window, cx)),
                    ),
            )
            .child(v_flex().gap_2().children(modes.into_iter().map(|mode| {
                let key = mode.key;
                let on_select = mode.on_select;
                Button::new(SharedString::from(format!("settings-update-mode-{key}")))
                    .debug_selector(move || format!("settings-update-mode-{key}"))
                    .ghost()
                    .label(mode.label)
                    .selected(mode.selected)
                    .on_click(move |_, _, cx| on_select(cx))
            })))
            .child(div().text_sm().text_color(p.text_muted).child(if cfg!(target_os = "macos") {
                "Downloaded updates install when you quit Okilum. Restart now is available if you want the update immediately."
            } else {
                "Downloaded updates are installed only when you choose Restart now."
            }))
            .when(cfg!(target_os = "linux"), |content| {
                content.child(setting_row(
                    "Fallback DNS for updates",
                    "Use DNS-over-HTTPS (Cloudflare 1.1.1.1 / Google dns.google) if the system resolver cannot resolve updates.befeast.com.",
                    div()
                        .debug_selector(|| "settings-update-fallback-dns-control".into())
                        .child(
                            Switch::new("settings-update-fallback-dns")
                                .accessibility_label("Fallback DNS for updates")
                                .checked(fallback_dns)
                                .on_click(move |value, _, cx| on_fallback_dns(*value, cx)),
                        ),
                    cx,
                ))
            })
            .children(status_row)
            .child(div().text_sm().text_color(p.text_muted).child(match beta {
                Some(true) => "Beta selected — preview new features and fixes.",
                Some(false) => "Stable selected — receive approved releases.",
                None => "Connect and check for updates to determine the channel, or choose one above.",
            }))
            .into_any_element()
    } else {
        let repair = section.repair;
        let on_retry_repair = section.on_retry_repair;
        let message = if repair.is_some() {
            "Updates are paused: Okilum's update helper needs repair. Every recovery file was kept and Okilum retries automatically. Choose Retry now, or reinstall Okilum from Releases if this persists."
        } else if cfg!(target_os = "linux") {
            "Updates are managed by your system package manager."
        } else if cfg!(target_os = "windows") {
            "Download a new Windows ZIP from Releases to update."
        } else {
            "Automatic updates are available in the installed release build."
        };
        content
            .child(message)
            .when_some(repair.clone(), |content, detail| {
                content.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(format!("Diagnostic: {detail}")),
                )
            })
            .child(
                h_flex().flex_wrap().gap_2()
                    .when(repair.is_some(), |row| {
                        row.child(
                            Button::new("settings-repair-updates")
                                .debug_selector(|| "settings-repair-updates".into())
                                .flex_none()
                                .icon(IconName::RotateCw)
                                .label("Retry now")
                                .ghost()
                                .tooltip("Retry repairing the update helper")
                                .on_click(move |_, _, cx| on_retry_repair(cx)),
                        )
                    })
                    .when(cfg!(target_os = "linux"), |row| {
                        row.child(
                            Button::new("settings-linux-channels")
                                .flex_none()
                                .icon(IconName::Settings2)
                                .ghost()
                                .accessibility_label("Repository setup")
                                .tooltip("Configure the Stable or Beta package repository")
                                .on_click(|_, _, cx| {
                                    cx.open_url("https://github.com/BeFeast/okilum/blob/main/docs/linux-releases.md")
                                }),
                        )
                    })
                    .child(
                        Button::new("settings-releases")
                            .flex_none()
                            .icon(IconName::ExternalLink)
                            .ghost()
                            .accessibility_label("Release notes")
                            .tooltip("Release notes")
                            .on_click(|_, _, cx| {
                                cx.open_url("https://git.oklabs.uk/BeFeast/okilum/releases")
                            }),
                    ),
            )
            .into_any_element()
    }
}

/// What the update status row shows; the app crate derives it from the
/// updater's current check status.
pub struct UpdateStatus {
    pub line: String,
    /// `(percent, restart)` while a download or install shows progress.
    pub progress: Option<(Option<u8>, bool)>,
    pub cancel: bool,
    pub retry: bool,
    pub available: bool,
    pub on_restart: Action,
    pub on_cancel: Action,
    pub on_retry: Action,
    pub on_install: Action,
}

/// The last check's outcome, inline next to the check button (#995). A found
/// update offers its install action here instead of a modal.
pub fn update_status(id: &'static str, status: UpdateStatus, cx: &App) -> AnyElement {
    let UpdateStatus {
        line,
        progress,
        cancel,
        retry,
        available,
        on_restart,
        on_cancel,
        on_retry,
        on_install,
    } = status;
    let p = brand::palette(cx);
    h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .items_center()
        .flex_wrap()
        .child(
            div()
                .debug_selector(move || format!("{id}-update-status"))
                .min_w_0()
                .max_w_full()
                .whitespace_normal()
                .text_size(px(13.))
                .text_color(p.text)
                .child(line),
        )
        .when_some(progress, |row, (percent, restart)| {
            row.child(
                gpui_base::Progress::new(SharedString::from(format!("{id}-update-progress")))
                    .debug_selector(move || format!("{id}-update-progress"))
                    .accessibility_label("Update progress")
                    .value(f32::from(percent.unwrap_or(0)))
                    .indeterminate(percent.is_none())
                    .w(px(200.))
                    .h(px(6.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(p.surface_raised)
                    .child(if let Some(percent) = percent {
                        div()
                            .h_full()
                            .w(gpui::relative(f32::from(percent) / 100.))
                            .rounded_full()
                            .bg(p.accent)
                            .into_any_element()
                    } else {
                        let fill = div().size_full().rounded_full().bg(p.accent);
                        if cx.reduce_motion() {
                            fill.opacity(0.45).into_any_element()
                        } else {
                            fill.with_animation(
                                SharedString::from(format!("{id}-update-indeterminate")),
                                Animation::new(std::time::Duration::from_millis(1200)).repeat(),
                                |fill, t| fill.opacity(0.25 + 0.5 * (1. - (2. * t - 1.).abs())),
                            )
                            .into_any_element()
                        }
                    }),
            )
            .when(restart, |row| {
                row.child(
                    Button::new(SharedString::from(format!("{id}-restart-update")))
                        .debug_selector(move || format!("{id}-restart-update"))
                        .small()
                        .label("Restart now")
                        .on_click(move |_, _, cx| on_restart(cx)),
                )
            })
        })
        .when(cancel, |row| {
            row.child(
                Button::new(SharedString::from(format!("{id}-cancel-update")))
                    .debug_selector(move || format!("{id}-cancel-update"))
                    .ghost()
                    .small()
                    .label("Cancel update")
                    .on_click(move |_, _, cx| on_cancel(cx)),
            )
        })
        .when(retry, |row| {
            row.child(
                Button::new(SharedString::from(format!("{id}-retry-update")))
                    .debug_selector(move || format!("{id}-retry-update"))
                    .ghost()
                    .small()
                    .label("Retry")
                    .on_click(move |_, _, cx| on_retry(cx)),
            )
        })
        .when(available, |row| {
            row.child(
                Button::new(SharedString::from(format!("{id}-install-update")))
                    .ghost()
                    .small()
                    .debug_selector(move || format!("{id}-install-update"))
                    .label("Download update")
                    .on_click(move |_, _, cx| on_install(cx)),
            )
        })
        .into_any_element()
}
