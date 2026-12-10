//! Source-bound link presentation (non-Reader core). The `impl Reader`
//! preparation jobs stay in `okilum-shell::prepared_links` (#3235, epic #3241).
use crate::prelude::*;
use okilum_core::document_links::{self, prepared::LinkState};
use std::collections::BTreeMap;

pub type States = Arc<BTreeMap<String, LinkState>>;
pub type SnippetLinks = Vec<(std::ops::Range<usize>, String)>;

/// Where to land once the document is rendered.
pub enum Landing {
    /// An explicit bare document link opens at the top, without a flash.
    Top,
    Task(Box<okilum_core::tasks::Task>),
    /// A file line from an external link (#1049), 1-based.
    Line(u32),
    /// The file line the editor showed at its top when it was left (#1296),
    /// 1-based: the Reader opens there quietly, without a flash or notice.
    Place(u32),
}

pub struct DocumentRequest {
    pub rel: String,
    pub jump: Option<String>,
    pub heading: Option<String>,
    pub history_index: Option<usize>,
    pub restore_position: Option<ListOffset>,
}

pub enum LinkSource {
    Displayed(Arc<str>, Arc<str>),
    Editing(
        okilum_core::source_projection::revision::Text,
        gpui_component::input::projection::SourceStamp,
    ),
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static PAINTED_LINKS: std::cell::RefCell<Option<Vec<(String, bool, bool)>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn start_painted_links_trace() {
    PAINTED_LINKS.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
}

#[cfg(any(test, feature = "test-support"))]
pub fn painted_links_snapshot() -> Vec<(String, bool, bool)> {
    PAINTED_LINKS.with(|trace| trace.borrow().clone().unwrap_or_default())
}

#[cfg(any(test, feature = "test-support"))]
pub fn clear_painted_links_trace() {
    PAINTED_LINKS.with(|trace| {
        if let Some(list) = trace.borrow_mut().as_mut() {
            list.clear();
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn stop_painted_links_trace() {
    PAINTED_LINKS.with(|trace| *trace.borrow_mut() = None);
}

/// External protocol links have a visible destination, never an internal-note guess.
pub fn external_tooltip(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    match parsed.scheme() {
        "http" | "https" | "ftp" | "mailto" | "tel" => {
            // Display only: link targets and open/copy actions keep authored bytes.
            // Keep controls, invisible formatting (including bidi overrides),
            // and Unicode line separators escaped in the displayed address.
            use std::fmt::Write as _;
            static HIDDEN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]").unwrap()
            });
            let decoded = document_links::decode(url);
            let shown = HIDDEN.replace_all(&decoded, |matched: &regex::Captures<'_>| {
                let mut escaped = String::new();
                for byte in matched[0].as_bytes() {
                    write!(escaped, "%{byte:02X}").expect("writing a String cannot fail");
                }
                escaped
            });
            Some(match parsed.host_str() {
                Some(host) => format!("{host}\n{shown}"),
                None => shown.into_owned(),
            })
        }
        _ => None,
    }
}

/// Preserve authored-link identity while stripping snippet Markdown. Markers
/// are temporary and collision-free; they never enter the displayed string.
pub fn snippet_links(source: &str, plain: &str) -> SnippetLinks {
    let markers: Vec<char> = ('\u{e000}'..='\u{f8ff}')
        .filter(|c| !source.contains(*c))
        .take(2)
        .collect();
    if markers.len() != 2 {
        return Vec::new();
    }
    let links: Vec<_> = okilum_core::document_links::parse(source)
        .into_iter()
        .filter(|l| !l.wiki && external_tooltip(&l.target).is_some())
        .collect();
    let mut marked = source.to_owned();
    for link in links.iter().rev() {
        marked.insert(link.range.end, markers[1]);
        marked.insert(link.range.start, markers[0]);
    }
    let stripped = okilum_core::render::strip_inline_markdown(&marked);
    let mut unmarked = String::new();
    let mut ranges = Vec::new();
    let mut start = None;
    for ch in stripped.chars() {
        if ch == markers[0] {
            start = Some(unmarked.len());
        } else if ch == markers[1] {
            if let Some(start) = start.take() {
                ranges.push(start..unmarked.len());
            }
        } else {
            unmarked.push(ch);
        }
    }
    if unmarked != okilum_core::render::strip_inline_markdown(source) || ranges.len() != links.len()
    {
        return Vec::new();
    }
    ranges
        .into_iter()
        .zip(links)
        .filter_map(|(range, link)| {
            // Truncation keeps a prefix; do not turn a partial label/ellipsis into
            // a clickable destination or decorate a separately formatted property.
            (plain.get(range.clone()) == unmarked.get(range.clone()) && range.end <= plain.len())
                .then_some((range, link.target))
        })
        .collect()
}

pub fn decorate_snippet(
    mut text: String,
    mut highlight: Option<std::ops::Range<usize>>,
    links: SnippetLinks,
) -> (String, Option<std::ops::Range<usize>>, SnippetLinks) {
    let original_highlight = highlight.clone();
    let mut decorated = Vec::new();
    let mut added = 0;
    for (range, url) in links {
        // Destination marks retain their established muted appearance.
        if original_highlight
            .as_ref()
            .is_some_and(|h| h.start < range.end && range.start < h.end)
        {
            continue;
        }
        let end = range.end + added;
        text.insert_str(end, " ↗");
        if let Some(h) = &mut highlight {
            if h.start >= end {
                h.start += " ↗".len();
                h.end += " ↗".len();
            }
        }
        decorated.push((range.start + added..end + " ↗".len(), url));
        added += " ↗".len();
    }
    (text, highlight, decorated)
}

pub fn presentation(
    url: &str,
    states: &BTreeMap<String, LinkState>,
) -> gpui_component::text::LinkPresentation {
    use gpui_component::text::LinkPresentation;
    if let Some(tooltip) = external_tooltip(url) {
        return LinkPresentation {
            external: true,
            tooltip: Some(tooltip.into()),
            ..Default::default()
        };
    }
    let fallback = LinkState::unknown();
    let state = states.get(url).unwrap_or(&fallback);
    let mut style = gpui::HighlightStyle::default();
    if state.status.is_missing() {
        style.color = Some(brand::reader_palette_current().missing_link);
        style.underline = Some(gpui::UnderlineStyle {
            thickness: px(1.),
            wavy: true,
            ..Default::default()
        });
    }
    let presentation = LinkPresentation {
        style,
        tooltip: Some(
            match state
                .action_url
                .as_deref()
                .and_then(|u| u.strip_prefix("okilum://missing-file/"))
            {
                Some(path) => format!("File not found\n{}", document_links::decode(path)).into(),
                None => state.reason.clone().into(),
            },
        ),
        inert: state.status.is_missing()
            && state.status != document_links::prepared::LinkStatus::MissingFile,
        ..Default::default()
    };
    #[cfg(any(test, feature = "test-support"))]
    PAINTED_LINKS.with(|painted| {
        if let Some(painted) = &mut *painted.borrow_mut() {
            painted.push((
                url.into(),
                presentation.inert,
                presentation
                    .style
                    .underline
                    .is_some_and(|underline| underline.wavy),
            ));
        }
    });
    presentation
}

pub struct PreparedDocument {
    /// Display title derived from the same source as the note body.
    pub title: Option<String>,
    pub canonical_source: Option<Arc<str>>,
    pub encoding_damaged: bool,
    /// Shipped content with no on-disk note, even when a view path is assigned.
    pub built_in: bool,
    pub source: String,
    pub original: Option<String>,
    pub identities: Vec<document_links::prepared::LinkIdentity>,
    /// Leading frontmatter YAML for the Properties view (#386).
    pub frontmatter: Option<String>,
    /// The «On this page» headings of `source`, when they were prepared off
    /// the UI thread; a 10 MiB note takes over 100 ms to scan (#3073).
    pub outline: Option<Vec<document_links::HeadingEntry>>,
    /// True only when Source-first startup intentionally skipped Reader rendering.
    pub reader_deferred: bool,
}

impl From<okilum_core::render::ReaderDocument> for PreparedDocument {
    fn from(document: okilum_core::render::ReaderDocument) -> Self {
        Self {
            title: okilum_core::render::display_title(&document.canonical_source),
            canonical_source: (!document.encoding_damaged).then_some(document.canonical_source),
            encoding_damaged: document.encoding_damaged,
            built_in: false,
            source: document.rendered,
            original: Some(document.original_body),
            identities: document.links,
            frontmatter: document.frontmatter,
            outline: None,
            reader_deferred: false,
        }
    }
}

/// Snapshot of saved UI state on the UI thread telling the first-load worker
/// whether a Markdown note will open directly into Source mode.
#[derive(Default)]
pub struct SourceOpenHint {
    edit_default: bool,
    inherited_source: bool,
    vault_sources: BTreeMap<std::path::PathBuf, bool>,
}

impl SourceOpenHint {
    pub fn capture<'a>(
        enabled: bool,
        roots: impl IntoIterator<Item = &'a std::path::Path>,
        cx: &gpui::App,
    ) -> Self {
        if !enabled {
            return Self::default();
        }
        let mut vault_sources = BTreeMap::new();
        for root in roots {
            if let Some((saved, true)) = okilum_shell_kit::reader_ui_state::layout(root, cx) {
                vault_sources.insert(root.to_path_buf(), saved.source);
            }
        }
        Self {
            edit_default: okilum_shell_kit::reader_ui_state::note_open_mode(cx)
                == okilum_shell_kit::reader_ui_state::NoteOpenMode::Edit,
            inherited_source: okilum_shell_kit::reader_ui_state::layout(
                std::path::Path::new(""),
                cx,
            )
            .is_some_and(|(saved, _)| saved.source),
            vault_sources,
        }
    }

