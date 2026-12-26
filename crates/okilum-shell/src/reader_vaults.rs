//! The Reader's toolbar menu and the normal vault opener.
use super::*;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use okilum_shell_kit::recent_hover::{self, Hovered, Preview};
use okilum_shell_kit::vault_switcher::{self, OpenVault, Vaults, MENU_LIMIT};
use reader_recent::gallery;
use std::{collections::HashMap, rc::Rc, sync::Arc};

/// Recent previews for the menu's hover cards, read once per opening (#3763).
type Previews = Entity<HashMap<String, (u64, Arc<gallery::Preview>)>>;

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
            gpui::key_binding("cmd-alt-,", ShowVaultSettings, context),
            gpui::key_binding("cmd-alt-u", ShowAllVaults, context),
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

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(super) fn open_local_working_copy(
    root: PathBuf,
    note: Option<String>,
    session_directory: Option<PathBuf>,
    setup_sync: bool,
    cx: &mut App,
) -> anyhow::Result<()> {
    let existing = reader_open::reader_of(&root, cx)
        .and_then(|reader| reader.upgrade())
        .map(|reader| reader.read(cx).reader_window);
    if let Some(handle) = existing {
        handle.update(cx, |_, window, _| window.activate_window())?;
        if setup_sync {
            handle.update(cx, |_, window, cx| reader_settings::show_sync(window, cx))?;
        }
    } else {
        let opts = Opts {
            vault: Some(root),
            note,
            session_directory,
            ..Default::default()
        };
        let task = reader_open::open_reader_window(opts, None, None, None, cx);
        cx.spawn(async move |cx| {
            if let Ok(handle) = task.await {
                if setup_sync {
                    cx.update(|cx| {
                        let _ = handle
                            .update(cx, |_, window, cx| reader_settings::show_sync(window, cx));
                    });
                }
            }
        })
        .detach();
    }
    Ok(())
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
    let previews = load_previews(&view, cx);
    let (observed, shown) = (reader.clone(), previews.clone());
    let observation = cx.observe_in(&model, window, move |menu, model, window, cx| {
        menu.rebuild(window, cx, |menu, window, cx| {
            populate(menu, &observed, &model, &shown, window, cx)
        });
    });
    // The loading menu has no rows to own the model yet.
    let session = model.clone();
    cx.on_release(move |_, _| drop((observation, session)))
        .detach();
    populate(menu, &reader, &model, &previews, window, cx)
}

/// Off the UI thread, through the Recent gallery's bounded reader, which
/// refuses unreadable and outside-vault symlink targets (#3751).
fn load_previews(view: &Entity<Reader>, cx: &mut Context<PopupMenu>) -> Previews {
    let (root, recent) = (
        view.read(cx).vault_root.clone(),
        view.read(cx).recent_vault_entries(true),
    );
    let paths: Vec<_> = recent.into_iter().take(5).map(|entry| entry.path).collect();
    let previews = cx.new(|_| HashMap::new());
    let target = previews.downgrade();
    let read = cx.background_spawn(async move {
        let read = |path: &String| {
            let reason =
                |error| gallery::Preview::Unavailable(format!("Preview unavailable: {error}"));
            gallery::load(&root, path).unwrap_or_else(reason)
        };
        let paths = paths.into_iter().zip(0..);
        paths
            .map(|(path, key)| (path.clone(), (key, Arc::new(read(&path)))))
            .collect()
    });
    cx.spawn(async move |_, cx| {
        let read = read.await;
        target.update(cx, |previews, cx| (*previews = read, cx.notify()))
    })
    .detach();
    previews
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
    previews: &Previews,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(view) = reader.upgrade() else {
        return menu;
    };
    let hovered = cx.new(|_| Hovered::default());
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
        let previews = previews.clone();
        let body: recent_hover::Body = Rc::new(move |path, _, cx| {
            let Some((key, preview)) = previews.read(cx).get(path).cloned() else {
                return Preview::Loading;
            };
            gallery::hover_preview(&preview, key, cx)
        });
        for entry in view.recent_vault_entries(true).into_iter().take(5) {
            let (reader, path) = (reader.clone(), entry.path.clone());
            let row = recent_hover::item(
                entry,
                vault_label.clone().into(),
                hovered.clone(),
                body.clone(),
            );
            menu = menu.item(row.on_click(move |_, window, cx| {
                let _ = reader.update(cx, |this, cx| this.open_note(&path, None, window, cx));
            }));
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
pub(crate) fn open(reader: &WeakEntity<Reader>, root: &Path, cx: &mut App) {
    let Some(view) = reader.upgrade() else { return };
    let state = view.read(cx);
    let opts = Opts {
        vault: Some(root.to_path_buf()),
        session_directory: state.session_directory.clone(),
        #[cfg(any(test, feature = "reader-test-support"))]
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
