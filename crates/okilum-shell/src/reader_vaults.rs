//! The Reader's toolbar menu and the normal vault opener.
use super::*;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use okilum_shell_kit::vault_switcher::{self, OpenVault, Vaults, MENU_LIMIT};
use std::rc::Rc;

gpui::actions!(vault_menu, [RevealVault, ShowVaultSettings, ShowAllVaults]);

pub(super) fn bind_keys(cx: &mut App) {
    // macOS only: ⌘⌥, and ⌘⌥U. On Linux and Windows the vault actions are
    // menu-only. Ctrl+Alt+letter is AltGr there (#2813), and GPUI reports a
    // punctuation key with Shift as the shifted symbol without Shift, so
    // Ctrl+Shift+; or Ctrl+Shift+, could never be typed. Reveal vault has no
    // default anywhere: ⌥⌘R is Reveal file on macOS (#3110).
    #[cfg(target_os = "macos")]
    {
        let context = Some(reader_actions::READER_CONTEXT);
        cx.bind_keys([
            KeyBinding::new("cmd-alt-,", ShowVaultSettings, context),
            KeyBinding::new("cmd-alt-u", ShowAllVaults, context),
        ]);
    }
    vault_switcher::bind_keys(cx);
}

fn source(reader: &Reader, cx: &App) -> (Option<PathBuf>, Option<(PathBuf, String)>) {
    let current = (!reader.single_file).then(|| {
        let root = reader.vault_root.clone();
        let name = vault_name::shown(&root, cx);
        (root, name)
    });
    (reader.session_directory.clone(), current)
}

fn opener(reader: WeakEntity<Reader>) -> OpenVault {
    Rc::new(move |root, cx| open(&reader, root, cx))
}

pub(super) fn show_all(reader: &Reader, window: &mut Window, cx: &mut Context<Reader>) {
    let (directory, current) = source(reader, cx);
    let model = Vaults::load(directory, current, vault_name::stored, vault_name::read, cx);
    vault_switcher::show(model, opener(cx.entity().downgrade()), window, cx);
}

pub(super) fn menu(
    menu: PopupMenu,
    reader: WeakEntity<Reader>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(view) = reader.upgrade() else {
        return menu;
    };
    let (directory, current) = source(view.read(cx), cx);
    let model = Vaults::load(directory, current, vault_name::stored, vault_name::read, cx);
    let observed = reader.clone();
    let observation = cx.observe_in(&model, window, move |menu, model, window, cx| {
        menu.rebuild(window, cx, |menu, window, cx| {
            populate(menu, &observed, &model, window, cx)
        });
    });
    // The loading menu has no rows to own the model yet.
    let session = model.clone();
    cx.on_release(move |_, _| drop((observation, session)))
        .detach();
    populate(menu, &reader, &model, window, cx)
}

fn heading(label: impl Into<SharedString>, icon: impl Into<Icon>) -> PopupMenuItem {
    let label = label.into();
    PopupMenuItem::element(move |_, _| {
        div()
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(label.clone())
    })
    .icon(icon)
    .disabled(true)
}

