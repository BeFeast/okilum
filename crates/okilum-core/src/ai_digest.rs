//! AI digest view (#3354).
//!
//! The vault gardener owns the chronicle. Okilum only reads
//! `@views/out/digests.json` (v2) and presents it as a generated, read-only
//! Markdown document at [`VIEW_PATH`]: this week's live items first, then
//! the final weeklies and the monthlies by period. Nothing here writes.
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::Deserialize;

use crate::now_feed::{FeedGroup, FeedItem, NowFeed};

pub const INDEX_PATH: &str = "@views/out/digests.json";
/// The generated document. A vault file at this path replaces it.
pub const VIEW_PATH: &str = "@views/ai-digest.md";
pub const MAX_BYTES: usize = 4 * 1024 * 1024;
const FEED_ITEM_ID: &str = "okilum-ai-digest";

#[derive(Clone, Debug, PartialEq)]
pub enum LoadOutcome {
    Absent,
    Ready(Digests),
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Digests {
    pub version: u32,
    pub generated_at: String,
    #[serde(default)]
    pub current: Option<Current>,
    #[serde(default)]
    pub items: Vec<Digest>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Current {
    #[serde(default)]
    pub period: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub items: Vec<CurrentItem>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct CurrentItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub line: String,
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub practice_path: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Digest {
    #[serde(default)]
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub period: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub generated_at: Option<String>,
    #[serde(default)]
    pub sources_count: Option<u64>,
    #[serde(default)]
    pub practice_updates: Option<serde_json::Value>,
}

impl CurrentItem {
    fn time(&self) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        [self.at.as_deref(), self.published_at.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
    }
}

pub fn load(vault_root: &Path) -> LoadOutcome {
    match read(vault_root) {
        Ok(Some(bytes)) => parse(&bytes),
        Ok(None) => LoadOutcome::Absent,
        Err(reason) => LoadOutcome::Invalid(reason),
    }
}

pub fn parse(bytes: &[u8]) -> LoadOutcome {
    #[derive(Deserialize)]
    struct Version {
        version: serde_json::Value,
    }
    let version = match serde_json::from_slice::<Version>(bytes) {
        Ok(Version { version }) => version,
        Err(error) => return LoadOutcome::Invalid(one_line(&error)),
    };
    if version.as_u64() != Some(2) {
        return LoadOutcome::Invalid(format!("unsupported digest index version {version}"));
    }
    match serde_json::from_slice::<Digests>(bytes) {
        Ok(digests) => LoadOutcome::Ready(digests),
        Err(error) => LoadOutcome::Invalid(one_line(&error)),
    }
}

fn read(vault_root: &Path) -> Result<Option<Vec<u8>>, String> {
    for (dir, label) in [("@views", "@views"), ("@views/out", "@views/out")] {
        match std::fs::symlink_metadata(vault_root.join(dir)) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(format!("symlink: {label}")),
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(format!("{label} is not a directory")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(one_line(&error)),
        }
    }
    let file = vault_root.join(INDEX_PATH);
    let meta = match std::fs::symlink_metadata(&file) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(one_line(&error)),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("symlink: {INDEX_PATH}"));
    }
    if !meta.is_file() {
        return Err("digests.json is not a file".into());
    }
    let mut bytes = Vec::new();
    File::open(&file)
        .and_then(|handle| handle.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| one_line(&error))?;
    if bytes.len() > MAX_BYTES {
        return Err("digests.json exceeds 4 MiB".into());
    }
    Ok(Some(bytes))
}

/// The generated view source, or `None` when the vault has its own note there.
pub fn view_source(vault_root: &Path) -> Option<String> {
    if std::fs::symlink_metadata(vault_root.join(VIEW_PATH)).is_ok() {
        return None;
    }
    Some(markdown(
        &load(vault_root),
        chrono::Local::now().fixed_offset().offset(),
    ))
}

/// A coalesced watch batch that can change the digest index.
pub fn index_changed(changes: &crate::watch::Changes) -> bool {
    changes.rescan
        || changes
            .directories
            .iter()
            .any(|path| path == "@views" || path == "@views/out" || path == INDEX_PATH)
        || changes
            .changed
            .iter()
            .chain(changes.removed.iter())
            .any(|path| path == INDEX_PATH)
}

/// Values are data, even when they contain Markdown syntax.
fn literal(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if ch.is_control() {
            escaped.push(' ');
        } else {
            if ch.is_ascii_punctuation() {
                escaped.push('\\');
            }
            escaped.push(ch);
        }
    }
    escaped.trim().to_owned()
}

