//! Quick Open result presentation: section assembly, title/location/snippet
//! formatting, and row rendering helpers (#3516, epic #3241).
//!
//! Query policy and state live in `quick_open_model`; GPUI event handling and
//! landing stay in `okilum-shell::quick_open`.
use crate::projects_picker::{activity_badge, avatar_slot, picker::Row as ProjectRow, row_icon};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, Stateful, Styled as _,
};
use gpui_component::{h_flex, v_flex, Icon, IconName, Sizable as _};
use okilum_core::quick_open::FileFilter;
use okilum_core::search_snippet::{plain_snippet, MatchContext, PlainSnippet};
use okilum_core::vault::Vault;
use okilum_core::SearchHit;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Pins and projects past these counts stay in the title bar and the switcher.
pub const PINNED_SHOWN: usize = 9;
pub const PROJECTS_SHOWN: usize = 5;
/// Rows one palette query returns, in both modes.
pub const QUERY_LIMIT: usize = 100;

/// One row of the Recent or Pinned menu, shared with Quick Open sections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NavEntry {
    pub path: String,
    /// Owning vault for entries that carry an absolute path.
    pub vault_root: Option<PathBuf>,
    pub label: String,
    /// The parent folder's name; none at the scope's root.
    pub location: Option<String>,
    pub age: Option<String>,
    /// Unix seconds behind `age`; orders Recent (all vaults) (#3752).
    pub at: Option<u64>,
    pub folder: bool,
    /// An untitled draft that was never saved (#1528).
    pub unsaved: bool,
}

impl NavEntry {
    pub fn file(path: &str, label: String) -> Self {
        Self {
            path: path.into(),
            label,
            ..Self::default()
        }
    }

    pub fn external_vault_target(&self) -> Option<(&Path, &str)> {
        let root = self.vault_root.as_deref()?;
        Some((
            root,
            Path::new(&self.path).strip_prefix(root).ok()?.to_str()?,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteSection {
    Pinned,
    Recent,
    Projects,
    Files,
}

impl PaletteSection {
    pub const ALL: [PaletteSection; 4] = [
        PaletteSection::Pinned,
        PaletteSection::Recent,
        PaletteSection::Projects,
        PaletteSection::Files,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PaletteSection::Pinned => "Pinned",
            PaletteSection::Recent => "Recent",
            PaletteSection::Projects => "Projects",
            PaletteSection::Files => "Files",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            PaletteSection::Pinned => "pinned",
            PaletteSection::Recent => "recent",
            PaletteSection::Projects => "projects",
            PaletteSection::Files => "files",
        }
    }
}

/// One selectable palette row, in the order shown.
#[derive(Clone, Debug)]
pub enum PaletteItem {
    SwitchWindowMode,
    CopyAsMarkdown,
    CopyWithFormatting,
    CopyAsJira,
    CopyForAgent,
    CopyLinkToBlock,
    ShareNote,
    CheckNote,
    AgentQueueEdit,
    PasteFromJira,
    OpenTerminal,
    /// «Open in terminal» for the open file's folder (#2837).
    OpenInTerminal,
    TerminalSettings,
    /// Empties this vault's Recent lists; the toast offers Undo.
    ClearRecent,
    /// A Pinned or Recent note or folder, as the title-bar menus list it.
    Note(NavEntry),
    /// Boxed: a row carries its project, icon included (#1627).
    Project(Box<ProjectRow>),
    /// Opens the full project switcher with the same query.
    AllProjects,
    /// Opens the vault's Пульт (`start.dashboard`, #3582).
    VaultDashboard,
    /// Index into `Palette::rows`.
    File(usize),
}

/// The synchronous sections, recomputed on every edit. Files arrive from the
/// query worker into `Palette::rows`.
#[derive(Clone, Default)]
pub struct Sections {
    pub pinned: Vec<NavEntry>,
    pub recent: Vec<NavEntry>,
    pub projects: Vec<ProjectRow>,
    /// The vault has projects: «All projects…» is offered even when the query
    /// matches none of the few shown here.
    pub any_project: bool,
}

/// What the palette's list draws, line by line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Header(PaletteSection),
    Hint(String),
    Item(usize),
}

/// Reader state flags needed to decide which command rows appear in the palette.
pub struct PaletteCommandContext<'a> {
    pub read_copy_available: bool,
    pub use_html: bool,
    pub markdown_editing: bool,
    pub can_check_note: bool,
    pub read_only: bool,
    pub single_file: bool,
    pub has_selected_file: bool,
    pub window_mode_label: &'a str,
    pub has_active_project: bool,
    pub clear_recent_available: bool,
    /// The vault opens a Пульт (`start.dashboard` in `.okilum/vault.json`).
    pub vault_dashboard: bool,
}

/// The Quick Open row and the title-bar button of the vault's Пульт (#3582).
pub const VAULT_DASHBOARD_LABEL: &str = "Dashboard";

/// Words that find the Пульт row in Quick Open.
fn vault_dashboard_matches(query: &str) -> bool {
    query.is_empty()
        || ["dashboard", "пульт", "pult", "control plane"]
            .iter()
            .any(|word| word.contains(query))
}

/// State needed to build section headers and hints around palette items.
pub struct LineState<'a> {
    pub full_text: bool,
    pub files_first: bool,
    pub scope: &'a str,
    pub filter: FileFilter,
    pub query: &'a str,
    pub idle: bool,
    pub rows_empty: bool,
}

/// What a row stands for, independent of its place in the list.
pub fn palette_key(
    (section, item): &(PaletteSection, PaletteItem),
    rows: &[SearchHit],
) -> (PaletteSection, String) {
    let key = match item {
        PaletteItem::Note(entry) => entry.path.clone(),
        PaletteItem::Project(row) => row.key.t3_id.clone().unwrap_or_default(),
        PaletteItem::CopyAsMarkdown => "copy-as-markdown".into(),
        PaletteItem::CopyWithFormatting => "copy-with-formatting".into(),
        PaletteItem::CopyAsJira => "copy-as-jira".into(),
        PaletteItem::CopyForAgent => "copy-for-agent".into(),
        PaletteItem::CopyLinkToBlock => "copy-link-to-block".into(),
        PaletteItem::ShareNote => "share-note".into(),
        PaletteItem::CheckNote => "check-note".into(),
        PaletteItem::AgentQueueEdit => "agent-queue-edit".into(),
        PaletteItem::PasteFromJira => "paste-from-jira".into(),
        PaletteItem::SwitchWindowMode => "switch-window-mode".into(),
        PaletteItem::OpenTerminal => "open-terminal".into(),
        PaletteItem::OpenInTerminal => "open-in-terminal".into(),
        PaletteItem::TerminalSettings => "terminal-settings".into(),
        PaletteItem::ClearRecent => "clear-recent".into(),
        PaletteItem::AllProjects => String::new(),
        PaletteItem::VaultDashboard => "vault-dashboard".into(),
        PaletteItem::File(row) => rows
            .get(*row)
            .map(|hit| hit.path.clone())
            .unwrap_or_default(),
    };
    (*section, key)
}

