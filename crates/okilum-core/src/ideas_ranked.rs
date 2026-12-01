//! Gardener's read-only Ideas ranking snapshot.
use std::{collections::BTreeSet, path::Path};

use serde::Deserialize;

pub const SNAPSHOT_PATH: &str = "@views/out/ideas-ranked.json";

#[derive(Default)]
pub enum LoadOutcome {
    #[default]
    Absent,
    Invalid(String),
    Ready(Vec<Idea>),
}

#[derive(Clone, Debug, Deserialize)]
pub struct Idea {
    pub id: String,
    pub title: String,
    pub source_path: String,
    pub area: String,
    pub project: Option<String>,
    pub score: f64,
    pub score_parts: ScoreParts,
    pub evidence: Vec<String>,
    pub status: String,
    pub proposed_actions: Vec<Proposal>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScoreParts {
    pub fit: f64,
    pub market: f64,
    pub effort: f64,
    pub recurrence: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Proposal {
    pub kind: ActionKind,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionKind {
    MarketCouncil,
    DeepResearch,
    Issue,
}

impl ActionKind {
    pub(crate) const ALL: [Self; 3] = [Self::MarketCouncil, Self::DeepResearch, Self::Issue];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::MarketCouncil => "market-council",
            Self::DeepResearch => "deep-research",
            Self::Issue => "issue",
        }
    }
}

#[derive(Deserialize)]
struct Snapshot {
    version: u32,
    generated_at: String,
    items: Vec<Idea>,
}

pub fn load(root: &Path) -> LoadOutcome {
    match crate::now_feed::read_output(root, "ideas-ranked.json")
        .and_then(|bytes| bytes.as_deref().map(parse).transpose())
    {
        Ok(None) => LoadOutcome::Absent,
        Ok(Some(items)) => LoadOutcome::Ready(items),
        Err(error) => LoadOutcome::Invalid(error),
    }
}

pub fn snapshot_changed(changes: &crate::Changes) -> bool {
    changes
        .directories
        .iter()
        .chain(&changes.changed)
        .chain(&changes.removed)
        .any(|path| path == SNAPSHOT_PATH || path == "@views/out" || path == "@views")
}

fn parse(bytes: &[u8]) -> Result<Vec<Idea>, String> {
    let mut snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if snapshot.version != 1 {
        return Err(format!("Unsupported version {}", snapshot.version));
    }
    chrono::DateTime::parse_from_rfc3339(&snapshot.generated_at)
        .map_err(|_| "generated_at must be an RFC 3339 timestamp")?;

    let valid_path = crate::view::snapshot::valid_path;
    let mut ids = BTreeSet::new();
    for item in &snapshot.items {
        if item.id.trim().is_empty() || !ids.insert(&item.id) {
            return Err("Missing or duplicate idea ID".into());
        }
        if !valid_path(&item.source_path) || !item.evidence.iter().all(|path| valid_path(path)) {
            return Err("Invalid idea source or evidence path".into());
        }
        let mut proposals = BTreeSet::new();
        if item.proposed_actions.iter().any(|proposal| {
            let label = &proposal.label;
            label.trim().is_empty()
                || label
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
                || !proposals.insert(proposal)
        }) {
            return Err("Invalid or duplicate proposed action".into());
        }
    }
    snapshot.items.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(snapshot.items)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] =
        include_bytes!("../../../tests/fixtures/ideas-ranked/@views/out/ideas-ranked.json");

    #[test]
    fn ideas_ranked_parses_and_sorts_v1() {
        let items = parse(FIXTURE).unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["studio", "calendar"]
        );
        assert_eq!(items[0].score_parts.recurrence, 0.875);
        assert_eq!(items[0].proposed_actions[0].kind, ActionKind::DeepResearch);
        assert_eq!(items[0].project.as_deref(), Some("cedar"));
        assert_eq!(items[1].project, None);
    }

    #[test]
    fn ideas_ranked_rejects_invalid_unknown_and_unsafe_snapshots() {
        let vault = tempfile::tempdir().unwrap();
        assert!(matches!(load(vault.path()), LoadOutcome::Absent));
        let path = vault.path().join(SNAPSHOT_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{").unwrap();
        assert!(matches!(load(vault.path()), LoadOutcome::Invalid(_)));

        let mut json: serde_json::Value = serde_json::from_slice(FIXTURE).unwrap();
        json["version"] = 2.into();
        assert!(parse(&serde_json::to_vec(&json).unwrap())
            .unwrap_err()
            .contains("version"));
        json["version"] = 1.into();
        json["items"][0]["source_path"] = "../elsewhere.md".into();
        assert!(parse(&serde_json::to_vec(&json).unwrap())
            .unwrap_err()
            .contains("path"));
    }
}
