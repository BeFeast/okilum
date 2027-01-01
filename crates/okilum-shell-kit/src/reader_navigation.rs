//! Document navigation state and decisions shared by Reader surfaces.

use crate::reader_ui_state::{valid_note, Position, Visit};
use okilum_core::{document_links, excalidraw};
use std::{collections::HashMap, path::Path};

/// Back/Forward visits and the last reading place per root and path.
#[derive(Default)]
pub struct History {
    paths: Vec<String>,
    positions: Vec<Position>,
    index: usize,
    places: HashMap<std::path::PathBuf, HashMap<String, Position>>,
}

impl History {
    pub fn paths(&self) -> &[String] {
        &self.paths
    }

    /// Renames rewrite paths in place, preserving the visits and their positions.
    pub fn paths_mut(&mut self) -> &mut [String] {
        &mut self.paths
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn position(&self, index: usize) -> Option<Position> {
        self.positions.get(index).copied()
    }

    pub fn target(&self, delta: isize) -> Option<(usize, &str)> {
        let index = self.index.checked_add_signed(delta)?;
        Some((index, self.paths.get(index)?))
    }

    pub fn save_position(&mut self, position: Position) {
        if let Some(saved) = self.positions.get_mut(self.index) {
            *saved = position;
        }
    }

    pub fn remember_place(&mut self, root: &Path, path: &str, position: Position) {
        self.places
            .entry(root.to_owned())
            .or_default()
            .insert(path.to_owned(), position);
    }

    pub fn place(&self, root: &Path, path: &str) -> Option<Position> {
        self.places.get(root)?.get(path).copied()
    }

    pub fn record_departure(
        &mut self,
        root: &Path,
        path: &str,
        position: Position,
        history_index: Option<usize>,
    ) {
        // A root publication clears visits before replacing the old document.
        // Keep that old viewport out of the new root's remembered places.
        if self.current() == Some(path) {
            self.remember_place(root, path, position);
        }
        if history_index.is_none() {
            self.save_position(position);
        }
    }

    fn current(&self) -> Option<&str> {
        self.paths.get(self.index).map(String::as_str)
    }

    /// A fresh visit after Back discards Forward. Explicit headings make a
    /// separate visit even if they are in the current note.
    pub fn record_visit(&mut self, path: &str, explicit_heading: bool) {
        if explicit_heading || self.current() != Some(path) {
            self.paths.truncate(self.index + 1);
            self.positions.truncate(self.index + 1);
            self.paths.push(path.to_owned());
            self.positions.push(Position::default());
            self.index = self.paths.len() - 1;
        }
    }

    // Call only once a Back/Forward destination is actually shown.
    pub fn select(&mut self, index: usize) {
        self.index = index;
    }

    /// A root change resets Back/Forward but retains places for later returns.
    pub fn clear_visits(&mut self) {
        self.paths.clear();
        self.positions.clear();
        self.index = 0;
    }

    pub fn visits(&self, current_position: Position) -> Vec<Visit> {
        self.paths
            .iter()
            .enumerate()
            .map(|(index, note)| Visit {
                note: note.clone(),
                position: if index == self.index {
                    current_position
                } else {
                    self.positions[index]
                },
            })
            .collect()
    }

    pub fn restore_visits(&mut self, visits: &[Visit], index: usize, current: &str) {
        if visits.get(index).is_some_and(|visit| visit.note == current)
            && visits.iter().all(|visit| valid_note(&visit.note))
        {
            self.paths = visits.iter().map(|visit| visit.note.clone()).collect();
            self.positions = visits.iter().map(|visit| visit.position).collect();
            self.index = index;
        }
    }
}

/// A pending scroll destination and the generation used by its poll and flash.
#[derive(Default)]
pub struct PendingLanding {
    generation: u64,
    position: Option<Position>,
}

impl PendingLanding {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn position(&self) -> Option<Position> {
        self.position
    }

    pub fn set(&mut self, position: Position) {
        self.position = Some(position);
    }

    pub fn matches(&self, generation: u64) -> bool {
        self.generation == generation && self.position.is_some()
    }

    pub fn finish(&mut self) -> Option<Position> {
        self.position.take()
    }

    pub fn cancel(&mut self) {
        self.finish();
        self.generation = self.generation.wrapping_add(1);
    }
}

pub fn opens_as_note(path: &str) -> bool {
    !excalidraw::is_drawing(path) && path.to_lowercase().ends_with(".md")
}

pub fn heading_block(source: &str, target: &str, html: bool) -> Result<usize, &'static str> {
    if html {
        Err("Heading navigation is unavailable in HTML mode.")
    } else {
        document_links::heading(source, target).map(|heading| heading.block)
    }
}

