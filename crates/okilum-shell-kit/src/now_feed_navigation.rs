//! Keyboard navigation model for the unified Now feed (#3296, epic #3241).
use crate::reader_sidebar;
use crate::tree_typeahead::{find_label_match, printable_key_text, Typeahead};
use gpui::{FocusHandle, Keystroke, ScrollHandle};
use okilum_core::now_feed::{FeedOpen, PresentedGroup, PresentedItem, PresentedRow};
use std::time::Instant;

const HIDDEN_KEY: &str = "feed-waiting-hidden";

#[derive(Clone, PartialEq, Eq)]
pub enum RowId {
    Section(String),
    Item(String),
}

pub enum Entry<'a> {
    Heading(&'a PresentedGroup, bool),
    Fold(&'a str, usize, bool),
    Item(&'a PresentedItem, String, &'static str),
    Label(&'a str),
    Intention,
    Hidden {
        count: usize,
        expandable: bool,
        open: bool,
    },
}

pub struct Stop {
    pub id: RowId,
    pub label: String,
    action: Action,
    pub child_index: usize,
    pub field: Option<FocusHandle>,
}

enum Action {
    Section { open: bool, expanded_store: bool },
    Item { open: FeedOpen, parent: String },
}

#[derive(Default)]
pub struct Navigation {
    selection: Option<(RowId, usize)>,
    stops: Vec<Stop>,
    pub scroll: ScrollHandle,
    typeahead: Typeahead,
}

#[derive(Clone, Copy)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Tab,
}

/// Effect of handling a navigation key in [`Navigation::handle_key`].
pub enum KeyOutcome {
    /// No stops or unfocused tab: propagate the key event without notifying.
    Propagate,
    /// Tab on a selected row without a focus field: propagate the key event and notify.
    PropagateAndNotify,
    /// Selection changed (or key consumed with no side effect).
    Handled,
    /// Focus an inline input field belonging to the selected row.
    FocusField(FocusHandle),
    /// Activate the selected feed item.
    ActivateItem(FeedOpen),
    /// Toggle a collapsible or expandable feed section.
    ToggleSection { id: String, expanded_store: bool },
}

impl Navigation {
    pub fn reconcile(&mut self, stops: Vec<Stop>) {
        if let Some((id, previous)) = self.selection.take().filter(|_| !stops.is_empty()) {
            let index = stops
                .iter()
                .enumerate()
                .filter(|(_, stop)| stop.id == id)
                .min_by_key(|(index, _)| index.abs_diff(previous))
                .map_or_else(|| previous.min(stops.len() - 1), |(index, _)| index);
            if index != previous || stops[index].id != id {
                self.scroll.scroll_to_item(stops[index].child_index);
            }
            self.selection = Some((stops[index].id.clone(), index));
        }
        self.stops = stops;
    }

    pub fn is_selected(&self, child_index: usize) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|(_, index)| self.stops[*index].child_index == child_index)
    }

    pub fn select_first(&mut self) {
        if self.selection.is_none() && !self.stops.is_empty() {
            self.select(0, true);
        }
    }

    pub fn set_field(&mut self, child_index: usize, field: FocusHandle) {
        if let Some(index) = self.stop_index(child_index) {
            self.stops[index].field = Some(field);
        }
    }

    pub fn select_child(&mut self, child_index: usize) -> bool {
        self.typeahead.reset();
        if let Some(index) = self.stop_index(child_index) {
            self.select(index, false);
            true
        } else {
            false
        }
    }

    pub fn jump_to_key(&mut self, keystroke: &Keystroke, now: Instant) -> bool {
        let Some(text) = printable_key_text(keystroke) else {
            return false;
        };
        let Some((prefix, advance)) = self.typeahead.push(text, now) else {
            return false;
        };
        let labels: Vec<&str> = self.stops.iter().map(|stop| stop.label.as_str()).collect();
        let current = self.selection.as_ref().map(|(_, ix)| *ix);
        let Some(target) = find_label_match(&labels, current, prefix, advance) else {
            return false;
        };
        self.select(target, true);
        true
    }

    pub fn handle_key(&mut self, key: Key) -> KeyOutcome {
        self.typeahead.reset();
        let Some(last) = self.stops.len().checked_sub(1) else {
            return KeyOutcome::Propagate;
        };
        let Some((_, index)) = self.selection else {
            if !matches!(key, Key::Tab) {
                self.select(if matches!(key, Key::Up) { last } else { 0 }, true);
                return KeyOutcome::Handled;
            }
            return KeyOutcome::Propagate;
        };

        match (key, &self.stops[index].action) {
            (Key::Up, _) => {
                self.select(index.saturating_sub(1), true);
                KeyOutcome::Handled
            }
            (Key::Down, _) => {
                self.select((index + 1).min(last), true);
                KeyOutcome::Handled
            }
            (Key::Tab, _) => {
                if let Some(field) = self.stops[index].field.clone() {
                    KeyOutcome::FocusField(field)
                } else {
                    KeyOutcome::PropagateAndNotify
                }
            }
            (Key::Enter, Action::Item { open, .. }) => KeyOutcome::ActivateItem(open.clone()),
            (Key::Left, Action::Item { parent, .. }) => {
                let parent = parent.clone();
                let id = RowId::Section(parent.clone());
                if let Some(index) = self.stops.iter().position(|stop| stop.id == id) {
                    let Action::Section { expanded_store, .. } = self.stops[index].action else {
                        return KeyOutcome::Handled;
                    };
                    self.select(index, true);
                    if expanded_store {
                        return KeyOutcome::ToggleSection {
                            id: parent,
                            expanded_store: true,
                        };
                    }
                }
                KeyOutcome::Handled
            }
            (
                Key::Enter | Key::Left | Key::Right,
                Action::Section {
                    open,
                    expanded_store,
                },
            ) if matches!(key, Key::Enter) || (*open == matches!(key, Key::Left)) => {
                if let RowId::Section(id) = self.stops[index].id.clone() {
                    return KeyOutcome::ToggleSection {
                        id,
                        expanded_store: *expanded_store,
                    };
                }
                KeyOutcome::Handled
            }
            _ => KeyOutcome::Handled,
        }
    }

    fn stop_index(&self, child_index: usize) -> Option<usize> {
        self.stops
            .binary_search_by_key(&child_index, |stop| stop.child_index)
            .ok()
    }

    fn select(&mut self, index: usize, reveal: bool) {
        let stop = &self.stops[index];
        self.selection = Some((stop.id.clone(), index));
        if reveal {
            self.scroll.scroll_to_item(stop.child_index);
        }
    }
}

