//! The typed text of a pane that is still editing while another pane has the
//! focus (#4514). Such a pane draws a rendered document, and its own was
//! prepared before the edit; this one is prepared from the editor instead.
use crate::prepared_links::PreparedDocument;
use gpui::{px, App, AppContext as _, AsyncApp, Entity, ListOffset, Task};
use gpui_component::text::TextViewState;
use okilum_core::document_links::prepared::LinkIdentity;
use std::sync::Arc;

pub type Document = (Entity<TextViewState>, Arc<Vec<LinkIdentity>>);

/// Empty while the pane has the focus or shows its document as it is.
#[derive(Default)]
pub struct TypedPreview {
    pub document: Option<Document>,
    /// Dropped with this value: a result for an earlier text never arrives.
    task: Option<Task<()>>,
}

impl TypedPreview {
    /// Keeps the document drawn so far until `task` has published the next one.
    pub fn replaced_by(self, task: Task<()>) -> Self {
        Self {
            document: self.document,
            task: Some(task),
        }
    }

    /// The pane draws typed text, or is about to.
    pub fn is_used(&self) -> bool {
        self.task.is_some()
    }

    /// The first block shown of the document drawn so far.
    pub fn top(&self, cx: &App) -> Option<usize> {
        let (content, _) = self.document.as_ref()?;
        Some(content.read(cx).list_state().logical_scroll_top().item_ix)
    }

    /// What the pane draws: the typed text once it is ready, else its document.
    pub fn or<'a>(
        &'a self,
        content: &'a Entity<TextViewState>,
        identities: &'a Arc<Vec<LinkIdentity>>,
    ) -> (&'a Entity<TextViewState>, &'a Arc<Vec<LinkIdentity>>) {
        self.document
            .as_ref()
            .map_or((content, identities), |(content, identities)| {
                (content, identities)
            })
    }
}

/// Renders `text`, or the saved note without one, off the UI thread. The block
/// is the one at `top_line` (0-based), the first line the editor showed.
pub fn prepare(
    vault: &okilum_core::Vault,
    rel: &str,
    text: Option<&str>,
    top_line: Option<usize>,
) -> Option<(PreparedDocument, Option<usize>)> {
    let saved = match text {
        Some(_) => None,
        None => Some(vault.read_note_display(rel).ok()?.text),
    };
    let text = text.or(saved.as_deref())?;
    let document: PreparedDocument =
        okilum_core::render::reader_document_from_source(vault, rel, text).into();
    let block = top_line
        .and_then(|line| u32::try_from(line + 1).ok())
        .and_then(|line| okilum_core::deep_link::reader_block(text, &document.source, line));
    Some((document, block))
}

/// Waits until `content` is parsed, so that the pane changes in one step, and
/// places it at `block`.
pub async fn land(content: &Entity<TextViewState>, block: Option<usize>, cx: &mut AsyncApp) {
    let (signal, parsed) = async_channel::bounded(1);
    let _observer = cx.update(|cx| {
        if content.read(cx).preparation_status().is_some() {
            let _ = signal.try_send(());
        }
        cx.observe(content, move |content, cx| {
            if content.read(cx).preparation_status().is_some() {
                let _ = signal.try_send(());
            }
        })
    });
    let _ = parsed.recv().await;
    if let Some(item_ix) = block {
        let place = ListOffset {
            item_ix,
            offset_in_item: px(0.),
        };
        cx.update_entity(content, |state, cx| {
            state.scroll_to_prepared_position(place, cx)
        });
    }
}
