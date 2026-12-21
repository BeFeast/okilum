//! One scroll-context row; document navigation never supplies its ancestry.
use super::*;
#[cfg(test)]
use okilum_shell_kit::reader_tree_breadcrumbs::compact;
#[allow(unused_imports)]
pub(crate) use okilum_shell_kit::reader_tree_breadcrumbs::HEIGHT;

// Tree GPUI Reader tests run from tests/reader.rs (reader_tree_breadcrumbs) and
// tests/reader.rs (reader_batch) through these entry points (#3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

impl Reader {
    pub(crate) fn vault_index_path(&self) -> Option<String> {
        match self.tree.index_of("") {
            reader_tree::FolderIndex::One(path) => Some(path),
            _ => None,
        }
    }

    pub(crate) fn render_tree_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let path = self.vault_index_path();
        let root = self.vault_root.clone();
        let generation = self.watcher_generation;
        let reader = cx.entity().downgrade();
        let pinned = path
            .as_ref()
            .is_some_and(|path| self.sidebar.pinned.contains(path));
        let show_hidden = self.sidebar.show_hidden;
        let actions = okilum_shell_kit::reader_tree_header_toolbar_ui::tree_header_actions(
            SidebarAction::available().iter().map(|&action| {
                let tooltip = if action == SidebarAction::ShowHidden {
                    reader_shortcuts::hint(
                        if show_hidden {
                            "Hide hidden files"
                        } else {
                            "Show hidden files"
                        },
                        reader_sidebar_view::sidebar_action_box(action).as_ref(),
                        cx,
                    )
                } else {
                    reader_sidebar_view::sidebar_action_tooltip(action, cx)
                };
                let reader = reader.clone();
                okilum_shell_kit::reader_tree_header_toolbar_ui::TreeHeaderAction {
                    id: action.id(),
                    icon: action.icon(show_hidden),
                    tooltip,
                    selected: action == SidebarAction::ShowHidden && show_hidden,
                    on_click: Rc::new(move |_, window, cx| {
                        let _ = reader.update(cx, |this, cx| {
                            reader_sidebar_view::run_sidebar_action(action, this, window, cx)
                        });
                    }),
                }
            }),
            cx,
        );
        let open_reader = reader.clone();
        let open_root = root.clone();
        let reveal_reader = reader.clone();
        let reveal_root = root.clone();
        let pin_reader = reader.clone();
        let pin_root = root.clone();
        okilum_shell_kit::reader_tree_breadcrumbs::render_tree_header(
            okilum_shell_kit::reader_tree_breadcrumbs::TreeHeaderProps {
                index_path: path,
                vault_root: root.clone(),
                pinned,
                reveal_label: crate::platform::labels::Os::CURRENT.reveal(),
                on_open_index: Rc::new(move |path, window, cx| {
                    let _ = open_reader.update(cx, |this, cx| {
                        if this.vault_root == open_root && this.watcher_generation == generation {
                            this.select_panel_note(
                                reader_layout::Panel::Notes,
                                path,
                                None,
                                window,
                                cx,
                            );
                        }
                    });
                }),
                on_reveal_index: Rc::new(move |path, window, cx| {
                    let _ = reveal_reader.update(cx, |this, cx| {
                        if this.vault_root == reveal_root && this.watcher_generation == generation {
                            reader_files::run(
                                reader_files::FileAction::Reveal,
                                &reveal_root,
                                path,
                                window,
                                cx,
                            );
                        }
                    });
                }),
                on_toggle_pin: Rc::new(move |path, cx| {
                    let _ = pin_reader.update(cx, |this, cx| {
                        if this.vault_root == pin_root && this.watcher_generation == generation {
                            this.toggle_pin(path, cx);
                        }
                    });
                }),
                rules_badge: self.tree.rules_of(self.tree.scope()).map(|path| {
                    reader_tree_rules::badge(path, reader.clone(), root, generation)
                        .into_any_element()
                }),
                actions: actions.into_any_element(),
            },
        )
    }

    fn scroll_to_tree_ancestor(&mut self, path: &str, cx: &mut Context<Self>) {
        let index = self
            .sidebar_items_named("")
            .iter()
            .position(|item| matches!(item, SideItem::Tree(row) if row.path == path));
        if let Some(index) = index {
            // Leave one real row above it, so the overlay cannot cover the target.
            self.tree_scroll
                .scroll_to_item_strict(index.saturating_sub(1), ScrollStrategy::Top);
            cx.notify();
        }
    }

    pub(crate) fn render_tree_breadcrumbs(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let measured = f32::from(self.tree_scroll.0.borrow().base_handle.bounds().size.width);
        let width = if measured > 0. {
            measured
        } else {
            self.panel_widths.notes - 16.
        };
        let root = self.vault_root.clone();
        let generation = self.watcher_generation;
        let reader = cx.entity().downgrade();
        okilum_shell_kit::reader_tree_breadcrumbs::render_tree_breadcrumbs(
            &self.tree_sticky,
            &self.tree_earlier_roots,
            width,
            Rc::new(move |path, cx| {
                let _ = reader.update(cx, |this, cx| {
                    if this.vault_root == root && this.watcher_generation == generation {
                        this.scroll_to_tree_ancestor(&path, cx);
                    }
                });
            }),
            window,
            cx,
        )
    }
}

#[cfg(test)]
mod compact_tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn narrow_breadcrumbs_keep_both_ends_and_every_middle_destination() {
        let (visible, hidden) = compact(&[60., 60., 60., 60., 60.], 220.);
        assert_eq!(visible, [0, 4]);
        assert_eq!(hidden, [1, 2, 3]);
        let (visible, hidden) = compact(&[60.; 5], 500.);
        assert_eq!(visible, [0, 1, 2, 3, 4]);
        assert!(hidden.is_empty());
    }
}
