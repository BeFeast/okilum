//! Reconcile Reader panes against worker-verified source publications.
use super::*;
pub(super) use okilum_shell_kit::reader_session::{snapshot_sources, Source, Sources};

impl Reader {
    /// Only committed bytes verified by the worker authorize suppressing an
    /// echo. Paths, watcher hints and disk stamps alone never authorize it.
    pub(super) fn reconcile_source_publication(
        &mut self,
        source: Option<&Arc<Source>>,
        graph_changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.current_rel.is_empty() {
            return;
        }
        if source.is_none() && !graph_changed {
            return;
        }
        if self.pane.editing.is_some() {
            if source.is_some_and(|source| {
                source
                    .verified_digest()
                    .is_some_and(|digest| self.owns_source_publication(digest))
            }) && self.deleted_current().is_none()
            {
                return;
            }
            self.refresh_source_in_background(window, cx);
        } else if self.has_open_note_watch() {
            // The mounted source owner may already have observed newer bytes
            // than this inventory publication. Do not roll its document back.
            self.reconcile_published_document(window, cx);
        } else if let Some(source) = source {
            self.reconcile_document_source(Some(source.raw.clone()), window, cx);
        } else {
            self.reconcile_published_document(window, cx);
        }
    }
}
