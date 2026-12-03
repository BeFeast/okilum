use super::*;

const HIDDEN_KEY: &str = "feed-waiting-hidden";

#[derive(Clone, PartialEq, Eq)]
pub(super) enum RowId {
    Section(String),
    Item(String),
}

pub(super) enum Entry<'a> {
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

pub(super) struct Stop {
    id: RowId,
    action: Action,
    child_index: usize,
    pub(super) field: Option<FocusHandle>,
}

enum Action {
    Section { open: bool, expanded_store: bool },
    Item { open: FeedOpen, parent: String },
}

#[derive(Default)]
pub(super) struct Navigation {
    selection: Option<(RowId, usize)>,
    stops: Vec<Stop>,
    pub(super) scroll: ScrollHandle,
}

impl Navigation {
    pub(super) fn reconcile(&mut self, stops: Vec<Stop>) {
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

    pub(super) fn is_selected(&self, child_index: usize) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|(_, index)| self.stops[*index].child_index == child_index)
    }

    pub(super) fn select_first(&mut self) {
        if self.selection.is_none() && !self.stops.is_empty() {
            self.select(0, true);
        }
    }

    pub(super) fn set_field(&mut self, child_index: usize, field: FocusHandle) {
        if let Some(index) = self.stop_index(child_index) {
            self.stops[index].field = Some(field);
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

pub(super) fn entries<'a>(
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

pub(super) fn group_key(group: &PresentedGroup) -> String {
    format!("feed-{}", group.id)
}

fn fold_key(project: &str) -> String {
    format!("feed-fold-{project}")
}

impl Entry<'_> {
    pub(super) fn id(&self) -> Option<RowId> {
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

    pub(super) fn stop(&self, child_index: usize) -> Option<Stop> {
        let id = self.id()?;
        let action = match self {
            Self::Heading(_, open) => Action::Section {
                open: *open,
                expanded_store: false,
            },
            Self::Fold(_, _, open) | Self::Hidden { open, .. } => Action::Section {
                open: *open,
                expanded_store: true,
            },
            Self::Item(item, parent, _) => Action::Item {
                open: item.open.clone(),
                parent: parent.clone(),
            },
            Self::Label(_) | Self::Intention => return None,
        };
        Some(Stop {
            id,
            action,
            child_index,
            field: None,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Tab,
}

impl Reader {
    pub(super) fn select_feed_row(
        &mut self,
        child_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let nav = &mut self.now_feed.navigation;
        if let Some(index) = nav.stop_index(child_index) {
            nav.select(index, false);
            self.now_feed_focus.focus(window, cx);
            cx.notify();
        }
    }

    pub(super) fn feed_key(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        if !self.now_feed_focus.is_focused(window) {
            cx.propagate();
            return;
        }
        let nav = &mut self.now_feed.navigation;
        let Some(last) = nav.stops.len().checked_sub(1) else {
            cx.propagate();
            return;
        };
        let Some((_, index)) = nav.selection else {
            if !matches!(key, Key::Tab) {
                nav.select(if matches!(key, Key::Up) { last } else { 0 }, true);
                cx.notify();
            } else {
                cx.propagate();
            }
            return;
        };

        match (key, &nav.stops[index].action) {
            (Key::Up, _) => nav.select(index.saturating_sub(1), true),
            (Key::Down, _) => nav.select((index + 1).min(last), true),
            (Key::Tab, _) => {
                if let Some(field) = &nav.stops[index].field {
                    field.focus(window, cx);
                } else {
                    cx.propagate();
                }
            }
            (Key::Enter, Action::Item { open, .. }) => {
                let open = open.clone();
                self.activate_feed_item(&open, window, cx);
            }
            (Key::Left, Action::Item { parent, .. }) => {
                let parent = parent.clone();
                let id = RowId::Section(parent.clone());
                if let Some(index) = nav.stops.iter().position(|stop| stop.id == id) {
                    let Action::Section { expanded_store, .. } = nav.stops[index].action else {
                        return;
                    };
                    nav.select(index, true);
                    if expanded_store {
                        self.toggle_now_section(&parent, true, cx);
                    }
                }
            }
            (
                Key::Enter | Key::Left | Key::Right,
                Action::Section {
                    open,
                    expanded_store,
                },
            ) if matches!(key, Key::Enter) || (*open == matches!(key, Key::Left)) => {
                if let RowId::Section(id) = nav.stops[index].id.clone() {
                    let expanded_store = *expanded_store;
                    self.toggle_now_section(&id, expanded_store, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }
}
