//! Daily notes (#3182): one note per day, in a chosen folder, named by a
//! date format and created from an optional template. The settings mirror
//! Obsidian's core Daily notes plugin (`.obsidian/daily-notes.json`), so a
//! vault that used it keeps its folder, name format and template.
use crate::note_templates::{self, Catalog};
use anyhow::{bail, ensure, Context, Result};
use std::path::{Component, Path, PathBuf};
use time::OffsetDateTime;

/// Obsidian's default name: `2026-11-20.md`.
pub const DEFAULT_FORMAT: &str = "YYYY-MM-DD";
/// Where daily notes go when no folder is set, in Okilum or in Obsidian's
/// settings. Never the vault root (#3182): created on first use.
pub const DEFAULT_FOLDER: &str = crate::vault_conventions::LEGACY_DAILY_FOLDER;
/// What a later press the same day appends when no entry template is set:
/// a heading with the local time (#3182).
pub const DEFAULT_ENTRY: &str = "## {{time:HH:mm}}\n";
/// Offered for templates when the vault's templates folder is not there.
pub const FALLBACK_TEMPLATES: &str = "Templates";
const DAILY_KIND: &str = "daily";
const LAYOUT_YAML: &str = "@Schema/layout.yaml";

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Vault-relative folder; empty is [`DEFAULT_FOLDER`].
    pub folder: String,
    /// Moment-style name; a `/` in it makes subfolders (`YYYY/MM/YYYY-MM-DD`).
    /// Empty is [`DEFAULT_FORMAT`].
    pub format: String,
    /// Vault-relative template note, `.md` optional as in Obsidian; empty is
    /// no template. Applied only when the day's note is created.
    pub template: String,
    /// Vault-relative entry template: what each later press the same day
    /// appends. Empty is [`DEFAULT_ENTRY`]. Okilum only; Obsidian has none.
    pub entry: String,
}

/// What «Today's note» found or made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Today {
    /// Today's note is already there; it is opened, never rewritten.
    Existing(String),
    /// Created now with this source.
    Created { rel: String, source: String },
    /// Not there, but an unsaved recovery draft of it is (#3182): nothing was
    /// created. The caller offers [`restore_draft`] or [`start_fresh`].
    Draft { rel: String, text: String },
}

/// `/Daily/` and `Daily` are the same folder in Obsidian's settings file.
fn trimmed(path: &str) -> &str {
    path.trim().trim_matches('/')
}

fn inside_vault(path: &str) -> bool {
    Path::new(path)
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
}

/// Clean and validate a vault-relative daily notes folder: never empty (the
/// vault root), never `.` or `..`, never outside the vault or inside service
/// metadata (`.obsidian`, `.okilum`, …).
pub fn valid_folder(text: &str) -> Option<String> {
    let folder = trimmed(text);
    if folder.is_empty() {
        return None;
    }
    let parts: Vec<&str> = folder.split('/').map(str::trim).collect();
    let valid = parts.iter().all(|part| {
        !part.is_empty()
            && *part != "."
            && *part != ".."
            && !part.chars().any(|c| c.is_control() || c == '\\')
    });
    if !valid {
        return None;
    }
    let joined = parts.join("/");
    (inside_vault(&joined) && !crate::vault::service_path(Path::new(&joined))).then_some(joined)
}

fn context_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else {
            dash = true;
        }
    }
    out
}

/// Parse the vault's daily-notes folder from `@Schema/layout.yaml`, if
/// configured (`daily_notes:` or the `legacy:` placement rule for `Daily/**`).
pub fn parse_layout_yaml_daily_folder(
    text: &str,
    descriptor: Option<&crate::vault_descriptor::Layout>,
) -> Option<String> {
    let value: serde_yaml::Value = serde_yaml::from_str(text).ok()?;
    if let Some(explicit) = value
        .get("daily_notes")
        .and_then(serde_yaml::Value::as_str)
        .and_then(valid_folder)
    {
        return Some(explicit);
    }
    let mut domain_dirs = std::collections::BTreeMap::<String, String>::new();
    if let Some(domains) = value
        .get("domains")
        .and_then(serde_yaml::Value::as_sequence)
    {
        for row in domains {
            let Some(area) = row
                .get("area")
                .and_then(serde_yaml::Value::as_str)
                .map(str::trim)
            else {
                continue;
            };
            let Some(dir) = row
                .get("dir")
                .and_then(serde_yaml::Value::as_str)
                .map(str::trim)
            else {
                continue;
            };
            if !area.is_empty() && !dir.is_empty() && !dir.contains('/') {
                domain_dirs.insert(area.to_lowercase(), dir.to_owned());
                domain_dirs.insert(dir.to_lowercase(), dir.to_owned());
            }
        }
    }
    if let Some(descriptor) = descriptor {
        for domain in &descriptor.domains {
            domain_dirs
                .entry(domain.name.to_lowercase())
                .or_insert_with(|| domain.id.clone());
            domain_dirs
                .entry(domain.id.to_lowercase())
                .or_insert_with(|| domain.id.clone());
        }
    }
    if let Some(aliases) = value
        .get("area_aliases")
        .and_then(serde_yaml::Value::as_mapping)
    {
        for (alias, target) in aliases {
            let (Some(alias), Some(target)) = (alias.as_str(), target.as_str()) else {
                continue;
            };
            if let Some(dir) = domain_dirs.get(&target.trim().to_lowercase()).cloned() {
                domain_dirs
                    .entry(alias.trim().to_lowercase())
                    .or_insert(dir);
            }
        }
    }
    let default_context = value
        .get("default_context")
        .and_then(serde_yaml::Value::as_str)
        .map(context_slug)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "common".to_owned());
    let default_daily_kind = value
        .get("types")
        .and_then(|types| types.get(DAILY_KIND))
        .and_then(|rule| rule.get("kind"))
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DAILY_KIND);
    let log_root = descriptor
        .map(|d| d.roots.log.as_str())
        .or_else(|| {
            value
                .get("layers")
                .and_then(|layers| layers.get("log"))
                .and_then(serde_yaml::Value::as_str)
                .and_then(|tpl| tpl.trim().split('/').next())
                .filter(|seg| !seg.is_empty() && !seg.contains('{'))
        })
        .unwrap_or("log");
    let state_root = descriptor
        .map(|d| d.roots.state.as_str())
        .or_else(|| {
            value
                .get("layers")
                .and_then(|layers| layers.get("state"))
                .and_then(serde_yaml::Value::as_str)
                .and_then(|tpl| tpl.trim().split('/').next())
                .filter(|seg| !seg.is_empty() && !seg.contains('{'))
        })
        .unwrap_or("state");

    let legacy = value.get("legacy")?.as_sequence()?;
    for rule in legacy {
        if rule
            .get("files_only")
            .and_then(serde_yaml::Value::as_bool)
            .unwrap_or(false)
            || rule.get("name").is_some()
        {
            continue;
        }
        let Some(pattern) = rule.get("match").and_then(serde_yaml::Value::as_str) else {
            continue;
        };
        let pattern = trimmed(pattern);
        let Some(prefix) = pattern
            .strip_suffix("/**")
            .or_else(|| pattern.strip_suffix("/*"))
        else {
            continue;
        };
        if !prefix.eq_ignore_ascii_case(DEFAULT_FOLDER) {
            continue;
        }
        if let Some(target) = rule
            .get("target")
            .and_then(serde_yaml::Value::as_str)
            .and_then(valid_folder)
        {
            return Some(target);
        }
        let layer = rule
            .get("layer")
            .and_then(serde_yaml::Value::as_str)
            .map(str::trim)
            .unwrap_or("log");
        let domain = rule
            .get("domain")
            .and_then(serde_yaml::Value::as_str)
            .and_then(|d| domain_dirs.get(&d.trim().to_lowercase()))?;
        let context = rule
            .get("context")
            .and_then(serde_yaml::Value::as_str)
            .map(context_slug)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_context.clone());
        let folder = match layer {
            "log" => {
                let kind = rule
                    .get("kind")
                    .and_then(serde_yaml::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_daily_kind);
                [log_root, domain.as_str(), context.as_str(), kind].join("/")
            }
            "state" => {
                let base = [state_root, domain.as_str(), context.as_str()].join("/");
                match rule.get("rest").and_then(serde_yaml::Value::as_str) {
                    Some(rest) => {
                        let sub = rest.trim().trim_end_matches("{rest}").trim_matches('/');
                        if sub.is_empty() {
                            base
                        } else {
                            format!("{base}/{sub}")
                        }
                    }
                    None => base,
                }
            }
            _ => return None,
        };
        return valid_folder(&folder);
    }
    None
}

