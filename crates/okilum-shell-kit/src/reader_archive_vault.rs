//! Read-only archive UI labels, successor note lookup, and path-map helpers (VD2).
use crate::{reader_history::resolve_known_vault_roots, vault_name};
use gpui::Global;
use okilum_core::vault::{canonical_root, note_path};
use okilum_core::vault_descriptor::{
    find_enclosing_marked_vault, ArchiveState, PathMap, Successor,
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

const MAX_MAP_BYTES: u64 = 64 * 1024 * 1024;

/// Copy rule (Oleg 24.11): UI copy always says generic "vault"; a vault's name
/// appears only as quoted data.
pub const READ_ONLY_ARCHIVE_LABEL: &str = "Read-only archive";

pub fn open_in_vault_label(name: &str) -> String {
    format!("Open in vault \"{name}\"")
}

pub fn locate_vault_label(name: &str) -> String {
    format!("Locate vault \"{name}\"\u{2026}")
}

pub fn open_path_map_label(name: &str) -> String {
    format!("Open path map in vault \"{name}\"")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickViewerVault {
    pub root: PathBuf,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveLookupNotice {
    pub message: String,
    pub path_map: Option<PathMapFallback>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathMapFallback {
    pub successor_root: PathBuf,
    pub expected_vault_id: String,
    pub note: String,
    pub vault_name: String,
}

impl QuickViewerVault {
    pub fn discover(
        target: &Path,
        open_roots: Vec<PathBuf>,
        session_directory: Option<&Path>,
    ) -> Option<Self> {
        let known_roots = resolve_known_vault_roots(open_roots, session_directory);
        let root = find_enclosing_marked_vault(target, &known_roots)?;
        let name = vault_name::read(&root).unwrap_or_else(|| vault_name::folder_name(&root));
        Some(Self { root, name })
    }

    pub fn verify_open(&self, file_path: &Path) -> Result<(PathBuf, Option<String>), String> {
        let root = canonical_root(&self.root)
            .map_err(|_| "The vault folder is no longer accessible.".to_owned())?;
        if !root.is_dir() {
            return Err("The vault folder is no longer accessible.".to_owned());
        }
        let file = canonical_root(file_path)
            .map_err(|_| "The displayed file is no longer accessible.".to_owned())?;
        let relative = file
            .strip_prefix(&root)
            .map_err(|_| "The displayed file is outside that vault.".to_owned())?;
        let note = (!relative.as_os_str().is_empty()).then(|| note_path(relative));
        Ok((root, note))
    }
}

impl PathMapFallback {
    pub fn verify_open(self) -> Result<(PathBuf, String), String> {
        verify_successor_identity(&self.successor_root, &self.expected_vault_id)?;
        let note = verify_target_file(&self.successor_root, &self.note)?;
        Ok((self.successor_root, note))
    }
}

/// Successor vaults explicitly located by the user via "Locate vault …" in this session.
#[derive(Default)]
pub struct LocatedSuccessors(pub BTreeMap<String, PathBuf>);
impl Global for LocatedSuccessors {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SuccessorMatch {
    Found(PathBuf),
    #[default]
    NotFound,
    Ambiguous(Vec<PathBuf>),
}

impl SuccessorMatch {
    pub fn root(&self) -> Option<&Path> {
        match self {
            Self::Found(root) => Some(root),
            _ => None,
        }
    }
}

/// Read the archive descriptor and resolve its successor off the UI thread.
pub fn load_archive_refresh(
    root: &Path,
    open_roots: Vec<PathBuf>,
    session_directory: Option<&Path>,
    located: &BTreeMap<String, PathBuf>,
) -> (ArchiveState, bool, SuccessorMatch) {
    let (state, explicit_active) = ArchiveState::load_refresh(root);
    let successor_match = if let Some(successor) = state.successor() {
        let known_roots = resolve_known_vault_roots(open_roots.clone(), session_directory);
        resolve_successor_root(
            root,
            &successor.vault_id,
            &open_roots,
            &known_roots,
            located.get(&successor.vault_id).map(PathBuf::as_path),
        )
    } else {
        SuccessorMatch::NotFound
    };
    (state, explicit_active, successor_match)
}

pub fn verify_located_successor(chosen: &Path, successor: &Successor) -> Result<PathBuf, String> {
    let canonical = canonical_root(chosen)
        .map_err(|_| "The selected folder could not be opened.".to_owned())?;
    if !canonical.is_dir() {
        return Err("Please select a vault folder.".to_owned());
    }
    let name = &successor.name;
    match okilum_core::vault_link_identity::read(&canonical) {
        Ok(Some(id)) if id == successor.vault_id => Ok(canonical),
        Ok(Some(_)) => Err(format!(
            "That folder does not match vault \"{name}\" (different vault identity).",
        )),
        Ok(None) => Err(format!(
            "That folder has no link identity matching vault \"{name}\".",
        )),
        Err(error) => Err(format!(
            "Cannot read link identity in that folder: {error:#}"
        )),
    }
}

/// Resolve a successor vault strictly by its canonical `vault_id` UUID.
/// Matching display or folder name alone is never sufficient.
pub fn resolve_successor_root(
    archive_root: &Path,
    expected_vault_id: &str,
    open_roots: &[PathBuf],
    known_roots: &[PathBuf],
    located: Option<&Path>,
) -> SuccessorMatch {
    let canonical_archive = archive_root
        .canonicalize()
        .unwrap_or_else(|_| archive_root.to_path_buf());
    let mut matches = BTreeSet::new();
    for candidate in open_roots
        .iter()
        .chain(known_roots.iter())
        .map(PathBuf::as_path)
        .chain(located)
    {
        let Ok(canonical) = candidate.canonicalize() else {
            continue;
        };
        if canonical == canonical_archive || !canonical.is_dir() {
            continue;
        }
        if okilum_core::vault_link_identity::read(&canonical)
            .ok()
            .flatten()
            .as_deref()
            == Some(expected_vault_id)
        {
            matches.insert(canonical);
        }
    }
    match matches.len() {
        0 => SuccessorMatch::NotFound,
        1 => SuccessorMatch::Found(matches.into_iter().next().unwrap()),
        _ => SuccessorMatch::Ambiguous(matches.into_iter().collect()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LookupOutcome {
    Resolved { target: String },
    Retired { reason: Option<String> },
    Ambiguous { candidates: Vec<String> },
    Unresolved,
    Error(String),
}

#[derive(Deserialize)]
struct CliLookupResponse {
    status: String,
    old_path: Option<String>,
    path: Option<String>,
    #[serde(default)]
    candidates: Vec<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct JsonlRow {
    old_path: String,
    new_path: Option<String>,
    #[serde(default)]
    action: String,
    #[serde(default)]
    reason: String,
}

fn checked_path(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    let root = root.canonicalize()?;
    let path = root.join(rel).canonicalize()?;
    anyhow::ensure!(
        path.starts_with(&root),
        okilum_core::note_symlink::OUTSIDE_UNAVAILABLE
    );
    Ok(path)
}

pub fn verify_successor_identity(root: &Path, expected_vault_id: &str) -> Result<(), String> {
    match okilum_core::vault_link_identity::read(root) {
        Ok(Some(id)) if id == expected_vault_id => Ok(()),
        Ok(_) => Err("The successor vault identity no longer matches.".into()),
        Err(error) => Err(format!("Cannot verify successor vault identity: {error:#}")),
    }
}

pub fn verify_target_file(successor_root: &Path, target: &str) -> Result<String, String> {
    if !is_safe_relative(target) {
        return Err("The mapped destination path is invalid.".into());
    }
    let checked = checked_path(successor_root, target).map_err(|_| {
        format!("The mapped note \"{target}\" is outside or missing from the vault.")
    })?;
    if !checked.is_file() {
        return Err(format!(
            "The mapped note \"{target}\" does not exist in the vault."
        ));
    }
    Ok(target.to_owned())
}

fn is_safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
        && Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// Look up `source_path` in the verified successor vault using the configured
/// `brain where` CLI adapter when present, falling back to reading the sealed
/// `@views/path-map.jsonl` directly. Lookup runs only after an explicit click.
pub fn lookup_successor_note(
    successor_root: &Path,
    expected_vault_id: &str,
    path_map: &PathMap,
    source_path: &str,
) -> LookupOutcome {
    if let Err(message) = verify_successor_identity(successor_root, expected_vault_id) {
        return LookupOutcome::Error(message);
    }
    let jsonl_rel = path_map.jsonl_path();
    let jsonl_abs = match checked_path(successor_root, &jsonl_rel) {
        Ok(path) if path.is_file() => path,
        _ => {
            return LookupOutcome::Error(format!(
                "Path map \"{jsonl_rel}\" is unavailable in the successor vault."
            ));
        }
    };
    if path_map.command.as_deref() == Some("brain where") {
        match run_brain_where(&jsonl_abs, source_path) {
            CliInvocation::Result(outcome) => {
                return match outcome {
                    LookupOutcome::Resolved { target } => {
                        match verify_target_file(successor_root, &target) {
                            Ok(target) => LookupOutcome::Resolved { target },
                            Err(message) => LookupOutcome::Error(message),
                        }
                    }
                    other => other,
                };
            }
            CliInvocation::NotInstalled => {}
        }
    }
    lookup_in_jsonl(successor_root, &jsonl_abs, source_path)
}

enum CliInvocation {
    Result(LookupOutcome),
    NotInstalled,
}

fn run_brain_where(jsonl_abs: &Path, source_path: &str) -> CliInvocation {
    let output = match std::process::Command::new("brain")
        .arg("where")
        .arg("--json")
        .arg("--map")
        .arg(jsonl_abs)
        .arg("--")
        .arg(source_path)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CliInvocation::NotInstalled;
        }
        Err(error) => {
            return CliInvocation::Result(LookupOutcome::Error(format!(
                "Cannot run path-map lookup: {error}"
            )));
        }
    };
    let parsed: CliLookupResponse = match serde_json::from_slice(&output.stdout) {
        Ok(response) => response,
        Err(_) => {
            return CliInvocation::Result(LookupOutcome::Error(
                "Path-map lookup returned an unreadable response.".into(),
            ));
        }
    };
    let code = output.status.code();
    let outcome = match (parsed.status.as_str(), code) {
        ("resolved", Some(0)) => match (parsed.old_path.as_deref(), parsed.path) {
            (Some(old), Some(target)) if old == source_path => LookupOutcome::Resolved { target },
            _ => LookupOutcome::Error("Path-map lookup did not match the displayed note.".into()),
        },
        ("retired", Some(1)) => LookupOutcome::Retired { reason: None },
        ("ambiguous", Some(1)) => LookupOutcome::Ambiguous {
            candidates: parsed.candidates,
        },
        ("unresolved", Some(1)) => LookupOutcome::Unresolved,
        ("error", _) => LookupOutcome::Error(
            parsed
                .error
                .unwrap_or_else(|| "Path-map lookup failed.".into()),
        ),
        _ => LookupOutcome::Error("Path-map lookup returned an unexpected status.".into()),
    };
    CliInvocation::Result(outcome)
}

pub fn lookup_in_jsonl(
    successor_root: &Path,
    jsonl_abs: &Path,
    source_path: &str,
) -> LookupOutcome {
    let file = match File::open(jsonl_abs) {
        Ok(file) => file,
        Err(error) => return LookupOutcome::Error(format!("Cannot open path map: {error}")),
    };
    match file.metadata() {
        Ok(meta) if meta.len() <= MAX_MAP_BYTES => {}
        Ok(_) => return LookupOutcome::Error("The path map is too large to read.".into()),
        Err(error) => return LookupOutcome::Error(format!("Cannot inspect path map: {error}")),
    }

    let mut exact_targets = Vec::<(Option<String>, Option<String>)>::new();
    let mut opaque_dirs = BTreeMap::<String, Vec<String>>::new();
    for line in BufReader::new(file).lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => return LookupOutcome::Error(format!("Cannot read path map: {error}")),
        };
        if line.trim().is_empty() {
            continue;
        }
        let row: JsonlRow = match serde_json::from_str(&line) {
            Ok(row) => row,
            Err(_) => return LookupOutcome::Error("The path map contains invalid JSON.".into()),
        };
        if row.old_path == source_path {
            let reason = (!row.reason.trim().is_empty()).then_some(row.reason);
            exact_targets.push((row.new_path, reason));
        } else if matches!(row.action.as_str(), "keep-nested" | "keep-unit") {
            if let Some(target) = row.new_path {
                opaque_dirs.entry(row.old_path).or_default().push(target);
            }
        }
    }

    if !exact_targets.is_empty() {
        let unique: BTreeSet<_> = exact_targets
            .iter()
            .map(|(target, _)| target.clone())
            .collect();
        if unique.len() > 1 {
            return LookupOutcome::Ambiguous {
                candidates: unique.into_iter().flatten().collect(),
            };
        }
        let (target, reason) = exact_targets.into_iter().next().unwrap();
        return match target {
            Some(target) => match verify_target_file(successor_root, &target) {
                Ok(target) => LookupOutcome::Resolved { target },
                Err(message) => LookupOutcome::Error(message),
            },
            None => LookupOutcome::Retired { reason },
        };
    }

    // Check opaque directory ancestors (keep-nested / keep-unit).
    if is_safe_relative(source_path) {
        let mut ancestor = source_path;
        while let Some((parent, _)) = ancestor.rsplit_once('/') {
            if let Some(targets) = opaque_dirs.get(parent) {
                let unique: BTreeSet<_> = targets.iter().cloned().collect();
                if unique.len() > 1 {
                    return LookupOutcome::Ambiguous {
                        candidates: unique.into_iter().collect(),
                    };
                }
                if let Some(base) = unique.into_iter().next() {
                    let target = format!("{base}{}", &source_path[parent.len()..]);
                    return match verify_target_file(successor_root, &target) {
                        Ok(target) => LookupOutcome::Resolved { target },
                        Err(message) => LookupOutcome::Error(message),
                    };
                }
            }
            ancestor = parent;
        }
    }

    LookupOutcome::Unresolved
}

pub enum ArchiveLookup {
    Open(String),
    Notice(ArchiveLookupNotice),
}

/// Prepare a note to open or a notice with the path map when it is available.
pub fn lookup_archive_note(
    successor_root: &Path,
    expected_vault_id: &str,
    path_map: &PathMap,
    source_path: &str,
    vault_name: &str,
) -> ArchiveLookup {
    let message =
        match lookup_successor_note(successor_root, expected_vault_id, path_map, source_path) {
            LookupOutcome::Resolved { target } => return ArchiveLookup::Open(target),
            LookupOutcome::Retired {
                reason: Some(reason),
            } => {
                format!("This note was retired in vault \"{vault_name}\": {reason}")
            }
            LookupOutcome::Retired { reason: None } => {
                format!("This note was retired in vault \"{vault_name}\".")
            }
            LookupOutcome::Ambiguous { candidates } => {
                let detail = if candidates.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", candidates.join(", "))
                };
                format!("Multiple destinations match in vault \"{vault_name}\"{detail}.")
            }
            LookupOutcome::Unresolved => {
                format!("No mapped note was found in vault \"{vault_name}\".")
            }
            LookupOutcome::Error(error) => error,
        };
    let path_map_available = verify_successor_identity(successor_root, expected_vault_id).is_ok()
        && checked_path(successor_root, &path_map.note).is_ok_and(|path| path.is_file());
    ArchiveLookup::Notice(ArchiveLookupNotice {
        message,
        path_map: path_map_available.then(|| PathMapFallback {
            successor_root: successor_root.to_owned(),
            expected_vault_id: expected_vault_id.to_owned(),
            note: path_map.note.clone(),
            vault_name: vault_name.to_owned(),
        }),
    })
}

pub struct ArchiveAction {
    pub id: &'static str,
    pub label: String,
    pub tooltip: String,
}

pub type BannerAction = std::rc::Rc<dyn Fn(&mut gpui::App)>;

/// Banner shown when an archive successor lookup reports a notice or fallback path map.
pub fn render_archive_lookup_banner(
    message: String,
    fallback_vault_name: Option<String>,
    on_open_path_map: Option<BannerAction>,
    on_dismiss: BannerAction,
    cx: &gpui::App,
) -> gpui::AnyElement {
    use crate::prelude::*;
    use gpui_component::IconName;
    h_flex()
        .debug_selector(|| "archive-lookup-notice".into())
        .px_4()
        .py_1p5()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(brand::palette(cx).border_subtle)
        .bg(cx.theme().secondary)
        .text_sm()
        .text_color(cx.theme().foreground)
        .child(div().flex_1().min_w_0().child(message))
        .when_some(
            fallback_vault_name.zip(on_open_path_map),
            |row, (vault_name, on_open)| {
                let label = open_path_map_label(&vault_name);
                row.child(
                    Button::new("archive-open-path-map")
                        .debug_selector(|| "archive-open-path-map".into())
                        .small()
                        .label(label)
                        .on_click(move |_, _, cx| on_open(cx)),
                )
            },
        )
        .child(
            Button::new("archive-notice-dismiss")
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .tooltip("Dismiss")
                .on_click(move |_, _, cx| on_dismiss(cx)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_core::vault_descriptor::has_vault_marker;

    const ARCHIVE_ID: &str = "cc480ea3-0b98-4783-960f-3a64fa4c274c";
    const GROVE_ID: &str = "550e8400-e29b-41d4-a716-446655440000";

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn copy_rule_quotes_vault_name_as_data_with_generic_vault_noun() {
        assert_eq!(READ_ONLY_ARCHIVE_LABEL, "Read-only archive");
        assert_eq!(
            open_in_vault_label("Main Brain"),
            "Open in vault \"Main Brain\""
        );
        assert_eq!(
            locate_vault_label("Main Brain"),
            "Locate vault \"Main Brain\"\u{2026}"
        );
        assert_eq!(
            open_path_map_label("Main Brain"),
            "Open path map in vault \"Main Brain\""
        );
    }

    #[test]
    fn resolve_successor_matches_uuid_only_and_detects_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("archive");
        let grove = temp.path().join("grove");
        let namesake = temp.path().join("Main Brain");
        let duplicate = temp.path().join("grove-copy");
        write_file(
            &archive,
            ".okilum/link-identity.json",
            &format!(r#"{{"version":1,"id":"{ARCHIVE_ID}"}}"#),
        );
        write_file(
            &grove,
            ".okilum/link-identity.json",
            &format!(r#"{{"version":1,"id":"{GROVE_ID}"}}"#),
        );
        write_file(&namesake, ".okilum/vault.json", r#"{"name":"Main Brain"}"#);
        write_file(
            &duplicate,
            ".okilum/link-identity.json",
            &format!(r#"{{"version":1,"id":"{GROVE_ID}"}}"#),
        );

        // Matching name without matching UUID is never accepted.
        assert_eq!(
            resolve_successor_root(
                &archive,
                GROVE_ID,
                &[],
                std::slice::from_ref(&namesake),
                None
            ),
            SuccessorMatch::NotFound
        );
        // Unique UUID match resolves cleanly.
        assert_eq!(
            resolve_successor_root(
                &archive,
                GROVE_ID,
                std::slice::from_ref(&grove),
                &[namesake],
                None
            ),
            SuccessorMatch::Found(grove.canonicalize().unwrap())
        );
        // Duplicate distinct roots with the same UUID require a choice.
        assert!(matches!(
            resolve_successor_root(&archive, GROVE_ID, &[grove], &[duplicate], None),
            SuccessorMatch::Ambiguous(roots) if roots.len() == 2
        ));
    }

    #[test]
    fn lookup_jsonl_resolves_exact_old_path_and_handles_retired_unresolved_ambiguous() {
        let temp = tempfile::tempdir().unwrap();
        let grove = temp.path().join("grove");
        write_file(
            &grove,
            ".okilum/link-identity.json",
            &format!(r#"{{"version":1,"id":"{GROVE_ID}"}}"#),
        );
        write_file(&grove, "state/dev/migrated.md", "# Migrated\n");
        write_file(&grove, "vaults/Nested/notes/a.md", "# Nested\n");
        write_file(
            &grove,
            "@views/path-map.jsonl",
            concat!(
                r#"{"old_path":"Legacy/Guide.md","new_path":"state/dev/migrated.md","action":"move","rule":"r","reason":"moved","aliases":["Alias.md"]}"#,
                "\n",
                r#"{"old_path":"Legacy/Retired.md","new_path":null,"action":"retire","rule":"r","reason":"archived away","aliases":[]}"#,
                "\n",
                r#"{"old_path":"Legacy/Dup.md","new_path":"state/dev/migrated.md","action":"move","rule":"r","reason":"","aliases":[]}"#,
                "\n",
                r#"{"old_path":"Legacy/Dup.md","new_path":"state/dev/other.md","action":"move","rule":"r","reason":"","aliases":[]}"#,
                "\n",
                r#"{"old_path":"Obsidian Vaults","new_path":"vaults/Nested","action":"keep-nested","rule":"r","reason":"","aliases":[]}"#,
                "\n",
            ),
        );
        let path_map = PathMap {
            note: "@views/path-map.md".into(),
            command: None,
            mcp_tool: Some("brain_where".into()),
        };

        assert_eq!(
            lookup_successor_note(&grove, GROVE_ID, &path_map, "Legacy/Guide.md"),
            LookupOutcome::Resolved {
                target: "state/dev/migrated.md".into()
            }
        );
        // Aliases must not auto-resolve.
        assert_eq!(
            lookup_successor_note(&grove, GROVE_ID, &path_map, "Alias.md"),
            LookupOutcome::Unresolved
        );
        // Retired note reports retired reason.
        assert_eq!(
            lookup_successor_note(&grove, GROVE_ID, &path_map, "Legacy/Retired.md"),
            LookupOutcome::Retired {
                reason: Some("archived away".into())
            }
        );
        // Ambiguous mapping reports ambiguous.
        assert!(matches!(
            lookup_successor_note(&grove, GROVE_ID, &path_map, "Legacy/Dup.md"),
            LookupOutcome::Ambiguous { .. }
        ));
        // Opaque nested directory resolves descendants.
        assert_eq!(
            lookup_successor_note(&grove, GROVE_ID, &path_map, "Obsidian Vaults/notes/a.md"),
            LookupOutcome::Resolved {
                target: "vaults/Nested/notes/a.md".into()
            }
        );
        // Wrong UUID refuses lookup.
        assert!(matches!(
            lookup_successor_note(&grove, ARCHIVE_ID, &path_map, "Legacy/Guide.md"),
            LookupOutcome::Error(_)
        ));
    }

    #[test]
    fn quick_viewer_marked_vault_discovery_prefers_innermost_known_and_ignores_bare_okilum() {
        let temp = tempfile::tempdir().unwrap();
        let outer = temp.path().join("outer");
        let bare = outer.join("bare");
        let inner = bare.join("inner");
        let note = inner.join("sub/note.md");

        write_file(&outer, ".okilum/vault.json", r#"{"name":"Outer"}"#);
        std::fs::create_dir_all(bare.join(".okilum")).unwrap();
        write_file(
            &inner,
            ".okilum/link-identity.json",
            &format!(r#"{{"version":1,"id":"{GROVE_ID}"}}"#),
        );
        write_file(&inner, "sub/note.md", "# Hi\n");

        assert!(has_vault_marker(&outer));
        assert!(!has_vault_marker(&bare), "bare .okilum/ is insufficient");
        assert!(has_vault_marker(&inner));

        // With no known roots: innermost valid marker wins.
        assert_eq!(
            find_enclosing_marked_vault(&note, &[]),
            Some(inner.canonicalize().unwrap())
        );
        // When outer is known and inner is not: outer (innermost known) wins.
        assert_eq!(
            find_enclosing_marked_vault(&note, std::slice::from_ref(&outer)),
            Some(outer.canonicalize().unwrap())
        );
        // When both are known: innermost known (inner) wins.
        assert_eq!(
            find_enclosing_marked_vault(&note, &[outer, inner.clone()]),
            Some(inner.canonicalize().unwrap())
        );
    }
}
