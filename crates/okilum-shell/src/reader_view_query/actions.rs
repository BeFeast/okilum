//! Reader callback adapter for `okilum_shell_text::reader_view_query_ui` (epic #3241).
//! Writes stay on the revision-bound FileEditor + Undo path in `reader_task_actions`.
use super::*;
pub(super) use okilum_shell_text::reader_view_query_ui::{
    parse_block, render_block, BlockRef, Blocks, OpenTarget, ViewQueryHost,
};

pub(super) fn open_target(
    target: &OpenTarget,
    this: &mut Reader,
    window: &mut Window,
    cx: &mut Context<Reader>,
) {
    if let Some(task) = &target.task {
        this.prepare_task_document(task, window, cx);
    } else if target.anchor.is_some() {
        this.open_note_at(&target.path, None, target.anchor.as_deref(), window, cx);
    } else if let Some(line_no) = target.line {
        this.prepare_document_at_place(&target.path, Some(line_no as u32), window, cx);
    } else {
        this.open_note_at(&target.path, None, None, window, cx);
    }
}

fn is_current(reader: &Reader, nonce: &str) -> bool {
    reader
        .pane
        .query_navigation
        .active
        .borrow()
        .as_ref()
        .is_some_and(|content| content.actions.matches_nonce(nonce))
}

fn host(reader: WeakEntity<Reader>, root: PathBuf) -> ViewQueryHost {
    let open_reader = reader.clone();
    let open_root = root.clone();
    let check_reader = reader.clone();
    let check_root = root.clone();
    let set_reader = reader.clone();
    let set_root = root.clone();
    let thread_reader = reader.clone();
    let graph_reader = reader.clone();
    let graph_root = root.clone();
    let toggle_reader = reader.clone();
    let tree_open_reader = reader;
    ViewQueryHost {
        open_target: Rc::new(move |target, window, cx| {
            let _ = open_reader.update(cx, |this, cx| {
                if this.vault_root != open_root {
                    return;
                }
                open_target(target, this, window, cx);
            });
        }),
        check_task: Rc::new(move |index, task, rev, next, schema, window, cx| {
            let _ = check_reader.update(cx, |this, cx| {
                if this.vault_root != check_root {
                    return;
                }
                let Some((index, task)) = index.zip(task) else {
                    reader_toast::error("Task unchanged: The note changed, refresh.", window, cx);
                    return;
                };
                this.apply_view_task_check(index, task, rev, next, schema.today_now(), window, cx);
            });
        }),
        render_set_control: Rc::new(move |action, path, rev, nonce, block_ix, row_ix| {
            set::render_control(
                action,
                path,
                rev,
                nonce,
                block_ix,
                row_ix,
                &set_reader,
                &set_root,
            )
        }),
        open_thread: Rc::new(move |thread_url, window, cx| {
            let _ = thread_reader.update(cx, |this, cx| {
                if let Err(error) = crate::project::desktop::open_thread_url(
                    thread_url,
                    this.session_directory.as_deref(),
                    cx,
                ) {
                    reader_toast::error(
                        format!("Could not open thread in T3: {error}"),
                        window,
                        cx,
                    );
                }
            });
        }),
        render_graph: Rc::new(move |graph, cx| {
            graph::render(graph, &graph_reader, &graph_root, cx).into_any_element()
        }),
        list_hover: Rc::new(move |element, root, path, index| {
            let preview = reader_title_nav::Entry::file(path, Vault::title_of(path));
            reader_recent::list_hover(element, root, preview)
                .segment(index)
                .into_any_element()
        }),
        toggle_branch: Rc::new(move |nonce, expansion, key, cx| {
            let _ = toggle_reader.update(cx, |reader, cx| {
                if is_current(reader, nonce) {
                    let mut expanded = expansion.borrow_mut();
                    if !expanded.remove(key) {
                        expanded.insert(key.clone());
                    }
                    cx.notify();
                }
            });
        }),
        open_tree_target: Rc::new(move |nonce, target, window, cx| {
            let _ = tree_open_reader.update(cx, |reader, cx| {
                if is_current(reader, nonce) {
                    open_target(target, reader, window, cx);
                }
            });
        }),
    }
}

pub(super) fn install(view: TextView, reader: WeakEntity<Reader>) -> TextView {
    view.markdown_block_parser(parse_block)
        .markdown_block_renderer("view-action-rows", move |node, _, cx| {
            let Some(reference) = node.data::<BlockRef>() else {
                return div().into_any_element();
            };
            let Some(entity) = reader.upgrade() else {
                return div().into_any_element();
            };
            let (content, root) = {
                let this = entity.read(cx);
                let content = this.surfaces().find_map(|surface| {
                    let page = surface.query_navigation.active.borrow();
                    page.as_ref()
                        .filter(|page| page.actions.matches_nonce(&reference.nonce))
                        .cloned()
                });
                (content, this.vault_root.clone())
            };
            let Some(content) = content else {
                return div().child(reference.raw.clone()).into_any_element();
            };
            let Some(block) = content.actions.get(reference.index) else {
                return div().into_any_element();
            };
            let host = host(reader.clone(), root.clone());
            render_block(
                block,
                &content.tree_expansion,
                &reference.nonce,
                reference.index,
                &root,
                &host,
                cx,
            )
        })
}
