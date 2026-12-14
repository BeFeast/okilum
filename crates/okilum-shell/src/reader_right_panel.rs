//! Right-panel section labels and empty states (#646).
//!
//! Counts appear only when they are above zero. An empty section keeps its
//! header and shows one muted line, never «0 notes · 0 places».

use super::*;
#[path = "reader_file_outline.rs"]
pub(super) mod file_outline;

/// Attachment previews share the note outline's typography and independent
/// scroll areas, while unstructured files keep only their backlinks section.
pub(super) fn render_file(
    reader: &Reader,
    outline: Entity<file_outline::View>,
    cx: &mut Context<Reader>,
) -> AnyElement {
    file_outline::bind(&outline, reader, cx);
    let p = brand::palette(cx);
    let faint = brand::reader_palette(cx).text_faint;
    let section = |icon: &'static str, label: String| {
        h_flex()
            .flex_none()
            .gap_1p5()
            .px_4()
            .pt_3()
            .pb_1p5()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(faint)
            .child(Icon::default().path(icon).xsmall().text_color(faint))
            .child(label)
    };
    // Data and service files (code viewer formats, HAR, logs, plain text):
    // an empty «Linked from» only takes space (#2885), so it appears only
    // when a note actually links the file; Contents uses the room otherwise.
    // Notes and documents always keep it.
    let service = service_file(reader) && reader.pane.backlinks.is_empty();
    // A HAR file: its Overview takes the place of Contents, which has
    // nothing to list in either view (#2932; Source has no JSON Contents for
    // HAR, `contents_format`).
    let har = reader
        .pane
        .file_preview
        .as_ref()
        .and_then(|preview| preview.har.clone());
    let contents = har.is_none() && outline.read(cx).has_entries();
    let separator = || {
        div()
            .flex_none()
            .h(px(1.))
            .mx_4()
            .my_1()
            .bg(p.border_subtle)
    };
    v_flex()
        .w_full()
        .h_full()
        .flex_none()
        .text_size(px(brand::READER_CHROME_FONT_SIZE))
        .when_some(har.as_ref(), |panel, har| {
            let overview = reader_har::overview::render(har, cx);
            let empty = overview.is_none();
            panel
                .child(
                    section("icons/activity.svg", "Overview".into())
                        .debug_selector(|| "har-overview-heading".into()),
                )
                .children(overview)
                .when(empty, |panel| {
                    panel.child(
                        div()
                            .flex_none()
                            .px_4()
                            .py_1()
                            .text_color(p.text_muted)
                            .child(contents_empty(true)),
                    )
                })
        })
        .when(har.is_none() && (contents || service), |panel| {
            // Editing text that does not parse: the rows are of the last valid
            // text. The heading says so; nothing is inserted above the list.
            let stale = outline.read(cx).last_valid_tooltip();
            panel.child(
                section("icons/list.svg", "Contents".into())
                    .debug_selector(|| "file-contents-heading".into())
                    .when_some(stale, |heading, tooltip| {
                        heading.child(
                            h_flex()
                                .id("file-contents-last-valid")
                                .debug_selector(|| "file-contents-last-valid".into())
                                .ml_auto()
                                .gap_1()
                                .font_weight(FontWeight::NORMAL)
                                .text_color(p.warning)
                                .child(Icon::new(IconName::TriangleAlert).xsmall())
                                .child("Last valid text")
                                .tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(tooltip.clone())
                                        .build(window, cx)
                                }),
                        )
                    }),
            )
        })
        .when(contents, |panel| panel.child(outline))
        .when(har.is_none() && service && !contents, |panel| {
            panel.child(
                div()
                    .flex_none()
                    .px_4()
                    .py_1()
                    .text_color(p.text_muted)
                    .child(contents_empty(true)),
            )
        })
        .when(!service, |panel| {
            panel
                .when(contents || har.is_some(), |panel| panel.child(separator()))
                .child(
                    section("icons/link.svg", reader.linked_from_title())
                        .debug_selector(|| "file-linked-from-heading".into()),
                )
                .child(reader.render_backlinks(cx))
        })
        .into_any_element()
}