fn read_layout_yaml_daily_folder(
    root: &Path,
    descriptor: Option<&crate::vault_descriptor::Layout>,
) -> Option<String> {
    let schema = root.join("@Schema");
    if std::fs::symlink_metadata(&schema)
        .ok()
        .is_none_or(|meta| meta.file_type().is_symlink() || !meta.is_dir())
    {
        return None;
    }
    let path = root.join(LAYOUT_YAML);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > (1 << 20) {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    parse_layout_yaml_daily_folder(&text, descriptor)
}

fn existing_layout_daily_folder(
    root: &Path,
    descriptor: &crate::vault_descriptor::Layout,
) -> Option<String> {
    let log_dir = root.join(&descriptor.roots.log);
    if !std::fs::symlink_metadata(&log_dir).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
        return None;
    }
    let mut found = None;
    for domain in &descriptor.domains {
        let domain_dir = log_dir.join(&domain.id);
        if !std::fs::symlink_metadata(&domain_dir).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&domain_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let Some(context) = name.to_str() else {
                continue;
            };
            if context.is_empty() || context.starts_with(['.', '@']) {
                continue;
            }
            let daily_dir = entry.path().join(DAILY_KIND);
            if std::fs::symlink_metadata(&daily_dir).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
                let candidate = [
                    descriptor.roots.log.as_str(),
                    domain.id.as_str(),
                    context,
                    DAILY_KIND,
                ]
                .join("/");
                let Some(candidate) = valid_folder(&candidate) else {
                    continue;
                };
                if found.replace(candidate).is_some() {
                    return None;
                }
            }
        }
    }
    found
}

/// The daily-notes folder configured by the vault's layout
/// (`.okilum/vault.json` layout block or `@Schema/layout.yaml`), if any.
pub fn layout_folder(root: &Path, folders: &crate::vault_conventions::Folders) -> Option<String> {
    if folders.layout_unavailable() {
        return None;
    }
    if let Some(explicit) = folders
        .layout()
        .and_then(|layout| layout.daily_notes.as_deref())
        .and_then(valid_folder)
    {
        return Some(explicit);
    }
    read_layout_yaml_daily_folder(root, folders.layout())
}

/// Sensible default folder for daily notes: the layout's daily-notes folder
/// when configured, a valid log daily folder for an unconfigured layout vault,
/// or [`DEFAULT_FOLDER`] (`Daily`) for plain vaults. Never empty.
pub fn default_folder(root: &Path, folders: &crate::vault_conventions::Folders) -> String {
    if let Some(folder) = layout_folder(root, folders) {
        return folder;
    }
    // A single existing log daily folder is a guess, not configuration: it only
    // prefills the setup dialog, which the user still confirms (#3700 review).
    if let Some(folder) = folders
        .layout()
        .and_then(|layout| existing_layout_daily_folder(root, layout))
    {
        return folder;
    }
    if let Some(layout) = folders.layout() {
        let candidate = if layout.domains.iter().any(|d| d.id == "life") {
            [layout.roots.log.as_str(), "life", "journal", DAILY_KIND].join("/")
        } else if let Some(domain) = layout.domains.first() {
            [
                layout.roots.log.as_str(),
                domain.id.as_str(),
                "common",
                DAILY_KIND,
            ]
            .join("/")
        } else {
            [layout.roots.log.as_str(), DAILY_KIND].join("/")
        };
        if let Some(valid) = valid_folder(&candidate) {
            return valid;
        }
    }
    DEFAULT_FOLDER.to_owned()
}

