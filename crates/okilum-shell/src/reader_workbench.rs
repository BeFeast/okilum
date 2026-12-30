//! Now/Tree navigation and publication over accepted source snapshots (#1927).
use super::*;
use crate::reader_sidebar_view::run_sidebar_action;
use okilum_core::workbench::Index;
use okilum_shell_text::now_workbench_ui::{self as ui, clock};
pub(super) use okilum_shell_text::now_workbench_ui::{from_snapshot, shown_time, update_index};
use reader_sidebar::LeftMode;
mod early;
/// Entry points for the Now workbench integration harness (epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

impl Reader {
    /// T3 activity of the discovered projects, keyed by vault-relative path.
    /// Empty while T3 is unreadable: Now then orders by folder activity.
    pub(super) fn now_t3_activity(&self) -> std::collections::BTreeMap<String, u64> {
        self.project_navigation
            .activity
            .iter()
            .filter_map(|(folder, at)| {
                let path = folder.strip_prefix(&self.vault_root).ok()?;
                Some((path.to_string_lossy().replace('\\', "/"), *at))
            })
            .collect()
    }

    /// Rank of a project folder in Now: projects in progress by their latest
    /// activity first, then folders Now does not track, then Other.
    pub(super) fn now_rank(&self) -> impl Fn(&Path) -> (u8, std::cmp::Reverse<u64>) {
        let mut ranks = std::collections::BTreeMap::new();
        if let Some(index) = &self.workbench_ready {
            let order = index.view.ordered(&self.now_t3_activity());
            for (tier, rows) in [(0, &order.active), (0, &order.older), (2, &order.other)] {
                for row in rows {
                    ranks.insert(
                        row.unit.path.clone(),
                        (tier, std::cmp::Reverse(row.modified)),
                    );
                }
            }
        }
        let root = self.vault_root.clone();
        move |folder: &Path| {
            folder
                .strip_prefix(&root)
                .ok()
                .and_then(|path| ranks.get(&path.to_string_lossy().replace('\\', "/")))
                .copied()
                .unwrap_or((1, std::cmp::Reverse(0)))
        }
    }

    pub(super) fn refresh_workbench_clock(&mut self, cx: &mut Context<Self>) {
        let minute = reader_sidebar::now() / 60;
        if !self.showing_now_feed()
            || !self.workbench_current
            || minute == self.workbench_clock_minute
        {
            return;
        }
        self.workbench_clock_minute = minute;
        let original = self.workbench.clone();
        let root = self.vault_root.clone();
        let generation = self.watcher_generation;
        let index = original.clone();
        let task = cx.background_executor().spawn(async move {
            let mut index = (*index).clone();
            let (now, midnight, yesterday) = clock();
            index.refresh(now, midnight, yesterday);
            Arc::new(index)
        });
        cx.spawn(async move |this, cx| {
            let next = task.await;
            let retired = next.clone();
            let _ = this.update(cx, |this, cx| {
                if this.vault_root == root
                    && this.watcher_generation == generation
                    && Arc::ptr_eq(&this.workbench, &original)
                {
                    this.publish_workbench(next, cx);
                }
            });
            cx.background_executor()
                .spawn(async move { drop((original, retired)) })
                .detach();
        })
        .detach();
    }

