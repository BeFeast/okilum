//! Control plane items, read side (#3577, design `docs/control-plane-dashboard.md`).
//!
//! The overseer is the single writer of `<project folder>/ops/items/YYYY-MM.jsonl`
//! (schema `control-plane-items/v1`, one full item revision per line, the last
//! `rev` of an `id` wins) and of the rollup `@views/out/control-plane.json`.
//! Okilum never writes either. This module reads them and folds the lines into
//! projects → topics → items. The fold is a plain value rebuilt from the logs on
//! every load; there is no persistent index to go stale.
//!
//! A bad line is reported by file and line number next to the healthy items and
//! never drops the file. Bounds follow the Now feed: a per-file size cap, no
//! symlinks, a bounded directory walk. [`load`] does file IO and belongs on a
//! worker; render code only sees the returned [`ControlPlane`].
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::Path;

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

pub mod view;

pub const ITEMS_SCHEMA: &str = "control-plane-items/v1";
pub const ROLLUP_SCHEMA: &str = "control-plane-rollup/v1";
pub const ROLLUP_NAME: &str = "control-plane.json";
pub const ROLLUP_PATH: &str = "@views/out/control-plane.json";
/// One month of one project's revisions. Bodies are capped at 4,000 characters
/// by the writer, so this holds well over a thousand revisions.
pub const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
/// More log files than this is not a vault the overseer wrote.
pub const MAX_LOG_FILES: usize = 4096;
/// `vault/state/<area>/<project>/ops/items/YYYY-MM.jsonl` is depth 6.
const MAX_WALK_DEPTH: usize = 7;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Result,
    Question,
    Decision,
    Incident,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Open,
    Answered,
    Resolved,
    Superseded,
    Withdrawn,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemOption {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub label: String,
    pub url: String,
    #[serde(default)]
    pub verified: bool,
}

/// Where the item came from. The writer may leave any of these out (`{}`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// How an answer reaches the agent. `{kind: none}` means no channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reply {
    T3PendingRequest {
        env: String,
        thread_id: String,
        request_id: String,
        #[serde(default)]
        question_ids: Vec<String>,
    },
    T3Thread {
        env: String,
        thread_id: String,
    },
    None,
}

/// Who recorded the answer. Channels the overseer adds later are kept as
/// written (`Other`), so a newer answered revision is never dropped in favour
/// of the older open one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Via {
    Okilum,
    Assistant,
    Telegram,
    T3,
    OverseerPolicy,
    /// Not written, or a channel this reader does not know yet.
    #[default]
    Unknown,
    Other(String),
}

impl From<String> for Via {
    fn from(value: String) -> Self {
        match value.as_str() {
            "okilum" => Self::Okilum,
            "assistant" => Self::Assistant,
            "telegram" => Self::Telegram,
            "t3" => Self::T3,
            "overseer-policy" => Self::OverseerPolicy,
            "" => Self::Unknown,
            _ => Self::Other(value),
        }
    }
}

impl From<Via> for String {
    fn from(value: Via) -> Self {
        match value {
            Via::Okilum => "okilum".into(),
            Via::Assistant => "assistant".into(),
            Via::Telegram => "telegram".into(),
            Via::T3 => "t3".into(),
            Via::OverseerPolicy => "overseer-policy".into(),
            Via::Unknown => String::new(),
            Via::Other(other) => other,
        }
    }
}

/// An answer as the overseer records it. Only answers sent from Okilum carry
/// an `operation_id`; the overseer writes `null` (or leaves it out) for answers
/// that arrived another way, read here as an empty string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub via: Via,
    #[serde(default, deserialize_with = "null_as_default")]
    pub operation_id: String,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// One revision of one item, as written. Unknown fields are ignored so that a
