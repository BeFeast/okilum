//! The areas of a lifecycle vault and their topics, derived from one accepted
//! source publication. Topics join `state/<area>/<topic>` and
//! `log/<area>/<topic>`; the newest edit comes first.
use super::area_home;
use crate::{
    vault::warm::Snapshot,
    vault_conventions,
    vault_descriptor::{suffix, Layout},
    Vault,
};
use serde::{Deserialize, Serialize};
use std::{cmp::Reverse, collections::BTreeMap};

const HOME: &str = "@index.md";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Areas {
    pub areas: Vec<Area>,
    pub inbox: usize,
    /// The log root the topics were read from; empty in older saved areas.
    #[serde(default)]
    log: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Area {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub path: String,
    pub home: Option<String>,
    /// Entries in the Waiting section of the area's home note.
    pub waiting: usize,
    pub topics: Vec<Topic>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    pub name: String,
    pub home: Option<String>,
    /// The newest note other than the home note, which the vault's maintainer
    /// regenerates nightly and so says nothing about real activity.
    pub latest: Option<String>,
    /// Unix seconds of `latest`; zero without one.
    pub modified: u64,
}

impl Topic {
    pub fn target(&self) -> Option<&str> {
        self.home.as_deref().or(self.latest.as_deref())
    }
}

/// The area and topic a note belongs to by its place in the vault.
pub fn locate<'a>(layout: &'a Layout, path: &'a str) -> Option<(&'a str, Option<&'a str>)> {
    let (id, relative) = layout
        .domains
        .iter()
        .filter_map(|domain| Some((domain.id.as_str(), suffix(path, &domain.path)?)))
        .min_by_key(|(_, relative)| relative.len())
        .or_else(|| {
            let (id, relative) = suffix(path, &layout.roots.log)?.split_once('/')?;
            layout
                .domains
                .iter()
                .any(|domain| domain.id == id)
                .then_some((id, relative))
        })?;
    Some((id, relative.split_once('/').map(|(topic, _)| topic)))
}

impl Areas {
    /// Topics by name from the file inventory alone, for the first launch: it
    /// lists them before the sources that carry dates and counts are read.
    pub fn from_inventory(layout: &Layout, vault: &Vault) -> Self {
        Self::from_notes(
            layout,
            vault
                .entries
                .iter()
                .filter(|entry| entry.kind == crate::vault::EntryKind::Markdown)
                .map(|entry| (entry.path.as_str(), 0)),
            |_| None,
        )
    }

    /// Whether these are the areas `layout` declares: saved ones can be from
    /// before an area was added, renamed or removed, or the log root moved.
    pub fn matches(&self, layout: &Layout) -> bool {
        self.log == layout.roots.log
            && self
                .areas
                .iter()
                .map(|area| (&area.id, &area.name, &area.path))
                .eq(layout
                    .domains
                    .iter()
                    .map(|domain| (&domain.id, &domain.name, &domain.path)))
    }

    /// The areas `layout` names, before any topic is known.
    pub fn declared(layout: &Layout) -> Self {
        Self {
            areas: layout
                .domains
                .iter()
                .map(|domain| Area {
                    id: domain.id.clone(),
                    name: domain.name.clone(),
                    path: domain.path.clone(),
                    ..Area::default()
                })
                .collect(),
            inbox: 0,
            log: layout.roots.log.clone(),
        }
    }

    pub fn build(layout: &Layout, snapshot: &Snapshot) -> Self {
        Self::from_notes(
            layout,
            snapshot.source_paths().map(|path| {
                let modified = snapshot.source_revision(path).map_or(0, |stamp| {
                    (stamp.modified_nanoseconds() / 1_000_000_000) as u64
                });
                (path, modified)
            }),
            |path| snapshot.source(path),
        )
    }

