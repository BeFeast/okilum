//! Snapshot and presentation state for the unified Now feed.
use chrono::{DateTime, TimeZone};
use okilum_core::{
    now_actions::Targets,
    now_feed::{
        self, LiveProblem, LiveQuestion, LoadOutcome, LoadedSnapshot, NowFeed, PresentedFeed,
        PresentedGroup, PresentedItem, PresentedRow, SnapshotFreshness,
    },
};
use okilum_t3::projects::waiting::Source;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

const HIDDEN_KEY: &str = "feed-waiting-hidden";

#[derive(Default)]
pub struct State {
    root: PathBuf,
    generation: u64,
    inflight: bool,
    snapshot: Option<LoadOutcome>,
    areas: BTreeMap<String, String>,
    role_names: BTreeMap<String, String>,
    freshness: Option<SnapshotFreshness>,
    pub warnings_open: bool,
    pub targets: Targets,
    pub actions: Actions,
}

#[derive(Default)]
pub struct Actions {
    pub area: Option<String>,
    pub pending_notes: BTreeSet<String>,
    pub pending_requests: BTreeSet<(Source, String)>,
    pub answered: BTreeSet<String>,
    /// Feed item ids whose reply a manager accepted (#3492). Kept across
    /// snapshots for the session: the manager, not the generator, retires them.
    pub sent: BTreeSet<String>,
    pub pending_manager: BTreeSet<String>,
    pub intentions: Vec<(String, String, String)>,
}

impl State {
    pub fn is_for(&self, root: &Path) -> bool {
        self.root == root
    }

    pub fn covers(&self, root: &Path) -> bool {
        self.is_for(root) && (self.inflight || self.snapshot.is_some())
    }

    pub fn inflight(&self) -> bool {
        self.inflight
    }

    pub fn begin(&mut self, root: &Path) -> u64 {
        let generation = self.generation.wrapping_add(1);
        if !self.is_for(root) {
            *self = Self {
                root: root.to_owned(),
                ..Self::default()
            };
        }
        self.inflight = true;
        self.generation = generation;
        generation
    }

    pub fn accept<Tz: TimeZone>(
        &mut self,
        root: &Path,
        generation: u64,
        loaded: LoadedSnapshot,
        targets: Targets,
        now: DateTime<Tz>,
    ) -> bool
    where
        Tz::Offset: std::fmt::Display,
    {
        if !self.is_for(root) || self.generation != generation {
            return false;
        }
        self.inflight = false;
        self.areas = loaded.areas;
        self.role_names = loaded.role_names;
        self.targets = targets;
        if !matches!((&self.snapshot, &loaded.outcome),
            (Some(LoadOutcome::Ready(old)), LoadOutcome::Ready(new)) if old == new)
        {
            self.actions.answered.clear();
            self.actions.intentions.clear();
        }
        if !matches!(&loaded.outcome, LoadOutcome::Ready(feed) if !feed.warnings.is_empty()) {
            self.warnings_open = false;
        }
        self.snapshot = Some(loaded.outcome);
        self.freshness = self
            .feed()
            .map(|feed| now_feed::snapshot_freshness(&feed.generated_at, now));
        true
    }

    fn feed(&self) -> Option<&NowFeed> {
        match &self.snapshot {
            Some(LoadOutcome::Ready(feed)) => Some(feed),
            _ => None,
        }
    }

    pub fn is_ready(&self, root: &Path) -> bool {
        self.is_for(root) && self.feed().is_some()
    }

    pub fn warning(&self, root: &Path) -> Option<&str> {
        match &self.snapshot {
            Some(LoadOutcome::Invalid(error)) if self.is_for(root) => Some(error),
            _ => None,
        }
    }

    pub fn area_label(&self, area: &str) -> String {
        now_feed::area_label(area, &self.areas)
    }

    pub fn freshness(&self) -> Option<&SnapshotFreshness> {
        self.freshness.as_ref()
    }

    pub fn refresh_freshness<Tz: TimeZone>(&mut self, now: DateTime<Tz>) -> bool
    where
        Tz::Offset: std::fmt::Display,
    {
        let Some(feed) = self.feed() else {
            return false;
        };
        let next = Some(now_feed::snapshot_freshness(&feed.generated_at, now));
        if self.freshness == next {
            return false;
        }
        self.freshness = next;
        true
    }

    pub fn present(
        &self,
        live: impl FnOnce() -> (Vec<LiveQuestion>, Vec<LiveProblem>),
    ) -> Option<PresentedFeed> {
        let feed = self
            .feed()?
            .without_answered_cases(&self.actions.answered, &self.actions.sent);
        let (questions, problems) = live();
        Some(now_feed::build_feed(
            &feed,
            &questions,
            &problems,
            &self.areas,
            &self.role_names,
        ))
    }
}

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

pub fn entries<'a>(
    groups: &'a [PresentedGroup],
    collapsed: &BTreeSet<String>,
    expanded: &BTreeSet<String>,
) -> Vec<Entry<'a>> {
    let mut entries = Vec::new();
    for group in groups {
        let key = group_key(group);
        let open = !collapsed.contains(&key);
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
                        let open = expanded.contains(&key);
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
            let open = expandable && expanded.contains(HIDDEN_KEY);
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
}

#[cfg(test)]
mod tests;
