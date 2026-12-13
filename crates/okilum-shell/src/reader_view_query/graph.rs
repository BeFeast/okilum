//! Reader open-note callback adapter for view query graphs (epic #3241).
use super::*;
pub(super) use okilum_shell_text::reader_view_query_graph::Graph;

pub(super) fn render(
    graph: &Graph,
    reader: &WeakEntity<Reader>,
    root: &Path,
    cx: &App,
) -> impl IntoElement {
    let reader = reader.clone();
    let root = root.to_path_buf();
    graph.render_with(
        Rc::new(move |path, window, cx| {
            let _ = reader.update(cx, |this, cx| {
                if this.vault_root == root {
                    this.open_note_at(path, None, None, window, cx);
                }
            });
        }),
        cx,
    )
}