/// Every selectable row in display order. The earlier section owns any
/// duplicate between Files and Pinned or Recent.
pub fn assemble_items(
    full_text: bool,
    files_first: bool,
    raw_query: &str,
    sections: &Sections,
    rows: &[SearchHit],
    commands: &PaletteCommandContext<'_>,
) -> Vec<(PaletteSection, PaletteItem)> {
    let file_items = || (0..rows.len()).map(|ix| (PaletteSection::Files, PaletteItem::File(ix)));
    if full_text {
        return file_items().collect();
    }
    let mut items = Vec::new();
    let mut shown_files = HashSet::new();
    if files_first {
        items.extend(file_items());
        shown_files.extend(rows.iter().map(|hit| hit.path.as_str()));
    }
    let trimmed = raw_query.trim();
    let query = trimmed.to_lowercase();
    if commands.read_copy_available && !query.is_empty() {
        for (label, item) in [
            ("copy as markdown", PaletteItem::CopyAsMarkdown),
            ("copy as rich text", PaletteItem::CopyWithFormatting),
        ] {
            if label.contains(&query)
                && (!matches!(item, PaletteItem::CopyWithFormatting) || !commands.use_html)
            {
                items.push((PaletteSection::Files, item));
            }
        }
    }
    if !query.is_empty() {
        if commands.can_check_note && "check note".contains(&query) {
            items.push((PaletteSection::Files, PaletteItem::CheckNote));
        }
        if (commands.read_copy_available || commands.markdown_editing)
            && "copy as jira".contains(&query)
        {
            items.push((PaletteSection::Files, PaletteItem::CopyAsJira));
        }
        if (commands.read_copy_available || commands.markdown_editing)
            && "copy for agent".contains(&query)
        {
            items.push((PaletteSection::Files, PaletteItem::CopyForAgent));
        }
        if (commands.read_copy_available || commands.markdown_editing)
            && "copy link to block".contains(&query)
        {
            items.push((PaletteSection::Files, PaletteItem::CopyLinkToBlock));
        }
        // #3997: matches "share", "share note" and "pomoi".
        if (commands.read_copy_available || commands.markdown_editing)
            && !commands.single_file
            && "share note pomoi".contains(&query)
        {
            items.push((PaletteSection::Files, PaletteItem::ShareNote));
        }
        if (commands.read_copy_available || commands.markdown_editing)
            && "agent: queue edit".contains(&query)
        {
            items.push((PaletteSection::Files, PaletteItem::AgentQueueEdit));
        }
        if commands.markdown_editing && "paste as markdown from jira".contains(&query) {
            items.push((PaletteSection::Files, PaletteItem::PasteFromJira));
        }
    }
    // A folder view has no file yet and still converts to a vault (#3098).
    if !commands.read_only
        && (commands.single_file || commands.has_selected_file)
        && !trimmed.is_empty()
        && commands.window_mode_label.to_lowercase().contains(&query)
    {
        items.push((PaletteSection::Files, PaletteItem::SwitchWindowMode));
    }
    if commands.has_selected_file && !trimmed.is_empty() && "open in terminal".contains(&query) {
        items.push((PaletteSection::Files, PaletteItem::OpenInTerminal));
    }
    if commands.has_active_project
        && !trimmed.is_empty()
        && "open terminal".contains(&raw_query.to_lowercase())
    {
        items.push((PaletteSection::Projects, PaletteItem::OpenTerminal));
    }
    if commands.has_active_project
        && !trimmed.is_empty()
        && "terminal settings".contains(&raw_query.to_lowercase())
    {
        items.push((PaletteSection::Projects, PaletteItem::TerminalSettings));
    }
    if commands.clear_recent_available {
        items.push((PaletteSection::Files, PaletteItem::ClearRecent));
    }
    for (section, entries) in [
        (PaletteSection::Pinned, &sections.pinned),
        (PaletteSection::Recent, &sections.recent),
    ] {
        items.extend(
            entries
                .iter()
                .filter(|entry| !shown_files.contains(entry.path.as_str()))
                .map(|entry| (section, PaletteItem::Note(entry.clone()))),
        );
    }
    if commands.vault_dashboard && vault_dashboard_matches(&query) {
        items.push((PaletteSection::Projects, PaletteItem::VaultDashboard));
    }
    items.extend(sections.projects.iter().map(|row| {
        (
            PaletteSection::Projects,
            PaletteItem::Project(Box::new(row.clone())),
        )
    }));
    if sections.any_project {
        items.push((PaletteSection::Projects, PaletteItem::AllProjects));
    }
    if !files_first {
        let shown: HashSet<_> = sections
            .pinned
            .iter()
            .chain(&sections.recent)
            .map(|entry| entry.path.as_str())
            .collect();
        items.extend(
            rows.iter()
                .enumerate()
                .filter(|(_, hit)| !shown.contains(hit.path.as_str()))
                .map(|(ix, _)| (PaletteSection::Files, PaletteItem::File(ix))),
        );
    }
    items
}

/// Tab / ⇧Tab: the index of the first row in the next or previous section that
/// has rows, wrapping around.
pub fn next_section_item(
    items: &[(PaletteSection, PaletteItem)],
    selected: usize,
    delta: isize,
) -> Option<usize> {
    let (current, _) = items.get(selected)?;
    let at = |section: PaletteSection| {
        PaletteSection::ALL
            .iter()
            .position(|s| *s == section)
            .unwrap_or(0) as isize
    };
    let here = at(*current);
    let count = PaletteSection::ALL.len() as isize;
    for step in 1..count {
        let section =
            PaletteSection::ALL[(here + delta.signum() * step).rem_euclid(count) as usize];
        if let Some(ix) = items.iter().position(|(s, _)| *s == section) {
            return Some(ix);
        }
    }
    None
}