    pub(super) fn publish_workbench(&mut self, index: Arc<Index>, cx: &mut Context<Self>) {
        self.workbench = index.clone();
        self.workbench_clock_minute = index.view.built_at / 60;
        self.workbench_pending = self.workbench_pending.wrapping_add(1);
        let pending = self.workbench_pending;
        let root = self.vault_root.clone();
        let generation = self.watcher_generation;
        let prepared = index.clone();
        let labels = cx
            .background_executor()
            .spawn(async move { ui::labels(&prepared) });
        // Batches of later changes settle first. Nothing current is shown yet
        // after a load, so its rows do not wait (#4107).
        let settle = self.workbench_current;
        cx.spawn(async move |this, cx| {
            if settle {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
            }
            let labels = labels.await;
            #[cfg(any(test, feature = "reader-test-support"))]
            let _work = reader_editor::work::scope();
            // A superseded or orphaned completion still owns a whole index.
            // Keep it outside the UI update until acceptance is established.
            let mut publication = Some((index, labels));
            let mut publish = |cx: &mut gpui::AsyncApp| {
                this.update(cx, |this, cx| {
                    // Measure this completion's own work. The test-support
                    // flush after the update redraws dirty windows; that frame
                    // belongs to whoever measures rendering, not to this
                    // publication (it inflated #2405's autosave accounting).
                    #[cfg(any(test, feature = "reader-test-support"))]
                    let _work = reader_editor::work::scope();
                    if this.vault_root == root
                        && this.watcher_generation == generation
                        && this.workbench_pending == pending
                    {
                        let initialized_now = this.sidebar.initialize_now();
                        if initialized_now {
                            this.save_sidebar(cx);
                        }
                        let (index, labels) = publication.take().unwrap();
                        this.keep_now_place(&index);
                        this.workbench_current = true;
                        // This is the delayed owner of the previous published
                        // index; releasing it also walks vault-sized metadata.
                        let retired = (
                            this.workbench_ready.replace(index),
                            std::mem::replace(&mut this.workbench_times, labels),
                        );
                        cx.background_executor()
                            .spawn(async move { drop(retired) })
                            .detach();
                        if initialized_now || this.showing_now_feed() {
                            this.refresh_now_feed(cx);
                            cx.notify();
                        }
                    }
                })
            };
            #[cfg(any(test, feature = "reader-test-support"))]
            let _ = reader_editor::work::unscoped(|| publish(cx));
            #[cfg(not(any(test, feature = "reader-test-support")))]
            let _ = publish(cx);
            cx.background_executor()
                .spawn(async move { drop(publication) })
                .detach();
        })
        .detach();
    }

    fn workbench_time(&self, seconds: u64) -> String {
        self.workbench_times
            .get(&seconds)
            .cloned()
            .unwrap_or_else(|| "—".into())
    }

    pub(super) fn set_left_mode(
        &mut self,
        mode: LeftMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_file || self.project_navigation.active.is_some() {
            return;
        }
        if mode == LeftMode::Now {
            self.set_now_enabled(true, window, cx);
        } else {
            self.sidebar.select_left_mode(mode);
            self.ui_state.now_page = false;
            if self.now_feed_focus.contains_focused(window, cx) {
                self.focus_document(window, cx);
            }
            self.save_sidebar(cx);
            cx.notify();
        }
    }

    pub(super) fn set_now_enabled(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_file || !self.save_source(cx) {
            return;
        }
        self.cancel_workspace_restore();
        self.sidebar.set_now_enabled(enabled);
        self.ui_state.now_page = enabled;
        self.save_sidebar(cx);
        if enabled {
            self.project_navigation.section = reader_project_navigation::Section::Reader;
            self.now_feed_focus.focus(window, cx);
            self.refresh_waiting(window, cx);
            self.refresh_now_feed(cx);
        } else {
            self.waiting.cancel();
        }
        cx.notify();
    }