pub fn entries<'a>(
    groups: &'a [PresentedGroup],
    sidebar: &reader_sidebar::State,
) -> Vec<Entry<'a>> {
    let mut entries = Vec::new();
    for group in groups {
        let key = group_key(group);
        let open = !sidebar.now_collapsed.contains(&key);
        entries.push(Entry::Heading(group, open));
        if !open {
            continue;
        }
        if group.id == "available" {
            entries.push(Entry::Intention);
        }
        for section in &group.sections {
            entries.extend(section.title.map(Entry::Label));
            for row in &section.rows {
                match row {
                    PresentedRow::Item(item) => {
                        entries.push(Entry::Item(item, key.clone(), "now-feed-row"));
                    }
                    PresentedRow::Fold {
                        project,
                        count,
                        items,
                    } => {
                        let key = fold_key(project);
                        let open = sidebar.now_expanded.contains(&key);
                        entries.push(Entry::Fold(project, *count, open));
                        if open {
                            entries.extend(
                                items
                                    .iter()
                                    .map(|item| Entry::Item(item, key.clone(), "now-feed-row")),
                            );
                        }
                    }
                }
            }
        }
        if group.id == "waiting" && group.hidden_count > 0 {
            let expandable = !group.hidden.is_empty();
            let open = expandable && sidebar.now_expanded.contains(HIDDEN_KEY);
            if open {
                entries.extend(
                    group
                        .hidden
                        .iter()
                        .map(|item| Entry::Item(item, HIDDEN_KEY.to_owned(), "now-feed-hidden")),
                );
            }
            entries.push(Entry::Hidden {
                count: group.hidden_count,
                expandable,
                open,
            });
        }
    }
    entries
}