/// Section headers and hints around the rows (names mode); content
/// search is the bare list of matches.
pub fn palette_lines(items: &[(PaletteSection, PaletteItem)], state: &LineState<'_>) -> Vec<Line> {
    if state.full_text {
        return (0..items.len()).map(Line::Item).collect();
    }
    let mut lines = Vec::new();
    let mut sections = PaletteSection::ALL;
    if state.files_first {
        sections.rotate_right(1);
    }
    for section in sections {
        let first = lines.len();
        for (ix, _) in items.iter().enumerate().filter(|(_, (s, _))| *s == section) {
            lines.push(Line::Item(ix));
        }
        let has_rows = lines.len() > first;
        if section == PaletteSection::Files && !has_rows {
            // Files always says what it would list.
            let files = match state.filter {
                FileFilter::Default => "files",
                FileFilter::AgentFiles => "agent files",
            };
            if state.query.is_empty() {
                lines.push(Line::Hint(format!(
                    "Type to search {files} in {}",
                    state.scope
                )));
            } else if state.idle && state.rows_empty {
                lines.push(Line::Hint(format!("No matching {files}")));
            }
        }
        if lines.len() > first {
            lines.insert(first, Line::Header(section));
        }
    }
    lines
}

pub fn palette_result_count(
    full_text: bool,
    row_count: usize,
    items: &[(PaletteSection, PaletteItem)],
) -> String {
    let (count, noun) = if full_text {
        (row_count, ("match", "matches"))
    } else {
        let files = items
            .iter()
            .filter(|(_, item)| matches!(item, PaletteItem::File(_)))
            .count();
        (files, ("file", "files"))
    };
    // The query cap is reached before Pinned/Recent deduplication.
    let capped = row_count >= QUERY_LIMIT;
    match count {
        0 => String::new(),
        _ if capped => format!("{QUERY_LIMIT}+ {} · ", noun.1),
        1 => format!("1 {} · ", noun.0),
        n => format!("{n} {} · ", noun.1),
    }
}

pub fn palette_footer(
    message: &str,
    full_text: bool,
    input_empty: bool,
    row_count: usize,
    items: &[(PaletteSection, PaletteItem)],
) -> String {
    if !message.is_empty() {
        return message.to_owned();
    }
    let escape = if input_empty {
        "Esc Close"
    } else {
        "Esc Clear"
    };
    let count = palette_result_count(full_text, row_count, items);
    if full_text {
        format!("{count}↑ ↓ Select · Enter Open · {escape}")
    } else {
        format!("{count}↑ ↓ Move · ↵ Open · Tab Next section · {escape}")
    }
}

/// Keep the entries the query matches, best match first, ranked like Files
/// (#645 titles, #1562 aliases). Ties keep the list's own order.
pub fn matching(
    entries: Vec<NavEntry>,
    query: &str,
    aliases: &BTreeMap<String, Vec<String>>,
) -> Vec<NavEntry> {
    if query.trim().is_empty() {
        return entries;
    }
    let notes: Vec<_> = entries
        .iter()
        .map(|entry| okilum_core::vault::Note {
            path: entry.path.clone(),
            title: entry
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&entry.path)
                .trim_end_matches(".md")
                .to_owned(),
        })
        .collect();
    let titles: HashMap<_, _> = entries
        .iter()
        .map(|entry| (entry.path.clone(), entry.label.clone()))
        .collect();
    // Oldest first, so the earlier entry wins a tie.
    let order: Vec<_> = entries.iter().rev().map(|e| e.path.clone()).collect();
    let mut entries: HashMap<_, _> = entries.into_iter().map(|e| (e.path.clone(), e)).collect();
    okilum_core::quick_open::search_named(&notes, &titles, aliases, query, &order, usize::MAX)
        .into_iter()
        .filter_map(|note| entries.remove(&note.path))
        .collect()
}

/// Pinned and Recent rows the file filter admits (#1589). A folder is never
/// an agent file: it stays in the default view and leaves the Agent files view.
pub fn filtered_entries(entries: Vec<NavEntry>, filter: FileFilter) -> Vec<NavEntry> {
    entries
        .into_iter()
        .filter(|entry| {
            if entry.folder {
                filter == FileFilter::Default
            } else {
                filter.admits(&entry.path)
            }
        })
        .collect()
}