impl Settings {
    /// The settings Obsidian's Daily notes plugin left in this vault, if any.
    /// Read only: Okilum keeps its own choice outside the vault.
    pub fn from_obsidian(root: &Path) -> Result<Option<Self>> {
        let Some(folder) = note_templates::open_folder(root, Path::new(".obsidian"))? else {
            return Ok(None);
        };
        note_templates::read_file(&folder, "daily-notes.json")?
            .map(|text| {
                serde_json::from_str::<Self>(&text).context("Invalid .obsidian/daily-notes.json")
            })
            .transpose()
    }

    pub fn format(&self) -> &str {
        match self.format.trim() {
            "" => DEFAULT_FORMAT,
            format => format,
        }
    }

    /// Vault-relative folder; [`DEFAULT_FOLDER`] when none is set, so a
    /// daily note never lands in the vault root.
    pub fn folder(&self) -> Result<&str> {
        let folder = match trimmed(&self.folder) {
            "" => DEFAULT_FOLDER,
            folder => folder,
        };
        ensure!(
            inside_vault(folder),
            "Choose a daily notes folder inside the vault"
        );
        Ok(folder)
    }

    /// The note's name for `now`, as the format spells it (may hold `/`).
    pub fn name(&self, now: OffsetDateTime) -> Result<String> {
        let format = self.format();
        note_templates::moment(format, now).with_context(|| {
            format!("The daily note format «{format}» is not supported. Use YYYY, MM, DD and separators")
        })
    }

    /// Where today's note lives: `folder/name.md`.
    pub fn relative_path(&self, now: OffsetDateTime) -> Result<PathBuf> {
        crate::note_files::typed_path(Path::new(self.folder()?), &self.name(now)?, false)
    }

    /// The template as (folder, file name), `None` without one.
    pub fn template_parts(&self) -> Result<Option<(String, String)>> {
        note_parts(&self.template, "daily note template")
    }

    /// The entry template as (folder, file name), `None` for the default.
    pub fn entry_parts(&self) -> Result<Option<(String, String)>> {
        note_parts(&self.entry, "entry template")
    }
}

/// A template note setting as (folder, file name); `.md` optional.
fn note_parts(value: &str, what: &str) -> Result<Option<(String, String)>> {
    {
        let template = trimmed(value);
        if template.is_empty() {
            return Ok(None);
        }
        let mut template = template.to_owned();
        if !Path::new(&template)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            template.push_str(".md");
        }
        // A template at the vault root would make the whole vault its
        // templates folder, and every note in it a template.
        let (folder, file) = template
            .rsplit_once('/')
            .with_context(|| format!("Put the {what} in a folder, not in the vault root"))?;
        ensure!(
            inside_vault(folder) && !file.is_empty(),
            "Choose a {what} inside the vault"
        );
        Ok(Some((folder.to_owned(), file.to_owned())))
    }
}

/// Template notes to offer for daily notes, vault-relative: the Markdown
/// files of the vault's templates folder (Settings, `.obsidian/templates.json`
/// or the default) and, when that has none, of `Templates/`.
pub fn template_candidates(root: &Path, templates: &Catalog) -> Vec<String> {
    let mut folder = templates.folder.clone();
    let mut files = templates.files.clone();
    if files.is_empty() && folder != Path::new(FALLBACK_TEMPLATES) {
        if let Ok(fallback) = Catalog::load_with_folder(root, Some(FALLBACK_TEMPLATES)) {
            folder = fallback.folder;
            files = fallback.files;
        }
    }
    files
        .into_iter()
        .map(|file| crate::vault::note_path(&folder.join(file)))
        .collect()
}

