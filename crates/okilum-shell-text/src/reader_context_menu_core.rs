//! Read-mode press tracking and link target resolution extracted from `reader_context_menu.rs` (epic #3241).
use gpui::{Pixels, Point, SharedString};
use okilum_core::deep_link::Position;
use okilum_core::document_links::prepared::LinkStatus;

use crate::prepared_links;
use okilum_core::render::WIKI_SCHEME;

fn split_open_url(rest: &str) -> (String, Option<String>) {
    match rest.split_once('#') {
        Some((rel, heading)) => (
            okilum_core::document_links::decode(rel),
            Some(okilum_core::document_links::decode(heading)),
        ),
        None => (okilum_core::document_links::decode(rest), None),
    }
}

/// What a right press in the Reader landed on.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadPress {
    pub position: Point<Pixels>,
    pub generation: u64,
    pub target: PressTarget,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PressTarget {
    /// The code of a fenced or indented block, as its Copy button copies it.
    Code(SharedString),
    Link {
        url: SharedString,
        text: SharedString,
    },
    /// Displayed text outside a link, the press offset in it (#724), and the
    /// inline segment identity/offset for lazy source resolution (#3930).
    Text {
        text: SharedString,
        offset: usize,
        segment: usize,
        segment_offset: usize,
    },
}

impl ReadPress {
    pub fn new(position: Point<Pixels>, generation: u64, target: PressTarget) -> Self {
        Self {
            position,
            generation,
            target,
        }
    }

    pub fn code_at(&self, position: Point<Pixels>, generation: u64) -> Option<SharedString> {
        if self.position != position || self.generation != generation {
            return None;
        }
        match &self.target {
            PressTarget::Code(code) => Some(code.clone()),
            PressTarget::Link { .. } | PressTarget::Text { .. } => None,
        }
    }

    pub fn text_at(
        &self,
        position: Point<Pixels>,
        generation: u64,
    ) -> Option<(SharedString, usize)> {
        if self.position != position || self.generation != generation {
            return None;
        }
        match &self.target {
            PressTarget::Text { text, offset, .. } => Some((text.clone(), *offset)),
            _ => None,
        }
    }

    pub fn text_segment_at(
        &self,
        position: Point<Pixels>,
        generation: u64,
    ) -> Option<(usize, usize)> {
        if self.position != position || self.generation != generation {
            return None;
        }
        match &self.target {
            PressTarget::Text {
                segment,
                segment_offset,
                ..
            } => Some((*segment, *segment_offset)),
            _ => None,
        }
    }

    pub fn link_text(&self, url: &str, generation: u64) -> Option<SharedString> {
        if self.generation != generation {
            return None;
        }
        match &self.target {
            PressTarget::Link { url: pressed, text } if pressed.as_ref() == url => {
                Some(text.clone())
            }
            _ => None,
        }
    }
}

/// Where «Copy link address» points.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkTarget {
    /// A web address, copied as written.
    Web(String),
    /// A document of this window; `reader_files::copy_link` writes it.
    Document { rel: String, position: Position },
}

pub fn resolve_link_address(
    prepared: Option<&okilum_core::document_links::prepared::LinkState>,
    current_rel: &str,
    url: &str,
) -> Option<LinkTarget> {
    if prepared
        .is_some_and(|state| !matches!(state.status, LinkStatus::Resolved | LinkStatus::External))
    {
        return None;
    }
    let action = prepared
        .and_then(|state| state.action_url.as_deref())
        .unwrap_or(url);
    link_address(current_rel, action)
}

/// Resolve a link's action URL into a [`LinkTarget`].
pub fn link_address(current: &str, action: &str) -> Option<LinkTarget> {
    if let Some(rest) = action.strip_prefix(WIKI_SCHEME) {
        let (rel, fragment) = split_open_url(rest);
        let rel = if rel.is_empty() {
            current.to_owned()
        } else {
            rel
        };
        if rel.is_empty() {
            return None;
        }
        let position = match fragment {
            Some(fragment) => match fragment.strip_prefix('^') {
                Some(block) => Position {
                    block: Some(block.to_owned()),
                    ..Default::default()
                },
                None => Position {
                    heading: Some(fragment),
                    ..Default::default()
                },
            },
            None => Position::default(),
        };
        return Some(LinkTarget::Document { rel, position });
    }
    if let Some(rest) = action.strip_prefix("okilum://attachment/") {
        let rel = okilum_core::document_links::decode(rest);
        return Some(LinkTarget::Document {
            rel,
            position: Position::default(),
        });
    }
    if action.starts_with("okilum://") {
        return None;
    }
    prepared_links::external_tooltip(action).map(|_| LinkTarget::Web(action.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_addresses_are_full_not_as_written() {
        let note = |rel: &str, position: Position| LinkTarget::Document {
            rel: rel.into(),
            position,
        };
        assert_eq!(
            link_address("a/b.md", "https://example.com/x?y=1#z"),
            Some(LinkTarget::Web("https://example.com/x?y=1#z".into()))
        );
        assert_eq!(
            link_address("a/b.md", "okilum://open/notes/other.md").unwrap(),
            note("notes/other.md", Position::default())
        );
        // `[[#Plan]]` and `[text](#plan)`: this note at the heading.
        let heading = note(
            "a/b.md",
            Position {
                heading: Some("Plan".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            link_address("a/b.md", "okilum://open/#Plan").unwrap(),
            heading
        );
        assert_eq!(
            link_address("a/b.md", "okilum://open/x.md#%5Eabc").unwrap(),
            note(
                "x.md",
                Position {
                    block: Some("abc".into()),
                    ..Default::default()
                }
            )
        );
        assert_eq!(
            link_address("a/b.md", "okilum://attachment/files/r%201.pdf").unwrap(),
            note("files/r 1.pdf", Position::default())
        );
        // Positive control above; links that do not name one place copy nothing.
        for unresolved in [
            "okilum://unresolved/nowhere",
            "okilum://ambiguous/twice",
            "okilum://missing-file/gone.png",
        ] {
            assert_eq!(link_address("a/b.md", unresolved), None, "{unresolved}");
        }
    }
}
