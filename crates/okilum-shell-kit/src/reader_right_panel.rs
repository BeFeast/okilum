//! Right-panel state, visibility, backlink grouping, section labels, and empty
//! states (#646), extracted from `okilum-shell::reader_right_panel` (epic #3241).

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::sync::Arc;

use okilum_core::document_links::HeadingEntry;
use okilum_core::vault::Backlink;

use crate::reader_layout::{DockPanelId, Panel, Panels, Widths};

/// Initial per-card height estimate for the backlinks virtual list: about one
/// source note with a place or two; the real height replaces it once a card has
/// been in view (#1135).
pub const BACKLINK_CARD_ESTIMATE_HEIGHT: f32 = 58.;

/// Which structured preview viewers are active for a non-note file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FilePreviewKinds {
    pub code: bool,
    pub har: bool,
    pub log: bool,
    pub text: bool,
}

impl FilePreviewKinds {
    /// Files shown by the code, HAR, log, or plain-text viewer: data and
    /// service files.
    pub const fn is_service_file(self) -> bool {
        self.code || self.har || self.log || self.text
    }
}

/// Section visibility for the attachment/file right panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRightPanelVisibility {
    pub service: bool,
    pub has_contents: bool,
    pub show_stale_tooltip: bool,
    pub show_backlinks: bool,
}

/// Compute which sections of the file right panel are visible.
pub const fn file_right_panel_visibility(
    is_service_file: bool,
    backlinks_empty: bool,
    has_har: bool,
    outline_has_entries: bool,
) -> FileRightPanelVisibility {
    let service = is_service_file && backlinks_empty;
    let has_contents = !has_har && outline_has_entries;
    let show_stale_tooltip = !has_har && (has_contents || service);
    let show_backlinks = !service;
    FileRightPanelVisibility {
        service,
        has_contents,
        show_stale_tooltip,
        show_backlinks,
    }
}

/// Group consecutive backlinks by source note path so each card maps to one
/// contiguous slice (#1135).
pub fn group_backlinks(backlinks: &[Backlink]) -> Vec<Range<usize>> {
    let mut groups: Vec<Range<usize>> = Vec::new();
    for (ix, b) in backlinks.iter().enumerate() {
        match groups.last_mut() {
            Some(group) if backlinks[group.start].path == b.path => group.end = ix + 1,
            _ => groups.push(ix..ix + 1),
        }
    }
    groups
}

/// Whether a refreshed backlink set produces the same card sequence as the
/// previous one. Opening another note (`new_note`) always resets from the top.
pub fn same_backlink_cards(
    previous: &[Backlink],
    previous_groups: &[Range<usize>],
    next: &[Backlink],
    next_groups: &[Range<usize>],
    new_note: bool,
) -> bool {
    !new_note
        && next_groups.len() == previous_groups.len()
        && next_groups.iter().zip(previous_groups).all(|(new, old)| {
            new.len() == old.len() && next[new.start].path == previous[old.start].path
        })
}

/// #381: the display title of a linking note (first H1, then frontmatter
/// title, then file name) and, as secondary text, its folder path. Index
/// notes (`@index`, `index`, `README`) take their folder's name.
pub fn backlink_title(path: &str, cached_title: Option<&str>) -> (String, Option<String>) {
    let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
    let stem = file
        .rsplit_once('.')
        .filter(|(_, extension)| extension.eq_ignore_ascii_case("md"))
        .map_or(file, |(stem, _)| stem);
    let location = (!folder.is_empty()).then(|| folder.replace('/', " / "));
    let is_index = matches!(stem.to_lowercase().as_str(), "@index" | "index" | "readme");
    if is_index && !folder.is_empty() {
        let name = folder.rsplit('/').next().unwrap_or(folder).to_owned();
        return (name, location);
    }
    let title = cached_title
        .map(str::to_owned)
        .unwrap_or_else(|| stem.to_owned());
    (title, location)
}

/// Provisional labels use filenames. Ready supplies titles from sources
/// already read by reconcile, never another round of cloud hydration.
pub fn sync_backlink_title_placeholders(
    backlinks: &[Backlink],
    titles: &mut Arc<HashMap<String, String>>,
) {
    let missing: Vec<String> = backlinks
        .iter()
        .map(|b| b.path.clone())
        .filter(|p| !titles.contains_key(p))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if missing.is_empty() {
        return;
    }
    // Placeholders keep this from re-spawning while the read runs.
    let titles = Arc::make_mut(titles);
    for path in &missing {
        let stem = path
            .rsplit('/')
            .next()
            .unwrap_or(path)
            .trim_end_matches(".md")
            .to_owned();
        titles.insert(path.clone(), stem);
    }
}

/// Whether a pane has properties to display (frontmatter exists or failed to
/// parse, and no file preview is shadowing the note).
pub fn has_properties<T, E>(has_file_preview: bool, properties: &Result<Vec<T>, E>) -> bool {
    !has_file_preview && properties.as_ref().map_or(true, |props| !props.is_empty())
}

