//! Search palette. At most one query runs; intervening edits are coalesced.
//!
//! ⌘K is one palette with the sections Pinned, Recent, Projects and Files
//! (#1518, the keyboard path of #1508). One query matches all four; ↑ ↓ move
//! through every row, Tab jumps to the next section and ⌘1…⌘4 to a given
//! one. Content search (⇧⌘F) stays a single list of matches.
use super::reader_agent_search::AgentSearch;
use super::*;
use okilum_core::quick_open::FileFilter;
use okilum_core::search_snippet::{plain_snippet, PlainSnippet};
use okilum_core::SearchHit;
use okilum_shell_kit::projects_picker::{
    activity_badge, avatar_slot, picker::Row as ProjectRow, row_icon,
};

use std::collections::HashMap;

gpui::actions!(
    quick_open,
    [
        PaletteNextSection,
        PalettePreviousSection,
        PalettePinned,
        PaletteRecent,
        PaletteProjects,
        PaletteFiles
    ]
);

const PALETTE_KEYS: &str = "QuickOpen > Input";
const NAMES_PLACEHOLDER: &str = "Go to note, project or file";
/// Pins and projects past these counts stay in the title bar and the switcher.
const PINNED_SHOWN: usize = 9;
const PROJECTS_SHOWN: usize = 5;
/// Rows one palette query returns, in both modes.
const QUERY_LIMIT: usize = 100;

pub(super) fn bind_palette_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", PaletteNextSection, Some(PALETTE_KEYS)),
        KeyBinding::new("shift-tab", PalettePreviousSection, Some(PALETTE_KEYS)),
        KeyBinding::new("secondary-1", PalettePinned, Some(PALETTE_KEYS)),
        KeyBinding::new("secondary-2", PaletteRecent, Some(PALETTE_KEYS)),
        KeyBinding::new("secondary-3", PaletteProjects, Some(PALETTE_KEYS)),
        KeyBinding::new("secondary-4", PaletteFiles, Some(PALETTE_KEYS)),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaletteSection {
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

    fn label(self) -> &'static str {
        match self {
            PaletteSection::Pinned => "Pinned",
            PaletteSection::Recent => "Recent",
            PaletteSection::Projects => "Projects",
            PaletteSection::Files => "Files",
        }
    }

    fn id(self) -> &'static str {
        match self {
            PaletteSection::Pinned => "pinned",
            PaletteSection::Recent => "recent",
            PaletteSection::Projects => "projects",
            PaletteSection::Files => "files",
        }
    }

    fn jump_hint(self, cx: &App) -> Option<String> {
        match self {
            PaletteSection::Pinned => reader_shortcuts::shortcut(&PalettePinned, cx),
            PaletteSection::Recent => reader_shortcuts::shortcut(&PaletteRecent, cx),
            PaletteSection::Projects => reader_shortcuts::shortcut(&PaletteProjects, cx),
            PaletteSection::Files => reader_shortcuts::shortcut(&PaletteFiles, cx),
        }
    }
}

/// One selectable palette row, in the order shown.
#[derive(Clone, Debug)]
pub(super) enum PaletteItem {
    SwitchWindowMode,
    CopyAsMarkdown,
    CopyWithFormatting,
    CopyAsJira,
    PasteFromJira,
    OpenTerminal,
    /// «Open in terminal» for the open file's folder (#2837).
    OpenInTerminal,
    TerminalSettings,
    /// Empties this vault's Recent lists; the toast offers Undo.
    ClearRecent,
    /// A Pinned or Recent note or folder, as the title-bar menus list it.
    Note(reader_title_nav::Entry),
    /// Boxed: a row carries its project, icon included (#1627).
    Project(Box<ProjectRow>),
    /// Opens the full project switcher with the same query.
    AllProjects,
    /// Index into `Palette::rows`.
    File(usize),
}

/// The synchronous sections, recomputed on every edit. Files arrive from the
/// query worker into `Palette::rows`.
#[derive(Clone, Default)]
pub(super) struct Sections {
    pub pinned: Vec<reader_title_nav::Entry>,
    pub recent: Vec<reader_title_nav::Entry>,
    pub projects: Vec<ProjectRow>,
    /// The vault has projects: «All projects…» is offered even when the query
    /// matches none of the few shown here.
    pub any_project: bool,
}

/// What the palette's list draws, line by line.
enum Line {
    Header(PaletteSection),
    Hint(String),
    Item(usize),
}