/// The candidate that is plainly a daily template: `Daily.md`,
/// `Daily Note.md`, … first, then any name with «daily» in it.
pub fn suggested_template(candidates: &[String]) -> Option<String> {
    let stem = |path: &str| {
        Path::new(path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    candidates
        .iter()
        .find(|path| {
            matches!(
                stem(path).as_str(),
                "daily" | "daily note" | "daily notes" | "day"
            )
        })
        .or_else(|| candidates.iter().find(|path| stem(path).contains("daily")))
        .cloned()
}

/// Every folder on the way to today's note that exists must be a real folder,
/// checked without following links: a linked `Daily` (or year folder) could
/// lead outside the vault. Missing folders are created later, without links.
fn ensure_real_folders(root: &Path, relative: &Path) -> Result<()> {
    let mut at = root.to_path_buf();
    let mut shown = PathBuf::new();
    for part in relative.parent().into_iter().flat_map(Path::components) {
        at.push(part);
        shown.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => bail!(
                "{} is a link; daily notes need real folders inside the vault",
                crate::vault::note_path(&shown)
            ),
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => bail!("{} is not a folder", crate::vault::note_path(&shown)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Cannot check {}", crate::vault::note_path(&shown)))
            }
        }
    }
    Ok(())
}

/// A later press the same day (#3182): append the entry (the entry template,
/// or `## HH:MM`) at the end of today's note through the note's own editor,
/// so a change on disk at the same moment is refused, never overwritten.
/// Returns the new source and where typing starts: the line under the
/// entry's first line. The note keeps its line endings.
pub fn append_entry(
    root: &Path,
    rel: &str,
    settings: &Settings,
    now: OffsetDateTime,
    drafts: &Path,
) -> Result<(String, usize)> {
    let title = Path::new(rel)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("Use a UTF-8 note name")?;
    let mut entry = match settings.entry_parts()? {
        Some((folder, file)) => {
            let catalog = Catalog::load_with_folder(root, Some(&folder))?;
            ensure!(
                catalog.files.iter().any(|name| name == &file),
                "The entry template «{}» is not in this vault. Choose it in Settings → Daily notes",
                settings.entry
            );
            catalog.source(root, Some(&file), title, now)?
        }
        None => note_templates::expand(DEFAULT_ENTRY, title, now, DEFAULT_FORMAT, "HH:mm"),
    };
    ensure_real_folders(root, Path::new(rel))?;
    let mut editor = crate::file_editor::FileEditor::open(&root.join(rel), drafts)?;
    // The editor saves through the folder it opened, at its canonical path:
    // that must be this note inside this vault, with no link on the way.
    let vault = root.canonicalize()?;
    ensure!(
        editor
            .path()
            .strip_prefix(&vault)
            .is_ok_and(|inside| crate::vault::note_path(inside) == rel),
        "Today's note is reached through a link; daily notes need real folders inside the vault"
    );
    let mut source = editor.text().to_owned();
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    entry = entry.replace("\r\n", "\n");
    if !entry.ends_with('\n') {
        entry.push('\n');
    }
    let entry = entry.replace('\n', newline);
    if !source.is_empty() {
        if !source.ends_with(newline) {
            source.push_str(newline);
        }
        if !source.ends_with(&newline.repeat(2)) {
            source.push_str(newline);
        }
    }
    let cursor = source.len()
        + entry
            .find(newline)
            .map_or(entry.len(), |end| end + newline.len());
    source.push_str(&entry);
    editor.set_text(source.clone())?;
    match editor.save()? {
        crate::file_editor::Save::Saved => Ok((source, cursor)),
        crate::file_editor::Save::Conflict => {
            bail!("Today's note changed on disk at the same moment; nothing was added. Try again")
        }
    }
}

/// «Restore draft»: today's note is created with the waiting draft's text,
/// read again now. The draft then matches the file, so it is no longer an
/// unsaved draft. Create-only: an existing file is never replaced.
/// No template is needed. If the note came back meanwhile (Sync, another
/// window), nothing is written: `Existing`, so it opens with its normal
/// recovery offer.
pub fn restore_draft(root: &Path, rel: &str, drafts: &Path) -> Result<Today> {
    let relative = Path::new(rel);
    ensure_real_folders(root, relative)?;
    let path = root.join(relative);
    if note_is_there(&path, rel)? {
        return Ok(Today::Existing(rel.to_owned()));
    }
    let text = crate::file_editor::FileEditor::waiting_draft_text(&path, drafts)?
        .context("The draft is no longer waiting; press Today's note again")?;
    if let Some(parent) = relative.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::note_files::create_folders(root, parent, false)?;
    }
    let _lock = crate::file_editor::FileEditor::claim_idle(&path, drafts)?
        .context(crate::file_editor::BEING_EDITED)?;
    match crate::note_files::create_with_source(root, relative, text.as_bytes()) {
        Ok(()) => Ok(Today::Created {
            rel: rel.to_owned(),
            source: text,
        }),
        // It arrived between the check and the create-only write.
        Err(error) => {
            if note_is_there(&path, rel)? {
                Ok(Today::Existing(rel.to_owned()))
            } else {
                Err(error)
            }
        }
    }
}

/// The note is there as a regular file; something else there is an error.
fn note_is_there(path: &Path, rel: &str) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => bail!("{rel} is already there and is not a note"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("Cannot check {rel}")),
    }
}

/// «Start fresh from template» for the note `rel` the choice was shown for,
/// never a path worked out again from the clock (a dialog left open across
/// midnight must not touch the next day's note). Its waiting draft is set
/// aside, still in recovery (Recover notes), and the note is created from the
/// template. If the note has come back meanwhile, it is only opened: its
/// journal is not moved, so its normal recovery offer stays.
pub fn start_fresh(
    root: &Path,
    rel: &str,
    settings: &Settings,
    templates: &Catalog,
    now: OffsetDateTime,
    drafts: &Path,
) -> Result<Today> {
    let relative = Path::new(rel);
    ensure_real_folders(root, relative)?;
    if note_is_there(&root.join(relative), rel)? {
        return Ok(Today::Existing(rel.to_owned()));
    }
    // The journal is keyed by the note's real folder: make it first.
    if let Some(parent) = relative.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::note_files::create_folders(root, parent, false)?;
    }
    crate::file_editor::FileEditor::set_aside_draft(&root.join(relative), drafts)?;
    // A missing daily template does not block starting fresh: title only.
    create_at(root, relative, settings, templates, now, drafts, true)
}

/// Open today's note, or create it. Without a daily template the note is
/// just its title, as any new note; `templates` is the vault's templates
/// catalog, which keeps the note out of the templates folder.
pub fn open_or_create(
    root: &Path,
    settings: &Settings,
    templates: &Catalog,
    now: OffsetDateTime,
    drafts: &Path,
) -> Result<Today> {
    let relative = settings.relative_path(now)?;
    create_at(root, &relative, settings, templates, now, drafts, false)
}