    pub fn capture_for_open(
        enabled: bool,
        ui_notes: &BTreeMap<std::path::PathBuf, String>,
        vault: Option<&std::path::Path>,
        open_path: Option<&std::path::Path>,
        cx: &gpui::App,
    ) -> Self {
        Self::capture(
            enabled,
            ui_notes
                .keys()
                .map(std::path::PathBuf::as_path)
                .chain(vault)
                .chain(open_path.and_then(std::path::Path::parent)),
            cx,
        )
    }

    pub fn opens_in_source(&self, root: &std::path::Path, rel: &str) -> bool {
        !rel.is_empty()
            && rel.to_ascii_lowercase().ends_with(".md")
            && (self.edit_default
                || self
                    .vault_sources
                    .get(root)
                    .copied()
                    .unwrap_or(self.inherited_source))
    }
}

impl PreparedDocument {
    /// Whether this document skipped the Reader Markdown rewrite because the
    /// note is opening straight into Source mode.
    pub fn is_source_first(&self) -> bool {
        self.reader_deferred
    }

    pub fn source_first(vault: &Vault, rel: &str, raw: &str) -> Self {
        let mut doc = Self::from(okilum_core::render::source_first_document_from_source(
            vault, rel, raw,
        ));
        doc.original = None;
        doc.outline = Some(Vec::new());
        doc.reader_deferred = true;
        doc
    }