/// Keep the entries the query matches, best match first, ranked like Files
/// (#645 titles, #1562 aliases). Ties keep the list's own order.
fn matching(
    entries: Vec<reader_title_nav::Entry>,
    query: &str,
    aliases: &std::collections::BTreeMap<String, Vec<String>>,
) -> Vec<reader_title_nav::Entry> {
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
fn filtered_entries(
    entries: Vec<reader_title_nav::Entry>,
    filter: FileFilter,
) -> Vec<reader_title_nav::Entry> {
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

fn is_markdown(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// Folder notes (`@index`, `index`, `README`) are titled by their folder.
fn is_folder_note(path: &str) -> bool {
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
pub(super) fn drawing_title(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    [".excalidraw.md", ".excalidraw"]
        .into_iter()
        .find(|suffix| lower.ends_with(suffix))
        .map(|suffix| name[..name.len() - suffix.len()].to_owned())
}

/// Folder title without filesystem reads, shared by search results and Inbox.
pub(super) fn folder_note_title(vault_name: &str, path: &str) -> Option<String> {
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
fn eligible_paths(vault: &Vault) -> Vec<String> {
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

/// Primary line (#645): the note title the backlinks panel uses (first H1,
/// then frontmatter title, then file name), never the `.md` file name. Other
/// files keep their extension. Ranking still uses the file name and path too.
/// Called on the query worker, never during rendering.
fn result_title(root: &Path, titles: &HashMap<String, String>, hit: &SearchHit) -> String {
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
        .or_else(|| display_title(&path))
        .unwrap_or_else(|| hit.title.clone())
}

/// Muted second line (#645): the containing folder, not the file path. A
/// folder note is already titled by its folder, so it shows that folder's
/// parent. Notes at the top level show the vault's name.
pub(super) fn result_location(vault_name: &str, path: &str) -> String {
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

fn exact_note_fragment(query: &str) -> Option<(&str, &str)> {
    let (path, fragment) = query.split_once('#')?;
    let path = path.trim();
    let fragment = fragment.trim();
    (path.to_ascii_lowercase().ends_with(".md") && !fragment.is_empty()).then_some((path, fragment))
}

/// The folder a content-search result lives in, as breadcrumb-style text
/// (#654). Empty for a note at the vault root.
fn result_folder(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(dir, _)| dir.split('/').collect::<Vec<_>>().join(" › "))
        .unwrap_or_default()
}

/// Literal whole-word highlights for displayed labels. Keep complex search
/// syntax out of this presentation-only fallback; content marks come from Tantivy.
fn label_matches(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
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
fn without_repeated_title(mut snippet: PlainSnippet, title: &str) -> PlainSnippet {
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
fn file_name_context(
    path: &str,
    title: &str,
    snippet: &PlainSnippet,
    query: &str,
) -> Option<okilum_core::search_snippet::MatchContext> {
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
    Some(okilum_core::search_snippet::MatchContext {
        text: format!("{PREFIX}{name}"),
        highlights: found
            .into_iter()
            .map(|range| range.start + PREFIX.len()..range.end + PREFIX.len())
            .collect(),
        ..Default::default()
    })
}

fn result_snippet(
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
fn visible_snippet(snippet: &PlainSnippet) -> PlainSnippet {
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
fn visible_context(
    reason: &okilum_core::search_snippet::MatchContext,
) -> okilum_core::search_snippet::MatchContext {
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
    okilum_core::search_snippet::MatchContext {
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

pub(super) struct Palette {
    pub open: bool,
    read_copy: Option<reader_read_menu::Snapshot>,
    full_text: bool,
    /// Agent files are hidden unless this chip view asks for them (#1589).
    /// Transient: never persisted, reset by every explicit open.
    scope: AgentSearch,
    /// Identity of the visible result snapshot, independent of live input.
    result_query: String,
    result_root: Option<PathBuf>,
    pub(super) input: Entity<InputState>,
    pub inventory: Option<Arc<Vec<okilum_core::vault::Note>>>,
    _subscription: Subscription,
    /// The Files section, or every row of a content search.
    pub(super) rows: Vec<SearchHit>,
    /// Plain-text snippet per row of a content search, same order as `rows`.
    snippets: Vec<PlainSnippet>,
    /// Pinned, Recent and Projects for the current text (names mode only).
    pub(super) sections: Sections,
    /// The trimmed text the sections were built for.
    query: String,
    /// Index into `Reader::palette_items`, across all sections.
    pub(super) selected: usize,
    generation: u64,
    running: bool,
    pending: bool,
    /// Enter typed ahead of the current query's results (#1005): accept the
    /// top row in this window once they arrive, if the palette still shows
    /// what Enter was pressed for.
    accept_when_ready: Option<HeldEnter>,
    message: String,
    pub recent: Vec<String>,
    scroll: ScrollHandle,
    #[cfg(test)]
    hold_query: Option<async_channel::Receiver<()>>,
}

/// What an early Enter was pressed for. A later change of text, mode, filter
/// or vault (Escape, a keystroke, reopening, the chip, a vault switch) makes it
/// stale.
pub(super) struct HeldEnter {
    window: gpui::AnyWindowHandle,
    query: String,
    full_text: bool,
    filter: FileFilter,
    root: PathBuf,
}

impl Palette {
    pub fn new(window: &mut Window, cx: &mut Context<Reader>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(NAMES_PLACEHOLDER));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.refresh_quick_open(cx),
                InputEvent::PressEnter { .. } => this.accept_quick_open(window, cx),
                _ => {}
            });
        Self {
            open: false,
            read_copy: None,
            full_text: false,
            scope: AgentSearch::default(),
            result_query: String::new(),
            result_root: None,
            input,
            inventory: None,
            _subscription: subscription,
            rows: Vec::new(),
            snippets: Vec::new(),
            sections: Sections::default(),
            query: String::new(),
            selected: 0,
            generation: 0,
            running: false,
            pending: false,
            accept_when_ready: None,
            message: String::new(),
            recent: Vec::new(),
            scroll: ScrollHandle::new(),
            #[cfg(test)]
            hold_query: None,
        }
    }

    /// Drops the rows with the query that produced them: the palette closed, was
    /// reopened, or the vault changed underneath it.
    pub fn invalidate(&mut self) {
        self.supersede();
        self.rows.clear();
        self.snippets.clear();
        self.result_query.clear();
        self.result_root = None;
        self.sections = Sections::default();
    }

    /// A newer query replaces the running one. Its rows stay on screen until the
    /// answer arrives, so a keystroke never flashes an empty list (#1006).
    fn supersede(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.selected = 0;
        self.pending = false;
    }

    pub fn remember(&mut self, path: &str) {
        self.recent.retain(|p| p != path);
        self.recent.push(path.to_string());
        if self.recent.len() > 100 {
            self.recent.remove(0);
        }
    }
}

impl Reader {
    pub(super) fn open_quick_open(
        &mut self,
        full_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.find_open {
            self.close_find(window, cx);
        }
        // The title-bar menus are drawn above the palette and would keep
        // Escape for themselves: ⌘K from an open menu replaces it (#1508).
        self.close_recent_gallery(window, cx);
        self.close_nav_menu(window, cx);
        self.close_project_switcher(window, cx);
        self.shortcut_sheet.open = false;
        self.quick_open.read_copy = self
            .read_copy_available()
            .then(|| reader_read_menu::snapshot(self, cx))
            .flatten();
        self.quick_open.open = true;
        self.quick_open.full_text = full_text;
        self.quick_open.scope.open();
        self.quick_open.input.update(cx, |input, cx| {
            input.set_placeholder(
                if full_text {
                    "Search note contents…"
                } else {
                    NAMES_PLACEHOLDER
                },
                window,
                cx,
            );
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        // An explicit open starts clean, also when it switches the mode.
        self.quick_open.invalidate();
        if !full_text {
            self.ensure_palette_projects(cx);
        }
        self.refresh_quick_open(cx);
    }

    pub(super) fn close_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_hover(cx);
        self.quick_open.open = false;
        self.quick_open.read_copy = None;
        self.quick_open.accept_when_ready = None;
        self.quick_open.invalidate();
        self.restore_document_focus(window, cx);
        cx.notify();
    }

    /// Focus returns to the document as drawn (`focus_document`): the editor
    /// while editing, the file viewer, the note, or the Reader when none is
    /// shown.
    pub(super) fn restore_document_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_document(window, cx);
    }

    pub(super) fn refresh_quick_open(&mut self, cx: &mut Context<Self>) {
        self.clear_hover(cx);
        if !self.quick_open.open {
            self.quick_open.invalidate();
            return;
        }
        // Empty input cancels the visible search immediately. A different vault
        // must never borrow the previous vault's result snapshot.
        if self.quick_open_query(cx).is_empty()
            || self
                .quick_open
                .result_root
                .as_ref()
                .is_some_and(|root| root != &self.vault_root)
        {
            self.quick_open.invalidate();
        }
        self.quick_open.supersede();
        self.quick_open.pending = true;
        self.quick_open.message = "Searching…".into();
        self.quick_open.query = self.quick_open_query(cx);
        self.quick_open.sections = self.palette_sections();
        self.start_quick_open_query(cx);
        cx.notify();
    }

    /// The Agent files chip (#1589). The text stays; rows of the other view
    /// are dropped at once, so none of them can be clicked while the same
    /// text is searched again under the new filter.
    pub(super) fn set_palette_filter(
        &mut self,
        filter: FileFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quick_open.open || self.quick_open.scope.filter() == filter {
            return;
        }
        self.quick_open.scope.set_filter(filter);
        self.quick_open.accept_when_ready = None;
        self.quick_open.invalidate();
        self.quick_open
            .input
            .update(cx, |input, cx| input.focus(window, cx));
        self.refresh_quick_open(cx);
    }

    /// Projects arrived or changed while the palette is open: only the
    /// synchronous sections are rebuilt, and the selection stays on the row
    /// it was on (the first row if that row is gone).
    pub(super) fn refresh_palette_sections(&mut self, cx: &mut Context<Self>) {
        if !self.quick_open.open || self.quick_open.full_text {
            return;
        }
        let before = self
            .palette_items()
            .get(self.quick_open.selected)
            .map(|item| self.palette_key(item));
        self.quick_open.sections = self.palette_sections();
        let items = self.palette_items();
        self.quick_open.selected = before
            .and_then(|key| items.iter().position(|item| self.palette_key(item) == key))
            .unwrap_or(0);
        cx.notify();
    }

    /// What a row stands for, independent of its place in the list.
    fn palette_key(
        &self,
        (section, item): &(PaletteSection, PaletteItem),
    ) -> (PaletteSection, String) {
        let key = match item {
            PaletteItem::Note(entry) => entry.path.clone(),
            PaletteItem::Project(row) => row.key.t3_id.clone().unwrap_or_default(),
            PaletteItem::CopyAsMarkdown => "copy-as-markdown".into(),
            PaletteItem::CopyWithFormatting => "copy-with-formatting".into(),
            PaletteItem::CopyAsJira => "copy-as-jira".into(),
            PaletteItem::PasteFromJira => "paste-from-jira".into(),
            PaletteItem::SwitchWindowMode => "switch-window-mode".into(),
            PaletteItem::OpenTerminal => "open-terminal".into(),
            PaletteItem::OpenInTerminal => "open-in-terminal".into(),
            PaletteItem::TerminalSettings => "terminal-settings".into(),
            PaletteItem::ClearRecent => "clear-recent".into(),
            PaletteItem::AllProjects => String::new(),
            PaletteItem::File(row) => self
                .quick_open
                .rows
                .get(*row)
                .map(|hit| hit.path.clone())
                .unwrap_or_default(),
        };
        (*section, key)
    }

    /// Pinned, Recent and Projects for the palette's current text. Pinned and
    /// Recent are the title-bar lists (#1517), so they follow the project's
    /// This project / All vault switch and hide hidden notes alike. Recent
    /// leaves out the note on screen: ↵ on an empty palette goes back.
    /// Both follow the file filter (#1589) before their display cap; the
    /// stored pins and history stay as they are. Agent files lists no
    /// project navigation.
    fn palette_sections(&self) -> Sections {
        if self.quick_open.full_text || !self.quick_open.open {
            return Sections::default();
        }
        let query = self.quick_open.query.clone();
        let filter = self.quick_open.scope.filter();
        let now = reader_sidebar::now();
        let aliases = self.vault.aliases();
        let mut pinned = matching(
            filtered_entries(
                self.nav_entries_with_agents(
                    reader_title_nav::Menu::Pinned,
                    now,
                    filter == FileFilter::AgentFiles,
                ),
                filter,
            ),
            &query,
            &aliases,
        );
        pinned.truncate(PINNED_SHOWN);
        let current = self.selected_file();
        let mut recent = matching(
            filtered_entries(
                self.nav_entries_with_agents(
                    reader_title_nav::Menu::Recent,
                    now,
                    filter == FileFilter::AgentFiles,
                )
                .into_iter()
                .filter(|entry| entry.path != current)
                .collect(),
                filter,
            ),
            &query,
            &aliases,
        );
        recent.truncate(reader_sidebar::RECENT_SHOWN);
        let (projects, any_project) = if self.single_file || filter == FileFilter::AgentFiles {
            (Vec::new(), false)
        } else {
            (
                self.palette_projects(&query, PROJECTS_SHOWN),
                self.project_navigation.t3.has_entries(),
            )
        };
        Sections {
            pinned,
            recent,
            projects,
            any_project,
        }
    }

    /// Every selectable row in display order. Files leaves out what Pinned
    /// and Recent already show.
    pub(super) fn palette_items(&self) -> Vec<(PaletteSection, PaletteItem)> {
        let palette = &self.quick_open;
        if palette.full_text {
            return (0..palette.rows.len())
                .map(|ix| (PaletteSection::Files, PaletteItem::File(ix)))
                .collect();
        }
        let sections = &palette.sections;
        let mut items = Vec::new();
        let query = palette.query.trim().to_lowercase();
        if self.read_copy_available() && !query.is_empty() {
            for (label, item) in [
                ("copy as markdown", PaletteItem::CopyAsMarkdown),
                ("copy as rich text", PaletteItem::CopyWithFormatting),
            ] {
                if label.contains(&query)
                    && (!matches!(item, PaletteItem::CopyWithFormatting) || !self.pane.use_html)
                {
                    items.push((PaletteSection::Files, item));
                }
            }
        }
        if !query.is_empty() {
            let markdown_editing = self.pane.editing.as_ref().is_some_and(|e| e.is_markdown());
            if (self.read_copy_available() || markdown_editing) && "copy as jira".contains(&query) {
                items.push((PaletteSection::Files, PaletteItem::CopyAsJira));
            }
            if markdown_editing && "paste as markdown from jira".contains(&query) {
                items.push((PaletteSection::Files, PaletteItem::PasteFromJira));
            }
        }
        // A folder view has no file yet and still converts to a vault (#3098).
        if !self.read_only
            && (self.single_file || !self.selected_file().is_empty())
            && !palette.query.trim().is_empty()
            && self
                .window_mode_label()
                .to_lowercase()
                .contains(&palette.query.trim().to_lowercase())
        {
            items.push((PaletteSection::Files, PaletteItem::SwitchWindowMode));
        }
        if !self.selected_file().is_empty()
            && !palette.query.trim().is_empty()
            && "open in terminal".contains(&palette.query.trim().to_lowercase())
        {
            items.push((PaletteSection::Files, PaletteItem::OpenInTerminal));
        }
        if self.project_navigation.active.is_some()
            && !palette.query.trim().is_empty()
            && "open terminal".contains(&palette.query.to_lowercase())
        {
            items.push((PaletteSection::Projects, PaletteItem::OpenTerminal));
        }
        if self.project_navigation.active.is_some()
            && !palette.query.trim().is_empty()
            && "terminal settings".contains(&palette.query.to_lowercase())
        {
            items.push((PaletteSection::Projects, PaletteItem::TerminalSettings));
        }
        if self.has_recents() && reader_recent_clear::command_matches(&palette.query) {
            items.push((PaletteSection::Files, PaletteItem::ClearRecent));
        }
        for (section, entries) in [
            (PaletteSection::Pinned, &sections.pinned),
            (PaletteSection::Recent, &sections.recent),
        ] {
            items.extend(
                entries
                    .iter()
                    .map(|entry| (section, PaletteItem::Note(entry.clone()))),
            );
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
        let shown: std::collections::HashSet<&str> = sections
            .pinned
            .iter()
            .chain(&sections.recent)
            .map(|entry| entry.path.as_str())
            .collect();
        items.extend(
            palette
                .rows
                .iter()
                .enumerate()
                .filter(|(_, hit)| !shown.contains(hit.path.as_str()))
                .map(|(ix, _)| (PaletteSection::Files, PaletteItem::File(ix))),
        );
        items
    }

    /// The first row of `section`, if it has any (⌘1…⌘4).
    pub(super) fn jump_palette_section(&mut self, section: PaletteSection, cx: &mut Context<Self>) {
        if let Some(ix) = self.palette_items().iter().position(|(s, _)| *s == section) {
            self.select_palette_item(ix, cx);
        }
    }

    /// Tab / ⇧Tab: the first row of the next or previous section that has
    /// rows, wrapping around.
    pub(super) fn cycle_palette_section(&mut self, delta: isize, cx: &mut Context<Self>) {
        let items = self.palette_items();
        let Some((current, _)) = items.get(self.quick_open.selected) else {
            return;
        };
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
                self.select_palette_item(ix, cx);
                return;
            }
        }
    }

    fn select_palette_item(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.quick_open.selected = ix;
        let line = self
            .palette_lines(&self.palette_items(), String::new())
            .iter()
            .position(|line| matches!(line, Line::Item(i) if *i == ix))
            .unwrap_or(ix);
        self.quick_open.scroll.scroll_to_item(line);
        cx.notify();
    }

    /// Section headers and hints around the rows (names mode); content
    /// search is the bare list of matches.
    fn palette_lines(&self, items: &[(PaletteSection, PaletteItem)], scope: String) -> Vec<Line> {
        let palette = &self.quick_open;
        if palette.full_text {
            return (0..items.len()).map(Line::Item).collect();
        }
        let mut lines = Vec::new();
        for section in PaletteSection::ALL {
            let first = lines.len();
            for (ix, _) in items.iter().enumerate().filter(|(_, (s, _))| *s == section) {
                lines.push(Line::Item(ix));
            }
            let has_rows = lines.len() > first;
            if section == PaletteSection::Files && !has_rows {
                // Files always says what it would list.
                let idle = !palette.running && !palette.pending && palette.message.is_empty();
                let files = match palette.scope.filter() {
                    FileFilter::Default => "files",
                    FileFilter::AgentFiles => "agent files",
                };
                if palette.query.is_empty() {
                    lines.push(Line::Hint(format!("Type to search {files} in {scope}")));
                } else if idle && palette.rows.is_empty() {
                    lines.push(Line::Hint(format!("No matching {files}")));
                }
            }
            if lines.len() > first {
                lines.insert(first, Line::Header(section));
            }
        }
        lines
    }

    fn start_quick_open_query(&mut self, cx: &mut Context<Self>) {
        if self.quick_open.running || !self.quick_open.pending {
            return;
        }
        self.quick_open.running = true;
        self.quick_open.pending = false;
        let generation = self.quick_open.generation;
        let root = self.vault_root.clone();
        let inventory = self.watcher_generation;
        let vault = self.vault.clone();
        let names = self.quick_open.inventory.clone();
        let searcher = self.searcher.clone();
        let prepared = self
            .loading
            .as_ref()
            .is_some_and(|load| !load.active && load.phase == "Ready");
        let query = self.quick_open.input.read(cx).value().trim().to_string();
        let recent = self.quick_open.recent.clone();
        let full_text = self.quick_open.full_text;
        let scope = self.quick_open.scope;
        let filter = scope.filter();
        let result_query = query.clone();
        // Inside a project its files rank first, then the rest (#1518).
        let first = self.project_folder().unwrap_or_default();
        #[cfg(test)]
        let hold = self.quick_open.hold_query.take();
        let title_root = root.clone();
        let titles = self.backlink_titles.clone();
        let task = cx.background_executor().spawn(async move {
            #[cfg(test)]
            if let Some(hold) = hold {
                let _ = hold.recv().await;
            }
            let result = if full_text {
                if query.is_empty() {
                    return Ok((vec![], vec![], "Type to search note contents".to_string()));
                }
                match searcher {
                    // Ownership applies before the top-N cut (#1589): the
                    // current inventory snapshot, narrowed by the filter.
                    Some(searcher) => scope
                        .search(
                            &searcher,
                            eligible_paths(&vault).iter().map(String::as_str),
                            &query,
                            QUERY_LIMIT,
                        )
                        .map(|rows| (rows, String::new()))
                        .map_err(|error| error.to_string()),
                    None => Ok((
                        vec![],
                        if prepared {
                            "Content search is unavailable; see unreadable paths and Retry".into()
                        } else {
                            "Search index is not ready yet".into()
                        },
                    )),
                }
            } else if query.is_empty() {
                // Pinned and Recent are the choices before typing; Files
                // waits for text (#1518).
                Ok((vec![], String::new()))
            } else {
                // Before the first inventory publishes, list what the vault
                // already holds, non-Markdown files included (#686).
                let fallback;
                let files = match names.as_deref() {
                    Some(names) => names,
                    None => {
                        fallback = okilum_core::quick_open::inventory(
                            vault.notes.iter().cloned(),
                            &vault.entries,
                        );
                        &fallback
                    }
                };
                // Filter before ranking and the cap (#1589).
                let files: Vec<_> = files
                    .iter()
                    .filter(|note| filter.admits(&note.path))
                    .cloned()
                    .collect();
                let exact_fragment = vault
                    .folders()
                    .layout()
                    .and_then(|_| exact_note_fragment(&query));
                let found = if let Some((path, _)) = exact_fragment {
                    let exact = files
                        .iter()
                        .find(|note| note.path == query)
                        .or_else(|| files.iter().find(|note| note.path == path));
                    exact.cloned().into_iter().collect()
                } else {
                    okilum_core::quick_open::search_named_first_by(
                        &files,
                        &titles,
                        &vault.aliases(),
                        &query,
                        &recent,
                        |path| vault.folders().project_contains(&first, path),
                        QUERY_LIMIT,
                    )
                };
                let rows = found
                    .into_iter()
                    .map(|note| SearchHit {
                        path: note.path,
                        title: note.title,
                        score: 0.,
                        snippet_html: String::new(),
                        display_snippet: None,
                    })
                    .collect();
                Ok((rows, String::new()))
            };
            result.map(|(mut rows, message)| {
                for hit in &mut rows {
                    hit.title = result_title(&title_root, &titles, hit);
                }
                let snippets = rows
                    .iter()
                    .map(|hit| result_snippet(&title_root, &titles, &vault, hit, &query))
                    .collect();
                (rows, snippets, message)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let accept = this.update(cx, |this, cx| {
                this.quick_open.running = false;
                let mut accept = None;
                if this.quick_open.open
                    && this.quick_open.generation == generation
                    && this.quick_open.scope.filter() == filter
                    && this.quick_open_query(cx) == result_query
                    && this.vault_root == root
                    && this.watcher_generation == inventory
                {
                    // These rows answer the text typed so far, unless a newer
                    // query is queued: only then does an early Enter apply.
                    if !this.quick_open.pending {
                        let held = this.quick_open.accept_when_ready.take();
                        accept = held
                            .filter(|held| this.still_shows(held, cx))
                            .map(|held| held.window);
                    }
                    match result {
                        Ok((rows, snippets, message)) => {
                            // Names mode says so inside its Files section.
                            this.quick_open.message = if rows.is_empty()
                                && message.is_empty()
                                && this.quick_open.full_text
                            {
                                match filter {
                                    FileFilter::Default => "No matches".into(),
                                    FileFilter::AgentFiles => "No matching agent files".into(),
                                }
                            } else {
                                message
                            };
                            this.quick_open.result_query = result_query;
                            this.quick_open.result_root = Some(root);
                            this.quick_open.rows = rows;
                            this.quick_open.snippets = snippets;
                        }
                        Err(error) => {
                            this.quick_open.rows.clear();
                            this.quick_open.snippets.clear();
                            this.quick_open.result_query.clear();
                            this.quick_open.result_root = None;
                            this.quick_open.message = error;
                        }
                    }
                    // The arrows may have moved over the previous rows meanwhile.
                    this.quick_open.selected = 0;
                    this.quick_open.scroll.scroll_to_top_of_item(0);
                    cx.notify();
                }
                this.start_quick_open_query(cx);
                accept
            });
            if let Ok(Some(window)) = accept {
                let _ = cx.update_window(window, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.accept_quick_open(window, cx));
                });
            }
        })
        .detach();
    }

    pub(super) fn move_quick_open(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.palette_items().len();
        if !self.quick_open.open || len == 0 {
            return;
        }
        let next = (self.quick_open.selected as isize + delta).rem_euclid(len as isize) as usize;
        self.select_palette_item(next, cx);
    }

    fn quick_open_query(&self, cx: &App) -> String {
        self.quick_open.input.read(cx).value().trim().to_string()
    }

    /// The palette still shows the text, mode, filter and vault an early Enter
    /// was for.
    fn still_shows(&self, held: &HeldEnter, cx: &App) -> bool {
        held.query == self.quick_open_query(cx)
            && held.full_text == self.quick_open.full_text
            && held.filter == self.quick_open.scope.filter()
            && held.root == self.vault_root
    }

    fn accept_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.quick_open.open {
            return;
        }
        // Rows still belong to an earlier text: wait for this query (#1005).
        if self.quick_open.running || self.quick_open.pending {
            self.quick_open.selected = 0;
            self.quick_open.accept_when_ready = Some(HeldEnter {
                window: window.window_handle(),
                query: self.quick_open_query(cx),
                full_text: self.quick_open.full_text,
                filter: self.quick_open.scope.filter(),
                root: self.vault_root.clone(),
            });
            return;
        }
        self.open_palette_item(self.quick_open.selected, window, cx);
    }

    /// Opens the row at `ix` across all sections, as shown.
    pub(super) fn open_palette_item(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.quick_open.accept_when_ready = None;
        let Some((_, item)) = self.palette_items().into_iter().nth(ix) else {
            return;
        };
        match item {
            PaletteItem::CopyAsMarkdown | PaletteItem::CopyWithFormatting => {
                let formatted = matches!(item, PaletteItem::CopyWithFormatting);
                let snapshot = self.quick_open.read_copy.take();
                self.close_quick_open(window, cx);
                if let Some(snapshot) = snapshot {
                    snapshot.copy_format(formatted, window, cx);
                }
            }
            PaletteItem::CopyAsJira => {
                let snapshot = self.quick_open.read_copy.take();
                self.close_quick_open(window, cx);
                if let Some(snapshot) = snapshot {
                    snapshot.copy_jira(window, cx);
                } else {
                    self.copy_as_jira(window, cx);
                }
            }
            PaletteItem::PasteFromJira => {
                self.close_quick_open(window, cx);
                self.paste_from_jira(window, cx);
            }
            PaletteItem::SwitchWindowMode => {
                self.close_quick_open(window, cx);
                self.switch_window_mode(window, cx);
            }
            PaletteItem::TerminalSettings => {
                self.close_quick_open(window, cx);
                if let Some(project) = self.project_navigation.active.clone() {
                    project_terminal::settings(project.folder, cx);
                }
            }
            PaletteItem::OpenTerminal => {
                self.close_quick_open(window, cx);
                self.open_project_terminal(window, cx);
            }
            PaletteItem::ClearRecent => {
                self.close_quick_open(window, cx);
                self.clear_recents(window, cx);
            }
            PaletteItem::OpenInTerminal => {
                self.close_quick_open(window, cx);
                let rel = self.selected_file().to_owned();
                reader_files::run(
                    reader_files::FileAction::Terminal,
                    &self.vault_root,
                    &rel,
                    window,
                    cx,
                );
            }
            PaletteItem::File(row) => self.open_quick_open_row(row, window, cx),
            PaletteItem::Note(entry) => {
                self.close_quick_open(window, cx);
                if entry.folder {
                    self.reveal_in_tree(&entry.path, window, cx);
                } else {
                    self.open_note(&entry.path, None, window, cx);
                }
            }
            PaletteItem::Project(row) => {
                self.close_quick_open(window, cx);
                if let Some(id) = row.key.t3_id.as_ref() {
                    if let Some(thread_id) = row.key.thread_id.as_ref() {
                        self.enter_t3_project_thread(id, thread_id, window, cx);
                    } else if self.project_navigation.t3.active_id.as_ref() != Some(id) {
                        self.enter_t3_project(id, window, cx);
                    }
                }
            }
            PaletteItem::AllProjects => {
                let query = self.quick_open.query.clone();
                self.close_quick_open(window, cx);
                if !self.title_nav.switcher_open {
                    self.toggle_project_switcher(window, cx);
                }
                if let Some(switcher) = self.project_navigation.switcher.clone() {
                    switcher.update(cx, |picker, cx| picker.set_query(query, window, cx));
                }
            }
        }
    }

    /// Opens the row as shown, which during a query may still belong to the
    /// previous text: clicking what is on screen opens it (#1006).
    fn open_quick_open_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_open.accept_when_ready = None;
        if self.quick_open.result_root.as_ref() != Some(&self.vault_root) {
            self.quick_open.invalidate();
            cx.notify();
            return;
        }
        let Some(hit) = self.quick_open.rows.get(ix).cloned() else {
            return;
        };
        let jump = if self.quick_open.full_text {
            okilum_core::quick_open::matched_text(&hit.snippet_html)
        } else {
            None
        };
        let fragment = if self.quick_open.full_text || self.vault.folders().layout().is_none() {
            None
        } else {
            exact_note_fragment(&self.quick_open.result_query)
                .filter(|(path, _)| *path == hit.path)
                .map(|(_, fragment)| fragment.to_owned())
        };
        self.close_quick_open(window, cx);
        self.open_note_at(&hit.path, jump.as_deref(), fragment.as_deref(), window, cx);
    }

    /// The Agent files chip (#1589): a toggle in the palette's title line, so
    /// switching views never moves the list. Selected, it lists agent files
    /// only; otherwise they stay out of every section.
    fn render_agent_files_chip(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.quick_open.scope.filter() == FileFilter::AgentFiles;
        Button::new("quick-open-agent-files")
            .debug_selector(|| "quick-open-agent-files".into())
            .xsmall()
            .ghost()
            .selected(active)
            .label("Agent files")
            .accessibility_label(if active {
                "Agent files: shown only"
            } else {
                "Agent files: hidden"
            })
            .tooltip(if active {
                "Back to all files"
            } else {
                "Show only agent files"
            })
            .on_click(cx.listener(|this, _, window, cx| {
                let filter = if this.quick_open.scope.filter() == FileFilter::AgentFiles {
                    FileFilter::Default
                } else {
                    FileFilter::AgentFiles
                };
                this.set_palette_filter(filter, window, cx);
            }))
            .into_any_element()
    }

    pub(super) fn render_quick_open(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = brand::palette(cx);
        let rows = self.quick_open.rows.clone();
        let snippets = self.quick_open.snippets.clone();
        let selected = self.quick_open.selected;
        let full_text = self.quick_open.full_text;
        let selected_bg = palette.selected;
        let muted = palette.text_muted;
        let mark = palette.accent.opacity(0.18);
        let entity = cx.entity().downgrade();
        let generation = self.quick_open.generation;
        let root = self.vault_root.clone();
        let inventory = self.watcher_generation;
        let vault_name = super::vault_name::shown(&self.vault_root, cx);
        let active_project = self.project_navigation.t3.active_id.clone();
        let scope = self
            .project_navigation
            .active
            .as_ref()
            .map_or_else(|| vault_name.clone(), |project| project.name.clone());
        let items = self.palette_items();
        let lines = self.palette_lines(&items, scope);
        // Results are capped at 100. Content-sized rows avoid reserving blank
        // snippet/reason lines, and keep the keyboard scroll target exact.
        let query = self.quick_open.result_query.clone();
        // One Files row (or content-search row): `ix` is its place among all
        // palette items, `row` its index in `rows`.
        let file_row = |ix: usize, row: usize| -> AnyElement {
            let hit = &rows[row];
            let location = if full_text {
                result_folder(&hit.path)
            } else {
                result_location(&vault_name, &hit.path)
            };
            let label = |value: String| {
                let ranges = if full_text {
                    label_matches(&value, &query)
                } else {
                    vec![]
                };
                search_label::SearchLabel::new(value, ranges, mark)
            };
            let entity = entity.clone();
            let root = root.clone();
            let hover_entity = entity.clone();
            let hover_path = hit.path.clone();
            let hover_root = root.clone();
            v_flex()
                .id(("quick-open-result", row))
                .on_hover(move |active, window, cx| {
                    let _ = hover_entity.update(cx, |this, cx| {
                        let key = format!("quick:{generation}:{hover_path}");
                        if *active
                            && this.quick_open.open
                            && this.quick_open.generation == generation
                            && this.vault_root == hover_root
                            && this.watcher_generation == inventory
                        {
                            this.hover_note(
                                key,
                                reader_hover::Target {
                                    path: hover_path.clone(),
                                    heading: None,
                                },
                                window.mouse_position(),
                                window,
                                cx,
                            );
                        } else {
                            this.leave_hover(&key, cx);
                        }
                    });
                })
                .debug_selector(move || format!("quick-open-result-{row}"))
                .cursor_pointer()
                .hover(|row| row.bg(selected_bg))
                .on_click(move |_, window, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        if this.quick_open.open
                            && this.quick_open.generation == generation
                            && this.vault_root == root
                            && this.watcher_generation == inventory
                        {
                            this.quick_open.selected = ix;
                            this.open_quick_open_row(row, window, cx);
                        }
                    });
                })
                .w_full()
                .flex_none()
                .px_3()
                .py_1()
                .when(ix == selected, |row| row.bg(selected_bg))
                .child(
                    div()
                        .text_sm()
                        .line_height(px(20.))
                        .flex_none()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(label(hit.title.clone())),
                )
                .when(!location.is_empty(), |row| {
                    row.child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .flex_none()
                            .text_color(muted)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label(location)),
                    )
                })
                .when_some(
                    snippets.get(row).filter(|s| {
                        full_text
                            && (!s.text.is_empty()
                                || s.hidden_match.is_some()
                                || s.property_match.is_some()
                                || s.name_match.is_some())
                    }),
                    |row_el, snippet| {
                        let snippet = visible_snippet(snippet);
                        let mut row_el = row_el.when(!snippet.text.is_empty(), |row_el| {
                            row_el.child(
                                div()
                                    .id(("quick-open-snippet", row))
                                    .debug_selector(move || format!("quick-open-snippet-{row}"))
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .flex_none()
                                    .text_color(muted)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(search_label::SearchLabel::new(
                                        snippet.text.clone(),
                                        snippet.highlights.clone(),
                                        mark,
                                    )),
                            )
                        });
                        for reason in [
                            snippet.property_match.as_ref(),
                            snippet.hidden_match.as_ref(),
                            snippet.name_match.as_ref(),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            let reason = visible_context(reason);
                            row_el = row_el.child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .flex_none()
                                    .text_color(muted)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(search_label::SearchLabel::new(
                                        reason.text.clone(),
                                        reason.highlights.clone(),
                                        mark,
                                    )),
                            );
                        }
                        row_el
                    },
                )
                .into_any_element()
        };
        // A Pinned, Recent or Projects row: opens through `open_palette_item`.
        let section_row = |ix: usize| {
            let entity = entity.clone();
            let root = root.clone();
            h_flex()
                .id(("quick-open-item", ix))
                .debug_selector(move || format!("quick-open-item-{ix}"))
                .w_full()
                .min_w_0()
                .flex_none()
                .px_3()
                .py_1()
                .gap_2()
                .cursor_pointer()
                .hover(|row| row.bg(selected_bg))
                .when(ix == selected, |row| row.bg(selected_bg))
                .on_click(move |_, window, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        if this.quick_open.open
                            && this.quick_open.generation == generation
                            && this.vault_root == root
                        {
                            this.quick_open.selected = ix;
                            this.open_palette_item(ix, window, cx);
                        }
                    });
                })
        };
        let quiet = |text: String| {
            div()
                .flex_none()
                .text_size(px(12.))
                .text_color(muted)
                .whitespace_nowrap()
                .child(text)
        };
        let children: Vec<AnyElement> = lines
            .iter()
            .map(|line| match line {
                Line::Header(section) => {
                    let section = *section;
                    h_flex()
                        .id(("quick-open-section", section as usize))
                        .debug_selector(move || format!("quick-open-section-{}", section.id()))
                        .w_full()
                        .flex_none()
                        .px_3()
                        .pt_2()
                        .pb_0p5()
                        .text_size(px(12.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(div().flex_1().child(section.label()))
                        .when_some(section.jump_hint(cx), |header, key| header.child(key))
                        .into_any_element()
                }
                Line::Hint(text) => div()
                    .w_full()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(muted)
                    .child(text.clone())
                    .into_any_element(),
                Line::Item(ix) => match &items[*ix].1 {
                    PaletteItem::File(row) => file_row(*ix, *row),
                    PaletteItem::Note(entry) => section_row(*ix)
                        .child(
                            Icon::new(if entry.folder {
                                IconName::Folder
                            } else {
                                IconName::FileText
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
                        .when_some(entry.age.clone(), |row, age| row.child(quiet(age)))
                        .into_any_element(),
                    PaletteItem::Project(project) => {
                        let active =
                            active_project.is_some() && active_project == project.key.t3_id;
                        // The Projects list's row (#1520): icon slot, name,
                        // muted domain; no kind text column.
                        section_row(*ix)
                            .h(px(32.))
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
                                    .child(quiet(t3.repository.clone().unwrap_or_default()))
                                    .child(quiet(project.location.clone()))
                            })
                            .child(quiet(project.domain.clone()))
                            .child(
                                div()
                                    .w(px(14.))
                                    .flex_none()
                                    .when(active, |d| d.child(Icon::new(IconName::Check).small())),
                            )
                            .into_any_element()
                    }
                    PaletteItem::CopyAsMarkdown | PaletteItem::CopyWithFormatting => {
                        let markdown = matches!(items[*ix].1, PaletteItem::CopyAsMarkdown);
                        section_row(*ix)
                            .debug_selector(move || {
                                if markdown {
                                    "palette-copy-markdown"
                                } else {
                                    "palette-copy-formatted"
                                }
                                .into()
                            })
                            .h(px(30.))
                            .text_sm()
                            .child(div().flex_1().child(if markdown {
                                "Copy as Markdown"
                            } else {
                                "Copy as Rich Text"
                            }))
                            .when(markdown, |row| {
                                row.child(reader_shortcuts::all_shortcuts(
                                    &reader_read_menu::CopyAsMarkdown,
                                    cx,
                                ))
                            })
                            .into_any_element()
                    }
                    PaletteItem::CopyAsJira => section_row(*ix)
                        .debug_selector(|| "palette-copy-jira".into())
                        .h(px(30.))
                        .text_sm()
                        .child(div().flex_1().child("Copy as Jira"))
                        .child(reader_shortcuts::all_shortcuts(
                            &reader_read_menu::CopyAsJira,
                            cx,
                        ))
                        .into_any_element(),
                    PaletteItem::PasteFromJira => section_row(*ix)
                        .debug_selector(|| "palette-paste-jira".into())
                        .h(px(30.))
                        .text_sm()
                        .child(div().flex_1().child("Paste as Markdown from Jira"))
                        .child(reader_shortcuts::all_shortcuts(
                            &note_paste::PasteFromJira,
                            cx,
                        ))
                        .into_any_element(),
                    PaletteItem::SwitchWindowMode => section_row(*ix)
                        .h(px(30.))
                        .text_sm()
                        .child(self.window_mode_label())
                        .into_any_element(),
                    PaletteItem::TerminalSettings => section_row(*ix)
                        .h(px(30.))
                        .text_sm()
                        .child("Terminal settings…")
                        .into_any_element(),
                    PaletteItem::ClearRecent => section_row(*ix)
                        .debug_selector(|| "palette-clear-recent".into())
                        .h(px(30.))
                        .text_sm()
                        .child("Clear recent notes")
                        .into_any_element(),
                    PaletteItem::OpenTerminal => section_row(*ix)
                        .h(px(30.))
                        .text_sm()
                        .child("Open terminal")
                        .child(reader_shortcuts::all_shortcuts(
                            &project_terminal::OpenTerminal,
                            cx,
                        ))
                        .into_any_element(),
                    PaletteItem::OpenInTerminal => section_row(*ix)
                        .h(px(30.))
                        .text_sm()
                        .child(reader_files::TERMINAL_LABEL)
                        .child(reader_shortcuts::all_shortcuts(
                            &project_terminal::OpenInTerminal,
                            cx,
                        ))
                        .into_any_element(),
                    PaletteItem::AllProjects => section_row(*ix)
                        .h(px(30.))
                        .text_sm()
                        .text_color(muted)
                        .child("All projects…")
                        .into_any_element(),
                },
            })
            .collect();
        let t3_error = self.project_navigation.t3.error.as_ref().filter(|_| {
            !full_text
                && !self.single_file
                && self.quick_open.scope.filter() != FileFilter::AgentFiles
                && reader_features::enabled(reader_features::Feature::Agents, cx)
        });
        let list = v_flex()
            .id("quick-open-results")
            .debug_selector(|| "quick-open-results".to_string())
            .w_full()
            .overflow_y_scroll()
            .children(children)
            .track_scroll(&self.quick_open.scroll)
            .h(px(if t3_error.is_some() { 330. } else { 352. }));
        let footer = if !self.quick_open.message.is_empty() {
            self.quick_open.message.clone()
        } else {
            let escape = if self.quick_open.input.read(cx).value().is_empty() {
                "Esc Close"
            } else {
                "Esc Clear"
            };
            let count = palette_result_count(full_text, rows.len(), &items);
            if full_text {
                format!("{count}↑ ↓ Select · Enter Open · {escape}")
            } else {
                format!("{count}↑ ↓ Move · ↵ Open · Tab Next section · {escape}")
            }
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .pt(px(56.))
            .child(
                v_flex()
                    .id("quick-open")
                    .key_context("QuickOpen")
                    .occlude()
                    .w(px(640.))
                    .max_w_full()
                    .h(px(456.))
                    .rounded(px(12.))
                    .bg(palette.surface)
                    .text_color(palette.text)
                    .border_1()
                    .border_color(palette.border)
                    .shadow_lg()
                    .on_action(cx.listener(|this, _: &PaletteNextSection, _, cx| {
                        this.cycle_palette_section(1, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PalettePreviousSection, _, cx| {
                        this.cycle_palette_section(-1, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PalettePinned, _, cx| {
                        this.jump_palette_section(PaletteSection::Pinned, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PaletteRecent, _, cx| {
                        this.jump_palette_section(PaletteSection::Recent, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PaletteProjects, _, cx| {
                        this.jump_palette_section(PaletteSection::Projects, cx)
                    }))
                    .on_action(cx.listener(|this, _: &PaletteFiles, _, cx| {
                        this.jump_palette_section(PaletteSection::Files, cx)
                    }))
                    .child(
                        h_flex()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .text_sm()
                            .child(div().flex_1().min_w_0().child(if full_text {
                                reader_shortcuts::hint("Search contents", &FullTextSearch, cx)
                            } else {
                                reader_shortcuts::hint("Quick open", &QuickOpen, cx)
                            }))
                            .child(self.render_agent_files_chip(cx)),
                    )
                    .child(
                        div()
                            .px_3()
                            .child(Input::new(&self.quick_open.input).cleanable(true)),
                    )
                    .when_some(t3_error, |panel, reason| {
                        panel.child(
                            div()
                                .px_3()
                                .pt_1()
                                .text_xs()
                                .truncate()
                                .text_color(muted)
                                .child(format!("T3 unavailable · {reason}")),
                        )
                    })
                    .child(list)
                    .child(
                        div()
                            .px_3()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(footer),
                    ),
            )
            .into_any_element()
    }
}

fn palette_result_count(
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::collections::BTreeSet;

    #[test]
    fn query_cap_survives_a_duplicate_in_recent() {
        let mut items: Vec<_> = (1..QUERY_LIMIT)
            .map(|row| (PaletteSection::Files, PaletteItem::File(row)))
            .collect();
        items.push((
            PaletteSection::Recent,
            PaletteItem::Note(reader_title_nav::Entry {
                path: "recent.md".into(),
                label: "Recent".into(),
                location: None,
                age: None,
                folder: false,
                unsaved: false,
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

    #[gpui::test]
    fn aliases_open_the_canonical_note_from_quick_open_and_body_links(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let source = "---\ntype: Quarter\naliases: ['[[Winter alias]]']\nrelated: '[[start]]'\n---\n# Quarterly plans\n";
        std::fs::write(root.join("24q4.md"), source).unwrap();
        std::fs::write(root.join("start.md"), "# Start\n\nSee [[Winter alias]].\n").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        panel_settings_override: Some(fixture.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let url = reader.read_with(visual, |v, _| {
            let link = v
                .pane
                .link_identities
                .iter()
                .find(|l| l.target == "Winter alias")
                .expect("body alias positive control");
            assert_eq!(
                v.pane.prepared_links[&link.url].status,
                okilum_core::document_links::prepared::LinkStatus::Resolved
            );
            link.url.clone()
        });
        visual.update(|window, cx| {
            reader_link_navigation::handle_link(&reader.downgrade(), &url, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.pane.current_rel, "24q4.md");
            let props = v.pane.properties.as_ref().unwrap();
            assert_eq!(
                reader_properties::summary(props),
                "Quarter · 1 relation",
                "alias declaration does not inflate relations"
            );
            let alias = props.iter().find(|p| p.key == "aliases").unwrap();
            assert_eq!(
                alias.value,
                okilum_core::properties::PropertyValue::List(vec![
                    okilum_core::properties::PropertyValue::Text("Winter alias".into())
                ])
            );
        });
        reader.update_in(visual, |v, window, cx| {
            v.open_note_at("start.md", None, None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            v.open_quick_open(false, window, cx);
            v.quick_open
                .input
                .update(cx, |i, cx| i.set_value("Winter alias", window, cx));
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(
                v.quick_open
                    .rows
                    .iter()
                    .map(|h| h.path.as_str())
                    .collect::<Vec<_>>(),
                ["24q4.md"]
            );
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.read_with(visual, |v, _| assert_eq!(v.pane.current_rel, "24q4.md"));
        assert_eq!(
            std::fs::read_to_string(root.join("24q4.md")).unwrap(),
            source,
            "read-only aliases never rewrite canonical source"
        );
        // An alias-only edit must invalidate an unchanged source's prepared
        // link and the palette while the Reader stays open.
        reader.update_in(visual, |v, window, cx| {
            v.open_note_at("start.md", None, None, window, cx)
        });
        visual.run_until_parked();
        std::fs::write(
            root.join("24q4.md"),
            source.replace("Winter alias", "Summer alias"),
        )
        .unwrap();
        reader.update_in(visual, |v, window, cx| {
            v.apply_vault_changes(
                okilum_core::Changes {
                    changed: BTreeSet::from(["24q4.md".into()]),
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.pane.current_rel, "start.md");
            let link = v
                .pane
                .link_identities
                .iter()
                .find(|l| l.target == "Winter alias")
                .unwrap();
            assert_eq!(
                v.pane.prepared_links[&link.url].status,
                okilum_core::document_links::prepared::LinkStatus::MissingDocument
            );
        });
        for (query, count) in [("Winter alias", 0), ("Summer alias", 1)] {
            reader.update_in(visual, |v, window, cx| {
                v.open_quick_open(false, window, cx);
                v.quick_open
                    .input
                    .update(cx, |i, cx| i.set_value(query, window, cx));
                v.refresh_quick_open(cx);
            });
            visual.run_until_parked();
            reader.read_with(visual, |v, _| {
                assert_eq!(v.quick_open.rows.len(), count, "{query}")
            });
        }
    }

    #[gpui::test]
    fn content_palette_keeps_hebrew_and_human_property_and_target_context(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Projects")).unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
        std::fs::write(root.join("Projects/roadcanary.md"), "# Human Roadmap").unwrap();
        let source = "---\nqa_label: שלום\nupdated: 2026-10-08\n---\n# Source\nRead [[Projects/roadcanary.md|the overview]]. שלום.";
        std::fs::write(root.join("source.md"), source).unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        for query in ["שלום", "roadcanary", "updated"] {
            reader.update_in(visual, |v, window, cx| {
                v.open_quick_open(true, window, cx);
                v.quick_open
                    .input
                    .update(cx, |i, cx| i.set_value(query, window, cx));
                v.refresh_quick_open(cx);
            });
            visual.run_until_parked();
            reader.read_with(visual, |v, _| {
                let ix = v
                    .quick_open
                    .rows
                    .iter()
                    .position(|h| h.path == "source.md")
                    .expect("indexed source positive control");
                let snippet = &v.quick_open.snippets[ix];
                assert!(!snippet.text.contains("qa_label"));
                match query {
                    "שלום" => {
                        assert_eq!(&snippet.text[snippet.highlights[0].clone()], "שלום");
                        let property = snippet.property_match.as_ref().unwrap();
                        assert_eq!(property.text, "Property · Qa label: שלום");
                        assert_eq!(&property.text[property.highlights[0].clone()], "שלום");
                    }
                    "roadcanary" => {
                        let reason = snippet.hidden_match.as_ref().unwrap();
                        assert_eq!(reason.text, "Link target: Human Roadmap");
                        assert_eq!(&reason.text[reason.highlights[0].clone()], "Human Roadmap");
                    }
                    _ => assert_eq!(
                        snippet.property_match.as_ref().unwrap().text,
                        "Property · Updated: 8 Oct 2026"
                    ),
                }
            });
        }
        assert_eq!(
            std::fs::read_to_string(root.join("source.md")).unwrap(),
            source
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
        use okilum_core::search_snippet::MatchContext;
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

    #[gpui::test]
    fn enter_typed_ahead_of_results_opens_the_top_result(cx: &mut TestAppContext) {
        // #1005: on slow hardware Enter can arrive before the final query's rows.
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        for name in ["Home.md", "Reading list.md", "Other.md"] {
            std::fs::write(root.join(name), format!("# {name}\n")).unwrap();
        }
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Home.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            v.open_quick_open(false, window, cx);
            // Files lists matches once there is text (#1518).
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("r", window, cx));
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.quick_open.hold_query = Some(hold);
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("reading", window, cx));
            v.refresh_quick_open(cx);
            assert!(v.quick_open.running, "the final query is still in flight");
            assert!(
                !v.quick_open.rows.is_empty(),
                "the previous rows stay while the query runs"
            );
        });
        visual.simulate_keystrokes("enter");
        reader.update(visual, |v, _| {
            assert!(v.quick_open.open, "Enter waits for this query's rows");
            assert!(v.quick_open.accept_when_ready.is_some());
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert!(!v.quick_open.open, "the held Enter was applied");
            assert_eq!(v.pane.current_rel, "Reading list.md");
        });

        // A reset after the held Enter cancels it: Escape on text, another
        // keystroke, or reopening must never open a note nobody chose.
        type Reset = fn(&mut Reader, &mut Window, &mut Context<Reader>);
        let resets: [(&str, Reset); 3] = [
            ("escape on text", |v, window, cx| {
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                v.refresh_quick_open(cx);
            }),
            ("another keystroke", |v, window, cx| {
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value("other", window, cx));
                v.refresh_quick_open(cx);
            }),
            ("reopen", |v, window, cx| {
                v.open_quick_open(true, window, cx)
            }),
        ];
        for (name, reset) in resets {
            reader.update_in(visual, |v, window, cx| {
                v.open_note("Home.md", None, window, cx);
                v.open_quick_open(false, window, cx);
            });
            visual.run_until_parked();
            let (release, hold) = async_channel::bounded(1);
            reader.update_in(visual, |v, window, cx| {
                v.quick_open.hold_query = Some(hold);
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value("reading", window, cx));
                v.refresh_quick_open(cx);
                v.accept_quick_open(window, cx);
                assert!(v.quick_open.accept_when_ready.is_some(), "{name}: held");
                reset(v, window, cx);
            });
            release.try_send(()).unwrap();
            visual.run_until_parked();
            reader.update(visual, |v, _| {
                assert!(v.quick_open.open, "{name}: palette stays open");
                assert_eq!(v.pane.current_rel, "Home.md", "{name}: nothing opened");
            });
            reader.update_in(visual, |v, window, cx| v.close_quick_open(window, cx));
        }
    }

    #[gpui::test]
    fn content_results_stay_on_screen_until_the_next_query_answers(cx: &mut TestAppContext) {
        // #1006: a keystroke on a frequent word blanked the list for ~0.3 s.
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        for ix in 0..6 {
            std::fs::write(
                root.join(format!("Common {ix}.md")),
                "# Common\n\nmeridia text\n",
            )
            .unwrap();
        }
        std::fs::write(root.join("Rare.md"), "# Rare\n\nmeridian only here\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Common 0.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.searcher.is_some(), "index must publish before searching");
            v.open_quick_open(true, window, cx);
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("meridia", window, cx));
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        let before: Vec<String> = reader.update(visual, |v, _| {
            let paths: Vec<_> = v
                .quick_open
                .rows
                .iter()
                .map(|hit| hit.path.clone())
                .collect();
            assert_eq!(paths.len(), 6, "the frequent word finds the common notes");
            paths
        });

        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.quick_open.hold_query = Some(hold);
            v.quick_open.selected = 3;
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("meridian", window, cx));
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert!(v.quick_open.running, "the new query is still in flight");
            let paths: Vec<_> = v
                .quick_open
                .rows
                .iter()
                .map(|hit| hit.path.clone())
                .collect();
            assert_eq!(paths, before, "the previous results stay while it runs");
            assert_eq!(v.quick_open.snippets.len(), before.len());
            assert_eq!(
                v.quick_open.result_query, "meridia",
                "highlights belong to visible rows"
            );
            assert_eq!(
                v.quick_open.selected, 0,
                "a new query restarts the selection"
            );
        });
        // A row on screen can be clicked even though it answers the previous text.
        reader.update_in(visual, |v, window, cx| v.open_quick_open_row(1, window, cx));
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert!(!v.quick_open.open);
            assert_eq!(v.pane.current_rel, before[1]);
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();

        // Positive control: once the answer arrives the rows are replaced, so the
        // check above could have failed.
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.open_quick_open(true, window, cx);
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("meridia", window, cx));
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert_eq!(v.quick_open.rows.len(), 6);
            v.quick_open.hold_query = Some(hold);
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("meridian", window, cx));
            v.refresh_quick_open(cx);
            v.quick_open.selected = 2;
        });
        visual.run_until_parked();
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, _window, _cx| {
            let paths: Vec<_> = v
                .quick_open
                .rows
                .iter()
                .map(|hit| hit.path.clone())
                .collect();
            assert_eq!(paths, ["Rare.md"], "the answer replaces the previous rows");
            assert_eq!(v.quick_open.selected, 0);
        });

        // Cancellation retires the snapshot even while another worker is held.
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.quick_open.hold_query = Some(hold);
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("meridia", window, cx));
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(
                !v.quick_open.rows.is_empty(),
                "positive control: snapshot exists"
            );
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("", window, cx));
            v.refresh_quick_open(cx);
            assert!(
                v.quick_open.rows.is_empty(),
                "empty input retires old results immediately"
            );
            assert!(v.quick_open.result_query.is_empty());
            assert!(v.quick_open.result_root.is_none());
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(
                v.quick_open.rows.is_empty(),
                "cancelled reply cannot resurrect rows"
            );
            // Reopening, like closing, never shows rows of an earlier session.
            v.open_quick_open(true, window, cx);
            assert!(v.quick_open.rows.is_empty());
        });
    }

    #[gpui::test]
    fn incremental_palette_5000_notes_and_superseded_results(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Reader::new(Opts::default(), window, cx));
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            v.loading = None;
            v.vault = Arc::new(Vault::from_note_paths(
                (0..5000).map(|i| format!("area/Note {i}.md")),
            ));
            v.quick_open.remember("area/Note 4999.md");
            v.open_quick_open(false, window, cx);
        });
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert!(v.quick_open.rows.is_empty(), "Files waits for text (#1518)")
        });
        visual.simulate_input("Note");
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert_eq!(v.quick_open.rows[0].path, "area/Note 4999.md")
        });
        visual.simulate_keystrokes("down");
        reader.update(visual, |v, _| assert_eq!(v.quick_open.selected, 1));
        visual.simulate_keystrokes("up");
        reader.update(visual, |v, _| assert_eq!(v.quick_open.selected, 0));
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        visual.simulate_keystrokes("escape");
        reader.update(visual, |v, _| assert!(!v.quick_open.open));
        visual.simulate_keystrokes("ctrl-k");
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.quick_open.open);
            assert!(v
                .quick_open
                .input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window));
        });
        for character in "Note 4999".chars() {
            visual.simulate_input(&character.to_string());
            visual.run_until_parked();
            reader.update(visual, |v, _| {
                assert!(
                    !v.quick_open.rows.is_empty(),
                    "each character publishes results"
                );
            });
        }
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.quick_open.open);
            assert!(v.quick_open.input.read(cx).value().is_empty());
            assert!(v
                .quick_open
                .input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window));
            assert!(
                v.quick_open.rows.is_empty(),
                "empty query returns Files to its hint (#1518)"
            );
        });
        visual.simulate_keystrokes("escape");
        reader.update_in(visual, |v, window, cx| {
            assert!(!v.quick_open.open);
            assert!(
                v.focus_handle.is_focused(window),
                "empty vault keeps a mounted focus target"
            );
            v.open_quick_open(false, window, cx);
        });
        visual.simulate_input("Note 4999");
        visual.run_until_parked();
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.quick_open.hold_query = Some(hold);
            assert_eq!(v.quick_open.rows[0].path, "area/Note 4999.md");
            // A real task remains in flight while subsequent edits replace pending work.
            for text in ["Note 1", "Note 25", "Note 4998"] {
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value(text, window, cx));
                v.refresh_quick_open(cx);
            }
        });
        visual.run_until_parked();
        reader.update(visual, |v, cx| {
            assert_eq!(v.quick_open.input.read(cx).value().to_string(), "Note 4998");
            assert!(v.quick_open.running);
            assert_eq!(
                v.quick_open.rows[0].path, "area/Note 4999.md",
                "the previous rows stay until the final query answers"
            );
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert_eq!(v.quick_open.rows[0].path, "area/Note 4998.md");
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("Note 25", window, cx));
            v.refresh_quick_open(cx);
            v.watcher_generation += 1;
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert_eq!(
                v.quick_open.rows[0].path, "area/Note 4998.md",
                "old inventory result rejected"
            );
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("Note 1", window, cx));
            v.refresh_quick_open(cx);
            v.vault_root = PathBuf::from("replacement-root");
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert_eq!(
                v.quick_open.rows[0].path, "area/Note 4998.md",
                "old root result rejected"
            );
            v.refresh_quick_open(cx);
            v.close_quick_open(window, cx);
        });
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert!(!v.quick_open.open);
            assert!(
                v.quick_open.rows.is_empty(),
                "closed palette rejects in-flight result"
            );
        });
    }
    #[gpui::test]
    fn hidden_notes_and_new_directory_arrivals_reach_both_palettes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp =
            std::env::temp_dir().join(format!("okilum-hidden-search-{}", uuid::Uuid::new_v4()));
        let root = temp.join("vault");
        let path = "@Daily/Daily Notes/2026/10/04/2026-10-04-полный-ai-стэк.md";
        std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        std::fs::write(root.join("Target.md"), "# Target").unwrap();
        std::fs::write(
            root.join(path),
            "# Полный AI

canaryhidden [[Target]]",
        )
        .unwrap();
        for directory in [".git", ".obsidian", ".trash", "node_modules"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            std::fs::write(
                root.join(directory).join("excluded.md"),
                "canaryhidden [[Target]]",
            )
            .unwrap();
        }
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Target.md".into()),
                        index_dir: Some(temp.join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        for (new_note, expected_path, name, content) in [
            (false, path, "2026-10-04-полный-ai", "canaryhidden"),
            (
                true,
                "@Incoming/Новая заметка.md",
                "Новая заметка",
                "canaryarrival",
            ),
        ] {
            if new_note {
                let staged = temp.join("incoming");
                std::fs::create_dir_all(&staged).unwrap();
                std::fs::write(staged.join("Новая заметка.md"), "canaryarrival [[Target]]")
                    .unwrap();
                std::fs::rename(staged, root.join("@Incoming")).unwrap();
                reader.update_in(visual, |v, window, cx| {
                    let changes = v
                        .watcher
                        .as_mut()
                        .expect("live watcher")
                        .wait(Duration::from_secs(3))
                        .expect("directory arrival must trigger reconciliation");
                    assert!(!changes.rescan && changes.directories.contains("@Incoming"));
                    v.apply_vault_changes(changes, window, cx);
                });
                visual.run_until_parked();
            }
            reader.update(visual, |v, _| {
                assert!(v.searcher.is_some(), "published index positive control");
                assert!(v.vault.notes.iter().any(|note| note.path == expected_path));
                assert!(v
                    .vault
                    .backlinks("Target.md")
                    .iter()
                    .any(|link| link.path == expected_path));
                assert!(matches!(
                    v.vault.resolve(expected_path.trim_end_matches(".md")),
                    okilum_core::vault::Resolution::Resolved { .. }
                ));
                assert!(!v
                    .vault
                    .notes
                    .iter()
                    .any(|note| note.path.ends_with("excluded.md")));
            });
            reader.update(visual, |v, cx| {
                v.sync_tree();
                assert!(!v.tree.show_hidden());
                assert!(v.tree.rows.iter().any(|row| row.path == "Target.md"));
                assert!(!v.tree.rows.iter().any(|row| row.path.starts_with('@')));
                let inventory = v.vault.clone();
                // Exercise the same action as Show hidden files, without reveal:
                // revealing the current note would bypass the visibility filter.
                v.toggle_hidden_files(cx);
                assert!(v.tree.show_hidden());
                let mut directory = String::new();
                let components: Vec<_> = expected_path.split('/').collect();
                for component in &components[..components.len() - 1] {
                    if !directory.is_empty() {
                        directory.push('/');
                    }
                    directory.push_str(component);
                    let row = v
                        .tree
                        .rows
                        .iter()
                        .find(|row| row.path == directory)
                        .expect("every hidden ancestor must be browsable");
                    if !row.expanded {
                        v.tree.toggle(&directory);
                    }
                }
                assert!(v.tree.rows.iter().any(|row| row.path == expected_path));
                assert!(!v.tree.rows.iter().any(|row| [
                    ".git",
                    ".obsidian",
                    ".trash",
                    "node_modules"
                ]
                .contains(&row.path.as_str())));
                v.toggle_hidden_files(cx);
                assert!(!v.tree.rows.iter().any(|row| row.path.starts_with('@')));
                assert!(
                    Arc::ptr_eq(&inventory, &v.vault),
                    "visibility must not replace inventory"
                );
            });
            for (full_text, query) in [(false, name), (true, content)] {
                reader.update_in(visual, |v, window, cx| {
                    v.open_quick_open(full_text, window, cx);
                    v.quick_open
                        .input
                        .update(cx, |input, cx| input.set_value(query, window, cx));
                    v.refresh_quick_open(cx);
                });
                visual.run_until_parked();
                reader.update(visual, |v, _| {
                    assert_eq!(v.quick_open.rows.len(), 1, "query {query}");
                    assert_eq!(v.quick_open.rows[0].path, expected_path);
                });
            }
        }
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[gpui::test]
    fn names_list_non_markdown_files_with_extension_and_folder(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp =
            std::env::temp_dir().join(format!("okilum-quick-files-{}", uuid::Uuid::new_v4()));
        let root = temp.join("Vault");
        std::fs::create_dir_all(root.join("Health")).unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
        std::fs::write(root.join("tg.log"), "log line").unwrap();
        std::fs::write(root.join("Health/medications.md"), "# Medications").unwrap();
        std::fs::write(root.join("Health/medications-data.toml"), "dose = 1").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(temp.join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let rows = |query: &str, visual: &mut VisualTestContext| {
            reader.update_in(visual, |v, window, cx| {
                v.open_quick_open(false, window, cx);
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value(query, window, cx));
                v.refresh_quick_open(cx);
            });
            visual.run_until_parked();
            reader.update(visual, |v, _| {
                assert!(v.quick_open.inventory.is_some(), "published inventory");
                v.quick_open
                    .rows
                    .iter()
                    .map(|hit| {
                        (
                            hit.path.clone(),
                            hit.title.clone(),
                            result_location("Vault", &hit.path),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        };
        let row = |path: &str, title: &str, folder: &str| {
            (path.to_string(), title.to_string(), folder.to_string())
        };
        assert_eq!(rows("tg", visual)[0], row("tg.log", "tg.log", "Vault"));
        // The note keeps its title; the data file keeps its extension.
        assert_eq!(
            rows("medications", visual),
            [
                row("Health/medications.md", "Medications", "Health"),
                row(
                    "Health/medications-data.toml",
                    "medications-data.toml",
                    "Health"
                ),
            ]
        );
        // Files waits for text; Pinned and Recent are the empty palette (#1518).
        assert!(rows("", visual).is_empty());
        rows("tg.log", visual);
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert!(!v.quick_open.open);
            assert_eq!(
                v.pane
                    .file_preview
                    .as_ref()
                    .map(|preview| preview.rel.as_str()),
                Some("tg.log")
            );
            assert!(!v.single_file, "vault-mode positive control");
            let preview = v.pane.file_preview.as_ref().unwrap();
            assert!(
                preview.log.is_some(),
                "Quick Open mounts the structured log viewer"
            );
            assert!(preview.text.is_none());
        });
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[gpui::test]
    fn mouse_and_keyboard_open_results_and_mark_content_match(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let root = std::env::temp_dir().join(format!("okilum-quick-open-{}", uuid::Uuid::new_v4()));
        let index = root.with_extension("index");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("start.md"), "# Start\n\nOrdinary text.").unwrap();
        std::fs::create_dir_all(root.join("Memory")).unwrap();
        std::fs::write(
            root.join("Memory/2026-10-06-kickoff.md"),
            "---\ntitle: Ignored\n---\n# Quarterly planning\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Memory/@index.md"),
            format!(
                "# Target\n\n{}\n\nUnique **canaryword** landing near [[start|the start]].",
                "Filler paragraph.\n\n".repeat(50)
            ),
        )
        .unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(index.clone()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.searcher.is_some(), "index must publish before searching");
            window.focus(&v.focus_handle, cx);
        });
        // The resolved title matches, fuzzily too, although no file name or
        // path contains it (#645).
        for query in ["Quarterly planning", "qplan"] {
            reader.update_in(visual, |v, window, cx| {
                v.open_quick_open(false, window, cx);
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value(query, window, cx));
                v.refresh_quick_open(cx);
            });
            visual.run_until_parked();
            reader.update_in(visual, |v, window, cx| {
                assert_eq!(v.quick_open.rows.len(), 1, "query {query}");
                assert_eq!(v.quick_open.rows[0].path, "Memory/2026-10-06-kickoff.md");
                assert_eq!(v.quick_open.rows[0].title, "Quarterly planning");
                v.close_quick_open(window, cx);
            });
        }
        // Name/path matching remains intact even though the displayed title differs.
        visual.simulate_keystrokes("ctrl-k");
        visual.run_until_parked();
        visual.simulate_input("Memory/@index");
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert_eq!(v.quick_open.rows.len(), 1);
            assert_eq!(v.quick_open.rows[0].title, "Memory");
            assert_eq!(v.pane.current_rel, "start.md");
        });
        let bounds = visual
            .debug_bounds("quick-open-result-0")
            .expect("visible name result");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        reader.update(visual, |v, _| {
            assert!(!v.quick_open.open);
            assert_eq!(v.pane.current_rel, "Memory/@index.md");
        });
        for mouse in [false, true] {
            reader.update_in(visual, |v, window, cx| {
                v.open_note("start.md", None, window, cx);
            });
            visual.run_until_parked();
            if mouse {
                let search = visual
                    .debug_bounds("reader-search")
                    .expect("main toolbar search");
                visual.simulate_click(search.center(), Modifiers::default());
            } else {
                visual.simulate_keystrokes("ctrl-shift-f");
            }
            visual.run_until_parked();
            visual.simulate_input("canaryword");
            visual.run_until_parked();
            reader.update(visual, |v, cx| {
                assert_eq!(
                    v.quick_open.input.read(cx).value().to_string(),
                    "canaryword"
                );
                assert!(v.searcher.is_some(), "index publication positive control");
                assert!(v.quick_open.full_text);
                assert_eq!(v.quick_open.rows.len(), 1);
                assert_eq!(v.quick_open.rows[0].title, "Memory");
                assert_eq!(v.quick_open.rows[0].path, "Memory/@index.md");
                assert!(v.quick_open.rows[0]
                    .snippet_html
                    .contains("<b>canaryword</b>"));
                // #654: the row shows plain text with the match marked.
                let snippet = &v.quick_open.snippets[0];
                assert!(
                    snippet
                        .text
                        .trim_end_matches(['…', '.'])
                        .ends_with("Unique canaryword landing near the start"),
                    "{snippet:?}"
                );
                assert!(!snippet.text.contains(['*', '[', '#']), "{snippet:?}");
                assert_eq!(
                    snippet
                        .highlights
                        .iter()
                        .map(|r| &snippet.text[r.clone()])
                        .collect::<Vec<_>>(),
                    ["canaryword"]
                );
                assert_eq!(result_folder(&v.quick_open.rows[0].path), "Memory");
            });
            let row = visual.debug_bounds("quick-open-result-0").unwrap();
            let list = visual.debug_bounds("quick-open-results").unwrap();
            assert_eq!(
                row.size.width, list.size.width,
                "selection must span the list"
            );
            assert!(
                row.size.height <= px(64.),
                "ordinary content result must be compact: {row:?}"
            );
            if mouse {
                let bounds = visual
                    .debug_bounds("quick-open-result-0")
                    .expect("visible search result");
                visual.simulate_click(bounds.center(), Modifiers::default());
            } else {
                visual.simulate_keystrokes("enter");
            }
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
            reader.update(visual, |v, cx| {
                assert!(!v.quick_open.open);
                assert_eq!(v.pane.current_rel, "Memory/@index.md");
                assert_eq!(v.pane.content.read(cx).search_status().1, 1);
                assert!(
                    v.pane
                        .content
                        .read(cx)
                        .list_state()
                        .logical_scroll_top()
                        .item_ix
                        > 0
                );
            });
        }
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(index).unwrap();
    }

    #[test]
    fn palette_note_sections_match_like_files_and_keep_their_order() {
        // #1518: Pinned and Recent filter with the Files ranking; equal
        // matches keep the list's own order (most recent first).
        let entry = |path: &str, label: &str| reader_title_nav::Entry {
            path: path.into(),
            label: label.into(),
            location: None,
            age: None,
            folder: !path.ends_with(".md"),
            unsaved: false,
        };
        let entries = vec![
            entry("B/notes.md", "Notes"),
            entry("Other/Planning.md", "Planning"),
            entry("Dev/App/plan.md", "Launch plan"),
            entry("A/notes.md", "Notes"),
            entry("Other/far.md", "Far"),
            entry("Dev/App", "App"),
        ];
        let aliases = std::collections::BTreeMap::from([(
            "Other/far.md".to_string(),
            vec!["Distant".to_string()],
        )]);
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

    /// `Section: what` per palette row, in display order.
    fn palette_rows(v: &Reader) -> Vec<String> {
        v.palette_items()
            .iter()
            .map(|(section, item)| {
                let what = match item {
                    PaletteItem::Note(entry) => entry.path.clone(),
                    PaletteItem::Project(row) => row.project.name.clone(),
                    PaletteItem::CopyAsMarkdown => "Copy as Markdown".into(),
                    PaletteItem::CopyWithFormatting => "Copy as Rich Text".into(),
                    PaletteItem::CopyAsJira => "Copy as Jira".into(),
                    PaletteItem::PasteFromJira => "Paste as Markdown from Jira".into(),
                    PaletteItem::SwitchWindowMode => v.window_mode_label().into(),
                    PaletteItem::OpenTerminal => "Open terminal".into(),
                    PaletteItem::OpenInTerminal => reader_files::TERMINAL_LABEL.into(),
                    PaletteItem::TerminalSettings => "Terminal settings".into(),
                    PaletteItem::ClearRecent => "Clear recent notes".into(),
                    PaletteItem::AllProjects => "All projects…".into(),
                    PaletteItem::File(ix) => v.quick_open.rows[*ix].path.clone(),
                };
                format!("{}: {what}", section.label())
            })
            .collect()
    }

    fn files_hint(v: &Reader) -> Option<String> {
        let items = v.palette_items();
        v.palette_lines(&items, "here".into())
            .into_iter()
            .find_map(|line| match line {
                Line::Hint(text) => Some(text),
                _ => None,
            })
    }

    /// #3098: a fresh folder view has no file selected; ⌘K still finds
    /// «Open folder as vault» and Enter converts the window.
    #[gpui::test]
    fn palette_converts_a_folder_view_without_a_selected_file(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let folder = fixture.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("note.md"), "# Note\n").unwrap();
        let folder = folder.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(folder.clone()),
                        single_file: true,
                        session_directory: Some(fixture.path().join("state")),
                        cache_base_override: Some(fixture.path().join("cache")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(v.single_file, "positive control: a folder view");
            assert_eq!(v.selected_file(), "", "no file is selected");
        });
        reader.update_in(visual, |v, window, cx| v.open_quick_open(false, window, cx));
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            v.quick_open.input.update(cx, |input, cx| {
                input.set_value("open folder as vault", window, cx)
            });
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        let row = reader.read_with(visual, |v, _| {
            let rows = palette_rows(v);
            rows.iter()
                .position(|row| row == "Files: Open folder as vault")
                .unwrap_or_else(|| panic!("the conversion is offered: {rows:?}"))
        });
        reader.update(visual, |v, _| v.quick_open.selected = row);
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.quick_open.open);
            assert!(!v.single_file, "the palette converted the folder view");
            assert_eq!(v.vault_root, folder);
        });
    }

    #[gpui::test]
    fn palette_sections_scope_to_the_project_and_enter_projects(cx: &mut TestAppContext) {
        // #1518: ⌘K lists Pinned, Recent, Projects and Files; one text
        // filters all four, ⌘1…⌘4 and Tab move between them, a project row
        // enters the project, and in a project its files come first.
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().join("vault");
        for folder in ["Dev/Areas/App", "Music/Areas/Studio"] {
            std::fs::create_dir_all(vault.join(folder).join("ops")).unwrap();
            std::fs::write(
                vault.join(folder).join("ops/project.yaml"),
                "kind: knowledge\n",
            )
            .unwrap();
        }
        for (path, body) in [
            ("note.md", "# Retained note\n"),
            ("Dev/Areas/App/design/rules.md", "# Rules\n"),
            ("Dev/Areas/App/design/plan draft.md", "# Plan draft\n"),
            ("Other/far.md", "# Far\n"),
            ("Other/plan.md", "# Plan\n"),
        ] {
            std::fs::create_dir_all(vault.join(path).parent().unwrap()).unwrap();
            std::fs::write(vault.join(path), body).unwrap();
        }
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("note.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let now = reader_sidebar::now();
        reader.update(visual, |v, _| {
            v.sidebar.recent = vec![
                ("Dev/Areas/App/design/rules.md".into(), now - 60),
                ("note.md".into(), now - 90),
                ("Other/far.md".into(), now - 120),
            ];
            v.sidebar.pinned = vec!["Other/far.md".into()];
        });
        let type_text = |visual: &mut VisualTestContext, text: &'static str| {
            reader.update_in(visual, |v, window, cx| {
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value(text, window, cx));
                v.refresh_quick_open(cx);
            });
            visual.run_until_parked();
        };
        let selected = |visual: &mut VisualTestContext| {
            reader.read_with(visual, |v, _| {
                palette_rows(v)[v.quick_open.selected].clone()
            })
        };

        // Before typing: every section but Files, which says what it would
        // list. Recent leaves out the note on screen. Projects are found on
        // the first open, without opening the switcher.
        reader.update(visual, |v, cx| {
            v.fixture_t3_projects(
                &[("App", "Dev/Areas/App"), ("Studio", "Music/Areas/Studio")],
                cx,
            );
        });
        reader.update_in(visual, |v, window, cx| v.open_quick_open(false, window, cx));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.project_navigation.t3.entries.len(), 2);
            assert_eq!(
                palette_rows(v),
                [
                    "Pinned: Other/far.md",
                    "Recent: Dev/Areas/App/design/rules.md",
                    "Recent: Other/far.md",
                    "Projects: App",
                    "Projects: Studio",
                    "Projects: All projects…",
                ]
            );
            assert_eq!(
                files_hint(v).as_deref(),
                Some("Type to search files in here")
            );
            assert!(v.quick_open.rows.is_empty(), "Files waits for text");
        });
        assert_eq!(selected(visual), "Pinned: Other/far.md");
        visual.simulate_keystrokes("tab");
        assert_eq!(selected(visual), "Recent: Dev/Areas/App/design/rules.md");
        visual.simulate_keystrokes("tab");
        assert_eq!(selected(visual), "Projects: App");
        visual.simulate_keystrokes("tab");
        assert_eq!(
            selected(visual),
            "Pinned: Other/far.md",
            "an empty Files is skipped and Tab wraps"
        );
        visual.simulate_keystrokes("shift-tab");
        assert_eq!(selected(visual), "Projects: App");
        visual.simulate_keystrokes("secondary-2");
        assert_eq!(selected(visual), "Recent: Dev/Areas/App/design/rules.md");
        visual.simulate_keystrokes("down down");
        assert_eq!(selected(visual), "Projects: App", "↓ crosses sections");

        // One text filters every section. Files ranks the whole vault and
        // leaves out what Pinned and Recent already show.
        type_text(visual, "plan");
        reader.read_with(visual, |v, _| {
            assert_eq!(
                palette_rows(v),
                [
                    "Projects: All projects…",
                    "Files: Other/plan.md",
                    "Files: Dev/Areas/App/design/plan draft.md",
                ]
            );
            assert_eq!(files_hint(v), None);
        });
        type_text(visual, "far");
        reader.read_with(visual, |v, _| {
            let rows = palette_rows(v);
            assert_eq!(rows[..2], ["Pinned: Other/far.md", "Recent: Other/far.md"]);
            assert!(
                !rows
                    .iter()
                    .any(|row| row.starts_with("Files: Other/far.md")),
                "{rows:?}"
            );
            assert!(v
                .quick_open
                .rows
                .iter()
                .any(|hit| hit.path == "Other/far.md"));
        });
        type_text(visual, "zzzz qqq");
        reader.read_with(visual, |v, _| {
            assert_eq!(palette_rows(v), ["Projects: All projects…"]);
            assert_eq!(files_hint(v).as_deref(), Some("No matching files"));
        });

        // ⌘3 and ↵ enter a project through the switcher's pipeline.
        type_text(visual, "");
        visual.simulate_keystrokes("secondary-3");
        assert_eq!(selected(visual), "Projects: App");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.quick_open.open);
            assert_eq!(
                v.project_navigation
                    .active
                    .as_ref()
                    .map(|p| p.folder.clone()),
                Some(vault.join("Dev/Areas/App"))
            );
            assert_eq!(v.sidebar.recent_t3_projects, ["App"]);
        });

        // In the project: Pinned and Recent follow its This project scope,
        // the entered project leads Projects, and the project's weaker
        // match leads Files before the rest of the vault.
        reader.update_in(visual, |v, window, cx| v.open_quick_open(false, window, cx));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let rows = palette_rows(v);
            assert!(rows.iter().all(|row| !row.contains("Other/")), "{rows:?}");
            assert!(rows.contains(&"Recent: Dev/Areas/App/design/rules.md".to_string()));
            let projects: Vec<_> = rows.iter().filter(|r| r.starts_with("Projects")).collect();
            assert_eq!(
                projects,
                [
                    "Projects: App",
                    "Projects: Studio",
                    "Projects: All projects…"
                ]
            );
        });
        type_text(visual, "plan");
        reader.read_with(visual, |v, _| {
            let files: Vec<_> = palette_rows(v)
                .into_iter()
                .filter(|row| row.starts_with("Files"))
                .collect();
            assert_eq!(
                files,
                [
                    "Files: Dev/Areas/App/design/plan draft.md",
                    "Files: Other/plan.md",
                ]
            );
        });

        // «All projects…» hands the text to the full switcher.
        type_text(visual, "Stu");
        reader.read_with(visual, |v, _| {
            assert_eq!(
                palette_rows(v)[..2],
                ["Projects: Studio", "Projects: All projects…"]
            );
        });
        visual.simulate_keystrokes("secondary-3 down enter");
        visual.run_until_parked();
        reader.read_with(visual, |v, cx| {
            assert!(!v.quick_open.open);
            assert!(v.title_nav.switcher_open);
            let switcher = v.project_navigation.switcher.as_ref().unwrap();
            assert_eq!(switcher.read(cx).model().query(), "Stu");
        });
    }

    #[gpui::test]
    fn agent_files_chip_filters_both_palettes_before_the_result_limit(cx: &mut TestAppContext) {
        // #1589: Quick Open and content search hide agent files by default;
        // the Agent files chip lists them alone. Filtering precedes the
        // 100-row cap, Pinned/Recent follow it, stored pins never change.
        use okilum_core::quick_open::is_agent_file;
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let agent_files = [
            ("AGENTS.md", "# Vault rules\n\nzephyrcanary root\n"),
            (
                "Dev/App/AGENTS.md",
                "---\naliases: ['Okapi rules']\n---\n# App operating rules\n\nzephyrcanary app\n",
            ),
            ("Dev/App/CLAUDE.md", "# App Claude\n\nzephyrcanary claude\n"),
            ("Ops/Deep/AGENTS.md", "# Deep rules\n\nzephyrcanary deep\n"),
            (
                "Ops/GEMINI.md",
                "# Gemini notes\n\nzephyrcanary Работа: правилоканарейка.\n",
            ),
            (
                "Skills/review/SKILL.md",
                "# Review skill\n\nzephyrcanary skill\n",
            ),
        ];
        let ordinary = [
            ("start.md", "# Start\n"),
            (
                "Notes/agent workflow.md",
                "# Agent workflow\n\nzephyrcanary about AGENTS.md and agents.\n",
            ),
            (
                "Notes/my-AGENTS.md",
                "# Mine\n\nzephyrcanary personal copy\n",
            ),
            ("Work/Areas/Site/ops/project.yaml", "kind: knowledge\n"),
        ];
        // More excluded exact matches than the 100-row cap, each outranking
        // the one admitted lower-ranked match.
        let bulk: Vec<_> = (0..120)
            .map(|i| {
                (
                    format!("Bulk/{i:03}/CLAUDE.md"),
                    "# Bulk\n\nquillword quillword quillword\n".to_string(),
                )
            })
            .collect();
        let digest = format!(
            "# Digest\n\n{}quillword once.\n",
            "Unrelated filler words keep this note long. ".repeat(40)
        );
        let mut sources: Vec<(String, String)> = agent_files
            .iter()
            .chain(&ordinary)
            .map(|(p, b)| (p.to_string(), b.to_string()))
            .chain(bulk)
            .collect();
        sources.push(("Bulk/claude-digest.md".into(), digest));
        // A service directory stays out of scope in every view.
        sources.push((".git/AGENTS.md".into(), "zephyrcanary service\n".into()));
        for (path, body) in &sources {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), body).unwrap();
        }
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let now = reader_sidebar::now();
        let pinned = vec![
            "Dev/App/AGENTS.md".to_string(),
            "Notes/agent workflow.md".to_string(),
            "Ops".to_string(),
        ];
        let recent = vec![
            ("Ops/GEMINI.md".to_string(), now - 60),
            ("Notes/my-AGENTS.md".to_string(), now - 90),
        ];
        reader.update(visual, |v, _| {
            assert!(v.searcher.is_some(), "published index positive control");
            assert!(v.tree.is_directory("Ops"), "folder pin positive control");
            v.sidebar.pinned = pinned.clone();
            v.sidebar.recent = recent.clone();
        });
        let type_text = |visual: &mut VisualTestContext, text: &str| {
            reader.update_in(visual, |v, window, cx| {
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value(text, window, cx));
                v.refresh_quick_open(cx);
            });
            visual.run_until_parked();
        };
        let click = |visual: &mut VisualTestContext, selector: &'static str| {
            let bounds = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is rendered"));
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.run_until_parked();
        };
        let paths = |visual: &mut VisualTestContext| -> Vec<String> {
            reader.read_with(visual, |v, _| {
                v.quick_open.rows.iter().map(|h| h.path.clone()).collect()
            })
        };
        let sorted = |mut paths: Vec<String>| {
            paths.sort();
            paths
        };
        // Every listed row is drawn, and nothing past them. The test API
        // takes static selectors; these few test strings are leaked.
        let assert_rendered = |visual: &mut VisualTestContext| {
            let (items, rows) =
                reader.read_with(visual, |v, _| (v.palette_items(), v.quick_open.rows.len()));
            let selector = |text: String| -> &'static str { text.leak() };
            for (ix, (_, item)) in items.iter().enumerate().take(8) {
                let shown = match item {
                    PaletteItem::File(row) => selector(format!("quick-open-result-{row}")),
                    _ => selector(format!("quick-open-item-{ix}")),
                };
                assert!(visual.debug_bounds(shown).is_some(), "{shown}");
            }
            assert!(visual
                .debug_bounds(selector(format!("quick-open-result-{rows}")))
                .is_none());
            assert!(visual
                .debug_bounds(selector(format!("quick-open-item-{}", items.len())))
                .is_none());
        };

        // Names palette, default view: agent files are out of every section;
        // a folder pin and the project stay.
        reader.update(visual, |v, cx| {
            v.fixture_t3_projects(&[("Site", "Dev/App")], cx)
        });
        reader.update_in(visual, |v, window, cx| v.open_quick_open(false, window, cx));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.quick_open.scope.filter(), FileFilter::Default);
            assert_eq!(
                palette_rows(v),
                [
                    "Pinned: Notes/agent workflow.md",
                    "Pinned: Ops",
                    "Recent: Notes/my-AGENTS.md",
                    "Projects: Site",
                    "Projects: All projects…",
                ]
            );
        });
        assert_rendered(visual);
        type_text(visual, "AGENTS");
        reader.read_with(visual, |v, _| {
            let rows: Vec<_> = v.quick_open.rows.iter().map(|h| h.path.as_str()).collect();
            assert!(rows.contains(&"Notes/my-AGENTS.md"), "{rows:?}");
            assert!(!rows.iter().any(|p| is_agent_file(p)), "{rows:?}");
        });
        assert_rendered(visual);

        // The chip switches to agent files only and keeps the text.
        click(visual, "quick-open-agent-files");
        reader.read_with(visual, |v, cx| {
            assert_eq!(v.quick_open.scope.filter(), FileFilter::AgentFiles);
            assert_eq!(v.quick_open.input.read(cx).value().to_string(), "AGENTS");
            let rows: Vec<_> = v.quick_open.rows.iter().map(|h| h.path.as_str()).collect();
            for path in ["AGENTS.md", "Dev/App/AGENTS.md", "Ops/Deep/AGENTS.md"] {
                assert!(rows.contains(&path), "{path} in {rows:?}");
            }
            assert!(rows.iter().all(|p| is_agent_file(p)), "{rows:?}");
            assert!(!rows.contains(&".git/AGENTS.md"), "no service paths");
            assert_eq!(palette_rows(v)[0], "Pinned: Dev/App/AGENTS.md");
            assert!(
                palette_rows(v)
                    .iter()
                    .all(|row| !row.starts_with("Projects")),
                "no project navigation in Agent files"
            );
        });
        assert_rendered(visual);
        // Empty text: only agent pins and history.
        type_text(visual, "");
        reader.read_with(visual, |v, _| {
            assert_eq!(
                palette_rows(v),
                ["Pinned: Dev/App/AGENTS.md", "Recent: Ops/GEMINI.md"]
            );
            assert_eq!(
                files_hint(v).as_deref(),
                Some("Type to search agent files in here")
            );
        });
        // Display titles and aliases match within the view.
        for query in ["okapi", "operating rules"] {
            type_text(visual, query);
            assert_eq!(paths(visual), ["Dev/App/AGENTS.md"], "{query}");
        }
        type_text(visual, "zzzz qqq");
        reader.read_with(visual, |v, _| {
            assert!(v.quick_open.rows.is_empty());
            assert_eq!(files_hint(v).as_deref(), Some("No matching agent files"));
        });
        // Over the cap: 121 exact CLAUDE.md names, 100 rows, all agent files.
        type_text(visual, "CLAUDE");
        let agent_rows = paths(visual);
        assert_eq!(agent_rows.len(), 100);
        assert!(agent_rows.iter().all(|p| p.ends_with("/CLAUDE.md")));
        // Back to the default view: the lower-ranked ordinary match survives.
        click(visual, "quick-open-agent-files");
        reader.read_with(visual, |v, cx| {
            assert_eq!(v.quick_open.scope.filter(), FileFilter::Default);
            assert_eq!(v.quick_open.input.read(cx).value().to_string(), "CLAUDE");
        });
        assert_eq!(paths(visual), ["Bulk/claude-digest.md"]);
        assert_rendered(visual);
        // The alias is an agent file's: absent by default (positive control above).
        type_text(visual, "okapi");
        reader.read_with(visual, |v, _| {
            assert!(v.quick_open.rows.is_empty());
            assert_eq!(files_hint(v).as_deref(), Some("No matching files"));
        });
        // Activate a rendered agent-file row.
        click(visual, "quick-open-agent-files");
        type_text(visual, "SKILL");
        assert_eq!(paths(visual), ["Skills/review/SKILL.md"]);
        assert_rendered(visual);
        click(visual, "quick-open-result-0");
        reader.read_with(visual, |v, _| {
            assert!(!v.quick_open.open);
            assert_eq!(v.pane.current_rel, "Skills/review/SKILL.md");
        });

        // Content search: every open starts in the default view.
        reader.update_in(visual, |v, window, cx| {
            v.open_note("start.md", None, window, cx);
            v.open_quick_open(true, window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.quick_open.scope.filter(), FileFilter::Default)
        });
        type_text(visual, "quillword");
        assert_eq!(paths(visual), ["Bulk/claude-digest.md"]);
        reader.read_with(visual, |v, _| {
            // Positive control: an unfiltered top 100 never reaches the digest.
            let top = v
                .searcher
                .as_ref()
                .unwrap()
                .search("quillword", 100)
                .unwrap();
            assert_eq!(top.len(), 100);
            assert!(top.iter().all(|hit| hit.path.ends_with("/CLAUDE.md")));
        });
        assert_rendered(visual);
        click(visual, "quick-open-agent-files");
        let agent_rows = paths(visual);
        assert_eq!(agent_rows.len(), 100);
        assert!(agent_rows.iter().all(|p| p.ends_with("/CLAUDE.md")));
        type_text(visual, "zephyrcanary");
        let mut expected: Vec<_> = agent_files.iter().map(|(p, _)| p.to_string()).collect();
        expected.sort();
        assert_eq!(sorted(paths(visual)), expected);
        // Unicode highlights survive the filter.
        type_text(visual, "правилоканарейка");
        reader.read_with(visual, |v, _| {
            assert_eq!(v.quick_open.rows.len(), 1);
            assert_eq!(v.quick_open.rows[0].path, "Ops/GEMINI.md");
            let snippet = &v.quick_open.snippets[0];
            assert_eq!(
                &snippet.text[snippet.highlights[0].clone()],
                "правилоканарейка"
            );
        });
        assert_rendered(visual);
        click(visual, "quick-open-agent-files");
        reader.read_with(visual, |v, _| {
            assert!(v.quick_open.rows.is_empty());
            assert_eq!(v.quick_open.message, "No matches");
        });
        type_text(visual, "zephyrcanary");
        assert_eq!(
            sorted(paths(visual)),
            ["Notes/agent workflow.md", "Notes/my-AGENTS.md"]
        );

        // A query held in flight when the chip changes is dropped: its
        // default-view rows never appear, and an early Enter is cancelled.
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.quick_open.hold_query = Some(hold);
            v.quick_open.input.update(cx, |input, cx| {
                input.set_value("zephyrcanary agents", window, cx)
            });
            v.refresh_quick_open(cx);
            assert!(v.quick_open.running);
            v.accept_quick_open(window, cx);
            assert!(v.quick_open.accept_when_ready.is_some());
        });
        click(visual, "quick-open-agent-files");
        reader.read_with(visual, |v, _| {
            assert!(v.quick_open.running, "the old query is still held");
            assert!(v.quick_open.rows.is_empty(), "no rows of the other view");
            assert!(v.quick_open.accept_when_ready.is_none());
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, cx| {
            assert!(v.quick_open.open, "the held Enter was not applied");
            assert_eq!(v.pane.current_rel, "start.md");
            assert_eq!(
                v.quick_open.input.read(cx).value().to_string(),
                "zephyrcanary agents"
            );
        });
        // Rerun in the new view: the matching agent file, not the note.
        type_text(visual, "zephyrcanary");
        assert_eq!(sorted(paths(visual)), expected);
        click(visual, "quick-open-result-0");
        reader.read_with(visual, |v, _| {
            assert!(!v.quick_open.open);
            assert!(is_agent_file(&v.pane.current_rel), "{}", v.pane.current_rel);
        });

        // A held agent-view query answering after a vault switch is dropped.
        reader.update_in(visual, |v, window, cx| {
            v.open_quick_open(false, window, cx);
            v.set_palette_filter(FileFilter::AgentFiles, window, cx);
        });
        visual.run_until_parked();
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.quick_open.hold_query = Some(hold);
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("GEMINI", window, cx));
            v.refresh_quick_open(cx);
            v.vault_root = PathBuf::from("replacement-root");
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update(visual, |v, cx| {
            assert!(v.quick_open.rows.is_empty(), "old root result rejected");
            // Positive control: the same query lands once the root matches.
            v.vault_root = root.clone();
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        assert_eq!(paths(visual), ["Ops/GEMINI.md"]);
        reader.update(visual, |v, cx| {
            assert_eq!(v.quick_open.result_root.as_ref(), Some(&root));
            v.vault_root = PathBuf::from("replacement-root");
            v.refresh_quick_open(cx);
            assert!(
                v.quick_open.rows.is_empty(),
                "vault refresh retires the old snapshot synchronously"
            );
            assert!(v.quick_open.result_root.is_none());
            v.vault_root = root.clone();
        });
        reader.update_in(visual, |v, window, cx| v.close_quick_open(window, cx));

        // Pins and history are stored as they were; no source was touched.
        reader.read_with(visual, |v, _| {
            assert_eq!(v.sidebar.pinned, pinned);
            // Opening notes adds history; filtering never removes any.
            for (path, _) in &recent {
                assert!(v.sidebar.recent.iter().any(|(p, _)| p == path), "{path}");
            }
        });
        for (path, body) in &sources {
            assert_eq!(&std::fs::read_to_string(root.join(path)).unwrap(), body);
        }
    }

    #[gpui::test]
    fn root_agent_contract_is_an_agent_file_in_both_palettes(cx: &mut TestAppContext) {
        // #2940: the vault-root @AgentContract.md behaves like AGENTS.md in
        // Quick Open, content search, Pinned and Recent; a nested or
        // differently prefixed contract stays an ordinary note.
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let sources = [
            ("start.md", "# Start\n"),
            ("AGENTS.md", "@./@AgentContract.md\n"),
            (
                "@AgentContract.md",
                "# Agent Contract\n\norbitcanary root\n",
            ),
            (
                "Area/@AgentContract.md",
                "# Area contract\n\norbitcanary area\n",
            ),
            (
                "_AgentContract.md",
                "# Draft contract\n\norbitcanary draft\n",
            ),
        ];
        for (path, body) in &sources {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), body).unwrap();
        }
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let now = reader_sidebar::now();
        reader.update(visual, |v, _| {
            assert!(v.searcher.is_some(), "published index positive control");
            assert!(!v.tree.show_hidden());
            v.sidebar.pinned = vec!["@AgentContract.md".into(), "_AgentContract.md".into()];
            v.sidebar.recent = vec![("AGENTS.md".into(), now - 60)];
        });
        let type_text = |visual: &mut VisualTestContext, text: &str| {
            reader.update_in(visual, |v, window, cx| {
                v.quick_open
                    .input
                    .update(cx, |input, cx| input.set_value(text, window, cx));
                v.refresh_quick_open(cx);
            });
            visual.run_until_parked();
        };
        let set_filter = |visual: &mut VisualTestContext, filter: FileFilter| {
            reader.update_in(visual, |v, window, cx| {
                v.set_palette_filter(filter, window, cx)
            });
            visual.run_until_parked();
        };
        let paths = |visual: &mut VisualTestContext| -> Vec<String> {
            let mut paths: Vec<String> = reader.read_with(visual, |v, _| {
                v.quick_open.rows.iter().map(|h| h.path.clone()).collect()
            });
            paths.sort();
            paths
        };
        let rows = |visual: &mut VisualTestContext| -> Vec<String> {
            reader.read_with(visual, |v, _| palette_rows(v))
        };

        // Names palette, default view: the root contract is not a file row.
        reader.update_in(visual, |v, window, cx| v.open_quick_open(false, window, cx));
        visual.run_until_parked();
        type_text(visual, "AgentContract");
        assert_eq!(
            paths(visual),
            ["Area/@AgentContract.md", "_AgentContract.md"]
        );
        // Agent files view: the root contract alone, before and after typing.
        set_filter(visual, FileFilter::AgentFiles);
        assert_eq!(paths(visual), ["@AgentContract.md"]);
        type_text(visual, "");
        assert_eq!(
            rows(visual),
            ["Pinned: @AgentContract.md", "Recent: AGENTS.md"]
        );
        // With hidden files shown, the default view still leaves it out of Pinned.
        reader.update(visual, |v, cx| v.toggle_hidden_files(cx));
        set_filter(visual, FileFilter::Default);
        type_text(visual, "");
        let default_rows = rows(visual);
        assert!(
            default_rows.contains(&"Pinned: _AgentContract.md".to_string()),
            "{default_rows:?}"
        );
        assert!(
            !default_rows
                .iter()
                .any(|row| row.ends_with(": @AgentContract.md")),
            "{default_rows:?}"
        );
        assert!(
            !default_rows.iter().any(|row| row.ends_with(": AGENTS.md")),
            "{default_rows:?}"
        );
        reader.update(visual, |v, cx| v.toggle_hidden_files(cx));
        reader.update_in(visual, |v, window, cx| v.close_quick_open(window, cx));

        // Content search: same split, filtered before the result limit.
        reader.update_in(visual, |v, window, cx| v.open_quick_open(true, window, cx));
        visual.run_until_parked();
        type_text(visual, "orbitcanary");
        assert_eq!(
            paths(visual),
            ["Area/@AgentContract.md", "_AgentContract.md"]
        );
        set_filter(visual, FileFilter::AgentFiles);
        assert_eq!(paths(visual), ["@AgentContract.md"]);
        reader.update_in(visual, |v, window, cx| v.close_quick_open(window, cx));
    }
}

#[cfg(test)]
mod at_index_tests {
    use super::*;
    use ::core::prelude::v1::test;
    #[test]
    fn at_indexes_take_folder_titles_in_all_cases() {
        for path in ["Area/@index.md", "Area/@INDEX.md", "Area/@Index.md"] {
            assert!(is_folder_note(path));
        }
    }
}