/// Files the code viewer, the HAR viewer, the log viewer or the plain-text
/// viewer shows: data and service files.
pub(super) fn service_file(reader: &Reader) -> bool {
    reader.pane.file_preview.as_ref().is_some_and(|preview| {
        preview.code.is_some()
            || preview.har.is_some()
            || preview.log.is_some()
            || preview.text.is_some()
    })
}

use okilum_core::document_links::HeadingEntry;
#[allow(unused_imports)]
pub(super) use okilum_shell_kit::reader_right_panel::{
    contents_empty, link_counts, linked_from_empty, linked_from_title, NO_NOTE,
};
use okilum_shell_text::reader_right_panel_ui::{self as ui, RightPanelHost};

impl Reader {
    /// Replace the notes that link here. The groups (one card each) and the list that shows
    /// them are rebuilt together, so the list can never count cards that are not there (#1135).
    ///
    /// A background refresh that finds the same notes linking here (an unrelated file was edited,
    /// the inventory was reconciled) keeps the scroll position and only measures the cards
    /// again; opening another note (`new_note`) or a changed set starts from the top.
    pub(super) fn set_backlinks(&mut self, backlinks: Vec<Backlink>, new_note: bool) {
        let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
        for (ix, b) in backlinks.iter().enumerate() {
            match groups.last_mut() {
                Some(group) if backlinks[group.start].path == b.path => group.end = ix + 1,
                _ => groups.push(ix..ix + 1),
            }
        }
        let same_cards = !new_note
            && groups.len() == self.pane.backlink_groups.len()
            && groups
                .iter()
                .zip(&self.pane.backlink_groups)
                .all(|(new, old)| {
                    new.len() == old.len()
                        && backlinks[new.start].path == self.pane.backlinks[old.start].path
                });
        self.pane.backlinks = backlinks;
        if same_cards {
            self.backlinks_list.remeasure();
        } else {
            // About one source note with a place or two: a first estimate for the scroll extent;
            // the real height replaces it once a card has been in view.
            self.backlinks_list
                .reset_with_uniform_height(groups.len(), px(58.));
        }
        self.pane.backlink_groups = groups;
    }

    /// #381: the display title of a linking note (first H1, then frontmatter
    /// title, then file name) and, as secondary text, its folder path. Index
    /// notes (`@index`, `index`, `README`) take their folder's name.
    pub(super) fn backlink_title(&self, path: &str) -> (String, Option<String>) {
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
        let title = self
            .backlink_titles
            .get(path)
            .cloned()
            .unwrap_or_else(|| stem.to_owned());
        (title, location)
    }

    /// Provisional labels use filenames. Ready supplies titles from sources
    /// already read by reconcile, never another round of cloud hydration.
    pub(super) fn sync_backlink_titles(&mut self) {
        let missing: Vec<String> = self
            .pane
            .backlinks
            .iter()
            .map(|b| b.path.clone())
            .filter(|p| !self.backlink_titles.contains_key(p))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if missing.is_empty() {
            return;
        }
        // Placeholders keep this from re-spawning while the read runs.
        let titles = Arc::make_mut(&mut self.backlink_titles);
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

    /// «Linked from» with counts only when something links here (#646).
    fn linked_from_title(&self) -> String {
        // Files count their real backlinks too (a note can link or embed a
        // CSV, JSON, HAR or text file, #2885).
        let (notes, places) =
            reader_right_panel::link_counts(self.pane.backlinks.iter().map(|b| b.path.as_str()));
        reader_right_panel::linked_from_title(
            self.vault.inventory_scanned,
            notes,
            places,
            !self.vault.unreadable.is_empty() || !self.vault.cloud_placeholders.is_empty(),
        )
    }

    /// «Linked from»: the cards in view only. The list state counts `backlink_groups`; see
    /// `set_backlinks`, the one place that changes both.
    fn render_backlinks(&self, cx: &mut Context<Self>) -> AnyElement {
        ui::render_backlinks(self, cx)
    }

    /// docs/design/reader.md §Right panel: Contents above «Linked from», each
    /// scrolling on its own so neither can hide the other.
    pub(super) fn render_right_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        ui::render_right_panel(self, cx)
    }