/// newer writer does not turn every line bad.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub schema: String,
    pub id: String,
    pub rev: u64,
    pub at: String,
    pub project: String,
    pub topic: Topic,
    pub kind: Kind,
    pub status: Status,
    pub blocking: bool,
    pub title: String,
    #[serde(default)]
    pub body_md: String,
    #[serde(default)]
    pub options: Vec<ItemOption>,
    #[serde(default)]
    pub links: Vec<Link>,
    #[serde(default)]
    pub dedupe_key: Option<String>,
    #[serde(default)]
    pub supersedes: Option<String>,
    #[serde(default)]
    pub source: Source,
    #[serde(default)]
    pub reply: Option<Reply>,
    #[serde(default)]
    pub answer: Option<Answer>,
    /// Why the options cannot be keyed safely (#4146). Set by the reader, never
    /// read from the log: such an item is shown read-only, with this reason.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub options_problem: Option<String>,
}

/// The winning revision of an item, with where it was read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FoldedItem {
    #[serde(flatten)]
    pub item: Item,
    /// Vault-relative file and 1-based line of the winning revision.
    pub path: String,
    pub line: usize,
    /// Valid lines seen for this id.
    pub revisions: usize,
    /// Items in the fold whose `supersedes` names this one.
    pub superseded_by: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TopicFold {
    pub id: String,
    /// Title from the newest item in the topic.
    pub title: Option<String>,
    pub first_at: String,
    pub last_at: String,
    pub open: usize,
    pub blocking_open: usize,
    /// Oldest first.
    pub items: Vec<FoldedItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProjectFold {
    pub project: String,
    /// Ordered by last activity, oldest first.
    pub topics: Vec<TopicFold>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogFile {
    pub path: String,
    pub lines: usize,
    pub valid: usize,
}

/// A bad line (`line` set) or an unreadable file or directory (`line` absent).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub message: String,
    /// The item the bad line belongs to, when its `id` could still be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

impl Problem {
    /// Whether this problem may hide a newer revision of `item` (#4146): a
    /// line of the same item, or a line, file or directory whose item cannot
    /// be told, in the `ops/items` folder the item's winning revision is in.
    /// A bad line of another item, or in another folder, does not.
    pub fn affects(&self, item: &FoldedItem) -> bool {
        match &self.item_id {
            Some(id) => *id == item.item.id,
            None => {
                let folder =
                    |path: &str| path.rsplit_once('/').map_or("", |(dir, _)| dir).to_owned();
                let item_folder = folder(&item.path);
                item_folder == folder(&self.path) || item_folder == self.path
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Fold {
    pub files: Vec<LogFile>,
    pub projects: Vec<ProjectFold>,
    pub problems: Vec<Problem>,
}

impl Fold {
    pub fn items(&self) -> impl Iterator<Item = &FoldedItem> {
        self.projects
            .iter()
            .flat_map(|project| project.topics.iter())
            .flat_map(|topic| topic.items.iter())
    }

    /// The problems that may hide a newer revision of `item` ([`Problem::affects`]).
    pub fn problems_for<'a>(&'a self, item: &'a FoldedItem) -> impl Iterator<Item = &'a Problem> {
        self.problems
            .iter()
            .filter(move |problem| problem.affects(item))
    }

    /// A log file or folder could not be read, so missing rows prove nothing
    /// (#4233). A single bad line does not count: its file was read.
    pub fn has_unread_logs(&self) -> bool {
        self.problems.iter().any(|problem| problem.line.is_none())
    }

    /// Nothing at all could be read.
    pub fn read_failed(&self) -> bool {
        self.files.is_empty() && self.has_unread_logs()
    }

    /// Keeps only `project` (the goals.yaml key carried by each item).
    pub fn retain_project(&mut self, project: &str) {
        self.projects.retain(|fold| fold.project == project);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollupTopic {
    #[serde(default)]
    pub title: Option<String>,
    pub open: u64,
    pub blocking: u64,
    #[serde(default)]
    pub last_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollupProject {
    pub open: u64,
    pub blocking: u64,
    #[serde(default)]
    pub last_at: Option<String>,
    #[serde(default)]
    pub topics: BTreeMap<String, RollupTopic>,
    /// The project's display name (`Sonereli (Karaoke)` for `karaoke`).
    #[serde(default)]
    pub title: Option<String>,
    /// The project's vault-relative folder (`state/dev/karaoke`).
    #[serde(default)]
    pub folder: Option<String>,
    /// The folder's name when it differs from the rollup key
    /// (`scribe-service` for `scribe`).
    #[serde(default)]
    pub slug: Option<String>,
}

impl RollupProject {
    /// The title when the overseer wrote one, otherwise the rollup key.
    pub fn display_title<'a>(&'a self, key: &'a str) -> &'a str {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(key)
    }
}

/// `@views/out/control-plane.json` as the overseer writes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rollup {
    pub schema: String,
    pub generated: String,
    #[serde(default)]
    pub generator: Option<String>,
    pub open: u64,
    pub blocking: u64,
    #[serde(default)]
    pub projects: BTreeMap<String, RollupProject>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RollupOutcome {
    Absent,
    Ready { rollup: Rollup },
    Invalid { error: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ControlPlane {
    pub fold: Fold,
    pub rollup: RollupOutcome,
}

/// Reads every item log under `vault_root` and the rollup. File IO: call from a
/// worker, never from render. `project` keeps one project in both results.
pub fn load(vault_root: &Path, project: Option<&str>) -> ControlPlane {
    let mut fold = load_fold(vault_root);
    let mut rollup = load_rollup(vault_root);
    if let Some(project) = project {
        fold.retain_project(project);
        if let RollupOutcome::Ready { rollup } = &mut rollup {
            rollup.projects.retain(|name, _| name == project);
        }
    }
    ControlPlane { fold, rollup }
}

/// Reads the item logs. The Projects card can load the rollup independently.
pub fn load_fold(vault_root: &Path) -> Fold {
    let mut problems = Vec::new();
    let mut inputs = Vec::new();
    for path in find_logs(vault_root, &mut problems) {
        let rel = relative(vault_root, &path);
        match read_bounded(&path, MAX_LOG_BYTES) {
            Ok(bytes) => inputs.push((rel, bytes)),
            Err(message) => problems.push(Problem {
                path: rel,
                line: None,
                message,
                item_id: None,
            }),
        }
    }
    let mut fold = fold_logs(
        inputs
            .iter()
            .map(|(path, bytes)| (path.as_str(), &bytes[..])),
    );
    problems.append(&mut fold.problems);
    fold.problems = problems;
    fold
}

pub fn rollup_changed(changes: &crate::Changes) -> bool {
    changes.rescan
        || changes
            .changed
            .iter()
            .chain(&changes.removed)
            .any(|path| path == ROLLUP_PATH)
        || changes
            .directories
            .iter()
            .any(|path| matches!(path.as_str(), "@views" | "@views/out" | ROLLUP_PATH))
}

pub fn load_rollup(vault_root: &Path) -> RollupOutcome {
    match crate::now_feed::read_output(vault_root, ROLLUP_NAME) {
        Ok(None) => RollupOutcome::Absent,
        Ok(Some(bytes)) => match parse_rollup(&bytes) {
            Ok(rollup) => RollupOutcome::Ready { rollup },
            Err(error) => RollupOutcome::Invalid { error },
        },
        Err(error) => RollupOutcome::Invalid { error },
    }
}

pub fn parse_rollup(bytes: &[u8]) -> Result<Rollup, String> {
    let rollup: Rollup = serde_json::from_slice(bytes).map_err(|error| one_line(&error))?;
    if rollup.schema != ROLLUP_SCHEMA {
        return Err(format!("unsupported rollup schema {}", rollup.schema));
    }
    if DateTime::parse_from_rfc3339(&rollup.generated).is_err() {
        return Err("generated is not RFC 3339".into());
    }
    Ok(rollup)
}

/// A value with the parsed time it sorts by.
type Timed<T> = (DateTime<FixedOffset>, T);

struct Winner {
    item: Item,
    at: DateTime<FixedOffset>,
    raw: serde_json::Value,
    path: String,
    line: usize,
    revisions: usize,
}

/// Folds log contents given as `(vault-relative path, bytes)` in read order.
/// Pure: no IO, so it is the unit under test.
pub fn fold_logs<'a>(inputs: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Fold {
    let mut files = Vec::new();
    let mut problems = Vec::new();
    let mut winners: HashMap<String, Winner> = HashMap::new();
    for (path, bytes) in inputs {
        let mut file = LogFile {
            path: path.to_string(),
            lines: 0,
            valid: 0,
        };
        for (index, raw_line) in bytes.split(|byte| *byte == b'\n').enumerate() {
            let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            if raw_line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            file.lines += 1;
            let line = index + 1;
            let parsed = parse_line(raw_line);
            let (item, at, raw) = match parsed {
                Ok(parsed) => parsed,
                Err((message, item_id)) => {
                    problems.push(Problem {
                        path: path.to_string(),
                        line: Some(line),
                        message,
                        item_id,
                    });
                    continue;
                }
            };
            file.valid += 1;
            match winners.get_mut(&item.id) {
                None => {
                    winners.insert(
                        item.id.clone(),
                        Winner {
                            item,
                            at,
                            raw,
                            path: path.to_string(),
                            line,
                            revisions: 1,
                        },
                    );
                }
                Some(current) => {
                    current.revisions += 1;
                    if item.rev == current.item.rev && raw != current.raw {
                        problems.push(Problem {
                            path: path.to_string(),
                            line: Some(line),
                            message: format!(
                                "item {} rev {} differs from {}:{}; the later line is shown",
                                item.id, item.rev, current.path, current.line
                            ),
                            item_id: Some(item.id.clone()),
                        });
                    }
                    if item.rev >= current.item.rev {
                        let revisions = current.revisions;
                        *current = Winner {
                            item,
                            at,
                            raw,
                            path: path.to_string(),
                            line,
                            revisions,
                        };
                    }
                }
            }
        }
        files.push(file);
    }

    let mut superseded_by: HashMap<String, Vec<String>> = HashMap::new();
    for winner in winners.values() {
        if let Some(target) = &winner.item.supersedes {
            superseded_by
                .entry(target.clone())
                .or_default()
                .push(winner.item.id.clone());
        }
    }
    for (target, by) in &superseded_by {
        if !winners.contains_key(target) {
            for id in by {
                let winner = &winners[id];
                problems.push(Problem {
                    path: winner.path.clone(),
                    line: Some(winner.line),
                    message: format!("item {id} supersedes {target}, which is not in the logs"),
                    item_id: Some(id.clone()),
                });
            }
        }
    }

    let mut by_topic: BTreeMap<(String, String), Vec<Timed<FoldedItem>>> = BTreeMap::new();
    for (id, winner) in winners {
        let mut by = superseded_by.remove(&id).unwrap_or_default();
        by.sort();
        by_topic
            .entry((winner.item.project.clone(), winner.item.topic.id.clone()))
            .or_default()
            .push((
                winner.at,
                FoldedItem {
                    item: winner.item,
                    path: winner.path,
                    line: winner.line,
                    revisions: winner.revisions,
                    superseded_by: by,
                },
            ));
    }

    let mut projects: BTreeMap<String, Vec<Timed<TopicFold>>> = BTreeMap::new();
    for ((project, topic_id), mut items) in by_topic {
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.item.id.cmp(&b.1.item.id)));
        let first = items.first().map(|(_, item)| item.item.at.clone());
        let (last_time, last) = items
            .last()
            .map(|(at, item)| (*at, item.item.at.clone()))
            .expect("a topic has at least one item");
        let title = items
            .iter()
            .rev()
            .find_map(|(_, item)| item.item.topic.title.clone());
        let open: Vec<_> = items
            .iter()
            .filter(|(_, item)| item.item.status == Status::Open)
            .collect();
        let topic = TopicFold {
            id: topic_id,
            title,
            first_at: first.unwrap_or_default(),
            last_at: last,
            open: open.len(),
            blocking_open: open.iter().filter(|(_, item)| item.item.blocking).count(),
            items: items.into_iter().map(|(_, item)| item).collect(),
        };
        projects
            .entry(project)
            .or_default()
            .push((last_time, topic));
    }
    let projects = projects
        .into_iter()
        .map(|(project, mut topics)| {
            topics.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
            ProjectFold {
                project,
                topics: topics.into_iter().map(|(_, topic)| topic).collect(),
            }
        })
        .collect();

    Fold {
        files,
        projects,
        problems,
    }
}

type Parsed = (Item, DateTime<FixedOffset>, serde_json::Value);

/// A bad line's message, and its item's `id` when that much could be read.
fn parse_line(bytes: &[u8]) -> Result<Parsed, (String, Option<String>)> {
    let text = std::str::from_utf8(bytes).map_err(|_| ("not UTF-8".to_string(), None))?;
    let raw: serde_json::Value =
        serde_json::from_str(text).map_err(|error| (one_line(&error), None))?;
    let id = raw
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| is_ulid(id))
        .map(str::to_owned);
    check_line(&raw)
        .map(|(item, at)| (item, at, raw))
        .map_err(|message| (message, id))
}

fn check_line(raw: &serde_json::Value) -> Result<(Item, DateTime<FixedOffset>), String> {
    if let Some(schema) = raw.get("schema").and_then(serde_json::Value::as_str) {
        if schema != ITEMS_SCHEMA {
            return Err(format!("unsupported schema {schema}"));
        }
    }
    let mut keyed = raw.clone();
    let options_problem = key_options(&mut keyed);
    let mut item = Item::deserialize(&keyed).map_err(|error| one_line(&error))?;
    item.options_problem = options_problem;
    if !is_ulid(&item.id) {
        return Err(format!("id {} is not a ULID", item.id));
    }
    if item.rev == 0 {
        return Err("rev must be at least 1".into());
    }
    let at = DateTime::parse_from_rfc3339(&item.at).map_err(|_| "at is not RFC 3339")?;
    if item.project.trim().is_empty() {
        return Err("project is empty".into());
    }
    if item.topic.id.trim().is_empty() {
        return Err("topic.id is empty".into());
    }
    if let Some(target) = &item.supersedes {
        if !is_ulid(target) {
            return Err(format!("supersedes {target} is not a ULID"));
        }
        if *target == item.id {
            return Err("item supersedes itself".into());
        }
    }
    Ok((item, at))
}

/// The key an option without one gets: its position, `a`, `b`, … as the
/// overseer keys them, then `27`, `28`, … past `z`.
fn position_key(index: usize) -> String {
    match u8::try_from(index) {
        Ok(index) if index < 26 => char::from(b'a' + index).to_string(),
        _ => (index + 1).to_string(),
    }
}

/// Gives options written without a `key` their position key, in place, so a
/// line the overseer wrote without keys still reads (#4146; the keys are only
/// shown, answers name an option by its position). Returns why the options
/// cannot be keyed safely: then the item stays visible but read-only. The
/// options are cleared when they are not a list of labelled objects, and kept
/// for display when a position key collides with a written one.
fn key_options(raw: &mut serde_json::Value) -> Option<String> {
    let options = raw.get_mut("options")?;
    if options.is_null() {
        return None;
    }
    let Some(list) = options.as_array_mut() else {
        *options = serde_json::Value::Array(Vec::new());
        return Some("options are not a list".into());
    };
    let mut derived = false;
    for (index, option) in list.iter_mut().enumerate() {
        let Some(fields) = option.as_object_mut() else {
            list.clear();
            return Some(format!("option {} is not an object", index + 1));
        };
        if fields
            .get("label")
            .and_then(serde_json::Value::as_str)
            .is_none_or(|label| label.trim().is_empty())
        {
            list.clear();
            return Some(format!("option {} has no label", index + 1));
        }
        let written = fields
            .get("key")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|key| !key.trim().is_empty());
        if !written {
            if fields
                .get("key")
                .is_some_and(|key| !key.is_null() && !key.is_string())
            {
                list.clear();
                return Some(format!("option {} has a key that is not text", index + 1));
            }
            fields.insert("key".into(), position_key(index).into());
            derived = true;
        }
    }
    if derived {
        let mut seen = std::collections::HashSet::new();
        for option in list.iter() {
            let key = option["key"].as_str().unwrap_or_default();
            if !seen.insert(key.to_owned()) {
                return Some(format!(
                    "options without a key cannot be keyed: key {key} is used twice"
                ));
            }
        }
    }
    None
}

fn is_ulid(id: &str) -> bool {
    id.len() == 26
        && id.bytes().all(|byte| {
            byte.is_ascii_digit() || (byte.is_ascii_uppercase() && !b"ILOU".contains(&byte))
        })
}

/// `…/ops/items/YYYY-MM.jsonl` files, sorted, without following symlinks.
fn find_logs(vault_root: &Path, problems: &mut Vec<Problem>) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let walker = walkdir::WalkDir::new(vault_root)
        .max_depth(MAX_WALK_DEPTH)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0 || !entry.file_name().to_string_lossy().starts_with('.')
        });
    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                // Unreadable directories elsewhere in the vault are not ours to
                // report unless they are where logs live.
                let gone = error
                    .io_error()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
                if let Some(path) = error.path().filter(|path| {
                    in_items_dir(path, true) || leads_to_logs(vault_root, path, gone)
                }) {
                    let rel = relative(vault_root, path);
                    problems.push(Problem {
                        path: if rel.is_empty() { ".".into() } else { rel },
                        line: None,
                        message: one_line(&error),
                        item_id: None,
                    });
                }
                continue;
            }
        };
        let path = entry.path();
        let file_type = entry.file_type();
        let is_items_dir = path.file_name().is_some_and(|name| name == "items")
            && path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "ops");
        if file_type.is_symlink() && (is_items_dir || in_items_dir(path, false)) {
            problems.push(Problem {
                path: relative(vault_root, path),
                line: None,
                message: "symlink: not followed".into(),
                item_id: None,
            });
            continue;
        }
        if !file_type.is_file() || !in_items_dir(path, false) {
            continue;
        }
        if !is_log_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        if found.len() == MAX_LOG_FILES {
            problems.push(Problem {
                path: relative(vault_root, path),
                line: None,
                message: format!("more than {MAX_LOG_FILES} item logs; the rest are skipped"),
                item_id: None,
            });
            break;
        }
        found.push(path.to_path_buf());
    }
    found
}