/// A wikilink to a vault path, or the plain label when the path is not a
/// safe vault-relative path.
fn link(path: Option<&str>, label: &str) -> String {
    let label: String = label
        .chars()
        .map(|ch| match ch {
            '|' | '[' | ']' => ' ',
            ch if ch.is_control() => ' ',
            ch => ch,
        })
        .collect();
    let label = label.trim();
    match path {
        Some(path)
            if crate::view::snapshot::valid_path(path)
                && !path.contains(['|', '[', ']', '#', '^']) =>
        {
            format!("[[{path}|{label}]]")
        }
        _ => literal(label),
    }
}

fn clock(text: Option<&str>, zone: &chrono::FixedOffset) -> Option<String> {
    let time = chrono::DateTime::parse_from_rfc3339(text?).ok()?;
    Some(
        time.with_timezone(zone)
            .format("%a %d %b %H:%M")
            .to_string(),
    )
}

pub fn markdown(outcome: &LoadOutcome, zone: &chrono::FixedOffset) -> String {
    let mut out = String::from("# AI digest\n\n");
    let digests = match outcome {
        LoadOutcome::Absent => {
            out.push_str(
                "> No AI digest yet\n> The gardener publishes it to @views/out/digests.json.\n",
            );
            return out;
        }
        LoadOutcome::Invalid(reason) => {
            out.push_str("> AI digest unavailable\n> ");
            out.push_str(&literal(reason));
            out.push('\n');
            return out;
        }
        LoadOutcome::Ready(digests) => digests,
    };
    if let Some(updated) = clock(Some(&digests.generated_at), zone) {
        out.push_str(&format!("Updated {updated}\n\n"));
    }
    out.push_str("## This week so far\n\n");
    match &digests.current {
        None => out.push_str("No digest for this week yet.\n\n"),
        Some(current) => {
            let period = literal(&current.period);
            match current.path.as_deref() {
                Some(path) => {
                    let label = if current.period.trim().is_empty() {
                        "Rolling weekly note".to_owned()
                    } else {
                        format!("Week {}", current.period.trim())
                    };
                    out.push_str(&format!("{}\n\n", link(Some(path), &label)));
                }
                None if !period.is_empty() => out.push_str(&format!("Week {period}\n\n")),
                None => {}
            }
            let mut items: Vec<_> = current.items.iter().collect();
            // Newest first; entries without a readable time go last, in file order.
            items.sort_by_key(|item| std::cmp::Reverse(item.time()));
            if items.is_empty() {
                out.push_str("No items yet this week.\n\n");
            }
            for item in items {
                let title = if item.title.trim().is_empty() {
                    item.id.as_str()
                } else {
                    item.title.as_str()
                };
                let mut meta = Vec::new();
                if let Some(channel) = item.channel.as_deref().filter(|c| !c.trim().is_empty()) {
                    meta.push(literal(channel));
                }
                if let Some(time) = item.time() {
                    meta.push(
                        time.with_timezone(zone)
                            .format("%a %d %b %H:%M")
                            .to_string(),
                    );
                }
                let mut entry = format!("- **{}**", link(item.source_path.as_deref(), title));
                if !meta.is_empty() {
                    entry.push_str(&format!(" · {}", meta.join(" · ")));
                }
                // Each part on its own line inside one list item (hard breaks).
                let mut lines = vec![entry];
                if !item.line.trim().is_empty() {
                    lines.push(literal(&item.line));
                }
                if item.practice_path.is_some() {
                    lines.push(format!(
                        "Practice: {}",
                        link(item.practice_path.as_deref(), "practice page")
                    ));
                }
                out.push_str(&lines.join("\\\n  "));
                out.push('\n');
            }
            out.push('\n');
        }
    }
    for (kind, heading, empty) in [
        ("weekly", "## Earlier weeks", "No earlier weeks yet."),
        ("monthly", "## Months", "No monthly digests yet."),
    ] {
        out.push_str(heading);
        out.push_str("\n\n");
        let mut archive: Vec<_> = digests
            .items
            .iter()
            .filter(|digest| digest.kind == kind)
            .filter(|digest| kind == "monthly" || digest.status == "final")
            .collect();
        archive.sort_by(|a, b| b.period.cmp(&a.period).then_with(|| a.id.cmp(&b.id)));
        if archive.is_empty() {
            out.push_str(empty);
            out.push_str("\n\n");
            continue;
        }
        for digest in archive {
            let mut label = digest.period.trim().to_owned();
            if !digest.title.trim().is_empty() {
                if !label.is_empty() {
                    label.push_str(" — ");
                }
                label.push_str(digest.title.trim());
            }
            if label.is_empty() {
                label = digest.id.clone();
            }
            let mut entry = format!("- {}", link(digest.path.as_deref(), &label));
            if let Some(count) = digest.sources_count {
                entry.push_str(&format!(" · {count} sources"));
            }
            if digest.status == "rolling" {
                entry.push_str(" · in progress");
            }
            out.push_str(&entry);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

/// Adds one `available/review` report row for this week's digest, unless the
/// feed generator already lists the view or the rolling note.
pub fn fold_into_feed(feed: &mut NowFeed, vault_root: &Path) {
    let LoadOutcome::Ready(digests) = load(vault_root) else {
        return;
    };
    let Some(current) = &digests.current else {
        return;
    };
    let rolling = current.path.as_deref();
    let listed =
        feed.groups.iter().any(|group| {
            group.items.iter().chain(&group.hidden_items).any(|item| {
                item.source_path == VIEW_PATH || Some(item.source_path.as_str()) == rolling
            })
        });
    if listed {
        return;
    }
    let title = digests
        .items
        .iter()
        .find(|digest| {
            digest.kind == "weekly" && digest.path.is_some() && digest.path.as_deref() == rolling
        })
        .map(|digest| digest.title.trim())
        .filter(|title| !title.is_empty())
        .map_or_else(
            || "AI digest: this week so far".to_owned(),
            |title| format!("AI digest: {title}"),
        );
    let item = FeedItem {
        id: FEED_ITEM_ID.into(),
        group: "available".into(),
        subgroup: Some("review".into()),
        kind: "report".into(),
        title,
        area: String::new(),
        project: None,
        source_path: VIEW_PATH.into(),
        due: None,
        next_check: None,
        overdue: false,
        waiting_on: None,
        decider: None,
        decision_options: Vec::new(),
        answer_target: None,
        note_meta: Default::default(),
        response: None,
    };
    match feed.groups.iter_mut().find(|group| group.id == "available") {
        Some(group) => group.items.insert(0, item),
        None => feed.groups.push(FeedGroup {
            id: "available".into(),
            items: vec![item],
            hidden_count: 0,
            hidden_items: Vec::new(),
        }),
    }
}

fn one_line(error: &dyn std::fmt::Display) -> String {
    error
        .to_string()
        .replace(['\n', '\r'], " ")
        .chars()
        .take(200)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "version": 2,
      "generated_at": "2026-11-29T10:00:00Z",
      "current": {
        "period": "2026-W48",
        "path": "digests/2026-W48.md",
        "items": [
          {"id": "a", "at": "2026-11-23T08:00:00Z", "title": "Older talk", "line": "First line.", "source_path": "sources/older.md", "channel": "Chan A"},
          {"id": "b", "at": "2026-11-28T09:30:00Z", "title": "Newest talk", "line": "Second | line [x]", "source_path": "sources/newest.md", "practice_path": "practice/agents.md", "channel": "Chan B"}
        ]
      },
      "items": [
        {"id": "w48", "kind": "weekly", "period": "2026-W48", "title": "Week 48", "path": "digests/2026-W48.md", "status": "rolling"},
        {"id": "w46", "kind": "weekly", "period": "2026-W46", "title": "Week 46", "path": "digests/2026-W46.md", "status": "final", "sources_count": 4},
        {"id": "w47", "kind": "weekly", "period": "2026-W47", "title": "Week 47", "path": "digests/2026-W47.md", "status": "final", "sources_count": 7},
        {"id": "m10", "kind": "monthly", "period": "2026-10", "title": "October", "path": "digests/2026-10.md", "status": "final"}
      ]
    }"#;

    fn utc() -> chrono::FixedOffset {
        chrono::FixedOffset::east_opt(0).unwrap()
    }

    #[test]
    fn current_items_are_newest_first_and_archive_by_period() {
        let text = markdown(&parse(SAMPLE.as_bytes()), &utc());
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}\n{text}"))
        };
        assert!(at("Newest talk") < at("Older talk"));
        assert!(at("## This week so far") < at("Newest talk"));
        assert!(at("## Earlier weeks") < at("2026-W47"));
        assert!(at("2026-W47") < at("2026-W46"));
        assert!(at("## Months") < at("2026-10"));
        assert!(text.contains("[[sources/newest.md|Newest talk]]"));
        assert!(text.contains("[[practice/agents.md|practice page]]"));
        assert!(text.contains("[[digests/2026-W48.md|Week 2026-W48]]"));
        assert!(text.contains("Chan B · Sat 28 Nov 09:30"));
        assert!(text.contains("Second \\| line \\[x\\]"));
        // The rolling weekly is the live section, not an archived week.
        assert!(!text.contains("2026-W48 — Week 48"));
    }

    #[test]
    fn absent_invalid_and_unknown_versions_are_visible_states() {
        assert!(markdown(&LoadOutcome::Absent, &utc()).contains("No AI digest yet"));
        for bad in [
            "{",
            r#"{"version": 3, "generated_at": "x"}"#,
            r#"{"version": "2"}"#,
        ] {
            let outcome = parse(bad.as_bytes());
            assert!(matches!(outcome, LoadOutcome::Invalid(_)), "{bad}");
            assert!(markdown(&outcome, &utc()).contains("AI digest unavailable"));
        }
    }

    #[test]
    fn unsafe_paths_render_as_plain_text() {
        assert_eq!(link(Some("../outside.md"), "x"), "x");
        assert_eq!(link(Some("/abs.md"), "x"), "x");
        assert_eq!(link(Some("a|b.md"), "x"), "x");
        assert_eq!(link(Some("ok/note.md"), "a|b"), "[[ok/note.md|a b]]");
    }

    #[test]
    fn loads_from_vault_and_folds_one_feed_row() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(load(root.path()), LoadOutcome::Absent);
        std::fs::create_dir_all(root.path().join("@views/out")).unwrap();
        std::fs::write(root.path().join(INDEX_PATH), SAMPLE).unwrap();
        assert!(matches!(load(root.path()), LoadOutcome::Ready(_)));
        assert!(view_source(root.path()).unwrap().contains("Newest talk"));
        let mut feed = NowFeed {
            version: 2,
            generated_at: "2026-11-29T10:00:00Z".into(),
            groups: Vec::new(),
            warnings: Vec::new(),
        };
        fold_into_feed(&mut feed, root.path());
        fold_into_feed(&mut feed, root.path());
        let available = feed.group("available").unwrap();
        assert_eq!(available.items.len(), 1);
        let item = &available.items[0];
        assert_eq!(item.kind, "report");
        assert_eq!(item.subgroup.as_deref(), Some("review"));
        assert_eq!(item.source_path, VIEW_PATH);
        assert_eq!(item.title, "AI digest: Week 48");
        // A vault-authored note at the view path wins over the generated one.
        std::fs::write(root.path().join(VIEW_PATH), "# Mine\n").unwrap();
        assert!(view_source(root.path()).is_none());
    }

    #[test]
    fn generated_links_resolve_inside_the_vault() {
        let mut vault = crate::Vault::from_note_paths([
            "sources/newest.md".into(),
            "sources/older.md".into(),
            "practice/agents.md".into(),
            "digests/2026-W47.md".into(),
        ]);
        vault.root = std::path::PathBuf::from("/nonexistent");
        let text = markdown(&parse(SAMPLE.as_bytes()), &utc());
        let document = crate::render::reader_document_from_source(&vault, VIEW_PATH, &text);
        let wiki: Vec<_> = document
            .links
            .iter()
            .filter(|link| link.wiki)
            .map(|link| link.target.as_str())
            .collect();
        assert!(
            wiki.iter().any(|target| target.contains("sources/newest")),
            "{wiki:?}\n{}",
            document.rendered
        );
        assert!(matches!(
            vault.resolve("sources/newest.md"),
            crate::vault::Resolution::Resolved { .. }
        ));
    }
}