    pub(super) fn toggle_left_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if self.showing_now_feed() {
            LeftMode::Tree
        } else {
            LeftMode::Now
        };
        self.set_left_mode(mode, window, cx);
    }

    pub(super) fn render_left_modes(&self, cx: &mut Context<Self>) -> AnyElement {
        let reader = cx.entity().downgrade();
        let now_reader = reader.clone();
        let tree_reader = reader;
        okilum_shell_viewers::now_left_modes_ui::left_mode_segmented(
            self.showing_now_feed(),
            reader_shortcuts::hint("Now / Tree", &ToggleLeftMode, cx),
            std::rc::Rc::new(move |window, cx| {
                let _ =
                    now_reader.update(cx, |this, cx| this.set_left_mode(LeftMode::Now, window, cx));
            }),
            std::rc::Rc::new(move |window, cx| {
                let _ = tree_reader.update(cx, |this, cx| {
                    this.set_left_mode(LeftMode::Tree, window, cx)
                });
            }),
            cx,
        )
    }

    pub(super) fn render_now_offer(&self, cx: &mut Context<Self>) -> AnyElement {
        let enable = cx.entity().downgrade();
        let dismiss = cx.entity().downgrade();
        ui::render_now_offer(
            std::rc::Rc::new(move |window, cx| {
                let _ = enable.update(cx, |this, cx| this.set_now_enabled(true, window, cx));
            }),
            std::rc::Rc::new(move |cx| {
                let _ = dismiss.update(cx, |this, cx| {
                    this.sidebar.now_offer_answered = true;
                    this.save_sidebar(cx);
                    cx.notify();
                });
            }),
        )
    }

    pub(super) fn toggle_now_section(&mut self, key: &str, expanded: bool, cx: &mut Context<Self>) {
        let store = if expanded {
            &mut self.sidebar.now_expanded
        } else {
            &mut self.sidebar.now_collapsed
        };
        if !store.remove(key) {
            store.insert(key.to_owned());
        }
        let choice = if expanded {
            reader_sidebar::recovery::Choice::NowExpanded
        } else {
            reader_sidebar::recovery::Choice::NowCollapsed
        };
        self.sidebar.chose(choice, key);
        self.save_sidebar(cx);
        cx.notify();
    }

    pub(super) fn now_heading(
        &self,
        key: String,
        title: String,
        count: usize,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let reader = cx.entity().downgrade();
        let open = if expanded {
            self.sidebar.now_expanded.contains(&key)
        } else {
            !self.sidebar.now_collapsed.contains(&key)
        };
        Self::now_heading_row(&key, title, count, open, cx)
            .on_click(move |_, _, cx| {
                let _ = reader.update(cx, |this, cx| this.toggle_now_section(&key, expanded, cx));
            })
            .into_any_element()
    }

    pub(super) fn now_heading_row(
        key: &str,
        title: String,
        count: usize,
        open: bool,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        ui::now_heading_row(key, title, count, open, cx)
    }

    pub(super) fn now_tree_footer(
        &self,
        label: impl Into<SharedString>,
        cx: &Context<Self>,
    ) -> AnyElement {
        okilum_shell_kit::now_feed_widgets::tree_footer(
            label,
            cx.listener(|this, _, window, cx| this.set_left_mode(LeftMode::Tree, window, cx)),
            cx,
        )
    }

    pub(super) fn now_toolbar(
        &self,
        label: String,
        live: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let reader = cx.entity().downgrade();
        let rescan_reader = reader.clone();
        let new_note_reader = reader.clone();
        let daily_reader = reader.clone();
        let reveal_reader = reader.clone();
        let collapse_reader = reader.clone();
        let settings_reader = reader;
        ui::now_toolbar(
            ui::NowToolbarProps {
                label,
                live,
                ideas_button: self.now_ideas_button(cx).into_any_element(),
                on_rescan: std::rc::Rc::new(move |window, cx| {
                    let _ = rescan_reader.update(cx, |this, cx| {
                        this.refresh_inventory_with_read(
                            okilum_core::Changes::default(),
                            true,
                            window,
                            cx,
                        );
                        this.refresh_waiting(window, cx);
                        this.refresh_now_feed(cx);
                    });
                }),
                on_new_note: std::rc::Rc::new(move |window, cx| {
                    let _ = new_note_reader.update(cx, |this, cx| {
                        run_sidebar_action(SidebarAction::NewNote, this, window, cx)
                    });
                }),
                on_daily_note: std::rc::Rc::new(move |window, cx| {
                    let _ = daily_reader.update(cx, |this, cx| {
                        run_sidebar_action(SidebarAction::DailyNote, this, window, cx)
                    });
                }),
                on_reveal: std::rc::Rc::new(move |window, cx| {
                    let _ = reveal_reader.update(cx, |this, cx| {
                        let path = this.pane.current_rel.clone();
                        this.reveal_in_tree(&path, window, cx);
                    });
                }),
                on_collapse: std::rc::Rc::new(move |cx| {
                    let _ = collapse_reader.update(cx, |this, cx| {
                        let keys: &[&str] = if this.now_feed_ready() {
                            &[
                                "feed-urgent",
                                "feed-answer",
                                "feed-hands",
                                "feed-available",
                                "feed-waiting",
                            ]
                        } else {
                            &["waiting", "active", "changes", "pins"]
                        };
                        this.sidebar
                            .now_collapsed
                            .extend(keys.iter().map(|key| (*key).to_owned()));
                        this.save_sidebar(cx);
                        cx.notify();
                    });
                }),
                on_vault_settings: std::rc::Rc::new(move |cx| {
                    reader_settings::show_vault(Some(settings_reader.clone()), cx);
                }),
            },
            cx,
        )
    }

    pub(super) fn render_workbench(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = brand::palette(cx);
        if let Some(ideas) = self.render_now_ideas(cx) {
            return ideas;
        }
        if self.now_feed_ready() {
            return self.render_now_feed(window, cx);
        }
        let Some(index) = self.workbench_ready.clone() else {
            let (selector, text) = if self.now_refresh() == ui::Refresh::Failed {
                (
                    "now-unavailable",
                    "Now is not available: the vault could not be read",
                )
            } else {
                ("now-preparing", "Preparing Now…")
            };
            return div()
                .debug_selector(|| selector.into())
                .p_2()
                .text_color(tokens.text_muted)
                .child(text)
                .into_any_element();
        };
        self.trace_now_rows(&index, window, cx);
        if index.view.layout_unavailable {
            return div()
                .p_2()
                .text_color(tokens.text_muted)
                .child("Vault layout is unavailable")
                .into_any_element();
        }
        let network = self.loading.as_ref().is_some_and(|load| load.network);
        let refresh = self.now_refresh();
        let state = match refresh {
            ui::Refresh::Current if network => "NFS",
            ui::Refresh::Current => "live",
            ui::Refresh::Updating => "Updating…",
            ui::Refresh::Failed => "Not updated",
        };
        let fresh = if index.observed_at == 0 {
            state.to_owned()
        } else {
            format!(
                "{state} · snapshot {}",
                self.workbench_time(index.observed_at)
            )
        };
        let live = refresh == ui::Refresh::Current && !network;
        let freshness = self.now_toolbar(fresh, live, cx);
        let warning = self.render_now_feed_warning(cx);
        let waiting = self.render_now_waiting(cx);
        let t3_activity = self.now_t3_activity();
        let pinned_rows: Vec<(String, String, bool)> = self
            .sidebar
            .pinned
            .iter()
            .filter(|path| !self.pin_missing(path))
            .map(|path| {
                (
                    path.clone(),
                    self.vault.note_title(path),
                    self.tree.is_directory(path),
                )
            })
            .collect();
        let file_count = self
            .vault
            .entries
            .iter()
            .filter(|entry| entry.kind != okilum_core::vault::EntryKind::Directory)
            .count();
        let footer = self.now_tree_footer(format!("Tree · {file_count} files"), cx);
        let root = self.vault_root.clone();
        let generation = self.watcher_generation;
        let toggle_reader = cx.entity().downgrade();
        let open_reader = cx.entity().downgrade();
        let open_root = root.clone();
        let activate_reader = cx.entity().downgrade();
        let activate_root = root.clone();
        let hover_root = root;
        let recent = self.sidebar.recent.clone();
        ui::render_workbench_body(
            ui::WorkbenchBodyProps {
                index: &index,
                refresh,
                t3_activity: &t3_activity,
                current_rel: &self.pane.current_rel,
                now_expanded: &self.sidebar.now_expanded,
                now_collapsed: &self.sidebar.now_collapsed,
                pinned_rows,
                scroll: &self.workbench_scroll,
                freshness,
                warning,
                waiting,
                footer,
                format_time: &|seconds| self.workbench_time(seconds),
                is_directory: &|path| self.tree.is_directory(path),
                on_toggle_section: std::rc::Rc::new(move |key, expanded, cx| {
                    let _ = toggle_reader
                        .update(cx, |this, cx| this.toggle_now_section(&key, expanded, cx));
                }),
                on_open_project: std::rc::Rc::new(move |open, window, cx| {
                    let _ = open_reader.update(cx, |this, cx| {
                        if this.vault_root == open_root && this.watcher_generation == generation {
                            this.open_note(&open, None, window, cx);
                        }
                    });
                }),
                on_activate_note: std::rc::Rc::new(move |path, window, cx| {
                    let _ = activate_reader.update(cx, |this, cx| {
                        if this.vault_root != activate_root || this.watcher_generation != generation
                        {
                            return;
                        }
                        if this.vault.entries.iter().any(|entry| {
                            entry.path == path
                                && entry.kind == okilum_core::vault::EntryKind::Directory
                        }) {
                            this.reveal_in_tree(&path, window, cx);
                        } else {
                            this.open_note(&path, None, window, cx);
                        }
                    });
                }),
                decorate: std::rc::Rc::new(move |row, path, title, is_folder| {
                    let mut preview =
                        okilum_shell_kit::recent_hover::file_entry(path, title.to_owned(), &recent);
                    preview.folder = is_folder;
                    reader_recent::list_hover(row, &hover_root, preview).into_any_element()
                }),
            },
            cx,
        )
    }
}