    /// Build the first-load document for `rel`, skipping the Reader rewrite
    /// when `hint` says the note opens straight into editable Source mode.
    pub fn first_markdown(
        vault: &Vault,
        rel: &str,
        saved: Option<String>,
        use_html: bool,
        read_only: bool,
        hint: &SourceOpenHint,
    ) -> anyhow::Result<Self> {
        let defer_reader = !read_only && hint.opens_in_source(&vault.root, rel);
        if rel.is_empty() {
            return Ok(Self::empty());
        }
        let display = match saved {
            Some(text) => okilum_core::vault::DisplayNote {
                text,
                encoding_damaged: vault.note_encoding_damaged(rel),
            },
            None => vault.read_note_display(rel)?,
        };
        let damaged = display.encoding_damaged;
        let mut doc = if use_html {
            Self::html(vault, rel, Some(display.text))?
        } else if !damaged && defer_reader {
            Self::source_first(vault, rel, &display.text)
        } else {
            okilum_core::render::reader_document_from_source(vault, rel, &display.text).into()
        };
        doc.encoding_damaged = damaged;
        if damaged {
            doc.canonical_source = None;
        }
        Ok(doc)
    }

    pub fn empty() -> Self {
        Self {
            title: None,
            canonical_source: None,
            encoding_damaged: false,
            built_in: false,
            source: String::new(),
            original: Some(String::new()),
            identities: Vec::new(),
            frontmatter: None,
            outline: None,
            reader_deferred: false,
        }
    }

