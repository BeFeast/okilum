//! Forgejo feedback intake as the Пульт shows it (#3996): a read-only view of
//! `feedback-intake-state/v1`, written only by Launch's feedback-intake
//! adapter. Okilum never writes this file, never fetches the issues itself
//! and never classifies them: what is here is what Launch decided.
//!
//! A missing file, a missing project or an empty item list are ordinary
//! states (nothing to show). Only a file that exists but cannot be read as
//! this schema is an error.
use std::{collections::BTreeMap, path::Path};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

/// Vault-relative path of the state file (agreed with Launch, #3993).
pub const STATE_PATH: &str = "state/dev/launch/ops/feedback-intake/state.json";
pub const SCHEMA: &str = "feedback-intake-state/v1";

/// Who reported the issue, as Launch determined it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    User,
    Developer,
    Conflict,
    #[default]
    Unknown,
}

impl Source {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("user") => Self::User,
            Some("developer") => Self::Developer,
            Some("conflict") => Self::Conflict,
            _ => Self::Unknown,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Developer => "developer",
            Self::Conflict => "conflict",
            Self::Unknown => "unknown",
        }
    }
}

/// What kind of feedback it is. Anything Launch has not settled, including
/// a value this build does not know, is shown as «разобрать».
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Bug,
    Feature,
    #[default]
    NeedsTriage,
}

impl Category {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("bug") => Self::Bug,
            Some("feature") => Self::Feature,
            _ => Self::NeedsTriage,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Feature => "feature",
            Self::NeedsTriage => "разобрать",
        }
    }
}

/// One Forgejo issue. `(instance, repo_id, number)` is its identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub instance: String,
    pub repo_id: u64,
    pub number: u64,
    pub issue_url: String,
    pub title: String,
    /// `true` unless Launch says `closed`.
    pub open: bool,
    pub source: Source,
    pub category: Category,
    pub reason: Option<String>,
    pub updated_at: String,
}

impl Item {
    pub fn key(&self) -> (&str, u64, u64) {
        (&self.instance, self.repo_id, self.number)
    }

    pub fn state_label(&self) -> &'static str {
        if self.open {
            "open"
        } else {
            "closed"
        }
    }

    /// The link is opened only when it is a web address.
    pub fn link(&self) -> Option<&str> {
        let url = self.issue_url.trim();
        (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub total: u64,
    pub bug: u64,
    pub feature: u64,
    pub needs_triage: u64,
}

impl Counts {
    fn of(items: &[Item]) -> Self {
        let mut counts = Self {
            total: items.len() as u64,
            ..Self::default()
        };
        for item in items {
            match item.category {
                Category::Bug => counts.bug += 1,
                Category::Feature => counts.feature += 1,
                Category::NeedsTriage => counts.needs_triage += 1,
            }
        }
        counts
    }
}

/// One project's intake: counts as Launch reported them (or derived from the
/// items when it did not), and the deduplicated items, open first, then the
/// most recently updated.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectFeedback {
    pub updated_at: Option<String>,
    pub counts: Counts,
    pub items: Vec<Item>,
}

impl ProjectFeedback {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.counts.total == 0
    }
}

