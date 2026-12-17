//! Raw Dev ideas in the Grove intake folder (#3990).
//!
//! Reading merges the live idea notes with the nightly read-only ranking
//! snapshot, one row per `idea_id`. Capturing writes exactly one new Markdown
//! note through the NOREPLACE note writer: no network, no agent, no snapshot
//! write, never an existing file.
use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use chrono::NaiveDate;
use unicode_normalization::UnicodeNormalization as _;

/// Canonical folder for Dev ideas, relative to the vault root.
pub const FOLDER: &str = "state/dev/intake/ideas";
/// Longest slug part of a captured filename, in bytes (ASCII).
const MAX_SLUG: usize = 60;
/// Longest derived title, in characters.
const MAX_TITLE: usize = 90;
/// Only the frontmatter and first heading are needed for a row.
const READ_PREFIX: u64 = 64 * 1024;
/// Filename suffixes tried before giving up on a crowded day.
const MAX_SUFFIX: usize = 999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Exploring,
    Prototyping,
    Waiting,
    PromotionReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// A raw idea nobody has taken up yet.
    Captured,
    InWork(Step),
    /// Became a project or another outcome (`promoted_to`).
    Promoted,
    Parked,
    Rejected,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Captured => "идея",
            Self::InWork(Step::Exploring) => "в работе",
            Self::InWork(Step::Prototyping) => "прототип",
            Self::InWork(Step::Waiting) => "ждёт",
            Self::InWork(Step::PromotionReady) => "готово к старту",
            Self::Promoted => "в проекте",
            Self::Parked => "пауза",
            Self::Rejected => "отклонена",
        }
    }

    /// Raw and in-work ideas first, then outcomes, then shelved ones.
    fn rank(self) -> u8 {
        match self {
            Self::Captured | Self::InWork(_) => 0,
            Self::Promoted => 1,
            Self::Parked | Self::Rejected => 2,
        }
    }
}

/// Where a promoted idea went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// A vault-relative note path (`.md` added to bare wikilink targets).
    Note(String),
    Url(String),
}

impl Link {
    /// A short label: the folder of an `@index`, else the note or URL tail.
    pub fn label(&self) -> String {
        match self {
            Self::Url(url) => url
                .split_once("://")
                .map_or(url.as_str(), |(_, rest)| rest)
                .trim_end_matches('/')
                .to_owned(),
            Self::Note(path) => {
                let parts: Vec<_> = path.trim_end_matches(".md").split('/').collect();
                match parts.as_slice() {
                    [.., folder, last] if last.starts_with('@') => (*folder).to_owned(),
                    [.., last] => (*last).to_owned(),
                    [] => path.clone(),
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A live note in [`FOLDER`].
    Note,
    /// Only known from the nightly `@views/out/ideas-ranked.json`.
    Ranked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Idea {
    /// `idea_id`, or `path:<note path>` for an idea note without one.
    pub id: String,
    pub title: String,
    /// Vault-relative note path.
    pub path: String,
    pub stage: Stage,
    pub promoted_to: Option<Link>,
    pub created: Option<NaiveDate>,
    pub updated: Option<NaiveDate>,
    pub origin: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The vault has no ideas folder; the card stays hidden.
    Absent,
    Ready(Vec<Idea>),
}

/// Map `status_legacy` (preferred) or `status` plus `promoted_to`/`promotion_ready`.
pub fn classify(
    status: Option<&str>,
    status_legacy: Option<&str>,
    promoted_to: Option<&Link>,
    promotion_ready: bool,
) -> Stage {
    if promoted_to.is_some() {
        return Stage::Promoted;
    }
    let pick = status_legacy
        .filter(|value| !value.trim().is_empty())
        .or(status)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    // The current schema says `status: parked` beside a legacy `proposed`.
    let status = status.unwrap_or("").trim().to_ascii_lowercase();
    match pick.as_str() {
        "promoted" => Stage::Promoted,
        "exploring" => Stage::InWork(Step::Exploring),
        "prototyping" => Stage::InWork(Step::Prototyping),
        "waiting" => Stage::InWork(Step::Waiting),
        "promotion-ready" | "promotion_ready" => Stage::InWork(Step::PromotionReady),
        "parked" => Stage::Parked,
        "rejected" => Stage::Rejected,
        _ if status == "parked" => Stage::Parked,
        _ if status == "rejected" => Stage::Rejected,
        _ if promotion_ready => Stage::InWork(Step::PromotionReady),
        _ => Stage::Captured,
    }
}

/// Parse a `promoted_to` value: wikilink, Markdown link, vault path or URL.
pub fn parse_link(value: &str) -> Option<Link> {
    let mut value = value.trim();
    if let Some(inner) = value
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
    {
        value = inner.split(['|', '#']).next().unwrap_or("").trim();
    } else if let Some(target) = value
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("]("))
        .and_then(|(_, rest)| rest.strip_suffix(')'))
    {
        value = target.trim();
    }
    if value.is_empty() || matches!(value, "null" | "~") {
        return None;
    }
    if value.starts_with("https://") || value.starts_with("http://") {
        return (!value.chars().any(char::is_whitespace)).then(|| Link::Url(value.to_owned()));
    }
    let path = value.trim_start_matches('/');
    if path.split('/').any(|part| part.is_empty() || part == "..") {
        return None;
    }
    let path = if Path::new(path).extension().is_some_and(|ext| ext == "md") {
        path.to_owned()
    } else {
        format!("{path}.md")
    };
    Some(Link::Note(path))
}

/// A display title from the first non-empty line of raw input.
pub fn derive_title(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .trim_start_matches('#')
        .trim();
    let line = if is_url(line) {
        line.split_once("://")
            .map_or(line, |(_, rest)| rest)
            .trim_start_matches("www.")
            .trim_end_matches('/')
    } else {
        line
    };
    let mut title: String = line.chars().take(MAX_TITLE).collect();
    if line.chars().count() > MAX_TITLE {
        title = title.trim_end().to_owned();
        title.push('…');
    }
    if title.is_empty() {
        "Идея".to_owned()
    } else {
        title
    }
}

fn is_url(line: &str) -> bool {
    (line.starts_with("https://") || line.starts_with("http://"))
        && !line.chars().any(char::is_whitespace)
}

/// An ASCII, Windows-safe slug: Cyrillic transliterated, accents dropped.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for ch in title.nfd() {
        // Combining marks and the Cyrillic hard/soft signs vanish inside a word.
        if unicode_normalization::char::is_combining_mark(ch) || matches!(ch, 'ъ' | 'ь' | 'Ъ' | 'Ь')
        {
            continue;
        }
        let piece: String = ch
            .to_lowercase()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_string()
                } else {
                    translit(c).to_owned()
                }
            })
            .collect();
        if piece.is_empty() {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push('-');
        }
        gap = false;
        out.push_str(&piece);
    }
    if out.len() > MAX_SLUG {
        let cut = out[..MAX_SLUG].rfind('-').filter(|&at| at >= MAX_SLUG / 2);
        out.truncate(cut.unwrap_or(MAX_SLUG));
    }
    if out.is_empty() {
        "idea".to_owned()
    } else {
        out
    }
}

