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
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Area {
    pub id: String,
    pub name: String,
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

    fn declared(layout: &Layout) -> Self {
        Self {
            areas: layout
                .domains
                .iter()
                .map(|domain| Area {
                    id: domain.id.clone(),
                    name: domain.name.clone(),
                    ..Area::default()
                })
                .collect(),
            inbox: 0,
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
