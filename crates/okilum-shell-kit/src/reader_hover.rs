//! Note hover targets and preview state, independent of GPUI.
#[cfg(any(unix, windows))]
use okilum_core::document_links::prepared::LinkIdentity;
use okilum_core::document_links::prepared::{LinkState, LinkStatus};
use okilum_core::render::{split_open_url, WIKI_SCHEME};
use std::collections::BTreeMap;
#[cfg(any(unix, windows))]
use std::path::Path;
#[cfg(any(unix, windows))]
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: String,
    pub heading: Option<String>,
}

impl Target {
    fn is_markdown(&self) -> bool {
        self.path.to_lowercase().ends_with(".md")
    }
}

pub fn allows_hover(quick_open: bool, editing: bool, menu_open: bool) -> bool {
    !quick_open && !editing && !menu_open
}

pub fn preview_target(
    url: &str,
    states: &BTreeMap<String, LinkState>,
    current: &str,
    #[cfg(any(unix, windows))] identities: &[LinkIdentity],
) -> Option<(Target, bool)> {
    #[cfg(any(unix, windows))]
    if let Some(path) = missing_note_target(url, states, identities) {
        return Some((
            Target {
                path,
                heading: None,
            },
            true,
        ));
    }
    resolved_target(url, states, current).map(|target| (target, false))
}

pub const CLOSE_DELAY: Duration = Duration::from_millis(220);
const SHOW_DELAY: Duration = Duration::from_millis(350);

pub enum Enter {
    Unchanged,
    Expedite,
    Replace(Duration),
}

pub enum Show {
    Missing,
    Load,
}

pub struct CloseToken {
    generation: u64,
    leave_generation: u64,
}

#[derive(Default)]
pub struct PreviewState {
    generation: u64,
    leave_generation: u64,
    source: Option<String>,
    target: Option<Target>,
    over_source: bool,
    over_preview: bool,
    loading: bool,
    missing: bool,
    visible: bool,
    message: Option<String>,
}

impl PreviewState {
    pub fn clear(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    pub fn enter(
        &mut self,
        source: String,
        target: Target,
        missing: bool,
        immediate: bool,
    ) -> Enter {
        if !target.is_markdown() {
            return Enter::Unchanged;
        }
        if self.source.as_ref() == Some(&source) && self.target.as_ref() == Some(&target) {
            self.over_source = true;
            self.missing |= missing;
            return if self.should_expedite(immediate) {
                Enter::Expedite
            } else {
                Enter::Unchanged
            };
        }
        self.clear();
        self.source = Some(source);
        self.target = Some(target);
        self.over_source = true;
        self.missing = missing;
        Enter::Replace(if immediate {
            Duration::ZERO
        } else {
            SHOW_DELAY
        })
    }

    pub fn should_expedite(&self, immediate: bool) -> bool {
        immediate && self.over_source && !self.visible && !self.loading
    }

    pub fn leave_source(&mut self, source: &str) -> Option<CloseToken> {
        if self.source() != Some(source) {
            return None;
        }
        self.over_source = false;
        Some(self.defer_close())
    }

    pub fn hover_preview(&mut self, active: bool) -> Option<CloseToken> {
        self.over_preview = active;
        (!active).then(|| self.defer_close())
    }

    fn defer_close(&mut self) -> CloseToken {
        self.leave_generation = self.leave_generation.wrapping_add(1);
        CloseToken {
            generation: self.generation,
            leave_generation: self.leave_generation,
        }
    }

    pub fn should_close(&self, token: &CloseToken) -> bool {
        self.is_current(token.generation)
            && self.leave_generation == token.leave_generation
            && !self.over_source
            && !self.over_preview
    }

    pub fn schedule(&mut self) -> Option<(u64, Target)> {
        self.generation = self.generation.wrapping_add(1);
        Some((self.generation, self.target.clone()?))
    }

    pub fn show(&mut self, generation: u64) -> Option<Show> {
        if !self.is_current(generation) || !self.over_source {
            return None;
        }
        self.visible = true;
        if self.missing {
            self.message = Some("This note does not exist yet.".into());
            return Some(Show::Missing);
        }
        self.loading = true;
        Some(Show::Load)
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub fn finish_loading(&mut self) {
        self.loading = false;
    }

    pub fn set_message(&mut self, message: String) {
        self.message = Some(message);
    }

    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    pub fn render_target(&self, menu_open: bool) -> Option<&Target> {
        self.target().filter(|_| self.visible && !menu_open)
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    pub fn missing(&self) -> bool {
        self.missing
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

pub fn resolved_target(
    url: &str,
    states: &BTreeMap<String, LinkState>,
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
    let target = Target { path, heading };
    target.is_markdown().then_some(target)
}

#[cfg(any(unix, windows))]
pub fn missing_note_target(
    url: &str,
    states: &BTreeMap<String, LinkState>,
    identities: &[LinkIdentity],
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
    states: &Arc<BTreeMap<String, LinkState>>,
    identities: &[LinkIdentity],
) -> Arc<std::collections::BTreeSet<String>> {
    type Entry = (
        Arc<BTreeMap<String, LinkState>>,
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
        let states: Arc<BTreeMap<String, LinkState>> = Arc::new(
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
        let renewed: Arc<BTreeMap<String, LinkState>> = Arc::new((*states).clone());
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
                LinkState {
                    status,
                    reason: String::new(),
                    action_url: None,
                    target_revision: None,
                    file_bytes: None,
                },
            );
        }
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