/// Whether an unreadable directory hides item logs (#4233): the vault itself,
/// `state/<area>/<project>` and its parents, or an `ops` folder. One that was
/// deleted during the walk (`gone`) hides nothing, unless it is the vault.
fn leads_to_logs(vault_root: &Path, path: &Path, gone: bool) -> bool {
    let Ok(rel) = path.strip_prefix(vault_root) else {
        return false;
    };
    rel.as_os_str().is_empty()
        || (!gone
            && (rel.ends_with("ops")
                || (rel.starts_with("state") && rel.components().count() <= 3)))
}

/// Whether `path` sits directly in an `ops/items` directory (or is one).
fn in_items_dir(path: &Path, or_is: bool) -> bool {
    let dir_is_items = |dir: &Path| {
        dir.file_name().is_some_and(|name| name == "items")
            && dir
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "ops")
    };
    (or_is && dir_is_items(path)) || path.parent().is_some_and(dir_is_items)
}

fn is_log_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 13
        && name.ends_with(".jsonl")
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && matches!(
            &name[5..7],
            "01" | "02" | "03" | "04" | "05" | "06" | "07" | "08" | "09" | "10" | "11" | "12"
        )
}

fn read_bounded(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|error| one_line(&error))?;
    if meta.file_type().is_symlink() {
        return Err("symlink: not followed".into());
    }
    if meta.len() > cap {
        return Err(format!("exceeds {} MiB", cap / (1024 * 1024)));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|handle| handle.take(cap + 1).read_to_end(&mut bytes))
        .map_err(|error| one_line(&error))?;
    if bytes.len() as u64 > cap {
        return Err(format!("exceeds {} MiB", cap / (1024 * 1024)));
    }
    Ok(bytes)
}

fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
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
mod tests;
