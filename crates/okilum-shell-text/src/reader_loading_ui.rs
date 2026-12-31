//! Reader toolbar loading strip: unreadable items, preparation warnings,
//! network refresh, the loading phase, Cancel and Retry (epic #3241). The app
//! crate keeps the Reader state that decides what is shown and the handlers.
use crate::prelude::*;
use okilum_shell_kit::wrapped_label::wrapped_label;
use std::rc::Rc;

/// Plain-words description of the network polling fallback (#516). The
/// bounds are `okilum_core::watch::{MIN,MAX}_POLL_INTERVAL`.
const NETWORK_POLL_TOOLTIP: &str =
    "This vault is on a network drive. Okilum checks it for changes \
     from other devices every 10 seconds to 5 minutes, depending on the drive's speed. \
     Rescan checks now.";

/// Whether a warm publication should immediately schedule the delayed toolbar
/// progress indicator (#3689). When a cached search index is already open,
/// silent background verification stays invisible unless real search/graph
/// update work begins.
pub fn warm_publish_needs_progress(warm: bool, has_cached_search: bool) -> bool {
    warm && !has_cached_search
}

/// Background phases that represent real graph or search rebuild work rather
/// than silent unchanged-vault verification (#3689).
pub fn warm_phase_needs_progress(phase: &str) -> bool {
    phase == "Checking search data"
        || phase == "Preparing search"
        || phase == "Preparing search in memory"
        || phase == "Updating changed notes"
        || phase.starts_with("Preparing backlinks")
        || phase.starts_with("Preparing aliases")
        // Changed or full note reads are real rebuild work; the silent
        // unchanged-vault phases ("Checking notes", "Checking changed folders")
        // stay hidden.
        || phase.starts_with("Reading changed notes")
        || phase.starts_with("Reading notes")
        || phase.starts_with("Indexing ·")
}

pub type Click = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// The loading phase line, present only while it should be visible.
pub struct Phase {
    pub active: bool,
    pub warm: bool,
    pub network_waiting: bool,
    pub phase: String,
    /// The whole error chain behind a failed `phase`, shown on hover.
    pub details: Option<String>,
    pub replaced_root: bool,
}

impl Phase {
    /// The visible line, cut at the header's width.
    pub fn line(&self) -> &str {
        if self.network_waiting && self.active {
            "Vault location is not responding — showing last loaded content"
        } else {
            &self.phase
        }
    }

    pub fn tooltip(&self) -> &str {
        match &self.details {
            Some(details) if !self.active => details,
            _ => self.line(),
        }
    }
}

pub struct LoadingStatus {
    pub issue_count: usize,
    pub warning_count: usize,
    pub network_waiting: bool,
    pub network_poll_unavailable: bool,
    /// `Some(polled)` when the Rescan control is offered.
    pub rescan: Option<bool>,
    pub phase: Option<Phase>,
    pub on_show_unreadable: Click,
    pub on_rescan: Click,
    pub on_cancel: Click,
    pub on_retry: Click,
}

#[cfg(target_os = "macos")]
pub struct CloudDownloadProps {
    pub active: bool,
    pub tooltip: SharedString,
    pub on_download: Click,
}

/// Delayed indicator shown over the document column while a slow note parse
/// is still running (#4582).
pub fn note_loading_indicator(gutter: Pixels, side_padding: Pixels, cx: &App) -> AnyElement {
    use gpui_component::h_flex;
    let muted = cx.theme().muted_foreground;
    h_flex()
        .id("reader-note-loading")
        .debug_selector(|| "reader-note-loading".into())
        .absolute()
        .top_0()
        .left_0()
        .items_center()
        .gap_2()
        .pl(gutter)
        .pr(side_padding)
        .pt(px(44.))
        .text_sm()
        .text_color(muted)
        .child(
            gpui_component::spinner::Spinner::new()
                .xsmall()
                .color(muted),
        )
        .child("Loading note…")
        .into_any_element()
}

pub fn cloud_pending_row(
    status: impl Into<SharedString>,
    cx: &App,
    #[cfg(target_os = "macos")] download: Option<CloudDownloadProps>,
) -> AnyElement {
    use gpui_component::h_flex;
    let muted = cx.theme().muted_foreground;
    let pending = div()
        .id("reader-cloud-pending")
        .text_color(muted)
        .child(status.into());
    #[cfg(target_os = "macos")]
    {
        let Some(download) = download else {
            return h_flex().child(pending).into_any_element();
        };
        let CloudDownloadProps {
            active,
            tooltip,
            on_download,
        } = download;
        h_flex()
            .gap_2()
            .child(pending)
            .child(
                Button::new("reader-cloud-download-all")
                    .ghost()
                    .small()
                    .label(if active {
                        "Requesting downloads…"
                    } else {
                        "Download all"
                    })
                    .disabled(active)
                    .tooltip(tooltip)
                    .on_click(click(&on_download)),
            )
            .into_any_element()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = cx;
        h_flex().child(pending).into_any_element()
    }
}

