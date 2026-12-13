//! Pure hover target, missing-note card eligibility, and link presentation
//! helpers extracted from `okilum-shell::reader_hover` (epic #3241).
use crate::{prepared_links, reader_link_card};
use okilum_core::document_links::{self, prepared::LinkStatus};
use okilum_core::render::{split_open_url, WIKI_SCHEME};
#[cfg(any(unix, windows))]
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: String,
    pub heading: Option<String>,
}

pub fn command(modifiers: gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}

pub fn resolved_target(
    url: &str,
    states: &prepared_links::States,
    current: &str,
) -> Option<Target> {
    let state = states.get(url)?;
    if state.status != LinkStatus::Resolved {
        return None;
    }
    let url = state.action_url.as_deref().unwrap_or(url);
    let (path, heading) = split_open_url(url.strip_prefix(WIKI_SCHEME)?);
    let path = if path.is_empty() {
        current.to_owned()
    } else {
        path
    };
    path.to_lowercase()
        .ends_with(".md")
        .then_some(Target { path, heading })
}

#[cfg(any(unix, windows))]
pub fn missing_note_target(
    url: &str,
    states: &prepared_links::States,
    identities: &[document_links::prepared::LinkIdentity],
) -> Option<String> {
    if states.get(url)?.status != LinkStatus::MissingDocument {
        return None;
    }
    let identity = identities
        .iter()
        .find(|link| link.url == url && link.wiki)?;
    missing_path(&identity.from, &identity.target)
}

/// Links that get the Create note card, with exactly the eligibility of the
/// Create note hover action. Every frame renders the document, so the set is
/// computed once per link preparation (#1290: rebuilding it per frame cost
/// O(links²), 3 ms a frame at 1,500 missing links).
///
/// A preparation's `states` belong to one identities snapshot: replacing the
/// identities first invalidates the states (`accept_prepared_document`), so a
/// `states` Arc is the key. The entry keeps its Arc alive, so its address
/// cannot be reused by a later preparation; the identities' address and length
/// are checked as well.
#[cfg(any(unix, windows))]
pub fn missing_cards(
    states: &prepared_links::States,
    identities: &[document_links::prepared::LinkIdentity],
) -> Arc<std::collections::BTreeSet<String>> {
    type Entry = (
        prepared_links::States,
        (usize, usize),
        Arc<std::collections::BTreeSet<String>>,
    );
    // A few entries: several Reader windows render in turn.
    const KEPT: usize = 8;
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let shape = (identities.as_ptr() as usize, identities.len());
    let hit = CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(cached, cached_shape, _)| Arc::ptr_eq(cached, states) && *cached_shape == shape)
            .map(|(_, _, cards)| cards.clone())
    });
    if let Some(cards) = hit {
        return cards;
    }
    let mut first_wiki = std::collections::HashMap::new();
    for identity in identities.iter().filter(|identity| identity.wiki) {
        first_wiki.entry(identity.url.as_str()).or_insert(identity);
    }
    let cards: Arc<std::collections::BTreeSet<String>> = Arc::new(
        identities
            .iter()
            .filter(|identity| {
                states
                    .get(&identity.url)
                    .is_some_and(|state| state.status == LinkStatus::MissingDocument)
                    && first_wiki
                        .get(identity.url.as_str())
                        .is_some_and(|wiki| missing_path(&wiki.from, &wiki.target).is_some())
            })
            .map(|identity| identity.url.clone())
            .collect(),
    );
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() == KEPT {
            cache.remove(0);
        }
        cache.push((states.clone(), shape, cards.clone()));
    });
    cards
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

