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
    let har = reader
        .pane
        .file_preview
        .as_ref()
        .and_then(|preview| preview.har.clone());
    let vis = kit::file_right_panel_visibility(
        service_file(reader),
        reader.pane.backlinks.is_empty(),
        har.is_some(),
        outline.read(cx).has_entries(),
    );
    let stale_tooltip = vis
        .show_stale_tooltip
        .then(|| outline.read(cx).last_valid_tooltip())
        .flatten();
    let har_overview = har
        .as_ref()
        .and_then(|har| reader_har::overview::render(har, cx));
    let contents = vis.has_contents.then(|| outline.into_any_element());
    let backlinks = vis.show_backlinks.then(|| reader.render_backlinks(cx));
    okilum_shell_viewers::reader_right_panel_file::render_file_panel(
        okilum_shell_viewers::reader_right_panel_file::FileRightPanelProps {
            service: vis.service,
            has_har: har.is_some(),
            har_overview,
            contents,
            stale_tooltip,
            linked_from_title: reader.linked_from_title(),
            backlinks,
        },
        cx,
    )
}

/// Files the code viewer, the HAR viewer, the log viewer or the plain-text
/// viewer shows: data and service files.
pub(super) fn service_file(reader: &Reader) -> bool {
    reader.pane.file_preview.as_ref().is_some_and(|preview| {
        kit::FilePreviewKinds {
            code: preview.code.is_some(),
            har: preview.har.is_some(),
            log: preview.log.is_some(),
            text: preview.text.is_some(),
        }
        .is_service_file()
    })
}

use okilum_core::document_links::HeadingEntry;
use okilum_shell_kit::reader_right_panel as kit;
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
        let groups = kit::group_backlinks(&backlinks);
        let same_cards = kit::same_backlink_cards(
            &self.pane.backlinks,
            &self.pane.backlink_groups,
            &backlinks,
            &groups,
            new_note,
        );
        self.pane.backlinks = backlinks;
        if same_cards {
            self.backlinks_list.remeasure();
        } else {
            self.backlinks_list
                .reset_with_uniform_height(groups.len(), px(kit::BACKLINK_CARD_ESTIMATE_HEIGHT));
        }
        self.pane.backlink_groups = groups;
    }

    /// #381: the display title of a linking note (first H1, then frontmatter
    /// title, then file name) and, as secondary text, its folder path. Index
    /// notes (`@index`, `index`, `README`) take their folder's name.
    pub(super) fn backlink_title(&self, path: &str) -> (String, Option<String>) {
        kit::backlink_title(path, self.backlink_titles.get(path).map(String::as_str))
    }

    /// Provisional labels use filenames. Ready supplies titles from sources
    /// already read by reconcile, never another round of cloud hydration.
    pub(super) fn sync_backlink_titles(&mut self) {
        kit::sync_backlink_title_placeholders(&self.pane.backlinks, &mut self.backlink_titles);
    }

    /// «Linked from» with counts only when something links here (#646).
    fn linked_from_title(&self) -> String {
        // Files count their real backlinks too (a note can link or embed a
        // CSV, JSON, HAR or text file, #2885).
        let (notes, places) = kit::link_counts(self.pane.backlinks.iter().map(|b| b.path.as_str()));
        kit::linked_from_title(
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
        Self::has_properties_in(&self.pane)
    }

    fn has_properties_in(surface: &reader_pane::Surface) -> bool {
        kit::has_properties(surface.file_preview.is_some(), &surface.properties)
    }

    /// Right panel closed (or compact): one summary line above the document
    /// that expands in place (#386). Each pane of a split has its own.
    pub(super) fn render_properties_strip(
        &self,
        surface: &reader_pane::Surface,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !Self::has_properties_in(surface) || !self.properties_strip_visible() {
            return None;
        }
        let shown = ui::ShownProperties {
            properties: &surface.properties,
            open: surface.properties_open,
            show_hidden: surface.show_hidden_properties,
        };
        Some(ui::render_properties_strip(self, shown, cx))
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
        let (path, heading) = kit::split_property_link_target(target);
        match self.vault.resolve_from(path, &self.pane.current_rel) {
            Resolution::Resolved { path } => self.open_note_at(&path, None, heading, window, cx),
            Resolution::Ambiguous { candidates } => {
                self.set_link_click_notice(kit::ambiguous_property_link_notice(path));
                self.pane.link_choices = candidates
                    .into_iter()
                    .map(|c| (c, heading.map(str::to_owned)))
                    .collect();
                cx.notify();
            }
            Resolution::Unresolved => {
                self.set_link_click_notice(kit::unresolved_property_link_notice(path));
                cx.notify();
            }
        }
    }

    /// Index into `outline` of the section containing the top visible block.
    pub(super) fn current_section(&self, cx: &App) -> Option<usize> {
        if let Some(editing) = &self.pane.editing {
            return editing
                .top_visible_line(cx)
                .and_then(|line| self.draft_outline.snapshot.current(line));
        }
        let top = self
            .pane
            .content
            .read(cx)
            .list_state()
            .logical_scroll_top()
            .item_ix;
        kit::current_outline_section(&self.pane.outline, top)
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
        let width = kit::right_panel_width(
            &self.workspace_panels(),
            &self.panel_widths,
            f32::from(body.size.width),
        );
        reader_recent::list_hover(element, &self.vault_root, entry)
            .beside_panel(body.right() - px(width), &self.backlink_hover)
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
        kit::timeline_panel_visible(
            self.visible_right_dock_panel(),
            self.active_timeline().is_some(),
        )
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
        kit::properties_strip_visible(&self.panels, f32::from(self.body_bounds.size.width))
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
