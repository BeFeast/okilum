//! Fixture entry points for the prepared links integration harness
//! (`tests/reader.rs` (`prepared_links`), #4006, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use crate::{bind_keys, handle_link, reader_layout, Opts, Reader};
use gpui::{
    App, AppContext as _, Bounds, Entity, EntityId, ListOffset, Pixels, Point, TestAppContext,
    VisualTestContext,
};
use gpui_component::{
    text::{SelectionFormat, TextView},
    Root,
};
use okilum_core::document_links::prepared::LinkStatus;
use okilum_shell_text::markdown_style::{MarkdownImageResolver, MarkdownLinkHandler};
use std::path::PathBuf;

pub fn test_init(cx: &mut App) {
    crate::reader_features::test_init(cx);
}

pub fn test_init_and_bind_keys(cx: &mut App) {
    crate::reader_features::test_init(cx);
    bind_keys(cx);
}

pub fn markdown_plugins(
    view: TextView,
    link_handler: MarkdownLinkHandler,
    image_resolver: MarkdownImageResolver,
    sel_format: SelectionFormat,
) -> TextView {
    crate::reader_markdown::markdown_plugins(view, link_handler, image_resolver, sel_format)
}

#[derive(Clone)]
pub struct PreparedLinksReader {
    entity: Entity<Reader>,
}

impl PreparedLinksReader {
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: PathBuf,
        note: &str,
        index_dir: Option<PathBuf>,
        session_directory: Option<PathBuf>,
    ) -> (Self, &'a mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some(note.into()),
                        index_dir,
                        session_directory,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                // The app's unit tests start with both side panels closed (#321,
                // `cfg!(not(test))` in the Reader's construction). This library is
                // built without cfg(test), so apply the same default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        (
            Self {
                entity: reader.expect("Reader view was created"),
            },
            visual,
        )
    }

    #[cfg(unix)]
    pub fn set_incremental_hold(
        &self,
        hold: async_channel::Receiver<()>,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |v, _, _| {
            v.incremental_hold = Some(hold);
        });
    }

    pub fn toggle_source(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, window, cx| v.toggle_source(window, cx));
    }

    pub fn set_editing_value(&self, text: &str, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            v.pane.editing.as_ref().unwrap().set_value(text, window, cx);
        });
    }

    pub fn is_editing(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.pane.editing.is_some())
    }

    pub fn incremental_active(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| v.incremental_active)
    }

    pub fn link_url_for_target(&self, target: &str, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |v, _| {
            v.pane
                .link_identities
                .iter()
                .find(|link| link.target == target)
                .map(|link| link.url.clone())
        })
    }

    pub fn link_identity_urls(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |v, _| {
            v.pane
                .link_identities
                .iter()
                .map(|link| link.url.clone())
                .collect()
        })
    }

    pub fn apply_vault_changes(
        &self,
        changes: okilum_core::Changes,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |v, window, cx| {
            v.apply_vault_changes(changes, window, cx);
        });
    }

    pub fn prepared_links_empty(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.pane.prepared_links.is_empty())
    }

    pub fn prepared_link_status(
        &self,
        url: &str,
        visual: &VisualTestContext,
    ) -> Option<LinkStatus> {
        self.entity.read_with(visual, |v, _| {
            v.pane.prepared_links.get(url).map(|s| s.status)
        })
    }

    pub fn has_missing_document_prepared_link(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| {
            v.pane
                .prepared_links
                .values()
                .any(|state| state.status == LinkStatus::MissingDocument)
        })
    }

    pub fn link_presentation_status(
        &self,
        url: &str,
        visual: &VisualTestContext,
    ) -> Option<LinkStatus> {
        self.entity.read_with(visual, |v, _| {
            v.pane.link_presentations.get(url).map(|s| s.status)
        })
    }

    pub fn link_presentations_empty(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.pane.link_presentations.is_empty())
    }

    pub fn handle_link(&self, url: &str, visual: &mut VisualTestContext) {
        visual.update(|window, cx| handle_link(&self.entity.downgrade(), url, window, cx));
    }

    pub fn current_rel(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |v, _| v.pane.current_rel.clone())
    }

    pub fn link_notice(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity
            .read_with(visual, |v, _| v.link_notice.as_deref().map(str::to_owned))
    }

    pub fn link_click_notice(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |v, _| {
            v.link_click_notice.as_deref().map(str::to_owned)
        })
    }

    pub fn set_link_notice(&self, notice: Option<String>, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, _, _| v.link_notice = notice.map(Into::into));
    }

    pub fn refresh_link_preparation(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, _, cx| v.refresh_link_preparation(cx));
    }

    pub fn invalidate_links(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, _, _| {
            v.invalidate_links();
        });
    }

    pub fn open_note(&self, rel: &str, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, window, cx| v.open_note(rel, None, window, cx));
    }

    pub fn history_move(&self, delta: isize, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, window, cx| v.history_move(delta, window, cx));
    }

    pub fn paragraph_origin(&self, index: usize, visual: &VisualTestContext) -> Point<Pixels> {
        self.entity.read_with(visual, |v, cx| {
            crate::reader_paragraph_geometry::paragraph_origin(v, cx, index)
        })
    }

    pub fn content_bounds(&self, visual: &VisualTestContext) -> Bounds<Pixels> {
        self.entity
            .read_with(visual, |v, cx| v.pane.content.read(cx).bounds())
    }

    pub fn selected_text(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |v, cx| v.pane.content.read(cx).selected_text())
    }

    pub fn select_all(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, _, cx| {
            v.pane.content.update(cx, |s, cx| s.select_all(cx));
        });
    }

    pub fn content_entity_id(&self, visual: &VisualTestContext) -> EntityId {
        self.entity
            .read_with(visual, |v, _| v.pane.content.entity_id())
    }

    pub fn navigation_history(&self, visual: &VisualTestContext) -> (Vec<String>, usize) {
        self.entity.read_with(visual, |v, _| {
            (
                v.pane.navigation.history.paths().to_vec(),
                v.pane.navigation.history.index(),
            )
        })
    }

    pub fn scroll_top(&self, visual: &VisualTestContext) -> ListOffset {
        self.entity.read_with(visual, |v, cx| {
            v.pane.content.read(cx).list_state().logical_scroll_top()
        })
    }

    pub fn note_source(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |v, _| v.pane.note_source.clone())
    }
}