    pub fn html(vault: &Vault, rel: &str, source: Option<String>) -> anyhow::Result<Self> {
        let source = match source {
            Some(text) => okilum_core::vault::DisplayNote {
                text,
                encoding_damaged: vault.note_encoding_damaged(rel),
            },
            None => vault.read_note_display(rel)?,
        };
        Ok(Self {
            title: okilum_core::render::display_title(&source.text),
            encoding_damaged: source.encoding_damaged,
            built_in: false,
            source: okilum_core::render::render_html_from_source(
                vault,
                rel,
                &source.text,
                "InspiredGitHub",
            )?,
            canonical_source: None,
            original: None,
            identities: Vec::new(),
            frontmatter: None,
            outline: None,
            reader_deferred: false,
        })
    }
}

pub fn render_depends_on_inventory(rendered: &str) -> bool {
    okilum_core::render::has_pending_embeds(rendered)
        || okilum_core::render::has_unavailable_images(rendered)
        || (rendered.contains("![") && rendered.contains("file://"))
}

pub fn managed_states(preview: &serde_json::Value, current: bool) -> States {
    let mut states = BTreeMap::new();
    if !current || preview["prepared_links_version"] != 1 {
        return Arc::new(states);
    }
    if let Some(links) = preview["links"].as_array() {
        for link in links {
            if let (Some(url), Ok(state)) = (
                link["url"].as_str(),
                serde_json::from_value::<LinkState>(link["prepared"].clone()),
            ) {
                states
                    .entry(url.to_owned())
                    .and_modify(|old| {
                        if old != &state {
                            *old = LinkState::unknown();
                        }
                    })
                    .or_insert(state);
            }
        }
    }
    Arc::new(states)
}

/// Whether a warm publication should immediately schedule the delayed toolbar
/// progress indicator (#3689). When a cached search index is already open,
/// silent background verification stays invisible unless real search/graph
/// update work begins.
pub fn warm_publish_needs_progress(warm: bool, has_cached_search: bool) -> bool {
    warm && !has_cached_search
}

/// Background phases that represent real graph or search rebuild work rather
/// than silent unchanged-vault verification (#3689).
pub fn warm_phase_needs_progress(phase: &str) -> bool {
    phase == "Checking search data"
        || phase == "Preparing search"
        || phase == "Preparing search in memory"
        || phase == "Updating changed notes"
        || phase.starts_with("Preparing backlinks")
        || phase.starts_with("Preparing aliases")
        // Changed or full note reads are real rebuild work; the silent
        // unchanged-vault phases ("Checking notes", "Checking changed folders")
        // stay hidden.
        || phase.starts_with("Reading changed notes")
        || phase.starts_with("Reading notes")
        || phase.starts_with("Indexing ·")
}
