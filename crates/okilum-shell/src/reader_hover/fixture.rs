//! Link hover and inline creation controls for the Reader harness (#4098).
use super::*;
use crate::reader_open::fixture::{ReaderMut, ReaderView};
use okilum_core::document_links::prepared::{LinkIdentity, LinkStatus};

pub struct Preview<'a> {
    pub visible: bool,
    pub loading: bool,
    pub content: Option<&'a Entity<TextViewState>>,
    pub source: Option<&'a str>,
    pub message: Option<&'a str>,
}
pub struct Creation<'a> {
    pub input: &'a Entity<gpui_component::input::InputState>,
    pub folder: &'a str,
    pub selected_template: Option<&'a str>,
    pub error: Option<&'a str>,
}

impl<'a> ReaderView<'a> {
    pub fn preview(&self) -> Preview<'a> {
        let h = &self.reader.pane.hover_preview;
        Preview {
            visible: h.state.visible(),
            loading: h.state.loading(),
            content: h.view.content.as_ref(),
            source: h.state.source(),
            message: h.state.message(),
        }
    }
    /// A link card is shown or waits for its hover delay.
    pub fn link_card_active(&self) -> bool {
        self.reader.pane.link_card.is_active()
    }
    pub fn note_find_open(&self) -> bool {
        self.reader.pane.find_open
    }
    pub fn prepared_links(&self) -> &'a prepared_links::States {
        &self.reader.pane.prepared_links
    }
    pub fn link_identities(&self) -> &'a [LinkIdentity] {
        &self.reader.pane.link_identities
    }
    pub fn paragraph_origin(&self, index: usize) -> Point<Pixels> {
        crate::reader_paragraph_geometry::paragraph_origin(self.reader, self.cx, index)
    }
    pub fn creation(&self) -> Option<Creation<'a>> {
        self.reader.creation.as_ref().map(|c| Creation {
            input: &c.input,
            folder: &c.folder,
            selected_template: c.selected_template.as_deref(),
            error: c.error.as_deref(),
        })
    }
    pub fn sidebar_items(&self) -> Vec<SideItem> {
        self.reader
            .sidebar_items_named(&vault_name::folder_name(&self.reader.vault_root))
    }
    #[cfg(any(unix, windows))]
    pub fn missing_note_path(&self, url: &str) -> Option<String> {
        self.reader.missing_note_path(url)
    }
    pub fn vault(&self) -> &okilum_core::Vault {
        &self.reader.vault
    }
}

impl ReaderMut<'_, '_> {
    pub fn prepare_hover_document(&mut self, state: &Path, rel: &str, created: bool) {
        self.reader.session_directory = Some(state.to_owned());
        if created {
            self.reader
                .tree
                .entry_created(rel, okilum_core::vault::EntryKind::Markdown);
            Arc::make_mut(&mut self.reader.vault).register_created_note(rel);
        }
        self.reader
            .prepare_document(rel, None, None, self.window, self.cx);
    }
    pub fn creation_focused(&self) -> bool {
        self.reader
            .creation
            .as_ref()
            .unwrap()
            .input
            .read(self.cx)
            .focus_handle(self.cx)
            .is_focused(self.window)
    }
    #[cfg(any(unix, windows))]
    pub fn create_missing_note(&mut self, url: &str) {
        self.reader.create_missing_note(url, self.window, self.cx);
    }
    pub fn set_link_status(&mut self, url: &str, status: LinkStatus) {
        Arc::make_mut(&mut self.reader.pane.prepared_links)
            .get_mut(url)
            .unwrap()
            .status = status;
    }
    pub fn show_backlinks(&mut self) {
        let v = &mut self.reader;
        let width = f32::from(v.body_bounds.size.width);
        if !v.panels.visible(reader_layout::Panel::Backlinks, width) {
            v.panel_settings = None;
            v.toggle_panel(reader_layout::Panel::Backlinks, self.window, self.cx);
        }
    }
    pub fn hover_link(&mut self, url: &str, active: bool, position: Point<Pixels>) {
        self.reader
            .hover_link(url, active, position, self.window, self.cx);
    }
    pub fn hover_note(&mut self, source: String, target: Target, position: Point<Pixels>) {
        self.reader
            .hover_note(source, target, false, position, self.window, self.cx);
    }
    pub fn enter_preview(&mut self) {
        let key = self
            .reader
            .pane
            .hover_preview
            .state
            .source()
            .unwrap()
            .to_owned();
        self.reader.leave_hover(&key, self.cx);
        self.reader.pane.hover_preview.state.hover_preview(true);
    }
    pub fn dismiss(&mut self) {
        self.reader.dismiss(self.window, self.cx);
    }
    pub fn clear_hover(&mut self) {
        self.reader.clear_hover(self.cx);
    }
    pub fn reopen_as_new_pane(&mut self) {
        self.reader.pane.reopen_as_new_pane();
    }
}
