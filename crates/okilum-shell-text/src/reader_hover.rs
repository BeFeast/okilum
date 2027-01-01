//! GPUI adapters for hover modifiers and link presentation.
use crate::{prepared_links, reader_link_card};
#[cfg(any(unix, windows))]
pub use okilum_shell_kit::reader_hover::{missing_cards, missing_note_target, missing_path};
pub use okilum_shell_kit::reader_hover::{resolved_target, Target};

pub fn command(modifiers: gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}

pub fn link_presentation(
    url: &str,
    states: &prepared_links::States,
    missing_cards: &std::collections::BTreeSet<String>,
) -> gpui_component::text::LinkPresentation {
    // In-document footnote links are neither notes nor unknown links (#651).
    if url.starts_with(okilum_core::obsidian::FOOTNOTE_SCHEME) {
        return gpui_component::text::LinkPresentation::default();
    }
    let mut presentation = prepared_links::presentation(url, states);
    if resolved_target(url, states, "").is_some()
        || missing_cards.contains(url)
        || reader_link_card::wants_card(url, states)
    {
        presentation.tooltip = None;
        presentation.suppress_tooltip = true;
    }
    presentation
}