/// Whether the inline properties strip above the document is visible (shown
/// when the right panel is closed or compact, #386).
pub fn properties_strip_visible(panels: &Panels, available_width: f32) -> bool {
    !panels.visible(Panel::Backlinks, available_width)
}

/// Whether the Note History timeline replaces the default right-panel body.
pub const fn timeline_panel_visible(
    visible_right_dock_panel: DockPanelId,
    has_active_timeline: bool,
) -> bool {
    matches!(visible_right_dock_panel, DockPanelId::NoteHistory) && has_active_timeline
}

/// Effective right-panel width for the given workspace panel state and
/// available body width.
pub fn right_panel_width(panels: &Panels, widths: &Widths, available_width: f32) -> f32 {
    panels.widths(widths, available_width).backlinks
}

/// Split a frontmatter property wikilink target (`note#Heading`) into note
/// path and optional heading fragment.
pub fn split_property_link_target(target: &str) -> (&str, Option<&str>) {
    match target.split_once('#') {
        Some((path, heading)) => (path, Some(heading)),
        None => (target, None),
    }
}

/// Notice shown when a property wikilink resolves to multiple candidate notes.
pub fn ambiguous_property_link_notice(path: &str) -> String {
    format!("«{path}» names several notes:")
}

/// Notice shown when a property wikilink does not match any note.
pub fn unresolved_property_link_notice(path: &str) -> String {
    format!("No note named «{path}».")
}

/// Index into `outline` of the section containing `top_block`.
pub fn current_outline_section(outline: &[HeadingEntry], top_block: usize) -> Option<usize> {
    outline
        .partition_point(|heading| heading.target.block <= top_block)
        .checked_sub(1)
}

/// Distinct linking notes and link places. `paths` arrive grouped by source
/// note, as `Vault::backlinks` returns them.
pub fn link_counts<'a>(paths: impl IntoIterator<Item = &'a str>) -> (usize, usize) {
    let mut notes = 0;
    let mut places = 0;
    let mut previous: Option<&str> = None;
    for path in paths {
        places += 1;
        if previous != Some(path) {
            notes += 1;
            previous = Some(path);
        }
    }
    (notes, places)
}

/// «Linked from», with «N notes · M places» only when something links here.
/// `partial` (unreadable items) is only worth a word next to real counts; the
/// empty line already says the search covered readable items only.
pub fn linked_from_title(scanned: bool, notes: usize, places: usize, partial: bool) -> String {
    if !scanned || places == 0 {
        return "Linked from".into();
    }
    let label = format!(
        "Linked from · {notes} {} · {places} {}",
        if notes == 1 { "note" } else { "notes" },
        if places == 1 { "place" } else { "places" }
    );
    if partial {
        format!("{label} · partial")
    } else {
        label
    }
}

/// The panel with no note open.
pub const NO_NOTE: &str = "Open a note to see its headings and the notes that link to it.";

/// Empty sections remain quiet, including while inventory is pending.
pub fn linked_from_empty(_scanned: bool, _complete: bool) -> &'static str {
    "—"
}