#[cfg(any(unix, windows))]
pub fn missing_path(from: &str, target: &str) -> Option<String> {
    let note = target.split(['#', '^']).next()?.trim();
    if note.is_empty() || note.contains(':') {
        return None;
    }
    let folder = if note.contains('/') {
        Path::new("")
    } else {
        Path::new(from).parent()?
    };
    if Path::new(note)
        .extension()
        .is_some_and(|e| !e.eq_ignore_ascii_case("md"))
    {
        return None;
    }
    okilum_core::note_files::typed_path(folder, note, false)
        .ok()?
        .to_str()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    /// #1290: the Create note cards are the links `missing_note_target`
    /// accepts, computed once per preparation instead of once per frame.
    #[cfg(any(unix, windows))]
    #[test]
    fn missing_cards_match_the_hover_action_and_are_kept_per_preparation() {
        use document_links::prepared::{LinkIdentity, LinkState};
        let identity = |url: &str, target: &str, wiki: bool| LinkIdentity {
            from: "Work/Start.md".into(),
            target: target.into(),
            wiki,
            url: url.into(),
        };
        let identities = vec![
            identity("wiki:Gone", "Gone", true),
            identity("wiki:Gone", "Gone", true),
            identity("wiki:Gone#Intro", "Gone#Intro", true),
            // Markdown links never offer to create a note.
            identity("md:Absent.md", "Absent.md", false),
            identity("wiki:Here", "Here", true),
            // Not a note path: no card.
            identity("wiki:pic", "pic.png", true),
            identity("wiki:Other/New", "Other/New", true),
        ];
        let state = |status| LinkState {
            status,
            reason: String::new(),
            action_url: None,
            target_revision: None,
            file_bytes: None,
        };
        let states: prepared_links::States = Arc::new(
            [
                ("wiki:Gone", LinkStatus::MissingDocument),
                ("wiki:Gone#Intro", LinkStatus::MissingDocument),
                ("md:Absent.md", LinkStatus::MissingDocument),
                ("wiki:Here", LinkStatus::Resolved),
                ("wiki:pic", LinkStatus::MissingDocument),
                ("wiki:Other/New", LinkStatus::MissingDocument),
            ]
            .into_iter()
            .map(|(url, status)| (url.to_owned(), state(status)))
            .collect(),
        );
        let expected: std::collections::BTreeSet<String> = identities
            .iter()
            .filter(|i| missing_note_target(&i.url, &states, &identities).is_some())
            .map(|i| i.url.clone())
            .collect();
        let cards = missing_cards(&states, &identities);
        assert_eq!(*cards, expected);
        assert_eq!(
            cards.iter().map(String::as_str).collect::<Vec<_>>(),
            ["wiki:Gone", "wiki:Gone#Intro", "wiki:Other/New"],
            "positive control: the set is not empty"
        );
        // The next frame of the same preparation reuses the set.
        assert!(Arc::ptr_eq(&cards, &missing_cards(&states, &identities)));
        // A new preparation (a new Arc, even with equal content) recomputes.
        let renewed: prepared_links::States = Arc::new((*states).clone());
        let again = missing_cards(&renewed, &identities);
        assert!(!Arc::ptr_eq(&cards, &again));
        assert_eq!(*again, expected);
        // An empty preparation (invalidated links) has no cards.
        assert!(missing_cards(&Arc::default(), &identities).is_empty());
    }

    #[test]
    fn only_resolved_internal_notes_preview() {
        let mut states = std::collections::BTreeMap::new();
        for (url, status) in [
            ("okilum://open/A.md#Heading", LinkStatus::Resolved),
            ("https://example.com", LinkStatus::External),
            ("okilum://open/Bad.md", LinkStatus::Ambiguous),
            ("okilum://open/Missing.md", LinkStatus::MissingDocument),
            ("okilum://attachment/a.html", LinkStatus::Resolved),
        ] {
            states.insert(
                url.into(),
                document_links::prepared::LinkState {
                    status,
                    reason: String::new(),
                    action_url: None,
                    target_revision: None,
                    file_bytes: None,
                },
            );
        }
        let states = Arc::new(states);
        let resolved = format!("{WIKI_SCHEME}A.md#Heading");
        assert_eq!(
            resolved_target(&resolved, &states, "Start.md"),
            Some(Target {
                path: "A.md".into(),
                heading: Some("Heading".into())
            })
        );
        for url in [
            "https://example.com",
            "okilum://open/Bad.md",
            "okilum://open/Missing.md",
            "okilum://attachment/a.html",
            "okilum://open/Unknown.md",
        ] {
            assert!(resolved_target(url, &states, "Start.md").is_none());
        }
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn missing_paths_follow_authored_target_without_alias_or_escape() {
        assert_eq!(
            missing_path("Work/Start.md", "Новая 🧠^block"),
            Some("Work/Новая 🧠.md".into())
        );
        assert_eq!(
            missing_path("Work/Start.md", "Новая 🧠#Intro"),
            Some("Work/Новая 🧠.md".into())
        );
        assert_eq!(
            missing_path("Work/Start.md", "Other/Note"),
            Some("Other/Note.md".into())
        );
        for invalid in [
            "",
            "#Heading",
            "../Outside",
            "/Outside",
            "a//b",
            "https://host",
            "image.png",
            "a/../b",
        ] {
            assert_eq!(missing_path("Work/Start.md", invalid), None, "{invalid}");
        }
    }
}