fn populate(
    menu: PopupMenu,
    reader: &WeakEntity<Reader>,
    model: &Entity<Vaults>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(view) = reader.upgrade() else {
        return menu;
    };
    let view = view.read(cx);
    let state = model.read(cx);
    let reveal = view.vault_root.clone();
    let height = (window.viewport_size().height - px(56.)).clamp(px(150.), px(650.));
    let width = (window.viewport_size().width - px(20.)).clamp(px(220.), px(410.));
    let mut menu = menu
        .min_w(width)
        .max_w(width)
        .max_h(height)
        .scrollable(true)
        .action_context(view.focus_handle.clone());
    if !view.single_file {
        let vault_label = vault_name::shown(&view.vault_root, cx);
        menu = menu.item(heading(
            format!("Recent in {vault_label}"),
            Icon::default().path(brand::READER_CLOCK_ICON),
        ));
        for entry in view.recent_vault_entries(true).into_iter().take(5) {
            let reader = reader.clone();
            let path = entry.path.clone();
            menu = menu.item(
                PopupMenuItem::element(move |_, cx| {
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(entry.label.clone()),
                        )
                        .children(entry.location.as_ref().map(|location| {
                            div()
                                .max_w(px(146.))
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(location.clone())
                        }))
                })
                .icon(IconName::FileText)
                .on_click(move |_, window, cx| {
                    let _ = reader.update(cx, |this, cx| this.open_note(&path, None, window, cx));
                }),
            );
        }
        let recent = reader.clone();
        menu = menu
            .item(
                PopupMenuItem::new("View full history…")
                    .icon(IconName::ArrowRight)
                    .on_click(move |_, window, cx| {
                        let _ = recent
                            .update(cx, |this, cx| this.open_vault_recent_gallery(window, cx));
                    }),
            )
            .separator();
    }
    menu = menu
        .item(heading("Current vault actions", IconName::Settings))
        .item(
            PopupMenuItem::new(SidebarNameItem::RevealVault.label())
                .icon(IconName::Folder)
                .action(Box::new(RevealVault))
                .on_click(move |_, window, cx| reader_files::reveal(&reveal, window, cx)),
        );
    if !view.single_file {
        let settings = reader.clone();
        menu = menu.item(
            PopupMenuItem::new(SidebarNameItem::VaultSettings.label())
                .icon(IconName::Settings)
                .action(Box::new(ShowVaultSettings))
                .on_click(move |_, _, cx| reader_settings::show_vault(Some(settings.clone()), cx)),
        );
    }
    menu = menu.separator().item(heading(
        "Switch vault",
        Icon::default().path(brand::READER_VAULT_ICON),
    ));
    if let Some(status) = state.status() {
        menu = menu.label(status.to_owned());
    }
    let open = opener(reader.clone());
    for (index, row) in state.rows.iter().take(MENU_LIMIT).enumerate() {
        menu = menu.item(row.menu_item(index, model.clone(), open.clone(), cx));
    }
    if state.rows.len() > MENU_LIMIT {
        let model = model.clone();
        menu = menu.item(
            PopupMenuItem::new(format!("All vaults… ({})", state.rows.len()))
                .icon(IconName::Search)
                .action(Box::new(ShowAllVaults))
                .on_click(move |_, window, cx| {
                    let model = model.clone();
                    let open = open.clone();
                    // Let the popup restore Reader focus before the modal saves it.
                    window.defer(cx, move |window, cx| {
                        vault_switcher::show(model, open, window, cx)
                    });
                }),
        );
    }
    menu.separator().item(
        PopupMenuItem::new(SidebarNameItem::SwitchVault.label())
            .icon(IconName::FolderOpen)
            .action(Box::new(reader_open::OpenFolder)),
    )
}

