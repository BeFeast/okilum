//! Selected-document refresh for the existing bounded single-folder watcher.
//! Inventory subscriptions and debounce remain in the ordinary Reader lifecycle.
use super::super::*;

#[derive(Clone)]
pub struct Selection {
    pub root: PathBuf,
    pub rel: String,
    pub watcher: u64,
    pub navigation: u64,
    pub refresh: u64,
}

impl Selection {
    pub(crate) fn capture(reader: &Reader) -> Self {
        Self {
            root: reader.vault_root.clone(),
            rel: reader.pane.current_rel.clone(),
            watcher: reader.watcher_generation,
            navigation: reader.pane.navigation.generation,
            refresh: reader.pane.navigation.reconciliation_generation,
        }
    }

    pub(crate) fn is_current(&self, reader: &Reader) -> bool {
        reader.single_file
            && reader.vault_root == self.root
            && reader.pane.current_rel == self.rel
            && reader.watcher_generation == self.watcher
            && reader.pane.navigation.generation == self.navigation
            && reader.pane.navigation.reconciliation_generation == self.refresh
    }
}

pub fn read_selected_source(root: &Path, rel: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        root.canonicalize()? == root,
        "The opened folder has been redirected"
    );
    let path = super::checked_path(root, rel)?;
    Ok(std::fs::read_to_string(path)?)
}

impl Reader {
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
        let selected = Selection::capture(self);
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
        if !selected.is_current(self) {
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