    fn from_notes<'a>(
        layout: &Layout,
        notes: impl Iterator<Item = (&'a str, u64)>,
        source: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let mut result = Self::declared(layout);
        let mut topics = vec![BTreeMap::<String, Topic>::new(); result.areas.len()];
        for (path, modified) in notes {
            if suffix(path, &layout.roots.inbox).is_some() {
                result.inbox += 1;
                continue;
            }
            let Some((id, topic)) = locate(layout, path) else {
                continue;
            };
            let Some(index) = result.areas.iter().position(|area| area.id == id) else {
                continue;
            };
            let state = suffix(path, &layout.roots.log).is_none();
            let Some(topic) = topic else {
                if state && path.ends_with("/@index.md") {
                    result.areas[index].home = Some(path.to_owned());
                    result.areas[index].waiting =
                        source(path).map_or(0, |text| area_home::waiting_count(&text));
                }
                continue;
            };
            if vault_conventions::hidden(topic) {
                continue;
            }
            let entry = topics[index]
                .entry(topic.to_owned())
                .or_insert_with(|| Topic {
                    name: topic.to_owned(),
                    ..Topic::default()
                });
            if path.rsplit('/').next() == Some(HOME) {
                if state && path.ends_with(&format!("/{topic}/{HOME}")) {
                    entry.home = Some(path.to_owned());
                }
            } else if entry.latest.is_none() || modified > entry.modified {
                entry.modified = modified;
                entry.latest = Some(path.to_owned());
            }
        }
        for (area, topics) in result.areas.iter_mut().zip(topics) {
            area.topics = topics.into_values().collect();
            area.topics.sort_by_key(|topic| Reverse(topic.modified));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault_descriptor::LayoutState;

    fn layout() -> Layout {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/lifecycle-vault");
        let LayoutState::Managed(layout) = LayoutState::load(&root) else {
            panic!("the fixture declares a layout");
        };
        *layout
    }

    #[test]
    fn topics_join_state_and_log_with_the_newest_edit_first() {
        let home = "# Health\n\n<!-- okilum:home:start -->\n## Ждёт\n\n- one\n- two\n\n\
            ## Сегодня\n\n- not waiting\n\n## Ключевые знания\n\n-\n\n\
            ## Изменилось за 7 дней\n\n-\n<!-- okilum:home:end -->\n";
        let areas = Areas::from_notes(
            &layout(),
            [
                ("inbox/Capture.md", 9),
                ("state/health/@index.md", 9),
                ("state/health/sleep/@index.md", 90),
                ("state/health/sleep/plan.md", 10),
                ("log/health/sleep/decisions/late.md", 30),
                ("state/health/fitness/run.md", 20),
                ("log/health/visits/first.md", 40),
                ("state/health/.agents/tool.md", 50),
                ("log/unknown/topic/note.md", 60),
                ("knowledge/quiet-room.md", 70),
            ]
            .into_iter(),
            |path| (path == "state/health/@index.md").then(|| home.to_owned()),
        );
        assert_eq!(areas.inbox, 1);
        let health = areas.areas.iter().find(|area| area.id == "health").unwrap();
        assert_eq!(health.waiting, 2);
        assert_eq!(health.home.as_deref(), Some("state/health/@index.md"));
        let topics: Vec<_> = health
            .topics
            .iter()
            .map(|topic| (topic.name.as_str(), topic.modified, topic.target().unwrap()))
            .collect();
        assert_eq!(
            topics,
            [
                ("visits", 40, "log/health/visits/first.md"),
                // The nightly rewrite of the home note is not an edit.
                ("sleep", 30, "state/health/sleep/@index.md"),
                ("fitness", 20, "state/health/fitness/run.md"),
            ]
        );
        assert!(areas.areas.iter().any(|area| area.topics.is_empty()));

        let mut renamed = layout();
        assert!(areas.matches(&renamed));
        renamed.domains[0].name = "Code".into();
        assert!(!areas.matches(&renamed));
        let mut moved = layout();
        moved.domains[0].path = "state/elsewhere".into();
        assert!(!areas.matches(&moved));
    }

    #[test]
    fn saved_areas_do_not_match_a_changed_log_root() {
        let areas = Areas::from_notes(
            &layout(),
            [("log/health/visits/first.md", 40)].into_iter(),
            |_| None,
        );
        let mut saved = serde_json::to_value(&areas).unwrap();
        let restored: Areas = serde_json::from_value(saved.clone()).unwrap();
        assert!(restored.matches(&layout()));
        let mut moved = layout();
        moved.roots.log = "journal".into();
        assert!(!restored.matches(&moved));

        // Saved before the log root was recorded: readable, but not trusted.
        saved.as_object_mut().unwrap().remove("log");
        let older: Areas = serde_json::from_value(saved).unwrap();
        assert_eq!(older.areas, areas.areas);
        assert!(!older.matches(&layout()));
    }

    #[test]
    fn a_note_is_located_by_its_state_or_log_folder() {
        let layout = layout();
        for (path, expected) in [
            ("state/health/sleep/a/b.md", Some(("health", Some("sleep")))),
            ("log/health/sleep/a.md", Some(("health", Some("sleep")))),
            ("state/health/@index.md", Some(("health", None))),
            ("log/unknown/sleep/a.md", None),
            ("knowledge/quiet-room.md", None),
        ] {
            assert_eq!(locate(&layout, path), expected, "{path}");
        }
    }
}
