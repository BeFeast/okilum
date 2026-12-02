//! Reader glue for inline PDF viewer (#477, #3238).
use super::*;
use gpui_component::{
    dialog::{DialogAction, DialogClose, DialogFooter},
    WindowExt as _,
};
pub(crate) use okilum_shell_viewers::reader_pdf::*;
use pdf_engine::{pages, reader_output};

impl Reader {
    pub(crate) fn pdf_viewer(&self) -> Option<&Entity<PdfViewer>> {
        self.pane.file_preview.as_ref()?.pdf.as_ref()
    }

    pub(crate) fn pdf_zoom(&mut self, zoom: Zoom, cx: &mut Context<Self>) {
        if let Some(viewer) = self.pdf_viewer().cloned() {
            viewer.update(cx, |viewer, cx| viewer.zoom(zoom, cx));
        }
    }

    pub(super) fn can_merge_pdfs(&self, paths: &[String]) -> bool {
        paths.len() >= 2
            && paths
                .iter()
                .all(|path| is_pdf(path) && !self.tree.is_directory(path))
    }

    pub(super) fn confirm_merge_pdfs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.tree.selected_paths();
        if self.batch.running
            || self.batch.pdf_merge_running
            || !self.can_merge_pdfs(&paths)
            || window.has_active_dialog(cx)
        {
            return;
        }
        let filename = match reader_output::next_to_name(Path::new(&paths[0]), "merged") {
            Ok(filename) => filename,
            Err(error) => {
                reader_toast::error(error.to_string(), window, cx);
                return;
            }
        };
        let root = self.vault_root.clone();
        let reader = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let filename = filename.clone();
            let root = root.clone();
            let paths = paths.clone();
            let reader = reader.clone();
            dialog
                .title("Merge selected PDFs")
                .width(px(520.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(format!("Save {filename} beside the first PDF."))
                        .child(
                            v_flex()
                                .id("pdf-merge-order")
                                .max_h(px(160.))
                                .overflow_y_scroll()
                                .children(paths.iter().map(|path| div().child(path.clone()))),
                        )
                        .child("Pages follow the list order. The copy may omit bookmarks, interactive forms, attachments and signatures."),
                )
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().child(Button::new("cancel-pdf-merge").label("Cancel")))
                        .child(DialogAction::new().child(Button::new("save-pdf-merge").primary().label("Save merged copy"))),
                )
                .on_ok(move |_, window, cx| {
                    let _ = reader.update(cx, |reader, cx| {
                        if reader.vault_root == root && !reader.batch.running && !reader.batch.pdf_merge_running {
                            reader.merge_pdfs(root.clone(), paths.clone(), filename.clone(), window, cx);
                        }
                    });
                    true
                })
        });
    }

    fn merge_pdfs(
        &mut self,
        root: PathBuf,
        paths: Vec<String>,
        filename: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.batch.pdf_merge_running = true;
        reader_toast::transient("Merging PDFs…", window, cx);
        cx.notify();
        cx.spawn_in(window, async move |reader, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let paths = paths
                        .iter()
                        .map(|path| reader_output::tree_source(&root, Path::new(path)))
                        .collect::<anyhow::Result<Vec<_>>>()?;
                    let mut remaining = reader_output::MAX_FILE_BYTES;
                    let mut inputs = Vec::with_capacity(paths.len());
                    for path in &paths {
                        let bytes = reader_output::read_source_bounded(path, remaining)?;
                        remaining -= bytes.len() as u64;
                        inputs.push(bytes);
                    }
                    let output = pages::merge(inputs, &mut pages::OpControl::new())?;
                    reader_output::publish_pages(&root, &paths[0], &filename, &output)
                })
                .await;
            let _ = reader.update_in_own_window(cx, |reader, window, cx| {
                reader.batch.pdf_merge_running = false;
                match result {
                    Ok(message) => reader_toast::transient(message, window, cx),
                    Err(error) => reader_toast::error(format!("{error:#}"), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