pub fn is_markdown(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// Folder notes (`@index`, `index`, `README`) are titled by their folder.
pub fn is_folder_note(path: &str) -> bool {
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    is_markdown(path)
        && ["@index", "index", "readme"]
            .iter()
            .any(|name| stem.eq_ignore_ascii_case(name))
}

/// Excalidraw's compound extension identifies the format, not the drawing name.
/// Keep canonical paths intact; use this only for display labels.
pub fn drawing_title(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    [".excalidraw.md", ".excalidraw"]
        .into_iter()
        .find(|suffix| lower.ends_with(suffix))
        .map(|suffix| name[..name.len() - suffix.len()].to_owned())
}

/// Folder title without filesystem reads, shared by search results and Inbox.
pub fn folder_note_title(vault_name: &str, path: &str) -> Option<String> {
    if !is_folder_note(path) {
        return None;
    }
    Some(
        Path::new(path)
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or(vault_name)
            .to_owned(),
    )
}

/// Canonical indexed-inventory paths from the query snapshot. AgentSearch
/// applies the exact file-class filter before the engine top-N (#1589).
pub fn eligible_paths(vault: &Vault) -> Vec<String> {
    vault
        .notes
        .iter()
        .map(|note| &note.path)
        .chain(
            vault
                .entries
                .iter()
                .filter(|entry| entry.kind == okilum_core::vault::EntryKind::Attachment)
                .map(|entry| &entry.path),
        )
        .cloned()
        .collect()
}

/// A note's display title from its first 16 KiB: first `# ` heading, then a
/// frontmatter `title:`, else `None` (callers fall back to the file name).
pub fn display_title(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut head = Vec::with_capacity(16 * 1024);
    std::fs::File::open(path)
        .ok()?
        .take(16 * 1024)
        .read_to_end(&mut head)
        .ok()?;
    okilum_core::note_title::from_prefix(&head)
}

/// Primary line (#645): the note title the backlinks panel uses (first H1,
/// then frontmatter title, then file name), never the `.md` file name. Other
/// files keep their extension. Ranking still uses the file name and path too.
/// Called on the query worker, never during rendering.
pub fn result_title(root: &Path, titles: &HashMap<String, String>, hit: &SearchHit) -> String {
    let path = root.join(&hit.path);
    if let Some(title) = drawing_title(&hit.path) {
        return title;
    }
    if !is_markdown(&hit.path) {
        return hit.path.rsplit('/').next().unwrap_or(&hit.path).to_owned();
    }
    let vault_name = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Vault");
    if let Some(folder) = folder_note_title(vault_name, &hit.path) {
        return folder;
    }
    titles
        .get(&hit.path)
        .cloned()
        .or_else(|| {
            let head = okilum_core::vault::read_note_source_prefix(root, &path, 16 * 1024).ok()?;
            okilum_core::note_title::from_prefix(&head)
        })
        .unwrap_or_else(|| hit.title.clone())
}

/// Muted second line (#645): the containing folder, not the file path. A
/// folder note is already titled by its folder, so it shows that folder's
/// parent. Notes at the top level show the vault's name.
pub fn result_location(vault_name: &str, path: &str) -> String {
    let parent = |path: &str| {
        path.rsplit_once('/')
            .map_or("", |(folder, _)| folder)
            .to_owned()
    };
    let mut folder = parent(path);
    if is_folder_note(path) {
        folder = parent(&folder);
    }
    if folder.is_empty() {
        vault_name.to_owned()
    } else {
        folder.replace('/', " / ")
    }
}

pub fn exact_note_fragment(query: &str) -> Option<(&str, &str)> {
    let (path, fragment) = query.split_once('#')?;
    let path = path.trim();
    let fragment = fragment.trim();
    (path.to_ascii_lowercase().ends_with(".md") && !fragment.is_empty()).then_some((path, fragment))
}

/// The folder a content-search result lives in, as breadcrumb-style text
/// (#654). Empty for a note at the vault root.
pub fn result_folder(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(dir, _)| dir.split('/').collect::<Vec<_>>().join(" › "))
        .unwrap_or_default()
}

/// Literal whole-word highlights for displayed labels. Keep complex search
/// syntax out of this presentation-only fallback; content marks come from Tantivy.
pub fn label_matches(text: &str, query: &str) -> Vec<Range<usize>> {
    let query = query
        .strip_prefix("path:")
        .or_else(|| query.strip_prefix("title:"))
        .unwrap_or(query);
    if query.contains([':', '"', '(', ')', '[', ']', '{', '}', '^', '~', '*', '\\']) {
        return vec![];
    }
    if query
        .split_whitespace()
        .any(|term| matches!(term, "AND" | "OR" | "NOT") || term.starts_with(['-', '+']))
    {
        return vec![];
    }
    let terms: Vec<_> = query
        .split_whitespace()
        .filter(|term| !matches!(*term, "AND" | "OR" | "NOT") && !term.starts_with(['-', '+']))
        .map(|term| {
            term.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|term| !term.is_empty())
        .collect();
    let mut ranges = Vec::new();
    let mut start = None;
    for (at, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        if ch.is_alphanumeric() {
            start.get_or_insert(at);
        } else if let Some(from) = start.take() {
            if terms.contains(&text[from..at].to_lowercase()) {
                ranges.push(from..at);
            }
        }
    }
    ranges
}

/// The title already has its own row. Remove only an exact leading repeat
/// from the display snippet; the original hit still drives jump-to-match.
pub fn without_repeated_title(mut snippet: PlainSnippet, title: &str) -> PlainSnippet {
    if title.is_empty() {
        return snippet;
    }
    let Some(rest) = snippet.text.strip_prefix(title) else {
        return snippet;
    };
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return snippet;
    }
    let start = snippet.text.len() - rest.trim_start().len();
    snippet.text.drain(..start);
    snippet.highlights = snippet
        .highlights
        .into_iter()
        .filter_map(|range| {
            (range.end > start).then(|| range.start.saturating_sub(start)..range.end - start)
        })
        .collect();
    snippet
}

/// A hit whose only match is the file name while the displayed title (the first
/// H1) differs from it would look unrelated. Say where the word was found, in
/// the same quiet style as "Link target: …" (#921). Nothing is added when the
/// title, the folder, the body, a property or a hidden link already explains it.
pub fn file_name_context(
    path: &str,
    title: &str,
    snippet: &PlainSnippet,
    query: &str,
) -> Option<MatchContext> {
    const PREFIX: &str = "File name: ";
    if !snippet.highlights.is_empty()
        || snippet.hidden_match.is_some()
        || snippet.property_match.is_some()
    {
        return None;
    }
    let name = Vault::title_of(path);
    if name == title
        || !label_matches(title, query).is_empty()
        || !label_matches(&result_folder(path), query).is_empty()
    {
        return None;
    }
    let found = label_matches(&name, query);
    if found.is_empty() {
        return None;
    }
    Some(MatchContext {
        text: format!("{PREFIX}{name}"),
        highlights: found
            .into_iter()
            .map(|range| range.start + PREFIX.len()..range.end + PREFIX.len())
            .collect(),
        ..Default::default()
    })
}

pub fn result_snippet(
    root: &Path,
    titles: &HashMap<String, String>,
    vault: &Vault,
    hit: &SearchHit,
    query: &str,
) -> PlainSnippet {
    let mut snippet = hit
        .display_snippet
        .clone()
        .unwrap_or_else(|| plain_snippet(&hit.snippet_html));
    if let Some(reason) = &mut snippet.hidden_match {
        reason.resolve_link_labels(|target, wiki| {
            let resolution = if wiki {
                vault.resolve_from(target, &hit.path)
            } else {
                vault.resolve_markdown(target, &hit.path)
            };
            match resolution {
                okilum_core::vault::Resolution::Resolved { path } => {
                    let vault_name = root
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("Vault");
                    folder_note_title(vault_name, &path)
                        .or_else(|| titles.get(&path).cloned())
                        .unwrap_or_else(|| Vault::title_of(&path))
                }
                other => {
                    let name = target
                        .split(['#', '^'])
                        .next()
                        .unwrap_or(target)
                        .rsplit('/')
                        .next()
                        .unwrap_or(target)
                        .trim_end_matches(".md");
                    format!(
                        "{} · {name}",
                        if matches!(other, okilum_core::vault::Resolution::Ambiguous { .. }) {
                            "Ambiguous"
                        } else {
                            "Missing"
                        }
                    )
                }
            }
        });
    }
    let mut snippet = without_repeated_title(snippet, &hit.title);
    snippet.name_match = file_name_context(&hit.path, &hit.title, &snippet, query);
    snippet
}

