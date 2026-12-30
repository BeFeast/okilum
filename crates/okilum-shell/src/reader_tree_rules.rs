//! Folder rules navigation and bounded, off-thread shim annotation (#1587).
use super::*;
use okilum_shell_text::reader_tree_rules::discover_shims;

impl Reader {
    pub(crate) fn refresh_tree_rules(&mut self, cx: &mut Context<Self>) {
        if self.single_file
            || !self.vault.inventory_scanned
            || self.tree_rules_running
            || self
                .tree_rules_source
                .as_ref()
                .is_some_and(|(source, epoch)| {
                    source.ptr_eq(&Arc::downgrade(&self.vault))
                        && *epoch == self.source_publication_epoch
                })
        {
            return;
        }
        self.tree_rules_running = true;
        let vault = self.vault.clone();
        let epoch = self.source_publication_epoch;
        cx.spawn(async move |this, cx| {
            let source = vault.clone();
            let shims = cx
                .background_executor()
                .spawn(async move { discover_shims(&source) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.tree_rules_running = false;
                // A different inventory/root supersedes this read. At most one
                // worker runs; coalesce changes into one follow-up on completion.
                if Arc::ptr_eq(&this.vault, &vault) && this.source_publication_epoch == epoch {
                    // This cache must not retain the full graph after a switch
                    // to single-file mode (the reader_loading release controls).
                    this.tree_rules_source = Some((Arc::downgrade(&vault), epoch));
                    if this.tree.set_agent_shims(shims) {
                        cx.notify();
                    }
                }
                this.refresh_tree_rules(cx);
            });
        })
        .detach();
    }
}

pub(crate) fn badge(
    path: String,
    reader: WeakEntity<Reader>,
    root: PathBuf,
    generation: u64,
) -> impl IntoElement {
    let id = SharedString::from(format!("tree-agent-rules-{path}"));
    Button::new(id.clone())
        .ghost()
        .xsmall()
        .label("@")
        .flex_none()
        .accessibility_label("Open agent rules")
        .tooltip(format!("Agent rules: {path}"))
        .debug_selector(move || id.to_string())
        // Do not select, expand, double-click or start dragging the folder.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = reader.update(cx, |this, cx| {
                if this.vault_root == root && this.watcher_generation == generation {
                    this.select_panel_note(reader_layout::Panel::Notes, &path, None, window, cx);
                }
            });
        })
}
