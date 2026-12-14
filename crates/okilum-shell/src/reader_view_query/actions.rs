//! Reader callback adapter for `okilum_shell_text::reader_view_query_ui` (epic #3241).
//! Writes stay on the revision-bound FileEditor + Undo path in `reader_task_actions`.
use super::*;
pub(super) use okilum_shell_text::reader_view_query_ui::{
    parse_block, render_block, BlockRef, Blocks, Expansion, OpenTarget, ViewQueryHost,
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
                let content = this.pane.query_navigation.active.borrow().clone();
                (content, this.vault_root.clone())
            };
            let Some(content) =
                content.filter(|content| content.actions.matches_nonce(&reference.nonce))
            else {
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{TestAppContext, VisualTestContext};
    use okilum_core::records::FieldSchema;

    const FIXTURE_VIEWS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../okilum-core/tests/fixtures/views"
    );

    fn copy_tree(src: &Path, dst: &Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let target = dst.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    fn mount<'a>(
        cx: &'a mut TestAppContext,
        temp: &tempfile::TempDir,
        open: &str,
    ) -> (Entity<Reader>, PathBuf, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let vault = temp.path().join("vault");
        copy_tree(Path::new(FIXTURE_VIEWS), &vault);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some(open.into()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        panel_settings_override: Some(temp.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(960.)));
        (entity.unwrap(), vault, visual)
    }

    fn wait_for_bounds(visual: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        for _ in 0..40 {
            visual.run_until_parked();
            if let Some(bounds) = visual.debug_bounds(selector) {
                return bounds;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("expected debug bounds for {selector}");
    }

    fn click_undo(visual: &mut VisualTestContext) {
        std::thread::sleep(Duration::from_millis(450));
        visual.update(|window, _| window.refresh());
        visual.executor().advance_clock(Duration::from_millis(400));
        visual.run_until_parked();
        let undo = wait_for_bounds(visual, "task-undo");
        visual.simulate_mouse_move(undo.center(), None, Modifiers::default());
        visual.simulate_click(undo.center(), Modifiers::default());
        visual.run_until_parked();
    }

    #[cfg(unix)]
    #[gpui::test]
    fn view_check_preserves_bom_crlf_trailing_spaces_shows_undo_and_restores_exact_bytes(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        copy_tree(Path::new(FIXTURE_VIEWS), &vault);
        let questions_path = vault.join("state/dev/okilum/questions.md");
        let original = std::fs::read_to_string(&questions_path).unwrap();
        let with_bom_crlf = format!(
            "\u{feff}{}",
            original
                .replace('\n', "\r\n")
                .replace("📅 2026-11-26\r\n", "📅 2026-11-26  \r\n")
        );
        std::fs::write(&questions_path, &with_bom_crlf).unwrap();

        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("@views/questions.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        panel_settings_override: Some(temp.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        let _reader = entity.unwrap();
        visual.simulate_resize(size(px(1400.), px(960.)));
        let check = wait_for_bounds(visual, "view-action-check-0-0");
        assert!(
            visual.debug_bounds("view-action-check-0-1").is_some(),
            "two rows in okilum group initially"
        );
        visual.simulate_click(check.center(), Modifiers::default());
        for _ in 0..40 {
            visual.run_until_parked();
            if visual.debug_bounds("view-action-check-0-1").is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            visual.debug_bounds("view-action-check-0-0").is_some(),
            "remaining unchecked row stays interactive"
        );
        assert!(
            visual.debug_bounds("view-action-check-0-1").is_none(),
            "checking removes the completed row from the unchecked view"
        );
        let schema = FieldSchema::load(&vault).unwrap();
        let today = schema.today_now();
        let done_str = format!(
            "{:04}-{:02}-{:02}",
            today.year(),
            u8::from(today.month()),
            today.day()
        );
        let expected = with_bom_crlf.replacen(
            "- [ ] Approve `@views/out/` as the only snapshot folder [owner:: oleg] [default:: approve] [thread:: t3code://threads/env-fixture/thread-views] ➕ 2026-11-10 📅 2026-11-26  \r\n",
            &format!(
                "- [x] Approve `@views/out/` as the only snapshot folder [owner:: oleg] [default:: approve] [thread:: t3code://threads/env-fixture/thread-views] ➕ 2026-11-10 📅 2026-11-26 [done:: {done_str}]  \r\n"
            ),
            1,
        );
        assert_eq!(
            std::fs::read(&questions_path).unwrap(),
            expected.as_bytes(),
            "only the checkbox char and inline done date changed; BOM, CRLF and trailing spaces stayed intact"
        );

        // Undo restores the exact previous bytes and brings the row back.
        click_undo(visual);
        for _ in 0..40 {
            visual.run_until_parked();
            if visual.debug_bounds("view-action-check-0-1").is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            std::fs::read(&questions_path).unwrap(),
            with_bom_crlf.as_bytes(),
            "Undo restores exact previous bytes"
        );
        assert!(
            visual.debug_bounds("view-action-check-0-1").is_some(),
            "Undo brings the checked row back into the view"
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    fn view_open_thread_visibility_dispatch_and_stale_revision_refusal(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let (_reader, vault, visual) = mount(cx, &temp, "@views/questions.md");
        // The desktop handler is registered: otherwise the result depends on
        // the host's `t3code://` registration (absent on CI runners).
        visual.update(|_, cx| cx.set_global(crate::project::desktop::TestHandler(true)));
        let t3 = wait_for_bounds(visual, "view-action-thread-0-0");
        assert!(
            visual.debug_bounds("view-action-thread-0-1").is_none(),
            "second okilum row has no thread"
        );
        assert!(
            visual.debug_bounds("view-action-thread-1-0").is_none(),
            "tasker row has no thread"
        );
        let questions_path = vault.join("state/dev/okilum/questions.md");
        let before = std::fs::read(&questions_path).unwrap();
        visual.simulate_click(t3.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.opened_url().as_deref(),
            Some("t3code://threads/env-fixture/thread-views")
        );
        assert_eq!(
            std::fs::read(&questions_path).unwrap(),
            before,
            "open: thread is navigation only"
        );

        // External write makes the displayed revision stale: click must refuse,
        // leave the file & row unchanged, and show an error toast.
        let external = format!("{}\nExternal edit\n", String::from_utf8(before).unwrap());
        std::fs::write(&questions_path, &external).unwrap();
        let check = wait_for_bounds(visual, "view-action-check-0-0");
        visual.simulate_click(check.center(), Modifiers::default());
        let error_toast = wait_for_bounds(visual, "reader-error-toast");
        assert!(error_toast.size.width > px(0.));
        assert_eq!(
            std::fs::read(&questions_path).unwrap(),
            external.as_bytes(),
            "stale revision refuses without writing"
        );
        assert!(
            visual.debug_bounds("view-action-check-0-1").is_some(),
            "failed write leaves the view rows unchanged"
        );
    }
}