fn translit(ch: char) -> &'static str {
    match ch {
        'а' => "a",
        'б' => "b",
        'в' => "v",
        'г' => "g",
        'д' => "d",
        'е' | 'э' => "e",
        'ё' => "yo",
        'ж' => "zh",
        'з' => "z",
        'и' | 'й' => "i",
        'к' => "k",
        'л' => "l",
        'м' => "m",
        'н' => "n",
        'о' => "o",
        'п' => "p",
        'р' => "r",
        'с' => "s",
        'т' => "t",
        'у' => "u",
        'ф' => "f",
        'х' => "kh",
        'ц' => "ts",
        'ч' => "ch",
        'ш' => "sh",
        'щ' => "shch",
        'ы' => "y",
        'ю' => "yu",
        'я' => "ya",
        _ => "",
    }
}

/// The exact source of a newly captured idea.
pub fn render_note(text: &str, idea_id: &str, today: NaiveDate) -> String {
    let title = derive_title(text);
    let body = text.trim_matches(['\n', '\r']);
    format!(
        "---\ntype: idea\narea: Dev\ncontext: intake\nstatus: active\nstatus_legacy: captured\n\
         layer: state\nidea_id: {idea_id}\npromotion_ready: false\nwaiting_on: null\n\
         resume_when: null\npromoted_to: null\ncreated: {today}\nupdated: {today}\n\
         tags: [dev, intake, ideation]\n---\n\n# {title}\n\n{body}\n"
    )
}

/// Save one raw idea as a new note; returns its vault-relative path.
/// Never overwrites: a taken name moves on to `-2`, `-3`, ….
pub fn capture(root: &Path, text: &str, today: NaiveDate) -> Result<String> {
    if text.trim().is_empty() {
        bail!("Напишите идею или ссылку");
    }
    let folder = root.join(FOLDER);
    if !std::fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir()) {
        bail!("Нет папки {FOLDER}");
    }
    let idea_id = uuid::Uuid::new_v4().to_string();
    let source = render_note(text, &idea_id, today);
    let stem = format!("{today}-{}", slug(&derive_title(text)));
    for n in 1..=MAX_SUFFIX {
        let name = if n == 1 {
            format!("{stem}.md")
        } else {
            format!("{stem}-{n}.md")
        };
        let relative = PathBuf::from(FOLDER).join(&name);
        if std::fs::symlink_metadata(root.join(&relative)).is_ok() {
            continue;
        }
        match crate::note_files::create_with_source(root, &relative, source.as_bytes()) {
            Ok(()) => return Ok(format!("{FOLDER}/{name}")),
            // Lost a race with another writer: that name is taken now.
            Err(_) if std::fs::symlink_metadata(root.join(&relative)).is_ok() => continue,
            Err(error) => return Err(error.context("Не удалось сохранить идею")),
        }
    }
    bail!("Слишком много идей с именем {stem}")
}