/// A one-line preview must reach the match before the trailing ellipsis.
/// Retain a little context and remap byte ranges on Unicode boundaries.
pub fn visible_snippet(snippet: &PlainSnippet) -> PlainSnippet {
    let Some(first) = snippet.highlights.first() else {
        return snippet.clone();
    };
    let start = snippet.text[..first.start]
        .char_indices()
        .rev()
        .nth(28)
        .map_or(0, |(at, _)| at);
    if start == 0 {
        return snippet.clone();
    }
    let start = snippet.text[start..first.start]
        .char_indices()
        .find(|(_, ch)| ch.is_whitespace())
        .map_or(start, |(at, ch)| start + at + ch.len_utf8());
    let prefix = "…";
    PlainSnippet {
        text: format!("{prefix}{}", &snippet.text[start..]),
        highlights: snippet
            .highlights
            .iter()
            .map(|r| r.start - start + prefix.len()..r.end - start + prefix.len())
            .collect(),
        hidden_match: snippet.hidden_match.clone(),
        property_match: snippet.property_match.clone(),
        name_match: snippet.name_match.clone(),
    }
}

/// Keep the reason's human prefix while bringing a distant value match into view.
pub fn visible_context(reason: &MatchContext) -> MatchContext {
    use unicode_segmentation::UnicodeSegmentation;
    let Some(first) = reason.highlights.first() else {
        return reason.clone();
    };
    let prefix = reason.text.find(": ").map_or(0, |at| at + 2);
    if first.start <= prefix {
        return reason.clone();
    }
    let start = reason.text[prefix..first.start]
        .grapheme_indices(true)
        .rev()
        .nth(28)
        .map_or(prefix, |(at, _)| prefix + at);
    if start == prefix {
        return reason.clone();
    }
    let lead = prefix + '…'.len_utf8();
    MatchContext {
        text: format!("{}…{}", &reason.text[..prefix], &reason.text[start..]),
        highlights: reason
            .highlights
            .iter()
            .filter_map(|r| {
                if r.end <= prefix {
                    Some(r.clone())
                } else if r.end > start {
                    Some(r.start.max(start) - start + lead..r.end - start + lead)
                } else {
                    None
                }
            })
            .collect(),
        ..Default::default()
    }
}

pub fn quiet_label(text: String, muted: Hsla) -> Div {
    div()
        .flex_none()
        .text_size(px(12.))
        .text_color(muted)
        .whitespace_nowrap()
        .child(text)
}

pub fn render_section_header(
    section: PaletteSection,
    jump_hint: Option<String>,
    muted: Hsla,
) -> AnyElement {
    h_flex()
        .id(("quick-open-section", section as usize))
        .debug_selector(move || format!("quick-open-section-{}", section.id()))
        .w_full()
        .flex_none()
        .px_3()
        .pt_2()
        .pb_0p5()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(muted)
        .child(div().flex_1().child(section.label()))
        .when_some(jump_hint, |header, key| header.child(key))
        .into_any_element()
}

pub fn render_hint_line(text: String, muted: Hsla) -> AnyElement {
    div()
        .w_full()
        .flex_none()
        .px_3()
        .py_1()
        .text_sm()
        .text_color(muted)
        .child(text)
        .into_any_element()
}

pub fn render_note_row(row: Stateful<Div>, entry: &NavEntry, muted: Hsla) -> Stateful<Div> {
    row.child(
        (if entry.folder {
            Icon::new(IconName::Folder)
        } else {
            crate::file_glyph::for_path(&entry.path)
        })
        .small()
        .text_color(muted),
    )
    .child(
        v_flex()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .text_sm()
                    .line_height(px(20.))
                    .truncate()
                    .child(entry.label.clone()),
            )
            .when_some(entry.location.clone(), |column, location| {
                column.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(muted)
                        .truncate()
                        .child(location),
                )
            }),
    )
    .when_some(entry.age.clone(), |row, age| {
        row.child(quiet_label(age, muted))
    })
}

/// The Projects list's row (#1520): icon slot, name, muted domain; no kind text
/// column. Reuses the shared `projects_picker` primitives directly.
pub fn render_project_row(
    row: Stateful<Div>,
    project: &ProjectRow,
    active: bool,
    muted: Hsla,
    cx: &App,
) -> AnyElement {
    row.h(px(32.))
        .child(
            div()
                .text_color(muted)
                .child(avatar_slot(Some(row_icon(project, cx)))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .truncate()
                .child(project.project.name.clone()),
        )
        .when_some(project.t3.as_ref(), |row, t3| {
            row.child(activity_badge(&t3.activity, cx))
                .child(quiet_label(
                    t3.repository.clone().unwrap_or_default(),
                    muted,
                ))
                .child(quiet_label(project.location.clone(), muted))
        })
        .child(quiet_label(project.domain.clone(), muted))
        .child(
            div()
                .w(px(14.))
                .flex_none()
                .when(active, |d| d.child(Icon::new(IconName::Check).small())),
        )
        .into_any_element()
}

pub fn render_command_row(
    row: Stateful<Div>,
    debug_selector: Option<&'static str>,
    label: impl Into<SharedString>,
    flex_label: bool,
    trailing: Option<AnyElement>,
) -> AnyElement {
    let label = label.into();
    row.when_some(debug_selector, |row, selector| {
        row.debug_selector(move || selector.into())
    })
    .h(px(30.))
    .text_sm()
    .when(flex_label, |row| {
        row.child(div().flex_1().child(label.clone()))
    })
    .when(!flex_label, |row| row.child(label))
    .when_some(trailing, |row, trailing| row.child(trailing))
    .into_any_element()
}

pub fn render_all_projects_row(row: Stateful<Div>, muted: Hsla) -> AnyElement {
    row.h(px(30.))
        .text_sm()
        .text_color(muted)
        .child("All projects…")
        .into_any_element()
}

/// The folders between `folder` and a note, outermost first. Empty for a note
/// at the root of what the list shows.
fn parent_parts<'a>(path: &'a str, folder: &str) -> Vec<&'a str> {
    let inside = if folder.is_empty() {
        path
    } else {
        path.strip_prefix(folder)
            .and_then(|rest| rest.strip_prefix('/'))
            .unwrap_or(path)
    };
    let mut parts: Vec<&str> = inside.split('/').collect();
    parts.pop();
    parts
}