/// Reuse the normal opener, including existing-window focus, the configured
/// destination prompt, and the source save/conflict guard. Never inherit the
/// old vault's note, landing, index path or quick-viewer mode.
fn open(reader: &WeakEntity<Reader>, root: &Path, cx: &mut App) {
    let Some(view) = reader.upgrade() else { return };
    let state = view.read(cx);
    let opts = Opts {
        vault: Some(root.to_path_buf()),
        session_directory: state.session_directory.clone(),
        #[cfg(test)]
        cache_base_override: state
            .session_directory
            .as_ref()
            .map(|state| state.join("cache")),
        ..Default::default()
    };
    reader_open::focused(reader.clone(), cx);
    reader_startup::supersede(cx);
    if let Err(error) = reader_open::open_window(opts, cx) {
        diagnostic_error!("Cannot open known vault: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[gpui::test]
    fn name_menu_loads_missing_vault_and_remove_button_does_not_switch_or_touch_files(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let current = fixture.path().join("current");
        let missing = fixture.path().join("missing");
        std::fs::create_dir(&current).unwrap();
        let bytes = b"# Current\r\n";
        std::fs::write(current.join("note.md"), bytes).unwrap();
        reader_history::ReadingHistory::record_usable_document(&state, &missing, "offline.md")
            .unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
            reader_ui_state::install(&state, cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(current.clone()),
                        note: Some("note.md".into()),
                        session_directory: Some(state.clone()),
                        cache_base_override: Some(state.join("cache")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update(visual, |reader, cx| {
            reader.panels.open(reader_layout::Panel::Notes);
            cx.notify();
        });
        visual.run_until_parked();
        let title = visual.debug_bounds("title-vault").unwrap();
        visual.simulate_click(title.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("known-vault-0").is_some(),
            "positive control: current row loaded"
        );
        assert!(
            visual
                .debug_bounds("known-vault-status-1-Unavailable")
                .is_some(),
            "the absent vault is marked and remains listed"
        );
        let remove = visual.debug_bounds("known-vault-actions-1").unwrap();
        visual.simulate_click(remove.center(), Modifiers::default());
        visual.run_until_parked();
        let remove = visual.debug_bounds("remove-known-vault").unwrap();
        visual.simulate_click(remove.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("known-vault-1").is_none(),
            "successful removal updates the still-open menu"
        );
        assert!(
            visual.debug_bounds("known-vault-0").is_some(),
            "removal did not dismiss or switch the menu"
        );
        reader.read_with(visual, |reader, _| {
            assert_eq!(reader.vault_root, current.canonicalize().unwrap());
            assert_eq!(reader.pane.current_rel, "note.md");
        });
        assert_eq!(
            reader_history::ReadingHistory::known_vault_roots(&state).unwrap(),
            [current.canonicalize().unwrap()]
        );
        assert!(!missing.exists());
        assert_eq!(std::fs::read(current.join("note.md")).unwrap(), bytes);
    }

    #[gpui::test]
    fn known_vault_click_reuses_destination_policy_and_keeps_vault_state_separate(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<_> = ["one", "two", "three"]
            .into_iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir(&root).unwrap();
                std::fs::write(root.join(format!("{name}.md")), format!("# {name}")).unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        cx.update(|cx| {
            gpui_component::init(cx);
            reader_open::install(cx);
            cx.set_global(reader_history::TestSessionDirectory(state.clone()));
            reader_ui_state::install(&state, cx);
            reader_ui_state::set_vault_open("current", cx);
            reader_open::finish_open(
                Ok(Opts {
                    vault: Some(roots[0].clone()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(state.join("cache")),
                    note: Some("one.md".into()),
                    ..Default::default()
                }),
                cx,
            );
        });
        cx.run_until_parked();
        let reader = cx.update(|cx| reader_open::readers(cx)[0].downgrade());
        let window = cx.update(|cx| reader.upgrade().unwrap().read(cx).reader_window);
        cx.update(|cx| open(&reader, &roots[1], cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let reader = reader.upgrade().unwrap();
            let view = reader.read(cx);
            assert_eq!(
                cx.windows().len(),
                1,
                "current-window preference is respected"
            );
            assert_eq!(view.reader_window, window);
            assert_eq!(view.vault_root, roots[1]);
            assert_eq!(
                view.pane.current_rel, "two.md",
                "old vault note is not carried across"
            );
            assert!(view.document_ready());
            assert!(!view.single_file);
            assert!(view
                .index_dir
                .as_ref()
                .unwrap()
                .starts_with(state.join("cache")));
        });
        cx.update(|cx| {
            reader_ui_state::set_vault_open("new", cx);
            open(&reader, &roots[2], cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 2, "new-window preference is respected");
        cx.update(|cx| {
            assert_eq!(reader.upgrade().unwrap().read(cx).vault_root, roots[1]);
            let other = reader_open::readers(cx)
                .into_iter()
                .find(|reader| reader.read(cx).vault_root == roots[2])
                .unwrap();
            assert_eq!(other.read(cx).pane.current_rel, "three.md");
            // An already-open vault focuses it instead of creating another Reader.
            open(&reader, &roots[2], cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 2);
        cx.update(|cx| {
            reader_ui_state::set_vault_open("current", cx);
            reader_open::open_vault_in_new_window(roots[1].clone(), state.clone(), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            3,
            "Settings explicitly opens another window despite the current-window preference"
        );
        cx.update(|cx| {
            assert_eq!(
                reader_open::readers(cx)
                    .iter()
                    .filter(|reader| reader.read(cx).vault_root == roots[1])
                    .count(),
                2,
                "an existing vault is duplicated rather than just focused"
            );
        });
        for (root, name) in roots.iter().zip(["one", "two", "three"]) {
            assert_eq!(
                std::fs::read_to_string(root.join(format!("{name}.md"))).unwrap(),
                format!("# {name}")
            );
        }
    }
}