fn click(on: &Click) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let on = on.clone();
    move |event, window, cx| on(event, window, cx)
}

/// docs/design/reader.md §Status text: idle states say nothing; only
/// active loading and failures are visible.
pub fn loading_toolbar_shell(
    cloud_pending: Option<AnyElement>,
    status: LoadingStatus,
    cx: &App,
) -> Stateful<Div> {
    let view = h_flex()
        .id("reader-loading")
        .flex_shrink(1.)
        .min_w_0()
        .max_w(px(420.))
        .gap_2()
        .text_xs()
        .children(cloud_pending);
    render_loading_status(view, status, cx)
}

pub fn render_loading_status(
    view: Stateful<Div>,
    status: LoadingStatus,
    cx: &App,
) -> Stateful<Div> {
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;
    let LoadingStatus {
        issue_count,
        warning_count,
        network_waiting,
        network_poll_unavailable,
        rescan,
        phase,
        on_show_unreadable,
        on_rescan,
        on_cancel,
        on_retry,
    } = status;
    view.when(issue_count > 0 && !network_waiting, |view| {
        view.child(
            Button::new("reader-unreadable-items")
                .ghost()
                .small()
                .label(if issue_count == 1 {
                    "1 item unreadable".to_string()
                } else {
                    format!("{issue_count} items unreadable")
                })
                .tooltip("Show items needing attention")
                .on_click(click(&on_show_unreadable)),
        )
    })
    .when(warning_count > 0 && !network_waiting, |view| {
        view.child(
            Button::new("reader-preparation-warnings")
                .ghost()
                .small()
                .label(format!(
                    "{warning_count} warning{}",
                    if warning_count == 1 { "" } else { "s" }
                ))
                .on_click(click(&on_show_unreadable)),
        )
    })
    .when_some(rescan, |view, polled| {
        // A network root is polled (#516); remote FUSE and a failed
        // watcher registration still depend on Rescan alone.
        let (status, action, tooltip) = if network_poll_unavailable {
            (
                "Network drive unavailable",
                "Retry",
                "Showing last loaded content. Retry checks the network drive now.",
            )
        } else if polled {
            ("Periodic refresh", "Rescan", NETWORK_POLL_TOOLTIP)
        } else {
            (
                "Auto-refresh limited",
                "Rescan",
                "Changes from other devices may need Rescan.",
            )
        };
        view.child(div().text_color(muted).child(status)).child(
            Button::new("rescan-network-vault")
                .debug_selector(|| "rescan-network-vault".into())
                .small()
                .label(action)
                .tooltip(tooltip)
                .on_click(click(&on_rescan)),
        )
    })
    .when_some(phase, |view, load| {
        view.when(load.active && !load.warm, |view| {
            view.child(
                gpui_component::spinner::Spinner::new()
                    .xsmall()
                    .color(muted),
            )
        })
        .child({
            // The line is cut at the header's width; keep Retry and the
            // header controls reachable and show the full text on hover.
            let failed = !load.active && !load.phase.contains("cancelled");
            let tooltip = SharedString::from(load.tooltip().to_owned());
            div()
                .id("reader-loading-phase")
                .debug_selector(|| "reader-loading-phase".into())
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(if failed { danger } else { muted })
                .child(load.line().to_owned())
                .tooltip(move |window, cx| {
                    // An error chain is longer than the window is wide (#4347).
                    let tooltip = tooltip.clone();
                    let width = (window.viewport_size().width - px(48.)).min(px(640.));
                    gpui_component::tooltip::Tooltip::element(move |_, _| {
                        div()
                            .debug_selector(|| "reader-loading-tooltip".into())
                            .whitespace_normal()
                            .child(wrapped_label("loading-details", tooltip.clone()))
                    })
                    .max_w(width)
                    .build(window, cx)
                })
        })
        .when(load.active && !load.warm, |view| {
            view.child(
                Button::new("cancel-reader-loading")
                    .debug_selector(|| "cancel-reader-loading".into())
                    .label("Cancel")
                    .small()
                    .on_click(click(&on_cancel)),
            )
        })
        .when(
            (!load.active && load.phase != "Ready") || load.network_waiting,
            |view| {
                view.child(
                    Button::new("retry-reader-loading")
                        .label(if load.replaced_root {
                            "Re-attach folder"
                        } else {
                            "Retry"
                        })
                        .small()
                        .when(load.replaced_root, |button| {
                            button.tooltip(
                                "The vault folder was re-created at the same path, \
                                 for example by Sync. Re-attach it to save notes again.",
                            )
                        })
                        .on_click(click(&on_retry)),
                )
            },
        )
    })
}