/// The context label of every `(display name, path)` row of one list, in
/// order. A name that is unique keeps what [`location`] gives: the parent
/// folder's name. When rows share a display name, each of them gets the
/// shortest folder-path suffix no other row of that name shares, like the
/// tab titles of an editor: `assistant/state.md` in three projects reads
/// «karaoke/assistant», «ok-player/assistant», «x/assistant». Two rows
/// that no folder tells apart, the same name in one folder, end in their file
/// names. Rows listing the same path are one note, never a collision.
pub fn contexts(rows: &[(&str, &str)], folder: &str) -> Vec<Option<String>> {
    let parts: Vec<Vec<&str>> = rows
        .iter()
        .map(|(_, path)| parent_parts(path, folder))
        .collect();
    let suffix = |row: usize, depth: usize| {
        let parts = &parts[row];
        parts[parts.len().saturating_sub(depth)..].join("/")
    };
    rows.iter()
        .enumerate()
        .map(|(row, (name, path))| {
            let rivals: Vec<usize> = (0..rows.len())
                .filter(|&other| rows[other].0 == *name && rows[other].1 != *path)
                .collect();
            let Some(nearest) = parts[row].last() else {
                // At the scope's root: no label, unless another root note
                // has the same name.
                let twin = rivals.iter().any(|&other| parts[other].is_empty());
                return twin.then(|| file_name(path).to_owned());
            };
            if rivals.is_empty() {
                return Some((*nearest).to_owned());
            }
            let told_apart = (1..=parts[row].len()).find(|&depth| {
                rivals
                    .iter()
                    .all(|&other| suffix(other, depth) != suffix(row, depth))
            });
            let whole = suffix(row, parts[row].len());
            Some(match told_apart {
                Some(depth) => suffix(row, depth),
                // Every folder of this row is also the tail of a longer
                // rival's: the shorter path reads as itself. Only a note in
                // the very same folder needs its file name.
                None if rivals.iter().any(|&other| parts[other] == parts[row]) => {
                    format!("{whole}/{}", file_name(path))
                }
                None => whole,
            })
        })
        .collect()
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `path` is `folder` or lies inside it; an empty folder is the whole vault.
pub fn in_folder(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The parent folder's name, shown under the title; nothing for a note at
/// the root of what the menu lists.
pub fn location(path: &str, folder: &str) -> Option<String> {
    let (parent, _) = path.rsplit_once('/')?;
    if parent == folder {
        return None;
    }
    parent.rsplit('/').next().map(str::to_owned)
}

pub fn disambiguate(entries: &mut [NavEntry], folder: &str) {
    let rows: Vec<(&str, &str)> = entries
        .iter()
        .map(|entry| (entry.label.as_str(), entry.path.as_str()))
        .collect();
    let locations = contexts(&rows, folder);
    for (entry, location) in entries.iter_mut().zip(locations) {
        entry.location = location;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_search_lists_ranked_hits_before_recent_and_keeps_commands() {
        let sections = Sections {
            recent: vec![
                NavEntry {
                    path: "recent.md".into(),
                    ..Default::default()
                },
                NavEntry {
                    path: "other.md".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let rows = ["ranked.md", "recent.md"].map(|path| SearchHit {
            path: path.into(),
            title: path.into(),
            score: 0.,
            snippet_html: String::new(),
            display_snippet: None,
        });
        let commands = PaletteCommandContext {
            read_copy_available: false,
            use_html: false,
            markdown_editing: false,
            can_check_note: false,
            read_only: true,
            single_file: false,
            has_selected_file: true,
            window_mode_label: "",
            has_active_project: false,
            clear_recent_available: true,
            vault_dashboard: false,
        };
        let items = assemble_items(false, true, "clear recent", &sections, &rows, &commands);
        assert!(matches!(
            items.as_slice(),
            [
                (PaletteSection::Files, PaletteItem::File(0)),
                (PaletteSection::Files, PaletteItem::File(1)),
                (PaletteSection::Files, PaletteItem::ClearRecent),
                (PaletteSection::Recent, PaletteItem::Note(entry)),
            ] if entry.path == "other.md"
        ));
        let lines = palette_lines(
            &items,
            &LineState {
                full_text: false,
                files_first: true,
                scope: "vault",
                filter: FileFilter::Default,
                query: "clear recent",
                idle: true,
                rows_empty: false,
            },
        );
        assert_eq!(
            lines,
            [
                Line::Header(PaletteSection::Files),
                Line::Item(0),
                Line::Item(1),
                Line::Item(2),
                Line::Header(PaletteSection::Recent),
                Line::Item(3),
            ]
        );
    }

    /// #3997: «Share note» shows for an open Markdown note, never for a
    /// single file, and matches "share" and "pomoi".
    #[test]
    fn share_note_shows_for_a_vault_note() {
        let sections = Sections::default();
        let commands = |read_copy_available: bool, single_file: bool| PaletteCommandContext {
            read_copy_available,
            use_html: false,
            markdown_editing: false,
            can_check_note: false,
            read_only: false,
            single_file,
            has_selected_file: true,
            window_mode_label: "",
            has_active_project: false,
            clear_recent_available: false,
            vault_dashboard: false,
        };
        let shared = |query: &str, read: bool, single: bool| {
            assemble_items(false, true, query, &sections, &[], &commands(read, single))
                .iter()
                .any(|(_, item)| matches!(item, PaletteItem::ShareNote))
        };
        assert!(shared("share", true, false));
        assert!(shared("Share note", true, false));
        assert!(shared("pomoi", true, false));
        assert!(!shared("share", false, false), "no note open");
        assert!(!shared("share", true, true), "single file");
        assert!(!shared("rename", true, false));
    }

    #[test]
    fn query_cap_survives_a_duplicate_in_recent() {
        let mut items: Vec<_> = (1..QUERY_LIMIT)
            .map(|row| (PaletteSection::Files, PaletteItem::File(row)))
            .collect();
        items.push((
            PaletteSection::Recent,
            PaletteItem::Note(NavEntry {
                path: "recent.md".into(),
                vault_root: None,
                label: "Recent".into(),
                location: None,
                ..NavEntry::default()
            }),
        ));

        assert_eq!(
            palette_result_count(false, QUERY_LIMIT, &items),
            "100+ files · "
        );
        assert_eq!(
            palette_result_count(false, QUERY_LIMIT - 1, &items),
            "99 files · "
        );
        assert_eq!(
            palette_result_count(true, QUERY_LIMIT, &items),
            "100+ matches · "
        );
    }

    #[test]
    fn search_row_label_marks_are_unicode_whole_words() {
        let text = "Проверка Billing · billingual";
        let ranges = label_matches(text, "проверка billing");
        assert_eq!(
            ranges.iter().map(|r| &text[r.clone()]).collect::<Vec<_>>(),
            vec!["Проверка", "Billing"]
        );
        assert_eq!(
            label_matches("Archive › Billing", "path:billing"),
            vec![12..19]
        );
        assert_eq!(label_matches("Billing", "title:billing"), vec![0..7]);
        assert!(label_matches(text, "billing OR other").is_empty());
        assert!(label_matches(text, "-billing").is_empty());
    }

    #[test]
    fn a_file_name_only_hit_says_where_the_word_was_found() {
        let none = PlainSnippet::default();
        let found = file_name_context("Ideas/Zebrafox ideas.md", "Ideas", &none, "zebrafox")
            .expect("the H1 hides a file-name match");
        assert_eq!(found.text, "File name: Zebrafox ideas");
        assert_eq!(
            found
                .highlights
                .iter()
                .map(|r| &found.text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["Zebrafox"]
        );
        // Unicode names are whole-word matched like the other labels.
        let russian = file_name_context("Дом/Зебра идеи.md", "Идеи", &none, "зебра").unwrap();
        assert_eq!(&russian.text[russian.highlights[0].clone()], "Зебра");
    }

    #[test]
    fn a_file_name_reason_is_added_only_when_nothing_else_explains_the_hit() {
        let none = PlainSnippet::default();
        let path = "Ideas/Zebrafox ideas.md";
        // The title is the file name: its own highlight already explains it.
        assert!(file_name_context(path, "Zebrafox ideas", &none, "zebrafox").is_none());
        // The word is in the displayed title or in the folder breadcrumb.
        assert!(file_name_context(path, "Zebrafox plan", &none, "zebrafox").is_none());
        assert!(file_name_context("Zebrafox/Ideas.md", "Plan", &none, "zebrafox").is_none());
        // A body match, a hidden link or a property already gives a reason line.
        let mut body = PlainSnippet {
            text: "a zebrafox".into(),
            highlights: std::iter::once(2..10).collect(),
            ..Default::default()
        };
        assert!(file_name_context(path, "Ideas", &body, "zebrafox").is_none());
        body.highlights.clear();
        body.hidden_match = Some(Default::default());
        assert!(file_name_context(path, "Ideas", &body, "zebrafox").is_none());
        body.hidden_match = None;
        body.property_match = Some(Default::default());
        assert!(file_name_context(path, "Ideas", &body, "zebrafox").is_none());
        // The word is not in the file name, and advanced syntax is left alone.
        assert!(file_name_context(path, "Ideas", &none, "unrelated").is_none());
        assert!(file_name_context(path, "Ideas", &none, "zebrafox AND ideas").is_none());
    }

    #[test]
    fn search_row_omits_only_leading_title_and_preserves_body_marks() {
        let source = "# Связанный контекст\nRead [[<b>kara</b>|the overview]] and <b>проверка</b>.";
        let original = plain_snippet(source);
        let shown = without_repeated_title(original.clone(), "Связанный контекст");
        assert_eq!(shown.text, "Read the overview and проверка.");
        assert_eq!(
            shown
                .highlights
                .iter()
                .map(|r| &shown.text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["the overview", "проверка"]
        );
        assert_eq!(shown.hidden_match, original.hidden_match);
        let title_only = without_repeated_title(plain_snippet("# <b>Title</b>"), "Title");
        assert!(title_only.text.is_empty());
        assert!(title_only.highlights.is_empty());
        let hidden_title =
            without_repeated_title(plain_snippet("[[<b>target</b>|Title]]"), "Title");
        assert!(hidden_title.text.is_empty());
        assert!(hidden_title.hidden_match.is_some());
        for (source, title) in [
            ("Knowledge workflows are useful", "Knowledge workflow"),
            ("Read Knowledge workflow next", "Knowledge workflow"),
            (
                "title: Kara roadmap Planning and milestones",
                "Kara roadmap",
            ),
            ("Anything", ""),
        ] {
            let snippet = plain_snippet(source);
            assert_eq!(without_repeated_title(snippet.clone(), title), snippet);
        }
    }

    #[test]
    fn search_row_preview_keeps_match_and_hidden_context_after_unicode_crop() {
        let original = plain_snippet(&format!(
            "{} [[target|<b>проверка</b> <b>Billing</b>]]",
            "вводный текст ".repeat(12)
        ));
        let shown = visible_snippet(&original);
        assert!(shown.text.starts_with('…'));
        assert!(shown.text[..shown.highlights[0].start].chars().count() <= 30);
        assert_eq!(
            shown
                .highlights
                .iter()
                .map(|r| &shown.text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["проверка", "Billing"]
        );
        let hidden = plain_snippet("See [[<b>target</b>|alias]]");
        assert_eq!(visible_snippet(&hidden), hidden);
        assert_eq!(
            visible_snippet(&PlainSnippet::default()),
            PlainSnippet::default()
        );
    }

    #[test]
    fn property_context_keeps_human_label_and_distant_unicode_value_match_visible() {
        let text = format!(
            "Property · Description: {}שלום and tail",
            "שָׁ text ".repeat(80)
        );
        let at = text.find("שלום").unwrap();
        let original = MatchContext {
            text,
            highlights: std::iter::once(at..at + "שלום".len()).collect(),
            ..Default::default()
        };
        let shown = visible_context(&original);
        assert!(shown.text.starts_with("Property · Description: …"));
        assert_eq!(&shown.text[shown.highlights[0].clone()], "שלום");
        assert!(shown.text[..shown.highlights[0].start].chars().count() < 65);
        assert_eq!(
            visible_context(&MatchContext::default()),
            MatchContext::default()
        );
        let key = MatchContext {
            text: "Property · Title: Value".into(),
            highlights: std::iter::once(12..17).collect(),
            ..Default::default()
        };
        assert_eq!(visible_context(&key), key);
    }

    #[test]
    fn result_titles_keep_file_identity_and_use_folder_for_indexes() {
        let root = std::env::temp_dir().join(format!("okilum-titles-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("Memory")).unwrap();
        for (path, body, expected) in [
            (
                "heading.md",
                "---\ntitle: Metadata\n---\n# Heading\n",
                "Heading",
            ),
            ("metadata.md", "---\ntitle: Metadata\n---\nBody", "Metadata"),
            ("plain.md", "Body", "plain"),
            ("Memory/@index.md", "# Ignored", "Memory"),
            ("Memory/_index.md", "# Ordinary note", "Ordinary note"),
            ("Memory/index.md", "# Ignored", "Memory"),
            ("Memory/README.md", "# Ignored", "Memory"),
            ("Memory/Scan.pdf", "%PDF", "Scan.pdf"),
            ("Memory/Board.canvas", "{}", "Board.canvas"),
            ("Memory/readme.txt", "# Not a note", "readme.txt"),
            ("Memory/Схема.excalidraw.md", "# Internal metadata", "Схема"),
            ("Memory/Board.excalidraw", "{}", "Board"),
            ("Memory/Board.EXCALIDRAW.MD", "# Internal metadata", "Board"),
            (
                "Memory/Board.excalidraw.txt",
                "Text",
                "Board.excalidraw.txt",
            ),
        ] {
            std::fs::write(root.join(path), body).unwrap();
            let hit = SearchHit {
                path: path.into(),
                title: Vault::title_of(path),
                score: 0.,
                snippet_html: String::new(),
                display_snippet: None,
            };
            let title = result_title(&root, &HashMap::new(), &hit);
            assert_eq!(title, expected);
            assert!(!title.ends_with(".md"), "{path}");
            assert_eq!(hit.path, path);
        }
        // Root folder notes keep the vault name too, without reading their title.
        let root_index = SearchHit {
            path: "@index.md".into(),
            title: "Ignored".into(),
            score: 0.,
            snippet_html: String::new(),
            display_snippet: None,
        };
        assert_eq!(
            result_title(&root, &HashMap::new(), &root_index),
            root.file_name().unwrap().to_str().unwrap()
        );
        // The shared title map wins over a disk read; folder notes keep their folder.
        let titles = HashMap::from([
            ("plain.md".to_string(), "Cached title".to_string()),
            ("Memory/@index.md".to_string(), "Ignored".to_string()),
        ]);
        for (path, expected) in [("plain.md", "Cached title"), ("Memory/@index.md", "Memory")] {
            let hit = SearchHit {
                path: path.into(),
                title: Vault::title_of(path),
                score: 0.,
                snippet_html: String::new(),
                display_snippet: None,
            };
            assert_eq!(result_title(&root, &titles, &hit), expected);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn result_location_shows_folder_without_file_name() {
        for (path, expected) in [
            ("plain.md", "Vault"),
            ("Projects/Roadmap.md", "Projects"),
            ("Projects/2026/Q4/Plan.md", "Projects / 2026 / Q4"),
            ("Memory/@index.md", "Vault"),
            ("Projects/Memory/README.md", "Projects"),
            ("Projects/Scan.pdf", "Projects"),
        ] {
            let location = result_location("Vault", path);
            assert_eq!(location, expected, "{path}");
            assert!(!location.contains(".md"));
        }
    }

    #[test]
    fn result_folders_are_breadcrumbs_without_file_names() {
        assert_eq!(result_folder("note.md"), "");
        assert_eq!(result_folder("Memory/@index.md"), "Memory");
        assert_eq!(result_folder("Areas/okilum/Plan.md"), "Areas › okilum");
    }

    #[test]
    fn palette_note_sections_match_like_files_and_keep_their_order() {
        // #1518: Pinned and Recent filter with the Files ranking; equal
        // matches keep the list's own order (most recent first).
        let entry = |path: &str, label: &str| NavEntry {
            path: path.into(),
            vault_root: None,
            label: label.into(),
            location: None,
            folder: !path.ends_with(".md"),
            ..NavEntry::default()
        };
        let entries = vec![
            entry("B/notes.md", "Notes"),
            entry("Other/Planning.md", "Planning"),
            entry("Dev/App/plan.md", "Launch plan"),
            entry("A/notes.md", "Notes"),
            entry("Other/far.md", "Far"),
            entry("Dev/App", "App"),
        ];
        let aliases = BTreeMap::from([("Other/far.md".to_string(), vec!["Distant".to_string()])]);
        let paths = |query: &str| -> Vec<String> {
            matching(entries.clone(), query, &aliases)
                .into_iter()
                .map(|e| e.path)
                .collect()
        };
        // No text: the list as the title bar shows it.
        assert_eq!(
            paths(" "),
            entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>()
        );
        // Exact name beats a name prefix; non-matches drop out.
        assert_eq!(paths("plan"), ["Dev/App/plan.md", "Other/Planning.md"]);
        // The shown label (the note title) and declared aliases match too.
        assert_eq!(paths("launch"), ["Dev/App/plan.md"]);
        assert_eq!(paths("distant"), ["Other/far.md"]);
        // A tie keeps list order, not path order.
        assert_eq!(paths("notes"), ["B/notes.md", "A/notes.md"]);
        // Folders (pinned project folders) match by name.
        assert_eq!(paths("app")[0], "Dev/App");
        assert!(paths("nothing here").is_empty());
    }
}

#[cfg(test)]
mod at_index_tests {
    use super::*;

    #[test]
    fn at_indexes_take_folder_titles_in_all_cases() {
        for path in ["Area/@index.md", "Area/@INDEX.md", "Area/@Index.md"] {
            assert!(is_folder_note(path));
        }
    }
}

#[cfg(test)]
mod vault_dashboard_label_tests {
    use super::*;

    /// #3994: the row reads in the UI's English locale; the Russian and
    /// transliterated names still find it.
    #[test]
    fn dashboard_row_is_english_and_still_found_by_pult() {
        assert_eq!(VAULT_DASHBOARD_LABEL, "Dashboard");
        for query in ["dash", "dashboard", "пульт", "пул", "pult", "control"] {
            assert!(vault_dashboard_matches(query), "{query}");
        }
        assert!(!vault_dashboard_matches("terminal"));
    }
}