/// Select the next visible Markdown note, clamping at the tree's ends.
pub fn adjacent_note<'a>(
    paths: impl Iterator<Item = &'a str>,
    current: &str,
    delta: isize,
) -> Option<&'a str> {
    let paths: Vec<_> = paths.collect();
    let last = paths.len().checked_sub(1)?;
    let current = paths.iter().position(|&path| path == current);
    let next = match current {
        Some(index) => index.saturating_add_signed(delta).min(last),
        None if delta < 0 => last,
        None => 0,
    };
    (current != Some(next)).then(|| paths[next])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(item: usize) -> Position {
        Position {
            item,
            ..Position::default()
        }
    }

    #[test]
    fn back_keeps_forward_until_a_new_visit_is_recorded() {
        let mut history = History::default();
        assert_eq!(history.target(1), None);
        history.record_visit("a.md", false);
        history.save_position(at(2));
        history.record_visit("b.md", false);
        history.save_position(at(3));

        assert_eq!(history.target(-1), Some((0, "a.md")));
        assert_eq!(history.index(), 1);
        history.select(0);
        assert_eq!(history.target(-1), None);
        assert_eq!(history.target(isize::MAX), None);
        assert_eq!(history.position(0), Some(at(2)));
        history.record_visit("a.md", false);
        assert_eq!(history.target(1), Some((1, "b.md")));
        history.record_visit("a.md", true);
        assert_eq!(history.paths(), &["a.md", "a.md"]);
        assert_eq!(history.position(1), Some(Position::default()));
        assert_eq!(history.target(1), None);
    }

    #[test]
    fn departure_saves_places_by_root_and_preserves_history_move_positions() {
        let mut history = History::default();
        let first = Path::new("first");
        let second = Path::new("second");
        history.record_visit("a.md", false);
        history.record_departure(first, "a.md", at(2), None);
        history.record_departure(first, "a.md", at(3), Some(0));
        assert_eq!(history.place(first, "a.md"), Some(at(3)));
        assert_eq!(history.position(0), Some(at(2)));

        history.clear_visits();
        history.record_departure(second, "a.md", at(4), None);
        assert_eq!(history.place(second, "a.md"), None);
        assert_eq!(history.place(first, "a.md"), Some(at(3)));
    }

    #[test]
    fn saved_visits_restore_only_for_the_current_note_with_valid_paths() {
        let mut history = History::default();
        history.record_visit("a.md", false);
        history.save_position(at(2));
        history.record_visit("b.md", false);
        let visits = history.visits(at(5));

        let mut restored = History::default();
        restored.restore_visits(&visits, 1, "other.md");
        assert!(restored.paths().is_empty());
        let mut invalid = visits.clone();
        invalid[0].note = "../a.md".into();
        restored.restore_visits(&invalid, 1, "b.md");
        assert!(restored.paths().is_empty());
        restored.restore_visits(&visits, 1, "b.md");
        assert_eq!(restored.index(), 1);
        assert_eq!(restored.position(0), Some(at(2)));
        assert_eq!(restored.position(1), Some(at(5)));
    }

    #[test]
    fn completing_a_landing_keeps_its_flash_generation_and_cancel_invalidates_it() {
        let mut landing = PendingLanding::default();
        landing.set(at(2));
        let first = landing.generation();
        assert!(landing.matches(first));
        assert_eq!(landing.finish(), Some(at(2)));
        assert_eq!(landing.generation(), first);
        assert!(!landing.matches(first));

        landing.cancel();
        landing.set(at(3));
        assert!(!landing.matches(first));
        assert!(landing.matches(landing.generation()));
        assert_eq!(landing.position(), Some(at(3)));
    }

    #[test]
    fn tree_navigation_clamps_and_starts_at_the_directional_end_when_unlisted() {
        let notes = ["a.md", "b.md", "c.md"];
        let adjacent = |current, delta| adjacent_note(notes.into_iter(), current, delta);
        assert_eq!(adjacent("a.md", -1), None);
        assert_eq!(adjacent("c.md", isize::MAX), None);
        assert_eq!(adjacent("b.md", 1), Some("c.md"));
        assert_eq!(adjacent("missing.md", -1), Some("c.md"));
        assert_eq!(adjacent("missing.md", 1), Some("a.md"));
        assert_eq!(adjacent_note(std::iter::empty(), "a.md", 1), None);
    }

    #[test]
    fn note_routes_and_heading_blocks_match_reader_modes() {
        assert!(opens_as_note("A.MD"));
        assert!(!opens_as_note("a.excalidraw.md"));
        assert!(!opens_as_note("a.pdf"));

        let source = "Intro\n\n# Target\n";
        assert_eq!(heading_block(source, "Target", false), Ok(1));
        assert!(heading_block(source, "Missing", false).is_err());
        assert!(heading_block(source, "Target", true).is_err());
    }
}
