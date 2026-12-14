//! One scroll-context row; document navigation never supplies its ancestry.
use super::*;
#[cfg(test)]
use okilum_shell_kit::reader_tree_breadcrumbs::compact;
#[allow(unused_imports)]
pub(crate) use okilum_shell_kit::reader_tree_breadcrumbs::HEIGHT;
pub(crate) use reader_tree::Ancestors;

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
        let mut actions = h_flex().flex_none().gap_0p5();
        for &action in SidebarAction::available() {
            let tooltip = if action == SidebarAction::ShowHidden {
                reader_shortcuts::hint(
                    if self.sidebar.show_hidden {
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
            actions = actions.child(
                reader_icon_button(
                    action.id(),
                    action.icon(self.sidebar.show_hidden),
                    tooltip,
                    cx,
                )
                .selected(action == SidebarAction::ShowHidden && self.sidebar.show_hidden)
                .debug_selector(move || action.id().into())
                .on_click({
                    let reader = reader.clone();
                    move |_, window, cx| {
                        let _ = reader.update(cx, |this, cx| {
                            reader_sidebar_view::run_sidebar_action(action, this, window, cx)
                        });
                    }
                }),
            );
        }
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
mod tests {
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

    fn fixture(
        cx: &mut TestAppContext,
    ) -> (Entity<Reader>, &mut VisualTestContext, tempfile::TempDir) {
        fixture_with_branch(cx, "Area/LongDeepDirectory/Leaf", &[])
    }

    fn fixture_with_branch<'a>(
        cx: &'a mut TestAppContext,
        branch: &str,
        roots: &[&str],
    ) -> (Entity<Reader>, &'a mut VisualTestContext, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        std::fs::create_dir_all(vault.join(branch)).unwrap();
        for folder in roots {
            std::fs::create_dir_all(vault.join(folder)).unwrap();
        }
        std::fs::write(vault.join("@Index.md"), "# Vault Index — Bird View\n").unwrap();
        std::fs::write(vault.join("Other.md"), "# Another document\n").unwrap();
        std::fs::write(vault.join("@hidden.md"), "# Hidden fixture\n").unwrap();
        for index in 0..50 {
            std::fs::write(
                vault.join(format!("{branch}/Note {index:02}.md")),
                "# Note\n",
            )
            .unwrap();
        }
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            reader_ui_state::install(&temp.path().join("state"), cx);
            cx.set_global(reader_history::TestSessionDirectory(
                temp.path().join("history"),
            ));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some("Other.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        panel_settings_override: Some(temp.path().join("panels.json")),
                        session_directory: Some(temp.path().join("session")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        visual.run_until_parked();
        visual.simulate_resize(size(px(1400.), px(600.)));
        let reader = reader.unwrap();
        reader.update(visual, |view, cx| {
            view.panels.open(reader_layout::Panel::Notes);
            view.panel_widths.notes = 225.;
            view.tree
                .set_subtree(branch.split('/').next().unwrap(), true);
            view.tree.cursor = None;
            cx.notify();
        });
        visual.run_until_parked();
        (reader, visual, temp)
    }

    /// #3182: the header's Today's note button creates today's note in the
    /// daily folder from the daily template and opens it for editing; the
    /// next press opens it again and only appends a `## HH:MM` entry.
    #[cfg(unix)]
    #[gpui::test]
    fn issue3182_todays_note_button_creates_then_reopens(cx: &mut TestAppContext) {
        let (reader, visual, temp) = fixture(cx);
        let vault = temp.path().join("vault");
        std::fs::create_dir_all(vault.join("Templates")).unwrap();
        std::fs::write(vault.join("Templates/Day.md"), "# {{title}}\n\n## Plan\n").unwrap();
        let settings = okilum_core::daily_notes::Settings {
            folder: "Daily".into(),
            format: "YYYY/YYYY-MM-DD".into(),
            template: "Templates/Day.md".into(),
            entry: String::new(),
        };
        reader.read_with(visual, |view, _| {
            let state = view.session_directory.clone().unwrap();
            reader_daily_notes::save(&state, &view.vault_root, &settings).unwrap();
        });
        let now = reader_daily_notes::now();
        let rel = okilum_core::vault::note_path(&settings.relative_path(now).unwrap());
        let title = settings.name(now).unwrap();
        let title = title.rsplit('/').next().unwrap();
        let source = format!("# {title}\n\n## Plan\n");
        assert!(!vault.join(&rel).exists());
        let button = visual
            .debug_bounds("sidebar-daily-note")
            .expect("Today's note button in the Tree header");
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(std::fs::read_to_string(vault.join(&rel)).unwrap(), source);
        reader.read_with(visual, |view, _| {
            assert_eq!(view.pane.current_rel, rel);
            assert!(
                view.pane.editing.is_some(),
                "today's note opens for writing"
            );
        });
        reader.update_in(visual, |view, window, cx| {
            view.open_note("Other.md", None, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(view.pane.current_rel, "Other.md")
        });
        let button = visual.debug_bounds("sidebar-daily-note").unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| assert_eq!(view.pane.current_rel, rel));
        // The second press adds a `## HH:MM` entry; the template is not
        // applied again.
        let text = std::fs::read_to_string(vault.join(&rel)).unwrap();
        let entry = text
            .strip_prefix(&format!("{source}\n## "))
            .unwrap_or_else(|| panic!("an entry after the note: {text:?}"));
        assert!(
            entry.len() == 6 && entry.ends_with('\n') && entry.as_bytes()[2] == b':',
            "{entry:?}"
        );
        assert_eq!(
            std::fs::read_dir(vault.join("Daily").join(now.year().to_string()))
                .unwrap()
                .count(),
            1,
            "one note per day"
        );
    }

    /// #3182 review: from another app section (here Logs, as from the More
    /// menu) a newly created daily note comes on screen on the first press.
    /// #3598: Logs is an optional module, independent of Agents. Turning it
    /// off while the Logs section is on screen returns the window to the
    /// Reader, and the section stays closed while Logs is off.
    #[cfg(unix)]
    #[gpui::test]
    fn issue3598_turning_logs_off_leaves_the_logs_section(cx: &mut TestAppContext) {
        let (reader, visual, _temp) = fixture(cx);
        // Logs does not depend on Agents: its section opens with Agents off.
        visual.update(|_, cx| {
            reader_features::set_enabled(reader_features::Feature::Agents, false, cx)
        });
        visual.run_until_parked();
        reader.update_in(visual, |view, window, cx| {
            view.show_app_section(reader_project_navigation::Section::Logs, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert!(
                view.project_navigation.section == reader_project_navigation::Section::Logs,
                "control: the Logs section is on screen while Logs is on"
            )
        });
        visual.update(|_, cx| {
            reader_features::set_enabled(reader_features::Feature::Logs, false, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert!(
                view.project_navigation.section == reader_project_navigation::Section::Reader,
                "turning Logs off returns to the Reader"
            )
        });
        reader.update_in(visual, |view, window, cx| {
            view.show_app_section(reader_project_navigation::Section::Logs, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert!(
                view.project_navigation.section == reader_project_navigation::Section::Reader,
                "with Logs off its section does not open"
            )
        });
    }

    #[cfg(unix)]
    #[gpui::test]
    fn issue3182_todays_note_from_logs_section_shows_the_new_note(cx: &mut TestAppContext) {
        let (reader, visual, temp) = fixture(cx);
        let vault = temp.path().join("vault");
        let settings = okilum_core::daily_notes::Settings::default();
        reader.read_with(visual, |view, _| {
            let state = view.session_directory.clone().unwrap();
            reader_daily_notes::save(&state, &view.vault_root, &settings).unwrap();
        });
        let rel = okilum_core::vault::note_path(
            &settings.relative_path(reader_daily_notes::now()).unwrap(),
        );
        assert!(rel.starts_with("Daily/"), "never the vault root: {rel}");
        assert!(!vault.join(&rel).exists());
        reader.update_in(visual, |view, window, cx| {
            view.show_app_section(reader_project_navigation::Section::Logs, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert!(
                view.project_navigation.section == reader_project_navigation::Section::Logs,
                "control: the Logs section is on screen"
            )
        });
        assert!(
            visual.debug_bounds("reader-source").is_none(),
            "control: no note toolbar while Logs is shown"
        );
        reader.update_in(visual, |view, window, cx| view.open_daily_note(window, cx));
        visual.run_until_parked();
        assert!(vault.join(&rel).is_file(), "today's note was created");
        reader.read_with(visual, |view, _| {
            assert!(view.project_navigation.section == reader_project_navigation::Section::Reader);
            assert_eq!(view.pane.current_rel, rel);
            assert!(view.pane.editing.is_some());
        });
        assert!(
            visual.debug_bounds("reader-source").is_some(),
            "the new note's editor is drawn, not the Logs section"
        );
    }

    #[gpui::test]
    fn issue1587_folder_rules_badge_opens_hidden_rules_without_toggling_folder(
        cx: &mut TestAppContext,
    ) {
        let (reader, visual, temp) = fixture_with_branch(cx, "Project", &["Other"]);
        let vault = temp.path().join("vault");
        for (path, source) in [
            ("AGENTS.md", "# Root agent rules\n"),
            ("Project/AGENTS.md", "# Project agent rules\n"),
            ("Project/CLAUDE.md", "\u{feff} @./AGENTS.md\r\n"),
            ("Project/GEMINI.md", "# Real provider rules\n"),
        ] {
            std::fs::write(vault.join(path), source).unwrap();
        }
        for folder in [".claude", ".agents", ".codex"] {
            std::fs::create_dir(vault.join(format!("Project/{folder}"))).unwrap();
            std::fs::write(
                vault.join(format!("Project/{folder}/config.md")),
                "# Config\n",
            )
            .unwrap();
        }
        reader.update(visual, |view, cx| {
            view.vault = Arc::new(Vault::scan(&vault).unwrap());
            view.sync_tree();
            view.tree.set_expanded("Project", false);
            view.tree.cursor = Some("Other".into());
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("tree-agent-rules-AGENTS.md").is_some(),
            "root rules are accessible from the header"
        );
        assert!(visual
            .debug_bounds("tree-agent-rules-Other/AGENTS.md")
            .is_none());
        reader.read_with(visual, |view, _| {
            assert!(!view
                .tree
                .rows
                .iter()
                .any(|r| r.path.ends_with("/AGENTS.md")));
            assert_eq!(
                view.tree.rules_of("Project").as_deref(),
                Some("Project/AGENTS.md")
            );
        });
        let badge = visual
            .debug_bounds("tree-agent-rules-Project/AGENTS.md")
            .expect("collapsed folder has its badge");
        let row = visual.debug_bounds("tree-row-Project").unwrap();
        assert!(badge.left() >= row.left() && badge.right() <= row.right());
        visual.simulate_click(badge.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(
                view.pane.current_rel, "Project/AGENTS.md",
                "real click opens the hidden file"
            );
            assert!(
                !view.tree.expanded_paths().contains("Project"),
                "badge click must not expand the folder"
            );
            assert_ne!(
                view.tree.cursor.as_deref(),
                Some("Project"),
                "folder selection must not receive the click"
            );
        });
        let root = visual.debug_bounds("tree-agent-rules-AGENTS.md").unwrap();
        visual.simulate_click(root.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(view.pane.current_rel, "AGENTS.md")
        });
        reader.update(visual, |view, cx| {
            view.tree.set_subtree("Project", true);
            cx.notify();
        });
        visual.run_until_parked();
        reader.update(visual, |view, cx| {
            view.tree.set_show_hidden(true);
            view.sidebar.show_hidden = true;
            view.refresh_tree_rules(cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert!(
                view.tree
                    .rows
                    .iter()
                    .find(|r| r.path == "Project/CLAUDE.md")
                    .unwrap()
                    .agent_shim
            )
        });
        std::fs::write(vault.join("Project/CLAUDE.md"), "# Own rules\n").unwrap();
        reader.update(visual, |view, cx| {
            // Source-only changes can reuse the same inventory Arc.
            view.source_publication_epoch += 1;
            view.refresh_tree_rules(cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert!(
                !view
                    .tree
                    .rows
                    .iter()
                    .find(|r| r.path == "Project/CLAUDE.md")
                    .unwrap()
                    .agent_shim
            )
        });
        reader.update(visual, |view, cx| {
            view.tree.set_show_hidden(false);
            view.sidebar.show_hidden = false;
            cx.notify();
        });
        visual.run_until_parked();
        for enabled in [true, false] {
            let toggle = visual.debug_bounds("sidebar-show-hidden").unwrap();
            visual.simulate_click(toggle.center(), Modifiers::default());
            visual.run_until_parked();
            reader.read_with(visual, |view, _| {
                assert_eq!(view.tree.show_hidden(), enabled);
                for path in [
                    "Project/AGENTS.md",
                    "Project/CLAUDE.md",
                    "Project/GEMINI.md",
                    "Project/.claude",
                    "Project/.agents",
                    "Project/.codex",
                ] {
                    assert_eq!(
                        view.tree.rows.iter().any(|r| r.path == path),
                        enabled,
                        "{path}"
                    );
                }
            });
            assert!(
                visual
                    .debug_bounds("tree-agent-rules-Project/AGENTS.md")
                    .is_some(),
                "badge survives either visibility state"
            );
        }
    }

    #[gpui::test]
    fn index_header_uses_actual_file_and_permanent_creation_actions(cx: &mut TestAppContext) {
        let (reader, visual, temp) = fixture(cx);
        for selector in [
            "tree-vault-index",
            "sidebar-new-note",
            "sidebar-daily-note",
            "sidebar-new-folder",
            "sidebar-collapse-all",
        ] {
            assert!(
                visual.debug_bounds(selector).is_some(),
                "missing permanent {selector}"
            );
        }
        let index = visual.debug_bounds("tree-vault-index").unwrap();
        visual.simulate_click(index.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(view.selected_file(), "@Index.md")
        });
        assert_eq!(
            std::fs::read_to_string(temp.path().join("vault/@Index.md")).unwrap(),
            "# Vault Index — Bird View\n"
        );
        reader.update(visual, |view, cx| {
            view.tree.cursor = Some("Area/LongDeepDirectory/Leaf".into());
            cx.notify();
        });
        visual.run_until_parked();
        let note = visual.debug_bounds("sidebar-new-note").unwrap();
        visual.simulate_click(note.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(
                view.creation.as_ref().unwrap().folder,
                "Area/LongDeepDirectory/Leaf"
            )
        });
        reader.update_in(visual, |view, window, cx| {
            view.cancel_creation(window, cx);
            // #1512: a selected file creates beside itself, just like keyboard creation.
            view.tree.cursor = Some("Area/LongDeepDirectory/Leaf/Note 00.md".into());
        });
        visual.run_until_parked();
        let folder = visual.debug_bounds("sidebar-new-folder").unwrap();
        visual.simulate_click(folder.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(
                view.creation.as_ref().unwrap().folder,
                "Area/LongDeepDirectory/Leaf"
            )
        });
        reader.update_in(visual, |view, window, cx| {
            view.cancel_creation(window, cx);
            view.tree.cursor = None;
        });
        visual.run_until_parked();
        let folder = visual.debug_bounds("sidebar-new-folder").unwrap();
        visual.simulate_click(folder.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(
                view.creation.as_ref().unwrap().folder,
                "",
                "no selection creates at root"
            );
        });
    }

    #[gpui::test]
    fn index_alignment_and_hidden_toggle_keep_the_same_header_row(cx: &mut TestAppContext) {
        let (reader, visual, temp) = fixture(cx);
        reader.update(visual, |view, _| {
            view.sidebar_path = Some(temp.path().join("sidebar-toggle.json"));
        });
        for width in [225., 400.] {
            reader.update(visual, |view, cx| {
                view.panel_widths.notes = width;
                cx.notify();
            });
            visual.run_until_parked();
            let header = visual.debug_bounds("tree-index-header").unwrap();
            let viewport = visual.debug_bounds("sidebar-tree-body").unwrap();
            let icon = visual.debug_bounds("tree-vault-index-icon").unwrap();
            let glyph = visual.debug_bounds("tree-vault-index-glyph").unwrap();
            let label = visual.debug_bounds("tree-vault-index-label").unwrap();
            assert_eq!(
                glyph.center().y,
                label.center().y,
                "actual SVG and text line box share a center"
            );
            assert_eq!(
                glyph.center().y,
                header.center().y,
                "compact content is centered in the permanent header row"
            );
            assert!(glyph.top() >= icon.top() && glyph.bottom() <= icon.bottom());
            assert!(label.top() >= header.top() && label.bottom() <= header.bottom());
            assert_eq!(
                icon.left(),
                viewport.left() + px(4.),
                "Contents icon follows the tree inset, never the remainder center"
            );
            assert_eq!(label.left(), icon.right() + px(4.));
            for selector in [
                "sidebar-new-note",
                "sidebar-daily-note",
                "sidebar-new-folder",
                "sidebar-collapse-all",
                "sidebar-show-hidden",
            ] {
                let action = visual
                    .debug_bounds(selector)
                    .expect("permanent icon-only action");
                assert!(action.left() >= header.left() && action.right() <= header.right());
                assert!(action.top() >= header.top() && action.bottom() <= header.bottom());
                assert_eq!(action.center().y, header.center().y);
            }
        }
        reader.read_with(visual, |view, _| {
            assert!(!view.sidebar.show_hidden);
            assert!(!view.tree.rows.iter().any(|row| row.path == "@hidden.md"));
        });
        for enabled in [true, false] {
            let toggle = visual.debug_bounds("sidebar-show-hidden").unwrap();
            visual.simulate_click(toggle.center(), Modifiers::default());
            visual.run_until_parked();
            reader.read_with(visual, |view, _| {
                assert_eq!(view.sidebar.show_hidden, enabled);
                assert_eq!(
                    view.tree.rows.iter().any(|row| row.path == "@hidden.md"),
                    enabled
                );
                let saved = reader_sidebar::State::load(view.sidebar_path.as_ref().unwrap());
                assert_eq!(
                    saved.show_hidden, enabled,
                    "the existing per-vault setting persists"
                );
            });
        }
    }

    #[gpui::test]
    fn earlier_roots_indicator_preserves_viewport_and_folder_navigation(cx: &mut TestAppContext) {
        let (reader, visual, _temp) = fixture_with_branch(
            cx,
            "Health/Areas/Current",
            &["AI/Notes", "Business", "Dev", "Finance", "@filtered"],
        );
        let viewport = visual.debug_bounds("sidebar-tree-body").unwrap();
        assert!(visual.debug_bounds("tree-earlier-roots").is_none());
        reader.update(visual, |view, cx| {
            assert!(
                view.vault
                    .entries
                    .iter()
                    .any(|entry| entry.path == "@filtered"),
                "positive control: hidden root exists in inventory"
            );
            assert!(!view.tree.rows.iter().any(|row| row.path == "@filtered"));
            view.tree.set_subtree("AI", true);
            let first = view
                .sidebar_items_named("")
                .iter()
                .position(|item| {
                    matches!(item,
                        SideItem::Tree(row) if row.path == "Health/Areas/Current/Note 10.md"
                    )
                })
                .unwrap();
            view.tree_scroll
                .scroll_to_item_strict(first, ScrollStrategy::Top);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("tree-earlier-roots").is_some());
        assert_eq!(
            visual
                .debug_bounds("tree-scroll-breadcrumbs")
                .unwrap()
                .size
                .height,
            px(HEIGHT)
        );
        assert_eq!(visual.debug_bounds("sidebar-tree-body").unwrap(), viewport);
        let (expanded, offset) = reader.read_with(visual, |view, _| {
            assert_eq!(
                view.tree_earlier_roots
                    .iter()
                    .map(|row| row.path.as_str())
                    .collect::<Vec<_>>(),
                ["AI", "Business", "Dev", "Finance"]
            );
            assert_eq!(view.selected_file(), "Other.md");
            (
                view.tree.expanded_paths().clone(),
                view.tree_scroll.0.borrow().base_handle.offset(),
            )
        });
        reader.update(visual, |_, cx| cx.notify());
        visual.run_until_parked();
        reader.update(visual, |view, cx| {
            assert_eq!(view.tree_scroll.0.borrow().base_handle.offset(), offset);
            // This is the same path-bound navigation callback used by the menu.
            view.scroll_to_tree_ancestor("AI", cx);
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("tree-earlier-roots").is_none());
        reader.read_with(visual, |view, _| {
            assert_eq!(view.tree.expanded_paths(), &expanded);
            assert_eq!(view.selected_file(), "Other.md");
        });
    }

    #[gpui::test]
    fn one_scroll_context_row_preserves_geometry_expansion_and_document(cx: &mut TestAppContext) {
        let (reader, visual, _temp) = fixture(cx);
        assert!(visual.debug_bounds("tree-scroll-breadcrumbs").is_none());
        let header = visual.debug_bounds("tree-index-header").unwrap();
        let viewport = visual.debug_bounds("sidebar-tree-body").unwrap();
        let expanded = reader.read_with(visual, |view, _| view.tree.expanded_paths().clone());
        reader.update(visual, |view, cx| {
            let first = view.sidebar_items_named("").iter().position(|item|
                matches!(item, SideItem::Tree(row) if row.path == "Area/LongDeepDirectory/Leaf/Note 10.md")
            ).unwrap();
            view.tree_scroll.scroll_to_item_strict(first, ScrollStrategy::Top);
            cx.notify();
        });
        visual.run_until_parked();
        let strip = visual
            .debug_bounds("tree-scroll-breadcrumbs")
            .expect("scrolled context");
        assert_eq!(strip.size.height, px(HEIGHT));
        assert!(visual.debug_bounds("tree-breadcrumb-more").is_some());
        assert_eq!(header, visual.debug_bounds("tree-index-header").unwrap());
        assert_eq!(viewport, visual.debug_bounds("sidebar-tree-body").unwrap());
        let offset = reader.read_with(visual, |view, _| {
            assert_eq!(
                view.selected_file(),
                "Other.md",
                "breadcrumbs follow scrolling, not document"
            );
            assert_eq!(
                view.tree_sticky
                    .iter()
                    .map(|row| row.path.as_str())
                    .collect::<Vec<_>>(),
                [
                    "Area",
                    "Area/LongDeepDirectory",
                    "Area/LongDeepDirectory/Leaf"
                ]
            );
            view.tree_scroll.0.borrow().base_handle.offset()
        });
        reader.update(visual, |_, cx| cx.notify());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(view.tree_scroll.0.borrow().base_handle.offset(), offset)
        });
        let parent = visual
            .debug_bounds("tree-breadcrumb-Area/LongDeepDirectory/Leaf")
            .unwrap();
        visual.simulate_click(parent.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(view.tree.expanded_paths(), &expanded);
            assert_eq!(view.selected_file(), "Other.md");
        });
        let target = visual
            .debug_bounds("tree-row-Area/LongDeepDirectory/Leaf")
            .unwrap();
        assert!(
            target.top()
                >= visual
                    .debug_bounds("tree-scroll-breadcrumbs")
                    .map_or(viewport.top(), |strip| strip.bottom())
        );
        assert!(target.bottom() <= viewport.bottom());
        reader.update(visual, |view, cx| {
            view.tree_scroll
                .scroll_to_item_strict(0, ScrollStrategy::Top);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("tree-scroll-breadcrumbs").is_none());
    }
}