pub fn group_key(group: &PresentedGroup) -> String {
    format!("feed-{}", group.id)
}

fn fold_key(project: &str) -> String {
    format!("feed-fold-{project}")
}

impl Entry<'_> {
    pub fn id(&self) -> Option<RowId> {
        match self {
            Self::Heading(group, _) => Some(RowId::Section(group_key(group))),
            Self::Fold(project, ..) => Some(RowId::Section(fold_key(project))),
            Self::Item(item, ..) => Some(RowId::Item(item.id.clone())),
            Self::Hidden {
                expandable: true, ..
            } => Some(RowId::Section(HIDDEN_KEY.to_owned())),
            _ => None,
        }
    }

    pub fn stop(&self, child_index: usize) -> Option<Stop> {
        let id = self.id()?;
        let (label, action) = match self {
            Self::Heading(group, open) => (
                group.title.to_owned(),
                Action::Section {
                    open: *open,
                    expanded_store: false,
                },
            ),
            Self::Fold(project, _, open) => (
                (*project).to_owned(),
                Action::Section {
                    open: *open,
                    expanded_store: true,
                },
            ),
            Self::Hidden { open, count, .. } => (
                if *open {
                    "Show less".to_owned()
                } else {
                    format!("+{count} more")
                },
                Action::Section {
                    open: *open,
                    expanded_store: true,
                },
            ),
            Self::Item(item, parent, _) => (
                item.title.clone(),
                Action::Item {
                    open: item.open.clone(),
                    parent: parent.clone(),
                },
            ),
            Self::Label(_) | Self::Intention => return None,
        };
        Some(Stop {
            id,
            label,
            action,
            child_index,
            field: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;
    use std::time::Duration;

    fn stop(id: &str, label: &str, child_index: usize) -> Stop {
        Stop {
            id: RowId::Item(id.to_owned()),
            label: label.to_owned(),
            action: Action::Item {
                open: FeedOpen::Note(format!("{id}.md")),
                parent: "feed-urgent".to_owned(),
            },
            child_index,
            field: None,
        }
    }

    #[test]
    fn jump_to_key_cycles_builds_prefix_and_resets_on_arrows() {
        let mut nav = Navigation::default();
        nav.reconcile(vec![
            stop("a", "Alpha task", 0),
            stop("b1", "Beta release", 1),
            stop("b2", "Bravo review", 2),
            stop("ru", "Заметки", 3),
        ]);
        nav.select_first();
        assert!(nav.is_selected(0));

        let t0 = Instant::now();
        let b = Keystroke {
            modifiers: Modifiers::none(),
            key: "b".into(),
            key_char: Some("b".into()),
        };
        assert!(nav.jump_to_key(&b, t0));
        assert!(nav.is_selected(1));

        // Repeat 'b' -> Bravo
        assert!(nav.jump_to_key(&b, t0 + Duration::from_millis(200)));
        assert!(nav.is_selected(2));

        // Cyrillic via key_char
        let ru = Keystroke {
            modifiers: Modifiers::none(),
            key: "p".into(),
            key_char: Some("з".into()),
        };
        assert!(nav.jump_to_key(&ru, t0 + Duration::from_secs(2)));
        assert!(nav.is_selected(3));

        // Arrow resets typeahead and moves normally
        let _ = nav.handle_key(Key::Up);
        assert!(nav.is_selected(2));
    }
}