/// Open or create the daily note at `relative` (see [`open_or_create`]).
/// `title_only_fallback`: a missing daily template gives a title-only note
/// instead of an error (Start fresh).
fn create_at(
    root: &Path,
    relative: &Path,
    settings: &Settings,
    templates: &Catalog,
    now: OffsetDateTime,
    drafts: &Path,
    title_only_fallback: bool,
) -> Result<Today> {
    let rel = crate::vault::note_path(relative);
    ensure_real_folders(root, relative)?;
    let path = root.join(relative);
    if note_is_there(&path, &rel)? {
        return Ok(Today::Existing(rel));
    }
    // A note deleted after an unsaved edit leaves its recovery draft keyed to
    // the path; creating there would be refused. Offer it first (#3182), even
    // when the template is missing: Restore needs none. Read-only; its folder
    // may be gone too.
    if let Some(text) = crate::file_editor::FileEditor::waiting_draft_text(&path, drafts)? {
        return Ok(Today::Draft { rel, text });
    }
    let chosen = match settings.template_parts()? {
        Some((folder, file)) => {
            Catalog::load_with_folder(root, Some(&folder)).and_then(|catalog| {
                ensure!(
                catalog.files.iter().any(|name| name == &file),
                "The daily note template «{}» is not in this vault. Choose it in Settings → Daily notes",
                settings.template
            );
                Ok((catalog, Some(file)))
            })
        }
        None => Ok((templates.clone(), None)),
    };
    let (catalog, selected) = match chosen {
        Ok(chosen) => chosen,
        Err(_) if title_only_fallback => (templates.clone(), None),
        Err(error) => return Err(error),
    };
    let source = crate::note_files::create_from_template(
        root,
        relative,
        now,
        drafts,
        &catalog,
        selected.as_deref(),
    )?;
    Ok(Today::Created { rel, source })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const NOW: OffsetDateTime = time::macros::datetime!(2026-11-20 08:30 +02:00);

    fn create(root: &Path, settings: &Settings) -> Result<Today> {
        let drafts = root.parent().unwrap().join("drafts");
        std::fs::create_dir_all(&drafts)?;
        open_or_create(root, settings, &Catalog::load(root)?, NOW, &drafts)
    }

    #[test]
    fn todays_path_uses_folder_and_format() {
        let settings = |folder: &str, format: &str| Settings {
            folder: folder.into(),
            format: format.into(),
            template: String::new(),
            entry: String::new(),
        };
        let path = |s: Settings| s.relative_path(NOW).unwrap();
        // Nothing set: the Daily folder, never the vault root (#3182).
        assert_eq!(path(settings("", "")), Path::new("Daily/2026-11-20.md"));
        assert_eq!(path(settings("/", "")), Path::new("Daily/2026-11-20.md"));
        assert_eq!(
            path(settings("/Daily/", "")),
            Path::new("Daily/2026-11-20.md")
        );
        assert_eq!(
            path(settings("Journal", "YYYY/MM/YYYY-MM-DD")),
            Path::new("Journal/2026/11/2026-11-20.md")
        );
        assert_eq!(
            path(settings("", "DD.MM.YYYY")),
            Path::new("Daily/20.11.2026.md")
        );
        assert_eq!(
            path(settings("Journal", "YYYY/MMMM/dddd D")),
            Path::new("Journal/2026/November/Friday 20.md")
        );
        assert_eq!(path(settings("", "dddd")), Path::new("Daily/Friday.md"));
        assert!(settings("", "Do").relative_path(NOW).is_err());
        assert!(settings("../out", "").relative_path(NOW).is_err());
    }

    #[test]
    fn obsidian_settings_are_read_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(root.join(".obsidian")).unwrap();
        assert_eq!(Settings::from_obsidian(&root).unwrap(), None);
        let json = r#"{"folder":"Daily/","format":"YYYY/YYYY-MM-DD","template":"Templates/Day","autorun":true}"#;
        std::fs::write(root.join(".obsidian/daily-notes.json"), json).unwrap();
        let settings = Settings::from_obsidian(&root).unwrap().unwrap();
        assert_eq!(settings.folder, "Daily/");
        assert_eq!(settings.format(), "YYYY/YYYY-MM-DD");
        assert_eq!(
            settings.template_parts().unwrap(),
            Some(("Templates".into(), "Day.md".into()))
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".obsidian/daily-notes.json")).unwrap(),
            json
        );
        let root_template = Settings {
            template: "Day".into(),
            ..Default::default()
        };
        assert!(root_template.template_parts().is_err());
    }

    #[test]
    fn todays_note_is_created_once_from_its_template_and_then_opened() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(root.join("Templates")).unwrap();
        std::fs::write(
            root.join("Templates/Daily.md"),
            "# {{title}}\n\n{{date:DD.MM.YYYY}}\n\n## Tasks\n",
        )
        .unwrap();
        let settings = Settings {
            folder: "Daily".into(),
            format: "YYYY/MM/YYYY-MM-DD".into(),
            template: "Templates/Daily".into(),
            entry: String::new(),
        };
        let created = create(&root, &settings).unwrap();
        let rel = "Daily/2026/11/2026-11-20.md";
        let source = "# 2026-11-20\n\n20.11.2026\n\n## Tasks\n";
        assert_eq!(
            created,
            Today::Created {
                rel: rel.into(),
                source: source.into()
            }
        );
        assert_eq!(std::fs::read_to_string(root.join(rel)).unwrap(), source);
        // The second press opens what the person wrote; nothing is rewritten.
        std::fs::write(root.join(rel), "my day").unwrap();
        assert_eq!(
            create(&root, &settings).unwrap(),
            Today::Existing(rel.into())
        );
        assert_eq!(std::fs::read_to_string(root.join(rel)).unwrap(), "my day");
    }

    #[test]
    fn no_template_gives_the_title_and_a_missing_template_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let missing = Settings {
            template: "Templates/Gone.md".into(),
            ..Default::default()
        };
        let error = create(&root, &missing).unwrap_err().to_string();
        assert!(error.contains("Templates/Gone.md"), "{error}");
        assert!(!root.join("Daily").exists(), "nothing is created");
        let plain = create(&root, &Settings::default()).unwrap();
        assert_eq!(
            plain,
            Today::Created {
                rel: "Daily/2026-11-20.md".into(),
                source: "# 2026-11-20\n".into()
            }
        );
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            1,
            "only the Daily folder: nothing in the vault root"
        );
        // A folder where the note should be is not opened as a note.
        let blocked = Settings {
            format: "[x]".into(),
            ..Default::default()
        };
        std::fs::create_dir_all(root.join("Daily/x.md")).unwrap();
        assert!(create(&root, &blocked).is_err());
    }

    #[test]
    fn a_later_press_appends_a_timed_entry_and_the_template_applies_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(root.join("Templates")).unwrap();
        std::fs::write(root.join("Templates/Daily.md"), "# {{title}}\n\n## Plan\n").unwrap();
        let drafts = dir.path().join("drafts");
        std::fs::create_dir_all(&drafts).unwrap();
        let settings = Settings {
            template: "Templates/Daily".into(),
            ..Default::default()
        };
        let Today::Created { rel, .. } = create(&root, &settings).unwrap() else {
            panic!("first press creates");
        };
        assert_eq!(rel, "Daily/2026-11-20.md");
        // Second press: the template is not applied again; an entry is added.
        assert_eq!(
            create(&root, &settings).unwrap(),
            Today::Existing(rel.clone())
        );
        let at = time::macros::datetime!(2026-11-20 14:05 +02:00);
        let (source, cursor) = append_entry(&root, &rel, &settings, at, &drafts).unwrap();
        assert_eq!(source, "# 2026-11-20\n\n## Plan\n\n## 14:05\n");
        assert_eq!(cursor, source.len(), "the empty line under the heading");
        assert_eq!(std::fs::read_to_string(root.join(&rel)).unwrap(), source);
        // A note ending without a newline, and one with CRLF, stay tidy.
        std::fs::write(root.join(&rel), "a\r\nb").unwrap();
        let later = time::macros::datetime!(2026-11-20 18:30 +02:00);
        let (source, cursor) = append_entry(&root, &rel, &settings, later, &drafts).unwrap();
        assert_eq!(source, "a\r\nb\r\n\r\n## 18:30\r\n");
        assert_eq!(cursor, source.len());
        // An entry template: expanded, typing starts under its first line.
        std::fs::write(
            root.join("Templates/Entry.md"),
            "### {{time:HH:mm}} {{title}}\n- \n",
        )
        .unwrap();
        let custom = Settings {
            entry: "Templates/Entry".into(),
            ..settings.clone()
        };
        std::fs::write(root.join(&rel), "x\n").unwrap();
        let (source, cursor) = append_entry(&root, &rel, &custom, at, &drafts).unwrap();
        assert_eq!(source, "x\n\n### 14:05 2026-11-20\n- \n");
        assert_eq!(&source[cursor..], "- \n");
        let gone = Settings {
            entry: "Templates/Gone".into(),
            ..settings
        };
        assert!(append_entry(&root, &rel, &gone, at, &drafts).is_err());
        assert_eq!(
            std::fs::read_to_string(root.join(&rel)).unwrap(),
            source,
            "nothing added"
        );
    }

    /// #3187 review: a linked daily folder, or a linked year folder from
    /// the name format, never leads a write outside the vault.
    #[test]
    fn linked_daily_folders_are_refused_and_outside_notes_stay_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let drafts = dir.path().join("drafts");
        std::fs::create_dir_all(&drafts).unwrap();
        let at = time::macros::datetime!(2026-11-20 14:05 +02:00);
        let sentinel = "outside, do not touch\n";
        // `Daily` itself is a link to a folder outside the vault.
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("2026-11-20.md"), sentinel).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("Daily")).unwrap();
        let flat = Settings::default();
        let error = create(&root, &flat).unwrap_err().to_string();
        assert!(error.contains("Daily is a link"), "{error}");
        let error = append_entry(&root, "Daily/2026-11-20.md", &flat, at, &drafts)
            .unwrap_err()
            .to_string();
        assert!(error.contains("link"), "{error}");
        assert_eq!(
            std::fs::read_to_string(outside.join("2026-11-20.md")).unwrap(),
            sentinel
        );
        // An intermediate folder of the format (`Journal/2026`) is a link.
        let year = dir.path().join("year");
        std::fs::create_dir_all(&year).unwrap();
        std::fs::write(year.join("2026-11-20.md"), sentinel).unwrap();
        std::fs::create_dir_all(root.join("Journal")).unwrap();
        std::os::unix::fs::symlink(&year, root.join("Journal/2026")).unwrap();
        let nested = Settings {
            folder: "Journal".into(),
            format: "YYYY/YYYY-MM-DD".into(),
            ..Default::default()
        };
        let error = create(&root, &nested).unwrap_err().to_string();
        assert!(error.contains("Journal/2026 is a link"), "{error}");
        let error = append_entry(&root, "Journal/2026/2026-11-20.md", &nested, at, &drafts)
            .unwrap_err()
            .to_string();
        assert!(error.contains("link"), "{error}");
        assert_eq!(
            std::fs::read_to_string(year.join("2026-11-20.md")).unwrap(),
            sentinel
        );
        // A linked note file is not today's note either.
        std::fs::create_dir_all(root.join("Real")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("2026-11-20.md"),
            root.join("Real/2026-11-20.md"),
        )
        .unwrap();
        let linked_file = Settings {
            folder: "Real".into(),
            ..Default::default()
        };
        assert!(create(&root, &linked_file).is_err());
        assert!(append_entry(&root, "Real/2026-11-20.md", &linked_file, at, &drafts).is_err());
        assert_eq!(
            std::fs::read_to_string(outside.join("2026-11-20.md")).unwrap(),
            sentinel
        );
    }

    /// A recovery draft left at today's path (the note was deleted after an
    /// unsaved edit), as an editor leaves it.
    fn leave_draft(root: &Path, rel: &str, drafts: &Path, text: &str) {
        std::fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        std::fs::write(root.join(rel), "# saved\n").unwrap();
        {
            let mut editor = crate::file_editor::FileEditor::open(&root.join(rel), drafts).unwrap();
            editor.set_text(text.into()).unwrap();
        }
        std::fs::remove_file(root.join(rel)).unwrap();
    }

    /// #3182 (Oleg, beta 7925): a waiting draft never turns Today's note into
    /// «choose another name». Restore brings the draft back as the note.
    #[test]
    fn a_waiting_draft_is_offered_and_restore_brings_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let drafts = dir.path().join("drafts");
        let rel = "Daily/2026-11-20.md";
        leave_draft(&root, rel, &drafts, "my unsaved morning\n");
        let settings = Settings::default();
        assert_eq!(
            create(&root, &settings).unwrap(),
            Today::Draft {
                rel: rel.into(),
                text: "my unsaved morning\n".into()
            }
        );
        assert!(
            !root.join(rel).exists(),
            "nothing created before the choice"
        );
        assert_eq!(
            restore_draft(&root, rel, &drafts).unwrap(),
            Today::Created {
                rel: rel.into(),
                source: "my unsaved morning\n".into()
            }
        );
        assert_eq!(
            std::fs::read_to_string(root.join(rel)).unwrap(),
            "my unsaved morning\n"
        );
        assert!(
            !crate::file_editor::FileEditor::has_unsaved_draft(&root.join(rel), &drafts).unwrap()
        );
        assert_eq!(
            create(&root, &settings).unwrap(),
            Today::Existing(rel.into())
        );
    }

    /// Start fresh: the note comes from the template and opens clean; the
    /// draft stays in recovery.
    #[test]
    fn start_fresh_keeps_the_draft_in_recovery_and_creates_from_template() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(root.join("Templates")).unwrap();
        std::fs::write(root.join("Templates/Daily.md"), "# {{title}}\n\n## Plan\n").unwrap();
        let drafts = dir.path().join("drafts");
        let rel = "Daily/2026-11-20.md";
        leave_draft(&root, rel, &drafts, "my unsaved morning\n");
        let settings = Settings {
            template: "Templates/Daily".into(),
            ..Default::default()
        };
        assert!(matches!(
            create(&root, &settings).unwrap(),
            Today::Draft { .. }
        ));
        let fresh = start_fresh(
            &root,
            rel,
            &settings,
            &Catalog::load(&root).unwrap(),
            NOW,
            &drafts,
        )
        .unwrap();
        assert_eq!(
            fresh,
            Today::Created {
                rel: rel.into(),
                source: "# 2026-11-20\n\n## Plan\n".into()
            }
        );
        // The fresh note opens clean, not with the old draft.
        let editor = crate::file_editor::FileEditor::open(&root.join(rel), &drafts).unwrap();
        assert_eq!(editor.text(), "# 2026-11-20\n\n## Plan\n");
        assert!(!editor.dirty());
        drop(editor);
        // Recover notes still lists the draft.
        let listing = crate::source_history::drafts(&drafts, &root).unwrap();
        assert!(
            listing
                .versions
                .iter()
                .any(|v| v.text == "my unsaved morning\n"),
            "the draft stays in recovery"
        );
        // Pruning keeps it.
        crate::source_history::prune(&drafts).unwrap();
        let listing = crate::source_history::drafts(&drafts, &root).unwrap();
        assert!(listing
            .versions
            .iter()
            .any(|v| v.text == "my unsaved morning\n"));
    }

    /// #3190 review: the choice was shown for day D; the clock is at D+1,
    /// whose note has a draft of its own. Start fresh works on D only, and
    /// D+1's journal is untouched; a note that came back is only opened.
    #[test]
    fn start_fresh_works_on_the_shown_day_not_the_clock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let drafts = dir.path().join("drafts");
        let shown = "Daily/2026-11-20.md";
        let next = "Daily/2026-11-21.md";
        leave_draft(&root, shown, &drafts, "draft of the 20th\n");
        leave_draft(&root, next, &drafts, "draft of the 21st\n");
        let tomorrow = time::macros::datetime!(2026-11-21 00:05 +02:00);
        let settings = Settings::default();
        let catalog = Catalog::load(&root).unwrap();
        let fresh = start_fresh(&root, shown, &settings, &catalog, tomorrow, &drafts).unwrap();
        assert!(
            matches!(&fresh, Today::Created { rel, .. } if rel == shown),
            "{fresh:?}"
        );
        assert!(!root.join(next).exists());
        assert_eq!(
            crate::file_editor::FileEditor::unsaved_draft_text(&root.join(next), &drafts)
                .unwrap()
                .as_deref(),
            Some("draft of the 21st\n"),
            "the next day's draft stays attached to its note"
        );
        // The next day's note came back with unsaved edits: Start fresh for
        // it only opens it and leaves the journal for the recovery offer.
        std::fs::write(root.join(next), "# back\n").unwrap();
        assert_eq!(
            start_fresh(&root, next, &settings, &catalog, tomorrow, &drafts).unwrap(),
            Today::Existing(next.into())
        );
        assert!(
            crate::file_editor::FileEditor::has_unsaved_draft(&root.join(next), &drafts).unwrap()
        );
    }

    /// #3190 review: the chosen template is missing and the note's whole
    /// folder is gone, but its draft is kept: the draft is still offered and
    /// nothing is created; Restore needs no template; Start fresh falls back to
    /// a title-only note.
    #[test]
    fn a_draft_is_offered_without_a_template_and_without_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let drafts = dir.path().join("drafts");
        let rel = "Daily/2026-11-20.md";
        leave_draft(&root, rel, &drafts, "kept words\n");
        std::fs::remove_dir(root.join("Daily")).unwrap();
        let settings = Settings {
            template: "Templates/Gone".into(),
            ..Default::default()
        };
        assert_eq!(
            create(&root, &settings).unwrap(),
            Today::Draft {
                rel: rel.into(),
                text: "kept words\n".into()
            }
        );
        assert!(!root.join("Daily").exists(), "asking creates nothing");
        assert_eq!(
            restore_draft(&root, rel, &drafts).unwrap(),
            Today::Created {
                rel: rel.into(),
                source: "kept words\n".into()
            }
        );
        assert_eq!(
            std::fs::read_to_string(root.join(rel)).unwrap(),
            "kept words\n"
        );
        // Start fresh with the template still missing: title only.
        let other = "Daily/2026-11-19.md";
        leave_draft(&root, other, &drafts, "older words\n");
        let fresh = start_fresh(
            &root,
            other,
            &settings,
            &Catalog::load(&root).unwrap(),
            NOW,
            &drafts,
        )
        .unwrap();
        assert_eq!(
            fresh,
            Today::Created {
                rel: other.into(),
                source: "# 2026-11-19\n".into()
            }
        );
    }

    /// #3190 review: the note comes back (Sync) while the choice is open.
    /// Restore writes nothing and reports it as there, so it opens with its
    /// normal recovery offer; the draft stays waiting.
    #[test]
    fn restore_after_the_note_came_back_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let drafts = dir.path().join("drafts");
        let rel = "Daily/2026-11-20.md";
        leave_draft(&root, rel, &drafts, "kept words\n");
        assert!(matches!(
            create(&root, &Settings::default()).unwrap(),
            Today::Draft { .. }
        ));
        std::fs::write(root.join(rel), "# synced back\n").unwrap();
        assert_eq!(
            restore_draft(&root, rel, &drafts).unwrap(),
            Today::Existing(rel.into())
        );
        assert_eq!(
            std::fs::read_to_string(root.join(rel)).unwrap(),
            "# synced back\n"
        );
        assert!(
            crate::file_editor::FileEditor::has_unsaved_draft(&root.join(rel), &drafts).unwrap()
        );
    }

    #[test]
    fn templates_are_offered_from_the_templates_folder_or_templates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(root.join("Templates")).unwrap();
        std::fs::write(root.join("Templates/Meeting.md"), "").unwrap();
        std::fs::write(root.join("Templates/Daily Note.md"), "").unwrap();
        std::fs::write(root.join("Templates/notes.txt"), "").unwrap();
        // The default templates folder is not there: Templates/ is offered.
        let candidates = template_candidates(&root, &Catalog::load(&root).unwrap());
        assert_eq!(
            candidates,
            ["Templates/Daily Note.md", "Templates/Meeting.md"]
        );
        assert_eq!(
            suggested_template(&candidates).as_deref(),
            Some("Templates/Daily Note.md")
        );
        // Obsidian's templates folder wins when it has templates.
        std::fs::create_dir_all(root.join(".obsidian")).unwrap();
        std::fs::create_dir_all(root.join("_meta/tpl")).unwrap();
        std::fs::write(root.join("_meta/tpl/My daily plan.md"), "").unwrap();
        std::fs::write(
            root.join(".obsidian/templates.json"),
            r#"{"folder":"_meta/tpl"}"#,
        )
        .unwrap();
        let candidates = template_candidates(&root, &Catalog::load(&root).unwrap());
        assert_eq!(candidates, ["_meta/tpl/My daily plan.md"]);
        assert_eq!(
            suggested_template(&candidates).as_deref(),
            Some("_meta/tpl/My daily plan.md")
        );
        assert_eq!(suggested_template(&["Templates/Meeting.md".into()]), None);
    }

    #[test]
    fn layout_folder_and_default_folder_resolve_grove_and_plain_vaults() {
        let grove_yaml = r#"
version: 1
layers:
  state: "state/{domain}/{context}/{rest}"
  log: "log/{domain}/{context}/{kind}/{date}-{slug}.md"
domains:
  - { area: Dev, dir: dev }
  - { area: Life, dir: life }
default_context: common
types:
  daily: { layer: log, kind: daily }
legacy:
  - { match: "Daily/2026/sync.md", layer: state, target: "state/life/journal/sync.md", reason: "scratch" }
  - { match: "Daily/**", layer: log, domain: Life, context: journal, kind: daily }
"#;
        assert_eq!(
            parse_layout_yaml_daily_folder(grove_yaml, None).as_deref(),
            Some("log/life/journal/daily")
        );

        let dir = tempfile::tempdir().unwrap();
        // Plain vault: no layout folder configured; default is Daily.
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let plain_folders = crate::vault_conventions::Folders::load(&plain);
        assert_eq!(layout_folder(&plain, &plain_folders), None);
        assert_eq!(default_folder(&plain, &plain_folders), "Daily");

        // Layout vault with @Schema/layout.yaml: configured to log/life/journal/daily.
        let grove = dir.path().join("grove");
        std::fs::create_dir_all(grove.join(".okilum")).unwrap();
        std::fs::create_dir_all(grove.join("@Schema")).unwrap();
        std::fs::write(grove.join("@Schema/layout.yaml"), grove_yaml).unwrap();
        std::fs::write(
            grove.join(".okilum/vault.json"),
            r#"{
              "name": "Grove",
              "layout": {
                "schema_version": 1,
                "managed_by": "gardener",
                "contract": "@Schema/layout.yaml",
                "roots": {"inbox":"inbox","sources":"sources","knowledge":"knowledge","state":"state","log":"log","views":"@views"},
                "domains": [{"id":"dev","name":"Dev","path":"state/dev"},{"id":"life","name":"Life","path":"state/life"}],
                "generated_at": "2026-12-06T00:00:00Z"
              }
            }"#,
        )
        .unwrap();
        let grove_folders = crate::vault_conventions::Folders::load(&grove);
        assert_eq!(
            layout_folder(&grove, &grove_folders).as_deref(),
            Some("log/life/journal/daily")
        );
        assert_eq!(
            default_folder(&grove, &grove_folders),
            "log/life/journal/daily"
        );

        // Layout vault without layout.yaml: an existing log/<domain>/<context>/daily folder is never
        // configuration (the dialog still shows); a unique one only prefills default_folder, and
        // multiple ones stay ambiguous while default_folder is still non-empty.
        let managed = dir.path().join("managed");
        std::fs::create_dir_all(managed.join(".okilum")).unwrap();
        std::fs::write(
            managed.join(".okilum/vault.json"),
            r#"{
              "layout": {
                "schema_version": 1,
                "managed_by": "gardener",
                "contract": "@Schema/layout.yaml",
                "roots": {"inbox":"inbox","sources":"sources","knowledge":"knowledge","state":"state","log":"log","views":"@views"},
                "domains": [{"id":"dev","name":"Dev","path":"state/dev"},{"id":"health","name":"Health","path":"state/health"}],
                "generated_at": "2026-12-06T00:00:00Z"
              }
            }"#,
        )
        .unwrap();
        let managed_folders = crate::vault_conventions::Folders::load(&managed);
        assert_eq!(layout_folder(&managed, &managed_folders), None);
        assert_eq!(
            default_folder(&managed, &managed_folders),
            "log/dev/common/daily"
        );

        std::fs::create_dir_all(managed.join("log/health/sleep/daily")).unwrap();
        assert_eq!(
            layout_folder(&managed, &managed_folders),
            None,
            "an existing folder alone never skips the setup dialog"
        );
        assert_eq!(
            default_folder(&managed, &managed_folders),
            "log/health/sleep/daily"
        );

        std::fs::create_dir_all(managed.join("log/dev/okilum/daily")).unwrap();
        assert_eq!(layout_folder(&managed, &managed_folders), None);
        assert_eq!(
            default_folder(&managed, &managed_folders),
            "log/dev/common/daily",
            "multiple daily folders without a layout rule do not guess"
        );
    }
}
