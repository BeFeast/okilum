//! Pinned files row above the document (#2789). A pinned file stays one
//! click away while other notes open, like a pinned tab.
//!
//! Pins are the vault's existing Pinned list (`reader_sidebar::State::pinned`,
//! the store behind the title-bar Pinned menu, #1517), so a file pinned here,
//! from the tree or from the Pinned menu is one pin. It is saved with the
//! per-vault sidebar state and survives a relaunch. The row lists pinned
//! files; pinned folders stay in the Pinned menu only.
//!
//! Opening a pin is ordinary navigation (`open_note`): unsaved edits follow
//! today's save and draft rules, and pinning itself never saves anything.
//! A move or rename inside Okilum carries its pin along
//! (`remap_move_sidebar`). A pinned file that a complete inventory no longer
//! has was moved or deleted elsewhere: it stays in the row, marked missing,
//! until the user removes it.
use super::*;
use gpui_component::menu::PopupMenuItem;

/// Height of the row; it appears only while a pinned file exists.
#[allow(unused_imports)]
pub(crate) use okilum_shell_viewers::reader_pin_row::{pin_label, PinnedFile, PIN_ROW_HEIGHT};

/// «Pin» or «Unpin» for `rel`, shared by every file menu. None where pins do
/// not exist: a single file opened without its vault, or no file.
pub(crate) fn pin_menu_item(
    reader: &WeakEntity<Reader>,
    rel: &str,
    cx: &App,
) -> Option<PopupMenuItem> {
    let target = reader.upgrade()?;
    let this = target.read(cx);
    if !this.pins_available() || rel.is_empty() {
        return None;
    }
    let pinned = this.sidebar.is_pinned(rel);
    let (root, generation) = (this.vault_root.clone(), this.watcher_generation);
    let reader = reader.clone();
    let rel = rel.to_owned();
    Some(
        PopupMenuItem::new(pin_label(pinned))
            .icon(Icon::default().path(brand::READER_PIN_ICON))
            .on_click(move |_, _, cx| {
                let _ = reader.update(cx, |this, cx| {
                    // A menu built for another vault or inventory acts on nothing.
                    if this.vault_root == root && this.watcher_generation == generation {
                        this.toggle_pin(&rel, cx);
                    }
                });
            }),
    )
}

impl Reader {
    /// Pins belong to a vault; a single file opened on its own has none.
    pub(crate) fn pins_available(&self) -> bool {
        !self.single_file && !self.vault_root.as_os_str().is_empty()
    }

    /// The pin's file is not in a complete inventory: it was moved or deleted
    /// outside Okilum. An incomplete inventory proves nothing.
    pub(crate) fn pin_missing(&self, path: &str) -> bool {
        self.vault.inventory_complete && !self.tree.contains(path)
    }

    /// The row's entries, in pin order. Existing folders are left to the
    /// Pinned menu; a missing pin is listed whatever it was.
    pub(crate) fn pinned_files(&self) -> Vec<PinnedFile> {
        if !self.pins_available() {
            return Vec::new();
        }
        self.sidebar
            .pinned
            .iter()
            .filter(|path| !self.tree.is_directory(path))
            .map(|path| PinnedFile {
                path: path.clone(),
                label: self.shortcut_label(path),
                missing: self.pin_missing(path),
            })
            .collect()
    }

    pub(crate) fn unpin(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.sidebar.is_pinned(path) {
            self.toggle_pin(path, cx);
        }
    }

    /// Opens a pinned file the way any link does. The open file is left as
    /// it is; a missing one says so instead of failing to load.
    pub(crate) fn open_pinned(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.pin_missing(path) {
            reader_toast::error(
                format!("{path} was moved or deleted outside Okilum. Remove the pin with ×."),
                window,
                cx,
            );
            return;
        }
        if path == self.selected_file() {
            return;
        }
        self.open_note(path, None, window, cx);
    }

    /// The row of pinned files, or nothing when no file is pinned.
    #[inline(never)]
    pub(crate) fn render_pin_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pins: Vec<_> = self
            .pinned_files()
            .into_iter()
            .map(|pin| {
                let entry = self.list_preview_entry(&pin.path, pin.label.clone());
                (pin, entry)
            })
            .collect();
        if pins.is_empty() {
            return None;
        }
        let open_reader = cx.entity().downgrade();
        let unpin_reader = cx.entity().downgrade();
        let menu_reader = cx.entity().downgrade();
        let vault_root = self.vault_root.clone();
        okilum_shell_viewers::reader_pin_row::render_pin_row(
            pins,
            self.selected_file(),
            Rc::new(move |el, entry| {
                reader_recent::list_hover(el, &vault_root, entry).into_any_element()
            }),
            Rc::new(move |path, window, cx| {
                let _ = open_reader.update(cx, |this, cx| this.open_pinned(path, window, cx));
            }),
            Rc::new(move |path, cx| {
                let _ = unpin_reader.update(cx, |this, cx| this.unpin(path, cx));
            }),
            Rc::new(move |menu, path, missing, window, cx| {
                pin_row_menu(menu, &menu_reader, path, missing, window, cx)
            }),
            cx,
        )
    }
}

/// A pin's own menu: Unpin, then the file's actions while it exists.
fn pin_row_menu(
    menu: gpui_component::menu::PopupMenu,
    reader: &WeakEntity<Reader>,
    path: &str,
    missing: bool,
    window: &mut Window,
    cx: &mut Context<gpui_component::menu::PopupMenu>,
) -> gpui_component::menu::PopupMenu {
    let unpin = {
        let reader = reader.clone();
        let path = path.to_owned();
        PopupMenuItem::new(if missing { "Remove pin" } else { "Unpin" }).on_click(
            move |_, _, cx| {
                let _ = reader.update(cx, |this, cx| this.unpin(&path, cx));
            },
        )
    };
    let menu = menu.item(unpin);
    let Some(target) = reader.upgrade().filter(|_| !missing) else {
        return menu;
    };
    let root = target.read(cx).vault_root.clone();
    let scope = target.read(cx).link_scope();
    reader_files::menu(menu.separator(), root, path.to_owned(), scope, window, cx)
}

/// Entry points for `tests/reader.rs` (`reader_pin_row`) (#3987, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