/// The same quiet empty state applies to notes and attachment previews.
pub fn contents_empty(_file_preview: bool) -> &'static str {
    "—"
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn counts_group_runs_of_one_source() {
        assert_eq!(link_counts([]), (0, 0));
        assert_eq!(link_counts(["a.md", "a.md", "b.md"]), (2, 3));
    }

    #[test]
    fn empty_linked_from_has_no_zero_counts() {
        for partial in [false, true] {
            let title = linked_from_title(true, 0, 0, partial);
            assert_eq!(title, "Linked from");
            assert!(!title.contains('0'));
        }
        assert_eq!(linked_from_title(false, 0, 0, false), "Linked from");
    }

    #[test]
    fn linked_from_counts_when_present() {
        assert_eq!(
            linked_from_title(true, 1, 1, false),
            "Linked from · 1 note · 1 place"
        );
        assert_eq!(
            linked_from_title(true, 2, 5, true),
            "Linked from · 2 notes · 5 places · partial"
        );
        // Counts left over from a scan that has not finished are not shown.
        assert_eq!(linked_from_title(false, 2, 5, false), "Linked from");
    }

    #[test]
    fn empty_lines_are_single_and_count_free() {
        for line in [
            linked_from_empty(false, false),
            linked_from_empty(true, true),
            linked_from_empty(true, false),
            contents_empty(false),
            contents_empty(true),
        ] {
            assert!(!line.is_empty());
            assert!(!line.chars().any(|c| c.is_ascii_digit()));
            assert!(!line.contains('\n'));
        }
        assert_eq!(linked_from_empty(true, true), "—");
    }

    fn sample_backlink(path: &str) -> Backlink {
        Backlink {
            path: path.into(),
            title: String::new(),
            context: String::new(),
            link: String::new(),
            ambiguous: false,
            property: None,
        }
    }

    fn sample_heading(block: usize, text: &str) -> HeadingEntry {
        HeadingEntry {
            text: text.into(),
            level: 2,
            target: okilum_core::document_links::HeadingTarget {
                block,
                offset: 0,
                setext: false,
            },
            supported_container: true,
        }
    }

    #[test]
    fn groups_and_stability_track_runs_and_new_note() {
        let old = vec![
            sample_backlink("a.md"),
            sample_backlink("a.md"),
            sample_backlink("b.md"),
        ];
        let old_groups = group_backlinks(&old);
        assert_eq!(old_groups, vec![0..2, 2..3]);

        let same = vec![
            sample_backlink("a.md"),
            sample_backlink("a.md"),
            sample_backlink("b.md"),
        ];
        let same_groups = group_backlinks(&same);
        assert!(same_backlink_cards(
            &old,
            &old_groups,
            &same,
            &same_groups,
            false
        ));
        assert!(!same_backlink_cards(
            &old,
            &old_groups,
            &same,
            &same_groups,
            true
        ));

        let changed = vec![sample_backlink("a.md"), sample_backlink("b.md")];
        let changed_groups = group_backlinks(&changed);
        assert!(!same_backlink_cards(
            &old,
            &old_groups,
            &changed,
            &changed_groups,
            false
        ));
    }

    #[test]
    fn backlink_title_prefers_index_folder_and_cached_titles() {
        assert_eq!(
            backlink_title("projects/alpha/@index.md", Some("Ignored")),
            ("alpha".into(), Some("projects / alpha".into()))
        );
        assert_eq!(
            backlink_title("notes/topic.MD", Some("Custom Title")),
            ("Custom Title".into(), Some("notes".into()))
        );
        assert_eq!(
            backlink_title("standalone.md", None),
            ("standalone".into(), None)
        );
    }

    #[test]
    fn sync_backlink_title_placeholders_inserts_only_missing_paths() {
        let backlinks = vec![
            sample_backlink("a/one.md"),
            sample_backlink("a/one.md"),
            sample_backlink("two.md"),
        ];
        let mut titles = Arc::new(HashMap::from([("two.md".into(), "Two Title".into())]));
        sync_backlink_title_placeholders(&backlinks, &mut titles);
        assert_eq!(titles.get("a/one.md").map(String::as_str), Some("one"));
        assert_eq!(titles.get("two.md").map(String::as_str), Some("Two Title"));
    }

    #[test]
    fn file_right_panel_visibility_and_properties_rules() {
        assert!(FilePreviewKinds {
            code: true,
            ..Default::default()
        }
        .is_service_file());
        assert!(!FilePreviewKinds::default().is_service_file());

        let service_only = file_right_panel_visibility(true, true, false, false);
        assert_eq!(
            service_only,
            FileRightPanelVisibility {
                service: true,
                has_contents: false,
                show_stale_tooltip: true,
                show_backlinks: false,
            }
        );

        let har_file = file_right_panel_visibility(true, false, true, true);
        assert_eq!(
            har_file,
            FileRightPanelVisibility {
                service: false,
                has_contents: false,
                show_stale_tooltip: false,
                show_backlinks: true,
            }
        );

        assert!(!has_properties::<u8, &str>(true, &Ok(vec![1])));
        assert!(!has_properties::<u8, &str>(false, &Ok(vec![])));
        assert!(has_properties::<u8, &str>(false, &Ok(vec![1])));
        assert!(has_properties::<u8, &str>(false, &Err("bad yaml")));
    }

    #[test]
    fn panel_visibility_width_and_outline_section() {
        let mut panels = Panels::default();
        let widths = Widths::default();
        assert!(properties_strip_visible(&panels, 1400.));
        assert_eq!(right_panel_width(&panels, &widths, 1400.), 0.);

        panels.open(Panel::Backlinks);
        assert!(!properties_strip_visible(&panels, 1400.));
        assert!(right_panel_width(&panels, &widths, 1400.) > 0.);

        assert!(timeline_panel_visible(DockPanelId::NoteHistory, true));
        assert!(!timeline_panel_visible(DockPanelId::NoteHistory, false));
        assert!(!timeline_panel_visible(DockPanelId::OnThisPage, true));

        assert_eq!(
            split_property_link_target("note#Section"),
            ("note", Some("Section"))
        );
        assert_eq!(split_property_link_target("note"), ("note", None));

        let outline = vec![sample_heading(2, "First"), sample_heading(10, "Second")];
        assert_eq!(current_outline_section(&outline, 0), None);
        assert_eq!(current_outline_section(&outline, 2), Some(0));
        assert_eq!(current_outline_section(&outline, 9), Some(0));
        assert_eq!(current_outline_section(&outline, 10), Some(1));
    }
}