#[derive(Deserialize)]
struct RawState {
    schema: String,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    projects: BTreeMap<String, RawProject>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawProject {
    counts: Option<RawCounts>,
    /// Read one by one: a malformed item is skipped, not the whole list.
    items: Vec<serde_json::Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawCounts {
    total: Option<u64>,
    bug: Option<u64>,
    feature: Option<u64>,
    needs_triage: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawItem {
    instance: Option<String>,
    repo_id: Option<u64>,
    number: Option<u64>,
    issue_url: Option<String>,
    title: Option<String>,
    state: Option<String>,
    source: Option<String>,
    category: Option<String>,
    reason: Option<String>,
    updated_at: Option<String>,
}

impl RawItem {
    /// An item without its identity cannot be deduplicated or linked: it is
    /// dropped rather than guessed.
    fn into_item(self) -> Option<Item> {
        let instance = self.instance.filter(|value| !value.trim().is_empty())?;
        Some(Item {
            instance,
            repo_id: self.repo_id?,
            number: self.number?,
            issue_url: self.issue_url.unwrap_or_default(),
            title: self
                .title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| format!("#{}", self.number.unwrap_or_default())),
            open: self.state.as_deref() != Some("closed"),
            source: Source::parse(self.source.as_deref()),
            category: Category::parse(self.category.as_deref()),
            reason: self.reason.filter(|reason| !reason.trim().is_empty()),
            updated_at: self.updated_at.unwrap_or_default(),
        })
    }
}

/// Parses the state file text for one project. `Ok(None)` when the project
/// is not in it.
pub fn parse(text: &str, slug: &str) -> Result<Option<ProjectFeedback>> {
    let mut state: RawState =
        serde_json::from_str(text).context("feedback intake state is not valid JSON")?;
    if state.schema != SCHEMA {
        bail!("unsupported feedback intake schema {:?}", state.schema);
    }
    let Some(project) = state.projects.remove(slug) else {
        return Ok(None);
    };
    // Strict identity: the latest `updated_at` of a duplicated issue wins;
    // on a tie the later entry in the file wins.
    let mut unique: BTreeMap<(String, u64, u64), Item> = BTreeMap::new();
    let items = project
        .items
        .into_iter()
        .filter_map(|value| serde_json::from_value::<RawItem>(value).ok())
        .filter_map(RawItem::into_item);
    for item in items {
        let key = (item.instance.clone(), item.repo_id, item.number);
        match unique.get(&key) {
            Some(existing) if existing.updated_at > item.updated_at => {}
            _ => {
                unique.insert(key, item);
            }
        }
    }
    let mut items: Vec<Item> = unique.into_values().collect();
    items.sort_by(|a, b| {
        b.open
            .cmp(&a.open)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.key().cmp(&b.key()))
    });
    let derived = Counts::of(&items);
    let counts = match project.counts {
        Some(raw) => Counts {
            total: raw.total.unwrap_or(derived.total),
            bug: raw.bug.unwrap_or(derived.bug),
            feature: raw.feature.unwrap_or(derived.feature),
            needs_triage: raw.needs_triage.unwrap_or(derived.needs_triage),
        },
        None => derived,
    };
    Ok(Some(ProjectFeedback {
        updated_at: state.updated_at,
        counts,
        items,
    }))
}

/// Reads `<vault_root>/STATE_PATH` for one project. A missing file is
/// `Ok(None)`; the file is only read, never created or changed.
pub fn read(vault_root: &Path, slug: &str) -> Result<Option<ProjectFeedback>> {
    let path = vault_root.join(STATE_PATH);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {STATE_PATH}"));
        }
    };
    parse(&text, slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = r#"{
      "schema": "feedback-intake-state/v1",
      "updated_at": "2026-12-17T11:18:00Z",
      "projects": {
        "ok-player": {
          "counts": {"total": 20, "bug": 10, "feature": 9, "needs_triage": 1},
          "items": [
            {"instance": "forge.example.org", "repo_id": 7, "number": 1, "issue_url": "https://forge.example.org/demo/player/issues/1",
             "title": "Crash on resume", "state": "open", "source": "user", "category": "bug", "reason": null, "updated_at": "2026-12-17T09:00:00Z"},
            {"instance": "forge.example.org", "repo_id": 7, "number": 2, "issue_url": "https://forge.example.org/demo/player/issues/2",
             "title": "Old title", "state": "open", "source": "developer", "category": "feature", "reason": null, "updated_at": "2026-12-17T08:00:00Z"},
            {"instance": "forge.example.org", "repo_id": 7, "number": 2, "issue_url": "https://forge.example.org/demo/player/issues/2",
             "title": "Dark theme", "state": "open", "source": "developer", "category": "feature", "reason": null, "updated_at": "2026-12-17T10:00:00Z"},
            {"instance": "forge.example.org", "repo_id": 7, "number": 2, "issue_url": "https://forge.example.org/demo/player/issues/2",
             "title": "Stale copy", "state": "open", "source": "user", "category": "bug", "reason": null, "updated_at": "2026-12-16T10:00:00Z"},
            {"instance": "mirror.example.org", "repo_id": 7, "number": 2, "issue_url": "https://mirror.example.org/demo/player/issues/2",
             "title": "Same number elsewhere", "state": "closed", "source": "conflict", "category": "needs_triage", "reason": "labels disagree", "updated_at": "2026-12-17T07:00:00Z"},
            {"instance": "forge.example.org", "repo_id": 8, "number": 2, "issue_url": "javascript:alert(1)",
             "title": "Same number, other repo", "state": "open", "source": "robot", "category": "question", "updated_at": "2026-12-17T06:00:00Z"},
            {"repo_id": 9, "number": 3, "title": "No instance"},
            {"instance": "forge.example.org", "repo_id": "nine", "number": 4, "title": "Malformed id"}
          ]
        },
        "other": {"items": [{"instance": "forge.example.org", "repo_id": 1, "number": 1, "category": "bug"}]}
      }
    }"#;

    #[test]
    fn parses_v1_and_dedups_by_instance_repo_and_number() {
        let feedback = parse(STATE, "ok-player").unwrap().unwrap();
        assert_eq!(feedback.updated_at.as_deref(), Some("2026-12-17T11:18:00Z"));
        let keys: Vec<_> = feedback.items.iter().map(Item::key).collect();
        // Open items first, newest first; the closed one last. The item
        // without an instance and the malformed one are dropped, not guessed.
        assert_eq!(
            keys,
            vec![
                ("forge.example.org", 7, 2),
                ("forge.example.org", 7, 1),
                ("forge.example.org", 8, 2),
                ("mirror.example.org", 7, 2),
            ]
        );
        let dark = &feedback.items[0];
        assert_eq!(dark.title, "Dark theme", "the latest updated_at wins");
        assert_eq!(dark.category, Category::Feature);
        assert_eq!(dark.source, Source::Developer);
        assert_eq!(
            dark.link(),
            Some("https://forge.example.org/demo/player/issues/2")
        );
        let unknown = &feedback.items[2];
        assert_eq!(unknown.source, Source::Unknown);
        assert_eq!(unknown.category, Category::NeedsTriage);
        assert_eq!(unknown.category.label(), "разобрать");
        assert_eq!(unknown.link(), None, "only web links are opened");
        let closed = &feedback.items[3];
        assert!(!closed.open);
        assert_eq!(closed.state_label(), "closed");
        assert_eq!(closed.source, Source::Conflict);
        assert_eq!(closed.reason.as_deref(), Some("labels disagree"));
        // Launch's counts are shown as reported.
        assert_eq!(
            feedback.counts,
            Counts {
                total: 20,
                bug: 10,
                feature: 9,
                needs_triage: 1
            }
        );
    }

    #[test]
    fn counts_fall_back_to_the_items() {
        let other = parse(STATE, "other").unwrap().unwrap();
        assert_eq!(
            other.counts,
            Counts {
                total: 1,
                bug: 1,
                feature: 0,
                needs_triage: 0
            }
        );
        // A partial counts object keeps what Launch said and fills the rest.
        let partial = r#"{"schema":"feedback-intake-state/v1","projects":{"p":{"counts":{"total":5},
          "items":[{"instance":"a.example.org","repo_id":1,"number":1,"category":"feature"}]}}}"#;
        let counts = parse(partial, "p").unwrap().unwrap().counts;
        assert_eq!((counts.total, counts.feature, counts.bug), (5, 1, 0));
    }

    #[test]
    fn missing_file_project_or_items_degrade_to_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path(), "ok-player").unwrap(), None);
        assert_eq!(parse(STATE, "absent").unwrap(), None);
        let empty = parse(
            r#"{"schema":"feedback-intake-state/v1","projects":{"p":{}}}"#,
            "p",
        )
        .unwrap()
        .unwrap();
        assert!(empty.is_empty());
        assert_eq!(empty.counts, Counts::default());
        let path = dir.path().join(STATE_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, STATE).unwrap();
        let read_back = read(dir.path(), "ok-player").unwrap().unwrap();
        assert_eq!(read_back.items.len(), 4);
        // Reading never writes next to the file.
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn invalid_files_are_errors_not_crashes() {
        assert!(parse("{not json", "p").is_err());
        assert!(parse(
            r#"{"schema":"feedback-intake-state/v2","projects":{}}"#,
            "p"
        )
        .is_err());
        assert!(parse(r#"{"projects":{}}"#, "p").is_err());
        assert!(parse(
            r#"{"schema":"feedback-intake-state/v1","projects":[]}"#,
            "p"
        )
        .is_err());
    }
}
