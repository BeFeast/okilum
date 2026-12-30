//! Read-only access to the vault's self-description.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub use okilum_write_authority::vault_descriptor::{
    parse, read_bytes, Lifecycle, ARCHIVE_MARKER, DIRECTORY, FILE,
};

pub fn path(root: &Path) -> PathBuf {
    root.join(DIRECTORY).join(FILE)
}

pub fn read(root: &Path) -> Option<Value> {
    parse(&read_bytes(root).ok()??).ok()
}

/// Read the optional start note independently of the other descriptor fields.
pub fn start_note(root: &Path) -> Option<String> {
    let descriptor = read(root)?;
    let start = descriptor.get("start")?;
    let Some(start) = start.as_object() else {
        diagnostic_error!("Ignoring vault descriptor start: expected an object");
        return None;
    };
    let note = start.get("note")?;
    let target = note
        .as_str()
        .and_then(|note| resolve_start_note(root, note));
    if target.is_none() {
        diagnostic_error!(
            "Ignoring vault descriptor start.note: expected an existing file inside the vault"
        );
    }
    target
}

/// A vault can open its existing root project dashboard on a normal launch.
pub fn start_project_dashboard(root: &Path) -> Option<String> {
    let descriptor = read(root)?;
    let selected = descriptor.get("start")?.get("dashboard")?.as_bool()?;
    selected.then(|| display_name(descriptor.get("name").and_then(Value::as_str), root))
}

