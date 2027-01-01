//! Selected-document refresh for the existing bounded single-folder watcher.
//! Inventory subscriptions and debounce remain in the ordinary Reader lifecycle.
use super::super::*;

use okilum_shell_kit::reader_file_selection::Selection;
use okilum_shell_platform::reader_file_watch::read_selected_source;

impl Reader {
    pub(crate) fn folder_selection(&self) -> Selection {
        Selection {
            root: self.vault_root.clone(),
            rel: self.pane.current_rel.clone(),
            watcher: self.watcher_generation,
            navigation: self.pane.navigation.generation,
            refresh: self.pane.navigation.reconciliation_generation,
        }
    }

    pub(crate) fn folder_selection_is_current(&self, selected: &Selection) -> bool {
        self.single_file
            && selected.matches(
                &self.vault_root,
                &self.pane.current_rel,
                self.watcher_generation,
                self.pane.navigation.generation,
                self.pane.navigation.reconciliation_generation,
            )
    }

    pub(crate) fn refresh_single_folder_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.single_file || self.pane.current_rel.is_empty() {
            return;
        }
        // Invalidate older reads immediately, before starting the next worker.
        self.pane.navigation.reconciliation_generation = self
            .pane
            .navigation
            .reconciliation_generation
            .wrapping_add(1);
        let selected = self.folder_selection();
        cx.spawn_in(window, async move |this, cx| {
            let read = selected.clone();
            let source = cx
                .background_executor()
                .spawn(async move { read_selected_source(&read.root, &read.rel) })
                .await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                this.publish_single_folder_document(selected, source.ok(), window, cx);
            });
        })
        .detach();
    }

    pub(crate) fn publish_single_folder_document(
        &mut self,
        selected: Selection,
        source: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.folder_selection_is_current(&selected) {
            return;
        }
        let sources = source
            .map(|source| (selected.rel, source))
            .into_iter()
            .collect();
        // This owns dirty-editor conflicts and deleted-note retention; watcher
        // updates never replace the user's buffer or write canonical files.
        self.reconcile_inventory_document(&sources, window, cx);
    }
}