    pub(super) fn has_properties(&self) -> bool {
        // A previewed file has no frontmatter; `properties` still holds the last note's.
        if self.pane.file_preview.is_some() {
            return false;
        }
        match &self.pane.properties {
            Ok(props) => !props.is_empty(),
            Err(_) => true,
        }
    }

    /// Right panel closed (or compact): one summary line above the document
    /// that expands in place (#386).
    pub(super) fn render_properties_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        ui::render_properties_strip(self, cx)
    }

    /// A property wikilink resolves like a body link from the open note;
    /// ambiguity is offered as choices, never picked silently.
    pub(super) fn open_property_link(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use okilum_core::vault::Resolution;
        let (path, heading) = match target.split_once('#') {
            Some((path, heading)) => (path, Some(heading.to_owned())),
            None => (target, None),
        };
        match self.vault.resolve_from(path, &self.pane.current_rel) {
            Resolution::Resolved { path } => {
                self.open_note_at(&path, None, heading.as_deref(), window, cx)
            }
            Resolution::Ambiguous { candidates } => {
                self.link_notice = Some(format!("«{path}» names several notes:").into());
                self.pane.link_choices = candidates
                    .into_iter()
                    .map(|c| (c, heading.clone()))
                    .collect();
                cx.notify();
            }
            Resolution::Unresolved => {
                self.link_notice = Some(format!("No note named «{path}».").into());
                cx.notify();
            }
        }
    }

    /// Index into `outline` of the section containing the top visible block.
    pub(super) fn current_section(&self, cx: &App) -> Option<usize> {
        if let Some(editing) = &self.pane.editing {
            return editing
                .input()
                .read(cx)
                .top_visible_line()
                .and_then(|line| self.draft_outline.snapshot.current(line));
        }
        let top = self
            .pane
            .content
            .read(cx)
            .list_state()
            .logical_scroll_top()
            .item_ix;
        let after = self
            .pane
            .outline
            .partition_point(|heading| heading.target.block <= top);
        after.checked_sub(1)
    }
}

impl RightPanelHost for Reader {
    fn backlink_group(&self, gx: usize) -> Option<&[Backlink]> {
        let range = self.pane.backlink_groups.get(gx)?.clone();
        self.pane.backlinks.get(range)
    }

    fn backlink_title(&self, path: &str) -> (String, Option<String>) {
        Reader::backlink_title(self, path)
    }

    fn current_rel(&self) -> &str {
        &self.pane.current_rel
    }

    fn is_backlink_expanded(&self, path: &str) -> bool {
        self.pane.backlinks_expanded.contains(path)
    }

    fn expand_backlink(&mut self, path: String, gx: usize, cx: &mut Context<Self>) {
        self.pane.backlinks_expanded.insert(path);
        self.backlinks_list.remeasure_items(gx..gx + 1);
        cx.notify();
    }

    fn list_preview_entry(&self, path: &str, title: String) -> reader_title_nav::Entry {
        Reader::list_preview_entry(self, path, title)
    }

    fn wrap_backlink_hover(
        &self,
        element: Stateful<Div>,
        entry: reader_title_nav::Entry,
    ) -> AnyElement {
        let body = self.body_bounds;
        let widths = self
            .workspace_panels()
            .widths(&self.panel_widths, f32::from(body.size.width));
        reader_recent::list_hover(element, &self.vault_root, entry)
            .beside_panel(body.right() - px(widths.backlinks), &self.backlink_hover)
            .escape_dismissible(&self.preview_escape)
            .into_any_element()
    }