fn resolve_start_note(root: &Path, note: &str) -> Option<String> {
    if note.trim().is_empty() || note.contains('\\') || note.chars().any(char::is_control) {
        return None;
    }
    let root = crate::vault::canonical_root(root).ok()?;
    let mut resolved = root.clone();
    for part in note.split('/') {
        if !matches!(
            Path::new(part).components().next(),
            Some(Component::Normal(_))
        ) || matches!(part.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
            || (cfg!(windows) && part.contains(':'))
        {
            return None;
        }
        // Check each prefix so an outside directory cannot link back into the vault.
        resolved = crate::vault::canonical_root(&resolved.join(part)).ok()?;
        if !resolved.starts_with(&root) {
            return None;
        }
    }
    let relative = resolved.strip_prefix(root).ok()?;
    relative.to_str()?;
    resolved
        .is_file()
        .then(|| crate::vault::note_path(relative))
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Layout {
    pub schema_version: u32,
    pub managed_by: String,
    pub contract: String,
    pub roots: Roots,
    pub domains: Vec<Domain>,
    pub generated_at: String,
    /// Optional explicit placement for pasted attachments.
    pub attachments: Option<String>,
    /// Optional explicit folder for daily notes.
    pub daily_notes: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nested_roots")]
    pub nested_roots: Vec<NestedRoot>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct NestedRoot {
    pub path: String,
    pub kind: NestedKind,
    pub tree_sha256: String,
    pub files: u64,
    pub name: Option<String>,
}

fn deserialize_nested_roots<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<NestedRoot>, D::Error> {
    let Value::Array(entries) = Value::deserialize(deserializer)? else {
        diagnostic_error!("Ignoring vault descriptor nested_roots: expected an array");
        return Ok(Vec::new());
    };
    let mut paths = std::collections::BTreeSet::new();
    let mut roots = Vec::new();
    for (index, entry) in entries.into_iter().enumerate() {
        let Ok(entry) = serde_json::from_value::<NestedRoot>(entry) else {
            diagnostic_error!("Ignoring malformed vault descriptor nested_roots[{index}]");
            continue;
        };
        if !entry.path.contains(['\\', '\0'])
            && entry
                .path
                .split('/')
                .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
            && Path::new(&entry.path)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            && entry.tree_sha256.len() == 64
            && entry
                .tree_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && paths.insert(entry.path.clone())
        {
            roots.push(entry);
        } else {
            diagnostic_error!(
                "Ignoring invalid or duplicate vault descriptor nested_roots[{index}]"
            );
        }
    }
    Ok(roots)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NestedKind {
    Vault,
    Unit,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum NestedBoundary {
    Vault(String),
    Unit,
}

pub type NestedBoundaries = BTreeMap<String, NestedBoundary>;

/// Match a case variant only when both spellings reach the same folder.
/// Ordinary names and vaults with no declarations need no filesystem probe.
pub(crate) fn boundary_at<'a>(
    root: &Path,
    boundaries: &'a NestedBoundaries,
    relative: &str,
) -> Option<(&'a String, &'a NestedBoundary)> {
    boundaries.get_key_value(relative).or_else(|| {
        if boundaries.is_empty() {
            return None;
        }
        let lower = relative.to_lowercase();
        boundaries.iter().find(|(path, _)| {
            path.to_lowercase() == lower && same_directory(&root.join(path), &root.join(relative))
        })
    })
}

fn same_directory(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (Ok(left), Ok(right)) = (std::fs::metadata(left), std::fs::metadata(right)) else {
            return false;
        };
        left.is_dir() && right.is_dir() && (left.dev(), left.ino()) == (right.dev(), right.ino())
    }
    #[cfg(not(unix))]
    {
        left.canonicalize().ok().is_some_and(|left| {
            left.is_dir() && right.canonicalize().is_ok_and(|right| left == right)
        })
    }
}

pub(crate) fn declared_boundaries(root: &Path) -> NestedBoundaries {
    let LayoutState::Managed(layout) = LayoutState::load(root) else {
        return BTreeMap::new();
    };
    layout
        .nested_roots
        .iter()
        .map(|entry| {
            let boundary = match entry.kind {
                NestedKind::Vault => NestedBoundary::Vault(display_name(
                    entry.name.as_deref(),
                    Path::new(&entry.path),
                )),
                NestedKind::Unit => NestedBoundary::Unit,
            };
            (entry.path.clone(), boundary)
        })
        .collect()
}

pub fn boundary_marker(directory: &Path) -> bool {
    path(directory).is_file() || directory.join(".obsidian").is_dir()
}

pub fn marked_boundary(directory: &Path) -> Option<NestedBoundary> {
    boundary_marker(directory).then(|| NestedBoundary::Vault(own_name(directory)))
}

/// The name a nested vault shows: its own `vault.json` name, else the folder.
pub fn own_name(directory: &Path) -> String {
    let descriptor = read(directory);
    let name = descriptor
        .as_ref()
        .and_then(|descriptor| descriptor.get("name")?.as_str());
    display_name(name, directory)
}

/// A blank or whitespace-only name counts as absent: show the folder name.
fn display_name(name: Option<&str>, directory: &Path) -> String {
    name.filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| folder_name(directory))
}

fn folder_name(directory: &Path) -> String {
    directory
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Roots {
    pub inbox: String,
    pub sources: String,
    pub knowledge: String,
    pub state: String,
    pub log: String,
    pub views: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Domain {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ContextId<'a> {
    pub domain: &'a str,
    pub name: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextLayer {
    State,
    Log,
}

#[derive(Clone, Copy, Debug)]
pub struct ContextPath<'a> {
    pub id: ContextId<'a>,
    pub layer: ContextLayer,
    pub kind: Option<&'a str>,
}

impl ContextPath<'_> {
    pub fn is_final(&self) -> bool {
        self.layer == ContextLayer::Log && self.kind == Some("final")
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub enum LayoutState {
    #[default]
    Legacy,
    Managed(Box<Layout>),
    Unsupported,
}

impl LayoutState {
    pub fn load(root: &Path) -> Self {
        let mut descriptor = match read_bytes(root) {
            Ok(None) => return Self::Legacy,
            Ok(Some(bytes)) => match parse(&bytes) {
                Ok(Value::Object(descriptor)) => descriptor,
                _ => return Self::Unsupported,
            },
            Err(_) => return Self::Unsupported,
        };
        let Some(value) = descriptor.remove("layout") else {
            return Self::Legacy;
        };
        serde_json::from_value::<Layout>(value)
            .ok()
            .filter(Layout::valid)
            .map_or(Self::Unsupported, |layout| Self::Managed(Box::new(layout)))
    }
}

impl Layout {
    fn valid(&self) -> bool {
        if self.schema_version != 1
            || self.managed_by != "gardener"
            || self.contract != "@Schema/layout.yaml"
            || !self.generated_at.ends_with('Z')
            || !matches!(self.generated_at.as_bytes().get(10), Some(b'T' | b't'))
            || chrono::DateTime::parse_from_rfc3339(&self.generated_at).is_err()
            || !self.roots.all().into_iter().all(relative)
        {
            return false;
        }
        let mut ids = std::collections::BTreeSet::new();
        let mut paths = std::collections::BTreeSet::new();
        self.domains.iter().all(|domain| {
            domain.id.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            }) && !domain.name.trim().is_empty()
                && relative(&domain.path)
                && suffix(&domain.path, &self.roots.state).is_some_and(relative)
                && ids.insert(&domain.id)
                && paths.insert(&domain.path)
        })
    }

    pub fn context<'a>(&'a self, path: &'a str) -> Option<ContextPath<'a>> {
        for domain in &self.domains {
            if let Some(relative) = suffix(path, &domain.path) {
                let (name, rest) = relative.split_once('/').unwrap_or((relative, ""));
                let name = if rest.is_empty() {
                    name.strip_suffix(".md").unwrap_or(name)
                } else {
                    name
                };
                if !name.is_empty() && !name.starts_with('@') {
                    return Some(ContextPath {
                        id: ContextId {
                            domain: &domain.id,
                            name,
                        },
                        layer: ContextLayer::State,
                        kind: None,
                    });
                }
            }
        }
        let relative = suffix(path, &self.roots.log)?;
        let (domain, relative) = relative.split_once('/')?;
        let id = self.domains.iter().find(|entry| entry.id == domain)?;
        let (name, rest) = relative.split_once('/').unwrap_or((relative, ""));
        if name.is_empty() {
            return None;
        }
        Some(ContextPath {
            id: ContextId {
                domain: &id.id,
                name,
            },
            layer: ContextLayer::Log,
            kind: rest.split('/').next().filter(|kind| !kind.is_empty()),
        })
    }

    pub fn area_for_path(&self, path: &str) -> Option<&str> {
        let mut matches = self.domains.iter().filter(|domain| {
            within(path, &domain.path)
                || suffix(path, &self.roots.log).and_then(|path| path.split('/').next())
                    == Some(domain.id.as_str())
        });
        let domain = matches.next()?;
        matches.next().is_none().then_some(domain.name.as_str())
    }
}

impl Roots {
    fn all(&self) -> [&str; 6] {
        [
            &self.inbox,
            &self.sources,
            &self.knowledge,
            &self.state,
            &self.log,
            &self.views,
        ]
    }
}

pub(crate) fn within(path: &str, folder: &str) -> bool {
    path == folder || suffix(path, folder).is_some()
}

pub(crate) fn suffix<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    path.strip_prefix(folder)?.strip_prefix('/')
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '{', '}'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && matches!(
                    Path::new(part).components().next(),
                    Some(Component::Normal(_))
                )
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Successor {
    pub vault_id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathMap {
    pub note: String,
    pub command: Option<String>,
    pub mcp_tool: Option<String>,
}

impl PathMap {
    /// Path of the sibling JSONL lookup file relative to the successor vault.
    pub fn jsonl_path(&self) -> String {
        if let Some(stem) = self.note.strip_suffix(".md") {
            format!("{stem}.jsonl")
        } else {
            format!("{}.jsonl", self.note)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ArchiveState {
    #[default]
    Active,
    Archive {
        successor: Option<Successor>,
        path_map: Option<PathMap>,
    },
    Uncertain,
}

impl ArchiveState {
    pub fn load(root: &Path) -> Self {
        Self::load_refresh(root).0
    }

    /// Load archive state together with whether `.okilum/vault.json` explicitly
    /// declared a valid active lifecycle (which is required to clear a sticky
    /// archive guard during an open session).
    pub fn load_refresh(root: &Path) -> (Self, bool) {
        let marker_archive = match std::fs::symlink_metadata(root.join(ARCHIVE_MARKER)) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => return (Self::Uncertain, false),
        };
        let descriptor = match read_bytes(root) {
            Ok(None) => {
                return if marker_archive {
                    (
                        Self::Archive {
                            successor: None,
                            path_map: None,
                        },
                        false,
                    )
                } else {
                    (Self::Active, false)
                };
            }
            Ok(Some(bytes)) => match parse(&bytes) {
                Ok(Value::Object(descriptor)) => descriptor,
                _ => {
                    return if marker_archive {
                        (
                            Self::Archive {
                                successor: None,
                                path_map: None,
                            },
                            false,
                        )
                    } else {
                        (Self::Uncertain, false)
                    };
                }
            },
            Err(_) => {
                return if marker_archive {
                    (
                        Self::Archive {
                            successor: None,
                            path_map: None,
                        },
                        false,
                    )
                } else {
                    (Self::Uncertain, false)
                };
            }
        };
        let Some(lifecycle_value) = descriptor.get("lifecycle") else {
            return if marker_archive {
                (
                    Self::Archive {
                        successor: None,
                        path_map: None,
                    },
                    false,
                )
            } else {
                (Self::Active, false)
            };
        };
        let Some(lifecycle) = lifecycle_value.as_object() else {
            return if marker_archive {
                (
                    Self::Archive {
                        successor: None,
                        path_map: None,
                    },
                    false,
                )
            } else {
                (Self::Uncertain, false)
            };
        };
        let state = lifecycle.get("state").and_then(Value::as_str);
        let mode = lifecycle.get("mode").and_then(Value::as_str);
        let read_only = lifecycle.get("read_only");
        let is_archive = marker_archive
            || state == Some("archive")
            || mode == Some("archive")
            || read_only == Some(&Value::Bool(true));
        if is_archive {
            let own_id = crate::vault_link_identity::read(root).ok().flatten();
            let successor = parse_successor(lifecycle.get("successor"), own_id.as_deref());
            let path_map = parse_path_map(lifecycle.get("path_map"));
            return (
                Self::Archive {
                    successor,
                    path_map,
                },
                false,
            );
        }
        if state == Some("active")
            && matches!(read_only, None | Some(Value::Bool(false)))
            && !lifecycle.contains_key("successor")
            && !lifecycle.contains_key("path_map")
        {
            (Self::Active, true)
        } else {
            (Self::Uncertain, false)
        }
    }

    /// Sticky refresh rule: during an open session, a transient unreadable or
    /// missing replacement retains an observed archive guard. Only an explicit
    /// valid active state clears it.
    pub fn merge_refresh(&self, next: Self, explicit_active: bool) -> Self {
        match (self, next) {
            (_, next @ Self::Archive { .. }) => next,
            (Self::Archive { .. }, Self::Active) if explicit_active => Self::Active,
            (current @ Self::Archive { .. }, _) => current.clone(),
            (_, next) => next,
        }
    }

    pub fn is_archive(&self) -> bool {
        matches!(self, Self::Archive { .. })
    }

    pub fn successor(&self) -> Option<&Successor> {
        match self {
            Self::Archive { successor, .. } => successor.as_ref(),
            _ => None,
        }
    }

    pub fn path_map(&self) -> Option<&PathMap> {
        match self {
            Self::Archive { path_map, .. } => path_map.as_ref(),
            _ => None,
        }
    }
}

fn parse_successor(value: Option<&Value>, own_id: Option<&str>) -> Option<Successor> {
    let object = value?.as_object()?;
    let vault_id = object.get("vault_id")?.as_str()?;
    let parsed = uuid::Uuid::parse_str(vault_id).ok()?;
    if parsed.to_string() != vault_id {
        return None;
    }
    if own_id == Some(vault_id) {
        return None;
    }
    let name = object.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    Some(Successor {
        vault_id: vault_id.to_owned(),
        name: name.to_owned(),
    })
}

fn parse_path_map(value: Option<&Value>) -> Option<PathMap> {
    let object = value?.as_object()?;
    let note = object.get("note")?.as_str()?;
    if !relative(note) || !note.ends_with(".md") {
        return None;
    }
    let command = match object.get("command") {
        None => None,
        Some(Value::String(command)) if command == "brain where" => Some(command.clone()),
        Some(_) => return None,
    };
    let mcp_tool = match object.get("mcp_tool") {
        None => None,
        Some(Value::String(tool)) if tool == "brain_where" => Some(tool.clone()),
        Some(_) => return None,
    };
    if command.is_none() && mcp_tool.is_none() {
        return None;
    }
    Some(PathMap {
        note: note.to_owned(),
        command,
        mcp_tool,
    })
}

/// True when `directory` carries an exact root-level `.okilum/vault.json`
/// JSON object or a valid `.okilum/link-identity.json`. A bare `.okilum/`
/// folder or Syncthing conflict copy does not qualify. Never writes.
pub fn has_vault_marker(directory: &Path) -> bool {
    let has_descriptor = read_bytes(directory)
        .ok()
        .flatten()
        .is_some_and(|bytes| matches!(parse(&bytes), Ok(Value::Object(_))));
    if has_descriptor {
        return true;
    }
    crate::vault_link_identity::read(directory)
        .ok()
        .flatten()
        .is_some()
}

/// Walk ancestors of `file_or_dir` upward (without enumerating descendants)
/// to find an enclosing marked vault root. For nested marked roots, prefers
/// the innermost explicitly known root, else the innermost valid marker.
pub fn find_enclosing_marked_vault(file_or_dir: &Path, known_roots: &[PathBuf]) -> Option<PathBuf> {
    let canonical = file_or_dir
        .canonicalize()
        .unwrap_or_else(|_| file_or_dir.to_path_buf());
    let start = if canonical.is_file() {
        canonical.parent()?
    } else {
        canonical.as_path()
    };
    let marked: Vec<PathBuf> = start
        .ancestors()
        .filter(|dir| has_vault_marker(dir))
        .map(Path::to_path_buf)
        .collect();
    if marked.is_empty() {
        return None;
    }
    if !known_roots.is_empty() {
        let canonical_known: Vec<PathBuf> = known_roots
            .iter()
            .map(|root| root.canonicalize().unwrap_or_else(|_| root.clone()))
            .collect();
        if let Some(known) = marked
            .iter()
            .find(|candidate| canonical_known.iter().any(|root| root == *candidate))
        {
            return Some(known.clone());
        }
    }
    marked.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_note_is_optional_and_leaves_descriptor_extensions_intact() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir(root.join(DIRECTORY)).unwrap();
        std::fs::create_dir(root.join("Daily")).unwrap();
        std::fs::write(root.join("Daily/Feed.md"), "# Feed").unwrap();
        assert_eq!(start_note(root), None);
        std::fs::write(path(root), r#"{"name":"Example","start":{}}"#).unwrap();
        assert_eq!(start_note(root), None);

        let bytes = br#"{"name":"Example","start":{"note":"Daily/Feed.md","future":true},"extension":{"extra":1}}"#;
        std::fs::write(path(root), bytes).unwrap();
        assert_eq!(start_note(root).as_deref(), Some("Daily/Feed.md"));
        assert_eq!(std::fs::read(path(root)).unwrap(), bytes);
        let descriptor = read(root).unwrap();
        assert_eq!(descriptor["start"]["future"], true);
        assert_eq!(descriptor["extension"]["extra"], 1);
    }

    #[test]
    fn invalid_start_note_does_not_hide_other_descriptor_fields() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir(root.join(DIRECTORY)).unwrap();
        std::fs::create_dir(root.join("Daily")).unwrap();
        std::fs::write(root.join("Feed.md"), "# Feed").unwrap();
        for start in [
            serde_json::json!(null),
            serde_json::json!([]),
            serde_json::json!("Feed.md"),
            serde_json::json!({"note": false}),
            serde_json::json!({"note": null}),
        ]
        .into_iter()
        .chain(
            [
                "",
                " ",
                "/Feed.md",
                "./Feed.md",
                "Daily/../Feed.md",
                "Daily/./Feed.md",
                "Daily//Feed.md",
                r"Daily\Feed.md",
                "C:Feed.md",
                "C:/Feed.md",
                "Feed\n.md",
                "Daily",
                "Missing.md",
            ]
            .map(|note| serde_json::json!({"note": note})),
        ) {
            let descriptor = serde_json::json!({"start": start, "name": "Example"});
            std::fs::write(path(root), descriptor.to_string()).unwrap();
            assert_eq!(start_note(root), None, "{start}");
            assert_eq!(own_name(root), "Example");
        }
    }

    #[cfg(unix)]
    #[test]
    fn start_note_rejects_symlink_escapes_and_resolves_local_aliases() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir(root.join(DIRECTORY)).unwrap();
        std::fs::write(root.join("Feed.md"), "# Feed").unwrap();
        std::fs::write(outside.path().join("Other.md"), "# Other").unwrap();
        symlink("Feed.md", root.join("Alias.md")).unwrap();
        symlink(outside.path().join("Other.md"), root.join("Escape.md")).unwrap();
        symlink(outside.path(), root.join("Outside")).unwrap();
        symlink(root, outside.path().join("Back")).unwrap();
        for (note, expected) in [
            ("Alias.md", Some("Feed.md")),
            ("Escape.md", None),
            ("Outside/Other.md", None),
            ("Outside/Back/Feed.md", None),
        ] {
            let descriptor = serde_json::json!({"start": {"note": note}});
            std::fs::write(path(root), descriptor.to_string()).unwrap();
            assert_eq!(start_note(root).as_deref(), expected, "{note}");
        }
    }

    #[test]
    fn vd4_review_malformed_nested_entries_preserve_the_layout_and_valid_roots() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(DIRECTORY)).unwrap();
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/lifecycle-vault");
        let mut descriptor = read(&fixture).unwrap();
        let hash = "0".repeat(64);
        let valid = serde_json::json!({"path":"Vault","kind":"vault","tree_sha256":hash,"files":1,"name":""});
        descriptor["layout"]["nested_roots"] = serde_json::json!([
            {"path":"Unknown","kind":"submodule","tree_sha256":hash,"files":3},
            {"path":"../bad","kind":"unit","tree_sha256":hash,"files":0},
            {"path":"Wrong hash","kind":"vault","tree_sha256":"bad","files":3},
            valid,
            {"path":"Vault","kind":"unit","tree_sha256":hash,"files":2},
            {"path":"Unit","kind":"unit","tree_sha256":hash,"files":0}
        ]);
        std::fs::write(path(root.path()), serde_json::to_vec(&descriptor).unwrap()).unwrap();
        let LayoutState::Managed(layout) = LayoutState::load(root.path()) else {
            panic!("Malformed nested entries must not disable the layout");
        };
        assert_eq!(layout.roots.state, "state");
        assert_eq!(layout.nested_roots.len(), 2);
        assert_eq!(layout.nested_roots[0].name.as_deref(), Some(""));
        assert_eq!(layout.nested_roots[1].kind, NestedKind::Unit);

        descriptor["layout"]["nested_roots"] = serde_json::json!({"wrong":"shape"});
        std::fs::write(path(root.path()), serde_json::to_vec(&descriptor).unwrap()).unwrap();
        let LayoutState::Managed(layout) = LayoutState::load(root.path()) else {
            panic!("A malformed optional field must not disable the layout");
        };
        assert!(layout.nested_roots.is_empty());
    }

    #[test]
    fn vd4_review_blank_nested_names_show_the_folder_name() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(DIRECTORY)).unwrap();
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/lifecycle-vault");
        let mut descriptor = read(&fixture).unwrap();
        let hash = "0".repeat(64);
        descriptor["layout"]["nested_roots"] = serde_json::json!([
            {"path":"Blank","kind":"vault","name":"","tree_sha256":hash,"files":1},
            {"path":"Deep/Spaced","kind":"vault","name":"  ","tree_sha256":hash,"files":1},
            {"path":"Named","kind":"vault","name":"Team","tree_sha256":hash,"files":1}
        ]);
        std::fs::write(path(root.path()), serde_json::to_vec(&descriptor).unwrap()).unwrap();
        let boundaries = declared_boundaries(root.path());
        assert_eq!(boundaries["Blank"], NestedBoundary::Vault("Blank".into()));
        assert_eq!(
            boundaries["Deep/Spaced"],
            NestedBoundary::Vault("Spaced".into())
        );
        assert_eq!(boundaries["Named"], NestedBoundary::Vault("Team".into()));

        let nested = root.path().join("Own");
        std::fs::create_dir_all(nested.join(DIRECTORY)).unwrap();
        std::fs::write(path(&nested), r#"{"name":" \t "}"#).unwrap();
        assert_eq!(
            marked_boundary(&nested),
            Some(NestedBoundary::Vault("Own".into()))
        );
    }

    #[test]
    fn migration_review_layout_requires_schema_fields() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(DIRECTORY)).unwrap();
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/lifecycle-vault");
        let valid = read(&fixture).unwrap();
        for (pointer, invalid) in [
            ("/layout/domains", None),
            ("/layout/generated_at", None),
            ("/layout/contract", Some(serde_json::json!("layout.yaml"))),
            (
                "/layout/generated_at",
                Some(serde_json::json!("2026-02-31T08:00:00Z")),
            ),
            (
                "/layout/generated_at",
                Some(serde_json::json!("2026-01-01T08:00:00+00:00")),
            ),
            (
                "/layout/generated_at",
                Some(serde_json::json!("2026-01-01 08:00:00Z")),
            ),
            ("/layout/domains/0/id", Some(serde_json::json!("Dev--team"))),
        ] {
            let mut descriptor = valid.clone();
            if let Some(invalid) = invalid {
                *descriptor.pointer_mut(pointer).unwrap() = invalid;
            } else {
                let key = pointer.rsplit('/').next().unwrap();
                descriptor["layout"].as_object_mut().unwrap().remove(key);
            }
            std::fs::write(path(root.path()), serde_json::to_vec(&descriptor).unwrap()).unwrap();
            assert!(
                matches!(LayoutState::load(root.path()), LayoutState::Unsupported),
                "{pointer}"
            );
        }
        assert!(matches!(
            LayoutState::load(&fixture),
            LayoutState::Managed(_)
        ));
    }

    #[test]
    fn layout_is_independent_of_name_and_unknown_fields() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(DIRECTORY)).unwrap();
        let path = path(root.path());
        std::fs::write(&path, r#"{"name":"Old","other":true}"#).unwrap();
        assert!(matches!(
            LayoutState::load(root.path()),
            LayoutState::Legacy
        ));

        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/lifecycle-vault");
        let mut descriptor = read(&fixture).unwrap();
        descriptor["name"] = Value::Bool(false);
        descriptor["layout"]["extension"] = Value::Bool(true);
        let bytes = serde_json::to_vec(&descriptor).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let LayoutState::Managed(layout) = LayoutState::load(root.path()) else {
            panic!("expected a supported layout");
        };
        assert_eq!(
            layout.area_for_path("state/health/sleep/Plan.md"),
            Some("Health")
        );
        assert_eq!(
            layout.area_for_path("log/health/sleep/reports/Plan.md"),
            Some("Health")
        );
        assert_eq!(layout.area_for_path("state/healthier/sleep/Plan.md"), None);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        for roots in [serde_json::json!("../notes"), serde_json::json!(false)] {
            descriptor["layout"]["roots"]["state"] = roots;
            std::fs::write(&path, serde_json::to_vec(&descriptor).unwrap()).unwrap();
            assert!(matches!(
                LayoutState::load(root.path()),
                LayoutState::Unsupported
            ));
        }
    }

    #[test]
    fn archive_state_reads_lifecycle_and_marker_and_retains_sticky_guard() {
        let root = tempfile::tempdir().unwrap();
        let vault = root.path();
        assert_eq!(ArchiveState::load(vault), ArchiveState::Active);

        // .brain-read-only alone activates archive mode.
        std::fs::write(vault.join(ARCHIVE_MARKER), "").unwrap();
        assert!(ArchiveState::load(vault).is_archive());
        assert!(ArchiveState::load(vault).successor().is_none());

        // Full archive descriptor with successor and path_map.
        std::fs::create_dir_all(vault.join(DIRECTORY)).unwrap();
        let successor_id = "550e8400-e29b-41d4-a716-446655440000";
        std::fs::write(
            path(vault),
            serde_json::json!({
                "version": 1,
                "name": "Brain archive",
                "lifecycle": {
                    "state": "archive",
                    "read_only": true,
                    "successor": {"vault_id": successor_id, "name": " Main Brain "},
                    "path_map": {"command": "brain where", "note": "@views/path-map.md"}
                }
            })
            .to_string(),
        )
        .unwrap();
        let loaded = ArchiveState::load(vault);
        assert!(loaded.is_archive());
        assert_eq!(
            loaded.successor(),
            Some(&Successor {
                vault_id: successor_id.into(),
                name: "Main Brain".into(),
            })
        );
        assert_eq!(
            loaded.path_map().map(PathMap::jsonl_path).as_deref(),
            Some("@views/path-map.jsonl")
        );

        // lifecycle.mode == "archive" is also honoured.
        std::fs::remove_file(vault.join(ARCHIVE_MARKER)).unwrap();
        std::fs::write(
            path(vault),
            r#"{"lifecycle":{"mode":"archive","read_only":true}}"#,
        )
        .unwrap();
        assert!(ArchiveState::load(vault).is_archive());

        // Sticky guard: transient missing or unreadable vault.json retains Archive.
        std::fs::remove_file(path(vault)).unwrap();
        let (missing, explicit) = ArchiveState::load_refresh(vault);
        assert!(!explicit);
        assert!(loaded.merge_refresh(missing, explicit).is_archive());

        std::fs::write(path(vault), "not json").unwrap();
        let (corrupt, explicit) = ArchiveState::load_refresh(vault);
        assert!(!explicit);
        assert!(loaded.merge_refresh(corrupt, explicit).is_archive());

        // Explicit valid active state clears the sticky archive guard.
        std::fs::write(path(vault), r#"{"lifecycle":{"state":"active"}}"#).unwrap();
        let (active, explicit) = ArchiveState::load_refresh(vault);
        assert!(explicit);
        assert_eq!(loaded.merge_refresh(active, explicit), ArchiveState::Active);
    }
}