pub fn changed(changes: &crate::Changes) -> bool {
    crate::ideas_ranked::snapshot_changed(changes)
        || changes
            .directories
            .iter()
            .chain(&changes.changed)
            .chain(&changes.removed)
            .any(|path| path == FOLDER || path.starts_with(&format!("{FOLDER}/")))
        || ["state", "state/dev", "state/dev/intake"]
            .iter()
            .any(|parent| changes.directories.contains(*parent))
        || changes.rescan
}

/// Live idea notes plus snapshot-only ideas, one per `idea_id`, sorted.
pub fn load(root: &Path) -> Outcome {
    let folder = root.join(FOLDER);
    if !std::fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir()) {
        return Outcome::Absent;
    }
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Outcome::Absent;
    };
    let notes = entries.filter_map(|entry| {
        let entry = entry.ok()?;
        let name = entry.file_name().into_string().ok()?;
        if !name.ends_with(".md") || name.starts_with(['@', '.']) {
            return None;
        }
        // Symlinks and folders are never idea notes.
        if !entry.file_type().ok()?.is_file() {
            return None;
        }
        let mut source = String::new();
        std::fs::File::open(entry.path())
            .ok()?
            .take(READ_PREFIX)
            .read_to_string(&mut source)
            .ok()?;
        parse_note(&format!("{FOLDER}/{name}"), &source)
    });
    let ranked = match crate::ideas_ranked::load(root) {
        crate::ideas_ranked::LoadOutcome::Ready(items) => items,
        _ => Vec::new(),
    };
    Outcome::Ready(merge(notes.collect(), &ranked))
}

/// Live notes win; a snapshot idea is added only when no note has its id/path.
pub fn merge(mut notes: Vec<Idea>, ranked: &[crate::ideas_ranked::Idea]) -> Vec<Idea> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    notes.retain(|idea| seen.insert(idea.id.clone()));
    let paths: BTreeSet<String> = notes.iter().map(|idea| idea.path.clone()).collect();
    for item in ranked {
        if paths.contains(&item.source_path) || !seen.insert(item.id.clone()) {
            continue;
        }
        notes.push(Idea {
            id: item.id.clone(),
            title: item.title.clone(),
            path: item.source_path.clone(),
            stage: classify(Some(&item.status), None, None, false),
            promoted_to: None,
            created: None,
            updated: None,
            origin: Origin::Ranked,
        });
    }
    notes.sort_by(|a, b| {
        a.stage
            .rank()
            .cmp(&b.stage.rank())
            .then_with(|| (b.updated.or(b.created)).cmp(&a.updated.or(a.created)))
            .then_with(|| a.title.cmp(&b.title))
    });
    notes
}

/// One idea from a note source; `None` for indexes, reviews and other notes.
pub fn parse_note(path: &str, source: &str) -> Option<Idea> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let (yaml, body) = crate::render::split_frontmatter(source)?;
    let value: serde_yaml::Value = serde_yaml::from_str(yaml).ok()?;
    let map = value.as_mapping()?;
    let text = |key: &str| -> Option<String> {
        match map.get(key)? {
            serde_yaml::Value::String(value) => Some(value.clone()),
            serde_yaml::Value::Number(value) => Some(value.to_string()),
            serde_yaml::Value::Bool(value) => Some(value.to_string()),
            _ => None,
        }
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    };
    let idea_id = text("idea_id");
    if text("type").as_deref() != Some("idea") && idea_id.is_none() {
        return None;
    }
    let promoted_to = text("promoted_to").as_deref().and_then(parse_link);
    let promotion_ready = map
        .get("promotion_ready")
        .and_then(serde_yaml::Value::as_bool)
        .unwrap_or(false);
    let date = |key: &str| {
        text(key)
            .and_then(|value| value.get(..10).map(str::to_owned))
            .and_then(|value| NaiveDate::parse_from_str(&value, "%Y-%m-%d").ok())
    };
    let title = text("title")
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find_map(|line| line.strip_prefix("# "))
                .map(|line| line.trim().to_owned())
                .filter(|line| !line.is_empty())
        })
        .unwrap_or_else(|| {
            Path::new(path)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(path)
                .to_owned()
        });
    Some(Idea {
        id: idea_id.unwrap_or_else(|| format!("path:{path}")),
        title,
        path: path.to_owned(),
        stage: classify(
            text("status").as_deref(),
            text("status_legacy").as_deref(),
            promoted_to.as_ref(),
            promotion_ready,
        ),
        promoted_to,
        created: date("created"),
        updated: date("updated"),
        origin: Origin::Note,
    })
}

#[cfg(test)]
#[path = "ideas_tests.rs"]
mod tests;