    fn scrolled_backlinks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.backlink_hover
            .scrolled(&self.preview_escape, window, cx);
    }

    fn select_backlink_note(
        &mut self,
        rel: &str,
        jump: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_panel_note(reader_layout::Panel::Backlinks, rel, jump, window, cx)
    }

    fn has_file_preview(&self) -> bool {
        self.pane.file_preview.is_some()
    }

    fn backlinks_empty(&self) -> bool {
        self.pane.backlinks.is_empty()
    }

    fn backlink_groups_empty(&self) -> bool {
        self.pane.backlink_groups.is_empty()
    }

    fn inventory_scanned(&self) -> bool {
        self.vault.inventory_scanned
    }

    fn inventory_complete(&self) -> bool {
        self.vault.inventory_complete
    }

    fn backlinks_list(&self) -> ListState {
        self.backlinks_list.clone()
    }

    fn active_timeline_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.active_timeline()
            .is_some()
            .then(|| self.render_timeline(cx))
    }

    fn selected_file(&self) -> &str {
        Reader::selected_file(self)
    }

    fn linked_from_title(&self) -> String {
        Reader::linked_from_title(self)
    }

    fn has_properties(&self) -> bool {
        Reader::has_properties(self)
    }

    fn properties(&self) -> &Result<Vec<okilum_core::properties::Property>, String> {
        &self.pane.properties
    }

    fn properties_section_collapsed(&self) -> bool {
        self.sidebar
            .is_collapsed(reader_sidebar::Section::Properties)
    }

    fn toggle_properties_section(&mut self, cx: &mut Context<Self>) {
        self.toggle_section(reader_sidebar::Section::Properties, cx)
    }

    fn properties_strip_visible(&self) -> bool {
        let available = f32::from(self.body_bounds.size.width);
        !self
            .panels
            .visible(reader_layout::Panel::Backlinks, available)
    }

    fn properties_open(&self) -> bool {
        self.pane.properties_open
    }

    fn toggle_properties_open(&mut self, cx: &mut Context<Self>) {
        self.pane.properties_open = !self.pane.properties_open;
        cx.notify();
    }

    fn show_hidden_properties(&self) -> bool {
        self.pane.show_hidden_properties
    }

    fn toggle_show_hidden_properties(&mut self, cx: &mut Context<Self>) {
        self.pane.show_hidden_properties = !self.pane.show_hidden_properties;
        cx.notify();
    }

    fn is_property_link_missing(&self, target: &str) -> bool {
        matches!(
            self.vault.resolve_from(target, &self.pane.current_rel),
            okilum_core::vault::Resolution::Unresolved
        )
    }

    fn open_property_link(&mut self, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        Reader::open_property_link(self, target, window, cx)
    }

    fn typed_view_outline(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        reader_typed_view::outline(self, cx)
    }

    fn visible_outline(&self) -> &[HeadingEntry] {
        Reader::visible_outline(self)
    }

    fn outline_heading_label(&self, heading: &HeadingEntry) -> String {
        self.pane
            .query_navigation
            .active
            .borrow()
            .as_ref()
            .map_or(heading.text.as_str(), |query| {
                query.heading_label(&heading.text)
            })
            .to_owned()
    }

    fn current_section(&self, cx: &App) -> Option<usize> {
        Reader::current_section(self, cx)
    }

    fn outline_list(&self) -> ListState {
        self.outline_list.clone()
    }

    fn open_outline_heading(
        &mut self,
        target: HeadingEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Reader::open_outline_heading(self, target, window, cx)
    }

    fn heading_context_menu(
        weak: WeakEntity<Self>,
        menu: gpui_component::menu::PopupMenu,
        text: String,
    ) -> gpui_component::menu::PopupMenu {
        reader_deep_link::heading_link_item(menu, &weak, text)
    }
}
